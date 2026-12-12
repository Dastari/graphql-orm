use std::collections::BTreeMap;

use graphql_orm_storage::validate_blob_key;

use crate::persistence::{
    AiAttachmentArtifactRecord, AiAttachmentRecord, AiMessageRecord, AiSessionRecord,
};
use crate::{
    AiAttachmentServiceLimits, ProtectedContentEnvelope, valid_mime, valid_safe_reference,
    valid_sha256,
};

use super::policy_audit::valid_principal_kind;

pub(super) const ORM_BACKUP_REDACTED_VALUE: &str = "[graphql-orm:redacted]";

pub(super) fn restored_attachment_is_valid(
    record: &AiAttachmentRecord,
    sessions: &BTreeMap<graphql_orm::uuid::Uuid, Option<AiSessionRecord>>,
    messages: &BTreeMap<graphql_orm::uuid::Uuid, Option<AiMessageRecord>>,
    limits: AiAttachmentServiceLimits,
) -> bool {
    let valid_parent = sessions
        .get(&record.session_id)
        .and_then(Option::as_ref)
        .is_some_and(|session| {
            !session.id.is_nil()
                && session.row_version >= 0
                && matches!(session.state.as_str(), "active" | "archived")
                && session.deleted_at.is_none()
                && session.owner_principal_kind == record.owner_principal_kind
                && session.owner_subject == record.owner_subject
        });
    let valid_message = record.message_id.is_none_or(|message_id| {
        !message_id.is_nil()
            && messages
                .get(&message_id)
                .and_then(Option::as_ref)
                .is_some_and(|message| {
                    message.id == message_id
                        && message.session_id == record.session_id
                        && message.row_version >= 0
                        && message.message_role == "user"
                        && message.author_principal_kind.as_deref()
                            == Some(record.owner_principal_kind.as_str())
                        && message.author_subject.as_deref() == Some(record.owner_subject.as_str())
                        && message.client_message_id.is_some_and(|id| !id.is_nil())
                        && message.completion_state == "complete"
                        && message.finalized_at.is_some()
                        && (record.deleted_at.is_some() || message.content_purged_at.is_none())
                })
    });
    let expected_bytes = record
        .expected_byte_count
        .and_then(|value| u64::try_from(value).ok());
    let observed_bytes = record
        .byte_count
        .and_then(|value| u64::try_from(value).ok());
    let base_valid = !record.id.is_nil()
        && !record.session_id.is_nil()
        && record.row_version >= 0
        && record.created_at > 0
        && valid_parent
        && valid_message
        && valid_principal_kind(&record.owner_principal_kind)
        && valid_safe_subject(&record.owner_subject)
        && valid_restored_filename(&record.safe_filename, limits.maximum_filename_bytes())
        && record.declared_mime.as_deref().is_none_or(valid_mime)
        && record.detected_mime.as_deref().is_none_or(valid_mime)
        && expected_bytes
            .is_none_or(|value| value > 0 && value <= limits.maximum_attachment_bytes())
        && observed_bytes.is_none_or(|value| {
            value > 0
                && value <= limits.maximum_attachment_bytes()
                && expected_bytes.is_none_or(|expected| value == expected)
        })
        && record.sha256.as_deref().is_none_or(valid_sha256)
        && record.upload_token_hash.as_deref().is_none_or(valid_sha256)
        && record
            .blob_reference
            .as_deref()
            .is_none_or(valid_local_object_reference)
        && record
            .quarantine_blob_reference
            .as_deref()
            .is_none_or(valid_local_object_reference)
        && record
            .scanner_version
            .as_deref()
            .is_none_or(|value| valid_safe_reference(value, 128))
        && record
            .acceptance_policy_version
            .as_deref()
            .is_none_or(|value| valid_safe_reference(value, 128))
        && record
            .rejection_code
            .as_deref()
            .is_none_or(|value| valid_safe_reference(value, 128))
        && record
            .upload_expires_at
            .is_none_or(|value| value >= record.created_at)
        && record
            .processing_expires_at
            .is_none_or(|value| value >= record.created_at)
        && record
            .cleanup_lease_expires_at
            .is_none_or(|value| value >= record.created_at)
        && record
            .cleanup_next_attempt_at
            .is_none_or(|value| value >= record.created_at)
        && record
            .finalized_at
            .is_none_or(|value| value >= record.created_at)
        && record
            .deleted_at
            .is_none_or(|value| value >= record.created_at)
        && record.cleanup_generation.is_none_or(|value| value > 0)
        && record.cleanup_retry_count.is_none_or(|value| value >= 0)
        && valid_attachment_cleanup_shape(record);
    if !base_valid {
        return false;
    }

    let has_verifiable_object_metadata = record.blob_reference.is_some()
        && record.quarantine_blob_reference.is_none()
        && record.detected_mime.is_some()
        && observed_bytes.is_some()
        && record.sha256.is_some()
        && record.rejection_code.is_none();
    // Only stable post-restore states can complete this graph. Live upload,
    // scanner, deletion, and cleanup claims require repair first even if an
    // unredacted live database still contains their external references.
    use crate::persisted_state::{
        AttachmentProcessingState as Processing, AttachmentQuarantineState as Quarantine,
        AttachmentScanState as Scan,
    };
    match (
        Quarantine::from_persisted(&record.quarantine_state),
        Scan::from_persisted(&record.scan_state),
        Processing::from_persisted(&record.processing_state),
    ) {
        (Some(Quarantine::Ready), Some(Scan::Clean), Some(Processing::Ready)) => {
            record.message_id.is_none()
                && has_verifiable_object_metadata
                && expected_bytes.is_some()
                && record.scanner_version.is_some()
                && record.acceptance_policy_version.is_some()
                && record.upload_token_hash.is_none()
                && record.upload_expires_at.is_some()
                && record.finalized_at.is_none()
                && record.deleted_at.is_none()
        }
        (Some(Quarantine::Released), Some(Scan::Clean), Some(Processing::Complete)) => {
            // Schema 0.14 deliberately left upload expiry and the new scanner
            // provenance columns nullable for pre-intake finalized rows. Their
            // clean/released state, object digest, owner, and parents remain
            // independently verifiable without fabricating migration data.
            has_verifiable_object_metadata
                && record.upload_token_hash.is_none()
                && record.finalized_at.is_some()
                && record.deleted_at.is_none()
        }
        (Some(Quarantine::Rejected), Some(Scan::Rejected), Some(Processing::Complete))
        | (Some(Quarantine::Failed), Some(Scan::Failed), Some(Processing::Complete)) => {
            record.message_id.is_none()
                && record.upload_token_hash.is_none()
                && record.rejection_code.is_some()
                && record.finalized_at.is_none()
                && record.deleted_at.is_none()
                && record.blob_reference.is_none()
                && record.quarantine_blob_reference.is_none()
        }
        (Some(Quarantine::Expired), Some(Scan::Failed), Some(Processing::Complete)) => {
            record.message_id.is_none()
                && record.blob_reference.is_none()
                && record.quarantine_blob_reference.is_none()
                && record.upload_token_hash.is_none()
                && record.rejection_code.is_some()
                && record.finalized_at.is_none()
                && record.cleanup_generation.is_some_and(|value| value > 0)
                && record.deleted_at.is_some()
        }
        (
            Some(Quarantine::Deleted),
            Some(Scan::Pending | Scan::Clean | Scan::Rejected | Scan::Failed),
            Some(Processing::Complete),
        ) => {
            record.blob_reference.is_none()
                && record.quarantine_blob_reference.is_none()
                && record.upload_token_hash.is_none()
                && record.deleted_at.is_some()
        }
        _ => false,
    }
}

fn valid_attachment_cleanup_shape(record: &AiAttachmentRecord) -> bool {
    use crate::persisted_state::AttachmentProcessingState as Processing;
    let state = Processing::from_persisted(&record.processing_state);
    match state {
        Some(Processing::Pending | Processing::Scanning | Processing::Ready) => {
            record.processing_expires_at.is_some() == (state == Some(Processing::Scanning))
                && record.cleanup_generation.is_none()
                && record.cleanup_lease_expires_at.is_none()
                && record.cleanup_retry_count.is_none()
                && record.cleanup_next_attempt_at.is_none()
        }
        Some(Processing::Deleting) => {
            record.processing_expires_at.is_some()
                && record.cleanup_generation.is_none()
                && record.cleanup_lease_expires_at.is_none()
                && record.cleanup_next_attempt_at.is_none()
        }
        Some(Processing::CleanupRequired | Processing::RetentionCleanupRequired) => {
            record.processing_expires_at.is_none()
                && record.cleanup_generation.is_none()
                && record.cleanup_lease_expires_at.is_none()
                && record.cleanup_retry_count.is_none()
                && record.cleanup_next_attempt_at.is_none()
        }
        Some(Processing::CleanupInProgress) => {
            record.processing_expires_at.is_none()
                && record.cleanup_generation.is_some()
                && record.cleanup_lease_expires_at.is_some()
                && record.cleanup_next_attempt_at.is_none()
        }
        Some(Processing::CleanupBackoff) => {
            record.processing_expires_at.is_none()
                && record.cleanup_generation.is_some()
                && record.cleanup_lease_expires_at.is_none()
                && record.cleanup_retry_count.is_some_and(|value| value > 0)
                && record.cleanup_next_attempt_at.is_some()
        }
        Some(Processing::Complete) => {
            record.processing_expires_at.is_none()
                && record.cleanup_lease_expires_at.is_none()
                && record.cleanup_next_attempt_at.is_none()
        }
        _ => false,
    }
}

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

fn valid_restored_filename(value: &str, maximum: usize) -> bool {
    !value.is_empty()
        && value.len() <= maximum
        && value != "."
        && value != ".."
        && value.trim_matches([' ', '.']) == value
        && !value
            .chars()
            .any(|character| character.is_control() || matches!(character, '/' | '\\' | ':'))
}

fn valid_safe_subject(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}

fn valid_local_object_reference(value: &str) -> bool {
    value != ORM_BACKUP_REDACTED_VALUE
        && valid_safe_reference(value, 4_096)
        && validate_blob_key(value).is_ok()
}
