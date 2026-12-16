//! Transactional state-machine persistence for message submission.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::super::service::OrmAiSessionService;
use super::prepare::PreparedMessageSubmission;
use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_transaction;
use crate::persisted_state::{AttachmentQuarantineState, AttachmentScanState};
use crate::persistence::{
    AiAttachmentRecord, AiMessageBlockRecord, AiMessageRecord, AiMessageRecordWhereInput,
    AiRunRecord, AiSessionEventRecord, AiSessionRecord, AiSessionRecordWhereInput,
    AiSessionTitleWorkRecord, CreateAiMessageBlockRecordInput, CreateAiMessageRecordInput,
    CreateAiRunRecordInput, CreateAiSessionEventRecordInput, CreateAiSessionTitleWorkRecordInput,
    UpdateAiAttachmentRecordInput, UpdateAiSessionRecordInput,
};
use crate::{AiError, AiSessionWakeup, SendAiMessagePayload};

impl OrmAiSessionService {
    pub(super) async fn persist_message_submission(
        &self,
        prepared: PreparedMessageSubmission,
    ) -> Result<SendAiMessagePayload, AiError> {
        let PreparedMessageSubmission {
            session_id,
            client_message_id,
            content_hash,
            execution_selection,
            principal_kind,
            principal_subject,
            scope,
            attachments,
            message_id,
            block_id,
            run_id,
            event_id,
            inbox_event_id,
            protected_preview,
            protected_content,
            protected_event,
            protected_inbox_event,
            reference_blocks,
            reference_notices,
            principal_reference,
            byte_count,
            line_count,
            now,
        } = prepared;

        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let existing = tx
                        .query::<AiMessageRecord>()
                        .filter(AiMessageRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            client_message_id: Some(UuidFilter {
                                eq: Some(client_message_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_one()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if let Some(existing) = existing {
                        if existing.content_hash.as_deref() != Some(content_hash.as_str()) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let Some(run_id) = existing.run_id else {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        };
                        // The stored message is unchanged. The notices are
                        // the caller's current ones: a notice describes what a
                        // reference resolves to now, and nothing resolved is
                        // stored to replay.
                        return Ok(SendAiMessagePayload {
                            message_id: existing.id,
                            run_id,
                            reference_notices,
                        });
                    }

                    let current = tx
                        .find_by_id::<AiSessionRecord>(&session_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if current.owner_principal_kind != principal_kind
                        || current.owner_subject != principal_subject
                    {
                        return Err(OrmPublicError::not_found());
                    }
                    if current.state != "active"
                        || current.execution_selection != execution_selection
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    for attachment_id in &attachments {
                        let attachment = tx
                            .find_by_id::<AiAttachmentRecord>(attachment_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if attachment.owner_principal_kind != principal_kind
                            || attachment.owner_subject != principal_subject
                            || attachment.session_id != session_id
                            || attachment.deleted_at.is_some()
                            || attachment.quarantine_state
                                != AttachmentQuarantineState::Released.as_str()
                            || AttachmentScanState::from_persisted(&attachment.scan_state)
                                != Some(AttachmentScanState::Clean)
                        {
                            return Err(OrmPublicError::not_found());
                        }
                    }

                    let message_sequence = current.message_head.saturating_add(1);
                    let event_sequence = current.stream_head.saturating_add(1);
                    let outcome = tx
                        .compare_and_swap::<AiSessionRecord>(
                            &current.id,
                            current.row_version,
                            AiSessionRecordWhereInput::default(),
                            UpdateAiSessionRecordInput {
                                message_head: Some(message_sequence),
                                stream_head: Some(event_sequence),
                                last_activity_at: Some(now),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }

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
                    for (position, (id, protected_content, byte_count)) in
                        reference_blocks.into_iter().enumerate()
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
                        effect_free_generation: None,
                        assistant_output_generation: None,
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
                        tx.insert::<AiSessionTitleWorkRecord>(
                            CreateAiSessionTitleWorkRecordInput {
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
                            },
                        )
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
                            principal_kind: principal_kind.clone(),
                            principal_subject: principal_subject.clone(),
                            scope,
                            session_id,
                            event_type: "message_queued".to_owned(),
                            protected_payload: protected_inbox_event,
                            created_at: now,
                        },
                    )
                    .await?;
                    crate::orm_support::heap_future(|| {
                        crate::orm_session_triage::on_user_input_queued(tx, &current, now)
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
                })
            })
            .await
            .map_err(map_transaction)
    }
}
