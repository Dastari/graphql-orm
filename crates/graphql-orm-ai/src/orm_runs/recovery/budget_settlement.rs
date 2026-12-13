//! Settlement of budget reservations stranded by lost workers.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{
    MutationContext, OrderDirection, TransactionError, TransactionMode,
};
use time::OffsetDateTime;
use uuid::Uuid;

use super::progress::stamp_reservation_settlement_progress;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{
    AiRunRecoveryReport, OrmAiRunService, retry_transaction, timestamp_at_or_before,
};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiAuditEventRecord, AiBudgetReservationRecord, AiBudgetReservationRecordOrderByInput,
    AiBudgetReservationRecordWhereInput, AiProviderBackgroundSubmissionRecord,
    AiProviderBackgroundSubmissionRecordWhereInput, AiRunRecord, CreateAiAuditEventRecordInput,
};
use crate::{AiError, AiOrmBackend};

impl OrmAiRunService {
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
    pub(super) async fn settle_stranded_budget_reservations(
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
                                expires_at: Some(timestamp_at_or_before(now_seconds)),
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
