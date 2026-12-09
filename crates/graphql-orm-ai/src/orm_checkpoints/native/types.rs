//! Internal constants, proof types, and serialized payload snapshots for native approval checkpoints.

use uuid::Uuid;

use crate::orm_checkpoints::payloads::ProviderResultSnapshot;
use crate::orm_runs::PreparedCoordinatorCheckpointTool;
use crate::orm_tools::NativeApprovalPreparation;
use crate::persistence::AiNativeApprovalCandidateRecord;
use crate::{AiEgressManifest, AiNativeToolControlKind, AiRuleRunUsage, AiScope, ModelInputBlock};

pub(in crate::orm_checkpoints) const SOURCE_KIND: &str = "native_approval_provider_turn_persisted";
pub(in crate::orm_checkpoints) const OUTCOME_KIND: &str = "native_approved_outcome_persisted";

/// Validated ordered application outcomes for a terminal native turn, never replay work.
pub(in crate::orm_checkpoints) struct CompletedNativeProof {
    pub(in crate::orm_checkpoints) outcomes: Vec<serde_json::Value>,
    pub(in crate::orm_checkpoints) tool_versions: Vec<(Uuid, i64, i64)>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(in crate::orm_checkpoints) struct NativeApprovalSource {
    pub(super) format_version: u8,
    pub(super) checkpoint_kind: String,
    pub(super) provider_turns: u32,
    pub(super) total_tool_calls: u32,
    pub(super) scope: AiScope,
    pub(super) rule_fingerprint: String,
    pub(super) rule_usage: AiRuleRunUsage,
    pub(super) correlation_id: String,
    pub(super) result_egress_route: serde_json::Value,
    pub(super) provider_result: serde_json::Value,
    pub(super) outcomes: Vec<NativeOutcomeSnapshot>,
    pub(super) candidate_id: Uuid,
    pub(super) pending_call_index: usize,
}

impl std::fmt::Debug for NativeApprovalSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeApprovalSource")
            .field("candidate_id", &self.candidate_id)
            .field("pending_call_index", &self.pending_call_index)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct NativeOutcomeSnapshot {
    pub(super) format_version: u8,
    pub(super) kind: NativeOutcomeKind,
    pub(super) call_index: usize,
    pub(super) provider_call_id: String,
    pub(super) tool_call_id: Uuid,
    pub(super) model_input: ModelInputBlock,
    pub(super) egress_manifest: AiEgressManifest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) control_kind: Option<AiNativeToolControlKind>,
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) enum NativeOutcomeKind {
    Application,
    FrameworkControl,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct StoredPausedControlReceipt {
    pub(super) format_version: u8,
    pub(super) kind: String,
    pub(super) pending_tool_call_id: Uuid,
    pub(super) model_input: ModelInputBlock,
    pub(super) egress_manifest: AiEgressManifest,
    pub(super) egress_decision_id: Uuid,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct NativeParkedWait {
    pub(super) format_version: u8,
    pub(super) kind: String,
    pub(super) approval_id: Uuid,
    pub(super) tool_call_id: Uuid,
    pub(super) source_checkpoint_id: Uuid,
    pub(super) source_checkpoint_fingerprint: String,
    pub(super) provider_session_binding_id: Uuid,
    pub(super) provider_session_park_generation: i64,
    pub(super) provider_session_continuation_fingerprint: String,
}

pub(super) struct ValidatedNativeSource {
    pub(super) provider: ProviderResultSnapshot,
    pub(super) candidate: AiNativeApprovalCandidateRecord,
    pub(super) preparation: NativeApprovalPreparation,
    pub(super) ordinary_tools: Vec<PreparedCoordinatorCheckpointTool>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct NativeApprovedOutcome {
    pub(super) format_version: u8,
    pub(super) checkpoint_kind: String,
    pub(super) source_checkpoint_id: Uuid,
    pub(super) source_checkpoint_hash: String,
    pub(super) source: NativeApprovalSource,
    pub(super) completed_tool: serde_json::Value,
    pub(super) continuation: serde_json::Value,
    pub(super) outcome_egress_decision_id: Uuid,
    pub(super) approval_id: Uuid,
    pub(super) approval_binding_hash: String,
    pub(super) approval_preview_hash: String,
    pub(super) approval_policy_version: String,
    pub(super) approval_authorization_state_digest: String,
}
