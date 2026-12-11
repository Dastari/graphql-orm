//! Redacted update advisory contract for AI harness instances.

use async_graphql::SimpleObject;
use serde::{Deserialize, Serialize};

use crate::AiError;
use crate::harness_text::is_invalid_command_character;

use super::super::{
    MAX_AI_HARNESS_COMMAND_BYTES, validate_driver_kind, validate_instance_id,
    validate_optional_display_text, validate_timestamp,
};
use super::origin::AiHarnessInstallOrigin;

/// Redacted update advisory for one harness instance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiHarnessUpdateAdvisory {
    /// Stable isolated instance identifier.
    pub instance_id: String,
    /// Stable driver family identifier.
    pub driver_kind: String,
    /// Currently observed harness version, if installed.
    pub current_version: Option<String>,
    /// Latest known upstream version, if probeable.
    pub latest_version: Option<String>,
    /// Whether a newer version appears available.
    pub update_available: bool,
    /// Verified installation origin of the observed binary.
    pub install_origin: AiHarnessInstallOrigin,
    /// Whether admin-triggered reviewed auto-update is supported for this origin.
    pub can_auto_update: bool,
    /// Display-only manual update command for operator reference; never executed.
    ///
    /// Validation rejects control and format characters and the Unicode line
    /// and paragraph separators.
    pub manual_command_display_only: Option<String>,
    /// Advisory check time in Unix seconds.
    pub checked_at: i64,
}

impl AiHarnessUpdateAdvisory {
    /// Validates bounds and enforces that non-updatable origins cannot
    /// advertise `can_auto_update = true`.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] on malformed identifiers/fields or
    /// [`AiError::InvalidConfiguration`] when `can_auto_update` is `true` for
    /// an install origin that does not permit reviewed auto-updates.
    pub fn validate(&self) -> Result<(), AiError> {
        validate_instance_id(&self.instance_id)?;
        validate_driver_kind(&self.driver_kind)?;
        validate_optional_display_text(self.current_version.as_deref(), "current version")?;
        validate_optional_display_text(self.latest_version.as_deref(), "latest version")?;
        validate_timestamp(self.checked_at, "checked_at")?;
        if let Some(command) = &self.manual_command_display_only
            && (command.trim().is_empty()
                || command.len() > MAX_AI_HARNESS_COMMAND_BYTES
                || command.chars().any(is_invalid_command_character))
        {
            return Err(AiError::InvalidInput(
                "invalid AI harness manual update command".to_owned(),
            ));
        }
        if self.can_auto_update && !self.install_origin.allows_reviewed_auto_update() {
            return Err(AiError::InvalidConfiguration(
                "non-updatable install origin cannot advertise auto-update".to_owned(),
            ));
        }
        Ok(())
    }
}
