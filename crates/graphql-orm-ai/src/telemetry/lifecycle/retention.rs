use std::time::Duration;

use super::super::{AiRetentionTelemetry, AiTelemetryOperationId};
use crate::AiSessionRetentionReport;

impl AiRetentionTelemetry {
    /// Projects one retention report without copying its opaque cursor.
    pub fn from_report(
        operation_id: AiTelemetryOperationId,
        duration: Duration,
        report: &AiSessionRetentionReport,
    ) -> Self {
        let rows_deleted = [
            report.live_delta_events_deleted,
            report.deleting_session_events_deleted,
            report.deleting_session_context_checkpoints_deleted,
            report.context_checkpoints_invalidated,
            report.expired_run_checkpoints_deleted,
            report.deleting_session_run_checkpoints_deleted,
            report.message_blocks_deleted,
            report.deleting_session_attachments_deleted,
            report.deleting_session_attachment_artifacts_deleted,
        ]
        .into_iter()
        .map(u64::from)
        .sum();
        let payloads_tombstoned = [
            report.deleting_session_inbox_payloads_purged,
            report.deleting_session_proposal_payloads_purged,
            report.deleting_session_tool_payloads_purged,
            report.deleting_session_approval_payloads_purged,
            report.expired_tool_payloads_purged,
            report.expired_approval_payloads_purged,
        ]
        .into_iter()
        .map(u64::from)
        .sum();
        let cleanups_requested = [
            report.deleting_session_attachment_cleanups_requested,
            report.deleting_session_attachment_artifact_cleanups_requested,
            report.deleting_session_run_checkpoint_references_cleared,
        ]
        .into_iter()
        .map(u64::from)
        .sum();
        let blocked = [
            report.sessions_not_ready,
            report.messages_blocked,
            report.attachment_cleanups_blocked,
            report.proposal_payload_purges_blocked,
            report.tool_payload_purges_blocked,
            report.raw_payload_purges_blocked,
            report.raw_checkpoint_purges_blocked,
            report.run_checkpoint_purges_blocked,
        ]
        .into_iter()
        .map(u64::from)
        .sum();
        Self {
            operation_id,
            duration,
            sessions_scanned: u64::from(report.sessions_scanned),
            sessions_changed: u64::from(report.sessions_changed),
            sessions_finalized: u64::from(report.deleting_sessions_finalized),
            rows_deleted,
            payloads_tombstoned,
            messages_scrubbed: u64::from(report.message_contents_purged),
            cleanups_requested,
            blocked,
            conflicted: u64::from(report.sessions_conflicted),
            failed: u64::from(report.sessions_failed),
            has_more: report.next_session_cursor.is_some(),
        }
    }

    /// Telemetry-only operation correlation.
    pub const fn operation_id(self) -> AiTelemetryOperationId {
        self.operation_id
    }

    /// Completed pass duration.
    pub const fn duration(self) -> Duration {
        self.duration
    }

    /// Sessions whose pruning failed and is retried by a later pass.
    pub const fn failed(self) -> u64 {
        self.failed
    }

    /// Sessions scanned.
    pub const fn sessions_scanned(self) -> u64 {
        self.sessions_scanned
    }

    /// Sessions changed.
    pub const fn sessions_changed(self) -> u64 {
        self.sessions_changed
    }

    /// Sessions finalized as dependency-proved deleted shells.
    pub const fn sessions_finalized(self) -> u64 {
        self.sessions_finalized
    }

    /// Protected/metadata rows physically deleted or invalidated.
    pub const fn rows_deleted(self) -> u64 {
        self.rows_deleted
    }

    /// Protected payload fields tombstoned in retained rows.
    pub const fn payloads_tombstoned(self) -> u64 {
        self.payloads_tombstoned
    }

    /// Message previews scrubbed.
    pub const fn messages_scrubbed(self) -> u64 {
        self.messages_scrubbed
    }

    /// External cleanup or checkpoint-reference cleanup work requested.
    pub const fn cleanups_requested(self) -> u64 {
        self.cleanups_requested
    }

    /// Safe blockers observed across proof categories.
    pub const fn blocked(self) -> u64 {
        self.blocked
    }

    /// Sessions whose CAS transaction conflicted.
    pub const fn conflicted(self) -> u64 {
        self.conflicted
    }

    /// Whether the bounded scan returned an opaque next-page cursor.
    pub const fn has_more(self) -> bool {
        self.has_more
    }
}
