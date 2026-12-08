//! Read-only validation of candidate approved run handoff graphs.

use agql_auth::PrincipalReference;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::MutationContext;
use time::OffsetDateTime;

use super::support::{load_attempt_outcome_by_attempt_id, load_checkpoint_by_id};
use crate::orm_provider_session::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::fencing::{coordinator_checkpoint_hash, persisted_state, validate_worker_id};
use crate::orm_runs::native_checkpoints;
use crate::persisted_state::ToolCallState;
use crate::persistence::{
    AiApprovalRecord, AiBudgetReservationRecord, AiNativeApprovalCandidateRecord,
    AiRunCheckpointRecord, AiRunRecord, AiToolCallRecord,
};
use crate::{AiOrmBackend, AiRunId, AiRunState, AiRunTerminalEvent};

/// Read-only validation result for one approved approval handoff.
pub(super) enum ApprovedHandoff {
    /// The exact wait graph is current and may be claimed.
    Proceed {
        call: Box<AiToolCallRecord>,
        run: Box<AiRunRecord>,
        parked_wait: bool,
    },
    /// The graph is repairable by other maintenance; leave it eligible.
    Skip,
    /// The approval can never be consumed; expire it with this safe reason.
    Expire(&'static str),
}

/// Validates that one approved row references a live, claimable wait graph.
pub(super) async fn validate_approved_handoff(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    approval: &AiApprovalRecord,
    now: OffsetDateTime,
) -> Result<ApprovedHandoff, OrmPublicError> {
    if approval.maximum_uses != 1
        || approval.consumed_uses != 0
        || approval.consumed_at.is_some()
        || approval.decided_at.is_none()
        || approval.approver_subject.is_none()
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    let call = tx
        .find_by_id::<AiToolCallRecord>(&approval.tool_call_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let run = tx
        .find_by_id::<AiRunRecord>(&call.run_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    if approval.session_id == run.session_id
        && call.approval_id == Some(approval.id)
        && AiRunState::from_persisted(&run.state).is_some_and(|state| {
            state != AiRunState::WaitingApproval
                && AiRunTerminalEvent::from_run_state(state).is_some()
        })
    {
        // The run left its wait (for example the wait
        // reconciler closed it) while the approval stayed
        // open. The approval can never be consumed.
        return Ok(ApprovedHandoff::Expire("approval_run_closed"));
    }
    if approval.session_id != run.session_id
        || call.approval_id != Some(approval.id)
        || call.state != ToolCallState::WaitingApproval.as_str()
        || call.completed_at.is_some()
        || call.protected_result.is_some()
        || call.risk == "read_only"
        || persisted_state(&run)? != AiRunState::WaitingApproval
        || run.lease_generation <= 0
        || call.lease_generation != run.lease_generation
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    let reference: PrincipalReference = serde_json::from_value(run.principal_reference.clone())
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    if crate::principal_projection::is_delegated_reference(&reference) {
        // A legacy run whose stored reference is delegated
        // or sessionless never resumes. Expire the approval
        // so it cannot be consumed; the approval-wait
        // reconciler then closes the run with the same
        // safe code, without resolving the reference.
        return Ok(ApprovedHandoff::Expire(
            crate::principal_projection::DELEGATED_REFERENCE_CODE,
        ));
    }
    let parked_checkpoint = if run.error_code.as_deref() == Some("approval_wait_parked") {
        let checkpoint_id = run
            .latest_checkpoint_id
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        Some(
            load_checkpoint_by_id(tx, checkpoint_id)
                .await?
                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?,
        )
    } else {
        None
    };
    let legacy_wait = run.attempt_id.is_some()
        && run
            .lease_owner
            .as_deref()
            .is_some_and(|owner| validate_worker_id(owner).is_ok())
        && run.lease_expires_at.is_some()
        && run.lease_heartbeat_at.is_some()
        && run.error_code.is_none()
        && parked_checkpoint.is_none();
    let parked_wait = run.attempt_id.is_none()
        && run.lease_owner.is_none()
        && run.lease_expires_at.is_none()
        && run.lease_heartbeat_at.is_none()
        && parked_checkpoint.is_some();
    if !legacy_wait && !parked_wait {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    if let Some(checkpoint) = parked_checkpoint.as_ref()
        && let Some(early) =
            validate_parked_claim_graph(tx, approval, &call, &run, checkpoint, now).await?
    {
        return Ok(early);
    }
    validate_native_claim_cohort(tx, approval, &call, &run, parked_wait).await?;
    Ok(ApprovedHandoff::Proceed {
        call: Box::new(call),
        run: Box::new(run),
        parked_wait,
    })
}

async fn validate_parked_claim_graph(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    approval: &AiApprovalRecord,
    call: &AiToolCallRecord,
    run: &AiRunRecord,
    checkpoint: &AiRunCheckpointRecord,
    now: OffsetDateTime,
) -> Result<Option<ApprovedHandoff>, OrmPublicError> {
    let protected_state = checkpoint
        .protected_state
        .as_ref()
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let reservation_id = checkpoint
        .budget_reservation_id
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let reservation = tx
        .find_by_id::<AiBudgetReservationRecord>(&reservation_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let expected_hash = coordinator_checkpoint_hash(
        AiRunId(run.id),
        checkpoint.attempt_id,
        checkpoint.lease_generation,
        checkpoint.id,
        &checkpoint.checkpoint_kind,
        &reservation.provider_kind,
        &reservation.provider_model,
        checkpoint.provider_response_id.as_deref(),
        reservation_id,
        protected_state,
    )
    .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let outcome = load_attempt_outcome_by_attempt_id(tx, checkpoint.attempt_id)
        .await?
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    if checkpoint.run_id != run.id
        || checkpoint.lease_generation != run.lease_generation
        || checkpoint.checkpoint_kind != "approval_wait_parked"
        || checkpoint.assistant_message_id.is_some()
        || checkpoint.provider_response_id != call.provider_response_id
        || checkpoint.budget_reservation_id != call.budget_reservation_id
        || checkpoint.checkpoint_hash != expected_hash
        || reservation.run_id != run.id
        || reservation.attempt_id != checkpoint.attempt_id
        || reservation.lease_generation != checkpoint.lease_generation
        || reservation.state != "committed"
        || outcome.run_id != run.id
        || outcome.attempt_id != checkpoint.attempt_id
        || outcome.lease_generation != checkpoint.lease_generation
        || outcome.final_state != AiRunState::WaitingApproval.as_str()
        || outcome.outcome_code != "approval_wait_parked"
        || outcome.provider_response_id != checkpoint.provider_response_id
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    let bindings = tx
        .query::<AiProviderSessionBindingRecord>()
        .filter(AiProviderSessionBindingRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(run.session_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if bindings.len() != 1 {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    let binding = &bindings[0];
    if binding.state != crate::AiProviderSessionState::ParkedWait.as_str()
        || binding.parked_wait_kind.as_deref() != Some("approval")
        || binding.parked_wait_id != Some(approval.id)
        || binding.claimed_run_id != Some(run.id)
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    if binding.parked_confirmed_at.is_none() {
        // Confirmation is repairable only while the
        // exact lease-free wait graph remains current.
        // Leave the approved row eligible so provider
        // maintenance can confirm that graph before a
        // fresh run attempt is claimed.
        return Ok(Some(ApprovedHandoff::Skip));
    }
    if binding.parked_checkpoint_id != Some(checkpoint.id)
        || binding.parked_checkpoint_fingerprint.as_deref()
            != Some(checkpoint.checkpoint_hash.as_str())
        || binding
            .parked_expires_at
            .is_none_or(|expires_at| expires_at <= now.unix_timestamp())
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(None)
}

async fn validate_native_claim_cohort(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    approval: &AiApprovalRecord,
    call: &AiToolCallRecord,
    run: &AiRunRecord,
    parked_wait: bool,
) -> Result<(), OrmPublicError> {
    if let Some(candidate) = tx
        .find_by_id::<AiNativeApprovalCandidateRecord>(&call.id)
        .await
        .map_err(OrmPublicError::from)?
    {
        if !parked_wait
            || candidate.final_approval_id != Some(approval.id)
            || candidate.binding_hash != approval.binding_hash
            || candidate.preview_hash != approval.action_preview_hash
        {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        let reservation = tx
            .find_by_id::<AiBudgetReservationRecord>(
                &call
                    .budget_reservation_id
                    .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?,
            )
            .await
            .map_err(OrmPublicError::from)?
            .ok_or_else(OrmPublicError::not_found)?;
        let source = native_checkpoints::source(
            tx,
            &candidate,
            &reservation,
            call.provider_response_id.as_deref(),
        )
        .await?;
        if source.lease_generation != run.lease_generation
            || source.run_id != run.id
            || reservation.session_id != run.session_id
        {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        native_checkpoints::cohort(
            tx,
            native_checkpoints::NativeTurn {
                run_id: run.id,
                attempt_id: source.attempt_id,
                generation: source.lease_generation,
                response_id: source
                    .provider_response_id
                    .as_deref()
                    .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?,
                budget: &reservation,
            },
            &candidate,
            native_checkpoints::PendingPhase::Waiting,
            None,
        )
        .await?;
    }
    Ok(())
}
