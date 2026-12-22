//! Identical administrative list contract on all three backends.

use super::projection_fixtures::*;
use agql_auth::AuthPrincipal;
use async_graphql::{EmptyMutation, EmptySubscription, MergedObject, Schema};
use async_trait::async_trait;
use graphql_orm::prelude::Database;
use graphql_orm_ai::*;
use std::sync::Arc;

use agql_auth::{AssuranceMatchMode, RecentMfaPolicy, SystemClock};
use async_graphql::{Context, Request, Response};
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::auth::{AccessContext, AuthorizationMode};
use graphql_orm::graphql::orm::{
    EntityAccessKind, EntityAccessSurface, EntityPolicy, FieldPolicy, GraphqlRootFieldNames,
    PaginationConfig, ReadVisibility, RowPolicy, SqlValue,
};
use serde_json::{Value, json};
use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use time::Duration;
use uuid::Uuid;

pub(super) struct Grants(pub(super) u8);

#[async_trait]
impl AiConfigurationAccessPolicy for Grants {
    async fn can_configure(
        &self,
        _: &AuthPrincipal,
        scope: &AiScope,
        action: AiConfigurationAction,
    ) -> bool {
        scope.kind == "project"
            && scope.tenant_id.as_deref() == Some("tenant-a")
            && matches!(
                scope.id.as_str(),
                "shared" | "corrupt" | "entity" | "row" | "policy"
            )
            && match action {
                AiConfigurationAction::ReadBudgetPolicies => self.0 & 1 != 0,
                AiConfigurationAction::ReadProviderProfiles => self.0 & 2 != 0,
                _ => false,
            }
    }
}

fn project() -> AiScope {
    AiScope::new("project", "shared").with_tenant_id("tenant-a")
}

#[derive(MergedObject)]
struct Both(
    AiBudgetPolicySummaryQueryRoot,
    AiProviderProfileSummaryQueryRoot,
);

const BUDGET: &str = "{ aiBudgetPolicySummaries { id } }";
const PROFILE: &str = "{ aiProviderProfileSummaries { id } }";

type Db = Database<AiOrmBackend>;
type Lists = Schema<Both, EmptyMutation, EmptySubscription>;

fn install(db: &mut Db, access: Arc<SwitchableAccess>) -> AiAdminProjection {
    AiAdminProjection::install(
        db,
        AiProjectionPolicyConfig::new(access),
        HostEntityPolicy,
        HostRowPolicy,
    )
    .unwrap()
}

fn enable(
    mut admin: AiAdminProjection,
    mask: u8,
    grants: Arc<dyn AiConfigurationAccessPolicy>,
) -> AiAdminProjection {
    if mask & 1 != 0 {
        admin = admin.with_budget_policies(grants.clone());
    }
    if mask & 2 != 0 {
        admin = admin.with_provider_profiles(grants);
    }
    admin
}

fn schema(db: Db, admin: AiAdminProjection) -> Lists {
    Schema::build(
        Both(
            AiBudgetPolicySummaryQueryRoot,
            AiProviderProfileSummaryQueryRoot,
        ),
        EmptyMutation,
        EmptySubscription,
    )
    .data(db)
    .data(admin)
    .finish()
}

fn denied(response: Response) {
    assert!(
        !response.errors.is_empty(),
        "unexpected success: {:?}",
        response.data
    );
    assert_eq!(response.data, async_graphql::Value::Null);
}

struct Revoke(AtomicBool);

#[async_trait]
impl AiConfigurationAccessPolicy for Revoke {
    async fn can_configure(
        &self,
        _: &AuthPrincipal,
        _: &AiScope,
        _: AiConfigurationAction,
    ) -> bool {
        self.0.swap(false, Ordering::SeqCst)
    }
}

// Expire while the second (release) decision is pending. Both grants
// succeed, so only the post-await principal check can refuse the result.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn admin_expiry_during_release_check() {
    use std::sync::atomic::AtomicUsize;
    use time::OffsetDateTime;

    struct ExpireOnRelease(AtomicUsize);

    #[async_trait]
    impl AiConfigurationAccessPolicy for ExpireOnRelease {
        async fn can_configure(
            &self,
            principal: &AuthPrincipal,
            _: &AiScope,
            _: AiConfigurationAction,
        ) -> bool {
            if self.0.fetch_add(1, Ordering::SeqCst) == 1 {
                let expiry = principal.reference().expires_at.unwrap();
                while let Ok(remaining) = (expiry - OffsetDateTime::now_utc()).try_into() {
                    tokio::time::sleep(remaining).await;
                }
            }
            true
        }
    }

    let mut db = super::migrated_database().await;
    rows(&db, &project(), &ai_scope_key(&project()), 1, 0).await;
    let grants = Arc::new(ExpireOnRelease(AtomicUsize::new(0)));
    let admin = install(&mut db, Arc::new(SwitchableAccess::default()))
        .with_budget_policies(grants.clone());
    let lists = schema(db, admin.clone());
    let AuthPrincipal::User(mut user) = tenant_principal("admin", "tenant-a") else {
        unreachable!()
    };
    user.token_claims.expires_at = Some(OffsetDateTime::now_utc() + Duration::seconds(2));
    let user = AuthPrincipal::User(user);
    let request = as_principal(BUDGET, user.clone()).data(admin.bind(&user, project()).unwrap());
    denied(lists.execute(request).await);
    assert_eq!(grants.0.load(Ordering::SeqCst), 2);
}

struct RevokeAccess(AtomicBool);

#[async_trait]
impl AiAccessPolicy for RevokeAccess {
    async fn can_access_scope(
        &self,
        _: &AuthPrincipal,
        _: &AiScope,
        action: AiSessionAction,
    ) -> AiAccessDecision {
        if action == AiSessionAction::Read && self.0.swap(false, Ordering::SeqCst) {
            AiAccessDecision::allow("test", "v1")
        } else {
            AiAccessDecision::deny("test", "v1")
        }
    }

    async fn can_access_session(
        &self,
        _: &AuthPrincipal,
        _: AiSessionId,
        _: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::deny("test", "v1")
    }
}

struct ExactActionPolicy {
    expected_action: AiConfigurationAction,
    expected_scope: AiScope,
}

#[async_trait]
impl AiConfigurationAccessPolicy for ExactActionPolicy {
    async fn can_configure(
        &self,
        _: &AuthPrincipal,
        scope: &AiScope,
        action: AiConfigurationAction,
    ) -> bool {
        assert_eq!(
            action, self.expected_action,
            "policy invoked for unexpected configuration action"
        );
        scope == &self.expected_scope
    }
}

fn backing_record(name: &str) -> bool {
    matches!(name, "AiBudgetPolicyRecord" | "AiProviderProfileRecord")
}

#[derive(Clone, Copy)]
struct DenyBackingEntities;

impl EntityPolicy<AiOrmBackend> for DenyBackingEntities {
    fn can_access_entity<'a>(
        &'a self,
        _: Option<&'a Context<'_>>,
        _: &'a Db,
        name: &'static str,
        _: Option<&'static str>,
        _: EntityAccessKind,
        _: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move { Ok(!backing_record(name)) })
    }
}

// The backing types are private. Admit just the first row of each ordered
// repository read, with distinct sort keys and serial requests in this fixture.
#[derive(Default)]
struct FirstBackingRow(AtomicBool);

impl RowPolicy<AiOrmBackend> for FirstBackingRow {
    fn read_visibility<'a>(
        &'a self,
        _: Option<&'a Context<'_>>,
        _: &'a Db,
        name: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        Box::pin(async move {
            if backing_record(name) {
                self.0.store(true, Ordering::SeqCst);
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
        Box::pin(async move { Ok(!backing_record(name) || self.0.swap(false, Ordering::SeqCst)) })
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

/// A host policy that denies every field on GraphQL and repository surfaces.
pub(super) struct DenyHostFields;

impl FieldPolicy<AiOrmBackend> for DenyHostFields {
    fn can_read_field<'a>(
        &'a self,
        _: &'a Context<'_>,
        _: &'a Db,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }

    fn can_write_field<'a>(
        &'a self,
        _: &'a Context<'_>,
        _: &'a Db,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }

    fn can_read_repository_field<'a>(
        &'a self,
        _: Option<AccessContext<'a>>,
        _: &'a Db,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }

    fn can_write_repository_field<'a>(
        &'a self,
        _: Option<AccessContext<'a>>,
        _: &'a Db,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
}

struct NoEndpoints;
impl AiProviderEndpointPolicy for NoEndpoints {
    fn authorize_endpoint(&self, _: AiProviderKindInput, _: &str) -> bool {
        false
    }
}

fn configuration_service(db: &Db) -> OrmAiConfigurationService {
    OrmAiConfigurationService::new(
        db.clone(),
        Arc::new(Grants(3)),
        Arc::new(NoEndpoints),
        RecentMfaPolicy {
            maximum_age: Duration::minutes(5),
            clock_skew: Duration::seconds(30),
            allowed_amr: vec!["otp".to_owned()],
            allowed_acr: vec![],
            required_amr: Vec::new(),
            required_context: None,
            match_mode: AssuranceMatchMode::All,
        },
        Arc::new(SystemClock),
        Arc::new(EnvironmentSecretStore::new()),
    )
}

// Same scope ID and distinct canonical keys. A deliberately incorrect key can
// also place a row with the wrong tenant in the candidate set.
async fn rows(db: &Db, scope: &AiScope, key: &str, n: u128, personal: u8) {
    let text = |s: &str| SqlValue::String(s.into());
    let common = [
        ("id", SqlValue::Uuid(Uuid::from_u128(n))),
        ("scope_key", text(key)),
        ("scope_kind", text(&scope.kind)),
        ("scope_id", text(&scope.id)),
        (
            "tenant_id",
            scope
                .tenant_id
                .as_deref()
                .map_or(SqlValue::StringNull, text),
        ),
        ("enabled", SqlValue::Bool(n == 2)),
        (
            "updated_at",
            SqlValue::Int(100_000 - i64::try_from(n).unwrap()),
        ),
    ];
    let mut budget = common.to_vec();
    budget.extend([
        ("provisioned_by", text("private-actor")),
        ("interval_kind", text("day")),
        ("maximum_input_tokens", SqlValue::Int(100)),
        ("maximum_output_tokens", SqlValue::Int(200)),
        ("maximum_image_units", SqlValue::Int(300)),
        ("maximum_tool_units", SqlValue::Int(400)),
        ("maximum_cost_microunits", SqlValue::Int(500)),
        ("maximum_runs", SqlValue::Int(600)),
    ]);
    if personal & 1 != 0 {
        budget.push(("principal_kind", text("user")));
    }
    if personal & 2 != 0 {
        budget.push(("principal_subject", text("admin")));
    }
    insert(db, "graphql_orm_ai_budget_policies", &budget).await;
    let mut profile = common.to_vec();
    profile.extend([
        ("provider_kind", text("openai")),
        ("display_name", text(&format!("private-label-{n}"))),
        ("base_url", text("https://private.invalid")),
    ]);
    if n == 2 {
        profile.push(("credential_reference", text("private-credential")));
    }
    insert(db, "graphql_orm_ai_provider_profiles", &profile).await;
}

pub(super) async fn check_backing_access(mut db: Db, deny_entity: bool) {
    let (name, first) = if deny_entity {
        ("entity", 12_001)
    } else {
        ("row", 13_001)
    };
    let scope = AiScope::new("project", name).with_tenant_id("tenant-a");
    for n in [first, first + 1] {
        rows(&db, &scope, &ai_scope_key(&scope), n, 0).await;
    }
    let config = AiProjectionPolicyConfig::new(Arc::new(SwitchableAccess::default()));
    let admin = if deny_entity {
        AiAdminProjection::install(&mut db, config, DenyBackingEntities, HostRowPolicy)
    } else {
        AiAdminProjection::install(
            &mut db,
            config,
            HostEntityPolicy,
            FirstBackingRow::default(),
        )
    }
    .unwrap();
    let service = configuration_service(&db);
    let user = tenant_principal("admin", "tenant-a");
    let budgets = service.budget_policies(&user, scope.clone()).await;
    let providers = service.provider_profiles(&user, scope.clone()).await;
    if deny_entity {
        assert!(budgets.is_err() && providers.is_err());
    } else {
        let visible = [Uuid::from_u128(first)];
        assert_eq!(
            budgets.unwrap().iter().map(|p| p.id).collect::<Vec<_>>(),
            visible
        );
        assert_eq!(
            providers.unwrap().iter().map(|p| p.id).collect::<Vec<_>>(),
            visible
        );
    }
    let lists = schema(db, enable(admin.clone(), 3, Arc::new(Grants(3))));
    let request =
        |q: &str| as_principal(q, user.clone()).data(admin.bind(&user, scope.clone()).unwrap());
    for root in ["aiBudgetPolicySummaries", "aiProviderProfileSummaries"] {
        let all = format!("{{ {root} {{ id }} }}");
        let hidden = format!(
            "{{ {root}(first: 1, id: \"{}\") {{ id }} }}",
            Uuid::from_u128(first + 1)
        );
        let all = lists.execute(request(&all)).await;
        let hidden = lists.execute(request(&hidden)).await;
        if deny_entity {
            denied(all);
            denied(hidden);
        } else {
            assert_eq!(ok_json(all)[root], json!([{"id": Uuid::from_u128(first)}]));
            assert_eq!(ok_json(hidden)[root], json!([]));
        }
    }
}

pub(super) async fn check_provider_validation(mut db: Db) {
    let scope = AiScope::new("project", "policy").with_tenant_id("tenant-a");
    let admin = install(&mut db, Arc::new(SwitchableAccess::default()));
    let service = configuration_service(&db);
    let user = tenant_principal("admin", "tenant-a");
    let lists = schema(db.clone(), enable(admin.clone(), 2, Arc::new(Grants(2))));
    let request =
        |q: &str| as_principal(q, user.clone()).data(admin.bind(&user, scope.clone()).unwrap());
    let valid = Uuid::from_u128(14_001);
    let narrow = format!(
        "{{ aiProviderProfileSummaries(first: 1, enabled: true, id: \"{valid}\") {{ id }} }}"
    );
    for (id, kind, policy) in [
        (valid, "openai_compatible", json!({})),
        (Uuid::from_u128(14_002), "openai", json!({"private": true})),
    ] {
        insert(
            &db,
            "graphql_orm_ai_provider_profiles",
            &[
                ("id", SqlValue::Uuid(id)),
                ("scope_key", SqlValue::String(ai_scope_key(&scope))),
                ("scope_kind", SqlValue::String(scope.kind.clone())),
                ("scope_id", SqlValue::String(scope.id.clone())),
                ("tenant_id", SqlValue::String("tenant-a".into())),
                ("provider_kind", SqlValue::String(kind.into())),
                ("display_name", SqlValue::String(kind.into())),
                ("enabled", SqlValue::Bool(id == valid)),
                ("data_policy", SqlValue::Json(policy)),
            ],
        )
        .await;
        let profiles = service.provider_profiles(&user, scope.clone()).await;
        let unfiltered = lists.execute(request(PROFILE)).await;
        let filtered = lists.execute(request(&narrow)).await;
        if id == valid {
            let legacy = profiles.unwrap();
            assert_eq!(legacy.len(), 1);
            assert_eq!(legacy[0].id, valid);
            assert!(legacy[0].openai_compatible.is_none());
            for response in [unfiltered, filtered] {
                assert_eq!(
                    ok_json(response)["aiProviderProfileSummaries"],
                    json!([{"id": valid}])
                );
            }
        } else {
            assert!(matches!(profiles, Err(AiError::InvalidConfiguration(_))));
            denied(filtered);
            denied(unfiltered);
        }
    }
}

pub(super) async fn check(mut db: Db) {
    let key = ai_scope_key(&project());
    let other = project().with_tenant_id("tenant-b");
    let global = AiScope::new("project", "shared");
    rows(&db, &other, &ai_scope_key(&other), 10_001, 0).await;
    rows(&db, &global, &ai_scope_key(&global), 10_002, 0).await;
    rows(&db, &project(), "bad-key", 10_003, 0).await;
    for (n, personal) in [(5, 3), (4, 2), (3, 1), (2, 0), (1, 0)] {
        rows(&db, &project(), &key, n, personal).await;
    }
    // Deliberate inconsistency under the requested key, including a hidden
    // personal policy. Validate every candidate before reducing the page.
    let corrupt = AiScope::new("project", "corrupt").with_tenant_id("tenant-a");
    rows(&db, &corrupt, &ai_scope_key(&corrupt), 11_001, 0).await;
    let mut corrupt_row = corrupt.clone();
    corrupt_row.tenant_id = None;
    rows(&db, &corrupt_row, &ai_scope_key(&corrupt), 11_002, 3).await;
    let access = Arc::new(SwitchableAccess::default());
    let admin = install(&mut db, access.clone());
    let service = configuration_service(&db);
    let user = tenant_principal("admin", "tenant-a");
    let request =
        |query: &str| as_principal(query, user.clone()).data(admin.bind(&user, project()).unwrap());
    for opt_ins in 0..4 {
        for grants in 0..4 {
            let lists = schema(
                db.clone(),
                enable(admin.clone(), opt_ins, Arc::new(Grants(grants))),
            );
            for (query, bit) in [
                (BUDGET, 1),
                ("{ aliasBudget: aiBudgetPolicySummaries { id } }", 1),
                (PROFILE, 2),
                ("{ aliasProfile: aiProviderProfileSummaries { id } }", 2),
            ] {
                let response = lists.execute(request(query)).await;
                if opt_ins & grants & bit == 0 {
                    denied(response);
                } else {
                    ok_json(response);
                }
            }
        }
    }

    // Separate policies per opt-in: each root calls only its own policy and action.
    let split = admin
        .clone()
        .with_budget_policies(Arc::new(ExactActionPolicy {
            expected_action: AiConfigurationAction::ReadBudgetPolicies,
            expected_scope: project(),
        }))
        .with_provider_profiles(Arc::new(ExactActionPolicy {
            expected_action: AiConfigurationAction::ReadProviderProfiles,
            expected_scope: project(),
        }));
    let split_schema = schema(db.clone(), split);
    ok_json(split_schema.execute(request(BUDGET)).await);
    ok_json(split_schema.execute(request(PROFILE)).await);

    // Custody fields stay internal even under a strict host field policy.
    let mut strict_db = db.clone();
    strict_db.set_field_policy(DenyHostFields);
    let strict_schema = schema(
        strict_db.clone(),
        enable(admin.clone(), 3, Arc::new(Grants(3))),
    );
    check_service(
        &strict_schema,
        &request,
        &configuration_service(&strict_db),
        &user,
    )
    .await;

    let both = enable(admin.clone(), 3, Arc::new(Grants(3)));
    let lists = schema(db.clone(), both.clone());
    for root in ["aiBudgetPolicySummaries", "aiProviderProfileSummaries"] {
        let query = format!(
            "{{ {root}(first: 1, id: \"{}\") {{ id }} }}",
            Uuid::from_u128(11_001)
        );
        denied(
            lists
                .execute(
                    as_principal(&query, user.clone())
                        .data(admin.bind(&user, corrupt.clone()).unwrap()),
                )
                .await,
        );
    }
    check_schema(&lists).await;
    check_service(&lists, &request, &service, &user).await;
    check_authority(&db, &both, &lists, &user, &access, &request).await;
    let unbound = principal("admin");
    let invalid_scopes = [
        AiScope::new("", "shared"),
        AiScope::new("project", ""),
        AiScope::new("project", "shared").with_tenant_id(""),
        AiScope::new("p", "x").with_tenant_id("   "),
        AiScope::new("p", "x").with_tenant_id("a\u{200b}b"),
        AiScope::new("p", "x\n"),
        AiScope::new("p", "x\u{200b}"),
        AiScope::new(
            "project",
            "a".repeat(AI_SCOPE_COMPONENT_MAX_UTF16_UNITS + 1),
        ),
    ];
    for scope in invalid_scopes {
        assert!(admin.bind(&user, scope.clone()).is_err());
        assert!(admin.bind(&unbound, scope).is_err());
    }
    for scope in [global.clone(), other.clone()] {
        assert!(admin.bind(&user, scope.clone()).is_err());
        denied(
            lists
                .execute(
                    as_principal(BUDGET, unbound.clone())
                        .data(admin.bind(&unbound, scope.clone()).unwrap()),
                )
                .await,
        );
        denied(
            lists
                .execute(
                    as_principal(PROFILE, unbound.clone())
                        .data(admin.bind(&unbound, scope).unwrap()),
                )
                .await,
        );
    }
    ok_json(
        lists
            .execute(
                as_principal(BUDGET, unbound.clone())
                    .data(admin.bind(&unbound, project()).unwrap()),
            )
            .await,
    );

    // A tenantless principal with an explicit exact-scope grant for a null-tenant scope
    // sees only that null-tenant scope and never tenant-bound rows.
    let global_admin = admin
        .clone()
        .with_budget_policies(Arc::new(ExactActionPolicy {
            expected_action: AiConfigurationAction::ReadBudgetPolicies,
            expected_scope: global.clone(),
        }))
        .with_provider_profiles(Arc::new(ExactActionPolicy {
            expected_action: AiConfigurationAction::ReadProviderProfiles,
            expected_scope: global.clone(),
        }));
    let global_schema = schema(db.clone(), global_admin.clone());
    let global_req = |q: &str| {
        as_principal(q, unbound.clone()).data(global_admin.bind(&unbound, global.clone()).unwrap())
    };
    assert_eq!(
        ok_json(global_schema.execute(global_req(BUDGET)).await)["aiBudgetPolicySummaries"],
        json!([{"id": Uuid::from_u128(10_002)}])
    );
    assert_eq!(
        ok_json(global_schema.execute(global_req(PROFILE)).await)["aiProviderProfileSummaries"],
        json!([{"id": Uuid::from_u128(10_002)}])
    );

    let small_default = db
        .clone()
        .with_pagination_config(PaginationConfig::default().with_default_limit(Some(1)));
    let small = schema(small_default, both.clone());
    for root in ["aiBudgetPolicySummaries", "aiProviderProfileSummaries"] {
        let implicit = format!("{{ {root} {{ id }} }}");
        assert_eq!(
            ok_json(small.execute(request(&implicit)).await)[root],
            json!([{"id": Uuid::from_u128(1)}])
        );
        let explicit = format!("{{ {root}(first: 2) {{ id }} }}");
        assert_eq!(
            ok_json(small.execute(request(&explicit)).await)[root]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    // Invalid and boundary `first` limits, plus host PaginationConfig enforcement.
    for root in ["aiBudgetPolicySummaries", "aiProviderProfileSummaries"] {
        for bad in [0, -1, 101] {
            let query = format!("{{ {root}(first: {bad}) {{ id }} }}");
            denied(lists.execute(request(&query)).await);
        }
        let max_valid = format!("{{ {root}(first: 100) {{ id }} }}");
        ok_json(lists.execute(request(&max_valid)).await);
    }
    let mut capped_db = db
        .clone()
        .with_pagination_config(PaginationConfig {
            max_limit: Some(1),
            ..PaginationConfig::default()
        })
        .with_oversized_page_limit_refusal(true);
    let capped_admin = enable(
        install(&mut capped_db, access.clone()),
        3,
        Arc::new(Grants(3)),
    );
    let capped_schema = schema(capped_db.clone(), capped_admin.clone());
    let capped_req =
        |q: &str| as_principal(q, user.clone()).data(capped_admin.bind(&user, project()).unwrap());
    for root in ["aiBudgetPolicySummaries", "aiProviderProfileSummaries"] {
        let too_large = format!("{{ {root}(first: 2) {{ id }} }}");
        denied(capped_schema.execute(capped_req(&too_large)).await);
        let implicit = format!("{{ {root} {{ id }} }}");
        assert_eq!(
            ok_json(capped_schema.execute(capped_req(&implicit)).await)[root],
            json!([{"id": Uuid::from_u128(1)}])
        );
    }

    for n in 6..=100 {
        rows(&db, &project(), &key, n, 3).await;
    }
    let narrow = |root: &str| {
        format!(
            "{{ {root}(first: 1, enabled: true, id: \"{}\") {{ id }} }}",
            Uuid::from_u128(2)
        )
    };
    assert_eq!(
        service
            .budget_policies(&user, project())
            .await
            .unwrap()
            .len(),
        100
    );
    assert_eq!(
        service
            .provider_profiles(&user, project())
            .await
            .unwrap()
            .len(),
        100
    );
    for root in ["aiBudgetPolicySummaries", "aiProviderProfileSummaries"] {
        let data = ok_json(lists.execute(request(&narrow(root))).await);
        assert_eq!(data[root], json!([{"id":Uuid::from_u128(2)}]));
    }
    assert_eq!(
        ok_json(lists.execute(request(PROFILE)).await)["aiProviderProfileSummaries"]
            .as_array()
            .unwrap()
            .len(),
        50
    );
    assert_eq!(
        ok_json(
            lists
                .execute(request("{ aiProviderProfileSummaries(first: 100) { id } }"))
                .await
        )["aiProviderProfileSummaries"]
            .as_array()
            .unwrap()
            .len(),
        100
    );
    rows(&db, &project(), &key, 101, 3).await;
    assert!(service.budget_policies(&user, project()).await.is_err());
    assert!(service.provider_profiles(&user, project()).await.is_err());
    for root in ["aiBudgetPolicySummaries", "aiProviderProfileSummaries"] {
        let overflow = lists.execute(request(&narrow(root))).await;
        assert_eq!(
            overflow
                .errors
                .first()
                .and_then(|err| err.extensions.as_ref()?.get("code")),
            Some(&async_graphql::Value::from("PAGE_LIMIT_EXCEEDED"))
        );
        denied(overflow);
        denied(capped_schema.execute(capped_req(&narrow(root))).await);
    }
}

async fn check_authority(
    db: &Db,
    admin: &AiAdminProjection,
    lists: &Lists,
    user: &AuthPrincipal,
    access: &SwitchableAccess,
    request: &impl Fn(&str) -> Request,
) {
    let query = || {
        Both(
            AiBudgetPolicySummaryQueryRoot,
            AiProviderProfileSummaryQueryRoot,
        )
    };
    for incomplete in [
        Schema::build(query(), EmptyMutation, EmptySubscription)
            .data(db.clone())
            .finish(),
        Schema::build(query(), EmptyMutation, EmptySubscription)
            .data(admin.clone())
            .finish(),
    ] {
        denied(incomplete.execute(request(BUDGET)).await);
        denied(incomplete.execute(request(PROFILE)).await);
    }
    let mut second = db.clone();
    let other = install(&mut second, Arc::new(SwitchableAccess::default()));
    let mut entity = db.clone();
    entity.set_entity_policy(HostEntityPolicy);
    let mut row = db.clone();
    row.set_row_policy(HostRowPolicy);
    for wrong in [
        second,
        entity,
        row,
        db.clone().with_source_label("other"),
        db.clone()
            .with_authorization_mode(AuthorizationMode::LegacyPermissive),
    ] {
        let wrong = schema(wrong, admin.clone());
        for query in [BUDGET, PROFILE] {
            denied(wrong.execute(request(query)).await);
        }
    }
    for query in [BUDGET, PROFILE] {
        denied(lists.execute(as_principal(query, user.clone())).await);
        denied(
            lists
                .execute(Request::new(gql(query)).data(admin.bind(user, project()).unwrap()))
                .await,
        );
        denied(
            lists
                .execute(
                    as_principal(query, user.clone()).data(other.bind(user, project()).unwrap()),
                )
                .await,
        );
        for mismatched in [
            api_token("admin"),
            tenant_principal("admin", "tenant-a"),
            tenant_principal("admin", "tenant-b"),
        ] {
            denied(
                lists
                    .execute(
                        as_principal(query, mismatched).data(admin.bind(user, project()).unwrap()),
                    )
                    .await,
            );
        }
        let revoked = schema(
            db.clone(),
            enable(admin.clone(), 3, Arc::new(Revoke(AtomicBool::new(true)))),
        );
        denied(revoked.execute(request(query)).await);
        access
            .denied_tenants
            .lock()
            .unwrap()
            .insert("tenant-a".into());
        denied(lists.execute(request(query)).await);
        access.denied_tenants.lock().unwrap().clear();
    }
    // LegacyPermissive handles are refused without installing either policy half.
    let mut legacy = db
        .clone()
        .with_authorization_mode(AuthorizationMode::LegacyPermissive);
    let prior_entity = legacy.entity_policy().cloned();
    let prior_row = legacy.row_policy().cloned();
    assert_eq!(
        AiAdminProjection::install(
            &mut legacy,
            AiProjectionPolicyConfig::new(Arc::new(SwitchableAccess::default())),
            HostEntityPolicy,
            HostRowPolicy,
        )
        .unwrap_err(),
        AiProjectionPolicyError::LegacyPermissive
    );
    assert_eq!(
        prior_entity.as_ref().map(Arc::as_ptr),
        legacy.entity_policy().map(Arc::as_ptr)
    );
    assert_eq!(
        prior_row.as_ref().map(Arc::as_ptr),
        legacy.row_policy().map(Arc::as_ptr)
    );

    // Schema/request data layer separation: scope and principal must come from request data;
    // admin config must come from schema data.
    let smuggled_scope = Schema::build(query(), EmptyMutation, EmptySubscription)
        .data(db.clone())
        .data(admin.clone())
        .data(admin.bind(user, project()).unwrap())
        .finish();
    let smuggled_principal = Schema::build(query(), EmptyMutation, EmptySubscription)
        .data(db.clone())
        .data(admin.clone())
        .data(user.clone())
        .finish();
    let no_admin_in_schema = Schema::build(query(), EmptyMutation, EmptySubscription)
        .data(db.clone())
        .finish();
    for q in [BUDGET, PROFILE] {
        denied(smuggled_scope.execute(as_principal(q, user.clone())).await);
        denied(
            smuggled_principal
                .execute(Request::new(gql(q)).data(admin.bind(user, project()).unwrap()))
                .await,
        );
        denied(
            no_admin_in_schema
                .execute(request(q).data(admin.clone()))
                .await,
        );
    }

    // Mid-request revocation of AiAccessPolicy refuses release after the DB read.
    for q in [BUDGET, PROFILE] {
        let mut revoking_db = db.clone();
        let revoking_admin = AiAdminProjection::install(
            &mut revoking_db,
            AiProjectionPolicyConfig::new(Arc::new(RevokeAccess(AtomicBool::new(true)))),
            HostEntityPolicy,
            HostRowPolicy,
        )
        .unwrap();
        let revoking_admin = enable(revoking_admin, 3, Arc::new(Grants(3)));
        let revoking_schema = schema(revoking_db, revoking_admin.clone());
        let req = as_principal(q, user.clone()).data(revoking_admin.bind(user, project()).unwrap());
        denied(revoking_schema.execute(req).await);
    }

    if let AuthPrincipal::User(mut expired) = user.clone() {
        expired.token_claims.expires_at = Some(time::OffsetDateTime::UNIX_EPOCH);
        assert!(
            admin
                .bind(&AuthPrincipal::User(expired), project())
                .is_err()
        );
    }
    if let AuthPrincipal::User(mut actor) = user.clone() {
        actor.token_claims.actor = Some(agql_auth::ActorIdentity {
            sub: "delegate-actor".to_owned(),
            amr: vec![],
        });
        assert!(admin.bind(&AuthPrincipal::User(actor), project()).is_err());
    }
    if let AuthPrincipal::User(mut op) = user.clone() {
        op.token_claims.operation = Some(agql_auth::ExactOperationBinding::new(
            "Read",
            "ef1d58355a82b08676c7784e73dace5ddfd0c2f3cf7e7816414180f1ba8859e2",
        ));
        assert!(admin.bind(&AuthPrincipal::User(op), project()).is_err());
    }
    #[cfg(feature = "sqlite")]
    for (_, delegated) in super::delegated_principals("admin") {
        assert!(admin.bind(&delegated, project()).is_err());
    }
}

struct OtherQuery;
#[async_graphql::Object]
impl OtherQuery {
    async fn ping(&self) -> bool {
        true
    }
}

async fn check_schema(lists: &Lists) {
    let neither = Schema::new(OtherQuery, EmptyMutation, EmptySubscription);
    for name in ["AiBudgetPolicySummary", "AiProviderProfileSummary"] {
        assert!(!neither.sdl().contains(name));
    }
    let single = Schema::new(
        AiBudgetPolicySummaryQueryRoot,
        EmptyMutation,
        EmptySubscription,
    );
    assert!(!single.sdl().contains("AiProviderProfileSummary"));
    let single = Schema::new(
        AiProviderProfileSummaryQueryRoot,
        EmptyMutation,
        EmptySubscription,
    );
    assert!(!single.sdl().contains("AiBudgetPolicySummary"));
    let fields = lists.execute(r#"{
        __schema { queryType { fields { name args { name } } } mutationType { name } subscriptionType { name } }
        budget: __type(name: "AiBudgetPolicySummary") { fields { name args { name } } }
        profile: __type(name: "AiProviderProfileSummary") { fields { name args { name } } }
    }"#).await;
    let data = ok_json(fields);
    let names = |fields: &Value| {
        fields
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["name"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let roots = &data["__schema"]["queryType"]["fields"];
    assert_eq!(
        names(roots),
        ["aiBudgetPolicySummaries", "aiProviderProfileSummaries"].map(gql)
    );
    assert_eq!(
        AiBudgetPolicySummaryQueryRoot::ROOT_FIELD_NAMES,
        [gql("aiBudgetPolicySummaries")]
    );
    assert_eq!(
        AiProviderProfileSummaryQueryRoot::ROOT_FIELD_NAMES,
        [gql("aiProviderProfileSummaries")]
    );
    assert!(data["__schema"]["mutationType"].is_null());
    assert!(data["__schema"]["subscriptionType"].is_null());
    for root in roots.as_array().unwrap() {
        assert_eq!(names(&root["args"]), ["id", "enabled", "first"].map(gql));
    }
    assert_eq!(
        names(&data["budget"]["fields"]),
        [
            "id",
            "intervalKind",
            "enabled",
            "updatedAt",
            "maximumInputTokens",
            "maximumOutputTokens",
            "maximumToolUnits",
            "maximumImageUnits",
            "maximumCostMicrounits",
            "maximumRuns"
        ]
        .map(gql)
    );
    assert_eq!(
        names(&data["profile"]["fields"]),
        ["id", "providerKind", "enabled", "updatedAt"].map(gql)
    );
    for kind in ["budget", "profile"] {
        for field in data[kind]["fields"].as_array().unwrap() {
            assert!(names(&field["args"]).is_empty());
        }
    }
    for q in [
        "{ aiBudgetPolicySummaries { totalCount pageInfo principalKind } }",
        "{ aiProviderProfileSummaries { credentialConfigured displayName baseUrl } }",
        "{ aiProviderProfileSummaries(scopeId: \"shared\") { id } }",
        "{ aiBudgetPolicySummaries(orderBy: {}) { id } }",
        "{ aiBudgetPolicySummaryAggregate { count } }",
        "{ aiProviderProfileSummary { id } }",
        "subscription { aiBudgetPolicySummaryChanged { id } }",
        "mutation { updateAiProviderProfileSummary { id } }",
    ] {
        denied(lists.execute(gql(q)).await);
    }
}

async fn check_service(
    lists: &Lists,
    request: &impl Fn(&str) -> Request,
    service: &OrmAiConfigurationService,
    user: &AuthPrincipal,
) {
    let data = ok_json(lists.execute(request("query {
        ceilings: aiBudgetPolicySummaries { ...Ceiling }
        availability: aiProviderProfileSummaries { id providerKind enabled updatedAt }
        disabled: aiBudgetPolicySummaries(enabled: false) { id }
        limited: aiProviderProfileSummaries(first: 1) { id }
    } fragment Ceiling on AiBudgetPolicySummary {
        id intervalKind enabled updatedAt maximumInputTokens maximumOutputTokens maximumToolUnits maximumImageUnits maximumCostMicrounits maximumRuns
    }")).await);
    let mut budgets = service.budget_policies(user, project()).await.unwrap();
    assert_eq!(budgets.len(), 5);
    budgets.retain(|b| b.principal_kind.is_none() && b.principal_subject.is_none());
    budgets.sort_by_key(|b| b.id);
    let mut providers = service.provider_profiles(user, project()).await.unwrap();
    providers.sort_by_key(|p| p.id);
    assert_eq!(providers.len(), 5);
    assert_eq!(budgets.len(), 2);
    assert_eq!(
        data,
        json!({
            "ceilings":budgets.iter().map(|b|json!({
                "id": b.id, "intervalKind":b.interval_kind, "enabled":b.enabled,"updatedAt":b.updated_at,
                "maximumInputTokens":b.maximum_input_tokens,"maximumOutputTokens":b.maximum_output_tokens,
                "maximumToolUnits":b.maximum_tool_units,"maximumImageUnits":b.maximum_image_units,
                "maximumCostMicrounits":b.maximum_cost_microunits,"maximumRuns":b.maximum_runs,
            })).collect::<Vec<_>>(),
            "availability":providers.iter().map(|p|json!({"id":p.id,"providerKind":p.provider_kind,"enabled":p.enabled,"updatedAt":p.updated_at})).collect::<Vec<_>>(),
            "disabled":[{"id":Uuid::from_u128(1)}],
            "limited":[{"id":Uuid::from_u128(1)}]
        })
    );
    let serialized = serde_json::to_string(&data).unwrap();
    for forbidden in [
        "private-actor",
        "private-label",
        "private.invalid",
        "private-credential",
        "principalKind",
        "principalSubject",
        "provisionedBy",
        "displayName",
        "baseUrl",
        "credentialConfigured",
        "credentialReference",
        "dataPolicy",
        "limits",
        "rowVersion",
    ] {
        assert!(
            !serialized.contains(forbidden),
            "serialized response leaked forbidden marker `{forbidden}`: {serialized}"
        );
    }
    for root in ["aiBudgetPolicySummaries", "aiProviderProfileSummaries"] {
        for n in [10_001, 10_002, 10_003] {
            let query = format!("{{ {root}(id: \"{}\") {{ id }} }}", Uuid::from_u128(n));
            assert_eq!(
                ok_json(lists.execute(request(&query)).await)[root],
                json!([])
            );
        }
    }
    // Personal and half-populated principal budgets stay hidden even on direct ID lookup.
    for n in [3, 4, 5] {
        let query = format!(
            "{{ aiBudgetPolicySummaries(id: \"{}\") {{ id }} }}",
            Uuid::from_u128(n)
        );
        assert_eq!(
            ok_json(lists.execute(request(&query)).await)["aiBudgetPolicySummaries"],
            json!([])
        );
    }
}
