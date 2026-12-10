//! Durable application-tool lifecycle states, persisted results, and canonical outcomes.

use crate::{AiEgressManifest, AiRunLease, AiToolCallId, ModelInputBlock};

/// Durable outcome of one model-requested application query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiApplicationToolCallState {
    /// Resolver output passed static disclosure and exact result egress.
    Completed,
    /// Resolver/policy execution failed and a safe error was authorized for the model.
    ExecutionFailed,
    /// Exact result disclosure was denied and no output may reach the model.
    EgressDenied,
    /// Egress audit persistence failed, closing transport despite an allow decision.
    EgressAuditFailed,
}

impl AiApplicationToolCallState {
    pub(in crate::orm_tools) const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::ExecutionFailed => "execution_failed",
            Self::EgressDenied => "egress_denied",
            Self::EgressAuditFailed => "egress_audit_failed",
        }
    }
}

/// Protected and fenced application-tool outcome.
#[derive(Clone, Debug)]
pub struct AiPersistedApplicationToolCall {
    pub(in crate::orm_tools) id: AiToolCallId,
    pub(in crate::orm_tools) provider_call_id: String,
    pub(in crate::orm_tools) state: AiApplicationToolCallState,
    pub(in crate::orm_tools) model_input: Option<ModelInputBlock>,
    pub(in crate::orm_tools) egress_manifest: Option<AiEgressManifest>,
    pub(in crate::orm_tools) failure_code: Option<crate::AiApplicationToolFailureCode>,
    pub(in crate::orm_tools) lease: AiRunLease,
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
