use crate::AiError;
use crate::orm_session_retention::attachment_retention_cleanup_pending;
use crate::persisted_state::{AttachmentProcessingState, AttachmentQuarantineState};
use crate::persistence::AiAttachmentRecord;

pub(super) fn is_cleanup_eligible(record: &AiAttachmentRecord, now: i64) -> bool {
    let retention_cleanup = attachment_retention_cleanup_pending(record);
    if (record.message_id.is_some() || record.deleted_at.is_some()) && !retention_cleanup {
        return false;
    }
    match AttachmentProcessingState::from_persisted(&record.processing_state) {
        Some(
            AttachmentProcessingState::CleanupRequired
            | AttachmentProcessingState::RetentionCleanupRequired,
        ) => true,
        Some(AttachmentProcessingState::CleanupBackoff) => record
            .cleanup_next_attempt_at
            .is_some_and(|next_attempt_at| next_attempt_at <= now),
        Some(AttachmentProcessingState::CleanupInProgress) => record
            .cleanup_lease_expires_at
            .is_some_and(|expires_at| expires_at <= now),
        _ => match AttachmentQuarantineState::from_persisted(&record.quarantine_state) {
            Some(AttachmentQuarantineState::PendingUpload) => record
                .upload_expires_at
                .is_some_and(|expires_at| expires_at <= now),
            Some(AttachmentQuarantineState::Uploading) => record
                .processing_expires_at
                .or(record.upload_expires_at)
                .is_some_and(|expires_at| expires_at <= now),
            Some(AttachmentQuarantineState::Deleting) => record
                .processing_expires_at
                .is_none_or(|expires_at| expires_at <= now),
            _ => false,
        },
    }
}

pub(in crate::orm_attachments) fn cleanup_retry_facts(
    retry_count: Option<i64>,
    now: i64,
) -> Result<(i64, i64), AiError> {
    let next_retry_count = retry_count
        .unwrap_or(0)
        .checked_add(1)
        .ok_or(AiError::PersistenceFailed)?;
    let retry_shift = u32::try_from(next_retry_count.min(6)).unwrap_or(6);
    let retry_delay_seconds = 60_i64.checked_shl(retry_shift).unwrap_or(3_600).min(3_600);
    let next_attempt_at = now
        .checked_add(retry_delay_seconds)
        .ok_or(AiError::PersistenceFailed)?;
    Ok((next_retry_count, next_attempt_at))
}
