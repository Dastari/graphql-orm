//! Transactional cancellation helpers for active run dependents and attempt outcomes.

use std::collections::HashSet;

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use uuid::Uuid;

use crate::AiOrmBackend;
use crate::AiRunState;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persisted_state::ToolCallState;
use crate::persistence::{
    AiApprovalRecord, AiApprovalRecordWhereInput, AiNativeApprovalCandidateRecord,
    AiNativeApprovalCandidateRecordWhereInput, AiProviderBackgroundSubmissionRecord,
    AiProviderBackgroundSubmissionRecordWhereInput, AiRunAttemptOutcomeRecord, AiRunAttemptRecord,
    AiRunAttemptRecordWhereInput, AiRunRecord, AiRunStepRecord, AiRunStepRecordWhereInput,
    AiSubscriptionWaitAdoptionRecord, AiSubscriptionWaitAdoptionRecordWhereInput,
    AiSubscriptionWaiterRecord, AiSubscriptionWaiterRecordWhereInput, AiToolCallRecord,
    AiToolCallRecordWhereInput, CreateAiRunAttemptOutcomeRecordInput, UpdateAiApprovalRecordInput,
    UpdateAiNativeApprovalCandidateRecordInput, UpdateAiProviderBackgroundSubmissionRecordInput,
    UpdateAiRunStepRecordInput, UpdateAiSubscriptionWaitAdoptionRecordInput,
    UpdateAiSubscriptionWaiterRecordInput, UpdateAiToolCallRecordInput,
};

pub(super) struct MissingLinkedRow {
    pub(super) resource_kind: &'static str,
    pub(super) resource_reference: Uuid,
    pub(super) reason_code: &'static str,
}

const OPEN_TOOL_STATES: [ToolCallState; 5] = [
    ToolCallState::ApprovalPrepared,
    ToolCallState::Executing,
    ToolCallState::SourceRetained,
    ToolCallState::WaitingApproval,
    ToolCallState::WaitingSubscription,
];

fn open_tool_state_filter() -> StringFilter {
    StringFilter {
        in_list: Some(
            OPEN_TOOL_STATES
                .iter()
                .map(|state| state.as_str().to_owned())
                .collect(),
        ),
        ..Default::default()
    }
}

async fn revoke_approval_if_open(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    approval: &AiApprovalRecord,
    now: i64,
) -> Result<(), OrmPublicError> {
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
    Ok(())
}

async fn abandon_native_approval_candidates_for_cancellation(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run_id: Uuid,
    now: i64,
    missing_rows: &mut Vec<MissingLinkedRow>,
    handled_call_ids: &mut HashSet<Uuid>,
) -> Result<(), OrmPublicError> {
    let candidates = tx
        .query::<AiNativeApprovalCandidateRecord>()
        .filter(AiNativeApprovalCandidateRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(run_id),
                ..Default::default()
            }),
            state: Some(StringFilter {
                eq: Some("prepared".to_owned()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if candidates.len() > 1 {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    for candidate in candidates {
        if candidate.final_approval_id.is_some() {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        handled_call_ids.insert(candidate.id);
        if let Some(call) =
            crate::orm_support::heap_future(|| tx.find_by_id::<AiToolCallRecord>(&candidate.id))
                .await
                .map_err(OrmPublicError::from)?
        {
            if call.run_id != run_id
                || call.lease_generation != candidate.lease_generation
                || call.state != "approval_prepared"
                || call.approval_id.is_some()
            {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            }
            crate::orm_runs::close_tool_call_record(
                tx,
                &call,
                "cancelled",
                "native_approval_abandoned",
                now,
            )
            .await?;
        } else {
            missing_rows.push(MissingLinkedRow {
                resource_kind: "ai_tool_call",
                resource_reference: candidate.id,
                reason_code: "owner_cancelled_tool_call_missing",
            });
        }
        if let Some(step) =
            crate::orm_support::heap_future(|| tx.find_by_id::<AiRunStepRecord>(&candidate.id))
                .await
                .map_err(OrmPublicError::from)?
        {
            if step.run_id != run_id
                || step.lease_generation != candidate.lease_generation
                || step.state != "approval_prepared"
            {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            }
            crate::orm_runs::close_run_step_record(
                tx,
                &step,
                "cancelled",
                Some(now),
                Some("native_approval_abandoned"),
            )
            .await?;
        } else {
            missing_rows.push(MissingLinkedRow {
                resource_kind: "ai_run_step",
                resource_reference: candidate.id,
                reason_code: "owner_cancelled_run_step_missing",
            });
        }
        if !matches!(
            crate::orm_support::heap_future(|| tx
                .compare_and_swap::<AiNativeApprovalCandidateRecord>(
                    &candidate.id,
                    candidate.row_version,
                    AiNativeApprovalCandidateRecordWhereInput::default(),
                    UpdateAiNativeApprovalCandidateRecordInput {
                        state: Some("abandoned".to_owned()),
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
    Ok(())
}

pub(super) async fn cancel_active_tool_calls(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
    state: AiRunState,
    maximum: usize,
    now: i64,
    missing_rows: &mut Vec<MissingLinkedRow>,
) -> Result<(), OrmPublicError> {
    let mut handled_call_ids = HashSet::new();
    abandon_native_approval_candidates_for_cancellation(
        tx,
        run.id,
        now,
        missing_rows,
        &mut handled_call_ids,
    )
    .await?;
    let calls = tx
        .query::<AiToolCallRecord>()
        .filter(AiToolCallRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(run.id),
                ..Default::default()
            }),
            state: Some(open_tool_state_filter()),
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
    handled_call_ids.reserve(calls.len());
    for call in calls {
        handled_call_ids.insert(call.id);
        let candidate_missing = if call.state == ToolCallState::ApprovalPrepared.as_str() {
            let candidate = crate::orm_support::heap_future(|| {
                tx.find_by_id::<AiNativeApprovalCandidateRecord>(&call.id)
            })
            .await
            .map_err(OrmPublicError::from)?;
            if candidate.is_none() {
                missing_rows.push(MissingLinkedRow {
                    resource_kind: "ai_native_approval_candidate",
                    resource_reference: call.id,
                    reason_code: "owner_cancelled_native_approval_candidate_missing",
                });
                true
            } else {
                false
            }
        } else {
            false
        };
        let cancel_code = if candidate_missing {
            "native_approval_candidate_missing"
        } else {
            "run_cancelled"
        };
        if let Some(approval_id) = call.approval_id {
            if let Some(approval) =
                crate::orm_support::heap_future(|| tx.find_by_id::<AiApprovalRecord>(&approval_id))
                    .await
                    .map_err(OrmPublicError::from)?
            {
                revoke_approval_if_open(tx, &approval, now).await?;
            } else {
                missing_rows.push(MissingLinkedRow {
                    resource_kind: "ai_approval",
                    resource_reference: approval_id,
                    reason_code: "owner_cancelled_approval_missing",
                });
            }
        }
        if !matches!(
            crate::orm_support::heap_future(|| tx.compare_and_swap::<AiToolCallRecord>(
                &call.id,
                call.row_version,
                AiToolCallRecordWhereInput::default(),
                UpdateAiToolCallRecordInput {
                    state: Some("cancelled".to_owned()),
                    authorization_code: Some(Some(cancel_code.to_owned())),
                    completed_at: Some(Some(now)),
                    ..Default::default()
                },
            ))
            .await
            .map_err(OrmPublicError::from)?,
            ConditionalUpdateOutcome::Updated(_)
        ) {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        if let Some(step) =
            crate::orm_support::heap_future(|| tx.find_by_id::<AiRunStepRecord>(&call.id))
                .await
                .map_err(OrmPublicError::from)?
        {
            if step.run_id != run.id || step.lease_generation != call.lease_generation {
                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
            }
            if !matches!(
                crate::orm_support::heap_future(|| tx.compare_and_swap::<AiRunStepRecord>(
                    &step.id,
                    step.row_version,
                    AiRunStepRecordWhereInput::default(),
                    UpdateAiRunStepRecordInput {
                        state: Some("cancelled".to_owned()),
                        finished_at: Some(Some(now)),
                        error_code: Some(Some(cancel_code.to_owned())),
                        ..Default::default()
                    },
                ))
                .await
                .map_err(OrmPublicError::from)?,
                ConditionalUpdateOutcome::Updated(_)
            ) {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            }
        } else {
            missing_rows.push(MissingLinkedRow {
                resource_kind: "ai_run_step",
                resource_reference: call.id,
                reason_code: "owner_cancelled_run_step_missing",
            });
        }
    }
    // Close any open steps (and their readable approvals) whose tool call row
    // is missing or hidden.
    let remaining_steps = tx
        .query::<AiRunStepRecord>()
        .filter(AiRunStepRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(run.id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(4_097)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if remaining_steps.len() > 4_096 {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let mut found_orphan_step = false;
    for step in remaining_steps {
        if handled_call_ids.contains(&step.id)
            || !matches!(
                step.step_kind.as_str(),
                "application_tool" | "subscription_wait"
            )
            || step.finished_at.is_some()
            || !matches!(
                step.state.as_str(),
                "approval_prepared"
                    | "running"
                    | "executing"
                    | "source_retained"
                    | "waiting_approval"
                    | "waiting_subscription"
            )
        {
            continue;
        }
        found_orphan_step = true;
        missing_rows.push(MissingLinkedRow {
            resource_kind: "ai_tool_call",
            resource_reference: step.id,
            reason_code: "owner_cancelled_tool_call_missing",
        });
        if step.state == "approval_prepared"
            && crate::orm_support::heap_future(|| {
                tx.find_by_id::<AiNativeApprovalCandidateRecord>(&step.id)
            })
            .await
            .map_err(OrmPublicError::from)?
            .is_none()
        {
            missing_rows.push(MissingLinkedRow {
                resource_kind: "ai_native_approval_candidate",
                resource_reference: step.id,
                reason_code: "owner_cancelled_native_approval_candidate_missing",
            });
        }
        let approvals = tx
            .query::<AiApprovalRecord>()
            .filter(AiApprovalRecordWhereInput {
                session_id: Some(UuidFilter {
                    eq: Some(run.session_id),
                    ..Default::default()
                }),
                tool_call_id: Some(UuidFilter {
                    eq: Some(step.id),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(2)
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        for approval in approvals {
            revoke_approval_if_open(tx, &approval, now).await?;
        }
        if !matches!(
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
    if handled_call_ids.is_empty()
        && !found_orphan_step
        && matches!(
            state,
            AiRunState::WaitingApproval | AiRunState::WaitingTool | AiRunState::WaitingSubscription
        )
    {
        missing_rows.push(MissingLinkedRow {
            resource_kind: "ai_run",
            resource_reference: run.id,
            reason_code: "owner_cancelled_tool_call_missing",
        });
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
    missing_rows: &mut Vec<MissingLinkedRow>,
) -> Result<(), OrmPublicError> {
    let Some(attempt_id) = run.attempt_id else {
        return Ok(());
    };
    let Some(attempt) = tx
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
    else {
        missing_rows.push(MissingLinkedRow {
            resource_kind: "ai_run_attempt",
            resource_reference: attempt_id,
            reason_code: "owner_cancelled_attempt_missing",
        });
        return Ok(());
    };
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
