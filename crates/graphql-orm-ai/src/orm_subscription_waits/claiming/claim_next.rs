//! The worker claim pass over eligible waiters.

use std::sync::{Arc, Mutex};

use graphql_orm::graphql::orm::TransactionError;

use crate::AiError;
use crate::orm_runs::{canonical_second, retry_transaction};
use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;
use crate::orm_subscription_waits::types::AiSubscriptionWaitClaim;
use crate::orm_support::map_transaction;

use super::attempt::WaiterClaimAttemptState;
use super::failure_rotation::{CandidateFailureRecordOutcome, FailedWaiterCandidate};

impl OrmAiSubscriptionWaitService {
    /// Claims one eligible waiter through its own short-lived worker fence.
    /// This never acquires a run, coordinator or provider lease.
    ///
    /// Each candidate is validated, quarantined, or claimed in its own
    /// state-machine transaction so a failing quarantine hook on one waiter
    /// rolls back atomically without aborting other candidates. All waiting
    /// and expired-claimed candidates share one unified ordering by
    /// `(updated_at, row_version, id)` (with freshly timed-out waiting rows
    /// prioritized once their `expires_at` elapses) so rotated waiters cannot
    /// be starved behind busy healthy queues and timeouts remain bounded.
    ///
    /// On an unowned `waiting` row, `claim_expires_at` stores the non-drifting
    /// rotation timestamp (`now`, never a live claim lease) and is cleared on
    /// claim, release, quarantine, adoption, or cancellation. A durable audit
    /// row (`ai.subscription_wait.claim_quarantine_failed` or
    /// `ai.subscription_wait.claim_candidate_failed`) is written when a waiter
    /// first transitions into the rotated failing state. Mid-episode
    /// failure-kind transitions are additionally audited on a best-effort,
    /// per-service-instance basis using an in-memory map capped at
    /// `MAXIMUM_TRACKED_FAILURE_STATES` (1,024 waiters), writing at most one
    /// durable audit row per distinct failure kind per episode on a given
    /// service instance (preventing unbounded audit growth if a waiter
    /// oscillates between failure kinds); kind transitions observed across
    /// separate worker processes, restarts, or after state eviction are not
    /// re-audited. Repeat failures of an already-audited kind rotate
    /// `row_version` without inserting additional audit rows and rate-limit
    /// `tracing::warn!` to at most once per
    /// `REPEAT_FAILURE_WARN_COOLDOWN_SECONDS` (60 s) per waiter. Per-pass
    /// failure-rotation work is bounded directly by
    /// `self.limits.maximum_candidate_scan()`. Successful claim-time quarantine
    /// records `ai.subscription_wait.claim_quarantined`.
    ///
    /// # Errors
    ///
    /// Returns an error for an unsafe worker ID, a closed recovery epoch, or
    /// when no candidate could be claimed and at least one candidate failed.
    pub async fn claim_next(
        &self,
        worker_id: impl Into<String>,
    ) -> Result<Option<AiSubscriptionWaitClaim>, AiError> {
        let worker_id = worker_id.into();
        crate::orm_runs::validate_worker_id(&worker_id)?;
        let now = canonical_second(self.clock.now());
        let claim_expires_at = now
            .checked_add(self.limits.claim_ttl)
            .ok_or(AiError::PersistenceFailed)?;
        let candidates = retry_transaction(self.limits.maximum_transaction_retries, || {
            self.load_claim_candidates(now)
        })
        .await
        .map_err(map_transaction)?;
        let mut last_error = None;
        for candidate in candidates {
            let attempt_state = Arc::new(Mutex::new(WaiterClaimAttemptState {
                observed_version: candidate.row_version,
                observed_state: candidate.state.clone(),
                attempted_quarantine: false,
            }));
            let mut failed = None;
            for retry in 0..=self.limits.maximum_transaction_retries {
                {
                    let mut state = attempt_state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state.attempted_quarantine = false;
                }
                match crate::orm_support::heap_future(|| {
                    self.claim_candidate_once(
                        worker_id.clone(),
                        candidate.id,
                        now,
                        claim_expires_at,
                        attempt_state.clone(),
                    )
                })
                .await
                {
                    Ok(Some(claim)) => {
                        self.clear_failure_episode(candidate.id);
                        return Ok(Some(claim));
                    }
                    Ok(None) => {
                        self.clear_failure_episode(candidate.id);
                        break;
                    }
                    Err(TransactionError::Retryable(_))
                        if retry < self.limits.maximum_transaction_retries =>
                    {
                        tokio::task::yield_now().await;
                    }
                    Err(error) => {
                        let mapped = map_transaction(error);
                        if matches!(mapped, AiError::RuntimeNotReady) {
                            return Err(AiError::RuntimeNotReady);
                        }
                        failed = Some(mapped);
                        break;
                    }
                }
            }
            if let Some(error) = failed {
                let (observed_version, observed_state, attempted_quarantine) = {
                    let state = attempt_state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    (
                        state.observed_version,
                        state.observed_state.clone(),
                        state.attempted_quarantine,
                    )
                };
                let (audit_action, reason_code, tracing_code) = if attempted_quarantine {
                    (
                        "ai.subscription_wait.claim_quarantine_failed",
                        "subscription_wait_quarantine_failed",
                        "subscription_wait_quarantine_failed",
                    )
                } else {
                    (
                        "ai.subscription_wait.claim_candidate_failed",
                        "subscription_wait_claim_failed",
                        "subscription_wait_claim_candidate_skipped",
                    )
                };
                let audit_on_kind_change = self.failure_kind_changed(candidate.id, audit_action);
                let record = FailedWaiterCandidate {
                    waiter_id: candidate.id,
                    run_id: candidate.run_id,
                    observed_version,
                    observed_state,
                    worker_id: worker_id.clone(),
                    now,
                    audit_action,
                    reason_code,
                    audit_on_kind_change,
                };
                match crate::orm_support::heap_future(|| {
                    self.record_candidate_failure_and_rotate(record)
                })
                .await
                {
                    Ok(CandidateFailureRecordOutcome::RecordedFailureTransition) => {
                        self.record_failure_warning(
                            candidate.id,
                            now.unix_timestamp(),
                            audit_action,
                        );
                        tracing::warn!(
                            waiter_id = %candidate.id,
                            run_id = %candidate.run_id,
                            code = tracing_code,
                            "AI subscription-wait claim candidate failed and was rotated"
                        );
                        last_error = Some(error);
                    }
                    Ok(CandidateFailureRecordOutcome::RotatedRepeatFailure {
                        previous_rotation_stamp,
                    }) => {
                        let log_warning = self.should_warn_repeat_failure(
                            candidate.id,
                            now.unix_timestamp(),
                            previous_rotation_stamp,
                            audit_action,
                        );
                        if log_warning {
                            tracing::warn!(
                                waiter_id = %candidate.id,
                                run_id = %candidate.run_id,
                                code = tracing_code,
                                "AI subscription-wait claim candidate failed repeatedly and was rotated"
                            );
                        } else {
                            tracing::debug!(
                                waiter_id = %candidate.id,
                                run_id = %candidate.run_id,
                                code = tracing_code,
                                "AI subscription-wait claim candidate failed repeatedly within warning cooldown"
                            );
                        }
                        last_error = Some(error);
                    }
                    Ok(CandidateFailureRecordOutcome::AlreadyProgressed) => {
                        self.clear_failure_episode(candidate.id);
                    }
                    Err(AiError::RuntimeNotReady) => return Err(AiError::RuntimeNotReady),
                    Err(record_error) => {
                        tracing::warn!(
                            waiter_id = %candidate.id,
                            run_id = %candidate.run_id,
                            code = "subscription_wait_claim_progress_stamp_failed",
                            "AI subscription-wait claim failure could not be recorded"
                        );
                        last_error = Some(record_error);
                    }
                }
            }
        }
        match last_error {
            Some(error) => Err(error),
            None => Ok(None),
        }
    }
}
