//! Narrow crate-local driver trait, reviewed CLI command table, and registry
//! seam.
//!
//! This registry is intentionally local to `graphql-orm-ai-harnesses`. It
//! manages installed CLIs and is separate from the provider adapters that an
//! `AiRuntime` routes turns to, which are keyed by
//! [`graphql_orm_ai::ProviderAdapterId`].

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use graphql_orm_ai::{
    AiError, AiHarnessAuthCallbackSubmission, AiHarnessAuthCredentialEntry,
    AiHarnessAuthFlowStatus, AiHarnessAuthInteraction, AiHarnessCapabilitiesView,
    AiHarnessCredentialOwner, AiHarnessDriverKind, AiHarnessInstallOrigin,
    AiHarnessModelCatalogEntry, AiHarnessQuotaSnapshot, AiHarnessUpdateArgvPlan,
};

use crate::config::{AiHarnessCommandLimits, AiHarnessInstanceConfig};
use crate::drivers::{
    AntigravityHarnessDriver, ClaudeCodeHarnessDriver, CodexHarnessDriver, GrokAcpHarnessDriver,
};
use crate::process::AiHarnessCommandRunner;

/// Fixed, `--help`-verified CLI subcommand table for one local harness driver
/// (ADR-0016).
///
/// Every non-`None` argv entry must correspond to a real subcommand verified
/// against `verified_cli_version` via `--help` so unknown tokens can never fall
/// through to an agentic CLI's positional prompt argument. Any unverified or
/// absent subcommand remains `None` and fails closed as unsupported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReviewedCliCommands {
    /// CLI version string against which these subcommands were verified via
    /// `--help` (or `"unverified"` when the CLI was not present on the
    /// verification host).
    pub verified_cli_version: &'static str,
    /// Fixed argv used to observe the installed CLI version.
    pub version: &'static [&'static str],
    /// Fixed argv used by a verified native self-updater, if supported.
    pub native_update: Option<&'static [&'static str]>,
    /// Fixed argv used for read-only authentication status inspection, if any.
    pub auth_status: Option<&'static [&'static str]>,
    /// Fixed argv used to delegate sign-out to the vendor CLI itself, if any.
    pub logout: Option<&'static [&'static str]>,
}

/// Redacted result returned by [`LocalHarnessDriver::probe_discovery`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriverDiscoveryProbe {
    /// Whether the configured harness executable was verified on disk.
    pub installed: bool,
    /// Observed CLI version string, if installed and probeable.
    pub observed_version: Option<String>,
    /// Verified installation origin of the executable on disk.
    pub install_origin: AiHarnessInstallOrigin,
    /// Redacted informational control-plane capability flags.
    pub capabilities: AiHarnessCapabilitiesView,
}

/// Redacted account probe returned by [`LocalHarnessDriver::probe_account`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriverAccountProbe {
    /// Whether an external credential/session appears present in the isolated profile.
    pub signed_in: bool,
    /// Redacted human-readable account label (for example handle or email).
    pub account_label: Option<String>,
    /// Redacted subscription/plan tier label (for example `pro`, `max`, `team`).
    pub plan_tier: Option<String>,
    /// External credential custody owner.
    pub credential_owner: AiHarnessCredentialOwner,
    /// Non-secret 64-character lowercase hex SHA-256 fingerprint of the active
    /// external credential for stale-quota invalidation.
    pub credential_fingerprint: Option<String>,
}

/// Redacted transition result produced by a driver's interactive auth-flow step.
///
/// Drivers must never place browser URLs, device user codes, credential
/// prompts, or terminal output in `status_message`; live sign-in material
/// belongs exclusively in `interaction`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriverAuthStepResult {
    /// Resulting auth-flow state-machine status.
    pub status: AiHarnessAuthFlowStatus,
    /// Active redacted interaction when `status` is `Waiting` (or bounded
    /// terminal excerpt while `Starting`/`Verifying`).
    pub interaction: Option<AiHarnessAuthInteraction>,
    /// Redacted human-readable status or failure summary safe for
    /// `ReadAccountStatus` callers.
    pub status_message: Option<String>,
}

/// Narrow crate-local contract implemented by each local-CLI harness driver.
///
/// Kept intentionally small and crate-local. It runs no turns and grants no
/// provider, tool or egress authority.
#[async_trait]
pub trait LocalHarnessDriver: Send + Sync {
    /// Returns the validated [`AiHarnessDriverKind`] handled by this driver.
    fn driver_kind(&self) -> AiHarnessDriverKind;

    /// Returns the conventional executable basename for operator display.
    fn default_binary_name(&self) -> &'static str;

    /// Returns the driver-specific environment variable pointing to its
    /// isolated profile directory (for example `CODEX_HOME` or
    /// `CLAUDE_CONFIG_DIR`).
    fn profile_env_key(&self) -> &'static str;

    /// Returns the fixed, `--help`-verified CLI command table for this driver.
    fn reviewed_commands(&self) -> ReviewedCliCommands;

    /// Returns whether this driver supports verified read-only account status
    /// inspection. Drivers for unverified CLIs return `false`.
    fn supports_account_status(&self) -> bool {
        true
    }

    /// Probes whether this instance's configured binary is installed, its
    /// observed version, verified install origin, and informational capabilities.
    ///
    /// # Errors
    ///
    /// Returns [`AiError`] only on invalid host configuration; missing binaries
    /// are reported as `installed = false`.
    async fn probe_discovery(
        &self,
        config: &AiHarnessInstanceConfig,
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<DriverDiscoveryProbe, AiError>;

    /// Lists typed models and [`graphql_orm_ai::AiProviderOptionDescriptor`]s
    /// for one instance, or returns [`AiError::InvalidConfiguration`] when live
    /// catalog discovery is unsupported by this driver.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when unsupported or invalid.
    async fn list_models(
        &self,
        config: &AiHarnessInstanceConfig,
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<Vec<AiHarnessModelCatalogEntry>, AiError>;

    /// Constructs a reviewed fixed-argv [`AiHarnessUpdateArgvPlan`] for a
    /// verified self-updatable `install_origin`, or `Ok(None)` when manual-only
    /// or unverified.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when a configured updater path
    /// fails [`AiHarnessUpdateArgvPlan::new`] validation.
    fn build_update_plan(
        &self,
        config: &AiHarnessInstanceConfig,
        install_origin: AiHarnessInstallOrigin,
    ) -> Result<Option<AiHarnessUpdateArgvPlan>, AiError>;

    /// Returns a display-only manual update command for operator reference
    /// (never executed by the library).
    fn manual_update_command(&self, install_origin: AiHarnessInstallOrigin) -> String;

    /// Probes redacted external account metadata and SHA-256 credential
    /// fingerprint read-only from the instance's isolated profile and, where
    /// verified, the vendor CLI's read-only status subcommand.
    ///
    /// Never writes to or truncates vendor credential files.
    ///
    /// # Errors
    ///
    /// Returns [`AiError`] on malformed profile configuration or symlink
    /// violations.
    async fn probe_account(
        &self,
        config: &AiHarnessInstanceConfig,
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAccountProbe, AiError>;

    /// Starts a real interactive login flow for one instance, or refuses
    /// fail-closed with [`AiError::InvalidConfiguration`] when the driver does
    /// not implement a real vendor login flow.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when interactive sign-in is
    /// unsupported.
    async fn start_auth_flow(
        &self,
        config: &AiHarnessInstanceConfig,
        flow_id: &str,
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError>;

    /// Completes a real browser OAuth callback flow, or refuses fail-closed
    /// with [`AiError::InvalidConfiguration`] when unsupported. Never writes
    /// synthetic JSON into vendor credential files.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when unsupported.
    async fn submit_auth_callback(
        &self,
        config: &AiHarnessInstanceConfig,
        submission: &AiHarnessAuthCallbackSubmission,
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError>;

    /// Submits real interactive credentials to a documented vendor login
    /// mechanism, or refuses fail-closed with [`AiError::InvalidConfiguration`]
    /// when unsupported. Never discards keys or overwrites vendor credential
    /// files with synthetic JSON.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when unsupported.
    async fn submit_auth_credentials(
        &self,
        config: &AiHarnessInstanceConfig,
        flow_id: &str,
        entries: &[AiHarnessAuthCredentialEntry],
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError>;

    /// Delegates sign-out to the vendor CLI's verified logout subcommand when
    /// installed and supported, or refuses fail-closed with
    /// [`AiError::InvalidConfiguration`]. Never directly truncates or deletes
    /// vendor credential files.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when sign-out is unsupported
    /// or the binary is not installed, or [`AiError::ProviderFailed`] when the
    /// vendor logout command fails.
    async fn sign_out(
        &self,
        config: &AiHarnessInstanceConfig,
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<(), AiError>;

    /// Probes lightweight upstream subscription quota windows for a consented
    /// instance (`usage_access == Allowed`).
    ///
    /// Drivers without a verified standalone quota command must return
    /// `unavailable = Some(AiQuotaUnavailableReason::Unsupported)` with empty
    /// `windows` rather than invoking unverified subcommands or synthesizing
    /// percentages.
    ///
    /// # Errors
    ///
    /// Returns [`AiError`] on invalid configuration.
    async fn probe_quota(
        &self,
        config: &AiHarnessInstanceConfig,
        account: &DriverAccountProbe,
        checked_at: i64,
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<AiHarnessQuotaSnapshot, AiError>;
}

/// Crate-local registry mapping [`AiHarnessDriverKind`] to its
/// [`LocalHarnessDriver`] implementation.
#[derive(Clone, Default)]
pub struct LocalHarnessDriverRegistry {
    drivers: BTreeMap<AiHarnessDriverKind, Arc<dyn LocalHarnessDriver>>,
    builtin_antigravity_registered: bool,
}

impl std::fmt::Debug for LocalHarnessDriverRegistry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kinds: Vec<&str> = self
            .drivers
            .keys()
            .map(AiHarnessDriverKind::as_str)
            .collect();
        formatter
            .debug_struct("LocalHarnessDriverRegistry")
            .field("drivers", &kinds)
            .finish()
    }
}

/// Returns `true` when `kind` is the reserved built-in `antigravity` driver
/// kind or a reserved Antigravity alias (`agy`, `antigravity_acp`,
/// `antigravity-acp`).
pub(crate) fn is_reserved_antigravity_driver_kind(kind: &AiHarnessDriverKind) -> bool {
    matches!(
        kind.as_str(),
        AiHarnessDriverKind::ANTIGRAVITY | "agy" | "antigravity_acp" | "antigravity-acp"
    )
}

impl LocalHarnessDriverRegistry {
    /// Creates an empty driver registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a registry populated with all built-in local-CLI drivers:
    /// Codex (`codex`), Claude Code (`claude_code`), Antigravity
    /// (`antigravity`), and Grok ACP (`grok_acp`).
    pub fn with_builtin_drivers() -> Self {
        let mut registry = Self::new();
        let builtins: [Arc<dyn LocalHarnessDriver>; 4] = [
            Arc::new(CodexHarnessDriver::new()),
            Arc::new(ClaudeCodeHarnessDriver::new()),
            Arc::new(AntigravityHarnessDriver::new()),
            Arc::new(GrokAcpHarnessDriver::new()),
        ];
        for driver in builtins {
            registry.drivers.insert(driver.driver_kind(), driver);
        }
        registry.builtin_antigravity_registered = true;
        registry
    }

    /// Registers a driver in this registry, refusing duplicate driver kinds
    /// and any custom override or alias for the reserved `antigravity` driver
    /// kind (`antigravity`, `agy`, `antigravity_acp`, `antigravity-acp`).
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when attempting to register a
    /// custom driver for [`AiHarnessDriverKind::ANTIGRAVITY`] or a reserved
    /// Antigravity alias, or [`AiError::AlreadyExists`] if a driver for
    /// `driver.driver_kind()` is already registered.
    pub fn register(&mut self, driver: Arc<dyn LocalHarnessDriver>) -> Result<(), AiError> {
        let kind = driver.driver_kind();
        if is_reserved_antigravity_driver_kind(&kind) {
            return Err(AiError::InvalidConfiguration(
                "cannot override reserved `antigravity` harness driver or alias".to_owned(),
            ));
        }
        if self.drivers.contains_key(&kind) {
            return Err(AiError::AlreadyExists(format!(
                "AI harness driver `{kind}` is already registered"
            )));
        }
        self.drivers.insert(kind, driver);
        Ok(())
    }

    /// Returns whether this registry carries the built-in Antigravity driver.
    pub(crate) fn has_builtin_antigravity(&self) -> bool {
        self.builtin_antigravity_registered
            && self
                .drivers
                .contains_key(&AiHarnessDriverKind::antigravity())
    }

    /// Looks up a registered driver by [`AiHarnessDriverKind`].
    pub fn get(&self, kind: &AiHarnessDriverKind) -> Option<&Arc<dyn LocalHarnessDriver>> {
        self.drivers.get(kind)
    }

    /// Lists all registered [`AiHarnessDriverKind`] identifiers in sorted order.
    pub fn driver_kinds(&self) -> Vec<AiHarnessDriverKind> {
        self.drivers.keys().cloned().collect()
    }

    /// Returns every registered driver's `profile_env_key` in deterministic order.
    pub(crate) fn profile_env_keys(&self) -> Vec<&'static str> {
        self.drivers
            .values()
            .map(|driver| driver.profile_env_key())
            .collect()
    }
}
