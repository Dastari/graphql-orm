use std::collections::{HashMap, HashSet};

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use uuid::Uuid;

use super::super::support::{
    BoundedRetentionRows, RETENTION_BATCH_SIZE, ToolPayloadRetentionMode, bounded_retention_rows,
};
use super::super::tool_cleanup::{
    purge_native_candidate_payload, purge_terminal_subscription_waits,
};
use super::super::validation::{
    approval_state_is_terminal, tool_approval_states_match, tool_call_result_required,
    tool_call_state_is_terminal, validate_approval, validate_tool_call, validate_tool_step,
};
use super::context::{PruneLimits, SessionPruneTarget};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiApprovalRecord, AiApprovalRecordWhereInput, AiRunRecord, AiRunRecordWhereInput,
    AiRunStepRecord, AiRunStepRecordWhereInput, AiToolCallRecord, AiToolCallRecordWhereInput,
    UpdateAiApprovalRecordInput, UpdateAiToolCallRecordInput,
};
use crate::{AiOrmBackend, AiRunState};

#[derive(Default)]
pub(super) struct ToolPayloadPurgeOutcome {
    pub(super) deleting_tool_payloads_purged: usize,
    pub(super) deleting_approval_payloads_purged: usize,
    pub(super) expired_tool_payloads_purged: usize,
    pub(super) expired_approval_payloads_purged: usize,
    pub(super) tool_payload_purge_blocked: bool,
    pub(super) raw_payload_purge_blocked: bool,
}

pub(super) async fn purge_tool_and_approval_payloads(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    target: &SessionPruneTarget,
    limits: &PruneLimits,
    now: i64,
    mode: Option<ToolPayloadRetentionMode>,
) -> Result<ToolPayloadPurgeOutcome, OrmPublicError> {
    let mut outcome = ToolPayloadPurgeOutcome::default();
    let session = &target.session;

    if let Some(tool_payload_retention_mode) = mode {
        let raw_payload_cutoff = match tool_payload_retention_mode {
            ToolPayloadRetentionMode::DeletingSession => None,
            ToolPayloadRetentionMode::ExpiredRaw => Some(
                now.checked_sub(target.policy.raw_payload_retention_seconds)
                    .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?,
            ),
        };
        let mut phase_blocked = false;
        let maximum_runs = usize::try_from(limits.run_limit)
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
        let runs = bounded_retention_rows!(
            tx,
            AiRunRecord,
            AiRunRecordWhereInput {
                session_id: Some(UuidFilter {
                    eq: Some(session.id),
                    ..Default::default()
                }),
                ..Default::default()
            },
            maximum_runs,
            limits.retention_query_page_size
        );
        if runs.overflowed {
            phase_blocked = true;
        }
        let mut run_ids = Vec::with_capacity(runs.rows.len());
        let mut terminal_runs = HashSet::with_capacity(runs.rows.len());
        for run in &runs.rows {
            let state = AiRunState::from_persisted(&run.state)
                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
            if run.id.is_nil() || run.session_id != session.id || run.lease_generation < 0 {
                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
            }
            if state.is_terminal() || state == AiRunState::RecoveryRequired {
                terminal_runs.insert(run.id);
            } else if tool_payload_retention_mode == ToolPayloadRetentionMode::DeletingSession {
                phase_blocked = true;
            }
            run_ids.push(run.id);
        }
        if !phase_blocked {
            let calls = if run_ids.is_empty() {
                BoundedRetentionRows {
                    rows: Vec::new(),
                    overflowed: false,
                }
            } else {
                let maximum_calls = usize::try_from(limits.tool_call_limit)
                    .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                bounded_retention_rows!(
                    tx,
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
            if calls.overflowed {
                phase_blocked = true;
            }
            let mut eligible_call_ids = HashSet::new();
            if !phase_blocked {
                for call in &calls.rows {
                    validate_tool_call(call, &run_ids)?;
                    match tool_payload_retention_mode {
                        ToolPayloadRetentionMode::DeletingSession => {
                            if !tool_call_state_is_terminal(&call.state) {
                                phase_blocked = true;
                                break;
                            }
                            eligible_call_ids.insert(call.id);
                        }
                        ToolPayloadRetentionMode::ExpiredRaw => {
                            if tool_call_state_is_terminal(&call.state)
                                && terminal_runs.contains(&call.run_id)
                            {
                                let Some(completed_at) = call.completed_at else {
                                    phase_blocked = true;
                                    break;
                                };
                                if raw_payload_cutoff.is_some_and(|cutoff| completed_at <= cutoff) {
                                    eligible_call_ids.insert(call.id);
                                }
                            }
                        }
                    }
                }
            }
            let approvals = if !phase_blocked
                && (tool_payload_retention_mode == ToolPayloadRetentionMode::DeletingSession
                    || !eligible_call_ids.is_empty())
            {
                let maximum_approvals = usize::try_from(limits.approval_limit)
                    .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                bounded_retention_rows!(
                    tx,
                    AiApprovalRecord,
                    AiApprovalRecordWhereInput {
                        session_id: Some(UuidFilter {
                            eq: Some(session.id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                    maximum_approvals,
                    limits.retention_query_page_size
                )
            } else {
                BoundedRetentionRows {
                    rows: Vec::new(),
                    overflowed: false,
                }
            };
            if approvals.overflowed {
                phase_blocked = true;
            }
            if !phase_blocked {
                if let Some(eligible_approval_ids) = validate_eligible_tool_graph(
                    tx,
                    session.id,
                    tool_payload_retention_mode,
                    &calls.rows,
                    &approvals.rows,
                    &eligible_call_ids,
                )
                .await?
                {
                    apply_tool_and_approval_purges(
                        tx,
                        session.id,
                        tool_payload_retention_mode,
                        &run_ids,
                        approvals.rows,
                        calls.rows,
                        &eligible_approval_ids,
                        &eligible_call_ids,
                        now,
                        &mut outcome,
                    )
                    .await?;
                } else {
                    phase_blocked = true;
                }
            }
        }
        if phase_blocked {
            record_phase_blocked(&mut outcome, tool_payload_retention_mode);
        }
    }

    finish_subscription_waits(tx, target, limits, outcome).await
}

fn record_phase_blocked(outcome: &mut ToolPayloadPurgeOutcome, mode: ToolPayloadRetentionMode) {
    match mode {
        ToolPayloadRetentionMode::DeletingSession => {
            outcome.tool_payload_purge_blocked = true;
        }
        ToolPayloadRetentionMode::ExpiredRaw => {
            outcome.raw_payload_purge_blocked = true;
        }
    }
}

async fn finish_subscription_waits(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    target: &SessionPruneTarget,
    limits: &PruneLimits,
    mut outcome: ToolPayloadPurgeOutcome,
) -> Result<ToolPayloadPurgeOutcome, OrmPublicError> {
    if target.deletion_cutoff_reached
        && !outcome.tool_payload_purge_blocked
        && !purge_terminal_subscription_waits(
            tx,
            target.session.id,
            limits.retention_query_page_size,
        )
        .await?
    {
        outcome.tool_payload_purge_blocked = true;
    }
    Ok(outcome)
}

async fn validate_eligible_tool_graph(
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

#[allow(clippy::too_many_arguments)]
async fn apply_tool_and_approval_purges(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
    mode: ToolPayloadRetentionMode,
    run_ids: &[Uuid],
    approvals: Vec<AiApprovalRecord>,
    calls: Vec<AiToolCallRecord>,
    eligible_approval_ids: &HashSet<Uuid>,
    eligible_call_ids: &HashSet<Uuid>,
    now: i64,
    outcome: &mut ToolPayloadPurgeOutcome,
) -> Result<(), OrmPublicError> {
    for approval in approvals {
        if !eligible_approval_ids.contains(&approval.id) {
            continue;
        }
        if approval.payload_purged_at.is_some() {
            continue;
        }
        let updated = tx
            .compare_and_swap::<AiApprovalRecord>(
                &approval.id,
                approval.row_version,
                AiApprovalRecordWhereInput {
                    session_id: Some(UuidFilter {
                        eq: Some(session_id),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                UpdateAiApprovalRecordInput {
                    protected_resource_bindings: Some(None),
                    protected_action_preview: Some(None),
                    payload_purged_at: Some(Some(now)),
                    ..Default::default()
                },
            )
            .await
            .map_err(OrmPublicError::from)?;
        if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        match mode {
            ToolPayloadRetentionMode::DeletingSession => {
                outcome.deleting_approval_payloads_purged += 1;
            }
            ToolPayloadRetentionMode::ExpiredRaw => {
                outcome.expired_approval_payloads_purged += 1;
            }
        }
    }
    for call in calls {
        if !eligible_call_ids.contains(&call.id) {
            continue;
        }
        purge_native_candidate_payload(tx, &call, now).await?;
        if call.payload_purged_at.is_some() {
            continue;
        }
        let updated = tx
            .compare_and_swap::<AiToolCallRecord>(
                &call.id,
                call.row_version,
                AiToolCallRecordWhereInput {
                    run_id: Some(UuidFilter {
                        in_list: Some(run_ids.to_vec()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                UpdateAiToolCallRecordInput {
                    protected_arguments: Some(None),
                    protected_result: Some(None),
                    protected_result_source: Some(None),
                    payload_purged_at: Some(Some(now)),
                    ..Default::default()
                },
            )
            .await
            .map_err(OrmPublicError::from)?;
        if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        match mode {
            ToolPayloadRetentionMode::DeletingSession => {
                outcome.deleting_tool_payloads_purged += 1;
            }
            ToolPayloadRetentionMode::ExpiredRaw => {
                outcome.expired_tool_payloads_purged += 1;
            }
        }
    }
    Ok(())
}
