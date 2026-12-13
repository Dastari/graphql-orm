//! Closure of leftover open tool calls, steps, and approvals on closed runs: a
//! row that was hidden during run closure or owner cancellation and becomes
//! visible again during session retention (#1529, #1530), or a call that an
//! earlier version left open when its run retried or completed (#1559).

use std::collections::{HashMap, HashSet};

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use uuid::Uuid;

use super::super::context::PruneLimits;
use super::collect::CollectedToolPayloads;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{
    MissingToolStepPolicy, abandon_native_approval_candidates, close_open_tool_calls_of_run,
    expire_open_approvals_of_run,
};
use crate::orm_session_retention::support::{ToolPayloadRetentionMode, bounded_retention_rows};
use crate::orm_session_retention::validation::{
    approval_state_is_terminal, tool_call_state_is_terminal,
};
use crate::persisted_state::ToolCallState;
use crate::persistence::{
    AiApprovalRecord, AiApprovalRecordWhereInput, AiAuditEventRecord, AiRunStepRecord,
    AiRunStepRecordWhereInput, AiToolCallRecord, AiToolCallRecordWhereInput,
    CreateAiAuditEventRecordInput, UpdateAiApprovalRecordInput, UpdateAiRunStepRecordInput,
    UpdateAiToolCallRecordInput,
};
use crate::{AiOrmBackend, AiRunState};

const RETENTION_ACTOR_KIND: &str = "ai_session_retention";
const RETENTION_ACTOR_SUBJECT: &str = "session-retention";
const AUDIT_ACTION_LEFTOVER_CLOSED: &str = "ai.session_retention.leftover_row_closed";

fn is_leftover_open_call(call: &AiToolCallRecord) -> bool {
    call.completed_at.is_none()
        && matches!(
            ToolCallState::from_persisted(&call.state),
            Some(
                ToolCallState::Executing
                    | ToolCallState::SourceRetained
                    | ToolCallState::WaitingApproval
                    | ToolCallState::WaitingSubscription
            )
        )
}

fn is_leftover_open_approval(approval: &AiApprovalRecord) -> bool {
    !approval_state_is_terminal(&approval.state)
        && approval.consumed_uses == 0
        && approval.consumed_at.is_none()
        && matches!(
            approval.state.as_str(),
            "pending" | "approved" | "resume_claimed"
        )
}

/// Closes leftover open tool calls, steps, and approvals of closed runs in the
/// caller's retention transaction. A run that is not closed, or that a worker
/// still holds, keeps everything.
///
/// Returns `Ok(false)` when row filtering cannot be excluded and a linked row
/// is missing (or a bounded scan overflows), so retention waits without
/// modifying or half-purging the session until every linked row is visible.
pub(super) async fn reconcile_leftover_open_rows(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
    mode: ToolPayloadRetentionMode,
    limits: &PruneLimits,
    now: i64,
    filtering_excluded: bool,
    collected: &mut CollectedToolPayloads,
) -> Result<bool, OrmPublicError> {
    match mode {
        ToolPayloadRetentionMode::DeletingSession => {
            reconcile_deleting_session_leftovers(
                tx,
                session_id,
                limits,
                now,
                filtering_excluded,
                collected,
            )
            .await
        }
        ToolPayloadRetentionMode::ExpiredRaw => {
            reconcile_expired_raw_leftover_calls(tx, now, collected).await?;
            reconcile_expired_raw_leftover_steps(tx, now, collected).await?;
            Ok(true)
        }
    }
}

async fn reconcile_deleting_session_leftovers(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
    limits: &PruneLimits,
    now: i64,
    filtering_excluded: bool,
    collected: &mut CollectedToolPayloads,
) -> Result<bool, OrmPublicError> {
    if collected.run_ids.is_empty() {
        return Ok(true);
    }
    let maximum_steps = usize::try_from(limits.tool_call_limit)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let steps = bounded_retention_rows!(
        tx,
        AiRunStepRecord,
        AiRunStepRecordWhereInput {
            run_id: Some(UuidFilter {
                in_list: Some(collected.run_ids.clone()),
                ..Default::default()
            }),
            ..Default::default()
        },
        maximum_steps,
        limits.retention_query_page_size
    );
    if steps.overflowed {
        return Ok(false);
    }
    let mut tool_steps_by_id = HashMap::new();
    for step in steps.rows {
        if matches!(
            step.step_kind.as_str(),
            "application_tool" | "subscription_wait"
        ) {
            tool_steps_by_id.insert(step.id, step);
        }
    }
    let call_ids = collected
        .calls
        .iter()
        .map(|call| call.id)
        .collect::<HashSet<_>>();
    let approval_ids = collected
        .approvals
        .iter()
        .map(|approval| approval.id)
        .collect::<HashSet<_>>();

    // While row filtering cannot be excluded, never close or purge around a
    // missing linked row: it may only be hidden by a row policy or RLS.
    if !filtering_excluded {
        let missing_call_for_step = tool_steps_by_id
            .keys()
            .any(|step_id| !call_ids.contains(step_id));
        let missing_step_for_call = collected
            .calls
            .iter()
            .any(|call| !tool_steps_by_id.contains_key(&call.id));
        let missing_approval_for_call = collected.calls.iter().any(|call| {
            call.approval_id
                .is_some_and(|approval_id| !approval_ids.contains(&approval_id))
        });
        let missing_call_for_approval = collected
            .approvals
            .iter()
            .any(|approval| !call_ids.contains(&approval.tool_call_id));
        if missing_call_for_step
            || missing_step_for_call
            || missing_approval_for_call
            || missing_call_for_approval
        {
            return Ok(false);
        }
    }

    abandon_leftover_prepared_actions(tx, now, collected, &mut tool_steps_by_id).await?;

    // 1. Close leftover open tool calls (and align/close their steps) on closed
    //    runs.
    for call in &mut collected.calls {
        let Some(run_error_code) = collected.closed_runs.get(&call.run_id) else {
            if !tool_call_state_is_terminal(&call.state) {
                return Ok(false);
            }
            continue;
        };
        let reason_code = run_error_code
            .as_deref()
            .unwrap_or("run_closed_recovery_required");
        if is_leftover_open_call(call) {
            let outcome = crate::orm_support::heap_future(|| {
                tx.compare_and_swap::<AiToolCallRecord>(
                    &call.id,
                    call.row_version,
                    AiToolCallRecordWhereInput {
                        state: Some(StringFilter {
                            eq: Some(call.state.clone()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                    UpdateAiToolCallRecordInput {
                        state: Some("recovery_required".to_owned()),
                        authorization_code: Some(Some(reason_code.to_owned())),
                        completed_at: Some(Some(now)),
                        ..Default::default()
                    },
                )
            })
            .await
            .map_err(OrmPublicError::from)?;
            let ConditionalUpdateOutcome::Updated(updated_call) = outcome else {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            };
            *call = updated_call;
            collected.eligible_call_ids.insert(call.id);
            append_leftover_audit(
                tx,
                "ai_tool_call",
                call.id,
                "deleting_session_leftover_tool_call_closed",
                call.run_id,
            )
            .await?;

            if let Some(step) = tool_steps_by_id.get_mut(&call.id)
                && step.run_id == call.run_id
                && step.lease_generation == call.lease_generation
                && (step.finished_at.is_none() || step.state == "cancelled")
            {
                let finished_at = step.finished_at.unwrap_or(now);
                let step_outcome = crate::orm_support::heap_future(|| {
                    tx.compare_and_swap::<AiRunStepRecord>(
                        &step.id,
                        step.row_version,
                        AiRunStepRecordWhereInput::default(),
                        UpdateAiRunStepRecordInput {
                            state: Some("recovery_required".to_owned()),
                            finished_at: Some(Some(finished_at)),
                            error_code: Some(Some(reason_code.to_owned())),
                            ..Default::default()
                        },
                    )
                })
                .await
                .map_err(OrmPublicError::from)?;
                let ConditionalUpdateOutcome::Updated(updated_step) = step_outcome else {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                };
                *step = updated_step;
            }
        } else if !tool_call_state_is_terminal(&call.state) {
            return Ok(false);
        } else if matches!(call.state.as_str(), "cancelled" | "recovery_required")
            && let Some(completed_at) = call.completed_at
            && let Some(step) = tool_steps_by_id.get_mut(&call.id)
            && step.run_id == call.run_id
            && step.lease_generation == call.lease_generation
        {
            if step.finished_at.is_none() {
                let step_error = call
                    .authorization_code
                    .as_deref()
                    .or(run_error_code.as_deref())
                    .unwrap_or("run_closed_recovery_required");
                let step_outcome = crate::orm_support::heap_future(|| {
                    tx.compare_and_swap::<AiRunStepRecord>(
                        &step.id,
                        step.row_version,
                        AiRunStepRecordWhereInput::default(),
                        UpdateAiRunStepRecordInput {
                            state: Some(call.state.clone()),
                            finished_at: Some(Some(completed_at)),
                            error_code: Some(Some(step_error.to_owned())),
                            ..Default::default()
                        },
                    )
                })
                .await
                .map_err(OrmPublicError::from)?;
                let ConditionalUpdateOutcome::Updated(updated_step) = step_outcome else {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                };
                *step = updated_step;
                append_leftover_audit(
                    tx,
                    "ai_run_step",
                    step.id,
                    "deleting_session_leftover_step_closed",
                    call.run_id,
                )
                .await?;
            } else if call.state == "recovery_required" && step.state == "cancelled" {
                let step_outcome = crate::orm_support::heap_future(|| {
                    tx.compare_and_swap::<AiRunStepRecord>(
                        &step.id,
                        step.row_version,
                        AiRunStepRecordWhereInput::default(),
                        UpdateAiRunStepRecordInput {
                            state: Some("recovery_required".to_owned()),
                            ..Default::default()
                        },
                    )
                })
                .await
                .map_err(OrmPublicError::from)?;
                let ConditionalUpdateOutcome::Updated(updated_step) = step_outcome else {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                };
                *step = updated_step;
                append_leftover_audit(
                    tx,
                    "ai_run_step",
                    step.id,
                    "deleting_session_leftover_step_aligned",
                    call.run_id,
                )
                .await?;
            }
        }
    }

    // 2. When filtering is excluded and a tool call is proven absent, close any
    //    still-open orphan step belonging to a closed run.
    if filtering_excluded {
        for step in tool_steps_by_id.values() {
            if step.finished_at.is_some() || call_ids.contains(&step.id) {
                continue;
            }
            let Some(run_error_code) = collected.closed_runs.get(&step.run_id) else {
                continue;
            };
            let reason_code = run_error_code
                .as_deref()
                .unwrap_or("run_closed_recovery_required");
            let step_outcome = crate::orm_support::heap_future(|| {
                tx.compare_and_swap::<AiRunStepRecord>(
                    &step.id,
                    step.row_version,
                    AiRunStepRecordWhereInput::default(),
                    UpdateAiRunStepRecordInput {
                        state: Some("recovery_required".to_owned()),
                        finished_at: Some(Some(now)),
                        error_code: Some(Some(reason_code.to_owned())),
                        ..Default::default()
                    },
                )
            })
            .await
            .map_err(OrmPublicError::from)?;
            if !matches!(step_outcome, ConditionalUpdateOutcome::Updated(_)) {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            }
            append_leftover_audit(
                tx,
                "ai_run_step",
                step.id,
                "deleting_session_leftover_orphan_step_closed",
                step.run_id,
            )
            .await?;
        }
    }

    // 3. Expire leftover unconsumed open approvals whose call belongs to a
    //    closed run (or whose call is proven absent and all runs of the
    //    deleting session are closed).
    let calls_by_id = collected
        .calls
        .iter()
        .map(|call| (call.id, call.run_id))
        .collect::<HashMap<_, _>>();
    let all_runs_closed = collected
        .run_ids
        .iter()
        .all(|run_id| collected.closed_runs.contains_key(run_id));
    for approval in &mut collected.approvals {
        if !is_leftover_open_approval(approval) {
            continue;
        }
        let eligible_to_expire = match calls_by_id.get(&approval.tool_call_id) {
            Some(run_id) => collected.closed_runs.contains_key(run_id),
            None => filtering_excluded && all_runs_closed,
        };
        if !eligible_to_expire {
            continue;
        }
        let outcome = crate::orm_support::heap_future(|| {
            tx.compare_and_swap::<AiApprovalRecord>(
                &approval.id,
                approval.row_version,
                AiApprovalRecordWhereInput {
                    session_id: Some(UuidFilter {
                        eq: Some(session_id),
                        ..Default::default()
                    }),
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
        })
        .await
        .map_err(OrmPublicError::from)?;
        let ConditionalUpdateOutcome::Updated(updated_approval) = outcome else {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        };
        *approval = updated_approval;
        append_leftover_audit(
            tx,
            "ai_approval",
            approval.id,
            "deleting_session_leftover_approval_expired",
            session_id,
        )
        .await?;
    }

    Ok(true)
}

/// Abandons an action that a native provider only prepared for a run that closed
/// without it. It needs an approval before it can run, so it never ran.
async fn abandon_leftover_prepared_actions(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    now: i64,
    collected: &mut CollectedToolPayloads,
    tool_steps_by_id: &mut HashMap<Uuid, AiRunStepRecord>,
) -> Result<(), OrmPublicError> {
    for call in &mut collected.calls {
        if ToolCallState::from_persisted(&call.state) != Some(ToolCallState::ApprovalPrepared)
            || !collected.closed_runs.contains_key(&call.run_id)
        {
            continue;
        }
        let Some(step) = tool_steps_by_id.get_mut(&call.id) else {
            continue;
        };
        crate::orm_support::heap_future(|| {
            abandon_native_approval_candidates(tx, call.run_id, AiRunState::RecoveryRequired, now)
        })
        .await?;
        *call = crate::orm_support::heap_future(|| tx.find_by_id::<AiToolCallRecord>(&call.id))
            .await
            .map_err(OrmPublicError::from)?
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        *step = crate::orm_support::heap_future(|| tx.find_by_id::<AiRunStepRecord>(&call.id))
            .await
            .map_err(OrmPublicError::from)?
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        if tool_call_state_is_terminal(&call.state) {
            append_leftover_audit(
                tx,
                "ai_tool_call",
                call.id,
                "leftover_prepared_action_abandoned",
                call.run_id,
            )
            .await?;
        }
    }
    Ok(())
}

/// For active/archived sessions in `ExpiredRaw` mode, closes the open tool calls
/// of closed runs, so that their payload expires like that of any other closed
/// call. It expires `raw_payload_retention_seconds` after this closure. A step
/// that cannot be read is closed later by
/// [`reconcile_expired_raw_leftover_steps`].
async fn reconcile_expired_raw_leftover_calls(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    now: i64,
    collected: &CollectedToolPayloads,
) -> Result<(), OrmPublicError> {
    let mut closed = HashSet::new();
    for call in &collected.calls {
        let Some(run_error_code) = collected.closed_runs.get(&call.run_id) else {
            continue;
        };
        if !is_leftover_open_call(call) {
            continue;
        }
        if closed.insert(call.run_id) {
            crate::orm_support::heap_future(|| expire_open_approvals_of_run(tx, call.run_id))
                .await?;
            crate::orm_support::heap_future(|| {
                close_open_tool_calls_of_run(
                    tx,
                    call.run_id,
                    run_error_code
                        .as_deref()
                        .unwrap_or("run_closed_recovery_required"),
                    now,
                    MissingToolStepPolicy::SkipAndAudit {
                        actor_principal_kind: RETENTION_ACTOR_KIND,
                        actor_subject: RETENTION_ACTOR_SUBJECT,
                        action: "ai.session_retention.tool_step_missing",
                        reason_code: "retention_tool_step_missing",
                    },
                )
            })
            .await?;
        }
        append_leftover_audit(
            tx,
            "ai_tool_call",
            call.id,
            "expired_raw_leftover_tool_call_closed",
            call.run_id,
        )
        .await?;
    }
    Ok(())
}

/// For active/archived sessions in `ExpiredRaw` mode, closes a still-open step
/// whose call on a closed run is already closed (`cancelled` or
/// `recovery_required`) and eligible for raw-payload retention (for example
/// after a step was hidden during owner cancellation and later reappeared).
async fn reconcile_expired_raw_leftover_steps(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    now: i64,
    collected: &CollectedToolPayloads,
) -> Result<(), OrmPublicError> {
    for call in &collected.calls {
        if !collected.eligible_call_ids.contains(&call.id)
            || !matches!(call.state.as_str(), "cancelled" | "recovery_required")
        {
            continue;
        }
        let Some(completed_at) = call.completed_at else {
            continue;
        };
        let Some(run_error_code) = collected.closed_runs.get(&call.run_id) else {
            continue;
        };
        let Some(step) =
            crate::orm_support::heap_future(|| tx.find_by_id::<AiRunStepRecord>(&call.id))
                .await
                .map_err(OrmPublicError::from)?
        else {
            continue;
        };
        if step.run_id != call.run_id
            || step.lease_generation != call.lease_generation
            || step.finished_at.is_some()
        {
            continue;
        }
        let step_error = call
            .authorization_code
            .as_deref()
            .or(run_error_code.as_deref())
            .unwrap_or("run_closed_recovery_required");
        let finished_at = if completed_at > 0 { completed_at } else { now };
        let outcome = crate::orm_support::heap_future(|| {
            tx.compare_and_swap::<AiRunStepRecord>(
                &step.id,
                step.row_version,
                AiRunStepRecordWhereInput::default(),
                UpdateAiRunStepRecordInput {
                    state: Some(call.state.clone()),
                    finished_at: Some(Some(finished_at)),
                    error_code: Some(Some(step_error.to_owned())),
                    ..Default::default()
                },
            )
        })
        .await
        .map_err(OrmPublicError::from)?;
        if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        append_leftover_audit(
            tx,
            "ai_run_step",
            step.id,
            "expired_raw_leftover_step_closed",
            call.run_id,
        )
        .await?;
    }
    Ok(())
}

async fn append_leftover_audit(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    resource_kind: &str,
    resource_id: Uuid,
    reason_code: &str,
    causation_id: Uuid,
) -> Result<(), OrmPublicError> {
    crate::orm_support::heap_future(|| {
        tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
            actor_principal_kind: RETENTION_ACTOR_KIND.to_owned(),
            actor_subject: RETENTION_ACTOR_SUBJECT.to_owned(),
            action: AUDIT_ACTION_LEFTOVER_CLOSED.to_owned(),
            resource_kind: resource_kind.to_owned(),
            resource_reference: resource_id.to_string(),
            outcome: "closed".to_owned(),
            reason_code: reason_code.to_owned(),
            correlation_id: causation_id.to_string(),
            causation_id: Some(causation_id.to_string()),
            policy_version: None,
        })
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(())
}
