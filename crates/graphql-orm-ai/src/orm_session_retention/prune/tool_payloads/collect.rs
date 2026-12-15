use std::collections::{HashMap, HashSet};

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::MutationContext;
use uuid::Uuid;

use super::super::context::{PruneLimits, SessionPruneTarget};
use super::reconcile_leftovers::is_leftover_open_call;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_session_retention::support::{
    BoundedRetentionRows, ToolPayloadRetentionMode, bounded_retention_rows,
    bounded_retention_rows_for_ids,
};
use crate::orm_session_retention::validation::{
    run_owner_matches_session, tool_call_state_is_terminal, validate_tool_call,
};
use crate::persistence::{
    AiApprovalRecord, AiApprovalRecordWhereInput, AiRunRecord, AiRunRecordWhereInput,
    AiSessionRecord, AiToolCallRecord, AiToolCallRecordWhereInput,
};
use crate::{AiOrmBackend, AiRunState};

pub(super) struct CollectedToolPayloads {
    pub(super) run_ids: Vec<Uuid>,
    /// Runs that nothing can continue and that no worker holds, with their
    /// error code.
    pub(super) closed_runs: HashMap<Uuid, Option<String>>,
    pub(super) calls: Vec<AiToolCallRecord>,
    pub(super) approvals: Vec<AiApprovalRecord>,
    pub(super) eligible_call_ids: HashSet<Uuid>,
}

struct CollectedSessionRuns {
    run_ids: Vec<Uuid>,
    terminal_runs: HashSet<Uuid>,
    closed_runs: HashMap<Uuid, Option<String>>,
}

pub(super) async fn collect_tool_payload_candidates(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    target: &SessionPruneTarget,
    limits: &PruneLimits,
    now: i64,
    mode: ToolPayloadRetentionMode,
) -> Result<Option<CollectedToolPayloads>, OrmPublicError> {
    let raw_payload_cutoff = match mode {
        ToolPayloadRetentionMode::DeletingSession => None,
        ToolPayloadRetentionMode::ExpiredRaw => Some(
            now.checked_sub(target.policy.raw_payload_retention_seconds)
                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?,
        ),
    };
    let Some(runs) = collect_session_runs(tx, &target.session, limits, mode).await? else {
        return Ok(None);
    };
    let Some((calls, eligible_call_ids)) =
        collect_eligible_tool_calls(tx, &runs, limits, mode, raw_payload_cutoff).await?
    else {
        return Ok(None);
    };
    // An active session needs them for the calls whose payload has expired and
    // for those that this pass closes.
    let needs_approvals = mode == ToolPayloadRetentionMode::DeletingSession
        || !eligible_call_ids.is_empty()
        || calls.iter().any(|call| {
            call.approval_id.is_some()
                && runs.closed_runs.contains_key(&call.run_id)
                && is_leftover_open_call(call)
        });
    let approvals = if needs_approvals {
        let Some(approvals) = load_session_approvals(tx, target.session.id, limits).await? else {
            return Ok(None);
        };
        approvals
    } else {
        Vec::new()
    };
    Ok(Some(CollectedToolPayloads {
        run_ids: runs.run_ids,
        closed_runs: runs.closed_runs,
        calls,
        approvals,
        eligible_call_ids,
    }))
}

async fn collect_session_runs(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session: &AiSessionRecord,
    limits: &PruneLimits,
    mode: ToolPayloadRetentionMode,
) -> Result<Option<CollectedSessionRuns>, OrmPublicError> {
    let session_id = session.id;
    let maximum_runs = usize::try_from(limits.run_limit)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let runs = bounded_retention_rows!(
        tx,
        AiRunRecord,
        AiRunRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            ..Default::default()
        },
        maximum_runs,
        limits.retention_query_page_size
    );
    let mut phase_blocked = runs.overflowed;
    let mut run_ids = Vec::with_capacity(runs.rows.len());
    let mut terminal_runs = HashSet::with_capacity(runs.rows.len());
    let mut closed_runs = HashMap::new();
    for run in &runs.rows {
        let state = AiRunState::from_persisted(&run.state)
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        if run.id.is_nil()
            || run.session_id != session_id
            || run.lease_generation < 0
            || !run_owner_matches_session(run, session)
        {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
        if state.is_terminal() || state == AiRunState::RecoveryRequired {
            terminal_runs.insert(run.id);
            if run.lease_owner.is_none() && run.lease_expires_at.is_none() {
                closed_runs.insert(run.id, run.error_code.clone());
            }
        } else if mode == ToolPayloadRetentionMode::DeletingSession {
            phase_blocked = true;
        }
        run_ids.push(run.id);
    }
    if phase_blocked {
        return Ok(None);
    }
    Ok(Some(CollectedSessionRuns {
        run_ids,
        terminal_runs,
        closed_runs,
    }))
}

async fn collect_eligible_tool_calls(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    runs: &CollectedSessionRuns,
    limits: &PruneLimits,
    mode: ToolPayloadRetentionMode,
    raw_payload_cutoff: Option<i64>,
) -> Result<Option<(Vec<AiToolCallRecord>, HashSet<Uuid>)>, OrmPublicError> {
    let calls = if runs.run_ids.is_empty() {
        BoundedRetentionRows {
            rows: Vec::new(),
            overflowed: false,
        }
    } else {
        let maximum_calls = usize::try_from(limits.tool_call_limit)
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
        bounded_retention_rows_for_ids!(
            tx,
            AiToolCallRecord,
            &runs.run_ids,
            |run_ids| AiToolCallRecordWhereInput {
                run_id: Some(UuidFilter {
                    in_list: Some(run_ids),
                    ..Default::default()
                }),
                ..Default::default()
            },
            maximum_calls,
            limits.retention_query_page_size
        )
    };
    if calls.overflowed {
        return Ok(None);
    }
    let mut eligible_call_ids = HashSet::new();
    for call in &calls.rows {
        validate_tool_call(call, &runs.run_ids)?;
        match mode {
            ToolPayloadRetentionMode::DeletingSession => {
                if !tool_call_state_is_terminal(&call.state)
                    && !runs.closed_runs.contains_key(&call.run_id)
                {
                    return Ok(None);
                }
                eligible_call_ids.insert(call.id);
            }
            ToolPayloadRetentionMode::ExpiredRaw => {
                if tool_call_state_is_terminal(&call.state)
                    && runs.terminal_runs.contains(&call.run_id)
                {
                    let Some(completed_at) = call.completed_at else {
                        return Ok(None);
                    };
                    if raw_payload_cutoff.is_some_and(|cutoff| completed_at <= cutoff) {
                        eligible_call_ids.insert(call.id);
                    }
                }
            }
        }
    }
    Ok(Some((calls.rows, eligible_call_ids)))
}

async fn load_session_approvals(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
    limits: &PruneLimits,
) -> Result<Option<Vec<AiApprovalRecord>>, OrmPublicError> {
    let maximum_approvals = usize::try_from(limits.approval_limit)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let approvals = bounded_retention_rows!(
        tx,
        AiApprovalRecord,
        AiApprovalRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            ..Default::default()
        },
        maximum_approvals,
        limits.retention_query_page_size
    );
    if approvals.overflowed {
        return Ok(None);
    }
    Ok(Some(approvals.rows))
}
