//! Expired-lease recovery passes and transitions.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{Int64Filter, StringFilter};
use graphql_orm::graphql::orm::{
    ConditionalUpdateOutcome, MutationContext, OrderDirection, TransactionError, TransactionMode,
};
use time::OffsetDateTime;
use uuid::Uuid;

use super::classification::{ExpiredLeaseTransition, classify_expired_lease};
use super::filtering::{
    is_linked_row_not_visible, is_recovery_state_invalid, missing_linked_row,
    recovery_state_invalid,
};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::approval_handoff::{
    LapsedApprovalClaim, holds_unused_approval_claim, release_lapsed_approval_claim,
};
use crate::orm_runs::events::terminal_event_session;
use crate::orm_runs::{
    AiRunRecoveryReport, AiRunServiceLimits, MissingToolStepPolicy, OrmAiRunService,
    append_attempt_outcome, append_terminal_run_event_with_step_policy, canonical_second,
    close_open_tool_calls_of_run, close_run_dependents, exact_state, lease_from_record,
    recovery_filtering_excluded, retry_transaction, stamp_run_recovery_progress,
};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiAuditEventRecord, AiRunRecord, AiRunRecordOrderByInput, AiRunRecordWhereInput,
    CreateAiAuditEventRecordInput, UpdateAiRunRecordInput,
};
use crate::run_state::{
    APPROVAL_CLAIM_RETRY_EXHAUSTED_CODE, CHECKPOINT_ADOPTION_RETRY_EXHAUSTED_CODE,
};
use crate::{AiError, AiOrmBackend, AiRunState, AiRunTerminalEvent};

impl OrmAiRunService {
    /// Reconciles a bounded window of expired active leases.
    ///
    /// A `Leased` claim is known not to have started provider orchestration and
    /// can be requeued. A `Running` attempt with an exact same-transaction
    /// protected-output checkpoint is safely finalized. An exact completed
    /// read-only tool-batch checkpoint can be requeued for protected adoption;
    /// it remains unusable until current-principal revalidation and is consumed
    /// before the next provider call. When the adopting attempt also loses its
    /// lease before consuming that checkpoint, the checkpoint is validated
    /// against the attempt that wrote it and the run is requeued for adoption
    /// again, bounded by the run retry ceiling. The unconsumed outcome of a
    /// durable subscription wait is requeued in the same way and with the same
    /// limit. A run whose worker claimed its approval and did not use it goes
    /// back to `WaitingApproval`, and the approval can be claimed again, also
    /// within that limit. Live `WaitingApproval` runs are
    /// excluded because the bounded approval-wait reconciler owns their current
    /// policy, decision, and cutoff handling without heartbeating the human
    /// wait. Every other running or waiting state becomes `RecoveryRequired`;
    /// it is never silently replayed.
    ///
    /// The scan selects only expired rows, oldest first, so live leases cannot
    /// hide expired ones. Each candidate is reconciled in its own bounded
    /// serialization-retried transaction. A row whose lease or checkpoint
    /// state is malformed is closed as `RecoveryRequired` with
    /// `lease_recovery_state_invalid` and counted in
    /// [`AiRunRecoveryReport::quarantined`]; a row whose transaction still
    /// fails is left unchanged for the next pass and counted in
    /// [`AiRunRecoveryReport::skipped`]. Neither stops the pass. A run with a
    /// linked row that cannot be read, and may be hidden, is skipped too: the
    /// pass counts as a retry, at most once in 15 minutes, and after the last
    /// retry the run closes as `checkpoint_adoption_retry_exhausted`. A run
    /// whose session cannot be read stays open. The pass then
    /// settles expired unresolved budget reservations whose attempt no longer
    /// holds a live lease (see
    /// [`AiRunRecoveryReport::budget_reservations_settled`]).
    ///
    /// # Errors
    ///
    /// Returns [`AiError::RuntimeNotReady`] while the runtime recovery epoch is
    /// closed, and an error when the candidate scan itself fails.
    pub async fn recover_expired_leases(&self) -> Result<AiRunRecoveryReport, AiError> {
        let now = canonical_second(self.clock.now());
        let limits = self.limits;
        let cutoff = now
            .checked_sub(limits.lease_recovery_grace)
            .ok_or_else(|| {
                AiError::InvalidConfiguration("lease recovery time overflow".to_owned())
            })?
            .unix_timestamp();
        let scan = limits.maximum_candidate_scan;
        let mut report = AiRunRecoveryReport::default();
        // The first progress-stamp failure other than a stale-row miss. The
        // pass finishes its other work, then fails with it: a row that cannot
        // be stamped would otherwise hold the head of every later page.
        let mut stamp_failure: Option<TransactionError> = None;
        // Decided once per pass: whether any read of this pass can have been
        // filtered. Absence and incompleteness quarantine only when it cannot.
        let filtering_excluded = recovery_filtering_excluded(&self.database).await;
        // Two bounded pages: active rows with no expiry (malformed, so they
        // are quarantined rather than skipped forever) and expired rows, each
        // least recently examined first. A row is recovered, quarantined for
        // a durable defect of its own state, or left unchanged after an
        // operational failure with a fenced progress stamp that moves it
        // behind the rest, so no row can hold the head of the window across
        // passes or restarts.
        for missing_expiry in [true, false] {
            let candidates = retry_transaction(limits.maximum_transaction_retries, || {
                self.database
                    .transaction(TransactionMode::Default, move |tx| {
                        Box::pin(async move {
                            crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                            let filter = AiRunRecordWhereInput {
                                state: Some(expired_lease_states()),
                                lease_expires_at: Some(if missing_expiry {
                                    Int64Filter {
                                        is_null: Some(true),
                                        ..Default::default()
                                    }
                                } else {
                                    Int64Filter {
                                        lte: Some(cutoff),
                                        ..Default::default()
                                    }
                                }),
                                ..Default::default()
                            };
                            let rows = tx
                                .query::<AiRunRecord>()
                                .filter(filter)
                                .order_by(AiRunRecordOrderByInput {
                                    recovery_examined_at: Some(OrderDirection::Asc),
                                    ..Default::default()
                                })
                                .internal_limit(scan as i64)
                                .fetch_all()
                                .await
                                .map_err(OrmPublicError::from)?;
                            Ok(rows
                                .into_iter()
                                .map(|run| (run.id, run.row_version, run.state))
                                .collect::<Vec<_>>())
                        })
                    })
            })
            .await
            .map_err(map_transaction)?;
            for (run_id, observed_version, observed_state) in candidates {
                let outcome = retry_transaction(limits.maximum_transaction_retries, || {
                    self.database
                        .transaction(TransactionMode::StateMachine, move |tx| {
                            Box::pin(async move {
                                recover_expired_run(
                                    tx,
                                    run_id,
                                    now,
                                    cutoff,
                                    limits,
                                    filtering_excluded,
                                )
                                .await
                            })
                        })
                })
                .await;
                match outcome {
                    Ok(ExpiredLeaseRecovery::Unchanged) => {}
                    Ok(ExpiredLeaseRecovery::Quarantined) => {
                        report.quarantined = report.quarantined.saturating_add(1);
                    }
                    Ok(ExpiredLeaseRecovery::ApprovalReleased) => {
                        report.requeued = report.requeued.saturating_add(1);
                    }
                    Ok(ExpiredLeaseRecovery::Recovered(state, code)) => {
                        let counter = match (state, code) {
                            (AiRunState::Completed, _) => &mut report.completed,
                            (AiRunState::Failed, _) => &mut report.failed,
                            (AiRunState::RetryScheduled, "checkpoint_adoption_ready") => {
                                &mut report.checkpoint_requeued
                            }
                            (AiRunState::RetryScheduled, _) => &mut report.requeued,
                            _ => &mut report.recovery_required,
                        };
                        *counter = counter.saturating_add(1);
                    }
                    Err(error)
                        if crate::orm_runtime_recovery::is_epoch_not_live(error.public_error()) =>
                    {
                        return Err(AiError::RuntimeNotReady);
                    }
                    // An operational failure (a host policy refusal, a
                    // refused read, a database error after the bounded
                    // serialization retries). The run stays exactly as it
                    // was; a fenced stamp moves it behind the rest of the
                    // scan so it cannot starve the rows behind it. A linked
                    // row that could not be read also counts as a retry.
                    Err(error) => {
                        report.skipped = report.skipped.saturating_add(1);
                        let observed_state = observed_state.clone();
                        let unreadable = is_linked_row_not_visible(error.public_error());
                        let stamped = retry_transaction(limits.maximum_transaction_retries, || {
                            let observed_state = observed_state.clone();
                            self.database
                                .transaction(TransactionMode::StateMachine, move |tx| {
                                    Box::pin(async move {
                                        if unreadable
                                            && count_unreadable_run(
                                                tx,
                                                run_id,
                                                observed_version,
                                                &observed_state,
                                                now.unix_timestamp(),
                                                limits,
                                            )
                                            .await?
                                        {
                                            return Ok(true);
                                        }
                                        stamp_run_recovery_progress(
                                            tx,
                                            run_id,
                                            observed_version,
                                            &observed_state,
                                            now.unix_timestamp(),
                                        )
                                        .await?;
                                        Ok(false)
                                    })
                                })
                        })
                        .await;
                        match stamped {
                            // At most once per pace and run, and the same for
                            // a hidden row and a missing one.
                            Ok(true) => tracing::warn!(
                                run_id = %run_id,
                                "AI run recovery could not read a row that the run is linked to"
                            ),
                            Ok(false) => {}
                            Err(error) => {
                                stamp_failure.get_or_insert(error);
                            }
                        }
                    }
                }
            }
        }
        self.settle_stranded_budget_reservations(now, &mut report, &mut stamp_failure)
            .await?;
        if let Some(error) = stamp_failure {
            return Err(map_transaction(error));
        }
        Ok(report)
    }
}

/// How long recovery waits before it counts another examination of a run whose
/// linked rows it cannot read.
///
/// Recovery may run every few seconds, and a row that is hidden for a moment
/// must not use up the retries of its run.
const UNREADABLE_ROW_PACE: time::Duration = time::Duration::minutes(15);

/// Outcome of reconciling one expired-lease candidate in its own transaction.
enum ExpiredLeaseRecovery {
    /// The row changed or renewed after the scan; nothing was written.
    Unchanged,
    /// A claimed approval was not used, and its run waits for a claim again.
    ApprovalReleased,
    /// The row moved to the transition's state.
    Recovered(AiRunState, &'static str),
    /// The row's durable lease or checkpoint state was malformed and it was
    /// closed as `RecoveryRequired`.
    Quarantined,
}

/// Counts one examination of a run that recovery could not decide because a
/// linked row was not found and may be hidden.
///
/// Only the run itself is written, with the fencing of
/// [`stamp_run_recovery_progress`]: one retry, up to the limit, and the time of
/// the next examination that counts. The lease stays expired, so nothing can
/// run. Returns `false` without a write when the run changed since the scan or
/// an examination was already counted within [`UNREADABLE_ROW_PACE`].
async fn count_unreadable_run(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run_id: Uuid,
    observed_version: i64,
    observed_state: &str,
    now: i64,
    limits: AiRunServiceLimits,
) -> Result<bool, OrmPublicError> {
    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
    let Some(current) = tx
        .find_by_id::<AiRunRecord>(&run_id)
        .await
        .map_err(OrmPublicError::from)?
    else {
        return Ok(false);
    };
    if current.row_version != observed_version
        || current.state != observed_state
        || !unreadable_examination_is_due(&current, now)
    {
        return Ok(false);
    }
    let outcome = tx
        .compare_and_swap::<AiRunRecord>(
            &run_id,
            observed_version,
            exact_state(observed_state),
            UpdateAiRunRecordInput {
                retry_count: (current.retry_count < i64::from(limits.maximum_run_retries))
                    .then_some(current.retry_count.saturating_add(1)),
                next_attempt_at: Some(Some(
                    now.saturating_add(UNREADABLE_ROW_PACE.whole_seconds()),
                )),
                recovery_examined_at: Some(now.max(current.recovery_examined_at.saturating_add(1))),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    Ok(matches!(outcome, ConditionalUpdateOutcome::Updated(_)))
}

/// Whether an examination of `run` that could not read a linked row counts now.
/// An active run has no other use for `next_attempt_at`.
fn unreadable_examination_is_due(run: &AiRunRecord, now: i64) -> bool {
    run.next_attempt_at.is_none_or(|at| at <= now)
}

/// Reconciles one scanned expired-lease candidate.
///
/// Malformed linked state cannot abort the whole pass: the row is closed as
/// `RecoveryRequired` with `lease_recovery_state_invalid`, which is never
/// replayed, and the caller continues with the next candidate.
async fn recover_expired_run(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run_id: Uuid,
    now: OffsetDateTime,
    cutoff: i64,
    limits: AiRunServiceLimits,
    filtering_excluded: bool,
) -> Result<ExpiredLeaseRecovery, OrmPublicError> {
    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
    let Some(current) = tx
        .find_by_id::<AiRunRecord>(&run_id)
        .await
        .map_err(OrmPublicError::from)?
    else {
        return Ok(ExpiredLeaseRecovery::Unchanged);
    };
    if !EXPIRED_LEASE_RECOVERY_STATES
        .iter()
        .any(|state| state.as_str() == current.state)
        || current
            .lease_expires_at
            .is_some_and(|expires_at| expires_at > cutoff)
    {
        return Ok(ExpiredLeaseRecovery::Unchanged);
    }
    let lease = current
        .lease_expires_at
        .ok_or_else(recovery_state_invalid)
        .and_then(|_| lease_from_record(&current).map_err(|_| recovery_state_invalid()));
    let classified = match &lease {
        Ok(lease) if holds_unused_approval_claim(&current) => {
            match crate::orm_support::heap_future(|| {
                release_lapsed_approval_claim(
                    tx,
                    &current,
                    lease,
                    now,
                    limits.maximum_run_retries,
                    filtering_excluded,
                )
            })
            .await
            {
                Ok(LapsedApprovalClaim::Released) => {
                    return Ok(ExpiredLeaseRecovery::ApprovalReleased);
                }
                // Nothing of the approved action started.
                Ok(LapsedApprovalClaim::RetriesExhausted) => Ok(ExpiredLeaseTransition {
                    next_state: AiRunState::Failed,
                    outcome_code: APPROVAL_CLAIM_RETRY_EXHAUSTED_CODE,
                    next_retry_count: current.retry_count,
                    next_attempt_at: None,
                    provider_response_id: None,
                }),
                Err(error) => Err(error),
            }
        }
        Ok(lease) => {
            classify_expired_lease(tx, &current, lease, now, limits, filtering_excluded).await
        }
        Err(error) => Err(error.clone()),
    };
    // A run whose linked rows stay unreadable ends when its retries are used
    // up. What it did is unknown then, so it is never continued.
    let retries_exhausted = current.retry_count >= i64::from(limits.maximum_run_retries)
        && unreadable_examination_is_due(&current, now.unix_timestamp());
    let classified = match classified {
        Err(error) if retries_exhausted && is_linked_row_not_visible(&error) => {
            Ok(ExpiredLeaseTransition {
                next_state: AiRunState::RecoveryRequired,
                outcome_code: CHECKPOINT_ADOPTION_RETRY_EXHAUSTED_CODE,
                next_retry_count: current.retry_count,
                next_attempt_at: None,
                provider_response_id: None,
            })
        }
        classified => classified,
    };
    let step_policy = if retries_exhausted && !filtering_excluded {
        MissingToolStepPolicy::SkipAndAudit {
            actor_principal_kind: "system",
            actor_subject: "run-lease-recovery",
            action: "ai.run.recovery_step_missing",
            reason_code: "recovery_tool_step_missing",
        }
    } else {
        MissingToolStepPolicy::from_filtering_excluded(filtering_excluded)
    };
    // Only an explicitly identified durable failure of the run's own stored
    // state quarantines it: a malformed lease, checkpoint, reservation, call,
    // step or approval linkage found by classification, or terminal-event
    // linkage (a missing or inconsistent session, an unreadable principal
    // reference) that the terminal event would refuse. Every other error (a
    // host policy refusal, a refused read, a database error) returns to the
    // caller, which leaves the run untouched.
    let classified = match classified {
        Ok(transition) if AiRunTerminalEvent::from_run_state(transition.next_state).is_some() => {
            match terminal_event_session(tx, &current).await? {
                Ok(_) => Ok(transition),
                // A session a registered row policy hides is not proven absent.
                Err(defect) if defect.code == OrmErrorCode::NotFound && !filtering_excluded => {
                    Err(missing_linked_row(false))
                }
                Err(_) => Err(recovery_state_invalid()),
            }
        }
        other => other,
    };
    let (transition, quarantined) = match classified {
        Ok(transition) => (transition, false),
        Err(error) if is_recovery_state_invalid(&error) => (
            ExpiredLeaseTransition {
                next_state: AiRunState::RecoveryRequired,
                outcome_code: "lease_recovery_state_invalid",
                next_retry_count: current.retry_count,
                next_attempt_at: None,
                provider_response_id: None,
            },
            true,
        ),
        Err(error) => return Err(error),
    };
    let update = tx
        .compare_and_swap::<AiRunRecord>(
            &current.id,
            current.row_version,
            exact_state(&current.state),
            UpdateAiRunRecordInput {
                recovery_examined_at: (current.recovery_examined_at != 0).then_some(0),
                state: Some(transition.next_state.as_str().to_owned()),
                attempt_id: Some(None),
                lease_owner: Some(None),
                lease_expires_at: Some(None),
                lease_heartbeat_at: Some(None),
                retry_count: Some(transition.next_retry_count),
                next_attempt_at: Some(transition.next_attempt_at),
                error_code: Some(
                    (transition.next_state != AiRunState::Completed)
                        .then_some(transition.outcome_code.to_owned()),
                ),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(update, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    if quarantined {
        // No attempt outcome or terminal event is written: both validate the
        // linkage that failed classification. The audit row and the run state
        // are the durable record; clients observe the state on their next read.
        // The run's approvals and parked provider session still close here.
        close_run_dependents(tx, &current).await?;
        close_open_tool_calls_of_run(
            tx,
            current.id,
            "lease_recovery_state_invalid",
            now.unix_timestamp(),
            step_policy,
        )
        .await?;
        tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
            actor_principal_kind: "system".to_owned(),
            actor_subject: "run-lease-recovery".to_owned(),
            action: "ai.run.lease_recovery_quarantined".to_owned(),
            resource_kind: "ai_run".to_owned(),
            resource_reference: current.id.to_string(),
            outcome: "denied".to_owned(),
            reason_code: "lease_recovery_state_invalid".to_owned(),
            correlation_id: current.id.to_string(),
            causation_id: current.attempt_id.map(|attempt| attempt.to_string()),
            policy_version: None,
        })
        .await
        .map_err(OrmPublicError::from)?;
        return Ok(ExpiredLeaseRecovery::Quarantined);
    }
    let lease = lease?;
    append_attempt_outcome(
        tx,
        &lease,
        transition.next_state,
        transition.outcome_code.to_owned(),
        transition.provider_response_id,
        now,
    )
    .await?;
    if AiRunTerminalEvent::from_run_state(transition.next_state).is_some() {
        append_terminal_run_event_with_step_policy(
            tx,
            &current,
            transition.next_state,
            Some(transition.outcome_code),
            now,
            step_policy,
            filtering_excluded,
        )
        .await?;
    }
    Ok(ExpiredLeaseRecovery::Recovered(
        transition.next_state,
        transition.outcome_code,
    ))
}

/// Active states whose expired lease the recovery pass reconciles.
const EXPIRED_LEASE_RECOVERY_STATES: [AiRunState; 4] = [
    AiRunState::Leased,
    AiRunState::Running,
    AiRunState::WaitingTool,
    AiRunState::WaitingReauth,
];

fn expired_lease_states() -> StringFilter {
    StringFilter {
        in_list: Some(
            EXPIRED_LEASE_RECOVERY_STATES
                .iter()
                .map(|state| state.as_str().to_owned())
                .collect(),
        ),
        ..Default::default()
    }
}
