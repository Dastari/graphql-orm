//! Matched webhook receipt recovery closure for background runs.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{MutationContext, PredicateUpdateOutcome};
use time::OffsetDateTime;

use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiProviderBackgroundSubmissionRecord, AiProviderWebhookReceiptRecord,
    AiProviderWebhookReceiptRecordKey, AiProviderWebhookReceiptRecordWhereInput,
    UpdateAiProviderWebhookReceiptRecordInput,
};

use super::query::{BACKGROUND_RECEIPT_ORDER, background_receipt_filter};
use super::validation::validate_background_receipt;

pub(in crate::orm_background) async fn close_matched_receipt_recovery(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    submission: &AiProviderBackgroundSubmissionRecord,
    safe_error_code: &str,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    let provider_response_id = submission
        .provider_response_id
        .as_deref()
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let matched = tx
        .query::<AiProviderWebhookReceiptRecord>()
        .filter(background_receipt_filter(
            submission,
            provider_response_id,
            "matched_pending",
            Some(submission.run_id),
            Some(submission.attempt_id),
        ))
        .order_by_fields(BACKGROUND_RECEIPT_ORDER)
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let receipt = match matched.as_slice() {
        [] => return Ok(()),
        [receipt] => receipt,
        _ => return Err(OrmPublicError::new(OrmErrorCode::InternalError)),
    };
    validate_background_receipt(receipt, submission, "matched_pending", true)?;
    let key = AiProviderWebhookReceiptRecordKey {
        id: receipt.id,
        provider_kind: receipt.provider_kind.clone(),
    };
    let outcome = tx
        .update_if::<AiProviderWebhookReceiptRecord>(
            &key,
            AiProviderWebhookReceiptRecordWhereInput {
                state: Some(StringFilter {
                    eq: Some("matched_pending".to_owned()),
                    ..Default::default()
                }),
                run_id: Some(UuidFilter {
                    eq: Some(submission.run_id),
                    ..Default::default()
                }),
                attempt_id: Some(UuidFilter {
                    eq: Some(submission.attempt_id),
                    ..Default::default()
                }),
                ..Default::default()
            },
            UpdateAiProviderWebhookReceiptRecordInput {
                state: Some("recovery_required".to_owned()),
                safe_error_code: Some(Some(safe_error_code.to_owned())),
                processed_at: Some(Some(now.unix_timestamp())),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    let updated = match outcome {
        PredicateUpdateOutcome::Updated(updated) => updated,
        PredicateUpdateOutcome::NotFound | PredicateUpdateOutcome::PredicateConflict => {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
    };
    if updated.state != "recovery_required"
        || updated.safe_error_code.as_deref() != Some(safe_error_code)
        || updated.processed_at != Some(now.unix_timestamp())
        || updated.run_id != Some(submission.run_id)
        || updated.attempt_id != Some(submission.attempt_id)
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}
