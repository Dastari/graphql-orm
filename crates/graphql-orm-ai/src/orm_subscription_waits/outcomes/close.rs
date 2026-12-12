//! Terminal closure of a claimed wait.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use crate::orm_runs::{
    append_terminal_run_event, canonical_second, exact_state, retry_transaction,
};
use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;
use crate::orm_subscription_waits::support::{
    run_step_row_version_only, tool_call_exact_state, validate_claimed_waiter, waiter_exact_state,
};
use crate::orm_subscription_waits::types::AiSubscriptionWaitClaim;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiRunRecord, AiRunStepRecord, AiSubscriptionWaiterRecord, AiToolCallRecord,
    UpdateAiRunRecordInput, UpdateAiRunStepRecordInput, UpdateAiSubscriptionWaiterRecordInput,
    UpdateAiToolCallRecordInput,
};
use crate::{AiError, AiRunState};

impl OrmAiSubscriptionWaitService {
    pub(in crate::orm_subscription_waits) async fn close_claim(
        &self,
        claim: &AiSubscriptionWaitClaim,
        final_state: AiRunState,
        reason_code: &str,
    ) -> Result<(), AiError> {
        if !matches!(
            final_state,
            AiRunState::Failed | AiRunState::Cancelled | AiRunState::RecoveryRequired
        ) {
            return Err(AiError::Conflict);
        }
        let claim = claim.clone();
        let reason_code = reason_code.to_owned();
        let now = canonical_second(self.clock.now());
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let claim = claim.clone();
            let reason_code = reason_code.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                        let waiter = tx
                            .find_by_id::<AiSubscriptionWaiterRecord>(&claim.waiter_id.0)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        validate_claimed_waiter(&waiter, &claim, now)?;
                        let run = tx
                            .find_by_id::<AiRunRecord>(&waiter.run_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let call = tx
                            .find_by_id::<AiToolCallRecord>(&waiter.tool_call_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let step = tx
                            .find_by_id::<AiRunStepRecord>(&waiter.tool_call_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if run.state != AiRunState::WaitingSubscription.as_str()
                            || !AiRunState::WaitingSubscription.can_transition_to(final_state)
                            || call.state != "waiting_subscription"
                            || step.state != "waiting_subscription"
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let waiter_state = match final_state {
                            AiRunState::Cancelled => "cancelled",
                            AiRunState::RecoveryRequired => "recovery_required",
                            _ => "failed",
                        };
                        if !matches!(
                            tx.compare_and_swap::<AiSubscriptionWaiterRecord>(
                                &waiter.id,
                                waiter.row_version,
                                waiter_exact_state(&waiter.state),
                                UpdateAiSubscriptionWaiterRecordInput {
                                    state: Some(waiter_state.to_owned()),
                                    claim_owner: Some(None),
                                    claim_expires_at: Some(None),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiToolCallRecord>(
                                &call.id,
                                call.row_version,
                                tool_call_exact_state(&call.state),
                                UpdateAiToolCallRecordInput {
                                    state: Some(waiter_state.to_owned()),
                                    authorization_code: Some(Some(reason_code.clone())),
                                    completed_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiRunStepRecord>(
                                &step.id,
                                step.row_version,
                                run_step_row_version_only(),
                                UpdateAiRunStepRecordInput {
                                    state: Some(waiter_state.to_owned()),
                                    finished_at: Some(Some(now.unix_timestamp())),
                                    error_code: Some(Some(reason_code.clone())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiRunRecord>(
                                &run.id,
                                run.row_version,
                                exact_state(&run.state),
                                UpdateAiRunRecordInput {
                                    state: Some(final_state.as_str().to_owned()),
                                    next_attempt_at: Some(None),
                                    error_code: Some(Some(reason_code.clone())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        append_terminal_run_event(tx, &run, final_state, Some(&reason_code), now)
                            .await
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }
}
