//! Checkpoint header, budget-reservation, hash verification, and envelope
//! decryption for persisted supervised tool batches.

use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use crate::orm_checkpoints::payloads::SupervisedCoordinatorCheckpointPayload;
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_checkpoints::support::{
    checkpoint_budget_matches, enforce_size, principal_reference_kind, valid_reference,
};
use crate::orm_runs::coordinator_checkpoint_hash;
use crate::orm_support::map_orm;
use crate::persistence::{AiBudgetReservationRecord, AiRunCheckpointRecord};
use crate::{AiContentProtectionPolicy, AiError, AiRunLease, AiScope, ContentProtectionContext};

pub(super) struct OpenedSupervisedBatch {
    pub(super) attempt_id: Uuid,
    pub(super) lease_generation: i64,
    pub(super) provider_response_id: String,
    pub(super) budget_reservation_id: Uuid,
    pub(super) reservation: AiBudgetReservationRecord,
    pub(super) payload: SupervisedCoordinatorCheckpointPayload,
}

impl OrmAiCoordinatorCheckpointService {
    pub(super) async fn open_supervised_batch_checkpoint(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
        policy: &AiContentProtectionPolicy,
        checkpoint_id: Uuid,
        checkpoint: &AiRunCheckpointRecord,
    ) -> Result<OpenedSupervisedBatch, AiError> {
        let principal_kind = principal_reference_kind(lease.principal_reference());
        let provider_response_id = checkpoint
            .provider_response_id
            .as_deref()
            .filter(|value| valid_reference(value))
            .ok_or(AiError::Conflict)?;
        let budget_reservation_id = checkpoint.budget_reservation_id.ok_or(AiError::Conflict)?;
        let protected_state = checkpoint
            .protected_state
            .as_ref()
            .ok_or(AiError::Conflict)?;
        if checkpoint.run_id != lease.run_id().0
            || checkpoint.checkpoint_kind != "supervised_tool_batch_persisted"
            || checkpoint.assistant_message_id.is_some()
            || checkpoint.lease_generation <= 0
            || checkpoint.lease_generation > lease.lease_generation()
        {
            return Err(AiError::Conflict);
        }
        enforce_size(protected_state, self.limits.maximum_state_bytes)?;
        let reservation = AiBudgetReservationRecord::find_by_id(
            self.run_service.custody_database(),
            &budget_reservation_id,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::NotFound)?;
        if !checkpoint_budget_matches(
            &reservation,
            lease,
            checkpoint.attempt_id,
            checkpoint.lease_generation,
            scope,
            &principal_kind,
            &reservation.provider_kind,
            &reservation.provider_model,
        ) {
            return Err(AiError::Conflict);
        }
        let expected_hash = coordinator_checkpoint_hash(
            crate::AiRunId(checkpoint.run_id),
            checkpoint.attempt_id,
            checkpoint.lease_generation,
            checkpoint.id,
            &checkpoint.checkpoint_kind,
            &reservation.provider_kind,
            &reservation.provider_model,
            Some(provider_response_id),
            budget_reservation_id,
            protected_state,
        )?;
        if checkpoint.checkpoint_hash != expected_hash {
            return Err(AiError::Conflict);
        }
        let opened = self
            .open(
                policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_run_checkpoints".to_owned(),
                    row_id: checkpoint_id.to_string(),
                    field: "protected_state".to_owned(),
                    scope: scope.clone(),
                },
                protected_state,
            )
            .await?;
        enforce_size(&opened, self.limits.maximum_state_bytes)?;
        let payload: SupervisedCoordinatorCheckpointPayload =
            serde_json::from_value(opened).map_err(|_| AiError::PersistenceFailed)?;
        Ok(OpenedSupervisedBatch {
            attempt_id: checkpoint.attempt_id,
            lease_generation: checkpoint.lease_generation,
            provider_response_id: provider_response_id.to_owned(),
            budget_reservation_id,
            reservation,
            payload,
        })
    }
}
