//! Row-level validation for restored attachment artifact records.

use super::helpers::valid_local_object_reference;
use super::types::ORM_BACKUP_REDACTED_VALUE;
use crate::persistence::AiAttachmentArtifactRecord;
use crate::{ProtectedContentEnvelope, valid_mime, valid_sha256};

pub(super) fn restored_attachment_artifact_is_valid(record: &AiAttachmentArtifactRecord) -> bool {
    let has_content = record.blob_reference.is_some()
        || record.protected_content.is_some()
        || record.provider_reference.is_some();
    !record.id.is_nil()
        && !record.attachment_id.is_nil()
        && record.row_version >= 0
        && record.created_at > 0
        && record
            .deleted_at
            .is_none_or(|value| value >= record.created_at)
        && record.detected_mime.as_deref().is_none_or(valid_mime)
        && record.sha256.as_deref().is_none_or(valid_sha256)
        && record
            .provider_reference
            .as_deref()
            .is_none_or(|value| value != ORM_BACKUP_REDACTED_VALUE)
        && record
            .blob_reference
            .as_deref()
            .is_none_or(valid_local_object_reference)
        && record.protected_content.as_ref().is_none_or(|value| {
            serde_json::from_value::<ProtectedContentEnvelope>(value.clone()).is_ok()
        })
        && crate::orm_session_retention::validate_attachment_artifact(record, record.attachment_id)
            .is_ok()
        && match record.cleanup_state.as_deref() {
            None => {
                has_content
                    && record.deleted_at.is_none()
                    && record.cleanup_generation.is_none()
                    && record.cleanup_lease_expires_at.is_none()
                    && record.cleanup_retry_count.is_none()
                    && record.cleanup_next_attempt_at.is_none()
                    && (record.blob_reference.is_none() || record.sha256.is_some())
            }
            Some(state)
                if state
                    == crate::persisted_state::AttachmentArtifactCleanupState::Complete
                        .as_str() =>
            {
                !has_content && record.deleted_at.is_some()
            }
            Some(_) => false,
        }
}
