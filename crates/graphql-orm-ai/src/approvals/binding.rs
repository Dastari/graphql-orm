use agql_auth::PrincipalReference;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{AiError, AiScope, AiSessionId, AiToolCallId, GraphqlOperationContract};

/// Opaque application resource and optimistic-concurrency precondition.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AiApprovalResourceBinding {
    /// Host-defined resource type.
    pub resource_type: String,
    /// Opaque resource identifier.
    pub resource_id: String,
    /// Expected row version, ETag, or host-generated precondition digest.
    pub expected_version: String,
}

/// Server-generated canonical action preview shown to an approver.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AiCanonicalActionPreview {
    /// Stable host-defined action kind.
    pub action_kind: String,
    /// Server-authored concise title.
    pub title: String,
    /// Typed target/precondition bindings included in the action.
    pub targets: Vec<AiApprovalResourceBinding>,
    /// Server-generated bounded structured diff/impact facts.
    pub details: serde_json::Value,
}

impl AiCanonicalActionPreview {
    /// Returns a stable hash suitable for approval binding.
    pub fn stable_hash(&self) -> String {
        let mut canonical = self.clone();
        canonical.targets.sort();
        let encoded = serde_json::to_vec(&canonical)
            .expect("AiCanonicalActionPreview consists only of serializable values");
        hex::encode(Sha256::digest(encoded))
    }
}

/// Complete action envelope to which one approval is bound.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AiApprovalBinding {
    /// Tool call awaiting approval.
    pub tool_call_id: AiToolCallId,
    /// Session owning the action.
    pub session_id: AiSessionId,
    /// Scope and optional tenant boundary.
    pub scope: AiScope,
    /// Exact reviewed static descriptor or generated capability fingerprint.
    pub tool_fingerprint: String,
    /// Canonical JSON hash of a static tool's variables or the complete
    /// provider plan for a generated mutation.
    ///
    /// For generated mutations, use [`crate::AiPreparedGraphqlMutation::argument_hash`].
    pub argument_hash: String,
    /// Exact local/remote GraphQL target and operation contract.
    pub operation: GraphqlOperationContract,
    /// Fingerprint of the safe durable principal reference.
    pub principal_reference_fingerprint: String,
    /// Original/delegated actor subject when applicable.
    pub delegated_actor_subject: Option<String>,
    /// Safe delegation/grant reference, never a token.
    pub delegation_reference: Option<String>,
    /// Current tool/scope/application policy version.
    pub policy_version: String,
    /// Host-generated safe authorization-state/precondition digest.
    pub authorization_state_digest: String,
    /// Exact target resources and optimistic-concurrency preconditions.
    pub resources: Vec<AiApprovalResourceBinding>,
    /// Hash of the server-generated canonical action preview.
    pub preview_hash: String,
}

impl AiApprovalBinding {
    /// Computes a stable hash over the complete approval envelope.
    pub fn stable_hash(&self) -> String {
        let mut canonical = self.clone();
        canonical.resources.sort();
        let encoded = serde_json::to_vec(&canonical)
            .expect("AiApprovalBinding consists only of serializable values");
        hex::encode(Sha256::digest(encoded))
    }

    /// Validates that required policy and operation bindings are present.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when a required binding is
    /// empty, target resources are duplicated, or the preview hash is stale.
    pub fn validate(&self, preview: &AiCanonicalActionPreview) -> Result<(), AiError> {
        validate_preview_resources(preview, &self.resources, &self.preview_hash)?;
        if self.tool_fingerprint.trim().is_empty()
            || self.argument_hash.trim().is_empty()
            || self.policy_version.trim().is_empty()
            || self.authorization_state_digest.trim().is_empty()
            || !self.operation.generated_operation_shape_is_valid()
        {
            return Err(AiError::InvalidConfiguration(
                "approval binding is incomplete or stale".to_owned(),
            ));
        }
        Ok(())
    }

    /// Fingerprints a safe principal reference without preserving roles,
    /// scopes, or any credential material.
    pub fn principal_fingerprint(reference: &PrincipalReference) -> String {
        let encoded = serde_json::to_vec(reference)
            .expect("PrincipalReference consists only of serializable values");
        hex::encode(Sha256::digest(encoded))
    }
}

/// Maximum serialized JSON bytes in canonical approval preview details (2 MiB).
/// This is a representation limit, including JSON escaping, not an execution limit.
pub const AI_APPROVAL_PREVIEW_DETAILS_MAX_BYTES: usize = 2 * 1024 * 1024;

pub(crate) fn validate_preview_resources(
    preview: &AiCanonicalActionPreview,
    resources: &[AiApprovalResourceBinding],
    expected_preview_hash: &str,
) -> Result<(), AiError> {
    let preview_bytes = serde_json::to_vec(&preview.details)
        .map_err(|_| AiError::InvalidConfiguration("approval preview is invalid".to_owned()))?;
    if preview.action_kind.trim().is_empty()
        || preview.action_kind.len() > 200
        || preview.title.trim().is_empty()
        || preview.title.len() > 1_024
        || preview.targets.len() > 100
        || resources.len() > 100
        || preview_bytes.len() > AI_APPROVAL_PREVIEW_DETAILS_MAX_BYTES
        || expected_preview_hash != preview.stable_hash()
    {
        return Err(AiError::InvalidConfiguration(
            "approval preview is incomplete or stale".to_owned(),
        ));
    }
    let mut resources = resources.to_vec();
    resources.sort();
    if resources.iter().any(|resource| {
        resource.resource_type.trim().is_empty()
            || resource.resource_type.len() > 200
            || resource.resource_id.trim().is_empty()
            || resource.resource_id.len() > 1_024
            || resource.expected_version.trim().is_empty()
            || resource.expected_version.len() > 1_024
    }) || resources.windows(2).any(|window| window[0] == window[1])
    {
        return Err(AiError::InvalidConfiguration(
            "approval resource binding is invalid".to_owned(),
        ));
    }
    let mut targets = preview.targets.clone();
    targets.sort();
    if resources != targets {
        return Err(AiError::InvalidConfiguration(
            "approval preview targets do not match action resources".to_owned(),
        ));
    }
    Ok(())
}
