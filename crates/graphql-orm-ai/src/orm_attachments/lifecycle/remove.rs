//! Two-phase attachment deletion, external blob cleanup, and tombstone commit.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use serde_json::json;
use uuid::Uuid;

use super::super::service::OrmAiAttachmentService;
use super::super::support::{is_attachment_owner, session_scope};
use crate::orm_support::{map_orm, map_transaction, principal_identity};
use crate::persisted_state::{AttachmentProcessingState, AttachmentQuarantineState};
use crate::persistence::{
    AiAttachmentRecord, AiAttachmentRecordWhereInput, AiSessionEventRecord, AiSessionRecord,
    AiSessionRecordWhereInput, CreateAiSessionEventRecordInput, UpdateAiAttachmentRecordInput,
    UpdateAiSessionRecordInput,
};
use crate::{AiError, AiSessionAction, AiSessionId, AiSessionWakeup};

impl OrmAiAttachmentService {
    pub(super) async fn remove_attachment_record(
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
