//! Provider-session binding record invariant checks, reason-code validation, and error mapping.

use agql_auth::PrincipalReference;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};

use super::super::record::AiProviderSessionBindingRecord;
use super::projections::{descriptor_from_record, record_scope_from_binding};
use crate::{AiError, AiProviderSessionState, AiProviderSessionWaitKind, ai_scope_key};

const MAXIMUM_SAFE_REASON_CODE_BYTES: usize = 200;

pub(in crate::orm_provider_session) fn validate_binding_record(
    record: &AiProviderSessionBindingRecord,
) -> Result<(), OrmPublicError> {
    let scope = record_scope_from_binding(record);
    let state = AiProviderSessionState::from_persisted(&record.state)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let principal_reference =
        serde_json::from_value::<PrincipalReference>(record.principal_reference.clone())
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    descriptor_from_record(record).map_err(ai_error_to_orm)?;
    let common_valid = !record.id.is_nil()
        && !record.session_id.is_nil()
        && !record.owner_principal_kind.is_empty()
        && !record.owner_subject.is_empty()
        && ai_scope_key(&scope) == record.scope_key
        && !principal_reference.subject.is_empty()
        && crate::valid_sha256(&record.cursor_fingerprint)
        && crate::valid_sha256(&record.transcript_fingerprint)
        && record
            .installed_offering_fingerprint
            .as_deref()
            .is_none_or(crate::valid_sha256)
        && record.through_message_sequence >= 0
        && record.claim_generation >= 0
        && record.park_generation >= 0
        && record.cleanup_generation >= 0
        && record.cleanup_retry_count >= 0
        && record.absolute_expires_at > 0
        && record.idle_expires_at > 0
        && record.idle_expires_at <= record.absolute_expires_at
        && record
            .cleanup_reason_code
            .as_deref()
            .is_none_or(|reason| validate_reason_code(reason).is_ok())
        && record.row_version >= 0;
    let state_valid = match state {
        AiProviderSessionState::Active => {
            record.protected_cursor.is_some()
                && record.claimed_run_id.is_none()
                && record.claimed_attempt_id.is_none()
                && record.claimed_run_lease_generation.is_none()
                && record.claim_owner.is_none()
                && record.claim_expires_at.is_none()
                && record.cleanup_owner.is_none()
                && record.cleanup_lease_expires_at.is_none()
        }
        AiProviderSessionState::Claimed => {
            record.protected_cursor.is_some()
                && record.claimed_run_id.is_some()
                && record.claimed_attempt_id.is_some()
                && record
                    .claimed_run_lease_generation
                    .is_some_and(|value| value > 0)
                && record
                    .claim_owner
                    .as_deref()
                    .is_some_and(|value| !value.is_empty())
                && record.claim_expires_at.is_some()
                && record.cleanup_owner.is_none()
                && record.cleanup_lease_expires_at.is_none()
        }
        AiProviderSessionState::ParkedWait => {
            record.protected_cursor.is_some()
                && record.claimed_run_id.is_some()
                && record.claimed_attempt_id.is_some()
                && record
                    .claimed_run_lease_generation
                    .is_some_and(|value| value > 0)
                && record.park_generation > 0
                && record
                    .parked_wait_kind
                    .as_deref()
                    .is_some_and(|value| AiProviderSessionWaitKind::from_persisted(value).is_some())
                && record.parked_wait_id.is_some_and(|value| !value.is_nil())
                && record
                    .parked_source_checkpoint_id
                    .is_some_and(|value| !value.is_nil())
                && record
                    .parked_source_checkpoint_fingerprint
                    .as_deref()
                    .is_some_and(crate::valid_sha256)
                && record
                    .parked_continuation_fingerprint
                    .as_deref()
                    .is_some_and(crate::valid_sha256)
                && record.cleanup_owner.is_none()
                && record.cleanup_lease_expires_at.is_none()
                && match record.parked_confirmed_at {
                    None => {
                        record
                            .claim_owner
                            .as_deref()
                            .is_some_and(|value| !value.is_empty())
                            && record.claim_expires_at.is_some()
                            && record.parked_checkpoint_id.is_none()
                            && record.parked_checkpoint_fingerprint.is_none()
                    }
                    Some(_) => {
                        record.claim_owner.is_none()
                            && record.claim_expires_at.is_none()
                            && record
                                .parked_checkpoint_id
                                .is_some_and(|value| !value.is_nil())
                            && record
                                .parked_checkpoint_fingerprint
                                .as_deref()
                                .is_some_and(crate::valid_sha256)
                            && record.parked_expires_at.is_some()
                    }
                }
        }
        AiProviderSessionState::CleanupRequired
        | AiProviderSessionState::CleanupBackoff
        | AiProviderSessionState::CleanupExhausted
        | AiProviderSessionState::RestoreQuarantined => {
            record.protected_cursor.is_some()
                && record.claimed_run_id.is_none()
                && record.claimed_attempt_id.is_none()
                && record.claimed_run_lease_generation.is_none()
                && record.claim_owner.is_none()
                && record.claim_expires_at.is_none()
                && record.cleanup_owner.is_none()
                && record.cleanup_lease_expires_at.is_none()
                && record.cleanup_reason_code.is_some()
        }
        AiProviderSessionState::CleanupInProgress => {
            record.protected_cursor.is_some()
                && record.claimed_run_id.is_none()
                && record.claimed_attempt_id.is_none()
                && record.claimed_run_lease_generation.is_none()
                && record.claim_owner.is_none()
                && record.claim_expires_at.is_none()
                && record
                    .cleanup_owner
                    .as_deref()
                    .is_some_and(|value| !value.is_empty())
                && record.cleanup_lease_expires_at.is_some()
                && record.cleanup_reason_code.is_some()
        }
        AiProviderSessionState::Deleted => {
            record.protected_cursor.is_none()
                && record.provider_absence_observed_at.is_some()
                && record.claimed_run_id.is_none()
                && record.cleanup_owner.is_none()
        }
    };
    let exhausted_valid = state != AiProviderSessionState::CleanupExhausted
        || (record.cleanup_next_attempt_at.is_none()
            && record.cleanup_retry_count > 0
            && record.provider_absence_observed_at.is_none());
    if common_valid && state_valid && exhausted_valid {
        Ok(())
    } else {
        Err(OrmPublicError::new(OrmErrorCode::InternalError))
    }
}

pub(in crate::orm_provider_session) fn validate_reason_code(
    reason_code: &str,
) -> Result<(), AiError> {
    if reason_code.is_empty()
        || reason_code.len() > MAXIMUM_SAFE_REASON_CODE_BYTES
        || !reason_code.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        })
    {
        return Err(AiError::InvalidInput(
            "invalid provider-session reason code".to_owned(),
        ));
    }
    Ok(())
}

pub(in crate::orm_provider_session) fn ai_error_to_orm(_error: AiError) -> OrmPublicError {
    OrmPublicError::new(OrmErrorCode::InternalError)
}
