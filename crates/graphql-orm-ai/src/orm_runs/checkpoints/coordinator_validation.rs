//! Coordinator checkpoint header, native-binding, budget-reservation, and completed-tool validation.

use std::collections::BTreeSet;

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::MutationContext;

use super::super::fencing::{coordinator_checkpoint_hash, persisted_state};
use super::super::native_checkpoints;
use super::super::prepared::{PreparedCoordinatorCheckpoint, PreparedNativeCheckpointBinding};
use super::super::types::AiRunLease;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiApprovalRecord, AiBudgetReservationRecord, AiRunRecord, AiRunStepRecord, AiToolCallRecord,
    AiToolCallRecordWhereInput,
};
use crate::{AiOrmBackend, AiRunState};

pub(super) fn validate_coordinator_checkpoint_header(
    current: &AiRunRecord,
    checkpoint: &PreparedCoordinatorCheckpoint,
) -> Result<(), OrmPublicError> {
    let valid_kind = match checkpoint.checkpoint_kind.as_str() {
        "provider_turn_persisted" => checkpoint.completed_tools.is_empty(),
        native_checkpoints::COMPLETED_KIND => {
            !checkpoint.completed_tools.is_empty()
                && matches!(
                    checkpoint.native_binding,
                    Some(PreparedNativeCheckpointBinding::Completed { .. })
                )
        }
        "tool_batch_persisted" => !checkpoint.completed_tools.is_empty(),
        "supervised_tool_batch_persisted" => checkpoint.completed_tools.len() == 1,
        native_checkpoints::SOURCE_KIND => matches!(
            checkpoint.native_binding,
            Some(PreparedNativeCheckpointBinding::Source { .. })
        ),
        native_checkpoints::OUTCOME_KIND => {
            checkpoint.completed_tools.len() == 1
                && matches!(
                    checkpoint.native_binding,
                    Some(PreparedNativeCheckpointBinding::Outcome { .. })
                )
        }
        _ => false,
    };
    if (checkpoint.native_binding.is_some()
        && !matches!(
            checkpoint.checkpoint_kind.as_str(),
            native_checkpoints::SOURCE_KIND
                | native_checkpoints::OUTCOME_KIND
                | native_checkpoints::COMPLETED_KIND
        ))
        || persisted_state(current)? != AiRunState::Running
        || !valid_kind
        || checkpoint.provider_kind.trim().is_empty()
        || checkpoint.provider_model.trim().is_empty()
        || checkpoint.checkpoint_hash.len() != 64
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

pub(super) async fn validate_native_checkpoint_binding(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    lease: &AiRunLease,
    checkpoint: &PreparedCoordinatorCheckpoint,
    binding: &PreparedNativeCheckpointBinding,
    reservation: &AiBudgetReservationRecord,
) -> Result<(), OrmPublicError> {
    let expected_ids = checkpoint
        .completed_tools
        .iter()
        .map(|tool| tool.id)
        .collect::<BTreeSet<_>>();
    if expected_ids.len() != checkpoint.completed_tools.len()
        || coordinator_checkpoint_hash(
            lease.run_id,
            lease.attempt_id,
            lease.lease_generation,
            checkpoint.id,
            &checkpoint.checkpoint_kind,
            &checkpoint.provider_kind,
            &checkpoint.provider_model,
            checkpoint.provider_response_id.as_deref(),
            checkpoint.budget_reservation_id,
            &checkpoint.protected_state,
        )
        .map_err(|_| OrmPublicError::new(OrmErrorCode::Conflict))?
            != checkpoint.checkpoint_hash
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    match binding {
        PreparedNativeCheckpointBinding::Completed { tool_versions } => {
            if tool_versions.len() != checkpoint.completed_tools.len()
                || tool_versions
                    .iter()
                    .map(|(id, _, _)| *id)
                    .collect::<BTreeSet<_>>()
                    != expected_ids
            {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            }
            for (index, ((id, call_version, step_version), expected)) in tool_versions
                .iter()
                .zip(&checkpoint.completed_tools)
                .enumerate()
            {
                let call = tx
                    .find_by_id::<AiToolCallRecord>(id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                let step = tx
                    .find_by_id::<AiRunStepRecord>(id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                if *id != expected.id
                    || call.row_version != *call_version
                    || step.row_version != *step_version
                    || call.tool_call_index
                        != i64::try_from(index)
                            .map_err(|_| OrmPublicError::new(OrmErrorCode::Conflict))?
                {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                }
            }
        }
        PreparedNativeCheckpointBinding::Source {
            candidate_id,
            pending_call_index,
            callback_count,
        } => {
            let candidate = native_checkpoints::candidate(tx, *candidate_id).await?;
            let ordinary = native_checkpoints::cohort(
                tx,
                native_checkpoints::NativeTurn {
                    run_id: lease.run_id.0,
                    attempt_id: lease.attempt_id,
                    generation: lease.lease_generation,
                    response_id: checkpoint
                        .provider_response_id
                        .as_deref()
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?,
                    budget: reservation,
                },
                &candidate,
                native_checkpoints::PendingPhase::Prepared,
                Some((*pending_call_index, *callback_count)),
            )
            .await?;
            if ordinary != expected_ids {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            }
        }
        PreparedNativeCheckpointBinding::Outcome {
            candidate_id,
            source_checkpoint_id,
            pending_call_index,
            callback_count,
        } => {
            if expected_ids != BTreeSet::from([*candidate_id]) {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            }
            native_checkpoints::outcome(
                tx,
                lease.run_id.0,
                lease.session_id.0,
                lease.lease_generation,
                reservation,
                checkpoint.provider_response_id.as_deref(),
                *candidate_id,
                Some(*source_checkpoint_id),
                Some((*pending_call_index, *callback_count)),
            )
            .await?;
        }
    }
    Ok(())
}

pub(super) fn validate_budget_reservation(
    lease: &AiRunLease,
    checkpoint: &PreparedCoordinatorCheckpoint,
    reservation: &AiBudgetReservationRecord,
    native_outcome: bool,
) -> Result<(), OrmPublicError> {
    if reservation.session_id != lease.session_id.0
        || reservation.run_id != lease.run_id.0
        || (!native_outcome
            && (reservation.attempt_id != lease.attempt_id
                || reservation.lease_generation != lease.lease_generation))
        || reservation.provider_kind != checkpoint.provider_kind
        || reservation.provider_model != checkpoint.provider_model
        || reservation.state != "committed"
        || reservation.actual_runs != Some(1)
        || reservation.reconciled_at.is_none()
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

pub(super) async fn validate_completed_tools(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    lease: &AiRunLease,
    checkpoint: &PreparedCoordinatorCheckpoint,
) -> Result<(), OrmPublicError> {
    for expected in &checkpoint.completed_tools {
        let call = tx
            .find_by_id::<AiToolCallRecord>(&expected.id)
            .await
            .map_err(OrmPublicError::from)?
            .ok_or_else(OrmPublicError::not_found)?;
        let step = tx
            .find_by_id::<AiRunStepRecord>(&expected.id)
            .await
            .map_err(OrmPublicError::from)?
            .ok_or_else(OrmPublicError::not_found)?;
        let authorization_matches = match checkpoint.checkpoint_kind.as_str() {
            "tool_batch_persisted" => call.risk == "read_only" && call.approval_id.is_none(),
            native_checkpoints::COMPLETED_KIND => {
                matches!(
                    call.risk.as_str(),
                    "read_only" | "low_risk_write" | "non_idempotent_write"
                ) && call.approval_id.is_none()
                    && (call.state != "execution_failed"
                        || call.risk == "read_only"
                        || crate::orm_tools::native_preflight_failure_code(&call).is_some()
                        || (call
                            .authorization_code
                            .as_deref()
                            .and_then(crate::ToolPreExecutionRejectionReason::from_failure_code)
                            .is_some()
                            && call.result_classification.as_deref() == Some("public")))
            }
            native_checkpoints::SOURCE_KIND => {
                matches!(
                    call.risk.as_str(),
                    "read_only" | "low_risk_write" | "non_idempotent_write"
                ) && call.approval_id.is_none()
            }
            "supervised_tool_batch_persisted" | native_checkpoints::OUTCOME_KIND => {
                let Some(approval_id) = call.approval_id else {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                };
                let approval = tx
                    .find_by_id::<AiApprovalRecord>(&approval_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                matches!(
                    call.risk.as_str(),
                    "low_risk_write" | "non_idempotent_write" | "high_impact"
                ) && approval.tool_call_id == call.id
                    && approval.session_id == lease.session_id.0
                    && approval.state == "consumed"
                    && approval.maximum_uses == 1
                    && approval.consumed_uses == 1
                    && approval.consumed_at.is_some()
                    && approval.argument_hash == call.argument_hash
                    && approval.tool_fingerprint == call.tool_fingerprint
                    && call.authorization_policy_version.as_deref()
                        == Some(approval.policy_version.as_str())
                    && call.authorization_state_digest.as_deref()
                        == Some(approval.authorization_state_digest.as_str())
            }
            _ => false,
        };
        if call.run_id != lease.run_id.0
            || call.lease_generation != lease.lease_generation
            || call.provider_call_id != expected.provider_call_id
            || call.tool_id != expected.tool_id
            || call.provider_kind.as_deref() != Some(checkpoint.provider_kind.as_str())
            || call.provider_model.as_deref() != Some(checkpoint.provider_model.as_str())
            || call.provider_response_id != checkpoint.provider_response_id
            || call.budget_reservation_id != Some(checkpoint.budget_reservation_id)
            || !matches!(call.state.as_str(), "completed" | "execution_failed")
            || call.protected_result.is_none()
            || call.result_egress_decision_id.is_none()
            || call.result_egress_manifest_hash.as_deref()
                != Some(expected.result_egress_manifest_hash.as_str())
            || call.completed_at.is_none()
            || step.run_id != lease.run_id.0
            || step.lease_generation != lease.lease_generation
            || step.state != call.state
            || step.finished_at.is_none()
            || !authorization_matches
        {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
    }
    Ok(())
}

pub(super) async fn validate_completed_tool_cohort(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    lease: &AiRunLease,
    checkpoint: &PreparedCoordinatorCheckpoint,
) -> Result<(), OrmPublicError> {
    if !matches!(
        checkpoint.checkpoint_kind.as_str(),
        "tool_batch_persisted"
            | "supervised_tool_batch_persisted"
            | native_checkpoints::COMPLETED_KIND
    ) {
        return Ok(());
    }
    let expected_ids = checkpoint
        .completed_tools
        .iter()
        .map(|tool| tool.id)
        .collect::<BTreeSet<_>>();
    let calls = tx
        .query::<AiToolCallRecord>()
        .filter(AiToolCallRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(lease.run_id.0),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(4_097)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if checkpoint.checkpoint_kind == native_checkpoints::COMPLETED_KIND && calls.len() >= 4_097 {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let actual_ids = calls
        .iter()
        .filter(|call| {
            if checkpoint.checkpoint_kind == native_checkpoints::COMPLETED_KIND {
                return call.budget_reservation_id == Some(checkpoint.budget_reservation_id);
            }
            call.lease_generation == lease.lease_generation
                && call.provider_response_id.as_deref()
                    == checkpoint.provider_response_id.as_deref()
                && call.budget_reservation_id == Some(checkpoint.budget_reservation_id)
        })
        .map(|call| call.id)
        .collect::<BTreeSet<_>>();
    if actual_ids != expected_ids {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}
