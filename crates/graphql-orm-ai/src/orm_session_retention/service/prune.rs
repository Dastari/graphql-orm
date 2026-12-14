use async_trait::async_trait;

use super::OrmAiSessionRetentionService;
use crate::{AiError, AiSessionRetentionReport, AiSessionRetentionService};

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
        let candidates = self.candidates(after_session_cursor).await?;
        let mut report = AiSessionRetentionReport {
            sessions_scanned: u32::try_from(candidates.sessions.len())
                .map_err(|_| AiError::PersistenceFailed)?,
            next_session_cursor: candidates.next_cursor,
            ..AiSessionRetentionReport::default()
        };
        let now = self.clock.now().unix_timestamp();
        let filtering_excluded = crate::orm_runs::recovery_filtering_excluded(&self.database).await;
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
        if !filtering_excluded
            && (report.run_checkpoint_purges_blocked > 0
                || report.raw_checkpoint_purges_blocked > 0
                || report.tool_payload_purges_blocked > 0
                || report.raw_payload_purges_blocked > 0)
        {
            let row_policy_registered = self.database.row_policy().is_some();
            let reason = if row_policy_registered {
                "orm_row_policy"
            } else {
                "database_row_security"
            };
            tracing::warn!(
                reason,
                row_policy_registered,
                run_checkpoint_purges_blocked = report.run_checkpoint_purges_blocked,
                raw_checkpoint_purges_blocked = report.raw_checkpoint_purges_blocked,
                tool_payload_purges_blocked = report.tool_payload_purges_blocked,
                raw_payload_purges_blocked = report.raw_payload_purges_blocked,
                "AI session retention cannot exclude row filtering on its database handle; \
                 sessions wait without failing and checkpoint purges and deleted-session \
                 finalization remain blocked until retention runs on a dedicated handle \
                 without an ORM row policy and with database row-level security inactive \
                 on all AI tables"
            );
        }
        Ok(report)
    }
}
