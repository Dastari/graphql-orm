use std::collections::HashSet;

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::RetentionContext;

use super::super::validation::{
    approval_state_is_terminal, tool_approval_states_match, tool_call_state_is_terminal,
    validate_approval, validate_tool_step,
};
use super::context::ExpiredCheckpointTarget;
use super::validation::CheckpointToolGraph;
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiRunCheckpointRetentionProjection, AiRunStepRecord, AiRunStepRecordWhereInput,
    AiToolCallRecord,
};

pub(super) async fn validate_tool_call_graph(
    maintenance: &mut RetentionContext<'_, AiOrmBackend>,
    target: &ExpiredCheckpointTarget,
    checkpoint: &AiRunCheckpointRetentionProjection,
    relevant_calls: &[&AiToolCallRecord],
    graph: &CheckpointToolGraph<'_>,
) -> Result<bool, OrmPublicError> {
    if (checkpoint.checkpoint_kind == "tool_batch_persisted" && relevant_calls.is_empty())
        || (matches!(
            checkpoint.checkpoint_kind.as_str(),
            "supervised_tool_batch_persisted"
                | "automatic_mutation_batch_persisted"
                | "subscription_wait_parked"
                | "subscription_wait_adopted"
        ) && relevant_calls.len() != 1)
    {
        return Ok(false);
    }
    let mut relevant_call_ids = HashSet::new();
    for call in relevant_calls {
        if !tool_call_state_is_terminal(&call.state)
            || call.completed_at.is_none_or(|at| at > target.raw_cutoff)
            || call.payload_purged_at.is_none()
            || call.protected_arguments.is_some()
            || call.protected_result.is_some()
        {
            return Ok(false);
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
            .and_then(|approval_id| graph.approvals_by_id.get(&approval_id))
            .copied();
        if call.approval_id.is_some() != approval.is_some()
            || !tool_approval_states_match(call, approval)
            || approval.is_some_and(|approval| {
                approval.tool_call_id != call.id
                    || !approval_state_is_terminal(&approval.state)
                    || approval.payload_purged_at.is_none()
                    || approval.protected_resource_bindings.is_some()
                    || approval.protected_action_preview.is_some()
            })
        {
            return Ok(false);
        }
        if let Some(approval) = approval {
            validate_approval(approval, target.session_id)?;
        }
        relevant_call_ids.insert(call.id);
    }
    for approval in graph.approvals {
        if !relevant_call_ids.contains(&approval.tool_call_id) {
            continue;
        }
        validate_approval(approval, target.session_id)?;
        let call = graph.calls_by_id.get(&approval.tool_call_id).copied();
        if call.is_none_or(|call| call.approval_id != Some(approval.id))
            || !approval_state_is_terminal(&approval.state)
            || approval.payload_purged_at.is_none()
            || approval.protected_resource_bindings.is_some()
            || approval.protected_action_preview.is_some()
        {
            return Ok(false);
        }
    }
    Ok(true)
}
