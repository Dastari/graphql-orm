//! Minimal fenced run-control boundary and default ORM service adapter.

use async_trait::async_trait;

use crate::{AiError, AiRunCompletion, AiRunLease, OrmAiRunService};

/// Minimal fenced run operations required by the coordinator.
///
/// Alternative implementations must preserve the same attempt, generation,
/// expiry, and row-version checks as [`OrmAiRunService`]. This seam is intended
/// for conformance testing and deployment wrapping, not weaker persistence.
#[async_trait]
pub trait AiAgentRunControl: Send + Sync {
    /// Moves a freshly claimed lease to `Running` and renews its proof.
    ///
    /// # Errors
    ///
    /// Fails closed when the claim is expired, stale, malformed, or cannot be
    /// persisted.
    async fn start(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError>;

    /// Renews one current running proof.
    ///
    /// # Errors
    ///
    /// Fails closed when the fence is expired, stale, malformed, or cannot be
    /// persisted.
    async fn heartbeat(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError>;

    /// Reads an already-terminal owner cancellation for the exact attempt.
    async fn cancellation(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Option<crate::AiRunCancellation>, AiError> {
        Ok(None)
    }

    /// Waits up to a bounded interval for cancellation. Implementations may
    /// accelerate this with process-local notifications, but durable state is
    /// authoritative.
    async fn wait_for_cancellation(
        &self,
        lease: &AiRunLease,
        maximum_wait: std::time::Duration,
    ) -> Result<Option<crate::AiRunCancellation>, AiError> {
        tokio::time::sleep(maximum_wait).await;
        self.cancellation(lease).await
    }

    /// Commits one exact terminal/recovery outcome.
    ///
    /// # Errors
    ///
    /// Fails closed when the fence/outcome is stale, invalid, duplicate, or
    /// cannot be persisted.
    async fn finish(&self, lease: &AiRunLease, completion: AiRunCompletion) -> Result<(), AiError>;

    /// Relinquishes the current fence and schedules a bounded retry.
    ///
    /// The default denies so alternate run-control implementations do not
    /// acquire retry semantics implicitly.
    ///
    /// # Errors
    ///
    /// Fails closed when the delay/code is invalid, the retry ceiling is
    /// exhausted, or the fence cannot be persisted.
    async fn schedule_retry(
        &self,
        _lease: &AiRunLease,
        _delay: time::Duration,
        _error_code: &str,
    ) -> Result<(), AiError> {
        Err(AiError::RuntimeNotReady)
    }

    /// Records a response the provider retains, as soon as the turn returns,
    /// so the stored-response ledger can delete it after the session is
    /// deleted, whatever happens to the turn afterwards.
    ///
    /// The default records nothing; the ORM run service records OpenAI
    /// responses sent with `store: true`.
    ///
    /// # Errors
    ///
    /// Fails closed when the run cannot be read or the record cannot be
    /// persisted.
    async fn record_retained_provider_response(
        &self,
        _lease: &AiRunLease,
        _result: &crate::AiProviderCallResult,
    ) -> Result<(), AiError> {
        Ok(())
    }
}

#[async_trait]
impl AiAgentRunControl for OrmAiRunService {
    async fn start(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError> {
        OrmAiRunService::start(self, lease).await
    }

    async fn heartbeat(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError> {
        OrmAiRunService::heartbeat(self, lease).await
    }

    async fn cancellation(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<crate::AiRunCancellation>, AiError> {
        OrmAiRunService::cancellation(self, lease).await
    }

    async fn wait_for_cancellation(
        &self,
        lease: &AiRunLease,
        maximum_wait: std::time::Duration,
    ) -> Result<Option<crate::AiRunCancellation>, AiError> {
        OrmAiRunService::wait_for_cancellation(self, lease, maximum_wait).await
    }

    async fn finish(&self, lease: &AiRunLease, completion: AiRunCompletion) -> Result<(), AiError> {
        OrmAiRunService::finish(self, lease, completion).await
    }

    async fn schedule_retry(
        &self,
        lease: &AiRunLease,
        delay: time::Duration,
        error_code: &str,
    ) -> Result<(), AiError> {
        OrmAiRunService::schedule_retry(self, lease, delay, error_code).await
    }

    async fn record_retained_provider_response(
        &self,
        lease: &AiRunLease,
        result: &crate::AiProviderCallResult,
    ) -> Result<(), AiError> {
        OrmAiRunService::record_retained_provider_response(self, lease, result).await
    }
}
