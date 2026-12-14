//! One-shot consumption of an adopted wait.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use uuid::Uuid;

use crate::orm_runs::{
    canonical_second, exact_state, load_and_validate_active_lease, missing_row_failure,
    retry_transaction,
};
use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;
use crate::orm_subscription_waits::support::{run_step_row_version_only, tool_call_exact_state};
use crate::orm_support::{map_orm, map_transaction};
use crate::persistence::{
    AiRunRecord, AiRunStepRecord, AiSubscriptionWaitAdoptionRecord,
    AiSubscriptionWaitAdoptionRecordWhereInput, AiSubscriptionWaiterRecord, AiToolCallRecord,
    UpdateAiRunRecordInput, UpdateAiRunStepRecordInput,
    UpdateAiSubscriptionWaitAdoptionRecordInput, UpdateAiToolCallRecordInput,
};
use crate::{AiError, AiRunLease};

impl OrmAiSubscriptionWaitService {
    /// Consumes the outcome this attempt took, once, right before the provider
    /// call that delivers it. A row that a policy may be hiding is a temporary
    /// failure, see [`Self::adopt_wait`].
    pub(in crate::orm_subscription_waits) async fn consume_wait_adoption(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<AiRunLease, AiError> {
        match Box::pin(self.consume_visible_wait(lease, checkpoint_id)).await {
            Ok(lease) => Ok(lease),
            Err(error) => Err(missing_row_failure(self.database(), error).await),
        }
    }

    async fn consume_visible_wait(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<AiRunLease, AiError> {
        Box::pin(self.readmit_before_consume(lease, checkpoint_id)).await?;
        let lease = lease.clone();
        let now = canonical_second(self.clock.now());
        let ttl = self.run_service.lease_ttl();
        let updated = retry_transaction(self.limits.maximum_transaction_retries, || {
            let lease = lease.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let run = load_and_validate_active_lease(tx, &lease, now).await?;
                        let adoption = tx
                            .find_by_id::<AiSubscriptionWaitAdoptionRecord>(&checkpoint_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let waiter = tx
                            .find_by_id::<AiSubscriptionWaiterRecord>(&adoption.waiter_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let call = tx
                            .find_by_id::<AiToolCallRecord>(&adoption.tool_call_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let step = tx
                            .find_by_id::<AiRunStepRecord>(&adoption.tool_call_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if run.latest_checkpoint_id != Some(checkpoint_id)
                            || adoption.state != "claimed"
                            || adoption.claimed_attempt_id != Some(lease.attempt_id())
                            || adoption.claimed_lease_generation != Some(lease.lease_generation())
                            || adoption.consumed_at.is_some()
                            || waiter.state != "adopted"
                            || call.state != "waiting_subscription"
                            || step.state != "waiting_subscription"
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiSubscriptionWaitAdoptionRecord>(
                                &adoption.id,
                                adoption.row_version,
                                AiSubscriptionWaitAdoptionRecordWhereInput::default(),
                                UpdateAiSubscriptionWaitAdoptionRecordInput {
                                    state: Some("consumed".to_owned()),
                                    consumed_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) || !matches!(
                            tx.compare_and_swap::<AiToolCallRecord>(
                                &call.id,
                                call.row_version,
                                tool_call_exact_state(&call.state),
                                UpdateAiToolCallRecordInput {
                                    state: Some("completed".to_owned()),
                                    authorization_code: Some(Some(
                                        "subscription_wait_adopted".to_owned()
                                    )),
                                    completed_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) || !matches!(
                            tx.compare_and_swap::<AiRunStepRecord>(
                                &step.id,
                                step.row_version,
                                run_step_row_version_only(),
                                UpdateAiRunStepRecordInput {
                                    state: Some("completed".to_owned()),
                                    finished_at: Some(Some(now.unix_timestamp())),
                                    error_code: Some(None),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let expires = now
                            .checked_add(ttl)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        match tx
                            .compare_and_swap::<AiRunRecord>(
                                &run.id,
                                run.row_version,
                                exact_state(&run.state),
                                UpdateAiRunRecordInput {
                                    latest_checkpoint_id: Some(None),
                                    lease_expires_at: Some(Some(expires.unix_timestamp())),
                                    lease_heartbeat_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?
                        {
                            ConditionalUpdateOutcome::Updated(run) => Ok(run),
                            _ => Err(OrmPublicError::new(OrmErrorCode::Conflict)),
                        }
                    })
                })
        })
        .await
        .map_err(map_transaction)?;
        crate::orm_runs::lease_from_record(&updated).map_err(map_orm)
    }
}
