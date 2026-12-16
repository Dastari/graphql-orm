//! Host-registered observation of ORM-managed transaction lifecycles.
//!
//! A [`TransactionObserver`] installed on a [`Database`](super::Database)
//! receives one [`TransactionObservation`] when each write transaction that
//! the ORM begins on that handle ends: how long it waited to open and take
//! its write lock, how long it then held the transaction, how it ended, and
//! the host's label for the operation that ran it. Observations carry no SQL,
//! values, table names or driver text.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::graphql::errors::InternalErrorCause;
use crate::graphql::orm::TransactionMode;

/// How an observed transaction ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TransactionOutcome {
    /// The commit succeeded.
    Committed,
    /// The commit was sent and failed. The server may or may not have kept
    /// the write.
    CommitFailed,
    /// The transaction was rolled back explicitly.
    RolledBack,
    /// The rollback failed. Nothing was committed; the connection is settled
    /// or discarded.
    RollbackFailed,
    /// The transaction could not be opened, or could not take its write lock
    /// when it opened. Nothing ran.
    BeginFailed,
    /// The transaction was dropped without a commit or explicit rollback:
    /// its caller's future was cancelled, its setup failed, or a failed
    /// standalone write on PostgreSQL or SQL Server was abandoned. Dropping it
    /// rolls it back.
    Dropped,
}

impl TransactionOutcome {
    /// Stable lower-case name, suitable for a log field.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Committed => "committed",
            Self::CommitFailed => "commit_failed",
            Self::RolledBack => "rolled_back",
            Self::RollbackFailed => "rollback_failed",
            Self::BeginFailed => "begin_failed",
            Self::Dropped => "dropped",
        }
    }
}

impl std::fmt::Display for TransactionOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The lifecycle timing of one ended ORM-managed write transaction.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct TransactionObservation {
    /// The isolation intent the transaction was begun with.
    pub mode: TransactionMode,
    /// Time spent opening the transaction and taking its write lock,
    /// including waiting for a pooled connection.
    ///
    /// On SQLite this is the wait for `BEGIN IMMEDIATE`: when the transaction
    /// begins (`StateMachine`), or at the first statement of a standalone
    /// generated or repository write, which takes the lock there. A deferred
    /// SQLite `BEGIN` of [`Database::transaction`](super::Database::transaction)
    /// in `Default` mode takes no lock, and a lock its statements wait for
    /// later counts towards [`Self::hold_duration`]. On PostgreSQL and SQL
    /// Server, whose `BEGIN` takes no lock, it is the time to open the
    /// transaction.
    pub lock_wait: Duration,
    /// Time from when the transaction held its write lock (or, where the ORM
    /// cannot see the lock, from when it opened) until its commit or rollback
    /// returned, or until it was dropped. `None` when it never held the lock:
    /// it failed to begin, or a SQLite write never obtained the lock.
    pub hold_duration: Option<Duration>,
    /// How the transaction ended.
    pub outcome: TransactionOutcome,
    /// The non-sensitive class of the failure, for
    /// [`TransactionOutcome::BeginFailed`], [`TransactionOutcome::CommitFailed`]
    /// and [`TransactionOutcome::RollbackFailed`].
    pub cause: Option<InternalErrorCause>,
    /// The host's label for the operation that began the transaction: the
    /// innermost [`with_transaction_operation`] scope, or the root field a
    /// [`TransactionOperationLabels`] extension recorded.
    pub operation: Option<Arc<str>>,
}

/// Receives the lifecycle timing of ORM-managed write transactions.
///
/// Install one with
/// [`DatabaseBuilder::transaction_observer`](super::DatabaseBuilder::transaction_observer)
/// or [`Database::with_transaction_observer`](super::Database::with_transaction_observer).
/// It covers the transactions of generated GraphQL mutations, repository
/// writes, [`Database::transaction`](super::Database::transaction) and
/// [`Database::retention_transaction`](super::Database::retention_transaction).
/// Read snapshots, migrations, backup and restore are not observed.
///
/// The ORM calls it inline when the transaction ends, after the commit or
/// rollback returned and before post-commit work runs, so it must be fast
/// and must not block: record or hand the observation off. It is never
/// awaited. A panic in it is caught and logged on the
/// `graphql_orm::transaction` target and never changes the transaction's
/// result. Any `Fn(&TransactionObservation) + Send + Sync` closure is an
/// observer.
pub trait TransactionObserver: Send + Sync {
    /// Called once when an observed transaction ends.
    fn on_transaction_end(&self, observation: &TransactionObservation);
}

impl<F> TransactionObserver for F
where
    F: Fn(&TransactionObservation) + Send + Sync,
{
    fn on_transaction_end(&self, observation: &TransactionObservation) {
        self(observation)
    }
}

tokio::task_local! {
    static TRANSACTION_OPERATION: Arc<str>;
}

/// Run `future` with `operation` as the label of every ORM-managed
/// transaction it begins, for a [`TransactionObserver`].
///
/// The innermost scope wins. A transaction keeps the label it had when it
/// began, even when its commit finishes on another task. Work the future
/// spawns onto other tasks is outside the scope. The label is host-chosen:
/// keep it to a bounded name, such as the operation or job kind, and never
/// put user input or values in it.
pub async fn with_transaction_operation<F>(operation: impl Into<Arc<str>>, future: F) -> F::Output
where
    F: std::future::Future,
{
    TRANSACTION_OPERATION.scope(operation.into(), future).await
}

/// The label of the innermost [`with_transaction_operation`] scope, if any.
pub fn current_transaction_operation() -> Option<Arc<str>> {
    TRANSACTION_OPERATION.try_with(Arc::clone).ok()
}

/// A GraphQL schema extension that labels the transactions of each root
/// field with the field's name, for a [`TransactionObserver`].
///
/// Install it with `schema_builder(db).extension(TransactionOperationLabels)`.
/// A generated `createWidget` mutation's transaction is then observed with
/// the operation `createWidget`. It labels with the schema's field name, never
/// an alias or argument, and adds a task-local scope around each root field.
#[derive(Clone, Copy, Debug, Default)]
pub struct TransactionOperationLabels;

impl async_graphql::extensions::ExtensionFactory for TransactionOperationLabels {
    fn create(&self) -> Arc<dyn async_graphql::extensions::Extension> {
        Arc::new(*self)
    }
}

#[async_graphql::async_trait::async_trait]
impl async_graphql::extensions::Extension for TransactionOperationLabels {
    async fn resolve(
        &self,
        ctx: &async_graphql::extensions::ExtensionContext<'_>,
        info: async_graphql::extensions::ResolveInfo<'_>,
        next: async_graphql::extensions::NextResolve<'_>,
    ) -> async_graphql::ServerResult<Option<async_graphql::Value>> {
        if info.path_node.parent.is_some() {
            return next.run(ctx, info).await;
        }
        let operation: Arc<str> = Arc::from(info.name);
        TRANSACTION_OPERATION
            .scope(operation, next.run(ctx, info))
            .await
    }
}

/// The SQLite write lock as a leased write saw it, for its observation.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct LeaseLockTiming {
    /// Time spent in `BEGIN IMMEDIATE`, over every attempt.
    pub(crate) wait: Duration,
    /// When the last successful `BEGIN IMMEDIATE` returned.
    pub(crate) locked_at: Option<Instant>,
    /// Whether the open transaction holds a lock the ORM did not time: it was
    /// begun immediately, or the host ran its own statements first.
    pub(crate) untimed_lock: bool,
}

/// Starts timing a transaction begin when an observer is installed.
pub(crate) struct ProbeClock {
    started: Option<(Arc<dyn TransactionObserver>, Instant)>,
}

impl ProbeClock {
    pub(crate) fn start(observer: Option<&Arc<dyn TransactionObserver>>) -> Self {
        Self {
            started: observer.map(|observer| (observer.clone(), Instant::now())),
        }
    }

    /// The transaction opened: start observing it.
    pub(crate) fn opened(self, mode: TransactionMode) -> Option<TransactionProbe> {
        let (observer, started) = self.started?;
        let now = Instant::now();
        Some(TransactionProbe {
            observer,
            mode,
            operation: current_transaction_operation(),
            lock_wait: now.duration_since(started),
            opened_at: now,
            lease: None,
            finished: false,
        })
    }

    /// Observe the result of opening a transaction.
    pub(crate) fn observe<T>(
        self,
        mode: TransactionMode,
        opened: crate::Result<T>,
    ) -> crate::Result<(T, Option<TransactionProbe>)> {
        match opened {
            Ok(transaction) => Ok((transaction, self.opened(mode))),
            Err(error) => {
                self.failed(mode, &error);
                Err(error)
            }
        }
    }

    /// The transaction could not be opened.
    pub(crate) fn failed(self, mode: TransactionMode, error: &sqlx::Error) {
        if let Some((observer, started)) = self.started {
            notify(
                &*observer,
                &TransactionObservation {
                    mode,
                    lock_wait: started.elapsed(),
                    hold_duration: None,
                    outcome: TransactionOutcome::BeginFailed,
                    cause: Some(InternalErrorCause::of_sqlx(error)),
                    operation: current_transaction_operation(),
                },
            );
        }
    }
}

/// Observes one open transaction until it ends. Dropping an unfinished probe
/// reports [`TransactionOutcome::Dropped`].
pub(crate) struct TransactionProbe {
    observer: Arc<dyn TransactionObserver>,
    mode: TransactionMode,
    operation: Option<Arc<str>>,
    lock_wait: Duration,
    opened_at: Instant,
    /// The leased SQLite write's lock timing, when it has one.
    lease: Option<LeaseLockTiming>,
    finished: bool,
}

impl TransactionProbe {
    /// Record the latest lock timing of a leased SQLite write.
    pub(crate) fn sync_lease(&mut self, timing: LeaseLockTiming) {
        self.lease = Some(timing);
    }

    /// Report the end of the transaction.
    pub(crate) fn finish(mut self, outcome: TransactionOutcome, error: Option<&sqlx::Error>) {
        self.report(outcome, error.map(InternalErrorCause::of_sqlx));
    }

    /// Report the end of the transaction by its result.
    pub(crate) fn finish_with(
        self,
        result: &crate::Result<()>,
        success: TransactionOutcome,
        failure: TransactionOutcome,
    ) {
        match result {
            Ok(()) => self.finish(success, None),
            Err(error) => self.finish(failure, Some(error)),
        }
    }

    fn report(&mut self, outcome: TransactionOutcome, cause: Option<InternalErrorCause>) {
        if std::mem::replace(&mut self.finished, true) {
            return;
        }
        let (lock_wait, held_since) = match self.lease {
            None => (self.lock_wait, Some(self.opened_at)),
            Some(lease) => (
                self.lock_wait + lease.wait,
                lease
                    .locked_at
                    .or(lease.untimed_lock.then_some(self.opened_at)),
            ),
        };
        notify(
            &*self.observer,
            &TransactionObservation {
                mode: self.mode,
                lock_wait,
                hold_duration: held_since.map(|since| since.elapsed()),
                outcome,
                cause,
                operation: self.operation.take(),
            },
        );
    }
}

impl Drop for TransactionProbe {
    fn drop(&mut self) {
        self.report(TransactionOutcome::Dropped, None);
    }
}

fn notify(observer: &dyn TransactionObserver, observation: &TransactionObservation) {
    let call = std::panic::AssertUnwindSafe(|| observer.on_transaction_end(observation));
    if std::panic::catch_unwind(call).is_err() {
        tracing::warn!(
            target: "graphql_orm::transaction",
            outcome = observation.outcome.as_str(),
            "graphql-orm transaction observer panicked; the transaction is unaffected"
        );
    }
}
