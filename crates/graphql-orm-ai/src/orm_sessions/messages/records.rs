//! Transactional record writes for a newly admitted user message and queued run.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::MutationContext;

use super::prepare::PreparedUserMessage;
use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::persistence::{
    AiAttachmentRecord, AiMessageBlockRecord, AiMessageRecord, AiRunRecord, AiSessionEventRecord,
    AiSessionRecord, AiSessionTitleWorkRecord, CreateAiMessageBlockRecordInput,
    CreateAiMessageRecordInput, CreateAiRunRecordInput, CreateAiSessionEventRecordInput,
    CreateAiSessionTitleWorkRecordInput, UpdateAiAttachmentRecordInput,
};
use crate::{AiOrmBackend, AiSessionWakeup, SendAiMessagePayload};

pub(super) async fn insert_user_message_records(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    current: &AiSessionRecord,
    message_sequence: i64,
    event_sequence: i64,
    prepared: PreparedUserMessage,
) -> Result<SendAiMessagePayload, OrmPublicError> {
    let PreparedUserMessage {
        session_id,
        client_message_id,
        scope,
        execution_selection: _,
        principal_kind,
        principal_subject,
        principal_reference,
        message_id,
        block_id,
        run_id,
        event_id,
        inbox_event_id,
        content_hash,
        reference_notices,
        reference_blocks,
        protected_preview,
        protected_content,
        protected_event,
        protected_inbox_event,
        line_count,
        byte_count,
        attachments,
        now,
    } = prepared;

    tx.insert::<AiMessageRecord>(CreateAiMessageRecordInput {
        id: message_id,
        session_id,
        sequence: message_sequence,
        message_role: "user".to_owned(),
        author_principal_kind: Some(principal_kind.clone()),
        author_subject: Some(principal_subject.clone()),
        client_message_id: Some(client_message_id),
        content_hash: Some(content_hash),
        run_id: Some(run_id),
        provider_kind: None,
        provider_model: None,
        protected_preview: Some(protected_preview),
        block_count: i64::try_from(reference_blocks.len())
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InvalidInput))?
            .saturating_add(1),
        completion_state: "complete".to_owned(),
        finalized_at: Some(now),
        content_purged_at: None,
    })
    .await
    .map_err(OrmPublicError::from)?;
    tx.insert::<AiMessageBlockRecord>(CreateAiMessageBlockRecordInput {
        id: block_id,
        message_id,
        block_index: 0,
        block_kind: "text".to_owned(),
        protected_content,
        byte_count,
        line_count,
    })
    .await
    .map_err(OrmPublicError::from)?;
    for (position, (id, protected_content, byte_count)) in reference_blocks.into_iter().enumerate()
    {
        let block_index = i64::try_from(position)
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InvalidInput))?
            .saturating_add(1);
        tx.insert::<AiMessageBlockRecord>(CreateAiMessageBlockRecordInput {
            id,
            message_id,
            block_index,
            block_kind: crate::AI_ENTITY_REFERENCE_BLOCK_KIND.to_owned(),
            protected_content,
            byte_count,
            line_count: 1,
        })
        .await
        .map_err(OrmPublicError::from)?;
    }
    tx.insert::<AiRunRecord>(CreateAiRunRecordInput {
        recovery_epoch_id: None,
        execution_selection: current.execution_selection.clone(),
        id: run_id,
        session_id,
        input_message_id: message_id,
        principal_reference: principal_reference.clone(),
        state: "queued".to_owned(),
        attempt_id: None,
        lease_owner: None,
        lease_generation: 0,
        lease_expires_at: None,
        lease_heartbeat_at: None,
        retry_count: 0,
        next_attempt_at: Some(now),
        error_code: None,
        latest_checkpoint_id: None,
        cancellation_request_id: None,
        cancellation_requested_at: None,
        recovery_examined_at: 0,
    })
    .await
    .map_err(OrmPublicError::from)?;
    if current.message_head == 0 {
        tx.insert::<AiSessionTitleWorkRecord>(CreateAiSessionTitleWorkRecordInput {
            id: session_id,
            session_id,
            input_message_id: message_id,
            principal_reference,
            expected_title_revision: current.title_revision,
            state: "queued".to_owned(),
            lease_owner: None,
            lease_generation: 0,
            lease_expires_at: None,
            retry_count: 0,
            next_attempt_at: Some(now),
            error_code: None,
            result_title_hash: None,
            completed_at: None,
        })
        .await
        .map_err(OrmPublicError::from)?;
    }
    tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
        id: event_id,
        session_id,
        sequence: event_sequence,
        event_type: "message_queued".to_owned(),
        run_id: Some(run_id),
        causation_id: Some(client_message_id.to_string()),
        correlation_id: client_message_id.to_string(),
        protected_payload: protected_event,
    })
    .await
    .map_err(OrmPublicError::from)?;
    tx.queue_event(AiSessionWakeup {
        session_id,
        sequence: event_sequence,
    });
    append_inbox_event(
        tx,
        PreparedAiInboxEvent {
            id: inbox_event_id,
            principal_kind,
            principal_subject,
            scope,
            session_id,
            event_type: "message_queued".to_owned(),
            protected_payload: protected_inbox_event,
            created_at: now,
        },
    )
    .await?;
    crate::orm_support::heap_future(|| {
        crate::orm_session_triage::on_user_input_queued(tx, current, now)
    })
    .await?;
    for attachment_id in attachments {
        let updated = tx
            .update_by_id::<AiAttachmentRecord>(
                &attachment_id,
                UpdateAiAttachmentRecordInput {
                    message_id: Some(Some(message_id)),
                    ..Default::default()
                },
            )
            .await
            .map_err(OrmPublicError::from)?;
        if updated.is_none() {
            return Err(OrmPublicError::not_found());
        }
    }
    Ok(SendAiMessagePayload {
        message_id,
        run_id,
        reference_notices,
    })
}
