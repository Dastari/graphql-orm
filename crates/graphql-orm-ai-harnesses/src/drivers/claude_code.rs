//! Local-CLI control-plane driver for Claude Code (`claude`).

use async_trait::async_trait;
use graphql_orm_ai::{
    AiError, AiHarnessAuthCallbackSubmission, AiHarnessAuthCredentialEntry,
    AiHarnessAuthFlowStatus, AiHarnessAuthInteraction, AiHarnessAuthUrl, AiHarnessDriverKind,
    AiHarnessInstallOrigin, AiHarnessModelCapabilitiesView, AiHarnessModelCatalogEntry,
    AiHarnessQuotaSnapshot, AiHarnessUpdateArgvPlan, AiProviderOptionChoice,
    AiProviderOptionDescriptor, AiProviderOptionRole, ModelReasoningEffort,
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

const CLAUDE_ENV_HOME: &str = "CLAUDE_CONFIG_DIR";
const CLAUDE_AUTH_FILE: &str = ".credentials.json";
const CLAUDE_FINGERPRINT_FILES: &[&str] = &[".credentials.json", "account.json"];

/// Local-CLI control-plane driver for Claude Code (`claude`).
#[derive(Clone, Copy, Debug, Default)]
pub struct ClaudeCodeHarnessDriver;

impl ClaudeCodeHarnessDriver {
    /// Creates a Claude Code local-CLI driver.
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl LocalHarnessDriver for ClaudeCodeHarnessDriver {
    fn driver_kind(&self) -> AiHarnessDriverKind {
        AiHarnessDriverKind::claude_code()
    }

    fn default_binary_name(&self) -> &'static str {
        "claude"
    }

    async fn probe_discovery(
        &self,
        config: &AiHarnessInstanceConfig,
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<DriverDiscoveryProbe, AiError> {
        probe_cli_discovery(config, CLAUDE_ENV_HOME, true, runner, limits).await
    }

    async fn list_models(
        &self,
        _config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<Vec<AiHarnessModelCatalogEntry>, AiError> {
        let extended_thinking = AiProviderOptionDescriptor::Boolean {
            id: "extended_thinking".to_owned(),
            label: "Extended Thinking".to_owned(),
            default_value: Some(true),
            current_value: true,
            role: AiProviderOptionRole::Reasoning,
        };
        let permission_mode = AiProviderOptionDescriptor::Select {
            id: "permission_mode".to_owned(),
            label: "Permission Mode".to_owned(),
            options: vec![
                AiProviderOptionChoice {
                    value: "default".to_owned(),
                    label: "Default".to_owned(),
                    description: Some("Ask before sensitive actions".to_owned()),
                },
                AiProviderOptionChoice {
                    value: "plan".to_owned(),
                    label: "Plan Only".to_owned(),
                    description: Some("Read-only planning without workspace writes".to_owned()),
                },
            ],
            default_value: Some("default".to_owned()),
            current_value: Some("default".to_owned()),
            role: AiProviderOptionRole::Mode,
        };

        let models = vec![
            AiHarnessModelCatalogEntry {
                model_id: "claude-opus-4-6".to_owned(),
                display_name: "Claude Opus 4.6".to_owned(),
                context_window: Some(1_000_000),
                max_output_tokens: Some(128_000),
                option_descriptors: vec![
                    reasoning_option(
                        "claude-opus-4-6",
                        &[
                            ModelReasoningEffort::Low,
                            ModelReasoningEffort::Medium,
                            ModelReasoningEffort::High,
                            ModelReasoningEffort::Max,
                        ],
                        ModelReasoningEffort::High,
                    )?,
                    extended_thinking.clone(),
                    permission_mode.clone(),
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
                model_id: "claude-sonnet-4-6".to_owned(),
                display_name: "Claude Sonnet 4.6".to_owned(),
                context_window: Some(1_000_000),
                max_output_tokens: Some(64_000),
                option_descriptors: vec![
                    reasoning_option(
                        "claude-sonnet-4-6",
                        &[
                            ModelReasoningEffort::Low,
                            ModelReasoningEffort::Medium,
                            ModelReasoningEffort::High,
                        ],
                        ModelReasoningEffort::Medium,
                    )?,
                    extended_thinking,
                    permission_mode,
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
            &["update"],
            "@anthropic-ai/claude-code",
            "npm:@anthropic-ai/claude-code",
        )
    }

    fn manual_update_command(&self, install_origin: AiHarnessInstallOrigin) -> String {
        match install_origin {
            AiHarnessInstallOrigin::NativeInstaller => "claude update".to_owned(),
            AiHarnessInstallOrigin::Npm => {
                "npm install -g @anthropic-ai/claude-code@latest".to_owned()
            }
            AiHarnessInstallOrigin::Mise => "mise upgrade npm:@anthropic-ai/claude-code".to_owned(),
            AiHarnessInstallOrigin::SystemPackageManager => {
                "Upgrade claude through your system package manager".to_owned()
            }
            AiHarnessInstallOrigin::ContainerImmutable => {
                "Rebuild the container image with an updated claude binary".to_owned()
            }
            _ => "Update claude manually using the installer that provisioned it".to_owned(),
        }
    }

    async fn probe_account(
        &self,
        config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAccountProbe, AiError> {
        probe_profile_account(config, CLAUDE_AUTH_FILE, CLAUDE_FINGERPRINT_FILES, limits)
    }

    async fn start_auth_flow(
        &self,
        _config: &AiHarnessInstanceConfig,
        flow_id: &str,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        let url = AiHarnessAuthUrl::parse(format!(
            "https://claude.ai/oauth/authorize?client=claude-code&flow={flow_id}"
        ))?;
        Ok(DriverAuthStepResult {
            status: AiHarnessAuthFlowStatus::Waiting,
            interaction: Some(AiHarnessAuthInteraction::Browser {
                url,
                requires_consent: true,
                accepts_callback: true,
            }),
            status_message: Some("Waiting for interactive Claude Code sign-in.".to_owned()),
        })
    }

    async fn submit_auth_callback(
        &self,
        config: &AiHarnessInstanceConfig,
        submission: &AiHarnessAuthCallbackSubmission,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        persist_callback_in_profile(config, CLAUDE_AUTH_FILE, submission)
    }

    async fn submit_auth_credentials(
        &self,
        config: &AiHarnessInstanceConfig,
        _flow_id: &str,
        entries: &[AiHarnessAuthCredentialEntry],
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        persist_credentials_in_profile(config, CLAUDE_AUTH_FILE, "api_key", entries)
    }

    async fn sign_out(
        &self,
        config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<(), AiError> {
        clear_profile_credentials(config.profile_dir.as_deref(), CLAUDE_FINGERPRINT_FILES)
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
            CLAUDE_ENV_HOME,
            &["usage", "--json"],
            account,
            checked_at,
            runner,
            limits,
        )
        .await
    }
}
