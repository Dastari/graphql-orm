//! Local-CLI control-plane driver for Antigravity (`antigravity`).

use async_trait::async_trait;
use graphql_orm_ai::{
    AiError, AiHarnessAuthCallbackSubmission, AiHarnessAuthCredentialEntry,
    AiHarnessAuthFlowStatus, AiHarnessAuthInteraction, AiHarnessDriverKind, AiHarnessHttpsUrl,
    AiHarnessInstallOrigin, AiHarnessModelCapabilitiesView, AiHarnessModelCatalogEntry,
    AiHarnessQuotaSnapshot, AiHarnessUpdateArgvPlan, ModelReasoningEffort,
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

const ANTIGRAVITY_ENV_HOME: &str = "ANTIGRAVITY_HOME";
const ANTIGRAVITY_AUTH_FILE: &str = "credentials.json";
const ANTIGRAVITY_FINGERPRINT_FILES: &[&str] = &["credentials.json", "account.json"];

/// Local-CLI control-plane driver for Antigravity (`antigravity`).
#[derive(Clone, Copy, Debug, Default)]
pub struct AntigravityHarnessDriver;

impl AntigravityHarnessDriver {
    /// Creates an Antigravity local-CLI driver.
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl LocalHarnessDriver for AntigravityHarnessDriver {
    fn driver_kind(&self) -> AiHarnessDriverKind {
        AiHarnessDriverKind::antigravity()
    }

    fn default_binary_name(&self) -> &'static str {
        "antigravity"
    }

    async fn probe_discovery(
        &self,
        config: &AiHarnessInstanceConfig,
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<DriverDiscoveryProbe, AiError> {
        probe_cli_discovery(config, ANTIGRAVITY_ENV_HOME, true, runner, limits).await
    }

    async fn list_models(
        &self,
        _config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<Vec<AiHarnessModelCatalogEntry>, AiError> {
        let models = vec![
            AiHarnessModelCatalogEntry {
                model_id: "gemini-2.5-pro".to_owned(),
                display_name: "Gemini 2.5 Pro".to_owned(),
                context_window: Some(1_000_000),
                max_output_tokens: Some(65_536),
                option_descriptors: vec![reasoning_option(
                    "gemini-2.5-pro",
                    &[
                        ModelReasoningEffort::Low,
                        ModelReasoningEffort::Medium,
                        ModelReasoningEffort::High,
                    ],
                    ModelReasoningEffort::Medium,
                )?],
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
                model_id: "gemini-2.5-flash".to_owned(),
                display_name: "Gemini 2.5 Flash".to_owned(),
                context_window: Some(1_000_000),
                max_output_tokens: Some(65_536),
                option_descriptors: vec![reasoning_option(
                    "gemini-2.5-flash",
                    &[
                        ModelReasoningEffort::None,
                        ModelReasoningEffort::Low,
                        ModelReasoningEffort::Medium,
                        ModelReasoningEffort::High,
                    ],
                    ModelReasoningEffort::Low,
                )?],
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
            "@google/antigravity",
            "npm:@google/antigravity",
        )
    }

    fn manual_update_command(&self, install_origin: AiHarnessInstallOrigin) -> String {
        match install_origin {
            AiHarnessInstallOrigin::NativeInstaller => "antigravity update".to_owned(),
            AiHarnessInstallOrigin::Npm => "npm install -g @google/antigravity@latest".to_owned(),
            AiHarnessInstallOrigin::Mise => "mise upgrade npm:@google/antigravity".to_owned(),
            AiHarnessInstallOrigin::SystemPackageManager => {
                "Upgrade antigravity through your system package manager".to_owned()
            }
            AiHarnessInstallOrigin::ContainerImmutable => {
                "Rebuild the container image with an updated antigravity binary".to_owned()
            }
            _ => "Update antigravity manually using the installer that provisioned it".to_owned(),
        }
    }

    async fn probe_account(
        &self,
        config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAccountProbe, AiError> {
        probe_profile_account(
            config,
            ANTIGRAVITY_AUTH_FILE,
            ANTIGRAVITY_FINGERPRINT_FILES,
            limits,
        )
    }

    async fn start_auth_flow(
        &self,
        _config: &AiHarnessInstanceConfig,
        flow_id: &str,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        let url = AiHarnessHttpsUrl::parse("https://accounts.google.com/device")?;
        let code_body = flow_id
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(8)
            .collect::<String>()
            .to_ascii_uppercase();
        let user_code = if code_body.len() >= 8 {
            format!("{}-{}", &code_body[..4], &code_body[4..8])
        } else {
            "AGY0-0001".to_owned()
        };
        Ok(DriverAuthStepResult {
            status: AiHarnessAuthFlowStatus::Waiting,
            interaction: Some(AiHarnessAuthInteraction::DeviceCode { url, user_code }),
            status_message: Some(
                "Waiting for Antigravity device-code sign-in verification.".to_owned(),
            ),
        })
    }

    async fn submit_auth_callback(
        &self,
        config: &AiHarnessInstanceConfig,
        submission: &AiHarnessAuthCallbackSubmission,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        persist_callback_in_profile(config, ANTIGRAVITY_AUTH_FILE, submission)
    }

    async fn submit_auth_credentials(
        &self,
        config: &AiHarnessInstanceConfig,
        _flow_id: &str,
        entries: &[AiHarnessAuthCredentialEntry],
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        persist_credentials_in_profile(config, ANTIGRAVITY_AUTH_FILE, "api_key", entries)
    }

    async fn sign_out(
        &self,
        config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<(), AiError> {
        clear_profile_credentials(config.profile_dir.as_deref(), ANTIGRAVITY_FINGERPRINT_FILES)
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
            ANTIGRAVITY_ENV_HOME,
            &["quota", "--json"],
            account,
            checked_at,
            runner,
            limits,
        )
        .await
    }
}
