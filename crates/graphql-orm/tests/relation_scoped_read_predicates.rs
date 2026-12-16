//! Integration tests for opt-in relation-scoped `ReadPredicate` binding on
//! generated static collection relations (#248).

#![cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]

#[path = "support/graphql_case.rs"]
mod graphql_case;

use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use async_graphql::dataloader::{DataLoader, HashMapCache};
use async_graphql::{Context, Error, Request, Schema, SimpleObject};
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::loaders::RelationLoader;
use graphql_orm::prelude::*;
use serde_json::{Value, json};

static QUERY_COUNT_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

use graphql_case::{argument_name as a, field_name as f, resolver_name as r};

type Backend = SqliteBackend;

#[derive(Clone, Debug)]
struct RequestScope {
    tenant_id: String,
    authorized_owner: String,
    pinned_generation: Option<i32>,
    deny_child_entity: bool,
    deny_relation_field: bool,
    force_hook_error: bool,
    force_wrong_entity_predicate: bool,
    force_over_budget_predicate: bool,
    force_combined_budget_overflow: bool,
    callback_only_child_policy: bool,
    prefilter_child_policy: bool,
}

impl RequestScope {
    fn for_tenant(tenant_id: &str, authorized_owner: &str) -> Self {
        Self {
            tenant_id: tenant_id.to_owned(),
            authorized_owner: authorized_owner.to_owned(),
            pinned_generation: None,
            deny_child_entity: false,
            deny_relation_field: false,
            force_hook_error: false,
            force_wrong_entity_predicate: false,
            force_over_budget_predicate: false,
            force_combined_budget_overflow: false,
            callback_only_child_policy: false,
            prefilter_child_policy: false,
        }
    }
}

fn build_within_budget_related_conjunction(
    tenant_id: &str,
    relation_count: u32,
) -> async_graphql::Result<ReadPredicate> {
    let base = ReadPredicate::column::<Backend, ObservationRecord>(
        "tenant_id",
        ReadPredicateOp::Eq,
        SqlValue::String(tenant_id.to_owned()),
    )?;
    let mut pred: Option<ReadPredicate> = None;
    for _ in 0..relation_count {
        let rel = ReadPredicate::related::<Backend, ObservationRecord, ObservationRecord>(
            &[("id", "id")],
            base.clone(),
        )?;
        pred = Some(match pred {
            Some(existing) => existing.and(rel)?,
            None => rel,
        });
    }
    Ok(pred.expect("relation_count must be at least 1"))
}

#[derive(
    GraphQLEntity,
    GraphQLRelations,
    GraphQLOperations,
    SimpleObject,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex)]
#[cfg_attr(
    graphql_orm_field_case = "pascal",
    graphql(rename_fields = "PascalCase")
)]
#[cfg_attr(
    graphql_orm_field_case = "snake",
    graphql(rename_fields = "snake_case")
)]
#[graphql_entity(
    backend = "sqlite",
    table = "rel_scope_policy_heads",
    plural = "PolicyHeads",
    default_sort = "tenant_id ASC, policy_id ASC",
    auth = "none"
)]
struct PolicyHead {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    tenant_id: String,
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    policy_id: String,
    #[filterable(type = "number")]
    #[sortable]
    selected_revision: i32,
    #[filterable(type = "number")]
    #[sortable]
    head_version: i32,
    #[filterable(type = "boolean")]
    active: bool,
    #[graphql(skip)]
    #[relation(
        target = "ObservationRecord",
        from = ["tenant_id", "policy_id"],
        to = ["tenant_id", "policy_id"],
        multiple,
        emit_fk = false,
        filter,
        order_aggregate(name = "currentObservationsCount", aggregate = "count")
    )]
    current_observations: Vec<ObservationRecord>,
    #[graphql(skip)]
    #[relation(
        target = "ObservationRecord",
        from = ["tenant_id", "policy_id"],
        to = ["tenant_id", "policy_id"],
        multiple,
        emit_fk = false,
        filter,
        order_aggregate(name = "allObservationsCount", aggregate = "count")
    )]
    all_observations: Vec<ObservationRecord>,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "rel_scope_inventory_states",
    plural = "InventoryStates",
    default_sort = "tenant_id ASC, node_id ASC",
    auth = "none"
)]
struct InventoryState {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    tenant_id: String,
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    node_id: String,
    #[filterable(type = "number")]
    current_generation: i32,
    #[filterable(type = "number")]
    observed_epoch: i64,
    #[filterable(type = "string")]
    authorized_owner: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "rel_scope_observations",
    plural = "ObservationRecords",
    default_sort = "rank ASC, id ASC",
    auth = "none"
)]
struct ObservationRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[filterable(type = "string")]
    #[sortable]
    tenant_id: String,
    #[filterable(type = "string")]
    #[sortable]
    policy_id: String,
    #[filterable(type = "number")]
    #[sortable]
    policy_revision: i32,
    #[filterable(type = "number")]
    #[sortable]
    head_version: i32,
    #[filterable(type = "string")]
    #[sortable]
    node_id: String,
    #[filterable(type = "number")]
    #[sortable]
    generation: i32,
    #[filterable(type = "number")]
    #[sortable]
    observed_epoch: i64,
    #[filterable(type = "number")]
    #[sortable]
    rank: i32,
    #[filterable(type = "string")]
    #[sortable]
    status: String,
    #[filterable(type = "boolean")]
    visible: bool,
}

schema_roots! {
    query_custom_ops: [],
    entities: [PolicyHead, InventoryState, ObservationRecord],
}

#[derive(Default)]
struct ScopedAuthState {
    relation_hook_calls: AtomicUsize,
    hook_returned_ok_predicate_calls: AtomicUsize,
    can_read_row_calls: AtomicUsize,
    saw_expected_relation_graphql_name: AtomicBool,
}

#[derive(Clone, Default)]
struct ScopedAuthPolicy {
    state: Arc<ScopedAuthState>,
}

impl EntityPolicy<Backend> for ScopedAuthPolicy {
    fn can_access_entity<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        _db: &'a Database<Backend>,
        entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _kind: EntityAccessKind,
        _surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let Some(ctx) = ctx else {
                return Ok(true);
            };
            let Some(scope) = ctx.data_opt::<RequestScope>() else {
                return Err(OrmPublicError::unauthenticated().into_graphql_error());
            };
            if entity_name == "ObservationRecord" && scope.deny_child_entity {
                return Ok(false);
            }
            Ok(true)
        })
    }
}

impl FieldPolicy<Backend> for ScopedAuthPolicy {
    fn can_read_field<'a>(
        &'a self,
        ctx: &'a Context<'_>,
        _db: &'a Database<Backend>,
        entity_name: &'static str,
        field_name: &'static str,
        _policy_key: Option<&'static str>,
        _record: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let Some(scope) = ctx.data_opt::<RequestScope>() else {
                return Err(OrmPublicError::unauthenticated().into_graphql_error());
            };
            if entity_name == "PolicyHead"
                && field_name == f("currentObservations")
                && scope.deny_relation_field
            {
                return Ok(false);
            }
            Ok(true)
        })
    }

    fn can_write_field<'a>(
        &'a self,
        _ctx: &'a Context<'_>,
        _db: &'a Database<Backend>,
        _entity_name: &'static str,
        _field_name: &'static str,
        _policy_key: Option<&'static str>,
        _record: Option<&'a (dyn Any + Send + Sync)>,
        _value: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

impl RowPolicy<Backend> for ScopedAuthPolicy {
    fn read_visibility<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        _db: &'a Database<Backend>,
        entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        Box::pin(async move {
            let Some(ctx) = ctx else {
                return Ok(ReadVisibility::Unrestricted);
            };
            let Some(scope) = ctx.data_opt::<RequestScope>() else {
                return Err(OrmPublicError::unauthenticated().into_graphql_error());
            };
            match entity_name {
                "PolicyHead" => Ok(ReadVisibility::Complete(ReadPredicate::column::<
                    Backend,
                    PolicyHead,
                >(
                    "tenant_id",
                    ReadPredicateOp::Eq,
                    SqlValue::String(scope.tenant_id.clone()),
                )?)),
                "InventoryState" => Ok(ReadVisibility::Complete(ReadPredicate::column::<
                    Backend,
                    InventoryState,
                >(
                    "tenant_id",
                    ReadPredicateOp::Eq,
                    SqlValue::String(scope.tenant_id.clone()),
                )?)),
                "ObservationRecord" => {
                    if scope.force_combined_budget_overflow {
                        let half_plus_one = READ_PREDICATE_MAX_RELATIONS / 2 + 1;
                        let child_pred = build_within_budget_related_conjunction(
                            &scope.tenant_id,
                            half_plus_one,
                        )?;
                        return if scope.prefilter_child_policy {
                            Ok(ReadVisibility::Prefilter(child_pred))
                        } else {
                            Ok(ReadVisibility::Complete(child_pred))
                        };
                    }
                    if scope.callback_only_child_policy {
                        return Ok(ReadVisibility::CallbackOnly);
                    }
                    let tenant = ReadPredicate::column::<Backend, ObservationRecord>(
                        "tenant_id",
                        ReadPredicateOp::Eq,
                        SqlValue::String(scope.tenant_id.clone()),
                    )?;
                    if scope.prefilter_child_policy {
                        return Ok(ReadVisibility::Prefilter(tenant));
                    }
                    let visible = ReadPredicate::column::<Backend, ObservationRecord>(
                        "visible",
                        ReadPredicateOp::Eq,
                        SqlValue::Bool(true),
                    )?;
                    Ok(ReadVisibility::Complete(tenant.and(visible)?))
                }
                _ => Ok(ReadVisibility::Unrestricted),
            }
        })
    }

    fn relation_read_predicate<'a>(
        &'a self,
        _authority: PolicyAuthority<'a>,
        ctx: Option<&'a Context<'_>>,
        _db: &'a Database<Backend>,
        scope: RelationReadScope,
    ) -> BoxFuture<'a, async_graphql::Result<Option<ReadPredicate>>> {
        Box::pin(async move {
            self.state
                .relation_hook_calls
                .fetch_add(1, Ordering::SeqCst);
            if scope.parent_entity() != "PolicyHead"
                || scope.relation_rust_name() != "current_observations"
                || scope.target_entity() != "ObservationRecord"
            {
                return Ok(None);
            }
            if scope.relation_name() == f("currentObservations") {
                self.state
                    .saw_expected_relation_graphql_name
                    .store(true, Ordering::SeqCst);
            }
            let Some(ctx) = ctx else {
                return Err(OrmPublicError::unauthenticated().into_graphql_error());
            };
            let Some(req) = ctx.data_opt::<RequestScope>() else {
                return Err(OrmPublicError::unauthenticated().into_graphql_error());
            };
            if req.force_hook_error {
                return Err(Error::new(
                    "internal secret key tenant-a/pol-1 hidden_count=42 must never leak",
                ));
            }
            if req.force_wrong_entity_predicate {
                let wrong = ReadPredicate::column::<Backend, PolicyHead>(
                    "tenant_id",
                    ReadPredicateOp::Eq,
                    SqlValue::String(req.tenant_id.clone()),
                )?;
                return Ok(Some(wrong));
            }
            if req.force_over_budget_predicate {
                let mut pred = ReadPredicate::column::<Backend, ObservationRecord>(
                    "tenant_id",
                    ReadPredicateOp::Eq,
                    SqlValue::String(req.tenant_id.clone()),
                )?;
                for _ in 0..=READ_PREDICATE_MAX_RELATION_NESTING {
                    pred = ReadPredicate::related::<Backend, ObservationRecord, ObservationRecord>(
                        &[("id", "id")],
                        pred,
                    )?;
                }
                return Ok(Some(pred));
            }
            if req.force_combined_budget_overflow {
                let half_plus_one = READ_PREDICATE_MAX_RELATIONS / 2 + 1;
                let hook_pred =
                    build_within_budget_related_conjunction(&req.tenant_id, half_plus_one)?;
                self.state
                    .hook_returned_ok_predicate_calls
                    .fetch_add(1, Ordering::SeqCst);
                return Ok(Some(hook_pred));
            }

            // Fact 1: selected active source head (tenant, policy, selected_revision, head_version)
            let head_pred = ReadPredicate::column::<Backend, PolicyHead>(
                "tenant_id",
                ReadPredicateOp::Eq,
                SqlValue::String(req.tenant_id.clone()),
            )?
            .and(ReadPredicate::column::<Backend, PolicyHead>(
                "active",
                ReadPredicateOp::Eq,
                SqlValue::Bool(true),
            )?)?;
            let source_fact = ReadPredicate::related::<Backend, ObservationRecord, PolicyHead>(
                &[
                    ("tenant_id", "tenant_id"),
                    ("policy_id", "policy_id"),
                    ("policy_revision", "selected_revision"),
                    ("head_version", "head_version"),
                ],
                head_pred,
            )?;

            // Fact 2: authorized endpoint/node current inventory generation + observed_epoch
            let mut inv_pred = ReadPredicate::column::<Backend, InventoryState>(
                "tenant_id",
                ReadPredicateOp::Eq,
                SqlValue::String(req.tenant_id.clone()),
            )?
            .and(ReadPredicate::column::<Backend, InventoryState>(
                "authorized_owner",
                ReadPredicateOp::Eq,
                SqlValue::String(req.authorized_owner.clone()),
            )?)?;
            if let Some(pinned_gen) = req.pinned_generation {
                inv_pred = inv_pred.and(ReadPredicate::column::<Backend, InventoryState>(
                    "current_generation",
                    ReadPredicateOp::Eq,
                    SqlValue::Int(i64::from(pinned_gen)),
                )?)?;
            }
            let inventory_fact =
                ReadPredicate::related::<Backend, ObservationRecord, InventoryState>(
                    &[
                        ("tenant_id", "tenant_id"),
                        ("node_id", "node_id"),
                        ("generation", "current_generation"),
                        ("observed_epoch", "observed_epoch"),
                    ],
                    inv_pred,
                )?;

            Ok(Some(source_fact.and(inventory_fact)?))
        })
    }

    fn can_read_row<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        _db: &'a Database<Backend>,
        entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            self.state.can_read_row_calls.fetch_add(1, Ordering::SeqCst);
            let Some(ctx) = ctx else {
                return Ok(true);
            };
            let Some(scope) = ctx.data_opt::<RequestScope>() else {
                return Err(OrmPublicError::unauthenticated().into_graphql_error());
            };
            if entity_name == "ObservationRecord"
                && let Some(obs) = row.downcast_ref::<ObservationRecord>()
            {
                return Ok(obs.tenant_id == scope.tenant_id && obs.visible);
            }
            Ok(true)
        })
    }

    fn can_write_row<'a>(
        &'a self,
        _ctx: Option<&'a Context<'_>>,
        _db: &'a Database<Backend>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
        _row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

async fn setup_fixture() -> (Database<Backend>, Arc<ScopedAuthState>) {
    let policy = ScopedAuthPolicy::default();
    let state = policy.state.clone();
    let pool = graphql_orm::sqlx::SqlitePool::connect("sqlite::memory:")
        .await
        .expect("connect sqlite memory");
    let mut db = Database::<Backend>::new(pool)
        .with_authorized_scan_config(AuthorizedScanConfig::new([0x42; 32], 8, 128));
    db.set_entity_policy(policy.clone());
    db.set_field_policy(policy.clone());
    db.set_row_policy(policy);

    let statements = [
        "CREATE TABLE rel_scope_policy_heads (
            tenant_id TEXT NOT NULL,
            policy_id TEXT NOT NULL,
            selected_revision INTEGER NOT NULL,
            head_version INTEGER NOT NULL,
            active BOOLEAN NOT NULL,
            PRIMARY KEY (tenant_id, policy_id)
        )",
        "CREATE TABLE rel_scope_inventory_states (
            tenant_id TEXT NOT NULL,
            node_id TEXT NOT NULL,
            current_generation INTEGER NOT NULL,
            observed_epoch BIGINT NOT NULL,
            authorized_owner TEXT NOT NULL,
            PRIMARY KEY (tenant_id, node_id)
        )",
        "CREATE TABLE rel_scope_observations (
            id TEXT PRIMARY KEY,
            tenant_id TEXT NOT NULL,
            policy_id TEXT NOT NULL,
            policy_revision INTEGER NOT NULL,
            head_version INTEGER NOT NULL,
            node_id TEXT NOT NULL,
            generation INTEGER NOT NULL,
            observed_epoch BIGINT NOT NULL,
            rank INTEGER NOT NULL,
            status TEXT NOT NULL,
            visible BOOLEAN NOT NULL
        )",
    ];
    for sql in statements {
        graphql_orm::sqlx::query(sql)
            .execute(db.pool())
            .await
            .expect("create table");
    }

    // Seed parents:
    // tenant-a / pol-1: active head rev=2, head_version=20
    // tenant-a / pol-2: active head rev=1, head_version=10
    // tenant-b / pol-1: colliding policy_id in another tenant, rev=2, head_version=20
    for (tenant, policy_id, rev, hv, active) in [
        ("tenant-a", "pol-1", 2_i32, 20_i32, true),
        ("tenant-a", "pol-2", 1_i32, 10_i32, true),
        ("tenant-b", "pol-1", 2_i32, 20_i32, true),
    ] {
        graphql_orm::sqlx::query(
            "INSERT INTO rel_scope_policy_heads
             (tenant_id, policy_id, selected_revision, head_version, active)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(tenant)
        .bind(policy_id)
        .bind(rev)
        .bind(hv)
        .bind(active)
        .execute(db.pool())
        .await
        .expect("insert policy head");
    }

    // Seed inventory states:
    // tenant-a / node-1: gen=5, epoch=500, owner=owner-alpha
    // tenant-a / node-2: gen=7, epoch=700, owner=owner-alpha
    // tenant-a / node-denied: gen=5, epoch=500, owner=owner-other (denied to owner-alpha!)
    // tenant-b / node-1: gen=5, epoch=500, owner=owner-alpha (colliding node_id in tenant-b)
    for (tenant, node, generation, epoch, owner) in [
        ("tenant-a", "node-1", 5_i32, 500_i64, "owner-alpha"),
        ("tenant-a", "node-2", 7_i32, 700_i64, "owner-alpha"),
        ("tenant-a", "node-denied", 5_i32, 500_i64, "owner-other"),
        ("tenant-b", "node-1", 5_i32, 500_i64, "owner-alpha"),
    ] {
        graphql_orm::sqlx::query(
            "INSERT INTO rel_scope_inventory_states
             (tenant_id, node_id, current_generation, observed_epoch, authorized_owner)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(tenant)
        .bind(node)
        .bind(generation)
        .bind(epoch)
        .bind(owner)
        .execute(db.pool())
        .await
        .expect("insert inventory state");
    }

    // Seed observations covering all 4 correlated states + ties + hidden + cross-tenant + denied owner:
    let rows = [
        // tenant-a / pol-1:
        // State 1 (matching source + matching generation + matching epoch), 3 rows with tied ranks (rank=10,10,20)
        (
            "obs-a1-match-1",
            "tenant-a",
            "pol-1",
            2,
            20,
            "node-1",
            5,
            500,
            10,
            "pass",
            true,
        ),
        (
            "obs-a1-match-2",
            "tenant-a",
            "pol-1",
            2,
            20,
            "node-2",
            7,
            700,
            10,
            "warn",
            true,
        ),
        (
            "obs-a1-match-3",
            "tenant-a",
            "pol-1",
            2,
            20,
            "node-1",
            5,
            500,
            20,
            "pass",
            true,
        ),
        // State 1 but child RowPolicy visible=false (must remain hidden on BOTH current and historical!)
        (
            "obs-a1-hidden",
            "tenant-a",
            "pol-1",
            2,
            20,
            "node-1",
            5,
            500,
            5,
            "pass",
            false,
        ),
        // State 1 but inventory owner is owner-other (denied to owner-alpha; visible on historical!)
        (
            "obs-a1-owner-denied",
            "tenant-a",
            "pol-1",
            2,
            20,
            "node-denied",
            5,
            500,
            8,
            "pass",
            true,
        ),
        // State 2a: matching source + stale generation
        (
            "obs-a1-stale-gen",
            "tenant-a",
            "pol-1",
            2,
            20,
            "node-1",
            4,
            400,
            15,
            "pass",
            true,
        ),
        // State 2b: matching source + matching generation + stale observed_epoch
        (
            "obs-a1-stale-epoch",
            "tenant-a",
            "pol-1",
            2,
            20,
            "node-1",
            5,
            499,
            16,
            "pass",
            true,
        ),
        // State 3a: stale policy_revision + matching generation
        (
            "obs-a1-stale-rev",
            "tenant-a",
            "pol-1",
            1,
            20,
            "node-1",
            5,
            500,
            17,
            "pass",
            true,
        ),
        // State 3b: matching policy_revision + superseded head_version + matching generation
        (
            "obs-a1-stale-hv",
            "tenant-a",
            "pol-1",
            2,
            19,
            "node-1",
            5,
            500,
            18,
            "pass",
            true,
        ),
        // State 4: both stale
        (
            "obs-a1-both-stale",
            "tenant-a",
            "pol-1",
            1,
            10,
            "node-1",
            3,
            300,
            19,
            "fail",
            true,
        ),
        // Future generation row (gen=6, epoch=600) for generation-switch test
        (
            "obs-a1-next-gen",
            "tenant-a",
            "pol-1",
            2,
            20,
            "node-1",
            6,
            600,
            1,
            "pass",
            true,
        ),
        // tenant-a / pol-2: 1 matching, 1 stale
        (
            "obs-a2-match-1",
            "tenant-a",
            "pol-2",
            1,
            10,
            "node-2",
            7,
            700,
            10,
            "pass",
            true,
        ),
        (
            "obs-a2-stale",
            "tenant-a",
            "pol-2",
            1,
            10,
            "node-2",
            6,
            600,
            11,
            "pass",
            true,
        ),
        // tenant-b / pol-1: colliding keys in tenant-b (must NEVER appear for tenant-a)
        (
            "obs-b1-match-1",
            "tenant-b",
            "pol-1",
            2,
            20,
            "node-1",
            5,
            500,
            1,
            "pass",
            true,
        ),
    ];

    for (id, tenant, pol, rev, hv, node, generation, epoch, rank, status, visible) in rows {
        graphql_orm::sqlx::query(
            "INSERT INTO rel_scope_observations
             (id, tenant_id, policy_id, policy_revision, head_version, node_id, generation, observed_epoch, rank, status, visible)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(tenant)
        .bind(pol)
        .bind(rev)
        .bind(hv)
        .bind(node)
        .bind(generation)
        .bind(epoch)
        .bind(rank)
        .bind(status)
        .bind(visible)
        .execute(db.pool())
        .await
        .expect("insert observation");
    }

    (db, state)
}

fn build_unbatched_schema(db: Database<Backend>) -> AppSchema {
    Schema::build(
        QueryRoot::default(),
        MutationRoot::default(),
        SubscriptionRoot::default(),
    )
    .extension(graphql_orm::graphql::input_validation::GeneratedInputValidation)
    .data(db)
    .finish()
}

fn build_cached_loader_schema(db: Database<Backend>) -> AppSchema {
    Schema::build(
        QueryRoot::default(),
        MutationRoot::default(),
        SubscriptionRoot::default(),
    )
    .extension(graphql_orm::graphql::input_validation::GeneratedInputValidation)
    .data(DataLoader::with_cache(
        RelationLoader::<ObservationRecord, Backend>::__generated(db.clone()),
        tokio::spawn,
        HashMapCache::default(),
    ))
    .data(db)
    .finish()
}

async fn execute_json(schema: &AppSchema, query: &str, scope: Option<RequestScope>) -> Value {
    let mut request = Request::new(query);
    if let Some(scope) = scope {
        request = request.data(scope);
    }
    let response = schema.execute(request).await;
    assert!(
        response.errors.is_empty(),
        "unexpected GraphQL errors: {:?}",
        response.errors
    );
    serde_json::to_value(response.data).expect("serialize graphql data")
}

fn edge_ids(connection: &Value) -> Vec<String> {
    connection[f("edges")]
        .as_array()
        .expect("edges array")
        .iter()
        .map(|edge| {
            edge[f("node")][f("id")]
                .as_str()
                .expect("node id")
                .to_owned()
        })
        .collect()
}

#[tokio::test]
async fn relation_scoped_predicate_intersects_four_states_without_altering_history_or_roots() {
    let _guard = QUERY_COUNT_LOCK.lock().await;
    let (db, policy) = setup_fixture().await;
    let batched = schema_builder(db.clone()).finish();
    let unbatched = build_unbatched_schema(db.clone());
    let scope = RequestScope::for_tenant("tenant-a", "owner-alpha");

    let query = format!(
        r#"{{
            heads: {heads} {{
                {edges} {{
                    {node} {{
                        {policy_id}
                        current: {current} {{
                            {edges} {{ {node} {{ {id} }} }}
                            {page_info} {{ {total_count} }}
                        }}
                        historical: {all} {{
                            {edges} {{ {node} {{ {id} }} }}
                            {page_info} {{ {total_count} }}
                        }}
                    }}
                }}
            }}
            rootObs: {obs_root} {{
                {edges} {{ {node} {{ {id} }} }}
                {page_info} {{ {total_count} }}
            }}
        }}"#,
        heads = r("policyHeads"),
        edges = f("edges"),
        node = f("node"),
        policy_id = f("policyId"),
        current = f("currentObservations"),
        all = f("allObservations"),
        id = f("id"),
        page_info = f("pageInfo"),
        total_count = f("totalCount"),
        obs_root = r("observationRecords"),
    );

    for (label, schema) in [("batched", &batched), ("unbatched", &unbatched)] {
        let data = execute_json(schema, &query, Some(scope.clone())).await;
        let heads = data["heads"][f("edges")].as_array().unwrap();
        assert_eq!(heads.len(), 2, "{label}: only tenant-a heads visible");

        let pol1 = &heads[0][f("node")];
        assert_eq!(pol1[f("policyId")], json!("pol-1"));
        assert_eq!(
            edge_ids(&pol1["current"]),
            vec!["obs-a1-match-1", "obs-a1-match-2", "obs-a1-match-3"],
            "{label}: currentObservations must return ONLY the intersection"
        );
        assert_eq!(
            pol1["current"][f("pageInfo")][f("totalCount")],
            json!(3),
            "{label}: scoped totalCount"
        );

        // Historical relation retains all 10 visible tenant-a/pol-1 rows (excluding only visible=false).
        let hist_ids = edge_ids(&pol1["historical"]);
        assert_eq!(hist_ids.len(), 10, "{label}: historical relation unchanged");
        assert!(hist_ids.contains(&"obs-a1-stale-gen".to_owned()));
        assert!(hist_ids.contains(&"obs-a1-stale-epoch".to_owned()));
        assert!(hist_ids.contains(&"obs-a1-stale-rev".to_owned()));
        assert!(hist_ids.contains(&"obs-a1-stale-hv".to_owned()));
        assert!(hist_ids.contains(&"obs-a1-both-stale".to_owned()));
        assert!(hist_ids.contains(&"obs-a1-owner-denied".to_owned()));
        assert!(!hist_ids.contains(&"obs-a1-hidden".to_owned()));
        assert_eq!(
            pol1["historical"][f("pageInfo")][f("totalCount")],
            json!(10)
        );

        let pol2 = &heads[1][f("node")];
        assert_eq!(pol2[f("policyId")], json!("pol-2"));
        assert_eq!(edge_ids(&pol2["current"]), vec!["obs-a2-match-1"]);
        assert_eq!(pol2["current"][f("pageInfo")][f("totalCount")], json!(1));
        assert_eq!(
            edge_ids(&pol2["historical"]),
            vec!["obs-a2-match-1", "obs-a2-stale"]
        );

        // Child root query retains all 12 visible tenant-a rows across both policies.
        assert_eq!(
            data["rootObs"][f("pageInfo")][f("totalCount")],
            json!(12),
            "{label}: child root query global RowPolicy must remain unchanged"
        );
    }

    assert!(
        policy
            .saw_expected_relation_graphql_name
            .load(Ordering::SeqCst),
        "RelationReadScope::relation_name must match the active GraphQL naming mode"
    );
}

#[tokio::test]
async fn relation_scoped_predicate_applies_to_relation_filters_and_count_ordering() {
    let _guard = QUERY_COUNT_LOCK.lock().await;
    let (db, _policy) = setup_fixture().await;

    // Seed 3 extra current (matching) observations for pol-2 so that:
    // - pol-1 has MORE total visible observations (10 vs 5)
    // - pol-2 has MORE current (relation-narrowed) observations (4 vs 3)
    // Ordering by currentObservationsCount vs allObservationsCount must therefore
    // return strictly opposite orders!
    for (id, rank) in [
        ("obs-a2-match-2", 12_i32),
        ("obs-a2-match-3", 13_i32),
        ("obs-a2-match-4", 14_i32),
    ] {
        graphql_orm::sqlx::query(
            "INSERT INTO rel_scope_observations
             (id, tenant_id, policy_id, policy_revision, head_version, node_id, generation, observed_epoch, rank, status, visible)
             VALUES (?, 'tenant-a', 'pol-2', 1, 10, 'node-2', 7, 700, ?, 'pass', 1)",
        )
        .bind(id)
        .bind(rank)
        .execute(db.pool())
        .await
        .expect("insert extra pol-2 current observation");
    }

    let schema = schema_builder(db).finish();
    let scope = RequestScope::for_tenant("tenant-a", "owner-alpha");

    // Filter parents where currentObservations has status == "fail":
    // pol-1 has obs-a1-both-stale with status="fail", but NOT in currentObservations!
    let filter_query = format!(
        r#"{{
            byCurrentFail: {heads}({where_arg}: {{ {current}: [{{ {status}: {{ {eq}: "fail" }} }}] }}) {{
                {edges} {{ {node} {{ {policy_id} }} }}
            }}
            byAllFail: {heads}({where_arg}: {{ {all}: [{{ {status}: {{ {eq}: "fail" }} }}] }}) {{
                {edges} {{ {node} {{ {policy_id} }} }}
            }}
            orderedByCurrentDesc: {heads}({order_arg}: {{ currentObservationsCount: DESC }}) {{
                {edges} {{ {node} {{ {policy_id} }} }}
            }}
            orderedByCurrentAsc: {heads}({order_arg}: {{ currentObservationsCount: ASC }}) {{
                {edges} {{ {node} {{ {policy_id} }} }}
            }}
            orderedByAllDesc: {heads}({order_arg}: {{ allObservationsCount: DESC }}) {{
                {edges} {{ {node} {{ {policy_id} }} }}
            }}
            orderedByAllAsc: {heads}({order_arg}: {{ allObservationsCount: ASC }}) {{
                {edges} {{ {node} {{ {policy_id} }} }}
            }}
        }}"#,
        heads = r("policyHeads"),
        where_arg = a("where"),
        order_arg = a("orderBy"),
        current = f("currentObservations"),
        all = f("allObservations"),
        status = f("status"),
        eq = f("eq"),
        edges = f("edges"),
        node = f("node"),
        policy_id = f("policyId"),
    );

    let data = execute_json(&schema, &filter_query, Some(scope)).await;
    assert_eq!(
        data["byCurrentFail"][f("edges")].as_array().unwrap().len(),
        0,
        "stale 'fail' observation must not match currentObservations relation filter"
    );
    assert_eq!(
        data["byAllFail"][f("edges")].as_array().unwrap().len(),
        1,
        "historical allObservations relation filter must still see retained 'fail' row"
    );
    let extract_policy_ids = |field: &str| -> Vec<&str> {
        data[field][f("edges")]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e[f("node")][f("policyId")].as_str().unwrap())
            .collect()
    };
    let current_desc = extract_policy_ids("orderedByCurrentDesc");
    let current_asc = extract_policy_ids("orderedByCurrentAsc");
    let all_desc = extract_policy_ids("orderedByAllDesc");
    let all_asc = extract_policy_ids("orderedByAllAsc");

    // pol-2 has 4 current observations vs pol-1's 3 current observations:
    assert_eq!(current_desc, vec!["pol-2", "pol-1"]);
    assert_eq!(current_asc, vec!["pol-1", "pol-2"]);
    // pol-1 has 10 total visible observations vs pol-2's 5 total visible observations:
    assert_eq!(all_desc, vec!["pol-1", "pol-2"]);
    assert_eq!(all_asc, vec!["pol-2", "pol-1"]);
    assert_ne!(current_desc, all_desc);
    assert_ne!(current_asc, all_asc);
}

#[tokio::test]
async fn paging_tied_ordering_count_only_aliases_and_boolean_filters_match_batched_and_unbatched() {
    let _guard = QUERY_COUNT_LOCK.lock().await;
    let (db, _policy) = setup_fixture().await;
    let batched = schema_builder(db.clone()).finish();
    let unbatched = build_unbatched_schema(db);
    let scope = RequestScope::for_tenant("tenant-a", "owner-alpha");

    // 1-row pages across all 3 pages with explicit tied rank ASC ordering,
    // count-only alias, and caller OR/NOT filter attempting to bypass server predicate.
    let build_query = |offset: i32| {
        format!(
            r#"{{
                {heads}({where_arg}: {{ {policy_id}: {{ {eq}: "pol-1" }} }}) {{
                    {edges} {{
                        {node} {{
                            paged: {current}(
                                {order_arg}: {{ {rank}: ASC }}
                                {page_arg}: {{ {limit}: 1, {offset_arg}: {offset} }}
                            ) {{
                                {edges} {{ {node} {{ {id} {rank} }} }}
                                {page_info} {{ {total_count} {has_next} {has_prev} }}
                            }}
                            countOnly: {current} {{
                                {page_info} {{ {total_count} }}
                            }}
                            callerOrNot: {current}(
                                {where_arg}: {{
                                    {or_op}: [
                                        {{ {status}: {{ {eq}: "fail" }} }},
                                        {{ {not_op}: {{ {status}: {{ {eq}: "nonexistent" }} }} }}
                                    ]
                                }}
                                {order_arg}: {{ {rank}: ASC }}
                            ) {{
                                {edges} {{ {node} {{ {id} }} }}
                                {page_info} {{ {total_count} }}
                            }}
                            callerAnd: {current}(
                                {where_arg}: {{
                                    {and_op}: [
                                        {{ {status}: {{ {eq}: "pass" }} }},
                                        {{ {rank}: {{ {gte}: 10 }} }}
                                    ]
                                }}
                            ) {{
                                {edges} {{ {node} {{ {id} }} }}
                                {page_info} {{ {total_count} }}
                            }}
                        }}
                    }}
                }}
            }}"#,
            heads = r("policyHeads"),
            where_arg = a("where"),
            order_arg = a("orderBy"),
            page_arg = a("page"),
            policy_id = f("policyId"),
            eq = f("eq"),
            gte = f("gte"),
            edges = f("edges"),
            node = f("node"),
            current = f("currentObservations"),
            rank = f("rank"),
            limit = f("limit"),
            offset_arg = f("offset"),
            id = f("id"),
            page_info = f("pageInfo"),
            total_count = f("totalCount"),
            has_next = f("hasNextPage"),
            has_prev = f("hasPreviousPage"),
            or_op = f("or"),
            not_op = f("not"),
            and_op = f("and"),
            status = f("status"),
        )
    };

    let expected_pages = [
        (0, vec!["obs-a1-match-1"], true, false),
        (1, vec!["obs-a1-match-2"], true, true),
        (2, vec!["obs-a1-match-3"], false, true),
    ];

    for (offset, expected_ids, has_next, has_prev) in expected_pages {
        let query = build_query(offset);
        let batched_data = execute_json(&batched, &query, Some(scope.clone())).await;
        let unbatched_data = execute_json(&unbatched, &query, Some(scope.clone())).await;
        assert_eq!(
            batched_data, unbatched_data,
            "offset={offset}: batched and unbatched responses must be identical"
        );

        let head = &batched_data[r("policyHeads")][f("edges")][0][f("node")];
        assert_eq!(edge_ids(&head["paged"]), expected_ids);
        assert_eq!(head["paged"][f("pageInfo")][f("totalCount")], json!(3));
        assert_eq!(
            head["paged"][f("pageInfo")][f("hasNextPage")],
            json!(has_next)
        );
        assert_eq!(
            head["paged"][f("pageInfo")][f("hasPreviousPage")],
            json!(has_prev)
        );
        assert_eq!(head["countOnly"][f("pageInfo")][f("totalCount")], json!(3));

        // Caller OR/NOT must NEVER bypass the server relation predicate!
        assert_eq!(
            edge_ids(&head["callerOrNot"]),
            vec!["obs-a1-match-1", "obs-a1-match-2", "obs-a1-match-3"]
        );
        assert_eq!(
            head["callerOrNot"][f("pageInfo")][f("totalCount")],
            json!(3)
        );

        // Caller AND narrows within the already-scoped intersection.
        assert_eq!(
            edge_ids(&head["callerAnd"]),
            vec!["obs-a1-match-1", "obs-a1-match-3"]
        );
        assert_eq!(head["callerAnd"][f("pageInfo")][f("totalCount")], json!(2));
    }
}

#[tokio::test]
async fn changed_generation_and_tenant_switches_never_reuse_stale_dataloader_cache() {
    let _guard = QUERY_COUNT_LOCK.lock().await;
    let (db, _policy) = setup_fixture().await;
    let schema = schema_builder(db.clone()).finish();
    let cached_schema = build_cached_loader_schema(db.clone());

    let query = format!(
        r#"{{
            {heads}({where_arg}: {{ {policy_id}: {{ {eq}: "pol-1" }} }}) {{
                {edges} {{
                    {node} {{
                        {tenant_id}
                        {current} {{
                            {edges} {{ {node} {{ {id} }} }}
                            {page_info} {{ {total_count} }}
                        }}
                    }}
                }}
            }}
        }}"#,
        heads = r("policyHeads"),
        where_arg = a("where"),
        policy_id = f("policyId"),
        eq = f("eq"),
        edges = f("edges"),
        node = f("node"),
        tenant_id = f("tenantId"),
        current = f("currentObservations"),
        id = f("id"),
        page_info = f("pageInfo"),
        total_count = f("totalCount"),
    );

    // 1. On the standard AppSchema: request 1 sees generation 5 on node-1.
    let scope_a = RequestScope::for_tenant("tenant-a", "owner-alpha");
    let first = execute_json(&schema, &query, Some(scope_a.clone())).await;
    assert_eq!(
        edge_ids(&first[r("policyHeads")][f("edges")][0][f("node")][f("currentObservations")]),
        vec!["obs-a1-match-1", "obs-a1-match-2", "obs-a1-match-3"]
    );

    // Advance node-1's current inventory generation from 5/500 to 6/600 between requests.
    graphql_orm::sqlx::query(
        "UPDATE rel_scope_inventory_states
         SET current_generation = 6, observed_epoch = 600
         WHERE tenant_id = 'tenant-a' AND node_id = 'node-1'",
    )
    .execute(db.pool())
    .await
    .expect("advance generation");

    // Request 2 on the SAME AppSchema immediately reflects generation 6!
    let second = execute_json(&schema, &query, Some(scope_a.clone())).await;
    assert_eq!(
        edge_ids(&second[r("policyHeads")][f("edges")][0][f("node")][f("currentObservations")]),
        vec!["obs-a1-next-gen", "obs-a1-match-2"]
    );

    // 2. Even on a schema with HashMapCache enabled on RelationLoader:
    //    different pinned_generation or different tenant_id produces distinct
    //    cache keys and NEVER returns stale cached batches!
    let mut pinned_gen_6 = RequestScope::for_tenant("tenant-a", "owner-alpha");
    pinned_gen_6.pinned_generation = Some(6);
    let cached_gen_6 = execute_json(&cached_schema, &query, Some(pinned_gen_6)).await;
    assert_eq!(
        edge_ids(
            &cached_gen_6[r("policyHeads")][f("edges")][0][f("node")][f("currentObservations")]
        ),
        vec!["obs-a1-next-gen"]
    );

    let mut pinned_gen_7 = RequestScope::for_tenant("tenant-a", "owner-alpha");
    pinned_gen_7.pinned_generation = Some(7);
    let cached_gen_7 = execute_json(&cached_schema, &query, Some(pinned_gen_7)).await;
    assert_eq!(
        edge_ids(
            &cached_gen_7[r("policyHeads")][f("edges")][0][f("node")][f("currentObservations")]
        ),
        vec!["obs-a1-match-2"]
    );

    // Colliding policy_id="pol-1" in tenant-b on the SAME HashMapCache schema:
    let scope_b = RequestScope::for_tenant("tenant-b", "owner-alpha");
    let cached_tenant_b = execute_json(&cached_schema, &query, Some(scope_b)).await;
    let node_b = &cached_tenant_b[r("policyHeads")][f("edges")][0][f("node")];
    assert_eq!(node_b[f("tenantId")], json!("tenant-b"));
    assert_eq!(
        edge_ids(&node_b[f("currentObservations")]),
        vec!["obs-b1-match-1"]
    );
}

#[tokio::test]
async fn callback_only_child_policy_combines_with_relation_predicate_and_still_checks_rows() {
    let _guard = QUERY_COUNT_LOCK.lock().await;
    let (db, policy) = setup_fixture().await;
    let schema = schema_builder(db).finish();
    let mut scope = RequestScope::for_tenant("tenant-a", "owner-alpha");
    scope.callback_only_child_policy = true;

    let query = format!(
        r#"{{
            {heads}({where_arg}: {{ {policy_id}: {{ {eq}: "pol-1" }} }}) {{
                {edges} {{
                    {node} {{
                        {current}({order_arg}: {{ {rank}: ASC }}, {page_arg}: {{ {limit}: 1, {offset_arg}: 0 }}) {{
                            {edges} {{ {node} {{ {id} }} }}
                            {page_info} {{ {total_count} {has_next} }}
                        }}
                    }}
                }}
            }}
        }}"#,
        heads = r("policyHeads"),
        where_arg = a("where"),
        policy_id = f("policyId"),
        eq = f("eq"),
        edges = f("edges"),
        node = f("node"),
        current = f("currentObservations"),
        order_arg = a("orderBy"),
        rank = f("rank"),
        page_arg = a("page"),
        limit = f("limit"),
        offset_arg = f("offset"),
        id = f("id"),
        page_info = f("pageInfo"),
        total_count = f("totalCount"),
        has_next = f("hasNextPage"),
    );

    policy.can_read_row_calls.store(0, Ordering::SeqCst);
    let data = execute_json(&schema, &query, Some(scope)).await;
    let conn = &data[r("policyHeads")][f("edges")][0][f("node")][f("currentObservations")];
    // obs-a1-hidden matches the SQL relation predicate, so can_read_row MUST still veto it!
    assert_eq!(edge_ids(conn), vec!["obs-a1-match-1"]);
    assert_eq!(conn[f("pageInfo")][f("totalCount")], json!(3));
    assert_eq!(conn[f("pageInfo")][f("hasNextPage")], json!(true));
    assert!(
        policy.can_read_row_calls.load(Ordering::SeqCst) >= 4,
        "residual row callbacks must still run on every SQL candidate when child policy is CallbackOnly"
    );
}

#[tokio::test]
async fn fail_closed_denials_errors_and_over_budget_predicates_run_zero_child_sql() {
    let _guard = QUERY_COUNT_LOCK.lock().await;
    let (db, _policy) = setup_fixture().await;
    let schema = schema_builder(db.clone()).finish();

    let query = format!(
        r#"{{
            {heads}({where_arg}: {{ {policy_id}: {{ {eq}: "pol-1" }} }}) {{
                {edges} {{
                    {node} {{
                        {current} {{
                            {edges} {{ {node} {{ {id} }} }}
                            {page_info} {{ {total_count} }}
                        }}
                    }}
                }}
            }}
        }}"#,
        heads = r("policyHeads"),
        where_arg = a("where"),
        policy_id = f("policyId"),
        eq = f("eq"),
        edges = f("edges"),
        node = f("node"),
        current = f("currentObservations"),
        id = f("id"),
        page_info = f("pageInfo"),
        total_count = f("totalCount"),
    );

    // Helper: measure SQL count on a baseline parent-only query (no relation selected)
    let parent_only_query = format!(
        r#"{{
            {heads}({where_arg}: {{ {policy_id}: {{ {eq}: "pol-1" }} }}) {{
                {edges} {{ {node} {{ {policy_id} }} }}
            }}
        }}"#,
        heads = r("policyHeads"),
        where_arg = a("where"),
        policy_id = f("policyId"),
        eq = f("eq"),
        edges = f("edges"),
        node = f("node"),
    );
    reset_query_count();
    let _ = execute_json(
        &schema,
        &parent_only_query,
        Some(RequestScope::for_tenant("tenant-a", "owner-alpha")),
    )
    .await;
    let parent_only_queries = query_count();

    // 1. Missing request context -> UNAUTHENTICATED, zero SQL executed at all.
    reset_query_count();
    let resp = schema.execute(Request::new(&query)).await;
    assert_eq!(query_count(), 0, "missing context runs zero SQL");
    assert!(!resp.errors.is_empty());
    assert_eq!(
        resp.errors[0]
            .extensions
            .as_ref()
            .and_then(|ext| ext.get("code")),
        Some(&async_graphql::Value::String("UNAUTHENTICATED".to_owned()))
    );

    // 2. Parent allowed, child entity denied -> FORBIDDEN, zero child SQL.
    let mut child_denied = RequestScope::for_tenant("tenant-a", "owner-alpha");
    child_denied.deny_child_entity = true;
    reset_query_count();
    let resp = schema
        .execute(Request::new(&query).data(child_denied))
        .await;
    assert_eq!(
        query_count(),
        parent_only_queries,
        "denied child entity must execute zero child SQL"
    );
    assert!(!resp.errors.is_empty());
    assert_eq!(
        resp.errors[0]
            .extensions
            .as_ref()
            .and_then(|ext| ext.get("code")),
        Some(&async_graphql::Value::String("FORBIDDEN".to_owned()))
    );

    // 3. Parent allowed, relation field denied -> FORBIDDEN, zero child SQL.
    let mut field_denied = RequestScope::for_tenant("tenant-a", "owner-alpha");
    field_denied.deny_relation_field = true;
    reset_query_count();
    let resp = schema
        .execute(Request::new(&query).data(field_denied))
        .await;
    assert_eq!(
        query_count(),
        parent_only_queries,
        "denied relation field must execute zero child SQL"
    );
    assert!(!resp.errors.is_empty());
    assert_eq!(
        resp.errors[0]
            .extensions
            .as_ref()
            .and_then(|ext| ext.get("code")),
        Some(&async_graphql::Value::String("FORBIDDEN".to_owned()))
    );

    // 4. Hook returns an error containing sensitive details -> sanitized FORBIDDEN, zero leaked text, zero child SQL.
    let mut hook_err = RequestScope::for_tenant("tenant-a", "owner-alpha");
    hook_err.force_hook_error = true;
    reset_query_count();
    let resp = schema.execute(Request::new(&query).data(hook_err)).await;
    assert_eq!(
        query_count(),
        parent_only_queries,
        "hook error must execute zero child SQL"
    );
    assert!(!resp.errors.is_empty());
    let err_text = format!("{:?}", resp.errors[0]);
    assert!(
        !err_text.contains("secret")
            && !err_text.contains("hidden_count")
            && !err_text.contains("pol-1"),
        "sanitized relation error must disclose zero hidden keys or counts: {err_text}"
    );
    assert_eq!(
        resp.errors[0]
            .extensions
            .as_ref()
            .and_then(|ext| ext.get("code")),
        Some(&async_graphql::Value::String("FORBIDDEN".to_owned()))
    );

    // 5. Wrong-entity ReadPredicate returned by hook -> AUTHORIZATION_MISCONFIGURED, zero child SQL.
    let mut wrong_entity = RequestScope::for_tenant("tenant-a", "owner-alpha");
    wrong_entity.force_wrong_entity_predicate = true;
    reset_query_count();
    let resp = schema
        .execute(Request::new(&query).data(wrong_entity))
        .await;
    assert_eq!(
        query_count(),
        parent_only_queries,
        "wrong-entity predicate must execute zero child SQL"
    );
    assert!(!resp.errors.is_empty());
    assert_eq!(
        resp.errors[0]
            .extensions
            .as_ref()
            .and_then(|ext| ext.get("code")),
        Some(&async_graphql::Value::String(
            "AUTHORIZATION_MISCONFIGURED".to_owned()
        ))
    );

    // 6. Over-budget correlated ReadPredicate -> AUTHORIZATION_MISCONFIGURED, zero child SQL.
    let mut over_budget = RequestScope::for_tenant("tenant-a", "owner-alpha");
    over_budget.force_over_budget_predicate = true;
    reset_query_count();
    let resp = schema.execute(Request::new(&query).data(over_budget)).await;
    assert_eq!(
        query_count(),
        parent_only_queries,
        "over-budget predicate must execute zero child SQL"
    );
    assert!(!resp.errors.is_empty());
    assert_eq!(
        resp.errors[0]
            .extensions
            .as_ref()
            .and_then(|ext| ext.get("code")),
        Some(&async_graphql::Value::String(
            "AUTHORIZATION_MISCONFIGURED".to_owned()
        ))
    );

    // 7. Child allowed, owner denied -> returns 0 observations and 0 totalCount (no oracle).
    let denied_owner = RequestScope::for_tenant("tenant-a", "owner-unknown");
    let data = execute_json(&schema, &query, Some(denied_owner)).await;
    let conn = &data[r("policyHeads")][f("edges")][0][f("node")][f("currentObservations")];
    assert!(edge_ids(conn).is_empty());
    assert_eq!(conn[f("pageInfo")][f("totalCount")], json!(0));
}

#[tokio::test]
async fn prefilter_child_policy_narrows_with_relation_predicate_and_keeps_residual_checks() {
    let _guard = QUERY_COUNT_LOCK.lock().await;
    let (db, policy) = setup_fixture().await;
    let schema = schema_builder(db).finish();
    let mut scope = RequestScope::for_tenant("tenant-a", "owner-alpha");
    scope.prefilter_child_policy = true;

    let query = format!(
        r#"{{
            {heads}({where_arg}: {{ {policy_id}: {{ {eq}: "pol-1" }} }}) {{
                {edges} {{
                    {node} {{
                        {current}({order_arg}: {{ {rank}: ASC }}, {page_arg}: {{ {limit}: 1, {offset_arg}: 1 }}) {{
                            {edges} {{ {node} {{ {id} }} }}
                            {page_info} {{ {total_count} {has_next} {has_prev} }}
                        }}
                    }}
                }}
            }}
        }}"#,
        heads = r("policyHeads"),
        where_arg = a("where"),
        policy_id = f("policyId"),
        eq = f("eq"),
        edges = f("edges"),
        node = f("node"),
        current = f("currentObservations"),
        order_arg = a("orderBy"),
        rank = f("rank"),
        page_arg = a("page"),
        limit = f("limit"),
        offset_arg = f("offset"),
        id = f("id"),
        page_info = f("pageInfo"),
        total_count = f("totalCount"),
        has_next = f("hasNextPage"),
        has_prev = f("hasPreviousPage"),
    );

    policy.can_read_row_calls.store(0, Ordering::SeqCst);
    let data = execute_json(&schema, &query, Some(scope)).await;
    let conn = &data[r("policyHeads")][f("edges")][0][f("node")][f("currentObservations")];
    assert_eq!(edge_ids(conn), vec!["obs-a1-match-2"]);
    assert_eq!(conn[f("pageInfo")][f("totalCount")], json!(3));
    assert_eq!(conn[f("pageInfo")][f("hasNextPage")], json!(true));
    assert_eq!(conn[f("pageInfo")][f("hasPreviousPage")], json!(true));
    assert!(
        policy.can_read_row_calls.load(Ordering::SeqCst) >= 4,
        "Prefilter narrowed by relation predicate must still execute can_read_row"
    );
}

#[tokio::test]
async fn concurrent_requests_and_bounded_batching_isolate_predicates_and_bound_sql() {
    let _guard = QUERY_COUNT_LOCK.lock().await;
    let (db, _policy) = setup_fixture().await;
    let schema = schema_builder(db).finish();

    let query_all_heads = format!(
        r#"{{
            {heads} {{
                {edges} {{
                    {node} {{
                        {tenant_id}
                        {policy_id}
                        {current} {{
                            {edges} {{ {node} {{ {id} }} }}
                            {page_info} {{ {total_count} }}
                        }}
                    }}
                }}
            }}
        }}"#,
        heads = r("policyHeads"),
        edges = f("edges"),
        node = f("node"),
        tenant_id = f("tenantId"),
        policy_id = f("policyId"),
        current = f("currentObservations"),
        id = f("id"),
        page_info = f("pageInfo"),
        total_count = f("totalCount"),
    );

    // Bounded statement count: loading 2 parents (pol-1 and pol-2) with currentObservations
    // uses 1 batched child SELECT (not 1 per parent).
    reset_query_count();
    let batched_data = execute_json(
        &schema,
        &query_all_heads,
        Some(RequestScope::for_tenant("tenant-a", "owner-alpha")),
    )
    .await;
    let total_sql = query_count();
    // 1 parent SELECT (edges without parent pageInfo.totalCount) + 1 batched child SELECT = 2
    assert!(
        total_sql <= 3,
        "batched multi-parent scoped relation should execute bounded statements, got {total_sql}"
    );
    assert_eq!(
        batched_data[r("policyHeads")][f("edges")]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Count-only selection across 2 parents executes 1 batched COUNT statement.
    let count_only_query = format!(
        r#"{{
            {heads} {{
                {edges} {{
                    {node} {{
                        {policy_id}
                        {current} {{
                            {page_info} {{ {total_count} }}
                        }}
                    }}
                }}
            }}
        }}"#,
        heads = r("policyHeads"),
        edges = f("edges"),
        node = f("node"),
        policy_id = f("policyId"),
        current = f("currentObservations"),
        page_info = f("pageInfo"),
        total_count = f("totalCount"),
    );
    reset_query_count();
    let count_data = execute_json(
        &schema,
        &count_only_query,
        Some(RequestScope::for_tenant("tenant-a", "owner-alpha")),
    )
    .await;
    let count_sql = query_count();
    assert!(
        count_sql <= 3,
        "count-only batched scoped relation should execute bounded statements, got {count_sql}"
    );
    let edges = count_data[r("policyHeads")][f("edges")].as_array().unwrap();
    assert_eq!(
        edges[0][f("node")][f("currentObservations")][f("pageInfo")][f("totalCount")],
        json!(3)
    );
    assert_eq!(
        edges[1][f("node")][f("currentObservations")][f("pageInfo")][f("totalCount")],
        json!(1)
    );

    // Concurrent requests on the SAME AppSchema with colliding keys across tenants & pinned generations
    // never bleed batches into each other!
    let mut scope_a_gen5 = RequestScope::for_tenant("tenant-a", "owner-alpha");
    scope_a_gen5.pinned_generation = Some(5);
    let mut scope_a_gen7 = RequestScope::for_tenant("tenant-a", "owner-alpha");
    scope_a_gen7.pinned_generation = Some(7);
    let scope_b = RequestScope::for_tenant("tenant-b", "owner-alpha");

    let (res_a5, res_a7, res_b) = tokio::join!(
        execute_json(&schema, &query_all_heads, Some(scope_a_gen5)),
        execute_json(&schema, &query_all_heads, Some(scope_a_gen7)),
        execute_json(&schema, &query_all_heads, Some(scope_b)),
    );

    assert_eq!(
        edge_ids(&res_a5[r("policyHeads")][f("edges")][0][f("node")][f("currentObservations")]),
        vec!["obs-a1-match-1", "obs-a1-match-3"]
    );
    assert_eq!(
        edge_ids(&res_a7[r("policyHeads")][f("edges")][0][f("node")][f("currentObservations")]),
        vec!["obs-a1-match-2"]
    );
    assert_eq!(
        edge_ids(&res_b[r("policyHeads")][f("edges")][0][f("node")][f("currentObservations")]),
        vec!["obs-b1-match-1"]
    );
}

#[tokio::test]
async fn combined_budget_overflow_inside_read_visibility_narrow_fails_closed_before_sql() {
    let _guard = QUERY_COUNT_LOCK.lock().await;
    let (db, policy) = setup_fixture().await;
    let schema = schema_builder(db).finish();

    let parent_only_query = format!(
        r#"{{
            {heads}({where_arg}: {{ {policy_id}: {{ {eq}: "pol-1" }} }}) {{
                {edges} {{ {node} {{ {policy_id} }} }}
            }}
        }}"#,
        heads = r("policyHeads"),
        where_arg = a("where"),
        policy_id = f("policyId"),
        eq = f("eq"),
        edges = f("edges"),
        node = f("node"),
    );
    let relation_query = format!(
        r#"{{
            {heads}({where_arg}: {{ {policy_id}: {{ {eq}: "pol-1" }} }}) {{
                {edges} {{
                    {node} {{
                        {current} {{
                            {edges} {{ {node} {{ {id} }} }}
                            {page_info} {{ {total_count} }}
                        }}
                    }}
                }}
            }}
        }}"#,
        heads = r("policyHeads"),
        where_arg = a("where"),
        policy_id = f("policyId"),
        eq = f("eq"),
        edges = f("edges"),
        node = f("node"),
        current = f("currentObservations"),
        id = f("id"),
        page_info = f("pageInfo"),
        total_count = f("totalCount"),
    );
    let root_obs_query = format!(
        r#"{{
            {obs_root} {{
                {page_info} {{ {total_count} }}
            }}
        }}"#,
        obs_root = r("observationRecords"),
        page_info = f("pageInfo"),
        total_count = f("totalCount"),
    );

    reset_query_count();
    let _ = execute_json(
        &schema,
        &parent_only_query,
        Some(RequestScope::for_tenant("tenant-a", "owner-alpha")),
    )
    .await;
    let parent_only_queries = query_count();

    // 1. Prove the child's own ReadPredicate (READ_PREDICATE_MAX_RELATIONS / 2 + 1 relations)
    //    is within budget on its own: root query succeeds without error.
    let mut overflow_scope = RequestScope::for_tenant("tenant-a", "owner-alpha");
    overflow_scope.force_combined_budget_overflow = true;
    let root_data = execute_json(&schema, &root_obs_query, Some(overflow_scope.clone())).await;
    // All 13 tenant-a rows (including visible=false, since the synthetic child predicate filters only tenant_id).
    assert_eq!(
        root_data[r("observationRecords")][f("pageInfo")][f("totalCount")],
        json!(13),
        "child ReadPredicate must succeed on its own within budget"
    );

    // 2. When combined with the hook's own within-budget ReadPredicate inside
    //    ReadVisibility::narrow (both Complete and Prefilter), the AND exceeds
    //    READ_PREDICATE_MAX_RELATIONS and fails closed BEFORE any child SQL executes.
    for prefilter in [false, true] {
        let mut scope = overflow_scope.clone();
        scope.prefilter_child_policy = prefilter;
        policy
            .hook_returned_ok_predicate_calls
            .store(0, Ordering::SeqCst);
        reset_query_count();
        let resp = schema
            .execute(Request::new(&relation_query).data(scope))
            .await;
        assert_eq!(
            policy
                .hook_returned_ok_predicate_calls
                .load(Ordering::SeqCst),
            1,
            "prefilter={prefilter}: relation_read_predicate must succeed on its own so overflow happens inside ReadVisibility::narrow"
        );
        assert_eq!(
            query_count(),
            parent_only_queries,
            "prefilter={prefilter}: combined-budget overflow in ReadVisibility::narrow must execute zero child SQL"
        );
        assert!(!resp.errors.is_empty());
        assert_eq!(
            resp.errors[0]
                .extensions
                .as_ref()
                .and_then(|ext| ext.get("code")),
            Some(&async_graphql::Value::String(
                "AUTHORIZATION_MISCONFIGURED".to_owned()
            ))
        );
    }
}

#[test]
fn read_visibility_narrow_preserves_residual_checks_and_rejects_mismatched_entities() {
    let obs_pred = ReadPredicate::column::<Backend, ObservationRecord>(
        "visible",
        ReadPredicateOp::Eq,
        SqlValue::Bool(true),
    )
    .expect("valid observation predicate");
    let tenant_pred = ReadPredicate::column::<Backend, ObservationRecord>(
        "tenant_id",
        ReadPredicateOp::Eq,
        SqlValue::String("tenant-a".to_owned()),
    )
    .expect("valid tenant predicate");
    let head_pred = ReadPredicate::column::<Backend, PolicyHead>(
        "active",
        ReadPredicateOp::Eq,
        SqlValue::Bool(true),
    )
    .expect("valid head predicate");

    let from_unrestricted = ReadVisibility::Unrestricted
        .narrow::<ObservationRecord, Backend>(obs_pred.clone())
        .expect("narrow unrestricted");
    assert!(!from_unrestricted.requires_residual_checks());

    let from_complete = ReadVisibility::Complete(tenant_pred.clone())
        .narrow::<ObservationRecord, Backend>(obs_pred.clone())
        .expect("narrow complete");
    assert!(!from_complete.requires_residual_checks());

    let from_prefilter = ReadVisibility::Prefilter(tenant_pred)
        .narrow::<ObservationRecord, Backend>(obs_pred.clone())
        .expect("narrow prefilter");
    assert!(from_prefilter.requires_residual_checks());

    let from_callback = ReadVisibility::CallbackOnly
        .narrow::<ObservationRecord, Backend>(obs_pred)
        .expect("narrow callback only");
    assert!(from_callback.requires_residual_checks());

    let err = ReadVisibility::Unrestricted
        .narrow::<ObservationRecord, Backend>(head_pred)
        .expect_err("wrong entity predicate must be rejected");
    assert_eq!(
        err.extensions.as_ref().and_then(|ext| ext.get("code")),
        Some(&async_graphql::Value::String(
            "AUTHORIZATION_MISCONFIGURED".to_owned()
        ))
    );

    // Combined-budget overflow inside ReadVisibility::narrow: each predicate is
    // within READ_PREDICATE_MAX_RELATIONS alone, but their AND exceeds it.
    let half_plus_one = READ_PREDICATE_MAX_RELATIONS / 2 + 1;
    let half_pred = build_within_budget_related_conjunction("tenant-a", half_plus_one)
        .expect("half-budget predicate must build on its own");
    for base in [
        ReadVisibility::Complete(half_pred.clone()),
        ReadVisibility::Prefilter(half_pred.clone()),
    ] {
        let budget_err = base
            .narrow::<ObservationRecord, Backend>(half_pred.clone())
            .expect_err("combined relation budget overflow must be rejected inside narrow");
        assert_eq!(
            budget_err
                .extensions
                .as_ref()
                .and_then(|ext| ext.get("code")),
            Some(&async_graphql::Value::String(
                "AUTHORIZATION_MISCONFIGURED".to_owned()
            ))
        );
    }
}
