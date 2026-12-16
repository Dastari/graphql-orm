// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]

//! Authenticated cursor-bound [`PolicyClock`] delivery to [`RowPolicy`] (#222).
//!
//! Verifies that:
//! - Page 1 mints a trusted server `PolicyClock` into `gomp2` cursors and
//!   delivers it to both SQL-predicate (`read_visibility_with_authority`) and
//!   residual (`can_read_row_with_authority`) `RowPolicy` callbacks.
//! - Continuations authenticate the `gomp2` cursor against
//!   `AuthorizedPageBinding`, key ring, entity, filter fingerprint, and TTL
//!   *before* calling `RowPolicy`, delivering the verified pinned clock across
//!   advancing wall-clock time while still re-checking current authorization.
//! - Tampered, forged, replayed, cross-subject, cross-entity, cross-filter,
//!   skewed, and expired cursors fail closed before `RowPolicy` or SQL runs.
//! - Existing `RowPolicy` implementations that do not opt into `PolicyClock`
//!   continue compiling and behaving identically, with unchanged generated SDL.

#[cfg(feature = "_mssql")]
#[path = "support/owned_mssql.rs"]
mod owned_mssql;
#[cfg(feature = "postgres")]
#[path = "support/owned_postgres.rs"]
mod owned_postgres;

use graphql_orm::async_graphql::{Context, Request, Response, SimpleObject};
use graphql_orm::prelude::*;
use std::collections::HashSet;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;

#[derive(
    GraphQLEntity,
    GraphQLOperations,
    GraphQLRelations,
    SimpleObject,
    Clone,
    Debug,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "retention_archives",
        plural = "RetentionArchives",
        auth = "none",
        keyset = "id asc"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "retention_archives",
        plural = "RetentionArchives",
        auth = "none",
        keyset = "id asc"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "retention_archives",
        plural = "RetentionArchives",
        auth = "none",
        keyset = "id asc"
    )
)]
struct RetentionArchive {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[filterable(type = "string")]
    tenant_id: String,
    #[relation(target = "RetentionEntry", from = "id", to = "archive_id", multiple)]
    #[graphql(skip)]
    entries: (),
}

#[derive(
    GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "retention_entries",
        plural = "RetentionEntries",
        auth = "none",
        aggregate = true,
        keyset = "seq asc, id asc"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "retention_entries",
        plural = "RetentionEntries",
        auth = "none",
        aggregate = true,
        keyset = "seq asc, id asc"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "retention_entries",
        plural = "RetentionEntries",
        auth = "none",
        aggregate = true,
        keyset = "seq asc, id asc"
    )
)]
struct RetentionEntry {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[filterable(type = "string")]
    archive_id: String,
    #[filterable(type = "number")]
    #[sortable]
    seq: i64,
    #[filterable(type = "string")]
    tenant_id: String,
    #[filterable(type = "string")]
    workspace_id: String,
    #[filterable(type = "number")]
    expires_at: i64,
}

#[derive(Clone, Debug)]
struct RequestScope {
    tenant_id: String,
    workspace_id: String,
    audience: String,
    subject_id: String,
}

impl RequestScope {
    fn base() -> Self {
        Self {
            tenant_id: "tenant-alpha".into(),
            workspace_id: "ws-east".into(),
            audience: "retention.history".into(),
            subject_id: "subject-1".into(),
        }
    }

    fn binding(&self) -> AuthorizedPageBinding {
        AuthorizedPageBinding::builder()
            .component("tenant", &self.tenant_id)
            .component("workspace", &self.workspace_id)
            .component("audience", &self.audience)
            .component("subject", &self.subject_id)
            .build()
            .expect("valid binding")
    }
}

#[derive(SimpleObject, GraphQLSemanticObject)]
#[graphql_orm(classification = "internal")]
struct PinnedRetentionEntryPage {
    #[graphql_orm(maximum_items = 20)]
    nodes: Vec<PinnedClockNode<RetentionEntry>>,
    page_info: ScanPageInfo,
}

#[derive(SimpleObject, GraphQLSemanticObject)]
#[graphql_orm(classification = "internal")]
struct PinnedRetentionArchivePage {
    #[graphql_orm(maximum_items = 20)]
    nodes: Vec<PinnedClockNode<RetentionArchive>>,
    page_info: ScanPageInfo,
}

#[derive(Clone, Debug)]
struct ClockedFilter<F> {
    inner: F,
    clock: PolicyClock,
}

impl<F: DatabaseFilter> DatabaseFilter for ClockedFilter<F> {
    fn validate(&self) -> graphql_orm::Result<()> {
        self.inner.validate()
    }

    fn to_sql_conditions(&self) -> (Vec<String>, Vec<SqlValue>) {
        self.inner.to_sql_conditions()
    }

    fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    fn keyset_filter_identity(&self) -> Option<String> {
        self.inner.keyset_filter_identity()
    }

    fn referenced_fields(&self) -> Vec<&'static str> {
        self.inner.referenced_fields()
    }

    fn policy_clock(&self) -> Option<PolicyClock> {
        Some(self.clock)
    }
}

#[derive(Default)]
struct RetentionPageQueries;

#[graphql_orm_custom_operations(kind = "query", authorization = false)]
#[graphql_orm::async_graphql::Object]
impl RetentionPageQueries {
    /// Cursor-clock-bound page of retention entries.
    async fn pinned_retention_entries(
        &self,
        ctx: &Context<'_>,
        after: Option<String>,
        limit: Option<i64>,
    ) -> async_graphql::Result<PinnedRetentionEntryPage> {
        let db = ctx.data::<Database>()?;
        let scope = ctx.data::<RequestScope>()?;
        let now = require_policy_clock(ctx)?;
        let page = EntityQuery::<RetentionEntry, DefaultBackend>::new()
            .fetch_authorized_page_with_clock(
                db,
                Some(ctx),
                None,
                AuthorizedPageRequest::new(scope.binding())
                    .after(after)
                    .limit(limit)
                    .with_pinned_clock(now),
            )
            .await?;
        let page_info = page.page_info.clone();
        Ok(PinnedRetentionEntryPage {
            nodes: page.pinned_nodes(),
            page_info,
        })
    }

    /// Cursor-clock-bound page of retention archives with nested child entries.
    async fn pinned_retention_archives(
        &self,
        ctx: &Context<'_>,
        after: Option<String>,
        limit: Option<i64>,
    ) -> async_graphql::Result<PinnedRetentionArchivePage> {
        let db = ctx.data::<Database>()?;
        let scope = ctx.data::<RequestScope>()?;
        let now = require_policy_clock(ctx)?;
        let page = EntityQuery::<RetentionArchive, DefaultBackend>::new()
            .fetch_authorized_page_with_clock(
                db,
                Some(ctx),
                None,
                AuthorizedPageRequest::new(scope.binding())
                    .after(after)
                    .limit(limit)
                    .with_pinned_clock(now),
            )
            .await?;
        let page_info = page.page_info.clone();
        Ok(PinnedRetentionArchivePage {
            nodes: page.pinned_nodes(),
            page_info,
        })
    }

    /// Sibling live point lookup in the same GraphQL request (must see request clock, not sibling pinned clock).
    async fn live_retention_entry(
        &self,
        ctx: &Context<'_>,
        id: String,
    ) -> async_graphql::Result<Option<RetentionEntry>> {
        let db = ctx.data::<Database>()?;
        let filter = RetentionEntryWhereInput {
            id: Some(StringFilter {
                eq: Some(id),
                ..Default::default()
            }),
            ..Default::default()
        };
        let query = EntityQuery::<RetentionEntry, DefaultBackend>::new()
            .filter_with_entity_matching(&filter);
        graphql_orm::graphql::orm::fetch_authorized_point_row(db, ctx, query).await
    }

    /// Non-clock-bound `gomp1` page of retention archives inside a GraphQL resolver.
    async fn gomp1_retention_archives(
        &self,
        ctx: &Context<'_>,
        limit: Option<i64>,
    ) -> async_graphql::Result<Vec<RetentionArchive>> {
        let db = ctx.data::<Database>()?;
        let scope = ctx.data::<RequestScope>()?;
        let page = EntityQuery::<RetentionArchive, DefaultBackend>::new()
            .fetch_authorized_page(
                db,
                Some(ctx),
                None,
                AuthorizedPageRequest::new(scope.binding()).limit(limit),
            )
            .await?;
        Ok(page.nodes)
    }

    /// Non-clock-bound `gomp1` page of retention entries inside a GraphQL resolver.
    async fn gomp1_retention_entries(
        &self,
        ctx: &Context<'_>,
        limit: Option<i64>,
    ) -> async_graphql::Result<Vec<RetentionEntry>> {
        let db = ctx.data::<Database>()?;
        let scope = ctx.data::<RequestScope>()?;
        let page = EntityQuery::<RetentionEntry, DefaultBackend>::new()
            .fetch_authorized_page(
                db,
                Some(ctx),
                None,
                AuthorizedPageRequest::new(scope.binding()).limit(limit),
            )
            .await?;
        Ok(page.nodes)
    }

    /// GraphQL aggregate count with an explicit filter timestamp.
    async fn aggregate_retention_entries_at_clock(
        &self,
        ctx: &Context<'_>,
        filter_clock_secs: i64,
    ) -> async_graphql::Result<i64> {
        let db = ctx.data::<Database>()?;
        let filter_clock = PolicyClock::from_unix_seconds(filter_clock_secs).map_err(|err| {
            OrmPublicError::new(OrmErrorCode::InvalidInput)
                .with_internal(err.to_string())
                .into_graphql_error()
        })?;
        let filter = ClockedFilter {
            inner: RetentionEntryWhereInput::default(),
            clock: filter_clock,
        };
        let rows = GroupedAggregateQuery::<
            RetentionEntry,
            ClockedFilter<RetentionEntryWhereInput>,
            RetentionEntryAggregateField,
            DefaultBackend,
        >::new(db)
        .filter(filter)
        .count_rows()?
        .fetch_with_graphql_context(ctx)
        .await?;
        match rows
            .first()
            .and_then(|row| row.metrics.first())
            .map(|metric| &metric.value)
        {
            Some(AggregateValue::Count(count)) => Ok(*count),
            _ => Ok(0),
        }
    }
}

#[cfg(feature = "sqlite")]
schema_roots! {
    backend: "sqlite",
    auth: "none",
    entities: [RetentionArchive, RetentionEntry],
    described_query_types: [RetentionPageQueries],
}
#[cfg(feature = "postgres")]
schema_roots! {
    backend: "postgres",
    auth: "none",
    entities: [RetentionArchive, RetentionEntry],
    described_query_types: [RetentionPageQueries],
}
#[cfg(feature = "_mssql")]
schema_roots! {
    backend: "mssql",
    schema_policy: "external_writable",
    auth: "none",
    entities: [RetentionArchive, RetentionEntry],
    described_query_types: [RetentionPageQueries],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VisibilityMode {
    CompleteSql,
    PrefilterAndResidual,
    CallbackOnly,
}

#[derive(Clone, Debug)]
struct ObservedCall {
    entity: &'static str,
    policy_clock: Option<PolicyClock>,
    cursor_clock: Option<CursorPolicyClock>,
    ctx_clock: Option<PolicyClock>,
}

#[derive(Clone)]
struct ClockAwarePolicy {
    mode: Arc<Mutex<VisibilityMode>>,
    require_cursor_clock_for_entries: Arc<AtomicBool>,
    entity_denied: Arc<AtomicBool>,
    row_policy_denied: Arc<AtomicBool>,
    revoked_ids: Arc<Mutex<HashSet<String>>>,
    active_tenant: Arc<Mutex<String>>,
    visibility_calls: Arc<Mutex<Vec<ObservedCall>>>,
    row_calls: Arc<Mutex<Vec<ObservedCall>>>,
}

impl ClockAwarePolicy {
    fn new(mode: VisibilityMode) -> Self {
        Self {
            mode: Arc::new(Mutex::new(mode)),
            require_cursor_clock_for_entries: Arc::new(AtomicBool::new(false)),
            entity_denied: Arc::new(AtomicBool::new(false)),
            row_policy_denied: Arc::new(AtomicBool::new(false)),
            revoked_ids: Arc::new(Mutex::new(HashSet::new())),
            active_tenant: Arc::new(Mutex::new("tenant-alpha".into())),
            visibility_calls: Arc::new(Mutex::new(Vec::new())),
            row_calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn take_visibility_calls(&self) -> Vec<ObservedCall> {
        std::mem::take(&mut *self.visibility_calls.lock().unwrap())
    }

    fn take_row_calls(&self) -> Vec<ObservedCall> {
        std::mem::take(&mut *self.row_calls.lock().unwrap())
    }

    fn tenant_for(&self, ctx: Option<&Context<'_>>) -> String {
        ctx.and_then(|c| c.data_opt::<RequestScope>())
            .map(|s| s.tenant_id.clone())
            .unwrap_or_else(|| self.active_tenant.lock().unwrap().clone())
    }
}

impl EntityPolicy for ClockAwarePolicy {
    fn can_access_entity<'a>(
        &'a self,
        _: Option<&'a Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessKind,
        _: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(!self.entity_denied.load(Ordering::SeqCst)) })
    }
}

impl RowPolicy for ClockAwarePolicy {
    fn read_visibility_with_authority<'a>(
        &'a self,
        authority: PolicyAuthority<'a>,
        ctx: Option<&'a Context<'_>>,
        _: &'a Database,
        entity_name: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        Box::pin(async move {
            let ctx_clock = ctx.and_then(policy_clock_from_context);
            self.visibility_calls.lock().unwrap().push(ObservedCall {
                entity: entity_name,
                policy_clock: authority.policy_clock(),
                cursor_clock: authority.cursor_policy_clock(),
                ctx_clock,
            });
            if self.row_policy_denied.load(Ordering::SeqCst) {
                return Err(OrmPublicError::forbidden().into_graphql_error());
            }
            let tenant = self.tenant_for(ctx);
            if entity_name == RetentionArchive::entity_name() {
                let filter = RetentionArchiveWhereInput {
                    tenant_id: Some(StringFilter {
                        eq: Some(tenant),
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                return Ok(ReadVisibility::Complete(ReadPredicate::from_filter::<
                    DefaultBackend,
                    _,
                >(&filter)?));
            }
            let require_cursor = self.require_cursor_clock_for_entries.load(Ordering::SeqCst);
            let clock = if require_cursor {
                authority
                    .cursor_policy_clock()
                    .map(CursorPolicyClock::effective_clock)
                    .ok_or_else(|| {
                        OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured)
                            .into_graphql_error()
                    })?
            } else {
                authority.policy_clock().ok_or_else(|| {
                    OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured)
                        .into_graphql_error()
                })?
            };
            let mode = *self.mode.lock().unwrap();
            match mode {
                VisibilityMode::CompleteSql => {
                    let filter = RetentionEntryWhereInput {
                        tenant_id: Some(StringFilter {
                            eq: Some(tenant),
                            ..Default::default()
                        }),
                        expires_at: Some(IntFilter {
                            gt: Some(i32::try_from(clock.unix_seconds()).unwrap()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    };
                    Ok(ReadVisibility::Complete(ReadPredicate::from_filter::<
                        DefaultBackend,
                        _,
                    >(&filter)?))
                }
                VisibilityMode::PrefilterAndResidual => {
                    let filter = RetentionEntryWhereInput {
                        tenant_id: Some(StringFilter {
                            eq: Some(tenant),
                            ..Default::default()
                        }),
                        ..Default::default()
                    };
                    Ok(ReadVisibility::Prefilter(ReadPredicate::from_filter::<
                        DefaultBackend,
                        _,
                    >(&filter)?))
                }
                VisibilityMode::CallbackOnly => Ok(ReadVisibility::CallbackOnly),
            }
        })
    }

    fn can_read_row<'a>(
        &'a self,
        _: Option<&'a Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        _: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }

    fn can_read_row_with_authority<'a>(
        &'a self,
        authority: PolicyAuthority<'a>,
        ctx: Option<&'a Context<'_>>,
        _: &'a Database,
        entity_name: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let ctx_clock = ctx.and_then(policy_clock_from_context);
            self.row_calls.lock().unwrap().push(ObservedCall {
                entity: entity_name,
                policy_clock: authority.policy_clock(),
                cursor_clock: authority.cursor_policy_clock(),
                ctx_clock,
            });
            if self.row_policy_denied.load(Ordering::SeqCst) {
                return Err(OrmPublicError::forbidden().into_graphql_error());
            }
            let tenant = self.tenant_for(ctx);
            if let Some(archive) = row.downcast_ref::<RetentionArchive>() {
                return Ok(archive.tenant_id == tenant);
            }
            let entry = row.downcast_ref::<RetentionEntry>().unwrap();
            let require_cursor = self.require_cursor_clock_for_entries.load(Ordering::SeqCst);
            let clock = if require_cursor {
                authority
                    .cursor_policy_clock()
                    .map(CursorPolicyClock::effective_clock)
                    .ok_or_else(|| {
                        OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured)
                            .into_graphql_error()
                    })?
            } else {
                authority.policy_clock().ok_or_else(|| {
                    OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured)
                        .into_graphql_error()
                })?
            };
            if self.revoked_ids.lock().unwrap().contains(&entry.id) {
                return Ok(false);
            }
            Ok(entry.tenant_id == tenant && entry.expires_at > clock.unix_seconds())
        })
    }

    fn can_write_row<'a>(
        &'a self,
        _: Option<&'a Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        _: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
}

/// Legacy policy that implements only the pre-existing `RowPolicy` methods
/// (without `*_with_authority` or `PolicyClock`).
#[derive(Clone, Default)]
struct LegacyRowPolicy {
    observed_ctx_clocks: Arc<Mutex<Vec<Option<PolicyClock>>>>,
    row_checks: Arc<AtomicUsize>,
}

impl EntityPolicy for LegacyRowPolicy {
    fn can_access_entity<'a>(
        &'a self,
        _: Option<&'a Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessKind,
        _: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

impl RowPolicy for LegacyRowPolicy {
    fn read_visibility<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        Box::pin(async move {
            self.observed_ctx_clocks
                .lock()
                .unwrap()
                .push(ctx.and_then(policy_clock_from_context));
            Ok(ReadVisibility::CallbackOnly)
        })
    }

    fn can_read_row<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            self.row_checks.fetch_add(1, Ordering::SeqCst);
            let ctx_clock = ctx.and_then(policy_clock_from_context);
            self.observed_ctx_clocks.lock().unwrap().push(ctx_clock);
            if let Some(entry) = row.downcast_ref::<RetentionEntry>() {
                if let Some(clock) = ctx_clock {
                    return Ok(entry.tenant_id == "tenant-alpha"
                        && entry.expires_at > clock.unix_seconds());
                }
                return Ok(entry.tenant_id == "tenant-alpha");
            }
            Ok(true)
        })
    }

    fn can_write_row<'a>(
        &'a self,
        _: Option<&'a Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        _: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
}

#[derive(Clone, Default)]
struct ReadCapture(Arc<Mutex<Vec<(String, usize)>>>);

impl ReadQueryObserver for ReadCapture {
    fn on_read(&self, sql: &str, rows: usize) {
        self.0.lock().unwrap().push((sql.to_string(), rows));
    }
}

impl ReadCapture {
    fn take(&self) -> Vec<(String, usize)> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

#[cfg(feature = "sqlite")]
struct FixtureOwner;
#[cfg(feature = "sqlite")]
impl FixtureOwner {
    fn cleanup(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        Ok(())
    }
}
#[cfg(feature = "postgres")]
type FixtureOwner = owned_postgres::OwnedPostgres;
#[cfg(feature = "_mssql")]
type FixtureOwner = owned_mssql::OwnedSqlServer;

const KEY_1: [u8; 32] = [0x31; 32];
const KEY_2: [u8; 32] = [0x72; 32];
const BASE_TS: i64 = 1_750_000_000;
const TTL_SECS: u64 = 900; // 15 minutes

fn page_config(keys: AuthorizedPageKeys) -> AuthorizedPageConfig {
    AuthorizedPageConfig::new(keys, 2, 4)
        .unwrap()
        .with_max_page_size(10)
        .unwrap()
        .with_cursor_ttl(Duration::from_secs(TTL_SECS))
        .unwrap()
}

struct Fixture {
    bare: Database,
    db: Database,
    policy: ClockAwarePolicy,
    capture: ReadCapture,
    owner: FixtureOwner,
}

async fn setup_fixture(
    label: &str,
    mode: VisibilityMode,
) -> Result<Fixture, Box<dyn std::error::Error>> {
    let _ = label;
    #[cfg(feature = "sqlite")]
    let (mut bare, owner) = (
        Database::<SqliteBackend>::connect_sqlite("sqlite::memory:").await?,
        FixtureOwner,
    );
    #[cfg(feature = "postgres")]
    let (mut bare, owner) = {
        let owner = FixtureOwner::start(label)?;
        let pool = graphql_orm::sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect(&owner.url)
            .await
            .unwrap();
        (Database::new(pool), owner)
    };
    #[cfg(feature = "_mssql")]
    let (mut bare, owner) = {
        let owner = FixtureOwner::start().await?;
        let pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(
            &owner.connection_string,
        )
        .await
        .unwrap();
        (
            Database::builder(pool)
                .schema_policy(SchemaPolicy::ExternalWritable)
                .build(),
            owner,
        )
    };

    let exec = |sql: &str| {
        let db = bare.clone();
        let sql = sql.to_owned();
        async move { <DefaultBackend as WriteBackend>::execute_with_binds(db.pool(), &sql, &[]).await }
    };

    exec(
        "CREATE TABLE retention_archives (id VARCHAR(64) PRIMARY KEY, tenant_id VARCHAR(64) NOT NULL)",
    )
    .await?;
    exec(
        "CREATE TABLE retention_entries (\
            id VARCHAR(64) PRIMARY KEY, \
            archive_id VARCHAR(64) NOT NULL, \
            seq BIGINT NOT NULL, \
            tenant_id VARCHAR(64) NOT NULL, \
            workspace_id VARCHAR(64) NOT NULL, \
            expires_at BIGINT NOT NULL\
        )",
    )
    .await?;

    exec("INSERT INTO retention_archives VALUES ('arch-1', 'tenant-alpha')").await?;
    exec("INSERT INTO retention_archives VALUES ('arch-2', 'tenant-alpha')").await?;
    exec("INSERT INTO retention_archives VALUES ('arch-other', 'tenant-beta')").await?;

    // Entries ordered by (seq, id):
    // e1: already expired at T (BASE_TS - 10)
    // e2: expires at T + 20 (live at T, expired at T + 60)
    // e3: belongs to tenant-beta (hidden from tenant-alpha)
    // e4: expires at T + 30 (live at T, expired at T + 60)
    // e5: expires at T + 300 (live at T and T + 60)
    // e6: expires at T + 500 (live at T and T + 60)
    let rows = [
        ("e1", "arch-1", 1, "tenant-alpha", "ws-east", BASE_TS - 10),
        ("e2", "arch-1", 2, "tenant-alpha", "ws-east", BASE_TS + 20),
        (
            "e3",
            "arch-other",
            3,
            "tenant-beta",
            "ws-east",
            BASE_TS + 500,
        ),
        ("e4", "arch-2", 4, "tenant-alpha", "ws-east", BASE_TS + 30),
        ("e5", "arch-2", 5, "tenant-alpha", "ws-east", BASE_TS + 300),
        ("e6", "arch-2", 6, "tenant-alpha", "ws-east", BASE_TS + 500),
    ];
    for (id, archive_id, seq, tenant_id, ws, expires_at) in rows {
        exec(&format!(
            "INSERT INTO retention_entries VALUES ('{id}', '{archive_id}', {seq}, '{tenant_id}', '{ws}', {expires_at})"
        ))
        .await
        .unwrap();
    }

    let policy = ClockAwarePolicy::new(mode);
    let capture = ReadCapture::default();
    bare.set_entity_policy(policy.clone());
    bare.set_row_policy(policy.clone());
    let bare = bare.with_read_query_observer(capture.clone());
    let db = bare
        .clone()
        .with_authorized_page_config(page_config(AuthorizedPageKeys::new("k1", KEY_1)?));

    Ok(Fixture {
        bare,
        db,
        policy,
        capture,
        owner,
    })
}

fn error_ext(err: &graphql_orm::async_graphql::Error, name: &str) -> Option<String> {
    match err.extensions.as_ref()?.get(name)? {
        graphql_orm::async_graphql::Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

fn response_error_ext(resp: &Response, name: &str) -> Option<String> {
    match resp.errors.first()?.extensions.as_ref()?.get(name)? {
        graphql_orm::async_graphql::Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

#[tokio::test]
async fn sql_predicate_row_policy_uses_verified_cursor_clock_across_advancing_wall_clock()
-> Result<(), Box<dyn std::error::Error>> {
    let mut fixture = setup_fixture("cursor-clock-sql", VisibilityMode::CompleteSql).await?;
    let t0 = PolicyClock::from_unix_seconds(BASE_TS)?;
    let t_plus_60 = PolicyClock::from_unix_seconds(BASE_TS + 60)?;
    let scope = RequestScope::base();

    // Page 1 at T: e2, e4, e5, e6 are live (e1 already expired, e3 other tenant).
    // With limit 1, returns [e2] and seals T into gomp2 cursor.
    let p1 = EntityQuery::<RetentionEntry, DefaultBackend>::new()
        .fetch_authorized_page_with_clock(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding())
                .limit(Some(1))
                .with_pinned_clock(t0),
        )
        .await
        .unwrap();
    assert_eq!(p1.policy_clock, t0);
    assert_eq!(
        p1.nodes.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        vec!["e2"]
    );
    let cursor_1 = p1.page_info.continuation.clone().expect("page 1 cursor");
    assert!(cursor_1.starts_with("gomp2.k1."));

    let p1_vis = fixture.policy.take_visibility_calls();
    assert_eq!(p1_vis.len(), 1);
    assert_eq!(p1_vis[0].entity, RetentionEntry::entity_name());
    assert_eq!(p1_vis[0].policy_clock, Some(t0));
    let p1_cc = p1_vis[0].cursor_clock.expect("page 1 CursorPolicyClock");
    assert_eq!(p1_cc.effective_clock(), t0);
    assert_eq!(p1_cc.request_clock(), t0);
    assert_eq!(p1_cc.issued_at(), t0);
    assert!(!p1_cc.is_continuation());
    assert_eq!(p1_cc.elapsed_since_pinned(), Duration::ZERO);
    assert!(fixture.policy.take_row_calls().is_empty());

    // Wall clock advances to T + 60 (past e4's expires_at = T + 30, within 900s TTL).
    // Page 2 MUST evaluate RowPolicy::read_visibility against verified cursor clock T,
    // so e4 is NOT dropped!
    let p2 = EntityQuery::<RetentionEntry, DefaultBackend>::new()
        .fetch_authorized_page_with_clock(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding())
                .after(Some(cursor_1.clone()))
                .limit(Some(2))
                .with_pinned_clock(t_plus_60),
        )
        .await
        .unwrap();
    assert_eq!(p2.policy_clock, t0);
    assert_eq!(
        p2.nodes.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        vec!["e4", "e5"]
    );
    let p2_vis = fixture.policy.take_visibility_calls();
    assert_eq!(p2_vis.len(), 1);
    assert_eq!(p2_vis[0].policy_clock, Some(t0));
    let p2_cc = p2_vis[0].cursor_clock.expect("page 2 CursorPolicyClock");
    assert_eq!(p2_cc.effective_clock(), t0);
    assert_eq!(p2_cc.request_clock(), t_plus_60);
    assert_eq!(p2_cc.issued_at(), t0);
    assert!(p2_cc.is_continuation());
    assert_eq!(p2_cc.elapsed_since_pinned(), Duration::from_secs(60));

    // Fresh Page 1 at T + 60 MUST use T + 60 (never T) and MUST NOT disclose expired e2/e4!
    let fresh = EntityQuery::<RetentionEntry, DefaultBackend>::new()
        .fetch_authorized_page_with_clock(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding())
                .limit(Some(10))
                .with_pinned_clock(t_plus_60),
        )
        .await
        .unwrap();
    assert_eq!(fresh.policy_clock, t_plus_60);
    assert_eq!(
        fresh
            .nodes
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        vec!["e5", "e6"]
    );
    let fresh_vis = fixture.policy.take_visibility_calls();
    assert_eq!(fresh_vis[0].policy_clock, Some(t_plus_60));
    assert!(!fresh_vis[0].cursor_clock.unwrap().is_continuation());

    // Exact clock mode refuses shifted T + 60 BEFORE RowPolicy is invoked.
    let exact_err = EntityQuery::<RetentionEntry, DefaultBackend>::new()
        .fetch_authorized_page_with_clock(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding())
                .after(Some(cursor_1.clone()))
                .limit(Some(2))
                .with_exact_clock(t_plus_60),
        )
        .await
        .unwrap_err();
    assert_eq!(
        error_ext(&exact_err, "code").as_deref(),
        Some("CURSOR_INVALID")
    );
    assert_eq!(
        error_ext(&exact_err, "reason").as_deref(),
        Some(AUTHORIZED_PAGE_CURSOR_CLOCK_INCOMPATIBLE_REASON)
    );
    assert!(fixture.policy.take_visibility_calls().is_empty());

    // GraphQL surface: page 2 at request clock T + 60 delivers pinned T to RowPolicy
    // (both via PolicyAuthority AND policy_clock_from_context(ctx)), while sibling
    // liveRetentionEntry in the SAME request sees T + 60 and hides expired e4!
    let schema = schema_builder(fixture.db.clone()).finish();
    let gql_p1 = schema
        .execute(
            Request::new(
                "{ pinnedRetentionEntries(limit: 1) { nodes { id } pageInfo { continuation } } }",
            )
            .data(scope.clone())
            .data(t0),
        )
        .await;
    assert!(gql_p1.errors.is_empty(), "{:?}", gql_p1.errors);
    let gql_p1_json = gql_p1.data.into_json()?;
    let gql_cursor = gql_p1_json["pinnedRetentionEntries"]["pageInfo"]["continuation"]
        .as_str()
        .unwrap()
        .to_owned();
    fixture.policy.take_visibility_calls();

    let gql_p2 = schema
        .execute(
            Request::new(format!(
                r#"{{
                    pinnedRetentionEntries(after: "{gql_cursor}", limit: 2) {{
                        nodes {{ id }}
                    }}
                    liveRetentionEntry(id: "e4") {{ id }}
                }}"#
            ))
            .data(scope)
            .data(t_plus_60),
        )
        .await;
    assert!(gql_p2.errors.is_empty(), "{:?}", gql_p2.errors);
    let gql_p2_json = gql_p2.data.into_json()?;
    let page2_ids: Vec<&str> = gql_p2_json["pinnedRetentionEntries"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(page2_ids, vec!["e4", "e5"]);
    assert!(
        gql_p2_json["liveRetentionEntry"].is_null(),
        "sibling live field must evaluate at request clock T+60 and hide expired e4"
    );
    let gql_vis = fixture.policy.take_visibility_calls();
    let pinned_call = gql_vis
        .iter()
        .find(|c| c.cursor_clock.is_some())
        .expect("pinned call observed");
    assert_eq!(pinned_call.policy_clock, Some(t0));
    assert_eq!(pinned_call.ctx_clock, Some(t0));
    assert_eq!(pinned_call.cursor_clock.unwrap().effective_clock(), t0);
    assert_eq!(pinned_call.cursor_clock.unwrap().request_clock(), t_plus_60);

    fixture.owner.cleanup()?;
    Ok(())
}

#[tokio::test]
async fn residual_and_prefilter_row_policies_observe_exact_verified_cursor_clock()
-> Result<(), Box<dyn std::error::Error>> {
    for mode in [
        VisibilityMode::CallbackOnly,
        VisibilityMode::PrefilterAndResidual,
    ] {
        let mut fixture = setup_fixture("cursor-clock-residual", mode).await?;
        let t0 = PolicyClock::from_unix_seconds(BASE_TS)?;
        let t_plus_60 = PolicyClock::from_unix_seconds(BASE_TS + 60)?;
        let scope = RequestScope::base();

        // Walk all pages starting at T, then advancing wall clock to T + 60 on every continuation.
        let mut all_ids = Vec::new();
        let mut after: Option<String> = None;
        let mut page_idx = 0usize;
        loop {
            let req_clock = if page_idx == 0 { t0 } else { t_plus_60 };
            fixture.capture.take();
            fixture.policy.take_visibility_calls();
            fixture.policy.take_row_calls();

            let page = EntityQuery::<RetentionEntry, DefaultBackend>::new()
                .fetch_authorized_page_with_clock(
                    &fixture.db,
                    None,
                    None,
                    AuthorizedPageRequest::new(scope.binding())
                        .after(after.clone())
                        .limit(Some(1))
                        .with_pinned_clock(req_clock),
                )
                .await
                .unwrap();
            assert_eq!(page.policy_clock, t0);

            // Bounded scan work: max_scanned_rows = 4, batch_size = 2.
            let reads = fixture.capture.take();
            let total_rows: usize = reads.iter().map(|(_, n)| *n).sum();
            assert!(total_rows <= 4, "scan exceeded budget: {total_rows}");

            // Both read_visibility AND every can_read_row call must see the exact same verified clock T.
            let vis_calls = fixture.policy.take_visibility_calls();
            assert_eq!(vis_calls.len(), 1);
            assert_eq!(vis_calls[0].policy_clock, Some(t0));
            assert_eq!(
                vis_calls[0].cursor_clock.unwrap().is_continuation(),
                page_idx > 0
            );

            let row_calls = fixture.policy.take_row_calls();
            for call in &row_calls {
                assert_eq!(call.policy_clock, Some(t0));
                let cc = call.cursor_clock.expect("residual row CursorPolicyClock");
                assert_eq!(cc.effective_clock(), t0);
                assert_eq!(cc.request_clock(), req_clock);
                assert_eq!(cc.is_continuation(), page_idx > 0);
            }

            all_ids.extend(page.nodes.into_iter().map(|r| r.id));
            after = page.page_info.continuation;
            page_idx += 1;
            if page.page_info.status == ScanStatus::Exhausted {
                break;
            }
            assert!(after.is_some());
            assert!(page_idx < 10);
        }

        assert_eq!(
            all_ids,
            vec!["e2", "e4", "e5", "e6"],
            "mode {mode:?} must keep e4 across advancing wall clock"
        );
        fixture.owner.cleanup()?;
    }
    Ok(())
}

#[tokio::test]
async fn tampered_forged_replayed_skewed_and_expired_cursors_fail_before_row_policy()
-> Result<(), Box<dyn std::error::Error>> {
    let mut fixture = setup_fixture("cursor-clock-refusals", VisibilityMode::CompleteSql).await?;
    let t0 = PolicyClock::from_unix_seconds(BASE_TS)?;
    let t_within = PolicyClock::from_unix_seconds(BASE_TS + 60)?;
    let t_before = PolicyClock::from_unix_seconds(BASE_TS - 1)?;
    let t_almost_expired = PolicyClock::from_unix_millis((BASE_TS + TTL_SECS as i64) * 1_000 - 1)?;
    let t_expired = PolicyClock::from_unix_seconds(BASE_TS + TTL_SECS as i64)?;
    let scope = RequestScope::base();

    let p1 = EntityQuery::<RetentionEntry, DefaultBackend>::new()
        .fetch_authorized_page_with_clock(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding())
                .limit(Some(1))
                .with_pinned_clock(t0),
        )
        .await
        .unwrap();
    let cursor = p1.page_info.continuation.expect("page 1 cursor");

    // Also mint a cursor on a different entity (RetentionArchive) to test cross-entity replay.
    let other_entity_cursor = EntityQuery::<RetentionArchive, DefaultBackend>::new()
        .fetch_authorized_page_with_clock(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding())
                .limit(Some(1))
                .with_pinned_clock(t0),
        )
        .await
        .unwrap()
        .page_info
        .continuation
        .expect("archive cursor");

    // Also mint a gomp1 cursor to test version confusion.
    let gomp1_cursor = EntityQuery::<RetentionArchive, DefaultBackend>::new()
        .fetch_authorized_page(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding()).limit(Some(1)),
        )
        .await
        .unwrap()
        .page_info
        .continuation
        .expect("gomp1 cursor");

    let mut tampered = cursor.clone().into_bytes();
    let last = tampered.len() - 1;
    tampered[last] = if tampered[last] == b'A' { b'B' } else { b'A' };
    let tampered = String::from_utf8(tampered)?;

    let mut wrong_tenant = scope.clone();
    wrong_tenant.tenant_id = "tenant-beta".into();
    let mut wrong_workspace = scope.clone();
    wrong_workspace.workspace_id = "ws-west".into();
    let mut wrong_audience = scope.clone();
    wrong_audience.audience = "other.endpoint".into();
    let mut wrong_subject = scope.clone();
    wrong_subject.subject_id = "subject-2".into();

    let generic_refusals: Vec<(&str, AuthorizedPageBinding, String)> = vec![
        ("tampered ciphertext", scope.binding(), tampered),
        (
            "truncated cursor",
            scope.binding(),
            cursor[..cursor.len() - 4].to_string(),
        ),
        ("forged header", scope.binding(), "gomp2.k1.AAAA".into()),
        ("gomp1 version mismatch", scope.binding(), gomp1_cursor),
        ("cross-entity replay", scope.binding(), other_entity_cursor),
        (
            "wrong tenant binding",
            wrong_tenant.binding(),
            cursor.clone(),
        ),
        (
            "wrong workspace binding",
            wrong_workspace.binding(),
            cursor.clone(),
        ),
        (
            "wrong audience binding",
            wrong_audience.binding(),
            cursor.clone(),
        ),
        (
            "wrong subject binding",
            wrong_subject.binding(),
            cursor.clone(),
        ),
    ];

    for (label, binding, bad_cursor) in generic_refusals {
        fixture.policy.take_visibility_calls();
        fixture.policy.take_row_calls();
        fixture.capture.take();

        let err = EntityQuery::<RetentionEntry, DefaultBackend>::new()
            .fetch_authorized_page_with_clock(
                &fixture.db,
                None,
                None,
                AuthorizedPageRequest::new(binding)
                    .after(Some(bad_cursor.clone()))
                    .limit(Some(2))
                    .with_pinned_clock(t_within),
            )
            .await
            .unwrap_err();
        assert_eq!(
            error_ext(&err, "code").as_deref(),
            Some("CURSOR_INVALID"),
            "{label}"
        );
        assert_eq!(error_ext(&err, "reason"), None, "{label}");
        assert!(!err.message.contains(&bad_cursor), "{label}");
        assert!(!err.message.contains(&BASE_TS.to_string()), "{label}");
        assert!(
            fixture.policy.take_visibility_calls().is_empty(),
            "{label}: RowPolicy::read_visibility must NEVER run on invalid cursor"
        );
        assert!(
            fixture.policy.take_row_calls().is_empty(),
            "{label}: RowPolicy::can_read_row must NEVER run on invalid cursor"
        );
        assert!(
            fixture.capture.take().is_empty(),
            "{label}: zero SQL queries may run on invalid cursor"
        );
    }

    // Cross-filter replay fails closed before RowPolicy.
    fixture.policy.take_visibility_calls();
    fixture.capture.take();
    let extra_filter = RetentionEntryWhereInput {
        workspace_id: Some(StringFilter {
            eq: Some("ws-east".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let filter_err = EntityQuery::<RetentionEntry, DefaultBackend>::new()
        .filter_with_entity_matching(&extra_filter)
        .fetch_authorized_page_with_clock(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding())
                .after(Some(cursor.clone()))
                .limit(Some(2))
                .with_pinned_clock(t_within),
        )
        .await
        .unwrap_err();
    assert_eq!(
        error_ext(&filter_err, "code").as_deref(),
        Some("CURSOR_INVALID")
    );
    assert_eq!(error_ext(&filter_err, "reason"), None);
    assert!(fixture.policy.take_visibility_calls().is_empty());
    assert!(fixture.capture.take().is_empty());

    // Skewed/backward clock fails closed BEFORE RowPolicy.
    let skew_err = EntityQuery::<RetentionEntry, DefaultBackend>::new()
        .fetch_authorized_page_with_clock(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding())
                .after(Some(cursor.clone()))
                .limit(Some(2))
                .with_pinned_clock(t_before),
        )
        .await
        .unwrap_err();
    assert_eq!(
        error_ext(&skew_err, "code").as_deref(),
        Some("CURSOR_INVALID")
    );
    assert_eq!(
        error_ext(&skew_err, "reason").as_deref(),
        Some(AUTHORIZED_PAGE_CURSOR_CLOCK_INCOMPATIBLE_REASON)
    );
    assert!(fixture.policy.take_visibility_calls().is_empty());

    // Exact expiry boundary: T + TTL - 1ms succeeds; T + TTL fails closed BEFORE RowPolicy.
    let boundary_ok = EntityQuery::<RetentionEntry, DefaultBackend>::new()
        .fetch_authorized_page_with_clock(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding())
                .after(Some(cursor.clone()))
                .limit(Some(1))
                .with_pinned_clock(t_almost_expired),
        )
        .await
        .unwrap();
    assert_eq!(boundary_ok.policy_clock, t0);
    let chained_cursor = boundary_ok
        .page_info
        .continuation
        .expect("chained page 2 cursor");

    fixture.policy.take_visibility_calls();
    fixture.capture.take();
    // Both the original page-1 cursor AND the chained page-2 cursor (issued at T + TTL - 1ms
    // but pinned to T) MUST expire at T + TTL so chaining cannot extend pinned cutoff T forever!
    for (label, tok) in [
        ("original cursor", cursor),
        ("chained cursor", chained_cursor),
    ] {
        let exp_err = EntityQuery::<RetentionEntry, DefaultBackend>::new()
            .fetch_authorized_page_with_clock(
                &fixture.db,
                None,
                None,
                AuthorizedPageRequest::new(scope.binding())
                    .after(Some(tok))
                    .limit(Some(1))
                    .with_pinned_clock(t_expired),
            )
            .await
            .unwrap_err();
        assert_eq!(
            error_ext(&exp_err, "code").as_deref(),
            Some("CURSOR_INVALID"),
            "{label}"
        );
        assert_eq!(
            error_ext(&exp_err, "reason").as_deref(),
            Some(AUTHORIZED_PAGE_CURSOR_EXPIRED_REASON),
            "{label}"
        );
        assert!(fixture.policy.take_visibility_calls().is_empty(), "{label}");
        assert!(fixture.capture.take().is_empty(), "{label}");
    }

    // Missing AuthorizedPageConfig (no binding secret) fails closed before RowPolicy.
    let unconfigured_err = EntityQuery::<RetentionEntry, DefaultBackend>::new()
        .fetch_authorized_page_with_clock(
            &fixture.bare,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding())
                .limit(Some(2))
                .with_pinned_clock(t0),
        )
        .await
        .unwrap_err();
    assert_eq!(
        error_ext(&unconfigured_err, "code").as_deref(),
        Some("AUTHORIZATION_MISCONFIGURED")
    );
    assert!(fixture.policy.take_visibility_calls().is_empty());

    // Policy requiring an authenticated cursor-bound clock fails closed on gomp1 (no clock).
    fixture
        .policy
        .require_cursor_clock_for_entries
        .store(true, Ordering::SeqCst);
    let gomp1_err = EntityQuery::<RetentionEntry, DefaultBackend>::new()
        .fetch_authorized_page(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding()).limit(Some(2)),
        )
        .await
        .unwrap_err();
    assert_eq!(
        error_ext(&gomp1_err, "code").as_deref(),
        Some("AUTHORIZATION_MISCONFIGURED")
    );

    fixture.owner.cleanup()?;
    Ok(())
}

#[tokio::test]
async fn revocation_and_key_rotation_between_pages() -> Result<(), Box<dyn std::error::Error>> {
    let mut fixture = setup_fixture(
        "cursor-clock-revocation-rotation",
        VisibilityMode::CallbackOnly,
    )
    .await?;
    let t0 = PolicyClock::from_unix_seconds(BASE_TS)?;
    let t_plus_60 = PolicyClock::from_unix_seconds(BASE_TS + 60)?;
    let scope = RequestScope::base();

    let p1 = EntityQuery::<RetentionEntry, DefaultBackend>::new()
        .fetch_authorized_page_with_clock(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding())
                .limit(Some(1))
                .with_pinned_clock(t0),
        )
        .await
        .unwrap();
    assert_eq!(
        p1.nodes.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        vec!["e2"]
    );
    let cursor_k1 = p1.page_info.continuation.expect("k1 cursor");

    // 1. Entity revocation returns FORBIDDEN before opening cursor (even for a tampered cursor).
    fixture.policy.entity_denied.store(true, Ordering::SeqCst);
    fixture.policy.take_visibility_calls();
    let entity_err = EntityQuery::<RetentionEntry, DefaultBackend>::new()
        .fetch_authorized_page_with_clock(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding())
                .after(Some("gomp2.k1.tampered".into()))
                .limit(Some(2))
                .with_pinned_clock(t_plus_60),
        )
        .await
        .unwrap_err();
    assert_eq!(error_ext(&entity_err, "code").as_deref(), Some("FORBIDDEN"));
    assert!(fixture.policy.take_visibility_calls().is_empty());
    fixture.policy.entity_denied.store(false, Ordering::SeqCst);

    // 2. Row-level revocation between page 1 and page 2 takes effect immediately on page 2
    //    even though cutoff clock T stays pinned.
    fixture
        .policy
        .revoked_ids
        .lock()
        .unwrap()
        .insert("e4".into());
    let p2_revoked = EntityQuery::<RetentionEntry, DefaultBackend>::new()
        .fetch_authorized_page_with_clock(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding())
                .after(Some(cursor_k1.clone()))
                .limit(Some(2))
                .with_pinned_clock(t_plus_60),
        )
        .await
        .unwrap();
    assert_eq!(p2_revoked.policy_clock, t0);
    assert_eq!(
        p2_revoked
            .nodes
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        vec!["e5", "e6"]
    );
    fixture.policy.revoked_ids.lock().unwrap().clear();

    // 3. Key rotation: k2 active + accepting k1 opens k1 cursor, delivers T to RowPolicy,
    //    and re-seals under k2; once k1 is removed, k1 cursor fails closed BEFORE RowPolicy.
    let rotating_db = fixture
        .bare
        .clone()
        .with_authorized_page_config(page_config(
            AuthorizedPageKeys::new("k2", KEY_2)?.accepting("k1", KEY_1)?,
        ));
    let rotated_db = fixture
        .bare
        .clone()
        .with_authorized_page_config(page_config(AuthorizedPageKeys::new("k2", KEY_2)?));

    let resumed = EntityQuery::<RetentionEntry, DefaultBackend>::new()
        .fetch_authorized_page_with_clock(
            &rotating_db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding())
                .after(Some(cursor_k1.clone()))
                .limit(Some(1))
                .with_pinned_clock(t_plus_60),
        )
        .await
        .unwrap();
    assert_eq!(resumed.policy_clock, t0);
    assert_eq!(
        resumed
            .nodes
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        vec!["e4"]
    );
    let cursor_k2 = resumed.page_info.continuation.expect("re-sealed k2 cursor");
    assert!(cursor_k2.starts_with("gomp2.k2."));

    // k2-only replica accepts k2 cursor and still delivers pinned clock T!
    let resumed_k2 = EntityQuery::<RetentionEntry, DefaultBackend>::new()
        .fetch_authorized_page_with_clock(
            &rotated_db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding())
                .after(Some(cursor_k2))
                .limit(Some(2))
                .with_pinned_clock(t_plus_60),
        )
        .await
        .unwrap();
    assert_eq!(resumed_k2.policy_clock, t0);
    assert_eq!(
        resumed_k2
            .nodes
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        vec!["e5", "e6"]
    );

    // k2-only replica refuses retired k1 cursor BEFORE RowPolicy runs.
    fixture.policy.take_visibility_calls();
    fixture.capture.take();
    let retired_err = EntityQuery::<RetentionEntry, DefaultBackend>::new()
        .fetch_authorized_page_with_clock(
            &rotated_db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding())
                .after(Some(cursor_k1))
                .limit(Some(1))
                .with_pinned_clock(t_plus_60),
        )
        .await
        .unwrap_err();
    assert_eq!(
        error_ext(&retired_err, "code").as_deref(),
        Some("CURSOR_INVALID")
    );
    assert_eq!(
        error_ext(&retired_err, "reason").as_deref(),
        Some(AUTHORIZED_PAGE_CURSOR_KEY_UNAVAILABLE_REASON)
    );
    assert!(fixture.policy.take_visibility_calls().is_empty());
    assert!(fixture.capture.take().is_empty());

    fixture.owner.cleanup()?;
    Ok(())
}

#[tokio::test]
async fn pinned_clock_node_delivers_verified_clock_to_child_relation_row_policy()
-> Result<(), Box<dyn std::error::Error>> {
    let mut fixture = setup_fixture("cursor-clock-relation", VisibilityMode::CompleteSql).await?;
    let t0 = PolicyClock::from_unix_seconds(BASE_TS)?;
    let t_plus_60 = PolicyClock::from_unix_seconds(BASE_TS + 60)?;
    let scope = RequestScope::base();
    let schema = schema_builder(fixture.db.clone()).finish();

    // Page 1 at T: returns arch-1 with its live child e2 (expires T + 20).
    let r1 = schema
        .execute(
            Request::new(
                "{ pinnedRetentionArchives(limit: 1) { nodes { id entries { edges { node { id } } } } pageInfo { continuation } } }",
            )
            .data(scope.clone())
            .data(t0),
        )
        .await;
    assert!(r1.errors.is_empty(), "{:?}", r1.errors);
    let j1 = r1.data.into_json()?;
    assert_eq!(j1["pinnedRetentionArchives"]["nodes"][0]["id"], "arch-1");
    let cursor = j1["pinnedRetentionArchives"]["pageInfo"]["continuation"]
        .as_str()
        .unwrap()
        .to_owned();

    // Page 2 at T + 60: returns arch-2. Its child entries relation resolves under
    // PinnedClockNode(T), so child RowPolicy sees pinned T and includes e4 (expires T + 30)!
    let r2 = schema
        .execute(
            Request::new(format!(
                r#"{{ pinnedRetentionArchives(after: "{cursor}", limit: 1) {{ nodes {{ id entries {{ edges {{ node {{ id }} }} }} }} }} }}"#
            ))
            .data(scope)
            .data(t_plus_60),
        )
        .await;
    assert!(r2.errors.is_empty(), "{:?}", r2.errors);
    let j2 = r2.data.into_json()?;
    assert_eq!(j2["pinnedRetentionArchives"]["nodes"][0]["id"], "arch-2");
    let child_ids: Vec<&str> = j2["pinnedRetentionArchives"]["nodes"][0]["entries"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|edge| edge["node"]["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        child_ids,
        vec!["e4", "e5", "e6"],
        "child relation under PinnedClockNode must evaluate child RowPolicy at pinned clock T"
    );

    fixture.owner.cleanup()?;
    Ok(())
}

#[tokio::test]
async fn legacy_row_policy_remains_backwards_compatible_and_sdl_is_clean()
-> Result<(), Box<dyn std::error::Error>> {
    let mut fixture = setup_fixture("cursor-clock-legacy", VisibilityMode::CallbackOnly).await?;
    let legacy = LegacyRowPolicy::default();
    let mut legacy_db = fixture.db.clone();
    legacy_db.set_entity_policy(legacy.clone());
    legacy_db.set_row_policy(legacy.clone());

    let t0 = PolicyClock::from_unix_seconds(BASE_TS)?;
    let t_plus_60 = PolicyClock::from_unix_seconds(BASE_TS + 60)?;
    let scope = RequestScope::base();

    // Legacy RowPolicy works identically on gomp1 (no clock) and gomp2 (with clock),
    // and on GraphQL even plain `can_read_row` sees pinned clock via policy_clock_from_context(ctx)!
    let gomp1 = EntityQuery::<RetentionEntry, DefaultBackend>::new()
        .fetch_authorized_page(
            &legacy_db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding()).limit(Some(2)),
        )
        .await
        .unwrap();
    assert_eq!(gomp1.nodes.len(), 2);

    let schema = schema_builder(legacy_db.clone()).finish();
    let sdl = schema.sdl();
    assert!(
        !sdl.contains("PolicyClock") && !sdl.contains("CursorPolicyClock"),
        "internal PolicyClock types must never leak into generated GraphQL SDL"
    );

    let r1 = schema
        .execute(
            Request::new(
                "{ pinnedRetentionEntries(limit: 1) { nodes { id } pageInfo { continuation } } }",
            )
            .data(scope.clone())
            .data(t0),
        )
        .await;
    assert!(r1.errors.is_empty(), "{:?}", r1.errors);
    let cursor = r1.data.into_json()?["pinnedRetentionEntries"]["pageInfo"]["continuation"]
        .as_str()
        .unwrap()
        .to_owned();

    legacy.observed_ctx_clocks.lock().unwrap().clear();
    let r2 = schema
        .execute(
            Request::new(format!(
                r#"{{ pinnedRetentionEntries(after: "{cursor}", limit: 2) {{ nodes {{ id }} }} }}"#
            ))
            .data(scope)
            .data(t_plus_60),
        )
        .await;
    assert!(r2.errors.is_empty(), "{:?}", r2.errors);
    let r2_ids: Vec<String> = r2.data.into_json()?["pinnedRetentionEntries"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(r2_ids, vec!["e4", "e5"]);
    let observed = legacy.observed_ctx_clocks.lock().unwrap().clone();
    assert!(!observed.is_empty());
    assert!(
        observed.iter().all(|c| *c == Some(t0)),
        "even legacy plain RowPolicy reading policy_clock_from_context(ctx) must observe pinned T"
    );

    // Ensure GraphQL error responses never leak timestamps or binding material.
    let bad = schema
        .execute(
            Request::new(
                r#"{ pinnedRetentionEntries(after: "gomp2.k1.invalid", limit: 1) { nodes { id } } }"#,
            )
            .data(RequestScope::base())
            .data(t_plus_60),
        )
        .await;
    assert_eq!(
        response_error_ext(&bad, "code").as_deref(),
        Some("CURSOR_INVALID")
    );
    let serialized = serde_json::to_string(&bad.errors)?;
    assert!(!serialized.contains(&BASE_TS.to_string()));
    assert!(!serialized.contains("tenant-alpha"));

    fixture.owner.cleanup()?;
    Ok(())
}

#[tokio::test]
async fn keyset_scan_repository_page_and_row_policy_revocation_contracts()
-> Result<(), Box<dyn std::error::Error>> {
    let mut fixture = setup_fixture("cursor-clock-paths", VisibilityMode::CompleteSql).await?;
    let t0 = PolicyClock::from_unix_seconds(BASE_TS)?;
    let t_plus_60 = PolicyClock::from_unix_seconds(BASE_TS + 60)?;
    let scope = RequestScope::base();

    // 1. `fetch_authorized_page` with `.with_pinned_clock(...)` (not only `fetch_authorized_page_with_clock`)
    //    delivers verified `CursorPolicyClock` across pages.
    let p1 = EntityQuery::<RetentionEntry, DefaultBackend>::new()
        .fetch_authorized_page(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding())
                .limit(Some(1))
                .with_pinned_clock(t0),
        )
        .await
        .unwrap();
    let cursor = p1.page_info.continuation.expect("page 1 cursor");
    fixture.policy.take_visibility_calls();

    let p2 = EntityQuery::<RetentionEntry, DefaultBackend>::new()
        .fetch_authorized_page(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding())
                .after(Some(cursor.clone()))
                .limit(Some(2))
                .with_pinned_clock(t_plus_60),
        )
        .await
        .unwrap();
    assert_eq!(
        p2.nodes.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        vec!["e4", "e5"]
    );
    let p2_vis = fixture.policy.take_visibility_calls();
    assert_eq!(p2_vis.len(), 1);
    assert_eq!(p2_vis[0].policy_clock, Some(t0));
    assert!(p2_vis[0].cursor_clock.unwrap().is_continuation());

    // 2. Revoking access inside `RowPolicy::read_visibility_with_authority` between pages
    //    refuses page 2 with FORBIDDEN even with a valid gomp2 cursor.
    fixture
        .policy
        .row_policy_denied
        .store(true, Ordering::SeqCst);
    let revoked_err = EntityQuery::<RetentionEntry, DefaultBackend>::new()
        .fetch_authorized_page_with_clock(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding())
                .after(Some(cursor))
                .limit(Some(2))
                .with_pinned_clock(t_plus_60),
        )
        .await
        .unwrap_err();
    assert_eq!(
        error_ext(&revoked_err, "code").as_deref(),
        Some("FORBIDDEN")
    );
    fixture
        .policy
        .row_policy_denied
        .store(false, Ordering::SeqCst);

    // 3. `fetch_authorized_keyset`, `fetch_authorized_scan`, and `RepositoryQuery::with_policy_clock`
    //    deliver `authority.policy_clock() == Some(clock)` and `cursor_policy_clock() == None`.
    fixture.policy.take_visibility_calls();
    let ks = EntityQuery::<RetentionEntry, DefaultBackend>::new()
        .with_policy_clock(t_plus_60)
        .fetch_authorized_keyset(
            &fixture.db,
            None,
            None,
            KeysetPageInput {
                after: None,
                limit: Some(10),
                include_total_count: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        ks.edges
            .iter()
            .map(|e| e.node.id.as_str())
            .collect::<Vec<_>>(),
        vec!["e5", "e6"]
    );
    let ks_vis = fixture.policy.take_visibility_calls();
    assert_eq!(ks_vis.len(), 1);
    assert_eq!(ks_vis[0].policy_clock, Some(t_plus_60));
    assert_eq!(ks_vis[0].cursor_clock, None);

    let scan_db = fixture
        .db
        .clone()
        .with_authorized_scan_config(AuthorizedScanConfig::new(KEY_1, 2, 10));
    fixture.policy.take_visibility_calls();
    let scanned = EntityQuery::<RetentionEntry, DefaultBackend>::new()
        .with_policy_clock(t_plus_60)
        .fetch_authorized_scan(
            &scan_db,
            None,
            None,
            AuthorizedScanInput {
                after: None,
                limit: Some(10),
                include_total_count: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        scanned
            .nodes
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        vec!["e5", "e6"]
    );
    let scan_vis = fixture.policy.take_visibility_calls();
    assert_eq!(scan_vis.len(), 1);
    assert_eq!(scan_vis[0].policy_clock, Some(t_plus_60));
    assert_eq!(scan_vis[0].cursor_clock, None);

    fixture.policy.take_visibility_calls();
    let repo_rows = RepositoryQuery::<
        RetentionEntry,
        RetentionEntryWhereInput,
        RetentionEntryOrderByInput,
        DefaultBackend,
    >::new(&fixture.db)
    .with_policy_clock(t_plus_60)
    .default_order()
    .fetch_all()
    .await?;
    assert_eq!(
        repo_rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        vec!["e5", "e6"]
    );
    let repo_vis = fixture.policy.take_visibility_calls();
    assert_eq!(repo_vis.len(), 1);
    assert_eq!(repo_vis[0].policy_clock, Some(t_plus_60));
    assert_eq!(repo_vis[0].cursor_clock, None);

    fixture.owner.cleanup()?;
    Ok(())
}

#[tokio::test]
async fn gomp1_accepts_non_clock_query_with_policy_clock_and_suppresses_authority_clock()
-> Result<(), Box<dyn std::error::Error>> {
    let mut fixture =
        setup_fixture("cursor-clock-gomp1-compat", VisibilityMode::CompleteSql).await?;
    let t0 = PolicyClock::from_unix_seconds(BASE_TS)?;
    let scope = RequestScope::base();

    // 1. Existing hosts that attach `.with_policy_clock(t0)` to a query on a non-clock-dependent
    //    entity continue working on `gomp1`, while `PolicyAuthority` suppresses the clock.
    fixture.policy.take_visibility_calls();
    let page1 = EntityQuery::<RetentionArchive, DefaultBackend>::new()
        .with_policy_clock(t0)
        .fetch_authorized_page(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding()).limit(Some(1)),
        )
        .await
        .expect("gomp1 non-clock query with .with_policy_clock(t0) must succeed");
    assert_eq!(
        page1
            .nodes
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        vec!["arch-1"]
    );
    let cursor = page1
        .page_info
        .continuation
        .clone()
        .expect("gomp1 continuation cursor");
    assert!(cursor.starts_with("gomp1.k1."));
    let vis1 = fixture.policy.take_visibility_calls();
    assert_eq!(vis1.len(), 1);
    assert_eq!(vis1[0].entity, RetentionArchive::entity_name());
    assert_eq!(vis1[0].policy_clock, None);
    assert_eq!(vis1[0].cursor_clock, None);

    let page2 = EntityQuery::<RetentionArchive, DefaultBackend>::new()
        .with_policy_clock(t0)
        .fetch_authorized_page(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding())
                .after(Some(cursor))
                .limit(Some(2)),
        )
        .await
        .expect("gomp1 continuation with .with_policy_clock(t0) must succeed");
    assert_eq!(
        page2
            .nodes
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        vec!["arch-2"]
    );
    let vis2 = fixture.policy.take_visibility_calls();
    assert_eq!(vis2.len(), 1);
    assert_eq!(vis2[0].policy_clock, None);
    assert_eq!(vis2[0].cursor_clock, None);

    // 2. A filter carrying a `PolicyClock` on a non-clock-dependent entity
    //    likewise succeeds on `gomp1` with `PolicyAuthority` clocks suppressed.
    let filter = ClockedFilter {
        inner: RetentionArchiveWhereInput::default(),
        clock: t0,
    };
    let filtered = EntityQuery::<RetentionArchive, DefaultBackend>::new()
        .filter_with_entity_matching(&filter)
        .fetch_authorized_page(
            &fixture.db,
            None,
            None,
            AuthorizedPageRequest::new(scope.binding()).limit(Some(10)),
        )
        .await
        .expect("gomp1 non-clock filter with .with_policy_clock(t0) must succeed");
    assert_eq!(
        filtered
            .nodes
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        vec!["arch-1", "arch-2"]
    );
    let vis_filter = fixture.policy.take_visibility_calls();
    assert_eq!(vis_filter.len(), 1);
    assert_eq!(vis_filter[0].policy_clock, None);
    assert_eq!(vis_filter[0].cursor_clock, None);

    // 3. GraphQL resolver calling `fetch_authorized_page` (`gomp1`) with `Request::data(t0)`
    //    suppresses `authority.policy_clock()` and `authority.cursor_policy_clock()` (while
    //    `policy_clock_from_context(ctx)` still exposes the request clock), and a RowPolicy
    //    requiring `cursor_policy_clock()` still fails closed even with `Request::data(t0)`.
    let schema = schema_builder(fixture.db.clone()).finish();
    fixture.policy.take_visibility_calls();
    let gql_ok = schema
        .execute(
            Request::new("{ gomp1RetentionArchives(limit: 10) { id } }")
                .data(scope.clone())
                .data(t0),
        )
        .await;
    assert!(gql_ok.errors.is_empty(), "{:?}", gql_ok.errors);
    let gql_vis = fixture.policy.take_visibility_calls();
    assert_eq!(gql_vis.len(), 1);
    assert_eq!(gql_vis[0].entity, RetentionArchive::entity_name());
    assert_eq!(gql_vis[0].policy_clock, None);
    assert_eq!(gql_vis[0].cursor_clock, None);
    assert_eq!(gql_vis[0].ctx_clock, Some(t0));

    fixture
        .policy
        .require_cursor_clock_for_entries
        .store(true, Ordering::SeqCst);
    fixture.policy.take_visibility_calls();
    let gql_refused = schema
        .execute(
            Request::new("{ gomp1RetentionEntries(limit: 10) { id } }")
                .data(scope)
                .data(t0),
        )
        .await;
    assert_eq!(
        response_error_ext(&gql_refused, "code").as_deref(),
        Some("AUTHORIZATION_MISCONFIGURED")
    );
    let refused_vis = fixture.policy.take_visibility_calls();
    assert_eq!(refused_vis.len(), 1);
    assert_eq!(refused_vis[0].entity, RetentionEntry::entity_name());
    assert_eq!(refused_vis[0].policy_clock, None);
    assert_eq!(refused_vis[0].cursor_clock, None);
    assert_eq!(refused_vis[0].ctx_clock, Some(t0));

    fixture.owner.cleanup()?;
    Ok(())
}

#[tokio::test]
async fn aggregate_visibility_scopes_filter_policy_clock_to_match_authority()
-> Result<(), Box<dyn std::error::Error>> {
    let mut fixture =
        setup_fixture("cursor-clock-aggregate-scope", VisibilityMode::CompleteSql).await?;
    let t0 = PolicyClock::from_unix_seconds(BASE_TS)?;
    let t_plus_60 = PolicyClock::from_unix_seconds(BASE_TS + 60)?;
    let scope = RequestScope::base();
    let schema = schema_builder(fixture.db.clone()).finish();

    // Request carries T + 60, while the aggregate filter carries T.
    // Inside the aggregate RowPolicy callback, `authority.policy_clock()` AND
    // `policy_clock_from_context(ctx)` MUST agree on T (and count all 4 entries live at T).
    fixture.policy.take_visibility_calls();
    let res = schema
        .execute(
            Request::new(format!(
                "{{ aggregateRetentionEntriesAtClock(filterClockSecs: {BASE_TS}) }}"
            ))
            .data(scope)
            .data(t_plus_60),
        )
        .await;
    assert!(res.errors.is_empty(), "{:?}", res.errors);
    let json = res.data.into_json()?;
    assert_eq!(json["aggregateRetentionEntriesAtClock"], 4);

    let vis = fixture.policy.take_visibility_calls();
    assert_eq!(vis.len(), 1);
    assert_eq!(vis[0].entity, RetentionEntry::entity_name());
    assert_eq!(vis[0].policy_clock, Some(t0));
    assert_eq!(vis[0].cursor_clock, None);
    assert_eq!(
        vis[0].ctx_clock, vis[0].policy_clock,
        "aggregate RowPolicy callback must observe identical authority.policy_clock() and policy_clock_from_context(ctx)"
    );

    // Also exercise the repository `fetch_group_page` aggregate path with a filter PolicyClock.
    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    {
        fixture.policy.take_visibility_calls();
        let filter = ClockedFilter {
            inner: RetentionEntryWhereInput::default(),
            clock: t0,
        };
        let group_page = GroupedAggregateQuery::<
            RetentionEntry,
            ClockedFilter<RetentionEntryWhereInput>,
            RetentionEntryAggregateField,
            DefaultBackend,
        >::new(&fixture.db)
        .filter(filter)
        .group_by(RetentionEntryAggregateField::ArchiveId)?
        .count_rows()?
        .fetch_group_page(
            AggregateGroupPageOptions {
                order: AggregateGroupOrder::Binary,
                exclude_blank: false,
                context: "cursor-clock-aggregate-group".into(),
            },
            None,
        )
        .await?;
        assert_eq!(group_page.rows.len(), 2);
        let group_vis = fixture.policy.take_visibility_calls();
        assert_eq!(group_vis.len(), 1);
        assert_eq!(group_vis[0].entity, RetentionEntry::entity_name());
        assert_eq!(group_vis[0].policy_clock, Some(t0));
        assert_eq!(group_vis[0].cursor_clock, None);
    }

    fixture.owner.cleanup()?;
    Ok(())
}
