use agql_auth::PrincipalReference;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::MutationContext;
use time::OffsetDateTime;

use crate::AiOrmBackend;
use crate::orm_runs::validate_worker_id;
use crate::persistence::AiSessionTitleWorkRecord;
use crate::{AiError, AiSessionId, AiSessionTitleWorkClaim};

const MAXIMUM_SAFE_ERROR_CODE_BYTES: usize = 200;

pub(super) async fn load_active_claim(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    claim: &AiSessionTitleWorkClaim,
    now: OffsetDateTime,
) -> Result<AiSessionTitleWorkRecord, OrmPublicError> {
    let current = tx
        .find_by_id::<AiSessionTitleWorkRecord>(&claim.work_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    validate_active_claim_record(&current, claim, now)?;
    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
    Ok(current)
}

pub(super) fn validate_active_claim_record(
    current: &AiSessionTitleWorkRecord,
    claim: &AiSessionTitleWorkClaim,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    let reference: PrincipalReference = serde_json::from_value(current.principal_reference.clone())
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    if current.id != claim.work_id
        || current.session_id != claim.session_id.0
        || current.input_message_id != claim.input_message_id
        || reference != claim.principal_reference
        || current.state != "leased"
        || current.lease_owner.as_deref() != Some(claim.worker_id.as_str())
        || current.lease_generation != claim.lease_generation
        || current.lease_expires_at != Some(claim.lease_expires_at.unix_timestamp())
        || current
            .lease_expires_at
            .is_none_or(|expires_at| expires_at <= now.unix_timestamp())
        || current.retry_count != i64::from(claim.retry_count)
        || current.row_version != claim.row_version
        || current.expected_title_revision != claim.expected_title_revision
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

pub(super) fn lease_from_record(
    record: &AiSessionTitleWorkRecord,
) -> Result<AiSessionTitleWorkClaim, OrmPublicError> {
    validate_work_record(record)?;
    let principal_reference = serde_json::from_value(record.principal_reference.clone())
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let worker_id = record
        .lease_owner
        .clone()
        .filter(|worker| validate_worker_id(worker).is_ok())
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let lease_expires_at = record
        .lease_expires_at
        .and_then(|value| OffsetDateTime::from_unix_timestamp(value).ok())
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    if record.state != "leased" || record.lease_generation <= 0 {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(AiSessionTitleWorkClaim {
        work_id: record.id,
        session_id: AiSessionId(record.session_id),
        input_message_id: record.input_message_id,
        principal_reference,
        worker_id,
        lease_generation: record.lease_generation,
        lease_expires_at,
        retry_count: u32::try_from(record.retry_count)
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?,
        row_version: record.row_version,
        expected_title_revision: record.expected_title_revision,
    })
}

pub(super) fn validate_work_record(
    record: &AiSessionTitleWorkRecord,
) -> Result<(), OrmPublicError> {
    let valid_state = matches!(
        record.state.as_str(),
        "queued" | "leased" | "retry_scheduled" | "completed" | "failed" | "superseded"
    );
    if record.id.is_nil()
        || record.session_id.is_nil()
        || record.input_message_id.is_nil()
        || record.expected_title_revision < 0
        || record.lease_generation < 0
        || record.retry_count < 0
        || record.row_version < 0
        || !valid_state
        || serde_json::from_value::<PrincipalReference>(record.principal_reference.clone()).is_err()
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    let active_shape = match record.state.as_str() {
        "queued" | "retry_scheduled" => {
            record.lease_owner.is_none()
                && record.lease_expires_at.is_none()
                && record.next_attempt_at.is_some()
                && record.completed_at.is_none()
                && record.result_title_hash.is_none()
        }
        "leased" => {
            record
                .lease_owner
                .as_deref()
                .is_some_and(|worker| validate_worker_id(worker).is_ok())
                && record.lease_expires_at.is_some()
                && record.next_attempt_at.is_none()
                && record.completed_at.is_none()
                && record.result_title_hash.is_none()
        }
        "completed" => {
            record.lease_owner.is_none()
                && record.lease_expires_at.is_none()
                && record.next_attempt_at.is_none()
                && record.completed_at.is_some()
                && record
                    .result_title_hash
                    .as_ref()
                    .is_some_and(|hash| hash.len() == 64)
        }
        "failed" | "superseded" => {
            record.lease_owner.is_none()
                && record.lease_expires_at.is_none()
                && record.next_attempt_at.is_none()
                && record.completed_at.is_some()
                && record.result_title_hash.is_none()
        }
        _ => false,
    };
    if !active_shape {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}

pub(super) fn stored_reference_is_delegated(
    record: &AiSessionTitleWorkRecord,
) -> Result<bool, OrmPublicError> {
    let reference: PrincipalReference = serde_json::from_value(record.principal_reference.clone())
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    Ok(crate::principal_projection::is_delegated_reference(
        &reference,
    ))
}

pub(super) fn work_is_eligible(record: &AiSessionTitleWorkRecord, now: i64) -> bool {
    match record.state.as_str() {
        "queued" | "retry_scheduled" => record.next_attempt_at.is_some_and(|value| value <= now),
        "leased" => record.lease_expires_at.is_some_and(|value| value <= now),
        _ => false,
    }
}

pub(super) fn validate_safe_error_code(value: &str) -> Result<(), AiError> {
    if value.is_empty()
        || value.len() > MAXIMUM_SAFE_ERROR_CODE_BYTES
        || !value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-' | b'.')
        })
    {
        return Err(AiError::InvalidInput(
            "invalid redacted title-work error code".to_owned(),
        ));
    }
    Ok(())
}
