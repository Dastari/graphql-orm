use std::collections::{HashMap, HashSet};

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{IntFilter, StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use uuid::Uuid;

use super::provider_session::retire_purged_provider_session;
use super::service::OrmAiSessionRetentionService;
use super::support::{
    BoundedRetentionRows, RETENTION_BATCH_SIZE, SessionPruneOutcome, ToolPayloadRetentionMode,
    bounded_retention_rows, delete_ids_exact, retention_query_page_size,
};
use super::tool_cleanup::{purge_native_candidate_payload, purge_terminal_subscription_waits};
use super::validation::{
    approval_state_is_terminal, attachment_artifact_cleanup_pending,
    attachment_artifact_ready_for_metadata_delete, attachment_cleanup_pending,
    attachment_ready_for_metadata_delete, proposal_state_is_terminal,
    run_state_is_retention_closed, session_scope, tool_approval_states_match,
    tool_call_result_required, tool_call_state_is_terminal, valid_policy, validate_approval,
    validate_attachment, validate_attachment_artifact, validate_message, validate_proposal,
    validate_proposal_item, validate_session, validate_tool_call, validate_tool_step,
};
use crate::orm_provider_session::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_transaction;
use crate::persisted_state::{
    AttachmentArtifactCleanupState, AttachmentProcessingState, AttachmentQuarantineState,
};
use crate::persistence::*;
use crate::{AiError, AiRunState};

impl OrmAiSessionRetentionService {
    pub(super) async fn prune_session(
        &self,
        candidate: AiSessionRecord,
        now: i64,
    ) -> Result<SessionPruneOutcome, AiError> {
        let retention_query_page_size = retention_query_page_size(&self.database)?;
        let event_limit = i64::try_from(self.limits.maximum_live_delta_events_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid event limit".to_owned()))?;
        let inbox_event_limit = i64::try_from(self.limits.maximum_inbox_events_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid inbox event limit".to_owned()))?;
        let context_checkpoint_limit =
            i64::try_from(self.limits.maximum_context_checkpoints_per_session).map_err(|_| {
                AiError::InvalidConfiguration("invalid context checkpoint limit".to_owned())
            })?;
        let message_limit = i64::try_from(self.limits.maximum_messages_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid message limit".to_owned()))?;
        let proposal_limit = i64::try_from(self.limits.maximum_proposals_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid proposal limit".to_owned()))?;
        let proposal_item_limit = i64::try_from(self.limits.maximum_proposal_items_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid proposal-item limit".to_owned()))?;
        let tool_call_limit = i64::try_from(self.limits.maximum_tool_calls_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid tool-call limit".to_owned()))?;
        let approval_limit = i64::try_from(self.limits.maximum_approvals_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid approval limit".to_owned()))?;
        let attachment_limit = i64::try_from(self.limits.maximum_attachments_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid attachment limit".to_owned()))?;
        let attachment_artifact_limit =
            i64::try_from(self.limits.maximum_attachment_artifacts_per_session).map_err(|_| {
                AiError::InvalidConfiguration("invalid attachment-artifact limit".to_owned())
            })?;
        let run_limit = i64::try_from(self.limits.maximum_runs_per_session)
            .map_err(|_| AiError::InvalidConfiguration("invalid run limit".to_owned()))?;
        let maximum_blocks = self.limits.maximum_message_blocks_per_session;
        let maximum_context_checkpoints = self.limits.maximum_context_checkpoints_per_session;
        let result = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let session = tx
                        .find_by_id::<AiSessionRecord>(&candidate.id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if session.row_version != candidate.row_version {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    validate_session(&session)?;
                    let scope = session_scope(&session);
                    let exact_scope_key = crate::ai_scope_key(&scope);
                    let policies = tx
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
                        return Ok(SessionPruneOutcome::NotReady);
                    };
                    if !valid_policy(&policy, &scope, &exact_scope_key) {
                        return Ok(SessionPruneOutcome::NotReady);
                    }

                    let deletion_cutoff_reached = if session.state == "deleting" {
                        let deleted_at = session
                            .deleted_at
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let cutoff = deleted_at
                            .checked_add(policy.deleted_content_purge_seconds)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        cutoff <= now
                    } else {
                        false
                    };
                    let delta_cutoff = now
                        .checked_sub(policy.delta_retention_seconds)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let event_rows = tx
                        .query::<AiSessionEventRecord>()
                        .filter(AiSessionEventRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session.id),
                                ..Default::default()
                            }),
                            event_type: (!deletion_cutoff_reached).then(|| StringFilter {
                                in_list: Some(vec![
                                    "provider_live_delta".to_owned(),
                                    "provider_activity".to_owned(),
                                ]),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .default_order()
                        .internal_limit(event_limit)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let mut previous_event_sequence = None;
                    let mut event_ids = Vec::new();
                    for row in event_rows {
                        if row.session_id != session.id
                            || (!deletion_cutoff_reached
                                && !matches!(
                                    row.event_type.as_str(),
                                    "provider_live_delta" | "provider_activity"
                                ))
                            || row.sequence <= 0
                            || row.sequence > session.stream_head
                            || previous_event_sequence.is_some_and(|value| row.sequence <= value)
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                        }
                        previous_event_sequence = Some(row.sequence);
                        if deletion_cutoff_reached || row.created_at <= delta_cutoff {
                            event_ids.push(row.id);
                        }
                    }
                    let deleting_session_events_deleted = if deletion_cutoff_reached {
                        event_ids.len()
                    } else {
                        0
                    };
                    let live_delta_events_deleted = if deletion_cutoff_reached {
                        0
                    } else {
                        event_ids.len()
                    };

                    let inbox_event_rows = if deletion_cutoff_reached {
                        tx.query::<AiInboxEventRecord>()
                            .filter(AiInboxEventRecordWhereInput {
                                session_id: Some(UuidFilter {
                                    eq: Some(session.id),
                                    ..Default::default()
                                }),
                                payload_purged_at: Some(IntFilter {
                                    is_null: Some(true),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .default_order()
                            .internal_limit(inbox_event_limit)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?
                    } else {
                        Vec::new()
                    };
                    let mut inbox_events = Vec::with_capacity(inbox_event_rows.len());
                    let mut previous_inbox_sequence = None;
                    for event in inbox_event_rows {
                        if event.id.is_nil()
                            || event.session_id != Some(session.id)
                            || event.principal_kind != session.owner_principal_kind
                            || event.principal_subject != session.owner_subject
                            || event.scope_key != exact_scope_key
                            || event.scope_kind != session.scope_kind
                            || event.scope_id != session.scope_id
                            || event.tenant_id != session.tenant_id
                            || event.sequence <= 0
                            || event.protected_payload.is_none()
                            || event.payload_purged_at.is_some()
                            || previous_inbox_sequence
                                .is_some_and(|sequence| event.sequence <= sequence)
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                        }
                        previous_inbox_sequence = Some(event.sequence);
                        inbox_events.push(event);
                    }
                    let deleting_session_inbox_payloads_purged = inbox_events.len();

                    let context_checkpoint_rows = if deletion_cutoff_reached {
                        tx.query::<AiContextCheckpointRecord>()
                            .filter(AiContextCheckpointRecordWhereInput {
                                session_id: Some(UuidFilter {
                                    eq: Some(session.id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .default_order()
                            .internal_limit(context_checkpoint_limit)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?
                    } else {
                        Vec::new()
                    };
                    let mut context_checkpoint_ids = Vec::new();
                    for checkpoint in context_checkpoint_rows {
                        if checkpoint.id.is_nil()
                            || checkpoint.session_id != session.id
                            || checkpoint.through_sequence <= 0
                            || checkpoint.through_sequence > session.message_head
                            || checkpoint.source_hash.trim().is_empty()
                            || checkpoint.source_hash.len() > 512
                            || checkpoint.token_estimate < 0
                            || checkpoint.provider_kind.trim().is_empty()
                            || checkpoint.provider_model.trim().is_empty()
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                        }
                        context_checkpoint_ids.push(checkpoint.id);
                    }
                    let deleting_session_context_checkpoints_deleted = context_checkpoint_ids.len();

                    let mut proposal_payloads_purged = 0usize;
                    let mut proposal_payload_purge_blocked = false;
                    if deletion_cutoff_reached
                        && inbox_events.is_empty()
                        && context_checkpoint_ids.is_empty()
                    {
                        let maximum_proposals = usize::try_from(proposal_limit)
                            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let proposals = bounded_retention_rows!(
                            tx,
                            AiProposalRecord,
                            AiProposalRecordWhereInput {
                                session_id: Some(UuidFilter {
                                    eq: Some(session.id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                            maximum_proposals,
                            retention_query_page_size
                        );
                        if proposals.overflowed {
                            proposal_payload_purge_blocked = true;
                        } else {
                            let maximum_items = usize::try_from(proposal_item_limit)
                                .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            let mut proposal_groups = Vec::with_capacity(proposals.rows.len());
                            let mut item_count = 0usize;
                            for proposal in proposals.rows {
                                validate_proposal(&proposal, &session)?;
                                let remaining_items =
                                    maximum_items.checked_sub(item_count).ok_or_else(|| {
                                        OrmPublicError::new(OrmErrorCode::InternalError)
                                    })?;
                                let items = bounded_retention_rows!(
                                    tx,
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
                                    proposal_payload_purge_blocked = true;
                                    break;
                                }
                                item_count =
                                    item_count.checked_add(items.rows.len()).ok_or_else(|| {
                                        OrmPublicError::new(OrmErrorCode::InternalError)
                                    })?;
                                for (index, item) in items.rows.iter().enumerate() {
                                    validate_proposal_item(item, proposal.id, index)?;
                                }
                                proposal_groups.push((proposal, items.rows));
                            }
                            if !proposal_payload_purge_blocked {
                                let proposal_run_ids = proposal_groups
                                    .iter()
                                    .map(|(proposal, _)| proposal.run_id)
                                    .collect::<HashSet<_>>()
                                    .into_iter()
                                    .collect::<Vec<_>>();
                                let mut proposal_runs_by_id =
                                    HashMap::with_capacity(proposal_run_ids.len());
                                for chunk in proposal_run_ids.chunks(RETENTION_BATCH_SIZE) {
                                    let rows = tx
                                        .query::<AiRunRecord>()
                                        .filter(AiRunRecordWhereInput {
                                            id: Some(UuidFilter {
                                                in_list: Some(chunk.to_vec()),
                                                ..Default::default()
                                            }),
                                            ..Default::default()
                                        })
                                        .internal_limit(
                                            i64::try_from(chunk.len()).map_err(|_| {
                                                OrmPublicError::new(OrmErrorCode::InternalError)
                                            })?,
                                        )
                                        .fetch_all()
                                        .await
                                        .map_err(OrmPublicError::from)?;
                                    for run in rows {
                                        proposal_runs_by_id.insert(run.id, run);
                                    }
                                }
                                for (proposal, items) in &proposal_groups {
                                    let Some(run) = proposal_runs_by_id.get(&proposal.run_id)
                                    else {
                                        return Err(OrmPublicError::new(
                                            OrmErrorCode::InternalError,
                                        ));
                                    };
                                    let run_state = AiRunState::from_persisted(&run.state)
                                        .ok_or_else(|| {
                                            OrmPublicError::new(OrmErrorCode::InternalError)
                                        })?;
                                    if run.session_id != session.id
                                        || !run_state_is_retention_closed(run_state)
                                    {
                                        proposal_payload_purge_blocked = true;
                                        break;
                                    }
                                    if proposal.payload_purged_at.is_some() {
                                        if proposal.protected_payload.is_some()
                                            || proposal.source_references.is_some()
                                            || !proposal_state_is_terminal(proposal, now)
                                            || items.iter().any(|item| {
                                                item.protected_suggested_value.is_some()
                                                    || item.protected_rationale.is_some()
                                                    || item.source_references.is_some()
                                                    || item.protected_review_value.is_some()
                                            })
                                        {
                                            return Err(OrmPublicError::new(
                                                OrmErrorCode::InternalError,
                                            ));
                                        }
                                        continue;
                                    }
                                    if proposal.protected_payload.is_none()
                                        || proposal.source_references.is_none()
                                        || !proposal_state_is_terminal(proposal, now)
                                    {
                                        proposal_payload_purge_blocked = true;
                                        break;
                                    }
                                }
                            }
                            if !proposal_payload_purge_blocked {
                                for (proposal, items) in proposal_groups {
                                    if proposal.payload_purged_at.is_some() {
                                        continue;
                                    }
                                    for item in items {
                                        let updated = tx
                                            .compare_and_swap::<AiProposalItemRecord>(
                                                &item.id,
                                                item.row_version,
                                                AiProposalItemRecordWhereInput {
                                                    proposal_id: Some(UuidFilter {
                                                        eq: Some(proposal.id),
                                                        ..Default::default()
                                                    }),
                                                    ..Default::default()
                                                },
                                                UpdateAiProposalItemRecordInput {
                                                    protected_suggested_value: Some(None),
                                                    protected_rationale: Some(None),
                                                    source_references: Some(None),
                                                    protected_review_value: Some(None),
                                                    ..Default::default()
                                                },
                                            )
                                            .await
                                            .map_err(OrmPublicError::from)?;
                                        if !matches!(updated, ConditionalUpdateOutcome::Updated(_))
                                        {
                                            return Err(OrmPublicError::new(
                                                OrmErrorCode::Conflict,
                                            ));
                                        }
                                    }
                                    let updated = tx
                                        .compare_and_swap::<AiProposalRecord>(
                                            &proposal.id,
                                            proposal.row_version,
                                            AiProposalRecordWhereInput {
                                                session_id: Some(UuidFilter {
                                                    eq: Some(session.id),
                                                    ..Default::default()
                                                }),
                                                ..Default::default()
                                            },
                                            UpdateAiProposalRecordInput {
                                                protected_payload: Some(None),
                                                source_references: Some(None),
                                                payload_purged_at: Some(Some(now)),
                                                state: (proposal.state == "pending_review")
                                                    .then(|| "expired".to_owned()),
                                                ..Default::default()
                                            },
                                        )
                                        .await
                                        .map_err(OrmPublicError::from)?;
                                    if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                    }
                                    proposal_payloads_purged += 1;
                                }
                            }
                        }
                    }

                    let mut deleting_tool_payloads_purged = 0usize;
                    let mut deleting_approval_payloads_purged = 0usize;
                    let mut expired_tool_payloads_purged = 0usize;
                    let mut expired_approval_payloads_purged = 0usize;
                    let mut tool_payload_purge_blocked = false;
                    let mut raw_payload_purge_blocked = false;
                    let tool_payload_retention_mode = if deletion_cutoff_reached
                        && context_checkpoint_ids.is_empty()
                        && proposal_payloads_purged == 0
                        && !proposal_payload_purge_blocked
                    {
                        Some(ToolPayloadRetentionMode::DeletingSession)
                    } else if !deletion_cutoff_reached {
                        Some(ToolPayloadRetentionMode::ExpiredRaw)
                    } else {
                        None
                    };
                    if let Some(tool_payload_retention_mode) = tool_payload_retention_mode {
                        let raw_payload_cutoff = match tool_payload_retention_mode {
                            ToolPayloadRetentionMode::DeletingSession => None,
                            ToolPayloadRetentionMode::ExpiredRaw => Some(
                                now.checked_sub(policy.raw_payload_retention_seconds)
                                    .ok_or_else(|| {
                                        OrmPublicError::new(OrmErrorCode::InternalError)
                                    })?,
                            ),
                        };
                        let mut phase_blocked = false;
                        let maximum_runs = usize::try_from(run_limit)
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
                            retention_query_page_size
                        );
                        if runs.overflowed {
                            phase_blocked = true;
                        }
                        let mut run_ids = Vec::with_capacity(runs.rows.len());
                        let mut terminal_runs = HashSet::with_capacity(runs.rows.len());
                        for run in &runs.rows {
                            let state = AiRunState::from_persisted(&run.state)
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            if run.id.is_nil()
                                || run.session_id != session.id
                                || run.lease_generation < 0
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            }
                            if state.is_terminal() || state == AiRunState::RecoveryRequired {
                                terminal_runs.insert(run.id);
                            } else if tool_payload_retention_mode
                                == ToolPayloadRetentionMode::DeletingSession
                            {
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
                                let maximum_calls =
                                    usize::try_from(tool_call_limit).map_err(|_| {
                                        OrmPublicError::new(OrmErrorCode::InternalError)
                                    })?;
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
                                    retention_query_page_size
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
                                                if raw_payload_cutoff
                                                    .is_some_and(|cutoff| completed_at <= cutoff)
                                                {
                                                    eligible_call_ids.insert(call.id);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            let approvals = if !phase_blocked
                                && (tool_payload_retention_mode
                                    == ToolPayloadRetentionMode::DeletingSession
                                    || !eligible_call_ids.is_empty())
                            {
                                let maximum_approvals =
                                    usize::try_from(approval_limit).map_err(|_| {
                                        OrmPublicError::new(OrmErrorCode::InternalError)
                                    })?;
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
                                    retention_query_page_size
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
                                let mut steps_by_id =
                                    HashMap::with_capacity(eligible_call_ids.len());
                                let eligible_call_id_list =
                                    eligible_call_ids.iter().copied().collect::<Vec<_>>();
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
                                            i64::try_from(chunk.len()).map_err(|_| {
                                                OrmPublicError::new(OrmErrorCode::InternalError)
                                            })?,
                                        )
                                        .fetch_all()
                                        .await
                                        .map_err(OrmPublicError::from)?;
                                    for step in rows {
                                        steps_by_id.insert(step.id, step);
                                    }
                                }
                                let mut eligible_approval_ids = HashSet::new();
                                for call in &calls.rows {
                                    if !eligible_call_ids.contains(&call.id) {
                                        continue;
                                    }
                                    let Some(step) = steps_by_id.get(&call.id) else {
                                        return Err(OrmPublicError::new(
                                            OrmErrorCode::InternalError,
                                        ));
                                    };
                                    validate_tool_step(step, call)?;
                                    let approval = call
                                        .approval_id
                                        .and_then(|approval_id| approvals_by_id.get(&approval_id))
                                        .copied();
                                    if call.approval_id.is_some() != approval.is_some()
                                        || approval.is_some_and(|approval| {
                                            approval.tool_call_id != call.id
                                        })
                                        || !tool_approval_states_match(call, approval)
                                    {
                                        phase_blocked = true;
                                        break;
                                    }
                                    if let Some(approval) = approval {
                                        validate_approval(approval, session.id)?;
                                        if !approval_state_is_terminal(&approval.state) {
                                            phase_blocked = true;
                                            break;
                                        }
                                        eligible_approval_ids.insert(approval.id);
                                    }
                                    if call.payload_purged_at.is_some() {
                                        if call.protected_arguments.is_some()
                                            || call.protected_result.is_some()
                                            || approval.is_some_and(|approval| {
                                                approval.payload_purged_at.is_none()
                                                    || approval
                                                        .protected_resource_bindings
                                                        .is_some()
                                                    || approval.protected_action_preview.is_some()
                                            })
                                        {
                                            return Err(OrmPublicError::new(
                                                OrmErrorCode::InternalError,
                                            ));
                                        }
                                        continue;
                                    }
                                    if call.protected_arguments.is_none()
                                        || tool_call_result_required(&call.state)
                                            != call.protected_result.is_some()
                                        || approval.is_some_and(|approval| {
                                            approval.payload_purged_at.is_some()
                                                || approval.protected_resource_bindings.is_none()
                                                || approval.protected_action_preview.is_none()
                                        })
                                    {
                                        return Err(OrmPublicError::new(
                                            OrmErrorCode::InternalError,
                                        ));
                                    }
                                }
                                if !phase_blocked {
                                    for approval in &approvals.rows {
                                        let approval_is_in_scope = tool_payload_retention_mode
                                            == ToolPayloadRetentionMode::DeletingSession
                                            || eligible_call_ids.contains(&approval.tool_call_id)
                                            || eligible_approval_ids.contains(&approval.id);
                                        if !approval_is_in_scope {
                                            continue;
                                        }
                                        validate_approval(approval, session.id)?;
                                        let call = calls_by_id.get(&approval.tool_call_id).copied();
                                        if call.is_none_or(|call| {
                                            !eligible_call_ids.contains(&call.id)
                                                || call.approval_id != Some(approval.id)
                                        }) || !approval_state_is_terminal(&approval.state)
                                        {
                                            phase_blocked = true;
                                            break;
                                        }
                                    }
                                }
                                if !phase_blocked {
                                    for approval in approvals.rows {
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
                                                        eq: Some(session.id),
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
                                        if !matches!(updated, ConditionalUpdateOutcome::Updated(_))
                                        {
                                            return Err(OrmPublicError::new(
                                                OrmErrorCode::Conflict,
                                            ));
                                        }
                                        match tool_payload_retention_mode {
                                            ToolPayloadRetentionMode::DeletingSession => {
                                                deleting_approval_payloads_purged += 1;
                                            }
                                            ToolPayloadRetentionMode::ExpiredRaw => {
                                                expired_approval_payloads_purged += 1;
                                            }
                                        }
                                    }
                                    for call in calls.rows {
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
                                                        in_list: Some(run_ids.clone()),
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
                                        if !matches!(updated, ConditionalUpdateOutcome::Updated(_))
                                        {
                                            return Err(OrmPublicError::new(
                                                OrmErrorCode::Conflict,
                                            ));
                                        }
                                        match tool_payload_retention_mode {
                                            ToolPayloadRetentionMode::DeletingSession => {
                                                deleting_tool_payloads_purged += 1;
                                            }
                                            ToolPayloadRetentionMode::ExpiredRaw => {
                                                expired_tool_payloads_purged += 1;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if phase_blocked {
                            match tool_payload_retention_mode {
                                ToolPayloadRetentionMode::DeletingSession => {
                                    tool_payload_purge_blocked = true;
                                }
                                ToolPayloadRetentionMode::ExpiredRaw => {
                                    raw_payload_purge_blocked = true;
                                }
                            }
                        }
                    }
                    if deletion_cutoff_reached
                        && !tool_payload_purge_blocked
                        && !purge_terminal_subscription_waits(
                            tx,
                            session.id,
                            retention_query_page_size,
                        )
                        .await?
                    {
                        tool_payload_purge_blocked = true;
                    }

                    let mut attachment_cleanups_requested = 0usize;
                    let mut attachments_deleted = 0usize;
                    let mut attachment_artifact_cleanups_requested = 0usize;
                    let mut attachment_artifacts_deleted = 0usize;
                    let mut attachment_cleanup_blocked = false;
                    if deletion_cutoff_reached
                        && context_checkpoint_ids.is_empty()
                        && proposal_payloads_purged == 0
                        && !proposal_payload_purge_blocked
                        && deleting_tool_payloads_purged == 0
                        && deleting_approval_payloads_purged == 0
                        && !tool_payload_purge_blocked
                    {
                        let maximum_attachments = usize::try_from(attachment_limit)
                            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let attachments = bounded_retention_rows!(
                            tx,
                            AiAttachmentRecord,
                            AiAttachmentRecordWhereInput {
                                session_id: Some(UuidFilter {
                                    eq: Some(session.id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                            maximum_attachments,
                            retention_query_page_size
                        );
                        if attachments.overflowed {
                            attachment_cleanup_blocked = true;
                        } else {
                            let mut remaining_artifact_capacity =
                                usize::try_from(attachment_artifact_limit).map_err(|_| {
                                    OrmPublicError::new(OrmErrorCode::InternalError)
                                })?;
                            let mut attachments_with_artifacts =
                                Vec::with_capacity(attachments.rows.len());
                            for attachment in attachments.rows {
                                validate_attachment(&attachment, session.id)?;
                                let artifacts = bounded_retention_rows!(
                                    tx,
                                    AiAttachmentArtifactRecord,
                                    AiAttachmentArtifactRecordWhereInput {
                                        attachment_id: Some(UuidFilter {
                                            eq: Some(attachment.id),
                                            ..Default::default()
                                        }),
                                        ..Default::default()
                                    },
                                    remaining_artifact_capacity,
                                    retention_query_page_size
                                );
                                if artifacts.overflowed {
                                    attachment_cleanup_blocked = true;
                                    break;
                                }
                                remaining_artifact_capacity -= artifacts.rows.len();
                                for artifact in &artifacts.rows {
                                    validate_attachment_artifact(artifact, attachment.id)?;
                                }
                                attachments_with_artifacts.push((attachment, artifacts.rows));
                            }
                            if !attachment_cleanup_blocked {
                                let mut artifact_ids_to_delete = Vec::new();
                                let mut attachment_ids_to_delete = Vec::new();
                                for (attachment, artifacts) in attachments_with_artifacts {
                                    let mut artifact_dependency_remains = false;
                                    for artifact in artifacts {
                                        if attachment_artifact_ready_for_metadata_delete(&artifact)
                                        {
                                            artifact_ids_to_delete.push(artifact.id);
                                            attachment_artifacts_deleted += 1;
                                            continue;
                                        }
                                        artifact_dependency_remains = true;
                                        if attachment_artifact_cleanup_pending(&artifact)
                                            || artifact.cleanup_state.as_deref()
                                                == Some("cleanup_unconfirmed")
                                        {
                                            attachment_cleanup_blocked = true;
                                            continue;
                                        }
                                        let updated = tx
                                            .compare_and_swap::<AiAttachmentArtifactRecord>(
                                                &artifact.id,
                                                artifact.row_version,
                                                AiAttachmentArtifactRecordWhereInput {
                                                    attachment_id: Some(UuidFilter {
                                                        eq: Some(attachment.id),
                                                        ..Default::default()
                                                    }),
                                                    ..Default::default()
                                                },
                                                UpdateAiAttachmentArtifactRecordInput {
                                                    cleanup_state: Some(Some(
                                                        AttachmentArtifactCleanupState::CleanupRequired.as_str().to_owned(),
                                                    )),
                                                    cleanup_lease_expires_at: Some(None),
                                                    cleanup_next_attempt_at: Some(None),
                                                    ..Default::default()
                                                },
                                            )
                                            .await
                                            .map_err(OrmPublicError::from)?;
                                        if !matches!(updated, ConditionalUpdateOutcome::Updated(_))
                                        {
                                            return Err(OrmPublicError::new(
                                                OrmErrorCode::Conflict,
                                            ));
                                        }
                                        attachment_artifact_cleanups_requested += 1;
                                        attachment_cleanup_blocked = true;
                                    }
                                    if artifact_dependency_remains {
                                        continue;
                                    }
                                    if attachment_ready_for_metadata_delete(&attachment) {
                                        attachment_ids_to_delete.push(attachment.id);
                                        attachments_deleted += 1;
                                        continue;
                                    }
                                    if attachment_cleanup_pending(&attachment) {
                                        attachment_cleanup_blocked = true;
                                        continue;
                                    }
                                    let updated = tx
                                        .compare_and_swap::<AiAttachmentRecord>(
                                            &attachment.id,
                                            attachment.row_version,
                                            AiAttachmentRecordWhereInput {
                                                session_id: Some(UuidFilter {
                                                    eq: Some(session.id),
                                                    ..Default::default()
                                                }),
                                                ..Default::default()
                                            },
                                            UpdateAiAttachmentRecordInput {
                                                upload_token_hash: Some(None),
                                                upload_expires_at: Some(None),
                                                quarantine_state: Some(AttachmentQuarantineState::Deleting.as_str().to_owned()),
                                                processing_state: Some(
                                                    AttachmentProcessingState::RetentionCleanupRequired.as_str().to_owned(),
                                                ),
                                                processing_expires_at: Some(None),
                                                cleanup_lease_expires_at: Some(None),
                                                cleanup_next_attempt_at: Some(None),
                                                ..Default::default()
                                            },
                                        )
                                        .await
                                        .map_err(OrmPublicError::from)?;
                                    if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                    }
                                    attachment_cleanups_requested += 1;
                                    attachment_cleanup_blocked = true;
                                }
                                delete_ids_exact::<AiAttachmentArtifactRecord>(
                                    tx,
                                    &artifact_ids_to_delete,
                                )
                                .await?;
                                delete_ids_exact::<AiAttachmentRecord>(
                                    tx,
                                    &attachment_ids_to_delete,
                                )
                                .await?;
                            }
                        }
                    }

                    let mut messages_purged = 0usize;
                    let mut blocks_deleted = 0usize;
                    let mut messages_blocked = 0usize;
                    let mut context_checkpoints_invalidated = 0usize;
                    let message_cutoff = if deletion_cutoff_reached
                        && (!inbox_events.is_empty()
                            || !context_checkpoint_ids.is_empty()
                            || proposal_payloads_purged > 0
                            || proposal_payload_purge_blocked
                            || deleting_tool_payloads_purged > 0
                            || deleting_approval_payloads_purged > 0
                            || tool_payload_purge_blocked)
                    {
                        None
                    } else if deletion_cutoff_reached {
                        Some(now)
                    } else {
                        policy
                            .message_retention_seconds
                            .map(|retention_seconds| {
                                now.checked_sub(retention_seconds)
                                    .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))
                            })
                            .transpose()?
                    };
                    if let Some(message_cutoff) = message_cutoff {
                        let messages = tx
                            .query::<AiMessageRecord>()
                            .filter(AiMessageRecordWhereInput {
                                session_id: Some(UuidFilter {
                                    eq: Some(session.id),
                                    ..Default::default()
                                }),
                                content_purged_at: Some(IntFilter {
                                    is_null: Some(true),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .default_order()
                            .internal_limit(message_limit)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        // A retained provider-side thread holds every message
                        // at or below its watermark. Purging such a message
                        // must also retire that thread, or the provider keeps
                        // the purged content in context until the binding
                        // expires. A thread in use by a run is left alone and
                        // the purge waits.
                        let bindings = tx
                            .query::<AiProviderSessionBindingRecord>()
                            .filter(AiProviderSessionBindingRecordWhereInput {
                                session_id: Some(UuidFilter {
                                    eq: Some(session.id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(2)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        let retained_binding = match bindings.as_slice() {
                            [] => None,
                            [binding] => Some(binding.clone()),
                            _ => return Err(OrmPublicError::new(OrmErrorCode::InternalError)),
                        };
                        let message_run_ids = messages
                            .iter()
                            .filter_map(|message| message.run_id)
                            .collect::<HashSet<_>>()
                            .into_iter()
                            .collect::<Vec<_>>();
                        let mut message_runs_by_id =
                            HashMap::with_capacity(message_run_ids.len());
                        for chunk in message_run_ids.chunks(RETENTION_BATCH_SIZE) {
                            let rows = tx
                                .query::<AiRunRecord>()
                                .filter(AiRunRecordWhereInput {
                                    id: Some(UuidFilter {
                                        in_list: Some(chunk.to_vec()),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .internal_limit(
                                    i64::try_from(chunk.len()).map_err(|_| {
                                        OrmPublicError::new(OrmErrorCode::InternalError)
                                    })?,
                                )
                                .fetch_all()
                                .await
                                .map_err(OrmPublicError::from)?;
                            for run in rows {
                                message_runs_by_id.insert(run.id, run);
                            }
                        }
                        let mut cached_context_checkpoints: Option<
                            Result<Vec<AiContextCheckpointRecord>, ()>,
                        > = None;
                        let mut invalidated_checkpoint_ids = Vec::new();
                        let mut block_ids_to_delete = Vec::new();
                        let mut retained_content_purged = false;
                        let mut previous_message_sequence = None;
                        for message in messages {
                            validate_message(&message, &session, previous_message_sequence)?;
                            previous_message_sequence = Some(message.sequence);
                            let Some(finalized_at) = message.finalized_at else {
                                messages_blocked += 1;
                                continue;
                            };
                            if !deletion_cutoff_reached && finalized_at > message_cutoff {
                                continue;
                            }
                            let Some(run_id) = message.run_id else {
                                messages_blocked += 1;
                                continue;
                            };
                            let Some(run) = message_runs_by_id.get(&run_id) else {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            };
                            let run_state = AiRunState::from_persisted(&run.state)
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            if run.session_id != session.id
                                || !run_state_is_retention_closed(run_state)
                            {
                                messages_blocked += 1;
                                continue;
                            }
                            let attachments = tx
                                .query::<AiAttachmentRecord>()
                                .filter(AiAttachmentRecordWhereInput {
                                    message_id: Some(UuidFilter {
                                        eq: Some(message.id),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .internal_limit(1)
                                .fetch_all()
                                .await
                                .map_err(OrmPublicError::from)?;
                            if !attachments.is_empty() {
                                messages_blocked += 1;
                                continue;
                            }
                            let expected_blocks = usize::try_from(message.block_count)
                                .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            if expected_blocks > maximum_blocks.saturating_sub(blocks_deleted) {
                                messages_blocked += 1;
                                continue;
                            }
                            let blocks = bounded_retention_rows!(
                                tx,
                                AiMessageBlockRecord,
                                AiMessageBlockRecordWhereInput {
                                    message_id: Some(UuidFilter {
                                        eq: Some(message.id),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                },
                                expected_blocks,
                                retention_query_page_size
                            );
                            if blocks.overflowed
                                || blocks.rows.len() != expected_blocks
                                || blocks.rows.iter().enumerate().any(|(index, block)| {
                                    block.message_id != message.id
                                        || i64::try_from(index).ok() != Some(block.block_index)
                                })
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            }
                            if let Some(binding) = retained_binding.as_ref()
                                && message.sequence <= binding.through_message_sequence
                            {
                                match binding.state.as_str() {
                                    "active" => retained_content_purged = true,
                                    "claimed" | "parked_wait" => {
                                        messages_blocked += 1;
                                        continue;
                                    }
                                    _ => {}
                                }
                            }
                            if cached_context_checkpoints.is_none() {
                                let checkpoints = bounded_retention_rows!(
                                    tx,
                                    AiContextCheckpointRecord,
                                    AiContextCheckpointRecordWhereInput {
                                        session_id: Some(UuidFilter {
                                            eq: Some(session.id),
                                            ..Default::default()
                                        }),
                                        ..Default::default()
                                    },
                                    maximum_context_checkpoints,
                                    retention_query_page_size
                                );
                                cached_context_checkpoints = if checkpoints.overflowed {
                                    Some(Err(()))
                                } else {
                                    for checkpoint in &checkpoints.rows {
                                        if checkpoint.id.is_nil()
                                            || checkpoint.session_id != session.id
                                            || checkpoint.through_sequence <= 0
                                            || checkpoint.through_sequence > session.message_head
                                            || checkpoint.source_hash.trim().is_empty()
                                            || checkpoint.source_hash.len() > 512
                                            || checkpoint.token_estimate < 0
                                            || checkpoint.provider_kind.trim().is_empty()
                                            || checkpoint.provider_model.trim().is_empty()
                                        {
                                            return Err(OrmPublicError::new(
                                                OrmErrorCode::InternalError,
                                            ));
                                        }
                                    }
                                    Some(Ok(checkpoints.rows))
                                };
                            }
                            match cached_context_checkpoints.as_mut() {
                                Some(Err(())) => {
                                    messages_blocked += 1;
                                    continue;
                                }
                                Some(Ok(remaining_checkpoints)) => {
                                    let mut kept =
                                        Vec::with_capacity(remaining_checkpoints.len());
                                    for checkpoint in remaining_checkpoints.drain(..) {
                                        if checkpoint.through_sequence >= message.sequence {
                                            invalidated_checkpoint_ids.push(checkpoint.id);
                                            context_checkpoints_invalidated += 1;
                                        } else {
                                            kept.push(checkpoint);
                                        }
                                    }
                                    *remaining_checkpoints = kept;
                                }
                                None => unreachable!(),
                            }
                            let updated = tx
                                .compare_and_swap::<AiMessageRecord>(
                                    &message.id,
                                    message.row_version,
                                    AiMessageRecordWhereInput {
                                        session_id: Some(UuidFilter {
                                            eq: Some(session.id),
                                            ..Default::default()
                                        }),
                                        content_purged_at: Some(IntFilter {
                                            is_null: Some(true),
                                            ..Default::default()
                                        }),
                                        ..Default::default()
                                    },
                                    UpdateAiMessageRecordInput {
                                        protected_preview: Some(None),
                                        block_count: Some(0),
                                        content_purged_at: Some(Some(now)),
                                        ..Default::default()
                                    },
                                )
                                .await
                                .map_err(OrmPublicError::from)?;
                            if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            for block in blocks.rows {
                                block_ids_to_delete.push(block.id);
                                blocks_deleted += 1;
                            }
                            messages_purged += 1;
                        }
                        delete_ids_exact::<AiContextCheckpointRecord>(
                            tx,
                            &invalidated_checkpoint_ids,
                        )
                        .await?;
                        delete_ids_exact::<AiMessageBlockRecord>(tx, &block_ids_to_delete).await?;
                        if retained_content_purged && let Some(binding) = retained_binding.as_ref()
                        {
                            retire_purged_provider_session(tx, binding, now).await?;
                        }
                    }

                    delete_ids_exact::<AiSessionEventRecord>(tx, &event_ids).await?;
                    for event in &inbox_events {
                        let outcome = tx
                            .compare_and_swap::<AiInboxEventRecord>(
                                &event.id,
                                event.row_version,
                                AiInboxEventRecordWhereInput {
                                    session_id: Some(UuidFilter {
                                        eq: Some(session.id),
                                        ..Default::default()
                                    }),
                                    payload_purged_at: Some(IntFilter {
                                        is_null: Some(true),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                },
                                UpdateAiInboxEventRecordInput {
                                    protected_payload: Some(None),
                                    payload_purged_at: Some(Some(now)),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                    }
                    delete_ids_exact::<AiContextCheckpointRecord>(tx, &context_checkpoint_ids)
                        .await?;

                    let mut run_checkpoint_references_cleared = 0usize;
                    let mut run_checkpoint_purge_ready = false;
                    let mut run_checkpoint_purge_blocked = false;
                    if deletion_cutoff_reached
                        && event_ids.is_empty()
                        && inbox_events.is_empty()
                        && context_checkpoint_ids.is_empty()
                        && proposal_payloads_purged == 0
                        && !proposal_payload_purge_blocked
                        && deleting_tool_payloads_purged == 0
                        && deleting_approval_payloads_purged == 0
                        && !tool_payload_purge_blocked
                        && attachment_cleanups_requested == 0
                        && attachments_deleted == 0
                        && !attachment_cleanup_blocked
                        && messages_purged == 0
                        && messages_blocked == 0
                    {
                        let remaining_events = tx
                            .query::<AiSessionEventRecord>()
                            .filter(AiSessionEventRecordWhereInput {
                                session_id: Some(UuidFilter {
                                    eq: Some(session.id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(1)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        let remaining_context = tx
                            .query::<AiContextCheckpointRecord>()
                            .filter(AiContextCheckpointRecordWhereInput {
                                session_id: Some(UuidFilter {
                                    eq: Some(session.id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(1)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        let remaining_inbox = tx
                            .query::<AiInboxEventRecord>()
                            .filter(AiInboxEventRecordWhereInput {
                                session_id: Some(UuidFilter {
                                    eq: Some(session.id),
                                    ..Default::default()
                                }),
                                payload_purged_at: Some(IntFilter {
                                    is_null: Some(true),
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
                            tx,
                            AiProposalRecord,
                            AiProposalRecordWhereInput {
                                session_id: Some(UuidFilter {
                                    eq: Some(session.id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                            maximum_proposals,
                            retention_query_page_size
                        );
                        let proposals_are_exhausted = !remaining_proposals.overflowed
                            && remaining_proposals.rows.iter().all(|proposal| {
                                proposal.session_id == session.id
                                    && proposal.payload_purged_at.is_some()
                                    && proposal.protected_payload.is_none()
                                    && proposal.source_references.is_none()
                                    && proposal_state_is_terminal(proposal, now)
                            });
                        let remaining_message_content = tx
                            .query::<AiMessageRecord>()
                            .filter(AiMessageRecordWhereInput {
                                session_id: Some(UuidFilter {
                                    eq: Some(session.id),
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
                        let remaining_attachments = tx
                            .query::<AiAttachmentRecord>()
                            .filter(AiAttachmentRecordWhereInput {
                                session_id: Some(UuidFilter {
                                    eq: Some(session.id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(1)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        if remaining_events.is_empty()
                            && remaining_inbox.is_empty()
                            && remaining_context.is_empty()
                            && proposals_are_exhausted
                            && remaining_message_content.is_empty()
                            && remaining_attachments.is_empty()
                        {
                            let maximum_runs = usize::try_from(run_limit)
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
                                retention_query_page_size
                            );
                            let runs_are_bounded = !runs.overflowed;
                            let runs_are_terminal = runs.rows.iter().all(|run| {
                                run.id != Uuid::nil()
                                    && run.session_id == session.id
                                    && run.lease_generation >= 0
                                    && AiRunState::from_persisted(&run.state)
                                        .is_some_and(run_state_is_retention_closed)
                            });
                            if runs_are_bounded && runs_are_terminal {
                                let checkpoint_ids = runs
                                    .rows
                                    .iter()
                                    .filter_map(|run| run.latest_checkpoint_id)
                                    .collect::<HashSet<_>>()
                                    .into_iter()
                                    .collect::<Vec<_>>();
                                let mut checkpoints_by_id =
                                    HashMap::with_capacity(checkpoint_ids.len());
                                for chunk in checkpoint_ids.chunks(RETENTION_BATCH_SIZE) {
                                    let rows = tx
                                        .project::<AiRunCheckpointRetentionProjection>()
                                        .filter(AiRunCheckpointRecordWhereInput {
                                            id: Some(UuidFilter {
                                                in_list: Some(chunk.to_vec()),
                                                ..Default::default()
                                            }),
                                            ..Default::default()
                                        })
                                        .internal_limit(
                                            i64::try_from(chunk.len()).map_err(|_| {
                                                OrmPublicError::new(OrmErrorCode::InternalError)
                                            })?,
                                        )
                                        .fetch_all()
                                        .await
                                        .map_err(OrmPublicError::from)?;
                                    for checkpoint in rows {
                                        checkpoints_by_id.insert(checkpoint.id, checkpoint);
                                    }
                                }
                                for run in runs.rows {
                                    let Some(checkpoint_id) = run.latest_checkpoint_id else {
                                        continue;
                                    };
                                    let Some(checkpoint) = checkpoints_by_id.get(&checkpoint_id)
                                    else {
                                        return Err(OrmPublicError::new(
                                            OrmErrorCode::InternalError,
                                        ));
                                    };
                                    if checkpoint.id != checkpoint_id
                                        || checkpoint.run_id != run.id
                                        || checkpoint.attempt_id.is_nil()
                                        || checkpoint.lease_generation != run.lease_generation
                                        || checkpoint.checkpoint_kind.trim().is_empty()
                                        || checkpoint.checkpoint_kind.len() > 128
                                        || checkpoint.checkpoint_hash.trim().is_empty()
                                        || checkpoint.checkpoint_hash.len() > 512
                                    {
                                        return Err(OrmPublicError::new(
                                            OrmErrorCode::InternalError,
                                        ));
                                    }
                                    let updated = tx
                                        .compare_and_swap::<AiRunRecord>(
                                            &run.id,
                                            run.row_version,
                                            AiRunRecordWhereInput {
                                                session_id: Some(UuidFilter {
                                                    eq: Some(session.id),
                                                    ..Default::default()
                                                }),
                                                ..Default::default()
                                            },
                                            UpdateAiRunRecordInput {
                                                latest_checkpoint_id: Some(None),
                                                ..Default::default()
                                            },
                                        )
                                        .await
                                        .map_err(OrmPublicError::from)?;
                                    if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                    }
                                    run_checkpoint_references_cleared += 1;
                                }
                                run_checkpoint_purge_ready = true;
                            } else {
                                run_checkpoint_purge_blocked = true;
                            }
                        }
                    }
                    if event_ids.is_empty()
                        && inbox_events.is_empty()
                        && context_checkpoint_ids.is_empty()
                        && proposal_payloads_purged == 0
                        && deleting_tool_payloads_purged == 0
                        && deleting_approval_payloads_purged == 0
                        && expired_tool_payloads_purged == 0
                        && expired_approval_payloads_purged == 0
                        && attachment_cleanups_requested == 0
                        && attachments_deleted == 0
                        && attachment_artifact_cleanups_requested == 0
                        && attachment_artifacts_deleted == 0
                        && context_checkpoints_invalidated == 0
                        && messages_purged == 0
                        && run_checkpoint_references_cleared == 0
                    {
                        return Ok(SessionPruneOutcome::Noop {
                            messages_blocked,
                            proposal_payload_purge_blocked,
                            tool_payload_purge_blocked,
                            raw_payload_purge_blocked,
                            attachment_cleanup_blocked,
                            run_checkpoint_purge_ready,
                            run_checkpoint_purge_blocked,
                        });
                    }
                    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                        actor_principal_kind: "system".to_owned(),
                        actor_subject: "session-retention".to_owned(),
                        action: "prune_session_content".to_owned(),
                        resource_kind: "ai_session".to_owned(),
                        resource_reference: session.id.to_string(),
                        outcome: "allowed".to_owned(),
                        reason_code: if deletion_cutoff_reached {
                            "session_deletion_retention_expired".to_owned()
                        } else {
                            "scope_retention_expired".to_owned()
                        },
                        correlation_id: Uuid::new_v4().to_string(),
                        causation_id: None,
                        policy_version: Some(format!("{}:{}", policy.id, policy.row_version)),
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    Ok(SessionPruneOutcome::Changed {
                        live_delta_events_deleted,
                        deleting_session_events_deleted,
                        deleting_session_inbox_payloads_purged,
                        deleting_session_context_checkpoints_deleted,
                        context_checkpoints_invalidated,
                        proposal_payloads_purged,
                        proposal_payload_purge_blocked,
                        deleting_tool_payloads_purged,
                        deleting_approval_payloads_purged,
                        expired_tool_payloads_purged,
                        expired_approval_payloads_purged,
                        tool_payload_purge_blocked,
                        raw_payload_purge_blocked,
                        attachment_cleanups_requested,
                        attachments_deleted,
                        attachment_artifact_cleanups_requested,
                        attachment_artifacts_deleted,
                        attachment_cleanup_blocked,
                        messages_purged,
                        blocks_deleted,
                        messages_blocked,
                        run_checkpoint_references_cleared,
                        run_checkpoint_purge_ready,
                        run_checkpoint_purge_blocked,
                    })
                })
            })
            .await;
        match result {
            Ok(outcome) => Ok(outcome),
            Err(error) if error.public_error().code == OrmErrorCode::Conflict => {
                Ok(SessionPruneOutcome::Conflict)
            }
            Err(error) => Err(map_transaction(error)),
        }
    }
}
