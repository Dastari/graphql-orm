//! Local-CLI control-plane driver for Codex (`codex`).
//!
//! Reviewed CLI subcommands verified via `codex --help` against
//! **`codex-cli 0.174.0`**:
//! - `codex --version`
//! - `codex update`
//! - `codex login status`
//! - `codex logout`
//!
//! Standalone quota probing, live CLI model catalog listing, and interactive
//! OAuth/API-key sign-in through this driver are not supported and fail closed
//! as unsupported. Vendor credential files in `CODEX_HOME` are never written or
//! truncated by this driver.

use async_trait::async_trait;
use graphql_orm_ai::{
    AiError, AiHarnessAuthCallbackSubmission, AiHarnessAuthCredentialEntry, AiHarnessDriverKind,
    AiHarnessInstallOrigin, AiHarnessModelCatalogEntry, AiHarnessQuotaSnapshot,
    AiHarnessUpdateArgvPlan,
};

use crate::config::{AiHarnessCommandLimits, AiHarnessInstanceConfig};
use crate::driver::{
    DriverAccountProbe, DriverAuthStepResult, DriverDiscoveryProbe, LocalHarnessDriver,
    ReviewedCliCommands,
};
use crate::drivers::{
    build_verified_update_plan, isolated_env, probe_cli_discovery, probe_profile_account_readonly,
    run_vendor_logout, unsupported_interactive_auth_error, unsupported_model_catalog_error,
    unsupported_quota_snapshot,
};
use crate::process::{AiHarnessCommandRequest, AiHarnessCommandRunner, verify_executable_on_disk};

const CODEX_ENV_HOME: &str = "CODEX_HOME";
const CODEX_AUTH_FILE: &str = "auth.json";
const CODEX_FINGERPRINT_FILES: &[&str] = &["auth.json"];
const CODEX_MISE_TOOL: &str = "npm:@openai/codex";

/// Reviewed, `--help`-verified subcommands for `codex-cli 0.174.0`.
pub const CODEX_REVIEWED_COMMANDS: ReviewedCliCommands = ReviewedCliCommands {
    verified_cli_version: "codex-cli 0.174.0",
    version: &["--version"],
    native_update: Some(&["update"]),
    auth_status: Some(&["login", "status"]),
    logout: Some(&["logout"]),
};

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

    fn profile_env_key(&self) -> &'static str {
        CODEX_ENV_HOME
    }

    fn reviewed_commands(&self) -> ReviewedCliCommands {
        CODEX_REVIEWED_COMMANDS
    }

    async fn probe_discovery(
        &self,
        config: &AiHarnessInstanceConfig,
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<DriverDiscoveryProbe, AiError> {
        probe_cli_discovery(
            config,
            CODEX_ENV_HOME,
            CODEX_REVIEWED_COMMANDS,
            Some(CODEX_MISE_TOOL),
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
        Err(unsupported_model_catalog_error(AiHarnessDriverKind::CODEX))
    }

    fn build_update_plan(
        &self,
        config: &AiHarnessInstanceConfig,
        install_origin: AiHarnessInstallOrigin,
    ) -> Result<Option<AiHarnessUpdateArgvPlan>, AiError> {
        build_verified_update_plan(
            config,
            install_origin,
            CODEX_REVIEWED_COMMANDS,
            Some(CODEX_MISE_TOOL),
        )
    }

    fn manual_update_command(&self, install_origin: AiHarnessInstallOrigin) -> String {
        match install_origin {
            AiHarnessInstallOrigin::NativeInstaller => "codex update".to_owned(),
            AiHarnessInstallOrigin::Npm => "npm install -g @openai/codex@latest".to_owned(),
            AiHarnessInstallOrigin::Mise => "mise upgrade npm:@openai/codex".to_owned(),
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
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAccountProbe, AiError> {
        let mut probe = probe_profile_account_readonly(
            config,
            CODEX_AUTH_FILE,
            CODEX_FINGERPRINT_FILES,
            limits,
        )?;
        // If no local profile metadata proved signed-in status, optionally
        // consult verified read-only `codex login status` when the binary is
        // present on disk.
        if !probe.signed_in
            && let (Some(executable), Some(status_args)) = (
                config.executable_path.as_deref(),
                CODEX_REVIEWED_COMMANDS.auth_status,
            )
            && verify_executable_on_disk(executable, false).is_ok()
        {
            let request = AiHarnessCommandRequest {
                executable: executable.to_path_buf(),
                args: status_args.iter().map(|arg| (*arg).to_owned()).collect(),
                env: isolated_env(CODEX_ENV_HOME, config)?,
                current_dir: None,
                timeout: limits.probe_timeout,
                maximum_stdout_bytes: limits.maximum_stdout_bytes,
                maximum_stderr_bytes: limits.maximum_stderr_bytes,
            };
            if let Ok(output) = runner.run(request).await
                && output.success
            {
                let combined = format!("{}\n{}", output.stdout, output.stderr).to_ascii_lowercase();
                if combined.contains("logged in") && !combined.contains("not logged in") {
                    probe.signed_in = true;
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
            AiHarnessDriverKind::CODEX,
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
            AiHarnessDriverKind::CODEX,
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
            AiHarnessDriverKind::CODEX,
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
            CODEX_ENV_HOME,
            CODEX_REVIEWED_COMMANDS,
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
