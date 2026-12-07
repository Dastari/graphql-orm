//! Terminal dependent cleanup, quarantine, and committed-row dispatch evidence predicates.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use uuid::Uuid;

use super::fencing::exact_state;
use crate::orm_provider_session::AiProviderSessionBindingRecord;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persisted_state::ToolCallState;
use crate::persistence::*;
use crate::{AiOrmBackend, AiRunState};

/// Closes everything that only a live run may still use, in the caller's
/// transaction: every unconsumed approval, and a provider session parked on
/// the run's wait.
///
/// Every terminal run transition calls this through
/// [`append_terminal_run_event`]; cancellation and the quarantine paths, which
/// write no terminal event, call it directly.
pub(crate) async fn close_run_dependents(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
) -> Result<(), OrmPublicError> {
    expire_open_approvals_of_run(tx, run.id).await?;
    crate::orm_support::heap_future(|| close_parked_provider_session_of_run(tx, run)).await
}

/// Moves a provider session parked on `run`'s wait to exact-reference cleanup
/// because the run closed.
///
/// Without this, cleanup could learn that the run closed only by reading the
/// run of every parked binding, which no bounded SQL predicate can express.
/// The binding now reaches the ordinary `cleanup_required` scan bucket in the
/// same transaction that closes the run.
async fn close_parked_provider_session_of_run(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
) -> Result<(), OrmPublicError> {
    const REASON: &str = "provider_session_parked_wait_closed";
    let bindings = crate::orm_support::heap_future(|| {
        tx.query::<AiProviderSessionBindingRecord>()
            .filter(
                crate::orm_provider_session::AiProviderSessionBindingRecordWhereInput {
                    session_id: Some(UuidFilter {
                        eq: Some(run.session_id),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .internal_limit(2)
            .fetch_all()
    })
    .await
    .map_err(OrmPublicError::from)?;
    for binding in bindings {
        if binding.state != crate::AiProviderSessionState::ParkedWait.as_str()
            || binding.claimed_run_id != Some(run.id)
        {
            continue;
        }
        let outcome = crate::orm_support::heap_future(|| {
            tx.compare_and_swap::<AiProviderSessionBindingRecord>(
                &binding.id,
                binding.row_version,
                crate::orm_provider_session::AiProviderSessionBindingRecordWhereInput {
                    state: Some(StringFilter {
                        eq: Some(
                            crate::AiProviderSessionState::ParkedWait
                                .as_str()
                                .to_owned(),
                        ),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                crate::orm_provider_session::UpdateAiProviderSessionBindingRecordInput {
                    state: Some(
                        crate::AiProviderSessionState::CleanupRequired
                            .as_str()
                            .to_owned(),
                    ),
                    last_run_id: Some(Some(run.id)),
                    claimed_run_id: Some(None),
                    claimed_attempt_id: Some(None),
                    claimed_run_lease_generation: Some(None),
                    claim_owner: Some(None),
                    claim_expires_at: Some(None),
                    cleanup_owner: Some(None),
                    cleanup_lease_expires_at: Some(None),
                    cleanup_next_attempt_at: Some(Some(0)),
                    cleanup_reason_code: Some(Some(REASON.to_owned())),
                    ..Default::default()
                },
            )
        })
        .await
        .map_err(OrmPublicError::from)?;
        if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        crate::orm_support::heap_future(|| {
            tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                actor_principal_kind: "system".to_owned(),
                actor_subject: "provider-session-lifecycle".to_owned(),
                action: "ai.provider_session.cleanup_required".to_owned(),
                resource_kind: "ai_provider_session".to_owned(),
                resource_reference: binding.id.to_string(),
                outcome: "allowed".to_owned(),
                reason_code: REASON.to_owned(),
                correlation_id: binding.id.to_string(),
                causation_id: Some(run.id.to_string()),
                policy_version: None,
            })
        })
        .await
        .map_err(OrmPublicError::from)?;
    }
    Ok(())
}

/// Expires every unconsumed (`pending`, `approved` or `resume_claimed`)
/// approval of a run that is closing for good, in the caller's transaction.
///
/// `resume_claimed` is included: an approved handoff whose worker dies before
/// consumption is closed by lease recovery, and the approval must not stay
/// claimable state forever.
///
/// Every terminal run transition calls this through
/// [`append_terminal_run_event`], and cancellation calls it directly, so no
/// exit from `WaitingApproval` can leave an approval that a later decision or
/// approved claim would act on.
pub(crate) async fn expire_open_approvals_of_run(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run_id: Uuid,
) -> Result<(), OrmPublicError> {
    const MAXIMUM_CALLS: usize = 4_096;
    let calls = tx
        .query::<AiToolCallRecord>()
        .filter(AiToolCallRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(run_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(MAXIMUM_CALLS as i64 + 1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if calls.len() > MAXIMUM_CALLS {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    for call in calls {
        let Some(approval_id) = call.approval_id else {
            continue;
        };
        let Some(approval) = tx
            .find_by_id::<AiApprovalRecord>(&approval_id)
            .await
            .map_err(OrmPublicError::from)?
        else {
            continue;
        };
        if approval.tool_call_id != call.id
            || approval.consumed_uses != 0
            || approval.consumed_at.is_some()
            || !matches!(
                approval.state.as_str(),
                "pending" | "approved" | "resume_claimed"
            )
        {
            continue;
        }
        let expired = tx
            .compare_and_swap::<AiApprovalRecord>(
                &approval.id,
                approval.row_version,
                AiApprovalRecordWhereInput {
                    state: Some(StringFilter {
                        eq: Some(approval.state.clone()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                UpdateAiApprovalRecordInput {
                    state: Some("expired".to_owned()),
                    ..Default::default()
                },
            )
            .await
            .map_err(OrmPublicError::from)?;
        if !matches!(expired, ConditionalUpdateOutcome::Updated(_)) {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
    }
    Ok(())
}

/// Expires an approved approval that can never be handed off and audits it.
pub(super) async fn expire_unclaimable_approval(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    approval: &AiApprovalRecord,
    worker_id: &str,
    reason_code: &str,
) -> Result<(), OrmPublicError> {
    let expired = tx
        .compare_and_swap::<AiApprovalRecord>(
            &approval.id,
            approval.row_version,
            AiApprovalRecordWhereInput {
                state: Some(StringFilter {
                    eq: Some("approved".to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            UpdateAiApprovalRecordInput {
                state: Some("expired".to_owned()),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(expired, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "ai_worker".to_owned(),
        actor_subject: worker_id.to_owned(),
        action: "ai.approval.expired".to_owned(),
        resource_kind: "ai_approval".to_owned(),
        resource_reference: approval.id.to_string(),
        outcome: "denied".to_owned(),
        reason_code: reason_code.to_owned(),
        correlation_id: approval.id.to_string(),
        causation_id: Some(approval.tool_call_id.to_string()),
        policy_version: Some(approval.policy_version.clone()),
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(())
}

/// Closes a queued or retry-scheduled run whose durable claim state is
/// malformed, so it cannot block the bounded claim window.
pub(super) async fn quarantine_unclaimable_run(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    current: &AiRunRecord,
    worker_id: &str,
    now: i64,
) -> Result<(), OrmPublicError> {
    const CODE: &str = "claim_state_invalid";
    let update = tx
        .compare_and_swap::<AiRunRecord>(
            &current.id,
            current.row_version,
            exact_state(&current.state),
            UpdateAiRunRecordInput {
                recovery_examined_at: (current.recovery_examined_at != 0).then_some(0),
                state: Some(AiRunState::RecoveryRequired.as_str().to_owned()),
                attempt_id: Some(None),
                lease_owner: Some(None),
                lease_expires_at: Some(None),
                lease_heartbeat_at: Some(None),
                next_attempt_at: Some(None),
                error_code: Some(Some(CODE.to_owned())),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(update, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    close_run_dependents(tx, current).await?;
    // Reconcile per-principal triage state when the owning session row is still
    // present so a deferred `PendingTurnEnd` settle or settled marker never
    // stays stuck behind a quarantined run.
    if let Some(session) = tx
        .find_by_id::<AiSessionRecord>(&current.session_id)
        .await
        .map_err(OrmPublicError::from)?
    {
        crate::orm_support::heap_future(|| {
            crate::orm_session_triage::on_run_terminal(
                tx,
                &session,
                current.id,
                AiRunState::RecoveryRequired,
                now,
            )
        })
        .await?;
    }
    // No terminal event or attempt outcome is written: both validate the very
    // linkage that is malformed here. The audit row and the run state are the
    // durable record; clients observe the state on their next read.
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "ai_worker".to_owned(),
        actor_subject: worker_id.to_owned(),
        action: "ai.run.claim_quarantined".to_owned(),
        resource_kind: "ai_run".to_owned(),
        resource_reference: current.id.to_string(),
        outcome: "denied".to_owned(),
        reason_code: CODE.to_owned(),
        correlation_id: current.id.to_string(),
        causation_id: None,
        policy_version: None,
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(())
}

pub(crate) async fn abandon_native_approval_candidates(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run_id: Uuid,
    final_state: AiRunState,
    now: i64,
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
    if candidates.len() > 1 || (!candidates.is_empty() && final_state == AiRunState::Completed) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    for candidate in candidates {
        let call = tx
            .find_by_id::<AiToolCallRecord>(&candidate.id)
            .await
            .map_err(OrmPublicError::from)?
            .ok_or_else(OrmPublicError::not_found)?;
        let step = tx
            .find_by_id::<AiRunStepRecord>(&candidate.id)
            .await
            .map_err(OrmPublicError::from)?
            .ok_or_else(OrmPublicError::not_found)?;
        if call.run_id != run_id
            || step.run_id != run_id
            || call.lease_generation != candidate.lease_generation
            || step.lease_generation != candidate.lease_generation
            || call.state != "approval_prepared"
            || step.state != "approval_prepared"
            || call.approval_id.is_some()
            || candidate.final_approval_id.is_some()
        {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        if !matches!(
            tx.compare_and_swap::<AiToolCallRecord>(
                &call.id,
                call.row_version,
                AiToolCallRecordWhereInput::default(),
                UpdateAiToolCallRecordInput {
                    state: Some("cancelled".to_owned()),
                    authorization_code: Some(Some("native_approval_abandoned".to_owned())),
                    completed_at: Some(Some(now)),
                    ..Default::default()
                }
            )
            .await
            .map_err(OrmPublicError::from)?,
            ConditionalUpdateOutcome::Updated(_)
        ) || !matches!(
            tx.compare_and_swap::<AiRunStepRecord>(
                &step.id,
                step.row_version,
                AiRunStepRecordWhereInput::default(),
                UpdateAiRunStepRecordInput {
                    state: Some("cancelled".to_owned()),
                    finished_at: Some(Some(now)),
                    error_code: Some(Some("native_approval_abandoned".to_owned())),
                    ..Default::default()
                }
            )
            .await
            .map_err(OrmPublicError::from)?,
            ConditionalUpdateOutcome::Updated(_)
        ) || !matches!(
            tx.compare_and_swap::<AiNativeApprovalCandidateRecord>(
                &candidate.id,
                candidate.row_version,
                AiNativeApprovalCandidateRecordWhereInput::default(),
                UpdateAiNativeApprovalCandidateRecordInput {
                    state: Some("abandoned".to_owned()),
                    ..Default::default()
                }
            )
            .await
            .map_err(OrmPublicError::from)?,
            ConditionalUpdateOutcome::Updated(_)
        ) {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
    }
    Ok(())
}

/// Returns whether one run already produced a durable assistant message.
///
/// This is the only evidence allowed to decide "already answered". It reads
/// committed rows in the caller's transaction and never consults worker state,
/// elapsed time, or a provider report.
pub(crate) async fn run_produced_assistant_output(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
    run_id: Uuid,
) -> Result<bool, OrmPublicError> {
    let rows = tx
        .query::<AiMessageRecord>()
        .filter(AiMessageRecordWhereInput {
            // Scoped by session first so the read stays inside one
            // conversation's indexed keyset rather than scanning globally.
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            run_id: Some(UuidFilter {
                eq: Some(run_id),
                ..Default::default()
            }),
            message_role: Some(StringFilter {
                eq: Some("assistant".to_owned()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    Ok(!rows.is_empty())
}

/// Returns whether committed budget rows leave any provider dispatch possible.
///
/// Absence is proof-bearing only when no reservation exists or every exact-run
/// reservation is durably `released`/`expired`. Any other value, including a
/// malformed future state, remains fail-closed as possible dispatch.
pub(crate) async fn run_provider_dispatch_possible(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run_id: Uuid,
) -> Result<bool, OrmPublicError> {
    let rows = tx
        .query::<AiBudgetReservationRecord>()
        .filter(AiBudgetReservationRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(run_id),
                ..Default::default()
            }),
            state: Some(StringFilter {
                not_in: Some(vec![
                    crate::AiBudgetReservationState::Released
                        .as_str()
                        .to_owned(),
                    crate::AiBudgetReservationState::Expired.as_str().to_owned(),
                ]),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    Ok(!rows.is_empty())
}

/// Returns whether committed tool-call rows leave a consequential
/// (non-read-only) application tool effect possible for this run.
///
/// Absence is proof-bearing only for calls that never reached execution: a
/// call still awaiting native preparation or approval, a control-blocked call,
/// or a call cancelled while waiting for an approval that was never consumed.
/// Cancellation records an executing or source-retained call as `cancelled`
/// without approval consumption evidence, so such a call stays possible, as
/// does any unknown state or an unbounded call set.
pub(crate) async fn run_consequential_tool_dispatch_possible(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run_id: Uuid,
) -> Result<bool, OrmPublicError> {
    const MAXIMUM_CALLS: usize = 4_096;
    let calls = tx
        .query::<AiToolCallRecord>()
        .filter(AiToolCallRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(run_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(MAXIMUM_CALLS as i64 + 1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if calls.len() > MAXIMUM_CALLS {
        return Ok(true);
    }
    for call in calls.iter().filter(|call| call.risk != "read_only") {
        let never_dispatched = match ToolCallState::from_persisted(&call.state) {
            Some(
                ToolCallState::ControlBlocked
                | ToolCallState::ApprovalPrepared
                | ToolCallState::WaitingApproval,
            ) => true,
            Some(ToolCallState::Cancelled) => match call.approval_id {
                Some(approval_id) => tx
                    .find_by_id::<AiApprovalRecord>(&approval_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .is_some_and(|approval| {
                        approval.tool_call_id == call.id
                            && approval.consumed_uses == 0
                            && approval.consumed_at.is_none()
                            && approval.state != "consumed"
                    }),
                None => false,
            },
            _ => false,
        };
        if !never_dispatched {
            return Ok(true);
        }
    }
    Ok(false)
}
