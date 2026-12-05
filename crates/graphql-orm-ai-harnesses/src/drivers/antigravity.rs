//! Local-CLI control-plane driver for Antigravity (`antigravity`).
//!
//! The `antigravity` CLI was not installed on the verification host, so no
//! update, logout, auth, model, or quota subcommands are assumed or executed.
//! Only `--version` discovery, install-origin classification, and read-only
//! profile fingerprinting are performed; every unverified operation fails
//! closed as unsupported or manual-only.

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
    probe_cli_discovery, probe_profile_account_readonly, run_vendor_logout,
    unsupported_interactive_auth_error, unsupported_model_catalog_error,
    unsupported_quota_snapshot,
};
use crate::process::AiHarnessCommandRunner;

const ANTIGRAVITY_ENV_HOME: &str = "ANTIGRAVITY_HOME";
const ANTIGRAVITY_AUTH_FILE: &str = "credentials.json";
const ANTIGRAVITY_FINGERPRINT_FILES: &[&str] = &["credentials.json"];

/// Reviewed CLI command table for Antigravity (unverified on verification host;
/// all subcommands fail closed as unsupported/manual-only).
pub const ANTIGRAVITY_REVIEWED_COMMANDS: ReviewedCliCommands = ReviewedCliCommands {
    verified_cli_version: "unverified",
    version: &["--version"],
    native_update: None,
    auth_status: None,
    logout: None,
};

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

    fn profile_env_key(&self) -> &'static str {
        ANTIGRAVITY_ENV_HOME
    }

    fn reviewed_commands(&self) -> ReviewedCliCommands {
        ANTIGRAVITY_REVIEWED_COMMANDS
    }

    async fn probe_discovery(
        &self,
        config: &AiHarnessInstanceConfig,
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<DriverDiscoveryProbe, AiError> {
        probe_cli_discovery(
            config,
            ANTIGRAVITY_ENV_HOME,
            ANTIGRAVITY_REVIEWED_COMMANDS,
            None,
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
            AiHarnessDriverKind::ANTIGRAVITY,
        ))
    }

    fn build_update_plan(
        &self,
        _config: &AiHarnessInstanceConfig,
        _install_origin: AiHarnessInstallOrigin,
    ) -> Result<Option<AiHarnessUpdateArgvPlan>, AiError> {
        // Unverified CLI: never construct an auto-update argv plan.
        Ok(None)
    }

    fn manual_update_command(&self, install_origin: AiHarnessInstallOrigin) -> String {
        match install_origin {
            AiHarnessInstallOrigin::ContainerImmutable => {
                "Rebuild the container image with an updated antigravity binary".to_owned()
            }
            AiHarnessInstallOrigin::SystemPackageManager => {
                "Upgrade antigravity through your system package manager".to_owned()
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
        probe_profile_account_readonly(
            config,
            ANTIGRAVITY_AUTH_FILE,
            ANTIGRAVITY_FINGERPRINT_FILES,
            limits,
        )
    }

    async fn start_auth_flow(
        &self,
        _config: &AiHarnessInstanceConfig,
        _flow_id: &str,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        Err(unsupported_interactive_auth_error(
            AiHarnessDriverKind::ANTIGRAVITY,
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
            AiHarnessDriverKind::ANTIGRAVITY,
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
            AiHarnessDriverKind::ANTIGRAVITY,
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
            ANTIGRAVITY_ENV_HOME,
            ANTIGRAVITY_REVIEWED_COMMANDS,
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
