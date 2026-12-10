//! Attachment artifact validation and cleanup-eligibility predicates for ORM
//! session retention.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use uuid::Uuid;

use crate::persisted_state::AttachmentArtifactCleanupState;
use crate::persistence::AiAttachmentArtifactRecord;

pub(crate) fn validate_attachment_artifact(
    artifact: &AiAttachmentArtifactRecord,
    attachment_id: Uuid,
) -> Result<(), OrmPublicError> {
    let cleanup_state = artifact
        .cleanup_state
        .as_deref()
        .and_then(AttachmentArtifactCleanupState::from_persisted);
    if artifact.id.is_nil()
        || artifact.attachment_id != attachment_id
        || artifact.artifact_kind.trim().is_empty()
        || artifact.artifact_kind.len() > 128
        || artifact.artifact_kind.chars().any(char::is_control)
        || artifact.byte_count < 0
        || artifact.blob_reference.as_ref().is_some_and(|value| {
            value.trim().is_empty() || value.len() > 4_096 || value.chars().any(char::is_control)
        })
        || artifact.provider_reference.as_ref().is_some_and(|value| {
            value.trim().is_empty() || value.len() > 4_096 || value.chars().any(char::is_control)
        })
        || artifact.provider_reference.is_some() != artifact.provider_kind.is_some()
        || artifact.provider_reference.is_some() != artifact.provider_profile_id.is_some()
        || artifact.provider_kind.as_deref().is_some_and(|value| {
            !matches!(
                value,
                "openai"
                    | "anthropic"
                    | "xai"
                    | "ollama"
                    | "openai_compatible"
                    | "local_harness"
                    | "chat_completions"
            )
        })
        || artifact.provider_profile_id.as_ref().is_some_and(|value| {
            value.trim().is_empty() || value.len() > 200 || value.chars().any(char::is_control)
        })
        || artifact
            .cleanup_generation
            .is_some_and(|generation| generation <= 0)
        || artifact
            .cleanup_retry_count
            .is_some_and(|retry_count| retry_count < 0)
        || artifact
            .provider_delete_attempts
            .is_some_and(|count| count <= 0)
        || artifact.provider_delete_requested_at.is_some()
            != artifact.provider_delete_attempts.is_some()
        || (cleanup_state == Some(AttachmentArtifactCleanupState::CleanupUnconfirmed)
            && artifact.provider_delete_attempts.is_none())
        || (artifact.provider_expires_at.is_some() && artifact.provider_reference.is_none())
        || (artifact.cleanup_state.is_some() && cleanup_state.is_none())
        || (cleanup_state == Some(AttachmentArtifactCleanupState::CleanupRequired)
            && (artifact.deleted_at.is_some()
                || artifact.cleanup_lease_expires_at.is_some()
                || artifact.cleanup_next_attempt_at.is_some()))
        || (cleanup_state == Some(AttachmentArtifactCleanupState::CleanupInProgress)
            && (artifact.deleted_at.is_some()
                || artifact.cleanup_generation.is_none()
                || artifact.cleanup_lease_expires_at.is_none()
                || artifact.cleanup_next_attempt_at.is_some()))
        || (cleanup_state == Some(AttachmentArtifactCleanupState::CleanupBackoff)
            && (artifact.deleted_at.is_some()
                || artifact.cleanup_generation.is_none()
                || artifact.cleanup_lease_expires_at.is_some()
                || artifact
                    .cleanup_retry_count
                    .is_none_or(|retry_count| retry_count <= 0)
                || artifact.cleanup_next_attempt_at.is_none()))
        || (cleanup_state == Some(AttachmentArtifactCleanupState::Complete)
            && (artifact.provider_kind.is_some()
                || artifact.provider_profile_id.is_some()
                || artifact.provider_reference.is_some()))
        || (matches!(
            cleanup_state,
            Some(
                AttachmentArtifactCleanupState::Complete
                    | AttachmentArtifactCleanupState::CleanupUnconfirmed
            )
        ) && (artifact.blob_reference.is_some()
            || artifact.protected_content.is_some()
            || artifact.provider_expires_at.is_some()
            || artifact.deleted_at.is_none()
            || artifact.cleanup_generation.is_none()
            || artifact.cleanup_lease_expires_at.is_some()
            || artifact.cleanup_next_attempt_at.is_some()))
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}

pub(in crate::orm_session_retention) fn attachment_artifact_ready_for_metadata_delete(
    artifact: &AiAttachmentArtifactRecord,
) -> bool {
    matches!(
        artifact
            .cleanup_state
            .as_deref()
            .and_then(AttachmentArtifactCleanupState::from_persisted),
        Some(
            AttachmentArtifactCleanupState::Complete
                | AttachmentArtifactCleanupState::CleanupUnconfirmed
        )
    ) && artifact
        .cleanup_generation
        .is_some_and(|generation| generation > 0)
        && artifact.blob_reference.is_none()
        && artifact.protected_content.is_none()
        && artifact.provider_kind.is_none()
        && artifact.provider_profile_id.is_none()
        && artifact.provider_reference.is_none()
        && artifact.provider_expires_at.is_none()
        && artifact.cleanup_lease_expires_at.is_none()
        && artifact.cleanup_next_attempt_at.is_none()
        && artifact.deleted_at.is_some()
}

pub(in crate::orm_session_retention) fn attachment_artifact_cleanup_pending(
    artifact: &AiAttachmentArtifactRecord,
) -> bool {
    matches!(
        artifact
            .cleanup_state
            .as_deref()
            .and_then(AttachmentArtifactCleanupState::from_persisted),
        Some(
            AttachmentArtifactCleanupState::CleanupRequired
                | AttachmentArtifactCleanupState::CleanupInProgress
                | AttachmentArtifactCleanupState::CleanupBackoff
        )
    )
}
