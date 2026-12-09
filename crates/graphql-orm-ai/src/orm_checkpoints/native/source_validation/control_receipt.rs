//! Framework control receipt validation for pending and paused native tool calls.

use serde_json::json;
use uuid::Uuid;

use super::super::types::StoredPausedControlReceipt;
use super::entrypoint::{NativeOutcomeInputs, NativeSourceValidationContext};
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_native_approvals::{StoredNativeControlReceipt, native_receipt_hash};
use crate::orm_tools::NativeApprovalPreparation;
use crate::persisted_state::ToolCallState;
use crate::persistence::{AiNativeApprovalCandidateRecord, AiToolCallRecord};
use crate::{AiError, AiNativeToolControlKind, ContentProtectionContext};

impl OrmAiCoordinatorCheckpointService {
    pub(super) async fn validate_native_control_outcome(
        &self,
        ctx: &NativeSourceValidationContext<'_>,
        candidate: &AiNativeApprovalCandidateRecord,
        preparation: &NativeApprovalPreparation,
        input: &NativeOutcomeInputs<'_>,
        call: &AiToolCallRecord,
    ) -> Result<Uuid, AiError> {
        let source = ctx.source;
        let outcome = input.outcome;
        let output = input.output;
        let manifest = &outcome.egress_manifest;
        let kind = outcome.control_kind.ok_or(AiError::Conflict)?;
        if !kind.matches_persisted_model_value(output)
            || manifest.sources[0].kind != "native_tool_control_receipt"
            || manifest.sources[0].classification != crate::DataClassification::Internal
            || manifest.sources[0].trust != crate::AiSourceTrust::TrustedRuntime
        {
            return Err(AiError::Conflict);
        }
        let receipt_binding = match kind {
            AiNativeToolControlKind::ApprovalPending => {
                json!({"providerCallId":call.provider_call_id,"toolId":call.tool_id,"output":output})
            }
            AiNativeToolControlKind::ConsequentialCallsPaused => {
                serde_json::to_value(&outcome.model_input).map_err(|_| AiError::Conflict)?
            }
        };
        let expected_source = format!("v1:{}:{}", call.id, native_receipt_hash(&receipt_binding)?);
        if manifest.sources[0].reference != expected_source
            || manifest.estimated_bytes
                != u64::try_from(
                    serde_json::to_vec(&receipt_binding)
                        .map_err(|_| AiError::Conflict)?
                        .len(),
                )
                .map_err(|_| AiError::Conflict)?
        {
            return Err(AiError::Conflict);
        }
        let (entity, field, protected, expected_hash, decision_id) = match kind {
            AiNativeToolControlKind::ApprovalPending => {
                if input.index != source.pending_call_index
                    || call.id != candidate.id
                    || (!ctx.completed
                        && !matches!(
                            (
                                ctx.candidate_state,
                                ToolCallState::from_persisted(&call.state)
                            ),
                            ("prepared", Some(ToolCallState::ApprovalPrepared))
                                | ("finalized", Some(ToolCallState::WaitingApproval))
                        ))
                    || (ctx.completed
                        && !matches!(call.state.as_str(), "completed" | "execution_failed"))
                    || call.argument_hash != preparation.binding.argument_hash
                    || call.tool_fingerprint != preparation.binding.tool_fingerprint
                    || candidate.control_egress_manifest_hash.as_deref()
                        != Some(manifest.stable_hash().as_str())
                {
                    return Err(AiError::Conflict);
                }
                (
                    "graphql_orm_ai_native_approval_candidates",
                    "protected_control_receipt",
                    candidate.protected_control_receipt.as_ref(),
                    candidate.control_receipt_hash.as_deref(),
                    candidate.control_egress_decision_id,
                )
            }
            AiNativeToolControlKind::ConsequentialCallsPaused => {
                if input.index <= source.pending_call_index
                    || call.state != "control_blocked"
                    || call.completed_at.is_none()
                    || input.step.finished_at.is_none()
                    || call.approval_id.is_some()
                {
                    return Err(AiError::Conflict);
                }
                (
                    "graphql_orm_ai_tool_calls",
                    "protected_result",
                    call.protected_result.as_ref(),
                    None,
                    call.result_egress_decision_id,
                )
            }
        };
        let stored_value = self
            .open(
                ctx.policy,
                ContentProtectionContext {
                    entity: entity.to_owned(),
                    row_id: call.id.to_string(),
                    field: field.to_owned(),
                    scope: source.scope.clone(),
                },
                protected.ok_or(AiError::Conflict)?,
            )
            .await?;
        if expected_hash.is_some_and(|hash| {
            native_receipt_hash(&stored_value).map_or(true, |actual| actual != hash)
        }) {
            return Err(AiError::Conflict);
        }
        match kind {
            AiNativeToolControlKind::ApprovalPending => {
                let stored: StoredNativeControlReceipt =
                    serde_json::from_value(stored_value).map_err(|_| AiError::Conflict)?;
                if stored.format_version != 1
                    || stored.provider_call_id != call.provider_call_id
                    || stored.tool_id != call.tool_id
                    || stored.egress_manifest != *manifest
                    || Some(stored.egress_decision_id) != decision_id
                {
                    return Err(AiError::Conflict);
                }
            }
            AiNativeToolControlKind::ConsequentialCallsPaused => {
                let stored: StoredPausedControlReceipt =
                    serde_json::from_value(stored_value).map_err(|_| AiError::Conflict)?;
                if stored.format_version != 1
                    || stored.kind != "ConsequentialCallsPaused"
                    || stored.pending_tool_call_id != candidate.id
                    || stored.model_input != outcome.model_input
                    || stored.egress_manifest != *manifest
                    || Some(stored.egress_decision_id) != decision_id
                {
                    return Err(AiError::Conflict);
                }
            }
        }
        decision_id.ok_or(AiError::Conflict)
    }
}
