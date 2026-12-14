//! Protected records prepared outside a transaction for fenced persistence.

use std::sync::Arc;

use uuid::Uuid;

use crate::AiBudgetAmounts;
use crate::persistence::{
    AiApprovalRecord, AiContextCheckpointRecord, AiMessageBlockRecord, AiMessageRecord,
    AiRunAttemptOutcomeRecord, AiRunCheckpointRecord, AiRunRecord, AiRunStepRecord,
    AiToolCallRecord,
};

#[derive(Clone)]
pub(crate) struct PreparedProviderBlock {
    pub id: Uuid,
    pub kind: String,
    pub protected_content: serde_json::Value,
    pub byte_count: i64,
    pub line_count: i64,
}

#[derive(Clone)]
pub(crate) struct PreparedProviderOutput {
    pub message_id: Uuid,
    pub event_id: Uuid,
    pub inbox_event_id: Uuid,
    pub provider_kind: String,
    pub provider_model: String,
    pub protected_preview: serde_json::Value,
    pub protected_event: serde_json::Value,
    pub protected_inbox_event: serde_json::Value,
    pub blocks: Vec<PreparedProviderBlock>,
    pub correlation_id: String,
    pub provider_response_id: Option<String>,
    /// Logical profile of a response the provider retains, recorded in the
    /// stored-response ledger with the output.
    pub retained_response_profile: Option<String>,
    pub budget_reservation_id: Uuid,
    pub checkpoint_hash: String,
    pub expected_owner_principal_kind: String,
    pub expected_owner_subject: String,
    pub expected_scope_kind: String,
    pub expected_scope_id: String,
    pub expected_tenant_id: Option<String>,
}

#[derive(Clone)]
pub(crate) struct PreparedContextCheckpointSource {
    pub message: AiMessageRecord,
    pub blocks: Vec<AiMessageBlockRecord>,
}

#[derive(Clone)]
pub(crate) struct PreparedContextCheckpoint {
    pub id: Uuid,
    pub through_sequence: i64,
    pub source_hash: String,
    pub token_estimate: i64,
    pub selection: crate::AiSessionExecutionSelection,
    pub protected_summary: serde_json::Value,
    pub expected_parent: Option<AiContextCheckpointRecord>,
    pub sources: Vec<PreparedContextCheckpointSource>,
    pub maximum_checkpoints_per_session: usize,
    pub expected_owner_principal_kind: String,
    pub expected_owner_subject: String,
    pub expected_scope_kind: String,
    pub expected_scope_id: String,
    pub expected_tenant_id: Option<String>,
}

#[derive(Clone)]
pub(crate) struct PreparedCoordinatorCheckpointTool {
    pub id: Uuid,
    pub provider_call_id: String,
    pub tool_id: String,
    pub result_egress_manifest_hash: String,
}

#[derive(Clone)]
pub(crate) enum PreparedNativeCheckpointBinding {
    Completed {
        // Exact row versions whose protected arguments/results and egress were opened.
        tool_versions: Vec<(Uuid, i64, i64)>,
    },
    Source {
        candidate_id: Uuid,
        pending_call_index: usize,
        callback_count: usize,
    },
    Outcome {
        candidate_id: Uuid,
        source_checkpoint_id: Uuid,
        pending_call_index: usize,
        callback_count: usize,
    },
}

#[derive(Clone)]
pub(crate) struct PreparedCoordinatorCheckpoint {
    pub id: Uuid,
    pub checkpoint_kind: String,
    pub provider_kind: String,
    pub provider_model: String,
    pub provider_response_id: Option<String>,
    /// Logical profile of a response the provider retains, recorded in the
    /// stored-response ledger with the checkpoint.
    pub retained_response_profile: Option<String>,
    pub budget_reservation_id: Uuid,
    pub protected_state: serde_json::Value,
    pub checkpoint_hash: String,
    pub completed_tools: Vec<PreparedCoordinatorCheckpointTool>,
    pub native_binding: Option<PreparedNativeCheckpointBinding>,
}

#[derive(Clone)]
pub(crate) struct PreparedLiveDeltaEvent {
    pub id: Uuid,
    pub event_type: String,
    pub protected_payload: serde_json::Value,
    pub correlation_id: String,
    pub provider_kind: String,
    pub provider_model: String,
    pub budget_reservation_id: Uuid,
    pub expected_owner_principal_kind: String,
    pub expected_owner_subject: String,
    pub expected_scope_kind: String,
    pub expected_scope_id: String,
    pub expected_tenant_id: Option<String>,
}

#[derive(Clone)]
pub(crate) struct PreparedProviderActivityEvent {
    pub id: Uuid,
    pub inbox_event_id: Uuid,
    pub protected_payload: serde_json::Value,
    pub protected_inbox_payload: serde_json::Value,
    pub correlation_id: String,
    pub provider_kind: String,
    pub provider_model: String,
    pub budget_reservation_id: Uuid,
    pub expected_owner_principal_kind: String,
    pub expected_owner_subject: String,
    pub expected_scope_kind: String,
    pub expected_scope_id: String,
    pub expected_tenant_id: Option<String>,
}

#[derive(Clone)]
pub(crate) struct PreparedUiIntentEvent {
    pub id: Uuid,
    pub inbox_event_id: Uuid,
    pub protected_payload: serde_json::Value,
    pub protected_inbox_payload: serde_json::Value,
    pub correlation_id: String,
    pub provider_kind: String,
    pub provider_model: String,
    pub provider_response_id: Option<String>,
    pub budget_reservation_id: Uuid,
    pub usage: AiBudgetAmounts,
    pub cached_input_tokens: u64,
    pub expected_owner_principal_kind: String,
    pub expected_owner_subject: String,
    pub expected_scope_kind: String,
    pub expected_scope_id: String,
    pub expected_tenant_id: Option<String>,
}

#[derive(Clone)]
pub(crate) struct PreparedProposal {
    pub id: Uuid,
    pub proposal_type: String,
    pub schema_version: String,
    pub item_count: i64,
    pub protected_payload: serde_json::Value,
    pub source_references: serde_json::Value,
    pub created_by_subject: String,
    pub expires_at: Option<i64>,
    pub event_id: Uuid,
    pub protected_event: serde_json::Value,
    pub correlation_id: String,
    pub expected_owner_principal_kind: String,
    pub expected_owner_subject: String,
    pub expected_scope_kind: String,
    pub expected_scope_id: String,
    pub expected_tenant_id: Option<String>,
}

#[derive(Clone)]
pub(crate) struct PreparedApprovalRequest {
    pub id: Uuid,
    pub tool_call_id: Uuid,
    pub principal_subject: String,
    pub principal_reference_fingerprint: String,
    pub delegated_actor_subject: Option<String>,
    pub delegation_reference: Option<String>,
    pub argument_hash: String,
    pub tool_fingerprint: String,
    pub binding_hash: String,
    pub execution_target_id: String,
    pub target_schema_fingerprint: String,
    pub operation_name: String,
    pub operation_document_hash: String,
    pub result_projection_fingerprint: String,
    pub disclosure_schema_fingerprint: String,
    pub policy_version: String,
    pub authorization_state_digest: String,
    pub protected_resource_bindings: serde_json::Value,
    pub protected_action_preview: serde_json::Value,
    pub action_preview_hash: String,
    pub recent_mfa_required: bool,
    pub expires_at: i64,
    pub event_id: Uuid,
    pub protected_event: serde_json::Value,
    pub correlation_id: String,
    pub expected_owner_principal_kind: String,
    pub expected_owner_subject: String,
    pub expected_scope_kind: String,
    pub expected_scope_id: String,
    pub expected_tenant_id: Option<String>,
    pub parked_provider_wait: Option<PreparedApprovalProviderWait>,
}

#[derive(Clone)]
pub(crate) struct PreparedApprovalProviderWait {
    pub source_checkpoint_id: Uuid,
    pub source_checkpoint_fingerprint: String,
    pub parked_checkpoint_id: Uuid,
    pub parked_checkpoint_fingerprint: String,
    pub protected_parked_checkpoint: serde_json::Value,
    pub provider_kind: String,
    pub provider_model: String,
    pub provider_response_id: Option<String>,
    pub budget_reservation_id: Uuid,
}

#[derive(Clone)]
pub(crate) struct PreparedApprovalConsumption {
    pub approval_id: Uuid,
    pub tool_call_id: Uuid,
    pub binding_hash: String,
    pub expected_approval_version: i64,
    pub event_id: Uuid,
    pub protected_event: serde_json::Value,
    pub started_event: PreparedToolLifecycleEvent,
    pub correlation_id: String,
    pub expected_owner_principal_kind: String,
    pub expected_owner_subject: String,
    pub expected_scope_kind: String,
    pub expected_scope_id: String,
    pub expected_tenant_id: Option<String>,
}

#[derive(Clone)]
pub(crate) enum PreparedApprovalWaitOutcome {
    Cancelled(Box<PreparedApprovalWaitCancellation>),
    RecoveryRequired {
        approval_id: Option<Uuid>,
        tool_call_id: Option<Uuid>,
    },
}

#[derive(Clone)]
pub(crate) struct PreparedApprovalWaitCancellation {
    pub call: AiToolCallRecord,
    pub step: AiRunStepRecord,
    pub approval: AiApprovalRecord,
    pub checkpoint: AiRunCheckpointRecord,
    pub parked_checkpoint: Option<AiRunCheckpointRecord>,
    pub attempt_outcome: Option<AiRunAttemptOutcomeRecord>,
    pub next_approval_state: Option<String>,
    pub call_state: String,
}

#[derive(Clone)]
pub(crate) struct PreparedApprovalWaitReconciliation {
    pub expected_run: AiRunRecord,
    pub expected_owner_principal_kind: String,
    pub expected_owner_subject: String,
    pub expected_scope_kind: String,
    pub expected_scope_id: String,
    pub expected_tenant_id: Option<String>,
    /// Whether this closure is allowed only because the session is being
    /// deleted: its principal or protection policy was not available.
    pub requires_deleting_session: bool,
    pub outcome: PreparedApprovalWaitOutcome,
    pub outcome_code: String,
    pub policy_version: Option<String>,
    pub event_id: Uuid,
    /// `None` when the stored principal reference is delegated, so that no
    /// content-protection policy is resolved for it, or with
    /// `requires_deleting_session` (including when a deleting session's stored
    /// principal reference cannot be decoded). The reconciled event is then
    /// omitted and the canonical metadata-only terminal event remains.
    pub protected_event: Option<serde_json::Value>,
    pub worker_id: String,
    /// `true` only when the reconciler already proved no row policy or RLS can
    /// filter its reads (`recovery_filtering_excluded == true`).
    pub missing_row_is_defect: bool,
}

#[derive(Clone)]
pub(crate) struct PreparedToolCallStart {
    /// Whether this only stages a call that cannot run before its approval is
    /// consumed. Every other consequential call counts as started, and is
    /// recorded on the run, when its row is written.
    pub awaits_approval: bool,
    pub id: Uuid,
    pub provider_call_key: String,
    pub provider_call_id: String,
    pub provider_kind: String,
    pub provider_model: String,
    pub provider_response_id: Option<String>,
    pub budget_reservation_id: Uuid,
    pub provider_turn_index: i64,
    pub tool_call_index: i64,
    pub tool_id: String,
    pub tool_fingerprint: String,
    /// Provider-facing identity of a broker-routed call; `None` for a direct call.
    pub provider_tool_id: Option<String>,
    pub provider_tool_fingerprint: Option<String>,
    pub execution_provenance: Option<crate::AiToolExecutionProvenance>,
    /// Shared rather than cloned: the refusal is a minted-only token, and a
    /// retried transaction must never duplicate it.
    pub native_preflight_refusal: Option<Arc<crate::orm_tools::NativePreflightRefusal>>,
    pub protected_arguments: serde_json::Value,
    pub argument_hash: String,
    pub risk: String,
    pub idempotency_key: Option<String>,
    pub correlation_id: String,
    pub causation_id: String,
    pub delegation_reference: Option<String>,
    pub started_event: Option<PreparedToolLifecycleEvent>,
    pub expected_owner_principal_kind: String,
    pub expected_owner_subject: String,
    pub expected_scope_kind: String,
    pub expected_scope_id: String,
    pub expected_tenant_id: Option<String>,
}

#[derive(Clone)]
pub(crate) struct PreparedToolLifecycleEvent {
    pub event_id: Uuid,
    pub inbox_event_id: Uuid,
    pub protected_event: serde_json::Value,
    pub protected_inbox_event: serde_json::Value,
}

#[derive(Clone)]
pub(crate) struct PreparedToolCallFinish {
    pub id: Uuid,
    pub state: String,
    pub protected_result: serde_json::Value,
    pub authorization_code: String,
    pub authorization_policy_version: Option<String>,
    pub authorization_state_digest: Option<String>,
    pub disclosure_schema_fingerprint: String,
    pub result_classification: String,
    pub result_egress_decision_id: Option<Uuid>,
    pub result_egress_manifest_hash: Option<String>,
    pub application_audit_ref: Option<String>,
    pub event_id: Uuid,
    pub inbox_event_id: Uuid,
    pub protected_event: serde_json::Value,
    pub protected_inbox_event: serde_json::Value,
    pub correlation_id: String,
    pub expected_provider_call_key: String,
    pub expected_tool_fingerprint: String,
    pub expected_owner_principal_kind: String,
    pub expected_owner_subject: String,
    pub expected_scope_kind: String,
    pub expected_scope_id: String,
    pub expected_tenant_id: Option<String>,
}
