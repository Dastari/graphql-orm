//! Consequential action previewing, routing disposition, and approval outcomes.

use agql_auth::ResolvedPrincipal;
use async_trait::async_trait;

use crate::{
    AiApprovalBinding, AiApprovalId, AiCanonicalActionPreview, AiError, AiRunLease, AiToolCallId,
    AiToolDescriptor, ToolGraphqlRequest, ToolMaturity,
};

use super::context::AiApplicationToolCallContext;
use super::outcomes::AiPersistedApplicationToolCall;

/// Server-owned canonical preview builder for one exact consequential
/// resolver request.
///
/// Implementations may use a host dry-run/projection service, but must never
/// accept model prose as the authoritative preview. Every returned target must
/// include a current optimistic-concurrency version. This contract does not
/// grant approval or resolver authority.
#[async_trait]
pub trait AiCanonicalActionPreviewBuilder: Send + Sync {
    /// Builds a bounded canonical preview from current application state.
    ///
    /// # Errors
    ///
    /// Returns a safe error when current resource state cannot be loaded,
    /// preview generation is denied, or a complete bounded preview cannot be
    /// produced.
    async fn build_preview(
        &self,
        principal: &ResolvedPrincipal,
        descriptor: &AiToolDescriptor,
        request: &ToolGraphqlRequest,
    ) -> Result<AiCanonicalActionPreview, AiError>;
}

/// Durable result of staging one exact supervised mutation for human review.
#[derive(Clone, Debug)]
pub struct AiRequestedConsequentialToolCall {
    pub(in crate::orm_tools) tool_call_id: AiToolCallId,
    pub(in crate::orm_tools) approval_id: AiApprovalId,
    pub(in crate::orm_tools) lease: AiRunLease,
}

impl AiRequestedConsequentialToolCall {
    /// Durable tool-call identifier.
    pub const fn tool_call_id(&self) -> AiToolCallId {
        self.tool_call_id
    }

    /// Pending one-shot approval identifier.
    pub const fn approval_id(&self) -> AiApprovalId {
        self.approval_id
    }

    /// Waiting-approval fence proof.
    ///
    /// A retained-provider wait has released its ordinary lease atomically;
    /// its proof is suitable only for the crate-owned confirmation graph.
    pub fn lease(&self) -> &AiRunLease {
        &self.lease
    }

    /// Consumes the staged result and returns its waiting fence proof.
    pub fn into_lease(self) -> AiRunLease {
        self.lease
    }
}

/// Consequential execution outcome after approval consumption.
#[derive(Clone, Debug)]
pub enum AiConsequentialToolCallOutcome {
    /// Resolver result was protected and durably closed; model disclosure may
    /// still be absent when exact egress was denied or its audit failed.
    Persisted(Box<AiPersistedApplicationToolCall>),
    /// Resolver execution or its post-side-effect handoff was ambiguous. The
    /// run is terminally closed for privileged reconciliation and must not be
    /// retried automatically.
    RecoveryRequired {
        /// Durable call left for privileged reconciliation.
        tool_call_id: AiToolCallId,
    },
}

impl AiConsequentialToolCallOutcome {
    /// Returns the durable tool-call identifier.
    pub const fn tool_call_id(&self) -> AiToolCallId {
        match self {
            Self::Persisted(call) => call.id(),
            Self::RecoveryRequired { tool_call_id } => *tool_call_id,
        }
    }

    /// Returns the persisted result when the call closed unambiguously.
    pub fn persisted(&self) -> Option<&AiPersistedApplicationToolCall> {
        match self {
            Self::Persisted(call) => Some(call.as_ref()),
            Self::RecoveryRequired { .. } => None,
        }
    }
}

/// Fresh routing decision for one exact provider-requested application call.
///
/// Classification grants no execution authority. Each effect path revalidates
/// the current principal, registered request, host policy, and durable fence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiApplicationToolDisposition {
    /// Bounded read-only application query.
    ReadOnly,
    /// Explicitly enabled mutation currently permitted without a per-call grant.
    AutomaticMutation,
    /// Exact mutation requiring a fresh one-shot approval envelope.
    ApprovalRequired,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NativeApprovalPreparation {
    pub(crate) context: AiApplicationToolCallContext,
    pub(crate) binding: AiApprovalBinding,
    pub(crate) preview: AiCanonicalActionPreview,
    pub(crate) tool_maturity: ToolMaturity,
}
