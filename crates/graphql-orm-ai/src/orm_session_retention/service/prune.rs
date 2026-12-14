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
        Ok(report)
    }
}
