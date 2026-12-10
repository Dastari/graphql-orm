use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use super::super::service::OrmAiApprovalService;
use crate::orm_runs::{PreparedApprovalProviderWait, coordinator_checkpoint_hash};
use crate::orm_support::{content_context, map_orm};
use crate::persistence::{AiBudgetReservationRecord, AiRunCheckpointRecord};
use crate::{AiApprovalId, AiContentProtectionPolicy, AiError, AiRunLease, AiScope};

impl OrmAiApprovalService {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn prepare_parked_provider_wait(
        &self,
        lease: &AiRunLease,
        approval_id: AiApprovalId,
        tool_call_id: crate::AiToolCallId,
        scope: &AiScope,
        parked: &crate::AiProviderSessionParkedWait,
        protection: &AiContentProtectionPolicy,
        native: bool,
    ) -> Result<PreparedApprovalProviderWait, AiError> {
        if parked.wait() != crate::AiProviderSessionWaitIdentity::approval(approval_id)
            || parked.source_run_id != lease.run_id()
            || parked.source_attempt_id != lease.attempt_id()
            || parked.source_run_lease_generation != lease.lease_generation()
            || lease.latest_checkpoint_id() != Some(parked.source_checkpoint_id)
        {
            return Err(AiError::Conflict);
        }
        let source =
            AiRunCheckpointRecord::find_by_id(&self.database, &parked.source_checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::Conflict)?;
        let reservation_id = source.budget_reservation_id.ok_or(AiError::Conflict)?;
        let reservation = AiBudgetReservationRecord::find_by_id(&self.database, &reservation_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::Conflict)?;
        if source.run_id != lease.run_id().0
            || source.attempt_id != lease.attempt_id()
            || source.lease_generation != lease.lease_generation()
            || source.checkpoint_kind
                != if native {
                    "native_approval_provider_turn_persisted"
                } else {
                    "provider_turn_persisted"
                }
            || source.checkpoint_hash != parked.source_checkpoint_fingerprint
            || reservation.run_id != lease.run_id().0
            || reservation.attempt_id != lease.attempt_id()
            || reservation.lease_generation != lease.lease_generation()
            || reservation.state != "committed"
        {
            return Err(AiError::Conflict);
        }
        let parked_checkpoint_id = Uuid::new_v4();
        let plaintext = serde_json::json!({
            "formatVersion": 1,
            "kind": "approval_wait_parked",
            "approvalId": approval_id.0,
            "toolCallId": tool_call_id.0,
            "sourceCheckpointId": source.id,
            "sourceCheckpointFingerprint": source.checkpoint_hash,
            "providerSessionBindingId": parked.binding_id,
            "providerSessionParkGeneration": parked.park_generation,
            "providerSessionContinuationFingerprint": parked.continuation_fingerprint,
        });
        let protected_parked_checkpoint = self
            .protect_value(
                protection,
                content_context(
                    "graphql_orm_ai_run_checkpoints",
                    parked_checkpoint_id,
                    "protected_state",
                    scope,
                ),
                plaintext,
            )
            .await?;
        let parked_checkpoint_fingerprint = coordinator_checkpoint_hash(
            lease.run_id(),
            lease.attempt_id(),
            lease.lease_generation(),
            parked_checkpoint_id,
            "approval_wait_parked",
            &reservation.provider_kind,
            &reservation.provider_model,
            source.provider_response_id.as_deref(),
            reservation_id,
            &protected_parked_checkpoint,
        )?;
        Ok(PreparedApprovalProviderWait {
            source_checkpoint_id: source.id,
            source_checkpoint_fingerprint: source.checkpoint_hash,
            parked_checkpoint_id,
            parked_checkpoint_fingerprint,
            protected_parked_checkpoint,
            provider_kind: reservation.provider_kind,
            provider_model: reservation.provider_model,
            provider_response_id: source.provider_response_id,
            budget_reservation_id: reservation_id,
        })
    }
}
