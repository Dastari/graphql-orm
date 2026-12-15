//! The worker claim pass over eligible waiters.

use std::sync::{Arc, Mutex};

use graphql_orm::graphql::orm::TransactionError;

use crate::AiError;
use crate::orm_runs::{
    canonical_second, is_linked_row_not_visible, recovery_filtering_excluded, retry_transaction,
};
use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;
use crate::orm_subscription_waits::types::AiSubscriptionWaitClaim;
use crate::orm_support::map_transaction;

use super::attempt::WaiterClaimAttemptState;
use super::failure_episodes::ClaimFailureKind;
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
    /// `ai.subscription_wait.claim_candidate_failed`) is written the first time
    /// each of the two failure kinds occurs in a failure episode. The kinds
    /// already audited are stored on the waiter row, so a waiter writes at most
    /// two failure audit rows per episode, however often it alternates between
    /// them and whichever workers see the failures. An episode starts with the
    /// first failure after a claim, release or registration, and ends with the
    /// next successful claim or terminal transition. Repeat failures of an
    /// already-audited kind rotate `row_version` without inserting additional
    /// audit rows and rate-limit `tracing::warn!` to at most once per
    /// `REPEAT_FAILURE_WARN_COOLDOWN_SECONDS` (60 s) per waiter and service
    /// instance (tracked for up to 1,024 waiters). Per-pass
    /// failure-rotation work is bounded directly by
    /// `self.limits.maximum_candidate_scan()`. Successful claim-time quarantine
    /// records `ai.subscription_wait.claim_quarantined`.
    ///
    /// A linked run, session or tool call that is not found quarantines the
    /// waiter only when nothing can be filtering this worker's reads: no row
    /// policy on the database handle and, on PostgreSQL, no row-level security
    /// active for its role. Otherwise, and always on SQL Server, it is a claim
    /// failure like any other: the waiter stays open and rotates. One hour
    /// after its own timeout such a waiter closes with its run as
    /// `recovery_required` and `subscription_wait_overdue`, which is not a
    /// failure of the pass. A waiter whose run or session is the hidden row
    /// cannot close and keeps rotating.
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
        // Whether a row that was not found certainly does not exist. Decided
        // for the first missing row of the pass and kept for the rest.
        let mut filtering_excluded = None;
        for candidate in candidates {
            let attempt_state = Arc::new(Mutex::new(WaiterClaimAttemptState {
                observed_version: candidate.row_version,
                observed_state: candidate.state.clone(),
                attempted_quarantine: false,
            }));
            let mut failed = None;
            let mut linked_row_hidden = false;
            let mut retry = 0;
            loop {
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
                        filtering_excluded == Some(true),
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
                        retry += 1;
                        tokio::task::yield_now().await;
                    }
                    Err(error)
                        if filtering_excluded.is_none()
                            && is_linked_row_not_visible(error.public_error()) =>
                    {
                        // Decided outside the transaction, which rolled back.
                        // With evidence the attempt repeats, at most once.
                        let excluded = recovery_filtering_excluded(self.database()).await;
                        filtering_excluded = Some(excluded);
                        if !excluded {
                            linked_row_hidden = true;
                            failed = Some(map_transaction(error));
                            break;
                        }
                    }
                    Err(error) => {
                        linked_row_hidden = is_linked_row_not_visible(error.public_error());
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
                // An overdue wait closes without the row, see
                // `close_overdue`. Otherwise it rotates as before.
                if linked_row_hidden
                    && matches!(
                        crate::orm_support::heap_future(|| {
                            self.close_overdue(candidate.id, observed_version, &worker_id)
                        })
                        .await,
                        Ok(true)
                    )
                {
                    self.clear_failure_episode(candidate.id);
                    continue;
                }
                let kind = if attempted_quarantine {
                    ClaimFailureKind::Quarantine
                } else {
                    ClaimFailureKind::Claim
                };
                let record = FailedWaiterCandidate {
                    waiter_id: candidate.id,
                    run_id: candidate.run_id,
                    observed_version,
                    observed_state,
                    worker_id: worker_id.clone(),
                    now,
                    kind,
                };
                match crate::orm_support::heap_future(|| {
                    self.record_candidate_failure_and_rotate(record)
                })
                .await
                {
                    Ok(CandidateFailureRecordOutcome::RecordedFailureTransition) => {
                        self.record_failure_warning(candidate.id, now.unix_timestamp());
                        tracing::warn!(
                            waiter_id = %candidate.id,
                            run_id = %candidate.run_id,
                            code = kind.tracing_code(),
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
                        );
                        if log_warning {
                            tracing::warn!(
                                waiter_id = %candidate.id,
                                run_id = %candidate.run_id,
                                code = kind.tracing_code(),
                                "AI subscription-wait claim candidate failed repeatedly and was rotated"
                            );
                        } else {
                            tracing::debug!(
                                waiter_id = %candidate.id,
                                run_id = %candidate.run_id,
                                code = kind.tracing_code(),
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
