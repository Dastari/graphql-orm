//! Local-CLI control-plane driver for Codex (`codex`).

use async_trait::async_trait;
use graphql_orm_ai::{
    AiError, AiHarnessAuthCallbackSubmission, AiHarnessAuthCredentialEntry,
    AiHarnessAuthFlowStatus, AiHarnessAuthInteraction, AiHarnessAuthUrl, AiHarnessDriverKind,
    AiHarnessHttpsUrl, AiHarnessInstallOrigin, AiHarnessModelCapabilitiesView,
    AiHarnessModelCatalogEntry, AiHarnessQuotaSnapshot, AiHarnessUpdateArgvPlan,
    AiProviderOptionChoice, AiProviderOptionDescriptor, AiProviderOptionRole, ModelReasoningEffort,
};

use crate::config::{AiHarnessCommandLimits, AiHarnessInstanceConfig};
use crate::driver::{
    DriverAccountProbe, DriverAuthStepResult, DriverDiscoveryProbe, LocalHarnessDriver,
};
use crate::drivers::{
    build_standard_update_plan, clear_profile_credentials, persist_callback_in_profile,
    persist_credentials_in_profile, probe_cli_discovery, probe_cli_or_profile_quota,
    probe_profile_account, reasoning_option,
};
use crate::process::AiHarnessCommandRunner;

const CODEX_ENV_HOME: &str = "CODEX_HOME";
const CODEX_AUTH_FILE: &str = "auth.json";
const CODEX_FINGERPRINT_FILES: &[&str] = &["auth.json", "credentials.json"];

/// Local-CLI control-plane driver for Codex (`codex`).
#[derive(Clone, Copy, Debug, Default)]
pub struct CodexHarnessDriver;

impl CodexHarnessDriver {
    /// Creates a Codex local-CLI driver.
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl LocalHarnessDriver for CodexHarnessDriver {
    fn driver_kind(&self) -> AiHarnessDriverKind {
        AiHarnessDriverKind::codex()
    }

    fn default_binary_name(&self) -> &'static str {
        "codex"
    }

    async fn probe_discovery(
        &self,
        config: &AiHarnessInstanceConfig,
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<DriverDiscoveryProbe, AiError> {
        probe_cli_discovery(config, CODEX_ENV_HOME, true, runner, limits).await
    }

    async fn list_models(
        &self,
        _config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<Vec<AiHarnessModelCatalogEntry>, AiError> {
        let approval_mode = AiProviderOptionDescriptor::Select {
            id: "approval_mode".to_owned(),
            label: "Approval Mode".to_owned(),
            options: vec![
                AiProviderOptionChoice {
                    value: "suggest".to_owned(),
                    label: "Suggest".to_owned(),
                    description: Some("Require approval before edits or commands".to_owned()),
                },
                AiProviderOptionChoice {
                    value: "auto_edit".to_owned(),
                    label: "Auto Edit".to_owned(),
                    description: Some("Approve file edits while gating commands".to_owned()),
                },
            ],
            default_value: Some("suggest".to_owned()),
            current_value: Some("suggest".to_owned()),
            role: AiProviderOptionRole::Mode,
        };

        let models = vec![
            AiHarnessModelCatalogEntry {
                model_id: "gpt-5.3-codex".to_owned(),
                display_name: "GPT-5.3 Codex".to_owned(),
                context_window: Some(400_000),
                max_output_tokens: Some(128_000),
                option_descriptors: vec![
                    reasoning_option(
                        "gpt-5.3-codex",
                        &[
                            ModelReasoningEffort::Low,
                            ModelReasoningEffort::Medium,
                            ModelReasoningEffort::High,
                            ModelReasoningEffort::XHigh,
                        ],
                        ModelReasoningEffort::High,
                    )?,
                    approval_mode.clone(),
                ],
                capabilities: AiHarnessModelCapabilitiesView {
                    streaming: true,
                    image_input: true,
                    file_input: true,
                    custom_tools: true,
                    structured_output: true,
                    visible_reasoning_summaries: true,
                    local: false,
                },
            },
            AiHarnessModelCatalogEntry {
                model_id: "gpt-5.2-codex".to_owned(),
                display_name: "GPT-5.2 Codex".to_owned(),
                context_window: Some(256_000),
                max_output_tokens: Some(64_000),
                option_descriptors: vec![
                    reasoning_option(
                        "gpt-5.2-codex",
                        &[
                            ModelReasoningEffort::Low,
                            ModelReasoningEffort::Medium,
                            ModelReasoningEffort::High,
                        ],
                        ModelReasoningEffort::Medium,
                    )?,
                    approval_mode,
                ],
                capabilities: AiHarnessModelCapabilitiesView {
                    streaming: true,
                    image_input: true,
                    file_input: true,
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
            &["upgrade"],
            "@openai/codex",
            "npm:@openai/codex",
        )
    }

    fn manual_update_command(&self, install_origin: AiHarnessInstallOrigin) -> String {
        match install_origin {
            AiHarnessInstallOrigin::Npm => "npm install -g @openai/codex@latest".to_owned(),
            AiHarnessInstallOrigin::Mise => "mise upgrade npm:@openai/codex".to_owned(),
            AiHarnessInstallOrigin::NativeInstaller => "codex upgrade".to_owned(),
            AiHarnessInstallOrigin::SystemPackageManager => {
                "Upgrade codex through your system package manager".to_owned()
            }
            AiHarnessInstallOrigin::ContainerImmutable => {
                "Rebuild the container image with an updated codex binary".to_owned()
            }
            _ => "Update codex manually using the installer that provisioned it".to_owned(),
        }
    }

    async fn probe_account(
        &self,
        config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAccountProbe, AiError> {
        probe_profile_account(config, CODEX_AUTH_FILE, CODEX_FINGERPRINT_FILES, limits)
    }

    async fn start_auth_flow(
        &self,
        config: &AiHarnessInstanceConfig,
        flow_id: &str,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        let interaction = if config.profile_dir.is_some() {
            let url = AiHarnessAuthUrl::parse(format!(
                "https://auth.openai.com/oauth/authorize?client=codex&flow={flow_id}"
            ))?;
            AiHarnessAuthInteraction::Browser {
                url,
                requires_consent: true,
                accepts_callback: true,
            }
        } else {
            let url = AiHarnessHttpsUrl::parse("https://auth.openai.com/codex/device")?;
            let short_code = flow_id
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .take(8)
                .collect::<String>()
                .to_ascii_uppercase();
            AiHarnessAuthInteraction::DeviceCode {
                url,
                user_code: if short_code.is_empty() {
                    "CODEX-0001".to_owned()
                } else {
                    short_code
                },
            }
        };
        Ok(DriverAuthStepResult {
            status: AiHarnessAuthFlowStatus::Waiting,
            interaction: Some(interaction),
            status_message: Some("Waiting for interactive Codex account sign-in.".to_owned()),
        })
    }

    async fn submit_auth_callback(
        &self,
        config: &AiHarnessInstanceConfig,
        submission: &AiHarnessAuthCallbackSubmission,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        persist_callback_in_profile(config, CODEX_AUTH_FILE, submission)
    }

    async fn submit_auth_credentials(
        &self,
        config: &AiHarnessInstanceConfig,
        _flow_id: &str,
        entries: &[AiHarnessAuthCredentialEntry],
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        persist_credentials_in_profile(config, CODEX_AUTH_FILE, "api_key", entries)
    }

    async fn sign_out(
        &self,
        config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<(), AiError> {
        clear_profile_credentials(config.profile_dir.as_deref(), CODEX_FINGERPRINT_FILES)
    }

    async fn probe_quota(
        &self,
        config: &AiHarnessInstanceConfig,
        account: &DriverAccountProbe,
        checked_at: i64,
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<AiHarnessQuotaSnapshot, AiError> {
        probe_cli_or_profile_quota(
            config,
            CODEX_ENV_HOME,
            &["status", "--json"],
            account,
            checked_at,
            runner,
            limits,
        )
        .await
    }
}
