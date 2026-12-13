//! Provider-session cleanup candidate scanning and fenced claim acquisition.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{Int64Filter, StringFilter};
use graphql_orm::graphql::orm::{
    ConditionalUpdateOutcome, PaginationConfig, TransactionError, TransactionMode,
};
use time::OffsetDateTime;

use super::super::audit::append_audit;
use super::super::parked_wait::{ParkedConfirmation, reconcile_parked_confirmation};
use super::super::record::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
    UpdateAiProviderSessionBindingRecordInput,
};
use super::super::service::OrmAiProviderSessionService;
use super::super::validation::{cleanup_claim_from_record, validate_binding_record};
use super::quarantine::quarantine_malformed_binding;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{
    canonical_second, is_linked_row_not_visible, missing_linked_row, recovery_filtering_excluded,
    validate_worker_id,
};
use crate::orm_support::map_transaction;
use crate::persistence::AiRunRecord;
use crate::{AiError, AiProviderSessionCleanupClaim, AiProviderSessionState, AiRunState};

impl OrmAiProviderSessionService {
    pub(in crate::orm_provider_session) async fn claim_cleanup_inner(
        &self,
        worker_id: &str,
    ) -> Result<Option<AiProviderSessionCleanupClaim>, AiError> {
        validate_worker_id(worker_id)?;
        let now = canonical_second(self.clock.now());
        let expiry = now
            .checked_add(self.limits.cleanup_lease_ttl())
            .ok_or(AiError::PersistenceFailed)?;
        let limit = i64::try_from(self.limits.maximum_candidate_scan())
            .map_err(|_| AiError::InvalidConfiguration("invalid cleanup limit".to_owned()))?;
        // Whether a row that was not found certainly does not exist. Decided
        // for the first missing row that matters, outside the transaction.
        let mut filtering_excluded = None;
        let record = loop {
            match crate::orm_support::heap_future(|| {
                self.claim_cleanup_once(
                    worker_id.to_owned(),
                    now,
                    expiry,
                    limit,
                    filtering_excluded,
                )
            })
            .await
            {
                Ok(record) => break record,
                Err(error)
                    if filtering_excluded.is_none()
                        && is_linked_row_not_visible(error.public_error()) =>
                {
                    filtering_excluded = Some(recovery_filtering_excluded(self.database()).await);
                }
                Err(error) => return Err(map_transaction(error)),
            }
        };
        record.as_ref().map(cleanup_claim_from_record).transpose()
    }

    /// Runs one bounded cleanup scan and claims the first ready binding.
    ///
    /// A parked binding whose run or wait was not found is ready only when
    /// `filtering_excluded`. Otherwise a policy may be hiding a live wait, and
    /// the binding is left until the wait or the binding itself expires.
    #[allow(
        clippy::result_large_err,
        reason = "the caller repeats the scan for one classified ORM failure"
    )]
    async fn claim_cleanup_once(
        &self,
        worker_id: String,
        now: OffsetDateTime,
        expiry: OffsetDateTime,
        limit: i64,
        filtering_excluded: Option<bool>,
    ) -> Result<Option<AiProviderSessionBindingRecord>, TransactionError> {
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
                    // bucket above by its bounded wait or binding expiry.
                    // This page reads the run of each row for parks closed
                    // before that rule existed. It is also what reaches a
                    // park behind a full bucket of parks that cannot be
                    // read. Its process-local offset spreads that work
                    // across calls.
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
                            .with_max_scanned_rows(
                                PaginationConfig::DEFAULT_MAX_SCANNED_ROWS.saturating_add(
                                    i64::try_from(fallback_offset).unwrap_or(i64::MAX),
                                ),
                            )
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        if rows.is_empty() && fallback_offset > 0 {
                            fallback_offset = 0;
                            continue;
                        }
                        break rows;
                    };
                    // Every row of the page, including those a bucket above
                    // already returned: they hold their place in it too.
                    let fallback_page = fallback.iter().map(|row| row.id).collect::<Vec<_>>();
                    candidates.extend(
                        fallback
                            .into_iter()
                            .filter(|row| seen.insert(row.id))
                            .map(|row| (row, true)),
                    );
                    // Rows that left the parked state or, by an update, moved
                    // to the end of the order. The others keep their place.
                    let mut moved = std::collections::BTreeSet::new();
                    let kept = |rows: &[uuid::Uuid], moved: &std::collections::BTreeSet<_>| {
                        rows.iter().filter(|id| !moved.contains(*id)).count()
                    };
                    for (candidate, from_fallback) in candidates {
                        // A malformed row is quarantined for operators and
                        // audited, so it cannot stop cleanup of every
                        // other binding or recur in later windows.
                        if validate_binding_record(&candidate).is_err() {
                            quarantine_malformed_binding(tx, &candidate, now).await?;
                            moved.insert(candidate.id);
                            continue;
                        }
                        let state = AiProviderSessionState::from_persisted(&candidate.state)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let mut link_missing = false;
                        if state == AiProviderSessionState::ParkedWait
                            && candidate.parked_confirmed_at.is_none()
                        {
                            match reconcile_parked_confirmation(tx, &candidate, now).await? {
                                ParkedConfirmation::Confirmed => {
                                    moved.insert(candidate.id);
                                    continue;
                                }
                                ParkedConfirmation::Refused => {}
                                ParkedConfirmation::LinkMissing => link_missing = true,
                            }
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
                                let claim_expired = candidate.parked_confirmed_at.is_none()
                                    && candidate
                                        .claim_expires_at
                                        .is_some_and(|value| value <= now.unix_timestamp());
                                if (run.is_none() || link_missing && claim_expired)
                                    && filtering_excluded.is_none()
                                {
                                    return Err(missing_linked_row(false));
                                }
                                let gone = filtering_excluded == Some(true);
                                let terminal = run.as_ref().map_or(gone, |run| {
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
                                    || claim_expired && (gone || !link_missing)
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
                            moved.insert(candidate.id);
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
                            // Go on at the row behind the claimed one.
                            let next_offset = from_fallback.then(|| {
                                let examined = fallback_page
                                    .iter()
                                    .position(|id| *id == candidate.id)
                                    .unwrap_or_default();
                                fallback_offset
                                    .saturating_add(kept(&fallback_page[..examined], &moved))
                            });
                            return Ok((Some(updated), next_offset));
                        }
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let next_offset = if fallback_page.len() < limit as usize {
                        0
                    } else {
                        fallback_offset.saturating_add(kept(&fallback_page, &moved))
                    };
                    Ok((None, Some(next_offset)))
                })
            })
            .await?;
        let (record, next_offset) = record;
        if let (Some(next_offset), Ok(mut offset)) = (next_offset, self.parked_scan_offset.lock()) {
            *offset = next_offset;
        }
        Ok(record)
    }
}
