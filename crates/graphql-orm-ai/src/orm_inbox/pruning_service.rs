//! Configuration limits and constructor for ORM-backed inbox retention pruning.

use std::sync::Arc;

use agql_auth::Clock;
use graphql_orm::db::Database;

use crate::{AiError, AiOrmBackend};

/// Deployment-owned hard limits for one inbox retention pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiInboxPruningLimits {
    pub(super) maximum_streams: usize,
    pub(super) maximum_events_per_stream: usize,
}

impl AiInboxPruningLimits {
    /// Creates validated scan and delete bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless stream count is in
    /// `1..=256` and per-stream event count is in `1..=5_000`.
    pub fn new(maximum_streams: usize, maximum_events_per_stream: usize) -> Result<Self, AiError> {
        if !(1..=256).contains(&maximum_streams)
            || !(1..=5_000).contains(&maximum_events_per_stream)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid inbox pruning limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_streams,
            maximum_events_per_stream,
        })
    }

    /// Maximum principal streams considered per pass.
    pub const fn maximum_streams(&self) -> usize {
        self.maximum_streams
    }

    /// Maximum event rows inspected/deleted for one stream per pass.
    pub const fn maximum_events_per_stream(&self) -> usize {
        self.maximum_events_per_stream
    }
}

impl Default for AiInboxPruningLimits {
    fn default() -> Self {
        Self {
            maximum_streams: 50,
            maximum_events_per_stream: 500,
        }
    }
}

/// ORM-only host worker for GraphQL-managed principal-inbox retention.
///
/// The worker never opens protected event payloads. Each stream prefix,
/// applicable scope policy, CAS cursor advance, event deletion, and redacted
/// audit fact are evaluated in one state-machine transaction.
pub struct OrmAiInboxPruningService {
    pub(super) database: Database<AiOrmBackend>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) limits: AiInboxPruningLimits,
}

impl OrmAiInboxPruningService {
    /// Creates a bounded pruning worker.
    pub fn new(
        database: Database<AiOrmBackend>,
        clock: Arc<dyn Clock>,
        limits: AiInboxPruningLimits,
    ) -> Self {
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            database,
            clock,
            limits,
        }
    }
}
