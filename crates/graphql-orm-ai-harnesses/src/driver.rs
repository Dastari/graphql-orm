//! Narrow crate-local driver trait and registry seam.
//!
//! This registry is intentionally local to `graphql-orm-ai-harnesses` and
//! decoupled from `graphql-orm-ai`'s runtime provider adapters so future
//! multi-harness consolidation (`#1036`) can adopt or replace this seam
//! without changing Phase 1 control-plane contracts.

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
/// Kept intentionally small and crate-local so `#1036` can later consolidate
/// driver registries without breaking `graphql-orm-ai`'s Phase 1 traits.
#[async_trait]
pub trait LocalHarnessDriver: Send + Sync {
    /// Returns the validated [`AiHarnessDriverKind`] handled by this driver.
    fn driver_kind(&self) -> AiHarnessDriverKind;

    /// Returns the conventional executable basename for operator display.
    fn default_binary_name(&self) -> &'static str;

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
    /// for one instance.
    ///
    /// # Errors
    ///
    /// Returns [`AiError`] on invalid configuration or catalog construction
    /// failure.
    async fn list_models(
        &self,
        config: &AiHarnessInstanceConfig,
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<Vec<AiHarnessModelCatalogEntry>, AiError>;

    /// Constructs a reviewed fixed-argv [`AiHarnessUpdateArgvPlan`] for a
    /// verified self-updatable `install_origin`, or `Ok(None)` when manual-only.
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
    /// fingerprint from the instance's isolated profile.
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

    /// Starts a redacted interactive login flow for one instance.
    ///
    /// # Errors
    ///
    /// Returns [`AiError`] when the driver cannot construct a valid redacted
    /// interaction.
    async fn start_auth_flow(
        &self,
        config: &AiHarnessInstanceConfig,
        flow_id: &str,
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError>;

    /// Processes a write-only OAuth callback submission and persists resulting
    /// credentials only in the instance's external custody location.
    ///
    /// # Errors
    ///
    /// Returns [`AiError`] on invalid callback payload or external custody
    /// write failure.
    async fn submit_auth_callback(
        &self,
        config: &AiHarnessInstanceConfig,
        submission: &AiHarnessAuthCallbackSubmission,
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError>;

    /// Processes write-only credential entries and persists them only in the
    /// instance's external custody location.
    ///
    /// # Errors
    ///
    /// Returns [`AiError`] on missing required fields or external custody write
    /// failure.
    async fn submit_auth_credentials(
        &self,
        config: &AiHarnessInstanceConfig,
        flow_id: &str,
        entries: &[AiHarnessAuthCredentialEntry],
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError>;

    /// Clears external credentials for this instance.
    ///
    /// # Errors
    ///
    /// Returns [`AiError`] if external credential cleanup fails safely.
    async fn sign_out(
        &self,
        config: &AiHarnessInstanceConfig,
        runner: &dyn AiHarnessCommandRunner,
        limits: &AiHarnessCommandLimits,
    ) -> Result<(), AiError>;

    /// Probes lightweight upstream/cached subscription quota windows for a
    /// consented instance (`usage_access == Allowed`).
    ///
    /// Drivers without an upstream quota interface must return
    /// `unavailable = Some(AiQuotaUnavailableReason::Unsupported)` with empty
    /// `windows` rather than synthesizing percentages.
    ///
    /// # Errors
    ///
    /// Returns [`AiError`] on invalid configuration; transient probe failures
    /// should be represented as `unavailable = Some(ProbeFailed)` with empty
    /// `windows` so [`graphql_orm_ai::resolve_quota_after_probe`] can retain
    /// previous valid bars when the credential fingerprint is unchanged.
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
        registry
    }

    /// Registers a driver in this registry, refusing duplicate driver kinds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::AlreadyExists`] if a driver for `driver.driver_kind()`
    /// is already registered.
    pub fn register(&mut self, driver: Arc<dyn LocalHarnessDriver>) -> Result<(), AiError> {
        let kind = driver.driver_kind();
        if self.drivers.contains_key(&kind) {
            return Err(AiError::AlreadyExists(format!(
                "AI harness driver `{kind}` is already registered"
            )));
        }
        self.drivers.insert(kind, driver);
        Ok(())
    }

    /// Looks up a registered driver by [`AiHarnessDriverKind`].
    pub fn get(&self, kind: &AiHarnessDriverKind) -> Option<&Arc<dyn LocalHarnessDriver>> {
        self.drivers.get(kind)
    }

    /// Lists all registered [`AiHarnessDriverKind`] identifiers in sorted order.
    pub fn driver_kinds(&self) -> Vec<AiHarnessDriverKind> {
        self.drivers.keys().cloned().collect()
    }
}
