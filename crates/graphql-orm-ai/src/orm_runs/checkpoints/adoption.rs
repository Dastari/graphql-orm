//! One-shot consumption of an adopted coordinator checkpoint.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use uuid::Uuid;

use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::fencing::persisted_state;
use crate::orm_runs::{
    AiRunLease, OrmAiRunService, canonical_second, exact_state, lease_from_record,
    load_and_validate_active_lease, native_checkpoints, retry_transaction,
};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiRunCheckpointRecord, AiRunCheckpointRecordWhereInput, AiRunRecord, UpdateAiRunRecordInput,
};
use crate::{AiError, AiRunState};

impl OrmAiRunService {
    pub(crate) async fn consume_adoption_checkpoint(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
        expected_kind: &'static str,
    ) -> Result<AiRunLease, AiError> {
        if !matches!(
            expected_kind,
            "tool_batch_persisted"
                | "supervised_tool_batch_persisted"
                | "automatic_mutation_batch_persisted"
                | native_checkpoints::OUTCOME_KIND
        ) {
            return Err(AiError::Conflict);
        }
        let clock = self.clock.clone();
        let lease_ttl = self.limits.lease_ttl;
        let lease = lease.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let lease = lease.clone();
            let clock = clock.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let current =
                            load_and_validate_active_lease(tx, &lease, clock.now()).await?;
                        if persisted_state(&current)? != AiRunState::Running
                            || current.cancellation_request_id.is_some()
                            || current.latest_checkpoint_id != Some(checkpoint_id)
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let checkpoint = tx
                            .query::<AiRunCheckpointRecord>()
                            .filter(AiRunCheckpointRecordWhereInput {
                                id: Some(UuidFilter {
                                    eq: Some(checkpoint_id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(1)
                            .fetch_one()
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if checkpoint.run_id != current.id
                            || checkpoint.checkpoint_kind != expected_kind
                            || checkpoint.budget_reservation_id.is_none()
                            || checkpoint.assistant_message_id.is_some()
                            || checkpoint.protected_state.is_none()
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let now = canonical_second(clock.now());
                        if current
                            .lease_expires_at
                            .is_none_or(|expires| expires <= now.unix_timestamp())
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let expiry = now
                            .checked_add(lease_ttl)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let update = tx
                            .compare_and_swap::<AiRunRecord>(
                                &current.id,
                                current.row_version,
                                exact_state(AiRunState::Running.as_str()),
                                UpdateAiRunRecordInput {
                                    latest_checkpoint_id: Some(None),
                                    lease_expires_at: Some(Some(expiry.unix_timestamp())),
                                    lease_heartbeat_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        match update {
                            ConditionalUpdateOutcome::Updated(updated) => {
                                lease_from_record(&updated)
                            }
                            ConditionalUpdateOutcome::NotFound
                            | ConditionalUpdateOutcome::Conflict => {
                                Err(OrmPublicError::new(OrmErrorCode::Conflict))
                            }
                        }
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }
}
