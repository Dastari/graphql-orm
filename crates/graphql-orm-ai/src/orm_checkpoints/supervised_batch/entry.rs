//! Public entrypoints and stage orchestration for supervised tool-batch
//! checkpoint adoption and consumption.

use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use super::authority::SupervisedBatchAuthorityExpectation;
use crate::orm_checkpoints::native;
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_checkpoints::support::validate_session_binding;
use crate::orm_checkpoints::types::AiAdoptedSupervisedToolBatch;
use crate::orm_support::map_orm;
use crate::persistence::{AiRunCheckpointRecord, AiSessionRecord};
use crate::{AiError, AiRunLease, AiScope};

impl OrmAiCoordinatorCheckpointService {
    /// Reopens the linked completed supervised batch under the current fence.
    ///
    /// This operation never executes the consequential resolver. It validates
    /// the old generation's protected provider/tool/approval/egress evidence
    /// and returns an opaque provider-retained continuation proof only after
    /// fresh principal, scope, protection-policy, and hierarchical-rule
    /// checks. A later coordinator must consume the checkpoint atomically
    /// before any provider transport.
    ///
    /// # Errors
    ///
    /// Returns a safe error for a non-running or stale lease, a non-supervised
    /// linked checkpoint, malformed/tampered protected state, an unproven
    /// consumed approval or tool result, changed current authority/rules, or
    /// persistence ambiguity.
    pub async fn adopt_supervised_tool_batch(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedSupervisedToolBatch>, AiError> {
        if lease.state() != crate::AiRunState::Running {
            return Err(AiError::Conflict);
        }
        match lease.latest_checkpoint_id() {
            Some(checkpoint_id) => self.adopt_supervised(lease, checkpoint_id).await.map(Some),
            None => Ok(None),
        }
    }

    /// Atomically consumes one adopted supervised checkpoint before provider
    /// transport.
    ///
    /// Consumption clears only the current run's exact latest-checkpoint link;
    /// it never deletes audit history and grants no provider, budget, egress,
    /// mutation, or resolver authority.
    ///
    /// # Errors
    ///
    /// Returns a safe error unless the proof remains linked to the exact
    /// current running lease and can be cleared through its row-version fence.
    pub async fn consume_supervised_before_provider(
        &self,
        lease: &AiRunLease,
        adopted: &AiAdoptedSupervisedToolBatch,
    ) -> Result<AiRunLease, AiError> {
        self.run_service
            .consume_adoption_checkpoint(
                lease,
                adopted.checkpoint_id,
                if adopted.native {
                    native::OUTCOME_KIND
                } else {
                    "supervised_tool_batch_persisted"
                },
            )
            .await
    }

    async fn adopt_supervised(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<AiAdoptedSupervisedToolBatch, AiError> {
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let scope = AiScope {
            kind: session.scope_kind.clone(),
            id: session.scope_id.clone(),
            tenant_id: session.tenant_id.clone(),
        };
        validate_session_binding(&session, lease, &scope)?;
        let (principal, policy) = self.current_policy(lease, &scope).await?;
        let checkpoint =
            AiRunCheckpointRecord::find_by_id(self.run_service.custody_database(), &checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        if checkpoint.checkpoint_kind == native::OUTCOME_KIND {
            return self.adopt_native_outcome(lease, checkpoint_id).await;
        }
        let opened = self
            .open_supervised_batch_checkpoint(lease, &scope, &policy, checkpoint_id, &checkpoint)
            .await?;
        let batch = self
            .verify_supervised_batch_continuation(lease, &scope, opened)
            .await?;
        let records = self.verify_supervised_batch_records(lease, &batch).await?;
        self.verify_supervised_batch_evidence(lease, &scope, &policy, &batch, &records)
            .await?;
        self.verify_supervised_batch_authority(
            lease,
            SupervisedBatchAuthorityExpectation {
                scope: &scope,
                principal: &principal,
                policy: &policy,
                rule_fingerprint: &batch.rule_fingerprint,
                rule_usage: &batch.rule_usage,
                tool_fingerprint: &batch.provider_tool.tool_fingerprint,
            },
        )
        .await?;
        Ok(AiAdoptedSupervisedToolBatch {
            checkpoint_id,
            approval_id: crate::AiApprovalId(records.approval.id),
            tool_call_id: crate::AiToolCallId(batch.call.id),
            provider_turns: batch.provider_turns,
            total_tool_calls: batch.total_tool_calls,
            scope,
            continuation: batch.continuation,
            rule_fingerprint: batch.rule_fingerprint,
            rule_usage: batch.rule_usage,
            native: false,
        })
    }
}
