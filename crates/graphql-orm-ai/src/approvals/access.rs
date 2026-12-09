use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use super::{AiApprovalBinding, AiApprovalResourceBinding, AiCanonicalActionPreview};
use crate::{AiApprovalId, AiScope, AiSessionId, AiToolCallId};

/// Approval lifecycle action evaluated by the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiApprovalAction {
    /// Persist a pending approval for a current consequential tool call.
    Request,
    /// Read pending or historical approval state and canonical preview.
    Read,
    /// Approve or deny a pending request.
    Decide,
    /// Revoke a previously approved request before consumption.
    Revoke,
    /// Consume the exact grant immediately before fresh resolver execution.
    Consume,
}

/// Verified approval access evidence supplied only by the ORM approval service.
///
/// Retained evidence validates protected resources and preview against immutable
/// approval metadata. It is not a reconstructed complete `AiApprovalBinding`,
/// an execution grant, or a substitute for current host resource authorization.
/// Private construction prevents callers supplying arbitrary evidence to the service.
#[derive(Clone)]
pub struct AiApprovalAccessEvidence {
    pub(crate) approval_id: AiApprovalId,
    pub(crate) tool_call_id: AiToolCallId,
    pub(crate) binding_hash: String,
    pub(crate) tool_fingerprint: String,
    pub(crate) argument_hash: String,
    pub(crate) principal_reference_fingerprint: String,
    pub(crate) execution_target_id: String,
    pub(crate) target_schema_fingerprint: String,
    pub(crate) operation_name: String,
    pub(crate) operation_document_hash: String,
    pub(crate) result_projection_fingerprint: String,
    pub(crate) disclosure_schema_fingerprint: String,
    pub(crate) policy_version: String,
    pub(crate) authorization_state_digest: String,
    pub(crate) resources: Vec<AiApprovalResourceBinding>,
    pub(crate) preview: AiCanonicalActionPreview,
}

impl AiApprovalAccessEvidence {
    /// Approval identity.
    pub fn approval_id(&self) -> AiApprovalId {
        self.approval_id
    }
    /// Bound tool call identity.
    pub fn tool_call_id(&self) -> AiToolCallId {
        self.tool_call_id
    }
    /// Original complete action envelope digest; not a reconstructed envelope.
    pub fn binding_hash(&self) -> &str {
        &self.binding_hash
    }
    /// Exact registered tool descriptor fingerprint.
    pub fn tool_fingerprint(&self) -> &str {
        &self.tool_fingerprint
    }
    /// Exact canonical variables digest.
    pub fn argument_hash(&self) -> &str {
        &self.argument_hash
    }
    /// Original principal reference fingerprint.
    pub fn principal_reference_fingerprint(&self) -> &str {
        &self.principal_reference_fingerprint
    }
    /// Registered GraphQL execution target.
    pub fn execution_target_id(&self) -> &str {
        &self.execution_target_id
    }
    /// Exact target schema fingerprint.
    pub fn target_schema_fingerprint(&self) -> &str {
        &self.target_schema_fingerprint
    }
    /// Registered operation name.
    pub fn operation_name(&self) -> &str {
        &self.operation_name
    }
    /// Exact registered operation document digest.
    pub fn operation_document_hash(&self) -> &str {
        &self.operation_document_hash
    }
    /// Bound result projection fingerprint.
    pub fn result_projection_fingerprint(&self) -> &str {
        &self.result_projection_fingerprint
    }
    /// Bound disclosure schema fingerprint.
    pub fn disclosure_schema_fingerprint(&self) -> &str {
        &self.disclosure_schema_fingerprint
    }
    /// Policy version recorded for this action.
    pub fn policy_version(&self) -> &str {
        &self.policy_version
    }
    /// Authorization state digest recorded for this action.
    pub fn authorization_state_digest(&self) -> &str {
        &self.authorization_state_digest
    }
    /// Verified exact resource and precondition bindings.
    pub fn resources(&self) -> &[AiApprovalResourceBinding] {
        &self.resources
    }
    /// Verified bounded server-authored preview; may contain sensitive action details.
    pub fn preview(&self) -> &AiCanonicalActionPreview {
        &self.preview
    }

    pub(crate) fn from_binding(
        id: AiApprovalId,
        binding: &AiApprovalBinding,
        preview: &AiCanonicalActionPreview,
    ) -> Self {
        Self {
            approval_id: id,
            tool_call_id: binding.tool_call_id,
            binding_hash: binding.stable_hash(),
            tool_fingerprint: binding.tool_fingerprint.clone(),
            argument_hash: binding.argument_hash.clone(),
            principal_reference_fingerprint: binding.principal_reference_fingerprint.clone(),
            execution_target_id: binding.operation.target_id.as_str().to_owned(),
            target_schema_fingerprint: binding.operation.schema_fingerprint.clone(),
            operation_name: binding.operation.operation_name.clone(),
            operation_document_hash: binding.operation.document_hash.clone(),
            result_projection_fingerprint: binding.operation.result_projection_fingerprint.clone(),
            disclosure_schema_fingerprint: binding.operation.disclosure_schema_fingerprint.clone(),
            policy_version: binding.policy_version.clone(),
            authorization_state_digest: binding.authorization_state_digest.clone(),
            resources: binding.resources.clone(),
            preview: preview.clone(),
        }
    }
}

/// Host-owned approval authorization policy.
#[async_trait]
pub trait AiApprovalAccessPolicy: Send + Sync {
    /// Decides one exact approval action for the current principal and scope.
    async fn can_access_approval(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        session_id: AiSessionId,
        action: AiApprovalAction,
    ) -> bool;

    /// Applies current host authorization to verified exact approval evidence.
    ///
    /// The service invokes the coarse gate before opening protected contents,
    /// then invokes this hook before disclosure, decision, or consumption. Hosts
    /// may require exact resource authority here. The compatible default forwards
    /// to the coarse policy; neither hook replaces fresh execution authorization.
    async fn can_access_bound_approval(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        session_id: AiSessionId,
        action: AiApprovalAction,
        _evidence: &AiApprovalAccessEvidence,
    ) -> bool {
        self.can_access_approval(principal, scope, session_id, action)
            .await
    }
}
