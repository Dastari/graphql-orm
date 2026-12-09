//! Redacted account status and external credential custody types.

use async_graphql::{Enum, SimpleObject};
use serde::{Deserialize, Serialize};

use crate::AiError;

use super::super::{
    validate_driver_kind, validate_instance_id, validate_optional_display_text, validate_timestamp,
};

/// External custody owner for a harness instance's credentials.
///
/// By ADR-0016 invariant, the ORM database is never a credential owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
#[non_exhaustive]
pub enum AiHarnessCredentialOwner {
    /// Credentials live inside the harness's isolated profile directory.
    HarnessProfileDir,
    /// Credentials live inside an external host secret store.
    HostSecretStore,
    /// Credentials live inside the host operating-system keychain.
    OsKeychain,
    /// No credentials are stored for this instance.
    None,
}

/// Redacted account status for one harness instance.
///
/// Redacted by construction: contains no raw credential, token, refresh token,
/// cookie, or callback code fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiHarnessAccountStatusView {
    /// Stable isolated instance identifier.
    pub instance_id: String,
    /// Stable driver family identifier.
    pub driver_kind: String,
    /// Whether this instance currently has a signed-in external session.
    pub signed_in: bool,
    /// Redacted human-readable account label (for example handle or email).
    pub account_label: Option<String>,
    /// Redacted subscription/plan tier label (for example `pro`, `max`, `team`).
    pub plan_tier: Option<String>,
    /// External system that owns any credentials for this instance.
    pub credential_owner: AiHarnessCredentialOwner,
    /// Status check time in Unix seconds.
    pub checked_at: i64,
}

impl AiHarnessAccountStatusView {
    /// Validates identifiers, display labels, and timestamp bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] on malformed fields or control chars.
    pub fn validate(&self) -> Result<(), AiError> {
        validate_instance_id(&self.instance_id)?;
        validate_driver_kind(&self.driver_kind)?;
        validate_optional_display_text(self.account_label.as_deref(), "account label")?;
        validate_optional_display_text(self.plan_tier.as_deref(), "plan tier")?;
        validate_timestamp(self.checked_at, "checked_at")?;
        Ok(())
    }
}
