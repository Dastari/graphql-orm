//! Recovery and settlement scan progress stamps.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use uuid::Uuid;

use crate::AiOrmBackend;
use crate::orm_runs::exact_state;
use crate::persistence::{
    AiBudgetReservationRecord, AiBudgetReservationRecordWhereInput, AiRunRecord,
    UpdateAiBudgetReservationRecordInput, UpdateAiRunRecordInput,
};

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
pub(in crate::orm_runs) async fn stamp_reservation_settlement_progress(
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
