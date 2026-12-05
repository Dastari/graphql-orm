//! Local-CLI control-plane driver for Grok ACP (`grok`).

use async_trait::async_trait;
use graphql_orm_ai::{
    AiError, AiHarnessAuthCallbackSubmission, AiHarnessAuthCredentialEntry,
    AiHarnessAuthFlowStatus, AiHarnessAuthInteraction, AiHarnessCredentialFieldDescriptor,
    AiHarnessCredentialFieldKind, AiHarnessDriverKind, AiHarnessInstallOrigin,
    AiHarnessModelCapabilitiesView, AiHarnessModelCatalogEntry, AiHarnessQuotaSnapshot,
    AiHarnessUpdateArgvPlan, AiProviderOptionChoice, AiProviderOptionDescriptor,
    AiProviderOptionRole, AiQuotaUnavailableReason, ModelReasoningEffort,
};

use crate::config::{AiHarnessCommandLimits, AiHarnessInstanceConfig};
use crate::driver::{
    DriverAccountProbe, DriverAuthStepResult, DriverDiscoveryProbe, LocalHarnessDriver,
};
use crate::drivers::{
    build_standard_update_plan, clear_profile_credentials, persist_callback_in_profile,
    persist_credentials_in_profile, probe_cli_discovery, probe_profile_account, reasoning_option,
};
use crate::process::AiHarnessCommandRunner;

const GROK_ENV_HOME: &str = "GROK_HOME";
const GROK_AUTH_FILE: &str = "credentials.json";
const GROK_FINGERPRINT_FILES: &[&str] = &["credentials.json", "account.json"];

/// Local-CLI control-plane driver for Grok ACP (`grok`).
///
/// Honestly reports [`AiQuotaUnavailableReason::Unsupported`] for quota probes
/// because upstream Grok ACP exposes no plan-quota window endpoint.
#[derive(Clone, Copy, Debug, Default)]
pub struct GrokAcpHarnessDriver;

impl GrokAcpHarnessDriver {
    /// Creates a Grok ACP local-CLI driver.
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl LocalHarnessDriver for GrokAcpHarnessDriver {
    fn driver_kind(&self) -> AiHarnessDriverKind {
        AiHarnessDriverKind::grok_acp()
    }

    fn default_binary_name(&self) -> &'static str {
        "grok"
    }

    async fn probe_discovery(
        &self,
        config: &AiHarnessInstanceConfig,
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<DriverDiscoveryProbe, AiError> {
        probe_cli_discovery(config, GROK_ENV_HOME, false, runner, limits).await
    }

    async fn list_models(
        &self,
        _config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<Vec<AiHarnessModelCatalogEntry>, AiError> {
        let acp_mode = AiProviderOptionDescriptor::Select {
            id: "acp_mode".to_owned(),
            label: "ACP Mode".to_owned(),
            options: vec![
                AiProviderOptionChoice {
                    value: "ask".to_owned(),
                    label: "Ask".to_owned(),
                    description: Some("Request host approval for external actions".to_owned()),
                },
                AiProviderOptionChoice {
                    value: "code".to_owned(),
                    label: "Code".to_owned(),
                    description: Some("Standard interactive ACP coding session".to_owned()),
                },
            ],
            default_value: Some("ask".to_owned()),
            current_value: Some("ask".to_owned()),
            role: AiProviderOptionRole::Mode,
        };

        let models = vec![
            AiHarnessModelCatalogEntry {
                model_id: "grok-4".to_owned(),
                display_name: "Grok 4".to_owned(),
                context_window: Some(256_000),
                max_output_tokens: Some(64_000),
                option_descriptors: vec![
                    reasoning_option(
                        "grok-4",
                        &[ModelReasoningEffort::Low, ModelReasoningEffort::High],
                        ModelReasoningEffort::High,
                    )?,
                    acp_mode.clone(),
                ],
                capabilities: AiHarnessModelCapabilitiesView {
                    streaming: true,
                    image_input: true,
                    file_input: false,
                    custom_tools: true,
                    structured_output: true,
                    visible_reasoning_summaries: true,
                    local: false,
                },
            },
            AiHarnessModelCatalogEntry {
                model_id: "grok-3-mini".to_owned(),
                display_name: "Grok 3 Mini".to_owned(),
                context_window: Some(131_072),
                max_output_tokens: Some(32_768),
                option_descriptors: vec![
                    reasoning_option(
                        "grok-3-mini",
                        &[ModelReasoningEffort::Low, ModelReasoningEffort::High],
                        ModelReasoningEffort::Low,
                    )?,
                    acp_mode,
                ],
                capabilities: AiHarnessModelCapabilitiesView {
                    streaming: true,
                    image_input: false,
                    file_input: false,
                    custom_tools: true,
                    structured_output: true,
                    visible_reasoning_summaries: true,
                    local: false,
                },
            },
        ];

        for model in &models {
            model.validate()?;
        }
        Ok(models)
    }

    fn build_update_plan(
        &self,
        config: &AiHarnessInstanceConfig,
        install_origin: AiHarnessInstallOrigin,
    ) -> Result<Option<AiHarnessUpdateArgvPlan>, AiError> {
        build_standard_update_plan(
            config,
            install_origin,
            &["update"],
            "@xai-official/grok-cli",
            "npm:@xai-official/grok-cli",
        )
    }

    fn manual_update_command(&self, install_origin: AiHarnessInstallOrigin) -> String {
        match install_origin {
            AiHarnessInstallOrigin::NativeInstaller => "grok update".to_owned(),
            AiHarnessInstallOrigin::Npm => {
                "npm install -g @xai-official/grok-cli@latest".to_owned()
            }
            AiHarnessInstallOrigin::Mise => "mise upgrade npm:@xai-official/grok-cli".to_owned(),
            AiHarnessInstallOrigin::SystemPackageManager => {
                "Upgrade grok through your system package manager".to_owned()
            }
            AiHarnessInstallOrigin::ContainerImmutable => {
                "Rebuild the container image with an updated grok binary".to_owned()
            }
            _ => "Update grok manually using the installer that provisioned it".to_owned(),
        }
    }

    async fn probe_account(
        &self,
        config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAccountProbe, AiError> {
        probe_profile_account(config, GROK_AUTH_FILE, GROK_FINGERPRINT_FILES, limits)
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
            interaction: Some(AiHarnessAuthInteraction::Credentials {
                fields: vec![
                    AiHarnessCredentialFieldDescriptor {
                        id: "api_key".to_owned(),
                        label: "xAI API Key".to_owned(),
                        kind: AiHarnessCredentialFieldKind::Secret,
                        required: true,
                        placeholder: Some("Enter xAI API key".to_owned()),
                    },
                    AiHarnessCredentialFieldDescriptor {
                        id: "account_label".to_owned(),
                        label: "Account Label".to_owned(),
                        kind: AiHarnessCredentialFieldKind::Text,
                        required: false,
                        placeholder: Some("Optional display handle".to_owned()),
                    },
                ],
            }),
            status_message: Some("Waiting for Grok ACP credential submission.".to_owned()),
        })
    }

    async fn submit_auth_callback(
        &self,
        config: &AiHarnessInstanceConfig,
        submission: &AiHarnessAuthCallbackSubmission,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        persist_callback_in_profile(config, GROK_AUTH_FILE, submission)
    }

    async fn submit_auth_credentials(
        &self,
        config: &AiHarnessInstanceConfig,
        _flow_id: &str,
        entries: &[AiHarnessAuthCredentialEntry],
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        persist_credentials_in_profile(config, GROK_AUTH_FILE, "api_key", entries)
    }

    async fn sign_out(
        &self,
        config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<(), AiError> {
        clear_profile_credentials(config.profile_dir.as_deref(), GROK_FINGERPRINT_FILES)
    }

    async fn probe_quota(
        &self,
        config: &AiHarnessInstanceConfig,
        account: &DriverAccountProbe,
        checked_at: i64,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<AiHarnessQuotaSnapshot, AiError> {
        // Honest Unsupported reporting: never synthesize percentages.
        Ok(AiHarnessQuotaSnapshot {
            instance_id: config.instance_id.as_str().to_owned(),
            driver_kind: self.driver_kind().into(),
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
