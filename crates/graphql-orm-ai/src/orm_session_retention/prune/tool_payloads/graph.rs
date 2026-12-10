use std::collections::{HashMap, HashSet};

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::MutationContext;
use uuid::Uuid;

use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_session_retention::support::{RETENTION_BATCH_SIZE, ToolPayloadRetentionMode};
use crate::orm_session_retention::validation::{
    approval_state_is_terminal, tool_approval_states_match, tool_call_result_required,
    validate_approval, validate_tool_step,
};
use crate::persistence::{
    AiApprovalRecord, AiRunStepRecord, AiRunStepRecordWhereInput, AiToolCallRecord,
};

pub(super) async fn validate_eligible_tool_graph(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
    mode: ToolPayloadRetentionMode,
    calls: &[AiToolCallRecord],
    approvals: &[AiApprovalRecord],
    eligible_call_ids: &HashSet<Uuid>,
) -> Result<Option<HashSet<Uuid>>, OrmPublicError> {
    let calls_by_id = calls
        .iter()
        .map(|call| (call.id, call))
        .collect::<HashMap<_, _>>();
    let approvals_by_id = approvals
        .iter()
        .map(|approval| (approval.id, approval))
        .collect::<HashMap<_, _>>();
    let steps_by_id = load_eligible_tool_steps(tx, eligible_call_ids).await?;
    let mut eligible_approval_ids = HashSet::new();
    for call in calls {
        if !eligible_call_ids.contains(&call.id) {
            continue;
        }
        let Some(step) = steps_by_id.get(&call.id) else {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        };
        validate_tool_step(step, call)?;
        let approval = call
            .approval_id
            .and_then(|approval_id| approvals_by_id.get(&approval_id))
            .copied();
        if call.approval_id.is_some() != approval.is_some()
            || approval.is_some_and(|approval| approval.tool_call_id != call.id)
            || !tool_approval_states_match(call, approval)
        {
            return Ok(None);
        }
        if let Some(approval) = approval {
            validate_approval(approval, session_id)?;
            if !approval_state_is_terminal(&approval.state) {
                return Ok(None);
            }
            eligible_approval_ids.insert(approval.id);
        }
        if call.payload_purged_at.is_some() {
            if call.protected_arguments.is_some()
                || call.protected_result.is_some()
                || approval.is_some_and(|approval| {
                    approval.payload_purged_at.is_none()
                        || approval.protected_resource_bindings.is_some()
                        || approval.protected_action_preview.is_some()
                })
            {
                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
            }
            continue;
        }
        if call.protected_arguments.is_none()
            || tool_call_result_required(&call.state) != call.protected_result.is_some()
            || approval.is_some_and(|approval| {
                approval.payload_purged_at.is_some()
                    || approval.protected_resource_bindings.is_none()
                    || approval.protected_action_preview.is_none()
            })
        {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
    }
    for approval in approvals {
        let approval_is_in_scope = mode == ToolPayloadRetentionMode::DeletingSession
            || eligible_call_ids.contains(&approval.tool_call_id)
            || eligible_approval_ids.contains(&approval.id);
        if !approval_is_in_scope {
            continue;
        }
        validate_approval(approval, session_id)?;
        let call = calls_by_id.get(&approval.tool_call_id).copied();
        if call.is_none_or(|call| {
            !eligible_call_ids.contains(&call.id) || call.approval_id != Some(approval.id)
        }) || !approval_state_is_terminal(&approval.state)
        {
            return Ok(None);
        }
    }
    Ok(Some(eligible_approval_ids))
}

async fn load_eligible_tool_steps(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    eligible_call_ids: &HashSet<Uuid>,
) -> Result<HashMap<Uuid, AiRunStepRecord>, OrmPublicError> {
    let mut steps_by_id = HashMap::with_capacity(eligible_call_ids.len());
    let eligible_call_id_list = eligible_call_ids.iter().copied().collect::<Vec<_>>();
    for chunk in eligible_call_id_list.chunks(RETENTION_BATCH_SIZE) {
        let rows = tx
            .query::<AiRunStepRecord>()
            .filter(AiRunStepRecordWhereInput {
                id: Some(UuidFilter {
                    in_list: Some(chunk.to_vec()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(
                i64::try_from(chunk.len())
                    .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?,
            )
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        for step in rows {
            steps_by_id.insert(step.id, step);
        }
    }
    Ok(steps_by_id)
}
