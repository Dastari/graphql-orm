//! Public control disposition, receipt, and preparation types for native approvals.

use crate::{AiEgressManifest, AiRunLease, AiToolCallId, ModelInputBlock};

/// Closed runtime disposition of a native call that performed no application effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AiNativeToolControlKind {
    /// The exact action was prepared, and approval becomes available after the turn settles.
    ApprovalPending,
    /// An earlier action in this turn is awaiting approval, so this action was not admitted.
    ConsequentialCallsPaused,
}

impl AiNativeToolControlKind {
    pub(crate) fn model_value(self) -> serde_json::Value {
        let mut value = self.legacy_model_value();
        value["formatVersion"] = serde_json::json!(2);
        value["requiredNextAction"] = serde_json::json!("FinishCurrentTurn");
        value["instructions"] = serde_json::json!(concat!(
            "Finish your current response now with a brief message that human approval is required. ",
            "Do not call any more tools, retry the action, poll for approval, sleep, or wait. ",
            "The approval request becomes available only after this response finishes. ",
            "This call did not execute an action. The server will handle the human decision and ",
            "automatically continue the approved action if approval is granted. ",
            "Resume only when the server provides the continuation; do not initiate it yourself."
        ));
        value
    }

    // Keep the exact historical value: stored checkpoints bind these bytes and
    // must survive a rolling upgrade. A new guidance revision needs a new closed
    // format, not permissive field matching or rewriting retained evidence.
    fn legacy_model_value(self) -> serde_json::Value {
        serde_json::json!({
            "formatVersion": 1,
            "kind": "FrameworkToolControl",
            "status": match self {
                Self::ApprovalPending => "ApprovalPending",
                Self::ConsequentialCallsPaused => "ConsequentialCallsPaused",
            },
            "effectExecuted": false,
            "retryAllowed": false,
        })
    }

    pub(crate) fn matches_persisted_model_value(self, value: &serde_json::Value) -> bool {
        *value == self.model_value() || *value == self.legacy_model_value()
    }
}

/// Protected and separately egress-authorized runtime control reply.
///
/// This proves only that a native callback received a durable no-effect
/// disposition. It is never a completed application result or an approval grant.
#[derive(Clone)]
pub struct AiNativeToolControlReceipt {
    pub(crate) tool_call_id: AiToolCallId,
    pub(crate) provider_call_id: String,
    pub(crate) kind: AiNativeToolControlKind,
    pub(crate) model_input: ModelInputBlock,
    pub(crate) egress_manifest: AiEgressManifest,
    pub(crate) lease: AiRunLease,
}

impl std::fmt::Debug for AiNativeToolControlReceipt {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiNativeToolControlReceipt")
            .field("tool_call_id", &self.tool_call_id)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl AiNativeToolControlReceipt {
    /// Exact durable callback identity.
    pub const fn tool_call_id(&self) -> AiToolCallId {
        self.tool_call_id
    }

    /// Provider-owned call identity consumed by this one reply.
    pub fn provider_call_id(&self) -> &str {
        &self.provider_call_id
    }

    /// Closed no-effect disposition, distinct from a domain result.
    pub const fn kind(&self) -> AiNativeToolControlKind {
        self.kind
    }

    /// Separately authorized runtime reply for the exact native callback.
    pub fn model_input(&self) -> &ModelInputBlock {
        &self.model_input
    }

    /// Active run fence after receipt persistence; no human wait has started yet.
    pub fn lease(&self) -> &AiRunLease {
        &self.lease
    }

    pub(crate) fn egress_manifest(&self) -> &AiEgressManifest {
        &self.egress_manifest
    }
}

/// Durable preparation of an exact action while its native provider turn runs.
///
/// This is not an approval or an execution grant. The active run lease remains
/// held, and no resolver effect has occurred. Only the crate-owned finalization
/// path can create an ordinary approval after real provider usage settlement.
#[derive(Clone)]
pub struct AiPreparedNativeApproval {
    pub(crate) tool_call_id: AiToolCallId,
    pub(crate) provider_call_id: String,
    pub(crate) lease: AiRunLease,
}

impl std::fmt::Debug for AiPreparedNativeApproval {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiPreparedNativeApproval")
            .field("tool_call_id", &self.tool_call_id)
            .finish_non_exhaustive()
    }
}

impl AiPreparedNativeApproval {
    /// Exact durable tool call whose action has not executed.
    pub const fn tool_call_id(&self) -> AiToolCallId {
        self.tool_call_id
    }

    /// Native callback identity, already bound by the provider executor.
    pub fn provider_call_id(&self) -> &str {
        &self.provider_call_id
    }

    /// Renewed active run fence; preparation does not release the lease.
    pub fn lease(&self) -> &AiRunLease {
        &self.lease
    }
}
