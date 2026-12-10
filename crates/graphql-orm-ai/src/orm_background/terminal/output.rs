//! Protected assistant output, checkpoint, event, and inbox persistence for completed background responses.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use time::OffsetDateTime;

use crate::AiOrmBackend;
use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::orm_runs::PreparedProviderOutput;
use crate::persistence::{
    AiMessageBlockRecord, AiMessageRecord, AiProviderBackgroundSubmissionRecord,
    AiRunCheckpointRecord, AiRunRecord, AiSessionEventRecord, AiSessionRecord,
    AiSessionRecordWhereInput, CreateAiMessageBlockRecordInput, CreateAiMessageRecordInput,
    CreateAiRunCheckpointRecordInput, CreateAiSessionEventRecordInput, UpdateAiSessionRecordInput,
};
use crate::{AiRunId, AiScope};

use super::validation::background_terminal_identity;

pub(super) async fn persist_background_provider_output(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    submission: &AiProviderBackgroundSubmissionRecord,
    run: &AiRunRecord,
    output: PreparedProviderOutput,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    let session = tx
        .find_by_id::<AiSessionRecord>(&submission.session_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    if output.blocks.is_empty()
        || output.message_id != background_terminal_identity(submission.id, "assistant-message")
        || output.event_id != background_terminal_identity(submission.id, "session-event")
        || output.inbox_event_id != background_terminal_identity(submission.id, "inbox-event")
        || output.provider_kind != "openai"
        || output.provider_model != submission.provider_model
        || output.provider_response_id.as_deref() != submission.provider_response_id.as_deref()
        || output.budget_reservation_id != submission.budget_reservation_id
        || output.correlation_id != submission.id.to_string()
        || session.state != "active"
        || session.deleted_at.is_some()
        || session.owner_principal_kind != output.expected_owner_principal_kind
        || session.owner_subject != output.expected_owner_subject
        || session.scope_kind != output.expected_scope_kind
        || session.scope_id != output.expected_scope_id
        || session.tenant_id != output.expected_tenant_id
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let expected_checkpoint_hash = crate::orm_runs::final_output_checkpoint_hash(
        AiRunId(submission.run_id),
        submission.attempt_id,
        submission.lease_generation,
        output.message_id,
        submission.provider_response_id.as_deref(),
        submission.budget_reservation_id,
    );
    if output.checkpoint_hash != expected_checkpoint_hash {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let message_sequence = session
        .message_head
        .checked_add(1)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let event_sequence = session
        .stream_head
        .checked_add(1)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    if !matches!(
        tx.compare_and_swap::<AiSessionRecord>(
            &session.id,
            session.row_version,
            AiSessionRecordWhereInput::default(),
            UpdateAiSessionRecordInput {
                message_head: Some(message_sequence),
                stream_head: Some(event_sequence),
                last_activity_at: Some(now.unix_timestamp()),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?,
        ConditionalUpdateOutcome::Updated(_)
    ) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    tx.insert::<AiMessageRecord>(CreateAiMessageRecordInput {
        id: output.message_id,
        session_id: session.id,
        sequence: message_sequence,
        message_role: "assistant".to_owned(),
        author_principal_kind: None,
        author_subject: None,
        client_message_id: None,
        content_hash: None,
        run_id: Some(submission.run_id),
        provider_kind: Some(output.provider_kind),
        provider_model: Some(output.provider_model),
        protected_preview: Some(output.protected_preview),
        block_count: i64::try_from(output.blocks.len())
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InvalidInput))?,
        completion_state: "complete".to_owned(),
        finalized_at: Some(now.unix_timestamp()),
        content_purged_at: None,
    })
    .await
    .map_err(OrmPublicError::from)?;
    tx.insert::<AiRunCheckpointRecord>(CreateAiRunCheckpointRecordInput {
        id: output.message_id,
        run_id: submission.run_id,
        attempt_id: submission.attempt_id,
        lease_generation: submission.lease_generation,
        checkpoint_kind: "assistant_output_persisted".to_owned(),
        provider_response_id: output.provider_response_id,
        budget_reservation_id: Some(submission.budget_reservation_id),
        assistant_message_id: Some(output.message_id),
        protected_state: None,
        checkpoint_hash: output.checkpoint_hash,
    })
    .await
    .map_err(OrmPublicError::from)?;
    for (block_index, block) in output.blocks.into_iter().enumerate() {
        tx.insert::<AiMessageBlockRecord>(CreateAiMessageBlockRecordInput {
            id: block.id,
            message_id: output.message_id,
            block_index: i64::try_from(block_index)
                .map_err(|_| OrmPublicError::new(OrmErrorCode::InvalidInput))?,
            block_kind: block.kind,
            protected_content: block.protected_content,
            byte_count: block.byte_count,
            line_count: block.line_count,
        })
        .await
        .map_err(OrmPublicError::from)?;
    }
    tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
        id: output.event_id,
        session_id: session.id,
        sequence: event_sequence,
        event_type: "assistant_message_completed".to_owned(),
        run_id: Some(submission.run_id),
        causation_id: Some(run.input_message_id.to_string()),
        correlation_id: output.correlation_id,
        protected_payload: output.protected_event,
    })
    .await
    .map_err(OrmPublicError::from)?;
    tx.queue_event(crate::AiSessionWakeup {
        session_id: session.id,
        sequence: event_sequence,
    });
    append_inbox_event(
        tx,
        PreparedAiInboxEvent {
            id: output.inbox_event_id,
            principal_kind: output.expected_owner_principal_kind,
            principal_subject: output.expected_owner_subject,
            scope: AiScope {
                kind: output.expected_scope_kind,
                id: output.expected_scope_id,
                tenant_id: output.expected_tenant_id,
            },
            session_id: session.id,
            event_type: "assistant_message_completed".to_owned(),
            protected_payload: output.protected_inbox_event,
            created_at: now.unix_timestamp(),
        },
    )
    .await?;
    Ok(())
}
