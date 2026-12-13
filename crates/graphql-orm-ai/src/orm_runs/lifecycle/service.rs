//! Run service construction and worker cancellation signals.

use std::sync::Arc;

use agql_auth::{Clock, PrincipalReference};
use graphql_orm::db::Database;
use time::Duration;

use crate::orm_runs::{AiRunLease, AiRunServiceLimits, OrmAiRunService};
use crate::persistence::AiRunRecord;
use crate::{AiError, AiOrmBackend, AiRunCancellation, AiRunCancellationHub, AiRunState};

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
            approved_sweep: Arc::default(),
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

    /// Observes whether an owner cancellation has already won the exact run
    /// attempt/generation fence.
    pub async fn cancellation(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiRunCancellation>, AiError> {
        let current = AiRunRecord::find_by_id(&self.database, &lease.run_id.0)
            .await
            .map_err(|_| AiError::PersistenceFailed)?
            .ok_or(AiError::NotFound)?;
        let stored_reference: PrincipalReference =
            serde_json::from_value(current.principal_reference.clone())
                .map_err(|_| AiError::PersistenceFailed)?;
        if current.session_id != lease.session_id.0
            || current.input_message_id != lease.input_message_id
            || stored_reference != lease.principal_reference
            || current.attempt_id != Some(lease.attempt_id)
            || current.lease_generation != lease.lease_generation
        {
            return Err(AiError::Conflict);
        }
        if current.state != AiRunState::Cancelled.as_str() {
            return Ok(None);
        }
        let request_id = current
            .cancellation_request_id
            .ok_or(AiError::PersistenceFailed)?;
        let requested_at = current
            .cancellation_requested_at
            .ok_or(AiError::PersistenceFailed)?;
        Ok(Some(AiRunCancellation::new(
            lease.session_id,
            lease.run_id,
            request_id,
            requested_at,
        )))
    }

    /// Waits for a process-local wakeup or the bounded durable polling
    /// deadline, then reads the authoritative cancellation state.
    pub async fn wait_for_cancellation(
        &self,
        lease: &AiRunLease,
        maximum_wait: std::time::Duration,
    ) -> Result<Option<AiRunCancellation>, AiError> {
        // Listen first, then read: a cancellation committed and announced
        // between the read and the wait still wakes this call.
        let subscription = self.cancellation_hub.as_ref().map(|hub| hub.subscribe());
        if let Some(cancellation) = self.cancellation(lease).await? {
            return Ok(Some(cancellation));
        }
        if maximum_wait.is_zero() {
            return Ok(None);
        }
        if let Some(subscription) = subscription {
            subscription.wait(lease.run_id, maximum_wait).await;
        } else {
            tokio::time::sleep(maximum_wait).await;
        }
        self.cancellation(lease).await
    }
}
