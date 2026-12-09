//! Run claim candidate iteration, retry backoff, and failure rotation.

use graphql_orm::graphql::orm::{TransactionError, TransactionMode};

use super::super::fencing::{
    canonical_second, retry_backoff_delay, retry_transaction, validate_worker_id,
};
use super::super::recovery::stamp_run_recovery_progress;
use super::super::types::{AiRunLease, OrmAiRunService};
use crate::AiError;
use crate::orm_support::map_transaction;

impl OrmAiRunService {
    /// Claims an eligible queued/retry-scheduled run, oldest first among rows
    /// with the same maintenance progress stamp.
    ///
    /// Each candidate's claim and immutable attempt fact commit atomically.
    /// A failed candidate rolls back independently, is reported with the safe
    /// `claim_candidate_skipped` tracing code and rotates behind other rows.
    /// Concurrent workers can never receive the same attempt/generation pair.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid worker ID, malformed durable state,
    /// fencing overflow, or persistence failure.
    pub async fn claim_next(&self, worker_id: &str) -> Result<Option<AiRunLease>, AiError> {
        validate_worker_id(worker_id)?;
        let now = canonical_second(self.clock.now());
        let candidates = retry_transaction(self.limits.maximum_transaction_retries, || {
            self.load_claim_candidates(now)
        })
        .await
        .map_err(map_transaction)?;
        let mut last_error = None;
        for candidate in candidates {
            let mut failed = false;
            for retry in 0..=self.limits.maximum_transaction_retries {
                match self.claim_once(worker_id.to_owned(), candidate.id).await {
                    Ok(Ok(Some(lease))) => return Ok(Some(lease)),
                    Ok(Ok(None)) => break,
                    Ok(Err(error)) => {
                        last_error = Some(error);
                        failed = true;
                        break;
                    }
                    Err(TransactionError::Retryable(_))
                        if retry < self.limits.maximum_transaction_retries =>
                    {
                        tokio::time::sleep(retry_backoff_delay(retry)).await;
                    }
                    Err(error) => {
                        last_error = Some(map_transaction(error));
                        failed = true;
                        break;
                    }
                }
            }
            if failed {
                // The failed candidate transaction rolled back. Rotate only
                // the unchanged row, without granting a lease or authority.
                tracing::warn!(run_id = %candidate.id, code = "claim_candidate_skipped", "AI claim candidate could not be verified");
                let stamp = retry_transaction(self.limits.maximum_transaction_retries, || {
                    let state = candidate.state.clone();
                    let id = candidate.id;
                    let version = candidate.row_version;
                    self.database
                        .transaction(TransactionMode::StateMachine, move |tx| {
                            Box::pin(async move {
                                stamp_run_recovery_progress(
                                    tx,
                                    id,
                                    version,
                                    &state,
                                    now.unix_timestamp(),
                                )
                                .await
                            })
                        })
                })
                .await;
                if let Err(error) = stamp {
                    tracing::warn!(
                        code = "claim_progress_stamp_failed",
                        "AI claim progress could not be recorded"
                    );
                    last_error = Some(map_transaction(error));
                }
            }
        }
        match last_error {
            Some(error) => Err(error),
            None => Ok(None),
        }
    }
}
