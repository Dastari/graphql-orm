//! Top-level user message submission entrypoint and idempotent state-machine transaction.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::super::service::OrmAiSessionService;
use super::prepare::PreparedUserMessage;
use super::records::insert_user_message_records;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_transaction;
use crate::persisted_state::{AttachmentQuarantineState, AttachmentScanState};
use crate::persistence::{
    AiAttachmentRecord, AiMessageRecord, AiMessageRecordWhereInput, AiSessionRecord,
    AiSessionRecordWhereInput, UpdateAiSessionRecordInput,
};
use crate::{AiError, SendAiMessageInput, SendAiMessagePayload};

impl OrmAiSessionService {
    pub(in crate::orm_sessions) async fn send_message_impl(
        &self,
        principal: &AuthPrincipal,
        input: SendAiMessageInput,
    ) -> Result<SendAiMessagePayload, AiError> {
        let admitted = self
            .validate_and_admit_message_session(principal, &input)
            .await?;
        let prepared = self
            .prepare_user_message(principal, input, admitted)
            .await?;
        self.persist_user_message(prepared).await
    }

    async fn persist_user_message(
        &self,
        prepared: PreparedUserMessage,
    ) -> Result<SendAiMessagePayload, AiError> {
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let existing = tx
                        .query::<AiMessageRecord>()
                        .filter(AiMessageRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(prepared.session_id),
                                ..Default::default()
                            }),
                            client_message_id: Some(UuidFilter {
                                eq: Some(prepared.client_message_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_one()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if let Some(existing) = existing {
                        if existing.content_hash.as_deref() != Some(prepared.content_hash.as_str())
                        {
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
                            reference_notices: prepared.reference_notices,
                        });
                    }

                    let current = tx
                        .find_by_id::<AiSessionRecord>(&prepared.session_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if current.owner_principal_kind != prepared.principal_kind
                        || current.owner_subject != prepared.principal_subject
                    {
                        return Err(OrmPublicError::not_found());
                    }
                    if current.state != "active"
                        || current.execution_selection != prepared.execution_selection
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    for attachment_id in &prepared.attachments {
                        let attachment = tx
                            .find_by_id::<AiAttachmentRecord>(attachment_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if attachment.owner_principal_kind != prepared.principal_kind
                            || attachment.owner_subject != prepared.principal_subject
                            || attachment.session_id != prepared.session_id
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
                                last_activity_at: Some(prepared.now),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }

                    insert_user_message_records(
                        tx,
                        &current,
                        message_sequence,
                        event_sequence,
                        prepared,
                    )
                    .await
                })
            })
            .await
            .map_err(map_transaction)
    }
}
