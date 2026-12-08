use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionError, TransactionMode};
use time::OffsetDateTime;

use super::super::graph::{
    close_background_recovery, exact_background_state, load_background_claim_graph,
    validate_current_reconciliation_claim, validate_released_reconciliation_record,
};
use super::super::types::{
    AiOpenAiBackgroundRetrievalFailure, BackgroundRetrievalFailureDisposition,
    BackgroundSubmissionState,
};
use super::service::{OrmAiOpenAiBackgroundReconciliationService, background_retry_delay};
use crate::AiError;
use crate::orm_runs::canonical_second;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiAuditEventRecord, AiProviderBackgroundSubmissionRecord, CreateAiAuditEventRecordInput,
    UpdateAiProviderBackgroundSubmissionRecordInput,
};

impl OrmAiOpenAiBackgroundReconciliationService {
    /// Consumes a classified provider retrieval failure for this exact
    /// reconciliation generation.
    ///
    /// Retryable transport failures clear the retrieval marker and release
    /// the submission with deterministic bounded backoff. Retry or deadline
    /// exhaustion, credential failure, malformed provider responses, and
    /// non-retryable provider rejection atomically close the parked run and
    /// submission as recovery-required. The uncertain budget is never
    /// released by this method.
    ///
    /// # Errors
    ///
    /// Fails for a stale or expired failure proof, a missing retrieval marker,
    /// malformed support graph, or persistence failure.
    pub async fn handle_retrieval_failure(
        &self,
        failure: &AiOpenAiBackgroundRetrievalFailure,
    ) -> Result<(), AiError> {
        let now = canonical_second(self.clock.now());
        let eligible_at = match failure.disposition {
            BackgroundRetrievalFailureDisposition::Retryable => {
                let delay = background_retry_delay(
                    failure.claim.retry_count,
                    self.limits.maximum_retry_delay,
                )?;
                Some(now.checked_add(delay).ok_or_else(|| {
                    AiError::InvalidConfiguration(
                        "background reconciliation retry time overflow".to_owned(),
                    )
                })?)
            }
            BackgroundRetrievalFailureDisposition::RecoveryRequired => None,
        };
        for retry in 0..=self.limits.maximum_transaction_retries {
            match self
                .handle_retrieval_failure_once(failure.clone(), now, eligible_at)
                .await
            {
                Ok(()) => return Ok(()),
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
        reason = "recording a failed retrieval preserves the ORM failure separately from the provider failure"
    )]
    async fn handle_retrieval_failure_once(
        &self,
        failure: AiOpenAiBackgroundRetrievalFailure,
        now: OffsetDateTime,
        eligible_at: Option<OffsetDateTime>,
    ) -> Result<(), TransactionError> {
        let database = self.worker_database.clone();
        let maximum_retries = self.limits.maximum_retries;
        database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let claim = &failure.claim;
                    let current = tx
                        .find_by_id::<AiProviderBackgroundSubmissionRecord>(&claim.submission_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_current_reconciliation_claim(&current, claim, now)?;
                    if current.retrieval_egress_decision_id.is_none() {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    match failure.disposition {
                        BackgroundRetrievalFailureDisposition::RecoveryRequired => {
                            let graph = load_background_claim_graph(tx, &current).await?;
                            close_background_recovery(
                                tx,
                                &current,
                                &graph,
                                failure.safe_error_code,
                                now,
                            )
                            .await?;
                        }
                        BackgroundRetrievalFailureDisposition::Retryable => {
                            let eligible_at = eligible_at
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            let retry_count = current
                                .reconciliation_retry_count
                                .checked_add(1)
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                            let retry_exhausted = u32::try_from(retry_count)
                                .map_or(true, |count| count > maximum_retries);
                            let deadline_exhausted = eligible_at.unix_timestamp()
                                >= claim.reconciliation_deadline.unix_timestamp();
                            if retry_exhausted || deadline_exhausted {
                                let graph = load_background_claim_graph(tx, &current).await?;
                                let safe_error_code = if retry_exhausted {
                                    "provider_response_retry_exhausted"
                                } else {
                                    "provider_response_deadline_exhausted"
                                };
                                close_background_recovery(
                                    tx,
                                    &current,
                                    &graph,
                                    safe_error_code,
                                    now,
                                )
                                .await?;
                                return Ok(());
                            }
                            let outcome = tx
                                .compare_and_swap::<AiProviderBackgroundSubmissionRecord>(
                                    &current.id,
                                    current.row_version,
                                    exact_background_state(
                                        BackgroundSubmissionState::Reconciling.as_str(),
                                    ),
                                    UpdateAiProviderBackgroundSubmissionRecordInput {
                                        state: Some(
                                            BackgroundSubmissionState::WaitingProvider
                                                .as_str()
                                                .to_owned(),
                                        ),
                                        reconciliation_owner: Some(None),
                                        reconciliation_lease_expires_at: Some(None),
                                        reconciliation_next_attempt_at: Some(Some(
                                            eligible_at.unix_timestamp(),
                                        )),
                                        reconciliation_retry_count: Some(retry_count),
                                        retrieval_egress_decision_id: Some(None),
                                        ..Default::default()
                                    },
                                )
                                .await
                                .map_err(OrmPublicError::from)?;
                            let updated = match outcome {
                                ConditionalUpdateOutcome::Updated(updated) => updated,
                                ConditionalUpdateOutcome::NotFound
                                | ConditionalUpdateOutcome::Conflict => {
                                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                }
                            };
                            validate_released_reconciliation_record(
                                &updated,
                                claim.reconciliation_generation,
                                retry_count,
                                eligible_at,
                            )?;
                            tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                                actor_principal_kind: "system".to_owned(),
                                actor_subject: claim.worker_id.clone(),
                                action: "release_provider_background_reconciliation".to_owned(),
                                resource_kind: "ai_provider_background_submission".to_owned(),
                                resource_reference: updated.id.to_string(),
                                outcome: "waiting_provider".to_owned(),
                                reason_code: failure.safe_error_code.to_owned(),
                                correlation_id: updated.id.to_string(),
                                causation_id: Some(updated.run_id.to_string()),
                                policy_version: Some(
                                    "provider-background-reconciliation-v1".to_owned(),
                                ),
                            })
                            .await
                            .map_err(OrmPublicError::from)?;
                        }
                    }
                    Ok(())
                })
            })
            .await
    }
}
