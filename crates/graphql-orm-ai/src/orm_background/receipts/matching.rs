//! Webhook receipt matching and binding for background runs.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{MutationContext, PredicateUpdateOutcome};

use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiAuditEventRecord, AiProviderBackgroundSubmissionRecord, AiProviderWebhookReceiptRecord,
    AiProviderWebhookReceiptRecordKey, AiProviderWebhookReceiptRecordWhereInput,
    CreateAiAuditEventRecordInput, UpdateAiProviderWebhookReceiptRecordInput,
};

use super::super::types::MatchedBackgroundReceipt;
use super::query::{BACKGROUND_RECEIPT_ORDER, background_receipt_filter};
use super::validation::validate_background_receipt;

pub(in crate::orm_background) async fn match_background_receipt(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    submission: &AiProviderBackgroundSubmissionRecord,
    maximum_scan: usize,
) -> Result<Option<MatchedBackgroundReceipt>, OrmPublicError> {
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
    match matched.as_slice() {
        [receipt] => {
            validate_background_receipt(receipt, submission, "matched_pending", true)?;
            return Ok(Some(matched_receipt(receipt)));
        }
        [] => {}
        _ => return Err(OrmPublicError::new(OrmErrorCode::InternalError)),
    }

    let pending = tx
        .query::<AiProviderWebhookReceiptRecord>()
        .filter(background_receipt_filter(
            submission,
            provider_response_id,
            "pending_reconciliation",
            None,
            None,
        ))
        .order_by_fields(BACKGROUND_RECEIPT_ORDER)
        .internal_limit(
            i64::try_from(maximum_scan)
                .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?,
        )
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let Some(receipt) = pending.first() else {
        return Ok(None);
    };
    validate_background_receipt(receipt, submission, "pending_reconciliation", false)?;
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
                run_id: Some(UuidFilter {
                    is_null: Some(true),
                    ..Default::default()
                }),
                attempt_id: Some(UuidFilter {
                    is_null: Some(true),
                    ..Default::default()
                }),
                ..Default::default()
            },
            UpdateAiProviderWebhookReceiptRecordInput {
                run_id: Some(Some(submission.run_id)),
                attempt_id: Some(Some(submission.attempt_id)),
                state: Some("matched_pending".to_owned()),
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
    validate_background_receipt(&updated, submission, "matched_pending", true)?;
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "system".to_owned(),
        actor_subject: submission
            .reconciliation_owner
            .clone()
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?,
        action: "match_provider_webhook_receipt".to_owned(),
        resource_kind: "ai_provider_webhook_receipt".to_owned(),
        resource_reference: updated.id.to_string(),
        outcome: "matched_pending".to_owned(),
        reason_code: "exact_background_submission_bound".to_owned(),
        correlation_id: submission.id.to_string(),
        causation_id: Some(submission.run_id.to_string()),
        policy_version: Some("provider-background-reconciliation-v1".to_owned()),
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(Some(matched_receipt(&updated)))
}

fn matched_receipt(receipt: &AiProviderWebhookReceiptRecord) -> MatchedBackgroundReceipt {
    MatchedBackgroundReceipt {
        id: receipt.id,
        provider_kind: receipt.provider_kind.clone(),
        provider_event_kind: receipt.provider_event_kind.clone(),
    }
}
