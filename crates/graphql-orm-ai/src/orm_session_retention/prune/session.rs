use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::TransactionMode;
use uuid::Uuid;

use super::super::service::OrmAiSessionRetentionService;
use super::super::support::{SessionPruneOutcome, ToolPayloadRetentionMode};
use super::attachments::{AttachmentCleanupOutcome, cleanup_session_attachments};
use super::context::{PruneLimits, load_session_prune_target};
use super::events::{apply_events_and_context, collect_events_and_context};
use super::messages::{
    MessagePurgeOutcome, purge_session_messages, reconcile_purged_message_context_checkpoints,
};
use super::proposals::{ProposalPurgeOutcome, purge_session_proposals};
use super::run_checkpoints::{RunCheckpointClearOutcome, clear_deleting_run_checkpoint_references};
use super::tool_payloads::purge_tool_and_approval_payloads;
use crate::AiError;
use crate::orm_support::map_transaction;
use crate::persistence::{AiAuditEventRecord, AiSessionRecord, CreateAiAuditEventRecordInput};

impl OrmAiSessionRetentionService {
    pub(in crate::orm_session_retention) async fn prune_session(
        &self,
        candidate: AiSessionRecord,
        now: i64,
        filtering_excluded: bool,
    ) -> Result<SessionPruneOutcome, AiError> {
        let limits = PruneLimits::from_service(&self.database, &self.limits)?;
        let result = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let Some(target) = load_session_prune_target(tx, &candidate, now).await? else {
                        return Ok(SessionPruneOutcome::NotReady);
                    };
                    let deletion_cutoff_reached = target.deletion_cutoff_reached;
                    let collected = collect_events_and_context(tx, &target, &limits, now).await?;

                    let proposals = if deletion_cutoff_reached
                        && collected.inbox_events.is_empty()
                        && collected.context_checkpoint_ids.is_empty()
                    {
                        purge_session_proposals(
                            tx,
                            &target.session,
                            &limits,
                            now,
                            filtering_excluded,
                        )
                        .await?
                    } else {
                        ProposalPurgeOutcome::default()
                    };

                    let tool_payload_retention_mode = if deletion_cutoff_reached
                        && collected.context_checkpoint_ids.is_empty()
                        && proposals.purged == 0
                        && !proposals.blocked
                    {
                        Some(ToolPayloadRetentionMode::DeletingSession)
                    } else if !deletion_cutoff_reached {
                        Some(ToolPayloadRetentionMode::ExpiredRaw)
                    } else {
                        None
                    };
                    let tools = purge_tool_and_approval_payloads(
                        tx,
                        &target,
                        &limits,
                        now,
                        tool_payload_retention_mode,
                        filtering_excluded,
                    )
                    .await?;

                    let attachments = if deletion_cutoff_reached
                        && collected.context_checkpoint_ids.is_empty()
                        && proposals.purged == 0
                        && !proposals.blocked
                        && tools.deleting_tool_payloads_purged == 0
                        && tools.deleting_approval_payloads_purged == 0
                        && tools.candidate_payloads_purged == 0
                        && !tools.tool_payload_purge_blocked
                    {
                        cleanup_session_attachments(
                            tx,
                            target.session.id,
                            &limits,
                            filtering_excluded,
                        )
                        .await?
                    } else {
                        AttachmentCleanupOutcome::default()
                    };

                    let message_cutoff = if deletion_cutoff_reached
                        && (!collected.inbox_events.is_empty()
                            || !collected.context_checkpoint_ids.is_empty()
                            || proposals.purged > 0
                            || proposals.blocked
                            || tools.deleting_tool_payloads_purged > 0
                            || tools.deleting_approval_payloads_purged > 0
                            || tools.candidate_payloads_purged > 0
                            || tools.tool_payload_purge_blocked)
                    {
                        None
                    } else if deletion_cutoff_reached {
                        Some(now)
                    } else {
                        target
                            .policy
                            .message_retention_seconds
                            .map(|retention_seconds| {
                                now.checked_sub(retention_seconds)
                                    .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))
                            })
                            .transpose()?
                    };
                    let messages = if let Some(message_cutoff) = message_cutoff {
                        purge_session_messages(
                            tx,
                            &target,
                            &limits,
                            now,
                            message_cutoff,
                            filtering_excluded,
                        )
                        .await?
                    } else if !deletion_cutoff_reached && filtering_excluded {
                        reconcile_purged_message_context_checkpoints(tx, &target.session, &limits)
                            .await?
                    } else {
                        MessagePurgeOutcome::default()
                    };

                    apply_events_and_context(tx, target.session.id, &collected, now).await?;

                    let checkpoints = if deletion_cutoff_reached
                        && collected.event_ids.is_empty()
                        && collected.inbox_events.is_empty()
                        && collected.context_checkpoint_ids.is_empty()
                        && proposals.purged == 0
                        && !proposals.blocked
                        && tools.deleting_tool_payloads_purged == 0
                        && tools.deleting_approval_payloads_purged == 0
                        && tools.candidate_payloads_purged == 0
                        && !tools.tool_payload_purge_blocked
                        && attachments.attachment_cleanups_requested == 0
                        && attachments.attachments_deleted == 0
                        && !attachments.attachment_cleanup_blocked
                        && messages.messages_purged == 0
                        && messages.messages_blocked == 0
                    {
                        clear_deleting_run_checkpoint_references(
                            tx,
                            &target.session,
                            &limits,
                            now,
                            filtering_excluded,
                        )
                        .await?
                    } else {
                        RunCheckpointClearOutcome::default()
                    };

                    if collected.event_ids.is_empty()
                        && collected.inbox_events.is_empty()
                        && collected.context_checkpoint_ids.is_empty()
                        && proposals.purged == 0
                        && tools.deleting_tool_payloads_purged == 0
                        && tools.deleting_approval_payloads_purged == 0
                        && tools.expired_tool_payloads_purged == 0
                        && tools.expired_approval_payloads_purged == 0
                        && tools.candidate_payloads_purged == 0
                        && attachments.attachment_cleanups_requested == 0
                        && attachments.attachments_deleted == 0
                        && attachments.attachment_artifact_cleanups_requested == 0
                        && attachments.attachment_artifacts_deleted == 0
                        && messages.context_checkpoints_invalidated == 0
                        && messages.messages_purged == 0
                        && checkpoints.run_checkpoint_references_cleared == 0
                    {
                        return Ok(SessionPruneOutcome::Noop {
                            messages_blocked: messages.messages_blocked,
                            proposal_payload_purge_blocked: proposals.blocked,
                            tool_payload_purge_blocked: tools.tool_payload_purge_blocked,
                            raw_payload_purge_blocked: tools.raw_payload_purge_blocked,
                            attachment_cleanup_blocked: attachments.attachment_cleanup_blocked,
                            run_checkpoint_purge_ready: checkpoints.run_checkpoint_purge_ready,
                            run_checkpoint_purge_blocked: checkpoints.run_checkpoint_purge_blocked,
                        });
                    }
                    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                        actor_principal_kind: "system".to_owned(),
                        actor_subject: "session-retention".to_owned(),
                        action: "prune_session_content".to_owned(),
                        resource_kind: "ai_session".to_owned(),
                        resource_reference: target.session.id.to_string(),
                        outcome: "allowed".to_owned(),
                        reason_code: if deletion_cutoff_reached {
                            "session_deletion_retention_expired".to_owned()
                        } else {
                            "scope_retention_expired".to_owned()
                        },
                        correlation_id: Uuid::new_v4().to_string(),
                        causation_id: None,
                        policy_version: Some(format!(
                            "{}:{}",
                            target.policy.id, target.policy.row_version
                        )),
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    Ok(SessionPruneOutcome::Changed {
                        live_delta_events_deleted: collected.live_delta_events_deleted,
                        deleting_session_events_deleted: collected.deleting_session_events_deleted,
                        deleting_session_inbox_payloads_purged: collected
                            .deleting_session_inbox_payloads_purged,
                        deleting_session_context_checkpoints_deleted: collected
                            .deleting_session_context_checkpoints_deleted,
                        context_checkpoints_invalidated: messages.context_checkpoints_invalidated,
                        proposal_payloads_purged: proposals.purged,
                        proposal_payload_purge_blocked: proposals.blocked,
                        deleting_tool_payloads_purged: tools.deleting_tool_payloads_purged,
                        deleting_approval_payloads_purged: tools.deleting_approval_payloads_purged,
                        expired_tool_payloads_purged: tools.expired_tool_payloads_purged,
                        expired_approval_payloads_purged: tools.expired_approval_payloads_purged,
                        tool_payload_purge_blocked: tools.tool_payload_purge_blocked,
                        raw_payload_purge_blocked: tools.raw_payload_purge_blocked,
                        attachment_cleanups_requested: attachments.attachment_cleanups_requested,
                        attachments_deleted: attachments.attachments_deleted,
                        attachment_artifact_cleanups_requested: attachments
                            .attachment_artifact_cleanups_requested,
                        attachment_artifacts_deleted: attachments.attachment_artifacts_deleted,
                        attachment_cleanup_blocked: attachments.attachment_cleanup_blocked,
                        messages_purged: messages.messages_purged,
                        blocks_deleted: messages.blocks_deleted,
                        messages_blocked: messages.messages_blocked,
                        run_checkpoint_references_cleared: checkpoints
                            .run_checkpoint_references_cleared,
                        run_checkpoint_purge_ready: checkpoints.run_checkpoint_purge_ready,
                        run_checkpoint_purge_blocked: checkpoints.run_checkpoint_purge_blocked,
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
