use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::RetentionContext;

use super::super::validation::stamped_by_end_of_attempt;
use super::context::ExpiredCheckpointTarget;
use super::validation::ValidatedBudget;
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiMessageRecord, AiMessageRecordWhereInput, AiRunAttemptOutcomeRecord,
    AiRunCheckpointRecordWhereInput, AiRunCheckpointRetentionProjection, AiRunRecord,
};

pub(super) async fn validate_final_output_proof(
    maintenance: &mut RetentionContext<'_, AiOrmBackend>,
    target: &ExpiredCheckpointTarget,
    run: &AiRunRecord,
    checkpoint: &AiRunCheckpointRetentionProjection,
    outcome: &AiRunAttemptOutcomeRecord,
    budget: &ValidatedBudget,
) -> Result<bool, OrmPublicError> {
    let final_checkpoints = maintenance
        .project::<AiRunCheckpointRetentionProjection>()
        .filter(AiRunCheckpointRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(checkpoint.run_id),
                ..Default::default()
            }),
            checkpoint_kind: Some(StringFilter {
                eq: Some("assistant_output_persisted".to_owned()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if final_checkpoints.len() != 1 {
        return Ok(false);
    }
    let final_checkpoint = &final_checkpoints[0];
    let Some(message_id) = final_checkpoint.assistant_message_id else {
        return Ok(false);
    };
    let expected_final_hash = crate::orm_runs::final_output_checkpoint_hash(
        crate::AiRunId(final_checkpoint.run_id),
        final_checkpoint.attempt_id,
        final_checkpoint.lease_generation,
        message_id,
        final_checkpoint.provider_response_id.as_deref(),
        budget.id,
    );
    if run.latest_checkpoint_id != Some(final_checkpoint.id)
        || final_checkpoint.run_id != checkpoint.run_id
        || final_checkpoint.attempt_id != checkpoint.attempt_id
        || final_checkpoint.lease_generation != checkpoint.lease_generation
        || final_checkpoint.provider_response_id != checkpoint.provider_response_id
        || final_checkpoint.budget_reservation_id != Some(budget.id)
        || final_checkpoint.created_at < checkpoint.created_at
        || !stamped_by_end_of_attempt(final_checkpoint, outcome)
        || final_checkpoint.checkpoint_hash != expected_final_hash
    {
        return Ok(false);
    }
    let messages = maintenance
        .query::<AiMessageRecord>()
        .filter(AiMessageRecordWhereInput {
            id: Some(UuidFilter {
                eq: Some(message_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if messages.len() != 1 {
        return Ok(false);
    }
    let message = &messages[0];
    let message_content_shape_is_valid = if message.content_purged_at.is_some() {
        message.protected_preview.is_none() && message.block_count == 0
    } else {
        message.protected_preview.is_some() && (1..=4_096).contains(&message.block_count)
    };
    if message.id != message_id
        || message.session_id != target.session_id
        || message.run_id != Some(checkpoint.run_id)
        || message.sequence <= 0
        || message.sequence > target.session.message_head
        || message.message_role != "assistant"
        || message.provider_kind.as_deref() != Some(budget.record.provider_kind.as_str())
        || message.provider_model.as_deref() != Some(budget.record.provider_model.as_str())
        || message.completion_state != "complete"
        || message
            .finalized_at
            .is_none_or(|at| at > final_checkpoint.created_at)
        || message.created_at > final_checkpoint.created_at
        || !message_content_shape_is_valid
    {
        return Ok(false);
    }
    Ok(true)
}
