//! Shared SQLite `BEGIN IMMEDIATE` connection lease and explicit-rollback transaction finisher.
//!
//! Used by backup restore/import, SQLite change-journal upgrade, and `Database::transaction` /
//! `Database::retention_transaction` (in `StateMachine` mode, which also backs managed search
//! reset and backfill) so every protected SQLite write path shares one cancellation-safe,
//! in-memory-preserving lease implementation.

#[cfg(feature = "sqlite")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum SqliteWriteLeaseState {
    /// Connection is clean and idle (before `BEGIN IMMEDIATE`, finished cleanly, or
    /// `BEGIN IMMEDIATE` failed with `SQLITE_BUSY` before starting a transaction).
    /// Returns to the pool normally.
    Clean,
    /// `BEGIN IMMEDIATE` is in flight before SQLx constructs its `Transaction` guard.
    /// On drop, queues `SqliteTransactionManager::start_rollback` and spawns a short probe
    /// task so any started transaction is rolled back and verified before the connection
    /// returns to the pool.
    InFlightBegin,
    /// `BEGIN IMMEDIATE` succeeded and SQLx's `Transaction` guard owns rollback-on-drop
    /// (also retained while `close_uncertain` probes after a failed commit or rollback).
    /// On drop, spawns a short probe task so a stuck SQLx transaction depth—for example
    /// after `RAISE(ROLLBACK)` or `SQLITE_FULL`—never returns to the pool, while ordinary
    /// cancellation keeps a healthy connection open (preserving caller-built
    /// single-connection `sqlite::memory:` pools).
    Begun,
    /// Connection state is unsafe to return (a non-busy begin error occurred).
    /// Discards the connection on drop.
    CloseOnDrop,
}

#[cfg(feature = "sqlite")]
async fn settle(connection: &mut sqlx::SqliteConnection) -> bool {
    use sqlx::{Connection as _, TransactionManager as _};

    if connection.ping().await.is_err() {
        return false;
    }
    if !connection.is_in_transaction() {
        return true;
    }
    // First try SQLx's `ROLLBACK` directly in case a real transaction is still open (including
    // a previous `settle()` cancelled between `BEGIN` and `rollback()`).
    if sqlx::sqlite::SqliteTransactionManager::rollback(connection)
        .await
        .is_ok()
    {
        return !connection.is_in_transaction();
    }
    // Otherwise SQLite already rolled back (for example after `RAISE(ROLLBACK)` or `SQLITE_FULL`)
    // while SQLx's depth stayed at 1; `BEGIN` fails if a real transaction is still open, and
    // otherwise gives SQLx's `ROLLBACK` a real transaction to end and reset depth to 0 without
    // closing caller-built `sqlite::memory:` pools.
    if sqlx::query("BEGIN")
        .execute(&mut *connection)
        .await
        .is_err()
    {
        return false;
    }
    sqlx::sqlite::SqliteTransactionManager::rollback(connection)
        .await
        .is_ok()
        && !connection.is_in_transaction()
}

#[cfg(feature = "sqlite")]
fn spawn_drop_probe(mut connection: sqlx::pool::PoolConnection<sqlx::Sqlite>) {
    tokio::spawn(async move {
        if !settle(&mut connection).await {
            let _ = connection.close().await;
        }
    });
}

/// Leased SQLite connection for an immediate write transaction.
///
/// Starts with `BEGIN IMMEDIATE` so SQLite acquires the write lock before any read and waits
/// for `busy_timeout` instead of failing immediately on a read-to-write lock upgrade. Tracks
/// four states (`Clean`, `InFlightBegin`, `Begun`, `CloseOnDrop`) so:
/// - Cancelling while `BEGIN IMMEDIATE` is in flight (`InFlightBegin`) queues
///   `SqliteTransactionManager::start_rollback` and probes the connection via a Tokio task
///   (retaining the pool permit until verification or close completes).
/// - Cancelling after `BEGIN IMMEDIATE` or mid-`close_uncertain` (`Begun`) hands the
///   connection to the same probe task so `ping()` flushes any queued `ROLLBACK`, returns the
///   connection normally when healthy and out of a transaction (preserving caller-built
///   single-connection `sqlite::memory:` pools), and calls `conn.close().await` if SQLx's
///   transaction depth is stuck (such as after `RAISE(ROLLBACK)` or a full database).
/// - Non-busy errors during `BEGIN IMMEDIATE` (`CloseOnDrop`) discard the connection on drop.
#[cfg(feature = "sqlite")]
pub(crate) struct SqliteWriteLease {
    connection: Option<sqlx::pool::PoolConnection<sqlx::Sqlite>>,
    state: SqliteWriteLeaseState,
}

#[cfg(feature = "sqlite")]
impl Drop for SqliteWriteLease {
    fn drop(&mut self) {
        match self.state {
            SqliteWriteLeaseState::Clean => {}
            SqliteWriteLeaseState::CloseOnDrop => {
                if let Some(connection) = self.connection.as_mut() {
                    connection.close_on_drop();
                }
            }
            SqliteWriteLeaseState::InFlightBegin => {
                if let Some(mut connection) = self.connection.take() {
                    use sqlx::TransactionManager as _;
                    sqlx::sqlite::SqliteTransactionManager::start_rollback(&mut connection);
                    spawn_drop_probe(connection);
                }
            }
            SqliteWriteLeaseState::Begun => {
                if let Some(connection) = self.connection.take() {
                    spawn_drop_probe(connection);
                }
            }
        }
    }
}

#[cfg(feature = "sqlite")]
impl SqliteWriteLease {
    /// Acquire a pooled connection ready for an upcoming `BEGIN IMMEDIATE`.
    pub(crate) async fn acquire(pool: &sqlx::SqlitePool) -> crate::Result<Self> {
        Ok(Self {
            connection: Some(pool.acquire().await?),
            state: SqliteWriteLeaseState::Clean,
        })
    }

    /// Begin a `BEGIN IMMEDIATE` transaction. If dropped while `BEGIN IMMEDIATE` is in
    /// flight, queues `start_rollback` and probes the connection before returning it to the
    /// pool.
    pub(crate) async fn begin(&mut self) -> crate::Result<sqlx::Transaction<'_, sqlx::Sqlite>> {
        use sqlx::Connection as _;

        self.state = SqliteWriteLeaseState::InFlightBegin;
        let connection = self
            .connection
            .as_mut()
            .expect("SQLite write lease owns its connection");
        match connection.begin_with("BEGIN IMMEDIATE").await {
            Ok(tx) => {
                // SQLx's Transaction guard now owns rollback-on-drop; `Drop` probes
                // the connection on cancellation to catch stuck transaction depth.
                self.state = SqliteWriteLeaseState::Begun;
                Ok(tx)
            }
            Err(error) => {
                self.state = if is_sqlite_busy(&error) {
                    SqliteWriteLeaseState::Clean
                } else {
                    SqliteWriteLeaseState::CloseOnDrop
                };
                Err(error)
            }
        }
    }

    /// Mark the connection clean so dropping this lease returns it to the pool.
    pub(crate) fn mark_clean(mut self) {
        self.state = SqliteWriteLeaseState::Clean;
    }

    /// Probe and settle an uncertain connection (after a failed commit or failed rollback) before
    /// returning it to the pool.
    ///
    /// Keeps `Begun` state while probing so cancelling mid-probe runs the drop probe instead of
    /// unconditionally closing a healthy connection (preserving caller-built single-connection
    /// `sqlite::memory:` pools). `settle()` flushes any queued rollback via `ping()`, recovers
    /// SQLx's transaction depth counter when SQLite already rolled back itself (such as after
    /// `RAISE(ROLLBACK)`), and closes the connection (retaining the pool permit until close
    /// finishes) if a real transaction is still open or the connection is unhealthy.
    pub(crate) async fn close_uncertain(mut self) {
        let clean = match self.connection.as_mut() {
            Some(connection) => settle(connection).await,
            None => true,
        };
        if clean {
            self.state = SqliteWriteLeaseState::Clean;
        } else if let Some(connection) = self.connection.take() {
            self.state = SqliteWriteLeaseState::CloseOnDrop;
            let _ = connection.close().await;
        }
    }
}

#[cfg(feature = "sqlite")]
fn is_sqlite_busy(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|db| db.code())
        .is_some_and(|code| matches!(code.as_ref(), "5" | "261" | "517"))
}

/// Backend-neutral handle that optionally owns a [`SqliteWriteLease`] across a borrowed
/// `WriteBackend::Transaction`. Non-SQLite backends and deferred SQLite transactions hold `None`.
#[doc(hidden)]
pub struct BackendWriteLease {
    #[cfg(feature = "sqlite")]
    sqlite: Option<SqliteWriteLease>,
}

impl BackendWriteLease {
    pub(crate) fn none() -> Self {
        Self {
            #[cfg(feature = "sqlite")]
            sqlite: None,
        }
    }

    #[cfg(feature = "sqlite")]
    pub(crate) fn sqlite(lease: SqliteWriteLease) -> Self {
        Self {
            sqlite: Some(lease),
        }
    }

    #[cfg(feature = "sqlite")]
    pub(crate) fn sqlite_mut(&mut self) -> Option<&mut SqliteWriteLease> {
        self.sqlite.as_mut()
    }

    /// Finish the lease after its transaction has been committed or rolled back.
    ///
    /// When `clean` is `true`, marks any owned SQLite lease clean; otherwise probes and
    /// discards an uncertain SQLite connection while preserving healthy in-memory databases.
    pub(crate) async fn finish(self, clean: bool) {
        #[cfg(feature = "sqlite")]
        if let Some(lease) = self.sqlite {
            if clean {
                lease.mark_clean();
            } else {
                lease.close_uncertain().await;
            }
        }
        #[cfg(not(feature = "sqlite"))]
        let _ = clean;
    }
}

/// Commit `tx` on `Ok`, or finish its rollback before returning the original `Err` (even if
/// the rollback itself fails). Returns `false` in the second element when commit or rollback
/// failed and the underlying connection may still hold an open transaction.
#[cfg(any(feature = "sqlite", feature = "postgres"))]
pub(crate) async fn finish_sqlx_transaction<DB, T, E, F>(
    tx: sqlx::Transaction<'_, DB>,
    result: Result<T, E>,
    map_commit_err: F,
) -> (Result<T, E>, bool)
where
    DB: sqlx::Database,
    F: FnOnce(sqlx::Error) -> E,
{
    match result {
        Ok(value) => match tx.commit().await {
            Ok(()) => (Ok(value), true),
            Err(error) => (Err(map_commit_err(error)), false),
        },
        Err(error) => {
            let clean = match tx.rollback().await {
                Ok(()) => true,
                Err(rollback_error) => {
                    crate::db::log_failed_rollback(Err(rollback_error));
                    false
                }
            };
            (Err(error), clean)
        }
    }
}
