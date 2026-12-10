//! Attachment row validation and cleanup-eligibility predicates for ORM
//! session retention.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use uuid::Uuid;

use crate::persisted_state::{AttachmentProcessingState, AttachmentQuarantineState};
use crate::persistence::AiAttachmentRecord;

pub(crate) fn validate_attachment(
    attachment: &AiAttachmentRecord,
    session_id: Uuid,
) -> Result<(), OrmPublicError> {
    if attachment.id.is_nil()
        || attachment.session_id != session_id
        || attachment.message_id.is_some_and(|id| id.is_nil())
        || attachment.owner_principal_kind.trim().is_empty()
        || attachment.owner_subject.trim().is_empty()
        || attachment.safe_filename.trim().is_empty()
        || attachment.safe_filename.len() > 1_024
        || attachment.quarantine_state.trim().is_empty()
        || attachment.scan_state.trim().is_empty()
        || attachment.processing_state.trim().is_empty()
        || attachment
            .cleanup_generation
            .is_some_and(|value| value <= 0)
        || attachment
            .cleanup_retry_count
            .is_some_and(|value| value < 0)
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}

pub(in crate::orm_session_retention) fn attachment_ready_for_metadata_delete(
    attachment: &AiAttachmentRecord,
) -> bool {
    attachment.deleted_at.is_some()
        && attachment.cleanup_generation.is_some_and(|value| value > 0)
        && attachment.blob_reference.is_none()
        && attachment.quarantine_blob_reference.is_none()
        && attachment.upload_token_hash.is_none()
        && attachment.processing_state == AttachmentProcessingState::Complete.as_str()
        && attachment.processing_expires_at.is_none()
        && attachment.cleanup_lease_expires_at.is_none()
        && attachment.cleanup_next_attempt_at.is_none()
        && matches!(
            AttachmentQuarantineState::from_persisted(&attachment.quarantine_state),
            Some(
                AttachmentQuarantineState::Deleted
                    | AttachmentQuarantineState::Expired
                    | AttachmentQuarantineState::Failed
            )
        )
}

pub(crate) fn attachment_retention_cleanup_pending(attachment: &AiAttachmentRecord) -> bool {
    attachment.quarantine_state == AttachmentQuarantineState::Deleting.as_str()
        && matches!(
            AttachmentProcessingState::from_persisted(&attachment.processing_state),
            Some(
                AttachmentProcessingState::RetentionCleanupRequired
                    | AttachmentProcessingState::CleanupInProgress
                    | AttachmentProcessingState::CleanupBackoff
            )
        )
}

pub(in crate::orm_session_retention) fn attachment_cleanup_pending(
    attachment: &AiAttachmentRecord,
) -> bool {
    attachment_retention_cleanup_pending(attachment)
        || attachment.quarantine_state == AttachmentQuarantineState::Deleting.as_str()
        || matches!(
            AttachmentProcessingState::from_persisted(&attachment.processing_state),
            Some(
                AttachmentProcessingState::CleanupRequired
                    | AttachmentProcessingState::CleanupInProgress
                    | AttachmentProcessingState::CleanupBackoff
                    | AttachmentProcessingState::Deleting
            )
        )
}
