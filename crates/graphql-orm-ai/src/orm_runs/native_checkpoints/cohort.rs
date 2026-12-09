//! Transactional native callback-cohort and tool-result egress validation.

use std::collections::BTreeSet;

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::MutationContext;
use uuid::Uuid;

use super::super::fencing::{valid_digest, valid_provider_reference};
use super::types::{NativeCheckError, NativeTurn, PendingPhase, conflict, incomplete, missing};
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persisted_state::ToolCallState;
use crate::persistence::{
    AiBudgetReservationRecord, AiEgressEventRecord, AiEgressEventRecordWhereInput,
    AiNativeApprovalCandidateRecord, AiRunStepRecord, AiToolCallRecord, AiToolCallRecordWhereInput,
};

/// Checks all callback rows, including no-effect control receipts, under one transaction.
/// The protected checkpoint service independently proves their ordered provider payloads.
pub(crate) async fn cohort(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    turn: NativeTurn<'_>,
    candidate: &AiNativeApprovalCandidateRecord,
    phase: PendingPhase,
    expected_shape: Option<(usize, usize)>,
) -> Result<BTreeSet<Uuid>, NativeCheckError> {
    let prepared = matches!(phase, PendingPhase::Prepared);
    if candidate.id.is_nil()
        || candidate.run_id != turn.run_id
        || candidate.attempt_id != turn.attempt_id
        || candidate.lease_generation != turn.generation
        || candidate.budget_reservation_id != turn.budget.id
        || candidate.state != if prepared { "prepared" } else { "finalized" }
        || candidate.protected_preparation.is_none()
        || candidate.protected_control_receipt.is_none()
        || candidate.payload_purged_at.is_some()
        || !valid_digest(&candidate.binding_hash)
        || !valid_digest(&candidate.preview_hash)
        || candidate
            .control_receipt_hash
            .as_deref()
            .is_none_or(|hash| !valid_digest(hash))
        || candidate
            .control_egress_manifest_hash
            .as_deref()
            .is_none_or(|hash| !valid_digest(hash))
        || candidate
            .control_egress_decision_id
            .is_none_or(|id| id.is_nil())
        || (prepared
            && (candidate.final_approval_id.is_some()
                || candidate.settled_checkpoint_id.is_some()
                || candidate.finalized_at.is_some()))
        || (!prepared
            && (candidate.final_approval_id.is_none()
                || candidate.settled_checkpoint_id.is_none()
                || candidate.finalized_at.is_none()))
        || turn.budget.run_id != turn.run_id
        || turn.budget.attempt_id != turn.attempt_id
        || turn.budget.lease_generation != turn.generation
        || turn.budget.state != "committed"
        || turn.budget.actual_runs != Some(1)
        || turn.budget.reconciled_at.is_none()
        || !valid_provider_reference(turn.response_id)
    {
        return Err(conflict());
    }
    let rows = tx
        .query::<AiToolCallRecord>()
        .filter(AiToolCallRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(turn.run_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(4_097)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if rows.len() >= 4_097 {
        return Err(incomplete());
    }
    let mut rows = rows
        .into_iter()
        .filter(|call| call.budget_reservation_id == Some(turn.budget.id))
        .collect::<Vec<_>>();
    rows.sort_by_key(|call| call.tool_call_index);
    // An empty cohort, or one without the candidate's own call, may be a
    // filtered read rather than a stored defect.
    if rows.is_empty() || rows.len() > 256 {
        return Err(incomplete());
    }
    let pending_index = rows
        .iter()
        .position(|call| call.id == candidate.id)
        .ok_or_else(incomplete)?;
    if expected_shape.is_some_and(|(index, count)| index != pending_index || count != rows.len()) {
        return Err(incomplete());
    }
    let mut ordinary = BTreeSet::new();
    let mut provider_ids = BTreeSet::new();
    for (index, call) in rows.iter().enumerate() {
        let pending = call.id == candidate.id;
        let generation = match phase {
            PendingPhase::Completed { generation } | PendingPhase::Claimed { generation }
                if pending =>
            {
                generation
            }
            _ => turn.generation,
        };
        let step = tx
            .find_by_id::<AiRunStepRecord>(&call.id)
            .await
            .map_err(OrmPublicError::from)?
            .ok_or_else(missing)?;
        // The index sequence is derived from enumerating the visible set.
        if call.tool_call_index != i64::try_from(index).map_err(|_| incomplete())? {
            return Err(incomplete());
        }
        if call.run_id != turn.run_id
            || call.lease_generation != generation
            || call.provider_response_id.as_deref() != Some(turn.response_id)
            || call.provider_kind.as_deref() != Some(turn.budget.provider_kind.as_str())
            || call.provider_model.as_deref() != Some(turn.budget.provider_model.as_str())
            || !provider_ids.insert(call.provider_call_id.as_str())
            || call.protected_arguments.is_none()
            || call.payload_purged_at.is_some()
            || step.run_id != turn.run_id
            || step.lease_generation != generation
            || step.step_kind != "application_tool"
        {
            return Err(conflict());
        }
        let (decision_id, manifest_hash) = if pending {
            if call.risk == "read_only" {
                return Err(conflict());
            }
            match phase {
                PendingPhase::Prepared => {
                    if call.state != "approval_prepared"
                        || step.state != "approval_prepared"
                        || call.approval_id.is_some()
                        || call.protected_result.is_some()
                        || call.completed_at.is_some()
                        || step.finished_at.is_some()
                    {
                        return Err(conflict());
                    }
                }
                PendingPhase::Waiting | PendingPhase::Claimed { .. } => {
                    if call.state != ToolCallState::WaitingApproval.as_str()
                        || step.state != "running"
                        || call.approval_id != candidate.final_approval_id
                        || call.protected_result.is_some()
                        || call.completed_at.is_some()
                        || step.finished_at.is_some()
                    {
                        return Err(conflict());
                    }
                }
                PendingPhase::Completed { .. } => {
                    if !matches!(call.state.as_str(), "completed" | "execution_failed")
                        || step.state != call.state
                        || call.approval_id != candidate.final_approval_id
                        || call.protected_result.is_none()
                        || call.completed_at.is_none()
                        || step.finished_at.is_none()
                    {
                        return Err(conflict());
                    }
                    validate_egress(
                        tx,
                        turn.budget,
                        call.result_egress_decision_id,
                        call.result_egress_manifest_hash.as_deref(),
                    )
                    .await?;
                }
            }
            (
                candidate.control_egress_decision_id,
                candidate.control_egress_manifest_hash.as_deref(),
            )
        } else {
            if call.approval_id.is_some()
                || call.protected_result.is_none()
                || call.completed_at.is_none()
                || step.finished_at.is_none()
                || step.state != call.state
            {
                return Err(conflict());
            }
            if call.state == "control_blocked" {
                if call.risk == "read_only" {
                    return Err(conflict());
                }
                if index <= pending_index {
                    return Err(incomplete());
                }
            } else {
                if !matches!(call.state.as_str(), "completed" | "execution_failed")
                    || !matches!(
                        call.risk.as_str(),
                        "read_only" | "low_risk_write" | "non_idempotent_write"
                    )
                {
                    return Err(conflict());
                }
                if index > pending_index && call.risk != "read_only" {
                    return Err(incomplete());
                }
                ordinary.insert(call.id);
            }
            (
                call.result_egress_decision_id,
                call.result_egress_manifest_hash.as_deref(),
            )
        };
        validate_egress(tx, turn.budget, decision_id, manifest_hash).await?;
    }
    Ok(ordinary)
}

async fn validate_egress(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    budget: &AiBudgetReservationRecord,
    decision_id: Option<Uuid>,
    manifest_hash: Option<&str>,
) -> Result<(), NativeCheckError> {
    let id = decision_id.filter(|id| !id.is_nil()).ok_or_else(conflict)?;
    let hash = manifest_hash
        .filter(|hash| valid_digest(hash))
        .ok_or_else(conflict)?;
    let event = tx
        .query::<AiEgressEventRecord>()
        .filter(AiEgressEventRecordWhereInput {
            id: Some(UuidFilter {
                eq: Some(id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_one()
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(missing)?;
    if event.run_id != Some(budget.run_id)
        || event.principal_subject != budget.principal_subject
        || event.scope_kind != budget.scope_kind
        || event.scope_id != budget.scope_id
        || event.capability != "tool_result"
        || event.outcome != "allow"
        || event.manifest_hash != hash
    {
        return Err(conflict());
    }
    Ok(())
}
