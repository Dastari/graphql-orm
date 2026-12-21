use super::super::query::{DatabaseEntity, Entity, EntityQuery, FromSqlRow};
use super::super::{DefaultWriteBackend, OrmBackend, WriteBackend};
use super::auth_context::DbAuthContext;
use super::helpers::{
    REDACTED_EVENT_VALUE, entity_has_sensitive_fields, entity_has_sensitive_primary_key,
    filter_sort_key_shadow_changes, has_sort_key_shadow_changes, redact_mutation_changes,
};
use super::mutation_query::ReadScope;
use super::mutation_types::{MutationEvent, MutationLimit, TransactionMode};
use super::policies::{EntityAccessSurface, PostImageReader};
use super::policy_handle::TransactionPolicyHandle;
use super::sql_value::SqlValue;
#[cfg(feature = "_mssql")]
use crate::db::mssql::commit_gate::{CommitGate, CommitPermit};
use crate::graphql::auth::{AuthExt, AuthSubject};

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
trait DeferredEventEmitter<B: OrmBackend>: Send {
    fn requires_commit(&self) -> bool;
    fn emit(self: Box<Self>, db: &crate::db::Database<B>);
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
trait PostCommitActionRunner<B: OrmBackend>: Send {
    fn run(
        self: Box<Self>,
        db: crate::db::Database<B>,
    ) -> futures::future::BoxFuture<'static, Result<(), String>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
struct DeferredEvent<T, B: OrmBackend, const COMMIT_ONLY: bool>
where
    T: Clone + Send + Sync + 'static,
{
    event: T,
    publish: fn(&crate::db::Database<B>, T),
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl<T, B, const COMMIT_ONLY: bool> DeferredEventEmitter<B> for DeferredEvent<T, B, COMMIT_ONLY>
where
    B: OrmBackend,
    T: Clone + Send + Sync + 'static,
{
    fn requires_commit(&self) -> bool {
        COMMIT_ONLY
    }

    fn emit(self: Box<Self>, db: &crate::db::Database<B>) {
        (self.publish)(db, self.event);
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
struct DeferredAction<F> {
    action: Option<F>,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl<F, Fut, E, B> PostCommitActionRunner<B> for DeferredAction<F>
where
    B: OrmBackend,
    F: FnOnce(crate::db::Database<B>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<(), E>> + Send + 'static,
    E: std::fmt::Display + Send + 'static,
{
    fn run(
        mut self: Box<Self>,
        db: crate::db::Database<B>,
    ) -> futures::future::BoxFuture<'static, Result<(), String>> {
        let action = self
            .action
            .take()
            .expect("deferred post-commit action was already taken");
        Box::pin(async move { action(db).await.map_err(|error| error.to_string()) })
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(crate) struct PostCommit<B: WriteBackend> {
    events: Vec<Box<dyn DeferredEventEmitter<B>>>,
    actions: Vec<Box<dyn PostCommitActionRunner<B>>>,
}

/// Why [`MutationContext::commit_only`] failed: before `COMMIT` was sent, or
/// in the commit itself, whose outcome the server cannot know.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(crate) enum CommitOnlyError {
    /// The commit was refused and the transaction rolled back; nothing was
    /// committed.
    BeforeCommit(sqlx::Error),
    /// The host gate refused submission and rollback succeeded.
    #[cfg(feature = "_mssql")]
    GateRefused(crate::graphql::errors::OrmPublicError),
    /// `COMMIT` was sent and failed.
    Commit(sqlx::Error),
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl CommitOnlyError {
    /// The transaction error for this failure. Only a failed `COMMIT` has an
    /// unknown outcome.
    pub(crate) fn classify<B: super::super::TransactionBackend>(self) -> super::TransactionError {
        match self {
            #[cfg(feature = "_mssql")]
            Self::GateRefused(error) => super::TransactionError::Rejected(error),
            Self::BeforeCommit(error) => crate::db::classify_transaction_error::<B>(error),
            Self::Commit(error) => crate::db::classify_commit_error::<B>(error),
        }
    }

    pub(crate) fn into_inner(self) -> sqlx::Error {
        match self {
            #[cfg(feature = "_mssql")]
            Self::GateRefused(error) => crate::graphql::errors::sqlx_error_from_public(error),
            Self::BeforeCommit(error) | Self::Commit(error) => error,
        }
    }
}

/// Typed values scoped to one transaction; see
/// [`MutationContext::insert_extension`]. Allocates nothing until a value is
/// attached.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#[derive(Default)]
struct TransactionExtensions(
    // One pointer wide: a `MutationContext` is stored in every generated
    // write's future.
    #[allow(clippy::box_collection)]
    Option<Box<std::collections::HashMap<std::any::TypeId, Box<dyn std::any::Any + Send + Sync>>>>,
);

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl TransactionExtensions {
    fn get_or_insert_default<T: Default + Send + Sync + 'static>(&mut self) -> &mut T {
        self.0
            .get_or_insert_with(Default::default)
            .entry(std::any::TypeId::of::<T>())
            .or_insert_with(|| Box::new(T::default()))
            .downcast_mut::<T>()
            .expect("transaction extensions are stored under their own type IDs")
    }

    fn insert<T: Send + Sync + 'static>(&mut self, value: T) -> Option<T> {
        self.0
            .get_or_insert_with(Default::default)
            .insert(std::any::TypeId::of::<T>(), Box::new(value))
            .and_then(|previous| previous.downcast::<T>().ok())
            .map(|previous| *previous)
    }

    fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.0
            .as_ref()?
            .get(&std::any::TypeId::of::<T>())?
            .downcast_ref::<T>()
    }

    fn remove<T: Send + Sync + 'static>(&mut self) -> Option<T> {
        self.0
            .as_mut()?
            .remove(&std::any::TypeId::of::<T>())
            .and_then(|value| value.downcast::<T>().ok())
            .map(|value| *value)
    }
}

/// A mutation's typed transient input, stored apart from host-set
/// transaction extensions so request data never reads as one.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
struct TransientMutationInput<T>(T);

/// Whether the running generated write may be, or was, acknowledged without
/// writing; see [`MutationContext::acknowledge_without_write`] and
/// [`MutationContext::acknowledge_create_without_write`].
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
enum WriteAcknowledgement {
    /// The upsert `Before` hook running at this hook depth may acknowledge.
    Armed(usize),
    Acknowledged,
    /// The `Before` hook of a generated create of the entity `row`, running
    /// at hook depth `depth`, may acknowledge with that entity's key.
    ArmedCreate {
        depth: usize,
        row: std::any::TypeId,
    },
    /// The create was acknowledged with this key of the armed entity.
    AcknowledgedCreate(Box<dyn std::any::Any + Send + Sync>),
}

/// The acknowledgement state an enclosing generated write restores.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#[doc(hidden)]
pub struct __WriteAcknowledgementScope(Option<WriteAcknowledgement>);

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#[derive(Default)]
struct CommitOnlyEventKeys(
    std::collections::HashSet<(std::any::TypeId, crate::graphql::loaders::RelationKey)>,
);

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#[derive(Default)]
struct HoldEventsUntilCommit;

/// The commit receipt shared by the relation transitions this transaction
/// issued.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
struct RelationTransitionReceipt(super::CommitReceipt);

/// One source row's relation in this transaction: the tuple it had before the
/// transaction first wrote it, the tuple the latest write left, and the
/// supersession flag of the transition queued for it, if any.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
struct RelationTransitionSlot {
    origin: Option<Vec<SqlValue>>,
    latest: Option<Option<Vec<SqlValue>>>,
    pending: Option<super::Supersession>,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl RelationTransitionSlot {
    fn supersede_pending(&mut self) {
        if let Some(pending) = self.pending.take() {
            pending.supersede();
        }
    }
}

/// Relation transition state of this transaction (#255).
///
/// Writes record each source row's relation tuples before their `After`
/// hooks run, so a write nested in a hook sees the transaction's true origin
/// and the outer write sees the nested write's post-image. Queueing a
/// transition supersedes the one queued earlier for the same relation, so
/// only the net transition can be released.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#[derive(Default)]
struct RelationTransitionState {
    /// Source rows this transaction created or deleted. They never report a
    /// former target.
    settled: std::collections::HashSet<(&'static str, String)>,
    /// Per source row, its relations' slots.
    #[allow(clippy::type_complexity)]
    slots: std::collections::HashMap<
        (&'static str, String),
        std::collections::HashMap<&'static str, RelationTransitionSlot>,
    >,
    /// The supersession flag of the transition being queued now. Events
    /// queued meanwhile are dropped with it.
    active: Option<super::Supersession>,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl RelationTransitionState {
    fn settle(&mut self, source_entity: &'static str, id: String) {
        let source = (source_entity, id);
        if let Some(slots) = self.slots.remove(&source) {
            for mut slot in slots.into_values() {
                slot.supersede_pending();
            }
        }
        self.settled.insert(source);
    }
}

/// An event queued with a relation transition, dropped when a later write
/// supersedes that transition.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
struct SupersedableEvent<B: OrmBackend> {
    supersession: super::Supersession,
    event: Box<dyn DeferredEventEmitter<B>>,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl<B: OrmBackend> DeferredEventEmitter<B> for SupersedableEvent<B> {
    fn requires_commit(&self) -> bool {
        self.event.requires_commit()
    }

    fn emit(self: Box<Self>, db: &crate::db::Database<B>) {
        if !self.supersession.superseded() {
            self.event.emit(db);
        }
    }
}

/// Seals this transaction's relation transition receipt. Queued before every
/// transition witness and emitted only after a successful commit.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
struct SealOnCommit(super::CommitReceipt);

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl<B: OrmBackend> DeferredEventEmitter<B> for SealOnCommit {
    fn requires_commit(&self) -> bool {
        true
    }

    fn emit(self: Box<Self>, _db: &crate::db::Database<B>) {
        self.0.seal();
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(in super::super) enum WriteTransaction<'tx, B: WriteBackend> {
    Borrowed(B::Transaction<'tx>),
    Owned(B::Transaction<'static>),
    /// A transaction that owns its connection lease; see `WriteBackend::begin_leased_write`.
    Leased(super::super::sqlite_write_lease::BackendOwnedWrite),
}

/// How the statements of a standalone write ended when none of them failed.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(crate) enum WriteEnd<T> {
    Commit(T),
    /// Nothing is to be kept, for example because the target row does not exist.
    Rollback(T),
}

/// Whether an owned commit's driver has left its caller, and the bound its
/// deferred actions then share with the database's other detached writes.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
struct DetachGate {
    detached: std::sync::atomic::AtomicBool,
    writes: std::sync::Arc<crate::db::DetachedWrites>,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl DetachGate {
    fn is_detached(&self) -> bool {
        self.detached.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Drive an owned commit on the caller's task while it is waiting. If the
/// caller drops an in-flight commit, keep polling the same driver future and
/// its dispatch work on the runtime that was polling it, counted by the
/// database's detached writes. Outside a Tokio runtime nothing can take the
/// work over, so it is driven inline and ends with its caller.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
async fn finish_on_cancellation<F>(gate: std::sync::Arc<DetachGate>, future: F) -> crate::Result<()>
where
    F: std::future::Future<Output = crate::Result<()>> + Send + 'static,
{
    struct InFlight<F: std::future::Future<Output = crate::Result<()>> + Send + 'static> {
        future: Option<std::pin::Pin<Box<F>>>,
        runtime: tokio::runtime::Handle,
        gate: std::sync::Arc<DetachGate>,
    }

    impl<F: std::future::Future<Output = crate::Result<()>> + Send + 'static> Drop for InFlight<F> {
        fn drop(&mut self) {
            if let Some(future) = self.future.take() {
                use tracing::Instrument as _;
                self.gate
                    .detached
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                let tracked = self.gate.writes.track();
                let task = async move {
                    let _tracked = tracked;
                    // Only the commit itself returns an error here: dispatch
                    // failures are reported as they happen. Nobody is left to
                    // receive it, so record it.
                    if let Err(error) = future.await {
                        tracing::error!(
                            target: "graphql_orm::post_commit",
                            error = %error,
                            "graphql-orm detached write commit was not acknowledged. Queued events and deferred actions were not dispatched"
                        );
                    }
                };
                drop(self.runtime.spawn(task.in_current_span()));
            }
        }
    }

    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return future.await;
    };
    let mut in_flight = InFlight {
        future: Some(Box::pin(future)),
        runtime,
        gate,
    };
    std::future::poll_fn(|cx| {
        // Leave the guard empty during poll so an unwinding callback is
        // never restarted on another task. Restore it only when pending.
        let mut future = in_flight
            .future
            .take()
            .expect("commit polled after completion");
        let result = future.as_mut().poll(cx);
        if result.is_pending() {
            in_flight.future = Some(future);
        }
        result
    })
    .await
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// A pinned write transaction together with the work queued to run when it ends.
///
/// Generated mutations, repository helpers and [`Database::transaction`](crate::db::Database::transaction)
/// callbacks run their statements on one `MutationContext`. Events queued with
/// [`queue_event`](Self::queue_event) and actions registered with [`defer`](Self::defer) run only
/// after a successful [`commit_and_emit`](Self::commit_and_emit); a rollback drops them. Typed
/// values attached by the code that began the transaction live in its extensions and end
/// with the transaction.
///
/// A context that was begun in a read-snapshot mode refuses writes and raw SQL.
pub struct MutationContext<'tx, B: WriteBackend = DefaultWriteBackend> {
    /// Identifies this transaction; never reused.
    pub(super) identity: u64,
    /// The generated write invocation whose root admission began this
    /// transaction, if one did.
    pub(super) write_invocation: Option<std::sync::Arc<super::super::write_pipeline::Invocation>>,
    pub(super) db: &'tx crate::db::Database<B>,
    pub(in super::super) tx: WriteTransaction<'tx, B>,
    pub(super) mode: TransactionMode,
    pub(crate) runtime_state:
        std::sync::Arc<super::super::runtime_transaction::RuntimeTransactionState>,
    deferred_events: Vec<Box<dyn DeferredEventEmitter<B>>>,
    deferred_actions: Vec<Box<dyn PostCommitActionRunner<B>>>,
    pub(super) hook_depth: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// The handle policies see while a [`Self::with_system_access`] scope is open.
    scoped_db: Option<Box<crate::db::Database<B>>>,
    /// The originating request of the mutation hook that is running, when a
    /// generated GraphQL mutation invoked it on a database that propagates
    /// request authority. It lives on the transaction, never on a `Database`.
    pub(super) hook_request: Option<std::sync::Arc<crate::graphql::auth::HookRequestAuthority>>,
    /// Typed values attached by the code that began this transaction.
    extensions: TransactionExtensions,
    /// Tables whose PostgreSQL change journal recorder this transaction has verified.
    #[cfg_attr(
        not(all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql")))),
        allow(dead_code)
    )]
    pub(crate) change_journal_verified_tables: Vec<&'static str>,
    /// Reports this transaction's timing to the database's transaction
    /// observer, when one is installed.
    probe: Option<crate::db::TransactionProbe>,
}

// Carry the concrete driver's readiness check across the generic commit
// path without adding a capability to the public WriteBackend trait.
#[cfg(feature = "_mssql")]
struct RegisteredGate<B: WriteBackend> {
    check: fn(&WriteTransaction<'_, B>) -> crate::Result<()>,
    gate: CommitGate,
}

#[cfg(feature = "_mssql")]
impl MutationContext<'_, super::super::MssqlBackend> {
    /// Install one synchronous, transaction-local SQL Server commit gate.
    ///
    /// Register before staging events. Registration holds all queued and
    /// subsequent events until commit, including explicit drains. It cannot
    /// recall events already published. Only the transaction owner may register.
    ///
    /// After the callback succeeds and extensions have dropped, the ORM calls
    /// `decide` once immediately before handing commit to the backend. Returning
    /// `None` prevents submission and requests rollback. Returning `Some(permit)`
    /// admits the commit without an intervening await. Physical transmission
    /// can happen later. Both the decision and permit destructor must
    /// be bounded, nonblocking and free of I/O. Never issue transaction-control
    /// SQL independently of the ORM.
    ///
    /// The driver future owns the permit through completion or disposal.
    /// Cancelling an inline [transaction](crate::db::Database::transaction)
    /// after admission leaves an unknown outcome. An owned write may finish
    /// on its runtime after cancellation. Keep the returned watch to distinguish
    /// these cases. Never retry solely because the caller was cancelled.
    ///
    /// # Errors
    ///
    /// Returns a conflict for a duplicate gate, a mutation hook or a read
    /// snapshot. A duplicate does not replace the original gate.
    pub fn set_mssql_commit_gate<P: Send + 'static>(
        &mut self,
        decide: impl FnOnce() -> Option<P> + Send + Sync + 'static,
    ) -> Result<crate::db::mssql::MssqlCommitWatch, crate::graphql::errors::OrmPublicError> {
        use crate::graphql::errors::{OrmErrorCode, OrmPublicError};
        self.require_transaction_owner()?;
        if self.mode == TransactionMode::ReadSnapshot
            || self
                .extensions
                .get::<RegisteredGate<super::super::MssqlBackend>>()
                .is_some()
        {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        let (gate, watch) = CommitGate::new(decide);
        self.extensions
            .insert(RegisteredGate::<super::super::MssqlBackend> {
                gate,
                check: |tx| match tx {
                    WriteTransaction::Borrowed(tx) => tx.check_commit(),
                    WriteTransaction::Owned(tx) => tx.check_commit(),
                    WriteTransaction::Leased(_) => unreachable!("SQL Server has no SQLite lease"),
                },
            });
        self.__hold_events_until_commit();
        Ok(watch)
    }
}

#[cfg(feature = "sqlite")]
impl<'tx> MutationContext<'tx, super::super::SqliteBackend> {
    pub(crate) async fn begin_prepared_create(
        db: &'tx crate::db::Database<super::super::SqliteBackend>,
        no_wait: bool,
        preparation: Box<dyn std::any::Any + Send + Sync>,
    ) -> crate::Result<Self> {
        use super::super::sqlite_write_lease::{BackendOwnedWrite, SqliteOwnedWrite};

        super::super::ensure_sql_write_allowed()?;
        let mode = TransactionMode::StateMachine;
        let clock = db.transaction_probe_clock(mode);
        let opened = if no_wait {
            SqliteOwnedWrite::try_begin(db.pool(), Some(preparation)).await
        } else {
            SqliteOwnedWrite::begin(db.pool(), true, Some(preparation)).await
        };
        Self::from_leased_write(
            db,
            mode,
            clock,
            opened.map(|sqlite| BackendOwnedWrite { sqlite }),
        )
    }

    /// Borrow this standalone SQLite create's private preparation in its
    /// before or after hook. Returns `None` in nested hooks, for other writes
    /// and for a different type. The transaction owns the value through
    /// commit or rollback, including worker cleanup after cancellation.
    pub fn create_preparation<T: 'static>(&self) -> Option<&T> {
        if self.hook_depth.load(std::sync::atomic::Ordering::Relaxed) != 1 {
            return None;
        }
        match &self.tx {
            WriteTransaction::Leased(tx) => tx.sqlite.create_preparation(),
            _ => None,
        }
    }
}

/// Whether a statement run through [`MutationContext::execute`] changed rows.
///
/// Savepoint and session statements change no rows. A data-modifying
/// statement changed rows when its affected-row count is nonzero, which every
/// backend reports exactly for its own `INSERT`, `UPDATE`, `DELETE` and
/// `MERGE`. SQLite reports a stale count for any other statement, so those
/// (for example a SQL Server `SELECT ... INTO` batch, or host SQL) count as
/// writes.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(super) fn statement_changed_rows(sql: &str, rows_affected: u64) -> bool {
    let keyword = sql
        .trim_start()
        .split(|c: char| c.is_whitespace())
        .next()
        .unwrap_or("");
    let is = |keywords: &[&str]| {
        keywords
            .iter()
            .any(|candidate| keyword.eq_ignore_ascii_case(candidate))
    };
    if is(&[
        "SAVEPOINT",
        "RELEASE",
        "ROLLBACK",
        "SAVE",
        "BEGIN",
        "COMMIT",
        "SET",
    ]) {
        false
    } else if is(&["INSERT", "UPDATE", "DELETE", "MERGE", "REPLACE"]) {
        rows_affected > 0
    } else {
        true
    }
}

/// Tracks one generated write operation on a [`MutationContext`].
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#[doc(hidden)]
pub struct WriteTracker {
    state: std::sync::Arc<super::super::runtime_transaction::RuntimeTransactionState>,
    start: usize,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl WriteTracker {
    /// Poison the transaction when the operation failed after changing rows.
    pub fn finish<T, E>(self, result: &Result<T, E>) {
        if result.is_err() && self.state.writes() != self.start {
            self.state.poison();
        }
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl<'tx, B> MutationContext<'tx, B>
where
    B: WriteBackend,
{
    /// Construct a context from a backend-owned transaction.
    #[doc(hidden)]
    pub fn new(db: &'tx crate::db::Database<B>, tx: B::Transaction<'tx>) -> Self {
        Self::new_with_mode(db, tx, TransactionMode::Default)
    }

    /// Construct a context with the backend-owned transaction's isolation
    /// intent.
    #[doc(hidden)]
    pub fn new_with_mode(
        db: &'tx crate::db::Database<B>,
        tx: B::Transaction<'tx>,
        mode: TransactionMode,
    ) -> Self {
        Self::with_write_transaction(db, WriteTransaction::Borrowed(tx), mode)
    }

    fn with_write_transaction(
        db: &'tx crate::db::Database<B>,
        tx: WriteTransaction<'tx, B>,
        mode: TransactionMode,
    ) -> Self {
        Self {
            identity: crate::db::fresh_identity(),
            write_invocation: None,
            db,
            tx,
            mode,
            runtime_state: Default::default(),
            deferred_events: Vec::new(),
            deferred_actions: Vec::new(),
            hook_depth: Default::default(),
            scoped_db: (mode == TransactionMode::ReadSnapshot)
                .then(|| Box::new(db.snapshot_policy_view())),
            hook_request: None,
            extensions: TransactionExtensions::default(),
            change_journal_verified_tables: Vec::new(),
            probe: None,
        }
    }

    /// Report this transaction to the database's transaction observer.
    pub(crate) fn with_probe(mut self, probe: Option<crate::db::TransactionProbe>) -> Self {
        self.probe = probe;
        self
    }

    /// Begin a driver-neutral transaction for generated repository code.
    #[doc(hidden)]
    pub async fn begin(
        db: &'tx crate::db::Database<B>,
        mode: TransactionMode,
    ) -> crate::Result<Self> {
        Self::begin_inner(db, mode, None, false, false).await
    }

    /// Begin a driver-neutral transaction and install its database-visible
    /// authorization context before any statement is executed.
    #[doc(hidden)]
    pub async fn begin_with_auth(
        db: &'tx crate::db::Database<B>,
        mode: TransactionMode,
        auth: Option<&DbAuthContext>,
    ) -> crate::Result<Self> {
        Self::begin_inner(db, mode, auth, true, false).await
    }

    pub(crate) async fn begin_generated(
        db: &'tx crate::db::Database<B>,
        mode: TransactionMode,
        auth: Option<&DbAuthContext>,
        sqlite_no_wait: bool,
    ) -> crate::Result<Self> {
        Self::begin_inner(db, mode, auth, true, sqlite_no_wait).await
    }

    async fn begin_inner(
        db: &'tx crate::db::Database<B>,
        mode: TransactionMode,
        auth: Option<&DbAuthContext>,
        apply_auth: bool,
        sqlite_no_wait: bool,
    ) -> crate::Result<Self> {
        async fn prepare<B: WriteBackend>(
            db: &crate::db::Database<B>,
            tx: &mut B::Transaction<'_>,
            auth: Option<&DbAuthContext>,
            apply_auth: bool,
        ) -> crate::Result<()> {
            if apply_auth {
                B::apply_auth_context_to_write_transaction(tx, auth).await?;
            }
            super::super::begin_change_journal_transaction(db, tx).await
        }

        mode.require_write()?;
        super::super::ensure_sql_write_allowed()?;
        let clock = db.transaction_probe_clock(mode);
        // A leased transaction has no session state to prepare: SQLite has neither a
        // database-visible auth context nor a journal setting.
        let leased = if sqlite_no_wait {
            B::try_begin_sqlite_mutation(db.pool())
        } else {
            None
        };
        if let Some(begin) = leased.or_else(|| B::begin_leased_write(db.pool(), mode)) {
            return Self::from_leased_write(db, mode, clock, begin.await);
        }
        let (tx, probe) = if let Some(begin) = B::begin_owned_write_transaction(db.pool(), mode) {
            let (mut tx, probe) = clock.observe(begin.await)?;
            // A failed preparation drops the probe with the transaction.
            prepare::<B>(db, &mut tx, auth, apply_auth).await?;
            (WriteTransaction::Owned(tx), probe)
        } else {
            let (mut tx, probe) =
                clock.observe(B::begin_write_transaction(db.pool(), mode).await)?;
            prepare::<B>(db, &mut tx, auth, apply_auth).await?;
            (WriteTransaction::Borrowed(tx), probe)
        };
        Ok(Self::with_write_transaction(db, tx, mode).with_probe(probe))
    }

    fn from_leased_write(
        db: &'tx crate::db::Database<B>,
        mode: TransactionMode,
        clock: crate::db::ProbeClock,
        opened: crate::Result<super::super::sqlite_write_lease::BackendOwnedWrite>,
    ) -> crate::Result<Self> {
        let (mut tx, mut probe) = clock.observe(opened)?;
        // The probe reads the lease's lock timing live, so a write
        // cancelled mid-statement is reported as it stood.
        if let Some(probe) = probe.as_mut()
            && let Some(lease) = tx.observe_lock()
        {
            probe.attach_lease(lease);
        }
        let tx = WriteTransaction::Leased(tx);
        Ok(Self::with_write_transaction(db, tx, mode).with_probe(probe))
    }

    /// Return the isolation intent used to create this pinned transaction.
    #[doc(hidden)]
    pub fn transaction_mode(&self) -> TransactionMode {
        self.mode
    }

    /// Reject an absent-key write decision unless the caller selected the
    /// portable state-machine isolation contract.
    #[doc(hidden)]
    pub fn require_state_machine(&self, operation: &'static str) -> crate::Result<()> {
        self.mode.require_write()?;
        if self.mode == TransactionMode::StateMachine {
            return Ok(());
        }
        Err(crate::graphql::errors::sqlx_error_from_public(
            crate::graphql::errors::OrmPublicError::new(
                crate::graphql::errors::OrmErrorCode::Conflict,
            )
            .with_internal(format!(
                "{operation} requires TransactionMode::StateMachine to fence an absent-key write decision"
            )),
        ))
    }

    /// Access the database handle in a write-capable transaction. Inside a
    /// [`Self::with_system_access`] scope it carries the scope's access label.
    ///
    /// A read snapshot refuses access because the pool could run SQL outside
    /// the pinned transaction. The refusal also causes the snapshot to fail.
    /// The originating mutation hook request is available through this
    /// context's operations.
    pub fn database(&self) -> crate::Result<&crate::db::Database<B>> {
        self.mode.require_write()?;
        Ok(self.policy_database())
    }

    pub(crate) fn policy_database(&self) -> &crate::db::Database<B> {
        match &self.scoped_db {
            Some(scoped) => scoped,
            None => self.db,
        }
    }

    pub(crate) fn validate_keyset_order(
        &self,
        order: &[super::super::KeysetOrderColumn],
    ) -> Result<(), crate::graphql::errors::OrmPublicError> {
        B::validate_keyset_order(self.db.pool(), order)
    }

    #[doc(hidden)]
    pub fn __keyset_pagination_config(&self) -> super::super::query::PaginationConfig {
        self.policy_database().pagination_config()
    }

    /// The policy checks of this transaction's own operations.
    ///
    /// The handle evaluates entity and row policies under this transaction's
    /// authority: the named access of [`Self::database`] and, while a
    /// mutation hook that a generated GraphQL mutation invoked is running on
    /// a database that propagates request authority, that request (outside a
    /// [`Self::with_system_access`] scope). It is not a `Database`: nothing
    /// can be written through it, it cannot be cloned, it borrows the
    /// transaction's lifetime so it cannot move into a spawned task, and it
    /// dereferences to a plain handle without the request or access to the
    /// pool in a read snapshot. For
    /// generated code only.
    #[doc(hidden)]
    pub fn __policy(&self) -> TransactionPolicyHandle<'tx, B> {
        TransactionPolicyHandle {
            db: self.policy_database().clone(),
            // A named scope replaces the originating request.
            hook_request: match self.scoped_db {
                Some(_) => None,
                None => self.hook_request.clone(),
            },
            _transaction: std::marker::PhantomData,
        }
    }

    /// Run `scope` with this transaction's writes and reads presenting a named
    /// [`SystemAccess`](crate::graphql::auth::SystemAccess) to policies.
    ///
    /// A mutation hook's nested writes reach entity, row and field policies
    /// without the originating request (`ctx = None`, the `Repository`
    /// surface), so a policy cannot tell them from any other in-process
    /// caller. Inside the scope, the handle those policies receive carries
    /// `access`: they read it with
    /// [`Database::system_access`](crate::db::Database::system_access), and
    /// repository field decisions receive it as
    /// `AccessContext::System`. The hook decides from the request it was given
    /// whether to open the scope, and the policy decides whether the named
    /// access may do the write. Nothing is granted by the label itself.
    ///
    /// The previous access is restored when `scope` completes. If the returned
    /// future is dropped before that, the transaction can no longer commit.
    pub async fn with_system_access<T, F>(
        &mut self,
        access: crate::graphql::auth::SystemAccess,
        scope: F,
    ) -> T
    where
        F: for<'a> FnOnce(&'a mut Self) -> futures::future::BoxFuture<'a, T>,
    {
        /// Poisons the transaction unless the scope ran to completion.
        struct Abandoned(
            std::sync::Arc<super::super::runtime_transaction::RuntimeTransactionState>,
            bool,
        );
        impl Drop for Abandoned {
            fn drop(&mut self) {
                if self.1 {
                    self.0.poison();
                }
            }
        }
        let scoped = Box::new(self.policy_database().clone().with_system_access(access));
        let previous = self.scoped_db.replace(scoped);
        let mut abandoned = Abandoned(self.runtime_state.clone(), true);
        let value = scope(self).await;
        abandoned.1 = false;
        self.scoped_db = previous;
        value
    }

    /// Attach a typed value to this transaction for its mutation hooks to
    /// read with [`Self::extension`], returning the value it replaces.
    ///
    /// The value belongs to this transaction only: it is dropped before the
    /// commit or rollback, and is never visible to deferred post-commit
    /// actions, queued events, other transactions, other handles or generated
    /// GraphQL resolvers. Only the code that began the transaction sets it,
    /// typically the callback of
    /// [`Database::transaction`](crate::db::Database::transaction).
    ///
    /// # Errors
    ///
    /// Refused with `CONFLICT` while a mutation hook is running: a hook reads
    /// extensions and cannot grant itself one.
    pub fn insert_extension<T>(
        &mut self,
        value: T,
    ) -> Result<Option<T>, crate::graphql::errors::OrmPublicError>
    where
        T: Send + Sync + 'static,
    {
        self.require_transaction_owner()?;
        Ok(self.extensions.insert(value))
    }

    /// The value of type `T` attached to this transaction, if any.
    pub fn extension<T>(&self) -> Option<&T>
    where
        T: Send + Sync + 'static,
    {
        self.extensions.get::<T>()
    }

    /// Remove and return the value of type `T` attached to this transaction.
    ///
    /// # Errors
    ///
    /// Refused with `CONFLICT` while a mutation hook is running.
    pub fn remove_extension<T>(
        &mut self,
    ) -> Result<Option<T>, crate::graphql::errors::OrmPublicError>
    where
        T: Send + Sync + 'static,
    {
        self.require_transaction_owner()?;
        Ok(self.extensions.remove::<T>())
    }

    /// The typed transient input of the mutation this transaction is running.
    ///
    /// A generated GraphQL mutation that declares
    /// `transient_input(type = "...")` stores its argument here before the
    /// input transform runs. Trusted code that owns the transaction can set
    /// one with [`Self::set_transient_input`], so the same hooks serve
    /// repository writes. The value is request data: it is never persisted,
    /// never part of a `Changed` event or the change journal, and is dropped
    /// with the transaction before the commit or rollback, so no deferred
    /// post-commit action or queued event sees it. It is kept apart from
    /// [`Self::extension`], which no request input can set.
    pub fn transient_input<T>(&self) -> Option<&T>
    where
        T: Send + Sync + 'static,
    {
        self.extensions
            .get::<TransientMutationInput<T>>()
            .map(|slot| &slot.0)
    }

    /// Attach a typed transient mutation input for this transaction's hooks
    /// and input transforms, returning the value it replaces.
    ///
    /// # Errors
    ///
    /// Refused with `CONFLICT` while a mutation hook is running.
    pub fn set_transient_input<T>(
        &mut self,
        value: T,
    ) -> Result<Option<T>, crate::graphql::errors::OrmPublicError>
    where
        T: Send + Sync + 'static,
    {
        self.require_transaction_owner()?;
        Ok(self
            .extensions
            .insert(TransientMutationInput(value))
            .map(|slot| slot.0))
    }

    /// Remove and return this transaction's transient input of type `T`.
    ///
    /// # Errors
    ///
    /// Refused with `CONFLICT` while a mutation hook is running.
    pub fn take_transient_input<T>(
        &mut self,
    ) -> Result<Option<T>, crate::graphql::errors::OrmPublicError>
    where
        T: Send + Sync + 'static,
    {
        self.require_transaction_owner()?;
        Ok(self
            .extensions
            .remove::<TransientMutationInput<T>>()
            .map(|slot| slot.0))
    }

    /// Whether the running `Before` hook may call
    /// [`Self::acknowledge_without_write`].
    pub fn can_acknowledge_without_write(&self) -> bool {
        matches!(
            self.extensions.get::<WriteAcknowledgement>(),
            Some(WriteAcknowledgement::Armed(depth))
                if *depth == self.hook_depth.load(std::sync::atomic::Ordering::Relaxed)
        )
    }

    /// Acknowledge the current request without writing: the generated
    /// mutation skips its statement, its `After` hook and its `Changed`
    /// event, commits whatever the hook itself wrote, and returns the locked
    /// existing row with no action.
    ///
    /// Only the `Before` hook of a generated GraphQL upsert whose entity
    /// declares `upsert_acknowledge = true` may call this, and only on the
    /// update branch, where a locked existing row is the answer. Use it to
    /// acknowledge an idempotent retry.
    ///
    /// # Errors
    ///
    /// Refused with `CONFLICT` everywhere else, including the insert branch,
    /// repository and transaction writes, other mutations, the `After` phase
    /// and the nested writes a hook makes. The refusal also marks the
    /// transaction refused: a hook that swallows the error cannot let the
    /// write through, because the commit then rolls back with `FORBIDDEN`. An
    /// acknowledgement is never silently replaced by a write.
    pub fn acknowledge_without_write(
        &mut self,
    ) -> Result<(), crate::graphql::errors::OrmPublicError> {
        if !self.can_acknowledge_without_write() {
            // A hook that ignores this error still cannot let the write
            // through: the transaction no longer commits.
            self.runtime_state.refuse_write();
            return Err(crate::graphql::errors::OrmPublicError::with_message(
                crate::graphql::errors::OrmErrorCode::Conflict,
                "this write cannot be acknowledged without writing",
            ));
        }
        self.extensions.insert(WriteAcknowledgement::Acknowledged);
        Ok(())
    }

    /// Whether the running `Before` hook may call
    /// [`Self::acknowledge_create_without_write`] for entity `E`.
    pub fn can_acknowledge_create_without_write<E>(&self) -> bool
    where
        E: super::super::CreateAcknowledge,
    {
        matches!(
            self.extensions.get::<WriteAcknowledgement>(),
            Some(WriteAcknowledgement::ArmedCreate { depth, row })
                if *depth == self.hook_depth.load(std::sync::atomic::Ordering::Relaxed)
                    && *row == std::any::TypeId::of::<E>()
        )
    }

    /// Acknowledge the current generated create without writing: an
    /// idempotent replay of an earlier create whose row has the key `key`.
    ///
    /// The generated mutation skips its `INSERT`, its post-image write check,
    /// its `After` hook, its `Changed` event and its `notify_with` handler,
    /// and commits whatever the hook itself wrote (for example an audit row).
    /// Before it commits, it reads the row with `key` in the same
    /// transaction; when no such row exists, the mutation rolls back and
    /// fails. After the commit it re-reads the row by `key` from the
    /// database under the entity's read policy, always, so the response
    /// releases only what the caller may read. The payload reports
    /// `replayed: true`.
    ///
    /// Only the `Before` hook of a generated GraphQL create whose entity
    /// declares `create_acknowledge = true` may call this, for that entity.
    /// Use it to acknowledge a retried request, for example one carrying an
    /// idempotency key in a `transient_input(on = "create")` that an
    /// idempotency table in the same transaction already records.
    ///
    /// # Errors
    ///
    /// Refused with `CONFLICT` everywhere else, including another entity's
    /// key, a second call, the `After` phase, updates, deletes, upserts,
    /// repository and transaction writes, and the nested writes a hook
    /// makes. The refusal also marks the transaction refused: a hook that
    /// swallows the error cannot let the write through, because the commit
    /// then rolls back with `FORBIDDEN`.
    pub fn acknowledge_create_without_write<E>(
        &mut self,
        key: <E as super::super::CreateAcknowledge>::Key,
    ) -> Result<(), crate::graphql::errors::OrmPublicError>
    where
        E: super::super::CreateAcknowledge,
    {
        if !self.can_acknowledge_create_without_write::<E>() {
            // A hook that ignores this error still cannot let the write
            // through: the transaction no longer commits.
            self.runtime_state.refuse_write();
            return Err(crate::graphql::errors::OrmPublicError::with_message(
                crate::graphql::errors::OrmErrorCode::Conflict,
                "this create cannot be acknowledged without writing",
            ));
        }
        self.extensions
            .insert(WriteAcknowledgement::AcknowledgedCreate(Box::new(key)));
        Ok(())
    }

    /// Let the next `Before` hook acknowledge this generated write.
    #[doc(hidden)]
    pub fn __arm_write_acknowledgement(&mut self) -> __WriteAcknowledgementScope {
        let depth = self.hook_depth.load(std::sync::atomic::Ordering::Relaxed) + 1;
        __WriteAcknowledgementScope(self.extensions.insert(WriteAcknowledgement::Armed(depth)))
    }

    /// Let the next `Before` hook acknowledge this generated create of `E`
    /// with a key of `E`.
    #[doc(hidden)]
    pub fn __arm_create_acknowledgement<E: 'static>(&mut self) -> __WriteAcknowledgementScope {
        let depth = self.hook_depth.load(std::sync::atomic::Ordering::Relaxed) + 1;
        __WriteAcknowledgementScope(self.extensions.insert(WriteAcknowledgement::ArmedCreate {
            depth,
            row: std::any::TypeId::of::<E>(),
        }))
    }

    /// Close a create acknowledgement scope, returning the acknowledged key.
    ///
    /// A key of another type than `K` is refused with `CONFLICT` and marks the
    /// transaction refused.
    #[doc(hidden)]
    pub fn __finish_create_acknowledgement<K: 'static>(
        &mut self,
        scope: __WriteAcknowledgementScope,
    ) -> Result<Option<K>, crate::graphql::errors::OrmPublicError> {
        let state = match scope.0 {
            Some(previous) => self.extensions.insert(previous),
            None => self.extensions.remove::<WriteAcknowledgement>(),
        };
        let Some(WriteAcknowledgement::AcknowledgedCreate(key)) = state else {
            return Ok(None);
        };
        match key.downcast::<K>() {
            Ok(key) => Ok(Some(*key)),
            Err(_) => {
                self.runtime_state.refuse_write();
                Err(crate::graphql::errors::OrmPublicError::with_message(
                    crate::graphql::errors::OrmErrorCode::Conflict,
                    "this create cannot be acknowledged without writing",
                ))
            }
        }
    }

    /// Close an acknowledgement scope, reporting whether the hook used it.
    #[doc(hidden)]
    pub fn __finish_write_acknowledgement(&mut self, scope: __WriteAcknowledgementScope) -> bool {
        let state = match scope.0 {
            Some(previous) => self.extensions.insert(previous),
            None => self.extensions.remove::<WriteAcknowledgement>(),
        };
        matches!(state, Some(WriteAcknowledgement::Acknowledged))
    }

    /// Store a generated mutation's transient argument. Like
    /// [`Self::set_transient_input`], refused inside a mutation hook.
    #[doc(hidden)]
    pub fn __set_transient_input<T>(&mut self, value: T) -> async_graphql::Result<()>
    where
        T: Send + Sync + 'static,
    {
        self.require_transaction_owner()
            .map_err(crate::graphql::errors::OrmPublicError::into_graphql_error)?;
        self.extensions.insert(TransientMutationInput(value));
        Ok(())
    }

    /// Refuse a principal-bound upsert whose conflict lookup or write reached
    /// a row that does not hold exactly the bound key, or whose written row
    /// cannot be read back by that key. The refusal is the generic row-write
    /// denial, so it does not reveal that another principal's row exists, and
    /// it blocks the commit. Every such refusal is one identical response,
    /// reported as `refused` whether or not a statement had run: the
    /// transaction can no longer commit, so nothing was written either way.
    #[doc(hidden)]
    pub fn __refuse_principal_key_mismatch(
        &mut self,
        outcome: &crate::graphql::errors::MutationOutcomeTracker,
    ) -> async_graphql::Error {
        self.runtime_state.refuse_write();
        outcome.__ownership_refused();
        crate::graphql::errors::OrmPublicError::forbidden().into_graphql_error()
    }

    fn require_transaction_owner(&self) -> Result<(), crate::graphql::errors::OrmPublicError> {
        if self.hook_depth.load(std::sync::atomic::Ordering::Relaxed) > 0 {
            return Err(crate::graphql::errors::OrmPublicError::with_message(
                crate::graphql::errors::OrmErrorCode::Conflict,
                "transaction extensions are set by the code that began the transaction, not by a mutation hook",
            ));
        }
        Ok(())
    }

    /// Clone the value of type `T` that the host attached to the request context.
    ///
    /// Returns `None` when `ctx` is `None` or no `T` was attached. This reads host-supplied
    /// request data; it does not authenticate. Use [`auth_subject`](Self::auth_subject) for
    /// the verified identity.
    pub fn actor<T>(&self, ctx: Option<&async_graphql::Context<'_>>) -> Option<T>
    where
        T: Clone + Send + Sync + 'static,
    {
        ctx.and_then(|ctx| ctx.data_opt::<T>()).cloned()
    }

    /// The authenticated subject id of the request.
    ///
    /// # Errors
    ///
    /// Fails when `ctx` is `None`, or with the public `UNAUTHENTICATED` error when the
    /// context holds no typed [`AuthSubject`]. Only a typed `AuthSubject` authenticates a
    /// request; other context data, including a bare `String`, is never read as a subject.
    pub fn auth_user(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
    ) -> async_graphql::Result<String> {
        ctx.ok_or_else(|| async_graphql::Error::new("missing GraphQL context for auth user"))?
            .auth_user_id()
    }

    /// The authenticated [`AuthSubject`] of the request.
    ///
    /// # Errors
    ///
    /// Fails when `ctx` is `None`, or with the public `UNAUTHENTICATED` error when the
    /// context holds no typed [`AuthSubject`].
    pub fn auth_subject(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
    ) -> async_graphql::Result<AuthSubject> {
        ctx.ok_or_else(|| async_graphql::Error::new("missing GraphQL context for auth subject"))?
            .auth_subject()
    }

    /// Run parameterized SQL on the pinned write transaction.
    ///
    /// Raw SQL is refused in read snapshots. Use the typed query and projection APIs there.
    #[doc(hidden)]
    pub async fn fetch_rows(
        &mut self,
        sql: &str,
        values: &[SqlValue],
    ) -> crate::Result<Vec<B::Row>> {
        self.mode.require_write()?;
        self.fetch_read_rows(sql, values).await
    }

    pub(crate) async fn fetch_read_rows(
        &mut self,
        sql: &str,
        values: &[SqlValue],
    ) -> crate::Result<Vec<B::Row>> {
        match &mut self.tx {
            WriteTransaction::Borrowed(tx) => B::fetch_rows_in_transaction(tx, sql, values).await,
            WriteTransaction::Owned(tx) => B::fetch_rows_in_transaction(tx, sql, values).await,
            WriteTransaction::Leased(tx) => B::fetch_rows_on_leased_write(tx, sql, values).await,
        }
    }

    /// Execute a bound statement on this context's pinned transaction.
    #[doc(hidden)]
    pub async fn execute(
        &mut self,
        sql: &str,
        values: &[SqlValue],
    ) -> crate::Result<B::WriteResult> {
        self.mode.require_write()?;
        super::super::ensure_sql_write_allowed()?;
        let result = match &mut self.tx {
            WriteTransaction::Borrowed(tx) => B::execute_in_transaction(tx, sql, values).await?,
            WriteTransaction::Owned(tx) => B::execute_in_transaction(tx, sql, values).await?,
            WriteTransaction::Leased(tx) => B::execute_on_leased_write(tx, sql, values).await?,
        };
        if statement_changed_rows(sql, B::rows_affected(&result)) {
            self.runtime_state.note_write();
        }
        Ok(result)
    }

    /// Execute a SQL Server `IDENTITY` insert batch on this context's pinned transaction
    /// and return the generated `SCOPE_IDENTITY()` value.
    #[doc(hidden)]
    pub async fn __insert_mssql_identity(
        &mut self,
        sql: &str,
        values: &[SqlValue],
    ) -> crate::Result<i64> {
        self.mode.require_write()?;
        super::super::ensure_sql_write_allowed()?;
        // Record the write before awaiting so even a NULL SCOPE_IDENTITY() refusal
        // (for example when an INSTEAD OF INSERT trigger diverted the insert without
        // raising a SQL Server error) trips WriteTracker and refuses later commits.
        self.runtime_state.note_write();
        match &mut self.tx {
            WriteTransaction::Borrowed(tx) => {
                B::insert_mssql_identity_in_transaction(tx, sql, values).await
            }
            WriteTransaction::Owned(tx) => {
                B::insert_mssql_identity_in_transaction(tx, sql, values).await
            }
            WriteTransaction::Leased(_) => Err(sqlx::Error::Protocol(
                "SQL Server IDENTITY insert is only supported on the mssql backend".to_string(),
            )),
        }
    }

    /// Record a write that changed rows through [`Self::fetch_rows`], such as
    /// `UPDATE ... RETURNING`.
    #[doc(hidden)]
    pub fn __note_write(&self) {
        self.runtime_state.note_write();
    }

    /// Start tracking one generated write operation. If it then fails after
    /// changing rows, [`WriteTracker::finish`] makes this transaction
    /// uncommittable, so a caller cannot commit its partial effects.
    #[doc(hidden)]
    pub fn __track_writes(&self) -> WriteTracker {
        WriteTracker {
            state: self.runtime_state.clone(),
            start: self.runtime_state.writes(),
        }
    }

    /// Exact affected-row count for a backend write result.
    #[doc(hidden)]
    pub fn rows_affected(result: &B::WriteResult) -> u64 {
        B::rows_affected(result)
    }

    /// Execute the exact one-row-look-ahead selection used only by generated
    /// bounded mutations and retention maintenance.
    ///
    /// This is a macro/runtime implementation detail, not a repository read
    /// surface. It deliberately accepts [`MutationLimit`] instead of public
    /// pagination input, orders by the complete primary key, and rejects
    /// residual filters before execution.
    #[doc(hidden)]
    pub async fn __fetch_bounded_mutation_sentinel<T>(
        &mut self,
        query: EntityQuery<T, B>,
        limit: MutationLimit,
    ) -> crate::Result<Vec<T>>
    where
        T: DatabaseEntity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    {
        query
            .fetch_bounded_mutation_sentinel_in_transaction(self, limit)
            .await
    }

    /// Queue a typed event to be emitted on the [`Database`](crate::db::Database)'s event channel after
    /// this transaction commits. A rollback drops it.
    pub fn queue_event<T>(&mut self, event: T)
    where
        T: Clone + Send + Sync + 'static,
    {
        if super::super::ensure_write_allowed().is_ok() {
            self.push_deferred_event(Box::new(DeferredEvent::<T, B, false> {
                event,
                publish: crate::db::Database::emit_event,
            }));
        }
    }

    /// Queue an emitter. While a relation transition is being queued, the
    /// emitter is dropped if a later write supersedes that transition.
    fn push_deferred_event(&mut self, event: Box<dyn DeferredEventEmitter<B>>) {
        match self
            .extensions
            .get::<RelationTransitionState>()
            .and_then(|state| state.active.clone())
        {
            Some(supersession) => self.deferred_events.push(Box::new(SupersedableEvent {
                supersession,
                event,
            })),
            None => self.deferred_events.push(event),
        }
    }

    /// Companion witnesses must survive public drains, retain transition
    /// supersession, and publish only after a successful commit.
    #[doc(hidden)]
    pub fn queue_companion_witness<T: Clone + Send + Sync + 'static>(&mut self, event: T) {
        self.queue_changed_replay(event, crate::db::Database::emit_event);
    }

    /// Queue an opted-in Changed witness for publication only after commit.
    #[doc(hidden)]
    pub fn queue_changed_replay<T>(&mut self, event: T, publish: fn(&crate::db::Database<B>, T))
    where
        T: Clone + Send + Sync + 'static,
    {
        if super::super::ensure_write_allowed().is_ok() {
            self.push_deferred_event(Box::new(DeferredEvent::<T, B, true> { event, publish }));
        }
    }

    /// Queue one event per type and key that an explicit drain holds until commit.
    pub(crate) fn queue_commit_only_event<T>(
        &mut self,
        event: T,
        key: crate::graphql::loaders::RelationKey,
    ) where
        T: Clone + Send + Sync + 'static,
    {
        if super::super::ensure_write_allowed().is_ok()
            && self
                .extensions
                .get_or_insert_default::<CommitOnlyEventKeys>()
                .0
                .insert((std::any::TypeId::of::<T>(), key))
        {
            self.deferred_events
                .push(Box::new(DeferredEvent::<T, B, true> {
                    event,
                    publish: crate::db::Database::emit_event,
                }));
        }
    }

    /// Register an action to run once, after this transaction commits.
    ///
    /// This is the after-commit callback for mutation hooks and for
    /// [`Database::transaction`](crate::db::Database::transaction) callbacks. Use it for work a rollback
    /// cannot undo or that must not hold the transaction open, such as waking a worker or calling a
    /// service. It is available on every write path that commits through a `MutationContext`: generated
    /// GraphQL creates, updates, deletes, upserts and bulk writes, repository helpers, and explicit
    /// transactions.
    ///
    /// - It never runs when the transaction rolls back, whether because a hook or the callback returned
    ///   an error, the database refused a write, or the commit failed. A bulk write is one transaction,
    ///   so a later row's failure discards the actions registered for earlier rows.
    /// - After a successful commit, queued `Changed` events are emitted first, then actions run one at a
    ///   time in registration order, and the write returns only after they finish. Generated GraphQL
    ///   resolvers call `notify_with` after that, so a handler runs after the actions.
    /// - The action receives a [`Database`](crate::db::Database), so reads through it see the committed
    ///   data. Copy anything it needs from the event before registering it, since it outlives the hook.
    /// - It runs at most once and is not persisted: a crash after commit loses it. Put work that must
    ///   happen in a durable job row written in the same transaction, and use the action only to wake
    ///   whatever processes that row.
    /// - A returned error does not change the committed result and does not stop the remaining
    ///   actions. Its text goes to [`PostCommitErrorHandler`](super::PostCommitErrorHandler) through
    ///   [`Database::report_post_commit_error`](crate::db::Database::report_post_commit_error), or to
    ///   a `tracing` error event on the `graphql_orm::post_commit` target if no handler is installed.
    pub fn defer<F, Fut, E>(&mut self, action: F)
    where
        F: FnOnce(crate::db::Database<B>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<(), E>> + Send + 'static,
        E: std::fmt::Display + Send + 'static,
    {
        if super::super::ensure_write_allowed().is_err() {
            return;
        }
        self.deferred_actions.push(Box::new(DeferredAction {
            action: Some(action),
        }));
    }

    /// The `Database` handle this transaction was begun on, whatever scope
    /// is active.
    pub(in super::super) fn __base_database(&self) -> &crate::db::Database<B> {
        self.db
    }

    /// This transaction's identity.
    pub(in super::super) fn __identity(&self) -> u64 {
        self.identity
    }

    /// Mark this transaction as the one `invocation`'s root admission began.
    pub(in super::super) fn __carry_write_invocation(
        &mut self,
        invocation: std::sync::Arc<super::super::write_pipeline::Invocation>,
    ) {
        self.write_invocation = Some(invocation);
    }

    /// Keep every queued event in the transaction until commit, including
    /// events queued by a hook that explicitly drains the queue.
    #[doc(hidden)]
    pub fn __hold_events_until_commit(&mut self) {
        self.extensions
            .get_or_insert_default::<HoldEventsUntilCommit>();
    }

    /// Record that this transaction created `source_keys` of `source_entity`,
    /// so no later update in it reports a former relation target.
    #[doc(hidden)]
    pub fn __note_relation_source_created(
        &mut self,
        _token: super::super::repository_write::GeneratedCallToken,
        source_entity: &'static str,
        source_keys: &[SqlValue],
    ) {
        let id = super::sql_value::composite_key_id(source_keys);
        self.extensions
            .get_or_insert_default::<RelationTransitionState>()
            .settle(source_entity, id);
    }

    /// Record that this transaction deleted `source_keys` of `source_entity`:
    /// a transition queued for it earlier is superseded, and no later write in
    /// this transaction reports a former relation target for it.
    #[doc(hidden)]
    pub fn __note_relation_source_deleted(
        &mut self,
        _token: super::super::repository_write::GeneratedCallToken,
        source_entity: &'static str,
        source_keys: &[SqlValue],
    ) {
        let id = super::sql_value::composite_key_id(source_keys);
        self.extensions
            .get_or_insert_default::<RelationTransitionState>()
            .settle(source_entity, id);
    }

    /// Record one write of a source row's relation, right after the row was
    /// written and before its `After` hooks run.
    ///
    /// `before` is the relation tuple the write found; the first record of a
    /// relation in this transaction keeps it as the origin (`None`, for a
    /// write without a before-image, means no former target is ever
    /// reported). `after` is the tuple the write left, when known.
    #[doc(hidden)]
    #[allow(clippy::option_option)]
    pub fn __record_relation_write(
        &mut self,
        _token: super::super::repository_write::GeneratedCallToken,
        source_entity: &'static str,
        source_keys: &[SqlValue],
        relation: &'static str,
        before: Option<Vec<SqlValue>>,
        after: Option<Option<Vec<SqlValue>>>,
    ) {
        let id = super::sql_value::composite_key_id(source_keys);
        let state = self
            .extensions
            .get_or_insert_default::<RelationTransitionState>();
        let source = (source_entity, id);
        if state.settled.contains(&source) {
            return;
        }
        let slot = state
            .slots
            .entry(source)
            .or_default()
            .entry(relation)
            .or_insert_with(|| RelationTransitionSlot {
                origin: before,
                latest: None,
                pending: None,
            });
        if after.is_some() {
            slot.latest = after;
        }
    }

    /// Begin queueing the net transition of a source row's relation.
    ///
    /// Supersedes the transition queued for this relation earlier in the
    /// transaction. Returns the origin tuple and the latest recorded tuple
    /// when they differ; then the events queued until
    /// [`Self::__end_relation_transition`] belong to the new transition.
    /// `before` and `after` stand in for a write that recorded nothing.
    /// `None` for a source row this transaction created or deleted, or one
    /// without a complete origin tuple.
    #[doc(hidden)]
    #[allow(clippy::type_complexity)]
    pub fn __begin_relation_transition(
        &mut self,
        _token: super::super::repository_write::GeneratedCallToken,
        source_entity: &'static str,
        source_keys: &[SqlValue],
        relation: &'static str,
        before: Option<Vec<SqlValue>>,
        after: Option<Vec<SqlValue>>,
    ) -> Option<(Vec<SqlValue>, Option<Vec<SqlValue>>)> {
        let id = super::sql_value::composite_key_id(source_keys);
        let state = self
            .extensions
            .get_or_insert_default::<RelationTransitionState>();
        state.active = None;
        let source = (source_entity, id);
        if state.settled.contains(&source) {
            return None;
        }
        let slot = state
            .slots
            .entry(source)
            .or_default()
            .entry(relation)
            .or_insert_with(|| RelationTransitionSlot {
                origin: before,
                latest: None,
                pending: None,
            });
        slot.supersede_pending();
        let former = slot.origin.clone()?;
        let latest = slot.latest.clone().unwrap_or(after);
        if latest.as_ref() == Some(&former) {
            return None;
        }
        let supersession = super::Supersession::pending();
        slot.pending = Some(supersession.clone());
        state.active = Some(supersession);
        Some((former, latest))
    }

    /// End queueing the transition begun by
    /// [`Self::__begin_relation_transition`].
    #[doc(hidden)]
    pub fn __end_relation_transition(
        &mut self,
        _token: super::super::repository_write::GeneratedCallToken,
    ) {
        self.extensions
            .get_or_insert_default::<RelationTransitionState>()
            .active = None;
    }

    /// Issue a relation transition on this transaction.
    ///
    /// Its commit receipt is sealed only after this transaction commits, and
    /// every event queued on this transaction from now on waits for that
    /// commit, so neither the former nor the new target hears of an
    /// uncommitted move.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn __issue_relation_transition<S: Entity, T: Entity>(
        &mut self,
        _token: super::super::repository_write::GeneratedCallToken,
        relation: &'static str,
        source_keys: Vec<SqlValue>,
        former_tuple: Vec<SqlValue>,
        new_tuple: Option<Vec<SqlValue>>,
        former_target_keys: Vec<SqlValue>,
        new_target_keys: Option<Vec<SqlValue>>,
    ) -> super::RelationTransition {
        let receipt = match self.extensions.get::<RelationTransitionReceipt>() {
            Some(receipt) => receipt.0.clone(),
            None => {
                let receipt = super::CommitReceipt::pending();
                // A refused queue never seals: its transitions release nothing.
                if super::super::ensure_write_allowed().is_ok() {
                    self.deferred_events
                        .push(Box::new(SealOnCommit(receipt.clone())));
                }
                self.extensions
                    .insert(RelationTransitionReceipt(receipt.clone()));
                receipt
            }
        };
        let supersession = self
            .extensions
            .get_or_insert_default::<RelationTransitionState>()
            .active
            .clone()
            // Outside a begun transition nothing can release it.
            .unwrap_or_else(|| {
                let supersession = super::Supersession::pending();
                supersession.supersede();
                supersession
            });
        self.__hold_events_until_commit();
        super::RelationTransition::issue(
            super::RelationTransitionParts {
                source_entity: S::entity_name(),
                source_policy_key: S::metadata().read_policy,
                relation,
                target_entity: T::entity_name(),
                target_policy_key: T::metadata().read_policy,
                source_keys,
                former_tuple,
                new_tuple,
                former_target_keys,
                new_target_keys,
            },
            receipt,
            supersession,
        )
    }

    /// Emit the queued events now, before the transaction commits.
    ///
    /// Commit-only events, including replay and companion `Changed` witnesses,
    /// stay queued. When the transaction has been told to hold events until
    /// commit, nothing is emitted. An emitted event cannot be recalled, so a later
    /// rollback does not undo it: call this only for events that are safe to publish
    /// without the commit.
    pub fn emit_queued_events(&mut self) {
        if self.extensions.get::<HoldEventsUntilCommit>().is_some() {
            return;
        }
        for event in self
            .deferred_events
            .extract_if(.., |event| !event.requires_commit())
        {
            event.emit(self.db);
        }
    }

    /// Whether a row this transaction wrote failed the row write policy.
    pub(crate) fn write_refused(&self) -> bool {
        self.runtime_state.write_refused()
    }

    pub(crate) fn runtime_cannot_commit(&self) -> bool {
        self.runtime_state.cannot_commit()
    }

    /// Check a row this transaction has just written against the row write
    /// policy. A refusal also blocks [`Self::commit_and_emit`], so a caller that
    /// ignores the error cannot commit the refused row.
    #[doc(hidden)]
    pub async fn __ensure_written_row(
        &mut self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        write_policy: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &(dyn std::any::Any + Send + Sync),
    ) -> async_graphql::Result<()> {
        // The written row and its reader use the transaction's current authority.
        self.mode
            .require_write()
            .map_err(crate::graphql::errors::graphql_error_from_sqlx)?;
        let policy_handle = self.__policy();
        let view = policy_handle.view();
        let result = if let Some(policy) = view
            .db
            .row_policy()
            .filter(|_| view.db.schema_policy().allows_entity_writes())
        {
            let reader = PostImageReader {
                transaction: self,
                scope: ReadScope { ctx, surface },
            };
            match policy
                .can_write_post_image(
                    view.authority,
                    ctx,
                    view.db,
                    entity_name,
                    write_policy,
                    surface,
                    row,
                    reader,
                )
                .await
            {
                Ok(true) => Ok(()),
                Ok(false) => {
                    Err(crate::graphql::errors::OrmPublicError::forbidden().into_graphql_error())
                }
                Err(error) => Err(error),
            }
        } else {
            policy_handle
                .ensure_writable_row(ctx, entity_name, write_policy, surface, row)
                .await
        };
        if result.is_err() {
            self.runtime_state.refuse_write();
        }
        result
    }

    /// Commit, emit queued events, and await deferred actions.
    ///
    /// A standalone generated write on a built-in backend keeps running
    /// this work once commit starts, even if the caller drops its future.
    /// That detached work is bounded and counted; see
    /// [`Database::drain_detached_writes`](crate::db::Database::drain_detached_writes).
    pub async fn commit_and_emit(self) -> crate::Result<()> {
        self.commit_and_emit_tracked(None).await
    }

    /// Commit without emitting queued events or awaiting deferred actions.
    ///
    /// Returns the queued post-commit work so [`crate::db::Database::transaction`] and
    /// [`crate::db::Database::retention_transaction`] can release a pooled SQLite write lease
    /// before emitting events and running after-commit callbacks.
    pub(crate) async fn commit_only(mut self) -> Result<PostCommit<B>, CommitOnlyError> {
        let post = PostCommit {
            events: std::mem::take(&mut self.deferred_events),
            actions: std::mem::take(&mut self.deferred_actions),
        };
        self.commit_checked(None).await?;
        Ok(post)
    }

    pub(crate) async fn run_post_commit(db: &crate::db::Database<B>, post: PostCommit<B>) {
        for event in post.events {
            event.emit(db);
        }
        for action in post.actions {
            if let Err(error) = action.run(db.clone()).await {
                db.report_post_commit_error(error).await;
            }
        }
    }

    /// [`Self::commit_and_emit`], recording on `outcome` when the commit is
    /// sent and when it succeeded. A refusal that rolls back first leaves it
    /// where it was, since nothing was committed.
    #[doc(hidden)]
    pub async fn commit_and_emit_tracked(
        self,
        outcome: Option<&crate::graphql::errors::MutationOutcomeTracker>,
    ) -> crate::Result<()> {
        self.commit_checked(outcome)
            .await
            .map_err(CommitOnlyError::into_inner)
    }

    async fn commit_checked(
        mut self,
        outcome: Option<&crate::graphql::errors::MutationOutcomeTracker>,
    ) -> Result<(), CommitOnlyError> {
        self.mode
            .require_write()
            .map_err(CommitOnlyError::BeforeCommit)?;
        if self.runtime_state.write_refused() {
            self.rollback()
                .await
                .map_err(CommitOnlyError::BeforeCommit)?;
            return Err(CommitOnlyError::BeforeCommit(
                crate::graphql::errors::sqlx_error_from_public(
                    crate::graphql::errors::OrmPublicError::forbidden(),
                ),
            ));
        }
        if self.runtime_cannot_commit() {
            self.rollback()
                .await
                .map_err(CommitOnlyError::BeforeCommit)?;
            return Err(CommitOnlyError::BeforeCommit(
                crate::graphql::errors::sqlx_error_from_public(
                    crate::graphql::errors::OrmPublicError::with_message(
                        crate::graphql::errors::OrmErrorCode::Conflict,
                        "unfinished or failed runtime work requires rollback",
                    ),
                ),
            ));
        }
        // Only the private decision survives. Host extensions end before
        // admission, including on a refusal that takes the rollback path.
        #[cfg(feature = "_mssql")]
        let gate = self.extensions.remove::<RegisteredGate<B>>();
        self.extensions = TransactionExtensions::default();
        #[cfg(feature = "_mssql")]
        let permit = if let Some(RegisteredGate { check, gate }) = gate {
            if let Err(error) = check(&self.tx) {
                drop(gate);
                self.rollback()
                    .await
                    .map_err(CommitOnlyError::BeforeCommit)?;
                return Err(CommitOnlyError::BeforeCommit(error));
            }
            let Some(permit) = gate.enter() else {
                self.rollback()
                    .await
                    .map_err(CommitOnlyError::BeforeCommit)?;
                return Err(CommitOnlyError::GateRefused(
                    crate::graphql::errors::OrmPublicError::new(
                        crate::graphql::errors::OrmErrorCode::Conflict,
                    ),
                ));
            };
            Some(permit)
        } else {
            None
        };
        let Self {
            identity: _,
            write_invocation: _,
            db,
            tx,
            mode: _,
            runtime_state: _,
            deferred_events,
            deferred_actions,
            hook_depth: _,
            scoped_db: _,
            hook_request: _,
            extensions: _,
            change_journal_verified_tables: _,
            probe,
        } = self;
        let result = match tx {
            WriteTransaction::Borrowed(tx) => {
                let commit = B::commit_write_transaction(tx);
                #[cfg(feature = "_mssql")]
                let commit = CommitPermit::wrap(permit, commit);
                Self::finish_commit(
                    db,
                    commit,
                    outcome,
                    deferred_events,
                    deferred_actions,
                    None,
                    probe,
                )
                .await
            }
            WriteTransaction::Owned(tx) => {
                let commit = B::commit_write_transaction(tx);
                #[cfg(feature = "_mssql")]
                let commit = CommitPermit::wrap(permit, commit);
                Self::finish_owned_commit(
                    db,
                    commit,
                    outcome,
                    deferred_events,
                    deferred_actions,
                    probe,
                )
                .await
            }
            WriteTransaction::Leased(tx) => {
                Self::finish_owned_commit(
                    db,
                    tx.commit(),
                    outcome,
                    deferred_events,
                    deferred_actions,
                    probe,
                )
                .await
            }
        };
        result.map_err(CommitOnlyError::Commit)
    }

    /// [`Self::finish_commit`] for a transaction that outlives its caller.
    async fn finish_owned_commit(
        db: &crate::db::Database<B>,
        commit: impl std::future::Future<Output = crate::Result<()>> + Send + 'static,
        outcome: Option<&crate::graphql::errors::MutationOutcomeTracker>,
        events: Vec<Box<dyn DeferredEventEmitter<B>>>,
        actions: Vec<Box<dyn PostCommitActionRunner<B>>>,
        probe: Option<crate::db::TransactionProbe>,
    ) -> crate::Result<()> {
        let db = db.clone();
        let outcome = outcome.cloned();
        let gate = std::sync::Arc::new(DetachGate {
            detached: std::sync::atomic::AtomicBool::new(false),
            writes: db.detached_writes().clone(),
        });
        let driver_gate = gate.clone();
        finish_on_cancellation(gate, async move {
            Self::finish_commit(
                &db,
                commit,
                outcome.as_ref(),
                events,
                actions,
                Some(&driver_gate),
                probe,
            )
            .await
        })
        .await
    }

    async fn finish_commit(
        db: &crate::db::Database<B>,
        commit: impl std::future::Future<Output = crate::Result<()>> + Send,
        outcome: Option<&crate::graphql::errors::MutationOutcomeTracker>,
        events: Vec<Box<dyn DeferredEventEmitter<B>>>,
        actions: Vec<Box<dyn PostCommitActionRunner<B>>>,
        gate: Option<&DetachGate>,
        probe: Option<crate::db::TransactionProbe>,
    ) -> crate::Result<()> {
        if let Some(outcome) = outcome {
            outcome.commit_started();
        }
        tracing::trace!(
            target: "graphql_orm::write",
            "graphql-orm write transaction commit started"
        );
        let committed = commit.await;
        if let Some(probe) = probe {
            use crate::db::TransactionOutcome::{CommitFailed, Committed};
            probe.finish_with(&committed, Committed, CommitFailed);
        }
        committed?;
        if let Some(outcome) = outcome {
            outcome.committed();
        }
        for event in events {
            event.emit(db);
        }
        // Once its caller is gone, a write takes one of the database's
        // detached turns before its next action and keeps it to the end.
        let mut turn = None;
        for action in actions {
            if turn.is_none()
                && let Some(gate) = gate.filter(|gate| gate.is_detached())
            {
                turn = Some(gate.writes.permit().await);
            }
            if let Err(error) = action.run(db.clone()).await {
                db.report_post_commit_error(error).await;
            }
        }
        Ok(())
    }

    /// Roll back and consume this transaction without emitting side effects.
    #[doc(hidden)]
    pub async fn rollback(mut self) -> crate::Result<()> {
        // Transaction extensions end with the transaction.
        self.extensions = TransactionExtensions::default();
        let probe = self.probe.take();
        let rolled_back = match self.tx {
            WriteTransaction::Borrowed(tx) => B::rollback_write_transaction(tx).await,
            WriteTransaction::Owned(tx) => B::rollback_write_transaction(tx).await,
            WriteTransaction::Leased(tx) => tx.rollback().await,
        };
        if let Some(probe) = probe {
            use crate::db::TransactionOutcome::{RollbackFailed, RolledBack};
            probe.finish_with(&rolled_back, RolledBack, RollbackFailed);
        }
        rolled_back
    }

    /// End a standalone write: commit and dispatch its queued work, or roll it back.
    ///
    /// A failed or abandoned write on a leased transaction (SQLite) finishes its rollback
    /// before this returns, so the write lock never outlives the reported result. Other
    /// backends drop the transaction, which rolls it back without making the caller wait for
    /// the server. A rollback that fails is logged and never replaces `result`.
    pub(crate) async fn finish_write<T, E>(
        self,
        result: Result<WriteEnd<T>, E>,
        outcome: Option<&crate::graphql::errors::MutationOutcomeTracker>,
        commit_error: impl FnOnce(sqlx::Error) -> E,
    ) -> Result<T, E> {
        let result = match result {
            Ok(WriteEnd::Commit(value)) => {
                return match self.commit_and_emit_tracked(outcome).await {
                    Ok(()) => Ok(value),
                    Err(error) => Err(commit_error(error)),
                };
            }
            Ok(WriteEnd::Rollback(value)) => Ok(value),
            Err(error) => Err(error),
        };
        if matches!(self.tx, WriteTransaction::Leased(_)) {
            crate::db::log_failed_rollback(self.rollback().await);
        }
        result
    }

    /// Run the installed mutation hook for `event`.
    ///
    /// The hook's nested operations present no originating request, whatever
    /// `ctx` is: only a generated GraphQL mutation attaches one, after its
    /// own admission.
    pub async fn run_mutation_hook<'a>(
        &'a mut self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        event: &'a MutationEvent,
    ) -> async_graphql::Result<()> {
        self.dispatch_mutation_hook(ctx, event, None, None).await
    }

    /// [`Self::run_mutation_hook`] for an entity-scoped generated or repository
    /// write.
    ///
    /// **Macro-internal.** Redacts `event.id` (for sensitive primary keys) and
    /// `event.changes` (for sensitive fields) only on the copy passed to the
    /// user hook, keeping the real row key intact for internal consumers such
    /// as the change journal.
    #[doc(hidden)]
    pub async fn __run_entity_mutation_hook<'a, T: Entity>(
        &'a mut self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        event: &'a MutationEvent,
    ) -> async_graphql::Result<()> {
        self.dispatch_mutation_hook(ctx, event, Some(T::repository_field_policies()), None)
            .await
    }

    pub(super) async fn dispatch_mutation_hook<'a>(
        &'a mut self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        event: &'a MutationEvent,
        policies: Option<&'static [super::super::RepositoryFieldPolicyDef]>,
        authority: Option<std::sync::Arc<crate::graphql::auth::HookRequestAuthority>>,
    ) -> async_graphql::Result<()> {
        super::super::ensure_write_allowed()
            .map_err(crate::graphql::errors::OrmPublicError::into_graphql_error)?;
        if let Some(hook) = self.db.mutation_hook() {
            let needs_redaction = policies.is_some_and(entity_has_sensitive_fields);
            let has_shadow_changes = has_sort_key_shadow_changes(event.metadata, &event.changes);
            let sanitized_event = (needs_redaction || has_shadow_changes).then(|| {
                let mut copy = event.clone();
                if has_shadow_changes {
                    copy.changes = filter_sort_key_shadow_changes(event.metadata, copy.changes);
                }
                if let Some(policies) =
                    policies.filter(|policies| entity_has_sensitive_fields(policies))
                {
                    if entity_has_sensitive_primary_key(event.metadata, policies) {
                        copy.id = REDACTED_EVENT_VALUE.to_string();
                    }
                    copy.changes = redact_mutation_changes(event.metadata, policies, copy.changes);
                }
                copy
            });
            let hook_event = sanitized_event.as_ref().unwrap_or(event);
            // Restore the origin even on refusal or cancellation, including nested hooks.
            struct HookDepth(std::sync::Arc<std::sync::atomic::AtomicUsize>);
            impl Drop for HookDepth {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                }
            }
            self.hook_depth
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let _depth = HookDepth(self.hook_depth.clone());
            /// Revokes the authority when the invocation ends, however it ends.
            struct Revoke(Option<std::sync::Arc<crate::graphql::auth::HookRequestAuthority>>);
            impl Drop for Revoke {
                fn drop(&mut self) {
                    if let Some(authority) = &self.0 {
                        authority.revoke();
                    }
                }
            }
            let revoke = Revoke(authority);
            if let Some(authority) = &revoke.0 {
                self.hook_request = Some(authority.clone());
            }
            let result = hook.on_mutation(ctx, self, hook_event).await;
            if revoke.0.is_some() {
                self.hook_request = None;
            }
            drop(revoke);
            result?;
        }
        #[cfg(any(
            all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))),
            all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql")))
        ))]
        {
            // Internal change journal always receives the unredacted row key so
            // rows with sensitive primary keys stay distinct for incremental backups.
            super::super::backup::record_change_journal_event(self, event)
                .await
                .map_err(crate::graphql::errors::graphql_error_from_sqlx)?;
        }

        Ok(())
    }
}

#[cfg(all(test, feature = "_mssql"))]
mod commit_gate_tests;
