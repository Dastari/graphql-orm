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
use crate::orm_runs::{close_run_step_record, close_tool_call_record, expire_approval_record};
use crate::orm_session_retention::support::{
    ToolPayloadRetentionMode, bounded_retention_rows_for_ids,
};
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

pub(super) fn is_leftover_open_call(call: &AiToolCallRecord) -> bool {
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

/// A call that a native provider only prepared, without an approval.
fn is_leftover_prepared_call(call: &AiToolCallRecord) -> bool {
    call.state == ToolCallState::ApprovalPrepared.as_str()
        && call.completed_at.is_none()
        && call.approval_id.is_none()
}

/// Whether this pass closes the call, or expires its payload afterwards.
fn is_selected(
    collected: &CollectedToolPayloads,
    prepared_candidate_ids: &HashSet<Uuid>,
    call: &AiToolCallRecord,
) -> bool {
    collected.closed_runs.contains_key(&call.run_id)
        && (collected.eligible_call_ids.contains(&call.id)
            || prepared_candidate_ids.contains(&call.id)
            || is_leftover_open_call(call)
            || is_leftover_prepared_call(call))
}

pub(super) enum LeftoverReconcileOutcome {
    Ready { partial_blocked: bool },
    Blocked,
}

/// Whether the call is recorded as having owned a native approval candidate
/// whose row must remain readable before the call may be purged under row
/// filtering (#1568).
fn call_requires_native_candidate(call: &AiToolCallRecord) -> bool {
    matches!(
        call.authorization_code.as_deref(),
        Some("native_approval_candidate_missing" | "native_approval_abandoned")
    )
}

/// Closes leftover open tool calls, steps, prepared native approval candidates,
/// and approvals of closed runs in the caller's retention transaction. A run
/// that is not closed, or that a worker still holds, keeps everything.
///
/// A deleting session is purged as a whole, so every row counts. In an active or
/// archived session other runs go on, so only the calls matter that this pass
/// closes or whose payload has expired. A call that is closed here keeps its
/// payload for the raw period, counted from now.
///
/// Returns [`LeftoverReconcileOutcome::Blocked`] when row filtering cannot be
/// excluded and a linked row is missing (or a bounded scan overflows), so
/// retention waits without modifying or half-purging the session until every
/// linked row is visible. In active-session raw-payload mode, a closed call
/// whose native approval candidate row is missing while filtering cannot be
/// excluded is skipped individually (`partial_blocked = true`) so other expired
/// payloads in the same session still purge.
pub(super) async fn reconcile_leftover_open_rows(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
    mode: ToolPayloadRetentionMode,
    limits: &PruneLimits,
    now: i64,
    filtering_excluded: bool,
    collected: &mut CollectedToolPayloads,
) -> Result<LeftoverReconcileOutcome, OrmPublicError> {
    let deleting = mode == ToolPayloadRetentionMode::DeletingSession;
    let audit = LeftoverAudit { deleting };
    let run_ids = if deleting {
        collected.run_ids.clone()
    } else {
        collected.closed_runs.keys().copied().collect::<Vec<_>>()
    };
    if run_ids.is_empty() || (!deleting && collected.calls.is_empty()) {
        return Ok(LeftoverReconcileOutcome::Ready {
            partial_blocked: false,
        });
    }
    let maximum_steps = usize::try_from(limits.tool_call_limit)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let mut prepared_candidates = bounded_retention_rows_for_ids!(
        tx,
        AiNativeApprovalCandidateRecord,
        &run_ids,
        |chunk| AiNativeApprovalCandidateRecordWhereInput {
            run_id: Some(UuidFilter {
                in_list: Some(chunk),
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
        return Ok(LeftoverReconcileOutcome::Blocked);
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
    let mut selected_call_ids = collected
        .calls
        .iter()
        .filter(|call| deleting || is_selected(collected, &prepared_candidate_ids, call))
        .map(|call| call.id)
        .collect::<HashSet<_>>();
    if !deleting {
        // Rows whose call cannot be read do not hold up an active session. They
        // stay as they are.
        prepared_candidates
            .rows
            .retain(|candidate| selected_call_ids.contains(&candidate.id));
        if selected_call_ids.is_empty() && collected.eligible_call_ids.is_empty() {
            return Ok(LeftoverReconcileOutcome::Ready {
                partial_blocked: false,
            });
        }
    }
    let step_run_ids = if deleting {
        run_ids.clone()
    } else {
        let mut ids = run_ids.iter().copied().collect::<HashSet<_>>();
        for call in &collected.calls {
            if collected.eligible_call_ids.contains(&call.id) {
                ids.insert(call.run_id);
            }
        }
        ids.into_iter().collect::<Vec<_>>()
    };
    let steps = bounded_retention_rows_for_ids!(
        tx,
        AiRunStepRecord,
        &step_run_ids,
        |chunk| AiRunStepRecordWhereInput {
            run_id: Some(UuidFilter {
                in_list: Some(chunk),
                ..Default::default()
            }),
            ..Default::default()
        },
        maximum_steps,
        limits.retention_query_page_size
    );
    if steps.overflowed {
        return Ok(LeftoverReconcileOutcome::Blocked);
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

    // Validate every blocking condition up front before the first mutation:
    // while row filtering cannot be excluded, never mutate or purge around a
    // missing linked row (including a hidden native approval candidate), and
    // never leave a partial batch of leftover updates before returning blocked.
    if !filtering_excluded {
        let linked_row_is_missing = collected.calls.iter().any(|call| {
            (selected_call_ids.contains(&call.id) || collected.eligible_call_ids.contains(&call.id))
                && (!tool_steps_by_id.contains_key(&call.id)
                    || call
                        .approval_id
                        .is_some_and(|approval_id| !approval_ids.contains(&approval_id)))
        });
        // A deleting session also waits for a call that only its step,
        // approval, or candidate names.
        let linked_call_is_missing = deleting
            && (tool_steps_by_id.keys().any(|id| !call_ids.contains(id))
                || collected
                    .approvals
                    .iter()
                    .any(|approval| !call_ids.contains(&approval.tool_call_id))
                || prepared_candidate_ids
                    .iter()
                    .any(|id| !call_ids.contains(id)));
        if linked_row_is_missing || linked_call_is_missing {
            return Ok(LeftoverReconcileOutcome::Blocked);
        }
    }
    for candidate in &prepared_candidates.rows {
        if !collected.closed_runs.contains_key(&candidate.run_id)
            || candidate.final_approval_id.is_some()
        {
            return Ok(LeftoverReconcileOutcome::Blocked);
        }
        if let Some(&call_index) = call_index_by_id.get(&candidate.id) {
            let call = &collected.calls[call_index];
            if call.run_id != candidate.run_id
                || call.lease_generation != candidate.lease_generation
                || call.approval_id.is_some()
                || !((call.state == "approval_prepared" && call.completed_at.is_none())
                    || call.state == "cancelled")
            {
                return Ok(LeftoverReconcileOutcome::Blocked);
            }
        } else if !filtering_excluded {
            return Ok(LeftoverReconcileOutcome::Blocked);
        }
    }
    let mut skipped_missing_candidate_calls = HashSet::new();
    for call in &collected.calls {
        if !selected_call_ids.contains(&call.id) {
            continue;
        }
        if !filtering_excluded
            && call_requires_native_candidate(call)
            && !prepared_candidate_ids.contains(&call.id)
            && crate::orm_support::heap_future(|| {
                tx.find_by_id::<AiNativeApprovalCandidateRecord>(&call.id)
            })
            .await
            .map_err(OrmPublicError::from)?
            .is_none()
        {
            if deleting {
                return Ok(LeftoverReconcileOutcome::Blocked);
            }
            skipped_missing_candidate_calls.insert(call.id);
            continue;
        }
        if !collected.closed_runs.contains_key(&call.run_id) {
            if !tool_call_state_is_terminal(&call.state) {
                return Ok(LeftoverReconcileOutcome::Blocked);
            }
            continue;
        }
        if prepared_candidate_ids.contains(&call.id) || is_leftover_open_call(call) {
            continue;
        }
        if is_leftover_prepared_call(call) {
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
                return Ok(LeftoverReconcileOutcome::Blocked);
            }
        } else if !tool_call_state_is_terminal(&call.state) {
            return Ok(LeftoverReconcileOutcome::Blocked);
        }
    }
    let partial_blocked = !skipped_missing_candidate_calls.is_empty();
    if partial_blocked {
        for call_id in &skipped_missing_candidate_calls {
            selected_call_ids.remove(call_id);
            collected.eligible_call_ids.remove(call_id);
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
                audit
                    .append(
                        tx,
                        "ai_tool_call",
                        call.id,
                        "leftover_tool_call_closed",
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
            audit
                .append(
                    tx,
                    "ai_run_step",
                    step.id,
                    "leftover_step_closed",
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
        audit
            .append(
                tx,
                "ai_native_approval_candidate",
                candidate.id,
                "leftover_native_candidate_abandoned",
                candidate.run_id,
            )
            .await?;
    }

    // 2. Close leftover open tool calls (and close/align their steps) on
    //    closed runs.
    for call in &mut collected.calls {
        if !selected_call_ids.contains(&call.id) {
            continue;
        }
        let Some(run_error_code) = collected.closed_runs.get(&call.run_id) else {
            continue;
        };
        let reason_code = run_error_code
            .as_deref()
            .unwrap_or("run_closed_recovery_required");
        if is_leftover_open_call(call) {
            *call = close_tool_call_record(tx, call, "recovery_required", reason_code, now).await?;
            audit
                .append(
                    tx,
                    "ai_tool_call",
                    call.id,
                    "leftover_tool_call_closed",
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
        } else if is_leftover_prepared_call(call) {
            *call = close_tool_call_record(tx, call, "cancelled", "native_approval_abandoned", now)
                .await?;
            audit
                .append(
                    tx,
                    "ai_tool_call",
                    call.id,
                    "leftover_tool_call_closed",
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
                audit
                    .append(
                        tx,
                        "ai_run_step",
                        step.id,
                        "leftover_step_closed",
                        call.run_id,
                    )
                    .await?;
            } else if call.state == "recovery_required" && step.state == "cancelled" {
                *step = close_run_step_record(tx, step, "recovery_required", None, None).await?;
                audit
                    .append(
                        tx,
                        "ai_run_step",
                        step.id,
                        "leftover_step_aligned",
                        call.run_id,
                    )
                    .await?;
            }
        }
    }

    // 3. When filtering is excluded and a tool call is proven absent, close any
    //    still-open orphan step of a deleting session.
    if deleting && filtering_excluded {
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
            audit
                .append(
                    tx,
                    "ai_run_step",
                    step.id,
                    "leftover_orphan_step_closed",
                    step.run_id,
                )
                .await?;
        }
    }

    // 4. Expire leftover unconsumed open approvals whose `cancelled` or
    //    `recovery_required` call belongs to a closed run and names that exact
    //    approval, or whose call is proven absent in a deleting session, where
    //    `collect_session_runs` already verified that all runs are closed.
    let calls_by_id = collected
        .calls
        .iter()
        .map(|call| (call.id, call))
        .collect::<HashMap<_, _>>();
    for approval in &mut collected.approvals {
        if !is_leftover_open_approval(approval) {
            continue;
        }
        let eligible_to_expire = match calls_by_id.get(&approval.tool_call_id) {
            Some(call) => {
                selected_call_ids.contains(&call.id)
                    && collected.closed_runs.contains_key(&call.run_id)
                    && matches!(call.state.as_str(), "cancelled" | "recovery_required")
                    && call.approval_id == Some(approval.id)
            }
            None => deleting && filtering_excluded,
        };
        if !eligible_to_expire {
            continue;
        }
        *approval = expire_approval_record(tx, approval, Some(session_id)).await?;
        audit
            .append(
                tx,
                "ai_approval",
                approval.id,
                "leftover_approval_expired",
                session_id,
            )
            .await?;
    }

    Ok(LeftoverReconcileOutcome::Ready { partial_blocked })
}

/// Records each closed row, with the kind of retention that closed it.
struct LeftoverAudit {
    deleting: bool,
}

impl LeftoverAudit {
    async fn append(
        &self,
        tx: &mut MutationContext<'_, AiOrmBackend>,
        resource_kind: &str,
        resource_id: Uuid,
        closed: &str,
        causation_id: Uuid,
    ) -> Result<(), OrmPublicError> {
        let mode = if self.deleting {
            "deleting_session"
        } else {
            "expired_raw"
        };
        crate::orm_support::heap_future(|| {
            tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                actor_principal_kind: RETENTION_ACTOR_KIND.to_owned(),
                actor_subject: RETENTION_ACTOR_SUBJECT.to_owned(),
                action: AUDIT_ACTION_LEFTOVER_CLOSED.to_owned(),
                resource_kind: resource_kind.to_owned(),
                resource_reference: resource_id.to_string(),
                outcome: "closed".to_owned(),
                reason_code: format!("{mode}_{closed}"),
                correlation_id: causation_id.to_string(),
                causation_id: Some(causation_id.to_string()),
                policy_version: None,
            })
        })
        .await
        .map_err(OrmPublicError::from)?;
        Ok(())
    }
}
