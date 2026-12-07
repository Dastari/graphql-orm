//! Replay verification for already-committed OpenAI background terminal graphs.

use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{MutationContext, TransactionError, TransactionMode};
use uuid::Uuid;

use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiBudgetReservationRecord, AiInboxEventRecord, AiMessageBlockRecord,
    AiMessageBlockRecordWhereInput, AiMessageRecord, AiProviderBackgroundSubmissionRecord,
    AiProviderWebhookReceiptRecord, AiRunAttemptOutcomeRecord, AiRunAttemptOutcomeRecordWhereInput,
    AiRunCheckpointRecord, AiRunCheckpointRecordWhereInput, AiRunRecord, AiSessionEventRecord,
    AiUsageEntryRecord, AiUsageEntryRecordWhereInput,
};
use crate::{AiBudgetAmounts, AiRunId, AiRunState, ProviderBackgroundStatus};

use super::graph::background_status_value;
use super::receipts::{background_receipt_filter, expected_receipt_kind};
use super::terminal::{
    background_terminal_identity, validate_observation_submission_binding,
    validate_terminal_budget_binding,
};
use super::types::{AiOpenAiBackgroundRetrievalObservation, BackgroundSubmissionState};

#[allow(
    clippy::result_large_err,
    reason = "terminal replay validation returns the same transaction failure type as terminal commit"
)]
pub(super) async fn validate_existing_background_terminal(
    database: &Database<AiOrmBackend>,
    observation: &AiOpenAiBackgroundRetrievalObservation,
    actual: AiBudgetAmounts,
) -> Result<(), TransactionError> {
    let observation = observation.clone();
    let database = database.clone();
    database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                let claim = &observation.claim;
                let submission = tx
                    .find_by_id::<AiProviderBackgroundSubmissionRecord>(&claim.submission_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                validate_observation_submission_binding(&submission, claim)
                    .map_err(|_| OrmPublicError::new(OrmErrorCode::Conflict))?;
                let (run_state, submission_state, safe_error_code) = match observation.status() {
                    ProviderBackgroundStatus::Completed => (
                        AiRunState::Completed,
                        BackgroundSubmissionState::Completed,
                        None,
                    ),
                    ProviderBackgroundStatus::Failed => (
                        AiRunState::Failed,
                        BackgroundSubmissionState::Failed,
                        Some("provider_response_failed"),
                    ),
                    ProviderBackgroundStatus::Incomplete => (
                        AiRunState::Failed,
                        BackgroundSubmissionState::Failed,
                        Some("provider_response_incomplete"),
                    ),
                    ProviderBackgroundStatus::Cancelled => (
                        AiRunState::Cancelled,
                        BackgroundSubmissionState::Cancelled,
                        Some("provider_response_cancelled"),
                    ),
                    ProviderBackgroundStatus::Queued | ProviderBackgroundStatus::InProgress => {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                };
                let expected_message_id = (observation.status()
                    == ProviderBackgroundStatus::Completed)
                    .then(|| background_terminal_identity(submission.id, "assistant-message"));
                if submission.state != submission_state.as_str()
                    || submission.provider_status.as_deref()
                        != Some(background_status_value(observation.status()))
                    || submission.safe_error_code.as_deref() != safe_error_code
                    || submission.reconciled_at.is_none()
                    || submission.terminal_message_id != expected_message_id
                    || submission.reconciliation_owner.is_some()
                    || submission.reconciliation_lease_expires_at.is_some()
                    || submission.reconciliation_next_attempt_at.is_some()
                    || submission.retrieval_egress_decision_id.is_none()
                {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                }
                let budget = tx
                    .find_by_id::<AiBudgetReservationRecord>(&submission.budget_reservation_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                validate_terminal_budget_binding(&budget, claim)
                    .map_err(|_| OrmPublicError::new(OrmErrorCode::Conflict))?;
                if budget.state != "committed"
                    || budget.actual_input_tokens != amount_i64(actual.input_tokens)
                    || budget.actual_cached_input_tokens
                        != amount_i64(
                            observation
                                .usage()
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?
                                .cached_input_tokens(),
                        )
                    || budget.actual_output_tokens != amount_i64(actual.output_tokens)
                    || budget.actual_tool_units != amount_i64(actual.tool_units)
                    || budget.actual_image_units != amount_i64(actual.image_units)
                    || budget.actual_cost_microunits != amount_i64(actual.cost_microunits)
                    || budget.actual_runs != amount_i64(actual.runs)
                    || budget.reconciled_at.is_none()
                {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                }
                let usage = tx
                    .query::<AiUsageEntryRecord>()
                    .filter(AiUsageEntryRecordWhereInput {
                        budget_reservation_id: Some(UuidFilter {
                            eq: Some(budget.id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .internal_limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                let [usage] = usage.as_slice() else {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                };
                if usage.run_id != Some(submission.run_id)
                    || usage.provider_kind != "openai"
                    || usage.provider_model != submission.provider_model
                    || Some(usage.input_tokens) != budget.actual_input_tokens
                    || Some(usage.cached_input_tokens) != budget.actual_cached_input_tokens
                    || Some(usage.output_tokens) != budget.actual_output_tokens
                    || Some(usage.tool_units) != budget.actual_tool_units
                    || Some(usage.image_units) != budget.actual_image_units
                    || usage.cost_microunits != budget.actual_cost_microunits
                {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                }
                let run = tx
                    .find_by_id::<AiRunRecord>(&submission.run_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                if run.state != run_state.as_str()
                    || run.attempt_id != Some(submission.attempt_id)
                    || run.lease_generation != submission.lease_generation
                    || run.lease_owner.is_some()
                    || run.lease_expires_at.is_some()
                    || run.lease_heartbeat_at.is_some()
                    || run.next_attempt_at.is_some()
                    || run.error_code.as_deref() != safe_error_code
                    || run.latest_checkpoint_id != expected_message_id
                {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                }
                let outcomes = tx
                    .query::<AiRunAttemptOutcomeRecord>()
                    .filter(AiRunAttemptOutcomeRecordWhereInput {
                        attempt_id: Some(UuidFilter {
                            eq: Some(submission.attempt_id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .internal_limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                let [outcome] = outcomes.as_slice() else {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                };
                if outcome.run_id != submission.run_id
                    || outcome.lease_generation != submission.lease_generation
                    || outcome.final_state != run_state.as_str()
                    || outcome.provider_response_id != submission.provider_response_id
                {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                }
                if let Some(message_id) = expected_message_id {
                    validate_existing_background_output(tx, &submission, &run, message_id).await?;
                }
                let processed = tx
                    .query::<AiProviderWebhookReceiptRecord>()
                    .filter(background_receipt_filter(
                        &submission,
                        submission
                            .provider_response_id
                            .as_deref()
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?,
                        "processed",
                        Some(submission.run_id),
                        Some(submission.attempt_id),
                    ))
                    .internal_limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                if processed.len() > 1
                    || processed.first().is_some_and(|receipt| {
                        receipt.provider_event_kind != expected_receipt_kind(observation.status())
                            || receipt.processed_at.is_none()
                    })
                {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                }
                Ok(())
            })
        })
        .await
}

async fn validate_existing_background_output(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    submission: &AiProviderBackgroundSubmissionRecord,
    run: &AiRunRecord,
    message_id: Uuid,
) -> Result<(), OrmPublicError> {
    let message = tx
        .find_by_id::<AiMessageRecord>(&message_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    let checkpoints = tx
        .query::<AiRunCheckpointRecord>()
        .filter(AiRunCheckpointRecordWhereInput {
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
    let [checkpoint] = checkpoints.as_slice() else {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    };
    let blocks = tx
        .query::<AiMessageBlockRecord>()
        .filter(AiMessageBlockRecordWhereInput {
            message_id: Some(UuidFilter {
                eq: Some(message_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(
            message
                .block_count
                .checked_add(1)
                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?,
        )
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let event = tx
        .find_by_id::<AiSessionEventRecord>(&background_terminal_identity(
            submission.id,
            "session-event",
        ))
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    let inbox = tx
        .find_by_id::<AiInboxEventRecord>(&background_terminal_identity(
            submission.id,
            "inbox-event",
        ))
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    if message.session_id != submission.session_id
        || message.run_id != Some(submission.run_id)
        || message.message_role != "assistant"
        || message.provider_kind.as_deref() != Some("openai")
        || message.provider_model.as_deref() != Some(submission.provider_model.as_str())
        || message.completion_state != "complete"
        || message.finalized_at.is_none()
        || message.content_purged_at.is_some()
        || message.block_count <= 0
        || usize::try_from(message.block_count).ok() != Some(blocks.len())
        || blocks.iter().enumerate().any(|(index, block)| {
            block.block_index != i64::try_from(index).unwrap_or(-1)
                || block.message_id != message_id
        })
        || checkpoint.run_id != submission.run_id
        || checkpoint.attempt_id != submission.attempt_id
        || checkpoint.lease_generation != submission.lease_generation
        || checkpoint.checkpoint_kind != "assistant_output_persisted"
        || checkpoint.provider_response_id != submission.provider_response_id
        || checkpoint.budget_reservation_id != Some(submission.budget_reservation_id)
        || checkpoint.assistant_message_id != Some(message_id)
        || checkpoint.protected_state.is_some()
        || checkpoint.checkpoint_hash
            != crate::orm_runs::final_output_checkpoint_hash(
                AiRunId(submission.run_id),
                submission.attempt_id,
                submission.lease_generation,
                message_id,
                submission.provider_response_id.as_deref(),
                submission.budget_reservation_id,
            )
        || event.session_id != submission.session_id
        || event.event_type != "assistant_message_completed"
        || event.run_id != Some(submission.run_id)
        || event.causation_id != Some(run.input_message_id.to_string())
        || inbox.session_id != Some(submission.session_id)
        || inbox.event_type != "assistant_message_completed"
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

fn amount_i64(value: u64) -> Option<i64> {
    i64::try_from(value).ok()
}
