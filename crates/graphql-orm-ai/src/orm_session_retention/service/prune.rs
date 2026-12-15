use async_trait::async_trait;

use super::OrmAiSessionRetentionService;
use crate::{AiError, AiSessionRetentionReport, AiSessionRetentionService};

impl OrmAiSessionRetentionService {
    fn warn_filtering_not_excluded(
        &self,
        report: &AiSessionRetentionReport,
        pass_error: Option<&AiError>,
    ) {
        let row_policy_registered = self.database.row_policy().is_some();
        let reason = if row_policy_registered {
            "orm_row_policy"
        } else {
            "database_row_security"
        };
        tracing::warn!(
            reason,
            row_policy_registered,
            sessions_failed = report.sessions_failed,
            sessions_not_ready = report.sessions_not_ready,
            proposal_payload_purges_blocked = report.proposal_payload_purges_blocked,
            attachment_cleanups_blocked = report.attachment_cleanups_blocked,
            provider_session_cleanups_blocked = report.provider_session_cleanups_blocked,
            messages_blocked = report.messages_blocked,
            tool_payload_purges_blocked = report.tool_payload_purges_blocked,
            raw_payload_purges_blocked = report.raw_payload_purges_blocked,
            run_checkpoint_purges_blocked = report.run_checkpoint_purges_blocked,
            raw_checkpoint_purges_blocked = report.raw_checkpoint_purges_blocked,
            pass_error = pass_error.map(AiError::classification),
            "AI session retention cannot exclude row filtering on its database handle; \
             deleting-session purges and finalization and age-based message/checkpoint purges \
             cannot complete, and hidden rows may block or fail sessions (or fail the pass with \
             Forbidden), until retention runs on a dedicated handle without an ORM row policy and \
             with database row-level security inactive on all AI tables"
        );
    }
}

#[async_trait]
impl AiSessionRetentionService for OrmAiSessionRetentionService {
    async fn prune_session_content(
        &self,
        after_session_cursor: Option<String>,
    ) -> Result<AiSessionRetentionReport, AiError> {
        if cfg!(feature = "_mssql") {
            return Err(AiError::InvalidConfiguration(
                "SQL Server does not support the required append-only checkpoint purge for AI session retention".to_owned(),
            ));
        }
        let filtering_excluded = crate::orm_runs::recovery_filtering_excluded(&self.database).await;
        let candidates = match self.candidates(after_session_cursor).await {
            Ok(candidates) => candidates,
            Err(error) => {
                if !filtering_excluded && !matches!(error, AiError::InvalidInput(_)) {
                    self.warn_filtering_not_excluded(
                        &AiSessionRetentionReport::default(),
                        Some(&error),
                    );
                }
                return Err(error);
            }
        };
        let mut report = AiSessionRetentionReport {
            sessions_scanned: u32::try_from(candidates.sessions.len())
                .map_err(|_| AiError::PersistenceFailed)?,
            next_session_cursor: candidates.next_cursor,
            ..AiSessionRetentionReport::default()
        };
        let now = self.clock.now().unix_timestamp();
        for session in candidates.sessions {
            let session_id = session.id;
            // One session's malformed rows or failed transaction must not stop
            // the rest of the page from being pruned; it is counted, logged by
            // ID without content, and retried on a later pass.
            if let Err(error) = self
                .prune_one_session(session, now, filtering_excluded, &mut report)
                .await
            {
                tracing::warn!(
                    session_id = %session_id,
                    error = error.classification(),
                    "AI session retention could not prune session"
                );
                report.sessions_failed = report.sessions_failed.saturating_add(1);
            }
        }
        if !filtering_excluded {
            self.warn_filtering_not_excluded(&report, None);
        }
        Ok(report)
    }
}
