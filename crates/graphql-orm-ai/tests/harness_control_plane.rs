//! Contracts, quota math, security boundaries, and GraphQL surface tests for
//! the AI harness control plane (ADR-0016 Phase 1).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use agql_auth::{AccessTokenMetadata, AuthPrincipal, AuthUser, SessionContext};
use async_graphql::{EmptySubscription, Request, Schema};
use async_trait::async_trait;
use graphql_orm_ai::{
    AiError, AiHarnessAccountService, AiHarnessAccountStatusView, AiHarnessAuthCallbackSubmission,
    AiHarnessAuthCredentialEntry, AiHarnessAuthFlowState, AiHarnessAuthFlowStatus,
    AiHarnessAuthInteraction, AiHarnessAuthUrl, AiHarnessCapabilitiesView,
    AiHarnessControlPlaneAccessPolicy, AiHarnessControlPlaneAction,
    AiHarnessCredentialFieldDescriptor, AiHarnessCredentialFieldKind, AiHarnessCredentialOwner,
    AiHarnessDiscoveryService, AiHarnessDriverKind, AiHarnessHttpsUrl, AiHarnessInstallOrigin,
    AiHarnessInstanceId, AiHarnessInstanceLockRegistry, AiHarnessMaintenanceService,
    AiHarnessModelCapabilitiesView, AiHarnessModelCatalogEntry, AiHarnessModelCatalogService,
    AiHarnessMutationRoot, AiHarnessQueryRoot, AiHarnessQuotaService, AiHarnessQuotaSnapshot,
    AiHarnessQuotaUpdate, AiHarnessReadiness, AiHarnessUpdateAdvisory, AiHarnessUpdateArgvPlan,
    AiHarnessUpdateOutcome, AiHarnessUsageAccess, AiInstalledHarnessView, AiProviderOptionChoice,
    AiProviderOptionDescriptor, AiProviderOptionRole, AiQuotaPatch, AiQuotaResetCreditsView,
    AiQuotaUnavailableReason, AiQuotaWindow, AiQuotaWindowKind, AiScope,
    DenyAllAiHarnessControlPlaneAccessPolicy, ModelReasoningEffort, ModelReasoningEffortProfile,
    ai_control_plane_root_fields, apply_quota_update, authorize_harness_control_plane_action,
    pool_harness_quotas, resolve_quota_after_probe,
};
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;

const SAMPLE_SHA256: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn principal(subject: &str, roles: &[&str]) -> AuthPrincipal {
    AuthPrincipal::User(AuthUser {
        user_id: subject.to_owned(),
        session_id: Uuid::new_v4(),
        roles: roles.iter().map(|role| (*role).to_owned()).collect(),
        scopes: vec![],
        session: SessionContext::default(),
        token_claims: AccessTokenMetadata::default(),
    })
}

struct RoleBasedPolicy;

#[async_trait]
impl AiHarnessControlPlaneAccessPolicy for RoleBasedPolicy {
    async fn can_access_harness(
        &self,
        principal: &AuthPrincipal,
        _scope: &AiScope,
        _instance_id: Option<&AiHarnessInstanceId>,
        action: AiHarnessControlPlaneAction,
    ) -> bool {
        let has_role = |role: &str| match principal {
            AuthPrincipal::User(user) => user.roles.iter().any(|candidate| candidate == role),
            _ => false,
        };
        let is_admin = has_role("harness-admin");
        let is_reader = is_admin || has_role("harness-reader");
        match action {
            AiHarnessControlPlaneAction::ReadDiscovery
            | AiHarnessControlPlaneAction::ReadModelCatalog
            | AiHarnessControlPlaneAction::ReadUpdateAdvisory
            | AiHarnessControlPlaneAction::ReadAccountStatus
            | AiHarnessControlPlaneAction::ReadQuota => is_reader,
            AiHarnessControlPlaneAction::ManageUsageAccess
            | AiHarnessControlPlaneAction::ApplyUpdate
            | AiHarnessControlPlaneAction::ManageAccountAuth => is_admin,
            _ => false,
        }
    }
}

struct StubHarnessControlPlane {
    policy: Arc<dyn AiHarnessControlPlaneAccessPolicy>,
    locks: AiHarnessInstanceLockRegistry,
    usage_access: Mutex<BTreeMap<String, AiHarnessUsageAccess>>,
    last_callback: Mutex<Option<String>>,
    last_credentials: Mutex<Vec<(String, String)>>,
    invalid_advisory: Mutex<bool>,
    invalid_outcome_sha: Mutex<bool>,
}

impl StubHarnessControlPlane {
    fn new(policy: Arc<dyn AiHarnessControlPlaneAccessPolicy>) -> Self {
        let mut usage_access = BTreeMap::new();
        usage_access.insert("codex-primary".to_owned(), AiHarnessUsageAccess::Allowed);
        usage_access.insert("codex-secondary".to_owned(), AiHarnessUsageAccess::Allowed);
        Self {
            policy,
            locks: AiHarnessInstanceLockRegistry::new(),
            usage_access: Mutex::new(usage_access),
            last_callback: Mutex::new(None),
            last_credentials: Mutex::new(Vec::new()),
            invalid_advisory: Mutex::new(false),
            invalid_outcome_sha: Mutex::new(false),
        }
    }

    fn installed_view(&self, instance_id: &str) -> AiInstalledHarnessView {
        let usage_access = *self
            .usage_access
            .lock()
            .expect("usage_access lock")
            .get(instance_id)
            .unwrap_or(&AiHarnessUsageAccess::Unset);
        AiInstalledHarnessView {
            instance_id: instance_id.to_owned(),
            driver_kind: AiHarnessDriverKind::CODEX.to_owned(),
            display_name: format!("Codex ({instance_id})"),
            enabled: true,
            installed: true,
            observed_version: Some("0.42.0".to_owned()),
            readiness: AiHarnessReadiness::Ready,
            usage_access,
            capabilities: AiHarnessCapabilitiesView {
                supports_model_catalog: true,
                supports_update_check: true,
                supports_auto_update: true,
                supports_account_status: true,
                supports_interactive_login: true,
                supports_quota_probe: true,
                supports_local_execution: true,
            },
        }
    }
}

#[async_trait]
impl AiHarnessDiscoveryService for StubHarnessControlPlane {
    async fn list_harnesses(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Vec<AiInstalledHarnessView>, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            None,
            AiHarnessControlPlaneAction::ReadDiscovery,
        )
        .await?;
        Ok(vec![
            self.installed_view("codex-primary"),
            self.installed_view("codex-secondary"),
        ])
    }

    async fn set_usage_access(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
        usage_access: AiHarnessUsageAccess,
    ) -> Result<AiInstalledHarnessView, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ManageUsageAccess,
        )
        .await?;
        self.usage_access
            .lock()
            .expect("usage_access lock")
            .insert(instance_id.as_str().to_owned(), usage_access);
        Ok(self.installed_view(instance_id.as_str()))
    }
}

#[async_trait]
impl AiHarnessModelCatalogService for StubHarnessControlPlane {
    async fn list_models(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<Vec<AiHarnessModelCatalogEntry>, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ReadModelCatalog,
        )
        .await?;
        let profile = ModelReasoningEffortProfile::new(
            "gpt-5-codex",
            [
                ModelReasoningEffort::Low,
                ModelReasoningEffort::Medium,
                ModelReasoningEffort::High,
            ],
            ModelReasoningEffort::Medium,
        )
        .expect("profile should be valid");
        Ok(vec![AiHarnessModelCatalogEntry {
            model_id: "gpt-5-codex".to_owned(),
            display_name: "GPT-5 Codex".to_owned(),
            context_window: Some(256_000),
            max_output_tokens: Some(32_000),
            option_descriptors: vec![
                AiProviderOptionDescriptor::from_reasoning_effort_profile(
                    &profile,
                    Some(ModelReasoningEffort::High),
                ),
                AiProviderOptionDescriptor::Boolean {
                    id: "fast_mode".to_owned(),
                    label: "Fast Mode".to_owned(),
                    default_value: Some(false),
                    current_value: true,
                    role: AiProviderOptionRole::Mode,
                },
            ],
            capabilities: AiHarnessModelCapabilitiesView {
                streaming: true,
                image_input: true,
                file_input: false,
                custom_tools: true,
                structured_output: true,
                visible_reasoning_summaries: true,
                local: true,
            },
        }])
    }
}

#[async_trait]
impl AiHarnessMaintenanceService for StubHarnessControlPlane {
    async fn check_update(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessUpdateAdvisory, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ReadUpdateAdvisory,
        )
        .await?;
        if *self.invalid_advisory.lock().expect("invalid_advisory lock") {
            return Ok(AiHarnessUpdateAdvisory {
                instance_id: instance_id.into(),
                driver_kind: AiHarnessDriverKind::CODEX.to_owned(),
                current_version: Some("0.42.0".to_owned()),
                latest_version: Some("0.43.0".to_owned()),
                update_available: true,
                install_origin: AiHarnessInstallOrigin::WrapperScript,
                can_auto_update: true,
                manual_command_display_only: Some("update manually".to_owned()),
                checked_at: 1_700_000_000,
            });
        }
        Ok(AiHarnessUpdateAdvisory {
            instance_id: instance_id.into(),
            driver_kind: AiHarnessDriverKind::CODEX.to_owned(),
            current_version: Some("0.42.0".to_owned()),
            latest_version: Some("0.43.0".to_owned()),
            update_available: true,
            install_origin: AiHarnessInstallOrigin::NativeInstaller,
            can_auto_update: true,
            manual_command_display_only: Some("codex update".to_owned()),
            checked_at: 1_700_000_000,
        })
    }

    async fn apply_update(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessUpdateOutcome, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ApplyUpdate,
        )
        .await?;
        let _guard = self.locks.try_acquire(&instance_id)?;
        let digest = if *self
            .invalid_outcome_sha
            .lock()
            .expect("invalid_outcome_sha lock")
        {
            "not-a-sha256".to_owned()
        } else {
            SAMPLE_SHA256.to_owned()
        };
        Ok(AiHarnessUpdateOutcome {
            instance_id: instance_id.into(),
            driver_kind: AiHarnessDriverKind::CODEX.to_owned(),
            previous_version: Some("0.42.0".to_owned()),
            observed_version: "0.43.0".to_owned(),
            observed_binary_sha256: digest,
            install_origin: AiHarnessInstallOrigin::NativeInstaller,
            completed_at: 1_700_000_120,
        })
    }
}

#[async_trait]
impl AiHarnessAccountService for StubHarnessControlPlane {
    async fn account_status(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessAccountStatusView, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ReadAccountStatus,
        )
        .await?;
        Ok(AiHarnessAccountStatusView {
            instance_id: instance_id.into(),
            driver_kind: AiHarnessDriverKind::CODEX.to_owned(),
            signed_in: true,
            account_label: Some("user@example.com".to_owned()),
            plan_tier: Some("pro".to_owned()),
            credential_owner: AiHarnessCredentialOwner::HarnessProfileDir,
            checked_at: 1_700_000_000,
        })
    }

    async fn auth_flow_state(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessAuthFlowState, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ReadAccountStatus,
        )
        .await?;
        Ok(AiHarnessAuthFlowState {
            flow_id: Some("flow-1".to_owned()),
            instance_id: instance_id.into(),
            driver_kind: AiHarnessDriverKind::CODEX.to_owned(),
            status: AiHarnessAuthFlowStatus::Waiting,
            interaction: Some(AiHarnessAuthInteraction::Browser {
                url: AiHarnessAuthUrl::parse("http://127.0.0.1:1455/oauth/start")
                    .expect("loopback callback URL should be valid"),
                requires_consent: true,
                accepts_callback: true,
            }),
            status_message: Some("Complete sign-in in browser".to_owned()),
            updated_at: 1_700_000_050,
        })
    }

    async fn start_auth_flow(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessAuthFlowState, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ManageAccountAuth,
        )
        .await?;
        let _guard = self.locks.try_acquire(&instance_id)?;
        Ok(AiHarnessAuthFlowState {
            flow_id: Some("flow-2".to_owned()),
            instance_id: instance_id.into(),
            driver_kind: AiHarnessDriverKind::CODEX.to_owned(),
            status: AiHarnessAuthFlowStatus::Waiting,
            interaction: Some(AiHarnessAuthInteraction::DeviceCode {
                url: AiHarnessHttpsUrl::parse("https://auth.example.com/device")
                    .expect("https device URL should be valid"),
                user_code: "ABCD-EFGH".to_owned(),
            }),
            status_message: Some("Enter device code".to_owned()),
            updated_at: 1_700_000_060,
        })
    }

    async fn submit_auth_callback(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
        submission: AiHarnessAuthCallbackSubmission,
    ) -> Result<AiHarnessAuthFlowState, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ManageAccountAuth,
        )
        .await?;
        *self.last_callback.lock().expect("last_callback lock") =
            Some(submission.callback_payload().expose_secret().to_owned());
        Ok(AiHarnessAuthFlowState {
            flow_id: Some(submission.flow_id().to_owned()),
            instance_id: instance_id.into(),
            driver_kind: AiHarnessDriverKind::CODEX.to_owned(),
            status: AiHarnessAuthFlowStatus::Succeeded,
            interaction: None,
            status_message: Some("Signed in".to_owned()),
            updated_at: 1_700_000_070,
        })
    }

    async fn submit_auth_credentials(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
        flow_id: String,
        entries: Vec<AiHarnessAuthCredentialEntry>,
    ) -> Result<AiHarnessAuthFlowState, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ManageAccountAuth,
        )
        .await?;
        *self.last_credentials.lock().expect("last_credentials lock") = entries
            .iter()
            .map(|entry| {
                (
                    entry.field_id().to_owned(),
                    entry.value().expose_secret().to_owned(),
                )
            })
            .collect();
        Ok(AiHarnessAuthFlowState {
            flow_id: Some(flow_id),
            instance_id: instance_id.into(),
            driver_kind: AiHarnessDriverKind::CODEX.to_owned(),
            status: AiHarnessAuthFlowStatus::Succeeded,
            interaction: None,
            status_message: Some("Credentials accepted externally".to_owned()),
            updated_at: 1_700_000_080,
        })
    }

    async fn cancel_auth_flow(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
        flow_id: Option<String>,
    ) -> Result<AiHarnessAuthFlowState, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ManageAccountAuth,
        )
        .await?;
        Ok(AiHarnessAuthFlowState {
            flow_id,
            instance_id: instance_id.into(),
            driver_kind: AiHarnessDriverKind::CODEX.to_owned(),
            status: AiHarnessAuthFlowStatus::Cancelled,
            interaction: None,
            status_message: Some("Cancelled".to_owned()),
            updated_at: 1_700_000_090,
        })
    }

    async fn sign_out(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessAccountStatusView, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ManageAccountAuth,
        )
        .await?;
        Ok(AiHarnessAccountStatusView {
            instance_id: instance_id.into(),
            driver_kind: AiHarnessDriverKind::CODEX.to_owned(),
            signed_in: false,
            account_label: None,
            plan_tier: None,
            credential_owner: AiHarnessCredentialOwner::None,
            checked_at: 1_700_000_100,
        })
    }
}

#[async_trait]
impl AiHarnessQuotaService for StubHarnessControlPlane {
    async fn quota_snapshot(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessQuotaSnapshot, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ReadQuota,
        )
        .await?;
        Ok(AiHarnessQuotaSnapshot {
            instance_id: instance_id.into(),
            driver_kind: AiHarnessDriverKind::CODEX.to_owned(),
            checked_at: 1_700_000_000,
            credential_fingerprint: Some("fp-account-1".to_owned()),
            needs_usage_access: false,
            zero_spend_cap: false,
            unavailable: None,
            reset_credits: None,
            windows: vec![
                AiQuotaWindow::new(
                    "weekly",
                    AiQuotaWindowKind::Weekly,
                    "Weekly",
                    None,
                    48.0,
                    Some(1_700_100_000),
                    Some(10_080),
                )
                .expect("window should be valid"),
            ],
        })
    }

    async fn quota_snapshots(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        driver_kind: Option<AiHarnessDriverKind>,
    ) -> Result<Vec<AiHarnessQuotaSnapshot>, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            None,
            AiHarnessControlPlaneAction::ReadQuota,
        )
        .await?;
        let driver = driver_kind
            .map(String::from)
            .unwrap_or_else(|| AiHarnessDriverKind::CLAUDE_CODE.to_owned());
        Ok(vec![
            AiHarnessQuotaSnapshot {
                instance_id: "acct-a".to_owned(),
                driver_kind: driver.clone(),
                checked_at: 1_700_000_000,
                credential_fingerprint: Some("fp-a".to_owned()),
                needs_usage_access: false,
                zero_spend_cap: false,
                unavailable: None,
                reset_credits: None,
                windows: vec![
                    AiQuotaWindow::new(
                        "weekly",
                        AiQuotaWindowKind::Weekly,
                        "Weekly",
                        None,
                        48.0, // 52% left
                        Some(1_700_300_000),
                        Some(10_080),
                    )
                    .expect("window"),
                ],
            },
            AiHarnessQuotaSnapshot {
                instance_id: "acct-b".to_owned(),
                driver_kind: driver,
                checked_at: 1_700_000_000,
                credential_fingerprint: Some("fp-b".to_owned()),
                needs_usage_access: false,
                zero_spend_cap: false,
                unavailable: None,
                reset_credits: None,
                windows: vec![
                    AiQuotaWindow::new(
                        "weekly",
                        AiQuotaWindowKind::Weekly,
                        "Weekly",
                        None,
                        72.0, // 28% left
                        Some(1_700_180_000),
                        Some(10_080),
                    )
                    .expect("window"),
                ],
            },
        ])
    }
}

fn schema_with_stub(
    stub: Arc<StubHarnessControlPlane>,
) -> Schema<AiHarnessQueryRoot, AiHarnessMutationRoot, EmptySubscription> {
    Schema::build(AiHarnessQueryRoot, AiHarnessMutationRoot, EmptySubscription)
        .data(stub.clone() as Arc<dyn AiHarnessDiscoveryService>)
        .data(stub.clone() as Arc<dyn AiHarnessModelCatalogService>)
        .data(stub.clone() as Arc<dyn AiHarnessMaintenanceService>)
        .data(stub.clone() as Arc<dyn AiHarnessAccountService>)
        .data(stub as Arc<dyn AiHarnessQuotaService>)
        .finish()
}

#[test]
fn driver_kind_and_instance_id_validate_and_reject_unsafe_shapes() {
    assert_eq!(AiHarnessDriverKind::codex().as_str(), "codex");
    assert_eq!(AiHarnessDriverKind::claude_code().as_str(), "claude_code");
    assert_eq!(AiHarnessDriverKind::antigravity().as_str(), "antigravity");
    assert_eq!(AiHarnessDriverKind::grok_acp().as_str(), "grok_acp");
    assert!(AiHarnessDriverKind::new("custom-driver_2").is_ok());

    for invalid in ["", "Codex", "-codex", "codex/1", "codex 1", "a\nb"] {
        assert!(AiHarnessDriverKind::new(invalid).is_err(), "{invalid:?}");
        let json = serde_json::to_string(invalid).unwrap();
        assert!(
            serde_json::from_str::<AiHarnessDriverKind>(&json).is_err(),
            "serde must reject {invalid:?}"
        );
    }

    assert!(AiHarnessInstanceId::new("Codex.Work:1_a-b").is_ok());
    for invalid in [
        "",
        "../escape",
        "a..b",
        "a/b",
        "a\\b",
        ".hidden",
        "id with space",
    ] {
        assert!(AiHarnessInstanceId::new(invalid).is_err(), "{invalid:?}");
        let json = serde_json::to_string(invalid).unwrap();
        assert!(
            serde_json::from_str::<AiHarnessInstanceId>(&json).is_err(),
            "serde must reject {invalid:?}"
        );
    }
}

#[test]
fn auth_urls_enforce_https_and_exact_loopback_http_only() {
    for allowed in [
        "https://auth.example.com/authorize?state=abc",
        "http://127.0.0.1:1455/callback",
        "http://[::1]:8080/oauth/callback",
        "http://localhost:3000/callback",
        "http://LOCALHOST/callback",
    ] {
        assert!(AiHarnessAuthUrl::parse(allowed).is_ok(), "{allowed}");
    }

    for refused in [
        "",
        "/relative/callback",
        "http://example.com/oauth",
        "http://127.0.0.2:1455/callback",
        "http://127.0.0.1.evil.com/callback",
        "http://localhost.evil.com/callback",
        "http://[::ffff:127.0.0.1]:1455/callback",
        "https://user:pass@auth.example.com/authorize",
        "http://user@127.0.0.1:1455/callback",
        "javascript:alert(1)",
        "file:///etc/passwd",
        "data:text/html,hello",
        "https://auth.example.com/\nfoo",
        "https://auth.example.com/\u{202E}evil",
    ] {
        assert!(AiHarnessAuthUrl::parse(refused).is_err(), "{refused:?}");
    }

    assert!(AiHarnessHttpsUrl::parse("https://auth.example.com/device").is_ok());
    for refused in [
        "http://127.0.0.1:1455/device",
        "http://localhost/device",
        "http://[::1]/device",
        "https://user@auth.example.com/device",
        "ftp://auth.example.com/device",
    ] {
        assert!(AiHarnessHttpsUrl::parse(refused).is_err(), "{refused:?}");
    }
}

#[test]
fn update_argv_plan_and_advisory_enforce_verified_origins_and_no_shell() {
    let plan = AiHarnessUpdateArgvPlan::new(
        AiHarnessInstallOrigin::Npm,
        "/usr/bin/npm",
        vec![
            "install".to_owned(),
            "-g".to_owned(),
            "@example/cli".to_owned(),
        ],
    )
    .expect("verified npm plan should succeed");
    assert_eq!(plan.install_origin(), AiHarnessInstallOrigin::Npm);
    assert_eq!(plan.executable(), "/usr/bin/npm");
    assert_eq!(plan.args().len(), 3);

    for non_updatable in [
        AiHarnessInstallOrigin::SystemPackageManager,
        AiHarnessInstallOrigin::WrapperScript,
        AiHarnessInstallOrigin::ContainerImmutable,
        AiHarnessInstallOrigin::Unknown,
    ] {
        assert!(!non_updatable.allows_reviewed_auto_update());
        assert!(
            AiHarnessUpdateArgvPlan::new(non_updatable, "/usr/bin/tool", vec![]).is_err(),
            "{non_updatable:?}"
        );
    }

    for bad_exe in [
        "/bin/sh",
        "/usr/bin/bash",
        "/bin/zsh",
        "/usr/bin/pwsh",
        "relative/tool",
        "/usr/bin/../bin/tool",
        "/usr/bin/./tool",
        "/usr/bin/tool\u{202E}x",
    ] {
        assert!(
            AiHarnessUpdateArgvPlan::new(AiHarnessInstallOrigin::NativeInstaller, bad_exe, vec![])
                .is_err(),
            "{bad_exe:?}"
        );
    }

    let bad_outcome = AiHarnessUpdateOutcome {
        instance_id: "codex-1".to_owned(),
        driver_kind: "codex".to_owned(),
        previous_version: Some("1.0.0".to_owned()),
        observed_version: "1.1.0".to_owned(),
        observed_binary_sha256: "short".to_owned(),
        install_origin: AiHarnessInstallOrigin::NativeInstaller,
        completed_at: 1_700_000_000,
    };
    assert!(bad_outcome.validate().is_err());
}

#[test]
fn option_descriptor_generalizes_reasoning_profile_and_validates_choices() {
    let profile = ModelReasoningEffortProfile::new(
        "gpt-5-codex",
        [ModelReasoningEffort::Low, ModelReasoningEffort::High],
        ModelReasoningEffort::Low,
    )
    .unwrap();
    let descriptor = AiProviderOptionDescriptor::from_reasoning_effort_profile(
        &profile,
        Some(ModelReasoningEffort::High),
    );
    descriptor.validate().unwrap();
    let view = descriptor.to_view();
    assert_eq!(view.id, "reasoning_effort");
    assert_eq!(view.role, AiProviderOptionRole::Reasoning);
    assert_eq!(view.default_value.as_deref(), Some("low"));
    assert_eq!(view.current_value.as_deref(), Some("high"));

    let unsupported_current = AiProviderOptionDescriptor::from_reasoning_effort_profile(
        &profile,
        Some(ModelReasoningEffort::Ultra),
    );
    assert_eq!(unsupported_current.to_view().current_value, None);

    let invalid_default = AiProviderOptionDescriptor::Select {
        id: "mode".to_owned(),
        label: "Mode".to_owned(),
        options: vec![AiProviderOptionChoice {
            value: "plan".to_owned(),
            label: "Plan".to_owned(),
            description: None,
        }],
        default_value: Some("nonexistent".to_owned()),
        current_value: None,
        role: AiProviderOptionRole::Mode,
    };
    assert!(invalid_default.validate().is_err());
}

#[test]
fn auth_submissions_redact_debug_and_single_flight_locks_serialize_per_instance() {
    let callback = AiHarnessAuthCallbackSubmission::new(
        "flow-99",
        SecretString::from("https://127.0.0.1:1455/cb?code=SUPER_SECRET_OAUTH_CODE"),
    )
    .unwrap();
    let callback_debug = format!("{callback:?}");
    assert!(!callback_debug.contains("SUPER_SECRET_OAUTH_CODE"));
    assert!(callback_debug.contains("REDACTED"));

    let entry = AiHarnessAuthCredentialEntry::new("api_key", SecretString::from("sk-super-secret"))
        .unwrap();
    let entry_debug = format!("{entry:?}");
    assert!(!entry_debug.contains("sk-super-secret"));
    assert!(entry_debug.contains("REDACTED"));

    let bad_state = AiHarnessAuthFlowState {
        flow_id: Some("flow-99".to_owned()),
        instance_id: "codex-1".to_owned(),
        driver_kind: "codex".to_owned(),
        status: AiHarnessAuthFlowStatus::Succeeded,
        interaction: Some(AiHarnessAuthInteraction::Credentials {
            fields: vec![AiHarnessCredentialFieldDescriptor {
                id: "api_key".to_owned(),
                label: "API Key".to_owned(),
                kind: AiHarnessCredentialFieldKind::Secret,
                required: true,
                placeholder: None,
            }],
        }),
        status_message: None,
        updated_at: 1_700_000_000,
    };
    assert!(bad_state.validate().is_err());

    let registry = AiHarnessInstanceLockRegistry::new();
    let first = AiHarnessInstanceId::new("codex-1").unwrap();
    let second = AiHarnessInstanceId::new("codex-2").unwrap();
    let guard_first = registry.try_acquire(&first).expect("first lock succeeds");
    assert!(matches!(
        registry.try_acquire(&first),
        Err(AiError::Conflict)
    ));
    let _guard_second = registry
        .try_acquire(&second)
        .expect("distinct instance is independent");
    drop(guard_first);
    assert!(registry.try_acquire(&first).is_ok());
}

#[test]
fn quota_sparse_merge_transient_retention_fingerprint_reset_and_pooling_work() {
    // Clamping and non-finite rejection.
    let clamped_low = AiQuotaWindow::new(
        "session",
        AiQuotaWindowKind::Session,
        "Session",
        None,
        -10.0,
        Some(1_700_010_000),
        Some(300),
    )
    .unwrap();
    assert_eq!(clamped_low.used_percent, 0.0);
    assert_eq!(clamped_low.remaining_percent(), 100.0);

    let clamped_high = AiQuotaWindow::new(
        "weekly",
        AiQuotaWindowKind::Weekly,
        "Weekly",
        None,
        142.0,
        Some(1_700_200_000),
        Some(10_080),
    )
    .unwrap();
    assert_eq!(clamped_high.used_percent, 100.0);
    assert!(
        AiQuotaWindow::new(
            "bad",
            AiQuotaWindowKind::Session,
            "Bad",
            None,
            f64::NAN,
            None,
            None
        )
        .is_err()
    );

    let initial = AiHarnessQuotaSnapshot {
        instance_id: "claude-1".to_owned(),
        driver_kind: "claude_code".to_owned(),
        checked_at: 1_700_000_000,
        credential_fingerprint: Some("fp-1".to_owned()),
        needs_usage_access: false,
        zero_spend_cap: false,
        unavailable: None,
        reset_credits: Some(AiQuotaResetCreditsView {
            available: true,
            remaining_credits: Some(2),
            resets_at: Some(1_700_500_000),
        }),
        windows: vec![
            AiQuotaWindow::new(
                "session",
                AiQuotaWindowKind::Session,
                "Session",
                None,
                20.0,
                Some(1_700_010_000),
                Some(300),
            )
            .unwrap(),
            AiQuotaWindow::new(
                "weekly",
                AiQuotaWindowKind::Weekly,
                "Weekly",
                None,
                48.0,
                Some(1_700_300_000),
                Some(10_080),
            )
            .unwrap(),
        ],
    };

    // Sparse update updates only "session" and preserves "weekly" and reset_credits.
    let updated = apply_quota_update(
        Some(&initial),
        AiHarnessQuotaUpdate {
            instance_id: AiHarnessInstanceId::new("claude-1").unwrap(),
            driver_kind: AiHarnessDriverKind::claude_code(),
            checked_at: 1_700_000_100,
            credential_fingerprint: Some("fp-1".to_owned()),
            needs_usage_access: None,
            zero_spend_cap: None,
            unavailable: AiQuotaPatch::Unchanged,
            reset_credits: AiQuotaPatch::Unchanged,
            windows: vec![
                AiQuotaWindow::new(
                    "session",
                    AiQuotaWindowKind::Session,
                    "Session",
                    None,
                    35.0,
                    Some(1_700_010_000),
                    Some(300),
                )
                .unwrap(),
            ],
            remove_window_ids: vec![],
        },
    )
    .unwrap();
    assert_eq!(updated.windows.len(), 2);
    assert_eq!(updated.windows[0].id, "session");
    assert_eq!(updated.windows[0].used_percent, 35.0);
    assert_eq!(updated.windows[1].id, "weekly");
    assert_eq!(updated.windows[1].used_percent, 48.0);
    assert!(updated.reset_credits.is_some());

    // Transient ProbeFailed retains previous bars when credential fingerprint matches.
    let failed_probe = AiHarnessQuotaSnapshot {
        instance_id: "claude-1".to_owned(),
        driver_kind: "claude_code".to_owned(),
        checked_at: 1_700_000_200,
        credential_fingerprint: Some("fp-1".to_owned()),
        needs_usage_access: false,
        zero_spend_cap: false,
        unavailable: Some(AiQuotaUnavailableReason::ProbeFailed),
        reset_credits: None,
        windows: vec![],
    };
    let retained = resolve_quota_after_probe(Some(&updated), failed_probe).unwrap();
    assert_eq!(
        retained.unavailable,
        Some(AiQuotaUnavailableReason::ProbeFailed)
    );
    assert_eq!(retained.checked_at, 1_700_000_100);
    assert_eq!(retained.windows.len(), 2);

    // Credential fingerprint change clears stale bars immediately even on ProbeFailed.
    let swapped_account_probe = AiHarnessQuotaSnapshot {
        instance_id: "claude-1".to_owned(),
        driver_kind: "claude_code".to_owned(),
        checked_at: 1_700_000_300,
        credential_fingerprint: Some("fp-2".to_owned()),
        needs_usage_access: false,
        zero_spend_cap: false,
        unavailable: Some(AiQuotaUnavailableReason::ProbeFailed),
        reset_credits: None,
        windows: vec![],
    };
    let cleared = resolve_quota_after_probe(Some(&updated), swapped_account_probe).unwrap();
    assert!(cleared.windows.is_empty());
    assert!(cleared.reset_credits.is_none());

    // Multi-instance pooling across healthy, stale-retained, consent-blocked, and unsupported instances.
    let second = AiHarnessQuotaSnapshot {
        instance_id: "claude-2".to_owned(),
        driver_kind: "claude_code".to_owned(),
        checked_at: 1_700_000_100,
        credential_fingerprint: Some("fp-other".to_owned()),
        needs_usage_access: false,
        zero_spend_cap: false,
        unavailable: None,
        reset_credits: None,
        windows: vec![
            AiQuotaWindow::new(
                "weekly",
                AiQuotaWindowKind::Weekly,
                "Weekly",
                None,
                72.0, // 28% left
                Some(1_700_180_000),
                Some(10_080),
            )
            .unwrap(),
        ],
    };
    let consent_blocked = AiHarnessQuotaSnapshot {
        instance_id: "claude-3".to_owned(),
        driver_kind: "claude_code".to_owned(),
        checked_at: 1_700_000_100,
        credential_fingerprint: None,
        needs_usage_access: true,
        zero_spend_cap: false,
        unavailable: None,
        reset_credits: None,
        windows: vec![],
    };
    let unsupported = AiHarnessQuotaSnapshot {
        instance_id: "claude-4".to_owned(),
        driver_kind: "claude_code".to_owned(),
        checked_at: 1_700_000_100,
        credential_fingerprint: None,
        needs_usage_access: false,
        zero_spend_cap: false,
        unavailable: Some(AiQuotaUnavailableReason::Unsupported),
        reset_credits: None,
        windows: vec![],
    };

    let pooled = pool_harness_quotas(
        AiHarnessDriverKind::claude_code(),
        &[second, retained, consent_blocked, unsupported],
    )
    .unwrap();
    assert_eq!(pooled.total_instance_count, 4);
    assert_eq!(pooled.contributing_instance_count, 2);
    assert_eq!(pooled.needs_usage_access_count, 1);
    assert_eq!(pooled.unavailable_instance_count, 1);
    let weekly = pooled
        .windows
        .iter()
        .find(|window| window.window_id == "weekly")
        .expect("weekly window should be pooled");
    assert_eq!(weekly.instance_count, 2);
    // (52% + 28%) / 2 = 40% left; 60% used; next reset regains 72% / 2 = 36%.
    assert!((weekly.pooled_remaining_percent - 40.0).abs() < 1e-9);
    assert!((weekly.pooled_used_percent - 60.0).abs() < 1e-9);
    assert_eq!(weekly.next_reset_at, Some(1_700_180_000));
    assert!((weekly.next_reset_gain_percent.unwrap() - 36.0).abs() < 1e-9);
    assert_eq!(weekly.instances[0].instance_id, "claude-1");
    assert!(weekly.instances[0].stale);
    assert_eq!(weekly.instances[1].instance_id, "claude-2");
    assert!(!weekly.instances[1].stale);
}

#[test]
fn all_harness_roots_are_registered_as_control_plane_fields() {
    let fields = ai_control_plane_root_fields();
    #[cfg(not(graphql_case_pascal))]
    let expected = [
        "aiHarnesses",
        "aiHarnessModels",
        "aiHarnessUpdateAdvisory",
        "aiHarnessAccountStatus",
        "aiHarnessAuthFlow",
        "aiHarnessQuota",
        "aiHarnessQuotas",
        "aiHarnessPooledQuota",
        "setAiHarnessUsageAccess",
        "applyAiHarnessUpdate",
        "startAiHarnessAuthFlow",
        "submitAiHarnessAuthCallback",
        "submitAiHarnessAuthCredentials",
        "cancelAiHarnessAuthFlow",
        "signOutAiHarnessAccount",
    ];
    #[cfg(graphql_case_pascal)]
    let expected = [
        "AiHarnesses",
        "AiHarnessModels",
        "AiHarnessUpdateAdvisory",
        "AiHarnessAccountStatus",
        "AiHarnessAuthFlow",
        "AiHarnessQuota",
        "AiHarnessQuotas",
        "AiHarnessPooledQuota",
        "SetAiHarnessUsageAccess",
        "ApplyAiHarnessUpdate",
        "StartAiHarnessAuthFlow",
        "SubmitAiHarnessAuthCallback",
        "SubmitAiHarnessAuthCredentials",
        "CancelAiHarnessAuthFlow",
        "SignOutAiHarnessAccount",
    ];
    for field in expected {
        assert!(
            fields.contains(field),
            "missing harness control-plane root field {field}"
        );
    }
}

#[tokio::test]
async fn graphql_control_plane_enforces_auth_validation_and_redaction() {
    let stub = Arc::new(StubHarnessControlPlane::new(Arc::new(RoleBasedPolicy)));
    let schema = schema_with_stub(stub.clone());

    #[cfg(not(graphql_case_pascal))]
    let read_query = r#"{
        aiHarnesses(scope: { kind: "project", id: "p1" }) {
            instanceId driverKind readiness usageAccess capabilities { supportsQuotaProbe }
        }
        aiHarnessModels(scope: { kind: "project", id: "p1" }, instanceId: "codex-primary") {
            modelId optionDescriptors { id kind role defaultValue currentValue currentBool }
        }
        aiHarnessUpdateAdvisory(scope: { kind: "project", id: "p1" }, instanceId: "codex-primary") {
            installOrigin canAutoUpdate updateAvailable
        }
        aiHarnessAccountStatus(scope: { kind: "project", id: "p1" }, instanceId: "codex-primary") {
            signedIn accountLabel planTier credentialOwner
        }
        aiHarnessAuthFlow(scope: { kind: "project", id: "p1" }, instanceId: "codex-primary") {
            flowId status interaction { kind url requiresConsent acceptsCallback }
        }
        aiHarnessQuota(scope: { kind: "project", id: "p1" }, instanceId: "codex-primary") {
            instanceId windows { id usedPercent }
        }
        aiHarnessQuotas(scope: { kind: "project", id: "p1" }, driverKind: "claude_code") {
            instanceId driverKind
        }
        aiHarnessPooledQuota(scope: { kind: "project", id: "p1" }, driverKind: "claude_code") {
            driverKind contributingInstanceCount windows { windowId pooledRemainingPercent nextResetGainPercent }
        }
    }"#;
    #[cfg(graphql_case_pascal)]
    let read_query = r#"{
        AiHarnesses(Scope: { Kind: "project", Id: "p1" }) {
            InstanceId DriverKind Readiness UsageAccess Capabilities { SupportsQuotaProbe }
        }
        AiHarnessModels(Scope: { Kind: "project", Id: "p1" }, InstanceId: "codex-primary") {
            ModelId OptionDescriptors { Id Kind Role DefaultValue CurrentValue CurrentBool }
        }
        AiHarnessUpdateAdvisory(Scope: { Kind: "project", Id: "p1" }, InstanceId: "codex-primary") {
            InstallOrigin CanAutoUpdate UpdateAvailable
        }
        AiHarnessAccountStatus(Scope: { Kind: "project", Id: "p1" }, InstanceId: "codex-primary") {
            SignedIn AccountLabel PlanTier CredentialOwner
        }
        AiHarnessAuthFlow(Scope: { Kind: "project", Id: "p1" }, InstanceId: "codex-primary") {
            FlowId Status Interaction { Kind Url RequiresConsent AcceptsCallback }
        }
        AiHarnessQuota(Scope: { Kind: "project", Id: "p1" }, InstanceId: "codex-primary") {
            InstanceId Windows { Id UsedPercent }
        }
        AiHarnessQuotas(Scope: { Kind: "project", Id: "p1" }, DriverKind: "claude_code") {
            InstanceId DriverKind
        }
        AiHarnessPooledQuota(Scope: { Kind: "project", Id: "p1" }, DriverKind: "claude_code") {
            DriverKind ContributingInstanceCount Windows { WindowId PooledRemainingPercent NextResetGainPercent }
        }
    }"#;

    // Unauthenticated requests fail closed.
    let unauthenticated = schema.execute(read_query).await;
    assert!(!unauthenticated.errors.is_empty());

    // Reader principal succeeds on all read queries.
    let reader_res = schema
        .execute(Request::new(read_query).data(principal("reader-1", &["harness-reader"])))
        .await;
    assert!(reader_res.errors.is_empty(), "{:?}", reader_res.errors);
    let data = reader_res.data.into_json().unwrap();
    #[cfg(not(graphql_case_pascal))]
    let pooled = &data["aiHarnessPooledQuota"]["windows"][0]["pooledRemainingPercent"];
    #[cfg(graphql_case_pascal)]
    let pooled = &data["AiHarnessPooledQuota"]["Windows"][0]["PooledRemainingPercent"];
    assert!((pooled.as_f64().unwrap() - 40.0).abs() < 1e-9);

    // Reader cannot run admin mutations (fail-closed AI_FORBIDDEN).
    #[cfg(not(graphql_case_pascal))]
    let update_mutation = r#"mutation {
        applyAiHarnessUpdate(input: { scope: { kind: "project", id: "p1" }, instanceId: "codex-primary" }) {
            observedVersion observedBinarySha256 installOrigin
        }
    }"#;
    #[cfg(graphql_case_pascal)]
    let update_mutation = r#"mutation {
        ApplyAiHarnessUpdate(Input: { Scope: { Kind: "project", Id: "p1" }, InstanceId: "codex-primary" }) {
            ObservedVersion ObservedBinarySha256 InstallOrigin
        }
    }"#;
    let denied = schema
        .execute(Request::new(update_mutation).data(principal("reader-1", &["harness-reader"])))
        .await;
    assert_eq!(denied.errors.len(), 1);
    assert_eq!(
        denied.errors[0]
            .extensions
            .as_ref()
            .and_then(|ext| ext.get("code")),
        Some(&async_graphql::Value::String("AI_FORBIDDEN".to_owned()))
    );

    // Admin executes update, consent update, auth flow lifecycle, and sign-out.
    let admin = principal("admin-1", &["harness-admin"]);
    let applied = schema
        .execute(Request::new(update_mutation).data(admin.clone()))
        .await;
    assert!(applied.errors.is_empty(), "{:?}", applied.errors);

    #[cfg(not(graphql_case_pascal))]
    let lifecycle_mutation = r#"mutation {
        setAiHarnessUsageAccess(input: { scope: { kind: "project", id: "p1" }, instanceId: "codex-primary", usageAccess: DENIED }) {
            usageAccess
        }
        startAiHarnessAuthFlow(input: { scope: { kind: "project", id: "p1" }, instanceId: "codex-primary" }) {
            flowId status interaction { kind url userCode }
        }
        submitAiHarnessAuthCallback(input: { scope: { kind: "project", id: "p1" }, instanceId: "codex-primary", flowId: "flow-2", callbackPayload: "cb-secret-1" }) {
            status
        }
        submitAiHarnessAuthCredentials(input: { scope: { kind: "project", id: "p1" }, instanceId: "codex-primary", flowId: "flow-2", entries: [{ fieldId: "api_key", value: "sk-live-test" }] }) {
            status
        }
        cancelAiHarnessAuthFlow(input: { scope: { kind: "project", id: "p1" }, instanceId: "codex-primary", flowId: "flow-2" }) {
            status
        }
        signOutAiHarnessAccount(input: { scope: { kind: "project", id: "p1" }, instanceId: "codex-primary" }) {
            signedIn credentialOwner
        }
    }"#;
    #[cfg(graphql_case_pascal)]
    let lifecycle_mutation = r#"mutation {
        SetAiHarnessUsageAccess(Input: { Scope: { Kind: "project", Id: "p1" }, InstanceId: "codex-primary", UsageAccess: Denied }) {
            UsageAccess
        }
        StartAiHarnessAuthFlow(Input: { Scope: { Kind: "project", Id: "p1" }, InstanceId: "codex-primary" }) {
            FlowId Status Interaction { Kind Url UserCode }
        }
        SubmitAiHarnessAuthCallback(Input: { Scope: { Kind: "project", Id: "p1" }, InstanceId: "codex-primary", FlowId: "flow-2", CallbackPayload: "cb-secret-1" }) {
            Status
        }
        SubmitAiHarnessAuthCredentials(Input: { Scope: { Kind: "project", Id: "p1" }, InstanceId: "codex-primary", FlowId: "flow-2", Entries: [{ FieldId: "api_key", Value: "sk-live-test" }] }) {
            Status
        }
        CancelAiHarnessAuthFlow(Input: { Scope: { Kind: "project", Id: "p1" }, InstanceId: "codex-primary", FlowId: "flow-2" }) {
            Status
        }
        SignOutAiHarnessAccount(Input: { Scope: { Kind: "project", Id: "p1" }, InstanceId: "codex-primary" }) {
            SignedIn CredentialOwner
        }
    }"#;
    let lifecycle_res = schema
        .execute(Request::new(lifecycle_mutation).data(admin.clone()))
        .await;
    assert!(
        lifecycle_res.errors.is_empty(),
        "{:?}",
        lifecycle_res.errors
    );
    assert_eq!(
        stub.last_callback.lock().expect("callback lock").as_deref(),
        Some("cb-secret-1")
    );
    assert_eq!(
        stub.last_credentials
            .lock()
            .expect("credentials lock")
            .as_slice(),
        &[("api_key".to_owned(), "sk-live-test".to_owned())]
    );

    // GraphQL boundary rejects service outputs that violate security invariants:
    // 1. WrapperScript advertising can_auto_update = true.
    *stub.invalid_advisory.lock().expect("invalid_advisory lock") = true;
    #[cfg(not(graphql_case_pascal))]
    let advisory_query = r#"{ aiHarnessUpdateAdvisory(scope: { kind: "project", id: "p1" }, instanceId: "codex-primary") { canAutoUpdate } }"#;
    #[cfg(graphql_case_pascal)]
    let advisory_query = r#"{ AiHarnessUpdateAdvisory(Scope: { Kind: "project", Id: "p1" }, InstanceId: "codex-primary") { CanAutoUpdate } }"#;
    let bad_advisory_res = schema
        .execute(Request::new(advisory_query).data(admin.clone()))
        .await;
    assert_eq!(bad_advisory_res.errors.len(), 1);
    *stub.invalid_advisory.lock().expect("invalid_advisory lock") = false;

    // 2. apply_update missing valid post-update SHA-256 digest.
    *stub
        .invalid_outcome_sha
        .lock()
        .expect("invalid_outcome_sha lock") = true;
    let bad_outcome_res = schema
        .execute(Request::new(update_mutation).data(admin.clone()))
        .await;
    assert_eq!(bad_outcome_res.errors.len(), 1);
    *stub
        .invalid_outcome_sha
        .lock()
        .expect("invalid_outcome_sha lock") = false;

    // DenyAll default policy denies every action.
    let deny_all = Arc::new(StubHarnessControlPlane::new(Arc::new(
        DenyAllAiHarnessControlPlaneAccessPolicy,
    )));
    let deny_schema = schema_with_stub(deny_all);
    let denied_read = deny_schema
        .execute(Request::new(advisory_query).data(admin))
        .await;
    assert_eq!(denied_read.errors.len(), 1);
}
