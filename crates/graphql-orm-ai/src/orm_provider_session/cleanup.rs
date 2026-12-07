//! Provider-session cleanup initiation, candidate scanning, quarantine, completion, and retry scheduling.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{Int64Filter, StringFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext, TransactionMode};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::audit::{
    append_audit, append_cleanup_completion_audit, append_provider_session_disclosure,
};
use super::parked_wait::reconcile_parked_confirmation;
use super::record::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
    UpdateAiProviderSessionBindingRecordInput,
};
use super::service::OrmAiProviderSessionService;
use super::validation::{
    cleanup_claim_from_record, load_single_session_binding, validate_binding_record,
    validate_claim_record_without_run, validate_cleanup_claim, validate_reason_code,
};
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{canonical_second, validate_worker_id};
use crate::orm_support::{map_orm, map_transaction};
use crate::persistence::AiRunRecord;
use crate::{
    AiContentProtectionPolicy, AiError, AiProviderSessionAbsenceProof, AiProviderSessionClaim,
    AiProviderSessionCleanupClaim, AiProviderSessionDeletionRequest, AiProviderSessionState,
    AiRunLease, AiRunState,
};

impl OrmAiProviderSessionService {
    pub(super) async fn require_cleanup_inner(
        &self,
        claim: &AiProviderSessionClaim,
        reason_code: &str,
    ) -> Result<(), AiError> {
        validate_reason_code(reason_code)?;
        let now = canonical_second(self.clock.now());
        let claim = claim.clone();
        let reason_code = reason_code.to_owned();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let binding = tx
                        .find_by_id::<AiProviderSessionBindingRecord>(&claim.binding_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_claim_record_without_run(&binding, &claim)?;
                    let outcome = tx
                        .compare_and_swap::<AiProviderSessionBindingRecord>(
                            &binding.id,
                            binding.row_version,
                            AiProviderSessionBindingRecordWhereInput::default(),
                            cleanup_required_update(reason_code.clone(), claim.run_id.0),
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    append_audit(
                        tx,
                        "ai.provider_session.cleanup_required",
                        binding.id,
                        &reason_code,
                        claim.run_id.0,
                        now,
                    )
                    .await?;
                    append_provider_session_disclosure(
                        tx,
                        crate::orm_runs::PROVIDER_SESSION_RESET_EVENT,
                        binding.session_id,
                        binding.id,
                        &reason_code,
                        Some(claim.run_id.0),
                        now,
                    )
                    .await
                })
            })
            .await
            .map_err(map_transaction)
    }

    pub(super) async fn require_cleanup_for_run_inner(
        &self,
        lease: &AiRunLease,
        reason_code: &str,
    ) -> Result<(), AiError> {
        validate_reason_code(reason_code)?;
        let now = canonical_second(self.clock.now());
        let lease = lease.clone();
        let reason_code = reason_code.to_owned();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let binding = load_single_session_binding(tx, lease.session_id().0).await?;
                    validate_binding_record(&binding)?;
                    if binding.state != AiProviderSessionState::Claimed.as_str()
                        || binding.claimed_run_id != Some(lease.run_id().0)
                        || binding.claimed_attempt_id != Some(lease.attempt_id())
                        || binding.claimed_run_lease_generation != Some(lease.lease_generation())
                        || binding.claim_owner.as_deref() != Some(lease.worker_id())
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let outcome = tx
                        .compare_and_swap::<AiProviderSessionBindingRecord>(
                            &binding.id,
                            binding.row_version,
                            AiProviderSessionBindingRecordWhereInput::default(),
                            cleanup_required_update(reason_code.clone(), lease.run_id().0),
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    append_audit(
                        tx,
                        "ai.provider_session.cleanup_required",
                        binding.id,
                        &reason_code,
                        lease.run_id().0,
                        now,
                    )
                    .await?;
                    append_provider_session_disclosure(
                        tx,
                        crate::orm_runs::PROVIDER_SESSION_RESET_EVENT,
                        binding.session_id,
                        binding.id,
                        &reason_code,
                        Some(lease.run_id().0),
                        now,
                    )
                    .await
                })
            })
            .await
            .map_err(map_transaction)
    }

    pub(super) async fn claim_cleanup_inner(
        &self,
        worker_id: &str,
    ) -> Result<Option<AiProviderSessionCleanupClaim>, AiError> {
        validate_worker_id(worker_id)?;
        let now = canonical_second(self.clock.now());
        let expiry = now
            .checked_add(self.limits.cleanup_lease_ttl())
            .ok_or(AiError::PersistenceFailed)?;
        let worker_id = worker_id.to_owned();
        let limit = i64::try_from(self.limits.maximum_candidate_scan())
            .map_err(|_| AiError::InvalidConfiguration("invalid cleanup limit".to_owned()))?;
        let maximum_retries = i64::from(self.limits.maximum_retries());
        let parked_offset = self
            .parked_scan_offset
            .lock()
            .map(|offset| *offset)
            .unwrap_or_default();
        let record = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    // Buckets are scanned in priority order, each bounded
                    // and filtered by its own readiness predicate in SQL,
                    // so a window full of unexpired rows in one bucket
                    // cannot hide a ready row in another.
                    let now_seconds = now.unix_timestamp();
                    let due = || Int64Filter {
                        lte: Some(now_seconds),
                        ..Default::default()
                    };
                    let state_is = |state: AiProviderSessionState| StringFilter {
                        eq: Some(state.as_str().to_owned()),
                        ..Default::default()
                    };
                    let buckets = [
                        AiProviderSessionBindingRecordWhereInput {
                            state: Some(StringFilter {
                                in_list: Some(vec![
                                    AiProviderSessionState::CleanupRequired.as_str().to_owned(),
                                    AiProviderSessionState::CleanupBackoff.as_str().to_owned(),
                                    AiProviderSessionState::RestoreQuarantined
                                        .as_str()
                                        .to_owned(),
                                ]),
                                ..Default::default()
                            }),
                            cleanup_next_attempt_at: Some(due()),
                            ..Default::default()
                        },
                        AiProviderSessionBindingRecordWhereInput {
                            state: Some(state_is(AiProviderSessionState::Claimed)),
                            claim_expires_at: Some(due()),
                            ..Default::default()
                        },
                        AiProviderSessionBindingRecordWhereInput {
                            state: Some(state_is(AiProviderSessionState::CleanupInProgress)),
                            cleanup_lease_expires_at: Some(due()),
                            ..Default::default()
                        },
                        AiProviderSessionBindingRecordWhereInput {
                            state: Some(state_is(AiProviderSessionState::Active)),
                            idle_expires_at: Some(due()),
                            ..Default::default()
                        },
                        AiProviderSessionBindingRecordWhereInput {
                            state: Some(state_is(AiProviderSessionState::Active)),
                            absolute_expires_at: Some(due()),
                            ..Default::default()
                        },
                        AiProviderSessionBindingRecordWhereInput {
                            state: Some(state_is(AiProviderSessionState::Active)),
                            provider_expires_at: Some(due()),
                            ..Default::default()
                        },
                        // Parked waits whose unconfirmed claim, wait, or
                        // binding expiry has passed.
                        AiProviderSessionBindingRecordWhereInput {
                            state: Some(state_is(AiProviderSessionState::ParkedWait)),
                            claim_expires_at: Some(due()),
                            ..Default::default()
                        },
                        AiProviderSessionBindingRecordWhereInput {
                            state: Some(state_is(AiProviderSessionState::ParkedWait)),
                            parked_expires_at: Some(due()),
                            ..Default::default()
                        },
                        AiProviderSessionBindingRecordWhereInput {
                            state: Some(state_is(AiProviderSessionState::ParkedWait)),
                            absolute_expires_at: Some(due()),
                            ..Default::default()
                        },
                        AiProviderSessionBindingRecordWhereInput {
                            state: Some(state_is(AiProviderSessionState::ParkedWait)),
                            provider_expires_at: Some(due()),
                            ..Default::default()
                        },
                    ];
                    let mut candidates = Vec::new();
                    let mut seen = std::collections::BTreeSet::new();
                    for bucket in buckets {
                        let rows = tx
                            .query::<AiProviderSessionBindingRecord>()
                            .filter(bucket)
                            .default_order()
                            .internal_limit(limit)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        candidates.extend(
                            rows.into_iter()
                                .filter(|row| seen.insert(row.id))
                                .map(|row| (row, false)),
                        );
                    }
                    // Remaining parked waits. A run that closes moves its
                    // parked binding to `cleanup_required` in the same
                    // transaction, and every other park reaches an expiry
                    // bucket above by its bounded wait or binding expiry,
                    // so progress never depends on this page. It still
                    // reads the run of each row for parks closed before
                    // that rule existed; its process-local offset only
                    // spreads that work across calls.
                    let mut fallback_offset = parked_offset;
                    let fallback = loop {
                        let rows = tx
                            .query::<AiProviderSessionBindingRecord>()
                            .filter(AiProviderSessionBindingRecordWhereInput {
                                state: Some(state_is(AiProviderSessionState::ParkedWait)),
                                ..Default::default()
                            })
                            .default_order()
                            .offset(i64::try_from(fallback_offset).unwrap_or(i64::MAX))
                            .internal_limit(limit)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        if rows.is_empty() && fallback_offset > 0 {
                            fallback_offset = 0;
                            continue;
                        }
                        break rows;
                    };
                    let fallback_rows = fallback.len();
                    candidates.extend(
                        fallback
                            .into_iter()
                            .filter(|row| seen.insert(row.id))
                            .map(|row| (row, true)),
                    );
                    let mut fallback_remaining = 0usize;
                    for (candidate, from_fallback) in candidates {
                        // A malformed row is quarantined for operators and
                        // audited, so it cannot stop cleanup of every
                        // other binding or recur in later windows.
                        if validate_binding_record(&candidate).is_err() {
                            quarantine_malformed_binding(tx, &candidate, now).await?;
                            continue;
                        }
                        let state = AiProviderSessionState::from_persisted(&candidate.state)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        if state == AiProviderSessionState::ParkedWait
                            && candidate.parked_confirmed_at.is_none()
                            && reconcile_parked_confirmation(tx, &candidate, now).await?
                        {
                            fallback_remaining += usize::from(from_fallback);
                            continue;
                        }
                        let ready = match state {
                            AiProviderSessionState::CleanupRequired
                            | AiProviderSessionState::RestoreQuarantined => true,
                            AiProviderSessionState::CleanupBackoff => candidate
                                .cleanup_next_attempt_at
                                .is_some_and(|value| value <= now.unix_timestamp()),
                            AiProviderSessionState::Claimed => candidate
                                .claim_expires_at
                                .is_some_and(|value| value <= now.unix_timestamp()),
                            AiProviderSessionState::ParkedWait => {
                                let run_id = candidate.claimed_run_id.ok_or_else(|| {
                                    OrmPublicError::new(OrmErrorCode::InternalError)
                                })?;
                                let run = tx
                                    .find_by_id::<AiRunRecord>(&run_id)
                                    .await
                                    .map_err(OrmPublicError::from)?;
                                let terminal = run.as_ref().is_none_or(|run| {
                                    matches!(
                                        AiRunState::from_persisted(&run.state),
                                        Some(
                                            AiRunState::Completed
                                                | AiRunState::Failed
                                                | AiRunState::Cancelled
                                                | AiRunState::RecoveryRequired
                                        )
                                    )
                                });
                                terminal
                                    || candidate.parked_confirmed_at.is_none()
                                        && candidate
                                            .claim_expires_at
                                            .is_some_and(|value| value <= now.unix_timestamp())
                                    || candidate.parked_confirmed_at.is_some()
                                        && candidate
                                            .parked_expires_at
                                            .is_some_and(|value| value <= now.unix_timestamp())
                                    // A park never outlives the binding's
                                    // own absolute or provider expiry.
                                    || candidate.absolute_expires_at <= now.unix_timestamp()
                                    || candidate
                                        .provider_expires_at
                                        .is_some_and(|value| value <= now.unix_timestamp())
                            }
                            AiProviderSessionState::Active => {
                                candidate.idle_expires_at <= now.unix_timestamp()
                                    || candidate.absolute_expires_at <= now.unix_timestamp()
                                    || candidate
                                        .provider_expires_at
                                        .is_some_and(|value| value <= now.unix_timestamp())
                            }
                            AiProviderSessionState::CleanupInProgress => candidate
                                .cleanup_lease_expires_at
                                .is_some_and(|value| value <= now.unix_timestamp()),
                            AiProviderSessionState::Deleted
                            | AiProviderSessionState::CleanupExhausted => false,
                        };
                        if !ready {
                            fallback_remaining += usize::from(from_fallback);
                            continue;
                        }
                        // Lease expiry consumes an attempt too: repeated worker death
                        // must not bypass the finite provider-call budget. Historical
                        // saturated counters converge after at most one final retry.
                        if candidate.cleanup_retry_count > maximum_retries {
                            let outcome = tx
                                .compare_and_swap::<AiProviderSessionBindingRecord>(
                                    &candidate.id,
                                    candidate.row_version,
                                    AiProviderSessionBindingRecordWhereInput::default(),
                                    UpdateAiProviderSessionBindingRecordInput {
                                        state: Some(
                                            AiProviderSessionState::CleanupExhausted
                                                .as_str()
                                                .to_owned(),
                                        ),
                                        cleanup_owner: Some(None),
                                        cleanup_lease_expires_at: Some(None),
                                        cleanup_next_attempt_at: Some(None),
                                        ..Default::default()
                                    },
                                )
                                .await
                                .map_err(OrmPublicError::from)?;
                            if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            append_audit(
                                tx,
                                "ai.provider_session.cleanup_exhausted",
                                candidate.id,
                                "provider_session_cleanup_attempts_exhausted",
                                candidate.last_run_id.unwrap_or(candidate.session_id),
                                now,
                            )
                            .await?;
                            continue;
                        }
                        let generation = candidate
                            .cleanup_generation
                            .checked_add(1)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        let outcome = tx
                            .compare_and_swap::<AiProviderSessionBindingRecord>(
                                &candidate.id,
                                candidate.row_version,
                                AiProviderSessionBindingRecordWhereInput::default(),
                                UpdateAiProviderSessionBindingRecordInput {
                                    state: Some(
                                        AiProviderSessionState::CleanupInProgress
                                            .as_str()
                                            .to_owned(),
                                    ),
                                    // An expired claim or park belonged to
                                    // that run; keep it as the last run so
                                    // the same run is never offered a fresh
                                    // rebind after deletion.
                                    last_run_id: Some(
                                        candidate.claimed_run_id.or(candidate.last_run_id),
                                    ),
                                    claimed_run_id: Some(None),
                                    claimed_attempt_id: Some(None),
                                    claimed_run_lease_generation: Some(None),
                                    claim_owner: Some(None),
                                    claim_expires_at: Some(None),
                                    cleanup_owner: Some(Some(worker_id.clone())),
                                    cleanup_generation: Some(generation),
                                    cleanup_retry_count: Some(
                                        candidate.cleanup_retry_count.checked_add(1).ok_or_else(
                                            || OrmPublicError::new(OrmErrorCode::Conflict),
                                        )?,
                                    ),
                                    cleanup_lease_expires_at: Some(Some(expiry.unix_timestamp())),
                                    cleanup_next_attempt_at: Some(None),
                                    cleanup_reason_code: Some(Some(
                                        candidate.cleanup_reason_code.unwrap_or_else(
                                            || match state {
                                                AiProviderSessionState::Claimed => {
                                                    "provider_session_claim_expired".to_owned()
                                                }
                                                AiProviderSessionState::ParkedWait => {
                                                    "provider_session_parked_wait_closed".to_owned()
                                                }
                                                AiProviderSessionState::CleanupInProgress => {
                                                    "provider_session_cleanup_lease_expired"
                                                        .to_owned()
                                                }
                                                _ => "provider_session_expired".to_owned(),
                                            },
                                        ),
                                    )),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        if let ConditionalUpdateOutcome::Updated(updated) = outcome {
                            let next_offset = from_fallback
                                .then(|| fallback_offset.saturating_add(fallback_remaining));
                            return Ok((Some(updated), next_offset));
                        }
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let next_offset = if fallback_rows < limit as usize {
                        0
                    } else {
                        fallback_offset.saturating_add(fallback_remaining)
                    };
                    Ok((None, Some(next_offset)))
                })
            })
            .await
            .map_err(map_transaction)?;
        let (record, next_offset) = record;
        if let (Some(next_offset), Ok(mut offset)) = (next_offset, self.parked_scan_offset.lock()) {
            *offset = next_offset;
        }
        record.as_ref().map(cleanup_claim_from_record).transpose()
    }

    pub(super) async fn open_for_cleanup_inner(
        &self,
        claim: &AiProviderSessionCleanupClaim,
        policy: &AiContentProtectionPolicy,
    ) -> Result<AiProviderSessionDeletionRequest, AiError> {
        let now = canonical_second(self.clock.now());
        let record = AiProviderSessionBindingRecord::find_by_id(&self.database, &claim.binding_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        validate_cleanup_claim(&record, claim, now).map_err(map_orm)?;
        let cursor = self.open_cursor(&record, policy).await?;
        Ok(AiProviderSessionDeletionRequest::new(claim.clone(), cursor))
    }

    pub(super) async fn complete_cleanup_inner(
        &self,
        claim: &AiProviderSessionCleanupClaim,
        proof: AiProviderSessionAbsenceProof,
    ) -> Result<(), AiError> {
        let now = canonical_second(self.clock.now());
        let observed_at = canonical_second(proof.observed_at());
        if proof.binding_id() != claim.binding_id
            || observed_at > now
            || observed_at < now - Duration::hours(1)
        {
            return Err(AiError::InvalidInput(
                "invalid provider-session absence proof".to_owned(),
            ));
        }
        let claim = claim.clone();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let record = tx
                        .find_by_id::<AiProviderSessionBindingRecord>(&claim.binding_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_cleanup_claim(&record, &claim, now)?;
                    if proof.cursor_fingerprint() != record.cursor_fingerprint {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let outcome = tx
                        .compare_and_swap::<AiProviderSessionBindingRecord>(
                            &record.id,
                            record.row_version,
                            AiProviderSessionBindingRecordWhereInput {
                                state: Some(StringFilter {
                                    eq: Some(
                                        AiProviderSessionState::CleanupInProgress
                                            .as_str()
                                            .to_owned(),
                                    ),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                            UpdateAiProviderSessionBindingRecordInput {
                                protected_cursor: Some(None),
                                state: Some(AiProviderSessionState::Deleted.as_str().to_owned()),
                                claimed_run_id: Some(None),
                                claimed_attempt_id: Some(None),
                                claimed_run_lease_generation: Some(None),
                                claim_owner: Some(None),
                                claim_expires_at: Some(None),
                                cleanup_owner: Some(None),
                                cleanup_lease_expires_at: Some(None),
                                cleanup_next_attempt_at: Some(None),
                                provider_absence_observed_at: Some(Some(
                                    observed_at.unix_timestamp(),
                                )),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    append_cleanup_completion_audit(tx, &record, observed_at).await
                })
            })
            .await
            .map_err(map_transaction)
    }

    pub(super) async fn schedule_cleanup_retry_inner(
        &self,
        claim: &AiProviderSessionCleanupClaim,
        delay: Duration,
        reason_code: &str,
    ) -> Result<(), AiError> {
        validate_reason_code(reason_code)?;
        if !delay.is_positive() || delay > self.limits.maximum_retry_delay() {
            return Err(AiError::InvalidInput(
                "invalid provider-session cleanup retry".to_owned(),
            ));
        }
        let now = canonical_second(self.clock.now());
        let claim = claim.clone();
        let reason_code = reason_code.to_owned();
        let maximum_retries = self.limits.maximum_retries();
        let maximum_delay = self.limits.maximum_retry_delay();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let record = tx
                        .find_by_id::<AiProviderSessionBindingRecord>(&claim.binding_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_cleanup_claim(&record, &claim, now)?;
                    let retry_count = record.cleanup_retry_count;
                    let exhausted = retry_count > i64::from(maximum_retries);
                    let retry_delay = delay
                        .max(Duration::minutes(1))
                        .saturating_mul(1_i32 << (retry_count - 1).clamp(0, 30) as u32)
                        .min(maximum_delay);
                    let next_attempt_at = if exhausted {
                        None
                    } else {
                        Some(
                            now.checked_add(retry_delay)
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?
                                .unix_timestamp(),
                        )
                    };
                    let outcome = tx
                        .compare_and_swap::<AiProviderSessionBindingRecord>(
                            &record.id,
                            record.row_version,
                            AiProviderSessionBindingRecordWhereInput::default(),
                            UpdateAiProviderSessionBindingRecordInput {
                                state: Some(
                                    if exhausted {
                                        AiProviderSessionState::CleanupExhausted
                                    } else {
                                        AiProviderSessionState::CleanupBackoff
                                    }
                                    .as_str()
                                    .to_owned(),
                                ),
                                cleanup_owner: Some(None),
                                cleanup_lease_expires_at: Some(None),
                                cleanup_retry_count: Some(retry_count),
                                cleanup_next_attempt_at: Some(next_attempt_at),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        append_audit(
                            tx,
                            if exhausted {
                                "ai.provider_session.cleanup_exhausted"
                            } else {
                                "ai.provider_session.cleanup_retry_scheduled"
                            },
                            record.id,
                            &reason_code,
                            record.last_run_id.unwrap_or(record.session_id),
                            now,
                        )
                        .await
                    } else {
                        Err(OrmPublicError::new(OrmErrorCode::Conflict))
                    }
                })
            })
            .await
            .map_err(map_transaction)
    }
}

/// Moves a binding whose durable state fails validation to the terminal
/// `cleanup_exhausted` state with an audited safe reason, so operators see
/// it with other bindings that need manual provider cleanup and the
/// cleanup scan never examines it again.
async fn quarantine_malformed_binding(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    candidate: &AiProviderSessionBindingRecord,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    const REASON: &str = "provider_session_state_invalid";
    let outcome = tx
        .compare_and_swap::<AiProviderSessionBindingRecord>(
            &candidate.id,
            candidate.row_version,
            AiProviderSessionBindingRecordWhereInput {
                state: Some(StringFilter {
                    eq: Some(candidate.state.clone()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            UpdateAiProviderSessionBindingRecordInput {
                state: Some(AiProviderSessionState::CleanupExhausted.as_str().to_owned()),
                last_run_id: Some(candidate.claimed_run_id.or(candidate.last_run_id)),
                claimed_run_id: Some(None),
                claimed_attempt_id: Some(None),
                claimed_run_lease_generation: Some(None),
                claim_owner: Some(None),
                claim_expires_at: Some(None),
                cleanup_owner: Some(None),
                cleanup_lease_expires_at: Some(None),
                cleanup_next_attempt_at: Some(None),
                cleanup_retry_count: Some(candidate.cleanup_retry_count.max(1)),
                cleanup_reason_code: Some(Some(REASON.to_owned())),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    append_audit(
        tx,
        "ai.provider_session.cleanup_quarantined",
        candidate.id,
        REASON,
        candidate
            .claimed_run_id
            .or(candidate.last_run_id)
            .unwrap_or(candidate.session_id),
        now,
    )
    .await
}

pub(super) fn cleanup_required_update(
    reason_code: String,
    last_run_id: Uuid,
) -> UpdateAiProviderSessionBindingRecordInput {
    UpdateAiProviderSessionBindingRecordInput {
        state: Some(AiProviderSessionState::CleanupRequired.as_str().to_owned()),
        last_run_id: Some(Some(last_run_id)),
        claimed_run_id: Some(None),
        claimed_attempt_id: Some(None),
        claimed_run_lease_generation: Some(None),
        claim_owner: Some(None),
        claim_expires_at: Some(None),
        cleanup_owner: Some(None),
        cleanup_lease_expires_at: Some(None),
        cleanup_next_attempt_at: Some(Some(0)),
        cleanup_reason_code: Some(Some(reason_code)),
        ..Default::default()
    }
}

pub(super) fn is_pre_dispatch_rebind_cleanup_reason(reason_code: &str) -> bool {
    matches!(
        reason_code,
        "provider_session_descriptor_changed"
            | "provider_session_transcript_changed"
            | "provider_session_expired"
    )
}
