//! Shared SQLite `BEGIN IMMEDIATE` connection lease and explicit-rollback transaction finisher.
//!
//! Used by backup restore/import, SQLite change-journal upgrade, `Database::transaction` /
//! `Database::retention_transaction` (in `StateMachine` mode), runtime search reset/backfill,
//! SQLite migration history/apply, sort-key rebuild, and search-index rebuild so every SQLite
//! write path shares one cancellation-safe, in-memory-preserving lease implementation.

#[cfg(feature = "sqlite")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum SqliteWriteLeaseState {
    /// Connection is clean and idle (acquired for pre-checks before `BEGIN IMMEDIATE`,
    /// finished cleanly, or `BEGIN IMMEDIATE` failed with `SQLITE_BUSY` before starting a
    /// transaction). Returns to the pool normally.
    Clean,
    /// `BEGIN IMMEDIATE` is in flight before SQLx constructs its `Transaction` guard (and
    /// foreign keys remain in their normal state). On drop, queues
    /// `SqliteTransactionManager::start_rollback` and hands the connection to a short Tokio
    /// probe task (or closes it on drop if no Tokio runtime is active) so any started
    /// transaction is rolled back and verified before the connection returns to the pool.
    InFlightBegin,
    /// `BEGIN IMMEDIATE` succeeded and SQLx's `Transaction` guard now owns rollback-on-drop,
    /// while foreign keys remain in their normal state. On drop, hands the connection to a
    /// short Tokio probe task (or closes it on drop if no Tokio runtime is active) so a stuck
    /// SQLx transaction depth—for example after `RAISE(ROLLBACK)` or `SQLITE_FULL`—never
    /// returns to the pool, while ordinary cancellation keeps the connection open (preserving
    /// caller-built single-connection `sqlite::memory:` pools).
    Begun,
    /// Connection state is unsafe to return (for example `PRAGMA foreign_keys = OFF` is
    /// active, a non-busy begin error occurred, or `close_uncertain` was cancelled mid-probe).
    /// Discards the connection on drop.
    CloseOnDrop,
}

#[cfg(feature = "sqlite")]
fn spawn_drop_probe_or_close(mut connection: sqlx::pool::PoolConnection<sqlx::Sqlite>) {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            use sqlx::Connection as _;

            // If the runtime shuts down before this cleanup task finishes probing, fail
            // closed instead of returning an unverified connection to the pool.
            struct ProbeGuard(Option<sqlx::pool::PoolConnection<sqlx::Sqlite>>);
            impl Drop for ProbeGuard {
                fn drop(&mut self) {
                    if let Some(conn) = self.0.as_mut() {
                        conn.close_on_drop();
                    }
                }
            }

            let mut guard = ProbeGuard(Some(connection));
            let clean = match guard.0.as_mut() {
                Some(conn) => conn.ping().await.is_ok() && !conn.is_in_transaction(),
                None => true,
            };
            if let Some(conn) = guard.0.take() {
                if clean {
                    drop(conn);
                } else {
                    let _ = conn.close().await;
                }
            }
        });
    } else {
        connection.close_on_drop();
    }
}

/// Leased SQLite connection for an immediate write transaction.
///
/// Starts with `BEGIN IMMEDIATE` so SQLite acquires the write lock before any read and waits
/// for `busy_timeout` instead of failing immediately on a read-to-write lock upgrade. Tracks
/// four states (`Clean`, `InFlightBegin`, `Begun`, `CloseOnDrop`) so:
/// - Cancelling while `BEGIN IMMEDIATE` is in flight (`InFlightBegin`) queues
///   `SqliteTransactionManager::start_rollback` and probes the connection via a Tokio cleanup
///   task (retaining the pool permit until verification/close completes), closing on drop if
///   no Tokio runtime is active or the runtime shuts down before cleanup finishes.
/// - Cancelling after `BEGIN IMMEDIATE` (`Begun`) hands the connection to the same cleanup
///   task so `ping()` flushes SQLx's queued `ROLLBACK`, returns the connection normally when
///   healthy and out of a transaction (preserving caller-built single-connection
///   `sqlite::memory:` pools), and calls `conn.close().await` if SQLx's transaction depth is
///   stuck (such as after `RAISE(ROLLBACK)` or a full database).
/// - Cancelling while `PRAGMA foreign_keys = OFF` is active or mid-`close_uncertain`
///   (`CloseOnDrop`) closes the connection on drop.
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
                    spawn_drop_probe_or_close(connection);
                }
            }
            SqliteWriteLeaseState::Begun => {
                if let Some(connection) = self.connection.take() {
                    spawn_drop_probe_or_close(connection);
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

    /// Acquire a pooled connection without arming `close_on_drop()` (for callers that
    /// run read-only pre-checks on the connection before starting `BEGIN IMMEDIATE`).
    pub(crate) async fn acquire_idle(pool: &sqlx::SqlitePool) -> crate::Result<Self> {
        Self::acquire(pool).await
    }

    /// Arm the drop guard so dropping this lease closes the connection (for example while
    /// `PRAGMA foreign_keys = OFF` is active).
    pub(crate) fn arm_close_on_drop(&mut self) {
        self.state = SqliteWriteLeaseState::CloseOnDrop;
    }

    /// Borrow the underlying SQLite connection directly (e.g. for pre-transaction `PRAGMA`
    /// inspection or post-transaction `PRAGMA foreign_keys` restoration).
    pub(crate) fn connection_mut(&mut self) -> &mut sqlx::SqliteConnection {
        self.connection
            .as_deref_mut()
            .expect("SQLite write lease owns its connection")
    }

    /// Begin a `BEGIN IMMEDIATE` transaction. If dropped while `BEGIN IMMEDIATE` is in
    /// flight, queues `start_rollback` and probes the connection via a cleanup task before
    /// returning it to the pool (or closes it if stuck or without a Tokio runtime).
    pub(crate) async fn begin(&mut self) -> crate::Result<sqlx::Transaction<'_, sqlx::Sqlite>> {
        self.begin_keeping_armed(false).await
    }

    /// Begin a `BEGIN IMMEDIATE` transaction. When `keep_armed` is `true` (for example while
    /// foreign-key enforcement is suspended), the drop guard stays `CloseOnDrop` so
    /// cancellation never returns a connection with `foreign_keys = OFF`.
    pub(crate) async fn begin_keeping_armed(
        &mut self,
        keep_armed: bool,
    ) -> crate::Result<sqlx::Transaction<'_, sqlx::Sqlite>> {
        use sqlx::Connection as _;

        self.state = if keep_armed {
            SqliteWriteLeaseState::CloseOnDrop
        } else {
            SqliteWriteLeaseState::InFlightBegin
        };
        let connection = self
            .connection
            .as_mut()
            .expect("SQLite write lease owns its connection");
        match connection.begin_with("BEGIN IMMEDIATE").await {
            Ok(tx) => {
                if !keep_armed {
                    // SQLx's Transaction guard now owns rollback-on-drop; `Drop` probes
                    // the connection on cancellation to catch stuck transaction depth.
                    self.state = SqliteWriteLeaseState::Begun;
                }
                Ok(tx)
            }
            Err(error) => {
                if !keep_armed {
                    self.state = if is_sqlite_busy(&error) {
                        SqliteWriteLeaseState::Clean
                    } else {
                        SqliteWriteLeaseState::CloseOnDrop
                    };
                }
                Err(error)
            }
        }
    }

    /// Mark the connection clean so dropping this lease returns it to the pool.
    pub(crate) fn mark_clean(mut self) {
        self.state = SqliteWriteLeaseState::Clean;
    }

    /// Probe whether the connection is healthy and out of any transaction after a failed
    /// commit or rollback, keeping `CloseOnDrop` armed while probing so callers can decide
    /// whether it is safe to run post-transaction PRAGMAs before returning the connection.
    pub(crate) async fn probe_clean(&mut self) -> bool {
        use sqlx::Connection as _;

        self.state = SqliteWriteLeaseState::CloseOnDrop;
        match self.connection.as_mut() {
            Some(connection) => connection.ping().await.is_ok() && !connection.is_in_transaction(),
            None => true,
        }
    }

    /// Close the leased connection immediately while holding the pool permit until close
    /// finishes.
    pub(crate) async fn close_now(mut self) {
        self.state = SqliteWriteLeaseState::CloseOnDrop;
        if let Some(connection) = self.connection.take() {
            let _ = connection.close().await;
        }
    }

    /// Probe an uncertain connection (after a failed commit or failed rollback) before
    /// returning it to the pool.
    ///
    /// Arms `CloseOnDrop` while probing so cancelling mid-ping still discards the connection.
    /// `ping()` flushes any rollback queued by the dropped transaction (for example after a
    /// failed commit); keeps the connection when it is healthy and out of a transaction
    /// (preserving caller-built single-connection `sqlite::memory:` pools), and closes it
    /// (retaining the pool permit until close finishes) otherwise (such as a stuck
    /// transaction depth after `RAISE(ROLLBACK)`).
    pub(crate) async fn close_uncertain(mut self) {
        if self.probe_clean().await {
            self.state = SqliteWriteLeaseState::Clean;
        } else {
            self.close_now().await;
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
