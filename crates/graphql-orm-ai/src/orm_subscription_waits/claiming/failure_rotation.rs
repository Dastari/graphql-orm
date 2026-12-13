//! Durable failure records and rotation of failing candidates.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use time::OffsetDateTime;
use uuid::Uuid;

use super::failure_episodes::ClaimFailureKind;
use crate::AiError;
use crate::orm_runs::retry_transaction;
use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;
use crate::orm_subscription_waits::support::waiter_exact_state;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiAuditEventRecord, AiSubscriptionWaiterRecord, CreateAiAuditEventRecordInput,
    UpdateAiSubscriptionWaiterRecordInput,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CandidateFailureRecordOutcome {
    AlreadyProgressed,
    RecordedFailureTransition,
    RotatedRepeatFailure {
        previous_rotation_stamp: Option<i64>,
    },
}

#[derive(Clone)]
pub(super) struct FailedWaiterCandidate {
    pub(super) waiter_id: Uuid,
    pub(super) run_id: Uuid,
    pub(super) observed_version: i64,
    pub(super) observed_state: String,
    pub(super) worker_id: String,
    pub(super) now: OffsetDateTime,
    pub(super) kind: ClaimFailureKind,
}

impl OrmAiSubscriptionWaitService {
    /// Rotates a failed candidate behind peers by bumping its `row_version` and
    /// `updated_at` and stamping `claim_expires_at` to `now` on the unowned
    /// `waiting` row (never a live claim lease).
    ///
    /// Writes one durable audit row the first time each [`ClaimFailureKind`]
    /// occurs in a failure episode. The kinds already audited are kept on the
    /// waiter row and updated by the same compare-and-swap, so the bound holds
    /// across workers, restarts and lost races. An episode is open while a
    /// `waiting` row carries a stamp; claiming, releasing or closing the
    /// waiter clears the stamp, so the next failure opens a new episode.
    pub(super) async fn record_candidate_failure_and_rotate(
        &self,
        failed: FailedWaiterCandidate,
    ) -> Result<CandidateFailureRecordOutcome, AiError> {
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let failed = failed.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                        let Some(current) = tx
                            .find_by_id::<AiSubscriptionWaiterRecord>(&failed.waiter_id)
                            .await
                            .map_err(OrmPublicError::from)?
                        else {
                            return Ok(CandidateFailureRecordOutcome::AlreadyProgressed);
                        };
                        let now_unix = failed.now.unix_timestamp();
                        if current.row_version != failed.observed_version
                            || current.state != failed.observed_state
                            || (current.state == "claimed"
                                && current
                                    .claim_expires_at
                                    .is_some_and(|expires| expires > now_unix))
                        {
                            return Ok(CandidateFailureRecordOutcome::AlreadyProgressed);
                        }
                        let previous_rotation_stamp = (current.state == "waiting")
                            .then_some(current.claim_expires_at)
                            .flatten();
                        let audited_kinds = match previous_rotation_stamp {
                            Some(_) => current.claim_failure_kinds,
                            None => 0,
                        };
                        let kind_bit = failed.kind.audit_bit();
                        let should_audit = audited_kinds & kind_bit == 0;
                        let updated = tx
                            .compare_and_swap::<AiSubscriptionWaiterRecord>(
                                &failed.waiter_id,
                                failed.observed_version,
                                waiter_exact_state(&failed.observed_state),
                                UpdateAiSubscriptionWaiterRecordInput {
                                    state: Some("waiting".to_owned()),
                                    claim_owner: Some(None),
                                    claim_expires_at: Some(Some(now_unix)),
                                    claim_failure_kinds: Some(audited_kinds | kind_bit),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                            return Ok(CandidateFailureRecordOutcome::AlreadyProgressed);
                        }
                        if should_audit {
                            tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                                actor_principal_kind: "ai_worker".to_owned(),
                                actor_subject: failed.worker_id,
                                action: failed.kind.audit_action().to_owned(),
                                resource_kind: "ai_subscription_waiter".to_owned(),
                                resource_reference: failed.waiter_id.to_string(),
                                outcome: "failed".to_owned(),
                                reason_code: failed.kind.reason_code().to_owned(),
                                correlation_id: failed.run_id.to_string(),
                                causation_id: Some(failed.waiter_id.to_string()),
                                policy_version: None,
                            })
                            .await
                            .map_err(OrmPublicError::from)?;
                            return Ok(CandidateFailureRecordOutcome::RecordedFailureTransition);
                        }
                        Ok(CandidateFailureRecordOutcome::RotatedRepeatFailure {
                            previous_rotation_stamp,
                        })
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }
}
