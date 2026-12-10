//! Cleanup eligibility predicate for attachment artifact records.

use crate::persisted_state::AttachmentArtifactCleanupState;
use crate::persistence::AiAttachmentArtifactRecord;

pub(super) fn is_artifact_cleanup_eligible(record: &AiAttachmentArtifactRecord, now: i64) -> bool {
    match record
        .cleanup_state
        .as_deref()
        .and_then(AttachmentArtifactCleanupState::from_persisted)
    {
        Some(AttachmentArtifactCleanupState::CleanupRequired) => true,
        Some(AttachmentArtifactCleanupState::CleanupBackoff) => record
            .cleanup_next_attempt_at
            .is_some_and(|next_attempt_at| next_attempt_at <= now),
        Some(AttachmentArtifactCleanupState::CleanupInProgress) => record
            .cleanup_lease_expires_at
            .is_some_and(|expires_at| expires_at <= now),
        _ => false,
    }
}
