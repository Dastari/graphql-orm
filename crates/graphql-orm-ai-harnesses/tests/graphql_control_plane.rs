//! End-to-end GraphQL integration tests mounting `LocalHarnessControlPlaneHost`
//! behind `graphql_orm_ai::AiHarnessQueryRoot` and `AiHarnessMutationRoot`
//! under both camelCase and PascalCase GraphQL naming contracts.

use std::fs;
use std::sync::Arc;

use agql_auth::{AccessTokenMetadata, AuthPrincipal, AuthUser, SessionContext};
use async_graphql::{EmptySubscription, MergedObject, Request, Schema};
use async_trait::async_trait;
use graphql_orm_ai::{
    AiError, AiHarnessAccountService, AiHarnessControlPlaneAccessPolicy,
    AiHarnessControlPlaneAction, AiHarnessDiscoveryService, AiHarnessDriverKind,
    AiHarnessInstanceId, AiHarnessMaintenanceService, AiHarnessModelCatalogService,
    AiHarnessMutationRoot, AiHarnessQueryRoot, AiHarnessQuotaService, AiHarnessUsageAccess,
    AiScope, DenyAllAiHarnessControlPlaneAccessPolicy,
};
use graphql_orm_ai_harnesses::{
    AiHarnessCommandOutput, AiHarnessCommandRequest, AiHarnessCommandRunner,
    AiHarnessInstanceConfig, LocalHarnessControlPlaneHost,
};
use tempfile::tempdir;
use uuid::Uuid;

fn test_principal(subject: &str, roles: &[&str]) -> AuthPrincipal {
    AuthPrincipal::User(AuthUser {
        user_id: subject.to_owned(),
        session_id: Uuid::new_v4(),
        roles: roles.iter().map(|role| (*role).to_owned()).collect(),
        scopes: Vec::new(),
        session: SessionContext::default(),
        token_claims: AccessTokenMetadata::default(),
    })
}

#[derive(Default, MergedObject)]
struct QueryRoot(AiHarnessQueryRoot);

#[derive(Default, MergedObject)]
struct MutationRoot(AiHarnessMutationRoot);

fn is_pascal_case() -> bool {
    option_env!("GRAPHQL_ORM_AI_CASE") == Some("PascalCase")
}

struct RoleBasedPolicy;

#[async_trait]
impl AiHarnessControlPlaneAccessPolicy for RoleBasedPolicy {
    async fn can_access_harness(
        &self,
        principal: &AuthPrincipal,
        _scope: &AiScope,
        instance_id: Option<&AiHarnessInstanceId>,
        action: AiHarnessControlPlaneAction,
    ) -> bool {
        let has_role = |role: &str| match principal {
            AuthPrincipal::User(user) => user.roles.iter().any(|candidate| candidate == role),
            _ => false,
        };
        if has_role("ai-admin") {
            return true;
        }
        if has_role("ai-viewer") {
            if let Some(id) = instance_id
                && id.as_str() == "claude-private"
            {
                return false;
            }
            return matches!(
                action,
                AiHarnessControlPlaneAction::ReadDiscovery
                    | AiHarnessControlPlaneAction::ReadModelCatalog
                    | AiHarnessControlPlaneAction::ReadUpdateAdvisory
                    | AiHarnessControlPlaneAction::ReadAccountStatus
                    | AiHarnessControlPlaneAction::ReadQuota
            );
        }
        false
    }
}

struct MockCliRunner;

#[async_trait]
impl AiHarnessCommandRunner for MockCliRunner {
    async fn run(
        &self,
        request: AiHarnessCommandRequest,
    ) -> Result<AiHarnessCommandOutput, AiError> {
        if request.args.first().map(String::as_str) == Some("--version") {
            return Ok(AiHarnessCommandOutput {
                exit_code: Some(0),
                success: true,
                stdout: "claude 2.1.0\n".to_owned(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
            });
        }
        if request.args.iter().any(|arg| arg == "--json") {
            return Ok(AiHarnessCommandOutput {
                exit_code: Some(0),
                success: true,
                stdout: r#"{
                    "zero_spend_cap": true,
                    "reset_credits": {"available": true, "remaining_credits": 2, "resets_at": 2600000},
                    "windows": [
                        {"id": "session_5h", "kind": "session", "label": "5h Session", "used_percent": 25.0, "resets_at": 2000000, "window_duration_mins": 300},
                        {"id": "weekly_opus", "kind": "weekly", "label": "Opus Weekly", "model_ids": ["claude-opus-4-6"], "used_percent": 10.0, "resets_at": 2500000, "window_duration_mins": 10080}
                    ]
                }"#
                .to_owned(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
            });
        }
        Ok(AiHarnessCommandOutput {
            exit_code: Some(0),
            success: true,
            stdout: "ok\n".to_owned(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        })
    }
}

fn build_schema(
    host: Arc<LocalHarnessControlPlaneHost>,
    policy: Arc<dyn AiHarnessControlPlaneAccessPolicy>,
) -> Schema<QueryRoot, MutationRoot, EmptySubscription> {
    let discovery: Arc<dyn AiHarnessDiscoveryService> = host.clone();
    let catalog: Arc<dyn AiHarnessModelCatalogService> = host.clone();
    let maintenance: Arc<dyn AiHarnessMaintenanceService> = host.clone();
    let account: Arc<dyn AiHarnessAccountService> = host.clone();
    let quota: Arc<dyn AiHarnessQuotaService> = host;

    Schema::build(
        QueryRoot::default(),
        MutationRoot::default(),
        EmptySubscription,
    )
    .data(policy)
    .data(discovery)
    .data(catalog)
    .data(maintenance)
    .data(account)
    .data(quota)
    .finish()
}

fn make_host(
    policy: Arc<dyn AiHarnessControlPlaneAccessPolicy>,
    dir: &std::path::Path,
) -> Arc<LocalHarnessControlPlaneHost> {
    let claude_bin = dir.join("claude");
    fs::write(&claude_bin, b"\x7fELFmock").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&claude_bin, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let profile_public = dir.join("claude-public");
    let profile_private = dir.join("claude-private");
    fs::create_dir_all(&profile_public).unwrap();
    fs::create_dir_all(&profile_private).unwrap();
    fs::write(
        profile_public.join(".credentials.json"),
        r#"{"account_label":"team@example.com","plan_tier":"max","token":"claude-secret-1"}"#,
    )
    .unwrap();
    fs::write(
        profile_private.join(".credentials.json"),
        r#"{"account_label":"private@example.com","plan_tier":"max","token":"claude-secret-2"}"#,
    )
    .unwrap();

    Arc::new(
        LocalHarnessControlPlaneHost::builder()
            .with_access_policy(policy)
            .with_command_runner(Arc::new(MockCliRunner))
            .with_instance(
                AiHarnessInstanceConfig::new(
                    AiHarnessInstanceId::new("claude-public").unwrap(),
                    AiHarnessDriverKind::claude_code(),
                    "Claude Public",
                )
                .unwrap()
                .with_executable_path(&claude_bin)
                .with_profile_dir(&profile_public)
                .with_usage_access(AiHarnessUsageAccess::Allowed),
            )
            .with_instance(
                AiHarnessInstanceConfig::new(
                    AiHarnessInstanceId::new("claude-private").unwrap(),
                    AiHarnessDriverKind::claude_code(),
                    "Claude Private",
                )
                .unwrap()
                .with_executable_path(&claude_bin)
                .with_profile_dir(&profile_private)
                .with_usage_access(AiHarnessUsageAccess::Allowed),
            )
            .build()
            .expect("build host"),
    )
}

#[tokio::test]
async fn graphql_roots_enforce_policy_sign_in_visibility_and_per_instance_pooling() {
    let dir = tempdir().expect("tempdir");
    let policy: Arc<dyn AiHarnessControlPlaneAccessPolicy> = Arc::new(RoleBasedPolicy);
    let host = make_host(policy.clone(), dir.path());
    let schema = build_schema(host, policy);

    let admin = test_principal("admin-1", &["ai-admin"]);
    let viewer = test_principal("viewer-1", &["ai-viewer"]);

    // 1. Admin starts interactive auth flow on claude-public -> sees browser URL
    let start_mutation = if is_pascal_case() {
        r#"mutation {
            StartAiHarnessAuthFlow(Input: { Scope: { Kind: "org", Id: "acme" }, InstanceId: "claude-public" }) {
                FlowId
                Status
                Interaction { Kind Url }
            }
        }"#
    } else {
        r#"mutation {
            startAiHarnessAuthFlow(input: { scope: { kind: "org", id: "acme" }, instanceId: "claude-public" }) {
                flowId
                status
                interaction { kind url }
            }
        }"#
    };

    let admin_start = schema
        .execute(Request::new(start_mutation).data(admin.clone()))
        .await;
    assert!(admin_start.errors.is_empty(), "{:?}", admin_start.errors);
    let start_json = admin_start.data.into_json().unwrap();
    let flow_node = if is_pascal_case() {
        &start_json["StartAiHarnessAuthFlow"]
    } else {
        &start_json["startAiHarnessAuthFlow"]
    };
    let interaction_node = if is_pascal_case() {
        &flow_node["Interaction"]
    } else {
        &flow_node["interaction"]
    };
    assert!(
        interaction_node.is_object(),
        "admin should see live sign-in interaction"
    );

    // 2. Viewer with ReadAccountStatus (no ManageAccountAuth) sees status WITHOUT interaction
    let flow_query = if is_pascal_case() {
        r#"query {
            AiHarnessAuthFlow(Scope: { Kind: "org", Id: "acme" }, InstanceId: "claude-public") {
                Status
                StatusMessage
                Interaction { Kind Url }
            }
        }"#
    } else {
        r#"query {
            aiHarnessAuthFlow(scope: { kind: "org", id: "acme" }, instanceId: "claude-public") {
                status
                statusMessage
                interaction { kind url }
            }
        }"#
    };
    let viewer_flow = schema
        .execute(Request::new(flow_query).data(viewer.clone()))
        .await;
    assert!(viewer_flow.errors.is_empty(), "{:?}", viewer_flow.errors);
    let viewer_flow_json = viewer_flow.data.into_json().unwrap();
    let viewer_node = if is_pascal_case() {
        &viewer_flow_json["AiHarnessAuthFlow"]
    } else {
        &viewer_flow_json["aiHarnessAuthFlow"]
    };
    let viewer_interaction = if is_pascal_case() {
        &viewer_node["Interaction"]
    } else {
        &viewer_node["interaction"]
    };
    assert!(
        viewer_interaction.is_null(),
        "read-only viewer must never see live sign-in material"
    );

    // 3. Per-instance policy filtering on aiHarnesses and aiHarnessPooledQuota
    let list_and_pool_query = if is_pascal_case() {
        r#"query {
            AiHarnesses(Scope: { Kind: "org", Id: "acme" }) {
                InstanceId
                ObservedVersion
            }
            AiHarnessPooledQuota(Scope: { Kind: "org", Id: "acme" }, DriverKind: "claude_code") {
                TotalInstanceCount
                ContributingInstanceCount
                Windows { WindowId PooledRemainingPercent }
            }
        }"#
    } else {
        r#"query {
            aiHarnesses(scope: { kind: "org", id: "acme" }) {
                instanceId
                observedVersion
            }
            aiHarnessPooledQuota(scope: { kind: "org", id: "acme" }, driverKind: "claude_code") {
                totalInstanceCount
                contributingInstanceCount
                windows { windowId pooledRemainingPercent }
            }
        }"#
    };

    let viewer_res = schema
        .execute(Request::new(list_and_pool_query).data(viewer))
        .await;
    assert!(viewer_res.errors.is_empty(), "{:?}", viewer_res.errors);
    let viewer_json = viewer_res.data.into_json().unwrap();
    let viewer_harnesses = if is_pascal_case() {
        viewer_json["AiHarnesses"].as_array().unwrap()
    } else {
        viewer_json["aiHarnesses"].as_array().unwrap()
    };
    assert_eq!(
        viewer_harnesses.len(),
        1,
        "claude-private must be filtered out for viewer"
    );
    let viewer_pooled = if is_pascal_case() {
        &viewer_json["AiHarnessPooledQuota"]
    } else {
        &viewer_json["aiHarnessPooledQuota"]
    };
    let viewer_total = if is_pascal_case() {
        viewer_pooled["TotalInstanceCount"].as_i64().unwrap()
    } else {
        viewer_pooled["totalInstanceCount"].as_i64().unwrap()
    };
    assert_eq!(viewer_total, 1);

    let admin_res = schema
        .execute(Request::new(list_and_pool_query).data(admin))
        .await;
    assert!(admin_res.errors.is_empty(), "{:?}", admin_res.errors);
    let admin_json = admin_res.data.into_json().unwrap();
    let admin_pooled = if is_pascal_case() {
        &admin_json["AiHarnessPooledQuota"]
    } else {
        &admin_json["aiHarnessPooledQuota"]
    };
    let admin_total = if is_pascal_case() {
        admin_pooled["TotalInstanceCount"].as_i64().unwrap()
    } else {
        admin_pooled["totalInstanceCount"].as_i64().unwrap()
    };
    assert_eq!(admin_total, 2);
}

#[tokio::test]
async fn deny_all_policy_refuses_graphql_discovery_queries() {
    let dir = tempdir().expect("tempdir");
    let deny_all: Arc<dyn AiHarnessControlPlaneAccessPolicy> =
        Arc::new(DenyAllAiHarnessControlPlaneAccessPolicy);
    let host = make_host(deny_all.clone(), dir.path());
    let schema = build_schema(host, deny_all);

    let query = if is_pascal_case() {
        r#"query { AiHarnesses(Scope: { Kind: "org", Id: "acme" }) { InstanceId } }"#
    } else {
        r#"query { aiHarnesses(scope: { kind: "org", id: "acme" }) { instanceId } }"#
    };
    let principal = test_principal("user-1", &[]);
    let res = schema.execute(Request::new(query).data(principal)).await;
    assert!(!res.errors.is_empty(), "DenyAll policy must refuse queries");
}
