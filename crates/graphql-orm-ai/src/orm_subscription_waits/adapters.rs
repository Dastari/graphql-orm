//! Coordinator checkpoint adapters over the durable wait service.

use std::sync::Arc;

use async_trait::async_trait;
use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use crate::orm_runs::missing_row_failure;
use crate::orm_support::map_orm;
use crate::persistence::AiRunCheckpointRecord;
use crate::{AiError, AiRunLease};

use super::admission::AiWithheldSubscriptionResult;
use super::service::OrmAiSubscriptionWaitService;

/// Routes subscription-adoption checkpoints to the durable waiter service and
/// every other checkpoint to the existing canonical adopter.
pub struct AiSubscriptionCheckpointAdopter {
    waits: Arc<OrmAiSubscriptionWaitService>,
    fallback: Arc<dyn crate::AiAgentCheckpointAdopter>,
}

impl AiSubscriptionCheckpointAdopter {
    /// Creates the single coordinator adopter used when durable waits are enabled.
    pub fn new(
        waits: Arc<OrmAiSubscriptionWaitService>,
        fallback: Arc<dyn crate::AiAgentCheckpointAdopter>,
    ) -> Self {
        Self { waits, fallback }
    }
}

/// Extends the classified-mutation coordinator with the same durable
/// subscription adoption state machine used by the read-only coordinator.
///
/// Supervised and automatic mutation checkpoints remain owned by the supplied
/// canonical fallback. Only `subscription_wait_adopted` checkpoints are opened
/// and consumed by the waiter service, so resumption cannot bypass the
/// coordinator's ordinary mutation classification.
pub struct AiSupervisedSubscriptionCheckpointControl {
    waits: Arc<OrmAiSubscriptionWaitService>,
    fallback: Arc<dyn crate::AiAgentSupervisedCheckpointControl>,
}

impl AiSupervisedSubscriptionCheckpointControl {
    /// Creates the single classified-checkpoint control used when durable
    /// subscription waits are enabled for a supervised coordinator.
    pub fn new(
        waits: Arc<OrmAiSubscriptionWaitService>,
        fallback: Arc<dyn crate::AiAgentSupervisedCheckpointControl>,
    ) -> Self {
        Self { waits, fallback }
    }
}

#[async_trait]
impl crate::AiAgentCheckpointAdopter for AiSubscriptionCheckpointAdopter {
    async fn admit_subscription_results(
        &self,
        lease: &AiRunLease,
    ) -> Result<Vec<AiWithheldSubscriptionResult>, AiError> {
        // The fallback's own admission runs inside the version bracket.
        self.waits
            .admit_bracketed(lease, || self.fallback.admit_subscription_results(lease))
            .await
    }

    async fn subscription_adoption_egress_denied_closed(
        &self,
        lease: &AiRunLease,
    ) -> Result<bool, AiError> {
        if self.waits.adoption_egress_denied_closed(lease).await? {
            return Ok(true);
        }
        self.fallback
            .subscription_adoption_egress_denied_closed(lease)
            .await
    }

    async fn adopt_tool_batch(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<crate::AiAdoptedReadOnlyToolBatch>, AiError> {
        let Some(checkpoint_id) = lease.latest_checkpoint_id() else {
            return Ok(None);
        };
        match self.waits.adopt_wait(lease, checkpoint_id).await? {
            Some(adopted) => Ok(Some(adopted)),
            None => self.fallback.adopt_tool_batch(lease).await,
        }
    }

    async fn consume_before_provider(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<AiRunLease, AiError> {
        let Some(checkpoint) =
            AiRunCheckpointRecord::find_by_id(self.waits.custody_database(), &checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Err(missing_row_failure(self.waits.database(), AiError::NotFound).await);
        };
        if checkpoint.checkpoint_kind == "subscription_wait_adopted" {
            self.waits.consume_wait_adoption(lease, checkpoint_id).await
        } else {
            self.fallback
                .consume_before_provider(lease, checkpoint_id)
                .await
        }
    }
}

#[async_trait]
impl crate::AiAgentSupervisedCheckpointControl for AiSupervisedSubscriptionCheckpointControl {
    async fn admit_subscription_results(
        &self,
        lease: &AiRunLease,
    ) -> Result<Vec<AiWithheldSubscriptionResult>, AiError> {
        // The fallback's own admission runs inside the version bracket.
        self.waits
            .admit_bracketed(lease, || self.fallback.admit_subscription_results(lease))
            .await
    }

    async fn subscription_adoption_egress_denied_closed(
        &self,
        lease: &AiRunLease,
    ) -> Result<bool, AiError> {
        if self.waits.adoption_egress_denied_closed(lease).await? {
            return Ok(true);
        }
        self.fallback
            .subscription_adoption_egress_denied_closed(lease)
            .await
    }

    async fn adopt(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<crate::AiAdoptedSupervisedToolBatch>, AiError> {
        self.fallback.adopt(lease).await
    }

    async fn consume(
        &self,
        lease: &AiRunLease,
        adopted: &crate::AiAdoptedSupervisedToolBatch,
    ) -> Result<AiRunLease, AiError> {
        self.fallback.consume(lease, adopted).await
    }

    async fn adopt_automatic(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<crate::AiAdoptedAutomaticMutationBatch>, AiError> {
        self.fallback.adopt_automatic(lease).await
    }

    async fn consume_automatic(
        &self,
        lease: &AiRunLease,
        adopted: &crate::AiAdoptedAutomaticMutationBatch,
    ) -> Result<AiRunLease, AiError> {
        self.fallback.consume_automatic(lease, adopted).await
    }

    async fn adopt_subscription(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<crate::AiAdoptedReadOnlyToolBatch>, AiError> {
        let Some(checkpoint_id) = lease.latest_checkpoint_id() else {
            return Ok(None);
        };
        self.waits.adopt_wait(lease, checkpoint_id).await
    }

    async fn consume_subscription(
        &self,
        lease: &AiRunLease,
        adopted: &crate::AiAdoptedReadOnlyToolBatch,
    ) -> Result<AiRunLease, AiError> {
        self.waits
            .consume_wait_adoption(lease, adopted.checkpoint_id())
            .await
    }
}
