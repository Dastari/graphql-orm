//! Fenced coordinator checkpoint persistence.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::super::fencing::{
    canonical_second, exact_state, lease_from_record, load_and_validate_active_lease,
    retry_transaction,
};
use super::super::native_checkpoints;
use super::super::prepared::PreparedCoordinatorCheckpoint;
use super::super::types::{AiRunLease, OrmAiRunService};
use super::coordinator_validation::{
    validate_budget_reservation, validate_completed_tool_cohort, validate_completed_tools,
    validate_coordinator_checkpoint_header, validate_native_checkpoint_binding,
};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiBudgetReservationRecord, AiRunCheckpointRecord, AiRunRecord,
    CreateAiRunCheckpointRecordInput, UpdateAiRunRecordInput,
};
use crate::{AiError, AiRunState};

impl OrmAiRunService {
    pub(crate) async fn append_coordinator_checkpoint(
        &self,
        lease: &AiRunLease,
        checkpoint: PreparedCoordinatorCheckpoint,
    ) -> Result<AiRunLease, AiError> {
        let now = canonical_second(self.clock.now());
        let lease_ttl = self.limits.lease_ttl;
        let lease = lease.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let checkpoint = checkpoint.clone();
            let lease = lease.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let current = load_and_validate_active_lease(tx, &lease, now).await?;
                        validate_coordinator_checkpoint_header(&current, &checkpoint)?;
                        let reservation = tx
                            .find_by_id::<AiBudgetReservationRecord>(
                                &checkpoint.budget_reservation_id,
                            )
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let native_outcome =
                            checkpoint.checkpoint_kind == native_checkpoints::OUTCOME_KIND;
                        if let Some(binding) = &checkpoint.native_binding {
                            validate_native_checkpoint_binding(
                                tx,
                                &lease,
                                &checkpoint,
                                binding,
                                &reservation,
                            )
                            .await?;
                        }
                        validate_budget_reservation(
                            &lease,
                            &checkpoint,
                            &reservation,
                            native_outcome,
                        )?;
                        validate_completed_tools(tx, &lease, &checkpoint).await?;
                        validate_completed_tool_cohort(tx, &lease, &checkpoint).await?;
                        let expiry = now
                            .checked_add(lease_ttl)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let run_update = tx
                            .compare_and_swap::<AiRunRecord>(
                                &current.id,
                                current.row_version,
                                exact_state(AiRunState::Running.as_str()),
                                UpdateAiRunRecordInput {
                                    lease_expires_at: Some(Some(expiry.unix_timestamp())),
                                    lease_heartbeat_at: Some(Some(now.unix_timestamp())),
                                    latest_checkpoint_id: Some(Some(checkpoint.id)),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        let updated_run = match run_update {
                            ConditionalUpdateOutcome::Updated(updated) => updated,
                            ConditionalUpdateOutcome::NotFound
                            | ConditionalUpdateOutcome::Conflict => {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                        };
                        if let (Some(profile), Some(response_id)) = (
                            checkpoint.retained_response_profile.as_deref(),
                            checkpoint.provider_response_id.as_deref(),
                        ) {
                            crate::orm_session_retention::record_retained_provider_response(
                                tx,
                                lease.session_id.0,
                                &checkpoint.provider_kind,
                                profile,
                                response_id,
                                now.unix_timestamp(),
                            )
                            .await?;
                        }
                        tx.insert::<AiRunCheckpointRecord>(CreateAiRunCheckpointRecordInput {
                            id: checkpoint.id,
                            run_id: lease.run_id.0,
                            attempt_id: lease.attempt_id,
                            lease_generation: lease.lease_generation,
                            checkpoint_kind: checkpoint.checkpoint_kind,
                            provider_response_id: checkpoint.provider_response_id,
                            budget_reservation_id: Some(checkpoint.budget_reservation_id),
                            assistant_message_id: None,
                            protected_state: Some(checkpoint.protected_state),
                            checkpoint_hash: checkpoint.checkpoint_hash,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        lease_from_record(&updated_run)
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }
}
