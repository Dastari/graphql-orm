//! Transactional cancellation helpers for active run dependents and attempt outcomes.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};

use crate::AiOrmBackend;
use crate::AiRunState;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persisted_state::ToolCallState;
use crate::persistence::{
    AiApprovalRecord, AiApprovalRecordWhereInput, AiProviderBackgroundSubmissionRecord,
    AiProviderBackgroundSubmissionRecordWhereInput, AiRunAttemptOutcomeRecord, AiRunAttemptRecord,
    AiRunAttemptRecordWhereInput, AiRunRecord, AiRunStepRecord, AiRunStepRecordWhereInput,
    AiSubscriptionWaitAdoptionRecord, AiSubscriptionWaitAdoptionRecordWhereInput,
    AiSubscriptionWaiterRecord, AiSubscriptionWaiterRecordWhereInput, AiToolCallRecord,
    AiToolCallRecordWhereInput, CreateAiRunAttemptOutcomeRecordInput, UpdateAiApprovalRecordInput,
    UpdateAiProviderBackgroundSubmissionRecordInput, UpdateAiRunStepRecordInput,
    UpdateAiSubscriptionWaitAdoptionRecordInput, UpdateAiSubscriptionWaiterRecordInput,
    UpdateAiToolCallRecordInput,
};

pub(super) async fn cancel_active_tool_calls(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
    maximum: usize,
    now: i64,
) -> Result<(), OrmPublicError> {
    crate::orm_runs::abandon_native_approval_candidates(tx, run.id, AiRunState::Cancelled, now)
        .await?;
    let calls = tx
        .query::<AiToolCallRecord>()
        .filter(AiToolCallRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(run.id),
                ..Default::default()
            }),
            state: Some(StringFilter {
                in_list: Some(vec![
                    ToolCallState::Executing.as_str().to_owned(),
                    ToolCallState::SourceRetained.as_str().to_owned(),
                    ToolCallState::WaitingApproval.as_str().to_owned(),
                    ToolCallState::WaitingSubscription.as_str().to_owned(),
                ]),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(
            i64::try_from(maximum + 1)
                .map_err(|_| OrmPublicError::new(OrmErrorCode::InvalidInput))?,
        )
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if calls.len() > maximum {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    for call in calls {
        if let Some(approval_id) = call.approval_id {
            let approval =
                crate::orm_support::heap_future(|| tx.find_by_id::<AiApprovalRecord>(&approval_id))
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
            if matches!(
                approval.state.as_str(),
                "pending" | "approved" | "resume_claimed"
            ) && !matches!(
                crate::orm_support::heap_future(|| tx.compare_and_swap::<AiApprovalRecord>(
                    &approval.id,
                    approval.row_version,
                    AiApprovalRecordWhereInput::default(),
                    UpdateAiApprovalRecordInput {
                        state: Some("revoked".to_owned()),
                        decided_at: Some(Some(now)),
                        ..Default::default()
                    },
                ))
                .await
                .map_err(OrmPublicError::from)?,
                ConditionalUpdateOutcome::Updated(_)
            ) {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            }
        }
        let step = crate::orm_support::heap_future(|| tx.find_by_id::<AiRunStepRecord>(&call.id))
            .await
            .map_err(OrmPublicError::from)?
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        if step.run_id != run.id || step.lease_generation != call.lease_generation {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
        if !matches!(
            crate::orm_support::heap_future(|| tx.compare_and_swap::<AiToolCallRecord>(
                &call.id,
                call.row_version,
                AiToolCallRecordWhereInput::default(),
                UpdateAiToolCallRecordInput {
                    state: Some("cancelled".to_owned()),
                    authorization_code: Some(Some("run_cancelled".to_owned())),
                    completed_at: Some(Some(now)),
                    ..Default::default()
                },
            ))
            .await
            .map_err(OrmPublicError::from)?,
            ConditionalUpdateOutcome::Updated(_)
        ) || !matches!(
            crate::orm_support::heap_future(|| tx.compare_and_swap::<AiRunStepRecord>(
                &step.id,
                step.row_version,
                AiRunStepRecordWhereInput::default(),
                UpdateAiRunStepRecordInput {
                    state: Some("cancelled".to_owned()),
                    finished_at: Some(Some(now)),
                    error_code: Some(Some("run_cancelled".to_owned())),
                    ..Default::default()
                },
            ))
            .await
            .map_err(OrmPublicError::from)?,
            ConditionalUpdateOutcome::Updated(_)
        ) {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
    }
    // Approvals of calls in any other state close too: no exit from a wait
    // may leave an approval that a later decision or claim would act on.
    crate::orm_support::heap_future(|| crate::orm_runs::close_run_dependents(tx, run)).await?;
    Ok(())
}

pub(super) async fn cancel_subscription_wait(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
) -> Result<(), OrmPublicError> {
    let waiters = tx
        .query::<AiSubscriptionWaiterRecord>()
        .filter(AiSubscriptionWaiterRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(run.id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if waiters.len() > 1 {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    let Some(waiter) = waiters.into_iter().next() else {
        return Ok(());
    };
    if matches!(waiter.state.as_str(), "waiting" | "claimed")
        && !matches!(
            tx.compare_and_swap::<AiSubscriptionWaiterRecord>(
                &waiter.id,
                waiter.row_version,
                AiSubscriptionWaiterRecordWhereInput::default(),
                UpdateAiSubscriptionWaiterRecordInput {
                    state: Some("cancelled".to_owned()),
                    claim_owner: Some(None),
                    claim_expires_at: Some(None),
                    ..Default::default()
                },
            )
            .await
            .map_err(OrmPublicError::from)?,
            ConditionalUpdateOutcome::Updated(_)
        )
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let adoptions = tx
        .query::<AiSubscriptionWaitAdoptionRecord>()
        .filter(AiSubscriptionWaitAdoptionRecordWhereInput {
            waiter_id: Some(UuidFilter {
                eq: Some(waiter.id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if adoptions.len() > 1 {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    if let Some(adoption) = adoptions.into_iter().next()
        && matches!(adoption.state.as_str(), "queued" | "claimed")
        && !matches!(
            tx.compare_and_swap::<AiSubscriptionWaitAdoptionRecord>(
                &adoption.id,
                adoption.row_version,
                AiSubscriptionWaitAdoptionRecordWhereInput::default(),
                UpdateAiSubscriptionWaitAdoptionRecordInput {
                    state: Some("cancelled".to_owned()),
                    ..Default::default()
                },
            )
            .await
            .map_err(OrmPublicError::from)?,
            ConditionalUpdateOutcome::Updated(_)
        )
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

pub(super) async fn cancel_background_submission(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
    now: i64,
) -> Result<(), OrmPublicError> {
    let submissions = tx
        .query::<AiProviderBackgroundSubmissionRecord>()
        .filter(AiProviderBackgroundSubmissionRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(run.id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if submissions.len() > 1 {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    if let Some(submission) = submissions.into_iter().next()
        && matches!(
            submission.state.as_str(),
            "prepared" | "waiting_provider" | "reconciling"
        )
        && !matches!(
            tx.compare_and_swap::<AiProviderBackgroundSubmissionRecord>(
                &submission.id,
                submission.row_version,
                AiProviderBackgroundSubmissionRecordWhereInput::default(),
                UpdateAiProviderBackgroundSubmissionRecordInput {
                    state: Some("cancelled".to_owned()),
                    safe_error_code: Some(Some("run_cancelled".to_owned())),
                    reconciliation_owner: Some(None),
                    reconciliation_lease_expires_at: Some(None),
                    reconciliation_next_attempt_at: Some(None),
                    reconciliation_examine_after: Some(0),
                    reconciled_at: Some(Some(now)),
                    ..Default::default()
                },
            )
            .await
            .map_err(OrmPublicError::from)?,
            ConditionalUpdateOutcome::Updated(_)
        )
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

pub(super) async fn append_cancelled_attempt_outcome(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
    now: i64,
) -> Result<(), OrmPublicError> {
    let Some(attempt_id) = run.attempt_id else {
        return Ok(());
    };
    let attempt = tx
        .query::<AiRunAttemptRecord>()
        .filter(AiRunAttemptRecordWhereInput {
            id: Some(UuidFilter {
                eq: Some(attempt_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_one()
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    if attempt.run_id != run.id || attempt.lease_generation != run.lease_generation {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    tx.insert::<AiRunAttemptOutcomeRecord>(CreateAiRunAttemptOutcomeRecordInput {
        attempt_id,
        run_id: run.id,
        lease_generation: run.lease_generation,
        worker_id: attempt.worker_id,
        final_state: AiRunState::Cancelled.as_str().to_owned(),
        outcome_code: "owner_cancelled".to_owned(),
        provider_response_id: None,
        finished_at: now,
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(())
}
