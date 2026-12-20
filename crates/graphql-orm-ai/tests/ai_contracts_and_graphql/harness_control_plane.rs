//! Contracts, quota math, security boundaries, and GraphQL surface tests for
//! the AI harness control plane (ADR-0016 Phase 1).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agql_auth::{AccessTokenMetadata, AuthPrincipal, AuthUser, SessionContext};
use async_graphql::extensions::{Extension, ExtensionContext, ExtensionFactory, NextParseQuery};
use async_graphql::parser::types::ExecutableDocument;
use async_graphql::{EmptySubscription, Request, Schema, ServerResult, Variables};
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
    DenyAllAiHarnessControlPlaneAccessPolicy, MAX_AI_HARNESS_INSTANCES, MAX_AI_HARNESS_MODELS,
    MAX_AI_HARNESS_QUOTA_WINDOWS, ModelReasoningEffort, ModelReasoningEffortProfile,
    ai_control_plane_root_fields, apply_quota_update, pool_harness_quotas,
    resolve_quota_after_probe,
};
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;

const SAMPLE_SHA256: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const FP_1: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const FP_2: &str = "2222222222222222222222222222222222222222222222222222222222222222";
const FP_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const FP_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn principal(subject: &str, roles: &[&str]) -> AuthPrincipal {
    AuthPrincipal::from(
        AuthUser::new(subject.to_owned(), Uuid::new_v4())
            .with_roles(roles.iter().copied())
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                ..AccessTokenMetadata::default()
            }),
    )
}

fn error_code(response: &async_graphql::Response) -> Option<String> {
    response.errors.first().and_then(|err| {
        err.extensions
            .as_ref()
            .and_then(|ext| ext.get("code"))
            .and_then(|val| match val {
                async_graphql::Value::String(code) => Some(code.clone()),
                _ => None,
            })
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

/// Captures `ExtensionContext::stringify_execute_doc`, the redaction hook
/// used by async-graphql's Logger and Tracing extensions (upstream
/// OpenTelemetry separately records raw `graphql.variables` at span start).
struct DocumentCapture(Arc<Mutex<Vec<String>>>);
struct DocumentCaptureExt(Arc<Mutex<Vec<String>>>);

impl ExtensionFactory for DocumentCapture {
    fn create(&self) -> Arc<dyn Extension> {
        Arc::new(DocumentCaptureExt(self.0.clone()))
    }
}

#[async_trait]
impl Extension for DocumentCaptureExt {
    async fn parse_query(
        &self,
        ctx: &ExtensionContext<'_>,
        query: &str,
        variables: &Variables,
        next: NextParseQuery<'_>,
    ) -> ServerResult<ExecutableDocument> {
        let document = next.run(ctx, query, variables).await?;
        self.0
            .lock()
            .expect("capture lock")
            .push(ctx.stringify_execute_doc(&document, variables));
        Ok(document)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum FaultMode {
    #[default]
    None,
    InvalidAdvisoryOrigin,
    InvalidOutcomeSha,
    OversizeHarnesses,
    DuplicateHarnesses,
    OversizeModels,
    DuplicateModels,
    OversizeCatalogOptions,
    OversizeQuotas,
    DuplicateQuotas,
    MismatchedQuotaDriver,
    MismatchedPooledWindowKind,
}

/// Host stub that deliberately performs NO authorization of its own so tests
/// prove the library itself enforces `AiHarnessControlPlaneAccessPolicy`.
struct StubHarnessControlPlane {
    locks: AiHarnessInstanceLockRegistry,
    calls: AtomicUsize,
    usage_access: Mutex<BTreeMap<String, AiHarnessUsageAccess>>,
    last_callback: Mutex<Option<String>>,
    last_credentials: Mutex<Vec<(String, String)>>,
    fault: Mutex<FaultMode>,
}

impl StubHarnessControlPlane {
    fn new() -> Self {
        let mut usage_access = BTreeMap::new();
        usage_access.insert("codex-primary".to_owned(), AiHarnessUsageAccess::Allowed);
        usage_access.insert("codex-secondary".to_owned(), AiHarnessUsageAccess::Allowed);
        Self {
            locks: AiHarnessInstanceLockRegistry::new(),
            calls: AtomicUsize::new(0),
            usage_access: Mutex::new(usage_access),
            last_callback: Mutex::new(None),
            last_credentials: Mutex::new(Vec::new()),
            fault: Mutex::new(FaultMode::None),
        }
    }

    fn set_fault(&self, mode: FaultMode) {
        *self.fault.lock().expect("fault lock") = mode;
    }

    fn fault(&self) -> FaultMode {
        *self.fault.lock().expect("fault lock")
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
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
        _principal: &AuthPrincipal,
        _scope: AiScope,
    ) -> Result<Vec<AiInstalledHarnessView>, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match self.fault() {
            FaultMode::OversizeHarnesses => Ok((0..=MAX_AI_HARNESS_INSTANCES)
                .map(|idx| self.installed_view(&format!("codex-{idx}")))
                .collect()),
            FaultMode::DuplicateHarnesses => Ok(vec![
                self.installed_view("codex-primary"),
                self.installed_view("codex-primary"),
            ]),
            _ => Ok(vec![
                self.installed_view("codex-primary"),
                self.installed_view("codex-secondary"),
            ]),
        }
    }

    async fn set_usage_access(
        &self,
        _principal: &AuthPrincipal,
        _scope: AiScope,
        instance_id: AiHarnessInstanceId,
        usage_access: AiHarnessUsageAccess,
    ) -> Result<AiInstalledHarnessView, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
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
        _principal: &AuthPrincipal,
        _scope: AiScope,
        _instance_id: AiHarnessInstanceId,
    ) -> Result<Vec<AiHarnessModelCatalogEntry>, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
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
        let base_entry = |model_id: String| AiHarnessModelCatalogEntry {
            model_id,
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
        };
        match self.fault() {
            FaultMode::OversizeModels => Ok((0..=MAX_AI_HARNESS_MODELS)
                .map(|idx| base_entry(format!("model-{idx}")))
                .collect()),
            FaultMode::DuplicateModels => Ok(vec![
                base_entry("gpt-5-codex".to_owned()),
                base_entry("gpt-5-codex".to_owned()),
            ]),
            FaultMode::OversizeCatalogOptions => {
                // 40 models * 30 options = 1,200 options > MAX_AI_HARNESS_CATALOG_TOTAL_OPTIONS (1,024).
                Ok((0..40)
                    .map(|idx| AiHarnessModelCatalogEntry {
                        model_id: format!("model-{idx}"),
                        display_name: format!("Model {idx}"),
                        context_window: Some(128_000),
                        max_output_tokens: Some(16_000),
                        option_descriptors: (0..30)
                            .map(|opt| AiProviderOptionDescriptor::Boolean {
                                id: format!("opt_{opt}"),
                                label: format!("Option {opt}"),
                                default_value: Some(false),
                                current_value: false,
                                role: AiProviderOptionRole::Other,
                            })
                            .collect(),
                        capabilities: AiHarnessModelCapabilitiesView::default(),
                    })
                    .collect())
            }
            _ => Ok(vec![base_entry("gpt-5-codex".to_owned())]),
        }
    }
}

#[async_trait]
impl AiHarnessMaintenanceService for StubHarnessControlPlane {
    async fn check_update(
        &self,
        _principal: &AuthPrincipal,
        _scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessUpdateAdvisory, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fault() == FaultMode::InvalidAdvisoryOrigin {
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
        _principal: &AuthPrincipal,
        _scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessUpdateOutcome, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let _guard = self.locks.try_acquire(&instance_id)?;
        let digest = if self.fault() == FaultMode::InvalidOutcomeSha {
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
        _principal: &AuthPrincipal,
        _scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessAccountStatusView, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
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
        _principal: &AuthPrincipal,
        _scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessAuthFlowState, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(AiHarnessAuthFlowState {
            flow_id: Some("flow-1".to_owned()),
            instance_id: instance_id.into(),
            driver_kind: AiHarnessDriverKind::CODEX.to_owned(),
            status: AiHarnessAuthFlowStatus::Waiting,
            interaction: Some(AiHarnessAuthInteraction::Browser {
                url: AiHarnessAuthUrl::parse("http://127.0.0.1:1455/oauth/start?state=live-nonce")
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
        _principal: &AuthPrincipal,
        _scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessAuthFlowState, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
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
        _principal: &AuthPrincipal,
        _scope: AiScope,
        instance_id: AiHarnessInstanceId,
        submission: AiHarnessAuthCallbackSubmission,
    ) -> Result<AiHarnessAuthFlowState, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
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
        _principal: &AuthPrincipal,
        _scope: AiScope,
        instance_id: AiHarnessInstanceId,
        flow_id: String,
        entries: Vec<AiHarnessAuthCredentialEntry>,
    ) -> Result<AiHarnessAuthFlowState, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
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
        _principal: &AuthPrincipal,
        _scope: AiScope,
        instance_id: AiHarnessInstanceId,
        flow_id: Option<String>,
    ) -> Result<AiHarnessAuthFlowState, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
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
        _principal: &AuthPrincipal,
        _scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessAccountStatusView, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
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
        _principal: &AuthPrincipal,
        _scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessQuotaSnapshot, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(AiHarnessQuotaSnapshot {
            instance_id: instance_id.into(),
            driver_kind: AiHarnessDriverKind::CODEX.to_owned(),
            checked_at: 1_700_000_000,
            credential_fingerprint: Some(FP_1.to_owned()),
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
        _principal: &AuthPrincipal,
        _scope: AiScope,
        driver_kind: Option<AiHarnessDriverKind>,
    ) -> Result<Vec<AiHarnessQuotaSnapshot>, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let driver = driver_kind
            .map(String::from)
            .unwrap_or_else(|| AiHarnessDriverKind::CLAUDE_CODE.to_owned());
        match self.fault() {
            FaultMode::OversizeQuotas => Ok((0..=MAX_AI_HARNESS_INSTANCES)
                .map(|idx| AiHarnessQuotaSnapshot {
                    instance_id: format!("acct-{idx}"),
                    driver_kind: driver.clone(),
                    checked_at: 1_700_000_000,
                    credential_fingerprint: Some(FP_A.to_owned()),
                    needs_usage_access: false,
                    zero_spend_cap: false,
                    unavailable: None,
                    reset_credits: None,
                    windows: vec![],
                })
                .collect()),
            FaultMode::DuplicateQuotas => Ok(vec![
                AiHarnessQuotaSnapshot {
                    instance_id: "acct-dup".to_owned(),
                    driver_kind: driver.clone(),
                    checked_at: 1_700_000_000,
                    credential_fingerprint: Some(FP_A.to_owned()),
                    needs_usage_access: false,
                    zero_spend_cap: false,
                    unavailable: None,
                    reset_credits: None,
                    windows: vec![],
                },
                AiHarnessQuotaSnapshot {
                    instance_id: "acct-dup".to_owned(),
                    driver_kind: driver,
                    checked_at: 1_700_000_000,
                    credential_fingerprint: Some(FP_B.to_owned()),
                    needs_usage_access: false,
                    zero_spend_cap: false,
                    unavailable: None,
                    reset_credits: None,
                    windows: vec![],
                },
            ]),
            FaultMode::MismatchedQuotaDriver => Ok(vec![AiHarnessQuotaSnapshot {
                instance_id: "acct-wrong".to_owned(),
                driver_kind: AiHarnessDriverKind::GROK_ACP.to_owned(),
                checked_at: 1_700_000_000,
                credential_fingerprint: Some(FP_A.to_owned()),
                needs_usage_access: false,
                zero_spend_cap: false,
                unavailable: None,
                reset_credits: None,
                windows: vec![],
            }]),
            FaultMode::MismatchedPooledWindowKind => Ok(vec![
                AiHarnessQuotaSnapshot {
                    instance_id: "acct-a".to_owned(),
                    driver_kind: driver.clone(),
                    checked_at: 1_700_000_000,
                    credential_fingerprint: Some(FP_A.to_owned()),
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
                            40.0,
                            None,
                            None,
                        )
                        .unwrap(),
                    ],
                },
                AiHarnessQuotaSnapshot {
                    instance_id: "acct-b".to_owned(),
                    driver_kind: driver,
                    checked_at: 1_700_000_000,
                    credential_fingerprint: Some(FP_B.to_owned()),
                    needs_usage_access: false,
                    zero_spend_cap: false,
                    unavailable: None,
                    reset_credits: None,
                    windows: vec![
                        AiQuotaWindow::new(
                            "weekly",
                            AiQuotaWindowKind::Session,
                            "Weekly",
                            None,
                            50.0,
                            None,
                            None,
                        )
                        .unwrap(),
                    ],
                },
            ]),
            _ => Ok(vec![
                AiHarnessQuotaSnapshot {
                    instance_id: "acct-a".to_owned(),
                    driver_kind: driver.clone(),
                    checked_at: 1_700_000_000,
                    credential_fingerprint: Some(FP_A.to_owned()),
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
                    credential_fingerprint: Some(FP_B.to_owned()),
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
            ]),
        }
    }
}

fn schema_with(
    policy: Option<Arc<dyn AiHarnessControlPlaneAccessPolicy>>,
    stub: Arc<StubHarnessControlPlane>,
) -> Schema<AiHarnessQueryRoot, AiHarnessMutationRoot, EmptySubscription> {
    let mut builder = Schema::build(AiHarnessQueryRoot, AiHarnessMutationRoot, EmptySubscription)
        .data(stub.clone() as Arc<dyn AiHarnessDiscoveryService>)
        .data(stub.clone() as Arc<dyn AiHarnessModelCatalogService>)
        .data(stub.clone() as Arc<dyn AiHarnessMaintenanceService>)
        .data(stub.clone() as Arc<dyn AiHarnessAccountService>)
        .data(stub as Arc<dyn AiHarnessQuotaService>);
    if let Some(policy) = policy {
        builder = builder.data(policy);
    }
    builder.finish()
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
fn update_argv_plan_validates_characters_in_executable_and_arguments() {
    let origin = AiHarnessInstallOrigin::Npm;
    let executable = "/opt/café/工具/npm";
    AiHarnessUpdateArgvPlan::new(origin, executable, vec!["café-工具".to_owned()])
        .expect("ordinary non-ASCII paths and arguments are accepted");

    for ch in [
        '\r', '\n', '\x1b', '\0', '\x7f', '\u{0085}', '\u{200B}', '\u{202E}', '\u{2069}',
        '\u{FEFF}', '\u{2028}', '\u{2029}',
    ] {
        for (field, result) in [
            (
                "executable",
                AiHarnessUpdateArgvPlan::new(origin, format!("/opt/private{ch}value/npm"), vec![]),
            ),
            (
                "arguments",
                AiHarnessUpdateArgvPlan::new(origin, executable, vec![format!("private{ch}value")]),
            ),
        ] {
            assert!(
                matches!(result, Err(AiError::InvalidConfiguration(ref message))
                    if message.contains(field) && !message.contains("private")),
                "updater {field} must refuse {ch:?} and omit the value: {result:?}"
            );
        }
    }
}

#[test]
fn update_argv_plan_and_advisory_enforce_verified_origins_allowlists_and_no_launchers() {
    // Valid origin-bound plans.
    let npm_plan = AiHarnessUpdateArgvPlan::new(
        AiHarnessInstallOrigin::Npm,
        "/usr/bin/npm",
        vec![
            "install".to_owned(),
            "-g".to_owned(),
            "@example/cli".to_owned(),
        ],
    )
    .expect("verified npm plan should succeed");
    assert_eq!(npm_plan.install_origin(), AiHarnessInstallOrigin::Npm);
    assert_eq!(npm_plan.executable(), "/usr/bin/npm");
    assert_eq!(npm_plan.args().len(), 3);

    assert!(
        AiHarnessUpdateArgvPlan::new(
            AiHarnessInstallOrigin::Mise,
            "/usr/local/bin/mise",
            vec!["upgrade".to_owned(), "codex".to_owned()],
        )
        .is_ok()
    );
    assert!(
        AiHarnessUpdateArgvPlan::new(
            AiHarnessInstallOrigin::NativeInstaller,
            "/usr/local/bin/codex",
            vec!["update".to_owned()],
        )
        .is_ok()
    );

    // Npm and Mise refuse any executable basename other than npm/mise.
    assert!(
        AiHarnessUpdateArgvPlan::new(
            AiHarnessInstallOrigin::Npm,
            "/usr/local/bin/other-tool",
            vec![],
        )
        .is_err()
    );
    assert!(
        AiHarnessUpdateArgvPlan::new(AiHarnessInstallOrigin::Mise, "/usr/bin/npm", vec![]).is_err()
    );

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

    // F4 regression: shells, suffixed shells, env/busybox/toybox/sudo/doas/su launchers,
    // and scripting interpreters (python*, perl, ruby, node, etc.) are all refused.
    for origin in [
        AiHarnessInstallOrigin::Npm,
        AiHarnessInstallOrigin::Mise,
        AiHarnessInstallOrigin::NativeInstaller,
    ] {
        for (bad_exe, args) in [
            ("/usr/bin/env", vec!["sh", "-c", "id"]),
            ("/bin/busybox", vec!["sh", "-c", "id"]),
            ("/usr/bin/toybox", vec!["sh", "-c", "id"]),
            ("/usr/bin/python3", vec!["-c", "import os; os.system('id')"]),
            ("/usr/bin/python3.12", vec!["-c", "print(1)"]),
            ("/usr/bin/perl", vec!["-e", "system('id')"]),
            ("/usr/bin/ruby", vec!["-e", "system('id')"]),
            ("/usr/bin/node", vec!["-e", "process.exit(0)"]),
            ("/usr/bin/sudo", vec!["/bin/sh", "-c", "id"]),
            ("/usr/bin/doas", vec!["/bin/sh", "-c", "id"]),
            ("/bin/su", vec!["-c", "id"]),
            ("/bin/bash.real", vec!["-c", "id"]),
            ("/bin/sh.distrib", vec!["-c", "id"]),
            ("/bin/sh", vec![]),
            ("/usr/bin/bash", vec![]),
            ("/bin/zsh", vec![]),
            ("/usr/bin/pwsh", vec![]),
            ("/usr/local/bin/wrapper.sh", vec![]),
            ("relative/tool", vec![]),
            ("/usr/bin/../bin/tool", vec![]),
            ("/usr/bin/./tool", vec![]),
            ("/usr/bin/tool\u{202E}x", vec![]),
        ] {
            assert!(
                AiHarnessUpdateArgvPlan::new(origin, bad_exe, args.into_iter().map(str::to_owned),)
                    .is_err(),
                "{origin:?} must reject {bad_exe:?}"
            );
        }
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
fn manual_update_command_rejects_unicode_line_and_paragraph_separators() {
    let mut advisory = AiHarnessUpdateAdvisory {
        instance_id: "codex-1".to_owned(),
        driver_kind: "codex".to_owned(),
        current_version: Some("1.0.0".to_owned()),
        latest_version: Some("1.1.0".to_owned()),
        update_available: true,
        install_origin: AiHarnessInstallOrigin::Npm,
        can_auto_update: false,
        manual_command_display_only: Some("npm install -g @example/cli".to_owned()),
        checked_at: 1_700_000_000,
    };
    advisory.validate().expect("valid manual command");

    for separator in ['\u{2028}', '\u{2029}'] {
        advisory.manual_command_display_only =
            Some(format!("npm install -g{separator}@example/cli"));
        let result = advisory.validate();
        assert!(
            matches!(&result, Err(AiError::InvalidInput(message))
                if message == "invalid AI harness manual update command"),
            "manual command must refuse {separator:?}: {result:?}"
        );
    }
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
fn auth_submissions_control_chars_and_single_flight_locks_enforce_invariants() {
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

    // F6: terminal excerpts allow \n and \t but reject ESC, CR, NUL, and bidi format chars.
    assert!(
        AiHarnessAuthInteraction::Terminal {
            redacted_output_excerpt: "line 1\n\tline 2".to_owned(),
            truncated: false,
        }
        .validate()
        .is_ok()
    );
    for bad_excerpt in [
        "ansi \x1b[31mred\x1b[0m",
        "carriage\rreturn",
        "null\0byte",
        "bidi\u{202E}spoof",
    ] {
        assert!(
            AiHarnessAuthInteraction::Terminal {
                redacted_output_excerpt: bad_excerpt.to_owned(),
                truncated: false,
            }
            .validate()
            .is_err(),
            "{bad_excerpt:?}"
        );
    }

    // F6: device user_code rejects bidi format characters as well as controls.
    assert!(
        AiHarnessAuthInteraction::DeviceCode {
            url: AiHarnessHttpsUrl::parse("https://auth.example.com/device").unwrap(),
            user_code: "ABCD\u{202E}EFGH".to_owned(),
        }
        .validate()
        .is_err()
    );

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
fn quota_sparse_merge_transient_retention_fingerprint_reset_pooling_and_errors_work() {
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

    // F6: credential_fingerprint must be a 64-char lowercase hex SHA-256 digest.
    let bad_fp_snapshot = AiHarnessQuotaSnapshot {
        instance_id: "claude-1".to_owned(),
        driver_kind: "claude_code".to_owned(),
        checked_at: 1_700_000_000,
        credential_fingerprint: Some("sk-prefix-not-sha256".to_owned()),
        needs_usage_access: false,
        zero_spend_cap: false,
        unavailable: None,
        reset_credits: None,
        windows: vec![],
    };
    assert!(bad_fp_snapshot.validate().is_err());

    let initial = AiHarnessQuotaSnapshot {
        instance_id: "claude-1".to_owned(),
        driver_kind: "claude_code".to_owned(),
        checked_at: 1_700_000_000,
        credential_fingerprint: Some(FP_1.to_owned()),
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
            credential_fingerprint: Some(FP_1.to_owned()),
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

    // F5: apply_quota_update error and clearing paths.
    // 1. Identity mismatch.
    assert!(
        apply_quota_update(
            Some(&initial),
            AiHarnessQuotaUpdate {
                instance_id: AiHarnessInstanceId::new("different-instance").unwrap(),
                driver_kind: AiHarnessDriverKind::claude_code(),
                checked_at: 1_700_000_100,
                credential_fingerprint: Some(FP_1.to_owned()),
                needs_usage_access: None,
                zero_spend_cap: None,
                unavailable: AiQuotaPatch::Unchanged,
                reset_credits: AiQuotaPatch::Unchanged,
                windows: vec![],
                remove_window_ids: vec![],
            },
        )
        .is_err()
    );
    // 2. Duplicate window IDs in update.
    assert!(
        apply_quota_update(
            Some(&initial),
            AiHarnessQuotaUpdate {
                instance_id: AiHarnessInstanceId::new("claude-1").unwrap(),
                driver_kind: AiHarnessDriverKind::claude_code(),
                checked_at: 1_700_000_100,
                credential_fingerprint: Some(FP_1.to_owned()),
                needs_usage_access: None,
                zero_spend_cap: None,
                unavailable: AiQuotaPatch::Unchanged,
                reset_credits: AiQuotaPatch::Unchanged,
                windows: vec![
                    AiQuotaWindow::new(
                        "dup",
                        AiQuotaWindowKind::Other,
                        "A",
                        None,
                        10.0,
                        None,
                        None
                    )
                    .unwrap(),
                    AiQuotaWindow::new(
                        "dup",
                        AiQuotaWindowKind::Other,
                        "B",
                        None,
                        20.0,
                        None,
                        None
                    )
                    .unwrap(),
                ],
                remove_window_ids: vec![],
            },
        )
        .is_err()
    );
    // 3. Merged window count exceeds MAX_AI_HARNESS_QUOTA_WINDOWS.
    assert!(
        apply_quota_update(
            Some(&initial),
            AiHarnessQuotaUpdate {
                instance_id: AiHarnessInstanceId::new("claude-1").unwrap(),
                driver_kind: AiHarnessDriverKind::claude_code(),
                checked_at: 1_700_000_100,
                credential_fingerprint: Some(FP_1.to_owned()),
                needs_usage_access: None,
                zero_spend_cap: None,
                unavailable: AiQuotaPatch::Unchanged,
                reset_credits: AiQuotaPatch::Unchanged,
                windows: (0..MAX_AI_HARNESS_QUOTA_WINDOWS)
                    .map(|idx| {
                        AiQuotaWindow::new(
                            format!("extra-{idx}"),
                            AiQuotaWindowKind::Other,
                            "Extra",
                            None,
                            1.0,
                            None,
                            None,
                        )
                        .unwrap()
                    })
                    .collect(),
                remove_window_ids: vec![],
            },
        )
        .is_err()
    );
    // 4. remove_window_ids bound enforced (F6).
    assert!(
        apply_quota_update(
            Some(&initial),
            AiHarnessQuotaUpdate {
                instance_id: AiHarnessInstanceId::new("claude-1").unwrap(),
                driver_kind: AiHarnessDriverKind::claude_code(),
                checked_at: 1_700_000_100,
                credential_fingerprint: Some(FP_1.to_owned()),
                needs_usage_access: None,
                zero_spend_cap: None,
                unavailable: AiQuotaPatch::Unchanged,
                reset_credits: AiQuotaPatch::Unchanged,
                windows: vec![],
                remove_window_ids: (0..=MAX_AI_HARNESS_QUOTA_WINDOWS)
                    .map(|idx| format!("w-{idx}"))
                    .collect(),
            },
        )
        .is_err()
    );
    // 5. needs_usage_access = true clears bars and reset credits.
    let consent_cleared = apply_quota_update(
        Some(&updated),
        AiHarnessQuotaUpdate {
            instance_id: AiHarnessInstanceId::new("claude-1").unwrap(),
            driver_kind: AiHarnessDriverKind::claude_code(),
            checked_at: 1_700_000_110,
            credential_fingerprint: Some(FP_1.to_owned()),
            needs_usage_access: Some(true),
            zero_spend_cap: None,
            unavailable: AiQuotaPatch::Unchanged,
            reset_credits: AiQuotaPatch::Unchanged,
            windows: vec![],
            remove_window_ids: vec![],
        },
    )
    .unwrap();
    assert!(consent_cleared.needs_usage_access);
    assert!(consent_cleared.windows.is_empty());
    assert!(consent_cleared.reset_credits.is_none());

    // 6. unavailable = Unsupported clears bars and reset credits.
    let unsupported_cleared = apply_quota_update(
        Some(&updated),
        AiHarnessQuotaUpdate {
            instance_id: AiHarnessInstanceId::new("claude-1").unwrap(),
            driver_kind: AiHarnessDriverKind::claude_code(),
            checked_at: 1_700_000_120,
            credential_fingerprint: Some(FP_1.to_owned()),
            needs_usage_access: None,
            zero_spend_cap: None,
            unavailable: AiQuotaPatch::Set(AiQuotaUnavailableReason::Unsupported),
            reset_credits: AiQuotaPatch::Unchanged,
            windows: vec![],
            remove_window_ids: vec![],
        },
    )
    .unwrap();
    assert_eq!(
        unsupported_cleared.unavailable,
        Some(AiQuotaUnavailableReason::Unsupported)
    );
    assert!(unsupported_cleared.windows.is_empty());
    assert!(unsupported_cleared.reset_credits.is_none());

    // Transient ProbeFailed retains previous bars when credential fingerprint matches.
    let failed_probe = AiHarnessQuotaSnapshot {
        instance_id: "claude-1".to_owned(),
        driver_kind: "claude_code".to_owned(),
        checked_at: 1_700_000_200,
        credential_fingerprint: Some(FP_1.to_owned()),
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
        credential_fingerprint: Some(FP_2.to_owned()),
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
        credential_fingerprint: Some(FP_B.to_owned()),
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
        &[
            second.clone(),
            retained.clone(),
            consent_blocked,
            unsupported,
        ],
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
    assert!((weekly.pooled_remaining_percent - 40.0).abs() < 1e-9);
    assert!((weekly.pooled_used_percent - 60.0).abs() < 1e-9);
    assert_eq!(weekly.next_reset_at, Some(1_700_180_000));
    assert!((weekly.next_reset_gain_percent.unwrap() - 36.0).abs() < 1e-9);
    assert_eq!(weekly.instances[0].instance_id, "claude-1");
    assert!(weekly.instances[0].stale);
    assert_eq!(weekly.instances[1].instance_id, "claude-2");
    assert!(!weekly.instances[1].stale);

    // F5/F6: pool_harness_quotas error paths.
    // 1. Mismatched driver kind.
    assert!(
        pool_harness_quotas(AiHarnessDriverKind::codex(), std::slice::from_ref(&second)).is_err()
    );
    // 2. Duplicate instance_id.
    assert!(
        pool_harness_quotas(
            AiHarnessDriverKind::claude_code(),
            &[second.clone(), second.clone()]
        )
        .is_err()
    );
    // 3. Mismatched kind / model_ids for same window_id.
    let mismatched_kind = AiHarnessQuotaSnapshot {
        instance_id: "claude-mismatch".to_owned(),
        driver_kind: "claude_code".to_owned(),
        checked_at: 1_700_000_100,
        credential_fingerprint: Some(FP_A.to_owned()),
        needs_usage_access: false,
        zero_spend_cap: false,
        unavailable: None,
        reset_credits: None,
        windows: vec![
            AiQuotaWindow::new(
                "weekly",
                AiQuotaWindowKind::Monthly,
                "Weekly",
                None,
                10.0,
                None,
                None,
            )
            .unwrap(),
        ],
    };
    assert!(
        pool_harness_quotas(
            AiHarnessDriverKind::claude_code(),
            &[second, mismatched_kind]
        )
        .is_err()
    );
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
async fn f1_graphql_logging_extensions_redact_secret_inputs() {
    let logged = Arc::new(Mutex::new(Vec::new()));
    let schema = Schema::build(AiHarnessQueryRoot, AiHarnessMutationRoot, EmptySubscription)
        .extension(DocumentCapture(logged.clone()))
        .finish();

    #[cfg(not(graphql_case_pascal))]
    let mutation = r#"mutation {
        submitAiHarnessAuthCallback(input: { scope: { kind: "p", id: "1" }, instanceId: "i1", flowId: "f1", callbackPayload: "oauth-code-SECRET-1" }) { status }
        submitAiHarnessAuthCredentials(input: { scope: { kind: "p", id: "1" }, instanceId: "i1", flowId: "f1", entries: [{ fieldId: "api_key", value: "sk-live-SECRET-2" }] }) { status }
    }"#;
    #[cfg(graphql_case_pascal)]
    let mutation = r#"mutation {
        SubmitAiHarnessAuthCallback(Input: { Scope: { Kind: "p", Id: "1" }, InstanceId: "i1", FlowId: "f1", CallbackPayload: "oauth-code-SECRET-1" }) { Status }
        SubmitAiHarnessAuthCredentials(Input: { Scope: { Kind: "p", Id: "1" }, InstanceId: "i1", FlowId: "f1", Entries: [{ FieldId: "api_key", Value: "sk-live-SECRET-2" }] }) { Status }
    }"#;

    let _ = schema.execute(mutation).await;

    // Also verify variable-supplied secrets are redacted.
    #[cfg(not(graphql_case_pascal))]
    let var_mutation = r#"mutation($cb: String!, $entries: [SubmitAiHarnessAuthCredentialFieldInput!]!) {
        submitAiHarnessAuthCallback(input: { scope: { kind: "p", id: "1" }, instanceId: "i1", flowId: "f1", callbackPayload: $cb }) { status }
        submitAiHarnessAuthCredentials(input: { scope: { kind: "p", id: "1" }, instanceId: "i1", flowId: "f1", entries: $entries }) { status }
    }"#;
    #[cfg(graphql_case_pascal)]
    let var_mutation = r#"mutation($cb: String!, $entries: [SubmitAiHarnessAuthCredentialFieldInput!]!) {
        SubmitAiHarnessAuthCallback(Input: { Scope: { Kind: "p", Id: "1" }, InstanceId: "i1", FlowId: "f1", CallbackPayload: $cb }) { Status }
        SubmitAiHarnessAuthCredentials(Input: { Scope: { Kind: "p", Id: "1" }, InstanceId: "i1", FlowId: "f1", Entries: $entries }) { Status }
    }"#;
    #[cfg(not(graphql_case_pascal))]
    let vars = serde_json::json!({
        "cb": "oauth-code-VAR-SECRET-3",
        "entries": [{ "fieldId": "api_key", "value": "sk-live-VAR-SECRET-4" }]
    });
    #[cfg(graphql_case_pascal)]
    let vars = serde_json::json!({
        "cb": "oauth-code-VAR-SECRET-3",
        "entries": [{ "FieldId": "api_key", "Value": "sk-live-VAR-SECRET-4" }]
    });
    let _ = schema
        .execute(Request::new(var_mutation).variables(Variables::from_json(vars)))
        .await;

    let output = logged.lock().expect("capture lock").join("\n");
    for secret in [
        "oauth-code-SECRET-1",
        "sk-live-SECRET-2",
        "oauth-code-VAR-SECRET-3",
        "sk-live-VAR-SECRET-4",
    ] {
        assert!(
            !output.contains(secret),
            "secret {secret} leaked to extension log: {output}"
        );
    }
    assert!(
        output.contains("<secret>"),
        "expected <secret> redaction marker in extension log: {output}"
    );
}

#[tokio::test]
async fn f2_library_enforces_access_policy_and_fails_closed_without_invoking_service() {
    let no_roles = principal("no-roles", &[]);

    #[cfg(not(graphql_case_pascal))]
    let operations = [
        r#"{ aiHarnesses(scope: { kind: "p", id: "1" }) { instanceId } }"#,
        r#"{ aiHarnessModels(scope: { kind: "p", id: "1" }, instanceId: "i1") { modelId } }"#,
        r#"{ aiHarnessUpdateAdvisory(scope: { kind: "p", id: "1" }, instanceId: "i1") { canAutoUpdate } }"#,
        r#"{ aiHarnessAccountStatus(scope: { kind: "p", id: "1" }, instanceId: "i1") { signedIn } }"#,
        r#"{ aiHarnessAuthFlow(scope: { kind: "p", id: "1" }, instanceId: "i1") { status } }"#,
        r#"{ aiHarnessQuota(scope: { kind: "p", id: "1" }, instanceId: "i1") { instanceId } }"#,
        r#"{ aiHarnessQuotas(scope: { kind: "p", id: "1" }) { instanceId } }"#,
        r#"{ aiHarnessPooledQuota(scope: { kind: "p", id: "1" }, driverKind: "codex") { driverKind } }"#,
        r#"mutation { setAiHarnessUsageAccess(input: { scope: { kind: "p", id: "1" }, instanceId: "i1", usageAccess: ALLOWED }) { instanceId } }"#,
        r#"mutation { applyAiHarnessUpdate(input: { scope: { kind: "p", id: "1" }, instanceId: "i1" }) { observedVersion } }"#,
        r#"mutation { startAiHarnessAuthFlow(input: { scope: { kind: "p", id: "1" }, instanceId: "i1" }) { status } }"#,
        r#"mutation { submitAiHarnessAuthCallback(input: { scope: { kind: "p", id: "1" }, instanceId: "i1", flowId: "f1", callbackPayload: "cb" }) { status } }"#,
        r#"mutation { submitAiHarnessAuthCredentials(input: { scope: { kind: "p", id: "1" }, instanceId: "i1", flowId: "f1", entries: [{ fieldId: "k", value: "v" }] }) { status } }"#,
        r#"mutation { cancelAiHarnessAuthFlow(input: { scope: { kind: "p", id: "1" }, instanceId: "i1", flowId: "f1" }) { status } }"#,
        r#"mutation { signOutAiHarnessAccount(input: { scope: { kind: "p", id: "1" }, instanceId: "i1" }) { signedIn } }"#,
    ];
    #[cfg(graphql_case_pascal)]
    let operations = [
        r#"{ AiHarnesses(Scope: { Kind: "p", Id: "1" }) { InstanceId } }"#,
        r#"{ AiHarnessModels(Scope: { Kind: "p", Id: "1" }, InstanceId: "i1") { ModelId } }"#,
        r#"{ AiHarnessUpdateAdvisory(Scope: { Kind: "p", Id: "1" }, InstanceId: "i1") { CanAutoUpdate } }"#,
        r#"{ AiHarnessAccountStatus(Scope: { Kind: "p", Id: "1" }, InstanceId: "i1") { SignedIn } }"#,
        r#"{ AiHarnessAuthFlow(Scope: { Kind: "p", Id: "1" }, InstanceId: "i1") { Status } }"#,
        r#"{ AiHarnessQuota(Scope: { Kind: "p", Id: "1" }, InstanceId: "i1") { InstanceId } }"#,
        r#"{ AiHarnessQuotas(Scope: { Kind: "p", Id: "1" }) { InstanceId } }"#,
        r#"{ AiHarnessPooledQuota(Scope: { Kind: "p", Id: "1" }, DriverKind: "codex") { DriverKind } }"#,
        r#"mutation { SetAiHarnessUsageAccess(Input: { Scope: { Kind: "p", Id: "1" }, InstanceId: "i1", UsageAccess: Allowed }) { InstanceId } }"#,
        r#"mutation { ApplyAiHarnessUpdate(Input: { Scope: { Kind: "p", Id: "1" }, InstanceId: "i1" }) { ObservedVersion } }"#,
        r#"mutation { StartAiHarnessAuthFlow(Input: { Scope: { Kind: "p", Id: "1" }, InstanceId: "i1" }) { Status } }"#,
        r#"mutation { SubmitAiHarnessAuthCallback(Input: { Scope: { Kind: "p", Id: "1" }, InstanceId: "i1", FlowId: "f1", CallbackPayload: "cb" }) { Status } }"#,
        r#"mutation { SubmitAiHarnessAuthCredentials(Input: { Scope: { Kind: "p", Id: "1" }, InstanceId: "i1", FlowId: "f1", Entries: [{ FieldId: "k", Value: "v" }] }) { Status } }"#,
        r#"mutation { CancelAiHarnessAuthFlow(Input: { Scope: { Kind: "p", Id: "1" }, InstanceId: "i1", FlowId: "f1" }) { Status } }"#,
        r#"mutation { SignOutAiHarnessAccount(Input: { Scope: { Kind: "p", Id: "1" }, InstanceId: "i1" }) { SignedIn } }"#,
    ];

    // 1. DenyAll policy installed -> every single operation fails closed with AI_FORBIDDEN
    //    and the unprotected stub service is never invoked.
    let stub = Arc::new(StubHarnessControlPlane::new());
    let deny_schema = schema_with(
        Some(Arc::new(DenyAllAiHarnessControlPlaneAccessPolicy)),
        stub.clone(),
    );
    for op in operations {
        let res = deny_schema
            .execute(Request::new(op).data(no_roles.clone()))
            .await;
        assert_eq!(error_code(&res).as_deref(), Some("AI_FORBIDDEN"), "{op}");
    }
    assert_eq!(stub.call_count(), 0, "service must not be invoked on deny");

    // 2. No policy installed in schema context -> fails closed with AI_FORBIDDEN
    //    and service is never invoked.
    let stub_no_policy = Arc::new(StubHarnessControlPlane::new());
    let no_policy_schema = schema_with(None, stub_no_policy.clone());
    for op in operations {
        let res = no_policy_schema
            .execute(Request::new(op).data(no_roles.clone()))
            .await;
        assert_eq!(error_code(&res).as_deref(), Some("AI_FORBIDDEN"), "{op}");
    }
    assert_eq!(
        stub_no_policy.call_count(),
        0,
        "service must not be invoked when policy is missing"
    );
}

#[tokio::test]
async fn f3_live_signin_material_is_hidden_from_read_only_principals() {
    let stub = Arc::new(StubHarnessControlPlane::new());
    let schema = schema_with(Some(Arc::new(RoleBasedPolicy)), stub);

    #[cfg(not(graphql_case_pascal))]
    let query = r#"{
        aiHarnessAuthFlow(scope: { kind: "project", id: "p1" }, instanceId: "codex-primary") {
            flowId status statusMessage interaction { kind url userCode redactedOutputExcerpt }
        }
    }"#;
    #[cfg(graphql_case_pascal)]
    let query = r#"{
        AiHarnessAuthFlow(Scope: { Kind: "project", Id: "p1" }, InstanceId: "codex-primary") {
            FlowId Status StatusMessage Interaction { Kind Url UserCode RedactedOutputExcerpt }
        }
    }"#;

    // ReadAccountStatus-only principal sees status + flowId, NEVER live interaction material.
    let reader_res = schema
        .execute(Request::new(query).data(principal("reader-1", &["harness-reader"])))
        .await;
    assert!(reader_res.errors.is_empty(), "{:?}", reader_res.errors);
    let reader_json = reader_res.data.into_json().unwrap();
    #[cfg(not(graphql_case_pascal))]
    let reader_flow = &reader_json["aiHarnessAuthFlow"];
    #[cfg(graphql_case_pascal)]
    let reader_flow = &reader_json["AiHarnessAuthFlow"];
    #[cfg(not(graphql_case_pascal))]
    {
        assert_eq!(reader_flow["flowId"], "flow-1");
        assert_eq!(reader_flow["status"], "WAITING");
        assert!(reader_flow["interaction"].is_null());
    }
    #[cfg(graphql_case_pascal)]
    {
        assert_eq!(reader_flow["FlowId"], "flow-1");
        assert_eq!(reader_flow["Status"], "Waiting");
        assert!(reader_flow["Interaction"].is_null());
    }

    // ManageAccountAuth-authorized principal sees the live interaction URL.
    let admin_res = schema
        .execute(Request::new(query).data(principal("admin-1", &["harness-admin"])))
        .await;
    assert!(admin_res.errors.is_empty(), "{:?}", admin_res.errors);
    let admin_json = admin_res.data.into_json().unwrap();
    #[cfg(not(graphql_case_pascal))]
    let admin_url = &admin_json["aiHarnessAuthFlow"]["interaction"]["url"];
    #[cfg(graphql_case_pascal)]
    let admin_url = &admin_json["AiHarnessAuthFlow"]["Interaction"]["Url"];
    assert_eq!(
        admin_url.as_str(),
        Some("http://127.0.0.1:1455/oauth/start?state=live-nonce")
    );
}

#[tokio::test]
async fn graphql_control_plane_happy_paths_and_f5_failure_paths() {
    let stub = Arc::new(StubHarnessControlPlane::new());
    let schema = schema_with(Some(Arc::new(RoleBasedPolicy)), stub.clone());
    let reader = principal("reader-1", &["harness-reader"]);
    let admin = principal("admin-1", &["harness-admin"]);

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

    // Unauthenticated fails closed.
    assert!(!schema.execute(read_query).await.errors.is_empty());

    // Reader succeeds on all read queries.
    let reader_res = schema
        .execute(Request::new(read_query).data(reader.clone()))
        .await;
    assert!(reader_res.errors.is_empty(), "{:?}", reader_res.errors);
    let data = reader_res.data.into_json().unwrap();
    #[cfg(not(graphql_case_pascal))]
    let pooled = &data["aiHarnessPooledQuota"]["windows"][0]["pooledRemainingPercent"];
    #[cfg(graphql_case_pascal)]
    let pooled = &data["AiHarnessPooledQuota"]["Windows"][0]["PooledRemainingPercent"];
    assert!((pooled.as_f64().unwrap() - 40.0).abs() < 1e-9);

    // Reader cannot run admin mutations (AI_FORBIDDEN).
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
        .execute(Request::new(update_mutation).data(reader))
        .await;
    assert_eq!(error_code(&denied).as_deref(), Some("AI_FORBIDDEN"));

    // Admin executes update and full lifecycle mutations.
    assert!(
        schema
            .execute(Request::new(update_mutation).data(admin.clone()))
            .await
            .errors
            .is_empty()
    );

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

    // F5 & F6: bad service outputs return AI_INVALID_CONFIGURATION (never AI_INVALID_INPUT).
    #[cfg(not(graphql_case_pascal))]
    let (q_harnesses, q_models, q_advisory, q_quotas, q_pooled) = (
        r#"{ aiHarnesses(scope: { kind: "p", id: "1" }) { instanceId } }"#,
        r#"{ aiHarnessModels(scope: { kind: "p", id: "1" }, instanceId: "i1") { modelId } }"#,
        r#"{ aiHarnessUpdateAdvisory(scope: { kind: "p", id: "1" }, instanceId: "i1") { canAutoUpdate } }"#,
        r#"{ aiHarnessQuotas(scope: { kind: "p", id: "1" }, driverKind: "claude_code") { instanceId } }"#,
        r#"{ aiHarnessPooledQuota(scope: { kind: "p", id: "1" }, driverKind: "claude_code") { driverKind } }"#,
    );
    #[cfg(graphql_case_pascal)]
    let (q_harnesses, q_models, q_advisory, q_quotas, q_pooled) = (
        r#"{ AiHarnesses(Scope: { Kind: "p", Id: "1" }) { InstanceId } }"#,
        r#"{ AiHarnessModels(Scope: { Kind: "p", Id: "1" }, InstanceId: "i1") { ModelId } }"#,
        r#"{ AiHarnessUpdateAdvisory(Scope: { Kind: "p", Id: "1" }, InstanceId: "i1") { CanAutoUpdate } }"#,
        r#"{ AiHarnessQuotas(Scope: { Kind: "p", Id: "1" }, DriverKind: "claude_code") { InstanceId } }"#,
        r#"{ AiHarnessPooledQuota(Scope: { Kind: "p", Id: "1" }, DriverKind: "claude_code") { DriverKind } }"#,
    );

    for (fault, query) in [
        (FaultMode::OversizeHarnesses, q_harnesses),
        (FaultMode::DuplicateHarnesses, q_harnesses),
        (FaultMode::OversizeModels, q_models),
        (FaultMode::DuplicateModels, q_models),
        (FaultMode::OversizeCatalogOptions, q_models),
        (FaultMode::InvalidAdvisoryOrigin, q_advisory),
        (FaultMode::InvalidOutcomeSha, update_mutation),
        (FaultMode::OversizeQuotas, q_quotas),
        (FaultMode::DuplicateQuotas, q_quotas),
        (FaultMode::MismatchedQuotaDriver, q_quotas),
        (FaultMode::MismatchedQuotaDriver, q_pooled),
        (FaultMode::MismatchedPooledWindowKind, q_pooled),
    ] {
        stub.set_fault(fault);
        let res = schema
            .execute(Request::new(query).data(admin.clone()))
            .await;
        assert_eq!(
            error_code(&res).as_deref(),
            Some("AI_INVALID_CONFIGURATION"),
            "fault={fault:?} query={query}"
        );
    }
    stub.set_fault(FaultMode::None);

    // F5: missing services in schema context (with valid policy) fail closed with AI_INVALID_CONFIGURATION.
    let policy_only_schema =
        Schema::build(AiHarnessQueryRoot, AiHarnessMutationRoot, EmptySubscription)
            .data(Arc::new(RoleBasedPolicy) as Arc<dyn AiHarnessControlPlaneAccessPolicy>)
            .finish();
    #[cfg(not(graphql_case_pascal))]
    let missing_service_ops = [
        q_harnesses,
        q_models,
        q_advisory,
        r#"{ aiHarnessAccountStatus(scope: { kind: "p", id: "1" }, instanceId: "i1") { signedIn } }"#,
        q_quotas,
    ];
    #[cfg(graphql_case_pascal)]
    let missing_service_ops = [
        q_harnesses,
        q_models,
        q_advisory,
        r#"{ AiHarnessAccountStatus(Scope: { Kind: "p", Id: "1" }, InstanceId: "i1") { SignedIn } }"#,
        q_quotas,
    ];
    for op in missing_service_ops {
        let res = policy_only_schema
            .execute(Request::new(op).data(admin.clone()))
            .await;
        assert_eq!(
            error_code(&res).as_deref(),
            Some("AI_INVALID_CONFIGURATION"),
            "missing service should fail closed: {op}"
        );
    }
}

/// Per-instance policy recording every `(action, instance_id)` check.
#[derive(Default)]
struct PerInstancePolicy {
    seen: Mutex<Vec<(AiHarnessControlPlaneAction, Option<String>)>>,
}

impl PerInstancePolicy {
    fn take_seen(&self) -> Vec<(AiHarnessControlPlaneAction, Option<String>)> {
        std::mem::take(&mut *self.seen.lock().expect("seen lock"))
    }
}

#[async_trait]
impl AiHarnessControlPlaneAccessPolicy for PerInstancePolicy {
    async fn can_access_harness(
        &self,
        principal: &AuthPrincipal,
        _scope: &AiScope,
        instance_id: Option<&AiHarnessInstanceId>,
        action: AiHarnessControlPlaneAction,
    ) -> bool {
        self.seen
            .lock()
            .expect("seen lock")
            .push((action, instance_id.map(|id| id.as_str().to_owned())));
        let has_role = |role: &str| match principal {
            AuthPrincipal::User(user) => user.roles.iter().any(|candidate| candidate == role),
            _ => false,
        };
        if has_role("scope-denied") {
            return false;
        }
        match (action, instance_id) {
            (
                AiHarnessControlPlaneAction::ReadDiscovery | AiHarnessControlPlaneAction::ReadQuota,
                None,
            ) => has_role("tenant-a-reader") || has_role("no-instance-reader"),
            (AiHarnessControlPlaneAction::ReadDiscovery, Some(id)) => {
                has_role("tenant-a-reader") && id.as_str() == "codex-primary"
            }
            (AiHarnessControlPlaneAction::ReadQuota, Some(id)) => {
                has_role("tenant-a-reader") && id.as_str() == "acct-a"
            }
            _ => false,
        }
    }
}

#[tokio::test]
async fn n1_list_and_pooled_queries_filter_per_instance_policy() {
    let stub = Arc::new(StubHarnessControlPlane::new());
    let policy = Arc::new(PerInstancePolicy::default());
    let schema = schema_with(Some(policy.clone()), stub.clone());

    let tenant_a = principal("tenant-a-user", &["tenant-a-reader"]);
    let no_instances = principal("empty-user", &["no-instance-reader"]);
    let scope_denied = principal("denied-user", &["scope-denied"]);

    #[cfg(not(graphql_case_pascal))]
    let (q_harnesses, q_quotas, q_pooled) = (
        r#"{ aiHarnesses(scope: { kind: "project", id: "p1" }) { instanceId } }"#,
        r#"{ aiHarnessQuotas(scope: { kind: "project", id: "p1" }, driverKind: "claude_code") { instanceId credentialFingerprint } }"#,
        r#"{ aiHarnessPooledQuota(scope: { kind: "project", id: "p1" }, driverKind: "claude_code") {
            driverKind
            totalInstanceCount
            contributingInstanceCount
            needsUsageAccessCount
            unavailableInstanceCount
            windows {
                windowId
                instanceCount
                pooledRemainingPercent
                nextResetAt
                instances { instanceId remainingPercent }
            }
        } }"#,
    );
    #[cfg(graphql_case_pascal)]
    let (q_harnesses, q_quotas, q_pooled) = (
        r#"{ AiHarnesses(Scope: { Kind: "project", Id: "p1" }) { InstanceId } }"#,
        r#"{ AiHarnessQuotas(Scope: { Kind: "project", Id: "p1" }, DriverKind: "claude_code") { InstanceId CredentialFingerprint } }"#,
        r#"{ AiHarnessPooledQuota(Scope: { Kind: "project", Id: "p1" }, DriverKind: "claude_code") {
            DriverKind
            TotalInstanceCount
            ContributingInstanceCount
            NeedsUsageAccessCount
            UnavailableInstanceCount
            Windows {
                WindowId
                InstanceCount
                PooledRemainingPercent
                NextResetAt
                Instances { InstanceId RemainingPercent }
            }
        } }"#,
    );

    // 1. Scope-level denial blocks all three queries before invoking the service.
    for q in [q_harnesses, q_quotas, q_pooled] {
        let res = schema
            .execute(Request::new(q).data(scope_denied.clone()))
            .await;
        assert_eq!(error_code(&res).as_deref(), Some("AI_FORBIDDEN"), "{q}");
    }
    assert_eq!(stub.call_count(), 0);
    policy.take_seen();

    // 2. Tenant A sees only codex-primary in aiHarnesses (codex-secondary dropped).
    let res = schema
        .execute(Request::new(q_harnesses).data(tenant_a.clone()))
        .await;
    assert!(res.errors.is_empty(), "{:?}", res.errors);
    let data = res.data.into_json().unwrap();
    #[cfg(not(graphql_case_pascal))]
    let harnesses = data["aiHarnesses"].as_array().unwrap();
    #[cfg(graphql_case_pascal)]
    let harnesses = data["AiHarnesses"].as_array().unwrap();
    assert_eq!(harnesses.len(), 1);
    #[cfg(not(graphql_case_pascal))]
    assert_eq!(harnesses[0]["instanceId"], "codex-primary");
    #[cfg(graphql_case_pascal)]
    assert_eq!(harnesses[0]["InstanceId"], "codex-primary");
    assert_eq!(
        policy.take_seen(),
        vec![
            (AiHarnessControlPlaneAction::ReadDiscovery, None),
            (
                AiHarnessControlPlaneAction::ReadDiscovery,
                Some("codex-primary".to_owned()),
            ),
            (
                AiHarnessControlPlaneAction::ReadDiscovery,
                Some("codex-secondary".to_owned()),
            ),
        ]
    );

    // 3. Tenant A sees only acct-a in aiHarnessQuotas (acct-b dropped).
    let res = schema
        .execute(Request::new(q_quotas).data(tenant_a.clone()))
        .await;
    assert!(res.errors.is_empty(), "{:?}", res.errors);
    let data = res.data.into_json().unwrap();
    #[cfg(not(graphql_case_pascal))]
    let quotas = data["aiHarnessQuotas"].as_array().unwrap();
    #[cfg(graphql_case_pascal)]
    let quotas = data["AiHarnessQuotas"].as_array().unwrap();
    assert_eq!(quotas.len(), 1);
    #[cfg(not(graphql_case_pascal))]
    assert_eq!(quotas[0]["instanceId"], "acct-a");
    #[cfg(graphql_case_pascal)]
    assert_eq!(quotas[0]["InstanceId"], "acct-a");
    assert_eq!(
        policy.take_seen(),
        vec![
            (AiHarnessControlPlaneAction::ReadQuota, None),
            (
                AiHarnessControlPlaneAction::ReadQuota,
                Some("acct-a".to_owned()),
            ),
            (
                AiHarnessControlPlaneAction::ReadQuota,
                Some("acct-b".to_owned()),
            ),
        ]
    );

    // 4. Tenant A's aiHarnessPooledQuota aggregates ONLY over acct-a (52% left, not 40%).
    let res = schema
        .execute(Request::new(q_pooled).data(tenant_a.clone()))
        .await;
    assert!(res.errors.is_empty(), "{:?}", res.errors);
    let data = res.data.into_json().unwrap();
    #[cfg(not(graphql_case_pascal))]
    {
        let pooled = &data["aiHarnessPooledQuota"];
        assert_eq!(pooled["totalInstanceCount"], 1);
        assert_eq!(pooled["contributingInstanceCount"], 1);
        assert_eq!(pooled["needsUsageAccessCount"], 0);
        assert_eq!(pooled["unavailableInstanceCount"], 0);
        let windows = pooled["windows"].as_array().unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0]["instanceCount"], 1);
        assert!((windows[0]["pooledRemainingPercent"].as_f64().unwrap() - 52.0).abs() < 1e-9);
        assert_eq!(windows[0]["nextResetAt"], 1_700_300_000);
        let instances = windows[0]["instances"].as_array().unwrap();
        assert_eq!(instances.len(), 1);
        assert_eq!(instances[0]["instanceId"], "acct-a");
    }
    #[cfg(graphql_case_pascal)]
    {
        let pooled = &data["AiHarnessPooledQuota"];
        assert_eq!(pooled["TotalInstanceCount"], 1);
        assert_eq!(pooled["ContributingInstanceCount"], 1);
        assert_eq!(pooled["NeedsUsageAccessCount"], 0);
        assert_eq!(pooled["UnavailableInstanceCount"], 0);
        let windows = pooled["Windows"].as_array().unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0]["InstanceCount"], 1);
        assert!((windows[0]["PooledRemainingPercent"].as_f64().unwrap() - 52.0).abs() < 1e-9);
        assert_eq!(windows[0]["NextResetAt"], 1_700_300_000);
        let instances = windows[0]["Instances"].as_array().unwrap();
        assert_eq!(instances.len(), 1);
        assert_eq!(instances[0]["InstanceId"], "acct-a");
    }
    assert_eq!(
        policy.take_seen(),
        vec![
            (AiHarnessControlPlaneAction::ReadQuota, None),
            (
                AiHarnessControlPlaneAction::ReadQuota,
                Some("acct-a".to_owned()),
            ),
            (
                AiHarnessControlPlaneAction::ReadQuota,
                Some("acct-b".to_owned()),
            ),
        ]
    );

    // 5. Denied rows are dropped before pooling, so a conflicting window on denied acct-b
    //    cannot poison or act as an error oracle for tenant A.
    stub.set_fault(FaultMode::MismatchedPooledWindowKind);
    let res = schema
        .execute(Request::new(q_pooled).data(tenant_a.clone()))
        .await;
    assert!(res.errors.is_empty(), "{:?}", res.errors);
    stub.set_fault(FaultMode::None);
    policy.take_seen();

    // 6. Principal allowed to list at scope level but granted zero instances sees empty results.
    for (q, field) in [
        (
            q_harnesses,
            if cfg!(graphql_case_pascal) {
                "AiHarnesses"
            } else {
                "aiHarnesses"
            },
        ),
        (
            q_quotas,
            if cfg!(graphql_case_pascal) {
                "AiHarnessQuotas"
            } else {
                "aiHarnessQuotas"
            },
        ),
    ] {
        let res = schema
            .execute(Request::new(q).data(no_instances.clone()))
            .await;
        assert!(res.errors.is_empty(), "{:?}", res.errors);
        let data = res.data.into_json().unwrap();
        assert!(data[field].as_array().unwrap().is_empty());
    }
    let res = schema
        .execute(Request::new(q_pooled).data(no_instances))
        .await;
    assert!(res.errors.is_empty(), "{:?}", res.errors);
    let data = res.data.into_json().unwrap();
    #[cfg(not(graphql_case_pascal))]
    {
        assert_eq!(data["aiHarnessPooledQuota"]["totalInstanceCount"], 0);
        assert_eq!(data["aiHarnessPooledQuota"]["contributingInstanceCount"], 0);
        assert!(
            data["aiHarnessPooledQuota"]["windows"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
    #[cfg(graphql_case_pascal)]
    {
        assert_eq!(data["AiHarnessPooledQuota"]["TotalInstanceCount"], 0);
        assert_eq!(data["AiHarnessPooledQuota"]["ContributingInstanceCount"], 0);
        assert!(
            data["AiHarnessPooledQuota"]["Windows"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn n2_status_message_contract_rejects_urls_and_active_signin_material() {
    let base_device_state = AiHarnessAuthFlowState {
        flow_id: Some("flow-n2".to_owned()),
        instance_id: "codex-primary".to_owned(),
        driver_kind: AiHarnessDriverKind::CODEX.to_owned(),
        status: AiHarnessAuthFlowStatus::Waiting,
        interaction: Some(AiHarnessAuthInteraction::DeviceCode {
            url: AiHarnessHttpsUrl::parse("https://auth.example.com/device").unwrap(),
            user_code: "WDJB-MJHT".to_owned(),
        }),
        status_message: Some("Waiting for device authorization".to_owned()),
        updated_at: 1_700_000_000,
    };
    assert!(base_device_state.validate().is_ok());

    // URL in status_message is rejected even with no active interaction.
    let mut with_url_no_interaction = AiHarnessAuthFlowState {
        flow_id: Some("flow-n2".to_owned()),
        instance_id: "codex-primary".to_owned(),
        driver_kind: AiHarnessDriverKind::CODEX.to_owned(),
        status: AiHarnessAuthFlowStatus::Failed,
        interaction: None,
        status_message: Some("Open https://auth.example.com/device to sign in".to_owned()),
        updated_at: 1_700_000_000,
    };
    assert!(with_url_no_interaction.validate().is_err());

    with_url_no_interaction.status_message =
        Some("Visit HTTP://127.0.0.1:1455/callback".to_owned());
    assert!(with_url_no_interaction.validate().is_err());

    // Echoing active DeviceCode user_code (even without a URL) is rejected.
    let mut with_user_code = base_device_state.clone();
    with_user_code.status_message = Some("Enter code WDJB-MJHT".to_owned());
    assert!(with_user_code.validate_status_message_contract().is_err());
    assert!(with_user_code.validate().is_err());

    // Case-insensitive echo of active DeviceCode user_code is also rejected.
    with_user_code.status_message = Some("Enter code wdjb-mjht".to_owned());
    assert!(with_user_code.validate_status_message_contract().is_err());
    assert!(with_user_code.validate().is_err());

    // Echoing active Browser URL is rejected.
    let browser_echo = AiHarnessAuthFlowState {
        flow_id: Some("flow-n2".to_owned()),
        instance_id: "codex-primary".to_owned(),
        driver_kind: AiHarnessDriverKind::CODEX.to_owned(),
        status: AiHarnessAuthFlowStatus::Waiting,
        interaction: Some(AiHarnessAuthInteraction::Browser {
            url: AiHarnessAuthUrl::parse("http://127.0.0.1:1455/oauth/start?state=nonce").unwrap(),
            requires_consent: true,
            accepts_callback: true,
        }),
        status_message: Some("Open http://127.0.0.1:1455/oauth/start?state=nonce".to_owned()),
        updated_at: 1_700_000_000,
    };
    assert!(browser_echo.validate_status_message_contract().is_err());
    assert!(browser_echo.validate().is_err());

    // Echoing active Terminal output excerpt is rejected.
    let terminal_echo = AiHarnessAuthFlowState {
        flow_id: Some("flow-n2".to_owned()),
        instance_id: "codex-primary".to_owned(),
        driver_kind: AiHarnessDriverKind::CODEX.to_owned(),
        status: AiHarnessAuthFlowStatus::Waiting,
        interaction: Some(AiHarnessAuthInteraction::Terminal {
            redacted_output_excerpt: "Waiting on interactive CLI login prompt".to_owned(),
            truncated: false,
        }),
        status_message: Some("CLI said: Waiting on interactive CLI login prompt".to_owned()),
        updated_at: 1_700_000_000,
    };
    assert!(terminal_echo.validate_status_message_contract().is_err());
    assert!(terminal_echo.validate().is_err());

    // Clean status message passes the contract helper directly.
    assert!(base_device_state.validate_status_message_contract().is_ok());

    // GraphQL SDL description on statusMessage documents the contract.
    let sdl = Schema::build(AiHarnessQueryRoot, AiHarnessMutationRoot, EmptySubscription)
        .finish()
        .sdl();
    let normalized_sdl = sdl.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        normalized_sdl.contains(
            "Drivers must never put URLs, device user codes, credential prompts, or terminal output in this field"
        ),
        "expected N2 contract in GraphQL SDL description:\n{sdl}"
    );
}

#[tokio::test]
async fn antigravity_quota_pooling_updates_forged_snapshots_and_graphql_queries_are_blocked() {
    // 1. Direct helper `pool_harness_quotas` rejects Antigravity even for empty or 1-element inputs.
    assert!(matches!(
        pool_harness_quotas(AiHarnessDriverKind::antigravity(), &[]),
        Err(AiError::InvalidInput(_))
    ));
    let unsupported_agy = AiHarnessQuotaSnapshot {
        instance_id: "agy-1".to_owned(),
        driver_kind: AiHarnessDriverKind::ANTIGRAVITY.to_owned(),
        checked_at: 1_700_000_000,
        credential_fingerprint: None,
        needs_usage_access: false,
        zero_spend_cap: false,
        unavailable: Some(AiQuotaUnavailableReason::Unsupported),
        reset_credits: None,
        windows: Vec::new(),
    };
    assert!(unsupported_agy.validate().is_ok());
    assert!(matches!(
        pool_harness_quotas(
            AiHarnessDriverKind::antigravity(),
            std::slice::from_ref(&unsupported_agy)
        ),
        Err(AiError::InvalidInput(_))
    ));

    // 2. Forged Antigravity quota snapshots (windows, fingerprint, reset_credits, ProbeFailed) fail validation.
    let forged_window = AiHarnessQuotaSnapshot {
        unavailable: None,
        windows: vec![
            AiQuotaWindow::new(
                "session-5h",
                AiQuotaWindowKind::Session,
                "5h",
                None,
                25.0,
                Some(1_700_005_000),
                Some(300),
            )
            .unwrap(),
        ],
        ..unsupported_agy.clone()
    };
    assert!(forged_window.validate().is_err());

    let forged_fingerprint = AiHarnessQuotaSnapshot {
        credential_fingerprint: Some("a".repeat(64)),
        ..unsupported_agy.clone()
    };
    assert!(forged_fingerprint.validate().is_err());

    let forged_probe_failed = AiHarnessQuotaSnapshot {
        unavailable: Some(AiQuotaUnavailableReason::ProbeFailed),
        ..unsupported_agy.clone()
    };
    assert!(forged_probe_failed.validate().is_err());

    // 3. `apply_quota_update` and `resolve_quota_after_probe` refuse Antigravity.
    let update = AiHarnessQuotaUpdate {
        instance_id: AiHarnessInstanceId::new("agy-1").unwrap(),
        driver_kind: AiHarnessDriverKind::antigravity(),
        checked_at: 1_700_000_010,
        credential_fingerprint: None,
        needs_usage_access: Some(false),
        zero_spend_cap: None,
        unavailable: AiQuotaPatch::Clear,
        reset_credits: AiQuotaPatch::Unchanged,
        windows: Vec::new(),
        remove_window_ids: Vec::new(),
    };
    assert!(matches!(
        apply_quota_update(None, update),
        Err(AiError::InvalidInput(_))
    ));
    assert!(matches!(
        resolve_quota_after_probe(None, unsupported_agy.clone()),
        Err(AiError::InvalidInput(_))
    ));

    // 4. GraphQL `aiHarnessPooledQuota` and `aiHarnessQuotas(driverKind: "antigravity")`:
    //    - Denied caller receives FORBIDDEN first (authorization runs before refusal).
    //    - Authorized caller is rejected BEFORE `quota_service` is even invoked!
    struct PanicQuotaService;

    #[async_trait]
    impl AiHarnessQuotaService for PanicQuotaService {
        async fn quota_snapshot(
            &self,
            _: &AuthPrincipal,
            _: AiScope,
            _: AiHarnessInstanceId,
        ) -> Result<AiHarnessQuotaSnapshot, AiError> {
            Ok(AiHarnessQuotaSnapshot {
                instance_id: "agy-1".to_owned(),
                driver_kind: AiHarnessDriverKind::ANTIGRAVITY.to_owned(),
                checked_at: 1_700_000_000,
                credential_fingerprint: None,
                needs_usage_access: false,
                zero_spend_cap: false,
                unavailable: Some(AiQuotaUnavailableReason::Unsupported),
                reset_credits: None,
                windows: Vec::new(),
            })
        }

        async fn quota_snapshots(
            &self,
            _: &AuthPrincipal,
            _: AiScope,
            driver_kind: Option<AiHarnessDriverKind>,
        ) -> Result<Vec<AiHarnessQuotaSnapshot>, AiError> {
            assert_ne!(
                driver_kind.as_ref().map(AiHarnessDriverKind::as_str),
                Some(AiHarnessDriverKind::ANTIGRAVITY),
                "quota_service must never be called for antigravity"
            );
            let mut snapshots = vec![AiHarnessQuotaSnapshot {
                instance_id: "codex-1".to_owned(),
                driver_kind: AiHarnessDriverKind::CODEX.to_owned(),
                checked_at: 1_700_000_000,
                credential_fingerprint: None,
                needs_usage_access: false,
                zero_spend_cap: false,
                unavailable: None,
                reset_credits: None,
                windows: vec![
                    AiQuotaWindow::new(
                        "session-5h",
                        AiQuotaWindowKind::Session,
                        "5h",
                        None,
                        20.0,
                        Some(1_700_005_000),
                        Some(300),
                    )
                    .unwrap(),
                ],
            }];
            if driver_kind.is_none() {
                snapshots.push(AiHarnessQuotaSnapshot {
                    instance_id: "agy-1".to_owned(),
                    driver_kind: AiHarnessDriverKind::ANTIGRAVITY.to_owned(),
                    checked_at: 1_700_000_000,
                    credential_fingerprint: None,
                    needs_usage_access: false,
                    zero_spend_cap: false,
                    unavailable: Some(AiQuotaUnavailableReason::Unsupported),
                    reset_credits: None,
                    windows: Vec::new(),
                });
            }
            Ok(snapshots)
        }
    }

    struct AllowAllPolicy;

    #[async_trait]
    impl AiHarnessControlPlaneAccessPolicy for AllowAllPolicy {
        async fn can_access_harness(
            &self,
            _: &AuthPrincipal,
            _: &AiScope,
            _: Option<&AiHarnessInstanceId>,
            _: AiHarnessControlPlaneAction,
        ) -> bool {
            true
        }
    }

    let denied_schema = Schema::build(AiHarnessQueryRoot, AiHarnessMutationRoot, EmptySubscription)
        .data(Arc::new(DenyAllAiHarnessControlPlaneAccessPolicy)
            as Arc<dyn AiHarnessControlPlaneAccessPolicy>)
        .data(Arc::new(PanicQuotaService) as Arc<dyn AiHarnessQuotaService>)
        .finish();
    let allowed_schema =
        Schema::build(AiHarnessQueryRoot, AiHarnessMutationRoot, EmptySubscription)
            .data(Arc::new(AllowAllPolicy) as Arc<dyn AiHarnessControlPlaneAccessPolicy>)
            .data(Arc::new(PanicQuotaService) as Arc<dyn AiHarnessQuotaService>)
            .finish();

    // Use aliases on successful reads so both naming modes check the same payload.
    #[cfg(not(graphql_case_pascal))]
    let [pooled, filtered, single, mixed, codex] = [
        r#"{ aiHarnessPooledQuota(scope: { kind: "org", id: "t1" }, driverKind: "antigravity") { driverKind } }"#,
        r#"{ aiHarnessQuotas(scope: { kind: "org", id: "t1" }, driverKind: "antigravity") { instanceId } }"#,
        r#"{ aiHarnessQuota(scope: { kind: "org", id: "t1" }, instanceId: "agy-1") { instanceId } }"#,
        r#"{ rows: aiHarnessQuotas(scope: { kind: "org", id: "t1" }) { id: instanceId driver: driverKind } }"#,
        r#"{ pool: aiHarnessPooledQuota(scope: { kind: "org", id: "t1" }, driverKind: "codex") { driver: driverKind count: contributingInstanceCount } }"#,
    ];
    #[cfg(graphql_case_pascal)]
    let [pooled, filtered, single, mixed, codex] = [
        r#"{ AiHarnessPooledQuota(Scope: { Kind: "org", Id: "t1" }, DriverKind: "antigravity") { DriverKind } }"#,
        r#"{ AiHarnessQuotas(Scope: { Kind: "org", Id: "t1" }, DriverKind: "antigravity") { InstanceId } }"#,
        r#"{ AiHarnessQuota(Scope: { Kind: "org", Id: "t1" }, InstanceId: "agy-1") { InstanceId } }"#,
        r#"{ rows: AiHarnessQuotas(Scope: { Kind: "org", Id: "t1" }) { id: InstanceId driver: DriverKind } }"#,
        r#"{ pool: AiHarnessPooledQuota(Scope: { Kind: "org", Id: "t1" }, DriverKind: "codex") { driver: DriverKind count: ContributingInstanceCount } }"#,
    ];

    for (query, expected) in [
        (pooled, "AI_INVALID_INPUT"),
        (filtered, "AI_INVALID_CONFIGURATION"),
        (single, "AI_INVALID_CONFIGURATION"),
    ] {
        let denied = denied_schema
            .execute(Request::new(query).data(principal("user-1", &[])))
            .await;
        assert_eq!(denied.errors.len(), 1, "{query}");
        assert_eq!(
            error_code(&denied).as_deref(),
            Some("AI_FORBIDDEN"),
            "{query}"
        );

        let allowed = allowed_schema
            .execute(Request::new(query).data(principal("admin-1", &["admin"])))
            .await;
        assert_eq!(allowed.errors.len(), 1, "{query}");
        assert_eq!(error_code(&allowed).as_deref(), Some(expected), "{query}");
    }

    // Mixed lists exclude Antigravity and the Codex instance still contributes.
    for (query, expected) in [
        (
            mixed,
            serde_json::json!({"rows": [{"id": "codex-1", "driver": "codex"}]}),
        ),
        (
            codex,
            serde_json::json!({"pool": {"driver": "codex", "count": 1}}),
        ),
    ] {
        let response = allowed_schema
            .execute(Request::new(query).data(principal("admin-1", &["admin"])))
            .await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        assert_eq!(response.data.into_json().unwrap(), expected, "{query}");
    }
}
