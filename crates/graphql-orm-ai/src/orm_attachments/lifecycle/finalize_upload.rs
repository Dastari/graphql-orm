//! Scanned-attachment readiness verification and release finalization.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use serde_json::json;
use uuid::Uuid;

use super::super::service::OrmAiAttachmentService;
use super::super::support::{attachment_view, is_attachment_owner, session_scope};
use crate::orm_support::{map_orm, map_transaction, principal_identity};
use crate::persisted_state::{
    AttachmentProcessingState, AttachmentQuarantineState, AttachmentScanState,
};
use crate::persistence::{
    AiAttachmentRecord, AiAttachmentRecordWhereInput, AiSessionEventRecord, AiSessionRecord,
    AiSessionRecordWhereInput, CreateAiSessionEventRecordInput, UpdateAiAttachmentRecordInput,
    UpdateAiSessionRecordInput,
};
use crate::{AiAttachmentView, AiError, AiSessionAction, AiSessionId, AiSessionWakeup};

impl OrmAiAttachmentService {
    pub(super) async fn finalize_attachment_upload(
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
}
