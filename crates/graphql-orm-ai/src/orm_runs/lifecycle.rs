//! Run service construction, leasing, heartbeats, cancellation, and terminal completion.

use std::sync::Arc;

use agql_auth::{Clock, PrincipalReference};
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{Int64Filter, StringFilter};
use graphql_orm::graphql::orm::{
    ConditionalUpdateOutcome, MutationContext, OrderDirection, TransactionError, TransactionMode,
};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::dependents::quarantine_unclaimable_run;
use super::events::{append_attempt_outcome, append_terminal_run_event};
use super::fencing::{
    canonical_second, exact_state, lease_from_record, load_and_validate_active_lease,
    persisted_state, retry_backoff_delay, retry_transaction, valid_safe_code, validate_worker_id,
};
use super::recovery::stamp_run_recovery_progress;
use super::types::{AiRunCompletion, AiRunLease, AiRunServiceLimits, OrmAiRunService};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_transaction;
use crate::persistence::*;
use crate::{AiError, AiOrmBackend, AiRunCancellation, AiRunCancellationHub, AiRunState};

impl OrmAiRunService {
    pub(crate) const fn maximum_transaction_retries(&self) -> usize {
        self.limits.maximum_transaction_retries
    }

    pub(crate) const fn lease_ttl(&self) -> Duration {
        self.limits.lease_ttl
    }

    /// Creates an ORM-backed run service.
    pub fn new(
        database: Database<AiOrmBackend>,
        clock: Arc<dyn Clock>,
        limits: AiRunServiceLimits,
    ) -> Self {
        let host_database = database.clone();
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            host_database,
            database,
            clock,
            limits,
            cancellation_hub: None,
        }
    }

    /// Enables process-local immediate cancellation wakeups. Durable polling
    /// remains authoritative when the notification is absent or missed.
    #[must_use]
    pub fn with_cancellation_hub(mut self, hub: Arc<AiRunCancellationHub>) -> Self {
        self.cancellation_hub = Some(hub);
        self
    }

    /// Returns the ORM database handle for host schema composition.
    // The public accessor returns the host's handle; `database` is the
    // crate's internal handle and never leaves the crate.
    #[allow(clippy::misnamed_getters)]
    pub fn database(&self) -> &Database<AiOrmBackend> {
        &self.host_database
    }

    /// The crate's internal handle: the host handle behind the custody field policy.
    pub(crate) fn custody_database(&self) -> &Database<AiOrmBackend> {
        &self.database
    }

    /// Observes whether an owner cancellation has already won the exact run
    /// attempt/generation fence.
    pub async fn cancellation(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiRunCancellation>, AiError> {
        let current = AiRunRecord::find_by_id(&self.database, &lease.run_id.0)
            .await
            .map_err(|_| AiError::PersistenceFailed)?
            .ok_or(AiError::NotFound)?;
        let stored_reference: PrincipalReference =
            serde_json::from_value(current.principal_reference.clone())
                .map_err(|_| AiError::PersistenceFailed)?;
        if current.session_id != lease.session_id.0
            || current.input_message_id != lease.input_message_id
            || stored_reference != lease.principal_reference
            || current.attempt_id != Some(lease.attempt_id)
            || current.lease_generation != lease.lease_generation
        {
            return Err(AiError::Conflict);
        }
        if current.state != AiRunState::Cancelled.as_str() {
            return Ok(None);
        }
        let request_id = current
            .cancellation_request_id
            .ok_or(AiError::PersistenceFailed)?;
        let requested_at = current
            .cancellation_requested_at
            .ok_or(AiError::PersistenceFailed)?;
        Ok(Some(AiRunCancellation::new(
            lease.session_id,
            lease.run_id,
            request_id,
            requested_at,
        )))
    }

    /// Waits for a process-local wakeup or the bounded durable polling
    /// deadline, then reads the authoritative cancellation state.
    pub async fn wait_for_cancellation(
        &self,
        lease: &AiRunLease,
        maximum_wait: std::time::Duration,
    ) -> Result<Option<AiRunCancellation>, AiError> {
        // Listen first, then read: a cancellation committed and announced
        // between the read and the wait still wakes this call.
        let subscription = self.cancellation_hub.as_ref().map(|hub| hub.subscribe());
        if let Some(cancellation) = self.cancellation(lease).await? {
            return Ok(Some(cancellation));
        }
        if maximum_wait.is_zero() {
            return Ok(None);
        }
        if let Some(subscription) = subscription {
            subscription.wait(lease.run_id, maximum_wait).await;
        } else {
            tokio::time::sleep(maximum_wait).await;
        }
        self.cancellation(lease).await
    }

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

    /// Renews a current leased/running claim and returns its new row-version
    /// proof. Classified retryable database transactions use the configured
    /// transaction retry bound; provider requests and tools are never retried.
    ///
    /// # Errors
    ///
    /// Fails closed for an expired, superseded, malformed, non-active, or
    /// otherwise stale fence, and for persistence failures.
    pub async fn heartbeat(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError> {
        self.update_active_lease(lease, LeaseUpdate::Heartbeat)
            .await
    }

    pub(crate) async fn verify_adoption_fence(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<(), AiError> {
        let lease = lease.clone();
        let clock = self.clock.clone();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = load_and_validate_active_lease(tx, &lease, clock.now()).await?;
                    if persisted_state(&current)? != AiRunState::Running
                        || current.cancellation_request_id.is_some()
                        || current.latest_checkpoint_id != Some(checkpoint_id)
                        || current
                            .lease_expires_at
                            .is_none_or(|expires| expires <= clock.now().unix_timestamp())
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    Ok(())
                })
            })
            .await
            .map_err(map_transaction)
    }

    /// Drives `execution` to completion while renewing `lease` at a third of
    /// the lease TTL, and returns its output with the latest lease proof.
    ///
    /// Application tools run outside any transaction and may take up to their
    /// configured execution limit, which can exceed the lease TTL. Without
    /// renewal, lease recovery could close a live attempt mid-tool. A failed
    /// renewal (for example after cancellation) keeps the previous proof; the
    /// later fenced write reports the lost lease as before.
    pub(crate) async fn run_with_lease_heartbeat<T>(
        &self,
        lease: &AiRunLease,
        execution: impl std::future::Future<Output = T>,
    ) -> (T, AiRunLease) {
        let third: Duration = self.limits.lease_ttl / 3;
        let interval = third.max(Duration::SECOND).unsigned_abs();
        let mut current = lease.clone();
        // Boxed so wrapping a large tool future does not grow every caller.
        let mut execution = Box::pin(execution);
        loop {
            tokio::select! {
                output = &mut execution => return (output, current),
                () = tokio::time::sleep(interval) => {
                    if let Ok(renewed) = self.heartbeat(&current).await {
                        current = renewed;
                    }
                }
            }
        }
    }

    /// Transitions a freshly claimed run from `Leased` to `Running`.
    ///
    /// A running run must be treated as externally uncertain after its budget
    /// reservation crosses the provider-transport boundary.
    ///
    /// # Errors
    ///
    /// Fails closed for an expired or stale fence, invalid state, or
    /// persistence failure.
    pub async fn start(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError> {
        self.update_active_lease(lease, LeaseUpdate::Start).await
    }

    /// Completes a current attempt and appends its immutable outcome in the
    /// same fenced transaction.
    ///
    /// Budget usage must be reconciled before a successful/failed terminal
    /// completion. Ambiguous provider execution must use `RecoveryRequired`.
    ///
    /// # Errors
    ///
    /// Fails closed for an expired/stale fence, invalid transition, duplicate
    /// outcome, or persistence failure.
    pub async fn finish(
        &self,
        lease: &AiRunLease,
        completion: AiRunCompletion,
    ) -> Result<(), AiError> {
        let now = canonical_second(self.clock.now());
        retry_transaction(self.limits.maximum_transaction_retries, || {
            self.finish_once(lease.clone(), completion.clone(), now)
        })
        .await
        .map_err(map_transaction)
    }

    /// One attempt of [`Self::finish`]. Every attempt re-validates the exact
    /// lease fence, so a retry after an attempt that committed but whose
    /// acknowledgement was lost finds the run already closed and is refused
    /// with `Conflict` instead of writing a second outcome.
    #[allow(
        clippy::result_large_err,
        reason = "the completion future passes the original ORM transaction failure to the fenced retry helper"
    )]
    pub(super) fn finish_once(
        &self,
        lease: AiRunLease,
        completion: AiRunCompletion,
        now: OffsetDateTime,
    ) -> impl std::future::Future<Output = Result<(), TransactionError>> + '_ {
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = load_and_validate_active_lease(tx, &lease, now).await?;
                    let current_state = persisted_state(&current)?;
                    if !current_state.can_transition_to(completion.final_state) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let outcome = tx
                        .compare_and_swap::<AiRunRecord>(
                            &current.id,
                            current.row_version,
                            exact_state(&current.state),
                            UpdateAiRunRecordInput {
                                recovery_examined_at: (current.recovery_examined_at != 0)
                                    .then_some(0),
                                state: Some(completion.final_state.as_str().to_owned()),
                                lease_owner: Some(None),
                                lease_expires_at: Some(None),
                                lease_heartbeat_at: Some(None),
                                next_attempt_at: Some(None),
                                error_code: Some(completion.error_code.clone()),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    // The event must classify from the value that lands on the
                    // run row, because that is what the retry mutation will
                    // later re-evaluate. Classifying from `outcome_code` would
                    // let a completion with an outcome code but no error code
                    // advertise a retry the mutation then refuses.
                    let terminal_error_code = completion.error_code.clone();
                    append_attempt_outcome(
                        tx,
                        &lease,
                        completion.final_state,
                        completion.outcome_code,
                        completion.provider_response_id,
                        now,
                    )
                    .await?;
                    append_terminal_run_event(
                        tx,
                        &current,
                        completion.final_state,
                        terminal_error_code.as_deref(),
                        now,
                    )
                    .await
                })
            })
    }

    /// Schedules a bounded retry and relinquishes the current fence.
    ///
    /// # Errors
    ///
    /// Fails for an invalid delay/code, exhausted retry ceiling, an expired or
    /// stale fence, an invalid transition, or persistence failure.
    pub async fn schedule_retry(
        &self,
        lease: &AiRunLease,
        delay: Duration,
        error_code: impl Into<String>,
    ) -> Result<(), AiError> {
        let error_code = error_code.into();
        if delay.is_negative()
            || delay > self.limits.maximum_retry_delay
            || !valid_safe_code(&error_code)
        {
            return Err(AiError::InvalidInput(
                "invalid redacted run retry".to_owned(),
            ));
        }
        if lease.retry_count >= self.limits.maximum_run_retries {
            return Err(AiError::Conflict);
        }
        let now = canonical_second(self.clock.now());
        let eligible_at = now
            .checked_add(delay)
            .ok_or_else(|| AiError::InvalidConfiguration("run retry time overflow".to_owned()))?;
        let lease = lease.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let error_code = error_code.clone();
            let lease = lease.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let current = load_and_validate_active_lease(tx, &lease, now).await?;
                        let current_state = persisted_state(&current)?;
                        if !current_state.can_transition_to(AiRunState::RetryScheduled)
                            || current.retry_count < 0
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let retry_count = current
                            .retry_count
                            .checked_add(1)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        let outcome = tx
                            .compare_and_swap::<AiRunRecord>(
                                &current.id,
                                current.row_version,
                                exact_state(&current.state),
                                UpdateAiRunRecordInput {
                                    recovery_examined_at: (current.recovery_examined_at != 0)
                                        .then_some(0),
                                    state: Some(AiRunState::RetryScheduled.as_str().to_owned()),
                                    attempt_id: Some(None),
                                    lease_owner: Some(None),
                                    lease_expires_at: Some(None),
                                    lease_heartbeat_at: Some(None),
                                    retry_count: Some(retry_count),
                                    next_attempt_at: Some(Some(eligible_at.unix_timestamp())),
                                    error_code: Some(Some(error_code.clone())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        append_attempt_outcome(
                            tx,
                            &lease,
                            AiRunState::RetryScheduled,
                            error_code,
                            None,
                            now,
                        )
                        .await
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }

    #[allow(
        clippy::result_large_err,
        reason = "candidate selection feeds the original ORM failure to run claim retry classification"
    )]
    pub(super) async fn load_claim_candidates(
        &self,
        now: OffsetDateTime,
    ) -> Result<Vec<AiRunRecord>, TransactionError> {
        let limits = self.limits;
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    // Select only eligible rows, oldest first, in SQL so rows
                    // not yet due cannot fill the bounded window.
                    #[cfg(not(feature = "_mssql"))]
                    let mut candidates = tx
                        .query::<AiRunRecord>()
                        .filter(AiRunRecordWhereInput {
                            state: Some(claimable_states()),
                            or: Some(vec![
                                AiRunRecordWhereInput {
                                    next_attempt_at: Some(Int64Filter {
                                        is_null: Some(true),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                },
                                AiRunRecordWhereInput {
                                    next_attempt_at: Some(Int64Filter {
                                        lte: Some(now.unix_timestamp()),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                },
                            ]),
                            ..Default::default()
                        })
                        .order_by(AiRunRecordOrderByInput {
                            recovery_examined_at: Some(OrderDirection::Asc),
                            created_at: Some(OrderDirection::Asc),
                        })
                        .internal_limit(limits.maximum_candidate_scan as i64)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    #[cfg(feature = "_mssql")]
                    let mut candidates = {
                        // Preserve SQL Server's distinct NULL / <= index-seek shapes on
                        // `idx_graphql_orm_ai_runs_claim_candidates` while still combining
                        // `queued` and `retry_scheduled` via `state IN (...)`.
                        let mut rows = Vec::new();
                        for eligible in [
                            Int64Filter {
                                is_null: Some(true),
                                ..Default::default()
                            },
                            Int64Filter {
                                lte: Some(now.unix_timestamp()),
                                ..Default::default()
                            },
                        ] {
                            let mut part = tx
                                .query::<AiRunRecord>()
                                .filter(AiRunRecordWhereInput {
                                    state: Some(claimable_states()),
                                    next_attempt_at: Some(eligible),
                                    ..Default::default()
                                })
                                .order_by(AiRunRecordOrderByInput {
                                    recovery_examined_at: Some(OrderDirection::Asc),
                                    created_at: Some(OrderDirection::Asc),
                                })
                                .internal_limit(limits.maximum_candidate_scan as i64)
                                .fetch_all()
                                .await
                                .map_err(OrmPublicError::from)?;
                            rows.append(&mut part);
                        }
                        rows
                    };
                    candidates.retain(|run| {
                        run.next_attempt_at
                            .is_none_or(|eligible_at| eligible_at <= now.unix_timestamp())
                    });
                    candidates
                        .sort_by_key(|run| (run.recovery_examined_at, run.created_at, run.id));
                    candidates.dedup_by_key(|run| run.id);
                    candidates.truncate(limits.maximum_candidate_scan);
                    Ok(candidates)
                })
            })
            .await
    }

    #[allow(
        clippy::result_large_err,
        reason = "run claiming separates business outcomes from the ORM failure that drives transaction retries"
    )]
    async fn claim_once(
        &self,
        worker_id: String,
        run_id: Uuid,
    ) -> Result<Result<Option<AiRunLease>, AiError>, TransactionError> {
        let database = self.database.clone();
        let limits = self.limits;
        let clock = self.clock.clone();
        database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let now = canonical_second(clock.now());
                    let epoch = crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let expiry = match now.checked_add(limits.lease_ttl) {
                        Some(expiry) => expiry,
                        None => return Ok(Err(AiError::PersistenceFailed)),
                    };
                    let candidates = tx
                        .find_by_id::<AiRunRecord>(&run_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .into_iter()
                        .filter(|run| {
                            matches!(run.state.as_str(), "queued" | "retry_scheduled")
                                && run
                                    .next_attempt_at
                                    .is_none_or(|at| at <= now.unix_timestamp())
                        })
                        .collect::<Vec<_>>();
                    for current in candidates {
                        let generation = current.lease_generation.checked_add(1).filter(|_| {
                            current.lease_generation >= 0
                                && current.retry_count >= 0
                                && current.attempt_id.is_none()
                                && current.lease_owner.is_none()
                                && current.lease_expires_at.is_none()
                                && (current.error_code.as_deref()
                                    != Some("checkpoint_adoption_ready")
                                    || current.latest_checkpoint_id.is_some())
                        });
                        let reference = serde_json::from_value::<PrincipalReference>(
                            current.principal_reference.clone(),
                        );
                        let (Some(generation), Ok(reference)) = (generation, reference) else {
                            // One malformed queued row must not block every
                            // other run. Close it without a lease or attempt;
                            // it is never replayed.
                            quarantine_unclaimable_run(
                                tx,
                                &current,
                                &worker_id,
                                now.unix_timestamp(),
                            )
                            .await?;
                            continue;
                        };
                        let delegated =
                            crate::principal_projection::is_delegated_reference(&reference);
                        let attempt = tx
                            .insert::<AiRunAttemptRecord>(CreateAiRunAttemptRecordInput {
                                run_id: current.id,
                                lease_generation: generation,
                                worker_id: worker_id.clone(),
                                claimed_at: now.unix_timestamp(),
                                finished_at: None,
                                provider_response_id: None,
                                outcome_code: None,
                            })
                            .await
                            .map_err(OrmPublicError::from)?;
                        let outcome = tx
                            .compare_and_swap::<AiRunRecord>(
                                &current.id,
                                current.row_version,
                                exact_state(&current.state),
                                UpdateAiRunRecordInput {
                                    recovery_examined_at: (current.recovery_examined_at != 0)
                                        .then_some(0),
                                    state: Some(AiRunState::Leased.as_str().to_owned()),
                                    attempt_id: Some(Some(attempt.id)),
                                    lease_owner: Some(Some(worker_id.clone())),
                                    recovery_epoch_id: Some(Some(epoch)),
                                    lease_generation: Some(generation),
                                    lease_expires_at: Some(Some(expiry.unix_timestamp())),
                                    lease_heartbeat_at: Some(Some(now.unix_timestamp())),
                                    next_attempt_at: Some(None),
                                    error_code: Some(None),
                                    latest_checkpoint_id: Some(
                                        (current.error_code.as_deref()
                                            == Some("checkpoint_adoption_ready"))
                                        .then_some(current.latest_checkpoint_id)
                                        .flatten(),
                                    ),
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
                        let lease = match lease_from_record(&updated) {
                            Ok(lease) => lease,
                            Err(_) => return Ok(Err(AiError::PersistenceFailed)),
                        };
                        if !delegated {
                            return Ok(Ok(Some(lease)));
                        }
                        refuse_delegated_claim(tx, &updated, &lease, now).await?;
                    }
                    Ok(Ok(None))
                })
            })
            .await
    }

    async fn update_active_lease(
        &self,
        lease: &AiRunLease,
        update: LeaseUpdate,
    ) -> Result<AiRunLease, AiError> {
        for retry in 0..=self.limits.maximum_transaction_retries {
            match self.update_active_lease_once(lease, update).await {
                Ok(renewed) => return Ok(renewed),
                Err(TransactionError::Retryable(_))
                    if retry < self.limits.maximum_transaction_retries =>
                {
                    // Only the rolled-back fenced state transition repeats.
                    // A small bounded delay lets the competing writer finish.
                    tokio::time::sleep(std::time::Duration::from_millis(5 << retry.min(5))).await;
                }
                Err(error) => return Err(map_transaction(error)),
            }
        }
        Err(AiError::PersistenceFailed)
    }

    #[allow(
        clippy::result_large_err,
        reason = "lease updates preserve transaction failure classification for the fenced retry path"
    )]
    async fn update_active_lease_once(
        &self,
        lease: &AiRunLease,
        update: LeaseUpdate,
    ) -> Result<AiRunLease, TransactionError> {
        let lease = lease.clone();
        let lease_ttl = self.limits.lease_ttl;
        let clock = self.clock.clone();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    // Lock admission may itself wait. Check the current time
                    // after acquiring it, so contention cannot revive expiry.
                    let now = canonical_second(clock.now());
                    let current = load_and_validate_active_lease(tx, &lease, now).await?;
                    let current_state = persisted_state(&current)?;
                    let next_state = match update {
                        LeaseUpdate::Heartbeat
                            if matches!(
                                current_state,
                                AiRunState::Leased | AiRunState::Running
                            ) =>
                        {
                            current_state
                        }
                        LeaseUpdate::Start if current_state == AiRunState::Leased => {
                            AiRunState::Running
                        }
                        _ => return Err(OrmPublicError::new(OrmErrorCode::Conflict)),
                    };
                    let expiry = now
                        .checked_add(lease_ttl)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let outcome = tx
                        .compare_and_swap::<AiRunRecord>(
                            &current.id,
                            current.row_version,
                            exact_state(&current.state),
                            UpdateAiRunRecordInput {
                                recovery_examined_at: (current.recovery_examined_at != 0)
                                    .then_some(0),
                                state: Some(next_state.as_str().to_owned()),
                                lease_expires_at: Some(Some(expiry.unix_timestamp())),
                                lease_heartbeat_at: Some(Some(now.unix_timestamp())),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    match outcome {
                        ConditionalUpdateOutcome::Updated(updated) => lease_from_record(&updated),
                        ConditionalUpdateOutcome::NotFound | ConditionalUpdateOutcome::Conflict => {
                            Err(OrmPublicError::new(OrmErrorCode::Conflict))
                        }
                    }
                })
            })
            .await
    }
}

#[derive(Clone, Copy)]
enum LeaseUpdate {
    Heartbeat,
    Start,
}

fn claimable_states() -> StringFilter {
    StringFilter {
        in_list: Some(vec![
            AiRunState::Queued.as_str().to_owned(),
            AiRunState::RetryScheduled.as_str().to_owned(),
        ]),
        ..Default::default()
    }
}

/// Closes a freshly leased run whose stored principal reference is delegated
/// or sessionless, in the claim transaction that leased it.
///
/// Releases before 0.130.0 could queue such a run. Its worker would resolve
/// the reference to the user session behind it and act with the full user's
/// authority, so the run never reaches a worker: the lease is finished as
/// `Failed` with [`crate::principal_projection::DELEGATED_REFERENCE_CODE`],
/// which retry admission refuses, exactly as an ordinary fenced completion
/// would record it. Nothing is resolved, decrypted, or sent anywhere.
async fn refuse_delegated_claim(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    leased: &AiRunRecord,
    lease: &AiRunLease,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    let code = crate::principal_projection::DELEGATED_REFERENCE_CODE;
    let outcome = tx
        .compare_and_swap::<AiRunRecord>(
            &leased.id,
            leased.row_version,
            exact_state(AiRunState::Leased.as_str()),
            UpdateAiRunRecordInput {
                recovery_examined_at: (leased.recovery_examined_at != 0).then_some(0),
                state: Some(AiRunState::Failed.as_str().to_owned()),
                lease_owner: Some(None),
                lease_expires_at: Some(None),
                lease_heartbeat_at: Some(None),
                next_attempt_at: Some(None),
                error_code: Some(Some(code.to_owned())),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    append_attempt_outcome(tx, lease, AiRunState::Failed, code.to_owned(), None, now).await?;
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "ai_worker".to_owned(),
        actor_subject: lease.worker_id().to_owned(),
        action: "ai.run.principal_refused".to_owned(),
        resource_kind: "ai_run".to_owned(),
        resource_reference: leased.id.to_string(),
        outcome: "denied".to_owned(),
        reason_code: code.to_owned(),
        correlation_id: leased.id.to_string(),
        causation_id: leased.attempt_id.map(|attempt_id| attempt_id.to_string()),
        policy_version: None,
    })
    .await
    .map_err(OrmPublicError::from)?;
    append_terminal_run_event(tx, leased, AiRunState::Failed, Some(code), now).await
}
