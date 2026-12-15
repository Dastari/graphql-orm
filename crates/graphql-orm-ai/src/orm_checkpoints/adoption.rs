use async_trait::async_trait;
use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use super::native;
use super::payloads::CompletedToolCheckpointClass;
use super::service::OrmAiCoordinatorCheckpointService;
use crate::orm_support::map_orm;
use crate::persistence::AiRunCheckpointRecord;
use crate::{
    AiAdoptedAutomaticMutationBatch, AiAdoptedClassifiedMutationBatch, AiAdoptedReadOnlyToolBatch,
    AiAgentCheckpointAdopter, AiError, AiRunLease,
};

impl OrmAiCoordinatorCheckpointService {
    /// Answers a coordinator for a linked row that was not found: a refusal only
    /// when the row is certainly gone, and a temporary failure while a policy
    /// may be hiding it.
    pub(crate) async fn keep_hidden_rows_open<T>(
        &self,
        result: Result<T, AiError>,
    ) -> Result<T, AiError> {
        match result {
            Err(error) => {
                Err(crate::orm_runs::missing_row_failure(self.run_service.database(), error).await)
            }
            found => found,
        }
    }

    /// Reopens one exact completed automatic-mutation result under current
    /// authority without replaying its non-idempotent resolver.
    ///
    /// # Errors
    ///
    /// Returns a safe error unless the latest checkpoint is the exact
    /// automatic-mutation kind and every provider, tool, result, egress,
    /// principal, rule, and lease binding remains valid.
    pub async fn adopt_automatic_mutation_batch(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedAutomaticMutationBatch>, AiError> {
        match lease.latest_checkpoint_id() {
            Some(checkpoint_id) => self
                .adopt(
                    lease,
                    checkpoint_id,
                    CompletedToolCheckpointClass::AutomaticMutation,
                )
                .await
                .map(AiAdoptedAutomaticMutationBatch::new)
                .map(Some),
            None => Ok(None),
        }
    }

    /// Selects the exact durable classified-mutation checkpoint kind and then
    /// applies that kind's closed validation contract.
    ///
    /// # Errors
    ///
    /// Returns a safe error for missing, unknown, mismatched, malformed, or
    /// unauthorized checkpoint state. A failed proof is never retried as a
    /// different checkpoint class.
    pub async fn adopt_classified_mutation_batch(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedClassifiedMutationBatch>, AiError> {
        let Some(checkpoint_id) = lease.latest_checkpoint_id() else {
            return Ok(None);
        };
        let checkpoint =
            AiRunCheckpointRecord::find_by_id(self.run_service.custody_database(), &checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        if checkpoint.run_id != lease.run_id().0 {
            return Err(AiError::Conflict);
        }
        match checkpoint.checkpoint_kind.as_str() {
            // Terminal native effects are evidence only, never executable continuation work.
            crate::orm_runs::native_checkpoints::COMPLETED_KIND => Err(AiError::Conflict),
            "supervised_tool_batch_persisted" | native::OUTCOME_KIND => self
                .adopt_supervised_tool_batch(lease)
                .await
                .map(|adopted| adopted.map(AiAdoptedClassifiedMutationBatch::Supervised)),
            "automatic_mutation_batch_persisted" => self
                .adopt_automatic_mutation_batch(lease)
                .await
                .map(|adopted| adopted.map(AiAdoptedClassifiedMutationBatch::Automatic)),
            _ => Err(AiError::Conflict),
        }
    }

    /// Atomically consumes an adopted automatic-mutation checkpoint before
    /// any provider continuation.
    ///
    /// # Errors
    ///
    /// Returns a safe error unless the exact checkpoint remains current under
    /// the running lease's row-version fence.
    pub async fn consume_automatic_mutation_before_provider(
        &self,
        lease: &AiRunLease,
        adopted: &AiAdoptedAutomaticMutationBatch,
    ) -> Result<AiRunLease, AiError> {
        self.run_service
            .consume_adoption_checkpoint(
                lease,
                adopted.checkpoint_id(),
                CompletedToolCheckpointClass::AutomaticMutation.checkpoint_kind(),
            )
            .await
    }
}

#[async_trait]
impl AiAgentCheckpointAdopter for OrmAiCoordinatorCheckpointService {
    /// The canonical adapter resumes no durable waits, so it withholds no
    /// subscription result.
    async fn admit_subscription_results(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Vec<crate::AiWithheldSubscriptionResult>, AiError> {
        Ok(Vec::new())
    }

    async fn subscription_adoption_egress_denied_closed(
        &self,
        _lease: &AiRunLease,
    ) -> Result<bool, AiError> {
        Ok(false)
    }

    async fn adopt_tool_batch(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedReadOnlyToolBatch>, AiError> {
        match lease.latest_checkpoint_id() {
            Some(checkpoint_id) => {
                let adopted = self
                    .adopt(lease, checkpoint_id, CompletedToolCheckpointClass::ReadOnly)
                    .await;
                self.keep_hidden_rows_open(adopted).await.map(Some)
            }
            None => Ok(None),
        }
    }

    async fn consume_before_provider(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<AiRunLease, AiError> {
        let consumed = self
            .run_service
            .consume_adoption_checkpoint(lease, checkpoint_id, "tool_batch_persisted")
            .await;
        self.keep_hidden_rows_open(consumed).await
    }
}
