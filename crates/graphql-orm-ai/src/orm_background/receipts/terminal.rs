//! Terminal webhook receipt commitment and duplicate receipt closure for background runs.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{MutationContext, PredicateUpdateOutcome};
use time::OffsetDateTime;

use crate::AiOrmBackend;
use crate::ProviderBackgroundStatus;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiProviderBackgroundSubmissionRecord, AiProviderWebhookReceiptRecord,
    AiProviderWebhookReceiptRecordKey, AiProviderWebhookReceiptRecordWhereInput,
    UpdateAiProviderWebhookReceiptRecordInput,
};

use super::super::types::MatchedBackgroundReceipt;
use super::query::{BACKGROUND_RECEIPT_ORDER, background_receipt_filter};
use super::validation::{expected_receipt_kind, validate_background_receipt};

pub(in crate::orm_background) async fn commit_matched_terminal_receipt(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    submission: &AiProviderBackgroundSubmissionRecord,
    matched: &MatchedBackgroundReceipt,
    status: ProviderBackgroundStatus,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    let key = AiProviderWebhookReceiptRecordKey {
        id: matched.id,
        provider_kind: matched.provider_kind.clone(),
    };
    let receipt = tx
        .find_by_key::<AiProviderWebhookReceiptRecord>(&key)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    validate_background_receipt(&receipt, submission, "matched_pending", true)?;
    if receipt.provider_event_kind != expected_receipt_kind(status)
        || receipt.provider_event_kind != matched.provider_event_kind
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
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
                state: Some("processed".to_owned()),
                safe_error_code: Some(None),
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
    if updated.state != "processed"
        || updated.safe_error_code.is_some()
        || updated.processed_at != Some(now.unix_timestamp())
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}

pub(in crate::orm_background) async fn close_duplicate_terminal_receipts(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    submission: &AiProviderBackgroundSubmissionRecord,
    status: ProviderBackgroundStatus,
    now: OffsetDateTime,
    maximum: usize,
) -> Result<(), OrmPublicError> {
    let provider_response_id = submission
        .provider_response_id
        .as_deref()
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let limit = maximum
        .checked_add(1)
        .and_then(|value| i64::try_from(value).ok())
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let receipts = tx
        .query::<AiProviderWebhookReceiptRecord>()
        .filter(background_receipt_filter(
            submission,
            provider_response_id,
            "pending_reconciliation",
            None,
            None,
        ))
        .order_by_fields(BACKGROUND_RECEIPT_ORDER)
        .internal_limit(limit)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if receipts.len() > maximum {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    for receipt in receipts {
        validate_background_receipt(&receipt, submission, "pending_reconciliation", false)?;
        let agrees = receipt.provider_event_kind == expected_receipt_kind(status);
        let key = AiProviderWebhookReceiptRecordKey {
            id: receipt.id,
            provider_kind: receipt.provider_kind.clone(),
        };
        let outcome = tx
            .update_if::<AiProviderWebhookReceiptRecord>(
                &key,
                AiProviderWebhookReceiptRecordWhereInput {
                    state: Some(StringFilter {
                        eq: Some("pending_reconciliation".to_owned()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                UpdateAiProviderWebhookReceiptRecordInput {
                    run_id: Some(Some(submission.run_id)),
                    attempt_id: Some(Some(submission.attempt_id)),
                    state: Some(
                        if agrees {
                            "duplicate_terminal"
                        } else {
                            "recovery_required"
                        }
                        .to_owned(),
                    ),
                    safe_error_code: Some(
                        (!agrees).then(|| "provider_terminal_receipt_conflict".to_owned()),
                    ),
                    processed_at: Some(Some(now.unix_timestamp())),
                    ..Default::default()
                },
            )
            .await
            .map_err(OrmPublicError::from)?;
        if !matches!(outcome, PredicateUpdateOutcome::Updated(_)) {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
    }
    Ok(())
}
