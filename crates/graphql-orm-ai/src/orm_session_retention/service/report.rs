use super::super::support::{SessionPruneOutcome, add_count};
use crate::{AiError, AiSessionRetentionReport};

pub(super) enum SessionPruneStep {
    EarlyExit,
    Continue {
        session_changed: bool,
        checkpoint_purge_ready: bool,
    },
}

fn increment_if(flag: bool, counter: &mut u32) -> Result<(), AiError> {
    if flag {
        *counter = counter.checked_add(1).ok_or(AiError::PersistenceFailed)?;
    }
    Ok(())
}

pub(super) fn apply_session_prune_outcome(
    outcome: SessionPruneOutcome,
    report: &mut AiSessionRetentionReport,
) -> Result<SessionPruneStep, AiError> {
    match outcome {
        SessionPruneOutcome::NotReady => {
            report.sessions_not_ready += 1;
            Ok(SessionPruneStep::EarlyExit)
        }
        SessionPruneOutcome::Conflict => {
            report.sessions_conflicted += 1;
            Ok(SessionPruneStep::EarlyExit)
        }
        SessionPruneOutcome::Noop {
            messages_blocked,
            proposal_payload_purge_blocked,
            tool_payload_purge_blocked,
            raw_payload_purge_blocked,
            attachment_cleanup_blocked,
            run_checkpoint_purge_ready,
            run_checkpoint_purge_blocked,
        } => {
            report.messages_blocked = add_count(report.messages_blocked, messages_blocked)?;
            increment_if(
                proposal_payload_purge_blocked,
                &mut report.proposal_payload_purges_blocked,
            )?;
            increment_if(
                tool_payload_purge_blocked,
                &mut report.tool_payload_purges_blocked,
            )?;
            increment_if(
                raw_payload_purge_blocked,
                &mut report.raw_payload_purges_blocked,
            )?;
            increment_if(
                attachment_cleanup_blocked,
                &mut report.attachment_cleanups_blocked,
            )?;
            increment_if(
                run_checkpoint_purge_blocked,
                &mut report.run_checkpoint_purges_blocked,
            )?;
            Ok(SessionPruneStep::Continue {
                session_changed: false,
                checkpoint_purge_ready: run_checkpoint_purge_ready,
            })
        }
        SessionPruneOutcome::Changed {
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
        } => {
            report.live_delta_events_deleted =
                add_count(report.live_delta_events_deleted, live_delta_events_deleted)?;
            report.deleting_session_events_deleted = add_count(
                report.deleting_session_events_deleted,
                deleting_session_events_deleted,
            )?;
            report.deleting_session_inbox_payloads_purged = add_count(
                report.deleting_session_inbox_payloads_purged,
                deleting_session_inbox_payloads_purged,
            )?;
            report.deleting_session_context_checkpoints_deleted = add_count(
                report.deleting_session_context_checkpoints_deleted,
                deleting_session_context_checkpoints_deleted,
            )?;
            report.context_checkpoints_invalidated = add_count(
                report.context_checkpoints_invalidated,
                context_checkpoints_invalidated,
            )?;
            report.deleting_session_proposal_payloads_purged = add_count(
                report.deleting_session_proposal_payloads_purged,
                proposal_payloads_purged,
            )?;
            increment_if(
                proposal_payload_purge_blocked,
                &mut report.proposal_payload_purges_blocked,
            )?;
            report.deleting_session_tool_payloads_purged = add_count(
                report.deleting_session_tool_payloads_purged,
                deleting_tool_payloads_purged,
            )?;
            report.deleting_session_approval_payloads_purged = add_count(
                report.deleting_session_approval_payloads_purged,
                deleting_approval_payloads_purged,
            )?;
            report.expired_tool_payloads_purged = add_count(
                report.expired_tool_payloads_purged,
                expired_tool_payloads_purged,
            )?;
            report.expired_approval_payloads_purged = add_count(
                report.expired_approval_payloads_purged,
                expired_approval_payloads_purged,
            )?;
            increment_if(
                tool_payload_purge_blocked,
                &mut report.tool_payload_purges_blocked,
            )?;
            increment_if(
                raw_payload_purge_blocked,
                &mut report.raw_payload_purges_blocked,
            )?;
            report.deleting_session_attachment_cleanups_requested = add_count(
                report.deleting_session_attachment_cleanups_requested,
                attachment_cleanups_requested,
            )?;
            report.deleting_session_attachments_deleted = add_count(
                report.deleting_session_attachments_deleted,
                attachments_deleted,
            )?;
            report.deleting_session_attachment_artifact_cleanups_requested = add_count(
                report.deleting_session_attachment_artifact_cleanups_requested,
                attachment_artifact_cleanups_requested,
            )?;
            report.deleting_session_attachment_artifacts_deleted = add_count(
                report.deleting_session_attachment_artifacts_deleted,
                attachment_artifacts_deleted,
            )?;
            report.message_contents_purged =
                add_count(report.message_contents_purged, messages_purged)?;
            report.message_blocks_deleted =
                add_count(report.message_blocks_deleted, blocks_deleted)?;
            report.messages_blocked = add_count(report.messages_blocked, messages_blocked)?;
            increment_if(
                attachment_cleanup_blocked,
                &mut report.attachment_cleanups_blocked,
            )?;
            report.deleting_session_run_checkpoint_references_cleared = add_count(
                report.deleting_session_run_checkpoint_references_cleared,
                run_checkpoint_references_cleared,
            )?;
            increment_if(
                run_checkpoint_purge_blocked,
                &mut report.run_checkpoint_purges_blocked,
            )?;
            Ok(SessionPruneStep::Continue {
                session_changed: true,
                checkpoint_purge_ready: run_checkpoint_purge_ready,
            })
        }
    }
}
