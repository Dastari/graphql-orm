//! Shared SQLite connection lease and explicit-rollback transaction finisher.
//!
//! Used by backup restore/import, SQLite change-journal upgrade, migrations, sort-key rebuilds,
//! read snapshots, `Database::transaction`, `Database::retention_transaction`, and standalone
//! generated or repository writes ([`SqliteOwnedWrite`]). During a no-wait timeout change, cancellation can
//! discard the connection and lose a caller-built private in-memory database.
//! Use `Database::connect_sqlite` to keep it alive across connection replacement.

/// SQLx 0.8.6 normally spawns the ping and return on drop. Join that work so
/// the next no-wait attempt can reuse our slot. If the caller is cancelled
/// mid-ping, the detached task still owns the connection and its in-memory DB.
#[cfg(feature = "sqlite")]
#[inline(never)]
fn spawn_return_connection(
    mut connection: sqlx::pool::PoolConnection<sqlx::Sqlite>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(connection.return_to_pool())
}

#[cfg(feature = "sqlite")]
async fn return_connection(connection: sqlx::pool::PoolConnection<sqlx::Sqlite>) {
    let _ = spawn_return_connection(connection).await;
}

/// Run a standalone operation and finish returning its checkout even on query errors.
#[cfg(feature = "sqlite")]
pub(crate) async fn with_connection<T, E: From<sqlx::Error>>(
    pool: &sqlx::SqlitePool,
    operation: impl AsyncFnOnce(&mut sqlx::SqliteConnection) -> Result<T, E>,
) -> Result<T, E> {
    let mut connection = pool.acquire().await?;
    let result = operation(&mut connection).await;
    return_connection(connection).await;
    result
}

#[cfg(feature = "sqlite")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum SqliteWriteLeaseState {
    /// Connection is clean and idle (before `BEGIN`, finished cleanly, or
    /// `BEGIN IMMEDIATE` failed with `SQLITE_BUSY` before starting a transaction).
    /// Returns to the pool normally.
    Clean,
    /// `BEGIN` is in flight before SQLx constructs its `Transaction` guard.
    /// On drop, queues `SqliteTransactionManager::start_rollback` and spawns a short probe
    /// task so any started transaction is rolled back and verified before the connection
    /// returns to the pool.
    InFlightBegin,
    /// `BEGIN` succeeded and SQLx's `Transaction` guard owns rollback-on-drop
    /// (also retained while `close_uncertain` probes after a failed commit or rollback).
    /// On drop, spawns a short probe task so a stuck SQLx transaction depth—for example
    /// after `RAISE(ROLLBACK)` or `SQLITE_FULL`—never returns to the pool, while ordinary
    /// cancellation keeps a healthy connection open (preserving caller-built
    /// single-connection `sqlite::memory:` pools).
    Begun,
    /// A transaction is open without an SQLx `Transaction` guard, because the lease itself
    /// owns the connection ([`SqliteOwnedWrite`]). On drop, queues the rollback that guard
    /// would queue, then probes like `Begun`.
    Owned,
    /// A no-wait begin may have changed the timeout or opened a transaction.
    /// Never recycle the connection until both states have been verified.
    ChangingTimeout,
    /// Connection state is unsafe to return (a non-busy begin error occurred).
    /// Discards the connection on drop.
    CloseOnDrop,
}

#[cfg(feature = "sqlite")]
async fn settle(connection: &mut sqlx::SqliteConnection) -> bool {
    use sqlx::{Connection as _, TransactionManager as _};

    // `start_rollback` has no acknowledgement to lose: cancelling an awaited
    // `SqliteTransactionManager::rollback` without a `Transaction` guard makes
    // the worker ignore the next dropped transaction's rollback.
    async fn rolled_back(connection: &mut sqlx::SqliteConnection) -> bool {
        sqlx::sqlite::SqliteTransactionManager::start_rollback(connection);
        connection.ping().await.is_ok() && !connection.is_in_transaction()
    }
    if connection.ping().await.is_err() {
        return false;
    }
    if !connection.is_in_transaction() || rolled_back(connection).await {
        return true;
    }
    sqlx::query("BEGIN").execute(&mut *connection).await.is_ok() && rolled_back(connection).await
}

#[cfg(feature = "sqlite")]
fn spawn_drop_probe(
    preparation: Option<CreatePreparation>,
    mut connection: sqlx::pool::PoolConnection<sqlx::Sqlite>,
    foreign_keys: Option<i64>,
) {
    tokio::spawn(async move {
        let _preparation = preparation;
        if !(settle(&mut connection).await
            && restore_foreign_keys(&mut connection, foreign_keys).await)
        {
            let _ = connection.close().await;
        }
    });
}

/// Set foreign-key enforcement back to `setting` outside a transaction, and check that SQLite
/// accepted it: inside a transaction the pragma silently does nothing.
#[cfg(feature = "sqlite")]
async fn restore_foreign_keys(
    connection: &mut sqlx::SqliteConnection,
    setting: Option<i64>,
) -> bool {
    let Some(setting) = setting else {
        return true;
    };
    sqlx::query(&format!("PRAGMA foreign_keys = {setting}"))
        .execute(&mut *connection)
        .await
        .is_ok()
        && sqlx::query_scalar::<_, i64>("PRAGMA foreign_keys")
            .fetch_one(connection)
            .await
            .is_ok_and(|current| current == setting)
}

#[cfg(feature = "sqlite")]
pub(crate) enum NowaitBegin<'a> {
    Opened(sqlx::Transaction<'a, sqlx::Sqlite>),
    // Restore through the lease once the borrow for begin_with has ended.
    Busy { timeout: i64, error: sqlx::Error },
}

#[cfg(feature = "sqlite")]
async fn set_busy_timeout(
    connection: &mut sqlx::SqliteConnection,
    timeout: i64,
) -> crate::Result<()> {
    // SQLite applies and reads this PRAGMA at prepare time. Never reuse a cached statement.
    // SQLite returns the effective value from the assignment itself, including
    // inside a transaction. The value comes from this connection or is zero.
    let effective: i64 = sqlx::query_scalar(&format!("PRAGMA busy_timeout = {timeout}"))
        .persistent(false)
        .fetch_one(connection)
        .await?;
    if effective != timeout {
        return Err(sqlx::Error::Protocol(
            "SQLite busy_timeout did not take effect".into(),
        ));
    }
    Ok(())
}

/// Leased SQLite connection for a deferred or immediate transaction.
///
/// Immediate transactions use `BEGIN IMMEDIATE` so SQLite acquires the write lock before any read and waits
/// for `busy_timeout` instead of failing immediately on a read-to-write lock upgrade. Tracks
/// its state so:
/// - Cancelling a no-wait begin while the timeout may be changed (`ChangingTimeout`)
///   detaches and drops the connection.
/// - Cancelling while `BEGIN` is in flight (`InFlightBegin`) queues
///   `SqliteTransactionManager::start_rollback` and probes the connection via a Tokio task
///   (retaining the pool permit until verification or close completes).
/// - Cancelling after `BEGIN` or mid-`close_uncertain` (`Begun`) hands the
///   connection to the same probe task so `ping()` flushes any queued `ROLLBACK`, returns the
///   connection normally when healthy and out of a transaction (preserving caller-built
///   single-connection `sqlite::memory:` pools), and calls `conn.close().await` if SQLx's
///   transaction depth is stuck (such as after `RAISE(ROLLBACK)` or a full database).
/// - Non-busy errors during `BEGIN IMMEDIATE` (`CloseOnDrop`) discard the connection on drop.
/// - Foreign-key enforcement switched off with [`Self::suspend_foreign_keys`] is switched back
///   on before the connection returns to the pool, however the lease ends.
#[cfg(feature = "sqlite")]
pub(crate) struct SqliteWriteLease {
    // The worker may still be inside BEGIN, a statement or rollback when the
    // resolver is cancelled. Its cleanup task must then own the guard.
    preparation: Option<(tokio::runtime::Handle, CreatePreparation)>,
    connection: Option<sqlx::pool::PoolConnection<sqlx::Sqlite>>,
    state: SqliteWriteLeaseState,
    /// The foreign-key setting to restore before the connection returns to the pool.
    foreign_keys: Option<i64>,
}

#[cfg(feature = "sqlite")]
type CreatePreparation = Box<dyn std::any::Any + Send + Sync>;

#[cfg(feature = "sqlite")]
impl Drop for SqliteWriteLease {
    fn drop(&mut self) {
        // A synchronous host may drop the request after leaving block_on.
        // SQLx can spawn pool maintenance even during detach, so enter the
        // polling runtime for the whole cleanup, including connection drop.
        let (runtime, preparation) = self.preparation.take().unzip();
        let _entered = runtime.as_ref().map(tokio::runtime::Handle::enter);
        match self.state {
            // A prepared no-wait lease may still be reading busy_timeout.
            SqliteWriteLeaseState::Clean
                if self.foreign_keys.is_none() && preparation.is_none() => {}
            SqliteWriteLeaseState::CloseOnDrop if preparation.is_none() => {
                if let Some(connection) = self.connection.as_mut() {
                    connection.close_on_drop();
                }
            }
            SqliteWriteLeaseState::ChangingTimeout | SqliteWriteLeaseState::CloseOnDrop => {
                if let Some(connection) = self.connection.take() {
                    let mut connection = connection.detach();
                    if let Some(preparation) = preparation {
                        // Preserve immediate slot replacement, but wait for the
                        // detached worker to close before releasing the guard.
                        tokio::spawn(async move {
                            use sqlx::Connection as _;
                            settle(&mut connection).await;
                            let _ = connection.close().await;
                            drop(preparation);
                        });
                    }
                }
            }
            SqliteWriteLeaseState::InFlightBegin | SqliteWriteLeaseState::Owned => {
                if let Some(mut connection) = self.connection.take() {
                    use sqlx::TransactionManager as _;
                    sqlx::sqlite::SqliteTransactionManager::start_rollback(&mut connection);
                    spawn_drop_probe(preparation, connection, self.foreign_keys);
                }
            }
            SqliteWriteLeaseState::Begun | SqliteWriteLeaseState::Clean => {
                if let Some(connection) = self.connection.take() {
                    spawn_drop_probe(preparation, connection, self.foreign_keys);
                }
            }
        }
    }
}

#[cfg(feature = "sqlite")]
impl SqliteWriteLease {
    /// Acquire a pooled connection ready for a transaction.
    pub(crate) async fn acquire(pool: &sqlx::SqlitePool) -> crate::Result<Self> {
        Ok(Self::new(pool.acquire().await?))
    }

    fn attach_preparation(&mut self, preparation: Option<CreatePreparation>) {
        self.preparation = preparation.map(|value| (tokio::runtime::Handle::current(), value));
    }

    fn new(connection: sqlx::pool::PoolConnection<sqlx::Sqlite>) -> Self {
        Self {
            preparation: None,
            connection: Some(connection),
            state: SqliteWriteLeaseState::Clean,
            foreign_keys: None,
        }
    }

    #[inline(never)]
    fn open_spare_slot(
        pool: &sqlx::SqlitePool,
    ) -> futures::future::BoxFuture<
        '_,
        crate::Result<Option<sqlx::pool::PoolConnection<sqlx::Sqlite>>>,
    > {
        Box::pin(async move {
            // SQLx cannot atomically reserve the spare slot for us. Bound
            // acquire in case another checkout wins it between size() and
            // the first poll. An already full pool never enters this path.
            const OPEN_BUDGET: std::time::Duration = std::time::Duration::from_millis(100);
            let acquire = tokio::time::timeout(OPEN_BUDGET, pool.acquire());
            match pool.close_event().do_until(acquire).await? {
                Ok(Ok(connection)) => Ok(Some(connection)),
                Ok(Err(sqlx::Error::PoolTimedOut)) | Err(_) => Ok(None),
                Ok(Err(error)) => Err(error),
            }
        })
    }

    pub(crate) async fn try_acquire(pool: &sqlx::SqlitePool) -> crate::Result<Option<Self>> {
        // SQLx 0.8.6 only pops idle connections in try_acquire. A lazy or
        // reaped pool needs acquire to open one, even on the first attempt.
        let mut connection = pool.try_acquire();
        if connection.is_none()
            && !pool.is_closed()
            && pool.size() < pool.options().get_max_connections()
        {
            connection = Self::open_spare_slot(pool).await?;
        }
        // Closing may also have raced either successful checkout.
        if pool.is_closed() {
            return Err(sqlx::Error::PoolClosed);
        }
        Ok(connection.map(Self::new))
    }

    #[inline(never)]
    pub(crate) fn begin_nowait_boxed(
        &mut self,
    ) -> futures::future::BoxFuture<'_, crate::Result<NowaitBegin<'_>>> {
        Box::pin(self.begin_nowait())
    }

    async fn disable_busy_timeout(&mut self) -> crate::Result<i64> {
        let timeout = sqlx::query_scalar("PRAGMA busy_timeout")
            .persistent(false)
            .fetch_one(self.connection_mut())
            .await?;
        // Arm before submitting anything to the worker. Cancellation can race
        // either PRAGMA or the acknowledgement of a successful BEGIN.
        self.state = SqliteWriteLeaseState::ChangingTimeout;
        set_busy_timeout(self.connection_mut(), 0).await?;
        Ok(timeout)
    }

    pub(crate) async fn begin_nowait(&mut self) -> crate::Result<NowaitBegin<'_>> {
        use sqlx::Connection as _;

        let timeout = self.disable_busy_timeout().await?;
        let connection = self
            .connection
            .as_mut()
            .expect("SQLite write lease owns its connection");
        match connection.begin_with("BEGIN IMMEDIATE").await {
            Ok(mut tx) => {
                set_busy_timeout(&mut tx, timeout).await?;
                self.state = SqliteWriteLeaseState::Begun;
                Ok(NowaitBegin::Opened(tx))
            }
            Err(error) if is_sqlite_busy(&error) => Ok(NowaitBegin::Busy { timeout, error }),
            Err(error) => Err(error),
        }
    }

    #[inline(never)]
    pub(crate) fn restore_after_busy_boxed(
        &mut self,
        timeout: i64,
    ) -> futures::future::BoxFuture<'_, crate::Result<()>> {
        Box::pin(self.restore_after_busy(timeout))
    }

    pub(crate) async fn restore_after_busy(&mut self, timeout: i64) -> crate::Result<()> {
        use sqlx::Connection as _;

        set_busy_timeout(self.connection_mut(), timeout).await?;
        if self.connection_mut().is_in_transaction() {
            return Err(sqlx::Error::Protocol(
                "SQLite transaction still open after busy BEGIN".into(),
            ));
        }
        self.state = SqliteWriteLeaseState::Clean;
        Ok(())
    }

    /// The leased connection, for statements outside the write transaction.
    pub(crate) fn connection_mut(&mut self) -> &mut sqlx::SqliteConnection {
        self.connection
            .as_mut()
            .expect("SQLite write lease owns its connection")
    }

    /// Switch foreign-key enforcement off for the transaction that follows. SQLite ignores the
    /// pragma inside a transaction, so this runs before it begins. The lease restores `restore`
    /// before the connection returns to the pool, or closes the connection.
    pub(crate) async fn suspend_foreign_keys(&mut self, restore: i64) -> crate::Result<()> {
        self.foreign_keys = Some(restore);
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(self.connection_mut())
            .await?;
        Ok(())
    }

    /// Open a transaction this lease owns itself, without an SQLx `Transaction` guard:
    /// `statement`, or SQLx's plain (deferred) `BEGIN`.
    async fn open(&mut self, statement: Option<&'static str>) -> crate::Result<()> {
        use sqlx::TransactionManager as _;

        self.state = SqliteWriteLeaseState::InFlightBegin;
        let opened = sqlx::sqlite::SqliteTransactionManager::begin(
            self.connection_mut(),
            statement.map(std::borrow::Cow::Borrowed),
        )
        .await;
        self.state = match &opened {
            Ok(()) => SqliteWriteLeaseState::Owned,
            Err(error) => failed_begin_state(error),
        };
        opened
    }

    /// Preserve the deferred BEGIN used by default transactions and read snapshots.
    pub(crate) async fn begin_deferred(
        &mut self,
    ) -> crate::Result<sqlx::Transaction<'_, sqlx::Sqlite>> {
        use sqlx::Connection as _;

        self.state = SqliteWriteLeaseState::InFlightBegin;
        let connection = self
            .connection
            .as_mut()
            .expect("SQLite lease owns its connection");
        let tx = connection.begin().await?;
        self.state = SqliteWriteLeaseState::Begun;
        Ok(tx)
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
                self.state = failed_begin_state(&error);
                Err(error)
            }
        }
    }

    #[inline(never)]
    pub(crate) fn finish_boxed(self, clean: bool) -> futures::future::BoxFuture<'static, bool> {
        Box::pin(self.finish(clean))
    }

    #[inline(never)]
    fn settle_and_restore_boxed(self, clean: bool) -> futures::future::BoxFuture<'static, bool> {
        Box::pin(self.settle_and_restore(clean))
    }

    /// End the lease after its transaction ended. `clean` says the commit or rollback
    /// succeeded; otherwise the connection is settled first, as in [`Self::close_uncertain`].
    /// Suspended foreign keys are restored before this returns. Returns `false` when the
    /// connection could not be made safe and was closed instead.
    pub(crate) async fn finish(mut self, clean: bool) -> bool {
        if clean && self.foreign_keys.is_none() {
            self.release().await;
            return true;
        }
        // Boxed behind a non-inlined constructor: every write embeds finish(),
        // and this path is rare.
        self.settle_and_restore_boxed(clean).await
    }

    async fn release(&mut self) {
        let connection = self
            .connection
            .take()
            .expect("SQLite lease owns its connection");
        return_connection(connection).await;
    }

    async fn settle_and_restore(mut self, clean: bool) -> bool {
        // Until this completes, dropping the lease runs the same steps on a task.
        let foreign_keys = self.foreign_keys;
        let connection = self.connection_mut();
        if (clean || settle(connection).await)
            && restore_foreign_keys(connection, foreign_keys).await
        {
            self.foreign_keys = None;
            self.state = SqliteWriteLeaseState::Clean;
            self.release().await;
            return true;
        }
        if let Some(connection) = self.connection.take() {
            if let Some((runtime, preparation)) = self.preparation.take() {
                // Cancellation must not abandon an uncertain close.
                let _ = runtime
                    .spawn(async move {
                        let _ = connection.close().await;
                        drop(preparation);
                    })
                    .await;
            } else {
                let _ = connection.close().await;
            }
        }
        false
    }

    /// End the lease after [`Self::begin`] failed, restoring suspended foreign keys before the
    /// error is returned. A connection whose `BEGIN` failed for another reason than a held lock
    /// is discarded.
    pub(crate) async fn finish_failed_begin(self) {
        if self.state == SqliteWriteLeaseState::Clean {
            self.finish(true).await;
        }
    }

    /// Probe and settle an uncertain connection (after a failed commit or failed rollback) before
    /// returning it to the pool.
    ///
    /// Keeps `Begun` state while probing so cancelling mid-probe runs the drop probe instead of
    /// unconditionally closing a healthy connection (preserving caller-built single-connection
    /// `sqlite::memory:` pools). `settle()` flushes any queued rollback via `ping()`, rolls back
    /// any open transaction first (or recovers SQLx's transaction depth counter when SQLite
    /// already rolled back itself, such as after `RAISE(ROLLBACK)`), and closes the connection
    /// (retaining the pool permit until close finishes) only if rollback fails or the connection
    /// is unhealthy.
    pub(crate) async fn close_uncertain(self) {
        self.finish(false).await;
    }
}

/// The lease state after a `BEGIN` that failed. A lock that another connection held means
/// nothing was opened on a healthy connection; any other failure discards it.
#[cfg(feature = "sqlite")]
fn failed_begin_state(error: &sqlx::Error) -> SqliteWriteLeaseState {
    if is_sqlite_busy(error) {
        SqliteWriteLeaseState::Clean
    } else {
        SqliteWriteLeaseState::CloseOnDrop
    }
}

#[cfg(feature = "sqlite")]
fn is_sqlite_busy(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|db| db.code())
        .is_some_and(|code| matches!(code.as_ref(), "5" | "6" | "261" | "262" | "517"))
}

/// Who holds the first statement of a [`SqliteOwnedWrite`].
#[cfg(feature = "sqlite")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum OwnedWriteLock {
    /// Nothing has run: the open transaction is deferred and holds no lock.
    Pending,
    /// The transaction began with `BEGIN IMMEDIATE`.
    Held,
    /// The host took the raw connection before any ORM statement ran. Its own statements decide
    /// when SQLite takes the lock, so the transaction must not be restarted.
    Host,
}

/// The transaction of a standalone generated or repository write, owned together with its lease
/// so the commit can finish on a task independent of its caller.
///
/// Every statement runs under the write lock: SQLite never has to upgrade a read transaction,
/// which fails at once instead of waiting for `busy_timeout`. A `StateMachine` write takes the
/// lock when it begins, as does every no-wait generated mutation. Other writes
/// take it with their first statement: until then the open
/// deferred transaction has read nothing, so it is replaced by `BEGIN IMMEDIATE` without changing
/// what the write sees. A `Before` hook that runs ahead of that statement therefore does not
/// block other writers, and may write through another connection.
#[cfg(feature = "sqlite")]
pub(crate) struct SqliteOwnedWrite {
    lease: SqliteWriteLease,
    lock: OwnedWriteLock,
    /// Lock timing for a transaction observer; `None` unless one asked for it.
    timing: Option<crate::db::LeaseLockClock>,
}

#[cfg(feature = "sqlite")]
impl SqliteOwnedWrite {
    pub(crate) fn create_preparation<T: 'static>(&self) -> Option<&T> {
        let (_, value) = self.lease.preparation.as_ref()?;
        value.downcast_ref()
    }

    pub(crate) async fn try_begin(
        pool: &sqlx::SqlitePool,
        preparation: Option<CreatePreparation>,
    ) -> crate::Result<Self> {
        use crate::db::SqliteMutationContention;
        use sqlx::TransactionManager as _;

        let Some(mut lease) = SqliteWriteLease::try_acquire(pool).await? else {
            return Err(SqliteMutationContention::Pool.refusal(sqlx::Error::PoolTimedOut));
        };
        lease.attach_preparation(preparation);
        let timeout = lease.disable_busy_timeout().await?;
        // Keep ChangingTimeout armed across BEGIN and restoration. The normal
        // open() would let cancellation recycle a lease with its timeout off.
        if let Err(error) = sqlx::sqlite::SqliteTransactionManager::begin(
            lease.connection_mut(),
            Some(std::borrow::Cow::Borrowed("BEGIN IMMEDIATE")),
        )
        .await
        {
            if !is_sqlite_busy(&error) {
                return Err(error);
            }
            lease.restore_after_busy_boxed(timeout).await?;
            lease.finish_boxed(true).await;
            return Err(SqliteMutationContention::Writer.refusal(error));
        }
        set_busy_timeout(lease.connection_mut(), timeout).await?;
        lease.state = SqliteWriteLeaseState::Owned;
        Ok(Self {
            lease,
            lock: OwnedWriteLock::Held,
            timing: None,
        })
    }

    pub(crate) async fn begin(
        pool: &sqlx::SqlitePool,
        immediate: bool,
        preparation: Option<CreatePreparation>,
    ) -> crate::Result<Self> {
        let mut write = Self {
            lease: SqliteWriteLease::acquire(pool).await?,
            lock: OwnedWriteLock::Pending,
            timing: None,
        };
        write.lease.attach_preparation(preparation);
        if immediate {
            write.take_write_lock().await?;
        } else {
            write.lease.open(None).await?;
        }
        Ok(write)
    }

    async fn take_write_lock(&mut self) -> crate::Result<()> {
        use sqlx::TransactionManager as _;

        // Ends the deferred transaction, or whatever an earlier cancelled attempt left. It is
        // queued without an acknowledgement for the reason given in `settle`.
        sqlx::sqlite::SqliteTransactionManager::start_rollback(self.lease.connection_mut());
        // The clock is shared with the observer's probe, which reads a wait
        // still in flight if this future is cancelled.
        if let Some(timing) = &self.timing {
            timing.wait_started();
        }
        let opened = self.lease.open(Some("BEGIN IMMEDIATE")).await;
        if let Some(timing) = &self.timing {
            timing.wait_finished(opened.is_ok());
        }
        opened?;
        self.lock = OwnedWriteLock::Held;
        Ok(())
    }

    /// Start timing the write lock for a transaction observer, and return
    /// the live clock its probe reads. A lock taken before this call, when
    /// the write began immediately, is reported as untimed.
    pub(crate) fn observe_lock(&mut self) -> crate::db::LeaseLockClock {
        let untimed_lock = self.lock != OwnedWriteLock::Pending;
        self.timing
            .get_or_insert_with(|| crate::db::LeaseLockClock::new(untimed_lock))
            .clone()
    }

    /// The connection for an ORM statement, inside a transaction that holds the write lock.
    ///
    /// After a failed or cancelled attempt no transaction is open, so the next statement tries
    /// again instead of running on its own.
    pub(crate) async fn connection(&mut self) -> crate::Result<&mut sqlx::SqliteConnection> {
        if self.lease.state != SqliteWriteLeaseState::Owned || self.lock == OwnedWriteLock::Pending
        {
            self.take_write_lock().await?;
        }
        Ok(self.lease.connection_mut())
    }

    /// The connection for the host's own statements, which run in the transaction as it is.
    pub(crate) fn host_connection(&mut self) -> crate::Result<&mut sqlx::SqliteConnection> {
        if self.lease.state != SqliteWriteLeaseState::Owned {
            return Err(sqlx::Error::Protocol(
                "the SQLite write transaction is not open: an earlier statement could not take \
                 the write lock"
                    .into(),
            ));
        }
        if self.lock == OwnedWriteLock::Pending {
            self.lock = OwnedWriteLock::Host;
            // The host's statements take the lock when SQLite decides.
            if let Some(timing) = &self.timing {
                timing.lock_untimed();
            }
        }
        Ok(self.lease.connection_mut())
    }

    #[inline(never)]
    pub(crate) fn commit_boxed(self) -> futures::future::BoxFuture<'static, crate::Result<()>> {
        Box::pin(self.commit())
    }

    #[inline(never)]
    pub(crate) fn rollback_boxed(self) -> futures::future::BoxFuture<'static, crate::Result<()>> {
        Box::pin(self.rollback())
    }

    /// Commit, and return the connection to the pool before this completes.
    pub(crate) async fn commit(mut self) -> crate::Result<()> {
        use sqlx::TransactionManager as _;

        if self.lease.state != SqliteWriteLeaseState::Owned {
            // Every statement failed to take the lock, so there is nothing to commit.
            self.lease.close_uncertain().await;
            return Ok(());
        }
        let committed =
            sqlx::sqlite::SqliteTransactionManager::commit(self.lease.connection_mut()).await;
        self.lease.finish(committed.is_ok()).await;
        committed
    }

    /// Roll back before returning. SQLite may already have ended the transaction itself, for
    /// example after `RAISE(ROLLBACK)`; that also counts as rolled back.
    pub(crate) async fn rollback(mut self) -> crate::Result<()> {
        use sqlx::TransactionManager as _;

        if self.lease.state != SqliteWriteLeaseState::Owned {
            self.lease.close_uncertain().await;
            return Ok(());
        }
        let rolled_back =
            sqlx::sqlite::SqliteTransactionManager::rollback(self.lease.connection_mut()).await;
        if self.lease.finish(rolled_back.is_ok()).await {
            Ok(())
        } else {
            rolled_back
        }
    }
}

/// Backend-neutral owner of a standalone write's leased transaction. Only SQLite constructs one;
/// see `WriteBackend::begin_leased_write`.
#[doc(hidden)]
pub struct BackendOwnedWrite {
    #[cfg(feature = "sqlite")]
    pub(crate) sqlite: SqliteOwnedWrite,
}

impl BackendOwnedWrite {
    /// Start timing the write lock for a transaction observer, and return
    /// the live clock its probe reads.
    pub(crate) fn observe_lock(&mut self) -> Option<crate::db::LeaseLockClock> {
        #[cfg(feature = "sqlite")]
        return Some(self.sqlite.observe_lock());
        #[cfg(not(feature = "sqlite"))]
        None
    }

    /// The raw connection for host statements, as its driver's own type.
    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    pub(crate) fn host_connection(&mut self) -> crate::Result<&mut dyn std::any::Any> {
        #[cfg(feature = "sqlite")]
        return Ok(self.sqlite.host_connection()?);
        #[cfg(not(feature = "sqlite"))]
        Err(leased_write_unsupported())
    }

    pub(crate) async fn commit(self) -> crate::Result<()> {
        #[cfg(feature = "sqlite")]
        return self.sqlite.commit_boxed().await;
        #[cfg(not(feature = "sqlite"))]
        Err(leased_write_unsupported())
    }

    pub(crate) async fn rollback(self) -> crate::Result<()> {
        #[cfg(feature = "sqlite")]
        return self.sqlite.rollback_boxed().await;
        #[cfg(not(feature = "sqlite"))]
        Err(leased_write_unsupported())
    }
}

/// A backend that begins no leased writes was handed one.
pub(crate) fn leased_write_unsupported() -> sqlx::Error {
    sqlx::Error::Protocol("this backend does not run leased write transactions".into())
}

/// Backend-neutral handle that optionally owns a [`SqliteWriteLease`] across a borrowed
/// `WriteBackend::Transaction`. Non-SQLite backends hold `None`.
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
            lease.finish_boxed(clean).await;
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
