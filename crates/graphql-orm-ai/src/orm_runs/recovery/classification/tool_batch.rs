//! Adoptable tool-batch and native-outcome checkpoint validation.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::MutationContext;

use super::super::super::fencing::{coordinator_checkpoint_hash, valid_provider_reference};
use super::super::super::native_checkpoints;
use super::super::super::types::AiRunLease;
use super::super::filtering::{missing_linked_row, recovery_state_invalid};
use super::authorization::verify_tool_call_authorization_and_steps;
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiBudgetReservationRecord, AiRunCheckpointRecord, AiRunRecord, AiToolCallRecord,
    AiToolCallRecordWhereInput,
};

pub(super) async fn validate_tool_batch_checkpoint(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    current: &AiRunRecord,
    lease: &AiRunLease,
    checkpoint: &AiRunCheckpointRecord,
    filtering_excluded: bool,
) -> Result<(), OrmPublicError> {
    let source_attempt_id = checkpoint.attempt_id;
    let source_generation = checkpoint.lease_generation;
    let native_outcome = checkpoint.checkpoint_kind == native_checkpoints::OUTCOME_KIND;
    let supervised =
        native_outcome || checkpoint.checkpoint_kind == "supervised_tool_batch_persisted";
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
            serde_json::to_vec(state).is_ok_and(|encoded| encoded.len() <= 64 * 1024 * 1024)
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
    if relevant.is_empty() || relevant.len() > 4_096 || (supervised && relevant.len() != 1) {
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
            native_checkpoints::NativeCheckError::Contradiction => recovery_state_invalid(),
            native_checkpoints::NativeCheckError::Incomplete
            | native_checkpoints::NativeCheckError::Missing => {
                missing_linked_row(filtering_excluded)
            }
            native_checkpoints::NativeCheckError::Operational(error) => error,
        })?;
    }
    verify_tool_call_authorization_and_steps(
        tx,
        current,
        source_generation,
        supervised,
        &relevant,
        filtering_excluded,
    )
    .await?;
    // Read-only provider-retained/stateless batches
    // and the narrow supervised provider-retained
    // batch have complete durable
    // tool/approval/step/budget proof here. The
    // adopter still opens and validates every
    // protected row under current authority before
    // transport.
    Ok(())
}
