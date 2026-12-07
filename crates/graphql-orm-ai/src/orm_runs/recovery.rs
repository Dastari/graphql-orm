//! Expired-lease reconciliation and stranded budget-reservation settlement.

use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{Int64Filter, StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{
    ConditionalUpdateOutcome, MutationContext, OrderDirection, TransactionError, TransactionMode,
};
use time::OffsetDateTime;
use uuid::Uuid;

use super::dependents::close_run_dependents;
use super::events::{append_attempt_outcome, append_terminal_run_event, terminal_event_session};
use super::fencing::{
    canonical_second, coordinator_checkpoint_hash, exact_state, final_output_checkpoint_hash,
    lease_from_record, persisted_state, retry_transaction, timestamp_at_or_before,
    valid_provider_reference,
};
use super::native_checkpoints;
use super::types::{AiRunLease, AiRunRecoveryReport, AiRunServiceLimits, OrmAiRunService};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_transaction;
use crate::persistence::*;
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
    /// again, bounded by the run retry ceiling. Live `WaitingApproval` runs are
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
    /// [`AiRunRecoveryReport::skipped`]. Neither stops the pass. The pass then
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
                    // scan so it cannot starve the rows behind it.
                    Err(_) => {
                        report.skipped = report.skipped.saturating_add(1);
                        let observed_state = observed_state.clone();
                        let stamped = retry_transaction(limits.maximum_transaction_retries, || {
                            let observed_state = observed_state.clone();
                            self.database
                                .transaction(TransactionMode::StateMachine, move |tx| {
                                    Box::pin(async move {
                                        stamp_run_recovery_progress(
                                            tx,
                                            run_id,
                                            observed_version,
                                            &observed_state,
                                            now.unix_timestamp(),
                                        )
                                        .await
                                    })
                                })
                        })
                        .await;
                        if let Err(error) = stamped {
                            stamp_failure.get_or_insert(error);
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

    /// Settles expired unresolved budget reservations whose attempt no longer
    /// holds a live lease.
    ///
    /// Only the exact worker that reserved a budget can reconcile it with
    /// actual usage: while its attempt is live, or after an owner cancellation
    /// of that attempt. A lease-lost, requeued or otherwise closed attempt, or
    /// a cancelled worker that never reports, would otherwise keep its full
    /// estimate reserved on every counter for the rest of the period. Once
    /// the reservation's own expiry passes, a `reserved` or `uncertain`
    /// reservation of such an attempt is committed at its full reserved
    /// estimate, the same conservative settlement the privileged reclaim
    /// uses, and audited. Dispatch cannot be disproved, so the estimate is
    /// never released. Reservations owned by a background submission keep
    /// their own authoritative reconciliation.
    async fn settle_stranded_budget_reservations(
        &self,
        now: OffsetDateTime,
        report: &mut AiRunRecoveryReport,
        stamp_failure: &mut Option<TransactionError>,
    ) -> Result<(), AiError> {
        let limits = self.limits;
        let scan = limits.maximum_candidate_scan;
        let now_seconds = now.unix_timestamp();
        let candidates = retry_transaction(limits.maximum_transaction_retries, || {
            self.database
                .transaction(TransactionMode::Default, move |tx| {
                    Box::pin(async move {
                        // Least recently examined first: rows a pass leaves
                        // unresolved are stamped and rotate behind the rest,
                        // durably across passes and restarts.
                        let rows = tx
                            .query::<AiBudgetReservationRecord>()
                            .filter(AiBudgetReservationRecordWhereInput {
                                state: Some(StringFilter {
                                    in_list: Some(vec![
                                        "reserved".to_owned(),
                                        "uncertain".to_owned(),
                                    ]),
                                    ..Default::default()
                                }),
                                expires_at: timestamp_at_or_before(now_seconds),
                                ..Default::default()
                            })
                            .order_by(AiBudgetReservationRecordOrderByInput {
                                settlement_examined_at: Some(OrderDirection::Asc),
                                ..Default::default()
                            })
                            .internal_limit(scan as i64)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        Ok(rows
                            .into_iter()
                            .filter(|reservation| reservation.expires_at <= now_seconds)
                            .map(|reservation| {
                                (reservation.id, reservation.row_version, reservation.state)
                            })
                            .collect::<Vec<_>>())
                    })
                })
        })
        .await
        .map_err(map_transaction)?;
        for (reservation_id, observed_version, observed_state) in candidates {
            let outcome = retry_transaction(limits.maximum_transaction_retries, || {
                self.database
                    .transaction(TransactionMode::StateMachine, move |tx| {
                        Box::pin(async move {
                            crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                            settle_stranded_budget_reservation(tx, reservation_id, now).await
                        })
                    })
            })
            .await;
            match outcome {
                Ok(ReservationSettlement::Settled) => {
                    report.budget_reservations_settled =
                        report.budget_reservations_settled.saturating_add(1);
                }
                // Gone left the scan set; Owned was stamped inside the same
                // epoch-checked transaction that observed the owner.
                Ok(ReservationSettlement::Gone | ReservationSettlement::Owned) => {}
                Err(error)
                    if crate::orm_runtime_recovery::is_epoch_not_live(error.public_error()) =>
                {
                    return Err(AiError::RuntimeNotReady);
                }
                Err(_) => {
                    report.skipped = report.skipped.saturating_add(1);
                    // Fenced by the live epoch and the observed version and
                    // state; a refusal leaves the row for the next pass.
                    let observed_state = observed_state.clone();
                    let stamped = retry_transaction(limits.maximum_transaction_retries, || {
                        let observed_state = observed_state.clone();
                        self.database
                            .transaction(TransactionMode::StateMachine, move |tx| {
                                Box::pin(async move {
                                    stamp_reservation_settlement_progress(
                                        tx,
                                        reservation_id,
                                        observed_version,
                                        &observed_state,
                                        now_seconds,
                                    )
                                    .await
                                })
                            })
                    })
                    .await;
                    if let Err(error) = stamped {
                        stamp_failure.get_or_insert(error);
                    }
                }
            }
        }
        Ok(())
    }
}

/// Exact transition chosen for one expired active lease.
struct ExpiredLeaseTransition {
    next_state: AiRunState,
    outcome_code: &'static str,
    next_retry_count: i64,
    next_attempt_at: Option<i64>,
    provider_response_id: Option<String>,
}

/// Outcome of reconciling one expired-lease candidate in its own transaction.
enum ExpiredLeaseRecovery {
    /// The row changed or renewed after the scan; nothing was written.
    Unchanged,
    /// The row moved to the transition's state.
    Recovered(AiRunState, &'static str),
    /// The row's durable lease or checkpoint state was malformed and it was
    /// closed as `RecoveryRequired`.
    Quarantined,
}

/// Classifies one expired lease from committed rows only. Every write happens
/// in [`recover_expired_run`]; malformed linked state returns `InternalError`.
async fn classify_expired_lease(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    current: &AiRunRecord,
    lease: &AiRunLease,
    now: OffsetDateTime,
    limits: AiRunServiceLimits,
    filtering_excluded: bool,
) -> Result<ExpiredLeaseTransition, OrmPublicError> {
    // A missing linked row, or a check that needs a complete set of rows, is
    // proof of a stored defect only when no read can have been filtered
    // (see [`recovery_filtering_excluded`]). Field-to-field contradictions
    // between rows that were read are durable regardless.
    let current_state = persisted_state(current)?;
    let (final_checkpoint, adoptable_tool_batch, inherited_checkpoint) =
        if let Some(checkpoint_id) = current.latest_checkpoint_id {
            let checkpoint = tx
                .query::<AiRunCheckpointRecord>()
                .filter(AiRunCheckpointRecordWhereInput {
                    id: Some(UuidFilter {
                        eq: Some(checkpoint_id),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .internal_limit(1)
                .fetch_one()
                .await
                .map_err(OrmPublicError::from)?
                .ok_or_else(|| missing_linked_row(filtering_excluded))?;
            // A checkpoint written by an earlier attempt is inherited only by an
            // adoption requeue: `claim_once` keeps the pointer for the adopting
            // attempt, which clears it when it consumes the batch. Validate it
            // against the attempt and generation that wrote it.
            let source_attempt_id = checkpoint.attempt_id;
            let source_generation = checkpoint.lease_generation;
            let inherited = source_generation < lease.lease_generation;
            if checkpoint.run_id != current.id
                || source_generation > lease.lease_generation
                || (!inherited && source_attempt_id != lease.attempt_id)
                || (inherited
                    && !matches!(
                        checkpoint.checkpoint_kind.as_str(),
                        "tool_batch_persisted"
                            | "supervised_tool_batch_persisted"
                            | native_checkpoints::OUTCOME_KIND
                    ))
            {
                return Err(recovery_state_invalid());
            }
            if checkpoint.checkpoint_kind == "assistant_output_persisted" {
                let message_id = checkpoint
                    .assistant_message_id
                    .ok_or_else(recovery_state_invalid)?;
                let budget_reservation_id = checkpoint
                    .budget_reservation_id
                    .ok_or_else(recovery_state_invalid)?;
                let reservation = tx
                    .find_by_id::<AiBudgetReservationRecord>(&budget_reservation_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(|| missing_linked_row(filtering_excluded))?;
                if reservation.session_id != current.session_id
                    || reservation.run_id != current.id
                    || reservation.attempt_id != source_attempt_id
                    || reservation.lease_generation != source_generation
                    || reservation.state != "committed"
                    || reservation.actual_runs != Some(1)
                    || reservation.reconciled_at.is_none()
                {
                    return Err(recovery_state_invalid());
                }
                let expected_hash = final_output_checkpoint_hash(
                    lease.run_id,
                    source_attempt_id,
                    source_generation,
                    message_id,
                    checkpoint.provider_response_id.as_deref(),
                    budget_reservation_id,
                );
                if checkpoint.checkpoint_hash != expected_hash {
                    return Err(recovery_state_invalid());
                }
                let message = tx
                    .find_by_id::<AiMessageRecord>(&message_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(|| missing_linked_row(filtering_excluded))?;
                if message.session_id != current.session_id
                    || message.run_id != Some(current.id)
                    || message.message_role != "assistant"
                    || message.provider_kind.as_deref() != Some(reservation.provider_kind.as_str())
                    || message.provider_model.as_deref()
                        != Some(reservation.provider_model.as_str())
                    || message.completion_state != "complete"
                    || message.finalized_at.is_none()
                    || !(1..=4_096).contains(&message.block_count)
                {
                    return Err(recovery_state_invalid());
                }
                let mut blocks = tx
                    .query::<AiMessageBlockRecord>()
                    .filter(AiMessageBlockRecordWhereInput {
                        message_id: Some(UuidFilter {
                            eq: Some(message_id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .internal_limit(message.block_count + 1)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                blocks.sort_by_key(|block| block.block_index);
                // Completeness: the count and the index sequence are derived
                // from enumerating the visible blocks.
                if i64::try_from(blocks.len()).ok() != Some(message.block_count)
                    || blocks
                        .iter()
                        .enumerate()
                        .any(|(index, block)| i64::try_from(index).ok() != Some(block.block_index))
                {
                    return Err(missing_linked_row(filtering_excluded));
                }
                if blocks
                    .iter()
                    .any(|block| block.byte_count < 0 || block.line_count < 1)
                {
                    return Err(recovery_state_invalid());
                }
                (Some(checkpoint.provider_response_id), false, inherited)
            } else if matches!(
                checkpoint.checkpoint_kind.as_str(),
                "tool_batch_persisted"
                    | "supervised_tool_batch_persisted"
                    | native_checkpoints::OUTCOME_KIND
            ) {
                let native_outcome = checkpoint.checkpoint_kind == native_checkpoints::OUTCOME_KIND;
                let supervised = native_outcome
                    || checkpoint.checkpoint_kind == "supervised_tool_batch_persisted";
                let provider_response_id = checkpoint.provider_response_id.as_deref();
                if provider_response_id.is_some_and(|value| !valid_provider_reference(value)) {
                    return Err(recovery_state_invalid());
                }
                let budget_reservation_id = checkpoint
                    .budget_reservation_id
                    .ok_or_else(recovery_state_invalid)?;
                let protected_state = checkpoint
                    .protected_state
                    .as_ref()
                    .filter(|state| {
                        serde_json::to_vec(state)
                            .is_ok_and(|encoded| encoded.len() <= 64 * 1024 * 1024)
                    })
                    .ok_or_else(recovery_state_invalid)?;
                if checkpoint.assistant_message_id.is_some() {
                    return Err(recovery_state_invalid());
                }
                let reservation = tx
                    .find_by_id::<AiBudgetReservationRecord>(&budget_reservation_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(|| missing_linked_row(filtering_excluded))?;
                if reservation.session_id != current.session_id
                    || reservation.run_id != current.id
                    || (!native_outcome
                        && (reservation.attempt_id != source_attempt_id
                            || reservation.lease_generation != source_generation))
                    || reservation.state != "committed"
                    || reservation.actual_runs != Some(1)
                    || reservation.reconciled_at.is_none()
                    || reservation.provider_kind.trim().is_empty()
                    || reservation.provider_model.trim().is_empty()
                {
                    return Err(recovery_state_invalid());
                }
                let expected_hash = coordinator_checkpoint_hash(
                    lease.run_id,
                    source_attempt_id,
                    source_generation,
                    checkpoint.id,
                    &checkpoint.checkpoint_kind,
                    &reservation.provider_kind,
                    &reservation.provider_model,
                    provider_response_id,
                    budget_reservation_id,
                    protected_state,
                )
                .map_err(|_| recovery_state_invalid())?;
                if checkpoint.checkpoint_hash != expected_hash {
                    return Err(recovery_state_invalid());
                }
                let calls = tx
                    .query::<AiToolCallRecord>()
                    .filter(AiToolCallRecordWhereInput {
                        run_id: Some(UuidFilter {
                            eq: Some(current.id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .internal_limit(4_097)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                let relevant = calls
                    .iter()
                    .filter(|call| {
                        call.lease_generation == source_generation
                            && call.provider_response_id.as_deref() == provider_response_id
                            && call.budget_reservation_id == Some(budget_reservation_id)
                    })
                    .collect::<Vec<_>>();
                // Completeness: counts derived from enumerating the batch.
                if relevant.is_empty()
                    || relevant.len() > 4_096
                    || (supervised && relevant.len() != 1)
                {
                    return Err(missing_linked_row(filtering_excluded));
                }
                if relevant.iter().any(|call| {
                    !matches!(call.state.as_str(), "completed" | "execution_failed")
                        || call.protected_result.is_none()
                        || call.result_egress_decision_id.is_none()
                        || call.result_egress_manifest_hash.is_none()
                        || call.completed_at.is_none()
                }) {
                    return Err(recovery_state_invalid());
                }
                if native_outcome {
                    native_checkpoints::outcome(
                        tx,
                        current.id,
                        current.session_id,
                        source_generation,
                        &reservation,
                        provider_response_id,
                        relevant[0].id,
                        None,
                        None,
                    )
                    .await
                    .map_err(|error| match error {
                        native_checkpoints::NativeCheckError::Contradiction => {
                            recovery_state_invalid()
                        }
                        native_checkpoints::NativeCheckError::Incomplete
                        | native_checkpoints::NativeCheckError::Missing => {
                            missing_linked_row(filtering_excluded)
                        }
                        native_checkpoints::NativeCheckError::Operational(error) => error,
                    })?;
                }
                for call in relevant {
                    let authorization_matches = if supervised {
                        let Some(approval_id) = call.approval_id else {
                            return Err(recovery_state_invalid());
                        };
                        let approval = tx
                            .find_by_id::<AiApprovalRecord>(&approval_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(|| missing_linked_row(filtering_excluded))?;
                        matches!(
                            call.risk.as_str(),
                            "low_risk_write" | "non_idempotent_write" | "high_impact"
                        ) && approval.tool_call_id == call.id
                            && approval.session_id == current.session_id
                            && approval.state == "consumed"
                            && approval.maximum_uses == 1
                            && approval.consumed_uses == 1
                            && approval.consumed_at.is_some()
                            && approval.argument_hash == call.argument_hash
                            && approval.tool_fingerprint == call.tool_fingerprint
                            && call.authorization_policy_version.as_deref()
                                == Some(approval.policy_version.as_str())
                            && call.authorization_state_digest.as_deref()
                                == Some(approval.authorization_state_digest.as_str())
                    } else {
                        call.risk == "read_only" && call.approval_id.is_none()
                    };
                    let step = tx
                        .find_by_id::<AiRunStepRecord>(&call.id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(|| missing_linked_row(filtering_excluded))?;
                    if step.run_id != current.id
                        || step.lease_generation != source_generation
                        || step.state != call.state
                        || step.finished_at.is_none()
                        || !authorization_matches
                    {
                        return Err(recovery_state_invalid());
                    }
                }
                // Read-only provider-retained/stateless batches
                // and the narrow supervised provider-retained
                // batch have complete durable
                // tool/approval/step/budget proof here. The
                // adopter still opens and validates every
                // protected row under current authority before
                // transport.
                (None, true, inherited)
            } else {
                (None, false, inherited)
            }
        } else {
            (None, false, false)
        };
    if (final_checkpoint.is_some() && current_state != AiRunState::Running)
        || (adoptable_tool_batch
            && current_state != AiRunState::Running
            && !(inherited_checkpoint && current_state == AiRunState::Leased))
    {
        return Err(recovery_state_invalid());
    }
    let (next_state, outcome_code, next_retry_count, next_attempt_at, provider_response_id) =
        if let Some(provider_response_id) = final_checkpoint {
            (
                AiRunState::Completed,
                "lease_expired_after_output_persisted",
                current.retry_count,
                None,
                provider_response_id,
            )
        } else if adoptable_tool_batch {
            let retry_count =
                u32::try_from(current.retry_count).map_err(|_| recovery_state_invalid())?;
            if retry_count >= limits.maximum_run_retries {
                (
                    AiRunState::RecoveryRequired,
                    "checkpoint_adoption_retry_exhausted",
                    current.retry_count,
                    None,
                    None,
                )
            } else {
                (
                    AiRunState::RetryScheduled,
                    "checkpoint_adoption_ready",
                    current
                        .retry_count
                        .checked_add(1)
                        .ok_or_else(recovery_state_invalid)?,
                    Some(now.unix_timestamp()),
                    None,
                )
            }
        } else if current_state == AiRunState::Leased {
            let retry_count =
                u32::try_from(current.retry_count).map_err(|_| recovery_state_invalid())?;
            if retry_count >= limits.maximum_run_retries {
                (
                    AiRunState::Failed,
                    "lease_expired_retry_exhausted",
                    current.retry_count,
                    None,
                    None,
                )
            } else {
                (
                    AiRunState::RetryScheduled,
                    "lease_expired_before_start",
                    current
                        .retry_count
                        .checked_add(1)
                        .ok_or_else(recovery_state_invalid)?,
                    Some(now.unix_timestamp()),
                    None,
                )
            }
        } else {
            (
                AiRunState::RecoveryRequired,
                "lease_expired_after_start",
                current.retry_count,
                None,
                None,
            )
        };
    Ok(ExpiredLeaseTransition {
        next_state,
        outcome_code,
        next_retry_count,
        next_attempt_at,
        provider_response_id,
    })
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
        Ok(lease) => {
            classify_expired_lease(tx, &current, lease, now, limits, filtering_excluded).await
        }
        Err(error) => Err(error.clone()),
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
        append_terminal_run_event(
            tx,
            &current,
            transition.next_state,
            Some(transition.outcome_code),
            now,
        )
        .await?;
    }
    Ok(ExpiredLeaseRecovery::Recovered(
        transition.next_state,
        transition.outcome_code,
    ))
}

/// Commits one expired unresolved reservation whose attempt is closed.
/// Returns `false` without writing when the reservation is still owned.
/// Stamps a reservation the sweep must leave to its owner, inside the
/// settlement transaction that checked the live epoch and observed the owner.
async fn stamp_owned_reservation(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    reservation: &AiBudgetReservationRecord,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    if !stamp_reservation_settlement_progress(
        tx,
        reservation.id,
        reservation.row_version,
        &reservation.state,
        now.unix_timestamp(),
    )
    .await?
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

/// Outcome of examining one stranded-reservation candidate.
enum ReservationSettlement {
    /// Committed at its reserved estimate.
    Settled,
    /// No longer unresolved or expired; it left the scan set.
    Gone,
    /// Still owned by a live attempt or a background submission.
    Owned,
}

async fn settle_stranded_budget_reservation(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    reservation_id: Uuid,
    now: OffsetDateTime,
) -> Result<ReservationSettlement, OrmPublicError> {
    let Some(reservation) = tx
        .find_by_id::<AiBudgetReservationRecord>(&reservation_id)
        .await
        .map_err(OrmPublicError::from)?
    else {
        return Ok(ReservationSettlement::Gone);
    };
    if !matches!(reservation.state.as_str(), "reserved" | "uncertain")
        || reservation.expires_at > now.unix_timestamp()
    {
        return Ok(ReservationSettlement::Gone);
    }
    let Some(run) = tx
        .find_by_id::<AiRunRecord>(&reservation.run_id)
        .await
        .map_err(OrmPublicError::from)?
    else {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    };
    if run.session_id != reservation.session_id {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    let attempt_live = run.attempt_id == Some(reservation.attempt_id)
        && run.lease_generation == reservation.lease_generation
        && run.lease_expires_at.is_some();
    if attempt_live {
        stamp_owned_reservation(tx, &reservation, now).await?;
        return Ok(ReservationSettlement::Owned);
    }
    let submissions = tx
        .query::<AiProviderBackgroundSubmissionRecord>()
        .filter(AiProviderBackgroundSubmissionRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(run.id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(4_097)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if submissions.len() > 4_096
        || submissions
            .iter()
            .any(|submission| submission.budget_reservation_id == reservation.id)
    {
        stamp_owned_reservation(tx, &reservation, now).await?;
        return Ok(ReservationSettlement::Owned);
    }
    crate::orm_budget::commit_stranded_reservation(tx, &reservation, now).await?;
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "system".to_owned(),
        actor_subject: "run-lease-recovery".to_owned(),
        action: "ai.budget.reservation_settled".to_owned(),
        resource_kind: "ai_budget_reservation".to_owned(),
        resource_reference: reservation.id.to_string(),
        outcome: "allowed".to_owned(),
        reason_code: "budget_reservation_attempt_closed".to_owned(),
        correlation_id: run.id.to_string(),
        causation_id: Some(reservation.attempt_id.to_string()),
        policy_version: Some(reservation.pricing_policy_version.clone()),
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(ReservationSettlement::Settled)
}

/// Row security the backend applies to the AI tables for the current role.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(test, allow(dead_code))]
pub(super) enum BackendRowSecurity {
    /// Row security exists but is not active for this role on any AI table.
    Inactive,
    /// Row security is active for this role on at least one AI table.
    Active,
    /// The state could not be established.
    Unknown,
}

/// Whether recovery can rule out that a read was filtered: no ORM row policy
/// is registered and the backend cannot be filtering the AI tables for the
/// current role.
pub(super) fn filtering_excluded_decision(
    row_policy_registered: bool,
    backend: BackendRowSecurity,
) -> bool {
    !row_policy_registered && backend == BackendRowSecurity::Inactive
}

/// Decides, once per recovery pass, whether reads can have been filtered.
///
/// A host row policy, or PostgreSQL row-level security active for the
/// recovery role on any AI table, can hide an existing row, and no read
/// tells hidden from absent. Then a missing linked row or an incomplete set
/// of rows is an operational skip, never a quarantine. The PostgreSQL state
/// is read through the ORM's row-security introspection
/// (`row_security_active` for each AI table and the current role); a failed
/// or incomplete introspection counts as "cannot be excluded". SQL Server
/// also requires positive evidence before classifying a missing row as absent.
pub(crate) async fn recovery_filtering_excluded(database: &Database<AiOrmBackend>) -> bool {
    use graphql_orm::graphql::orm::{OrmBackend, RlsIntrospectionBackend};
    let paths = <crate::AiSchemaModule as graphql_orm::graphql::orm::OrmSchemaModule>::entities(
        &crate::AiSchemaModule,
    )
    .iter()
    .map(|entity| {
        <AiOrmBackend as OrmBackend>::DIALECT
            .render_identifier_path(entity.table_name)
            .into_owned()
    })
    .collect::<Vec<_>>();
    let backend = match <AiOrmBackend as RlsIntrospectionBackend>::probe_row_security(
        database.pool(),
        &paths,
    )
    .await
    {
        Ok(states)
            if states.len() == paths.len() && states.iter().all(|state| *state == Some(false)) =>
        {
            BackendRowSecurity::Inactive
        }
        Ok(states) if states.contains(&Some(true)) => BackendRowSecurity::Active,
        _ => BackendRowSecurity::Unknown,
    };
    filtering_excluded_decision(database.row_policy().is_some(), backend)
}

/// Safe message marking a durable validation failure of a run's own stored
/// recovery state, as opposed to an operational failure.
const RECOVERY_STATE_INVALID: &str = "AI run recovery state is invalid";

/// A durable validation failure of the run's own stored state. Only this
/// error quarantines an expired run.
fn recovery_state_invalid() -> OrmPublicError {
    OrmPublicError::with_message(OrmErrorCode::InternalError, RECOVERY_STATE_INVALID)
}

/// Safe message for a linked row that recovery could not read while a row
/// policy is registered: an operational skip, never a quarantine.
const LINKED_ROW_NOT_VISIBLE: &str = "AI run recovery could not read a linked row";

/// A linked row recovery could not read, or a check that needs a complete
/// set of rows failed. Durable only when `filtering_excluded`.
fn missing_linked_row(filtering_excluded: bool) -> OrmPublicError {
    if filtering_excluded {
        recovery_state_invalid()
    } else {
        OrmPublicError::with_message(OrmErrorCode::ServiceUnavailable, LINKED_ROW_NOT_VISIBLE)
    }
}

fn is_recovery_state_invalid(error: &OrmPublicError) -> bool {
    error.code == OrmErrorCode::InternalError && error.message == RECOVERY_STATE_INVALID
}

/// Records that recovery examined `run_id` and left it unchanged, so the run
/// rotates behind the rest of the scan. Fenced like every runtime write: it
/// requires the live recovery epoch and the exact row version and state the
/// scan observed, and changes nothing else. The stamp is
/// `max(now, previous + 1)`, so repeated passes within one second still
/// rotate. Returns `false` when the run changed since it was scanned (someone
/// else progressed it); any other failure is returned as an error.
pub(crate) async fn stamp_run_recovery_progress(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run_id: Uuid,
    observed_version: i64,
    observed_state: &str,
    now: i64,
) -> Result<bool, OrmPublicError> {
    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
    let Some(current) = tx
        .find_by_id::<AiRunRecord>(&run_id)
        .await
        .map_err(OrmPublicError::from)?
    else {
        return Ok(false);
    };
    if current.row_version != observed_version || current.state != observed_state {
        return Ok(false);
    }
    let stamp = now.max(current.recovery_examined_at.saturating_add(1));
    let outcome = tx
        .compare_and_swap::<AiRunRecord>(
            &run_id,
            observed_version,
            exact_state(observed_state),
            UpdateAiRunRecordInput {
                recovery_examined_at: Some(stamp),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    Ok(matches!(outcome, ConditionalUpdateOutcome::Updated(_)))
}

/// Records that the settlement sweep examined a reservation and left it
/// unresolved, under the same fencing and stamp rule as
/// [`stamp_run_recovery_progress`].
pub(super) async fn stamp_reservation_settlement_progress(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    reservation_id: Uuid,
    observed_version: i64,
    observed_state: &str,
    now: i64,
) -> Result<bool, OrmPublicError> {
    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
    let Some(current) = tx
        .find_by_id::<AiBudgetReservationRecord>(&reservation_id)
        .await
        .map_err(OrmPublicError::from)?
    else {
        return Ok(false);
    };
    if current.row_version != observed_version || current.state != observed_state {
        return Ok(false);
    }
    let stamp = now.max(current.settlement_examined_at.saturating_add(1));
    let outcome = tx
        .compare_and_swap::<AiBudgetReservationRecord>(
            &reservation_id,
            observed_version,
            AiBudgetReservationRecordWhereInput {
                state: Some(StringFilter {
                    eq: Some(observed_state.to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            UpdateAiBudgetReservationRecordInput {
                settlement_examined_at: Some(stamp),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    Ok(matches!(outcome, ConditionalUpdateOutcome::Updated(_)))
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
