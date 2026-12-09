use std::sync::Arc;

use agql_auth::Clock;
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{EntityAccessKind, EntityAccessSurface, EntityPolicy};
use graphql_orm::graphql::pagination::KeysetConnectionInput;

use super::limits::AiSessionRetentionLimits;
use super::support::{
    DeletingRunCheckpointPurgeOutcome, ProviderSessionCleanupOutcome,
    RUN_CHECKPOINT_RETENTION_POLICY, RawCheckpointPurgeOutcome, SessionCandidatePage,
    SessionPruneOutcome, add_count,
};
use super::validation::validate_cursor;
use crate::AiOrmBackend;
use crate::orm_support::map_orm;
use crate::persistence::{AiSessionRecord, AiSessionRecordWhereInput};
use crate::{AiError, AiSessionRetentionReport, AiSessionRetentionService};

#[derive(Clone)]
struct SessionRetentionEntityPolicy {
    delegate: Option<Arc<dyn EntityPolicy<AiOrmBackend>>>,
}

impl EntityPolicy<AiOrmBackend> for SessionRetentionEntityPolicy {
    fn can_access_entity<'a>(
        &'a self,
        context: Option<&'a async_graphql::Context<'_>>,
        database: &'a Database<AiOrmBackend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        if surface == EntityAccessSurface::RetentionMaintenance {
            let allowed = entity_name == "AiRunCheckpointRecord"
                && policy_key == Some(RUN_CHECKPOINT_RETENTION_POLICY)
                && kind == EntityAccessKind::Write;
            return Box::pin(async move { Ok(allowed) });
        }
        if let Some(delegate) = &self.delegate {
            return delegate.can_access_entity(
                context,
                database,
                entity_name,
                policy_key,
                kind,
                surface,
            );
        }
        // Without a host policy the worker keeps the repository access it
        // uses; GraphQL surfaces through this handle stay refused.
        let allowed = surface == EntityAccessSurface::Repository;
        Box::pin(async move { Ok(allowed) })
    }
}

/// Trusted ORM-only worker for GraphQL-managed session retention.
///
/// The worker never opens or copies protected payloads. It deletes expired
/// provisional delta rows and age-expired terminal tool/approval payloads. A
/// separate retention transaction may then delete age-expired orphaned
/// protected coordinator checkpoints only after re-proving terminal run,
/// attempt-outcome, budget, final-output or tombstoned-tool dependencies. After
/// the deleting-session cutoff it deletes all bounded protected session event
/// rows. Protected context-summary checkpoints are deleted in bounded pages
/// before terminal proposal/item payloads are tombstoned under whole-session
/// bounds. A later whole-session proof tombstones every remaining protected
/// tool/approval payload only for exact terminal call/step/approval graphs.
/// Attachment artifacts then enter independently scheduled generation-fenced
/// exact-reference local/provider cleanup before their parent attachments;
/// only confirmed tombstones are deleted before eligible finalized message
/// blocks are scrubbed. Once those
/// sources are exhausted and every bounded run is terminal, the worker clears
/// current checkpoint pointers before a separate retention transaction
/// physically deletes append-only coordinator checkpoints. Unresolved accepted
/// proposals, active or uncertain tool authority, nonterminal runs, and
/// ambiguous local/provider deletion remain blocked. Redacted audit,
/// usage, egress, attempt, pricing, and skill facts remain non-purgeable.
pub struct OrmAiSessionRetentionService {
    pub(super) database: Database<AiOrmBackend>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) limits: AiSessionRetentionLimits,
    pub(super) stored_response_deletion:
        Option<Arc<dyn crate::AiStoredProviderResponseDeletionService>>,
    pub(super) stored_response_cleanup_limits: crate::AiStoredResponseCleanupLimits,
}

impl OrmAiSessionRetentionService {
    /// Creates a bounded trusted retention worker.
    pub fn new(
        database: Database<AiOrmBackend>,
        clock: Arc<dyn Clock>,
        limits: AiSessionRetentionLimits,
    ) -> Self {
        let mut database = crate::custody_field_policy::custody_database(database);
        let delegate = database.entity_policy().cloned();
        database.set_entity_policy(SessionRetentionEntityPolicy { delegate });
        Self {
            database,
            clock,
            limits,
            stored_response_deletion: None,
            stored_response_cleanup_limits: crate::AiStoredResponseCleanupLimits::default(),
        }
    }

    async fn candidates(&self, after: Option<String>) -> Result<SessionCandidatePage, AiError> {
        validate_cursor(after.as_deref())?;
        let connection = {
            let filter = AiSessionRecordWhereInput {
                state: Some(StringFilter {
                    in_list: Some(vec![
                        "active".to_owned(),
                        "archived".to_owned(),
                        "deleting".to_owned(),
                    ]),
                    ..Default::default()
                }),
                ..Default::default()
            };
            crate::orm_read_bounds::keyset_window(
                self.database.pagination_config().max_limit,
                KeysetConnectionInput {
                    after,
                    // Exactly `maximum_sessions` per pass: `keyset_window` reads
                    // them in pages within the database maximum.
                    first: Some(i64::try_from(self.limits.maximum_sessions).map_err(|_| {
                        AiError::InvalidConfiguration("invalid scan limit".to_owned())
                    })?),
                    ..Default::default()
                },
                move |chunk| {
                    AiSessionRecord::keyset_connection_page(&self.database, filter.clone(), chunk)
                },
            )
        }
        .await
        .map_err(map_orm)?;
        let next_cursor = connection
            .page_info
            .has_next_page
            .then_some(connection.page_info.end_cursor)
            .flatten();
        Ok(SessionCandidatePage {
            sessions: connection.edges.into_iter().map(|edge| edge.node).collect(),
            next_cursor,
        })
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
        let candidates = self.candidates(after_session_cursor).await?;
        let mut report = AiSessionRetentionReport {
            sessions_scanned: u32::try_from(candidates.sessions.len())
                .map_err(|_| AiError::PersistenceFailed)?,
            next_session_cursor: candidates.next_cursor,
            ..AiSessionRetentionReport::default()
        };
        let now = self.clock.now().unix_timestamp();
        for session in candidates.sessions {
            // One session's malformed rows or failed transaction must not stop
            // the rest of the page from being pruned; it is counted and
            // retried on a later pass.
            if self
                .prune_one_session(session, now, &mut report)
                .await
                .is_err()
            {
                report.sessions_failed = report.sessions_failed.saturating_add(1);
            }
        }
        Ok(report)
    }
}

impl OrmAiSessionRetentionService {
    async fn prune_one_session(
        &self,
        session: AiSessionRecord,
        now: i64,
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
        let checkpoint_purge_ready;
        let mut session_changed = false;
        match self.prune_session(session, now).await? {
            SessionPruneOutcome::NotReady => {
                report.sessions_not_ready += 1;
                return Ok(());
            }
            SessionPruneOutcome::Conflict => {
                report.sessions_conflicted += 1;
                return Ok(());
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
                if proposal_payload_purge_blocked {
                    report.proposal_payload_purges_blocked = report
                        .proposal_payload_purges_blocked
                        .checked_add(1)
                        .ok_or(AiError::PersistenceFailed)?;
                }
                if tool_payload_purge_blocked {
                    report.tool_payload_purges_blocked = report
                        .tool_payload_purges_blocked
                        .checked_add(1)
                        .ok_or(AiError::PersistenceFailed)?;
                }
                if raw_payload_purge_blocked {
                    report.raw_payload_purges_blocked = report
                        .raw_payload_purges_blocked
                        .checked_add(1)
                        .ok_or(AiError::PersistenceFailed)?;
                }
                if attachment_cleanup_blocked {
                    report.attachment_cleanups_blocked = report
                        .attachment_cleanups_blocked
                        .checked_add(1)
                        .ok_or(AiError::PersistenceFailed)?;
                }
                checkpoint_purge_ready = run_checkpoint_purge_ready;
                if run_checkpoint_purge_blocked {
                    report.run_checkpoint_purges_blocked = report
                        .run_checkpoint_purges_blocked
                        .checked_add(1)
                        .ok_or(AiError::PersistenceFailed)?;
                }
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
                session_changed = true;
                checkpoint_purge_ready = run_checkpoint_purge_ready;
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
                if proposal_payload_purge_blocked {
                    report.proposal_payload_purges_blocked = report
                        .proposal_payload_purges_blocked
                        .checked_add(1)
                        .ok_or(AiError::PersistenceFailed)?;
                }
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
                if tool_payload_purge_blocked {
                    report.tool_payload_purges_blocked = report
                        .tool_payload_purges_blocked
                        .checked_add(1)
                        .ok_or(AiError::PersistenceFailed)?;
                }
                if raw_payload_purge_blocked {
                    report.raw_payload_purges_blocked = report
                        .raw_payload_purges_blocked
                        .checked_add(1)
                        .ok_or(AiError::PersistenceFailed)?;
                }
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
                if attachment_cleanup_blocked {
                    report.attachment_cleanups_blocked = report
                        .attachment_cleanups_blocked
                        .checked_add(1)
                        .ok_or(AiError::PersistenceFailed)?;
                }
                report.deleting_session_run_checkpoint_references_cleared = add_count(
                    report.deleting_session_run_checkpoint_references_cleared,
                    run_checkpoint_references_cleared,
                )?;
                if run_checkpoint_purge_blocked {
                    report.run_checkpoint_purges_blocked = report
                        .run_checkpoint_purges_blocked
                        .checked_add(1)
                        .ok_or(AiError::PersistenceFailed)?;
                }
            }
        }
        if checkpoint_purge_ready {
            match self.purge_run_checkpoints(session_id, now).await? {
                DeletingRunCheckpointPurgeOutcome::Verified { deleted } => {
                    if deleted > 0 {
                        session_changed = true;
                        report.deleting_session_run_checkpoints_deleted =
                            add_count(report.deleting_session_run_checkpoints_deleted, deleted)?;
                    }
                    if self.finalize_deleted_session(session_id, now).await? {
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
            match self.purge_expired_run_checkpoints(session_id, now).await? {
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
