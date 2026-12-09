//! Public adoption entrypoints, trait implementation, and final reauthorization.

use std::collections::BTreeSet;

use async_trait::async_trait;
use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use crate::orm_checkpoints::native;
use crate::orm_checkpoints::payloads::CompletedToolCheckpointClass;
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_support::map_orm;
use crate::persistence::AiRunCheckpointRecord;
use crate::{
    AiAdoptedAutomaticMutationBatch, AiAdoptedClassifiedMutationBatch, AiAdoptedReadOnlyToolBatch,
    AiAgentCheckpointAdopter, AiError, AiRunLease,
};

impl OrmAiCoordinatorCheckpointService {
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

    async fn adopt(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
        class: CompletedToolCheckpointClass,
    ) -> Result<AiAdoptedReadOnlyToolBatch, AiError> {
        let opened = self.open_checkpoint(lease, checkpoint_id, class).await?;
        {
            let mut durable_ids = BTreeSet::new();
            let mut provider_call_ids = BTreeSet::new();
            self.verify_current_tools(
                lease,
                class,
                &opened,
                &mut durable_ids,
                &mut provider_call_ids,
            )
            .await?;
            self.verify_historical_replay(lease, &opened, &mut durable_ids, &mut provider_call_ids)
                .await?;
        }
        let (current, current_policy) = self.current_policy(lease, &opened.scope).await?;
        let current_rules = self
            .rule_resolver
            .resolve_rules(lease, &opened.scope)
            .await?;
        if current_policy != opened.policy
            || opened.principal.reference() != lease.principal_reference()
            || current.reference() != lease.principal_reference()
            || current_rules.rules().fingerprint() != opened.rule_fingerprint
            || opened.rule_usage.validate(&current_rules).is_err()
            || opened.provider_tool_calls.iter().any(|tool| {
                let (maturity, approval) = class.rule_binding();
                current_rules
                    .rules()
                    .constrain_tool(&tool.tool_fingerprint, maturity, approval)
                    != Some(approval)
            })
        {
            return Err(AiError::ReauthorizationFailed);
        }
        self.run_service
            .verify_adoption_fence(lease, checkpoint_id)
            .await?;
        Ok(AiAdoptedReadOnlyToolBatch::new(
            checkpoint_id,
            opened.provider_turns,
            opened.total_tool_calls,
            opened.scope,
            opened.continuation,
            opened.rule_fingerprint,
            opened.rule_usage,
        ))
    }
}

#[async_trait]
impl AiAgentCheckpointAdopter for OrmAiCoordinatorCheckpointService {
    async fn adopt_tool_batch(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedReadOnlyToolBatch>, AiError> {
        match lease.latest_checkpoint_id() {
            Some(checkpoint_id) => self
                .adopt(lease, checkpoint_id, CompletedToolCheckpointClass::ReadOnly)
                .await
                .map(Some),
            None => Ok(None),
        }
    }

    async fn consume_before_provider(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<AiRunLease, AiError> {
        self.run_service
            .consume_adoption_checkpoint(lease, checkpoint_id, "tool_batch_persisted")
            .await
    }
}
