//! Atomic persistence of one queued outcome.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use serde_json::Value;
use uuid::Uuid;

use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{canonical_second, exact_state, missing_row_failure, retry_transaction};
use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;
use crate::orm_subscription_waits::support::{validate_claimed_waiter, waiter_exact_state};
use crate::orm_subscription_waits::types::AiSubscriptionWaitClaim;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiAuditEventRecord, AiRunCheckpointRecord, AiRunRecord, AiSubscriptionWaitAdoptionRecord,
    AiSubscriptionWaitAdoptionRecordWhereInput, AiSubscriptionWaiterRecord, AiToolCallRecord,
    CreateAiAuditEventRecordInput, CreateAiRunCheckpointRecordInput,
    CreateAiSubscriptionWaitAdoptionRecordInput, UpdateAiRunRecordInput,
    UpdateAiSubscriptionWaiterRecordInput,
};
use crate::{AiError, AiRunState};

#[derive(Clone)]
pub(super) struct PreparedWaitAdoption {
    pub(super) id: Uuid,
    pub(super) outcome_kind: String,
    pub(super) source_event_fingerprint: Option<String>,
    pub(super) cursor_fingerprint: String,
    pub(super) protected_cursor: Value,
    pub(super) events_examined: i64,
    pub(super) outcome_fingerprint: String,
    pub(super) protected_outcome: Value,
    pub(super) checkpoint_fingerprint: String,
    pub(super) protected_checkpoint: Value,
}

impl OrmAiSubscriptionWaitService {
    pub(super) async fn persist_adoption(
        &self,
        claim: &AiSubscriptionWaitClaim,
        adoption: PreparedWaitAdoption,
    ) -> Result<(), AiError> {
        let claim = claim.clone();
        let now = canonical_second(self.clock.now());
        let persisted = retry_transaction(self.limits.maximum_transaction_retries, || {
            let adoption = adoption.clone();
            let claim = claim.clone();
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
                        if run.state != AiRunState::WaitingSubscription.as_str()
                            || run.attempt_id.is_some()
                            || run.lease_owner.is_some()
                            || run.latest_checkpoint_id != Some(waiter.parked_checkpoint_id)
                            || call.run_id != run.id
                            || call.state != "waiting_subscription"
                            || call.completed_at.is_some()
                            || adoption.events_examined > waiter.maximum_events
                            || adoption.events_examined
                                != waiter
                                    .events_examined
                                    .checked_add(if adoption.outcome_kind == "timeout" {
                                        0
                                    } else {
                                        1
                                    })
                                    .ok_or_else(|| {
                                        OrmPublicError::new(OrmErrorCode::InternalError)
                                    })?
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let existing = tx
                            .query::<AiSubscriptionWaitAdoptionRecord>()
                            .filter(AiSubscriptionWaitAdoptionRecordWhereInput {
                                waiter_id: Some(UuidFilter {
                                    eq: Some(waiter.id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(1)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !existing.is_empty() {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiSubscriptionWaiterRecord>(
                                &waiter.id,
                                waiter.row_version,
                                waiter_exact_state(&waiter.state),
                                UpdateAiSubscriptionWaiterRecordInput {
                                    cursor_fingerprint: Some(adoption.cursor_fingerprint.clone()),
                                    protected_cursor: Some(Some(adoption.protected_cursor.clone())),
                                    events_examined: Some(adoption.events_examined),
                                    state: Some("adopted".to_owned()),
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
                        tx.insert::<AiSubscriptionWaitAdoptionRecord>(
                            CreateAiSubscriptionWaitAdoptionRecordInput {
                                id: adoption.id,
                                waiter_id: waiter.id,
                                run_id: run.id,
                                tool_call_id: waiter.tool_call_id,
                                outcome_kind: adoption.outcome_kind,
                                source_event_fingerprint: adoption.source_event_fingerprint,
                                cursor_fingerprint: adoption.cursor_fingerprint,
                                outcome_fingerprint: adoption.outcome_fingerprint,
                                checkpoint_fingerprint: adoption.checkpoint_fingerprint.clone(),
                                protected_outcome: Some(adoption.protected_outcome),
                                state: "queued".to_owned(),
                                queued_at: now.unix_timestamp(),
                                claimed_attempt_id: None,
                                claimed_lease_generation: None,
                                consumed_at: None,
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.insert::<AiRunCheckpointRecord>(CreateAiRunCheckpointRecordInput {
                            id: adoption.id,
                            run_id: run.id,
                            attempt_id: waiter.source_attempt_id,
                            lease_generation: waiter.source_lease_generation,
                            checkpoint_kind: "subscription_wait_adopted".to_owned(),
                            provider_response_id: None,
                            budget_reservation_id: call.budget_reservation_id,
                            assistant_message_id: None,
                            protected_state: Some(adoption.protected_checkpoint),
                            checkpoint_hash: adoption.checkpoint_fingerprint,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        if !matches!(
                            tx.compare_and_swap::<AiRunRecord>(
                                &run.id,
                                run.row_version,
                                exact_state(&run.state),
                                UpdateAiRunRecordInput {
                                    state: Some(AiRunState::Queued.as_str().to_owned()),
                                    next_attempt_at: Some(Some(now.unix_timestamp())),
                                    latest_checkpoint_id: Some(Some(adoption.id)),
                                    error_code: Some(Some("checkpoint_adoption_ready".to_owned())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                            actor_principal_kind: waiter.owner_principal_kind,
                            actor_subject: waiter.owner_subject,
                            action: "ai.subscription_wait.adopt".to_owned(),
                            resource_kind: "ai_subscription_waiter".to_owned(),
                            resource_reference: waiter.id.to_string(),
                            outcome: "queued".to_owned(),
                            reason_code: "bounded_outcome_adopted".to_owned(),
                            correlation_id: call
                                .correlation_id
                                .unwrap_or_else(|| waiter.id.to_string()),
                            causation_id: Some(adoption.id.to_string()),
                            policy_version: None,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        Ok(())
                    })
                })
        })
        .await;
        match persisted {
            Ok(()) => Ok(()),
            Err(error) => Err(missing_row_failure(self.database(), map_transaction(error)).await),
        }
    }
}
