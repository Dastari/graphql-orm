use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{IntFilter, StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionError, TransactionMode};
use time::OffsetDateTime;
use uuid::Uuid;

use super::service::OrmAiSubscriptionWaitService;
use super::support::waiter_exact_state;
use super::types::AiSubscriptionWaitClaim;
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{canonical_second, exact_state, retry_transaction};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiAuditEventRecord, AiRunRecord, AiSessionRecord, AiSubscriptionWaitAdoptionRecord,
    AiSubscriptionWaitAdoptionRecordWhereInput, AiSubscriptionWaiterRecord,
    AiSubscriptionWaiterRecordWhereInput, AiToolCallRecord, CreateAiAuditEventRecordInput,
    UpdateAiRunRecordInput, UpdateAiSubscriptionWaiterRecordInput,
};
use crate::{AiError, AiRunState, AiSubscriptionWaiterId};

const REPEAT_FAILURE_WARN_COOLDOWN_SECONDS: i64 = 60;
const MAXIMUM_TRACKED_FAILURE_STATES: usize = 1_024;
const FAILURE_KIND_CLAIM_FAILED: u8 = 1 << 0;
const FAILURE_KIND_QUARANTINE_FAILED: u8 = 1 << 1;
const FAILURE_KIND_OTHER: u8 = 1 << 2;

fn failure_kind_bit(audit_action: &'static str) -> u8 {
    match audit_action {
        "ai.subscription_wait.claim_candidate_failed" => FAILURE_KIND_CLAIM_FAILED,
        "ai.subscription_wait.claim_quarantine_failed" => FAILURE_KIND_QUARANTINE_FAILED,
        _ => FAILURE_KIND_OTHER,
    }
}

impl OrmAiSubscriptionWaitService {
    pub(super) fn failure_kind_changed(&self, waiter_id: Uuid, audit_action: &'static str) -> bool {
        let bit = failure_kind_bit(audit_action);
        let guard = self
            .failure_episode_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(&waiter_id)
            .is_some_and(|state| state.audited_kinds & bit == 0)
    }

    pub(super) fn record_failure_warning(
        &self,
        waiter_id: Uuid,
        now_unix: i64,
        audit_action: &'static str,
    ) {
        let bit = failure_kind_bit(audit_action);
        let mut guard = self
            .failure_episode_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(state) = guard.get_mut(&waiter_id) {
            state.last_warned_at = now_unix;
            state.audited_kinds |= bit;
            return;
        }
        if guard.len() >= MAXIMUM_TRACKED_FAILURE_STATES
            && let Some(oldest_id) = guard
                .iter()
                .min_by_key(|(_, state)| state.last_warned_at)
                .map(|(id, _)| *id)
        {
            guard.remove(&oldest_id);
        }
        guard.insert(
            waiter_id,
            WaiterFailureState {
                last_warned_at: now_unix,
                audited_kinds: bit,
            },
        );
    }

    pub(super) fn should_warn_repeat_failure(
        &self,
        waiter_id: Uuid,
        now_unix: i64,
        previous_rotation_stamp: Option<i64>,
        audit_action: &'static str,
    ) -> bool {
        let bit = failure_kind_bit(audit_action);
        let mut guard = self
            .failure_episode_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(state) = guard.get_mut(&waiter_id) {
            state.audited_kinds |= bit;
            if now_unix.saturating_sub(state.last_warned_at) >= REPEAT_FAILURE_WARN_COOLDOWN_SECONDS
            {
                state.last_warned_at = now_unix;
                return true;
            }
            return false;
        }
        let should_warn = previous_rotation_stamp.is_none_or(|previous| {
            now_unix.saturating_sub(previous) >= REPEAT_FAILURE_WARN_COOLDOWN_SECONDS
        });
        if guard.len() >= MAXIMUM_TRACKED_FAILURE_STATES
            && let Some(oldest_id) = guard
                .iter()
                .min_by_key(|(_, state)| state.last_warned_at)
                .map(|(id, _)| *id)
        {
            guard.remove(&oldest_id);
        }
        let anchor = if should_warn {
            now_unix
        } else {
            previous_rotation_stamp.unwrap_or(now_unix)
        };
        guard.insert(
            waiter_id,
            WaiterFailureState {
                last_warned_at: anchor,
                audited_kinds: bit,
            },
        );
        should_warn
    }

    pub(super) fn clear_failure_episode(&self, waiter_id: Uuid) {
        let mut guard = self
            .failure_episode_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(&waiter_id);
    }

    /// Claims one eligible waiter through its own short-lived worker fence.
    /// This never acquires a run, coordinator or provider lease.
    ///
    /// Each candidate is validated, quarantined, or claimed in its own
    /// state-machine transaction so a failing quarantine hook on one waiter
    /// rolls back atomically without aborting other candidates. All waiting
    /// and expired-claimed candidates share one unified ordering by
    /// `(updated_at, row_version, id)` (with freshly timed-out waiting rows
    /// prioritized once their `expires_at` elapses) so rotated waiters cannot
    /// be starved behind busy healthy queues and timeouts remain bounded.
    ///
    /// On an unowned `waiting` row, `claim_expires_at` stores the non-drifting
    /// rotation timestamp (`now`, never a live claim lease) and is cleared on
    /// claim, release, quarantine, adoption, or cancellation. A durable audit
    /// row (`ai.subscription_wait.claim_quarantine_failed` or
    /// `ai.subscription_wait.claim_candidate_failed`) is written when a waiter
    /// first transitions into the rotated failing state. Mid-episode
    /// failure-kind transitions are additionally audited on a best-effort,
    /// per-service-instance basis using an in-memory map capped at
    /// `MAXIMUM_TRACKED_FAILURE_STATES` (1,024 waiters), writing at most one
    /// durable audit row per distinct failure kind per episode on a given
    /// service instance (preventing unbounded audit growth if a waiter
    /// oscillates between failure kinds); kind transitions observed across
    /// separate worker processes, restarts, or after state eviction are not
    /// re-audited. Repeat failures of an already-audited kind rotate
    /// `row_version` without inserting additional audit rows and rate-limit
    /// `tracing::warn!` to at most once per
    /// `REPEAT_FAILURE_WARN_COOLDOWN_SECONDS` (60 s) per waiter. Per-pass
    /// failure-rotation work is bounded directly by
    /// `self.limits.maximum_candidate_scan()`. Successful claim-time quarantine
    /// records `ai.subscription_wait.claim_quarantined`.
    ///
    /// # Errors
    ///
    /// Returns an error for an unsafe worker ID, a closed recovery epoch, or
    /// when no candidate could be claimed and at least one candidate failed.
    pub async fn claim_next(
        &self,
        worker_id: impl Into<String>,
    ) -> Result<Option<AiSubscriptionWaitClaim>, AiError> {
        let worker_id = worker_id.into();
        crate::orm_runs::validate_worker_id(&worker_id)?;
        let now = canonical_second(self.clock.now());
        let claim_expires_at = now
            .checked_add(self.limits.claim_ttl)
            .ok_or(AiError::PersistenceFailed)?;
        let candidates = retry_transaction(self.limits.maximum_transaction_retries, || {
            self.load_claim_candidates(now)
        })
        .await
        .map_err(map_transaction)?;
        let mut last_error = None;
        for candidate in candidates {
            let attempt_state = Arc::new(Mutex::new(WaiterClaimAttemptState {
                observed_version: candidate.row_version,
                observed_state: candidate.state.clone(),
                attempted_quarantine: false,
            }));
            let mut failed = None;
            for retry in 0..=self.limits.maximum_transaction_retries {
                {
                    let mut state = attempt_state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state.attempted_quarantine = false;
                }
                match crate::orm_support::heap_future(|| {
                    self.claim_candidate_once(
                        worker_id.clone(),
                        candidate.id,
                        now,
                        claim_expires_at,
                        attempt_state.clone(),
                    )
                })
                .await
                {
                    Ok(Some(claim)) => {
                        self.clear_failure_episode(candidate.id);
                        return Ok(Some(claim));
                    }
                    Ok(None) => {
                        self.clear_failure_episode(candidate.id);
                        break;
                    }
                    Err(TransactionError::Retryable(_))
                        if retry < self.limits.maximum_transaction_retries =>
                    {
                        tokio::task::yield_now().await;
                    }
                    Err(error) => {
                        let mapped = map_transaction(error);
                        if matches!(mapped, AiError::RuntimeNotReady) {
                            return Err(AiError::RuntimeNotReady);
                        }
                        failed = Some(mapped);
                        break;
                    }
                }
            }
            if let Some(error) = failed {
                let (observed_version, observed_state, attempted_quarantine) = {
                    let state = attempt_state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    (
                        state.observed_version,
                        state.observed_state.clone(),
                        state.attempted_quarantine,
                    )
                };
                let (audit_action, reason_code, tracing_code) = if attempted_quarantine {
                    (
                        "ai.subscription_wait.claim_quarantine_failed",
                        "subscription_wait_quarantine_failed",
                        "subscription_wait_quarantine_failed",
                    )
                } else {
                    (
                        "ai.subscription_wait.claim_candidate_failed",
                        "subscription_wait_claim_failed",
                        "subscription_wait_claim_candidate_skipped",
                    )
                };
                let audit_on_kind_change = self.failure_kind_changed(candidate.id, audit_action);
                let record = FailedWaiterCandidate {
                    waiter_id: candidate.id,
                    run_id: candidate.run_id,
                    observed_version,
                    observed_state,
                    worker_id: worker_id.clone(),
                    now,
                    audit_action,
                    reason_code,
                    audit_on_kind_change,
                };
                match crate::orm_support::heap_future(|| {
                    self.record_candidate_failure_and_rotate(record)
                })
                .await
                {
                    Ok(CandidateFailureRecordOutcome::RecordedFailureTransition) => {
                        self.record_failure_warning(
                            candidate.id,
                            now.unix_timestamp(),
                            audit_action,
                        );
                        tracing::warn!(
                            waiter_id = %candidate.id,
                            run_id = %candidate.run_id,
                            code = tracing_code,
                            "AI subscription-wait claim candidate failed and was rotated"
                        );
                        last_error = Some(error);
                    }
                    Ok(CandidateFailureRecordOutcome::RotatedRepeatFailure {
                        previous_rotation_stamp,
                    }) => {
                        let log_warning = self.should_warn_repeat_failure(
                            candidate.id,
                            now.unix_timestamp(),
                            previous_rotation_stamp,
                            audit_action,
                        );
                        if log_warning {
                            tracing::warn!(
                                waiter_id = %candidate.id,
                                run_id = %candidate.run_id,
                                code = tracing_code,
                                "AI subscription-wait claim candidate failed repeatedly and was rotated"
                            );
                        } else {
                            tracing::debug!(
                                waiter_id = %candidate.id,
                                run_id = %candidate.run_id,
                                code = tracing_code,
                                "AI subscription-wait claim candidate failed repeatedly within warning cooldown"
                            );
                        }
                        last_error = Some(error);
                    }
                    Ok(CandidateFailureRecordOutcome::AlreadyProgressed) => {
                        self.clear_failure_episode(candidate.id);
                    }
                    Err(AiError::RuntimeNotReady) => return Err(AiError::RuntimeNotReady),
                    Err(record_error) => {
                        tracing::warn!(
                            waiter_id = %candidate.id,
                            run_id = %candidate.run_id,
                            code = "subscription_wait_claim_progress_stamp_failed",
                            "AI subscription-wait claim failure could not be recorded"
                        );
                        last_error = Some(record_error);
                    }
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
        reason = "candidate loading preserves the original ORM failure for retry classification"
    )]
    async fn load_claim_candidates(
        &self,
        now: OffsetDateTime,
    ) -> Result<Vec<AiSubscriptionWaiterRecord>, TransactionError> {
        let maximum_scan = self.limits.maximum_candidate_scan;
        let now_unix = now.unix_timestamp();
        self.custody_database()
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let maximum = i64::try_from(maximum_scan)
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let mut candidates = Vec::new();
                    let mut filters = vec![
                        // Unrotated waiting rows (`claim_expires_at IS NULL`).
                        AiSubscriptionWaiterRecordWhereInput {
                            state: Some(StringFilter {
                                eq: Some("waiting".to_owned()),
                                ..Default::default()
                            }),
                            claim_expires_at: Some(IntFilter {
                                is_null: Some(true),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                        // Previously rotated waiting rows (`claim_expires_at` holds the
                        // non-drifting rotation stamp) are always sampled alongside
                        // unrotated rows so busy queues cannot starve retries.
                        AiSubscriptionWaiterRecordWhereInput {
                            state: Some(StringFilter {
                                eq: Some("waiting".to_owned()),
                                ..Default::default()
                            }),
                            claim_expires_at: Some(IntFilter {
                                is_null: Some(false),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                    ];
                    if let Ok(now_i32) = i32::try_from(now_unix) {
                        // Timed-out waiting rows (uses idx_graphql_orm_ai_subscription_waiters_expiry)
                        // so timeouts cannot be starved behind non-expired waiters.
                        filters.push(AiSubscriptionWaiterRecordWhereInput {
                            state: Some(StringFilter {
                                eq: Some("waiting".to_owned()),
                                ..Default::default()
                            }),
                            expires_at: Some(IntFilter {
                                lte: Some(now_i32),
                                ..Default::default()
                            }),
                            ..Default::default()
                        });
                        filters.push(AiSubscriptionWaiterRecordWhereInput {
                            state: Some(StringFilter {
                                eq: Some("claimed".to_owned()),
                                ..Default::default()
                            }),
                            claim_expires_at: Some(IntFilter {
                                is_null: Some(true),
                                ..Default::default()
                            }),
                            ..Default::default()
                        });
                        filters.push(AiSubscriptionWaiterRecordWhereInput {
                            state: Some(StringFilter {
                                eq: Some("claimed".to_owned()),
                                ..Default::default()
                            }),
                            claim_expires_at: Some(IntFilter {
                                lte: Some(now_i32),
                                ..Default::default()
                            }),
                            ..Default::default()
                        });
                    } else {
                        filters.push(AiSubscriptionWaiterRecordWhereInput {
                            state: Some(StringFilter {
                                eq: Some("claimed".to_owned()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        });
                    }
                    for filter in filters {
                        let mut rows = tx
                            .query::<AiSubscriptionWaiterRecord>()
                            .filter(filter)
                            .default_order()
                            .internal_limit(maximum)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        candidates.append(&mut rows);
                    }
                    candidates.retain(|waiter| {
                        waiter.state == "waiting"
                            || (waiter.state == "claimed"
                                && !waiter
                                    .claim_expires_at
                                    .is_some_and(|expires| expires > now_unix))
                    });
                    let mut seen = BTreeSet::new();
                    candidates.retain(|waiter| seen.insert(waiter.id));
                    candidates.sort_by_key(|waiter| candidate_sort_key(waiter, now_unix));
                    candidates.truncate(maximum_scan);
                    Ok(candidates)
                })
            })
            .await
    }

    #[allow(
        clippy::result_large_err,
        reason = "per-candidate claiming preserves the original ORM failure for retry classification"
    )]
    async fn claim_candidate_once(
        &self,
        worker_id: String,
        waiter_id: Uuid,
        now: OffsetDateTime,
        claim_expires_at: OffsetDateTime,
        attempt_state: Arc<Mutex<WaiterClaimAttemptState>>,
    ) -> Result<Option<AiSubscriptionWaitClaim>, TransactionError> {
        let now_unix = now.unix_timestamp();
        self.custody_database()
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let Some(waiter) = tx
                        .find_by_id::<AiSubscriptionWaiterRecord>(&waiter_id)
                        .await
                        .map_err(OrmPublicError::from)?
                    else {
                        return Ok(None);
                    };
                    if !matches!(waiter.state.as_str(), "waiting" | "claimed") {
                        return Ok(None);
                    }
                    if waiter.state == "claimed"
                        && waiter
                            .claim_expires_at
                            .is_some_and(|expires| expires > now_unix)
                    {
                        return Ok(None);
                    }
                    {
                        let mut state = attempt_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        state.observed_version = waiter.row_version;
                        state.observed_state = waiter.state.clone();
                        state.attempted_quarantine = false;
                    }
                    if waiter.events_examined < 0
                        || waiter.maximum_events <= 0
                        || waiter.events_examined > waiter.maximum_events
                        || waiter.claim_generation < 0
                        || waiter.claim_generation == i64::MAX
                        || waiter.protected_request.is_none()
                        || waiter.protected_cursor.is_none()
                    {
                        attempt_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .attempted_quarantine = true;
                        crate::orm_support::heap_future(|| {
                            quarantine_waiter_candidate(tx, &waiter, None, &worker_id, now_unix)
                        })
                        .await?;
                        return Ok(None);
                    }
                    let Some(run) = tx
                        .find_by_id::<AiRunRecord>(&waiter.run_id)
                        .await
                        .map_err(OrmPublicError::from)?
                    else {
                        attempt_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .attempted_quarantine = true;
                        crate::orm_support::heap_future(|| {
                            quarantine_waiter_candidate(tx, &waiter, None, &worker_id, now_unix)
                        })
                        .await?;
                        return Ok(None);
                    };
                    let Some(session) = tx
                        .find_by_id::<AiSessionRecord>(&waiter.session_id)
                        .await
                        .map_err(OrmPublicError::from)?
                    else {
                        attempt_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .attempted_quarantine = true;
                        crate::orm_support::heap_future(|| {
                            quarantine_waiter_candidate(
                                tx,
                                &waiter,
                                Some(&run),
                                &worker_id,
                                now_unix,
                            )
                        })
                        .await?;
                        return Ok(None);
                    };
                    let Some(call) = tx
                        .find_by_id::<AiToolCallRecord>(&waiter.tool_call_id)
                        .await
                        .map_err(OrmPublicError::from)?
                    else {
                        attempt_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .attempted_quarantine = true;
                        crate::orm_support::heap_future(|| {
                            quarantine_waiter_candidate(
                                tx,
                                &waiter,
                                Some(&run),
                                &worker_id,
                                now_unix,
                            )
                        })
                        .await?;
                        return Ok(None);
                    };
                    let adoptions = tx
                        .query::<AiSubscriptionWaitAdoptionRecord>()
                        .filter(AiSubscriptionWaitAdoptionRecordWhereInput {
                            waiter_id: Some(UuidFilter {
                                eq: Some(waiter.id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if run.session_id != waiter.session_id
                        || run.state != AiRunState::WaitingSubscription.as_str()
                        || run.attempt_id.is_some()
                        || run.lease_owner.is_some()
                        || run.lease_expires_at.is_some()
                        || run.latest_checkpoint_id != Some(waiter.parked_checkpoint_id)
                        || session.id != waiter.session_id
                        || session.state != "active"
                        || session.deleted_at.is_some()
                        || session.owner_principal_kind != waiter.owner_principal_kind
                        || session.owner_subject != waiter.owner_subject
                        || call.run_id != waiter.run_id
                        || call.state != "waiting_subscription"
                        || call.completed_at.is_some()
                        || !adoptions.is_empty()
                    {
                        attempt_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .attempted_quarantine = true;
                        crate::orm_support::heap_future(|| {
                            quarantine_waiter_candidate(
                                tx,
                                &waiter,
                                Some(&run),
                                &worker_id,
                                now_unix,
                            )
                        })
                        .await?;
                        return Ok(None);
                    }
                    let generation = waiter
                        .claim_generation
                        .checked_add(1)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let updated = tx
                        .compare_and_swap::<AiSubscriptionWaiterRecord>(
                            &waiter.id,
                            waiter.row_version,
                            waiter_exact_state(&waiter.state),
                            UpdateAiSubscriptionWaiterRecordInput {
                                state: Some("claimed".to_owned()),
                                claim_owner: Some(Some(worker_id.clone())),
                                claim_generation: Some(generation),
                                claim_expires_at: Some(Some(claim_expires_at.unix_timestamp())),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if let ConditionalUpdateOutcome::Updated(updated) = updated {
                        return Ok(Some(AiSubscriptionWaitClaim {
                            waiter_id: AiSubscriptionWaiterId(updated.id),
                            run_id: crate::AiRunId(updated.run_id),
                            claim_generation: updated.claim_generation,
                            claim_expires_at,
                            row_version: updated.row_version,
                            worker_id,
                        }));
                    }
                    Ok(None)
                })
            })
            .await
    }

    /// Rotates a failed candidate behind peers by bumping its `row_version` and
    /// `updated_at` and stamping `claim_expires_at` to `now` on the unowned
    /// `waiting` row (never a live claim lease). Writes a durable audit row on
    /// the first transition into the rotated failing state or when
    /// `failed.audit_on_kind_change` signals a best-effort, per-instance
    /// mid-episode failure-kind change (capped to at most one audit row per
    /// distinct failure kind per episode on a given service instance; kind
    /// changes across separate worker processes, restarts, or after in-memory
    /// state eviction are not re-audited). Repeat failures of an
    /// already-audited kind avoid inserting additional audit rows.
    async fn record_candidate_failure_and_rotate(
        &self,
        failed: FailedWaiterCandidate,
    ) -> Result<CandidateFailureRecordOutcome, AiError> {
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let failed = failed.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                        let Some(current) = tx
                            .find_by_id::<AiSubscriptionWaiterRecord>(&failed.waiter_id)
                            .await
                            .map_err(OrmPublicError::from)?
                        else {
                            return Ok(CandidateFailureRecordOutcome::AlreadyProgressed);
                        };
                        let now_unix = failed.now.unix_timestamp();
                        if current.row_version != failed.observed_version
                            || current.state != failed.observed_state
                            || (current.state == "claimed"
                                && current
                                    .claim_expires_at
                                    .is_some_and(|expires| expires > now_unix))
                        {
                            return Ok(CandidateFailureRecordOutcome::AlreadyProgressed);
                        }
                        let previous_rotation_stamp = (current.state == "waiting")
                            .then_some(current.claim_expires_at)
                            .flatten();
                        let should_audit =
                            previous_rotation_stamp.is_none() || failed.audit_on_kind_change;
                        let updated = tx
                            .compare_and_swap::<AiSubscriptionWaiterRecord>(
                                &failed.waiter_id,
                                failed.observed_version,
                                waiter_exact_state(&failed.observed_state),
                                UpdateAiSubscriptionWaiterRecordInput {
                                    state: Some("waiting".to_owned()),
                                    claim_owner: Some(None),
                                    claim_expires_at: Some(Some(now_unix)),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                            return Ok(CandidateFailureRecordOutcome::AlreadyProgressed);
                        }
                        if should_audit {
                            tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                                actor_principal_kind: "ai_worker".to_owned(),
                                actor_subject: failed.worker_id,
                                action: failed.audit_action.to_owned(),
                                resource_kind: "ai_subscription_waiter".to_owned(),
                                resource_reference: failed.waiter_id.to_string(),
                                outcome: "failed".to_owned(),
                                reason_code: failed.reason_code.to_owned(),
                                correlation_id: failed.run_id.to_string(),
                                causation_id: Some(failed.waiter_id.to_string()),
                                policy_version: None,
                            })
                            .await
                            .map_err(OrmPublicError::from)?;
                            return Ok(CandidateFailureRecordOutcome::RecordedFailureTransition);
                        }
                        Ok(CandidateFailureRecordOutcome::RotatedRepeatFailure {
                            previous_rotation_stamp,
                        })
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }
}

struct WaiterClaimAttemptState {
    observed_version: i64,
    observed_state: String,
    attempted_quarantine: bool,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct WaiterFailureState {
    pub(super) last_warned_at: i64,
    audited_kinds: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CandidateFailureRecordOutcome {
    AlreadyProgressed,
    RecordedFailureTransition,
    RotatedRepeatFailure {
        previous_rotation_stamp: Option<i64>,
    },
}

/// Single unified ordering key across unrotated waiting, expired claimed, and
/// rotated waiting candidates.
///
/// Freshly timed-out waiting rows (`expires_at <= now_unix` whose rotation
/// stamp predates `expires_at`) sort first so timeout processing is never
/// starved; if such a row fails after `expires_at`, its rotation stamp moves
/// to `now_unix >= expires_at` so it yields back into fair rotation.
/// Otherwise all rows share one `(updated_at, row_version, rotated_tiebreak,
/// id)` order so rotated waiters advance ahead of busier peers as `updated_at`
/// or `row_version` progresses.
fn candidate_sort_key(
    waiter: &AiSubscriptionWaiterRecord,
    now_unix: i64,
) -> (bool, i64, i64, u8, Uuid) {
    let overdue_for_timeout = waiter.state == "waiting"
        && waiter.expires_at <= now_unix
        && waiter
            .claim_expires_at
            .is_none_or(|stamp| stamp < waiter.expires_at);
    let rotated_tiebreak = u8::from(waiter.state == "waiting" && waiter.claim_expires_at.is_some());
    (
        !overdue_for_timeout,
        waiter.updated_at,
        waiter.row_version,
        rotated_tiebreak,
        waiter.id,
    )
}

#[derive(Clone)]
struct FailedWaiterCandidate {
    waiter_id: Uuid,
    run_id: Uuid,
    observed_version: i64,
    observed_state: String,
    worker_id: String,
    now: OffsetDateTime,
    audit_action: &'static str,
    reason_code: &'static str,
    audit_on_kind_change: bool,
}

async fn quarantine_waiter_candidate(
    tx: &mut graphql_orm::graphql::orm::MutationContext<'_, AiOrmBackend>,
    waiter: &AiSubscriptionWaiterRecord,
    run: Option<&AiRunRecord>,
    worker_id: &str,
    now: i64,
) -> Result<(), OrmPublicError> {
    let waiter_state = if run.is_some_and(|run| {
        AiRunState::from_persisted(&run.state).is_some_and(AiRunState::is_terminal)
    }) {
        "cancelled"
    } else {
        "recovery_required"
    };
    if !matches!(
        tx.compare_and_swap::<AiSubscriptionWaiterRecord>(
            &waiter.id,
            waiter.row_version,
            waiter_exact_state(&waiter.state),
            UpdateAiSubscriptionWaiterRecordInput {
                state: Some(waiter_state.to_owned()),
                claim_owner: Some(None),
                claim_expires_at: Some(None),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?,
        ConditionalUpdateOutcome::Updated(_)
    ) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    if let Some(run) = run
        && run.state == AiRunState::WaitingSubscription.as_str()
    {
        if !matches!(
            tx.compare_and_swap::<AiRunRecord>(
                &run.id,
                run.row_version,
                exact_state(&run.state),
                UpdateAiRunRecordInput {
                    state: Some(AiRunState::RecoveryRequired.as_str().to_owned()),
                    next_attempt_at: Some(None),
                    error_code: Some(Some("subscription_wait_graph_invalid".to_owned())),
                    ..Default::default()
                },
            )
            .await
            .map_err(OrmPublicError::from)?,
            ConditionalUpdateOutcome::Updated(_)
        ) {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        // Reconcile per-principal triage state when the owning session row is
        // present so a deferred `PendingTurnEnd` settle or settled marker never
        // stays stuck behind a quarantined subscription-wait run.
        if let Some(session) = tx
            .find_by_id::<AiSessionRecord>(&run.session_id)
            .await
            .map_err(OrmPublicError::from)?
        {
            crate::orm_support::heap_future(|| {
                crate::orm_session_triage::on_run_terminal(
                    tx,
                    &session,
                    run.id,
                    AiRunState::RecoveryRequired,
                    now,
                )
            })
            .await?;
        }
    }
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "ai_worker".to_owned(),
        actor_subject: worker_id.to_owned(),
        action: "ai.subscription_wait.claim_quarantined".to_owned(),
        resource_kind: "ai_subscription_waiter".to_owned(),
        resource_reference: waiter.id.to_string(),
        outcome: waiter_state.to_owned(),
        reason_code: "subscription_wait_graph_invalid".to_owned(),
        correlation_id: waiter.run_id.to_string(),
        causation_id: Some(waiter.id.to_string()),
        policy_version: None,
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(())
}
