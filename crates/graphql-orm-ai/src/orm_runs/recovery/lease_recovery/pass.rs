//! Bounded expired-lease recovery pass entrypoint on [`OrmAiRunService`].

use graphql_orm::graphql::orm::{TransactionError, TransactionMode};
use time::OffsetDateTime;
use uuid::Uuid;

use super::super::super::fencing::{canonical_second, retry_transaction};
use super::super::super::types::{AiRunRecoveryReport, OrmAiRunService};
use super::super::filtering::recovery_filtering_excluded;
use super::super::progress::stamp_run_recovery_progress;
use super::candidates::scan_expired_lease_candidates;
use super::reconcile::{ExpiredLeaseRecovery, recover_expired_run};
use crate::orm_support::map_transaction;
use crate::{AiError, AiRunState};

impl OrmAiRunService {
    /// Reconciles a bounded window of expired active leases.
    ///
    /// A `Leased` claim is known not to have started provider orchestration and
    /// can be requeued. A `Running` attempt with an exact same-transaction
    /// protected-output checkpoint is safely finalized. An exact completed
    /// read-only tool-batch checkpoint can be requeued for protected adoption;
    /// it remains unusable until current-principal revalidation and is consumed
    /// before the next provider call. When the adopting attempt also loses its
    /// lease before consuming that checkpoint, the checkpoint is validated
    /// against the attempt that wrote it and the run is requeued for adoption
    /// again, bounded by the run retry ceiling. Live `WaitingApproval` runs are
    /// excluded because the bounded approval-wait reconciler owns their current
    /// policy, decision, and cutoff handling without heartbeating the human
    /// wait. Every other running or waiting state becomes `RecoveryRequired`;
    /// it is never silently replayed.
    ///
    /// The scan selects only expired rows, oldest first, so live leases cannot
    /// hide expired ones. Each candidate is reconciled in its own bounded
    /// serialization-retried transaction. A row whose lease or checkpoint
    /// state is malformed is closed as `RecoveryRequired` with
    /// `lease_recovery_state_invalid` and counted in
    /// [`AiRunRecoveryReport::quarantined`]; a row whose transaction still
    /// fails is left unchanged for the next pass and counted in
    /// [`AiRunRecoveryReport::skipped`]. Neither stops the pass. The pass then
    /// settles expired unresolved budget reservations whose attempt no longer
    /// holds a live lease (see
    /// [`AiRunRecoveryReport::budget_reservations_settled`]).
    ///
    /// # Errors
    ///
    /// Returns [`AiError::RuntimeNotReady`] while the runtime recovery epoch is
    /// closed, and an error when the candidate scan itself fails.
    pub async fn recover_expired_leases(&self) -> Result<AiRunRecoveryReport, AiError> {
        let now = canonical_second(self.clock.now());
        let limits = self.limits;
        let cutoff = now
            .checked_sub(limits.lease_recovery_grace)
            .ok_or_else(|| {
                AiError::InvalidConfiguration("lease recovery time overflow".to_owned())
            })?
            .unix_timestamp();
        let mut report = AiRunRecoveryReport::default();
        // The first progress-stamp failure other than a stale-row miss. The
        // pass finishes its other work, then fails with it: a row that cannot
        // be stamped would otherwise hold the head of every later page.
        let mut stamp_failure: Option<TransactionError> = None;
        // Decided once per pass: whether any read of this pass can have been
        // filtered. Absence and incompleteness quarantine only when it cannot.
        let filtering_excluded = recovery_filtering_excluded(&self.database).await;
        // Two bounded pages: active rows with no expiry (malformed, so they
        // are quarantined rather than skipped forever) and expired rows, each
        // least recently examined first. A row is recovered, quarantined for
        // a durable defect of its own state, or left unchanged after an
        // operational failure with a fenced progress stamp that moves it
        // behind the rest, so no row can hold the head of the window across
        // passes or restarts.
        for missing_expiry in [true, false] {
            let candidates =
                scan_expired_lease_candidates(&self.database, limits, cutoff, missing_expiry)
                    .await?;
            for (run_id, observed_version, observed_state) in candidates {
                let outcome = retry_transaction(limits.maximum_transaction_retries, || {
                    self.database
                        .transaction(TransactionMode::StateMachine, move |tx| {
                            Box::pin(async move {
                                recover_expired_run(
                                    tx,
                                    run_id,
                                    now,
                                    cutoff,
                                    limits,
                                    filtering_excluded,
                                )
                                .await
                            })
                        })
                })
                .await;
                match outcome {
                    Ok(ExpiredLeaseRecovery::Unchanged) => {}
                    Ok(ExpiredLeaseRecovery::Quarantined) => {
                        report.quarantined = report.quarantined.saturating_add(1);
                    }
                    Ok(ExpiredLeaseRecovery::Recovered(state, code)) => {
                        record_recovered_outcome(&mut report, state, code);
                    }
                    Err(error)
                        if crate::orm_runtime_recovery::is_epoch_not_live(error.public_error()) =>
                    {
                        return Err(AiError::RuntimeNotReady);
                    }
                    // An operational failure (a host policy refusal, a
                    // refused read, a database error after the bounded
                    // serialization retries). The run stays exactly as it
                    // was; a fenced stamp moves it behind the rest of the
                    // scan so it cannot starve the rows behind it.
                    Err(_) => {
                        report.skipped = report.skipped.saturating_add(1);
                        self.stamp_skipped_run(
                            run_id,
                            observed_version,
                            observed_state,
                            now,
                            &mut stamp_failure,
                        )
                        .await;
                    }
                }
            }
        }
        self.settle_stranded_budget_reservations(now, &mut report, &mut stamp_failure)
            .await?;
        if let Some(error) = stamp_failure {
            return Err(map_transaction(error));
        }
        Ok(report)
    }

    async fn stamp_skipped_run(
        &self,
        run_id: Uuid,
        observed_version: i64,
        observed_state: String,
        now: OffsetDateTime,
        stamp_failure: &mut Option<TransactionError>,
    ) {
        let stamped = retry_transaction(self.limits.maximum_transaction_retries, || {
            let observed_state = observed_state.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        stamp_run_recovery_progress(
                            tx,
                            run_id,
                            observed_version,
                            &observed_state,
                            now.unix_timestamp(),
                        )
                        .await
                    })
                })
        })
        .await;
        if let Err(error) = stamped {
            stamp_failure.get_or_insert(error);
        }
    }
}

fn record_recovered_outcome(report: &mut AiRunRecoveryReport, state: AiRunState, code: &str) {
    let counter = match (state, code) {
        (AiRunState::Completed, _) => &mut report.completed,
        (AiRunState::Failed, _) => &mut report.failed,
        (AiRunState::RetryScheduled, "checkpoint_adoption_ready") => {
            &mut report.checkpoint_requeued
        }
        (AiRunState::RetryScheduled, _) => &mut report.requeued,
        _ => &mut report.recovery_required,
    };
    *counter = counter.saturating_add(1);
}
