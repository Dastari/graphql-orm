//! Local-CLI control-plane driver for Grok (`grok`).
//!
//! Reviewed CLI subcommands verified via `grok --help` against
//! **`grok 1.0.100`**:
//! - `grok --version`
//! - `grok update`
//! - `grok logout`
//!
//! Live model catalog parsing, standalone quota JSON parsing, and interactive
//! login are not yet wired to verified live schemas and fail closed as
//! unsupported. Vendor credential files in `GROK_HOME` are never written or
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
    build_verified_update_plan, probe_cli_discovery, probe_profile_account_readonly,
    run_vendor_logout, unsupported_interactive_auth_error, unsupported_model_catalog_error,
    unsupported_quota_snapshot,
};
use crate::process::AiHarnessCommandRunner;

const GROK_ENV_HOME: &str = "GROK_HOME";
const GROK_AUTH_FILE: &str = "auth.json";
const GROK_FINGERPRINT_FILES: &[&str] = &["auth.json"];

/// Reviewed, `--help`-verified subcommands for `grok 1.0.100`.
pub const GROK_ACP_REVIEWED_COMMANDS: ReviewedCliCommands = ReviewedCliCommands {
    verified_cli_version: "grok 1.0.100",
    version: &["--version"],
    native_update: Some(&["update"]),
    auth_status: None,
    logout: Some(&["logout"]),
};

/// Local-CLI control-plane driver for Grok ACP (`grok`).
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

    fn profile_env_key(&self) -> &'static str {
        GROK_ENV_HOME
    }

    fn reviewed_commands(&self) -> ReviewedCliCommands {
        GROK_ACP_REVIEWED_COMMANDS
    }

    async fn probe_discovery(
        &self,
        config: &AiHarnessInstanceConfig,
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<DriverDiscoveryProbe, AiError> {
        probe_cli_discovery(
            config,
            GROK_ENV_HOME,
            GROK_ACP_REVIEWED_COMMANDS,
            None,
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
            AiHarnessDriverKind::GROK_ACP,
        ))
    }

    fn build_update_plan(
        &self,
        config: &AiHarnessInstanceConfig,
        install_origin: AiHarnessInstallOrigin,
    ) -> Result<Option<AiHarnessUpdateArgvPlan>, AiError> {
        build_verified_update_plan(config, install_origin, GROK_ACP_REVIEWED_COMMANDS, None)
    }

    fn manual_update_command(&self, install_origin: AiHarnessInstallOrigin) -> String {
        match install_origin {
            AiHarnessInstallOrigin::NativeInstaller => "grok update".to_owned(),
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
        probe_profile_account_readonly(config, GROK_AUTH_FILE, GROK_FINGERPRINT_FILES, limits)
    }

    async fn start_auth_flow(
        &self,
        _config: &AiHarnessInstanceConfig,
        _flow_id: &str,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        Err(unsupported_interactive_auth_error(
            AiHarnessDriverKind::GROK_ACP,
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
            AiHarnessDriverKind::GROK_ACP,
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
            AiHarnessDriverKind::GROK_ACP,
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
            GROK_ENV_HOME,
            GROK_ACP_REVIEWED_COMMANDS,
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
