use std::sync::Arc;

use agql_auth::Clock;
use graphql_orm::db::Database;

use super::super::limits::AiSessionRetentionLimits;
use super::entity_policy::SessionRetentionEntityPolicy;
use crate::AiOrmBackend;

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
    pub(in crate::orm_session_retention) database: Database<AiOrmBackend>,
    pub(in crate::orm_session_retention) clock: Arc<dyn Clock>,
    pub(in crate::orm_session_retention) limits: AiSessionRetentionLimits,
    pub(in crate::orm_session_retention) stored_response_deletion:
        Option<Arc<dyn crate::AiStoredProviderResponseDeletionService>>,
    pub(in crate::orm_session_retention) stored_response_cleanup_limits:
        crate::AiStoredResponseCleanupLimits,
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
}
