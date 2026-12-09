//! Background submission and reconciliation record state validation helpers.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::orm_runs::validate_worker_id;
use crate::persistence::AiProviderBackgroundSubmissionRecord;
use crate::sha256::valid_sha256_any_case;

use super::super::types::{
    AiOpenAiBackgroundReconciliationClaim, BackgroundSubmissionState,
    MAXIMUM_STORED_RESPONSE_WINDOW, MAXIMUM_TEMPORARY_RESPONSE_WINDOW,
};
use super::identity::{submission_identity_from_parts, valid_provider_status, valid_response_id};

pub(in crate::orm_background) fn validate_expired_submission(
    submission: &AiProviderBackgroundSubmissionRecord,
    now: OffsetDateTime,
    maximum_retries: u32,
) -> Result<(), OrmPublicError> {
    let state = BackgroundSubmissionState::from_persisted(&submission.state)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let next_attempt_at = submission
        .reconciliation_next_attempt_at
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let deadline = submission
        .reconciliation_deadline
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let submitted_at = submission
        .submitted_at
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let provider_response_id = submission
        .provider_response_id
        .as_deref()
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let provider_status = submission
        .provider_status
        .as_deref()
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let provider_store = submission
        .provider_store
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let provider_created_at = submission
        .provider_created_at
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let maximum_window = if provider_store {
        MAXIMUM_STORED_RESPONSE_WINDOW
    } else {
        MAXIMUM_TEMPORARY_RESPONSE_WINDOW
    };
    let maximum_deadline = provider_created_at
        .min(submitted_at)
        .checked_add(maximum_window.whole_seconds())
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let (submission_key, submission_id) = submission_identity_from_parts(
        submission.run_id,
        submission.attempt_id,
        submission.lease_generation,
        &submission.provider_profile_id,
        &submission.provider_model,
        &submission.request_hash,
        submission.budget_reservation_id,
        &submission.egress_manifest_hash,
    );
    let state_fields_valid = match state {
        BackgroundSubmissionState::WaitingProvider => {
            submission.reconciliation_owner.is_none()
                && submission.reconciliation_lease_expires_at.is_none()
                && submission.retrieval_egress_decision_id.is_none()
        }
        BackgroundSubmissionState::Reconciling => {
            submission.reconciliation_generation > 0
                && submission
                    .reconciliation_owner
                    .as_deref()
                    .is_some_and(|owner| validate_worker_id(owner).is_ok())
                && submission.reconciliation_lease_expires_at == Some(next_attempt_at)
                && next_attempt_at <= deadline
        }
        BackgroundSubmissionState::Prepared
        | BackgroundSubmissionState::Completed
        | BackgroundSubmissionState::Failed
        | BackgroundSubmissionState::Cancelled
        | BackgroundSubmissionState::RecoveryRequired => false,
    };
    if submission.id != submission_id
        || submission.submission_key != submission_key
        || submission.provider_kind != "openai"
        || submission.provider_profile_id.trim().is_empty()
        || submission.provider_profile_id.len() > 200
        || submission.provider_model.trim().is_empty()
        || submission.provider_model.len() > 1_024
        || submission.maximum_output_tokens <= 0
        || !valid_sha256_any_case(&submission.request_hash)
        || !valid_sha256_any_case(&submission.egress_manifest_hash)
        || !valid_response_id(provider_response_id)
        || !valid_provider_status(provider_status)
        || submission.created_at <= 0
        || provider_created_at <= 0
        || submitted_at <= 0
        || submitted_at < submission.created_at
        || next_attempt_at < submitted_at
        || deadline > now.unix_timestamp()
        || deadline <= submitted_at
        || deadline > maximum_deadline
        || submission.safe_error_code.is_some()
        || submission.reconciliation_generation < 0
        || submission.reconciliation_retry_count < 0
        || submission.reconciliation_retry_count > submission.reconciliation_generation
        || u32::try_from(submission.reconciliation_retry_count)
            .map_or(true, |count| count > maximum_retries)
        || submission.reconciled_at.is_some()
        || submission.terminal_message_id.is_some()
        || submission.row_version < 1
        || !state_fields_valid
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}

pub(in crate::orm_background) fn validate_claimable_submission(
    submission: &AiProviderBackgroundSubmissionRecord,
    now: OffsetDateTime,
    maximum_retries: u32,
) -> Result<(), OrmPublicError> {
    let state = BackgroundSubmissionState::from_persisted(&submission.state)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let next_attempt_at = submission
        .reconciliation_next_attempt_at
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let deadline = submission
        .reconciliation_deadline
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let submitted_at = submission
        .submitted_at
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let provider_response_id = submission
        .provider_response_id
        .as_deref()
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let provider_status = submission
        .provider_status
        .as_deref()
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let provider_store = submission
        .provider_store
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let provider_created_at = submission
        .provider_created_at
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let maximum_window = if provider_store {
        MAXIMUM_STORED_RESPONSE_WINDOW
    } else {
        MAXIMUM_TEMPORARY_RESPONSE_WINDOW
    };
    let maximum_deadline = provider_created_at
        .min(submitted_at)
        .checked_add(maximum_window.whole_seconds())
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let (submission_key, submission_id) = submission_identity_from_parts(
        submission.run_id,
        submission.attempt_id,
        submission.lease_generation,
        &submission.provider_profile_id,
        &submission.provider_model,
        &submission.request_hash,
        submission.budget_reservation_id,
        &submission.egress_manifest_hash,
    );
    if submission.id != submission_id
        || submission.submission_key != submission_key
        || submission.provider_kind != "openai"
        || submission.provider_profile_id.trim().is_empty()
        || submission.provider_profile_id.len() > 200
        || submission.provider_model.trim().is_empty()
        || submission.provider_model.len() > 1_024
        || submission.maximum_output_tokens <= 0
        || !valid_sha256_any_case(&submission.request_hash)
        || !valid_sha256_any_case(&submission.egress_manifest_hash)
        || !valid_response_id(provider_response_id)
        || !valid_provider_status(provider_status)
        || submission.created_at <= 0
        || provider_created_at <= 0
        || submitted_at <= 0
        || submitted_at < submission.created_at
        || next_attempt_at < submitted_at
        || next_attempt_at > now.unix_timestamp()
        || deadline <= now.unix_timestamp()
        || deadline <= submitted_at
        || deadline > maximum_deadline
        || submission.safe_error_code.is_some()
        || submission.reconciliation_generation < 0
        || submission.reconciliation_retry_count < 0
        || submission.reconciliation_retry_count > submission.reconciliation_generation
        || u32::try_from(submission.reconciliation_retry_count)
            .map_or(true, |count| count > maximum_retries)
        || submission.reconciled_at.is_some()
        || submission.terminal_message_id.is_some()
        || submission.row_version < 1
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    match state {
        BackgroundSubmissionState::WaitingProvider
            if submission.reconciliation_owner.is_none()
                && submission.reconciliation_lease_expires_at.is_none()
                && submission.retrieval_egress_decision_id.is_none()
                && ((submission.reconciliation_generation == 0
                    && submission.reconciliation_retry_count == 0)
                    || (submission.reconciliation_generation > 0
                        && submission.reconciliation_retry_count > 0)) =>
        {
            Ok(())
        }
        BackgroundSubmissionState::Reconciling
            if submission.reconciliation_generation > 0
                && submission
                    .reconciliation_owner
                    .as_deref()
                    .is_some_and(|owner| validate_worker_id(owner).is_ok())
                && submission.reconciliation_lease_expires_at == Some(next_attempt_at)
                && next_attempt_at <= now.unix_timestamp() =>
        {
            Ok(())
        }
        BackgroundSubmissionState::Prepared
        | BackgroundSubmissionState::WaitingProvider
        | BackgroundSubmissionState::Reconciling
        | BackgroundSubmissionState::Completed
        | BackgroundSubmissionState::Failed
        | BackgroundSubmissionState::Cancelled
        | BackgroundSubmissionState::RecoveryRequired => {
            Err(OrmPublicError::new(OrmErrorCode::InternalError))
        }
    }
}

pub(in crate::orm_background) fn validate_active_reconciliation_record(
    submission: &AiProviderBackgroundSubmissionRecord,
    worker_id: &str,
    generation: i64,
    retrieval_egress_decision_id: Option<Uuid>,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    let expiry = submission
        .reconciliation_lease_expires_at
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    if BackgroundSubmissionState::from_persisted(&submission.state)
        != Some(BackgroundSubmissionState::Reconciling)
        || submission.reconciliation_owner.as_deref() != Some(worker_id)
        || submission.reconciliation_generation != generation
        || submission.reconciliation_next_attempt_at != Some(expiry)
        || expiry <= now.unix_timestamp()
        || submission
            .reconciliation_deadline
            .is_none_or(|deadline| expiry > deadline)
        || submission.safe_error_code.is_some()
        || submission.reconciled_at.is_some()
        || submission.retrieval_egress_decision_id != retrieval_egress_decision_id
        || submission.terminal_message_id.is_some()
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}

pub(in crate::orm_background) fn validate_current_reconciliation_claim(
    submission: &AiProviderBackgroundSubmissionRecord,
    claim: &AiOpenAiBackgroundReconciliationClaim,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    if submission.id != claim.submission_id
        || submission.submission_key != claim.submission_key
        || submission.session_id != claim.session_id.0
        || submission.run_id != claim.run_id.0
        || submission.attempt_id != claim.attempt_id
        || submission.lease_generation != claim.original_lease_generation
        || submission.provider_profile_id != claim.provider_profile_id
        || submission.provider_model != claim.provider_model
        || u64::try_from(submission.maximum_output_tokens).ok() != Some(claim.maximum_output_tokens)
        || submission.provider_store != Some(claim.provider_store)
        || submission.provider_response_id.as_deref() != Some(claim.provider_response_id.as_str())
        || submission.provider_created_at != Some(claim.provider_created_at)
        || submission.request_hash != claim.request_hash
        || submission.budget_reservation_id != claim.budget_reservation_id.0
        || submission.egress_decision_id != claim.original_egress_decision_id
        || submission.egress_manifest_hash != claim.original_egress_manifest_hash
        || submission.retrieval_egress_decision_id != claim.retrieval_egress_decision_id
        || submission.reconciliation_owner.as_deref() != Some(&claim.worker_id)
        || submission.reconciliation_generation != claim.reconciliation_generation
        || submission.reconciliation_lease_expires_at
            != Some(claim.reconciliation_lease_expires_at.unix_timestamp())
        || submission.reconciliation_next_attempt_at != submission.reconciliation_lease_expires_at
        || submission.reconciliation_retry_count != i64::from(claim.retry_count)
        || submission.reconciliation_deadline
            != Some(claim.reconciliation_deadline.unix_timestamp())
        || submission.row_version != claim.row_version
        || claim.reconciliation_lease_expires_at <= now
        || claim.reconciliation_deadline <= now
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    validate_active_reconciliation_record(
        submission,
        &claim.worker_id,
        claim.reconciliation_generation,
        claim.retrieval_egress_decision_id,
        now,
    )
}

pub(in crate::orm_background) fn validate_released_reconciliation_record(
    submission: &AiProviderBackgroundSubmissionRecord,
    generation: i64,
    retry_count: i64,
    eligible_at: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    if BackgroundSubmissionState::from_persisted(&submission.state)
        != Some(BackgroundSubmissionState::WaitingProvider)
        || submission.reconciliation_owner.is_some()
        || submission.reconciliation_generation != generation
        || submission.reconciliation_lease_expires_at.is_some()
        || submission.reconciliation_next_attempt_at != Some(eligible_at.unix_timestamp())
        || submission.reconciliation_retry_count != retry_count
        || submission
            .reconciliation_deadline
            .is_none_or(|deadline| eligible_at.unix_timestamp() >= deadline)
        || submission.safe_error_code.is_some()
        || submission.reconciled_at.is_some()
        || submission.retrieval_egress_decision_id.is_some()
        || submission.terminal_message_id.is_some()
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}
