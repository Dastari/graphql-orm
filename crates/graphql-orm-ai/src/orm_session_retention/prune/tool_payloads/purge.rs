use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::MutationContext;

use super::super::context::{PruneLimits, SessionPruneTarget};
use super::apply::apply_tool_and_approval_purges;
use super::collect::collect_tool_payload_candidates;
use super::graph::validate_eligible_tool_graph;
use super::reconcile_leftovers::{LeftoverReconcileOutcome, reconcile_leftover_open_rows};
use crate::AiOrmBackend;
use crate::orm_session_retention::support::ToolPayloadRetentionMode;
use crate::orm_session_retention::tool_cleanup::purge_terminal_subscription_waits;

#[derive(Default)]
pub(in crate::orm_session_retention::prune) struct ToolPayloadPurgeOutcome {
    pub(in crate::orm_session_retention::prune) deleting_tool_payloads_purged: usize,
    pub(in crate::orm_session_retention::prune) deleting_approval_payloads_purged: usize,
    pub(in crate::orm_session_retention::prune) expired_tool_payloads_purged: usize,
    pub(in crate::orm_session_retention::prune) expired_approval_payloads_purged: usize,
    pub(in crate::orm_session_retention::prune) candidate_payloads_purged: usize,
    pub(in crate::orm_session_retention::prune) tool_payload_purge_blocked: bool,
    pub(in crate::orm_session_retention::prune) raw_payload_purge_blocked: bool,
}

pub(in crate::orm_session_retention::prune) async fn purge_tool_and_approval_payloads(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    target: &SessionPruneTarget,
    limits: &PruneLimits,
    now: i64,
    mode: Option<ToolPayloadRetentionMode>,
    filtering_excluded: bool,
) -> Result<ToolPayloadPurgeOutcome, OrmPublicError> {
    let mut outcome = ToolPayloadPurgeOutcome::default();

    if let Some(tool_payload_retention_mode) = mode {
        let mut phase_blocked = false;
        if let Some(mut collected) =
            collect_tool_payload_candidates(tx, target, limits, now, tool_payload_retention_mode)
                .await?
        {
            match reconcile_leftover_open_rows(
                tx,
                target.session.id,
                tool_payload_retention_mode,
                limits,
                now,
                filtering_excluded,
                &mut collected,
            )
            .await?
            {
                LeftoverReconcileOutcome::Blocked => {
                    phase_blocked = true;
                }
                LeftoverReconcileOutcome::Ready { partial_blocked } => {
                    if partial_blocked {
                        phase_blocked = true;
                    }
                    if let Some(eligible_approval_ids) = validate_eligible_tool_graph(
                        tx,
                        target.session.id,
                        tool_payload_retention_mode,
                        filtering_excluded,
                        &collected.calls,
                        &collected.approvals,
                        &collected.eligible_call_ids,
                    )
                    .await?
                    {
                        apply_tool_and_approval_purges(
                            tx,
                            target.session.id,
                            tool_payload_retention_mode,
                            collected,
                            &eligible_approval_ids,
                            now,
                            &mut outcome,
                        )
                        .await?;
                    } else {
                        phase_blocked = true;
                    }
                }
            }
        } else {
            phase_blocked = true;
        }
        if phase_blocked {
            record_phase_blocked(&mut outcome, tool_payload_retention_mode);
        }
    }

    finish_subscription_waits(tx, target, limits, now, filtering_excluded, outcome).await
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
    now: i64,
    filtering_excluded: bool,
    mut outcome: ToolPayloadPurgeOutcome,
) -> Result<ToolPayloadPurgeOutcome, OrmPublicError> {
    if target.deletion_cutoff_reached
        && !outcome.tool_payload_purge_blocked
        && !purge_terminal_subscription_waits(
            tx,
            target.session.id,
            limits.run_limit,
            limits.retention_query_page_size,
            now,
            filtering_excluded,
        )
        .await?
    {
        outcome.tool_payload_purge_blocked = true;
    }
    Ok(outcome)
}
