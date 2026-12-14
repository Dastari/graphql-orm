//! Claim-candidate selection and fenced queued-run claims.

use agql_auth::PrincipalReference;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{Int64Filter, StringFilter};
use graphql_orm::graphql::orm::{
    ConditionalUpdateOutcome, MutationContext, OrderDirection, TransactionError, TransactionMode,
};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::dependents::quarantine_unclaimable_run;
use crate::orm_runs::fencing::retry_backoff_delay;
use crate::orm_runs::{
    AiRunLease, OrmAiRunService, append_attempt_outcome, append_terminal_run_event,
    canonical_second, carried_effect_free_generation, exact_state, lease_from_record,
    retry_transaction, stamp_run_recovery_progress, validate_worker_id,
};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiAuditEventRecord, AiRunAttemptRecord, AiRunRecord, AiRunRecordOrderByInput,
    AiRunRecordWhereInput, CreateAiAuditEventRecordInput, CreateAiRunAttemptRecordInput,
    UpdateAiRunRecordInput,
};
use crate::{AiError, AiOrmBackend, AiRunState};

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
            crate::orm_support::heap_future(|| self.load_claim_candidates(now))
        })
        .await
        .map_err(map_transaction)?;
        let mut last_error = None;
        for candidate in candidates {
            let mut failed = false;
            for retry in 0..=self.limits.maximum_transaction_retries {
                match crate::orm_support::heap_future(|| {
                    self.claim_once(worker_id.to_owned(), candidate.id)
                })
                .await
                {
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

    #[allow(
        clippy::result_large_err,
        reason = "candidate selection feeds the original ORM failure to run claim retry classification"
    )]
    pub(in crate::orm_runs) async fn load_claim_candidates(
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
                    let candidates =
                        crate::orm_support::heap_future(|| tx.find_by_id::<AiRunRecord>(&run_id))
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
                            crate::orm_support::heap_future(|| {
                                quarantine_unclaimable_run(
                                    tx,
                                    &current,
                                    &worker_id,
                                    now.unix_timestamp(),
                                )
                            })
                            .await?;
                            continue;
                        };
                        let delegated =
                            crate::principal_projection::is_delegated_reference(&reference);
                        let attempt = crate::orm_support::heap_future(|| {
                            tx.insert::<AiRunAttemptRecord>(CreateAiRunAttemptRecordInput {
                                run_id: current.id,
                                lease_generation: generation,
                                worker_id: worker_id.clone(),
                                claimed_at: now.unix_timestamp(),
                                finished_at: None,
                                provider_response_id: None,
                                outcome_code: None,
                            })
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        let outcome = crate::orm_support::heap_future(|| {
                            tx.compare_and_swap::<AiRunRecord>(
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
                                    effect_free_generation: carried_effect_free_generation(
                                        &current, generation,
                                    ),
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
                        })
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
