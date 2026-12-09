//! Read-only graph, checkpoint, parked-wait, and native-cohort validation for wait cancellation.

use agql_auth::PrincipalReference;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::MutationContext;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::cancellation::CancellationContext;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::fencing::{coordinator_checkpoint_hash, valid_provider_reference};
use crate::orm_runs::native_checkpoints;
use crate::orm_runs::prepared::PreparedApprovalWaitCancellation;
use crate::persisted_state::ToolCallState;
use crate::persistence::{
    AiBudgetReservationRecord, AiRunAttemptOutcomeRecord, AiRunCheckpointRecord, AiToolCallRecord,
    AiToolCallRecordWhereInput,
};
use crate::{AiOrmBackend, AiRunId, AiRunState};

/// Validates the full cancellation graph and returns the verified provider response reference.
pub(super) async fn validate_cancellation_graph(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    ctx: &CancellationContext<'_>,
    cancellation: &PreparedApprovalWaitCancellation,
) -> Result<String, OrmPublicError> {
    let current = ctx.run;
    let session = ctx.session;
    let PreparedApprovalWaitCancellation {
        call,
        step,
        approval,
        checkpoint,
        parked_checkpoint,
        attempt_outcome,
        next_approval_state,
        call_state,
    } = cancellation;

    let provider_response_id = checkpoint
        .provider_response_id
        .as_deref()
        .filter(|value| valid_provider_reference(value))
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let budget_reservation_id = checkpoint
        .budget_reservation_id
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let protected_state = checkpoint
        .protected_state
        .as_ref()
        .filter(|state| {
            serde_json::to_vec(state).is_ok_and(|encoded| encoded.len() <= 64 * 1024 * 1024)
        })
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let reservation = tx
        .find_by_id::<AiBudgetReservationRecord>(&budget_reservation_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    let principal_reference: PrincipalReference =
        serde_json::from_value(current.principal_reference.clone())
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let principal_fingerprint = hex::encode(Sha256::digest(
        serde_json::to_vec(&principal_reference)
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?,
    ));
    let expected_hash = coordinator_checkpoint_hash(
        AiRunId(current.id),
        checkpoint.attempt_id,
        checkpoint.lease_generation,
        checkpoint.id,
        &checkpoint.checkpoint_kind,
        &reservation.provider_kind,
        &reservation.provider_model,
        Some(provider_response_id),
        budget_reservation_id,
        protected_state,
    )
    .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let calls = tx
        .query::<AiToolCallRecord>()
        .filter(AiToolCallRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(current.id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(4_097)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let relevant = calls
        .iter()
        .filter(|candidate| {
            candidate.lease_generation == current.lease_generation
                && candidate.provider_response_id.as_deref() == Some(provider_response_id)
                && candidate.budget_reservation_id == Some(budget_reservation_id)
        })
        .collect::<Vec<_>>();
    let approval_state_is_terminal =
        matches!(approval.state.as_str(), "denied" | "revoked" | "expired")
            && next_approval_state.is_none();
    let approval_state_expires = matches!(approval.state.as_str(), "pending" | "approved")
        && next_approval_state.as_deref() == Some("expired");
    let parked_graph_valid = validate_parked_cancellation_graph(
        ctx,
        checkpoint,
        parked_checkpoint.as_ref(),
        attempt_outcome.as_ref(),
        &reservation,
        provider_response_id,
        budget_reservation_id,
    )?;
    let native_source = checkpoint.checkpoint_kind == native_checkpoints::SOURCE_KIND;
    if native_source {
        validate_native_cancellation_cohort(
            tx,
            ctx,
            cancellation,
            &reservation,
            provider_response_id,
        )
        .await?;
    }
    if !parked_graph_valid
        || checkpoint.run_id != current.id
        || checkpoint.lease_generation != current.lease_generation
        || (!native_source && checkpoint.checkpoint_kind != "provider_turn_persisted")
        || checkpoint.assistant_message_id.is_some()
        || checkpoint.checkpoint_hash != expected_hash
        || reservation.session_id != session.id
        || reservation.scope_kind != ctx.expected_scope_kind
        || reservation.scope_id != ctx.expected_scope_id
        || reservation.tenant_id != *ctx.expected_tenant_id
        || reservation.principal_kind != ctx.expected_owner_principal_kind
        || reservation.principal_subject != ctx.expected_owner_subject
        || reservation.run_id != current.id
        || reservation.attempt_id != checkpoint.attempt_id
        || reservation.lease_generation != checkpoint.lease_generation
        || reservation.state != "committed"
        || reservation.actual_runs != Some(1)
        || reservation.reconciled_at.is_none()
        || calls.len() >= 4_097
        || (!native_source && (relevant.len() != 1 || relevant[0].id != call.id))
        || call.run_id != current.id
        || call.lease_generation != current.lease_generation
        || call.provider_kind.as_deref() != Some(reservation.provider_kind.as_str())
        || call.provider_model.as_deref() != Some(reservation.provider_model.as_str())
        || call.provider_response_id.as_deref() != Some(provider_response_id)
        || call.budget_reservation_id != Some(budget_reservation_id)
        || (!native_source && call.tool_call_index != 0)
        || call.state != ToolCallState::WaitingApproval.as_str()
        || call.completed_at.is_some()
        || call.protected_result.is_some()
        || call.approval_id != Some(approval.id)
        || call.risk == "read_only"
        || step.id != call.id
        || step.run_id != current.id
        || step.lease_generation != current.lease_generation
        || step.step_kind != "application_tool"
        || step.state != "running"
        || step.finished_at.is_some()
        || approval.tool_call_id != call.id
        || approval.session_id != session.id
        || approval.principal_subject != principal_reference.subject
        || approval.principal_reference_fingerprint != principal_fingerprint
        || approval.argument_hash != call.argument_hash
        || approval.tool_fingerprint != call.tool_fingerprint
        || approval.maximum_uses != 1
        || approval.consumed_uses != 0
        || approval.consumed_at.is_some()
        || !(approval_state_is_terminal || approval_state_expires)
        || !matches!(
            call_state.as_str(),
            "approval_denied" | "approval_revoked" | "approval_expired"
        )
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(provider_response_id.to_owned())
}

fn validate_parked_cancellation_graph(
    ctx: &CancellationContext<'_>,
    checkpoint: &AiRunCheckpointRecord,
    parked_checkpoint: Option<&AiRunCheckpointRecord>,
    attempt_outcome: Option<&AiRunAttemptOutcomeRecord>,
    reservation: &AiBudgetReservationRecord,
    provider_response_id: &str,
    budget_reservation_id: Uuid,
) -> Result<bool, OrmPublicError> {
    let current = ctx.run;
    let valid = match (parked_checkpoint, attempt_outcome) {
        (Some(parked), Some(outcome)) => {
            let Some(parked_state) = parked.protected_state.as_ref() else {
                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
            };
            let parked_hash = coordinator_checkpoint_hash(
                AiRunId(current.id),
                checkpoint.attempt_id,
                checkpoint.lease_generation,
                parked.id,
                &parked.checkpoint_kind,
                &reservation.provider_kind,
                &reservation.provider_model,
                Some(provider_response_id),
                budget_reservation_id,
                parked_state,
            )
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
            ctx.parked_wait
                && current.latest_checkpoint_id == Some(parked.id)
                && parked.run_id == current.id
                && parked.attempt_id == checkpoint.attempt_id
                && parked.lease_generation == checkpoint.lease_generation
                && parked.checkpoint_kind == "approval_wait_parked"
                && parked.provider_response_id == checkpoint.provider_response_id
                && parked.budget_reservation_id == checkpoint.budget_reservation_id
                && parked.assistant_message_id.is_none()
                && parked.checkpoint_hash == parked_hash
                && outcome.run_id == current.id
                && outcome.attempt_id == checkpoint.attempt_id
                && outcome.lease_generation == checkpoint.lease_generation
                && outcome.final_state == AiRunState::WaitingApproval.as_str()
                && outcome.outcome_code == "approval_wait_parked"
                && outcome.provider_response_id == checkpoint.provider_response_id
        }
        (None, None) => ctx.active_wait && current.latest_checkpoint_id == Some(checkpoint.id),
        _ => false,
    };
    Ok(valid)
}

async fn validate_native_cancellation_cohort(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    ctx: &CancellationContext<'_>,
    cancellation: &PreparedApprovalWaitCancellation,
    reservation: &AiBudgetReservationRecord,
    provider_response_id: &str,
) -> Result<(), OrmPublicError> {
    let candidate = native_checkpoints::candidate(tx, cancellation.call.id).await?;
    let source =
        native_checkpoints::source(tx, &candidate, reservation, Some(provider_response_id)).await?;
    if source.id != cancellation.checkpoint.id
        || candidate.final_approval_id != Some(cancellation.approval.id)
        || candidate.binding_hash != cancellation.approval.binding_hash
        || candidate.preview_hash != cancellation.approval.action_preview_hash
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    native_checkpoints::cohort(
        tx,
        native_checkpoints::NativeTurn {
            run_id: ctx.run.id,
            attempt_id: cancellation.checkpoint.attempt_id,
            generation: cancellation.checkpoint.lease_generation,
            response_id: provider_response_id,
            budget: reservation,
        },
        &candidate,
        native_checkpoints::PendingPhase::Waiting,
        None,
    )
    .await?;
    Ok(())
}
