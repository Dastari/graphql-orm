use std::collections::HashMap;

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{IntFilter, StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{MutationLimit, OrderDirection, RetentionPurgeOutcome};
use uuid::Uuid;

use super::service::OrmAiSessionRetentionService;
use super::support::{
    BoundedRetentionRows, DeletingRunCheckpointPurgeOutcome, bounded_retention_rows,
    retention_query_page_size,
};
use super::validation::{
    approval_state_is_terminal, proposal_state_is_terminal, run_state_is_retention_closed,
    session_scope, tool_approval_states_match, tool_call_state_is_terminal, valid_policy,
    validate_approval, validate_proposal, validate_proposal_item, validate_session,
    validate_tool_call, validate_tool_step,
};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_transaction;
use crate::persistence::*;
use crate::{AiError, AiOrmBackend, AiRunState};

impl OrmAiSessionRetentionService {
    pub(super) async fn purge_run_checkpoints(
        &self,
        session_id: Uuid,
        now: i64,
    ) -> Result<DeletingRunCheckpointPurgeOutcome, AiError> {
        let retention_query_page_size = retention_query_page_size(&self.database)?;
        let proposal_limit = i64::try_from(self.limits.maximum_proposals_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid proposal limit".to_owned()))?;
        let proposal_item_limit = i64::try_from(self.limits.maximum_proposal_items_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid proposal-item limit".to_owned()))?;
        let tool_call_limit = i64::try_from(self.limits.maximum_tool_calls_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid tool-call limit".to_owned()))?;
        let approval_limit = i64::try_from(self.limits.maximum_approvals_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid approval limit".to_owned()))?;
        let run_limit = i64::try_from(self.limits.maximum_runs_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid run limit".to_owned()))?;
        let checkpoint_limit = i64::try_from(self.limits.maximum_run_checkpoints_per_session)
            .map_err(|_| {
                AiError::InvalidConfiguration("invalid run checkpoint limit".to_owned())
            })?;
        self.database
            .retention_transaction(move |maintenance| {
                Box::pin(async move {
                    let session = maintenance
                        .query::<AiSessionRecord>()
                        .filter(AiSessionRecordWhereInput {
                            id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(2)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if session.len() != 1 {
                        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                    }
                    let session = &session[0];
                    validate_session(session)?;
                    if session.state != "deleting" {
                        return Ok(DeletingRunCheckpointPurgeOutcome::Blocked);
                    }
                    let scope = session_scope(session);
                    let exact_scope_key = crate::ai_scope_key(&scope);
                    let policies = maintenance
                        .query::<AiRetentionPolicyRecord>()
                        .filter(AiRetentionPolicyRecordWhereInput {
                            scope_key: Some(StringFilter {
                                eq: Some(exact_scope_key.clone()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(2)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if policies.len() > 1 {
                        return Err(OrmPublicError::new(
                            OrmErrorCode::AuthorizationMisconfigured,
                        ));
                    }
                    let Some(policy) = policies.into_iter().next() else {
                        return Ok(DeletingRunCheckpointPurgeOutcome::Blocked);
                    };
                    if !valid_policy(&policy, &scope, &exact_scope_key) {
                        return Ok(DeletingRunCheckpointPurgeOutcome::Blocked);
                    }
                    let deleted_at = session
                        .deleted_at
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let cutoff = deleted_at
                        .checked_add(policy.deleted_content_purge_seconds)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    if cutoff > now {
                        return Ok(DeletingRunCheckpointPurgeOutcome::Blocked);
                    }

                    let remaining_events = maintenance
                        .query::<AiSessionEventRecord>()
                        .filter(AiSessionEventRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let remaining_context = maintenance
                        .query::<AiContextCheckpointRecord>()
                        .filter(AiContextCheckpointRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let maximum_proposals = usize::try_from(proposal_limit)
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let remaining_proposals = bounded_retention_rows!(
                        maintenance,
                        AiProposalRecord,
                        AiProposalRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                        maximum_proposals,
                        retention_query_page_size
                    );
                    if remaining_proposals.overflowed {
                        return Ok(DeletingRunCheckpointPurgeOutcome::Blocked);
                    }
                    let maximum_proposal_items = usize::try_from(proposal_item_limit)
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let mut proposal_item_count = 0usize;
                    for proposal in remaining_proposals.rows {
                        validate_proposal(&proposal, session)?;
                        if proposal.payload_purged_at.is_none()
                            || proposal.protected_payload.is_some()
                            || proposal.source_references.is_some()
                            || !proposal_state_is_terminal(&proposal, now)
                        {
                            return Ok(DeletingRunCheckpointPurgeOutcome::Blocked);
                        }
                        let proposal_runs = maintenance
                            .query::<AiRunRecord>()
                            .filter(AiRunRecordWhereInput {
                                id: Some(UuidFilter {
                                    eq: Some(proposal.run_id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(2)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        if proposal_runs.len() != 1 {
                            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                        }
                        let proposal_run = &proposal_runs[0];
                        if proposal_run.session_id != session_id
                            || !AiRunState::from_persisted(&proposal_run.state)
                                .is_some_and(run_state_is_retention_closed)
                        {
                            return Ok(DeletingRunCheckpointPurgeOutcome::Blocked);
                        }
                        let remaining_items = maximum_proposal_items
                            .checked_sub(proposal_item_count)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let items = bounded_retention_rows!(
                            maintenance,
                            AiProposalItemRecord,
                            AiProposalItemRecordWhereInput {
                                proposal_id: Some(UuidFilter {
                                    eq: Some(proposal.id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                            remaining_items,
                            retention_query_page_size
                        );
                        if items.overflowed {
                            return Ok(DeletingRunCheckpointPurgeOutcome::Blocked);
                        }
                        proposal_item_count = proposal_item_count
                            .checked_add(items.rows.len())
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        for (index, item) in items.rows.iter().enumerate() {
                            validate_proposal_item(item, proposal.id, index)?;
                            if item.protected_suggested_value.is_some()
                                || item.protected_rationale.is_some()
                                || item.source_references.is_some()
                                || item.protected_review_value.is_some()
                            {
                                return Ok(DeletingRunCheckpointPurgeOutcome::Blocked);
                            }
                        }
                    }
                    let remaining_message_content = maintenance
                        .query::<AiMessageRecord>()
                        .filter(AiMessageRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            content_purged_at: Some(IntFilter {
                                is_null: Some(true),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let remaining_attachments = maintenance
                        .query::<AiAttachmentRecord>()
                        .filter(AiAttachmentRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !remaining_events.is_empty()
                        || !remaining_context.is_empty()
                        || !remaining_message_content.is_empty()
                        || !remaining_attachments.is_empty()
                    {
                        return Ok(DeletingRunCheckpointPurgeOutcome::Blocked);
                    }

                    let maximum_runs = usize::try_from(run_limit)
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
                        retention_query_page_size
                    );
                    if runs.overflowed {
                        return Ok(DeletingRunCheckpointPurgeOutcome::Blocked);
                    }
                    let mut run_fences = HashMap::with_capacity(runs.rows.len());
                    for run in runs.rows {
                        let state = AiRunState::from_persisted(&run.state)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        if run.id.is_nil()
                            || run.session_id != session_id
                            || run.lease_generation < 0
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                        }
                        if !run_state_is_retention_closed(state)
                            || run.latest_checkpoint_id.is_some()
                        {
                            return Ok(DeletingRunCheckpointPurgeOutcome::Blocked);
                        }
                        run_fences.insert(run.id, run.lease_generation);
                    }
                    let run_ids = run_fences.keys().copied().collect::<Vec<_>>();
                    let maximum_calls = usize::try_from(tool_call_limit)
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
                            retention_query_page_size
                        )
                    };
                    let maximum_approvals = usize::try_from(approval_limit)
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
                        retention_query_page_size
                    );
                    if calls.overflowed || approvals.overflowed {
                        return Ok(DeletingRunCheckpointPurgeOutcome::Blocked);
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
                            return Ok(DeletingRunCheckpointPurgeOutcome::Blocked);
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
                            return Ok(DeletingRunCheckpointPurgeOutcome::Blocked);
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
                            return Ok(DeletingRunCheckpointPurgeOutcome::Blocked);
                        }
                    }
                    if run_fences.is_empty() {
                        return Ok(DeletingRunCheckpointPurgeOutcome::Verified { deleted: 0 });
                    }

                    let checkpoints = maintenance
                        .project::<AiRunCheckpointRetentionProjection>()
                        .filter(AiRunCheckpointRecordWhereInput {
                            run_id: Some(UuidFilter {
                                in_list: Some(run_fences.keys().copied().collect()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .order_by(AiRunCheckpointRecordOrderByInput {
                            created_at: Some(OrderDirection::Asc),
                            id: Some(OrderDirection::Asc),
                        })
                        .internal_limit(checkpoint_limit)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let mut checkpoint_ids = Vec::with_capacity(checkpoints.len());
                    for checkpoint in checkpoints {
                        if checkpoint.id.is_nil()
                            || run_fences.get(&checkpoint.run_id)
                                != Some(&checkpoint.lease_generation)
                            || checkpoint.attempt_id.is_nil()
                            || checkpoint.checkpoint_kind.trim().is_empty()
                            || checkpoint.checkpoint_kind.len() > 128
                            || checkpoint.checkpoint_hash.trim().is_empty()
                            || checkpoint.checkpoint_hash.len() > 512
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                        }
                        checkpoint_ids.push(checkpoint.id);
                    }
                    if checkpoint_ids.is_empty() {
                        return Ok(DeletingRunCheckpointPurgeOutcome::Verified { deleted: 0 });
                    }
                    let maximum = u32::try_from(checkpoint_ids.len())
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let outcome = purge_checkpoint_rows(
                        maintenance,
                        AiRunCheckpointRecordWhereInput {
                            id: Some(UuidFilter {
                                in_list: Some(checkpoint_ids),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                        MutationLimit::new(maximum)?,
                    )
                    .await?;
                    let RetentionPurgeOutcome::Purged { affected } = outcome else {
                        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                    };
                    if affected != maximum {
                        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                    }
                    maintenance
                        .insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                            actor_principal_kind: "system".to_owned(),
                            actor_subject: "session-retention".to_owned(),
                            action: "purge_session_run_checkpoints".to_owned(),
                            resource_kind: "ai_session".to_owned(),
                            resource_reference: session_id.to_string(),
                            outcome: "allowed".to_owned(),
                            reason_code: "session_deletion_retention_expired".to_owned(),
                            correlation_id: Uuid::new_v4().to_string(),
                            causation_id: None,
                            policy_version: Some(format!("{}:{}", policy.id, policy.row_version)),
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                    Ok(DeletingRunCheckpointPurgeOutcome::Verified {
                        deleted: usize::try_from(affected)
                            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?,
                    })
                })
            })
            .await
            .map_err(map_transaction)
    }
}

pub(super) async fn purge_checkpoint_rows(
    maintenance: &mut graphql_orm::graphql::orm::RetentionContext<'_, AiOrmBackend>,
    filter: AiRunCheckpointRecordWhereInput,
    limit: MutationLimit,
) -> Result<RetentionPurgeOutcome, OrmPublicError> {
    #[cfg(not(feature = "_mssql"))]
    return maintenance
        .purge::<AiRunCheckpointRecord>(filter, limit)
        .await
        .map_err(OrmPublicError::from);
    #[cfg(feature = "_mssql")]
    {
        let _ = (maintenance, filter, limit);
        Err(OrmPublicError::with_message(
            OrmErrorCode::ServiceUnavailable,
            "SQL Server does not support append-only checkpoint purge",
        ))
    }
}
