//! Closure of subscription waits whose run can no longer use their outcome.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use uuid::Uuid;

use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiSubscriptionWaitAdoptionRecord, AiSubscriptionWaitAdoptionRecordWhereInput,
    AiSubscriptionWaiterRecord, AiSubscriptionWaiterRecordWhereInput,
    UpdateAiSubscriptionWaitAdoptionRecordInput, UpdateAiSubscriptionWaiterRecordInput,
};

/// Closes the wait of a run, and its queued outcome, when the run closed or
/// gave up its lease before it consumed that outcome.
///
/// The outcome is recorded as `recovery_required`: the event arrived, but no
/// attempt used it. A consumed outcome stays as it is, and so does a wait that
/// a worker holds under a live claim or whose outcome cannot be read.
pub(super) async fn close_open_wait_of_run(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run_id: Uuid,
    now: i64,
) -> Result<(), OrmPublicError> {
    // A run has at most one wait, and a wait at most one outcome.
    let waiter = crate::orm_support::heap_future(|| {
        tx.query::<AiSubscriptionWaiterRecord>()
            .filter(AiSubscriptionWaiterRecordWhereInput {
                run_id: Some(UuidFilter {
                    eq: Some(run_id),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(1)
            .fetch_one()
    })
    .await
    .map_err(OrmPublicError::from)?;
    let Some(waiter) = waiter else {
        return Ok(());
    };
    let adoption = crate::orm_support::heap_future(|| {
        tx.query::<AiSubscriptionWaitAdoptionRecord>()
            .filter(AiSubscriptionWaitAdoptionRecordWhereInput {
                waiter_id: Some(UuidFilter {
                    eq: Some(waiter.id),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(1)
            .fetch_one()
    })
    .await
    .map_err(OrmPublicError::from)?;
    let Some(waiter_state) = closed_wait_state(
        &waiter,
        adoption.as_ref().map(|row| row.state.as_str()),
        now,
    ) else {
        return Ok(());
    };
    if let Some(adoption) =
        adoption.filter(|row| matches!(row.state.as_str(), "queued" | "claimed"))
        && !matches!(
            crate::orm_support::heap_future(|| {
                tx.compare_and_swap::<AiSubscriptionWaitAdoptionRecord>(
                    &adoption.id,
                    adoption.row_version,
                    AiSubscriptionWaitAdoptionRecordWhereInput::default(),
                    UpdateAiSubscriptionWaitAdoptionRecordInput {
                        state: Some("recovery_required".to_owned()),
                        ..Default::default()
                    },
                )
            })
            .await
            .map_err(OrmPublicError::from)?,
            ConditionalUpdateOutcome::Updated(_)
        )
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    if !matches!(
        crate::orm_support::heap_future(|| {
            tx.compare_and_swap::<AiSubscriptionWaiterRecord>(
                &waiter.id,
                waiter.row_version,
                AiSubscriptionWaiterRecordWhereInput::default(),
                UpdateAiSubscriptionWaiterRecordInput {
                    state: Some(waiter_state.to_owned()),
                    claim_owner: Some(None),
                    claim_expires_at: Some(None),
                    ..Default::default()
                },
            )
        })
        .await
        .map_err(OrmPublicError::from)?,
        ConditionalUpdateOutcome::Updated(_)
    ) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

/// The state that closes an open wait of a run that cannot use it any more, or
/// `None` when the wait is closed already or must be left alone. `adoption` is
/// the state of its outcome, if one could be read.
pub(crate) fn closed_wait_state(
    waiter: &AiSubscriptionWaiterRecord,
    adoption: Option<&str>,
    now: i64,
) -> Option<&'static str> {
    match (waiter.state.as_str(), adoption) {
        ("claimed", _) if waiter.claim_expires_at.is_some_and(|at| at > now) => None,
        ("waiting" | "claimed", _) => Some("recovery_required"),
        ("adopted", Some("cancelled")) => Some("cancelled"),
        ("adopted", Some("queued" | "claimed" | "failed" | "recovery_required")) => {
            Some("recovery_required")
        }
        _ => None,
    }
}
