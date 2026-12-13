//! Shared SQLite `BEGIN IMMEDIATE` connection lease and explicit-rollback transaction finisher.
//!
//! Used by backup restore/import, SQLite change-journal upgrade, `Database::transaction` /
//! `Database::retention_transaction` (in `StateMachine` mode), runtime search reset/backfill,
//! SQLite migration history/apply, sort-key rebuild, and search-index rebuild so every SQLite
//! write path shares one cancellation-safe, in-memory-preserving lease implementation.

#[cfg(feature = "sqlite")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum LeaseDropAction {
    /// Connection is clean or owned by SQLx's `Transaction` guard (normal return to pool).
    Clean,
    /// `BEGIN IMMEDIATE` is in flight before SQLx constructs its `Transaction` guard.
    /// On drop, queue `SqliteTransactionManager::start_rollback` so the FIFO worker rolls
    /// back any started transaction before `PoolConnection::drop`'s `ping()`, leaving the
    /// connection clean without closing caller-built single-connection `sqlite::memory:` pools.
    RollbackInFlightBegin,
    /// Connection state is unsafe to return (for example `PRAGMA foreign_keys = OFF` is
    /// active, or `close_uncertain` was cancelled mid-probe). Discard the connection on drop.
    Close,
}

/// Leased SQLite connection for an immediate write transaction.
///
/// Starts with `BEGIN IMMEDIATE` so SQLite acquires the write lock before any read and waits
/// for `busy_timeout` instead of failing immediately on a read-to-write lock upgrade. While
/// `BEGIN IMMEDIATE` is in flight—before SQLx constructs its `Transaction` guard—dropping
/// the lease queues `SqliteTransactionManager::start_rollback` so the worker finishes rolling
/// back before `PoolConnection::drop` pings and returns the connection to the pool. Once
/// `begin` returns `Ok(tx)`, SQLx's own `Transaction` drop owns rollback-on-drop, preserving
/// caller-built single-connection `sqlite::memory:` pools across cancellation at any point.
#[cfg(feature = "sqlite")]
pub(crate) struct SqliteWriteLease {
    connection: Option<sqlx::pool::PoolConnection<sqlx::Sqlite>>,
    drop_action: LeaseDropAction,
}

#[cfg(feature = "sqlite")]
impl Drop for SqliteWriteLease {
    fn drop(&mut self) {
        let Some(connection) = self.connection.as_mut() else {
            return;
        };
        match self.drop_action {
            LeaseDropAction::Clean => {}
            LeaseDropAction::RollbackInFlightBegin => {
                use sqlx::TransactionManager as _;
                sqlx::sqlite::SqliteTransactionManager::start_rollback(connection);
            }
            LeaseDropAction::Close => {
                connection.close_on_drop();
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
            drop_action: LeaseDropAction::Clean,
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
        self.drop_action = LeaseDropAction::Close;
    }

    /// Borrow the underlying SQLite connection directly (e.g. for pre-transaction `PRAGMA`
    /// inspection or post-transaction `PRAGMA foreign_keys` restoration).
    pub(crate) fn connection_mut(&mut self) -> &mut sqlx::SqliteConnection {
        self.connection
            .as_deref_mut()
            .expect("SQLite write lease owns its connection")
    }

    /// Begin a `BEGIN IMMEDIATE` transaction. If dropped while `BEGIN IMMEDIATE` is in
    /// flight, queues `start_rollback` so the worker clears any open transaction before
    /// returning the connection to the pool.
    pub(crate) async fn begin(&mut self) -> crate::Result<sqlx::Transaction<'_, sqlx::Sqlite>> {
        self.begin_keeping_armed(false).await
    }

    /// Begin a `BEGIN IMMEDIATE` transaction. When `keep_armed` is `true` (for example while
    /// foreign-key enforcement is suspended), the drop-close guard stays `Close` so
    /// cancellation never returns a connection with `foreign_keys = OFF`.
    pub(crate) async fn begin_keeping_armed(
        &mut self,
        keep_armed: bool,
    ) -> crate::Result<sqlx::Transaction<'_, sqlx::Sqlite>> {
        use sqlx::Connection as _;

        self.drop_action = if keep_armed {
            LeaseDropAction::Close
        } else {
            LeaseDropAction::RollbackInFlightBegin
        };
        let connection = self
            .connection
            .as_mut()
            .expect("SQLite write lease owns its connection");
        match connection.begin_with("BEGIN IMMEDIATE").await {
            Ok(tx) => {
                if !keep_armed {
                    // SQLx's Transaction guard now owns rollback-on-drop.
                    self.drop_action = LeaseDropAction::Clean;
                }
                Ok(tx)
            }
            Err(error) => {
                if !keep_armed && is_sqlite_busy(&error) {
                    self.drop_action = LeaseDropAction::Clean;
                }
                Err(error)
            }
        }
    }

    /// Mark the connection clean so dropping this lease returns it to the pool.
    pub(crate) fn mark_clean(mut self) {
        self.drop_action = LeaseDropAction::Clean;
    }

    /// Probe an uncertain connection (after a failed commit or failed rollback) before
    /// returning it to the pool.
    ///
    /// Arms `Close` while probing so cancelling mid-ping still discards the connection.
    /// `ping()` flushes any rollback queued by the dropped transaction (for example after a
    /// failed commit); keeps the connection when it is healthy and out of a transaction
    /// (preserving caller-built single-connection `sqlite::memory:` pools), and closes it
    /// otherwise (such as a stuck transaction depth after `RAISE(ROLLBACK)`).
    pub(crate) async fn close_uncertain(mut self) {
        use sqlx::Connection as _;

        self.drop_action = LeaseDropAction::Close;
        let clean = match self.connection.as_mut() {
            Some(connection) => connection.ping().await.is_ok() && !connection.is_in_transaction(),
            None => true,
        };
        if clean {
            self.drop_action = LeaseDropAction::Clean;
        } else if let Some(connection) = self.connection.take() {
            let _ = connection.detach().close().await;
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
