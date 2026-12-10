//! Webhook receipt event-kind expectations and invariant validation for background runs.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};

use crate::ProviderBackgroundStatus;
use crate::persistence::{AiProviderBackgroundSubmissionRecord, AiProviderWebhookReceiptRecord};

pub(in crate::orm_background) fn expected_receipt_kind(
    status: ProviderBackgroundStatus,
) -> &'static str {
    match status {
        ProviderBackgroundStatus::Completed => "response_completed",
        ProviderBackgroundStatus::Failed => "response_failed",
        ProviderBackgroundStatus::Incomplete => "response_incomplete",
        ProviderBackgroundStatus::Cancelled => "response_cancelled",
        ProviderBackgroundStatus::Queued | ProviderBackgroundStatus::InProgress => "nonterminal",
    }
}

pub(super) fn validate_background_receipt(
    receipt: &AiProviderWebhookReceiptRecord,
    submission: &AiProviderBackgroundSubmissionRecord,
    expected_state: &str,
    expected_match: bool,
) -> Result<(), OrmPublicError> {
    let provider_response_id = submission
        .provider_response_id
        .as_deref()
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let (receipt_key, receipt_id) = crate::providers::webhook_receipt_identity(
        &receipt.provider_profile_id,
        &receipt.provider_event_id,
    );
    let valid_kind = matches!(
        receipt.provider_event_kind.as_str(),
        "response_completed" | "response_failed" | "response_incomplete" | "response_cancelled"
    );
    if receipt.id != receipt_id
        || receipt.receipt_key != receipt_key
        || receipt.provider_kind != "openai"
        || receipt.provider_profile_id != submission.provider_profile_id
        || receipt.provider_event_id.trim().is_empty()
        || receipt.provider_event_id.len() > 200
        || !valid_kind
        || receipt.provider_created_at <= 0
        || receipt.provider_response_id.as_deref() != Some(provider_response_id)
        || !receipt.signature_verified
        || receipt.state != expected_state
        || receipt.safe_error_code.is_some()
        || receipt.received_at <= 0
        || receipt.processed_at.is_some()
        || receipt.row_version < 0
        || expected_match
            != (receipt.run_id == Some(submission.run_id)
                && receipt.attempt_id == Some(submission.attempt_id))
        || (!expected_match && (receipt.run_id.is_some() || receipt.attempt_id.is_some()))
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}
