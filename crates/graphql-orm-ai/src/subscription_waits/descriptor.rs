use serde::{Deserialize, Serialize};

use crate::sha256::valid_sha256;
use crate::{AiError, GraphqlExecutionTargetId};

use super::validation::{source_descriptor_fingerprint, valid_safe_version, valid_source_id};

/// Stable deployment registration for one replayable subscription source.
///
/// The descriptor contains no destination URL or credential. Its fingerprint
/// changes whenever the source implementation/version or exact semantic
/// subscription coordinate changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiReplayableSubscriptionSourceDescriptor {
    source_id: String,
    source_version: String,
    target_id: GraphqlExecutionTargetId,
    semantic_operation_fingerprint: String,
    fingerprint: String,
}

impl AiReplayableSubscriptionSourceDescriptor {
    /// Creates an exact source registration descriptor.
    ///
    /// # Errors
    ///
    /// Returns an error for unsafe identifiers/versions or a malformed
    /// semantic-operation SHA-256 fingerprint.
    pub fn new(
        source_id: impl Into<String>,
        source_version: impl Into<String>,
        target_id: GraphqlExecutionTargetId,
        semantic_operation_fingerprint: impl Into<String>,
    ) -> Result<Self, AiError> {
        let source_id = source_id.into();
        let source_version = source_version.into();
        let semantic_operation_fingerprint = semantic_operation_fingerprint.into();
        if !valid_source_id(&source_id)
            || !valid_safe_version(&source_version)
            || !valid_sha256(&semantic_operation_fingerprint)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid replayable subscription source descriptor".to_owned(),
            ));
        }
        let fingerprint = source_descriptor_fingerprint(
            &source_id,
            &source_version,
            &target_id,
            &semantic_operation_fingerprint,
        );
        Ok(Self {
            source_id,
            source_version,
            target_id,
            semantic_operation_fingerprint,
            fingerprint,
        })
    }

    /// Deployment-owned stable source ID.
    pub fn source_id(&self) -> &str {
        &self.source_id
    }

    /// Deployment-owned source protocol/implementation version.
    pub fn source_version(&self) -> &str {
        &self.source_version
    }

    /// Exact logical GraphQL target.
    pub fn target_id(&self) -> &GraphqlExecutionTargetId {
        &self.target_id
    }

    /// Exact canonical semantic-operation fingerprint.
    pub fn semantic_operation_fingerprint(&self) -> &str {
        &self.semantic_operation_fingerprint
    }

    /// Complete registration fingerprint.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
}
