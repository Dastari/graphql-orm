use std::collections::HashMap;

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::RetentionContext;
use uuid::Uuid;

use super::super::support::{BoundedRetentionRows, bounded_retention_rows};
use super::super::validation::{
    approval_state_is_terminal, run_state_is_retention_closed, tool_approval_states_match,
    tool_call_state_is_terminal, validate_approval, validate_tool_call, validate_tool_step,
};
use super::context::DeletingCheckpointLimits;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiApprovalRecord, AiApprovalRecordWhereInput, AiRunRecord, AiRunRecordWhereInput,
    AiRunStepRecord, AiRunStepRecordWhereInput, AiToolCallRecord, AiToolCallRecordWhereInput,
};
use crate::{AiOrmBackend, AiRunState};

pub(super) async fn verify_run_tool_graph(
    maintenance: &mut RetentionContext<'_, AiOrmBackend>,
    session_id: Uuid,
    limits: &DeletingCheckpointLimits,
) -> Result<Option<HashMap<Uuid, i64>>, OrmPublicError> {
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
        if run.id.is_nil() || run.session_id != session_id || run.lease_generation < 0 {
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
        bounded_retention_rows!(
            maintenance,
            AiToolCallRecord,
            AiToolCallRecordWhereInput {
                run_id: Some(UuidFilter {
                    in_list: Some(run_ids.clone()),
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
        if steps.len() != 1 {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
        validate_tool_step(&steps[0], call)?;
        let approval = call
            .approval_id
            .and_then(|approval_id| approvals_by_id.get(&approval_id))
            .copied();
        if call.approval_id.is_some() != approval.is_some()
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
        let Some(call) = calls_by_id.get(&approval.tool_call_id) else {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        };
        if call.approval_id != Some(approval.id)
            || !approval_state_is_terminal(&approval.state)
            || approval.payload_purged_at.is_none()
            || approval.protected_resource_bindings.is_some()
            || approval.protected_action_preview.is_some()
        {
            return Ok(None);
        }
    }
    Ok(Some(run_fences))
}
