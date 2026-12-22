use crate::graphql::auth::AuthorizationMode;
use crate::graphql::errors::{OrmErrorCode, OrmPublicError};
use crate::graphql::orm::{
    DefaultBackend, OrmBackend, PaginationConfig, SchemaManager, SchemaPolicy,
};
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
use crate::graphql::orm::{TransactionBackend, WriteBackend};
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::{Arc, RwLock};

#[cfg(feature = "_mssql")]
/// SQL Server connection pools, transport policy, and query notifications.
pub mod mssql;
#[cfg(feature = "postgres-hybrid-tls")]
mod postgres_hybrid_tls;
#[cfg(feature = "postgres-hybrid-tls")]
pub use postgres_hybrid_tls::verify_postgres_hybrid_tls;
#[cfg(feature = "postgres")]
mod postgres_verify_ca;
mod transaction_observer;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(crate) use transaction_observer::{LeaseLockClock, ProbeClock, TransactionProbe};
pub use transaction_observer::{
    TransactionObservation, TransactionObserver, TransactionOperationLabels, TransactionOutcome,
    current_transaction_operation, with_transaction_operation,
};

#[derive(Default)]
struct EventSenders {
    senders: RwLock<HashMap<TypeId, Box<dyn Any + Send + Sync>>>,
    changed_replay: std::sync::Mutex<HashMap<TypeId, Box<dyn Any + Send + Sync>>>,
    /// Companion projection types whose same-table Changed witnesses are enabled.
    enabled_changed_companions: RwLock<std::collections::HashSet<TypeId>>,
    /// Lock-free fast-path flag indicating whether any companion projection is enabled.
    has_enabled_changed_companions: std::sync::atomic::AtomicBool,
    /// Capacity of channels created from now on; zero means the default.
    capacity: std::sync::atomic::AtomicUsize,
}

/// How many detached generated writes may run deferred actions at once, by
/// default. See [`DatabaseBuilder::detached_write_concurrency`].
pub const DEFAULT_DETACHED_WRITE_CONCURRENCY: usize = 64;

/// Generated writes that kept finishing after their caller dropped them.
///
/// Shared by every handle cloned or derived from one built `Database`.
#[derive(Debug)]
pub(crate) struct DetachedWrites {
    limit: usize,
    permits: Arc<tokio::sync::Semaphore>,
    in_flight: std::sync::atomic::AtomicUsize,
    idle: tokio::sync::Notify,
}

impl DetachedWrites {
    fn new(limit: usize) -> Self {
        let limit = limit.clamp(1, tokio::sync::Semaphore::MAX_PERMITS);
        Self {
            limit,
            permits: Arc::new(tokio::sync::Semaphore::new(limit)),
            in_flight: std::sync::atomic::AtomicUsize::new(0),
            idle: tokio::sync::Notify::new(),
        }
    }

    /// Count one detached write until the returned guard drops, including
    /// when its task is dropped by a runtime shutdown.
    pub(crate) fn track(self: &Arc<Self>) -> DetachedWriteGuard {
        self.in_flight
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        DetachedWriteGuard(Arc::clone(self))
    }

    /// Wait for a turn to run deferred actions.
    pub(crate) async fn permit(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        // The semaphore is never closed; a closed one would only skip the bound.
        Arc::clone(&self.permits).acquire_owned().await.ok()
    }

    fn in_flight(&self) -> usize {
        self.in_flight.load(std::sync::atomic::Ordering::SeqCst)
    }

    async fn drain(&self) {
        loop {
            let mut idle = std::pin::pin!(self.idle.notified());
            idle.as_mut().enable();
            if self.in_flight() == 0 {
                return;
            }
            idle.await;
        }
    }
}

/// Keeps one detached write counted; see [`DetachedWrites::track`].
pub(crate) struct DetachedWriteGuard(Arc<DetachedWrites>);

impl Drop for DetachedWriteGuard {
    fn drop(&mut self) {
        if self
            .0
            .in_flight
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst)
            == 1
        {
            self.0.idle.notify_waiters();
        }
    }
}

/// Events a generated `Changed` subscriber may fall behind before its stream
/// ends with `SUBSCRIPTION_CONTINUITY_LOST`. See
/// [`Database::set_event_channel_capacity`].
pub const DEFAULT_EVENT_CHANNEL_CAPACITY: usize = 256;

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
tokio::task_local! {
    static ORM_TRANSACTION_ACTIVE: bool;
}

/// The missing-provider decision depends on which layer would have been asked.
#[derive(Clone, Copy)]
enum PolicyScope {
    Entity,
    Row,
    Field,
}

fn missing_policy_access(
    mode: AuthorizationMode,
    scope: PolicyScope,
    declared: bool,
    diagnostic: impl FnOnce() -> String,
) -> Result<bool, OrmPublicError> {
    match (mode, scope, declared) {
        (AuthorizationMode::DeclaredPoliciesRequired, _, true)
        | (AuthorizationMode::ExplicitPolicyForAllExposedOperations, PolicyScope::Field, true) => {
            Err(
                OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured)
                    .with_internal(diagnostic()),
            )
        }
        (AuthorizationMode::ExplicitPolicyForAllExposedOperations, PolicyScope::Entity, _)
        | (AuthorizationMode::ExplicitPolicyForAllExposedOperations, PolicyScope::Row, true) => {
            Ok(false)
        }
        (AuthorizationMode::LegacyPermissive, _, _)
        | (AuthorizationMode::DeclaredPoliciesRequired, _, false)
        | (
            AuthorizationMode::ExplicitPolicyForAllExposedOperations,
            PolicyScope::Row | PolicyScope::Field,
            false,
        ) => Ok(true),
    }
}

/// Backend-neutral pool sizing options for ORM-owned connection helpers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConnectionOptions {
    /// Maximum number of connections in the backend pool.
    ///
    /// When omitted, the backend driver's default is used except for in-memory
    /// SQLite URLs, where graphql-orm uses one connection so schema and data
    /// stay visible for the lifetime of the pool. Memory pools disable idle and
    /// lifetime retirement and keep at least one pooled connection. A separate,
    /// unleased shared-cache keeper preserves schema/data even if a pooled
    /// connection is lost. This also applies to explicit pool sizes; memory URLs
    /// use shared cache internally. Every memory pool receives a unique internal
    /// name unless its URL explicitly requests `cache=shared`; only that opt-in
    /// retains a named URL's name for sharing between pools. Omitting `cache`
    /// and specifying `cache=private` both preserve isolation between pools.
    /// Raw pools passed to `Database::new` are outside this guarantee.
    pub max_connections: Option<u32>,
}

impl ConnectionOptions {
    /// Use backend defaults.
    pub const fn new() -> Self {
        Self {
            max_connections: None,
        }
    }

    /// Set a maximum pool size.
    pub const fn max_connections(mut self, max_connections: u32) -> Self {
        self.max_connections = Some(max_connections);
        self
    }
}

/// Default maximum length of the `Keys` list a generated `<Entity>Changed`
/// subscription accepts. See [`Database::subscription_key_limit`].
pub const DEFAULT_SUBSCRIPTION_KEY_LIMIT: usize = 500;

/// Default base period for event-independent Changed authority checks.
/// Each period adds independent jitter of up to ten percent.
pub const DEFAULT_SUBSCRIPTION_AUTHORITY_RECHECK_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(30);

/// Retrieve the database registered for a generated resolver request.
///
/// This looks the handle up by backend type alone. A schema whose backend
/// `B` serves two or more composed root sets carries no such handle, and this
/// lookup refuses there even when a host added one to the schema data:
/// resolve through the entity ([`request_entity_database`]) or the root set
/// ([`request_root_set_database`](crate::graphql::orm::request_root_set_database))
/// instead.
#[doc(hidden)]
pub fn request_database<'ctx, B: OrmBackend>(
    ctx: &async_graphql::Context<'ctx>,
) -> async_graphql::Result<&'ctx Database<B>> {
    if ctx.data_opt::<MultiSourceBackend<B>>().is_some() {
        return Err(multi_source_backend_lookup_error());
    }
    ctx.data_opt::<Database<B>>().ok_or_else(|| {
        crate::graphql::errors::graphql_internal_error(
            "graphql-orm Database runtime not registered; build the schema with schema_builder(database) or add Database to schema data",
        )
    })
}

/// The backend-typed handle of a request, or `None` when the schema has none
/// or its backend `B` serves several root sets (see [`request_database`]).
#[doc(hidden)]
pub fn request_database_opt<'ctx, B: OrmBackend>(
    ctx: &async_graphql::Context<'ctx>,
) -> Option<&'ctx Database<B>> {
    if ctx.data_opt::<MultiSourceBackend<B>>().is_some() {
        return None;
    }
    ctx.data_opt::<Database<B>>()
}

fn multi_source_backend_lookup_error() -> async_graphql::Error {
    crate::graphql::errors::graphql_internal_error(
        "graphql-orm: this schema serves several root sets on one backend; a Database cannot be looked up by backend type alone",
    )
}

/// The database of root-set entity `E` on backend `B`, registered by
/// [`compose_schema_roots!`](crate::compose_schema_roots) when two or more
/// root sets share `B`.
///
/// Every entity of one root set shares one handle, so the handle identity
/// that binds a generated write's authority is the same for the whole set.
#[doc(hidden)]
pub struct EntityDatabase<E: 'static, B: OrmBackend> {
    database: Arc<Database<B>>,
    _entity: PhantomData<fn() -> E>,
}

impl<E: 'static, B: OrmBackend> EntityDatabase<E, B> {
    /// Bind entity `E` to its root set's shared handle.
    #[doc(hidden)]
    pub fn __generated(database: Arc<Database<B>>) -> Self {
        Self {
            database,
            _entity: PhantomData,
        }
    }

    /// The bound handle.
    pub fn database(&self) -> &Database<B> {
        &self.database
    }
}

/// Schema data marking backend `B` as shared by two or more composed root
/// sets. While it is present no generated resolver falls back to a handle
/// looked up by backend type.
#[doc(hidden)]
pub struct MultiSourceBackend<B: OrmBackend>(PhantomData<fn() -> B>);

impl<B: OrmBackend> MultiSourceBackend<B> {
    #[doc(hidden)]
    pub fn __generated() -> Self {
        Self(PhantomData)
    }
}

/// Retrieve the database of entity `E` for a generated resolver request.
///
/// The entity's own root-set binding comes first. A schema whose backend `B`
/// serves several root sets refuses an entity bound to none of them, and
/// never substitutes a handle looked up by backend type. Any other schema
/// uses its single `Database<B>`.
#[doc(hidden)]
pub fn request_entity_database<'ctx, E: 'static, B: OrmBackend>(
    ctx: &async_graphql::Context<'ctx>,
) -> async_graphql::Result<&'ctx Database<B>> {
    if let Some(bound) = ctx.data_opt::<EntityDatabase<E, B>>() {
        return Ok(bound.database());
    }
    if ctx.data_opt::<MultiSourceBackend<B>>().is_some() {
        return Err(crate::graphql::errors::graphql_internal_error(format!(
            "graphql-orm: entity {} is not bound to a root set of this schema, whose backend serves several root sets",
            std::any::type_name::<E>(),
        )));
    }
    request_database::<B>(ctx)
}

/// [`request_entity_database`] for the entity type of `_record`.
///
/// Generated field resolvers name their record (`self`, or the record a
/// generated wrapper object holds) rather than the entity type, which is
/// not always in scope where the resolver is expanded.
#[doc(hidden)]
pub fn request_record_database<'ctx, E: 'static, B: OrmBackend>(
    ctx: &async_graphql::Context<'ctx>,
    _record: &E,
) -> async_graphql::Result<&'ctx Database<B>> {
    request_entity_database::<E, B>(ctx)
}

/// [`request_entity_database`], or `None` when the request has no database
/// for `E`.
#[doc(hidden)]
pub fn request_entity_database_opt<'ctx, E: 'static, B: OrmBackend>(
    ctx: &async_graphql::Context<'ctx>,
) -> Option<&'ctx Database<B>> {
    if let Some(bound) = ctx.data_opt::<EntityDatabase<E, B>>() {
        return Some(bound.database());
    }
    request_database_opt::<B>(ctx)
}

// The infallible pool accessor uses this private marker to return control to
// the snapshot runner. Other panics keep their ordinary behavior.
struct SnapshotPolicyPoolRefusal;

/// The next identity of a [`Database`] handle or a write transaction.
pub(crate) fn fresh_identity() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Identifies one [`Database`] handle for as long as it lives, wherever it
/// is moved. A clone is another handle with another identity; every
/// reference to one handle, such as the clones of an `Arc<Database>`, sees
/// the same one. Unlike the handle's address, it is never reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HandleIdentity(u64);

impl HandleIdentity {
    fn fresh() -> Self {
        Self(fresh_identity())
    }
}

/// Shared immutable configuration and runtime handles behind [`Database`].
///
/// Cloning a [`Database`] increments one `Arc` reference count and mints a
/// fresh [`HandleIdentity`]. Builder/setter mutations use `Arc::make_mut` so
/// modifying a cloned handle preserves copy-on-write value semantics without
/// affecting sibling handles, while still sharing `event_senders` and
/// `detached_writes`.
struct DatabaseInner<B: OrmBackend> {
    pool: Option<B::Pool>,
    // Identity of the connection options backed by the ORM's memory keeper.
    #[cfg(feature = "sqlite")]
    sqlite_keeper_options: Option<Arc<sqlx::sqlite::SqliteConnectOptions>>,
    mutation_hook: Option<Arc<dyn Any + Send + Sync>>,
    entity_policy: Option<Arc<dyn crate::graphql::orm::EntityPolicy<B>>>,
    field_policy: Option<Arc<dyn crate::graphql::orm::FieldPolicy<B>>>,
    row_policy: Option<Arc<dyn crate::graphql::orm::RowPolicy<B>>>,
    write_input_transform: Option<Arc<dyn Any + Send + Sync>>,
    post_commit_error_handler: Option<Arc<dyn Any + Send + Sync>>,
    change_journal_enabled: bool,
    externally_managed_backup_restore: bool,
    schema_policy: SchemaPolicy,
    pagination_config: PaginationConfig,
    refuse_oversized_limit: bool,
    expose_uncoded_callback_messages: bool,
    max_page_offset: Option<i64>,
    /// Opt-in `SUBSCRIPTION_SELECTION_UNSUPPORTED` for an unstreamable selection.
    subscription_selection_unsupported_code: bool,
    /// Opt-in `extensions.outcome` on generated mutation root errors.
    mutation_error_outcome: bool,
    /// Narrowing of GraphQL bulk-write targets by read visibility. On by
    /// default; it never turns on the SQL Server snapshot target selection.
    narrow_bulk_writes_to_read_visibility: bool,
    /// Opt-in SQL Server snapshot target selection for narrowed bulk writes.
    mssql_snapshot_bulk_write_targets: bool,
    authorization_mode: AuthorizationMode,
    event_senders: Arc<EventSenders>,
    detached_writes: Arc<DetachedWrites>,
    scan_config: Option<crate::graphql::orm::AuthorizedScanConfig>,
    page_config: Option<Arc<crate::graphql::orm::AuthorizedPageConfig>>,
    read_observer: Option<Arc<dyn crate::graphql::orm::ReadQueryObserver>>,
    transaction_observer: Option<Arc<dyn TransactionObserver>>,
    subscription_key_limit: usize,
    subscription_authority_recheck_interval: std::time::Duration,
    /// The named system access this handle presents to policies, if any.
    system_access: Option<Arc<crate::graphql::auth::SystemAccess>>,
    /// Optional server-authored host binding for `goms2` scan cursors on this handle.
    scan_cursor_binding: Option<Arc<crate::graphql::orm::ScanCursorBinding>>,
    /// Opt-in: a generated GraphQL mutation presents its request's authority
    /// to policies for the nested operations of its mutation hook.
    propagate_request_authority_to_hooks: bool,
    /// The host's label for the source this handle serves; see
    /// [`Database::source_label`].
    source_label: Option<Arc<str>>,
    /// Exact by default; see [`DatabaseBuilder::scope_matching`].
    scope_matching: crate::graphql::auth::ScopeMatching,
    _backend: PhantomData<B>,
}

impl<B: OrmBackend> Clone for DatabaseInner<B> {
    fn clone(&self) -> Self {
        self.clone_with_pool(self.pool.clone())
    }
}

impl<B: OrmBackend> DatabaseInner<B> {
    fn clone_with_pool(&self, pool: Option<B::Pool>) -> Self {
        Self {
            #[cfg(feature = "sqlite")]
            sqlite_keeper_options: pool
                .as_ref()
                .and(self.sqlite_keeper_options.as_ref())
                .cloned(),
            pool,
            mutation_hook: self.mutation_hook.clone(),
            entity_policy: self.entity_policy.clone(),
            field_policy: self.field_policy.clone(),
            row_policy: self.row_policy.clone(),
            write_input_transform: self.write_input_transform.clone(),
            post_commit_error_handler: self.post_commit_error_handler.clone(),
            change_journal_enabled: self.change_journal_enabled,
            externally_managed_backup_restore: self.externally_managed_backup_restore,
            schema_policy: self.schema_policy,
            pagination_config: self.pagination_config,
            refuse_oversized_limit: self.refuse_oversized_limit,
            expose_uncoded_callback_messages: self.expose_uncoded_callback_messages,
            subscription_selection_unsupported_code: self.subscription_selection_unsupported_code,
            mutation_error_outcome: self.mutation_error_outcome,
            narrow_bulk_writes_to_read_visibility: self.narrow_bulk_writes_to_read_visibility,
            mssql_snapshot_bulk_write_targets: self.mssql_snapshot_bulk_write_targets,
            max_page_offset: self.max_page_offset,
            authorization_mode: self.authorization_mode,
            event_senders: self.event_senders.clone(),
            detached_writes: self.detached_writes.clone(),
            scan_config: self.scan_config.clone(),
            page_config: self.page_config.clone(),
            read_observer: self.read_observer.clone(),
            transaction_observer: self.transaction_observer.clone(),
            subscription_key_limit: self.subscription_key_limit,
            subscription_authority_recheck_interval: self.subscription_authority_recheck_interval,
            system_access: self.system_access.clone(),
            scan_cursor_binding: self.scan_cursor_binding.clone(),
            propagate_request_authority_to_hooks: self.propagate_request_authority_to_hooks,
            source_label: self.source_label.clone(),
            scope_matching: self.scope_matching.clone(),
            _backend: PhantomData,
        }
    }
}

/// Runtime database handle used by generated resolvers and repository helpers.
///
/// `Database` stores the backend pool plus optional runtime policies, hooks,
/// change-journal state, and schema ownership policy. Cloning a `Database`
/// clones the pool handle and shared runtime state; it does not open a new
/// database connection by itself.
pub struct Database<B: OrmBackend = DefaultBackend> {
    /// Assigned at construction and by `Clone`; never copied.
    identity: HandleIdentity,
    inner: Arc<DatabaseInner<B>>,
}

impl<B: OrmBackend> Clone for Database<B> {
    fn clone(&self) -> Self {
        Self {
            identity: HandleIdentity::fresh(),
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<B: OrmBackend> std::fmt::Debug for Database<B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("Database");
        debug.field("pool", &"DbPool");
        debug.field("source_label", &self.inner.source_label.as_deref());
        debug.field("schema_policy", &self.inner.schema_policy);
        debug.field("pagination_config", &self.inner.pagination_config);
        debug.field("authorization_mode", &self.inner.authorization_mode);
        debug.field("subscription_key_limit", &self.inner.subscription_key_limit);
        debug.field(
            "subscription_authority_recheck_interval",
            &self.inner.subscription_authority_recheck_interval,
        );
        debug.field(
            "system_access",
            &self
                .inner
                .system_access
                .as_deref()
                .map(|access| &access.name),
        );
        debug.field("scope_matching", &self.inner.scope_matching.mode());
        debug.field("has_mutation_hook", &self.inner.mutation_hook.is_some());
        debug
            .field("has_entity_policy", &self.inner.entity_policy.is_some())
            .field("has_row_policy", &self.inner.row_policy.is_some())
            .field("has_field_policy", &self.inner.field_policy.is_some())
            .finish()
    }
}

impl<B: OrmBackend> Database<B> {
    fn inner_mut(&mut self) -> &mut DatabaseInner<B> {
        Arc::make_mut(&mut self.inner)
    }

    fn default_schema_policy() -> SchemaPolicy {
        if B::READ_ONLY {
            SchemaPolicy::ExternalReadOnly
        } else {
            SchemaPolicy::Managed
        }
    }

    /// The default handle over a bare pool: no policies, hooks or transforms,
    /// the default authorization mode and the schema policy the pool stands
    /// for. A SQL Server pool deliberately opened for entity writes is
    /// `ExternalWritable`, as `connect_ado_external_writable` makes its
    /// handle; any other pool gets the backend's default. Generated write
    /// helpers that accept any pool provider use it so a bare pool takes the
    /// same authorized path as a `Database`.
    #[doc(hidden)]
    pub fn __gom_default_for_pool(pool: B::Pool) -> Self {
        let schema_policy = if B::READ_ONLY && B::pool_permits_entity_writes(&pool) {
            SchemaPolicy::ExternalWritable
        } else {
            Self::default_schema_policy()
        };
        Self::base(pool, schema_policy)
    }

    fn base(pool: B::Pool, schema_policy: SchemaPolicy) -> Self {
        #[cfg(feature = "postgres-hybrid-tls")]
        if B::DIALECT == crate::graphql::orm::DatabaseBackend::Postgres {
            postgres_hybrid_tls::report_host_pool();
        }
        Self {
            identity: HandleIdentity::fresh(),
            inner: Arc::new(DatabaseInner {
                pool: Some(pool),
                #[cfg(feature = "sqlite")]
                sqlite_keeper_options: None,
                mutation_hook: None,
                entity_policy: None,
                field_policy: None,
                row_policy: None,
                write_input_transform: None,
                post_commit_error_handler: None,
                change_journal_enabled: false,
                externally_managed_backup_restore: false,
                schema_policy,
                pagination_config: PaginationConfig::default(),
                refuse_oversized_limit: false,
                expose_uncoded_callback_messages: false,
                subscription_selection_unsupported_code: false,
                mutation_error_outcome: false,
                narrow_bulk_writes_to_read_visibility: true,
                mssql_snapshot_bulk_write_targets: false,
                max_page_offset: PaginationConfig::DEFAULT_MAX_OFFSET,
                authorization_mode: AuthorizationMode::default(),
                event_senders: Arc::new(EventSenders::default()),
                detached_writes: Arc::new(DetachedWrites::new(DEFAULT_DETACHED_WRITE_CONCURRENCY)),
                scan_config: None,
                page_config: None,
                read_observer: None,
                transaction_observer: None,
                subscription_key_limit: DEFAULT_SUBSCRIPTION_KEY_LIMIT,
                subscription_authority_recheck_interval:
                    DEFAULT_SUBSCRIPTION_AUTHORITY_RECHECK_INTERVAL,
                system_access: None,
                scan_cursor_binding: None,
                propagate_request_authority_to_hooks: false,
                source_label: None,
                scope_matching: crate::graphql::auth::ScopeMatching::exact(),
                _backend: PhantomData,
            }),
        }
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    /// Wrap an existing pool with a mutation hook.
    pub fn with_mutation_hook<H>(pool: B::Pool, hook: H) -> Self
    where
        B: WriteBackend,
        H: crate::graphql::orm::MutationHook<B> + 'static,
    {
        let hook: Arc<dyn crate::graphql::orm::MutationHook<B>> = Arc::new(hook);
        let mut db = Self::base(pool, Self::default_schema_policy());
        db.inner_mut().mutation_hook = Some(Arc::new(hook));
        db
    }

    /// Wrap an existing pool with an entity access policy.
    pub fn with_entity_policy<H>(pool: B::Pool, policy: H) -> Self
    where
        H: crate::graphql::orm::EntityPolicy<B> + 'static,
    {
        let mut db = Self::base(pool, Self::default_schema_policy());
        db.inner_mut().entity_policy = Some(Arc::new(policy));
        db
    }

    /// Wrap an existing pool with a field access policy.
    pub fn with_field_policy<H>(pool: B::Pool, policy: H) -> Self
    where
        H: crate::graphql::orm::FieldPolicy<B> + 'static,
    {
        let mut db = Self::base(pool, Self::default_schema_policy());
        db.inner_mut().field_policy = Some(Arc::new(policy));
        db
    }

    /// Wrap an existing pool with a row access policy.
    pub fn with_row_policy<H>(pool: B::Pool, policy: H) -> Self
    where
        H: crate::graphql::orm::RowPolicy<B> + 'static,
    {
        let mut db = Self::base(pool, Self::default_schema_policy());
        db.inner_mut().row_policy = Some(Arc::new(policy));
        db
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    /// Wrap an existing pool with a pre-write input transform.
    pub fn with_write_input_transform<H>(pool: B::Pool, transform: H) -> Self
    where
        B: WriteBackend,
        H: crate::graphql::orm::WriteInputTransform<B> + 'static,
    {
        let transform: Arc<dyn crate::graphql::orm::WriteInputTransform<B>> = Arc::new(transform);
        let mut db = Self::base(pool, Self::default_schema_policy());
        db.inner_mut().write_input_transform = Some(Arc::new(transform));
        db
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    /// Wrap an existing pool with mutation hooks plus entity and field access policies.
    pub fn with_hooks<M, E, F>(
        pool: B::Pool,
        mutation_hook: M,
        entity_policy: E,
        field_policy: F,
    ) -> Self
    where
        B: WriteBackend,
        M: crate::graphql::orm::MutationHook<B> + 'static,
        E: crate::graphql::orm::EntityPolicy<B> + 'static,
        F: crate::graphql::orm::FieldPolicy<B> + 'static,
    {
        let mutation_hook: Arc<dyn crate::graphql::orm::MutationHook<B>> = Arc::new(mutation_hook);
        let mut db = Self::base(pool, Self::default_schema_policy());
        let inner = db.inner_mut();
        inner.mutation_hook = Some(Arc::new(mutation_hook));
        inner.entity_policy = Some(Arc::new(entity_policy));
        inner.field_policy = Some(Arc::new(field_policy));
        db
    }

    /// Return the backend pool used by generated code.
    ///
    /// # Panics
    ///
    /// A database view supplied to a snapshot policy has no pool. In an
    /// unwind build, the snapshot runner translates this refusal to
    /// `ReadSnapshotError::WriteRefused`. Use [`Self::try_pool`] for fallible
    /// access, including in builds configured to abort on panic.
    pub fn pool(&self) -> &B::Pool {
        self.try_pool()
            .unwrap_or_else(|_| std::panic::resume_unwind(Box::new(SnapshotPolicyPoolRefusal)))
    }

    /// Return the backend pool when this handle carries one.
    ///
    /// Snapshot policy views and their clones refuse access. An attempt
    /// made on the snapshot task also invalidates that snapshot.
    pub fn try_pool(&self) -> crate::Result<&B::Pool> {
        self.inner.pool.as_ref().ok_or_else(|| {
            #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
            if let Err(error) = crate::graphql::orm::ensure_sql_write_allowed() {
                return error;
            }
            crate::graphql::errors::sqlx_error_from_public(OrmPublicError::with_message(
                OrmErrorCode::Forbidden,
                "a read snapshot policy cannot access the database pool",
            ))
        })
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    pub(crate) fn snapshot_policy_view(&self) -> Self {
        let mut inner = self.inner.clone_with_pool(None);
        inner.externally_managed_backup_restore = self.backup_restore_is_externally_managed();
        Self {
            identity: HandleIdentity::fresh(),
            inner: Arc::new(inner),
        }
    }

    /// Whether another system owns backup and restore for this database handle.
    ///
    /// See [`DatabaseBuilder::externally_managed_backup_restore`].
    pub fn backup_restore_is_externally_managed(&self) -> bool {
        #[cfg(feature = "_mssql")]
        if let Some(pool) = &self.inner.pool
            && let Some(pool) = (pool as &dyn Any).downcast_ref::<mssql::MssqlPool>()
        {
            return pool.externally_managed_backup_restore;
        }
        self.inner.externally_managed_backup_restore
    }

    /// Configure who owns backup and restore for this database handle.
    ///
    /// See [`DatabaseBuilder::externally_managed_backup_restore`].
    pub fn with_externally_managed_backup_restore(mut self, enabled: bool) -> Self {
        let inner = self.inner_mut();
        inner.externally_managed_backup_restore = enabled;
        #[cfg(feature = "_mssql")]
        if let Some(pool) = &mut inner.pool
            && let Some(pool) = (pool as &mut dyn Any).downcast_mut::<mssql::MssqlPool>()
        {
            pool.externally_managed_backup_restore = enabled;
        }
        self
    }

    /// Return the schema ownership policy attached to this database handle.
    pub fn schema_policy(&self) -> SchemaPolicy {
        self.inner.schema_policy
    }

    /// Update the schema ownership policy in place.
    pub fn set_schema_policy(&mut self, schema_policy: SchemaPolicy) {
        self.inner_mut().schema_policy = schema_policy;
    }

    /// Return a copy of this handle with a different schema ownership policy.
    pub fn with_schema_policy(mut self, schema_policy: SchemaPolicy) -> Self {
        self.inner_mut().schema_policy = schema_policy;
        self
    }

    /// The host's label for the source this handle serves, if any.
    ///
    /// A [`compose_schema_roots!`](crate::compose_schema_roots) root set that
    /// declares `source_label: "..."` admits only a handle carrying the same
    /// label, so two root sets on one backend can never be served by each
    /// other's handle. The label grants no authority and is not sent to the
    /// database.
    pub fn source_label(&self) -> Option<&str> {
        self.inner.source_label.as_deref()
    }

    /// Return a copy of this handle labelled with the source it serves; see
    /// [`Self::source_label`].
    pub fn with_source_label(mut self, label: impl Into<String>) -> Self {
        self.inner_mut().source_label = Some(Arc::from(label.into()));
        self
    }

    /// Client page limits and the opt-in oversized-limit refusal policy.
    pub fn client_pagination_config(&self) -> crate::graphql::orm::ClientPaginationConfig {
        self.inner
            .pagination_config
            .into_client_policy(self.inner.refuse_oversized_limit)
            .with_max_offset(self.inner.max_page_offset)
    }

    /// Set whether oversized GraphQL page limits are refused instead of reduced.
    pub fn with_oversized_page_limit_refusal(mut self, refuse: bool) -> Self {
        self.inner_mut().refuse_oversized_limit = refuse;
        self
    }

    /// Whether schemas built from this handle render uncoded host callback
    /// errors as written; see
    /// [`UncodedCallbackMessages`](crate::graphql::errors::UncodedCallbackMessages).
    /// Off by default.
    pub fn exposes_uncoded_callback_messages(&self) -> bool {
        self.inner.expose_uncoded_callback_messages
    }

    /// Return a copy whose generated schemas render, or hide, the text of an
    /// uncoded entity-policy, row-policy, write-transform or mutation-hook
    /// error; see
    /// [`UncodedCallbackMessages`](crate::graphql::errors::UncodedCallbackMessages).
    ///
    /// The setting applies only to schemas built from the returned handle
    /// (or a clone of it) after the call. Off by default: an uncoded error is
    /// `INTERNAL_ERROR` with the default message.
    pub fn with_uncoded_callback_messages_exposed(mut self, expose: bool) -> Self {
        self.inner_mut().expose_uncoded_callback_messages = expose;
        self
    }

    /// Whether an unstreamable generated subscription selection is refused
    /// with `SUBSCRIPTION_SELECTION_UNSUPPORTED`; see
    /// [`DatabaseBuilder::subscription_selection_unsupported_code`].
    pub fn subscription_selection_unsupported_code_enabled(&self) -> bool {
        self.inner.subscription_selection_unsupported_code
    }

    /// Return a copy of this handle that refuses an unstreamable generated
    /// subscription selection with `SUBSCRIPTION_SELECTION_UNSUPPORTED`; see
    /// [`DatabaseBuilder::subscription_selection_unsupported_code`].
    pub fn with_subscription_selection_unsupported_code(mut self, enabled: bool) -> Self {
        self.inner_mut().subscription_selection_unsupported_code = enabled;
        self
    }

    /// Whether generated mutation root errors carry `extensions.outcome`; see
    /// [`DatabaseBuilder::mutation_error_outcome`].
    pub fn mutation_error_outcome_enabled(&self) -> bool {
        self.inner.mutation_error_outcome
    }

    /// Return a copy of this handle whose generated mutation root errors
    /// carry `extensions.outcome`; see [`DatabaseBuilder::mutation_error_outcome`].
    pub fn with_mutation_error_outcome(mut self, enabled: bool) -> Self {
        self.inner_mut().mutation_error_outcome = enabled;
        self
    }

    /// Whether generated GraphQL bulk writes narrow their targets by read
    /// visibility; see [`DatabaseBuilder::narrow_bulk_writes_to_read_visibility`].
    pub fn narrow_bulk_writes_to_read_visibility_enabled(&self) -> bool {
        self.inner.narrow_bulk_writes_to_read_visibility
    }

    /// Return a copy of this handle whose generated GraphQL bulk writes narrow
    /// their targets by read visibility; see
    /// [`DatabaseBuilder::narrow_bulk_writes_to_read_visibility`].
    pub fn with_narrow_bulk_writes_to_read_visibility(mut self, enabled: bool) -> Self {
        self.inner_mut().narrow_bulk_writes_to_read_visibility = enabled;
        self
    }

    /// Whether narrowed SQL Server bulk writes select their targets from
    /// snapshots instead of the serializable locking read; see
    /// [`DatabaseBuilder::mssql_snapshot_bulk_write_targets`].
    pub fn mssql_snapshot_bulk_write_targets_enabled(&self) -> bool {
        self.inner.mssql_snapshot_bulk_write_targets
    }

    /// Return a copy of this handle whose narrowed SQL Server bulk writes
    /// select their targets from snapshots; see
    /// [`DatabaseBuilder::mssql_snapshot_bulk_write_targets`].
    pub fn with_mssql_snapshot_bulk_write_targets(mut self, enabled: bool) -> Self {
        self.inner_mut().mssql_snapshot_bulk_write_targets = enabled;
        self
    }

    /// Set the largest client page offset served, or `None` for unbounded
    /// client offsets; see [`DatabaseBuilder::max_page_offset`].
    pub fn with_max_page_offset(mut self, max_offset: Option<i64>) -> Self {
        self.inner_mut().max_page_offset = max_offset;
        self
    }

    /// Return pagination defaults and caps used by generated connection resolvers.
    pub fn pagination_config(&self) -> PaginationConfig {
        self.inner.pagination_config
    }

    /// Update pagination defaults and caps in place.
    pub fn set_pagination_config(&mut self, pagination_config: PaginationConfig) {
        self.inner_mut().pagination_config = pagination_config;
    }

    /// Return a copy of this handle with different pagination defaults and caps.
    pub fn with_pagination_config(mut self, pagination_config: PaginationConfig) -> Self {
        self.inner_mut().pagination_config = pagination_config;
        self
    }

    /// Return the capacity of each per-entity event channel created from now on:
    /// how many events a generated `Changed` subscriber may fall behind before
    /// its stream ends with `SUBSCRIPTION_CONTINUITY_LOST`. Defaults to
    /// [`DEFAULT_EVENT_CHANNEL_CAPACITY`].
    pub fn event_channel_capacity(&self) -> usize {
        match self
            .inner
            .event_senders
            .capacity
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            0 => DEFAULT_EVENT_CHANNEL_CAPACITY,
            capacity => capacity,
        }
    }

    /// Set the event channel capacity for this database and every clone of it.
    ///
    /// It applies to channels created afterwards, so set it before the first
    /// subscription or event. A zero capacity selects the default. Memory is
    /// bounded by the capacity times the size of one event, per entity type.
    pub fn set_event_channel_capacity(&self, capacity: usize) {
        self.inner
            .event_senders
            .capacity
            .store(capacity, std::sync::atomic::Ordering::Relaxed);
    }

    /// The named system access this handle presents to policies, if any.
    ///
    /// Entity, row and field policies receive the handle a write or read runs
    /// on, so a policy calls this to tell a labelled worker or hook scope from
    /// a caller with no authority. `None` is not system authority.
    pub fn system_access(&self) -> Option<&crate::graphql::auth::SystemAccess> {
        self.inner.system_access.as_deref()
    }

    /// Return a copy of this handle that presents `access` to policies.
    ///
    /// Use it for a trusted worker, migration or internal tool: its
    /// repository calls and transactions still reach policies with
    /// `ctx = None` on the `Repository` surface, and the policy can now
    /// decide on the named access through [`Self::system_access`];
    /// repository field decisions receive it as `AccessContext::System`. The
    /// label grants nothing by itself: a policy that does not look at it
    /// decides exactly as before. Keep a labelled handle out of GraphQL schema
    /// data, where it would present the worker's name on client requests; a
    /// policy should also check that `ctx` is `None`.
    pub fn with_system_access(mut self, access: crate::graphql::auth::SystemAccess) -> Self {
        self.inner_mut().system_access = Some(Arc::new(access));
        self
    }

    /// The explicit authority this handle presents to policies: its named
    /// system access, if any. The ORM passes this value to every
    /// `*_with_authority` policy callback it makes on this handle; host code
    /// that calls a policy itself forwards it the same way. A handle never
    /// carries a mutation hook's originating request: that belongs to the
    /// hook's transaction.
    pub fn policy_authority(&self) -> crate::graphql::auth::PolicyAuthority<'_> {
        crate::graphql::auth::PolicyAuthority::new(self.inner.system_access.as_deref(), None)
    }

    /// This handle's identity.
    pub(crate) fn handle_identity(&self) -> HandleIdentity {
        self.identity
    }

    /// The detached generated writes tracked for this handle's database.
    pub(crate) fn detached_writes(&self) -> &Arc<DetachedWrites> {
        &self.inner.detached_writes
    }

    /// [`DatabaseBuilder::detached_write_concurrency`].
    pub fn detached_write_concurrency(&self) -> usize {
        self.inner.detached_writes.limit
    }

    /// How many generated writes are still finishing after their callers
    /// dropped them; see [`Self::drain_detached_writes`].
    pub fn detached_writes_in_flight(&self) -> usize {
        self.inner.detached_writes.in_flight()
    }

    /// Wait until no generated write is still finishing after its caller
    /// dropped it.
    ///
    /// A standalone generated write on a built-in backend that is cancelled
    /// once its commit has started keeps finishing the commit, its queued
    /// events and its deferred actions on a Tokio task. That task belongs to
    /// the runtime the write was polled on. Call this during graceful
    /// shutdown, after the server stops accepting requests and before the
    /// runtime is dropped: dropping a runtime ends unfinished detached work
    /// at its next await point. Writes detached while this waits are waited
    /// for too. Every handle cloned or derived from the same built database
    /// shares the count.
    ///
    /// This waits for deferred actions to finish and has no deadline of its
    /// own; wrap it in a shutdown timeout (for example
    /// `tokio::time::timeout`) if an action might stall.
    pub async fn drain_detached_writes(&self) {
        self.inner.detached_writes.drain().await;
    }

    /// How this handle's declared scope requirements are matched; see
    /// [`DatabaseBuilder::scope_matching`].
    pub fn scope_matching(&self) -> &crate::graphql::auth::ScopeMatching {
        &self.inner.scope_matching
    }

    /// The catalogue mode of [`Self::scope_matching`], for
    /// [`GraphqlOperationCatalog::with_scope_matching`](crate::graphql::orm::GraphqlOperationCatalog::with_scope_matching).
    pub fn scope_matching_mode(&self) -> crate::graphql::orm::GraphqlScopeMatchingMode {
        self.inner.scope_matching.mode()
    }

    /// Refuse a request that is not served with this handle's
    /// [`Self::scope_matching`].
    ///
    /// Every generated entity access runs this check before any SQL. A
    /// handwritten resolver on a schema built by hand, such as a
    /// `#[graphql_orm_custom_operations]` root, that reaches the pool, a
    /// repository or another resource without a generated entity access should
    /// call it first: its declared scopes were matched with the request's
    /// schema data ([`ScopeMatching::of_request`](crate::graphql::auth::ScopeMatching::of_request)),
    /// which falls back to exact matching when that data is missing.
    ///
    /// # Errors
    ///
    /// Returns `AUTHORIZATION_MISCONFIGURED` when the request's schema or
    /// request data carries a different value, or none while this handle uses
    /// a host matcher.
    pub fn admit_scope_matching(
        &self,
        ctx: &async_graphql::Context<'_>,
    ) -> async_graphql::Result<()> {
        self.inner.scope_matching.admit_request(ctx)
    }

    /// Set [`DatabaseBuilder::scope_matching`] on this handle.
    pub fn set_scope_matching(&mut self, scope_matching: crate::graphql::auth::ScopeMatching) {
        self.inner_mut().scope_matching = scope_matching;
    }

    /// Whether a generated GraphQL mutation presents its request's authority
    /// to policies for its mutation hook's nested operations; see
    /// [`DatabaseBuilder::propagate_request_authority_to_hooks`].
    pub fn propagates_request_authority_to_hooks(&self) -> bool {
        self.inner.propagate_request_authority_to_hooks
    }

    /// Set
    /// [`DatabaseBuilder::propagate_request_authority_to_hooks`] on this handle.
    pub fn with_request_authority_propagated_to_hooks(mut self, enabled: bool) -> Self {
        self.inner_mut().propagate_request_authority_to_hooks = enabled;
        self
    }

    /// Return a copy of this handle that presents no system access.
    pub fn without_system_access(mut self) -> Self {
        self.inner_mut().system_access = None;
        self
    }

    /// Return the maximum length of the `Keys` list a generated `<Entity>Changed`
    /// subscription accepts. A longer list is refused with `INVALID_INPUT` at
    /// admission. Defaults to [`DEFAULT_SUBSCRIPTION_KEY_LIMIT`].
    pub fn subscription_key_limit(&self) -> usize {
        self.inner.subscription_key_limit
    }

    /// Update the maximum `Keys` list length for generated `Changed` subscriptions in place.
    pub fn set_subscription_key_limit(&mut self, limit: usize) {
        self.inner_mut().subscription_key_limit = limit;
    }

    /// Return a copy of this handle with a different maximum `Keys` list length.
    pub fn with_subscription_key_limit(mut self, limit: usize) -> Self {
        self.inner_mut().subscription_key_limit = limit;
        self
    }

    /// Base period for event-independent subscriber authority checks on new Changed and CacheSync streams.
    /// Defaults to 30 seconds; each period adds independently chosen 0–10% jitter.
    pub fn subscription_authority_recheck_interval(&self) -> std::time::Duration {
        self.inner.subscription_authority_recheck_interval
    }

    /// Set the base authority-check period for new Changed and CacheSync streams on this handle.
    /// Values are clamped to 1–300 seconds. Existing streams retain their schedule.
    pub fn set_subscription_authority_recheck_interval(&mut self, interval: std::time::Duration) {
        self.inner_mut().subscription_authority_recheck_interval = interval.clamp(
            std::time::Duration::from_secs(1),
            std::time::Duration::from_secs(300),
        );
    }

    /// Return this handle configured with a clamped 1–300 second authority-check period.
    /// Clones inherit the setting; each new stream chooses independent positive jitter.
    pub fn with_subscription_authority_recheck_interval(
        mut self,
        interval: std::time::Duration,
    ) -> Self {
        self.set_subscription_authority_recheck_interval(interval);
        self
    }

    /// Return the authorization policy enforcement mode.
    pub fn authorization_mode(&self) -> AuthorizationMode {
        self.inner.authorization_mode
    }

    /// Update the authorization policy enforcement mode in place.
    pub fn set_authorization_mode(&mut self, authorization_mode: AuthorizationMode) {
        self.inner_mut().authorization_mode = authorization_mode;
    }

    /// Return a copy of this handle with a different authorization mode.
    pub fn with_authorization_mode(mut self, authorization_mode: AuthorizationMode) -> Self {
        self.inner_mut().authorization_mode = authorization_mode;
        self
    }

    /// Create a schema manager for explicit validation, planning, and migration application.
    pub fn schema(&self) -> SchemaManager<'_, B> {
        SchemaManager::new(self)
    }

    /// Enable change journal recording on supported generated write paths.
    pub fn with_change_journal(mut self) -> Self {
        self.inner_mut().change_journal_enabled = true;
        self
    }

    /// Set whether supported generated write paths record to the change journal.
    pub fn set_change_journal_enabled(&mut self, enabled: bool) {
        self.inner_mut().change_journal_enabled = enabled;
    }

    /// Return whether change journal recording is enabled on this handle.
    pub fn change_journal_enabled(&self) -> bool {
        self.inner.change_journal_enabled
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    /// Install or replace the mutation hook on this handle.
    pub fn set_mutation_hook<H>(&mut self, hook: H)
    where
        B: WriteBackend,
        H: crate::graphql::orm::MutationHook<B> + 'static,
    {
        let hook: Arc<dyn crate::graphql::orm::MutationHook<B>> = Arc::new(hook);
        self.inner_mut().mutation_hook = Some(Arc::new(hook));
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    /// Return the installed mutation hook, if any.
    pub fn mutation_hook(&self) -> Option<&Arc<dyn crate::graphql::orm::MutationHook<B>>>
    where
        B: WriteBackend,
    {
        self.inner
            .mutation_hook
            .as_ref()
            .and_then(|hook| hook.downcast_ref::<Arc<dyn crate::graphql::orm::MutationHook<B>>>())
    }

    /// Install or replace the entity access policy on this handle.
    pub fn set_entity_policy<H>(&mut self, policy: H)
    where
        H: crate::graphql::orm::EntityPolicy<B> + 'static,
    {
        self.inner_mut().entity_policy = Some(Arc::new(policy));
    }

    /// Return the installed entity access policy, if any.
    pub fn entity_policy(&self) -> Option<&Arc<dyn crate::graphql::orm::EntityPolicy<B>>> {
        self.inner.entity_policy.as_ref()
    }

    /// Install or replace the field access policy on this handle.
    pub fn set_field_policy<H>(&mut self, policy: H)
    where
        H: crate::graphql::orm::FieldPolicy<B> + 'static,
    {
        self.inner_mut().field_policy = Some(Arc::new(policy));
    }

    /// Return the installed field access policy, if any.
    pub fn field_policy(&self) -> Option<&Arc<dyn crate::graphql::orm::FieldPolicy<B>>> {
        self.inner.field_policy.as_ref()
    }

    /// Return whether read decisions for `(entity_name, field_name, policy_key)`
    /// are declared independent of the loaded record.
    ///
    /// Returns `true` when no field policy provider is installed.
    pub fn is_read_field_row_independent(
        &self,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
    ) -> bool {
        self.inner.field_policy.as_ref().is_none_or(|policy| {
            policy.is_read_field_row_independent(entity_name, field_name, policy_key)
        })
    }

    /// Install or replace the row access policy on this handle.
    pub fn set_row_policy<H>(&mut self, policy: H)
    where
        H: crate::graphql::orm::RowPolicy<B> + 'static,
    {
        self.inner_mut().row_policy = Some(Arc::new(policy));
    }

    /// Refuse exposed generated Keyset roots the installed row policy declares
    /// it cannot serve.
    ///
    /// Generated `schema_roots!` builders run this check: `try_schema_builder`
    /// returns the error and `schema_builder` panics with it. A schema built
    /// directly with `Schema::build` skips it, so hand-built schemas should
    /// call this with their operation catalog and entity metadata. Roots left
    /// [`crate::graphql::orm::ReadVisibilityCapability::Unknown`] pass; see
    /// [`Self::keyset_read_policy_diagnostics`].
    ///
    /// # Errors
    /// Returns the first exposed Keyset root whose entity the row policy
    /// declares [`crate::graphql::orm::ReadVisibilityCapability::ResidualOnly`],
    /// or whose entity is missing from `entities`.
    pub fn validate_keyset_read_policies(
        &self,
        catalog: &crate::graphql::orm::GraphqlOperationCatalog,
        entities: &[&crate::graphql::orm::EntityMetadata],
    ) -> std::result::Result<(), crate::graphql::orm::KeysetReadPolicyError> {
        match self
            .keyset_read_policy_diagnostics(catalog, entities)
            .into_iter()
            .find(crate::graphql::orm::KeysetReadPolicyError::refuses_registration)
        {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Report every exposed generated Keyset root the installed row policy has
    /// not declared it can serve.
    ///
    /// This includes roots refused by [`Self::validate_keyset_read_policies`]
    /// and roots whose entity the policy leaves
    /// [`crate::graphql::orm::ReadVisibilityCapability::Unknown`], which may
    /// refuse every GraphQL request. Hosts can log these at startup, or treat
    /// a non-empty result as an error for a strict check. With no row policy
    /// installed, missing entity metadata is reported, and outside
    /// `LegacyPermissive` so is every root whose entity declares a read policy
    /// key.
    pub fn keyset_read_policy_diagnostics(
        &self,
        catalog: &crate::graphql::orm::GraphqlOperationCatalog,
        entities: &[&crate::graphql::orm::EntityMetadata],
    ) -> Vec<crate::graphql::orm::KeysetReadPolicyError> {
        crate::graphql::orm::keyset_read_policy_findings(
            self.inner.row_policy.as_deref(),
            self.inner.authorization_mode != AuthorizationMode::LegacyPermissive,
            catalog,
            entities,
        )
    }

    /// Return the installed row access policy, if any.
    pub fn row_policy(&self) -> Option<&Arc<dyn crate::graphql::orm::RowPolicy<B>>> {
        self.inner.row_policy.as_ref()
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    /// Install or replace the pre-write input transform on this handle.
    pub fn set_write_input_transform<H>(&mut self, transform: H)
    where
        B: WriteBackend,
        H: crate::graphql::orm::WriteInputTransform<B> + 'static,
    {
        let transform: Arc<dyn crate::graphql::orm::WriteInputTransform<B>> = Arc::new(transform);
        self.inner_mut().write_input_transform = Some(Arc::new(transform));
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    /// Return the installed pre-write input transform, if any.
    pub fn write_input_transform(
        &self,
    ) -> Option<&Arc<dyn crate::graphql::orm::WriteInputTransform<B>>>
    where
        B: WriteBackend,
    {
        self.inner
            .write_input_transform
            .as_ref()
            .and_then(|transform| {
                transform.downcast_ref::<Arc<dyn crate::graphql::orm::WriteInputTransform<B>>>()
            })
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    /// Install or replace the handler for errors after a mutation commits.
    pub fn set_post_commit_error_handler<H>(&mut self, handler: H)
    where
        B: WriteBackend,
        H: crate::graphql::orm::PostCommitErrorHandler<B> + 'static,
    {
        let handler: Arc<dyn crate::graphql::orm::PostCommitErrorHandler<B>> = Arc::new(handler);
        self.inner_mut().post_commit_error_handler = Some(Arc::new(handler));
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    /// Return the installed post-commit error handler, if any.
    pub fn post_commit_error_handler(
        &self,
    ) -> Option<&Arc<dyn crate::graphql::orm::PostCommitErrorHandler<B>>>
    where
        B: WriteBackend,
    {
        self.inner
            .post_commit_error_handler
            .as_ref()
            .and_then(|handler| {
                handler.downcast_ref::<Arc<dyn crate::graphql::orm::PostCommitErrorHandler<B>>>()
            })
    }

    /// Register or replace the broadcast sender for event type `T`.
    ///
    /// Replacing the channel retires the existing Changed replay stream for that type.
    pub fn register_event_sender<T>(&self, sender: tokio::sync::broadcast::Sender<T>)
    where
        T: Clone + Send + Sync + 'static,
    {
        let mut streams = self
            .inner
            .event_senders
            .changed_replay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(stream) = streams
            .get(&TypeId::of::<T>())
            .and_then(|stream| {
                stream
                    .downcast_ref::<Arc<crate::graphql::subscriptions::replay::ChangedReplay<T>>>()
            })
            .filter(|stream| !stream.matches(&sender))
        {
            stream.retire();
            streams.remove(&TypeId::of::<T>());
        }
        let mut senders = match self.inner.event_senders.senders.write() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        senders.insert(TypeId::of::<T>(), Box::new(sender));
    }

    /// Return the broadcast sender for event type `T`, creating it if absent.
    pub fn ensure_event_sender<T>(&self) -> tokio::sync::broadcast::Sender<T>
    where
        T: Clone + Send + Sync + 'static,
    {
        if let Some(sender) = self.event_sender::<T>() {
            return sender;
        }

        let mut senders = match self.inner.event_senders.senders.write() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };

        if let Some(sender) = senders
            .get(&TypeId::of::<T>())
            .and_then(|sender| sender.downcast_ref::<tokio::sync::broadcast::Sender<T>>())
        {
            return sender.clone();
        }

        let (sender, _) = tokio::sync::broadcast::channel(self.event_channel_capacity());
        senders.insert(TypeId::of::<T>(), Box::new(sender.clone()));
        sender
    }

    /// Return the registered broadcast sender for event type `T`, if any.
    pub fn event_sender<T>(&self) -> Option<tokio::sync::broadcast::Sender<T>>
    where
        T: Clone + Send + Sync + 'static,
    {
        let senders = match self.inner.event_senders.senders.read() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        senders
            .get(&TypeId::of::<T>())
            .and_then(|sender| sender.downcast_ref::<tokio::sync::broadcast::Sender<T>>())
            .cloned()
    }

    pub(crate) fn changed_replay<T>(
        &self,
    ) -> (
        Arc<crate::graphql::subscriptions::replay::ChangedReplay<T>>,
        tokio::sync::broadcast::Sender<T>,
    )
    where
        T: Clone + Send + Sync + 'static,
    {
        use crate::graphql::subscriptions::replay::ChangedReplay;
        let mut streams = self
            .inner
            .event_senders
            .changed_replay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let sender = self.ensure_event_sender::<T>();
        if let Some(stream) = streams
            .get(&TypeId::of::<T>())
            .and_then(|stream| stream.downcast_ref::<Arc<ChangedReplay<T>>>())
            .filter(|stream| stream.matches(&sender))
        {
            return (stream.clone(), sender);
        }

        let stream = ChangedReplay::new(&sender);
        streams.insert(TypeId::of::<T>(), Box::new(stream.clone()));
        (stream, sender)
    }

    /// Enable same-table companion `Changed` witnesses for projection `P`.
    ///
    /// Companion witnesses are disabled by default so hosts without companion
    /// subscriptions pay no projection or upward-propagation cost on write
    /// paths. Enablement is stored on the shared event bus and therefore
    /// applies across every clone and derived handle (such as
    /// [`Self::with_schema_policy`] and [`Self::with_source_label`]) created
    /// from the same [`Database`].
    ///
    /// Call this during application startup before serving subscriptions.
    pub fn enable_changed_companion<P>(&self)
    where
        P: crate::graphql::orm::Entity + 'static,
    {
        let mut companions = match self.inner.event_senders.enabled_changed_companions.write() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        companions.insert(TypeId::of::<P>());
        self.inner
            .event_senders
            .has_enabled_changed_companions
            .store(true, std::sync::atomic::Ordering::Release);
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    pub(crate) fn is_changed_companion_enabled<P: 'static>(&self) -> bool {
        if !self
            .inner
            .event_senders
            .has_enabled_changed_companions
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return false;
        }
        let companions = match self.inner.event_senders.enabled_changed_companions.read() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        companions.contains(&TypeId::of::<P>())
    }

    /// Broadcast an event, creating the channel for its type if needed.
    pub fn emit_event<T>(&self, event: T)
    where
        T: Clone + Send + Sync + 'static,
    {
        let sender = self.ensure_event_sender::<T>();
        let _ = sender.send(event);
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    /// Send a post-commit action failure to the configured handler or trace it at error level.
    pub async fn report_post_commit_error(&self, error: String)
    where
        B: WriteBackend,
    {
        if let Some(handler) = self.post_commit_error_handler() {
            handler.on_post_commit_error(self, &error).await;
        } else {
            // The text is the failed action's own error, never a row.
            tracing::error!(
                target: "graphql_orm::post_commit",
                error = %error,
                "graphql-orm post-commit action failed"
            );
        }
    }

    /// Check entity access for the given operation and surface under this handle's authority.
    ///
    /// # Errors
    ///
    /// Returns a policy error or an authorization configuration error when a required provider is missing.
    pub async fn can_access_entity(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        kind: crate::graphql::orm::EntityAccessKind,
        surface: crate::graphql::orm::EntityAccessSurface,
    ) -> async_graphql::Result<bool> {
        self.can_access_entity_as(
            self.policy_authority(),
            ctx,
            entity_name,
            policy_key,
            kind,
            surface,
        )
        .await
    }

    /// [`Self::can_access_entity`] under an explicit authority: a transaction's own
    /// checks pass the authority of that transaction.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn can_access_entity_as(
        &self,
        authority: crate::graphql::auth::PolicyAuthority<'_>,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        kind: crate::graphql::orm::EntityAccessKind,
        surface: crate::graphql::orm::EntityAccessSurface,
    ) -> async_graphql::Result<bool> {
        // A request must be served with this handle's host scope matcher; a
        // missing one would silently fall back to exact matching.
        if let Some(ctx) = ctx {
            self.inner.scope_matching.admit_request(ctx)?;
        }
        if kind == crate::graphql::orm::EntityAccessKind::Write
            && !self.inner.schema_policy.allows_entity_writes()
        {
            return Ok(false);
        }
        if surface == crate::graphql::orm::EntityAccessSurface::RetentionMaintenance
            && self.inner.entity_policy.is_none()
        {
            return Err(OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured)
                .with_internal(format!(
                    "retention maintenance for entity {entity_name} requires an entity policy provider"
                ))
                .into_graphql_error());
        }

        if let Some(policy) = &self.inner.entity_policy {
            let authority = authority.resolve_policy_clock(ctx);
            return policy
                .can_access_entity_with_authority(
                    authority,
                    ctx,
                    self,
                    entity_name,
                    policy_key,
                    kind,
                    surface,
                )
                .await;
        }
        missing_policy_access(self.inner.authorization_mode, PolicyScope::Entity, policy_key.is_some(), || {
            format!("entity {entity_name} declares a policy key but no entity policy provider is registered")
        })
        .map_err(OrmPublicError::into_graphql_error)
    }

    /// Require entity access for the given operation and surface under this handle's authority.
    ///
    /// # Errors
    ///
    /// Returns an error for denied access, policy failure, or a write attempted inside a read snapshot.
    pub async fn ensure_entity_access(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        kind: crate::graphql::orm::EntityAccessKind,
        surface: crate::graphql::orm::EntityAccessSurface,
    ) -> async_graphql::Result<()> {
        self.ensure_entity_access_as(
            self.policy_authority(),
            ctx,
            entity_name,
            policy_key,
            kind,
            surface,
        )
        .await
    }

    /// [`Self::ensure_entity_access`] under an explicit authority: a transaction's own
    /// checks pass the authority of that transaction.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn ensure_entity_access_as(
        &self,
        authority: crate::graphql::auth::PolicyAuthority<'_>,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        kind: crate::graphql::orm::EntityAccessKind,
        surface: crate::graphql::orm::EntityAccessSurface,
    ) -> async_graphql::Result<()> {
        #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
        if kind == crate::graphql::orm::EntityAccessKind::Write {
            crate::graphql::orm::ensure_write_allowed()
                .map_err(OrmPublicError::into_graphql_error)?;
        }
        if self
            .can_access_entity_as(authority, ctx, entity_name, policy_key, kind, surface)
            .await?
        {
            Ok(())
        } else {
            Err(OrmPublicError::forbidden().into_graphql_error())
        }
    }

    /// Check whether a GraphQL request may read a field on the optional record.
    ///
    /// # Errors
    ///
    /// Returns a policy error or an authorization configuration error when a required provider is missing.
    pub async fn can_read_field(
        &self,
        ctx: &async_graphql::Context<'_>,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
        record: Option<&(dyn Any + Send + Sync)>,
    ) -> async_graphql::Result<bool> {
        if let Some(policy) = &self.inner.field_policy {
            return policy
                .can_read_field(ctx, self, entity_name, field_name, policy_key, record)
                .await;
        }
        missing_policy_access(self.inner.authorization_mode, PolicyScope::Field, policy_key.is_some(), || {
            format!("field {entity_name}.{field_name} declares a policy key but no field policy provider is registered")
        })
        .map_err(OrmPublicError::into_graphql_error)
    }

    /// Check whether a GraphQL request may write a field with the optional input value.
    ///
    /// # Errors
    ///
    /// Returns a policy error or an authorization configuration error when a required provider is missing.
    pub async fn can_write_field(
        &self,
        ctx: &async_graphql::Context<'_>,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
        record: Option<&(dyn Any + Send + Sync)>,
        value: Option<&(dyn Any + Send + Sync)>,
    ) -> async_graphql::Result<bool> {
        if !self.inner.schema_policy.allows_entity_writes() {
            return Ok(false);
        }
        if let Some(policy) = &self.inner.field_policy {
            return policy
                .can_write_field(
                    ctx,
                    self,
                    entity_name,
                    field_name,
                    policy_key,
                    record,
                    value,
                )
                .await;
        }
        missing_policy_access(self.inner.authorization_mode, PolicyScope::Field, policy_key.is_some(), || {
            format!("field {entity_name}.{field_name} declares a write policy key but no field policy provider is registered")
        })
        .map_err(OrmPublicError::into_graphql_error)
    }

    /// Check a generated mutation input, rejecting denial unless its field
    /// policy explicitly opts into legacy input omission.
    ///
    /// Returns `false` only when the caller must discard the denied input.
    /// Policy errors always propagate; the opt-out never grants a field write.
    pub async fn check_field_write(
        &self,
        ctx: &async_graphql::Context<'_>,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
        record: Option<&(dyn Any + Send + Sync)>,
        value: Option<&(dyn Any + Send + Sync)>,
    ) -> async_graphql::Result<bool> {
        let allowed = self
            .can_write_field(ctx, entity_name, field_name, policy_key, record, value)
            .await?;
        if allowed
            || self
                .inner
                .field_policy
                .as_ref()
                .is_some_and(|policy| policy.ignore_denied_field_write(entity_name, field_name))
        {
            Ok(allowed)
        } else {
            Err(OrmPublicError::field_write_denied(field_name).into_graphql_error())
        }
    }

    /// Require permission to read a field in a GraphQL request.
    ///
    /// # Errors
    ///
    /// Returns a forbidden error on denial or propagates the field access check's error.
    pub async fn ensure_readable_field(
        &self,
        ctx: &async_graphql::Context<'_>,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
        record: Option<&(dyn Any + Send + Sync)>,
    ) -> async_graphql::Result<()> {
        if self
            .can_read_field(ctx, entity_name, field_name, policy_key, record)
            .await?
        {
            Ok(())
        } else {
            Err(OrmPublicError::forbidden().into_graphql_error())
        }
    }

    /// Require permission to write the supplied field value in a GraphQL request.
    ///
    /// # Errors
    ///
    /// Returns a field-write-denied error on denial or propagates the field access check's error.
    pub async fn ensure_writable_field(
        &self,
        ctx: &async_graphql::Context<'_>,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
        record: Option<&(dyn Any + Send + Sync)>,
        value: Option<&(dyn Any + Send + Sync)>,
    ) -> async_graphql::Result<()> {
        if self
            .can_write_field(ctx, entity_name, field_name, policy_key, record, value)
            .await?
        {
            Ok(())
        } else {
            Err(OrmPublicError::field_write_denied(field_name).into_graphql_error())
        }
    }

    /// Authorize a field selected through the repository surface.
    ///
    /// # Errors
    ///
    /// Returns a safe forbidden or authorization-misconfiguration error when
    /// the configured repository field policy does not authorize the read.
    pub async fn ensure_repository_readable_field(
        &self,
        access: Option<crate::graphql::auth::AccessContext<'_>>,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
        record: Option<&(dyn Any + Send + Sync)>,
    ) -> Result<(), OrmPublicError> {
        let access = self.repository_access(access);
        let allowed = if let Some(policy) = &self.inner.field_policy {
            policy
                .can_read_repository_field_with_authority(
                    self.policy_authority(),
                    access,
                    self,
                    entity_name,
                    field_name,
                    policy_key,
                    record,
                )
                .await
                .map_err(OrmPublicError::from_callback)?
        } else {
            missing_policy_access(
                self.inner.authorization_mode,
                PolicyScope::Field,
                policy_key.is_some(),
                || {
                    format!(
                        "field {entity_name}.{field_name} declares a repository read policy but no field policy provider is registered"
                    )
                },
            )?
        };
        if allowed {
            Ok(())
        } else {
            Err(OrmPublicError::forbidden())
        }
    }

    /// The access a repository field decision is asked with: the caller's
    /// explicit context, or this handle's named system access.
    fn repository_access<'a>(
        &'a self,
        access: Option<crate::graphql::auth::AccessContext<'a>>,
    ) -> Option<crate::graphql::auth::AccessContext<'a>> {
        access.or_else(|| {
            self.inner
                .system_access
                .as_deref()
                .map(crate::graphql::auth::AccessContext::System)
        })
    }

    /// Authorize a field supplied through an ordinary Rust repository input.
    ///
    /// # Errors
    ///
    /// Returns a safe forbidden or authorization-misconfiguration error when
    /// the schema policy or configured repository field policy denies the write.
    /// A field denial names the public field, as the GraphQL write path does
    /// (`deniedWriteField`): the caller is trusted Rust code that chose it.
    pub async fn ensure_repository_writable_field(
        &self,
        access: Option<crate::graphql::auth::AccessContext<'_>>,
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
        record: Option<&(dyn Any + Send + Sync)>,
        value: Option<&(dyn Any + Send + Sync)>,
    ) -> Result<(), OrmPublicError> {
        if !self.inner.schema_policy.allows_entity_writes() {
            return Err(OrmPublicError::forbidden());
        }
        let access = self.repository_access(access);
        let allowed = if let Some(policy) = &self.inner.field_policy {
            policy
                .can_write_repository_field_with_authority(
                    self.policy_authority(),
                    access,
                    self,
                    entity_name,
                    field_name,
                    policy_key,
                    record,
                    value,
                )
                .await
                .map_err(OrmPublicError::from_callback)?
        } else {
            missing_policy_access(
                self.inner.authorization_mode,
                PolicyScope::Field,
                policy_key.is_some(),
                || {
                    format!(
                        "field {entity_name}.{field_name} declares a repository write policy but no field policy provider is registered"
                    )
                },
            )?
        };
        if allowed {
            Ok(())
        } else {
            Err(OrmPublicError::field_write_denied(field_name))
        }
    }

    /// Enable bounded authorized scans. Keep the encryption key stable across
    /// instances if continuation must survive restarts or load balancing.
    pub fn with_authorized_scan_config(
        mut self,
        config: crate::graphql::orm::AuthorizedScanConfig,
    ) -> Self {
        self.inner_mut().scan_config = Some(config);
        self
    }

    /// Return the bounded authorized scan configuration, if enabled.
    pub fn authorized_scan_config(&self) -> Option<&crate::graphql::orm::AuthorizedScanConfig> {
        self.inner.scan_config.as_ref()
    }

    /// Return the host [`ScanCursorBinding`](crate::graphql::orm::ScanCursorBinding)
    /// attached to this database handle, if any.
    pub fn scan_cursor_binding(&self) -> Option<&crate::graphql::orm::ScanCursorBinding> {
        self.inner.scan_cursor_binding.as_deref()
    }

    /// Return a copy of this handle that contributes `binding` to every `goms2`
    /// authorized scan cursor opened or issued on it, including generated
    /// repository `Entity::authorized_scan` calls.
    ///
    /// Use this on scoped repository handles (for example per-tenant or
    /// per-worker handles, like [`Self::with_system_access`]). Do not install a
    /// single caller's binding on a globally shared GraphQL schema `Database`;
    /// on the GraphQL surface, attach per-request
    /// [`ScanCursorBinding`](crate::graphql::orm::ScanCursorBinding) in
    /// `async_graphql::Request::data` or configure
    /// [`AuthorizedScanConfig::with_binding_fn`](crate::graphql::orm::AuthorizedScanConfig::with_binding_fn).
    pub fn with_scan_cursor_binding(
        mut self,
        binding: impl Into<crate::graphql::orm::ScanCursorBinding>,
    ) -> Self {
        self.inner_mut().scan_cursor_binding = Some(Arc::new(binding.into()));
        self
    }

    /// Enable context-bound authorized pages
    /// (`EntityQuery::fetch_authorized_page`). Every replica that serves the
    /// same pages needs the same keys; see
    /// [`AuthorizedPageKeys`](crate::graphql::orm::AuthorizedPageKeys) for
    /// key custody and rotation.
    pub fn with_authorized_page_config(
        mut self,
        config: crate::graphql::orm::AuthorizedPageConfig,
    ) -> Self {
        self.inner_mut().page_config = Some(Arc::new(config));
        self
    }

    /// The installed context-bound page configuration, if any.
    pub fn authorized_page_config(&self) -> Option<&crate::graphql::orm::AuthorizedPageConfig> {
        self.inner.page_config.as_deref()
    }

    /// Observe SQL text (without bind values) and database rows fetched by
    /// EntityQuery, projection, relation-loader and aggregate-page reads. Intended for diagnostics and query-behavior tests.
    pub fn with_read_query_observer(
        mut self,
        observer: impl crate::graphql::orm::ReadQueryObserver + 'static,
    ) -> Self {
        self.inner_mut().read_observer = Some(Arc::new(observer));
        self
    }

    /// Report the lifecycle timing of every ORM-managed write transaction
    /// begun through this handle and its clones to `observer`; see
    /// [`TransactionObserver`]. Replaces any observer installed before.
    ///
    /// The observer runs inline when each transaction ends, so keep it fast
    /// and non-blocking. Without one, transactions are not timed.
    pub fn with_transaction_observer(
        mut self,
        observer: impl TransactionObserver + 'static,
    ) -> Self {
        self.inner_mut().transaction_observer = Some(Arc::new(observer));
        self
    }

    /// Whether a [`TransactionObserver`] is installed on this handle.
    pub fn has_transaction_observer(&self) -> bool {
        self.inner.transaction_observer.is_some()
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    pub(crate) fn transaction_probe_clock(
        &self,
        mode: crate::graphql::orm::TransactionMode,
    ) -> ProbeClock {
        ProbeClock::start(self.inner.transaction_observer.as_ref(), mode)
    }

    pub(crate) fn observe_read(&self, sql: &str, rows: usize) {
        if let Some(observer) = &self.inner.read_observer {
            observer.on_read(sql, rows);
        }
    }

    pub(crate) async fn can_read_deleted_preimage(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: crate::graphql::orm::EntityAccessSurface,
        row: &(dyn Any + Send + Sync),
    ) -> async_graphql::Result<bool> {
        match &self.inner.row_policy {
            Some(policy) => {
                policy
                    .can_read_deleted_preimage(ctx, self, entity_name, policy_key, surface, row)
                    .await
            }
            None => Ok(false),
        }
    }

    /// Ask the installed row policy whether a committed relation transition may
    /// be disclosed to its former target. Without a row policy, deny.
    pub(crate) async fn can_read_relation_transition(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        transition: &crate::graphql::orm::RelationTransition,
        source_row: &(dyn Any + Send + Sync),
        former_target_row: &(dyn Any + Send + Sync),
    ) -> async_graphql::Result<bool> {
        match &self.inner.row_policy {
            Some(policy) => {
                policy
                    .can_read_relation_transition(
                        ctx,
                        self,
                        crate::graphql::orm::EntityAccessSurface::GraphqlSubscription,
                        transition,
                        source_row,
                        former_target_row,
                    )
                    .await
            }
            None => Ok(false),
        }
    }

    /// Resolve and validate request-local read visibility. This does not grant
    /// entity, operation, scope, or field access.
    pub async fn read_visibility<T: crate::graphql::orm::Entity + 'static>(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        surface: crate::graphql::orm::EntityAccessSurface,
    ) -> async_graphql::Result<crate::graphql::orm::ReadVisibility> {
        self.read_visibility_as::<T>(self.policy_authority(), ctx, surface)
            .await
    }

    /// [`Self::read_visibility`] under an explicit authority: a transaction's own
    /// checks pass the authority of that transaction.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn read_visibility_as<T: crate::graphql::orm::Entity + 'static>(
        &self,
        authority: crate::graphql::auth::PolicyAuthority<'_>,
        ctx: Option<&async_graphql::Context<'_>>,
        surface: crate::graphql::orm::EntityAccessSurface,
    ) -> async_graphql::Result<crate::graphql::orm::ReadVisibility> {
        let visibility = self
            .read_visibility_for(authority, T::metadata(), ctx, surface)
            .await?;
        visibility.validate::<T, B>()?;
        Ok(visibility)
    }

    /// Resolve and validate request-local read visibility for a generated
    /// relation, combining the target entity's [`Self::read_visibility`] with
    /// any opt-in relation-scoped [`ReadPredicate`](crate::graphql::orm::ReadPredicate)
    /// returned by [`RowPolicy::relation_read_predicate`](crate::graphql::orm::RowPolicy::relation_read_predicate).
    ///
    /// The relation-scoped predicate only narrows the target's visibility for
    /// this relation; it never alters the target entity's global visibility or
    /// root-query audience, and never suppresses residual row-callback checks.
    pub async fn relation_read_visibility<T: crate::graphql::orm::Entity + 'static>(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        scope: crate::graphql::orm::RelationReadScope,
    ) -> async_graphql::Result<crate::graphql::orm::ReadVisibility> {
        self.relation_read_visibility_as::<T>(self.policy_authority(), ctx, scope)
            .await
    }

    /// [`Self::relation_read_visibility`] under an explicit authority.
    pub(crate) async fn relation_read_visibility_as<T: crate::graphql::orm::Entity + 'static>(
        &self,
        authority: crate::graphql::auth::PolicyAuthority<'_>,
        ctx: Option<&async_graphql::Context<'_>>,
        scope: crate::graphql::orm::RelationReadScope,
    ) -> async_graphql::Result<crate::graphql::orm::ReadVisibility> {
        let visibility = self
            .read_visibility_as::<T>(authority, ctx, scope.surface())
            .await?;
        let Some(policy) = &self.inner.row_policy else {
            return Ok(visibility);
        };
        let Some(predicate) = policy
            .relation_read_predicate(authority, ctx, self, scope)
            .await?
        else {
            return Ok(visibility);
        };
        visibility.narrow::<T, B>(predicate)
    }

    /// Resolve the installed row policy's optional SQL prefilter for the
    /// target rows of a generated GraphQL write; see
    /// [`RowPolicy::write_target_prefilter`](crate::graphql::orm::RowPolicy::write_target_prefilter).
    /// `None` without a row policy or when the policy declares none.
    pub async fn write_target_prefilter<T: crate::graphql::orm::Entity + 'static>(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        surface: crate::graphql::orm::EntityAccessSurface,
    ) -> async_graphql::Result<Option<crate::graphql::orm::ReadPredicate>> {
        let Some(policy) = &self.inner.row_policy else {
            return Ok(None);
        };
        let metadata = T::metadata();
        let Some(predicate) = policy
            .write_target_prefilter(
                ctx,
                self,
                metadata.entity_name,
                metadata.write_policy,
                surface,
            )
            .await?
        else {
            return Ok(None);
        };
        // A predicate built for another entity or backend fails closed.
        crate::graphql::orm::ReadVisibility::Prefilter(predicate.clone()).validate::<T, B>()?;
        Ok(Some(predicate))
    }

    pub(crate) async fn projection_read_visibility<P: crate::graphql::orm::ReadProjection<B>>(
        &self,
        authority: crate::graphql::auth::PolicyAuthority<'_>,
    ) -> async_graphql::Result<crate::graphql::orm::ReadVisibility> {
        use crate::graphql::orm::Entity;
        let visibility = self
            .read_visibility_for(
                authority,
                P::Entity::metadata(),
                None,
                crate::graphql::orm::EntityAccessSurface::Repository,
            )
            .await?;
        visibility.validate_table(
            B::DIALECT,
            <P::Entity as crate::graphql::orm::DatabaseEntity>::TABLE_NAME,
        )?;
        visibility.validate_identity(P::entity_type_id(), B::DIALECT)?;
        Ok(visibility)
    }

    pub(crate) async fn aggregate_read_visibility_as<T, A>(
        &self,
        authority: crate::graphql::auth::PolicyAuthority<'_>,
        ctx: Option<&async_graphql::Context<'_>>,
    ) -> async_graphql::Result<crate::graphql::orm::ReadVisibility>
    where
        T: crate::graphql::orm::Entity,
        A: crate::graphql::orm::TypedAggregateField<T>,
    {
        let surface = if ctx.is_some() {
            crate::graphql::orm::EntityAccessSurface::GraphqlQuery
        } else {
            crate::graphql::orm::EntityAccessSurface::Repository
        };
        let visibility = self
            .read_visibility_for(authority, T::metadata(), ctx, surface)
            .await?;
        visibility.validate_table(B::DIALECT, T::TABLE_NAME)?;
        visibility.validate_identity(A::entity_type_id(), B::DIALECT)?;
        Ok(visibility)
    }

    async fn read_visibility_for(
        &self,
        authority: crate::graphql::auth::PolicyAuthority<'_>,
        metadata: &'static crate::graphql::orm::EntityMetadata,
        ctx: Option<&async_graphql::Context<'_>>,
        surface: crate::graphql::orm::EntityAccessSurface,
    ) -> async_graphql::Result<crate::graphql::orm::ReadVisibility> {
        use crate::graphql::orm::ReadVisibility;
        let authority = authority.resolve_policy_clock(ctx);
        let visibility = if let Some(policy) = &self.inner.row_policy {
            policy
                .read_visibility_with_authority(
                    authority,
                    ctx,
                    self,
                    metadata.entity_name,
                    metadata.read_policy,
                    surface,
                )
                .await?
        } else if missing_policy_access(
            self.inner.authorization_mode,
            PolicyScope::Row,
            metadata.read_policy.is_some(),
            || {
                format!(
                    "entity {} declares a row policy key but no row policy provider is registered",
                    metadata.entity_name
                )
            },
        )
        .map_err(OrmPublicError::into_graphql_error)?
        {
            ReadVisibility::Unrestricted
        } else {
            // Defer every row to `can_read_row`, so list and point reads share
            // one decision when the explicit mode denies a missing provider.
            ReadVisibility::CallbackOnly
        };
        Ok(visibility)
    }

    /// Check row visibility on the given access surface under this handle's authority.
    ///
    /// # Errors
    ///
    /// Returns a policy error or an authorization configuration error when a required provider is missing.
    pub async fn can_read_row(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: crate::graphql::orm::EntityAccessSurface,
        row: &(dyn Any + Send + Sync),
    ) -> async_graphql::Result<bool> {
        self.can_read_row_as(
            self.policy_authority(),
            ctx,
            entity_name,
            policy_key,
            surface,
            row,
        )
        .await
    }

    /// [`Self::can_read_row`] under an explicit authority: a transaction's own
    /// checks pass the authority of that transaction.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn can_read_row_as(
        &self,
        authority: crate::graphql::auth::PolicyAuthority<'_>,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: crate::graphql::orm::EntityAccessSurface,
        row: &(dyn Any + Send + Sync),
    ) -> async_graphql::Result<bool> {
        if let Some(policy) = &self.inner.row_policy {
            let authority = authority.resolve_policy_clock(ctx);
            return policy
                .can_read_row_with_authority(
                    authority,
                    ctx,
                    self,
                    entity_name,
                    policy_key,
                    surface,
                    row,
                )
                .await;
        }
        missing_policy_access(self.inner.authorization_mode, PolicyScope::Row, policy_key.is_some(), || {
            format!("entity {entity_name} declares a row policy key but no row policy provider is registered")
        })
        .map_err(OrmPublicError::into_graphql_error)
    }

    /// Check permission to write a row on the given access surface under this handle's authority.
    ///
    /// # Errors
    ///
    /// Returns a policy error or an authorization configuration error when a required provider is missing.
    pub async fn can_write_row(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: crate::graphql::orm::EntityAccessSurface,
        row: &(dyn Any + Send + Sync),
    ) -> async_graphql::Result<bool> {
        self.can_write_row_as(
            self.policy_authority(),
            ctx,
            entity_name,
            policy_key,
            surface,
            row,
        )
        .await
    }

    /// [`Self::can_write_row`] under an explicit authority: a transaction's own
    /// checks pass the authority of that transaction.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn can_write_row_as(
        &self,
        authority: crate::graphql::auth::PolicyAuthority<'_>,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: crate::graphql::orm::EntityAccessSurface,
        row: &(dyn Any + Send + Sync),
    ) -> async_graphql::Result<bool> {
        if !self.inner.schema_policy.allows_entity_writes() {
            return Ok(false);
        }
        if let Some(policy) = &self.inner.row_policy {
            return policy
                .can_write_row_with_authority(
                    authority,
                    ctx,
                    self,
                    entity_name,
                    policy_key,
                    surface,
                    row,
                )
                .await;
        }
        missing_policy_access(self.inner.authorization_mode, PolicyScope::Row, policy_key.is_some(), || {
            format!("entity {entity_name} declares a row write policy key but no row policy provider is registered")
        })
        .map_err(OrmPublicError::into_graphql_error)
    }

    /// Require permission to write a row on the given access surface.
    ///
    /// # Errors
    ///
    /// Returns a forbidden error on denial or propagates the row access check's error.
    pub async fn ensure_writable_row(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: crate::graphql::orm::EntityAccessSurface,
        row: &(dyn Any + Send + Sync),
    ) -> async_graphql::Result<()> {
        self.ensure_writable_row_as(
            self.policy_authority(),
            ctx,
            entity_name,
            policy_key,
            surface,
            row,
        )
        .await
    }

    /// [`Self::ensure_writable_row`] under an explicit authority: a transaction's own
    /// checks pass the authority of that transaction.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn ensure_writable_row_as(
        &self,
        authority: crate::graphql::auth::PolicyAuthority<'_>,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: crate::graphql::orm::EntityAccessSurface,
        row: &(dyn Any + Send + Sync),
    ) -> async_graphql::Result<()> {
        if self
            .can_write_row_as(authority, ctx, entity_name, policy_key, surface, row)
            .await?
        {
            Ok(())
        } else {
            Err(OrmPublicError::forbidden().into_graphql_error())
        }
    }

    /// Require a row policy provider for an entity that declares a write policy.
    ///
    /// Generated writes call this before any target lookup. A declared entity
    /// `write_policy` is also the row write policy key, so a missing provider is
    /// a misconfiguration in every [`AuthorizationMode`].
    pub fn ensure_row_write_provider(
        &self,
        entity_name: &'static str,
        write_policy: Option<&'static str>,
    ) -> async_graphql::Result<()> {
        if write_policy.is_some() && self.inner.row_policy.is_none() {
            return Err(OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured)
                .with_internal(format!(
                    "entity {entity_name} declares a row write policy key but no row policy provider is registered"
                ))
                .into_graphql_error());
        }
        Ok(())
    }

    /// Decide whether a write may target an existing row it selected.
    ///
    /// Returns `Ok(true)` when [`Self::can_write_row`] allows the row. On the
    /// [`GraphqlMutation`](crate::graphql::orm::EntityAccessSurface::GraphqlMutation)
    /// surface, a row the caller can neither write nor read (entity read access
    /// and [`Self::can_read_row`]) returns `Ok(false)`: generated mutations treat
    /// it exactly like a missing row, so the response does not depend on rows the
    /// caller cannot see. A readable row the caller may not write, and an
    /// unwritable row on any other surface, returns the forbidden error.
    pub async fn authorize_write_target(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        read_policy: Option<&'static str>,
        write_policy: Option<&'static str>,
        surface: crate::graphql::orm::EntityAccessSurface,
        row: &(dyn Any + Send + Sync),
    ) -> async_graphql::Result<bool> {
        self.authorize_write_target_as(
            self.policy_authority(),
            ctx,
            entity_name,
            read_policy,
            write_policy,
            surface,
            row,
        )
        .await
    }

    /// [`Self::authorize_write_target`] under an explicit authority: a transaction's own
    /// checks pass the authority of that transaction.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn authorize_write_target_as(
        &self,
        authority: crate::graphql::auth::PolicyAuthority<'_>,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        read_policy: Option<&'static str>,
        write_policy: Option<&'static str>,
        surface: crate::graphql::orm::EntityAccessSurface,
        row: &(dyn Any + Send + Sync),
    ) -> async_graphql::Result<bool> {
        if self
            .can_write_row_as(authority, ctx, entity_name, write_policy, surface, row)
            .await?
        {
            return Ok(true);
        }
        if surface == crate::graphql::orm::EntityAccessSurface::GraphqlMutation
            && !(self
                .can_access_entity_as(
                    authority,
                    ctx,
                    entity_name,
                    read_policy,
                    crate::graphql::orm::EntityAccessKind::Read,
                    surface,
                )
                .await?
                && self
                    .can_read_row_as(authority, ctx, entity_name, read_policy, surface, row)
                    .await?)
        {
            return Ok(false);
        }
        Err(OrmPublicError::forbidden().into_graphql_error())
    }

    /// Release a committed row in a generated mutation payload only when the
    /// caller may read it. Write access does not imply read access.
    ///
    /// Returns `None` when the payload does not select `result_field` or the
    /// row fails the read authority a generated list read would apply: the
    /// `GraphqlMutation`-surface read visibility predicate (re-read by key after
    /// the commit), then [`Self::can_read_row`] when that decision requires
    /// residual checks. Entity read denial and policy
    /// errors fail the field with `extensions.outcome = "committed"`, because the
    /// write has already committed.
    #[doc(hidden)]
    pub async fn __release_graphql_mutation_output<T>(
        &self,
        ctx: &async_graphql::Context<'_>,
        result_field: &str,
        entity: Option<T>,
        key_clause: &str,
        key_values: fn(&T) -> Vec<crate::graphql::orm::SqlValue>,
    ) -> async_graphql::Result<Option<T>>
    where
        T: crate::graphql::orm::Entity
            + crate::graphql::orm::FromSqlRow<B>
            + Clone
            + Send
            + Sync
            + 'static,
    {
        self.release_graphql_mutation_output(
            ctx,
            result_field,
            entity,
            key_clause,
            key_values,
            false,
        )
        .await
    }

    /// Release the row of a create a `Before` hook acknowledged without
    /// writing (`create_acknowledge = true`, #1618).
    ///
    /// Unlike [`Self::__release_graphql_mutation_output`], the row is always
    /// re-read from the database by key after the commit, under the
    /// `GraphqlMutation`-surface read visibility, and only that re-read row is
    /// checked and released, even when the decision has no SQL predicate.
    /// `entity` serves only to name the key. A row that no longer exists or
    /// that the caller may not read is withheld as `None`.
    #[doc(hidden)]
    pub async fn __release_graphql_replayed_mutation_output<T>(
        &self,
        ctx: &async_graphql::Context<'_>,
        result_field: &str,
        entity: Option<T>,
        key_clause: &str,
        key_values: fn(&T) -> Vec<crate::graphql::orm::SqlValue>,
    ) -> async_graphql::Result<Option<T>>
    where
        T: crate::graphql::orm::Entity
            + crate::graphql::orm::FromSqlRow<B>
            + Clone
            + Send
            + Sync
            + 'static,
    {
        self.release_graphql_mutation_output(
            ctx,
            result_field,
            entity,
            key_clause,
            key_values,
            true,
        )
        .await
    }

    async fn release_graphql_mutation_output<T>(
        &self,
        ctx: &async_graphql::Context<'_>,
        result_field: &str,
        entity: Option<T>,
        key_clause: &str,
        key_values: fn(&T) -> Vec<crate::graphql::orm::SqlValue>,
        replayed: bool,
    ) -> async_graphql::Result<Option<T>>
    where
        T: crate::graphql::orm::Entity
            + crate::graphql::orm::FromSqlRow<B>
            + Clone
            + Send
            + Sync
            + 'static,
    {
        let entity_name = T::entity_name();
        let read_policy = T::metadata().read_policy;
        use async_graphql::ErrorExtensions as _;
        let Some(entity) = entity else {
            return Ok(None);
        };
        if !ctx.look_ahead().field(result_field).exists() {
            return Ok(None);
        }
        fn after_commit(error: async_graphql::Error) -> async_graphql::Error {
            error.extend_with(|_, extensions| {
                extensions.set(
                    "outcome",
                    crate::graphql::errors::MutationOutcome::Committed.as_str(),
                );
                extensions.set("retryable", false);
            })
        }
        let errors_before =
            crate::graphql::errors::buffered_errors::count(ctx).map_err(after_commit)?;
        let committed =
            |error| after_commit(crate::graphql::errors::graphql_error_from_callback(error));
        let output = async {
            let surface = crate::graphql::orm::EntityAccessSurface::GraphqlMutation;
            self.ensure_entity_access(
                Some(ctx),
                entity_name,
                read_policy,
                crate::graphql::orm::EntityAccessKind::Read,
                surface,
            )
            .await
            .map_err(committed)?;
            // The same row authority as a generated list read of the row.
            let key_query = crate::graphql::orm::EntityQuery::<T, B>::new()
                .where_values(key_clause, key_values(&entity));
            // The row checked is the row released: the post-commit re-read
            // under a predicate, or the committed copy without one. A replayed
            // create is always re-read: its row was not written here.
            let released = if replayed {
                crate::graphql::orm::replayed_mutation_output_row(self, ctx, key_query).await
            } else {
                crate::graphql::orm::mutation_output_row(self, ctx, key_query, entity).await
            }
            .map_err(committed)?;
            Ok::<_, async_graphql::Error>(released)
        }
        .await;
        // A withheld row must not release private host diagnostics either.
        if !matches!(output, Ok(Some(_))) {
            crate::graphql::errors::buffered_errors::truncate(ctx, errors_before)
                .map_err(after_commit)?;
        }
        output
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    /// Run the installed create input transform using a GraphQL context when provided, otherwise a repository context.
    ///
    /// # Errors
    ///
    /// Propagates errors from the installed transform.
    pub async fn run_before_create(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        input: &mut (dyn Any + Send + Sync),
    ) -> async_graphql::Result<()>
    where
        B: WriteBackend,
    {
        let mut write_ctx = if let Some(ctx) = ctx {
            crate::graphql::orm::WriteInputContext::graphql(self, ctx, entity_name)
        } else {
            crate::graphql::orm::WriteInputContext::repository(self, entity_name)
        };
        self.run_before_create_with_context(&mut write_ctx, input)
            .await
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    /// Run the installed create input transform using the supplied write context.
    ///
    /// # Errors
    ///
    /// Propagates errors from the installed transform.
    pub async fn run_before_create_with_context(
        &self,
        write_ctx: &mut crate::graphql::orm::WriteInputContext<'_, '_, B>,
        input: &mut (dyn Any + Send + Sync),
    ) -> async_graphql::Result<()>
    where
        B: WriteBackend,
    {
        if let Some(transform) = self.write_input_transform() {
            transform.before_create_with_context(write_ctx, input).await
        } else {
            Ok(())
        }
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    /// Run the installed update input transform using a GraphQL context when provided, otherwise a repository context. The transform also receives the existing row when available.
    ///
    /// # Errors
    ///
    /// Propagates errors from the installed transform.
    pub async fn run_before_update(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        existing_row: Option<&(dyn Any + Send + Sync)>,
        input: &mut (dyn Any + Send + Sync),
    ) -> async_graphql::Result<()>
    where
        B: WriteBackend,
    {
        let mut write_ctx = if let Some(ctx) = ctx {
            crate::graphql::orm::WriteInputContext::graphql(self, ctx, entity_name)
        } else {
            crate::graphql::orm::WriteInputContext::repository(self, entity_name)
        };
        self.run_before_update_with_context(&mut write_ctx, existing_row, input)
            .await
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    /// Run the installed update input transform using the supplied write context. The transform also receives the existing row when available.
    ///
    /// # Errors
    ///
    /// Propagates errors from the installed transform.
    pub async fn run_before_update_with_context(
        &self,
        write_ctx: &mut crate::graphql::orm::WriteInputContext<'_, '_, B>,
        existing_row: Option<&(dyn Any + Send + Sync)>,
        input: &mut (dyn Any + Send + Sync),
    ) -> async_graphql::Result<()>
    where
        B: WriteBackend,
    {
        if let Some(transform) = self.write_input_transform() {
            transform
                .before_update_with_context(write_ctx, existing_row, input)
                .await
        } else {
            Ok(())
        }
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    /// Run the installed upsert input transform using a GraphQL context when provided, otherwise a repository context.
    ///
    /// # Errors
    ///
    /// Propagates errors from the installed transform.
    pub async fn run_before_upsert(
        &self,
        ctx: Option<&async_graphql::Context<'_>>,
        entity_name: &'static str,
        input: &mut (dyn Any + Send + Sync),
    ) -> async_graphql::Result<()>
    where
        B: WriteBackend,
    {
        let mut write_ctx = if let Some(ctx) = ctx {
            crate::graphql::orm::WriteInputContext::graphql(self, ctx, entity_name)
        } else {
            crate::graphql::orm::WriteInputContext::repository(self, entity_name)
        };
        self.run_before_upsert_with_context(&mut write_ctx, input)
            .await
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    /// Run the installed upsert input transform using the supplied write context.
    ///
    /// # Errors
    ///
    /// Propagates errors from the installed transform.
    pub async fn run_before_upsert_with_context(
        &self,
        write_ctx: &mut crate::graphql::orm::WriteInputContext<'_, '_, B>,
        input: &mut (dyn Any + Send + Sync),
    ) -> async_graphql::Result<()>
    where
        B: WriteBackend,
    {
        if let Some(transform) = self.write_input_transform() {
            transform.before_upsert_with_context(write_ctx, input).await
        } else {
            Ok(())
        }
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl<B> Database<B>
where
    B: TransactionBackend,
{
    /// Run host-only append-only retention maintenance atomically.
    ///
    /// This runner always uses
    /// [`TransactionMode::StateMachine`](crate::graphql::orm::TransactionMode::StateMachine)
    /// so bounded
    /// selection and deletion share a deterministic write snapshot. Only
    /// entities explicitly declaring a retention policy implement the
    /// generated purge capability.
    ///
    /// # Errors
    ///
    /// Returns a safe [`TransactionError`](crate::graphql::orm::TransactionError)
    /// when the transaction cannot start or commit, when the callback rejects
    /// the work, or when transaction-local retention cleanup fails. Nested ORM
    /// transactions are rejected before a second transaction is opened.
    pub async fn retention_transaction<T, F>(
        &self,
        callback: F,
    ) -> Result<T, crate::graphql::orm::TransactionError>
    where
        F: for<'tx> FnOnce(
            &'tx mut crate::graphql::orm::RetentionContext<'_, B>,
        ) -> futures::future::BoxFuture<
            'tx,
            Result<T, crate::graphql::errors::OrmPublicError>,
        >,
    {
        self.retention_transaction_with_auth_boxed(None, callback)
            .await
    }

    /// Run host-only append-only retention maintenance with transaction-local
    /// database authorization/RLS context.
    ///
    /// # Errors
    ///
    /// Returns a safe [`TransactionError`](crate::graphql::orm::TransactionError)
    /// when the transaction or auth context cannot be established, the
    /// callback rejects the work, retention cleanup fails, or commit fails.
    /// Nested ORM transactions are rejected before a second transaction is
    /// opened.
    pub async fn retention_transaction_with_auth<T, F>(
        &self,
        auth: Option<&crate::graphql::orm::DbAuthContext>,
        callback: F,
    ) -> Result<T, crate::graphql::orm::TransactionError>
    where
        F: for<'tx> FnOnce(
            &'tx mut crate::graphql::orm::RetentionContext<'_, B>,
        ) -> futures::future::BoxFuture<
            'tx,
            Result<T, crate::graphql::errors::OrmPublicError>,
        >,
    {
        self.retention_transaction_with_auth_boxed(auth, callback)
            .await
    }

    #[inline(never)]
    fn retention_transaction_with_auth_boxed<'a, 'auth, T, F>(
        &'a self,
        auth: Option<&'auth crate::graphql::orm::DbAuthContext>,
        callback: F,
    ) -> std::pin::Pin<
        Box<
            impl std::future::Future<Output = Result<T, crate::graphql::orm::TransactionError>>
            + use<'a, 'auth, B, T, F>,
        >,
    >
    where
        F: for<'tx> FnOnce(
            &'tx mut crate::graphql::orm::RetentionContext<'_, B>,
        ) -> futures::future::BoxFuture<
            'tx,
            Result<T, crate::graphql::errors::OrmPublicError>,
        >,
    {
        Box::pin(async move {
            Self::check_write_scope()?;
            ORM_TRANSACTION_ACTIVE
                .scope(true, self.retention_transaction_body_boxed(auth, callback))
                .await
        })
    }

    #[inline(never)]
    fn retention_transaction_body_boxed<'a, 'auth, T, F>(
        &'a self,
        auth: Option<&'auth crate::graphql::orm::DbAuthContext>,
        callback: F,
    ) -> std::pin::Pin<
        Box<
            impl std::future::Future<Output = Result<T, crate::graphql::orm::TransactionError>>
            + use<'a, 'auth, B, T, F>,
        >,
    >
    where
        F: for<'tx> FnOnce(
            &'tx mut crate::graphql::orm::RetentionContext<'_, B>,
        ) -> futures::future::BoxFuture<
            'tx,
            Result<T, crate::graphql::errors::OrmPublicError>,
        >,
    {
        Box::pin(async move {
            let mode = crate::graphql::orm::TransactionMode::StateMachine;
            let clock = self.transaction_probe_clock(mode);
            let mut lease = match B::acquire_write_lease(self.pool(), mode).await {
                Ok(lease) => lease,
                Err(error) => {
                    clock.failed(&error);
                    return Err(classify_transaction_error::<B>(error));
                }
            };
            let (result, post_commit, clean) = {
                let begun = B::begin_on_write_lease(self.pool(), &mut lease, mode).await;
                let (mut tx, probe) = clock
                    .observe(begun)
                    .map_err(classify_transaction_error::<B>)?;
                let setup = async {
                    B::apply_auth_context_to_write_transaction(&mut tx, auth).await?;
                    B::clear_retention_context(&mut tx).await?;
                    crate::graphql::orm::begin_change_journal_transaction(self, &mut tx).await
                }
                .await;
                if let Err(error) = setup {
                    let rollback = B::rollback_write_transaction(tx).await;
                    if let Some(probe) = probe {
                        probe.finish_with(
                            &rollback,
                            TransactionOutcome::RolledBack,
                            TransactionOutcome::RollbackFailed,
                        );
                    }
                    let clean = rollback.is_ok();
                    log_failed_rollback(rollback);
                    (Err(classify_transaction_error::<B>(error)), None, clean)
                } else {
                    let mutation =
                        crate::graphql::orm::MutationContext::new_with_mode(self, tx, mode)
                            .with_probe(probe);
                    let mut context = crate::graphql::orm::RetentionContext::new(mutation);
                    match callback(&mut context).await {
                        Err(error) => {
                            let classified = if error.is_retryable() {
                                crate::graphql::orm::TransactionError::Retryable(error)
                            } else {
                                crate::graphql::orm::TransactionError::Rejected(error)
                            };
                            // The callback's error is the result. A rollback
                            // that fails must not replace it: the transaction is
                            // dropped uncommitted either way.
                            let rollback = context.rollback().await;
                            let clean = rollback.is_ok();
                            log_failed_rollback(rollback);
                            (Err(classified), None, clean)
                        }
                        Ok(_) if context.write_refused() => {
                            let rollback = context.rollback().await;
                            let clean = rollback.is_ok();
                            log_failed_rollback(rollback);
                            (
                                Err(crate::graphql::orm::TransactionError::Rejected(
                                    OrmPublicError::forbidden(),
                                )),
                                None,
                                clean,
                            )
                        }
                        Ok(value) => match context.commit_only().await {
                            Ok(post) => (Ok(value), Some(post), true),
                            Err(error) => (Err(error.classify::<B>()), None, false),
                        },
                    }
                }
            };
            lease.finish(clean).await;
            if let Some(post) = post_commit {
                self.run_post_commit_boxed(post).await;
            }
            result
        })
    }

    /// Run policy-aware ORM reads against one connection-pinned snapshot.
    ///
    /// The callback receives a [`ReadSnapshotContext`](crate::graphql::orm::ReadSnapshotContext).
    /// SQLite uses a deferred transaction in WAL mode, fixing the snapshot at
    /// its first database read. Rollback-journal mode is refused because its
    /// shared read lock can prevent a concurrent writer from committing.
    /// The primary database and every file-backed attachment must use WAL
    /// and normal locking. Shared-cache connections are unsupported.
    /// PostgreSQL uses `REPEATABLE READ READ ONLY`; SQL Server requires
    /// `ALLOW_SNAPSHOT_ISOLATION ON` and uses `SNAPSHOT`.
    ///
    /// # Errors
    ///
    /// Returns a typed [`ReadSnapshotError`](crate::graphql::orm::ReadSnapshotError)
    /// for unsupported settings, nested transactions on the same task, write
    /// attempts, and callback or transaction failures.
    #[allow(
        clippy::result_large_err,
        reason = "the public snapshot API preserves its by-value transaction failure"
    )]
    pub async fn read_snapshot_transaction<T, F>(
        &self,
        callback: F,
    ) -> Result<T, crate::graphql::orm::ReadSnapshotError>
    where
        F: for<'tx> FnOnce(
            &'tx mut crate::graphql::orm::ReadSnapshotContext<'_, B>,
        ) -> futures::future::BoxFuture<'tx, Result<T, OrmPublicError>>,
    {
        self.read_snapshot_transaction_with_auth_boxed(None, callback)
            .await
    }

    /// Run a read snapshot with the same transaction-local authorization
    /// setup as [`Self::transaction_with_auth`].
    ///
    /// Generated and repository writes and ORM raw execution on the callback's
    /// task are refused before SQL execution. The read capability exposes no
    /// savepoints or post-commit actions. Read policies receive a pool-free
    /// database view, including when cloned. Independently acquired driver
    /// handles and independently spawned tasks are outside the snapshot scope.
    #[allow(
        clippy::result_large_err,
        reason = "the authorized snapshot API preserves the same typed failures as the standard snapshot API"
    )]
    pub async fn read_snapshot_transaction_with_auth<T, F>(
        &self,
        auth: Option<&crate::graphql::orm::DbAuthContext>,
        callback: F,
    ) -> Result<T, crate::graphql::orm::ReadSnapshotError>
    where
        F: for<'tx> FnOnce(
            &'tx mut crate::graphql::orm::ReadSnapshotContext<'_, B>,
        ) -> futures::future::BoxFuture<'tx, Result<T, OrmPublicError>>,
    {
        self.read_snapshot_transaction_with_auth_boxed(auth, callback)
            .await
    }

    #[inline(never)]
    fn read_snapshot_transaction_with_auth_boxed<'a, 'auth, T, F>(
        &'a self,
        auth: Option<&'auth crate::graphql::orm::DbAuthContext>,
        callback: F,
    ) -> std::pin::Pin<
        Box<
            impl std::future::Future<Output = Result<T, crate::graphql::orm::ReadSnapshotError>>
            + use<'a, 'auth, B, T, F>,
        >,
    >
    where
        F: for<'tx> FnOnce(
            &'tx mut crate::graphql::orm::ReadSnapshotContext<'_, B>,
        ) -> futures::future::BoxFuture<'tx, Result<T, OrmPublicError>>,
    {
        Box::pin(async move {
            use crate::graphql::orm::ReadSnapshotError;

            if ORM_TRANSACTION_ACTIVE
                .try_with(|active| *active)
                .unwrap_or(false)
            {
                return Err(ReadSnapshotError::NestedTransaction);
            }

            ORM_TRANSACTION_ACTIVE
                .scope(true, self.read_snapshot_body_boxed(auth, callback))
                .await
        })
    }

    #[inline(never)]
    fn read_snapshot_body_boxed<'a, 'auth, T, F>(
        &'a self,
        auth: Option<&'auth crate::graphql::orm::DbAuthContext>,
        callback: F,
    ) -> std::pin::Pin<
        Box<
            impl std::future::Future<Output = Result<T, crate::graphql::orm::ReadSnapshotError>>
            + use<'a, 'auth, B, T, F>,
        >,
    >
    where
        F: for<'tx> FnOnce(
            &'tx mut crate::graphql::orm::ReadSnapshotContext<'_, B>,
        ) -> futures::future::BoxFuture<'tx, Result<T, OrmPublicError>>,
    {
        Box::pin(async move {
            use crate::graphql::orm::{ReadSnapshotContext, ReadSnapshotError, TransactionError};
            use futures::FutureExt;
            use std::panic::{AssertUnwindSafe, resume_unwind};

            let pool = self
                .try_pool()
                .map_err(|_| ReadSnapshotError::WriteRefused)?;
            let mut lease = crate::graphql::orm::sqlite_write_lease::BackendWriteLease::none();
            let begun = B::begin_read_snapshot_on_lease(pool, &mut lease).await;
            if begun.is_err() {
                let error = begun.map(drop).expect_err("checked above");
                lease.finish(false).await;
                return Err(error);
            }
            let mut tx = begun?;
            B::apply_auth_context_to_write_transaction(&mut tx, auth)
                .await
                .map_err(classify_read_snapshot_error::<B>)?;
            let mut context = ReadSnapshotContext::new(self, tx);
            let (result, write_refused) = crate::graphql::orm::SNAPSHOT_WRITE_REFUSED
                .scope(std::cell::Cell::new(false), async {
                    let result = AssertUnwindSafe(async { callback(&mut context).await })
                        .catch_unwind()
                        .await;
                    let refused =
                        crate::graphql::orm::SNAPSHOT_WRITE_REFUSED.with(std::cell::Cell::get);
                    (result, refused)
                })
                .await;

            let result = match result {
                Ok(result) => Some(result),
                Err(panic) if panic.is::<SnapshotPolicyPoolRefusal>() => None,
                Err(panic) => resume_unwind(panic),
            };
            // A read transaction has no work to commit. End it without
            // running the mutation runner's journal or post-commit machinery.
            let ended = context.rollback().await;
            lease.finish(ended.is_ok()).await;
            let Some(result) = result.filter(|_| !write_refused) else {
                log_failed_rollback(ended);
                return Err(ReadSnapshotError::WriteRefused);
            };
            match result {
                Ok(value) => {
                    ended.map_err(classify_read_snapshot_error::<B>)?;
                    Ok(value)
                }
                Err(error) => {
                    log_failed_rollback(ended);
                    Err(ReadSnapshotError::Transaction(if error.is_retryable() {
                        TransactionError::Retryable(error)
                    } else {
                        TransactionError::Rejected(error)
                    }))
                }
            }
        })
    }

    /// Run ORM reads and mutations atomically without exposing a driver transaction.
    ///
    /// The callback must be boxed because its future borrows the transaction-bound
    /// [`MutationContext`](crate::graphql::orm::MutationContext). On callback error it is rolled back. Cancellation before
    /// commit drops the transaction guard. Once commit starts, cancellation
    /// alone cannot establish rollback. Deferred events and actions run
    /// only after a successful commit.
    ///
    /// With `TransactionMode::ReadSnapshot`, the callback runs on the same
    /// policy-aware read snapshot as [`Self::read_snapshot_transaction`].
    /// Mutations, raw SQL, pool and executor access, and post-commit actions
    /// are refused. Use `TransactionError::read_snapshot_error` to inspect
    /// typed snapshot refusals.
    pub async fn transaction<T, F>(
        &self,
        mode: crate::graphql::orm::TransactionMode,
        callback: F,
    ) -> Result<T, crate::graphql::orm::TransactionError>
    where
        F: for<'tx> FnOnce(
            &'tx mut crate::graphql::orm::MutationContext<'_, B>,
        ) -> futures::future::BoxFuture<
            'tx,
            Result<T, crate::graphql::errors::OrmPublicError>,
        >,
    {
        self.transaction_with_auth_boxed(mode, None, callback).await
    }

    /// Run an ORM transaction with backend-neutral transaction-local auth state.
    ///
    /// PostgreSQL installs `auth` with transaction-local settings before the
    /// callback runs, preserving generated RLS behavior without exposing a raw
    /// connection. SQLite accepts the same portable API and applies no driver
    /// settings. Calling either transaction runner from inside another runner
    /// on the same Tokio task is rejected; independent nested transactions are
    /// never opened implicitly.
    pub async fn transaction_with_auth<T, F>(
        &self,
        mode: crate::graphql::orm::TransactionMode,
        auth: Option<&crate::graphql::orm::DbAuthContext>,
        callback: F,
    ) -> Result<T, crate::graphql::orm::TransactionError>
    where
        F: for<'tx> FnOnce(
            &'tx mut crate::graphql::orm::MutationContext<'_, B>,
        ) -> futures::future::BoxFuture<
            'tx,
            Result<T, crate::graphql::errors::OrmPublicError>,
        >,
    {
        self.transaction_with_auth_boxed(mode, auth, callback).await
    }

    #[inline(never)]
    fn transaction_with_auth_boxed<'a, 'auth, T, F>(
        &'a self,
        mode: crate::graphql::orm::TransactionMode,
        auth: Option<&'auth crate::graphql::orm::DbAuthContext>,
        callback: F,
    ) -> std::pin::Pin<
        Box<
            impl std::future::Future<Output = Result<T, crate::graphql::orm::TransactionError>>
            + use<'a, 'auth, B, T, F>,
        >,
    >
    where
        F: for<'tx> FnOnce(
            &'tx mut crate::graphql::orm::MutationContext<'_, B>,
        ) -> futures::future::BoxFuture<
            'tx,
            Result<T, crate::graphql::errors::OrmPublicError>,
        >,
    {
        Box::pin(async move {
            if mode == crate::graphql::orm::TransactionMode::ReadSnapshot {
                return self
                    .read_snapshot_transaction_with_auth_boxed(auth, |context| {
                        callback(context.mutation_context())
                    })
                    .await
                    .map_err(crate::graphql::orm::ReadSnapshotError::into_transaction_error);
            }
            Self::check_write_scope()?;
            ORM_TRANSACTION_ACTIVE
                .scope(
                    true,
                    self.write_transaction_body_boxed(mode, auth, callback),
                )
                .await
        })
    }

    #[inline(never)]
    fn write_transaction_body_boxed<'a, 'auth, T, F>(
        &'a self,
        mode: crate::graphql::orm::TransactionMode,
        auth: Option<&'auth crate::graphql::orm::DbAuthContext>,
        callback: F,
    ) -> std::pin::Pin<
        Box<
            impl std::future::Future<Output = Result<T, crate::graphql::orm::TransactionError>>
            + use<'a, 'auth, B, T, F>,
        >,
    >
    where
        F: for<'tx> FnOnce(
            &'tx mut crate::graphql::orm::MutationContext<'_, B>,
        ) -> futures::future::BoxFuture<
            'tx,
            Result<T, crate::graphql::errors::OrmPublicError>,
        >,
    {
        Box::pin(async move {
            let clock = self.transaction_probe_clock(mode);
            let mut lease = match B::acquire_write_lease(self.pool(), mode).await {
                Ok(lease) => lease,
                Err(error) => {
                    clock.failed(&error);
                    return Err(classify_transaction_error::<B>(error));
                }
            };
            let (result, post_commit, clean) = {
                let begun = B::begin_on_write_lease(self.pool(), &mut lease, mode).await;
                let (tx, probe) = clock
                    .observe(begun)
                    .map_err(classify_transaction_error::<B>)?;
                self.run_open_transaction_boxed(tx, probe, mode, auth, callback)
                    .await
            };
            lease.finish(clean).await;
            if let Some(post) = post_commit {
                self.run_post_commit_boxed(post).await;
            }
            result
        })
    }

    fn check_write_scope() -> Result<(), crate::graphql::orm::TransactionError> {
        crate::graphql::orm::ensure_write_allowed()
            .map_err(crate::graphql::orm::TransactionError::Rejected)?;
        if ORM_TRANSACTION_ACTIVE
            .try_with(|active| *active)
            .unwrap_or(false)
        {
            return Err(crate::graphql::orm::TransactionError::Rejected(
                OrmPublicError::with_message(
                    OrmErrorCode::Conflict,
                    "nested ORM transactions are not supported",
                ),
            ));
        }

        Ok(())
    }

    #[inline(never)]
    fn run_post_commit_boxed<'a>(
        &'a self,
        post: crate::graphql::orm::PostCommit<B>,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = ()> + use<'a, B>>> {
        Box::pin(crate::graphql::orm::MutationContext::<B>::run_post_commit(
            self, post,
        ))
    }

    #[inline(never)]
    fn setup_open_transaction_boxed<'tx, 'auth>(
        &'tx self,
        mut tx: B::Transaction<'tx>,
        probe: Option<TransactionProbe>,
        auth: Option<&'auth crate::graphql::orm::DbAuthContext>,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = OpenTransactionSetup<'tx, B>> + use<'tx, 'auth, B>>,
    > {
        Box::pin(async move {
            let setup = async {
                B::apply_auth_context_to_write_transaction(&mut tx, auth).await?;
                crate::graphql::orm::begin_change_journal_transaction(self, &mut tx).await
            }
            .await;
            if let Err(error) = setup {
                let rollback = B::rollback_write_transaction(tx).await;
                if let Some(probe) = probe {
                    probe.finish_with(
                        &rollback,
                        TransactionOutcome::RolledBack,
                        TransactionOutcome::RollbackFailed,
                    );
                }
                let clean = rollback.is_ok();
                log_failed_rollback(rollback);
                Err((classify_transaction_error::<B>(error), clean))
            } else {
                Ok((tx, probe))
            }
        })
    }

    #[inline(never)]
    fn finish_open_transaction_boxed<'tx, T>(
        context: crate::graphql::orm::MutationContext<'tx, B>,
        outcome: Result<T, OrmPublicError>,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = OpenTransactionOutcome<T, B>> + use<'tx, B, T>>,
    > {
        Box::pin(async move {
            let reject = match outcome {
                Err(error) => Some(if error.is_retryable() {
                    crate::graphql::orm::TransactionError::Retryable(error)
                } else {
                    crate::graphql::orm::TransactionError::Rejected(error)
                }),
                // A refused written row rolls back as the refusal it is.
                Ok(_) if context.write_refused() => Some(
                    crate::graphql::orm::TransactionError::Rejected(OrmPublicError::forbidden()),
                ),
                Ok(_) if context.runtime_cannot_commit() => Some(
                    crate::graphql::orm::TransactionError::Rejected(OrmPublicError::with_message(
                        OrmErrorCode::Conflict,
                        "unfinished or failed runtime work requires rollback",
                    )),
                ),
                Ok(value) => {
                    return match context.commit_only().await {
                        Ok(post) => (Ok(value), Some(post), true),
                        Err(error) => (Err(error.classify::<B>()), None, false),
                    };
                }
            };
            // The callback's error is the result. A rollback
            // that fails must not replace it: the transaction is
            // dropped uncommitted either way.
            let rollback = context.rollback().await;
            let clean = rollback.is_ok();
            log_failed_rollback(rollback);
            (Err(reject.expect("checked above")), None, clean)
        })
    }

    // Both acquisition policies enter here. Release the lease before running
    // the returned actions, which may themselves need a pooled connection.
    #[inline(never)]
    fn run_open_transaction_boxed<'tx, 'auth, T, F>(
        &'tx self,
        tx: B::Transaction<'tx>,
        probe: Option<TransactionProbe>,
        mode: crate::graphql::orm::TransactionMode,
        auth: Option<&'auth crate::graphql::orm::DbAuthContext>,
        callback: F,
    ) -> std::pin::Pin<
        Box<
            impl std::future::Future<Output = OpenTransactionOutcome<T, B>> + use<'tx, 'auth, B, T, F>,
        >,
    >
    where
        F: for<'a> FnOnce(
            &'a mut crate::graphql::orm::MutationContext<'_, B>,
        ) -> futures::future::BoxFuture<'a, Result<T, OrmPublicError>>,
    {
        Box::pin(async move {
            let (tx, probe) = match self.setup_open_transaction_boxed(tx, probe, auth).await {
                Ok(ready) => ready,
                Err((error, clean)) => return (Err(error), None, clean),
            };
            let mut context = crate::graphql::orm::MutationContext::new_with_mode(self, tx, mode)
                .with_probe(probe);
            let outcome = callback(&mut context).await;
            Self::finish_open_transaction_boxed(context, outcome).await
        })
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
type OpenTransactionSetup<'tx, B> = Result<
    (
        <B as crate::graphql::orm::WriteBackend>::Transaction<'tx>,
        Option<TransactionProbe>,
    ),
    (crate::graphql::orm::TransactionError, bool),
>;

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
type OpenTransactionOutcome<T, B> = (
    Result<T, crate::graphql::orm::TransactionError>,
    Option<crate::graphql::orm::PostCommit<B>>,
    bool,
);

/// Record a rollback that failed after the transaction's outcome was already
/// decided. The work is never committed: dropping the transaction rolls it
/// back, or closes its connection so the server does.
#[doc(hidden)]
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub fn log_failed_rollback(result: crate::Result<()>) {
    if let Err(error) = result {
        tracing::warn!(%error, "transaction rollback failed after an earlier failure");
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(crate) fn classify_transaction_error<B: TransactionBackend>(
    error: sqlx::Error,
) -> crate::graphql::orm::TransactionError {
    use crate::graphql::errors::{InternalErrorCause, OrmErrorCode, OrmPublicError};
    let internal = error.to_string();
    let cause = InternalErrorCause::of_sqlx(&error);
    if B::is_retryable_write_error(&error) {
        crate::graphql::orm::TransactionError::Retryable(
            OrmPublicError::new(OrmErrorCode::ServiceUnavailable)
                .with_internal(internal)
                .with_cause(cause)
                .retryable(),
        )
    } else {
        crate::graphql::orm::TransactionError::Failed(
            OrmPublicError::new(OrmErrorCode::InternalError)
                .with_internal(internal)
                .with_cause(cause),
        )
    }
}

/// [`classify_transaction_error`] for a failed commit, whose outcome the
/// server cannot know. The transaction error keeps its variant, but its public
/// error is never retryable: the write may have been kept.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(crate) fn classify_commit_error<B: TransactionBackend>(
    error: sqlx::Error,
) -> crate::graphql::orm::TransactionError {
    use crate::graphql::errors::MutationOutcome;
    use crate::graphql::orm::TransactionError;
    match classify_transaction_error::<B>(error) {
        TransactionError::Retryable(error) => {
            TransactionError::Retryable(error.with_commit_outcome(MutationOutcome::Unknown))
        }
        TransactionError::Failed(error) => {
            TransactionError::Failed(error.with_commit_outcome(MutationOutcome::Unknown))
        }
        TransactionError::Rejected(error) => {
            TransactionError::Rejected(error.with_commit_outcome(MutationOutcome::Unknown))
        }
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(crate) fn classify_read_snapshot_error<B: TransactionBackend>(
    error: sqlx::Error,
) -> crate::graphql::orm::ReadSnapshotError {
    crate::graphql::orm::ReadSnapshotError::Transaction(classify_transaction_error::<B>(error))
}

#[cfg(feature = "sqlite")]
pub use crate::graphql::errors::{SqliteMutationContention, SqliteMutationNoWait};

/// Result of a SQLite [no-wait transaction](Database::try_state_machine_transaction).
#[cfg(feature = "sqlite")]
#[must_use = "a contended transaction did not run"]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TryTransactionOutcome<T> {
    /// The callback ran once and the transaction committed.
    Committed(T),
    /// The attempt could not get a pool connection in time or take the writer lock.
    /// The callback never ran and this attempt made no writes.
    Contended,
}

#[cfg(feature = "sqlite")]
impl Database<crate::graphql::orm::SqliteBackend> {
    /// Try a SQLite `StateMachine` transaction without waiting for the writer lock.
    /// A fully checked-out pool returns contention immediately. With spare
    /// capacity, checkout can take up to 100 ms or the shorter pool timeout.
    /// That budget includes connection setup (`after_connect` included) and
    /// any wait behind another caller's transaction if it wins the last slot
    /// during growth. A timeout returns [`TryTransactionOutcome::Contended`]
    /// and abandons setup. Retrying cannot finish a consistently slower setup.
    ///
    /// ORM-owned SQLite reads, mutations and transactions eagerly return clean
    /// checkouts. Raw [`Self::pool`] checkouts return asynchronously on drop,
    /// and yielding is not enough because SQLx's return ping runs on SQLite's
    /// worker thread. On a single-slot pool such as
    /// `Database::connect_sqlite("sqlite::memory:")`, explicitly acquire the
    /// raw connection and call `PoolConnection::return_to_pool().await` before
    /// an immediate attempt.
    ///
    /// Idle reuse follows SQLx 0.8.6 `Pool::try_acquire`, which skips the
    /// `test_before_acquire` ping and `before_acquire` hook. SQLx checks
    /// `max_lifetime` on return and during background maintenance. The
    /// growth path uses `Pool::acquire` with its usual checks.
    ///
    /// On [contention](TryTransactionOutcome::Contended), refresh any stale
    /// decision outside the transaction before explicitly trying again. The
    /// callback is never replayed. The connection's original `busy_timeout`
    /// applies again before setup and the callback. As with [`Self::transaction`],
    /// setup, statements, commit and post-commit work may take time.
    ///
    /// A transaction observer sees contention as [`TransactionOutcome::BeginFailed`]
    /// with a pool or lock timeout cause and no hold duration.
    ///
    /// # Errors
    ///
    /// A closed pool, other acquisition or setup failures and all errors after
    /// callback entry return the usual [transaction error](crate::graphql::orm::TransactionError).
    /// Even a retryable error does not guarantee the callback never ran.
    pub async fn try_state_machine_transaction<T, F>(
        &self,
        callback: F,
    ) -> Result<TryTransactionOutcome<T>, crate::graphql::orm::TransactionError>
    where
        F: for<'tx> FnOnce(
            &'tx mut crate::graphql::orm::MutationContext<'_, crate::graphql::orm::SqliteBackend>,
        ) -> futures::future::BoxFuture<'tx, Result<T, OrmPublicError>>,
    {
        use crate::graphql::orm::sqlite_write_lease::SqliteWriteLease;
        use crate::graphql::orm::{SqliteBackend, TransactionMode};

        Self::check_write_scope()?;
        ORM_TRANSACTION_ACTIVE
            .scope(true, async move {
                let mode = TransactionMode::StateMachine;
                let clock = self.transaction_probe_clock(mode);
                let lease = match SqliteWriteLease::try_acquire(self.pool()).await {
                    Ok(Some(lease)) => lease,
                    Ok(None) => {
                        clock.failed(&sqlx::Error::PoolTimedOut);
                        return Ok(TryTransactionOutcome::Contended);
                    }
                    Err(error) => {
                        clock.failed(&error);
                        return Err(classify_transaction_error::<SqliteBackend>(error));
                    }
                };
                self.run_nowait_lease_boxed(lease, clock, mode, callback)
                    .await
            })
            .await
    }

    #[inline(never)]
    fn run_nowait_lease_boxed<'a, T, F>(
        &'a self,
        mut lease: crate::graphql::orm::sqlite_write_lease::SqliteWriteLease,
        clock: ProbeClock,
        mode: crate::graphql::orm::TransactionMode,
        callback: F,
    ) -> std::pin::Pin<
        Box<
            impl std::future::Future<
                Output = Result<TryTransactionOutcome<T>, crate::graphql::orm::TransactionError>,
            > + use<'a, T, F>,
        >,
    >
    where
        F: for<'tx> FnOnce(
            &'tx mut crate::graphql::orm::MutationContext<'_, crate::graphql::orm::SqliteBackend>,
        ) -> futures::future::BoxFuture<'tx, Result<T, OrmPublicError>>,
    {
        Box::pin(async move {
            use crate::graphql::orm::SqliteBackend;
            use crate::graphql::orm::sqlite_write_lease::NowaitBegin;

            let attempt = match lease.begin_nowait_boxed().await {
                Ok(NowaitBegin::Opened(tx)) => Ok(self
                    .run_open_transaction_boxed(tx, clock.opened(), mode, None, callback)
                    .await),
                Ok(NowaitBegin::Busy { timeout, error }) => Err((clock, timeout, error)),
                Err(error) => {
                    clock.failed(&error);
                    return Err(classify_transaction_error::<SqliteBackend>(error));
                }
            };
            let (result, post_commit, clean) = match attempt {
                Ok(completed) => completed,
                Err((clock, timeout, error)) => {
                    let restored = lease.restore_after_busy_boxed(timeout).await;
                    clock.failed(restored.as_ref().err().unwrap_or(&error));
                    restored.map_err(classify_transaction_error::<SqliteBackend>)?;
                    lease.finish_boxed(true).await;
                    return Ok(TryTransactionOutcome::Contended);
                }
            };
            lease.finish_boxed(clean).await;
            if let Some(post) = post_commit {
                self.run_post_commit_boxed(post).await;
            }
            result.map(TryTransactionOutcome::Committed)
        })
    }

    /// Wrap an existing SQLite pool with the managed schema policy.
    pub fn new(pool: <crate::graphql::orm::SqliteBackend as OrmBackend>::Pool) -> Self {
        Self::base(pool, Self::default_schema_policy())
    }

    /// Open a SQLite database and wrap it in a [`Database`] handle.
    ///
    /// This is the normal app-facing constructor when callers do not need raw
    /// SQLX pool customization. For `sqlite::memory:` and `mode=memory` URLs,
    /// the helper uses one pooled connection so temporary schema/data are not
    /// split across independent in-memory databases. See [`ConnectionOptions`]
    /// for the shared-cache keeper and connection replacement guarantee.
    ///
    /// # Errors
    ///
    /// Returns an error if the URL is invalid or the pool cannot connect.
    pub async fn connect_sqlite(database_url: impl AsRef<str>) -> crate::Result<Self> {
        Self::connect_sqlite_with_options(database_url, ConnectionOptions::default()).await
    }

    /// Open a SQLite database with ORM-owned connection options.
    ///
    /// # Errors
    ///
    /// Returns an error if the URL is invalid or the pool cannot connect.
    pub async fn connect_sqlite_with_options(
        database_url: impl AsRef<str>,
        options: ConnectionOptions,
    ) -> crate::Result<Self> {
        use sqlx::{ConnectOptions, Connection};

        let database_url = database_url.as_ref();
        let mut connect_options: sqlx::sqlite::SqliteConnectOptions = database_url.parse()?;
        let filename_and_query = database_url
            .trim_start_matches("sqlite://")
            .trim_start_matches("sqlite:");
        let (raw_filename, query) = filename_and_query
            .split_once('?')
            .map_or((filename_and_query, None), |(filename, query)| {
                (filename, Some(query))
            });
        // Serialize flags with a neutral filename: sqlx 0.8's URL formatter
        // cannot round-trip its own colon-bearing anonymous memory filenames.
        let (in_memory, shared_cache_requested) = {
            let mut flags = connect_options
                .clone()
                .filename("memory-detection")
                .to_url_lossy();
            let in_memory = flags
                .query_pairs()
                .any(|(key, value)| key == "mode" && value == "memory");
            // Driver defaults must not count as an opt-in to sharing. Decode
            // the original query using the same URL parser, with the last cache
            // option taking precedence just as it does in the driver.
            flags.set_query(query);
            let mut shared_cache_requested = false;
            for (key, value) in flags.query_pairs() {
                if key == "cache" {
                    shared_cache_requested = value == "shared";
                }
            }
            (in_memory, shared_cache_requested)
        };
        let mut pool_options = sqlx::sqlite::SqlitePoolOptions::new();
        if let Some(max_connections) = options.max_connections.or(in_memory.then_some(1)) {
            pool_options = pool_options.max_connections(max_connections);
        }
        if in_memory {
            // A dedicated keeper is never lent to callers or subject to pool
            // retirement/release pings. Every replacement opens the same database.
            connect_options = connect_options.shared_cache(true);
            let filename = connect_options.get_filename().to_string_lossy();
            let name = filename.strip_prefix("file:").unwrap_or(&filename);
            // SQLite recognizes the authority before decoding the path. The
            // accepted prefixes are ASCII and SQLx retains them when decoding.
            let name = if let Some(authority_path) = raw_filename.strip_prefix("file://") {
                let authority = authority_path.split('/').next().unwrap_or_default();
                match authority {
                    "" | "localhost" => &name[2 + authority.len()..],
                    _ => {
                        return Err(sqlx::Error::Protocol(
                            "unsupported SQLite URI authority".into(),
                        ));
                    }
                }
            } else {
                name
            };
            if name.contains('\0') {
                return Err(sqlx::Error::Protocol(
                    "SQLite memory database name contains a NUL byte".into(),
                ));
            }
            let name = if shared_cache_requested && !name.is_empty() {
                std::borrow::Cow::Borrowed(name)
            } else {
                std::borrow::Cow::Owned(format!("graphql-orm-memory-{}", uuid::Uuid::new_v4()))
            };
            // Escape each byte so a decoded name cannot change URI flags.
            let mut encoded = String::new();
            for byte in name.as_bytes() {
                use std::fmt::Write as _;
                write!(&mut encoded, "%{byte:02X}").expect("writing to a String");
            }
            connect_options = connect_options.filename(format!("file:{encoded}"));
            let keeper = Arc::new(std::sync::Mutex::new(
                sqlx::SqliteConnection::connect_with(&connect_options).await?,
            ));
            pool_options = pool_options
                .idle_timeout(None)
                .max_lifetime(None)
                .min_connections(1)
                .after_connect(move |_, _| {
                    // PoolOptions owns this closure for the entire pool lifetime.
                    let _keep_alive = &keeper;
                    Box::pin(async { Ok(()) })
                });
        }
        let pool = pool_options.connect_with(connect_options).await?;
        let keeper_options = in_memory.then(|| pool.connect_options());
        let mut database = Self::new(pool);
        database.inner_mut().sqlite_keeper_options = keeper_options;
        Ok(database)
    }

    pub(crate) fn sqlite_keeper_options(&self) -> Option<&Arc<sqlx::sqlite::SqliteConnectOptions>> {
        self.inner.sqlite_keeper_options.as_ref()
    }

    /// Start configuring a handle around an existing SQLite pool.
    pub fn builder(
        pool: <crate::graphql::orm::SqliteBackend as OrmBackend>::Pool,
    ) -> DatabaseBuilder<crate::graphql::orm::SqliteBackend> {
        DatabaseBuilder {
            database: Self::new(pool),
        }
    }
}

#[cfg(feature = "postgres")]
impl Database<crate::graphql::orm::PostgresBackend> {
    /// Wrap an existing PostgreSQL pool with the managed schema policy.
    pub fn new(pool: <crate::graphql::orm::PostgresBackend as OrmBackend>::Pool) -> Self {
        Self::base(pool, Self::default_schema_policy())
    }

    /// Open a PostgreSQL database and wrap it in a [`Database`] handle.
    ///
    /// This is the normal app-facing constructor when callers do not need raw
    /// SQLX pool customization.
    ///
    /// # Errors
    ///
    /// Returns an error if the URL is invalid or the pool cannot connect.
    pub async fn connect_postgres(database_url: impl AsRef<str>) -> crate::Result<Self> {
        Self::connect_postgres_with_options(database_url, ConnectionOptions::default()).await
    }

    /// Open a PostgreSQL database with ORM-owned connection options.
    ///
    /// With `sslmode=verify-ca`, SQLx verifies certificates with rustls's
    /// process-wide crypto provider. If the process has none, this installs the
    /// provider of the selected PostgreSQL TLS feature: `ring` for `postgres`,
    /// `aws-lc-rs` for `postgres-hybrid-tls`. To choose one yourself, call
    /// rustls's `CryptoProvider::install_default()` before the first connect:
    /// rustls accepts one installation per process, so a later call fails.
    ///
    /// # Errors
    ///
    /// Returns an error if the URL is invalid or the pool cannot connect. With
    /// the `postgres-hybrid-tls` feature it also refuses, before connecting, a
    /// build whose SQLx does not offer hybrid post-quantum key exchange.
    pub async fn connect_postgres_with_options(
        database_url: impl AsRef<str>,
        options: ConnectionOptions,
    ) -> crate::Result<Self> {
        let mut pool_options = sqlx::postgres::PgPoolOptions::new();
        if let Some(max_connections) = options.max_connections {
            pool_options = pool_options.max_connections(max_connections);
        }
        let connect_options: sqlx::postgres::PgConnectOptions = database_url.as_ref().parse()?;
        #[cfg(feature = "postgres-hybrid-tls")]
        postgres_hybrid_tls::verify_postgres_hybrid_tls()?;
        postgres_verify_ca::install_provider(&connect_options);
        let pool = pool_options.connect_with(connect_options).await?;
        Ok(Self::new(pool))
    }

    /// Start configuring a handle around an existing PostgreSQL pool.
    pub fn builder(
        pool: <crate::graphql::orm::PostgresBackend as OrmBackend>::Pool,
    ) -> DatabaseBuilder<crate::graphql::orm::PostgresBackend> {
        DatabaseBuilder {
            database: Self::new(pool),
        }
    }
}

#[cfg(feature = "_mssql")]
impl Database<crate::graphql::orm::MssqlBackend> {
    /// Wrap an existing SQL Server pool with the external read-only schema policy.
    pub fn new(pool: <crate::graphql::orm::MssqlBackend as OrmBackend>::Pool) -> Self {
        Self::base(pool, Self::default_schema_policy())
    }

    /// Open a read-only SQL Server connection pool and wrap it in a [`Database`] handle.
    ///
    /// # Errors
    ///
    /// Returns an error if the ADO connection string is invalid or the pool cannot connect.
    pub async fn connect_ado(connection_string: &str) -> crate::Result<Self> {
        let pool = crate::db::mssql::MssqlPool::connect_ado(connection_string).await?;
        Ok(Self::new(pool))
    }

    /// Open a deliberately writable SQL Server pool for entity DML against an
    /// externally managed schema.
    ///
    /// # Errors
    ///
    /// Returns an error if the ADO connection string is invalid or the pool cannot connect.
    pub async fn connect_ado_external_writable(connection_string: &str) -> crate::Result<Self> {
        let pool =
            crate::db::mssql::MssqlPool::connect_ado_external_writable(connection_string).await?;
        Ok(Self::base(pool, SchemaPolicy::ExternalWritable))
    }

    /// [`Self::transaction_with_auth`] that also reports how this exact
    /// transaction ended on SQL Server.
    ///
    /// The first value is what [`Self::transaction_with_auth`] would return:
    /// the callback's own error stays inside
    /// [`TransactionError::Rejected`](crate::graphql::orm::TransactionError::Rejected)
    /// or [`Retryable`](crate::graphql::orm::TransactionError::Retryable), and
    /// nothing is retried. The second is this call's
    /// [`MssqlTransactionOutcome`](crate::db::mssql::MssqlTransactionOutcome).
    /// Unlike
    /// [`TransactionError::commit_outcome`](crate::graphql::orm::TransactionError::commit_outcome),
    /// which is derived from the error variant, it reports `RolledBack` only
    /// when the server confirmed the rollback.
    ///
    /// The outcome is `Unknown` whenever the proof is incomplete: the
    /// connection was lost or discarded, a statement or the rollback timed
    /// out, a response was interrupted, the commit failed, or the server had
    /// already ended the transaction (a deadlock victim, an error under
    /// `XACT_ABORT`, transaction-control SQL in a statement, trigger or
    /// procedure). If such SQL also began another transaction, the server
    /// reports no error: the first value can then be `Ok` while the outcome is
    /// `Unknown`, because what was committed is not this transaction. Losing
    /// the answer to the begin batch is also `Unknown`, although the callback
    /// never ran.
    ///
    /// `RolledBack` covers this transaction only, not writes the callback made
    /// through another handle, connection or service.
    ///
    /// Compared with [`Self::transaction_with_auth`], the begin batch and the
    /// batch that ends the transaction also return `CURRENT_TRANSACTION_ID()`,
    /// and the ORM compares the two. There is no extra round trip. SQL Server
    /// before 2016 has no such function, so every transaction that started
    /// there is `Unknown`.
    ///
    /// # Cancellation and panics
    ///
    /// The outcome is returned only when the call completes. If the returned
    /// future is dropped, or the callback panics and unwinds through it, the
    /// caller gets no outcome and must treat the transaction as `Unknown`,
    /// even if the commit had been acknowledged and only post-commit work was
    /// left. To keep the outcome when a request is cancelled, run the call in
    /// a task the host owns. A
    /// [commit gate](crate::graphql::orm::MutationContext::set_mssql_commit_gate)
    /// works here too, and its watch survives cancellation. The watch follows
    /// the commit batch and does not compare transactions.
    ///
    /// # Errors
    ///
    /// The first value holds the errors of [`Self::transaction_with_auth`].
    /// `TransactionMode::ReadSnapshot` is refused as invalid input, because a
    /// read snapshot has no work to commit or roll back.
    pub async fn transaction_with_outcome<T, F>(
        &self,
        mode: crate::graphql::orm::TransactionMode,
        auth: Option<&crate::graphql::orm::DbAuthContext>,
        callback: F,
    ) -> (
        Result<T, crate::graphql::orm::TransactionError>,
        crate::db::mssql::MssqlTransactionOutcome,
    )
    where
        F: for<'tx> FnOnce(
            &'tx mut crate::graphql::orm::MutationContext<'_, crate::graphql::orm::MssqlBackend>,
        ) -> futures::future::BoxFuture<'tx, Result<T, OrmPublicError>>,
    {
        let outcome = crate::db::mssql::transaction_outcome::OutcomeSlot::new();
        let result = self
            .outcome_transaction_boxed(mode, auth, outcome.clone(), callback)
            .await;
        (result, outcome.get())
    }

    #[inline(never)]
    fn outcome_transaction_boxed<'a, 'auth, T, F>(
        &'a self,
        mode: crate::graphql::orm::TransactionMode,
        auth: Option<&'auth crate::graphql::orm::DbAuthContext>,
        outcome: crate::db::mssql::transaction_outcome::OutcomeSlot,
        callback: F,
    ) -> std::pin::Pin<
        Box<
            impl std::future::Future<Output = Result<T, crate::graphql::orm::TransactionError>>
            + use<'a, 'auth, T, F>,
        >,
    >
    where
        F: for<'tx> FnOnce(
            &'tx mut crate::graphql::orm::MutationContext<'_, crate::graphql::orm::MssqlBackend>,
        ) -> futures::future::BoxFuture<'tx, Result<T, OrmPublicError>>,
    {
        use crate::graphql::orm::{MssqlBackend, TransactionError, TransactionMode};

        Box::pin(async move {
            Self::check_write_scope()?;
            if mode == TransactionMode::ReadSnapshot {
                return Err(TransactionError::Rejected(OrmPublicError::with_message(
                    OrmErrorCode::InvalidInput,
                    "a read snapshot has no transaction outcome",
                )));
            }
            ORM_TRANSACTION_ACTIVE
                .scope(true, async move {
                    let clock = self.transaction_probe_clock(mode);
                    let begun = self.pool().begin_transaction(mode, Some(outcome)).await;
                    let (tx, probe) = clock
                        .observe(begun)
                        .map_err(classify_transaction_error::<MssqlBackend>)?;
                    let (result, post_commit, _) = self
                        .run_open_transaction_boxed(tx, probe, mode, auth, callback)
                        .await;
                    if let Some(post) = post_commit {
                        self.run_post_commit_boxed(post).await;
                    }
                    result
                })
                .await
        })
    }

    /// Start configuring a handle around an existing SQL Server pool.
    pub fn builder(
        pool: <crate::graphql::orm::MssqlBackend as OrmBackend>::Pool,
    ) -> DatabaseBuilder<crate::graphql::orm::MssqlBackend> {
        DatabaseBuilder {
            database: Self::new(pool),
        }
    }
}

/// Configures a database handle around an existing backend pool before use.
pub struct DatabaseBuilder<B: OrmBackend = DefaultBackend> {
    database: Database<B>,
}

impl<B: OrmBackend> DatabaseBuilder<B> {
    /// Set the schema ownership policy for the resulting [`Database`].
    pub fn schema_policy(mut self, schema_policy: SchemaPolicy) -> Self {
        self.database.inner_mut().schema_policy = schema_policy;
        self
    }

    /// Label the source the resulting [`Database`] serves; see
    /// [`Database::source_label`].
    pub fn source_label(mut self, label: impl Into<String>) -> Self {
        self.database = self.database.with_source_label(label);
        self
    }

    /// Declare that another product owns this database's backup and restore.
    ///
    /// Off by default. Enabling this refuses ORM backup, restore and restore
    /// fencing before database access. On SQL Server, ordinary queries and
    /// writes use neither the restore marker nor its application lock.
    ///
    /// Set this on every handle: a default handle can still back up, restore,
    /// or fence the same database where supported, and opted-in writers can
    /// keep writing during that restore. On PostgreSQL and SQLite,
    /// `Database::new(db.pool().clone())` drops this setting.
    ///
    /// Before opting in on an existing SQL Server database, call
    /// [`Database::restore_in_progress`] on a default handle and resolve any
    /// interrupted restore. Drop the marker only after confirming that the
    /// database is fully restored, since opted-in handles skip the check.
    /// This setting does not change schema ownership or grant write access.
    pub fn externally_managed_backup_restore(mut self, enabled: bool) -> Self {
        self.database = self
            .database
            .with_externally_managed_backup_restore(enabled);
        self
    }

    /// Enable or disable change-journal recording for generated write paths.
    pub fn change_journal_enabled(mut self, enabled: bool) -> Self {
        self.database.inner_mut().change_journal_enabled = enabled;
        self
    }

    /// Set pagination defaults and caps for generated connection resolvers.
    pub fn pagination_config(mut self, pagination_config: PaginationConfig) -> Self {
        self.database.inner_mut().pagination_config = pagination_config;
        self
    }

    /// Set the default connection limit used when GraphQL `page.limit` is omitted.
    ///
    /// Pass `None` to preserve unbounded omitted-limit behavior.
    pub fn default_page_limit(mut self, limit: Option<i64>) -> Self {
        self.database.inner_mut().pagination_config.default_limit = limit;
        self
    }

    /// Set the maximum accepted explicit or default connection limit.
    ///
    /// Pass `None` to disable limit capping.
    pub fn max_page_limit(mut self, limit: Option<i64>) -> Self {
        self.database.inner_mut().pagination_config.max_limit = limit;
        self
    }

    /// Refuse a client page limit above the maximum with
    /// `PAGE_LIMIT_EXCEEDED` instead of reducing it. Off by default; see
    /// [`Self::refuse_oversized_page_limit`].
    pub fn refuse_oversized_page_limit(mut self, refuse: bool) -> Self {
        self.database.inner_mut().refuse_oversized_limit = refuse;
        self
    }

    /// Let generated schemas built from this database render the text of an
    /// uncoded host callback error; see
    /// [`Database::with_uncoded_callback_messages_exposed`]. Off by default.
    pub fn expose_uncoded_callback_messages(mut self, expose: bool) -> Self {
        self.database.inner_mut().expose_uncoded_callback_messages = expose;
        self
    }

    /// Refuse a client page offset above `max_offset` with
    /// `PAGE_LIMIT_EXCEEDED`, on every backend.
    ///
    /// The default is [`PaginationConfig::DEFAULT_MAX_OFFSET`]
    /// (`Some(10_000)`). `None` is the explicit opt-out: it leaves client
    /// offsets unbounded, as before the breaking release. Every backend
    /// reads and discards the rows an offset skips, so one large offset costs
    /// a scan of that many rows; page deeper with keyset cursors. The bound
    /// applies to generated list roots, to-many
    /// relation pages and search pages, to custom resolvers that resolve
    /// their page through
    /// [`ClientPaginationConfig::resolve_client_page`](crate::graphql::orm::ClientPaginationConfig::resolve_client_page),
    /// and to Rust reads that take a `PageInput`: `EntityQuery::paginate`
    /// followed by `fetch_connection*` (its `fetch_all` and `fetch_one` reads
    /// do not check the offset), and `EntitySearchQuery::paginate` followed
    /// by any fetch. An offset set with a builder's own
    /// `offset(n)`, including the search builders', is trusted code and is
    /// not bounded.
    pub fn max_page_offset(mut self, max_offset: Option<i64>) -> Self {
        self.database.inner_mut().max_page_offset = max_offset;
        self
    }

    /// Set the maximum rows one generated GraphQL `updateMany` or
    /// `deleteMany` loads and locks; see
    /// [`PaginationConfig::max_bulk_write_rows`]. A bulk write that selects
    /// more is refused with `PAGE_LIMIT_EXCEEDED`. Pass `None` to remove the
    /// bound.
    pub fn max_bulk_write_rows(mut self, limit: Option<i64>) -> Self {
        self.database
            .inner_mut()
            .pagination_config
            .max_bulk_write_rows = limit;
        self
    }

    /// Disable both the default connection limit and max-limit cap.
    pub fn unbounded_pagination(mut self) -> Self {
        self.database.inner_mut().pagination_config = PaginationConfig::unbounded();
        self
    }

    /// Configure event-independent Changed authority checks (base 1–300 seconds).
    /// The default is 30 seconds, plus independently chosen 0–10% jitter per period.
    pub fn subscription_authority_recheck_interval(
        mut self,
        interval: std::time::Duration,
    ) -> Self {
        self.database
            .set_subscription_authority_recheck_interval(interval);
        self
    }

    /// Refuse a generated `Changed` subscription whose selection can never be
    /// streamed (a relation, a computed field or an unavailable key) with
    /// `extensions.code` `SUBSCRIPTION_SELECTION_UNSUPPORTED` instead of
    /// `INVALID_INPUT`. Off by default, so clients that match
    /// `INVALID_INPUT` keep working; the message is the same either way.
    /// Other invalid stream input, such as a `Keys` list over its bound,
    /// stays `INVALID_INPUT`.
    pub fn subscription_selection_unsupported_code(mut self, enabled: bool) -> Self {
        self.database
            .inner_mut()
            .subscription_selection_unsupported_code = enabled;
        self
    }

    /// Add `extensions.outcome` to every error a generated create, upsert,
    /// update, delete, `updateMany` or `deleteMany` root raises: `refused`
    /// (nothing was attempted), `failed` (attempted and rolled back),
    /// `committed`, or `unknown` (for example a failed commit). Off by
    /// default, so responses are unchanged; see
    /// [`MutationOutcome`](crate::graphql::errors::MutationOutcome).
    ///
    /// With this set, a generated bulk write whose commit fails raises a
    /// top-level error with `outcome: "unknown"` instead of returning
    /// `success: false`, so `success: false` always means nothing was written.
    pub fn mutation_error_outcome(mut self, enabled: bool) -> Self {
        self.database.inner_mut().mutation_error_outcome = enabled;
        self
    }

    /// Narrow the target rows of generated GraphQL `updateMany` and
    /// `deleteMany` to the caller's read visibility. On by default since the
    /// breaking release; pass `false` to select targets as releases before it
    /// did. The default does not enable
    /// [`mssql_snapshot_bulk_write_targets`](Self::mssql_snapshot_bulk_write_targets),
    /// which stays a separate opt-in.
    ///
    /// When on and the row policy declares no
    /// [`write_target_prefilter`](crate::graphql::orm::RowPolicy::write_target_prefilter),
    /// a `Prefilter` or `Complete` predicate from
    /// [`RowPolicy::read_visibility`](crate::graphql::orm::RowPolicy::read_visibility)
    /// on the `GraphqlMutation` surface is added to the bulk write's locking
    /// read. Rows outside it are not passed to a row callback or counted
    /// against the bulk bound or scan budget, and on PostgreSQL they are not
    /// locked. On SQL Server the read stays the single serializable
    /// `UPDLOCK, HOLDLOCK` read, which may lock rows a scan reads outside the
    /// predicate, unless
    /// [`mssql_snapshot_bulk_write_targets`](Self::mssql_snapshot_bulk_write_targets)
    /// is also on.
    /// Every selected row is still classified by the row callbacks, so visible
    /// rows give the same payload and writes.
    ///
    /// A row the caller may write but not read is then left out, as a missing
    /// row is; a declared `write_target_prefilter` takes precedence in both
    /// modes and keeps such rows targets. With this on, an error from
    /// `read_visibility` on the `GraphqlMutation` surface refuses the bulk
    /// write, so a policy that returns `Err` for some callers (for example
    /// write-only ones) must return `CallbackOnly` instead to keep their bulk
    /// writes working. Single-row and repository writes are unaffected.
    ///
    /// When off, a bulk write selects every row its filter matches and the
    /// row callbacks classify each one, so rows outside the caller's read
    /// visibility are locked and passed to the callbacks.
    pub fn narrow_bulk_writes_to_read_visibility(mut self, enabled: bool) -> Self {
        self.database
            .inner_mut()
            .narrow_bulk_writes_to_read_visibility = enabled;
        self
    }

    /// Present the originating request's authority to entity and row policies
    /// for the nested writes and reads of a mutation hook. Off by default.
    ///
    /// A mutation hook's operations on its
    /// [`MutationContext`](crate::graphql::orm::MutationContext) reach
    /// policies with `ctx = None` on the `Repository` surface, so a policy
    /// that requires a request refuses them even when the GraphQL caller
    /// holds the authority. With this on, a hook that a generated GraphQL
    /// mutation invokes presents a
    /// [`HookRequestAuthority`](crate::graphql::auth::HookRequestAuthority) on
    /// the entity and row checks of those operations, through
    /// [`PolicyAuthority::hook_request`](crate::graphql::auth::PolicyAuthority::hook_request).
    /// `ctx` and the surface are unchanged, and repository field decisions
    /// do not receive it.
    ///
    /// The setting grants nothing by itself. Only a policy that reads the
    /// authority in a `*_with_authority` method decides differently:
    /// [`ScopeEntityPolicy`](crate::graphql::orm::ScopeEntityPolicy) then
    /// applies its scope requirement to the originating subject, and a host
    /// policy that overrides none of those methods decides as before.
    ///
    /// The authority belongs to the hook's transaction. No `Database` handle
    /// carries it, including the one
    /// [`MutationContext::database`](crate::graphql::orm::MutationContext::database)
    /// returns, so a repository call, another transaction, a spawned task, a
    /// post-commit action or a later request never presents it. Only a
    /// generated GraphQL mutation whose request is admitted to write the
    /// mutation's entity attaches it;
    /// [`MutationContext::run_mutation_hook`](crate::graphql::orm::MutationContext::run_mutation_hook)
    /// does not.
    pub fn propagate_request_authority_to_hooks(mut self, enabled: bool) -> Self {
        self.database
            .inner_mut()
            .propagate_request_authority_to_hooks = enabled;
        self
    }

    /// SQL Server only: let a narrowed bulk write select its targets from
    /// snapshots instead of the serializable locking read, so it never locks
    /// or waits on a row outside its candidates, except through lock
    /// escalation (see below). Off by default, and
    /// independent of
    /// [`narrow_bulk_writes_to_read_visibility`](Self::narrow_bulk_writes_to_read_visibility),
    /// which it requires. **It weakens the bulk write's transaction from
    /// serializable.**
    ///
    /// It applies to a generated GraphQL `updateMany` or `deleteMany` with a
    /// SQL predicate (read visibility or a `write_target_prefilter`), when the
    /// database has `READ_COMMITTED_SNAPSHOT` on and the target is a base
    /// table whose key has an enabled, unfiltered unique single-column index, of type
    /// `uniqueidentifier`, `nvarchar`/`nchar` or an integer, with row locks
    /// allowed on every index. Otherwise the serializable locking read is
    /// used. The write reads its candidates in one snapshot without a lock,
    /// locks only those keys exclusively by a forced key seek and checks them
    /// again, then reads the candidates again in a new snapshot and refuses
    /// the write with a retryable `SERVICE_UNAVAILABLE` if they are not
    /// exactly the locked rows that still match.
    ///
    /// The guarantee is exactly this: the target set equals the rows that
    /// match at the validation snapshot, and they cannot change before the
    /// write commits. No range is locked, so another transaction can commit a
    /// row that starts to match after the validation snapshot, together with
    /// other changes, without waiting for the write; later reads in the same
    /// bulk write (before-update hooks, field authorizers, triggers) can see
    /// those other changes while the row itself is not written. The
    /// strict-authorization reference lists what else remains, including that
    /// SQL Server can escalate the write's row locks to a table lock, which
    /// covers hidden rows.
    pub fn mssql_snapshot_bulk_write_targets(mut self, enabled: bool) -> Self {
        self.database.inner_mut().mssql_snapshot_bulk_write_targets = enabled;
        self
    }

    /// Set the maximum `Keys` list length for generated `Changed` subscriptions.
    pub fn subscription_key_limit(mut self, limit: usize) -> Self {
        self.database.inner_mut().subscription_key_limit = limit;
        self
    }

    /// Set the event channel capacity; see [`Database::set_event_channel_capacity`].
    pub fn event_channel_capacity(self, capacity: usize) -> Self {
        self.database.set_event_channel_capacity(capacity);
        self
    }

    /// Set the authorization policy enforcement mode.
    pub fn authorization_mode(mut self, authorization_mode: AuthorizationMode) -> Self {
        self.database.inner_mut().authorization_mode = authorization_mode;
        self
    }

    /// Report the lifecycle timing of ORM-managed write transactions to
    /// `observer`; see [`Database::with_transaction_observer`].
    pub fn transaction_observer(mut self, observer: impl TransactionObserver + 'static) -> Self {
        self.database = self.database.with_transaction_observer(observer);
        self
    }

    /// Bound how many detached generated writes may run deferred actions at
    /// once. Defaults to [`DEFAULT_DETACHED_WRITE_CONCURRENCY`]; `0` is
    /// treated as `1`, and values above the Tokio semaphore maximum are
    /// clamped to it.
    ///
    /// A detached write is a standalone generated write whose caller dropped
    /// it after its commit started; see [`Database::drain_detached_writes`].
    /// Its commit is already bounded by the pool: the transaction holds its
    /// connection. Once the commit returns that connection, a detached write
    /// waits for one of these turns before its next deferred action and holds
    /// it until its last action ends. Waiting writes hold no connection. An
    /// action already running when its caller is dropped finishes first.
    /// Writes whose callers are still waiting never take a turn.
    pub fn detached_write_concurrency(mut self, limit: usize) -> Self {
        self.database.inner_mut().detached_writes = Arc::new(DetachedWrites::new(limit));
        self
    }

    /// Match declared scope requirements with a host
    /// [`ScopeMatcher`](crate::graphql::auth::ScopeMatcher) instead of exact
    /// string equality. Exact by default.
    ///
    /// The matcher decides every fixed and templated scope that generated
    /// queries, mutations and subscriptions, `#[graphql_orm_custom_operations]`
    /// roots and [`ScopeEntityPolicy`](crate::graphql::orm::ScopeEntityPolicy)
    /// declare. It is asked only whether the subject holds one required
    /// scope; the declared any-of/all-of shape, empty-requirement refusal,
    /// entity/row/field policies, tenant restrictions, assurance and database
    /// RLS are unchanged and independent of it. A matcher error or panic
    /// denies with `AUTHORIZATION_MISCONFIGURED`.
    ///
    /// The generated schema builders add this value to the schema data. A
    /// schema built by hand must add [`Database::scope_matching`] too:
    /// otherwise every generated entity access is refused with
    /// `AUTHORIZATION_MISCONFIGURED` before any SQL runs, as is a request whose
    /// schema or request data carries any other value. `compose_schema_roots!`
    /// requires every root set to install the same value. A handwritten
    /// resolver on a hand-built schema that bypasses generated entity access
    /// should call [`Database::admit_scope_matching`] before it reaches other
    /// resources.
    ///
    /// Exported catalogues and Federation SDL must declare the mode as well,
    /// so a router or AI broker never applies exact matching to these
    /// requirements:
    /// `graphql_orm_operation_catalog().clone().with_scope_matching(db.scope_matching_mode())`
    /// for the catalogues, and
    /// [`federation_sdl_with_scope_matching`](crate::graphql::federation::federation_sdl_with_scope_matching)
    /// with that catalogue for the SDL.
    pub fn scope_matching(mut self, scope_matching: crate::graphql::auth::ScopeMatching) -> Self {
        self.database.inner_mut().scope_matching = scope_matching;
        self
    }

    /// Build the configured [`Database`] handle.
    pub fn build(self) -> Database<B> {
        self.database
    }
}

/// Conversions shared by every backend's generated row decoding. Each
/// backend's helper module re-exports these, so they cannot drift apart.
mod row_helpers {
    /// Deserialize a JSON text column to the requested Rust type.
    ///
    /// # Errors
    ///
    /// Returns a database decode error for invalid or incompatible JSON.
    pub fn json_from_str<T>(value: &str) -> crate::Result<T>
    where
        T: serde::de::DeserializeOwned,
    {
        serde_json::from_str(value).map_err(|error| sqlx::Error::Decode(Box::new(error)))
    }

    /// Format a UUID as hyphenated text.
    pub fn uuid_to_string(value: &uuid::Uuid) -> String {
        value.to_string()
    }

    /// Interpret zero as false and any nonzero integer as true.
    pub fn int_to_bool(value: i32) -> bool {
        value != 0
    }

    /// Parse a textual UUID.
    ///
    /// # Errors
    ///
    /// Returns the UUID parser's error for an invalid value.
    pub fn str_to_uuid(value: &str) -> Result<uuid::Uuid, uuid::Error> {
        uuid::Uuid::parse_str(value)
    }

    /// Copy a text-backed datetime value into an owned string without parsing it.
    pub fn str_to_datetime(value: &str) -> Result<String, std::convert::Infallible> {
        Ok(value.to_string())
    }

    /// Decode a legacy text-backed list. Malformed JSON, a non-array value, or
    /// an element incompatible with `T` yields an empty list.
    ///
    /// Use the backend's `json_from_str` or `json_from_value` to report decode
    /// errors. Generated fields declared with the JSON storage attribute use
    /// those fallible conversions.
    pub fn json_to_vec<T>(value: &str) -> Vec<T>
    where
        T: serde::de::DeserializeOwned,
    {
        json_from_str(value).unwrap_or_default()
    }
}

#[cfg(feature = "sqlite")]
/// Row value conversions used by generated SQLite decoders.
pub mod sqlite_helpers {
    pub use super::row_helpers::{
        int_to_bool, json_from_str, json_to_vec, str_to_datetime, str_to_uuid, uuid_to_string,
    };
}

#[cfg(feature = "postgres")]
/// Row value conversions used by generated PostgreSQL decoders.
pub mod postgres_helpers {
    pub use super::row_helpers::{
        int_to_bool, json_to_vec, str_to_datetime, str_to_uuid, uuid_to_string,
    };

    /// Deserialize a PostgreSQL JSON value to the requested Rust type.
    ///
    /// # Errors
    ///
    /// Returns a database decode error if the value cannot deserialize into that type.
    pub fn json_from_value<T>(value: serde_json::Value) -> crate::Result<T>
    where
        T: serde::de::DeserializeOwned,
    {
        serde_json::from_value(value).map_err(|error| sqlx::Error::Decode(Box::new(error)))
    }
}

#[cfg(feature = "_mssql")]
/// Row value conversions used by generated SQL Server decoders.
pub mod mssql_helpers {
    pub use super::row_helpers::{
        int_to_bool, json_from_str, json_to_vec, str_to_datetime, str_to_uuid, uuid_to_string,
    };
}

#[cfg(test)]
mod detached_write_tests {
    use super::DetachedWrites;
    use std::sync::Arc;

    #[tokio::test]
    async fn detached_turns_are_bounded_and_drain_waits_for_tracked_writes() {
        assert_eq!(DetachedWrites::new(0).limit, 1);
        let writes = Arc::new(DetachedWrites::new(1));
        let first = writes.track();
        let second = writes.track();
        assert_eq!(writes.in_flight(), 2);

        let turn = writes.permit().await;
        let mut waiting = std::pin::pin!(writes.permit());
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        drop(turn);
        assert!(waiting.await.is_some());

        let mut drained = std::pin::pin!(writes.drain());
        assert!(futures::poll!(drained.as_mut()).is_pending());
        drop(first);
        assert!(futures::poll!(drained.as_mut()).is_pending());
        drop(second);
        drained.await;
        assert_eq!(writes.in_flight(), 0);
        writes.drain().await;
    }
}

#[cfg(test)]
mod database_contract_tests {
    use super::*;

    #[cfg(feature = "_mssql")]
    #[test]
    fn snapshot_policy_view_preserves_external_backup_ownership_from_pool() {
        use crate::graphql::orm::MssqlBackend;

        let pool = mssql::MssqlPool::new(tiberius::Config::new());
        let external = Database::<MssqlBackend>::builder(pool.clone())
            .externally_managed_backup_restore(true)
            .build();

        assert!(!pool.externally_managed_backup_restore);
        let rewrapped = Database::<MssqlBackend>::builder(external.pool().clone()).build();
        assert!(rewrapped.backup_restore_is_externally_managed());

        let policy_view = rewrapped.snapshot_policy_view().clone();
        assert!(policy_view.backup_restore_is_externally_managed());
        assert!(policy_view.try_pool().is_err());
    }

    /// A handle's identity follows the handle, not its address (#921).
    #[cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]
    #[tokio::test]
    async fn a_handle_identity_is_not_its_address() {
        let mut slot = Database::connect_sqlite("sqlite::memory:").await.unwrap();
        let address = std::ptr::from_ref(&slot);
        let first = slot.handle_identity();
        // Every reference to one handle sees the same identity.
        let shared = std::sync::Arc::new(slot.clone());
        assert_eq!(
            shared.handle_identity(),
            std::sync::Arc::clone(&shared).handle_identity()
        );
        // A clone is another handle.
        assert_ne!(shared.handle_identity(), first);
        // A replacement at the recycled address is another handle.
        let replaced = std::mem::replace(&mut slot, Database::clone(&shared));
        assert_eq!(std::ptr::from_ref(&slot), address);
        assert_ne!(slot.handle_identity(), first);
        assert_ne!(slot.handle_identity(), shared.handle_identity());
        // A moved handle keeps its identity.
        let moved = Box::new(replaced);
        assert_eq!(moved.handle_identity(), first);
    }

    #[test]
    fn missing_policy_uses_the_mode_and_policy_scope() {
        use AuthorizationMode::*;
        use PolicyScope::*;

        for (mode, expected) in [
            (LegacyPermissive, [Ok(true); 6]),
            (
                DeclaredPoliciesRequired,
                [Ok(true), Err(()), Ok(true), Err(()), Ok(true), Err(())],
            ),
            (
                ExplicitPolicyForAllExposedOperations,
                [Ok(false), Ok(false), Ok(true), Ok(false), Ok(true), Err(())],
            ),
        ] {
            let actual = [
                (Entity, false),
                (Entity, true),
                (Row, false),
                (Row, true),
                (Field, false),
                (Field, true),
            ]
            .map(|(scope, declared)| {
                missing_policy_access(mode, scope, declared, || "missing provider".into()).map_err(
                    |error| {
                        assert_eq!(error.code, OrmErrorCode::AuthorizationMisconfigured);
                    },
                )
            });
            assert_eq!(actual, expected, "{mode:?}");
        }
    }

    #[test]
    fn legacy_array_fallback_and_explicit_json_decode_keep_their_contracts() {
        for invalid in ["{", "null", r#"[1,"two"]"#] {
            assert!(row_helpers::json_to_vec::<i32>(invalid).is_empty());
            assert!(matches!(
                row_helpers::json_from_str::<Vec<i32>>(invalid),
                Err(sqlx::Error::Decode(_))
            ));
        }
        assert_eq!(row_helpers::json_to_vec::<i32>("[1,2]"), [1, 2]);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn database_clone_shares_inner_arc_with_fresh_identity_and_cow_setters() {
        let db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
        let cloned = db.clone();
        assert!(Arc::ptr_eq(&db.inner, &cloned.inner));
        assert_ne!(db.handle_identity(), cloned.handle_identity());

        let modified = cloned.with_change_journal();
        assert!(!db.change_journal_enabled());
        assert!(modified.change_journal_enabled());
        assert!(!Arc::ptr_eq(&db.inner, &modified.inner));
        assert!(Arc::ptr_eq(
            &db.inner.event_senders,
            &modified.inner.event_senders
        ));
        assert!(Arc::ptr_eq(
            &db.inner.detached_writes,
            &modified.inner.detached_writes
        ));
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    fn assert_bounded_transaction_futures<B: TransactionBackend>() {
        fn future_size<A, Fut: std::future::Future, F: FnOnce(A) -> Fut>(_: F) -> usize {
            std::mem::size_of::<Fut>()
        }

        let tx_size = future_size(|db: &Database<B>| {
            db.transaction(crate::graphql::orm::TransactionMode::StateMachine, |_| {
                Box::pin(async { Ok::<(), OrmPublicError>(()) })
            })
        });
        let tx_auth_size = future_size(|db: &Database<B>| {
            db.transaction_with_auth(
                crate::graphql::orm::TransactionMode::StateMachine,
                None,
                |_| Box::pin(async { Ok::<(), OrmPublicError>(()) }),
            )
        });
        let snapshot_size = future_size(|db: &Database<B>| {
            db.read_snapshot_transaction(|_| Box::pin(async { Ok::<(), OrmPublicError>(()) }))
        });
        let retention_size = future_size(|db: &Database<B>| {
            db.retention_transaction(|_| Box::pin(async { Ok::<(), OrmPublicError>(()) }))
        });

        assert!(tx_size <= 256, "transaction future grew to {tx_size} bytes");
        assert!(
            tx_auth_size <= 256,
            "transaction_with_auth future grew to {tx_auth_size} bytes"
        );
        assert!(
            snapshot_size <= 256,
            "read_snapshot_transaction future grew to {snapshot_size} bytes"
        );
        assert!(
            retention_size <= 256,
            "retention_transaction future grew to {retention_size} bytes"
        );
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    #[test]
    fn transaction_runner_futures_stay_bounded_across_backends() {
        #[cfg(feature = "sqlite")]
        {
            assert_bounded_transaction_futures::<crate::graphql::orm::SqliteBackend>();
            fn future_size<A, Fut: std::future::Future, F: FnOnce(A) -> Fut>(_: F) -> usize {
                std::mem::size_of::<Fut>()
            }
            let nowait_size = future_size(|db: &Database<crate::graphql::orm::SqliteBackend>| {
                db.try_state_machine_transaction(|_| {
                    Box::pin(async { Ok::<(), OrmPublicError>(()) })
                })
            });
            assert!(
                nowait_size <= 512,
                "try_state_machine_transaction future grew to {nowait_size} bytes"
            );
        }
        #[cfg(feature = "postgres")]
        assert_bounded_transaction_futures::<crate::graphql::orm::PostgresBackend>();
        #[cfg(feature = "_mssql")]
        assert_bounded_transaction_futures::<crate::graphql::orm::MssqlBackend>();
    }
}
