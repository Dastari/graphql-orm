use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionError, TransactionMode};
use time::OffsetDateTime;

use super::super::graph::{
    exact_background_state, validate_active_reconciliation_record,
    validate_current_reconciliation_claim,
};
use super::super::types::{AiOpenAiBackgroundReconciliationClaim, BackgroundSubmissionState};
use super::service::OrmAiOpenAiBackgroundReconciliationService;
use crate::AiError;
use crate::orm_runs::canonical_second;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiProviderBackgroundSubmissionRecord, UpdateAiProviderBackgroundSubmissionRecordInput,
};

impl OrmAiOpenAiBackgroundReconciliationService {
    /// Renews an unexpired reconciliation claim and returns its new
    /// row-version proof.
    ///
    /// Renewal can never extend the immutable response deadline. The
    /// next-eligible timestamp is rotated with the lease expiry so an expired
    /// claim becomes reclaimable through the same bounded queue.
    ///
    /// # Errors
    ///
    /// Fails closed for an expired deadline or lease, a stale owner,
    /// generation, or row version, malformed durable state, or persistence
    /// failure.
    pub async fn heartbeat(
        &self,
        claim: &AiOpenAiBackgroundReconciliationClaim,
    ) -> Result<AiOpenAiBackgroundReconciliationClaim, AiError> {
        let now = canonical_second(self.clock.now());
        for retry in 0..=self.limits.maximum_transaction_retries {
            match self.heartbeat_once(claim.clone(), now).await {
                Ok(updated) => return Ok(updated),
                Err(TransactionError::Retryable(_))
                    if retry < self.limits.maximum_transaction_retries =>
                {
                    tokio::task::yield_now().await;
                }
                Err(error) => return Err(map_transaction(error)),
            }
        }
        Err(AiError::PersistenceFailed)
    }

    #[allow(
        clippy::result_large_err,
        reason = "background heartbeats preserve the ORM transaction failure for fenced lease renewal"
    )]
    async fn heartbeat_once(
        &self,
        claim: AiOpenAiBackgroundReconciliationClaim,
        now: OffsetDateTime,
    ) -> Result<AiOpenAiBackgroundReconciliationClaim, TransactionError> {
        let database = self.worker_database.clone();
        let lease_ttl = self.limits.lease_ttl;
        database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let current = tx
                        .find_by_id::<AiProviderBackgroundSubmissionRecord>(&claim.submission_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_current_reconciliation_claim(&current, &claim, now)?;
                    let configured_expiry = now
                        .checked_add(lease_ttl)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?
                        .unix_timestamp();
                    let expiry =
                        configured_expiry.min(claim.reconciliation_deadline.unix_timestamp());
                    if expiry <= now.unix_timestamp() {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let outcome = tx
                        .compare_and_swap::<AiProviderBackgroundSubmissionRecord>(
                            &current.id,
                            current.row_version,
                            exact_background_state(BackgroundSubmissionState::Reconciling.as_str()),
                            UpdateAiProviderBackgroundSubmissionRecordInput {
                                reconciliation_lease_expires_at: Some(Some(expiry)),
                                reconciliation_next_attempt_at: Some(Some(expiry)),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    let updated = match outcome {
                        ConditionalUpdateOutcome::Updated(updated) => updated,
                        ConditionalUpdateOutcome::NotFound | ConditionalUpdateOutcome::Conflict => {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                    };
                    validate_active_reconciliation_record(
                        &updated,
                        &claim.worker_id,
                        claim.reconciliation_generation,
                        None,
                        now,
                    )?;
                    let mut renewed = claim;
                    renewed.reconciliation_lease_expires_at =
                        OffsetDateTime::from_unix_timestamp(expiry)
                            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    renewed.row_version = updated.row_version;
                    Ok(renewed)
                })
            })
            .await
    }
}
