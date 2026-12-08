//! Service boundary traits and ORM adapters used by the supervised coordinator.

use async_trait::async_trait;

use super::types::{AiAdoptedClassifiedMutationBatch, AiSupervisedApprovalWait};
use crate::{
    AiAdoptedAutomaticMutationBatch, AiAdoptedSupervisedToolBatch, AiApplicationToolCallContext,
    AiError, AiRunLease, AiSupervisedResumeOutcome, AiToolResultEgressRoute,
    OrmAiApplicationToolCallService, OrmAiConsequentialToolCallService,
    OrmAiCoordinatorCheckpointService, OrmAiSupervisedResumeService,
};

/// Approval-staging boundary used by the coordinator.
#[async_trait]
pub trait AiAgentSupervisedApprovalStager: Send + Sync {
    /// Stages one exact provider-requested mutation for human review.
    ///
    /// # Errors
    ///
    /// Returns a safe error for invalid tool count/binding, preview or current
    /// authorization denial, protection failure, or persistence ambiguity.
    async fn stage(
        &self,
        lease: &AiRunLease,
        result: &crate::AiProviderCallResult,
        context: AiApplicationToolCallContext,
        expires_at: time::OffsetDateTime,
        recent_mfa_required: bool,
    ) -> Result<AiSupervisedApprovalWait, AiError>;
}

/// Fenced execution boundary for one generated automatic mutation.
#[async_trait]
pub trait AiAgentAutomaticMutationExecutor: Send + Sync {
    /// Persists the pre-effect fence, executes once, and converges every
    /// post-effect ambiguity to `RecoveryRequired`.
    async fn execute(
        &self,
        lease: &AiRunLease,
        result: &crate::AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
    ) -> Result<crate::AiConsequentialToolCallOutcome, AiError>;
}

#[async_trait]
impl AiAgentAutomaticMutationExecutor for OrmAiApplicationToolCallService {
    async fn execute(
        &self,
        lease: &AiRunLease,
        result: &crate::AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
    ) -> Result<crate::AiConsequentialToolCallOutcome, AiError> {
        self.execute_automatic_mutation(lease, result, context, route)
            .await
    }
}

#[async_trait]
impl AiAgentSupervisedApprovalStager for OrmAiConsequentialToolCallService {
    async fn stage(
        &self,
        lease: &AiRunLease,
        result: &crate::AiProviderCallResult,
        context: AiApplicationToolCallContext,
        expires_at: time::OffsetDateTime,
        recent_mfa_required: bool,
    ) -> Result<AiSupervisedApprovalWait, AiError> {
        self.request_approval(lease, result, context, expires_at, recent_mfa_required)
            .await
            .map(AiSupervisedApprovalWait::from_requested)
    }
}

/// Protected supervised-checkpoint adoption and one-shot consumption.
#[async_trait]
pub trait AiAgentSupervisedCheckpointControl: Send + Sync {
    /// Selects and opens the exact classified checkpoint kind.
    ///
    /// # Errors
    ///
    /// Returns a safe error for a missing, unknown, malformed, or unauthorized
    /// linked checkpoint. Implementations must never reinterpret a failed
    /// proof as another checkpoint kind.
    async fn adopt_classified(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedClassifiedMutationBatch>, AiError> {
        if let Some(adopted) = self.adopt(lease).await? {
            return Ok(Some(AiAdoptedClassifiedMutationBatch::Supervised(adopted)));
        }
        if let Some(adopted) = self.adopt_automatic(lease).await? {
            return Ok(Some(AiAdoptedClassifiedMutationBatch::Automatic(adopted)));
        }
        self.adopt_subscription(lease)
            .await
            .map(|adopted| adopted.map(AiAdoptedClassifiedMutationBatch::Subscription))
    }

    /// Reopens the exact linked supervised result under current authority.
    ///
    /// # Errors
    ///
    /// Returns a safe error for malformed, stale, unauthorized, or unprovable
    /// protected checkpoint state.
    async fn adopt(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedSupervisedToolBatch>, AiError>;

    /// Consumes the exact adoption proof before provider transport.
    ///
    /// # Errors
    ///
    /// Returns a safe error unless the proof remains linked through the
    /// current row-version fence.
    async fn consume(
        &self,
        lease: &AiRunLease,
        adopted: &AiAdoptedSupervisedToolBatch,
    ) -> Result<AiRunLease, AiError>;

    /// Reopens an exact completed automatic-mutation result under current
    /// authority.
    ///
    /// # Errors
    ///
    /// Returns a safe error for malformed, stale, unauthorized, or unprovable
    /// protected checkpoint state.
    async fn adopt_automatic(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedAutomaticMutationBatch>, AiError> {
        Ok(None)
    }

    /// Consumes an exact automatic-mutation checkpoint before provider
    /// transport.
    ///
    /// # Errors
    ///
    /// Returns a safe error unless the proof remains linked through the
    /// current row-version fence.
    async fn consume_automatic(
        &self,
        _lease: &AiRunLease,
        _adopted: &AiAdoptedAutomaticMutationBatch,
    ) -> Result<AiRunLease, AiError> {
        Err(AiError::Conflict)
    }

    /// Reopens one exact bounded subscription-wait result.
    async fn adopt_subscription(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Option<crate::AiAdoptedReadOnlyToolBatch>, AiError> {
        Ok(None)
    }

    /// Consumes one subscription adoption before provider transport.
    async fn consume_subscription(
        &self,
        _lease: &AiRunLease,
        _adopted: &crate::AiAdoptedReadOnlyToolBatch,
    ) -> Result<AiRunLease, AiError> {
        Err(AiError::Conflict)
    }
}

#[async_trait]
impl AiAgentSupervisedCheckpointControl for OrmAiCoordinatorCheckpointService {
    async fn adopt_classified(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedClassifiedMutationBatch>, AiError> {
        self.adopt_classified_mutation_batch(lease).await
    }

    async fn adopt(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedSupervisedToolBatch>, AiError> {
        self.adopt_supervised_tool_batch(lease).await
    }

    async fn consume(
        &self,
        lease: &AiRunLease,
        adopted: &AiAdoptedSupervisedToolBatch,
    ) -> Result<AiRunLease, AiError> {
        self.consume_supervised_before_provider(lease, adopted)
            .await
    }

    async fn adopt_automatic(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedAutomaticMutationBatch>, AiError> {
        self.adopt_automatic_mutation_batch(lease).await
    }

    async fn consume_automatic(
        &self,
        lease: &AiRunLease,
        adopted: &AiAdoptedAutomaticMutationBatch,
    ) -> Result<AiRunLease, AiError> {
        self.consume_automatic_mutation_before_provider(lease, adopted)
            .await
    }
}

/// Approved-wait execution boundary used by the top-level coordinator.
#[async_trait]
pub trait AiAgentSupervisedResumeExecutor: Send + Sync {
    /// Executes and protects one exact approved claim without provider I/O.
    ///
    /// # Errors
    ///
    /// Returns a safe error before resolver ambiguity for stale or denied
    /// evidence; consequential ambiguity is returned durably in the outcome.
    async fn resume(
        &self,
        claim: &crate::AiApprovedRunClaim,
    ) -> Result<AiSupervisedResumeOutcome, AiError>;
}

#[async_trait]
impl AiAgentSupervisedResumeExecutor for OrmAiSupervisedResumeService {
    async fn resume(
        &self,
        claim: &crate::AiApprovedRunClaim,
    ) -> Result<AiSupervisedResumeOutcome, AiError> {
        self.execute_claimed(claim).await
    }
}
