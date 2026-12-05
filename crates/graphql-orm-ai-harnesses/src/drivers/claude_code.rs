//! Local-CLI control-plane driver for Claude Code (`claude`).
//!
//! Reviewed CLI subcommands verified via `claude --help` against
//! **`2.1.336 (Claude Code)`**:
//! - `claude --version`
//! - `claude update`
//! - `claude auth status --json`
//! - `claude auth logout`
//!
//! Standalone quota probing, live CLI model catalog listing, and interactive
//! OAuth/API-key sign-in through this driver are not supported and fail closed
//! as unsupported. Vendor credential files in `CLAUDE_CONFIG_DIR` are never
//! written or truncated by this driver.

use async_trait::async_trait;
use graphql_orm_ai::{
    AiError, AiHarnessAuthCallbackSubmission, AiHarnessAuthCredentialEntry, AiHarnessDriverKind,
    AiHarnessInstallOrigin, AiHarnessModelCatalogEntry, AiHarnessQuotaSnapshot,
    AiHarnessUpdateArgvPlan,
};
use serde::Deserialize;

use crate::config::{AiHarnessCommandLimits, AiHarnessInstanceConfig};
use crate::driver::{
    DriverAccountProbe, DriverAuthStepResult, DriverDiscoveryProbe, LocalHarnessDriver,
    ReviewedCliCommands,
};
use crate::drivers::{
    build_verified_update_plan, isolated_env, probe_cli_discovery, probe_profile_account_readonly,
    run_vendor_logout, sanitize_display_label, unsupported_interactive_auth_error,
    unsupported_model_catalog_error, unsupported_quota_snapshot,
};
use crate::process::{AiHarnessCommandRequest, AiHarnessCommandRunner, verify_executable_on_disk};

const CLAUDE_ENV_HOME: &str = "CLAUDE_CONFIG_DIR";
const CLAUDE_AUTH_FILE: &str = ".credentials.json";
const CLAUDE_FINGERPRINT_FILES: &[&str] = &[".credentials.json"];
const CLAUDE_MISE_TOOL: &str = "npm:@anthropic-ai/claude-code";

/// Reviewed, `--help`-verified subcommands for `2.1.336 (Claude Code)`.
pub const CLAUDE_CODE_REVIEWED_COMMANDS: ReviewedCliCommands = ReviewedCliCommands {
    verified_cli_version: "2.1.336 (Claude Code)",
    version: &["--version"],
    native_update: Some(&["update"]),
    auth_status: Some(&["auth", "status", "--json"]),
    logout: Some(&["auth", "logout"]),
};

#[derive(Deserialize)]
struct ClaudeAuthStatusJson {
    #[serde(default, rename = "loggedIn")]
    logged_in: bool,
    #[serde(default)]
    email: Option<String>,
    #[serde(default, rename = "subscriptionType")]
    subscription_type: Option<String>,
}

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

    fn profile_env_key(&self) -> &'static str {
        CLAUDE_ENV_HOME
    }

    fn reviewed_commands(&self) -> ReviewedCliCommands {
        CLAUDE_CODE_REVIEWED_COMMANDS
    }

    async fn probe_discovery(
        &self,
        config: &AiHarnessInstanceConfig,
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<DriverDiscoveryProbe, AiError> {
        probe_cli_discovery(
            config,
            CLAUDE_ENV_HOME,
            CLAUDE_CODE_REVIEWED_COMMANDS,
            Some(CLAUDE_MISE_TOOL),
            true,
            runner,
            limits,
        )
        .await
    }

    async fn list_models(
        &self,
        _config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<Vec<AiHarnessModelCatalogEntry>, AiError> {
        Err(unsupported_model_catalog_error(
            AiHarnessDriverKind::CLAUDE_CODE,
        ))
    }

    fn build_update_plan(
        &self,
        config: &AiHarnessInstanceConfig,
        install_origin: AiHarnessInstallOrigin,
    ) -> Result<Option<AiHarnessUpdateArgvPlan>, AiError> {
        build_verified_update_plan(
            config,
            install_origin,
            CLAUDE_CODE_REVIEWED_COMMANDS,
            Some(CLAUDE_MISE_TOOL),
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
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAccountProbe, AiError> {
        let mut probe = probe_profile_account_readonly(
            config,
            CLAUDE_AUTH_FILE,
            CLAUDE_FINGERPRINT_FILES,
            limits,
        )?;
        // Enrich redacted status using verified read-only `claude auth status --json`
        // when the binary is present on disk.
        if let (Some(executable), Some(status_args)) = (
            config.executable_path.as_deref(),
            CLAUDE_CODE_REVIEWED_COMMANDS.auth_status,
        ) && verify_executable_on_disk(executable, false).is_ok()
        {
            let request = AiHarnessCommandRequest {
                executable: executable.to_path_buf(),
                args: status_args.iter().map(|arg| (*arg).to_owned()).collect(),
                env: isolated_env(CLAUDE_ENV_HOME, config)?,
                current_dir: None,
                timeout: limits.probe_timeout,
                maximum_stdout_bytes: limits.maximum_stdout_bytes,
                maximum_stderr_bytes: limits.maximum_stderr_bytes,
            };
            if let Ok(output) = runner.run(request).await
                && output.success
                && let Ok(parsed) = serde_json::from_str::<ClaudeAuthStatusJson>(&output.stdout)
            {
                probe.signed_in = probe.signed_in || parsed.logged_in;
                if probe.account_label.is_none() {
                    probe.account_label = parsed.email.as_deref().and_then(sanitize_display_label);
                }
                if probe.plan_tier.is_none() {
                    probe.plan_tier = parsed
                        .subscription_type
                        .as_deref()
                        .and_then(sanitize_display_label);
                }
            }
        }
        Ok(probe)
    }

    async fn start_auth_flow(
        &self,
        _config: &AiHarnessInstanceConfig,
        _flow_id: &str,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        Err(unsupported_interactive_auth_error(
            AiHarnessDriverKind::CLAUDE_CODE,
        ))
    }

    async fn submit_auth_callback(
        &self,
        _config: &AiHarnessInstanceConfig,
        _submission: &AiHarnessAuthCallbackSubmission,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        Err(unsupported_interactive_auth_error(
            AiHarnessDriverKind::CLAUDE_CODE,
        ))
    }

    async fn submit_auth_credentials(
        &self,
        _config: &AiHarnessInstanceConfig,
        _flow_id: &str,
        _entries: &[AiHarnessAuthCredentialEntry],
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        Err(unsupported_interactive_auth_error(
            AiHarnessDriverKind::CLAUDE_CODE,
        ))
    }

    async fn sign_out(
        &self,
        config: &AiHarnessInstanceConfig,
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<(), AiError> {
        run_vendor_logout(
            config,
            CLAUDE_ENV_HOME,
            CLAUDE_CODE_REVIEWED_COMMANDS,
            runner,
            limits,
        )
        .await
    }

    async fn probe_quota(
        &self,
        config: &AiHarnessInstanceConfig,
        account: &DriverAccountProbe,
        checked_at: i64,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<AiHarnessQuotaSnapshot, AiError> {
        Ok(unsupported_quota_snapshot(config, account, checked_at))
    }
}
