use super::super::support::{
    DeletingRunCheckpointPurgeOutcome, ProviderSessionCleanupOutcome, RawCheckpointPurgeOutcome,
    add_count,
};
use super::OrmAiSessionRetentionService;
use super::report::{SessionPruneStep, apply_session_prune_outcome};
use crate::persistence::AiSessionRecord;
use crate::{AiError, AiSessionRetentionReport};

impl OrmAiSessionRetentionService {
    pub(super) async fn prune_one_session(
        &self,
        session: AiSessionRecord,
        now: i64,
        filtering_excluded: bool,
        report: &mut AiSessionRetentionReport,
    ) -> Result<(), AiError> {
        let session_id = session.id;
        if session.state == "deleting" {
            match self
                .request_provider_session_cleanup(session_id, now)
                .await?
            {
                ProviderSessionCleanupOutcome::Absent => {}
                ProviderSessionCleanupOutcome::Requested => {
                    report.deleting_session_provider_cleanups_requested = report
                        .deleting_session_provider_cleanups_requested
                        .checked_add(1)
                        .ok_or(AiError::PersistenceFailed)?;
                    report.provider_session_cleanups_blocked = report
                        .provider_session_cleanups_blocked
                        .checked_add(1)
                        .ok_or(AiError::PersistenceFailed)?;
                }
                ProviderSessionCleanupOutcome::Blocked => {
                    report.provider_session_cleanups_blocked = report
                        .provider_session_cleanups_blocked
                        .checked_add(1)
                        .ok_or(AiError::PersistenceFailed)?;
                }
            }
            // Hand the session's provider-retained responses to the
            // stored-response ledger once the purge cutoff has passed.
            self.release_stored_provider_responses(session_id, now)
                .await?;
        }
        let outcome = self.prune_session(session, now, filtering_excluded).await?;
        let (mut session_changed, checkpoint_purge_ready) =
            match apply_session_prune_outcome(outcome, report)? {
                SessionPruneStep::EarlyExit => return Ok(()),
                SessionPruneStep::Continue {
                    session_changed,
                    checkpoint_purge_ready,
                } => (session_changed, checkpoint_purge_ready),
            };
        if checkpoint_purge_ready {
            match self
                .purge_run_checkpoints(session_id, now, filtering_excluded)
                .await?
            {
                DeletingRunCheckpointPurgeOutcome::Verified { deleted } => {
                    if deleted > 0 {
                        session_changed = true;
                        report.deleting_session_run_checkpoints_deleted =
                            add_count(report.deleting_session_run_checkpoints_deleted, deleted)?;
                    }
                    if self
                        .finalize_deleted_session(session_id, now, filtering_excluded)
                        .await?
                    {
                        session_changed = true;
                        report.deleting_sessions_finalized = report
                            .deleting_sessions_finalized
                            .checked_add(1)
                            .ok_or(AiError::PersistenceFailed)?;
                    }
                }
                DeletingRunCheckpointPurgeOutcome::Blocked => {
                    report.run_checkpoint_purges_blocked = report
                        .run_checkpoint_purges_blocked
                        .checked_add(1)
                        .ok_or(AiError::PersistenceFailed)?;
                }
            }
        } else {
            match self
                .purge_expired_run_checkpoints(session_id, now, filtering_excluded)
                .await?
            {
                RawCheckpointPurgeOutcome::Deleted(deleted) => {
                    session_changed = true;
                    report.expired_run_checkpoints_deleted =
                        add_count(report.expired_run_checkpoints_deleted, deleted)?;
                }
                RawCheckpointPurgeOutcome::Blocked => {
                    report.raw_checkpoint_purges_blocked = report
                        .raw_checkpoint_purges_blocked
                        .checked_add(1)
                        .ok_or(AiError::PersistenceFailed)?;
                }
                RawCheckpointPurgeOutcome::NotApplicable | RawCheckpointPurgeOutcome::Noop => {}
            }
        }
        if session_changed {
            report.sessions_changed = report
                .sessions_changed
                .checked_add(1)
                .ok_or(AiError::PersistenceFailed)?;
        }
        Ok(())
    }
}
