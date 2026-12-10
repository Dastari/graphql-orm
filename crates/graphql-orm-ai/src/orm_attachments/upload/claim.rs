use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;

use super::super::service::OrmAiAttachmentService;
use super::super::support::{constant_time_hash_eq, session_scope, token_hash};
use crate::orm_support::{map_orm, map_transaction, principal_identity};
use crate::persisted_state::{AttachmentProcessingState, AttachmentQuarantineState};
use crate::persistence::{
    AiAttachmentRecord, AiAttachmentRecordWhereInput, UpdateAiAttachmentRecordInput,
};
use crate::{AiError, AiScope, AiSessionAction, AiSessionId};

impl OrmAiAttachmentService {
    pub(super) async fn claim_upload(
        &self,
        principal: &AuthPrincipal,
        attachment_id: Uuid,
        token: &SecretString,
    ) -> Result<(AiAttachmentRecord, AiScope), AiError> {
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
        let scope = session_scope(&session);
        let (kind, subject) = principal_identity(principal);
        let subject = subject.to_owned();
        let token_hash = token_hash(token.expose_secret());
        let now = self.clock.now().unix_timestamp();
        let processing_expires_at = now
            .checked_add(self.limits.upload_processing_ttl.whole_seconds())
            .ok_or_else(|| {
                AiError::InvalidConfiguration("attachment processing expiry overflow".to_owned())
            })?;
        let updated = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = tx
                        .find_by_id::<AiAttachmentRecord>(&attachment_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    let current_hash = current
                        .upload_token_hash
                        .as_deref()
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    if current.owner_principal_kind != kind
                        || current.owner_subject != subject
                        || current.session_id != session.id
                        || current.quarantine_state
                            != AttachmentQuarantineState::PendingUpload.as_str()
                        || current.deleted_at.is_some()
                        || current
                            .upload_expires_at
                            .is_none_or(|expires_at| expires_at <= now)
                        || !constant_time_hash_eq(current_hash, &token_hash)
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let outcome = tx
                        .compare_and_swap::<AiAttachmentRecord>(
                            &attachment_id,
                            current.row_version,
                            AiAttachmentRecordWhereInput::default(),
                            UpdateAiAttachmentRecordInput {
                                upload_token_hash: Some(None),
                                quarantine_state: Some(
                                    AttachmentQuarantineState::Uploading.as_str().to_owned(),
                                ),
                                processing_state: Some(
                                    AttachmentProcessingState::Scanning.as_str().to_owned(),
                                ),
                                processing_expires_at: Some(Some(processing_expires_at)),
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
        Ok((updated, scope))
    }
}
