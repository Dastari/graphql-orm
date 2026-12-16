// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(feature = "sqlite")]

use graphql_orm::async_graphql::{Request, Response};
use graphql_orm::futures::{Stream, StreamExt, future::poll_fn};
use graphql_orm::prelude::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::task::Poll;
use tokio::time::{Duration, timeout};

// ---------------------------------------------------------------------------
// 1. Colliding numeric parent IDs with 0 / 2 / 99 / NULL source_condition
// ---------------------------------------------------------------------------

#[derive(
    GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[graphql_entity(table = "cond_prop_jobs", plural = "CondPropJobs")]
struct WorkJob {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "number")]
    #[sortable]
    id: i32,
    title: String,
}

#[derive(
    GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[graphql_entity(table = "cond_prop_requests", plural = "CondPropRequests")]
struct WorkRequest {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "number")]
    #[sortable]
    id: i32,
    title: String,
}

#[derive(
    GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[graphql_entity(table = "cond_prop_entries", plural = "CondPropEntries")]
struct WorkEntry {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "number")]
    #[sortable]
    id: i32,
    ref_no: i32,
    kind: Option<i32>,
    label: String,
    #[graphql(skip)]
    #[relation(
        target = "WorkJob",
        from = "ref_no",
        to = "id",
        source_condition(field = "kind", equals = 0),
        propagate_change = "up",
        emit_fk = false
    )]
    job: Option<WorkJob>,
    #[graphql(skip)]
    #[relation(
        target = "WorkRequest",
        from = "ref_no",
        to = "id",
        source_condition(field = "kind", equals = 2),
        propagate_change = "up",
        emit_fk = false
    )]
    request: Option<WorkRequest>,
}

// ---------------------------------------------------------------------------
// 2. target_condition + source_condition + db_column case handling
// ---------------------------------------------------------------------------

#[derive(
    GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[graphql_entity(table = "cond_prop_tier_parents", plural = "CondPropTierParents")]
struct TierParent {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "number")]
    #[sortable]
    id: i32,
    #[graphql_orm(db_column = "tier_code")]
    tier: Option<String>,
    title: String,
}

#[derive(
    GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[graphql_entity(table = "cond_prop_tier_children", plural = "CondPropTierChildren")]
struct TierChild {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "number")]
    #[sortable]
    id: i32,
    parent_id: i32,
    kind: i32,
    #[graphql(skip)]
    #[relation(
        target = "TierParent",
        from = "parent_id",
        to = "id",
        source_condition(field = "kind", equals = 1),
        target_condition(column = "TIER_CODE", equals = "gold"),
        propagate_change = "up",
        emit_fk = false
    )]
    gold_parent: Option<TierParent>,
}

// ---------------------------------------------------------------------------
// 3. Composite keys with colliding partial keys + discriminator
// ---------------------------------------------------------------------------

#[derive(
    GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[graphql_entity(
    table = "cond_prop_comp_jobs",
    plural = "CondPropCompJobs",
    repository_mutations = true
)]
struct CompositeJob {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    tenant_id: String,
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: i32,
    title: String,
}

#[derive(
    GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[graphql_entity(
    table = "cond_prop_comp_requests",
    plural = "CondPropCompRequests",
    repository_mutations = true
)]
struct CompositeRequest {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    tenant_id: String,
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: i32,
    title: String,
}

#[derive(
    GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[graphql_entity(
    table = "cond_prop_comp_entries",
    plural = "CondPropCompEntries",
    repository_mutations = true
)]
struct CompositeEntry {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    tenant_id: String,
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: i32,
    ref_no: i32,
    kind: i32,
    #[graphql(skip)]
    #[relation(
        target = "CompositeJob",
        from = ["tenant_id", "ref_no"],
        to = ["tenant_id", "id"],
        source_condition(field = "kind", equals = 0),
        propagate_change = "up",
        emit_fk = false
    )]
    job: Option<CompositeJob>,
    #[graphql(skip)]
    #[relation(
        target = "CompositeRequest",
        from = ["tenant_id", "ref_no"],
        to = ["tenant_id", "id"],
        source_condition(field = "kind", equals = 2),
        propagate_change = "up",
        emit_fk = false
    )]
    request: Option<CompositeRequest>,
}

// ---------------------------------------------------------------------------
// 4. Read-only external parent + rollback suppression
// ---------------------------------------------------------------------------

#[derive(
    GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[graphql_entity(
    table = "cond_prop_ext_parents",
    plural = "CondPropExtParents",
    schema_policy = "external_read_only"
)]
struct ExternalParent {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "number")]
    #[sortable]
    id: i32,
    status: String,
    title: String,
}

#[derive(
    GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[graphql_entity(table = "cond_prop_local_notes", plural = "CondPropLocalNotes")]
struct LocalNote {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "number")]
    #[sortable]
    id: i32,
    parent_id: i32,
    active: bool,
    body: String,
    #[graphql(skip)]
    #[relation(
        target = "ExternalParent",
        from = "parent_id",
        to = "id",
        source_condition(field = "active", equals = true),
        target_condition(column = "status", equals = "open"),
        propagate_change = "up",
        emit_fk = false
    )]
    parent: Option<ExternalParent>,
}

// ---------------------------------------------------------------------------
// 5. Self-referential conditional relation for cycle & hop-bound verification
// ---------------------------------------------------------------------------

#[derive(
    GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[graphql_entity(table = "cond_prop_nodes", plural = "CondPropNodes")]
struct CondNode {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "number")]
    #[sortable]
    id: i32,
    parent_id: Option<i32>,
    active: bool,
    label: String,
    #[graphql(skip)]
    #[relation(
        target = "CondNode",
        from = "parent_id",
        to = "id",
        source_condition(field = "active", equals = true),
        target_condition(column = "active", equals = true),
        propagate_change = "up",
        emit_fk = false
    )]
    parent: Option<Box<CondNode>>,
}

schema_roots! {
    query_custom_ops: [],
    entities: [
        WorkJob,
        WorkRequest,
        WorkEntry,
        TierParent,
        TierChild,
        CompositeJob,
        CompositeRequest,
        CompositeEntry,
        ExternalParent,
        LocalNote,
        CondNode,
    ],
}

#[derive(Clone)]
struct DynamicPolicy {
    allow_child_row: Arc<AtomicBool>,
    allow_parent_row: Arc<AtomicBool>,
    allow_source_kind: Arc<AtomicBool>,
    allow_source_relation: Arc<AtomicBool>,
    allow_target_tier: Arc<AtomicBool>,
    allow_relation_transition: Arc<AtomicBool>,
}

impl Default for DynamicPolicy {
    fn default() -> Self {
        Self {
            allow_child_row: Arc::new(AtomicBool::new(true)),
            allow_parent_row: Arc::new(AtomicBool::new(true)),
            allow_source_kind: Arc::new(AtomicBool::new(true)),
            allow_source_relation: Arc::new(AtomicBool::new(true)),
            allow_target_tier: Arc::new(AtomicBool::new(true)),
            allow_relation_transition: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl EntityPolicy for DynamicPolicy {
    fn can_access_entity<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessKind,
        _: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

impl RowPolicy for DynamicPolicy {
    fn can_read_row<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        entity: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        _: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            Ok(match entity {
                "WorkEntry" | "TierChild" => self.allow_child_row.load(Ordering::SeqCst),
                "WorkJob" | "WorkRequest" | "TierParent" => {
                    self.allow_parent_row.load(Ordering::SeqCst)
                }
                _ => true,
            })
        })
    }

    fn can_write_row<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        _: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_read_relation_transition<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: EntityAccessSurface,
        _: &'a RelationTransition,
        _: &'a (dyn std::any::Any + Send + Sync),
        _: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move { Ok(self.allow_relation_transition.load(Ordering::SeqCst)) })
    }
}

impl FieldPolicy for DynamicPolicy {
    fn can_read_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database,
        entity: &'static str,
        field: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            Ok(match (entity, field) {
                ("WorkEntry", "kind") => self.allow_source_kind.load(Ordering::SeqCst),
                ("WorkEntry", "job") => self.allow_source_relation.load(Ordering::SeqCst),
                ("TierParent", "tier") => self.allow_target_tier.load(Ordering::SeqCst),
                _ => true,
            })
        })
    }

    fn can_write_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

async fn setup() -> (Database, DynamicPolicy) {
    let mut db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    for ddl in [
        "CREATE TABLE cond_prop_jobs (id INTEGER PRIMARY KEY, title TEXT NOT NULL)",
        "CREATE TABLE cond_prop_requests (id INTEGER PRIMARY KEY, title TEXT NOT NULL)",
        "CREATE TABLE cond_prop_entries (id INTEGER PRIMARY KEY, ref_no INTEGER NOT NULL, kind INTEGER NULL, label TEXT NOT NULL)",
        "CREATE TABLE cond_prop_tier_parents (id INTEGER PRIMARY KEY, tier_code TEXT NULL, title TEXT NOT NULL)",
        "CREATE TABLE cond_prop_tier_children (id INTEGER PRIMARY KEY, parent_id INTEGER NOT NULL, kind INTEGER NOT NULL)",
        "CREATE TABLE cond_prop_comp_jobs (tenant_id TEXT NOT NULL, id INTEGER NOT NULL, title TEXT NOT NULL, PRIMARY KEY (tenant_id, id))",
        "CREATE TABLE cond_prop_comp_requests (tenant_id TEXT NOT NULL, id INTEGER NOT NULL, title TEXT NOT NULL, PRIMARY KEY (tenant_id, id))",
        "CREATE TABLE cond_prop_comp_entries (tenant_id TEXT NOT NULL, id INTEGER NOT NULL, ref_no INTEGER NOT NULL, kind INTEGER NOT NULL, PRIMARY KEY (tenant_id, id))",
        "CREATE TABLE cond_prop_ext_parents (id INTEGER PRIMARY KEY, status TEXT NOT NULL, title TEXT NOT NULL)",
        "CREATE TABLE cond_prop_local_notes (id INTEGER PRIMARY KEY, parent_id INTEGER NOT NULL, active INTEGER NOT NULL, body TEXT NOT NULL)",
        "CREATE TABLE cond_prop_nodes (id INTEGER PRIMARY KEY, parent_id INTEGER NULL, active INTEGER NOT NULL, label TEXT NOT NULL)",
    ] {
        sqlx::query(ddl).execute(db.pool()).await.unwrap();
    }
    let policy = DynamicPolicy::default();
    db.set_entity_policy(policy.clone());
    db.set_row_policy(policy.clone());
    db.set_field_policy(policy.clone());
    (db, policy)
}

async fn registered<S: Stream<Item = Response> + Unpin>(stream: &mut S) {
    poll_fn(|cx| match stream.poll_next_unpin(cx) {
        Poll::Pending => Poll::Ready(()),
        other => panic!("unexpected initial event {other:?}"),
    })
    .await;
}

async fn assert_no_event<S: Stream<Item = Response> + Unpin>(stream: &mut S, context: &str) {
    let next = timeout(Duration::from_millis(100), stream.next()).await;
    assert!(next.is_err(), "{context}: unexpected event {next:?}");
}

const JOB_SUB: &str = "subscription { workJobChanged { id action changeKind sourceEntity sourceId path workJob { id title } } }";
const REQ_SUB: &str = "subscription { workRequestChanged { id action changeKind sourceEntity sourceId path workRequest { id title } } }";

#[tokio::test]
async fn source_condition_routes_colliding_parent_ids_to_selected_parent_only() {
    let (db, _) = setup().await;
    sqlx::query("INSERT INTO cond_prop_jobs VALUES (1, 'Job One')")
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO cond_prop_requests VALUES (1, 'Request One')")
        .execute(db.pool())
        .await
        .unwrap();

    let schema = schema_builder(db.clone()).finish();
    let mut job_stream =
        Box::pin(schema.execute_stream(Request::new(JOB_SUB).data(AuthSubject::new("tester"))));
    let mut req_stream =
        Box::pin(schema.execute_stream(Request::new(REQ_SUB).data(AuthSubject::new("tester"))));
    registered(&mut job_stream).await;
    registered(&mut req_stream).await;

    // Discriminator 0 -> WorkJob(1) ONLY.
    WorkEntry::insert(
        &db,
        CreateWorkEntryInput {
            id: 10,
            ref_no: 1,
            kind: Some(0),
            label: "for-job".into(),
        },
    )
    .await
    .unwrap();

    let response = timeout(Duration::from_secs(2), job_stream.next())
        .await
        .unwrap()
        .unwrap();
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let payload = &response.data.into_json().unwrap()["workJobChanged"];
    assert_eq!(payload["id"], 1);
    assert_eq!(payload["action"], "CREATED");
    assert_eq!(payload["changeKind"], "PROPAGATED");
    assert_eq!(payload["sourceEntity"], "WorkEntry");
    assert_eq!(payload["sourceId"], "10");
    assert_eq!(payload["path"], serde_json::json!(["job"]));
    assert_no_event(&mut req_stream, "kind=0 must not notify WorkRequest(1)").await;

    // Discriminator 2 -> WorkRequest(1) ONLY.
    WorkEntry::insert(
        &db,
        CreateWorkEntryInput {
            id: 11,
            ref_no: 1,
            kind: Some(2),
            label: "for-request".into(),
        },
    )
    .await
    .unwrap();

    let response = timeout(Duration::from_secs(2), req_stream.next())
        .await
        .unwrap()
        .unwrap();
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let payload = &response.data.into_json().unwrap()["workRequestChanged"];
    assert_eq!(payload["id"], 1);
    assert_eq!(payload["action"], "CREATED");
    assert_eq!(payload["changeKind"], "PROPAGATED");
    assert_eq!(payload["sourceEntity"], "WorkEntry");
    assert_eq!(payload["sourceId"], "11");
    assert_eq!(payload["path"], serde_json::json!(["request"]));
    assert_no_event(&mut job_stream, "kind=2 must not notify WorkJob(1)").await;

    // Discriminator 99 -> NEITHER parent.
    WorkEntry::insert(
        &db,
        CreateWorkEntryInput {
            id: 12,
            ref_no: 1,
            kind: Some(99),
            label: "unknown-kind".into(),
        },
    )
    .await
    .unwrap();
    assert_no_event(&mut job_stream, "kind=99 must not notify WorkJob(1)").await;
    assert_no_event(&mut req_stream, "kind=99 must not notify WorkRequest(1)").await;

    // NULL discriminator -> NEITHER parent.
    WorkEntry::insert(
        &db,
        CreateWorkEntryInput {
            id: 13,
            ref_no: 1,
            kind: None,
            label: "null-kind".into(),
        },
    )
    .await
    .unwrap();
    assert_no_event(&mut job_stream, "kind=NULL must not notify WorkJob(1)").await;
    assert_no_event(&mut req_stream, "kind=NULL must not notify WorkRequest(1)").await;

    // Delete of kind=0 child -> notifies WorkJob(1) only, never WorkRequest(1).
    WorkEntry::delete_by_id(&db, &10).await.unwrap();
    let response = timeout(Duration::from_secs(2), job_stream.next())
        .await
        .unwrap()
        .unwrap();
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let payload = &response.data.into_json().unwrap()["workJobChanged"];
    assert_eq!(payload["id"], 1);
    assert_eq!(payload["action"], "DELETED");
    assert_eq!(payload["changeKind"], "PROPAGATED");
    assert!(payload["sourceEntity"].is_null());
    assert!(payload["sourceId"].is_null());
    assert_eq!(payload["path"], serde_json::json!(["job"]));
    assert_no_event(
        &mut req_stream,
        "delete of kind=0 must not notify WorkRequest(1)",
    )
    .await;

    // Delete of kind=NULL child -> notifies NEITHER parent.
    WorkEntry::delete_by_id(&db, &13).await.unwrap();
    assert_no_event(
        &mut job_stream,
        "delete of kind=NULL must not notify WorkJob(1)",
    )
    .await;
    assert_no_event(
        &mut req_stream,
        "delete of kind=NULL must not notify WorkRequest(1)",
    )
    .await;
}

#[tokio::test]
async fn changing_or_revoking_source_discriminator_after_queueing_suppresses_stale_event() {
    let (db, policy) = setup().await;
    sqlx::query("INSERT INTO cond_prop_jobs VALUES (1, 'Job One')")
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO cond_prop_requests VALUES (1, 'Request One')")
        .execute(db.pool())
        .await
        .unwrap();

    let schema = schema_builder(db.clone()).finish();
    let mut job_stream =
        Box::pin(schema.execute_stream(Request::new(JOB_SUB).data(AuthSubject::new("tester"))));
    let mut req_stream =
        Box::pin(schema.execute_stream(Request::new(REQ_SUB).data(AuthSubject::new("tester"))));
    registered(&mut job_stream).await;
    registered(&mut req_stream).await;

    // 1. Mutate discriminator from 0 to 2 between queueing/commit and release.
    WorkEntry::insert(
        &db,
        CreateWorkEntryInput {
            id: 20,
            ref_no: 1,
            kind: Some(0),
            label: "flip-to-2".into(),
        },
    )
    .await
    .unwrap();
    sqlx::query("UPDATE cond_prop_entries SET kind = 2 WHERE id = 20")
        .execute(db.pool())
        .await
        .unwrap();
    assert_no_event(
        &mut job_stream,
        "discriminator mutated 0->2 before release must suppress WorkJob event",
    )
    .await;
    assert_no_event(
        &mut req_stream,
        "raw SQL flip after commit must not deliver cross-parent WorkRequest event",
    )
    .await;

    // 2. Mutate discriminator to NULL before release.
    WorkEntry::insert(
        &db,
        CreateWorkEntryInput {
            id: 21,
            ref_no: 1,
            kind: Some(0),
            label: "flip-to-null".into(),
        },
    )
    .await
    .unwrap();
    sqlx::query("UPDATE cond_prop_entries SET kind = NULL WHERE id = 21")
        .execute(db.pool())
        .await
        .unwrap();
    assert_no_event(
        &mut job_stream,
        "discriminator mutated 0->NULL before release must suppress event",
    )
    .await;

    // 3. Delete source row before release.
    WorkEntry::insert(
        &db,
        CreateWorkEntryInput {
            id: 22,
            ref_no: 1,
            kind: Some(0),
            label: "deleted-before-release".into(),
        },
    )
    .await
    .unwrap();
    sqlx::query("DELETE FROM cond_prop_entries WHERE id = 22")
        .execute(db.pool())
        .await
        .unwrap();
    assert_no_event(
        &mut job_stream,
        "source row deleted before release must suppress event",
    )
    .await;

    // 4. Revoke FieldPolicy on discriminator column `kind`, relation `job`, child RowPolicy, parent RowPolicy.
    for (id, deny_flag, label) in [
        (
            23,
            &policy.allow_source_kind,
            "source discriminator FieldPolicy",
        ),
        (
            24,
            &policy.allow_source_relation,
            "source relation FieldPolicy",
        ),
        (25, &policy.allow_child_row, "child RowPolicy"),
        (26, &policy.allow_parent_row, "parent RowPolicy"),
    ] {
        deny_flag.store(false, Ordering::SeqCst);
        WorkEntry::insert(
            &db,
            CreateWorkEntryInput {
                id,
                ref_no: 1,
                kind: Some(0),
                label: label.into(),
            },
        )
        .await
        .unwrap();
        assert_no_event(&mut job_stream, label).await;
        assert_no_event(&mut req_stream, label).await;
        deny_flag.store(true, Ordering::SeqCst);
    }

    // 5. Revoking FieldPolicy on source discriminator `kind` also suppresses conditional DELETE propagation.
    policy.allow_source_kind.store(false, Ordering::SeqCst);
    WorkEntry::delete_by_id(&db, &23).await.unwrap();
    assert_no_event(
        &mut job_stream,
        "denied FieldPolicy on source discriminator must suppress conditional delete propagation",
    )
    .await;
    assert_no_event(
        &mut req_stream,
        "denied FieldPolicy on source discriminator must not cross-notify on delete",
    )
    .await;
    policy.allow_source_kind.store(true, Ordering::SeqCst);
}

#[tokio::test]
async fn target_condition_enforced_at_queue_and_release_time() {
    let (db, policy) = setup().await;
    sqlx::query(
        "INSERT INTO cond_prop_tier_parents (id, tier_code, title) VALUES
            (1, 'gold', 'Gold Parent'),
            (2, 'silver', 'Silver Parent'),
            (3, NULL, 'Null Tier Parent')",
    )
    .execute(db.pool())
    .await
    .unwrap();

    let schema = schema_builder(db.clone()).finish();
    let sub = "subscription { tierParentChanged { id action changeKind sourceEntity sourceId path tierParent { id tier title } } }";
    let mut stream =
        Box::pin(schema.execute_stream(Request::new(sub).data(AuthSubject::new("tester"))));
    registered(&mut stream).await;

    // Target mismatch ('silver') -> suppressed.
    TierChild::insert(
        &db,
        CreateTierChildInput {
            id: 1,
            parent_id: 2,
            kind: 1,
        },
    )
    .await
    .unwrap();
    assert_no_event(
        &mut stream,
        "silver parent must not receive gold target_condition event",
    )
    .await;

    // Target NULL -> suppressed.
    TierChild::insert(
        &db,
        CreateTierChildInput {
            id: 2,
            parent_id: 3,
            kind: 1,
        },
    )
    .await
    .unwrap();
    assert_no_event(
        &mut stream,
        "NULL tier parent must not receive gold target_condition event",
    )
    .await;

    // Source mismatch (kind=99) on gold parent -> suppressed.
    TierChild::insert(
        &db,
        CreateTierChildInput {
            id: 3,
            parent_id: 1,
            kind: 99,
        },
    )
    .await
    .unwrap();
    assert_no_event(&mut stream, "kind=99 child must not notify gold parent").await;

    // Both source_condition and target_condition match -> delivered!
    TierChild::insert(
        &db,
        CreateTierChildInput {
            id: 4,
            parent_id: 1,
            kind: 1,
        },
    )
    .await
    .unwrap();
    let response = timeout(Duration::from_secs(2), stream.next())
        .await
        .unwrap()
        .unwrap();
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let payload = &response.data.into_json().unwrap()["tierParentChanged"];
    assert_eq!(payload["id"], 1);
    assert_eq!(payload["action"], "CREATED");
    assert_eq!(payload["sourceId"], "4");
    assert_eq!(payload["path"], serde_json::json!(["goldParent"]));

    // Mutate target_condition column between queueing and release -> suppressed!
    TierChild::insert(
        &db,
        CreateTierChildInput {
            id: 5,
            parent_id: 1,
            kind: 1,
        },
    )
    .await
    .unwrap();
    sqlx::query("UPDATE cond_prop_tier_parents SET tier_code = 'archived' WHERE id = 1")
        .execute(db.pool())
        .await
        .unwrap();
    assert_no_event(
        &mut stream,
        "mutating target_condition column before release must suppress event",
    )
    .await;

    // Mutate target_condition column between queueing and release on DELETE propagation -> suppressed!
    sqlx::query("UPDATE cond_prop_tier_parents SET tier_code = 'gold' WHERE id = 1")
        .execute(db.pool())
        .await
        .unwrap();
    TierChild::delete_by_id(&db, &4).await.unwrap();
    sqlx::query("UPDATE cond_prop_tier_parents SET tier_code = 'archived' WHERE id = 1")
        .execute(db.pool())
        .await
        .unwrap();
    assert_no_event(
        &mut stream,
        "mutating target_condition column before delete-propagation release must suppress event",
    )
    .await;

    // Denying FieldPolicy on target_condition column `tier` suppresses release!
    sqlx::query("UPDATE cond_prop_tier_parents SET tier_code = 'gold' WHERE id = 1")
        .execute(db.pool())
        .await
        .unwrap();
    policy.allow_target_tier.store(false, Ordering::SeqCst);
    TierChild::insert(
        &db,
        CreateTierChildInput {
            id: 6,
            parent_id: 1,
            kind: 1,
        },
    )
    .await
    .unwrap();
    assert_no_event(
        &mut stream,
        "denied FieldPolicy on target_condition column must suppress event",
    )
    .await;
}

#[tokio::test]
async fn composite_key_conditional_propagation_isolates_colliding_partial_keys() {
    let (db, _) = setup().await;
    sqlx::query("INSERT INTO cond_prop_comp_jobs VALUES ('t1', 1, 'T1 Job'), ('t2', 1, 'T2 Job')")
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO cond_prop_comp_requests VALUES ('t1', 1, 'T1 Req'), ('t2', 1, 'T2 Req')",
    )
    .execute(db.pool())
    .await
    .unwrap();

    let schema = schema_builder(db.clone()).finish();
    let job_sub =
        "subscription { compositeJobChanged { key { tenantId id } action changeKind path } }";
    let req_sub =
        "subscription { compositeRequestChanged { key { tenantId id } action changeKind path } }";
    let mut job_stream =
        Box::pin(schema.execute_stream(Request::new(job_sub).data(AuthSubject::new("tester"))));
    let mut req_stream =
        Box::pin(schema.execute_stream(Request::new(req_sub).data(AuthSubject::new("tester"))));
    registered(&mut job_stream).await;
    registered(&mut req_stream).await;

    // Insert for tenant t1, ref_no 1, kind 0 -> ONLY CompositeJob(t1, 1).
    CompositeEntry::insert(
        &db,
        CreateCompositeEntryInput {
            tenant_id: "t1".into(),
            id: 10,
            ref_no: 1,
            kind: 0,
        },
    )
    .await
    .unwrap();

    let response = timeout(Duration::from_secs(2), job_stream.next())
        .await
        .unwrap()
        .unwrap();
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let payload = &response.data.into_json().unwrap()["compositeJobChanged"];
    assert_eq!(payload["key"]["tenantId"], "t1");
    assert_eq!(payload["key"]["id"], 1);
    assert_eq!(payload["path"], serde_json::json!(["job"]));
    assert_no_event(
        &mut job_stream,
        "must not notify colliding CompositeJob(t2, 1)",
    )
    .await;
    assert_no_event(
        &mut req_stream,
        "must not notify CompositeRequest(t1, 1) or (t2, 1)",
    )
    .await;

    // Mutate discriminator after queueing on composite key -> suppressed!
    CompositeEntry::insert(
        &db,
        CreateCompositeEntryInput {
            tenant_id: "t1".into(),
            id: 11,
            ref_no: 1,
            kind: 2,
        },
    )
    .await
    .unwrap();
    sqlx::query("UPDATE cond_prop_comp_entries SET kind = 0 WHERE tenant_id = 't1' AND id = 11")
        .execute(db.pool())
        .await
        .unwrap();
    assert_no_event(
        &mut req_stream,
        "composite entry discriminator mutated after queueing must suppress stale event",
    )
    .await;
    assert_no_event(
        &mut job_stream,
        "must not cross-deliver after raw SQL mutation",
    )
    .await;
}

#[tokio::test]
async fn rollback_suppresses_events_and_external_readonly_parent_stays_read_only() {
    let (db, _) = setup().await;
    sqlx::query(
        "INSERT INTO cond_prop_ext_parents VALUES (1, 'open', 'External Open'), (2, 'closed', 'External Closed')",
    )
    .execute(db.pool())
    .await
    .unwrap();

    let schema = schema_builder(db.clone()).finish();
    let sub = "subscription { externalParentChanged { id action changeKind sourceEntity sourceId path externalParent { id status title } } }";
    let mut stream =
        Box::pin(schema.execute_stream(Request::new(sub).data(AuthSubject::new("tester"))));
    registered(&mut stream).await;

    // Non-matching external parent (status = 'closed') emits zero events.
    LocalNote::insert(
        &db,
        CreateLocalNoteInput {
            id: 99,
            parent_id: 2,
            active: true,
            body: "for-closed".into(),
        },
    )
    .await
    .unwrap();
    assert_no_event(
        &mut stream,
        "closed external parent must not receive open target_condition event",
    )
    .await;

    // Rolled-back transaction emits zero events.
    let rolled_back: Result<(), TransactionError> = db
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.insert::<LocalNote>(CreateLocalNoteInput {
                    id: 1,
                    parent_id: 1,
                    active: true,
                    body: "rolled-back".into(),
                })
                .await?;
                Err(OrmPublicError::forbidden())
            })
        })
        .await;
    assert!(rolled_back.is_err());
    assert_no_event(&mut stream, "rolled-back transaction must emit zero events").await;

    // Committed transaction delivers to read-only external parent without writing to it.
    db.transaction(TransactionMode::Default, |tx| {
        Box::pin(async move {
            tx.insert::<LocalNote>(CreateLocalNoteInput {
                id: 2,
                parent_id: 1,
                active: true,
                body: "committed".into(),
            })
            .await?;
            Ok(())
        })
    })
    .await
    .unwrap();
    let response = timeout(Duration::from_secs(2), stream.next())
        .await
        .unwrap()
        .unwrap();
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let payload = &response.data.into_json().unwrap()["externalParentChanged"];
    assert_eq!(payload["id"], 1);
    assert_eq!(payload["action"], "CREATED");
    assert_eq!(payload["changeKind"], "PROPAGATED");
    assert_eq!(payload["sourceEntity"], "LocalNote");
    assert_eq!(payload["sourceId"], "2");
    assert_eq!(payload["externalParent"]["status"], "open");
    assert_eq!(payload["externalParent"]["title"], "External Open");
}

#[tokio::test]
async fn conditional_self_relation_respects_cycles_hop_bounds_and_broken_chain() {
    let (db, _) = setup().await;
    // 1. Cycle: 100 -> 101 -> 100 (both active = true).
    sqlx::query(
        "INSERT INTO cond_prop_nodes VALUES
            (100, 101, 1, 'node-a'),
            (101, 100, 1, 'node-b')",
    )
    .execute(db.pool())
    .await
    .unwrap();

    // 2. Broken chain: 200 (active=1) -> 201 (active=0) -> 202 (active=1).
    sqlx::query(
        "INSERT INTO cond_prop_nodes VALUES
            (202, NULL, 1, 'top'),
            (201, 202, 0, 'inactive-mid'),
            (200, 201, 1, 'leaf')",
    )
    .execute(db.pool())
    .await
    .unwrap();

    // 3. Long active chain of 20 nodes: 1 -> 2 -> ... -> 20.
    for id in (1..=20).rev() {
        let parent_id = (id < 20).then_some(id + 1);
        sqlx::query(
            "INSERT INTO cond_prop_nodes (id, parent_id, active, label) VALUES (?, ?, 1, ?)",
        )
        .bind(id)
        .bind(parent_id)
        .bind(format!("chain-{id}"))
        .execute(db.pool())
        .await
        .unwrap();
    }

    let schema = schema_builder(db.clone()).finish();
    let sub = "subscription { condNodeChanged { id action changeKind path } }";
    let mut stream =
        Box::pin(schema.execute_stream(Request::new(sub).data(AuthSubject::new("tester"))));
    registered(&mut stream).await;

    // Cycle update terminates cleanly: direct event for 100 + propagated event for 101 only.
    CondNode::update_by_id(
        &db,
        &100,
        UpdateCondNodeInput {
            label: Some("node-a-updated".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut seen_cycle = Vec::new();
    for _ in 0..2 {
        let response = timeout(Duration::from_secs(2), stream.next())
            .await
            .unwrap()
            .unwrap();
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        let payload = &response.data.into_json().unwrap()["condNodeChanged"];
        seen_cycle.push((
            payload["id"].as_i64().unwrap(),
            payload["changeKind"].as_str().unwrap().to_owned(),
        ));
    }
    assert_eq!(
        seen_cycle,
        vec![(100, "DIRECT".to_owned()), (101, "PROPAGATED".to_owned())]
    );
    assert_no_event(&mut stream, "cycle must terminate after visiting 101 once").await;

    // Broken chain: updating 200 delivers direct 200 only; 201 fails target_condition and 202 is never reached.
    CondNode::update_by_id(
        &db,
        &200,
        UpdateCondNodeInput {
            label: Some("leaf-updated".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let response = timeout(Duration::from_secs(2), stream.next())
        .await
        .unwrap()
        .unwrap();
    let payload = &response.data.into_json().unwrap()["condNodeChanged"];
    assert_eq!(payload["id"], 200);
    assert_eq!(payload["changeKind"], "DIRECT");
    assert_no_event(
        &mut stream,
        "inactive middle node must stop propagation to 201 and 202",
    )
    .await;

    // Long chain: updating node 1 delivers direct (1) + at most MAX_SUBSCRIPTION_PROVENANCE_HOPS (16) propagated events (2..=17).
    CondNode::update_by_id(
        &db,
        &1,
        UpdateCondNodeInput {
            label: Some("chain-1-updated".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut propagated_ids = Vec::new();
    for _ in 0..17 {
        let response = timeout(Duration::from_secs(2), stream.next())
            .await
            .unwrap()
            .unwrap();
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        let payload = &response.data.into_json().unwrap()["condNodeChanged"];
        if payload["changeKind"] == "PROPAGATED" {
            propagated_ids.push(payload["id"].as_i64().unwrap());
        }
    }
    assert_eq!(
        propagated_ids,
        (2..=17).collect::<Vec<_>>(),
        "hop bound must cap propagation at MAX_SUBSCRIPTION_PROVENANCE_HOPS (16)"
    );
    assert_no_event(
        &mut stream,
        "nodes beyond hop bound (18..=20) must not be delivered",
    )
    .await;
}

#[tokio::test]
async fn conditional_relation_transitions_enforce_source_and_target_conditions() {
    let (db, policy) = setup().await;
    sqlx::query("INSERT INTO cond_prop_jobs VALUES (7, 'Job 7'), (8, 'Job 8')")
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO cond_prop_requests VALUES (7, 'Req 7'), (8, 'Req 8')")
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO cond_prop_tier_parents VALUES (1, 'gold', 'Gold 1'), (2, 'silver', 'Silver 2')",
    )
    .execute(db.pool())
    .await
    .unwrap();

    let schema = schema_builder(db.clone()).finish();
    let job_sub =
        "subscription { workJobChanged { id action changeKind sourceEntity sourceId path } }";
    let req_sub =
        "subscription { workRequestChanged { id action changeKind sourceEntity sourceId path } }";
    let tier_sub =
        "subscription { tierParentChanged { id action changeKind sourceEntity sourceId path } }";

    let mut job_stream =
        Box::pin(schema.execute_stream(Request::new(job_sub).data(AuthSubject::new("tester"))));
    let mut req_stream =
        Box::pin(schema.execute_stream(Request::new(req_sub).data(AuthSubject::new("tester"))));
    let mut tier_stream =
        Box::pin(schema.execute_stream(Request::new(tier_sub).data(AuthSubject::new("tester"))));
    registered(&mut job_stream).await;
    registered(&mut req_stream).await;
    registered(&mut tier_stream).await;

    // Seed entry belonging to WorkJob(7) via kind = 0.
    WorkEntry::insert(
        &db,
        CreateWorkEntryInput {
            id: 50,
            ref_no: 7,
            kind: Some(0),
            label: "initial".into(),
        },
    )
    .await
    .unwrap();
    let _ = timeout(Duration::from_secs(2), job_stream.next())
        .await
        .unwrap()
        .unwrap();
    assert_no_event(&mut req_stream, "initial insert belongs to WorkJob only").await;

    // 1. Discriminator change with SAME ref_no (kind 0 -> 2, ref_no stays 7):
    //    with relation transitions enabled, former WorkJob(7) AND new WorkRequest(7) both receive events.
    policy
        .allow_relation_transition
        .store(true, Ordering::SeqCst);
    WorkEntry::update_by_id(
        &db,
        &50,
        UpdateWorkEntryInput {
            kind: Some(Some(2)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let job_event = timeout(Duration::from_secs(2), job_stream.next())
        .await
        .unwrap()
        .unwrap();
    assert!(job_event.errors.is_empty(), "{:?}", job_event.errors);
    let job_payload = &job_event.data.into_json().unwrap()["workJobChanged"];
    assert_eq!(job_payload["id"], 7);
    assert_eq!(job_payload["action"], "UPDATED");
    assert_eq!(job_payload["changeKind"], "PROPAGATED");
    assert_eq!(job_payload["sourceId"], "50");
    assert_eq!(job_payload["path"], serde_json::json!(["job"]));

    let req_event = timeout(Duration::from_secs(2), req_stream.next())
        .await
        .unwrap()
        .unwrap();
    assert!(req_event.errors.is_empty(), "{:?}", req_event.errors);
    let req_payload = &req_event.data.into_json().unwrap()["workRequestChanged"];
    assert_eq!(req_payload["id"], 7);
    assert_eq!(req_payload["action"], "UPDATED");
    assert_eq!(req_payload["changeKind"], "PROPAGATED");
    assert_eq!(req_payload["sourceId"], "50");
    assert_eq!(req_payload["path"], serde_json::json!(["request"]));

    // 2. Updating ref_no while kind = 2 (7 -> 8) must transition WorkRequest(7 -> 8)
    //    and MUST NOT emit a bogus transition to WorkJob(7) whose source_condition was false!
    WorkEntry::update_by_id(
        &db,
        &50,
        UpdateWorkEntryInput {
            ref_no: Some(8),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut req_ids = Vec::new();
    for _ in 0..2 {
        let ev = timeout(Duration::from_secs(2), req_stream.next())
            .await
            .unwrap()
            .unwrap();
        assert!(ev.errors.is_empty(), "{:?}", ev.errors);
        req_ids.push(
            ev.data.into_json().unwrap()["workRequestChanged"]["id"]
                .as_i64()
                .unwrap(),
        );
    }
    req_ids.sort_unstable();
    assert_eq!(req_ids, vec![7, 8]);
    assert_no_event(
        &mut job_stream,
        "WorkJob(7) must not receive a transition when kind stayed 2",
    )
    .await;

    // 3. Default-deny transition policy suppresses former WorkRequest(8) when moving back to kind = 0.
    policy
        .allow_relation_transition
        .store(false, Ordering::SeqCst);
    WorkEntry::update_by_id(
        &db,
        &50,
        UpdateWorkEntryInput {
            kind: Some(Some(0)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let job_ev = timeout(Duration::from_secs(2), job_stream.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(job_ev.data.into_json().unwrap()["workJobChanged"]["id"], 8);
    assert_no_event(
        &mut req_stream,
        "former WorkRequest(8) must be suppressed when can_read_relation_transition denies",
    )
    .await;

    // 4. Denied FieldPolicy on source_condition column (`kind`) suppresses transition release.
    policy
        .allow_relation_transition
        .store(true, Ordering::SeqCst);
    policy.allow_source_kind.store(false, Ordering::SeqCst);
    WorkEntry::update_by_id(
        &db,
        &50,
        UpdateWorkEntryInput {
            kind: Some(Some(2)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_no_event(
        &mut job_stream,
        "denied FieldPolicy on source_condition column must suppress former-target transition",
    )
    .await;
    assert_no_event(
        &mut req_stream,
        "denied FieldPolicy on source_condition column must suppress new-target propagation",
    )
    .await;
    policy.allow_source_kind.store(true, Ordering::SeqCst);

    // 5. target_condition enforcement on relation transitions:
    //    - Moving away from a non-matching target (TierParent 2 = silver) emits NO transition to 2.
    TierChild::insert(
        &db,
        CreateTierChildInput {
            id: 60,
            parent_id: 2,
            kind: 1,
        },
    )
    .await
    .unwrap();
    assert_no_event(
        &mut tier_stream,
        "silver parent does not match target_condition",
    )
    .await;

    TierChild::update_by_id(
        &db,
        &60,
        UpdateTierChildInput {
            parent_id: Some(1),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let tier_ev = timeout(Duration::from_secs(2), tier_stream.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        tier_ev.data.into_json().unwrap()["tierParentChanged"]["id"],
        1
    );
    assert_no_event(
        &mut tier_stream,
        "silver former parent (id=2) must not receive a transition when target_condition is gold",
    )
    .await;

    //    - Leaving source_condition from a matching gold parent (id=1) DOES invalidate gold parent 1.
    TierChild::update_by_id(
        &db,
        &60,
        UpdateTierChildInput {
            kind: Some(0),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let tier_ev = timeout(Duration::from_secs(2), tier_stream.next())
        .await
        .unwrap()
        .unwrap();
    let tier_payload = &tier_ev.data.into_json().unwrap()["tierParentChanged"];
    assert_eq!(tier_payload["id"], 1);
    assert_eq!(tier_payload["action"], "UPDATED");
    assert_eq!(tier_payload["changeKind"], "PROPAGATED");
    assert_eq!(tier_payload["path"], serde_json::json!(["goldParent"]));

    //    - Re-attach to gold parent 1, then move away and mutate target_condition before release -> suppressed!
    TierChild::update_by_id(
        &db,
        &60,
        UpdateTierChildInput {
            kind: Some(1),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let _ = timeout(Duration::from_secs(2), tier_stream.next())
        .await
        .unwrap()
        .unwrap();

    TierChild::update_by_id(
        &db,
        &60,
        UpdateTierChildInput {
            parent_id: Some(2),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    sqlx::query("UPDATE cond_prop_tier_parents SET tier_code = 'archived' WHERE id = 1")
        .execute(db.pool())
        .await
        .unwrap();
    assert_no_event(
        &mut tier_stream,
        "mutating former target's target_condition before release must suppress transition",
    )
    .await;
}
