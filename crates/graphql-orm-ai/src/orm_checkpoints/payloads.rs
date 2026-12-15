use serde::Deserialize;
use uuid::Uuid;

use crate::{
    AiApprovalRule, AiEgressManifest, AiRuleRunUsage, AiScope, ModelInputBlock, ProviderKind,
    ToolMaturity,
};

#[derive(Clone, Copy)]
pub(super) enum CompletedToolCheckpointClass {
    ReadOnly,
    AutomaticMutation,
}

impl CompletedToolCheckpointClass {
    pub(super) const fn checkpoint_kind(self) -> &'static str {
        match self {
            Self::ReadOnly => "tool_batch_persisted",
            Self::AutomaticMutation => "automatic_mutation_batch_persisted",
        }
    }

    /// Whether a stored call with `risk` can belong to a batch of this class.
    /// The risks of an automatic mutation are the ones its executor runs.
    pub(super) fn accepts_risk(self, risk: &str) -> bool {
        match self {
            Self::ReadOnly => risk == "read_only",
            Self::AutomaticMutation => matches!(risk, "low_risk_write" | "non_idempotent_write"),
        }
    }

    pub(super) const fn rule_binding(self) -> (ToolMaturity, AiApprovalRule) {
        match self {
            Self::ReadOnly => (ToolMaturity::ReadOnly, AiApprovalRule::None),
            Self::AutomaticMutation => (ToolMaturity::AutonomousWrite, AiApprovalRule::None),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct CoordinatorCheckpointPayload {
    pub(super) format_version: u32,
    pub(super) checkpoint_kind: String,
    pub(super) provider_turns: u32,
    pub(super) total_tool_calls: u32,
    pub(super) scope: AiScope,
    pub(super) rule_fingerprint: String,
    pub(super) rule_usage: AiRuleRunUsage,
    pub(super) correlation_id: String,
    pub(super) result_egress_route: serde_json::Value,
    pub(super) provider_result: ProviderResultSnapshot,
    pub(super) completed_tools: Vec<ToolResultSnapshot>,
    pub(super) continuation: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SupervisedCoordinatorCheckpointPayload {
    pub(super) format_version: u32,
    pub(super) checkpoint_kind: String,
    pub(super) provider_turns: u32,
    pub(super) total_tool_calls: u32,
    pub(super) scope: AiScope,
    pub(super) rule_fingerprint: String,
    pub(super) rule_usage: AiRuleRunUsage,
    pub(super) correlation_id: String,
    pub(super) result_egress_route: serde_json::Value,
    pub(super) provider_result: ProviderResultSnapshot,
    pub(super) completed_tools: Vec<ToolResultSnapshot>,
    pub(super) continuation: serde_json::Value,
    pub(super) approval_id: Uuid,
    pub(super) approval_binding_hash: String,
    pub(super) approval_action_preview_hash: String,
    pub(super) approval_policy_version: String,
    pub(super) approval_authorization_state_digest: String,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ProviderResultSnapshot {
    pub(super) format_version: u32,
    pub(super) session_id: Uuid,
    pub(super) run_id: Uuid,
    pub(super) attempt_id: Uuid,
    pub(super) lease_generation: i64,
    pub(super) provider_kind: ProviderKind,
    pub(super) provider_model: String,
    #[serde(default)]
    pub(super) reasoning_effort: crate::ModelReasoningEffort,
    pub(super) provider_response_id: Option<String>,
    pub(super) budget_reservation_id: Uuid,
    pub(super) previous_response_id: Option<String>,
    pub(super) tool_calls: Vec<ProviderToolSnapshot>,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ProviderToolSnapshot {
    pub(super) call_id: String,
    pub(super) tool_id: String,
    #[serde(default)]
    pub(super) provider_name: Option<String>,
    pub(super) tool_fingerprint: String,
    pub(super) arguments: serde_json::Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ToolResultSnapshot {
    pub(super) id: Uuid,
    pub(super) provider_call_id: String,
    pub(super) state: String,
    pub(super) model_input: ModelInputBlock,
    pub(super) egress_manifest: AiEgressManifest,
}
