//! Fenced provider-output, context, and coordinator checkpoints.

mod adoption;
mod context;
mod coordinator;
mod provider_output;

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::MutationContext;
use uuid::Uuid;

use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiBudgetReservationRecord, AiRunAttemptOutcomeRecord, AiRunAttemptOutcomeRecordWhereInput,
};
use crate::{AiOrmBackend, AiRunState};

/// Whether `reservation` paid for the provider turn of an earlier attempt of
/// run `run_id` that parked its provider session for an approval wait.
///
/// The approval claim of such a wait starts a later lease generation, so the
/// supervised batch that the claiming attempt writes keeps the parking
/// attempt's reservation. `None` means the attempt outcome is not visible.
pub(crate) async fn reservation_parked_for_approval(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run_id: Uuid,
    reservation: &AiBudgetReservationRecord,
) -> Result<Option<bool>, OrmPublicError> {
    let outcome = tx
        .query::<AiRunAttemptOutcomeRecord>()
        .filter(AiRunAttemptOutcomeRecordWhereInput {
            attempt_id: Some(UuidFilter {
                eq: Some(reservation.attempt_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_one()
        .await
        .map_err(OrmPublicError::from)?;
    Ok(outcome.map(|outcome| {
        reservation.run_id == run_id
            && outcome.run_id == run_id
            && outcome.attempt_id == reservation.attempt_id
            && outcome.lease_generation == reservation.lease_generation
            && outcome.final_state == AiRunState::WaitingApproval.as_str()
            && outcome.outcome_code == "approval_wait_parked"
    }))
}
