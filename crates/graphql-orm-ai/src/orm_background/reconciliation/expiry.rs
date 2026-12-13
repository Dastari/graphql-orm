use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::{TransactionError, TransactionMode};
use time::OffsetDateTime;

use super::super::graph::{
    close_background_recovery, load_expired_background_graph, validate_expired_submission,
};
use super::defect::PassFailures;
use super::queue::{QueueCandidate, QueuePass};
use super::service::OrmAiOpenAiBackgroundReconciliationService;
use crate::AiError;
use crate::orm_runs::{canonical_second, retry_transaction};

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
    /// The session may have been archived or deleted meanwhile. Its run closes
    /// too, so that retention can purge a deleted session.
    ///
    /// A submission with a stored defect is never closed, however long its
    /// deadline has passed: closing it would record a run outcome from bindings
    /// that could not be verified. It is postponed by `maximum_retry_delay`,
    /// audited once for the defect, and the pass goes on with the next one. A
    /// close that was refused for another reason is not postponed: the
    /// submission only moves behind the others. A few such refusals in a row
    /// end the pass, and the next one goes on behind them.
    ///
    /// # Errors
    ///
    /// Returns an error for a closed runtime epoch, persistence failure, a
    /// refused close, or when the pass found submissions with a stored defect
    /// and none it could close. Submissions closed before an error stay closed,
    /// and the next pass continues with the rest.
    pub async fn close_expired(&self) -> Result<usize, AiError> {
        let scanned_at = canonical_second(self.clock.now());
        let queue = self
            .load_queue(QueuePass::Expiry, scanned_at.unix_timestamp())
            .await?;
        let mut closed = 0;
        let mut failures = PassFailures::default();
        for candidate in queue {
            let now = canonical_second(self.clock.now());
            let outcome = retry_transaction(self.limits.maximum_transaction_retries, || {
                self.close_candidate_once(candidate, now)
            })
            .await;
            match outcome {
                Ok(changed) => {
                    closed += usize::from(changed);
                    failures.candidate_passed();
                }
                Err(error) => {
                    self.set_aside(
                        QueuePass::Expiry,
                        candidate,
                        EXPIRY_ACTOR,
                        now,
                        error,
                        &mut failures,
                    )
                    .await?;
                }
            }
            if failures.end_pass() {
                break;
            }
        }
        failures.warn_of_refusals();
        // A refusal has no audit row, so the pass always reports it.
        let report = closed == 0 || failures.refused();
        match failures.into_error() {
            Some(error) if report => Err(error),
            _ => Ok(closed),
        }
    }

    /// Closes `candidate`, or returns `false` if it changed since the scan.
    #[allow(
        clippy::result_large_err,
        reason = "expiry cleanup preserves the transaction failure so the caller can tell a defect, contention and an operational failure apart"
    )]
    pub(super) async fn close_candidate_once(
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
                    let graph = load_expired_background_graph(tx, &current).await?;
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
