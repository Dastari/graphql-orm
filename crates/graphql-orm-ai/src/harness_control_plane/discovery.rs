//! Informational installed-harness discovery contracts.

use agql_auth::AuthPrincipal;
use async_graphql::{Enum, SimpleObject};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::{AiError, AiScope};

use super::{
    AiHarnessInstanceId, AiHarnessUsageAccess, validate_display_text, validate_driver_kind,
    validate_instance_id, validate_optional_display_text,
};

/// Observed readiness of one harness instance.
///
/// Readiness is informational only and grants no execution, egress, or tool
/// authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
#[non_exhaustive]
pub enum AiHarnessReadiness {
    /// Binary/profile is present and appears ready for host-authorized use.
    Ready,
    /// Harness is installed but requires account authentication.
    AuthRequired,
    /// Harness executable is not installed on the host.
    NotInstalled,
    /// Harness instance is administratively disabled.
    Disabled,
    /// Harness configuration failed validation.
    Misconfigured,
    /// Harness readiness could not be determined.
    Unavailable,
}

/// Redacted capability flags reported by harness discovery.
///
/// These flags describe what control-plane operations a host driver exposes
/// for an instance. They are informational metadata only and grant no
/// execution, egress, approval, or tool authority.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiHarnessCapabilitiesView {
    /// Driver can report a model and option catalog for this instance.
    pub supports_model_catalog: bool,
    /// Driver can check for version update advisories.
    pub supports_update_check: bool,
    /// Driver supports reviewed admin-triggered self-updates for verified origins.
    pub supports_auto_update: bool,
    /// Driver can report redacted account status.
    pub supports_account_status: bool,
    /// Driver supports redacted interactive login flows.
    pub supports_interactive_login: bool,
    /// Driver can probe upstream subscription/plan quota windows.
    pub supports_quota_probe: bool,
    /// Driver can be paired with deployment-registered local execution.
    pub supports_local_execution: bool,
}

/// Bounded, redacted discovery snapshot for one configured harness instance.
///
/// Discovery is informational only: presence of an instance here does not
/// register it as an executable provider or authorize data egress.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiInstalledHarnessView {
    /// Stable isolated instance identifier.
    pub instance_id: String,
    /// Stable harness driver family identifier (for example `codex` or `claude_code`).
    pub driver_kind: String,
    /// Administrative display name for this instance.
    pub display_name: String,
    /// Whether this instance is enabled by host configuration.
    pub enabled: bool,
    /// Whether the backing harness executable was observed on the host.
    pub installed: bool,
    /// Observed version string when installed and probeable.
    pub observed_version: Option<String>,
    /// Current observed readiness classification.
    pub readiness: AiHarnessReadiness,
    /// Per-instance consent governing host probing of local account/usage state.
    pub usage_access: AiHarnessUsageAccess,
    /// Informational control-plane capabilities supported by this instance.
    pub capabilities: AiHarnessCapabilitiesView,
}

impl AiInstalledHarnessView {
    /// Validates identifier, display-text, and length bounds on this snapshot.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] when any identifier, display string,
    /// or version string violates bounds or contains control characters.
    pub fn validate(&self) -> Result<(), AiError> {
        validate_instance_id(&self.instance_id)?;
        validate_driver_kind(&self.driver_kind)?;
        validate_display_text(&self.display_name, "display name")?;
        validate_optional_display_text(self.observed_version.as_deref(), "observed version")?;
        Ok(())
    }
}

/// Host-owned discovery service for configured/installed AI harness instances.
///
/// Implementations must enforce [`super::AiHarnessControlPlaneAccessPolicy`]
/// before inspecting or returning host harness state. Discovery grants no
/// execution, egress, or tool authority.
///
/// # Trust boundary
///
/// `AiHarnessDiscoveryService` is a **fully trusted host boundary**: services
/// such as [`crate::OrmAiExternalUsageIngestionService`] rely on its returned
/// snapshots (`enabled`, `driver_kind`, and `usage_access`) as the
/// authoritative server-side consent source for a scope. Hosts must wire only
/// server-owned discovery implementations backed by authoritative
/// configuration/consent state—never caller-supplied or untrusted metadata.
#[async_trait]
pub trait AiHarnessDiscoveryService: Send + Sync {
    /// Lists bounded, redacted harness instance snapshots visible to
    /// `principal` in `scope`.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when access is denied, or another
    /// [`AiError`] on invalid configuration or host probe failure.
    async fn list_harnesses(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Vec<AiInstalledHarnessView>, AiError>;

    /// Resolves bounded, redacted snapshots only for the requested
    /// `instance_ids` visible to `principal` in `scope`.
    ///
    /// The default implementation delegates to [`Self::list_harnesses`] once
    /// and retains only entries whose `instance_id` appears in `instance_ids`.
    /// That filtering isolates unrelated invalid or duplicate *entries*
    /// returned by discovery implementations, but does not prevent a whole-list
    /// error when [`Self::list_harnesses`] fails on an unrelated probe. Hosts
    /// whose `list_harnesses` fails as a whole must override this method to
    /// inspect only the requested instances (overriding `resolve_harnesses` on
    /// the bundled `LocalHarnessControlPlaneHost` in `graphql-orm-ai-harnesses`
    /// is tracked as follow-up `#1137`).
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when access is denied, or another
    /// [`AiError`] on invalid configuration or host probe failure for a
    /// requested instance.
    async fn resolve_harnesses(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_ids: &[AiHarnessInstanceId],
    ) -> Result<Vec<AiInstalledHarnessView>, AiError> {
        if instance_ids.is_empty() {
            return Ok(Vec::new());
        }
        let wanted: std::collections::BTreeSet<&str> = instance_ids
            .iter()
            .map(AiHarnessInstanceId::as_str)
            .collect();
        let harnesses = self.list_harnesses(principal, scope).await?;
        Ok(harnesses
            .into_iter()
            .filter(|harness| wanted.contains(harness.instance_id.as_str()))
            .collect())
    }

    /// Updates the explicit [`AiHarnessUsageAccess`] consent state for one
    /// harness instance and returns the updated redacted snapshot.
    ///
    /// Implementations should invalidate any cached quota/account snapshot
    /// when consent transitions away from [`AiHarnessUsageAccess::Allowed`].
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] by default when the host does
    /// not enable consent updates, [`AiError::Forbidden`] when unauthorized,
    /// [`AiError::NotFound`] when the instance is unknown, or another
    /// [`AiError`] on failure.
    async fn set_usage_access(
        &self,
        _principal: &AuthPrincipal,
        _scope: AiScope,
        _instance_id: AiHarnessInstanceId,
        _usage_access: AiHarnessUsageAccess,
    ) -> Result<AiInstalledHarnessView, AiError> {
        Err(AiError::InvalidConfiguration(
            "AI harness usage-access mutation is not enabled".to_owned(),
        ))
    }
}
