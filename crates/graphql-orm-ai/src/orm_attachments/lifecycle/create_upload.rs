//! Attachment upload validation, ticket issuance, and quarantine reservation.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use secrecy::SecretString;
use serde_json::json;
use uuid::Uuid;

use super::super::service::OrmAiAttachmentService;
use super::super::support::{
    attachment_view, sanitize_filename, scope_hash, session_scope, token_hash,
};
use crate::orm_support::{map_transaction, principal_identity};
use crate::persisted_state::{
    AttachmentProcessingState, AttachmentQuarantineState, AttachmentScanState,
};
use crate::persistence::{
    AiAttachmentRecord, AiSessionEventRecord, AiSessionRecord, AiSessionRecordWhereInput,
    CreateAiAttachmentRecordInput, CreateAiSessionEventRecordInput, UpdateAiSessionRecordInput,
};
use crate::{
    AiAttachmentUploadTicket, AiError, AiSessionAction, AiSessionId, AiSessionWakeup,
    CreateAiAttachmentUploadInput, valid_mime,
};

impl OrmAiAttachmentService {
    pub(super) async fn create_upload_ticket(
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
}
