//! Persisted call handles, durable outcomes and the consequential call types.
use super::*;

/// Protected and fenced application-tool outcome.
#[derive(Clone, Debug)]
pub struct AiPersistedApplicationToolCall {
    pub(super) id: AiToolCallId,
    pub(super) provider_call_id: String,
    pub(super) state: AiApplicationToolCallState,
    pub(super) model_input: Option<ModelInputBlock>,
    pub(super) egress_manifest: Option<AiEgressManifest>,
    pub(super) failure_code: Option<crate::AiApplicationToolFailureCode>,
    pub(super) lease: AiRunLease,
}

/// Canonical durable model-visible outcome shared by every provider loop.
#[derive(Clone, Debug)]
pub enum AiDurableApplicationToolOutcome {
    /// Protected successful model input and its exact egress metadata.
    Success {
        /// Separately authorized continuation block.
        model_input: ModelInputBlock,
        /// Exact authorized egress manifest.
        egress_manifest: Box<AiEgressManifest>,
    },
    /// Persisted bounded safe failure.
    Failure {
        /// Closed failure code.
        code: crate::AiApplicationToolFailureCode,
        /// Whether a corrected or later retry is safe.
        retryable: bool,
        /// Separately authorized continuation block when egress allowed it.
        model_input: Option<ModelInputBlock>,
    },
}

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
    pub(super) tool_call_id: AiToolCallId,
    pub(super) approval_id: AiApprovalId,
    pub(super) lease: AiRunLease,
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

impl AiPersistedApplicationToolCall {
    pub(crate) fn checkpoint_value(&self) -> Option<serde_json::Value> {
        Some(serde_json::json!({
            "id": self.id.0,
            "providerCallId": self.provider_call_id,
            "state": self.state.as_str(),
            "modelInput": self.model_input.as_ref()?,
            "egressManifest": self.egress_manifest.as_ref()?,
        }))
    }

    /// Durable local tool-call identifier.
    pub const fn id(&self) -> AiToolCallId {
        self.id
    }

    /// Opaque provider call identifier matched by continuation input.
    pub fn provider_call_id(&self) -> &str {
        &self.provider_call_id
    }

    /// Durable safe lifecycle result.
    pub const fn state(&self) -> AiApplicationToolCallState {
        self.state
    }

    /// Separately egress-authorized provider continuation block, when allowed.
    pub fn model_input(&self) -> Option<&ModelInputBlock> {
        self.model_input.as_ref()
    }

    /// Returns the one canonical durable outcome consumed by all provider
    /// continuation modes.
    pub fn durable_outcome(&self) -> Option<AiDurableApplicationToolOutcome> {
        match self.state {
            AiApplicationToolCallState::Completed => {
                Some(AiDurableApplicationToolOutcome::Success {
                    model_input: self.model_input.clone()?,
                    egress_manifest: Box::new(self.egress_manifest.clone()?),
                })
            }
            AiApplicationToolCallState::ExecutionFailed => {
                let code = self.failure_code?;
                Some(AiDurableApplicationToolOutcome::Failure {
                    code,
                    retryable: code.retryable(),
                    model_input: self.model_input.clone(),
                })
            }
            AiApplicationToolCallState::EgressDenied
            | AiApplicationToolCallState::EgressAuditFailed => None,
        }
    }

    pub(crate) fn egress_manifest(&self) -> Option<&AiEgressManifest> {
        self.egress_manifest.as_ref()
    }

    /// Renewed lease proof required for the next call/turn/fenced write.
    pub fn lease(&self) -> &AiRunLease {
        &self.lease
    }

    /// Consumes the outcome and returns its renewed lease proof.
    pub fn into_lease(self) -> AiRunLease {
        self.lease
    }

    #[cfg(test)]
    pub(crate) fn test_completed(
        lease: AiRunLease,
        provider_call_id: &str,
        tool_id: &str,
        output: Option<serde_json::Value>,
        egress_manifest: Option<AiEgressManifest>,
    ) -> Self {
        Self {
            id: AiToolCallId::new(),
            provider_call_id: provider_call_id.to_owned(),
            state: AiApplicationToolCallState::Completed,
            model_input: output.map(|output| ModelInputBlock::ToolResult {
                call_id: provider_call_id.to_owned(),
                tool_id: tool_id.to_owned(),
                output,
            }),
            egress_manifest,
            failure_code: None,
            lease,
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
