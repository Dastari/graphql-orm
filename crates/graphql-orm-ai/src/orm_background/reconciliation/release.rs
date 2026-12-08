use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionError, TransactionMode};
use time::{Duration, OffsetDateTime};

#[cfg(doc)]
use super::super::OrmAiOpenAiBackgroundRetrievalService;
use super::super::graph::{
    background_status_value, close_background_recovery, exact_background_state,
    load_background_claim_graph, validate_current_reconciliation_claim,
    validate_released_reconciliation_record,
};
use super::super::types::{
    AiOpenAiBackgroundReconciliationClaim, AiOpenAiBackgroundRetrievalObservation,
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
    /// Relinquishes a current claim before provider retrieval and schedules a
    /// bounded later attempt.
    ///
    /// This method is only for shutdown, local backpressure, or another
    /// condition known to precede provider I/O. Once a response retrieval has
    /// been attempted, only the future exact-response normalizer may classify
    /// and release the observation. The retry count increments atomically;
    /// reaching the retry ceiling or immutable deadline atomically closes the
    /// submission and parked run as recovery-required without releasing the
    /// uncertain budget.
    ///
    /// # Errors
    ///
    /// Returns an error when the delay is shorter than one second, exceeds the
    /// deployment maximum, the claim is stale or expired, or persistence
    /// fails.
    pub async fn release_before_retrieval(
        &self,
        claim: &AiOpenAiBackgroundReconciliationClaim,
        delay: Duration,
    ) -> Result<(), AiError> {
        if delay < Duration::SECOND || delay > self.limits.maximum_retry_delay {
            return Err(AiError::InvalidInput(
                "invalid OpenAI background reconciliation delay".to_owned(),
            ));
        }
        let now = canonical_second(self.clock.now());
        let eligible_at = now.checked_add(delay).ok_or_else(|| {
            AiError::InvalidConfiguration(
                "background reconciliation retry time overflow".to_owned(),
            )
        })?;
        for retry in 0..=self.limits.maximum_transaction_retries {
            match self
                .release_before_retrieval_once(claim.clone(), now, eligible_at)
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

    /// Releases one authoritative nonterminal provider observation with
    /// deterministic bounded backoff.
    ///
    /// This path requires the retrieval-egress marker installed by
    /// [`OrmAiOpenAiBackgroundRetrievalService::retrieve`]. It clears that
    /// one-generation marker, retains any exact matched receipt as a hint, and
    /// never changes the parked run or uncertain budget. Retry or deadline
    /// exhaustion closes the complete graph as recovery-required instead.
    ///
    /// # Errors
    ///
    /// Fails for a terminal observation, stale claim, missing retrieval proof,
    /// malformed support graph, or persistence failure.
    pub async fn release_nonterminal(
        &self,
        observation: &AiOpenAiBackgroundRetrievalObservation,
    ) -> Result<(), AiError> {
        if observation.status().is_terminal() {
            return Err(AiError::InvalidInput(
                "terminal background observations cannot be released".to_owned(),
            ));
        }
        let now = canonical_second(self.clock.now());
        let delay = background_retry_delay(
            observation.claim.retry_count,
            self.limits.maximum_retry_delay,
        )?;
        let eligible_at = now.checked_add(delay).ok_or_else(|| {
            AiError::InvalidConfiguration(
                "background reconciliation retry time overflow".to_owned(),
            )
        })?;
        for retry in 0..=self.limits.maximum_transaction_retries {
            match self
                .release_nonterminal_once(observation.clone(), now, eligible_at)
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
        reason = "the pre-retrieval release preserves the transaction failure for a fresh fenced attempt"
    )]
    async fn release_before_retrieval_once(
        &self,
        claim: AiOpenAiBackgroundReconciliationClaim,
        now: OffsetDateTime,
        eligible_at: OffsetDateTime,
    ) -> Result<(), TransactionError> {
        let database = self.worker_database.clone();
        let maximum_retries = self.limits.maximum_retries;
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
                    let retry_count = current
                        .reconciliation_retry_count
                        .checked_add(1)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    let retry_exhausted =
                        u32::try_from(retry_count).map_or(true, |count| count > maximum_retries);
                    let deadline_exhausted = eligible_at.unix_timestamp()
                        >= claim.reconciliation_deadline.unix_timestamp();
                    if retry_exhausted || deadline_exhausted {
                        let graph = load_background_claim_graph(tx, &current).await?;
                        let safe_error_code = if retry_exhausted {
                            "provider_response_retry_exhausted"
                        } else {
                            "provider_response_deadline_exhausted"
                        };
                        close_background_recovery(tx, &current, &graph, safe_error_code, now)
                            .await?;
                        return Ok(());
                    }
                    let outcome = tx
                        .compare_and_swap::<AiProviderBackgroundSubmissionRecord>(
                            &current.id,
                            current.row_version,
                            exact_background_state(BackgroundSubmissionState::Reconciling.as_str()),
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
                    validate_released_reconciliation_record(
                        &updated,
                        claim.reconciliation_generation,
                        retry_count,
                        eligible_at,
                    )?;
                    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                        actor_principal_kind: "system".to_owned(),
                        actor_subject: claim.worker_id,
                        action: "release_provider_background_reconciliation".to_owned(),
                        resource_kind: "ai_provider_background_submission".to_owned(),
                        resource_reference: updated.id.to_string(),
                        outcome: "waiting_provider".to_owned(),
                        reason_code: "worker_relinquished_before_retrieval".to_owned(),
                        correlation_id: updated.id.to_string(),
                        causation_id: Some(updated.run_id.to_string()),
                        policy_version: Some("provider-background-reconciliation-v1".to_owned()),
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    Ok(())
                })
            })
            .await
    }

    #[allow(
        clippy::result_large_err,
        reason = "releasing a nonterminal observation preserves the transaction failure for retry classification"
    )]
    async fn release_nonterminal_once(
        &self,
        observation: AiOpenAiBackgroundRetrievalObservation,
        now: OffsetDateTime,
        eligible_at: OffsetDateTime,
    ) -> Result<(), TransactionError> {
        let database = self.worker_database.clone();
        let maximum_retries = self.limits.maximum_retries;
        database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let claim = &observation.claim;
                    let current = tx
                        .find_by_id::<AiProviderBackgroundSubmissionRecord>(&claim.submission_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_current_reconciliation_claim(&current, claim, now)?;
                    if current.retrieval_egress_decision_id.is_none()
                        || !matches!(
                            observation.status(),
                            crate::ProviderBackgroundStatus::Queued
                                | crate::ProviderBackgroundStatus::InProgress
                        )
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let retry_count = current
                        .reconciliation_retry_count
                        .checked_add(1)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    let retry_exhausted =
                        u32::try_from(retry_count).map_or(true, |count| count > maximum_retries);
                    let deadline_exhausted = eligible_at.unix_timestamp()
                        >= claim.reconciliation_deadline.unix_timestamp();
                    if retry_exhausted || deadline_exhausted {
                        let graph = load_background_claim_graph(tx, &current).await?;
                        let safe_error_code = if retry_exhausted {
                            "provider_response_retry_exhausted"
                        } else {
                            "provider_response_deadline_exhausted"
                        };
                        close_background_recovery(tx, &current, &graph, safe_error_code, now)
                            .await?;
                        return Ok(());
                    }
                    let outcome = tx
                        .compare_and_swap::<AiProviderBackgroundSubmissionRecord>(
                            &current.id,
                            current.row_version,
                            exact_background_state(BackgroundSubmissionState::Reconciling.as_str()),
                            UpdateAiProviderBackgroundSubmissionRecordInput {
                                state: Some(
                                    BackgroundSubmissionState::WaitingProvider
                                        .as_str()
                                        .to_owned(),
                                ),
                                provider_status: Some(Some(
                                    background_status_value(observation.status()).to_owned(),
                                )),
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
                        ConditionalUpdateOutcome::NotFound | ConditionalUpdateOutcome::Conflict => {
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
                        reason_code: "authoritative_provider_state_nonterminal".to_owned(),
                        correlation_id: updated.id.to_string(),
                        causation_id: Some(updated.run_id.to_string()),
                        policy_version: Some("provider-background-reconciliation-v1".to_owned()),
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    Ok(())
                })
            })
            .await
    }
}
