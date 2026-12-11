//! Verified post-update outcome contract for AI harness instances.

use async_graphql::SimpleObject;
use serde::{Deserialize, Serialize};

use crate::{AiError, valid_sha256};

use super::super::{
    validate_display_text, validate_driver_kind, validate_instance_id,
    validate_optional_display_text, validate_timestamp,
};
use super::origin::AiHarnessInstallOrigin;

/// Verified outcome returned after a reviewed harness update completes.
///
/// Requires both an observed post-update version and a 64-character lowercase
/// hex SHA-256 digest of the updated binary so callers cannot report success
/// without post-update verification.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiHarnessUpdateOutcome {
    /// Stable isolated instance identifier.
    pub instance_id: String,
    /// Stable driver family identifier.
    pub driver_kind: String,
    /// Previously observed version before the update, if any.
    pub previous_version: Option<String>,
    /// Newly verified version observed after the update.
    pub observed_version: String,
    /// Verified 64-character lowercase hex SHA-256 digest of the updated binary.
    pub observed_binary_sha256: String,
    /// Verified install origin that executed the reviewed update.
    pub install_origin: AiHarnessInstallOrigin,
    /// Completion timestamp in Unix seconds.
    pub completed_at: i64,
}

impl AiHarnessUpdateOutcome {
    /// Validates post-update verification evidence and origin eligibility.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when `install_origin` cannot
    /// be auto-updated or `observed_binary_sha256` is not a valid SHA-256 hex
    /// digest, or [`AiError::InvalidInput`] on invalid identifiers/versions.
    pub fn validate(&self) -> Result<(), AiError> {
        validate_instance_id(&self.instance_id)?;
        validate_driver_kind(&self.driver_kind)?;
        validate_optional_display_text(self.previous_version.as_deref(), "previous version")?;
        validate_display_text(&self.observed_version, "observed version")?;
        validate_timestamp(self.completed_at, "completed_at")?;
        if !self.install_origin.allows_reviewed_auto_update() {
            return Err(AiError::InvalidConfiguration(
                "update outcome reported a non-updatable install origin".to_owned(),
            ));
        }
        if !valid_sha256(&self.observed_binary_sha256) {
            return Err(AiError::InvalidConfiguration(
                "update outcome missing valid post-update binary SHA-256 digest".to_owned(),
            ));
        }
        Ok(())
    }
}
