//! End-to-end GraphQL integration tests mounting `LocalHarnessControlPlaneHost`
//! behind `graphql_orm_ai::AiHarnessQueryRoot` and `AiHarnessMutationRoot`
//! under both camelCase and PascalCase GraphQL naming contracts.

use std::fs;
use std::sync::Arc;

use agql_auth::{AccessTokenMetadata, AuthPrincipal, AuthUser, SessionContext};
use async_graphql::{EmptySubscription, MergedObject, Request, Schema};
use async_trait::async_trait;
use graphql_orm_ai::{
    AiError, AiHarnessAccountService, AiHarnessAuthCallbackSubmission,
    AiHarnessAuthCredentialEntry, AiHarnessAuthFlowStatus, AiHarnessAuthInteraction,
    AiHarnessAuthUrl, AiHarnessCapabilitiesView, AiHarnessControlPlaneAccessPolicy,
    AiHarnessControlPlaneAction, AiHarnessCredentialOwner, AiHarnessDiscoveryService,
    AiHarnessDriverKind, AiHarnessInstallOrigin, AiHarnessInstanceId, AiHarnessMaintenanceService,
    AiHarnessModelCatalogEntry, AiHarnessModelCatalogService, AiHarnessMutationRoot,
    AiHarnessQueryRoot, AiHarnessQuotaService, AiHarnessQuotaSnapshot, AiHarnessQuotaUpdate,
    AiHarnessUpdateArgvPlan, AiHarnessUsageAccess, AiQuotaPatch, AiQuotaUnavailableReason,
    AiQuotaWindow, AiQuotaWindowKind, AiScope, DenyAllAiHarnessControlPlaneAccessPolicy,
};
use graphql_orm_ai_harnesses::{
    AiHarnessCommandLimits, AiHarnessCommandOutput, AiHarnessCommandRequest,
    AiHarnessCommandRunner, AiHarnessInstanceConfig, DriverAccountProbe, DriverAuthStepResult,
    DriverDiscoveryProbe, LocalHarnessControlPlaneHost, LocalHarnessDriver,
    LocalHarnessDriverRegistry, ReviewedCliCommands,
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
                stdout: "2.1.336 (Claude Code)\n".to_owned(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
            });
        }
        if request.args == ["auth", "status", "--json"] {
            return Ok(AiHarnessCommandOutput {
                exit_code: Some(0),
                success: true,
                stdout: r#"{"loggedIn":true,"email":"team@example.com","subscriptionType":"max"}"#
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

/// Custom test driver demonstrating that `LocalHarnessControlPlaneHost` and
/// GraphQL roots enforce F3 sign-in material isolation whenever a deployment
/// registers a custom driver with interactive auth support.
struct CustomInteractiveTestDriver;

#[async_trait]
impl LocalHarnessDriver for CustomInteractiveTestDriver {
    fn driver_kind(&self) -> AiHarnessDriverKind {
        AiHarnessDriverKind::new("custom-oauth").unwrap()
    }

    fn default_binary_name(&self) -> &'static str {
        "custom-oauth"
    }

    fn profile_env_key(&self) -> &'static str {
        "CUSTOM_OAUTH_HOME"
    }

    fn reviewed_commands(&self) -> ReviewedCliCommands {
        ReviewedCliCommands {
            verified_cli_version: "custom-1.0.0",
            version: &["--version"],
            native_update: None,
            auth_status: None,
            logout: None,
        }
    }

    async fn probe_discovery(
        &self,
        _config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverDiscoveryProbe, AiError> {
        Ok(DriverDiscoveryProbe {
            installed: true,
            observed_version: Some("1.0.0".to_owned()),
            install_origin: AiHarnessInstallOrigin::Unknown,
            capabilities: AiHarnessCapabilitiesView {
                supports_interactive_login: true,
                supports_account_status: true,
                ..Default::default()
            },
        })
    }

    async fn list_models(
        &self,
        _config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<Vec<AiHarnessModelCatalogEntry>, AiError> {
        Ok(Vec::new())
    }

    fn build_update_plan(
        &self,
        _config: &AiHarnessInstanceConfig,
        _install_origin: AiHarnessInstallOrigin,
    ) -> Result<Option<AiHarnessUpdateArgvPlan>, AiError> {
        Ok(None)
    }

    fn manual_update_command(&self, _install_origin: AiHarnessInstallOrigin) -> String {
        "manual".to_owned()
    }

    async fn probe_account(
        &self,
        _config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAccountProbe, AiError> {
        Ok(DriverAccountProbe {
            signed_in: false,
            account_label: None,
            plan_tier: None,
            credential_owner: AiHarnessCredentialOwner::None,
            credential_fingerprint: None,
        })
    }

    async fn start_auth_flow(
        &self,
        _config: &AiHarnessInstanceConfig,
        _flow_id: &str,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        Ok(DriverAuthStepResult {
            status: AiHarnessAuthFlowStatus::Waiting,
            interaction: Some(AiHarnessAuthInteraction::Browser {
                url: AiHarnessAuthUrl::parse(
                    "https://idp.example.test/authorize?client_id=test&state=nonce-1&code_challenge=abc",
                )?,
                requires_consent: true,
                accepts_callback: false,
            }),
            status_message: Some("Waiting for browser authentication.".to_owned()),
        })
    }

    async fn submit_auth_callback(
        &self,
        _config: &AiHarnessInstanceConfig,
        _submission: &AiHarnessAuthCallbackSubmission,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        Err(AiError::InvalidConfiguration("unsupported".to_owned()))
    }

    async fn submit_auth_credentials(
        &self,
        _config: &AiHarnessInstanceConfig,
        _flow_id: &str,
        _entries: &[AiHarnessAuthCredentialEntry],
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        Err(AiError::InvalidConfiguration("unsupported".to_owned()))
    }

    async fn sign_out(
        &self,
        _config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<(), AiError> {
        Ok(())
    }

    async fn probe_quota(
        &self,
        config: &AiHarnessInstanceConfig,
        account: &DriverAccountProbe,
        checked_at: i64,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<AiHarnessQuotaSnapshot, AiError> {
        Ok(AiHarnessQuotaSnapshot {
            instance_id: config.instance_id.as_str().to_owned(),
            driver_kind: config.driver_kind.as_str().to_owned(),
            checked_at,
            credential_fingerprint: account.credential_fingerprint.clone(),
            needs_usage_access: false,
            zero_spend_cap: false,
            unavailable: Some(AiQuotaUnavailableReason::Unsupported),
            reset_credits: None,
            windows: Vec::new(),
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
        r#"{"claudeAiOauth":{"accessToken":"claude-secret-1","subscriptionType":"max"}}"#,
    )
    .unwrap();
    fs::write(
        profile_private.join(".credentials.json"),
        r#"{"claudeAiOauth":{"accessToken":"claude-secret-2","subscriptionType":"max"}}"#,
    )
    .unwrap();

    let mut registry = LocalHarnessDriverRegistry::with_builtin_drivers();
    registry
        .register(Arc::new(CustomInteractiveTestDriver))
        .unwrap();

    Arc::new(
        LocalHarnessControlPlaneHost::builder()
            .with_access_policy(policy)
            .with_driver_registry(registry)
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
            .with_instance(
                AiHarnessInstanceConfig::new(
                    AiHarnessInstanceId::new("custom-auth").unwrap(),
                    AiHarnessDriverKind::new("custom-oauth").unwrap(),
                    "Custom OAuth",
                )
                .unwrap(),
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

    let admin = test_principal("admin-1", &["ai-admin"]);
    let viewer = test_principal("viewer-1", &["ai-viewer"]);

    // Seed real in-band quota ticks for both Claude instances using their exact
    // credential fingerprints so pooling exercises real in-band windows.
    for (id, used) in [("claude-public", 25.0), ("claude-private", 75.0)] {
        let base = host
            .quota_snapshot(
                &admin,
                AiScope::new("org", "acme"),
                AiHarnessInstanceId::new(id).unwrap(),
            )
            .await
            .unwrap();
        host.apply_in_band_quota_update(AiHarnessQuotaUpdate {
            instance_id: AiHarnessInstanceId::new(id).unwrap(),
            driver_kind: AiHarnessDriverKind::claude_code(),
            checked_at: 1_700_000_100,
            credential_fingerprint: base.credential_fingerprint,
            needs_usage_access: None,
            zero_spend_cap: Some(true),
            unavailable: AiQuotaPatch::Clear,
            reset_credits: AiQuotaPatch::Unchanged,
            windows: vec![
                AiQuotaWindow::new(
                    "session_5h",
                    AiQuotaWindowKind::Session,
                    "5h Session",
                    None,
                    used,
                    Some(2_000_000),
                    Some(300),
                )
                .unwrap(),
            ],
            remove_window_ids: Vec::new(),
        })
        .await
        .unwrap();
    }

    let schema = build_schema(host, policy);

    // 1. Built-in Claude driver fails closed on startAiHarnessAuthFlow (B1/B2)
    let builtin_start = if is_pascal_case() {
        r#"mutation {
            StartAiHarnessAuthFlow(Input: { Scope: { Kind: "org", Id: "acme" }, InstanceId: "claude-public" }) {
                FlowId
            }
        }"#
    } else {
        r#"mutation {
            startAiHarnessAuthFlow(input: { scope: { kind: "org", id: "acme" }, instanceId: "claude-public" }) {
                flowId
            }
        }"#
    };
    let builtin_res = schema
        .execute(Request::new(builtin_start).data(admin.clone()))
        .await;
    assert!(
        !builtin_res.errors.is_empty(),
        "built-in claude driver must refuse unsupported interactive sign-in"
    );

    // 2. Custom interactive driver: admin sees interaction, read-only viewer does NOT (F3)
    let custom_start = if is_pascal_case() {
        r#"mutation {
            StartAiHarnessAuthFlow(Input: { Scope: { Kind: "org", Id: "acme" }, InstanceId: "custom-auth" }) {
                FlowId
                Status
                Interaction { Kind Url }
            }
        }"#
    } else {
        r#"mutation {
            startAiHarnessAuthFlow(input: { scope: { kind: "org", id: "acme" }, instanceId: "custom-auth" }) {
                flowId
                status
                interaction { kind url }
            }
        }"#
    };
    let admin_start = schema
        .execute(Request::new(custom_start).data(admin.clone()))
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

    let flow_query = if is_pascal_case() {
        r#"query {
            AiHarnessAuthFlow(Scope: { Kind: "org", Id: "acme" }, InstanceId: "custom-auth") {
                Status
                StatusMessage
                Interaction { Kind Url }
            }
        }"#
    } else {
        r#"query {
            aiHarnessAuthFlow(scope: { kind: "org", id: "acme" }, instanceId: "custom-auth") {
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
    // Viewer sees claude-public and custom-auth, NOT claude-private
    assert_eq!(viewer_harnesses.len(), 2);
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
