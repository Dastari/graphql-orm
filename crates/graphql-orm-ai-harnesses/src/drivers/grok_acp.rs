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
    AiError, AiHarnessAuthCallbackSubmission, AiHarnessAuthCredentialEntry,
    AiHarnessCredentialOwner, AiHarnessDriverKind, AiHarnessInstallOrigin,
    AiHarnessModelCatalogEntry, AiHarnessQuotaSnapshot, AiHarnessUpdateArgvPlan,
};
use serde_json::Value;

use crate::config::{AiHarnessCommandLimits, AiHarnessInstanceConfig};
use crate::driver::{
    DriverAccountProbe, DriverAuthStepResult, DriverDiscoveryProbe, LocalHarnessDriver,
    ReviewedCliCommands,
};
use crate::drivers::{
    build_verified_update_plan, probe_cli_discovery, run_vendor_logout, sanitize_display_label,
    unsupported_interactive_auth_error, unsupported_model_catalog_error,
    unsupported_quota_snapshot,
};
use crate::process::{
    AiHarnessCommandRunner, compute_profile_credential_fingerprint, read_bounded_profile_file,
};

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
        probe_grok_account_readonly(config, limits)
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

/// Strictly read-only inspection of `$GROK_HOME/auth.json`.
///
/// Real Grok 1.0.100 `auth.json` is a JSON object keyed by
/// `"<issuer>::<uuid>"`, where each entry is an object holding credential
/// fields (`key`, `refresh_token`) alongside non-secret metadata (`email`,
/// etc.).
///
/// Reports `signed_in = true` only when at least one top-level credential
/// entry object holds a non-empty `key` or `refresh_token`, so an emptied
/// `auth.json` (for example `{}` left behind after logout) reports
/// `signed_in = false`. Never persists, logs, or returns raw credential values.
fn probe_grok_account_readonly(
    config: &AiHarnessInstanceConfig,
    limits: &AiHarnessCommandLimits,
) -> Result<DriverAccountProbe, AiError> {
    let Some(profile_dir) = &config.profile_dir else {
        return Ok(DriverAccountProbe {
            signed_in: false,
            account_label: None,
            plan_tier: None,
            credential_owner: config.credential_owner,
            credential_fingerprint: None,
        });
    };

    let raw_metadata = read_bounded_profile_file(
        profile_dir,
        GROK_AUTH_FILE,
        limits.maximum_profile_file_bytes,
    )?;
    let Some(raw_text) = raw_metadata else {
        return Ok(DriverAccountProbe {
            signed_in: false,
            account_label: None,
            plan_tier: None,
            credential_owner: AiHarnessCredentialOwner::None,
            credential_fingerprint: None,
        });
    };

    let (signed_in, account_label) = parse_grok_auth_json(&raw_text);
    let credential_fingerprint = if signed_in {
        compute_profile_credential_fingerprint(
            profile_dir,
            GROK_FINGERPRINT_FILES,
            limits.maximum_profile_file_bytes,
        )
    } else {
        None
    };

    Ok(DriverAccountProbe {
        signed_in,
        account_label,
        plan_tier: None,
        credential_owner: if signed_in {
            if config.credential_owner == AiHarnessCredentialOwner::None {
                AiHarnessCredentialOwner::HarnessProfileDir
            } else {
                config.credential_owner
            }
        } else {
            AiHarnessCredentialOwner::None
        },
        credential_fingerprint,
    })
}

fn parse_grok_auth_json(raw_text: &str) -> (bool, Option<String>) {
    let Ok(Value::Object(entries)) = serde_json::from_str::<Value>(raw_text) else {
        return (false, None);
    };

    // Sort top-level entry keys so redacted label selection is deterministic
    // when multiple credential entries are present.
    let mut keys: Vec<&String> = entries.keys().collect();
    keys.sort();

    let mut signed_in = false;
    let mut account_label = None;

    for key in keys {
        if key.trim().is_empty() {
            continue;
        }
        let Some(entry) = entries.get(key).and_then(Value::as_object) else {
            continue;
        };
        let has_credential =
            has_non_empty_str(entry.get("key")) || has_non_empty_str(entry.get("refresh_token"));
        if !has_credential {
            continue;
        }
        signed_in = true;
        if account_label.is_none() {
            account_label = entry
                .get("email")
                .and_then(Value::as_str)
                .and_then(sanitize_display_label);
        }
    }

    (signed_in, account_label)
}

fn has_non_empty_str(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}
