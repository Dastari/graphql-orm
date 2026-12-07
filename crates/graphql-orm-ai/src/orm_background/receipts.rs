//! Webhook receipt matching, terminal processing, and recovery closure for background runs.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{MutationContext, OrderDirection, PredicateUpdateOutcome};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::AiOrmBackend;
use crate::ProviderBackgroundStatus;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiAuditEventRecord, AiProviderBackgroundSubmissionRecord, AiProviderWebhookReceiptRecord,
    AiProviderWebhookReceiptRecordKey, AiProviderWebhookReceiptRecordOrderByInput,
    AiProviderWebhookReceiptRecordWhereInput, CreateAiAuditEventRecordInput,
    UpdateAiProviderWebhookReceiptRecordInput,
};

use super::types::MatchedBackgroundReceipt;

pub(super) fn expected_receipt_kind(status: ProviderBackgroundStatus) -> &'static str {
    match status {
        ProviderBackgroundStatus::Completed => "response_completed",
        ProviderBackgroundStatus::Failed => "response_failed",
        ProviderBackgroundStatus::Incomplete => "response_incomplete",
        ProviderBackgroundStatus::Cancelled => "response_cancelled",
        ProviderBackgroundStatus::Queued | ProviderBackgroundStatus::InProgress => "nonterminal",
    }
}

pub(super) async fn commit_matched_terminal_receipt(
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

pub(super) async fn close_duplicate_terminal_receipts(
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
        .order_by(background_receipt_order())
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

pub(super) async fn close_matched_receipt_recovery(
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
        .order_by(background_receipt_order())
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

pub(super) async fn match_background_receipt(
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
        .order_by(background_receipt_order())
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
        .order_by(background_receipt_order())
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

pub(super) fn background_receipt_filter(
    submission: &AiProviderBackgroundSubmissionRecord,
    provider_response_id: &str,
    state: &str,
    run_id: Option<Uuid>,
    attempt_id: Option<Uuid>,
) -> AiProviderWebhookReceiptRecordWhereInput {
    AiProviderWebhookReceiptRecordWhereInput {
        provider_kind: Some(StringFilter {
            eq: Some("openai".to_owned()),
            ..Default::default()
        }),
        provider_profile_id: Some(StringFilter {
            eq: Some(submission.provider_profile_id.clone()),
            ..Default::default()
        }),
        provider_response_id: Some(StringFilter {
            eq: Some(provider_response_id.to_owned()),
            ..Default::default()
        }),
        run_id: run_id.map(|run_id| UuidFilter {
            eq: Some(run_id),
            ..Default::default()
        }),
        attempt_id: attempt_id.map(|attempt_id| UuidFilter {
            eq: Some(attempt_id),
            ..Default::default()
        }),
        state: Some(StringFilter {
            eq: Some(state.to_owned()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn background_receipt_order() -> AiProviderWebhookReceiptRecordOrderByInput {
    AiProviderWebhookReceiptRecordOrderByInput {
        received_at: Some(OrderDirection::Asc),
        provider_event_id: Some(OrderDirection::Asc),
        id: Some(OrderDirection::Asc),
    }
}

fn validate_background_receipt(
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

fn matched_receipt(receipt: &AiProviderWebhookReceiptRecord) -> MatchedBackgroundReceipt {
    MatchedBackgroundReceipt {
        id: receipt.id,
        provider_kind: receipt.provider_kind.clone(),
        provider_event_kind: receipt.provider_event_kind.clone(),
    }
}
