use std::collections::HashMap;

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::RetentionContext;
use uuid::Uuid;

use super::super::support::{
    BoundedRetentionRows, bounded_retention_rows, bounded_retention_rows_for_ids,
};
use super::super::validation::{
    approval_state_is_terminal, run_owner_matches_session, run_state_is_retention_closed,
    tool_approval_states_match, tool_call_state_is_terminal, validate_approval, validate_tool_call,
    validate_tool_step,
};
use super::context::DeletingCheckpointLimits;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiApprovalRecord, AiApprovalRecordWhereInput, AiRunRecord, AiRunRecordWhereInput,
    AiRunStepRecord, AiRunStepRecordWhereInput, AiSessionRecord, AiToolCallRecord,
    AiToolCallRecordWhereInput,
};
use crate::{AiOrmBackend, AiRunState};

pub(super) async fn verify_run_tool_graph(
    maintenance: &mut RetentionContext<'_, AiOrmBackend>,
    session: &AiSessionRecord,
    limits: &DeletingCheckpointLimits,
    filtering_excluded: bool,
) -> Result<Option<HashMap<Uuid, i64>>, OrmPublicError> {
    let session_id = session.id;
    let maximum_runs = usize::try_from(limits.run_limit)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let runs = bounded_retention_rows!(
        maintenance,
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
    if runs.overflowed {
        return Ok(None);
    }
    let mut run_fences = HashMap::with_capacity(runs.rows.len());
    for run in runs.rows {
        let state = AiRunState::from_persisted(&run.state)
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        if run.id.is_nil()
            || run.session_id != session_id
            || run.lease_generation < 0
            || !run_owner_matches_session(&run, session)
        {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
        if !run_state_is_retention_closed(state) || run.latest_checkpoint_id.is_some() {
            return Ok(None);
        }
        run_fences.insert(run.id, run.lease_generation);
    }
    let run_ids = run_fences.keys().copied().collect::<Vec<_>>();
    let maximum_calls = usize::try_from(limits.tool_call_limit)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let calls = if run_ids.is_empty() {
        BoundedRetentionRows {
            rows: Vec::new(),
            overflowed: false,
        }
    } else {
        bounded_retention_rows_for_ids!(
            maintenance,
            AiToolCallRecord,
            &run_ids,
            |chunk| AiToolCallRecordWhereInput {
                run_id: Some(UuidFilter {
                    in_list: Some(chunk),
                    ..Default::default()
                }),
                ..Default::default()
            },
            maximum_calls,
            limits.retention_query_page_size
        )
    };
    let maximum_approvals = usize::try_from(limits.approval_limit)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let approvals = bounded_retention_rows!(
        maintenance,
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
    if calls.overflowed || approvals.overflowed {
        return Ok(None);
    }
    let calls_by_id = calls
        .rows
        .iter()
        .map(|call| (call.id, call))
        .collect::<HashMap<_, _>>();
    let approvals_by_id = approvals
        .rows
        .iter()
        .map(|approval| (approval.id, approval))
        .collect::<HashMap<_, _>>();
    for call in &calls.rows {
        validate_tool_call(call, &run_ids)?;
        if !tool_call_state_is_terminal(&call.state)
            || call.payload_purged_at.is_none()
            || call.protected_arguments.is_some()
            || call.protected_result.is_some()
        {
            return Ok(None);
        }
        let allow_missing_linked_row =
            filtering_excluded && matches!(call.state.as_str(), "recovery_required" | "cancelled");
        let steps = maintenance
            .query::<AiRunStepRecord>()
            .filter(AiRunStepRecordWhereInput {
                id: Some(UuidFilter {
                    eq: Some(call.id),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(2)
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        if steps.len() == 1 {
            validate_tool_step(&steps[0], call)?;
        } else if !(steps.is_empty() && allow_missing_linked_row && call.completed_at.is_some()) {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
        let approval = call
            .approval_id
            .and_then(|approval_id| approvals_by_id.get(&approval_id))
            .copied();
        let missing_approval_allowed =
            allow_missing_linked_row && call.approval_id.is_some() && approval.is_none();
        if (!missing_approval_allowed && call.approval_id.is_some() != approval.is_some())
            || !tool_approval_states_match(call, approval)
            || approval.is_some_and(|approval| {
                approval.payload_purged_at.is_none()
                    || approval.protected_resource_bindings.is_some()
                    || approval.protected_action_preview.is_some()
            })
        {
            return Ok(None);
        }
    }
    for approval in &approvals.rows {
        validate_approval(approval, session_id)?;
        if let Some(call) = calls_by_id.get(&approval.tool_call_id) {
            if call.approval_id != Some(approval.id) {
                return Ok(None);
            }
        } else if !filtering_excluded {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
        if !approval_state_is_terminal(&approval.state)
            || approval.payload_purged_at.is_none()
            || approval.protected_resource_bindings.is_some()
            || approval.protected_action_preview.is_some()
        {
            return Ok(None);
        }
    }
    Ok(Some(run_fences))
}
