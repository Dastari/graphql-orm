//! Final assistant-output checkpoint validation for expired-lease recovery.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::MutationContext;

use super::super::super::fencing::final_output_checkpoint_hash;
use super::super::super::types::AiRunLease;
use super::super::filtering::{missing_linked_row, recovery_state_invalid};
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiBudgetReservationRecord, AiMessageBlockRecord, AiMessageBlockRecordWhereInput,
    AiMessageRecord, AiRunCheckpointRecord, AiRunRecord,
};

pub(super) async fn validate_assistant_output_checkpoint(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    current: &AiRunRecord,
    lease: &AiRunLease,
    checkpoint: AiRunCheckpointRecord,
    filtering_excluded: bool,
) -> Result<Option<String>, OrmPublicError> {
    let source_attempt_id = checkpoint.attempt_id;
    let source_generation = checkpoint.lease_generation;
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
        || message.provider_model.as_deref() != Some(reservation.provider_model.as_str())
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
    Ok(checkpoint.provider_response_id)
}
