//! Local-CLI control-plane driver for Antigravity (`antigravity-acp`).
//!
//! Strict Google Antigravity Terms of Service & Issue #1240 Slice A compliance:
//! - Generic unverified probing (including `--version`) is disabled until an
//!   official `antigravity-acp` release artifact is reviewed and pinned.
//! - Account status, interactive login, logout, model catalog, auto-update,
//!   quota probing, and local transcript scanning all fail closed with zero
//!   subprocess execution and zero credential-file inspection.

use async_trait::async_trait;
use graphql_orm_ai::{
    AiError, AiHarnessAuthCallbackSubmission, AiHarnessAuthCredentialEntry,
    AiHarnessCapabilitiesView, AiHarnessDriverKind, AiHarnessInstallOrigin,
    AiHarnessModelCatalogEntry, AiHarnessQuotaSnapshot, AiHarnessUpdateArgvPlan,
};

use crate::config::{AiHarnessCommandLimits, AiHarnessInstanceConfig};
use crate::driver::{
    DriverAccountProbe, DriverAuthStepResult, DriverDiscoveryProbe, LocalHarnessDriver,
    ReviewedCliCommands,
};
use crate::drivers::{unsupported_interactive_auth_error, unsupported_model_catalog_error};
use crate::process::AiHarnessCommandRunner;

const ANTIGRAVITY_ENV_HOME: &str = "ANTIGRAVITY_HOME";

/// Reviewed CLI command table for Antigravity (unverified in Slice A; all
/// generic probing and management subcommands remain disabled and fail closed).
pub const ANTIGRAVITY_REVIEWED_COMMANDS: ReviewedCliCommands = ReviewedCliCommands {
    verified_cli_version: "unverified",
    version: &[],
    native_update: None,
    auth_status: None,
    logout: None,
};

/// Local-CLI control-plane driver for Antigravity (`antigravity-acp`).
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
        "antigravity-acp"
    }

    fn profile_env_key(&self) -> &'static str {
        ANTIGRAVITY_ENV_HOME
    }

    fn reviewed_commands(&self) -> ReviewedCliCommands {
        ANTIGRAVITY_REVIEWED_COMMANDS
    }

    fn supports_account_status(&self) -> bool {
        false
    }

    async fn probe_discovery(
        &self,
        config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverDiscoveryProbe, AiError> {
        config.validate()?;
        // Slice A: disable unverified generic probing for Antigravity until a
        // reviewed official binary manifest is pinned. Never spawn an
        // unverified executable or inspect local credential files.
        Ok(DriverDiscoveryProbe {
            installed: false,
            observed_version: None,
            install_origin: config
                .install_origin_override
                .unwrap_or(AiHarnessInstallOrigin::Unknown),
            capabilities: AiHarnessCapabilitiesView {
                supports_model_catalog: false,
                supports_update_check: false,
                supports_auto_update: false,
                supports_account_status: false,
                supports_interactive_login: false,
                supports_quota_probe: false,
                supports_local_execution: false,
            },
        })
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
                "Rebuild the container image with a reviewed official antigravity-acp binary"
                    .to_owned()
            }
            AiHarnessInstallOrigin::SystemPackageManager => {
                "Upgrade antigravity-acp manually through your reviewed system package manager"
                    .to_owned()
            }
            _ => {
                "Update antigravity-acp manually from the official distribution after release review"
                    .to_owned()
            }
        }
    }

    async fn probe_account(
        &self,
        _config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAccountProbe, AiError> {
        Err(AiError::InvalidConfiguration(
            "account status probing is prohibited for the `antigravity` local CLI driver"
                .to_owned(),
        ))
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
        _config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<(), AiError> {
        Err(AiError::InvalidConfiguration(
            "sign-out is unsupported for the `antigravity` local CLI driver".to_owned(),
        ))
    }

    async fn probe_quota(
        &self,
        _config: &AiHarnessInstanceConfig,
        _account: &DriverAccountProbe,
        _checked_at: i64,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<AiHarnessQuotaSnapshot, AiError> {
        Err(AiError::InvalidConfiguration(
            "quota probing is prohibited for `antigravity` harnesses".to_owned(),
        ))
    }
}
