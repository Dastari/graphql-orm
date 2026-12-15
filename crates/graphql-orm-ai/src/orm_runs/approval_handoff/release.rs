//! Return of a claimed approval that its worker never used.
//!
//! A claim takes the approval, the run and the staged call, but it uses nothing:
//! [`OrmAiRunService::consume_approval`](crate::orm_runs::OrmAiRunService) takes
//! the approval and starts the call in one transaction, which also moves the run
//! out of [`AiRunState::WaitingTool`]. So a claim whose lease ran out in that
//! state can be given back without repeating anything.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use time::OffsetDateTime;

use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::recovery::recovery_state_invalid;
use crate::orm_runs::{AiRunLease, append_attempt_outcome, exact_state, missing_linked_row};
use crate::persisted_state::ToolCallState;
use crate::persistence::{
    AiApprovalRecord, AiApprovalRecordWhereInput, AiAuditEventRecord, AiRunAttemptOutcomeRecord,
    AiRunAttemptOutcomeRecordWhereInput, AiRunCheckpointRecord, AiRunCheckpointRecordWhereInput,
    AiRunRecord, AiRunStepRecord, AiRunStepRecordWhereInput, AiToolCallRecord,
    AiToolCallRecordWhereInput, CreateAiAuditEventRecordInput, UpdateAiApprovalRecordInput,
    UpdateAiRunRecordInput, UpdateAiRunStepRecordInput, UpdateAiToolCallRecordInput,
};
use crate::{AiOrmBackend, AiRunState};

/// `AiRunRecord::error_code` of a run whose approved wait a worker claimed. The
/// use of the approval clears it.
pub(in crate::orm_runs) const APPROVAL_CLAIMED_CODE: &str = "approval_resume_claimed";

/// Outcome of an attempt that claimed an approval and lapsed without using it.
pub(in crate::orm_runs) const APPROVAL_CLAIM_RELEASED_CODE: &str = "approval_claim_released";

const PARKED_WAIT: &str = "approval_wait_parked";
const MAXIMUM_ROWS: i64 = 4_097;

/// Whether `run` holds a claimed approval that was not used.
pub(in crate::orm_runs) fn holds_unused_approval_claim(run: &AiRunRecord) -> bool {
    run.state == AiRunState::WaitingTool.as_str()
        && run.error_code.as_deref() == Some(APPROVAL_CLAIMED_CODE)
}

/// What became of a lapsed claim.
pub(in crate::orm_runs) enum LapsedApprovalClaim {
    /// The run waits for its approval again.
    Released,
    /// Nothing was written: the run used up its retries and has to close.
    RetriesExhausted,
}

/// Returns a lapsed, unused approval claim to the wait it was taken from, in the
/// caller's transaction.
///
/// The caller has read `run` in this transaction, found its lease expired, and
/// holds `lease` as its proof. The approval becomes claimable again and one
/// retry of the run is used. An approval that expired in the meantime is left to
/// the approval-wait reconciler, which closes the run and tells its owner; that
/// costs no retry. A claimed approval cannot be revoked, so a revoked one is
/// accepted here only as evidence that the claim ended.
///
/// A wait without a parked provider session keeps its attempt and generation, as
/// its claim does. A parked wait is free of a lease again, and its staged call
/// and step return to the generation that requested the approval. The run keeps
/// its own higher generation, so no two claims share one. Every write needs the
/// row version that the former worker does not hold, so that worker can no
/// longer use the approval.
pub(in crate::orm_runs) async fn release_lapsed_approval_claim(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
    lease: &AiRunLease,
    now: OffsetDateTime,
    maximum_run_retries: u32,
    filtering_excluded: bool,
) -> Result<LapsedApprovalClaim, OrmPublicError> {
    let missing = || missing_linked_row(filtering_excluded);
    let checkpoint_id = run
        .latest_checkpoint_id
        .ok_or_else(recovery_state_invalid)?;
    let checkpoint = tx
        .query::<AiRunCheckpointRecord>()
        .filter(AiRunCheckpointRecordWhereInput {
            id: Some(UuidFilter {
                eq: Some(checkpoint_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_one()
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(missing)?;
    let parked = checkpoint.checkpoint_kind == PARKED_WAIT;
    let linked = if parked {
        checkpoint.lease_generation < run.lease_generation
            && checkpoint.attempt_id != lease.attempt_id
    } else {
        checkpoint.lease_generation == run.lease_generation
            && checkpoint.attempt_id == lease.attempt_id
    };
    if checkpoint.run_id != run.id || !linked {
        return Err(recovery_state_invalid());
    }
    let mut calls = tx
        .query::<AiToolCallRecord>()
        .filter(AiToolCallRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(run.id),
                ..Default::default()
            }),
            state: Some(StringFilter {
                eq: Some(ToolCallState::WaitingApproval.as_str().to_owned()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if calls.len() > 1 {
        return Err(recovery_state_invalid());
    }
    let call = calls.pop().ok_or_else(missing)?;
    let approval_id = call.approval_id.ok_or_else(recovery_state_invalid)?;
    let approval = tx
        .find_by_id::<AiApprovalRecord>(&approval_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(missing)?;
    let claimed = match approval.state.as_str() {
        "resume_claimed" => true,
        "revoked" | "expired" => false,
        _ => return Err(recovery_state_invalid()),
    };
    if call.lease_generation != run.lease_generation
        || call.completed_at.is_some()
        || call.protected_result.is_some()
        || call.provider_response_id != checkpoint.provider_response_id
        || call.budget_reservation_id != checkpoint.budget_reservation_id
        || approval.tool_call_id != call.id
        || approval.session_id != run.session_id
        || approval.maximum_uses != 1
        || approval.consumed_uses != 0
        || approval.consumed_at.is_some()
    {
        return Err(recovery_state_invalid());
    }
    let step = if parked {
        let step = tx
            .find_by_id::<AiRunStepRecord>(&call.id)
            .await
            .map_err(OrmPublicError::from)?
            .ok_or_else(missing)?;
        if step.run_id != run.id
            || step.lease_generation != run.lease_generation
            || step.state != "running"
            || step.finished_at.is_some()
        {
            return Err(recovery_state_invalid());
        }
        Some(step)
    } else {
        None
    };
    // Everything is read and checked by now. A later error ends the transaction.
    let usable = claimed && approval.expires_at > now.unix_timestamp();
    if usable && run.retry_count >= i64::from(maximum_run_retries) {
        return Ok(LapsedApprovalClaim::RetriesExhausted);
    }
    if claimed {
        let released = crate::orm_support::heap_future(|| {
            tx.compare_and_swap::<AiApprovalRecord>(
                &approval.id,
                approval.row_version,
                AiApprovalRecordWhereInput {
                    state: Some(StringFilter {
                        eq: Some("resume_claimed".to_owned()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                UpdateAiApprovalRecordInput {
                    state: Some("approved".to_owned()),
                    ..Default::default()
                },
            )
        })
        .await
        .map_err(OrmPublicError::from)?;
        require_updated(&released)?;
    }
    if let Some(step) = &step {
        let call_update = crate::orm_support::heap_future(|| {
            tx.compare_and_swap::<AiToolCallRecord>(
                &call.id,
                call.row_version,
                AiToolCallRecordWhereInput::default(),
                UpdateAiToolCallRecordInput {
                    lease_generation: Some(checkpoint.lease_generation),
                    ..Default::default()
                },
            )
        })
        .await
        .map_err(OrmPublicError::from)?;
        require_updated(&call_update)?;
        let step_update = crate::orm_support::heap_future(|| {
            tx.compare_and_swap::<AiRunStepRecord>(
                &step.id,
                step.row_version,
                AiRunStepRecordWhereInput::default(),
                UpdateAiRunStepRecordInput {
                    lease_generation: Some(checkpoint.lease_generation),
                    ..Default::default()
                },
            )
        })
        .await
        .map_err(OrmPublicError::from)?;
        require_updated(&step_update)?;
        crate::orm_support::heap_future(|| {
            append_attempt_outcome(
                tx,
                lease,
                AiRunState::WaitingApproval,
                APPROVAL_CLAIM_RELEASED_CODE.to_owned(),
                None,
                now,
            )
        })
        .await?;
    }
    let released = crate::orm_support::heap_future(|| {
        tx.compare_and_swap::<AiRunRecord>(
            &run.id,
            run.row_version,
            exact_state(AiRunState::WaitingTool.as_str()),
            UpdateAiRunRecordInput {
                recovery_examined_at: (run.recovery_examined_at != 0).then_some(0),
                state: Some(AiRunState::WaitingApproval.as_str().to_owned()),
                retry_count: usable.then_some(run.retry_count.saturating_add(1)),
                next_attempt_at: Some(None),
                attempt_id: parked.then_some(None),
                lease_owner: parked.then_some(None),
                lease_expires_at: parked.then_some(None),
                lease_heartbeat_at: parked.then_some(None),
                error_code: Some(parked.then(|| PARKED_WAIT.to_owned())),
                ..Default::default()
            },
        )
    })
    .await
    .map_err(OrmPublicError::from)?;
    require_updated(&released)?;
    crate::orm_support::heap_future(|| {
        tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
            actor_principal_kind: "system".to_owned(),
            actor_subject: "run-lease-recovery".to_owned(),
            action: "ai.run.approval_claim_released".to_owned(),
            resource_kind: "ai_run".to_owned(),
            resource_reference: run.id.to_string(),
            outcome: "allowed".to_owned(),
            reason_code: "approval_claim_lease_expired".to_owned(),
            correlation_id: approval.id.to_string(),
            causation_id: Some(call.id.to_string()),
            policy_version: Some(approval.policy_version.clone()),
        })
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(LapsedApprovalClaim::Released)
}

/// Whether the latest attempt of a parked `run` gave its claim back, which is
/// the only way the generation of a waiting run can pass the generation of its
/// parked checkpoint.
pub(in crate::orm_runs) async fn latest_claim_was_released(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
) -> Result<bool, OrmPublicError> {
    let outcomes = tx
        .query::<AiRunAttemptOutcomeRecord>()
        .filter(AiRunAttemptOutcomeRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(run.id),
                ..Default::default()
            }),
            final_state: Some(StringFilter {
                eq: Some(AiRunState::WaitingApproval.as_str().to_owned()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(MAXIMUM_ROWS)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    Ok(outcomes.iter().any(|outcome| {
        outcome.lease_generation == run.lease_generation
            && outcome.outcome_code == APPROVAL_CLAIM_RELEASED_CODE
    }))
}

fn require_updated<T>(outcome: &ConditionalUpdateOutcome<T>) -> Result<(), OrmPublicError> {
    if matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
        Ok(())
    } else {
        Err(OrmPublicError::new(OrmErrorCode::Conflict))
    }
}
