//! `OrmAiRunService` construction, configuration accessors, and database handles.

use std::sync::Arc;

use agql_auth::Clock;
use graphql_orm::db::Database;
use time::Duration;

use super::super::types::{AiRunServiceLimits, OrmAiRunService};
use crate::{AiOrmBackend, AiRunCancellationHub};

impl OrmAiRunService {
    pub(crate) const fn maximum_transaction_retries(&self) -> usize {
        self.limits.maximum_transaction_retries
    }

    pub(crate) const fn lease_ttl(&self) -> Duration {
        self.limits.lease_ttl
    }

    /// Creates an ORM-backed run service.
    pub fn new(
        database: Database<AiOrmBackend>,
        clock: Arc<dyn Clock>,
        limits: AiRunServiceLimits,
    ) -> Self {
        let host_database = database.clone();
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            host_database,
            database,
            clock,
            limits,
            cancellation_hub: None,
        }
    }

    /// Enables process-local immediate cancellation wakeups. Durable polling
    /// remains authoritative when the notification is absent or missed.
    #[must_use]
    pub fn with_cancellation_hub(mut self, hub: Arc<AiRunCancellationHub>) -> Self {
        self.cancellation_hub = Some(hub);
        self
    }

    /// Returns the ORM database handle for host schema composition.
    // The public accessor returns the host's handle; `database` is the
    // crate's internal handle and never leaves the crate.
    #[allow(clippy::misnamed_getters)]
    pub fn database(&self) -> &Database<AiOrmBackend> {
        &self.host_database
    }

    /// The crate's internal handle: the host handle behind the custody field policy.
    pub(crate) fn custody_database(&self) -> &Database<AiOrmBackend> {
        &self.database
    }
}
