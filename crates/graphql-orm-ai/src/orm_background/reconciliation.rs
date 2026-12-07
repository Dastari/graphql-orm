//! Content-free durable claim queue for OpenAI background reconciliation.

use std::sync::Arc;

use agql_auth::Clock;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{IntFilter, StringFilter};
use graphql_orm::graphql::orm::{
    ConditionalUpdateOutcome, OrderDirection, TransactionError, TransactionMode,
};
use time::{Duration, OffsetDateTime};

use crate::AiError;
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{canonical_second, validate_worker_id};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiAuditEventRecord, AiProviderBackgroundSubmissionRecord,
    AiProviderBackgroundSubmissionRecordOrderByInput,
    AiProviderBackgroundSubmissionRecordWhereInput, CreateAiAuditEventRecordInput,
    UpdateAiProviderBackgroundSubmissionRecordInput,
};

#[cfg(doc)]
use super::OrmAiOpenAiBackgroundRetrievalService;
use super::graph::{
    background_status_value, claim_from_records, close_background_recovery, exact_background_state,
    load_background_claim_graph, validate_active_reconciliation_record,
    validate_claimable_submission, validate_current_reconciliation_claim,
    validate_expired_submission, validate_released_reconciliation_record,
};
use super::receipts::match_background_receipt;
use super::types::{
    AiOpenAiBackgroundReconciliationClaim, AiOpenAiBackgroundReconciliationLimits,
    AiOpenAiBackgroundRetrievalFailure, AiOpenAiBackgroundRetrievalObservation,
    BackgroundRetrievalFailureDisposition, BackgroundSubmissionState,
};

/// Generated-ORM worker queue for content-free OpenAI background
/// reconciliation claims.
///
/// This service can claim, reclaim, heartbeat, and voluntarily release only
/// the durable reconciliation fence. It cannot retrieve provider output,
/// resolve credentials, match webhook content, settle usage, persist output,
/// or mutate the parked run.
#[derive(Clone)]
pub struct OrmAiOpenAiBackgroundReconciliationService {
    database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    host_database: Database<AiOrmBackend>,
    worker_database: Database<AiOrmBackend>,
    clock: Arc<dyn Clock>,
    limits: AiOpenAiBackgroundReconciliationLimits,
}

impl OrmAiOpenAiBackgroundReconciliationService {
    /// Creates a bounded background reconciliation claim service.
    ///
    /// The service grants itself repository access to webhook receipt rows.
    /// Every other access uses the host entity policy, or is refused when the
    /// database has none; see [`Self::with_entity_fallback`].
    pub fn new(
        database: Database<AiOrmBackend>,
        clock: Arc<dyn Clock>,
        limits: AiOpenAiBackgroundReconciliationLimits,
    ) -> Self {
        let host_database = database.clone();
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            host_database,
            worker_database: crate::orm_webhooks::with_provider_webhook_receipt_policy(
                database.clone(),
                crate::AiTrustedWorkerEntityFallback::Deny,
            ),
            database,
            clock,
            limits,
        }
    }

    /// Chooses the access allowed outside the receipt grant when the host
    /// database has no entity policy. Ignored when one is installed.
    #[must_use]
    pub fn with_entity_fallback(mut self, fallback: crate::AiTrustedWorkerEntityFallback) -> Self {
        self.worker_database = crate::orm_webhooks::with_provider_webhook_receipt_policy(
            self.database.clone(),
            fallback,
        );
        self
    }

    /// Returns the host database handle this service was built from, for
    /// host composition.
    ///
    /// The handle carries the host's own entity policy, not the service's
    /// internal receipt grant.
    // The public accessor returns the host's handle; `database` is the
    // crate's internal handle and never leaves the crate.
    #[allow(clippy::misnamed_getters)]
    pub const fn database(&self) -> &Database<AiOrmBackend> {
        &self.host_database
    }

    /// Claims the oldest eligible accepted submission or reclaims an expired
    /// reconciliation lease.
    ///
    /// The generated state-machine transaction revalidates the exact
    /// submission, run, session, original attempt, uncertain budget, and
    /// original egress allow before it CAS-increments the reconciliation
    /// generation. A verified webhook is not required and grants no priority
    /// or authority at this boundary.
    ///
    /// The returned claim still grants no provider retrieval authority. The
    /// future retrieval service must rehydrate current authority and audit a
    /// new exact egress allow before any provider request.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid worker ID, malformed or conflicting
    /// durable bindings, generation/time overflow, or persistence failure.
    pub async fn claim_next(
        &self,
        worker_id: &str,
    ) -> Result<Option<AiOpenAiBackgroundReconciliationClaim>, AiError> {
        validate_worker_id(worker_id)?;
        let now = canonical_second(self.clock.now());
        let filter_time =
            i32::try_from(now.unix_timestamp()).map_err(|_| AiError::PersistenceFailed)?;
        for retry in 0..=self.limits.maximum_transaction_retries {
            match self
                .claim_once(worker_id.to_owned(), now, filter_time)
                .await
            {
                Ok(claim) => return Ok(claim),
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

    /// Atomically closes a bounded batch whose provider-response deadline has
    /// expired.
    ///
    /// The submission and parked run move to `RecoveryRequired`, the original
    /// attempt receives one immutable outcome, and an already matched receipt
    /// is marked recovery-required in the same generated-ORM transaction. The
    /// uncertain budget remains reserved because expiry is not authoritative
    /// usage or provider-absence proof.
    ///
    /// # Errors
    ///
    /// Fails closed for malformed support graphs, conflicting receipt state,
    /// duplicate outcomes, or persistence failure.
    pub async fn close_expired(&self) -> Result<usize, AiError> {
        let now = canonical_second(self.clock.now());
        let filter_time =
            i32::try_from(now.unix_timestamp()).map_err(|_| AiError::PersistenceFailed)?;
        for retry in 0..=self.limits.maximum_transaction_retries {
            match self.close_expired_once(now, filter_time).await {
                Ok(closed) => return Ok(closed),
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
        reason = "background claim retries use the ORM transaction failure to distinguish contention from rejection"
    )]
    async fn claim_once(
        &self,
        worker_id: String,
        now: OffsetDateTime,
        filter_time: i32,
    ) -> Result<Option<AiOpenAiBackgroundReconciliationClaim>, TransactionError> {
        let database = self.worker_database.clone();
        let limits = self.limits;
        database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let candidates = tx
                        .query::<AiProviderBackgroundSubmissionRecord>()
                        .filter(AiProviderBackgroundSubmissionRecordWhereInput {
                            state: Some(StringFilter {
                                in_list: Some(vec![
                                    BackgroundSubmissionState::WaitingProvider
                                        .as_str()
                                        .to_owned(),
                                    BackgroundSubmissionState::Reconciling.as_str().to_owned(),
                                ]),
                                ..Default::default()
                            }),
                            reconciliation_next_attempt_at: Some(IntFilter {
                                lte: Some(filter_time),
                                ..Default::default()
                            }),
                            reconciliation_deadline: Some(IntFilter {
                                gt: Some(filter_time),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .order_by(AiProviderBackgroundSubmissionRecordOrderByInput {
                            reconciliation_next_attempt_at: Some(OrderDirection::Asc),
                            created_at: Some(OrderDirection::Asc),
                            id: Some(OrderDirection::Asc),
                            ..Default::default()
                        })
                        .internal_limit(
                            i64::try_from(limits.maximum_candidate_scan)
                                .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?,
                        )
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let Some(current) = candidates.into_iter().next() else {
                        return Ok(None);
                    };
                    validate_claimable_submission(&current, now, limits.maximum_retries)?;
                    let graph = load_background_claim_graph(tx, &current).await?;
                    let generation = current
                        .reconciliation_generation
                        .checked_add(1)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let configured_expiry = now
                        .checked_add(limits.lease_ttl)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?
                        .unix_timestamp();
                    let deadline = current
                        .reconciliation_deadline
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let expiry = configured_expiry.min(deadline);
                    if expiry <= now.unix_timestamp() {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let previous_state = BackgroundSubmissionState::from_persisted(&current.state)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let outcome = tx
                        .compare_and_swap::<AiProviderBackgroundSubmissionRecord>(
                            &current.id,
                            current.row_version,
                            AiProviderBackgroundSubmissionRecordWhereInput {
                                state: Some(StringFilter {
                                    eq: Some(current.state.clone()),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                            UpdateAiProviderBackgroundSubmissionRecordInput {
                                state: Some(
                                    BackgroundSubmissionState::Reconciling.as_str().to_owned(),
                                ),
                                reconciliation_owner: Some(Some(worker_id.clone())),
                                reconciliation_generation: Some(generation),
                                reconciliation_lease_expires_at: Some(Some(expiry)),
                                reconciliation_next_attempt_at: Some(Some(expiry)),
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
                    validate_active_reconciliation_record(
                        &updated, &worker_id, generation, None, now,
                    )?;
                    let matched_receipt =
                        match_background_receipt(tx, &updated, limits.maximum_candidate_scan)
                            .await?;
                    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                        actor_principal_kind: "system".to_owned(),
                        actor_subject: worker_id,
                        action: "claim_provider_background_reconciliation".to_owned(),
                        resource_kind: "ai_provider_background_submission".to_owned(),
                        resource_reference: updated.id.to_string(),
                        outcome: "reconciling".to_owned(),
                        reason_code: match previous_state {
                            BackgroundSubmissionState::WaitingProvider => {
                                "eligible_submission_claimed"
                            }
                            BackgroundSubmissionState::Reconciling => {
                                "expired_reconciliation_reclaimed"
                            }
                            BackgroundSubmissionState::Prepared
                            | BackgroundSubmissionState::Completed
                            | BackgroundSubmissionState::Failed
                            | BackgroundSubmissionState::Cancelled
                            | BackgroundSubmissionState::RecoveryRequired => {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            }
                        }
                        .to_owned(),
                        correlation_id: updated.id.to_string(),
                        causation_id: Some(updated.run_id.to_string()),
                        policy_version: Some("provider-background-reconciliation-v1".to_owned()),
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    claim_from_records(&updated, graph, matched_receipt)
                        .map(Some)
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))
                })
            })
            .await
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

    #[allow(
        clippy::result_large_err,
        reason = "expiry cleanup preserves the transaction failure so the caller can retry the whole scan and close"
    )]
    async fn close_expired_once(
        &self,
        now: OffsetDateTime,
        filter_time: i32,
    ) -> Result<usize, TransactionError> {
        let database = self.worker_database.clone();
        let limits = self.limits;
        database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let candidates = tx
                        .query::<AiProviderBackgroundSubmissionRecord>()
                        .filter(AiProviderBackgroundSubmissionRecordWhereInput {
                            state: Some(StringFilter {
                                in_list: Some(vec![
                                    BackgroundSubmissionState::WaitingProvider
                                        .as_str()
                                        .to_owned(),
                                    BackgroundSubmissionState::Reconciling.as_str().to_owned(),
                                ]),
                                ..Default::default()
                            }),
                            reconciliation_deadline: Some(IntFilter {
                                lte: Some(filter_time),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .order_by(AiProviderBackgroundSubmissionRecordOrderByInput {
                            reconciliation_deadline: Some(OrderDirection::Asc),
                            created_at: Some(OrderDirection::Asc),
                            id: Some(OrderDirection::Asc),
                            ..Default::default()
                        })
                        .internal_limit(
                            i64::try_from(limits.maximum_candidate_scan)
                                .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?,
                        )
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let closed = candidates.len();
                    for current in candidates {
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
                    }
                    Ok(closed)
                })
            })
            .await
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

fn background_retry_delay(
    retry_count: u32,
    maximum_retry_delay: Duration,
) -> Result<Duration, AiError> {
    let shift = retry_count.min(30);
    let seconds = 1_i64
        .checked_shl(shift)
        .unwrap_or(i64::MAX)
        .min(maximum_retry_delay.whole_seconds());
    if seconds <= 0 {
        return Err(AiError::InvalidConfiguration(
            "invalid background retry delay".to_owned(),
        ));
    }
    Ok(Duration::seconds(seconds))
}
