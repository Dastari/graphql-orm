use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::{TransactionError, TransactionMode};
use time::OffsetDateTime;

use super::super::graph::{
    close_background_recovery, is_submission_invalid, load_background_claim_graph,
    validate_expired_submission,
};
use super::queue::{QueueCandidate, QueuePass};
use super::service::OrmAiOpenAiBackgroundReconciliationService;
use crate::AiError;
use crate::orm_runs::{canonical_second, retry_transaction};
use crate::orm_support::map_transaction;

/// Audit actor of a pass that no worker owns.
const EXPIRY_ACTOR: &str = "provider-background";

impl OrmAiOpenAiBackgroundReconciliationService {
    /// Closes a bounded batch of submissions whose provider-response deadline
    /// has expired, oldest deadline first, and returns how many it closed.
    ///
    /// Each submission is closed atomically, in its own transaction. The
    /// submission and parked run move to `RecoveryRequired`, the original
    /// attempt receives one immutable outcome, and an already matched receipt
    /// is marked recovery-required in the same generated-ORM transaction. The
    /// uncertain budget remains reserved because expiry is not authoritative
    /// usage or provider-absence proof.
    ///
    /// A submission with a stored defect is never closed, however long its
    /// deadline has passed: closing it would record a run outcome from bindings
    /// that could not be verified. It is postponed by `maximum_retry_delay`,
    /// audited once for the defect, and the pass goes on with the next one.
    ///
    /// # Errors
    ///
    /// Returns an error for a closed runtime epoch, persistence failure, or
    /// when the pass found submissions with a stored defect and none it could
    /// close. Submissions closed before an error stay closed, and the next pass
    /// continues with the rest.
    pub async fn close_expired(&self) -> Result<usize, AiError> {
        let scanned_at = canonical_second(self.clock.now());
        let queue = self
            .load_queue(QueuePass::Expiry, scanned_at.unix_timestamp())
            .await?;
        let mut closed = 0;
        let mut first_defect = None;
        let mut first_refusal = None;
        for candidate in queue {
            let now = canonical_second(self.clock.now());
            let outcome = retry_transaction(self.limits.maximum_transaction_retries, || {
                self.close_candidate_once(candidate, now)
            })
            .await;
            match outcome {
                Ok(true) => closed += 1,
                Ok(false) => {}
                Err(error) if is_submission_invalid(error.public_error()) => {
                    self.postpone_invalid_submission(
                        QueuePass::Expiry,
                        candidate,
                        EXPIRY_ACTOR,
                        now,
                    )
                    .await?;
                    first_defect.get_or_insert(map_transaction(error));
                }
                // The callback refused this close, for example because the
                // owner's inbox could not take the terminal event. Nothing
                // proves that the cause is this submission, so it is not
                // postponed. The rest still get their turn, and the pass fails.
                Err(error @ TransactionError::Rejected(_))
                    if !crate::orm_runtime_recovery::is_epoch_not_live(error.public_error()) =>
                {
                    first_refusal.get_or_insert(map_transaction(error));
                }
                Err(error) => return Err(map_transaction(error)),
            }
        }
        match (first_refusal, first_defect) {
            (Some(refusal), _) => Err(refusal),
            (None, Some(defect)) if closed == 0 => Err(defect),
            _ => Ok(closed),
        }
    }

    /// Closes `candidate`, or returns `false` if it changed since the scan.
    #[allow(
        clippy::result_large_err,
        reason = "expiry cleanup preserves the transaction failure so the caller can tell a defect, contention and an operational failure apart"
    )]
    async fn close_candidate_once(
        &self,
        candidate: QueueCandidate,
        now: OffsetDateTime,
    ) -> Result<bool, TransactionError> {
        let database = self.worker_database.clone();
        let limits = self.limits;
        database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let Some(current) = candidate
                        .reload(tx, QueuePass::Expiry, now.unix_timestamp())
                        .await?
                    else {
                        return Ok::<_, OrmPublicError>(false);
                    };
                    validate_expired_submission(&current, now, limits.maximum_retries)?;
                    let graph = load_background_claim_graph(tx, &current).await?;
                    close_background_recovery(
                        tx,
                        &current,
                        &graph,
                        "provider_response_deadline_expired",
                        now,
                    )
                    .await?;
                    Ok(true)
                })
            })
            .await
    }
}
