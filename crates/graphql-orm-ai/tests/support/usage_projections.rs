//! Settled usage contract shared by SQLite and the disposable database suites.

use super::projection_fixtures::*;
use agql_auth::AuthPrincipal;
use async_graphql::{Context, EmptyMutation, EmptySubscription, Response, Schema};
use async_trait::async_trait;
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::orm::{
    EntityAccessKind, EntityAccessSurface, EntityPolicy, PaginationConfig, ReadVisibility,
    RowPolicy, SqlValue,
};
use graphql_orm::graphql::pagination::KeysetConnectionInput;
use graphql_orm::prelude::Database;
use graphql_orm_ai::{AiUsageReadAccess::*, *};
use serde_json::{Value, json};
use std::any::Any;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

type Db = Database<AiOrmBackend>;
const QUERY: &str = "{ aiUsageSummaries { createdAt inputTokens cachedInputTokens outputTokens toolUnits imageUnits } }";

fn scope() -> AiScope {
    AiScope::new("project", "usage-shared").with_tenant_id("usage-tenant")
}

struct Grant(Mutex<AiUsageReadAccess>);

#[async_trait]
impl AiUsageAccessPolicy for Grant {
    async fn read_access(&self, _: &AuthPrincipal, target: &AiScope) -> AiUsageReadAccess {
        if *target != scope() {
            return Denied;
        }
        *self.0.lock().unwrap()
    }
}

fn schema(
    db: Db,
    admin: AiAdminProjection,
) -> Schema<AiUsageSummaryQueryRoot, EmptyMutation, EmptySubscription> {
    Schema::build(AiUsageSummaryQueryRoot, EmptyMutation, EmptySubscription)
        .data(db)
        .data(admin)
        .finish()
}

fn denied_code(response: Response, code: &str) {
    assert_eq!(response.data, async_graphql::Value::Null);
    assert_eq!(
        response.errors[0]
            .extensions
            .as_ref()
            .and_then(|ext| ext.get("code")),
        Some(&async_graphql::Value::from(code)),
        "{:?}",
        response.errors
    );
}

fn expected(created: i64) -> Value {
    json!({"createdAt": created, "inputTokens": 50, "cachedInputTokens": 5,
        "outputTokens": 10, "toolUnits": 2, "imageUnits": 1})
}

fn id(n: u128) -> Uuid {
    Uuid::from_u128(0x9000_0000 + n)
}

async fn seed_matrix(db: &Db) {
    let tenant = "usage-tenant";
    let shared = "usage-shared";
    let kind = format!(
        "api_token:{}",
        agql_auth::ApiTokenPrincipalKind::integration().as_str()
    );
    let token = kind.as_str();
    for (n, kind, subject, tenant, project, state, deleted) in [
        (1, "user", "reader", tenant, shared, "active", None),
        (2, "user", "peer", tenant, shared, "archived", None),
        (3, token, "reader", tenant, shared, "active", None),
        (4, "user", "READER", tenant, shared, "active", None),
        (5, "user", "reader", tenant, shared, "active", Some(1)),
        (6, "user", "reader", tenant, shared, "deleting", None),
        (7, "user", "reader", "other", shared, "active", None),
        (8, "user", "reader", tenant, "other", "active", None),
    ] {
        owned_session(db, id(n), kind, subject, tenant, project, state, deleted).await;
    }

    let other_tenant = AiScope::new("project", shared).with_tenant_id("other");
    let other_scope = AiScope::new("project", "other").with_tenant_id(tenant);
    let other_kind = AiScope::new("workspace", shared).with_tenant_id(tenant);
    // Valid rows, then lifecycle, linkage, owner and exact scope mismatches.
    for (created, parent, kind, actor, target) in [
        (50, 1, "user", "reader", scope()),
        (60, 2, "user", "peer", scope()),
        (40, 3, token, "reader", scope()),
        (30, 4, "user", "READER", scope()),
        (70, 5, "user", "reader", scope()),
        (71, 6, "user", "reader", scope()),
        (72, 7, "user", "reader", scope()),
        (73, 8, "user", "reader", scope()),
        (74, 9, "user", "reader", scope()),
        (75, 0, "user", "reader", scope()),
        (76, 2, "user", "reader", scope()),
        (77, 1, "user", "peer", scope()),
        (78, 7, "user", "reader", other_tenant),
        (79, 8, "user", "reader", other_scope),
        (80, 1, "user", "reader", other_kind),
        (81, 1, "user", "reader", AiScope::new("project", shared)),
    ] {
        insert(
            db,
            "graphql_orm_ai_usage_entries",
            &[
                ("id", SqlValue::Uuid(Uuid::new_v4())),
                ("budget_reservation_id", SqlValue::Uuid(Uuid::new_v4())),
                ("scope_kind", SqlValue::String(target.kind)),
                ("scope_id", SqlValue::String(target.id)),
                (
                    "tenant_id",
                    target
                        .tenant_id
                        .map_or(SqlValue::StringNull, SqlValue::String),
                ),
                ("principal_kind", SqlValue::String(kind.into())),
                ("principal_subject", SqlValue::String(actor.into())),
                (
                    "session_id",
                    if parent == 0 {
                        SqlValue::UuidNull
                    } else {
                        SqlValue::Uuid(id(parent))
                    },
                ),
                ("provider_model", SqlValue::String("internal-model".into())),
                ("input_tokens", SqlValue::Int(50)),
                ("cached_input_tokens", SqlValue::Int(5)),
                ("output_tokens", SqlValue::Int(10)),
                ("tool_units", SqlValue::Int(2)),
                ("image_units", SqlValue::Int(1)),
                ("cost_microunits", SqlValue::Int(999_999)),
                ("created_at", SqlValue::Int(created)),
            ],
        )
        .await;
    }
}

pub(super) async fn check(mut db: Db) {
    seed_matrix(&db).await;
    let access = Arc::new(SwitchableAccess::default());
    let base = AiAdminProjection::install(
        &mut db,
        AiProjectionPolicyConfig::new(access.clone()),
        HostEntityPolicy,
        HostRowPolicy,
    )
    .unwrap();
    let user = tenant_principal("reader", "usage-tenant");
    let request =
        |query| as_principal(query, user.clone()).data(base.bind(&user, scope()).unwrap());
    denied_code(
        schema(db.clone(), base.clone())
            .execute(request(QUERY))
            .await,
        "AUTHORIZATION_MISCONFIGURED",
    );
    let grant = Arc::new(Grant(Mutex::new(Denied)));
    let admin = base.clone().with_usage_summaries(grant.clone());
    let list = schema(db.clone(), admin.clone());
    let service = OrmAiUsageService::new(db.clone(), grant.clone());
    check_schema(&list).await;
    denied_code(list.execute(request(QUERY)).await, "FORBIDDEN");
    *grant.0.lock().unwrap() = OwnPrincipal;
    denied_code(
        list.execute(as_principal(QUERY, user.clone())).await,
        "FORBIDDEN",
    );
    let own = ok_json(list.execute(request(QUERY)).await);
    assert_eq!(own["aiUsageSummaries"], json!([expected(50)]));
    check_subset(&service, &user, &own).await;
    for invalid in [
        "{ aiUsageSummaries(first: 0) { createdAt } }",
        "{ aiUsageSummaries(first: 101) { createdAt } }",
    ] {
        denied_code(list.execute(request(invalid)).await, "INVALID_INPUT");
    }
    *grant.0.lock().unwrap() = WholeScope;
    let all = ok_json(list.execute(request(QUERY)).await);
    assert_eq!(
        all["aiUsageSummaries"],
        json!([expected(60), expected(50), expected(40), expected(30)])
    );
    check_subset(&service, &user, &all).await;
    let capped = schema(
        db.clone()
            .with_pagination_config(PaginationConfig {
                max_limit: Some(1),
                ..PaginationConfig::default()
            })
            .with_oversized_page_limit_refusal(true),
        admin,
    );
    assert_eq!(
        ok_json(capped.execute(request(QUERY)).await)["aiUsageSummaries"],
        json!([expected(60)])
    );
    denied_code(
        capped
            .execute(request("{ aiUsageSummaries(first: 2) { createdAt } }"))
            .await,
        "PAGE_LIMIT_EXCEEDED",
    );
    access.denied_sessions.lock().unwrap().insert(id(2));
    assert_eq!(
        ok_json(list.execute(request(QUERY)).await)["aiUsageSummaries"],
        json!([expected(50), expected(40), expected(30)])
    );
    access.denied_scopes.lock().unwrap().insert(scope().id);
    denied_code(list.execute(request(QUERY)).await, "FORBIDDEN");
    access.denied_scopes.lock().unwrap().clear();

    for reduced in [OwnPrincipal, Denied] {
        let sequence = Arc::new(SequenceUsagePolicy::new([WholeScope, reduced]));
        let changed = schema(db.clone(), base.clone().with_usage_summaries(sequence));
        denied_code(changed.execute(request(QUERY)).await, "FORBIDDEN");
    }
    check_backing_access(&db, &user).await;
}

// Each fixture has a unique timestamp. Even a more restrictive projection
// must return only facts available to this principal through the service.
async fn check_subset(service: &OrmAiUsageService, user: &AuthPrincipal, result: &Value) {
    let page = KeysetConnectionInput {
        first: Some(100),
        ..Default::default()
    }
    .validate(50, 100)
    .unwrap();
    let allowed = service
        .usage(user, scope(), AiUsageFilter::default(), page)
        .await
        .unwrap();
    for row in result["aiUsageSummaries"].as_array().unwrap() {
        assert!(
            allowed
                .edges
                .iter()
                .any(|edge| row["createdAt"] == edge.node.created_at)
        );
    }
}

async fn check_schema(list: &Schema<AiUsageSummaryQueryRoot, EmptyMutation, EmptySubscription>) {
    let query = r#"{
        __schema { queryType { fields { name args { name } } } mutationType { name } subscriptionType { name } }
        summary: __type(name: "AiUsageSummary") { fields { name } }
    }"#;
    let data = ok_json(list.execute(query).await);
    assert_eq!(
        data["__schema"]["queryType"]["fields"],
        json!([{"name":gql("aiUsageSummaries"),"args":[{"name":gql("first")}]}])
    );
    assert!(data["__schema"]["mutationType"].is_null());
    assert!(data["__schema"]["subscriptionType"].is_null());
    let mut fields: Vec<_> = data["summary"]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|field| field["name"].as_str().unwrap())
        .collect();
    fields.sort_unstable();
    assert_eq!(
        fields,
        [
            "cachedInputTokens",
            "createdAt",
            "imageUnits",
            "inputTokens",
            "outputTokens",
            "toolUnits"
        ]
        .map(gql)
    );
}

struct SequenceUsagePolicy(Mutex<VecDeque<AiUsageReadAccess>>);

impl SequenceUsagePolicy {
    fn new(steps: impl IntoIterator<Item = AiUsageReadAccess>) -> Self {
        Self(Mutex::new(steps.into_iter().collect()))
    }
}

#[async_trait]
impl AiUsageAccessPolicy for SequenceUsagePolicy {
    async fn read_access(&self, _: &AuthPrincipal, _: &AiScope) -> AiUsageReadAccess {
        self.0
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(AiUsageReadAccess::Denied)
    }
}

struct DenyBackingEntity(&'static str);

impl EntityPolicy<AiOrmBackend> for DenyBackingEntity {
    fn can_access_entity<'a>(
        &'a self,
        _: Option<&'a Context<'_>>,
        _: &'a Db,
        name: &'static str,
        _: Option<&'static str>,
        _: EntityAccessKind,
        _: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        let denied = self.0;
        Box::pin(async move { Ok(!name.ends_with("Summary") && name != denied) })
    }
}

impl RowPolicy<AiOrmBackend> for DenyBackingEntity {
    fn read_visibility<'a>(
        &'a self,
        _: Option<&'a Context<'_>>,
        _: &'a Db,
        name: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        let target = self.0;
        Box::pin(async move {
            if name == target {
                Ok(ReadVisibility::CallbackOnly)
            } else {
                Ok(ReadVisibility::Unrestricted)
            }
        })
    }

    fn can_read_row<'a>(
        &'a self,
        _: Option<&'a Context<'_>>,
        _: &'a Db,
        name: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        _: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        let target = self.0;
        Box::pin(async move { Ok(name != target) })
    }

    fn can_write_row<'a>(
        &'a self,
        _: Option<&'a Context<'_>>,
        _: &'a Db,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        _: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
}

async fn check_backing_access(db: &Db, user: &AuthPrincipal) {
    for entity in ["AiUsageEntryRecord", "AiSessionRecord"] {
        for deny_entity in [true, false] {
            let mut handle = db.clone();
            let config = AiProjectionPolicyConfig::new(Arc::new(SwitchableAccess::default()));
            let admin = if deny_entity {
                AiAdminProjection::install(
                    &mut handle,
                    config,
                    DenyBackingEntity(entity),
                    HostRowPolicy,
                )
            } else {
                AiAdminProjection::install(
                    &mut handle,
                    config,
                    HostEntityPolicy,
                    DenyBackingEntity(entity),
                )
            }
            .unwrap()
            .with_usage_summaries(Arc::new(Grant(Mutex::new(WholeScope))));
            let request =
                as_principal(QUERY, user.clone()).data(admin.bind(user, scope()).unwrap());
            let response = schema(handle, admin).execute(request).await;
            denied_code(response, "FORBIDDEN");
        }
    }
}
