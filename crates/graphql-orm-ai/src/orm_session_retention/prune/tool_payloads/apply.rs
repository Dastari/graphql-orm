use std::collections::HashSet;

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use uuid::Uuid;

use super::collect::CollectedToolPayloads;
use super::purge::ToolPayloadPurgeOutcome;
use crate::AiOrmBackend;
use crate::orm_session_retention::support::ToolPayloadRetentionMode;
use crate::orm_session_retention::tool_cleanup::purge_native_candidate_payload;
use crate::persistence::{
    AiApprovalRecord, AiApprovalRecordWhereInput, AiToolCallRecord, AiToolCallRecordWhereInput,
    UpdateAiApprovalRecordInput, UpdateAiToolCallRecordInput,
};

pub(super) async fn apply_tool_and_approval_purges(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
    mode: ToolPayloadRetentionMode,
    collected: CollectedToolPayloads,
    eligible_approval_ids: &HashSet<Uuid>,
    now: i64,
    outcome: &mut ToolPayloadPurgeOutcome,
) -> Result<(), OrmPublicError> {
    purge_eligible_approvals(
        tx,
        session_id,
        mode,
        collected.approvals,
        eligible_approval_ids,
        now,
        outcome,
    )
    .await?;
    purge_eligible_tool_calls(
        tx,
        mode,
        collected.calls,
        &collected.eligible_call_ids,
        now,
        outcome,
    )
    .await
}

async fn purge_eligible_approvals(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
    mode: ToolPayloadRetentionMode,
    approvals: Vec<AiApprovalRecord>,
    eligible_approval_ids: &HashSet<Uuid>,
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
    Ok(())
}

async fn purge_eligible_tool_calls(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    mode: ToolPayloadRetentionMode,
    calls: Vec<AiToolCallRecord>,
    eligible_call_ids: &HashSet<Uuid>,
    now: i64,
    outcome: &mut ToolPayloadPurgeOutcome,
) -> Result<(), OrmPublicError> {
    for call in calls {
        if !eligible_call_ids.contains(&call.id) {
            continue;
        }
        let candidate_purged = purge_native_candidate_payload(tx, &call, now).await?;
        if candidate_purged {
            outcome.candidate_payloads_purged += 1;
        }
        if call.payload_purged_at.is_some() {
            continue;
        }
        let updated = tx
            .compare_and_swap::<AiToolCallRecord>(
                &call.id,
                call.row_version,
                AiToolCallRecordWhereInput {
                    run_id: Some(UuidFilter {
                        eq: Some(call.run_id),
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
