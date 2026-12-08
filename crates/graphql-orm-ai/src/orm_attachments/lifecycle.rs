use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{IntFilter, StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use graphql_orm::graphql::pagination::ValidatedKeysetConnection;
use secrecy::SecretString;
use serde_json::json;
use uuid::Uuid;

use super::service::OrmAiAttachmentService;
use super::support::{
    attachment_view, is_attachment_owner, sanitize_filename, scope_hash, session_scope, token_hash,
};
use crate::orm_support::{map_orm, map_transaction, page_input, principal_identity};
use crate::persisted_state::{
    AttachmentProcessingState, AttachmentQuarantineState, AttachmentScanState,
};
use crate::persistence::{
    AiAttachmentRecord, AiAttachmentRecordWhereInput, AiSessionEventRecord, AiSessionRecord,
    AiSessionRecordWhereInput, CreateAiAttachmentRecordInput, CreateAiSessionEventRecordInput,
    UpdateAiAttachmentRecordInput, UpdateAiSessionRecordInput,
};
use crate::{
    AiAttachmentConnection, AiAttachmentEdge, AiAttachmentService, AiAttachmentUploadTicket,
    AiAttachmentView, AiError, AiSessionAction, AiSessionId, AiSessionWakeup,
    CreateAiAttachmentUploadInput, valid_mime,
};

#[async_trait]
impl AiAttachmentService for OrmAiAttachmentService {
    async fn attachments(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        page: ValidatedKeysetConnection,
    ) -> Result<AiAttachmentConnection, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        self.visible_session(principal, session_id, AiSessionAction::Read)
            .await?;
        let (kind, subject) = principal_identity(principal);
        let connection = {
            let filter = AiAttachmentRecordWhereInput {
                owner_principal_kind: Some(StringFilter {
                    eq: Some(kind),
                    ..Default::default()
                }),
                owner_subject: Some(StringFilter {
                    eq: Some(subject.to_owned()),
                    ..Default::default()
                }),
                session_id: Some(UuidFilter {
                    eq: Some(session_id.0),
                    ..Default::default()
                }),
                deleted_at: Some(IntFilter {
                    is_null: Some(true),
                    ..Default::default()
                }),
                ..Default::default()
            };
            crate::orm_read_bounds::keyset_window(
                self.database.pagination_config().max_limit,
                page_input(&page, false),
                move |chunk| {
                    AiAttachmentRecord::keyset_connection_page(
                        &self.database,
                        filter.clone(),
                        chunk,
                    )
                },
            )
        }
        .await
        .map_err(map_orm)?;
        Ok(AiAttachmentConnection {
            edges: connection
                .edges
                .into_iter()
                .map(|edge| AiAttachmentEdge {
                    node: attachment_view(&edge.node),
                    cursor: edge.cursor,
                })
                .collect(),
            page_info: connection.page_info,
        })
    }

    async fn create_upload(
        &self,
        principal: &AuthPrincipal,
        input: CreateAiAttachmentUploadInput,
    ) -> Result<AiAttachmentUploadTicket, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        let expected_byte_count = u64::try_from(input.expected_byte_count).map_err(|_| {
            AiError::InvalidInput("invalid attachment expected byte count".to_owned())
        })?;
        if expected_byte_count == 0 || expected_byte_count > self.limits.maximum_attachment_bytes {
            return Err(AiError::InvalidInput(
                "attachment exceeds configured byte limit".to_owned(),
            ));
        }
        if input
            .declared_mime
            .as_deref()
            .is_some_and(|value| !valid_mime(value))
        {
            return Err(AiError::InvalidInput(
                "invalid declared attachment MIME".to_owned(),
            ));
        }
        let safe_filename = sanitize_filename(&input.filename, self.limits.maximum_filename_bytes)?;
        let session = self
            .visible_session(
                principal,
                AiSessionId(input.session_id),
                AiSessionAction::Write,
            )
            .await?;
        if session.state != "active" {
            return Err(AiError::Conflict);
        }
        let scope = session_scope(&session);
        let attachment_id = Uuid::new_v4();
        let token_value = format!(
            "att.{}.{}.{}",
            attachment_id,
            Uuid::new_v4(),
            Uuid::new_v4()
        );
        let token = SecretString::from(token_value.clone());
        let token_hash = token_hash(&token_value);
        let scope_hash = scope_hash(&scope);
        let blob_reference = format!(
            "ai-attachments/quarantine/{scope_hash}/{attachment_id}/{}",
            Uuid::new_v4()
        );
        let now = self.clock.now().unix_timestamp();
        let expires_at = now
            .checked_add(self.limits.upload_ticket_ttl.whole_seconds())
            .ok_or(AiError::InvalidConfiguration(
                "attachment ticket expiry overflow".to_owned(),
            ))?;
        let event_id = Uuid::new_v4();
        let protected_event = self
            .protect_event(
                principal,
                &scope,
                event_id,
                json!({
                    "formatVersion": 1,
                    "attachmentId": attachment_id,
                    "safeFilename": safe_filename,
                    "declaredMime": input.declared_mime,
                    "expectedByteCount": input.expected_byte_count,
                    "uploadExpiresAt": expires_at,
                }),
            )
            .await?;
        let (owner_kind, owner_subject) = principal_identity(principal);
        let owner_subject = owner_subject.to_owned();
        let session_id = session.id;
        let declared_mime = input.declared_mime;
        let safe_filename_for_insert = safe_filename.clone();
        let attachment = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = tx
                        .find_by_id::<AiSessionRecord>(&session_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if current.owner_principal_kind != owner_kind
                        || current.owner_subject != owner_subject
                        || current.state != "active"
                        || current.deleted_at.is_some()
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let event_sequence = current
                        .stream_head
                        .checked_add(1)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let session_update = tx
                        .compare_and_swap::<AiSessionRecord>(
                            &session_id,
                            current.row_version,
                            AiSessionRecordWhereInput::default(),
                            UpdateAiSessionRecordInput {
                                stream_head: Some(event_sequence),
                                last_activity_at: Some(now),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(session_update, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let record = tx
                        .insert::<AiAttachmentRecord>(CreateAiAttachmentRecordInput {
                            id: attachment_id,
                            owner_principal_kind: owner_kind,
                            owner_subject,
                            session_id,
                            message_id: None,
                            blob_reference: None,
                            quarantine_blob_reference: Some(blob_reference),
                            safe_filename: safe_filename_for_insert,
                            declared_mime,
                            detected_mime: None,
                            expected_byte_count: Some(input.expected_byte_count),
                            byte_count: None,
                            sha256: None,
                            upload_token_hash: Some(token_hash),
                            upload_expires_at: Some(expires_at),
                            quarantine_state: AttachmentQuarantineState::PendingUpload
                                .as_str()
                                .to_owned(),
                            scan_state: AttachmentScanState::Pending.as_str().to_owned(),
                            processing_state: AttachmentProcessingState::Pending
                                .as_str()
                                .to_owned(),
                            processing_expires_at: None,
                            cleanup_generation: None,
                            cleanup_lease_expires_at: None,
                            cleanup_retry_count: None,
                            cleanup_next_attempt_at: None,
                            scanner_version: None,
                            acceptance_policy_version: None,
                            rejection_code: None,
                            finalized_at: None,
                            deleted_at: None,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                    tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                        id: event_id,
                        session_id,
                        sequence: event_sequence,
                        event_type: "attachment_upload_created".to_owned(),
                        run_id: None,
                        causation_id: Some(attachment_id.to_string()),
                        correlation_id: attachment_id.to_string(),
                        protected_payload: protected_event,
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    tx.queue_event(AiSessionWakeup {
                        session_id,
                        sequence: event_sequence,
                    });
                    Ok(record)
                })
            })
            .await
            .map_err(map_transaction)?;
        Ok(AiAttachmentUploadTicket::new(
            attachment_view(&attachment),
            token,
            expires_at,
        ))
    }

    async fn finalize_upload(
        &self,
        principal: &AuthPrincipal,
        attachment_id: Uuid,
    ) -> Result<AiAttachmentView, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        let attachment = AiAttachmentRecord::find_by_id(&self.database, &attachment_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let session = self
            .visible_session(
                principal,
                AiSessionId(attachment.session_id),
                AiSessionAction::Write,
            )
            .await?;
        if session.state != "active" || !is_attachment_owner(principal, &attachment) {
            return Err(AiError::NotFound);
        }
        if attachment.quarantine_state != AttachmentQuarantineState::Ready.as_str()
            || attachment.scan_state != AttachmentScanState::Clean.as_str()
            || attachment.blob_reference.is_none()
            || attachment.quarantine_blob_reference.is_some()
            || attachment.detected_mime.is_none()
            || attachment.byte_count.is_none()
            || attachment.sha256.is_none()
            || attachment.deleted_at.is_some()
        {
            return Err(AiError::Conflict);
        }
        let scope = session_scope(&session);
        let event_id = Uuid::new_v4();
        let protected_event = self
            .protect_event(
                principal,
                &scope,
                event_id,
                json!({
                    "formatVersion": 1,
                    "attachmentId": attachment.id,
                    "safeFilename": attachment.safe_filename,
                    "detectedMime": attachment.detected_mime,
                    "byteCount": attachment.byte_count,
                    "sha256": attachment.sha256,
                }),
            )
            .await?;
        let (owner_kind, owner_subject) = principal_identity(principal);
        let owner_subject = owner_subject.to_owned();
        let session_id = session.id;
        let expected_attachment_version = attachment.row_version;
        let now = self.clock.now().unix_timestamp();
        let updated = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current_session = tx
                        .find_by_id::<AiSessionRecord>(&session_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if current_session.owner_principal_kind != owner_kind
                        || current_session.owner_subject != owner_subject
                        || current_session.state != "active"
                        || current_session.deleted_at.is_some()
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let event_sequence = current_session
                        .stream_head
                        .checked_add(1)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let attachment_update = tx
                        .compare_and_swap::<AiAttachmentRecord>(
                            &attachment_id,
                            expected_attachment_version,
                            AiAttachmentRecordWhereInput::default(),
                            UpdateAiAttachmentRecordInput {
                                quarantine_state: Some(
                                    AttachmentQuarantineState::Released.as_str().to_owned(),
                                ),
                                processing_state: Some(
                                    AttachmentProcessingState::Complete.as_str().to_owned(),
                                ),
                                processing_expires_at: Some(None),
                                finalized_at: Some(Some(now)),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    let ConditionalUpdateOutcome::Updated(updated) = attachment_update else {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    };
                    let session_update = tx
                        .compare_and_swap::<AiSessionRecord>(
                            &session_id,
                            current_session.row_version,
                            AiSessionRecordWhereInput::default(),
                            UpdateAiSessionRecordInput {
                                stream_head: Some(event_sequence),
                                last_activity_at: Some(now),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(session_update, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                        id: event_id,
                        session_id,
                        sequence: event_sequence,
                        event_type: "attachment_released".to_owned(),
                        run_id: None,
                        causation_id: Some(attachment_id.to_string()),
                        correlation_id: attachment_id.to_string(),
                        protected_payload: protected_event,
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    tx.queue_event(AiSessionWakeup {
                        session_id,
                        sequence: event_sequence,
                    });
                    Ok(updated)
                })
            })
            .await
            .map_err(map_transaction)?;
        Ok(attachment_view(&updated))
    }

    async fn remove_attachment(
        &self,
        principal: &AuthPrincipal,
        attachment_id: Uuid,
    ) -> Result<bool, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        let attachment = AiAttachmentRecord::find_by_id(&self.database, &attachment_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let session = self
            .visible_session(
                principal,
                AiSessionId(attachment.session_id),
                AiSessionAction::Delete,
            )
            .await?;
        if !is_attachment_owner(principal, &attachment) {
            return Err(AiError::NotFound);
        }
        if attachment.message_id.is_some()
            || attachment.quarantine_state == AttachmentQuarantineState::Uploading.as_str()
            || attachment.deleted_at.is_some()
        {
            return Err(AiError::Conflict);
        }
        let scope = session_scope(&session);
        let event_id = Uuid::new_v4();
        let protected_event = self
            .protect_event(
                principal,
                &scope,
                event_id,
                json!({"formatVersion": 1, "attachmentId": attachment_id}),
            )
            .await?;
        let expected_version = attachment.row_version;
        let now = self.clock.now().unix_timestamp();
        let deletion_expires_at = now
            .checked_add(self.limits.upload_processing_ttl.whole_seconds())
            .ok_or_else(|| {
                AiError::InvalidConfiguration("attachment deletion expiry overflow".to_owned())
            })?;
        let deleting = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let outcome = tx
                        .compare_and_swap::<AiAttachmentRecord>(
                            &attachment_id,
                            expected_version,
                            AiAttachmentRecordWhereInput::default(),
                            UpdateAiAttachmentRecordInput {
                                upload_token_hash: Some(None),
                                quarantine_state: Some(
                                    AttachmentQuarantineState::Deleting.as_str().to_owned(),
                                ),
                                processing_state: Some(
                                    AttachmentProcessingState::Deleting.as_str().to_owned(),
                                ),
                                processing_expires_at: Some(Some(deletion_expires_at)),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    match outcome {
                        ConditionalUpdateOutcome::Updated(record) => Ok(record),
                        ConditionalUpdateOutcome::NotFound => Err(OrmPublicError::not_found()),
                        ConditionalUpdateOutcome::Conflict => {
                            Err(OrmPublicError::new(OrmErrorCode::Conflict))
                        }
                    }
                })
            })
            .await
            .map_err(map_transaction)?;
        for reference in [
            deleting.blob_reference.as_deref(),
            deleting.quarantine_blob_reference.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if self
                .blob_store
                .blob_exists(reference)
                .await
                .map_err(|_| AiError::PersistenceFailed)?
            {
                self.blob_store
                    .delete_blob(reference)
                    .await
                    .map_err(|_| AiError::PersistenceFailed)?;
            }
        }
        let (owner_kind, owner_subject) = principal_identity(principal);
        let owner_subject = owner_subject.to_owned();
        let session_id = session.id;
        let deleting_version = deleting.row_version;
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current_session = tx
                        .find_by_id::<AiSessionRecord>(&session_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if current_session.owner_principal_kind != owner_kind
                        || current_session.owner_subject != owner_subject
                        || current_session.deleted_at.is_some()
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let event_sequence = current_session
                        .stream_head
                        .checked_add(1)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let attachment_update = tx
                        .compare_and_swap::<AiAttachmentRecord>(
                            &attachment_id,
                            deleting_version,
                            AiAttachmentRecordWhereInput::default(),
                            UpdateAiAttachmentRecordInput {
                                blob_reference: Some(None),
                                quarantine_blob_reference: Some(None),
                                quarantine_state: Some(
                                    AttachmentQuarantineState::Deleted.as_str().to_owned(),
                                ),
                                processing_state: Some(
                                    AttachmentProcessingState::Complete.as_str().to_owned(),
                                ),
                                processing_expires_at: Some(None),
                                deleted_at: Some(Some(now)),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(attachment_update, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let session_update = tx
                        .compare_and_swap::<AiSessionRecord>(
                            &session_id,
                            current_session.row_version,
                            AiSessionRecordWhereInput::default(),
                            UpdateAiSessionRecordInput {
                                stream_head: Some(event_sequence),
                                last_activity_at: Some(now),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(session_update, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                        id: event_id,
                        session_id,
                        sequence: event_sequence,
                        event_type: "attachment_removed".to_owned(),
                        run_id: None,
                        causation_id: Some(attachment_id.to_string()),
                        correlation_id: attachment_id.to_string(),
                        protected_payload: protected_event,
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    tx.queue_event(AiSessionWakeup {
                        session_id,
                        sequence: event_sequence,
                    });
                    Ok(())
                })
            })
            .await
            .map_err(map_transaction)?;
        Ok(true)
    }
}
