//! Closure of an adoption whose egress is denied.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use crate::orm_runs::{
    append_attempt_outcome, append_terminal_run_event, canonical_second, exact_state,
    load_and_validate_active_lease, retry_transaction,
};
use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;
use crate::orm_subscription_waits::support::{
    run_step_row_version_only, tool_call_exact_state, waiter_exact_state,
};
use crate::orm_support::{map_orm, map_transaction};
use crate::persistence::{
    AiRunRecord, AiRunStepRecord, AiSubscriptionWaitAdoptionRecord,
    AiSubscriptionWaitAdoptionRecordWhereInput, AiSubscriptionWaiterRecord, AiToolCallRecord,
    UpdateAiRunRecordInput, UpdateAiRunStepRecordInput,
    UpdateAiSubscriptionWaitAdoptionRecordInput, UpdateAiSubscriptionWaiterRecordInput,
    UpdateAiToolCallRecordInput,
};
use crate::{AiError, AiRunLease, AiRunState};

impl OrmAiSubscriptionWaitService {
    pub(super) async fn close_adoption_egress_denied(
        &self,
        lease: &AiRunLease,
        waiter: &AiSubscriptionWaiterRecord,
        adoption: &AiSubscriptionWaitAdoptionRecord,
    ) -> Result<(), AiError> {
        let lease = lease.clone();
        let waiter_id = waiter.id;
        let adoption_id = adoption.id;
        let tool_call_id = adoption.tool_call_id;
        let now = canonical_second(self.clock.now());
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let lease = lease.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                        let run = load_and_validate_active_lease(tx, &lease, now).await?;
                        let adoption = tx
                            .find_by_id::<AiSubscriptionWaitAdoptionRecord>(&adoption_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let waiter = tx
                            .find_by_id::<AiSubscriptionWaiterRecord>(&waiter_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let call = tx
                            .find_by_id::<AiToolCallRecord>(&tool_call_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let step = tx
                            .find_by_id::<AiRunStepRecord>(&tool_call_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if run.state != AiRunState::Running.as_str()
                            || !AiRunState::Running.can_transition_to(AiRunState::Failed)
                            || run.latest_checkpoint_id != Some(adoption.id)
                            || adoption.run_id != run.id
                            || adoption.waiter_id != waiter.id
                            || adoption.tool_call_id != waiter.tool_call_id
                            || adoption.state != "queued"
                            || adoption.claimed_attempt_id.is_some()
                            || adoption.claimed_lease_generation.is_some()
                            || adoption.consumed_at.is_some()
                            || waiter.run_id != run.id
                            || waiter.session_id != run.session_id
                            || waiter.state != "adopted"
                            || waiter.claim_owner.is_some()
                            || waiter.claim_expires_at.is_some()
                            || call.run_id != run.id
                            || call.state != "waiting_subscription"
                            || call.completed_at.is_some()
                            || step.run_id != run.id
                            || step.state != "waiting_subscription"
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let reason_code = "subscription_egress_denied";
                        if !matches!(
                            tx.compare_and_swap::<AiSubscriptionWaitAdoptionRecord>(
                                &adoption.id,
                                adoption.row_version,
                                AiSubscriptionWaitAdoptionRecordWhereInput {
                                    state: Some(StringFilter {
                                        eq: Some("queued".to_owned()),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                },
                                UpdateAiSubscriptionWaitAdoptionRecordInput {
                                    state: Some("failed".to_owned()),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) || !matches!(
                            tx.compare_and_swap::<AiSubscriptionWaiterRecord>(
                                &waiter.id,
                                waiter.row_version,
                                waiter_exact_state(&waiter.state),
                                UpdateAiSubscriptionWaiterRecordInput {
                                    state: Some("failed".to_owned()),
                                    claim_owner: Some(None),
                                    claim_expires_at: Some(None),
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
                                    state: Some("failed".to_owned()),
                                    authorization_code: Some(Some(reason_code.to_owned())),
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
                                    state: Some("failed".to_owned()),
                                    finished_at: Some(Some(now.unix_timestamp())),
                                    error_code: Some(Some(reason_code.to_owned())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) || !matches!(
                            tx.compare_and_swap::<AiRunRecord>(
                                &run.id,
                                run.row_version,
                                exact_state(&run.state),
                                UpdateAiRunRecordInput {
                                    recovery_examined_at: (run.recovery_examined_at != 0)
                                        .then_some(0),
                                    state: Some(AiRunState::Failed.as_str().to_owned()),
                                    lease_owner: Some(None),
                                    lease_expires_at: Some(None),
                                    lease_heartbeat_at: Some(None),
                                    next_attempt_at: Some(None),
                                    latest_checkpoint_id: Some(None),
                                    error_code: Some(Some(reason_code.to_owned())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        append_attempt_outcome(
                            tx,
                            &lease,
                            AiRunState::Failed,
                            reason_code.to_owned(),
                            None,
                            now,
                        )
                        .await?;
                        append_terminal_run_event(
                            tx,
                            &run,
                            AiRunState::Failed,
                            Some(reason_code),
                            now,
                        )
                        .await
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }

    pub(in crate::orm_subscription_waits) async fn adoption_egress_denied_closed(
        &self,
        lease: &AiRunLease,
    ) -> Result<bool, AiError> {
        let Some(checkpoint_id) = lease.latest_checkpoint_id() else {
            return Ok(false);
        };
        let Some(adoption) =
            AiSubscriptionWaitAdoptionRecord::find_by_id(self.custody_database(), &checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Ok(false);
        };
        if adoption.run_id != lease.run_id().0 || adoption.state != "failed" {
            return Ok(false);
        }
        let Some(run) = AiRunRecord::find_by_id(self.custody_database(), &lease.run_id().0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Ok(false);
        };
        let Some(waiter) =
            AiSubscriptionWaiterRecord::find_by_id(self.custody_database(), &adoption.waiter_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Ok(false);
        };
        let Some(call) =
            AiToolCallRecord::find_by_id(self.custody_database(), &adoption.tool_call_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Ok(false);
        };
        let Some(step) =
            AiRunStepRecord::find_by_id(self.custody_database(), &adoption.tool_call_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Ok(false);
        };
        Ok(run.state == AiRunState::Failed.as_str()
            && run.error_code.as_deref() == Some("subscription_egress_denied")
            && run.attempt_id == Some(lease.attempt_id())
            && run.lease_generation == lease.lease_generation()
            && run.latest_checkpoint_id.is_none()
            && waiter.run_id == run.id
            && waiter.state == "failed"
            && call.run_id == run.id
            && call.state == "failed"
            && call.authorization_code.as_deref() == Some("subscription_egress_denied")
            && step.run_id == run.id
            && step.state == "failed"
            && step.error_code.as_deref() == Some("subscription_egress_denied"))
    }
}
