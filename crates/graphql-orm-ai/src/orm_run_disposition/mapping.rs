//! Error and view projection helpers for persisted run dispositions.

use crate::persistence::AiRunFailureDispositionRecord;
use crate::{AiError, AiRunDisposition, AiRunDispositionView};

pub(super) fn disposition_refusal(
    disposition: AiRunDisposition,
    reason: crate::AiRunRetryRefusal,
) -> AiError {
    match disposition {
        AiRunDisposition::Retried => reason.into_error(),
        AiRunDisposition::Acknowledged => AiError::Conflict,
    }
}

pub(super) fn disposition_view(
    record: &AiRunFailureDispositionRecord,
) -> Result<AiRunDispositionView, AiError> {
    Ok(AiRunDispositionView {
        session_id: record.session_id,
        run_id: record.source_run_id,
        client_request_id: record.id,
        disposition: AiRunDisposition::from_persisted(&record.disposition)
            .ok_or(AiError::PersistenceFailed)?,
        retry_run_id: record.retry_run_id,
        input_message_id: record.input_message_id,
        decided_at: record.decided_at,
    })
}
