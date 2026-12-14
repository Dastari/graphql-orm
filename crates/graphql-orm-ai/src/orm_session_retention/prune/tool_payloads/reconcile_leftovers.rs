//! Closure of leftover open tool calls, steps, prepared native approval
//! candidates, and approvals on closed runs: a row that was hidden during run
//! closure or owner cancellation and becomes visible again during session
//! retention (#1529, #1530), or a call that an earlier version left open when
//! its run retried or completed (#1559).

use std::collections::{HashMap, HashSet};

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use uuid::Uuid;

use super::super::context::PruneLimits;
use super::collect::CollectedToolPayloads;
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{
    MissingToolStepPolicy, close_open_tool_calls_of_run, close_run_step_record,
    close_tool_call_record, expire_approval_record, expire_open_approvals_of_run,
};
use crate::orm_session_retention::support::{ToolPayloadRetentionMode, bounded_retention_rows};
use crate::orm_session_retention::validation::{
    approval_state_is_terminal, tool_call_state_is_terminal,
};
use crate::persisted_state::ToolCallState;
use crate::persistence::{
    AiApprovalRecord, AiAuditEventRecord, AiNativeApprovalCandidateRecord,
    AiNativeApprovalCandidateRecordWhereInput, AiRunStepRecord, AiRunStepRecordWhereInput,
    AiToolCallRecord, CreateAiAuditEventRecordInput, UpdateAiNativeApprovalCandidateRecordInput,
};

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

/// Closes leftover open tool calls, steps, prepared native approval candidates,
/// and approvals of closed runs in the caller's retention transaction. A run
/// that is not closed, or that a worker still holds, keeps everything.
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
            if !reconcile_expired_raw_leftover_steps(tx, now, filtering_excluded, collected).await?
            {
                return Ok(false);
            }
            reconcile_expired_raw_leftover_calls(tx, now, collected).await?;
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
    let mut tool_steps_by_id = steps
        .rows
        .into_iter()
        .filter(|step| {
            matches!(
                step.step_kind.as_str(),
                "application_tool" | "subscription_wait"
            )
        })
        .map(|step| (step.id, step))
        .collect::<HashMap<_, _>>();
    let prepared_candidates = bounded_retention_rows!(
        tx,
        AiNativeApprovalCandidateRecord,
        AiNativeApprovalCandidateRecordWhereInput {
            run_id: Some(UuidFilter {
                in_list: Some(collected.run_ids.clone()),
                ..Default::default()
            }),
            state: Some(StringFilter {
                eq: Some("prepared".to_owned()),
                ..Default::default()
            }),
            ..Default::default()
        },
        maximum_steps,
        limits.retention_query_page_size
    );
    if prepared_candidates.overflowed {
        return Ok(false);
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
    let prepared_candidate_ids = prepared_candidates
        .rows
        .iter()
        .map(|candidate| candidate.id)
        .collect::<HashSet<_>>();
    let call_index_by_id = collected
        .calls
        .iter()
        .enumerate()
        .map(|(index, call)| (call.id, index))
        .collect::<HashMap<_, _>>();

    // Validate every blocking condition up front before the first mutation:
    // while row filtering cannot be excluded, never mutate or purge around a
    // missing linked row (including a hidden native approval candidate), and
    // never leave a partial batch of leftover updates before returning blocked.
    if !filtering_excluded
        && (tool_steps_by_id.keys().any(|id| !call_ids.contains(id))
            || collected
                .calls
                .iter()
                .any(|call| !tool_steps_by_id.contains_key(&call.id))
            || collected.calls.iter().any(|call| {
                call.approval_id
                    .is_some_and(|approval_id| !approval_ids.contains(&approval_id))
            })
            || collected
                .approvals
                .iter()
                .any(|approval| !call_ids.contains(&approval.tool_call_id))
            || prepared_candidates.rows.iter().any(|candidate| {
                !call_ids.contains(&candidate.id) || !tool_steps_by_id.contains_key(&candidate.id)
            }))
    {
        return Ok(false);
    }
    for candidate in &prepared_candidates.rows {
        if !collected.closed_runs.contains_key(&candidate.run_id)
            || candidate.final_approval_id.is_some()
        {
            return Ok(false);
        }
        if let Some(&call_index) = call_index_by_id.get(&candidate.id) {
            let call = &collected.calls[call_index];
            if call.run_id != candidate.run_id
                || call.lease_generation != candidate.lease_generation
                || call.approval_id.is_some()
                || !((call.state == "approval_prepared" && call.completed_at.is_none())
                    || call.state == "cancelled")
            {
                return Ok(false);
            }
        } else if !filtering_excluded {
            return Ok(false);
        }
    }
    for call in &collected.calls {
        if !filtering_excluded
            && call.authorization_code.as_deref() == Some("native_approval_candidate_missing")
            && !prepared_candidate_ids.contains(&call.id)
            && crate::orm_support::heap_future(|| {
                tx.find_by_id::<AiNativeApprovalCandidateRecord>(&call.id)
            })
            .await
            .map_err(OrmPublicError::from)?
            .is_none()
        {
            return Ok(false);
        }
        if !collected.closed_runs.contains_key(&call.run_id) {
            if !tool_call_state_is_terminal(&call.state) {
                return Ok(false);
            }
            continue;
        }
        if prepared_candidate_ids.contains(&call.id) || is_leftover_open_call(call) {
            continue;
        }
        if call.state == "approval_prepared"
            && call.completed_at.is_none()
            && call.approval_id.is_none()
        {
            let candidate = crate::orm_support::heap_future(|| {
                tx.find_by_id::<AiNativeApprovalCandidateRecord>(&call.id)
            })
            .await
            .map_err(OrmPublicError::from)?;
            let can_cancel_prepared = match candidate {
                Some(ref record) => {
                    record.run_id == call.run_id
                        && record.lease_generation == call.lease_generation
                        && record.state == "abandoned"
                        && record.final_approval_id.is_none()
                }
                None => filtering_excluded,
            };
            if !can_cancel_prepared {
                return Ok(false);
            }
        } else if !tool_call_state_is_terminal(&call.state) {
            return Ok(false);
        }
    }

    // 1. Abandon any leftover `prepared` native approval candidates (and close
    //    their `approval_prepared` calls/steps) on closed runs.
    for candidate in &prepared_candidates.rows {
        if let Some(&call_index) = call_index_by_id.get(&candidate.id) {
            let call = &mut collected.calls[call_index];
            if call.state == "approval_prepared" && call.completed_at.is_none() {
                *call =
                    close_tool_call_record(tx, call, "cancelled", "native_approval_abandoned", now)
                        .await?;
                collected.eligible_call_ids.insert(call.id);
                append_leftover_audit(
                    tx,
                    "ai_tool_call",
                    call.id,
                    "deleting_session_leftover_tool_call_closed",
                    call.run_id,
                )
                .await?;
            }
        }
        if let Some(step) = tool_steps_by_id.get_mut(&candidate.id)
            && step.run_id == candidate.run_id
            && step.lease_generation == candidate.lease_generation
            && step.finished_at.is_none()
        {
            *step = close_run_step_record(
                tx,
                step,
                "cancelled",
                Some(now),
                Some("native_approval_abandoned"),
            )
            .await?;
            append_leftover_audit(
                tx,
                "ai_run_step",
                step.id,
                "deleting_session_leftover_step_closed",
                candidate.run_id,
            )
            .await?;
        }
        let outcome = crate::orm_support::heap_future(|| {
            tx.compare_and_swap::<AiNativeApprovalCandidateRecord>(
                &candidate.id,
                candidate.row_version,
                AiNativeApprovalCandidateRecordWhereInput::default(),
                UpdateAiNativeApprovalCandidateRecordInput {
                    state: Some("abandoned".to_owned()),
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
            "ai_native_approval_candidate",
            candidate.id,
            "deleting_session_leftover_native_candidate_abandoned",
            candidate.run_id,
        )
        .await?;
    }

    // 2. Close leftover open tool calls (and close/align their steps) on
    //    closed runs.
    for call in &mut collected.calls {
        let Some(run_error_code) = collected.closed_runs.get(&call.run_id) else {
            continue;
        };
        let reason_code = run_error_code
            .as_deref()
            .unwrap_or("run_closed_recovery_required");
        if is_leftover_open_call(call) {
            *call = close_tool_call_record(tx, call, "recovery_required", reason_code, now).await?;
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
                *step = close_run_step_record(
                    tx,
                    step,
                    "recovery_required",
                    Some(finished_at),
                    Some(reason_code),
                )
                .await?;
            }
        } else if call.state == "approval_prepared"
            && call.completed_at.is_none()
            && call.approval_id.is_none()
        {
            *call = close_tool_call_record(tx, call, "cancelled", "native_approval_abandoned", now)
                .await?;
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
                && step.finished_at.is_none()
            {
                *step = close_run_step_record(
                    tx,
                    step,
                    "cancelled",
                    Some(now),
                    Some("native_approval_abandoned"),
                )
                .await?;
            }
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
                *step = close_run_step_record(
                    tx,
                    step,
                    &call.state,
                    Some(completed_at),
                    Some(step_error),
                )
                .await?;
                append_leftover_audit(
                    tx,
                    "ai_run_step",
                    step.id,
                    "deleting_session_leftover_step_closed",
                    call.run_id,
                )
                .await?;
            } else if call.state == "recovery_required" && step.state == "cancelled" {
                *step = close_run_step_record(tx, step, "recovery_required", None, None).await?;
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

    // 3. When filtering is excluded and a tool call is proven absent, close any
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
            close_run_step_record(tx, step, "recovery_required", Some(now), Some(reason_code))
                .await?;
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

    // 4. Expire leftover unconsumed open approvals whose call belongs to a
    //    closed run (or whose call is proven absent; all runs of a deleting
    //    session are already verified closed by `collect_session_runs`).
    let calls_by_id = collected
        .calls
        .iter()
        .map(|call| (call.id, call.run_id))
        .collect::<HashMap<_, _>>();
    for approval in &mut collected.approvals {
        if !is_leftover_open_approval(approval) {
            continue;
        }
        let eligible_to_expire = match calls_by_id.get(&approval.tool_call_id) {
            Some(run_id) => collected.closed_runs.contains_key(run_id),
            None => filtering_excluded,
        };
        if !eligible_to_expire {
            continue;
        }
        *approval = expire_approval_record(tx, approval, Some(session_id)).await?;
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
/// or abandons a leftover `prepared` native approval candidate whose call on a
/// closed run is already closed (`cancelled` or `recovery_required`) and
/// eligible for raw-payload retention (for example after a step or candidate was
/// hidden during owner cancellation and later reappeared).
async fn reconcile_expired_raw_leftover_steps(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    now: i64,
    filtering_excluded: bool,
    collected: &CollectedToolPayloads,
) -> Result<bool, OrmPublicError> {
    if !filtering_excluded {
        for call in &collected.calls {
            if collected.eligible_call_ids.contains(&call.id)
                && collected.closed_runs.contains_key(&call.run_id)
                && call.authorization_code.as_deref() == Some("native_approval_candidate_missing")
                && crate::orm_support::heap_future(|| {
                    tx.find_by_id::<AiNativeApprovalCandidateRecord>(&call.id)
                })
                .await
                .map_err(OrmPublicError::from)?
                .is_none()
            {
                return Ok(false);
            }
        }
    }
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
        if let Some(step) =
            crate::orm_support::heap_future(|| tx.find_by_id::<AiRunStepRecord>(&call.id))
                .await
                .map_err(OrmPublicError::from)?
            && step.run_id == call.run_id
            && step.lease_generation == call.lease_generation
            && step.finished_at.is_none()
        {
            let step_error = call
                .authorization_code
                .as_deref()
                .or(run_error_code.as_deref())
                .unwrap_or("run_closed_recovery_required");
            let finished_at = if completed_at > 0 { completed_at } else { now };
            close_run_step_record(tx, &step, &call.state, Some(finished_at), Some(step_error))
                .await?;
            append_leftover_audit(
                tx,
                "ai_run_step",
                step.id,
                "expired_raw_leftover_step_closed",
                call.run_id,
            )
            .await?;
        }
        if call.state == "cancelled"
            && call.approval_id.is_none()
            && let Some(candidate) = crate::orm_support::heap_future(|| {
                tx.find_by_id::<AiNativeApprovalCandidateRecord>(&call.id)
            })
            .await
            .map_err(OrmPublicError::from)?
            && candidate.run_id == call.run_id
            && candidate.lease_generation == call.lease_generation
            && candidate.state == "prepared"
            && candidate.final_approval_id.is_none()
        {
            let outcome = crate::orm_support::heap_future(|| {
                tx.compare_and_swap::<AiNativeApprovalCandidateRecord>(
                    &candidate.id,
                    candidate.row_version,
                    AiNativeApprovalCandidateRecordWhereInput::default(),
                    UpdateAiNativeApprovalCandidateRecordInput {
                        state: Some("abandoned".to_owned()),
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
                "ai_native_approval_candidate",
                candidate.id,
                "expired_raw_leftover_native_candidate_abandoned",
                call.run_id,
            )
            .await?;
        }
    }
    Ok(true)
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
