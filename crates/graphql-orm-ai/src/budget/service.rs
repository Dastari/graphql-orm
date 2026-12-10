use agql_auth::ResolvedPrincipal;
use async_trait::async_trait;

use super::{
    AiBudgetReconciliation, AiBudgetReconciliationResult, AiBudgetReservation,
    AiBudgetReservationRequest, AiUsageRecordingDetails,
};
use crate::AiError;

/// Transactional budget boundary implemented with `graphql-orm` operations.
#[async_trait]
pub trait AiBudgetService: Send + Sync {
    /// Atomically checks and reserves every applicable budget counter.
    ///
    /// # Errors
    ///
    /// Returns an error when principal freshness, scope/fence binding,
    /// idempotency, configuration, persistence, or any applicable capacity
    /// check fails.
    async fn reserve(
        &self,
        principal: &ResolvedPrincipal,
        request: AiBudgetReservationRequest,
    ) -> Result<AiBudgetReservation, AiError>;

    /// Reconciles actual usage or retains capacity for uncertain recovery.
    ///
    /// Orchestration must durably mark a reservation uncertain immediately
    /// before handing its already-authorized proof to provider transport. This
    /// prevents an unobserved/ambiguous call from later taking the ordinary
    /// unused-release path.
    ///
    /// # Errors
    ///
    /// Returns an error for stale principal/fence state, a conflicting replay,
    /// malformed usage, missing counters, or persistence failure.
    async fn reconcile(
        &self,
        principal: &ResolvedPrincipal,
        reconciliation: AiBudgetReconciliation,
    ) -> Result<AiBudgetReconciliationResult, AiError>;

    /// Reconciles actual usage while recording optional 5-channel token
    /// sub-channels, harness attribution, and cache savings onto the immutable
    /// usage ledger.
    ///
    /// Replaying an already-committed reservation with identical non-default
    /// `details` is idempotent; replaying with conflicting non-default
    /// `details` returns [`AiError::Conflict`]. Calling [`Self::reconcile`]
    /// (default details) remains idempotent against an existing committed
    /// reservation.
    ///
    /// Implementations that do not override this method fall back to
    /// [`Self::reconcile`].
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::reconcile`], plus
    /// [`AiError::InvalidInput`] when sub-channel counts exceed total input or
    /// output tokens, or [`AiError::Conflict`] on a conflicting non-default
    /// detail replay.
    async fn reconcile_with_usage_details(
        &self,
        principal: &ResolvedPrincipal,
        reconciliation: AiBudgetReconciliation,
        _details: AiUsageRecordingDetails,
    ) -> Result<AiBudgetReconciliationResult, AiError> {
        self.reconcile(principal, reconciliation).await
    }
}
