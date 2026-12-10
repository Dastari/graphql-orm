//! Tool-call cohort, step, and approval-grant consistency checks.

use std::collections::{HashMap, HashSet};

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::RetentionContext;
use uuid::Uuid;

use super::super::validation::{
    approval_state_is_terminal, tool_approval_states_match, tool_call_state_is_terminal,
    validate_approval, validate_tool_step,
};
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiApprovalRecord, AiBudgetReservationRecord, AiNativeApprovalCandidateRecord,
    AiRunCheckpointRetentionProjection, AiRunStepRecord, AiRunStepRecordWhereInput,
    AiToolCallRecord,
};

pub(super) struct ToolCohortValidation<'a> {
    pub(super) run_id: Uuid,
    pub(super) budget_id: Uuid,
    pub(super) budget: &'a AiBudgetReservationRecord,
    pub(super) source: &'a AiRunCheckpointRetentionProjection,
    pub(super) candidate: &'a AiNativeApprovalCandidateRecord,
    pub(super) session_id: Uuid,
    pub(super) raw_cutoff: i64,
    pub(super) calls: &'a [AiToolCallRecord],
    pub(super) approvals: &'a HashMap<Uuid, &'a AiApprovalRecord>,
}

pub(super) async fn verify_tool_cohort(
    tx: &mut RetentionContext<'_, AiOrmBackend>,
    ctx: &ToolCohortValidation<'_>,
) -> Result<bool, OrmPublicError> {
    let mut cohort = ctx
        .calls
        .iter()
        .filter(|call| {
            call.run_id == ctx.run_id && call.budget_reservation_id == Some(ctx.budget_id)
        })
        .collect::<Vec<_>>();
    cohort.sort_by_key(|call| call.tool_call_index);
    if cohort.is_empty() || cohort.len() > 256 {
        return Ok(false);
    }
    let Some(pending_index) = cohort.iter().position(|call| call.id == ctx.candidate.id) else {
        return Ok(false);
    };
    let mut provider_ids = HashSet::new();
    let mut ids = HashSet::new();
    for (index, call) in cohort.into_iter().enumerate() {
        if call.tool_call_index
            != i64::try_from(index).map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?
            || call.provider_response_id != ctx.source.provider_response_id
            || call.provider_kind.as_deref() != Some(ctx.budget.provider_kind.as_str())
            || call.provider_model.as_deref() != Some(ctx.budget.provider_model.as_str())
            || !provider_ids.insert(&call.provider_call_id)
            || !ids.insert(call.id)
            || (call.id != ctx.candidate.id && call.lease_generation != ctx.source.lease_generation)
            || !tool_call_state_is_terminal(&call.state)
            || call.completed_at.is_none_or(|at| at > ctx.raw_cutoff)
            || call.payload_purged_at.is_none()
            || call.protected_arguments.is_some()
            || call.protected_result.is_some()
            || (call.id == ctx.candidate.id && call.risk == "read_only")
            || (call.id != ctx.candidate.id
                && (call.approval_id.is_some()
                    || !matches!(
                        call.state.as_str(),
                        "completed" | "execution_failed" | "control_blocked"
                    )
                    || (call.state == "control_blocked"
                        && (index <= pending_index || call.risk == "read_only"))))
            || (index > pending_index
                && call.risk != "read_only"
                && call.state != "control_blocked")
        {
            return Ok(false);
        }
        let steps = tx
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
        if steps.len() != 1 || steps[0].step_kind != "application_tool" {
            return Ok(false);
        }
        validate_tool_step(&steps[0], call)?;
        let grant = call
            .approval_id
            .and_then(|id| ctx.approvals.get(&id).copied());
        if call.approval_id.is_some() != grant.is_some()
            || !tool_approval_states_match(call, grant)
            || grant.is_some_and(|grant| {
                grant.tool_call_id != call.id
                    || !approval_state_is_terminal(&grant.state)
                    || grant.payload_purged_at.is_none()
                    || grant.protected_resource_bindings.is_some()
                    || grant.protected_action_preview.is_some()
            })
        {
            return Ok(false);
        }
        if let Some(grant) = grant {
            validate_approval(grant, ctx.session_id)?;
        }
    }
    for approval in ctx.approvals.values() {
        if ids.contains(&approval.tool_call_id)
            && ctx
                .calls
                .iter()
                .find(|call| call.id == approval.tool_call_id)
                .is_none_or(|call| call.approval_id != Some(approval.id))
        {
            return Ok(false);
        }
    }
    Ok(true)
}
