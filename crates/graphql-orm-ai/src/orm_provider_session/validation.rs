//! Provider-session record validation, claim fencing checks, and view projections.

use agql_auth::PrincipalReference;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::MutationContext;
use time::OffsetDateTime;
use uuid::Uuid;

use super::record::{AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput};
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_orm;
use crate::{
    AiError, AiProviderSessionBindingView, AiProviderSessionClaim, AiProviderSessionCleanupClaim,
    AiProviderSessionDescriptor, AiProviderSessionState, AiProviderSessionWaitKind, AiRunId,
    AiRunLease, AiScope, AiSessionId, ai_scope_key, parse_provider_kind,
};

const MAXIMUM_SAFE_REASON_CODE_BYTES: usize = 200;

/// Loads the single provider-session binding of one session.
pub(super) async fn load_single_session_binding(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
) -> Result<AiProviderSessionBindingRecord, OrmPublicError> {
    let records = tx
        .query::<AiProviderSessionBindingRecord>()
        .filter(AiProviderSessionBindingRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if records.len() > 1 {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    records
        .into_iter()
        .next()
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))
}

pub(super) fn validate_active_claim(
    record: &AiProviderSessionBindingRecord,
    claim: &AiProviderSessionClaim,
    lease: &AiRunLease,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    validate_claim_record_without_run(record, claim)?;
    if lease.session_id() != claim.session_id
        || lease.run_id() != claim.run_id
        || lease.attempt_id() != claim.attempt_id
        || lease.lease_generation() != claim.run_lease_generation
        || lease.principal_reference() != &claim.principal_reference
        || record.claim_owner.as_deref() != Some(lease.worker_id())
        || record
            .claim_expires_at
            .is_none_or(|expiry| expiry <= now.unix_timestamp())
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

pub(super) fn validate_claim_record_without_run(
    record: &AiProviderSessionBindingRecord,
    claim: &AiProviderSessionClaim,
) -> Result<(), OrmPublicError> {
    validate_binding_record(record)?;
    if record.id != claim.binding_id
        || record.session_id != claim.session_id.0
        || record.state != AiProviderSessionState::Claimed.as_str()
        || record.claimed_run_id != Some(claim.run_id.0)
        || record.claimed_attempt_id != Some(claim.attempt_id)
        || record.claimed_run_lease_generation != Some(claim.run_lease_generation)
        || record.claim_generation != claim.binding_claim_generation
        || record.row_version != claim.binding_row_version
        || record.through_message_sequence != claim.through_message_sequence
        || record.transcript_fingerprint != claim.transcript_fingerprint
        || descriptor_from_record(record).map_err(ai_error_to_orm)? != claim.descriptor
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

pub(super) fn validate_cleanup_claim(
    record: &AiProviderSessionBindingRecord,
    claim: &AiProviderSessionCleanupClaim,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    validate_binding_record(record)?;
    if record.id != claim.binding_id
        || record.session_id != claim.session_id.0
        || record_scope_from_binding(record) != claim.scope
        || descriptor_from_record(record).map_err(ai_error_to_orm)? != claim.descriptor
        || record.state != AiProviderSessionState::CleanupInProgress.as_str()
        || record.cleanup_owner.as_deref() != Some(claim.cleanup_worker_id.as_str())
        || record.cleanup_generation != claim.cleanup_generation
        || record.row_version != claim.row_version
        || record
            .cleanup_lease_expires_at
            .is_none_or(|expiry| expiry <= now.unix_timestamp())
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

pub(super) fn claim_from_record(
    record: &AiProviderSessionBindingRecord,
    principal_reference: &PrincipalReference,
) -> Result<AiProviderSessionClaim, AiError> {
    validate_binding_record(record).map_err(map_orm)?;
    let persisted_reference: PrincipalReference =
        serde_json::from_value(record.principal_reference.clone())
            .map_err(|_| AiError::PersistenceFailed)?;
    if &persisted_reference != principal_reference
        || record.state != AiProviderSessionState::Claimed.as_str()
    {
        return Err(AiError::Conflict);
    }
    Ok(AiProviderSessionClaim {
        binding_id: record.id,
        session_id: AiSessionId(record.session_id),
        run_id: AiRunId(record.claimed_run_id.ok_or(AiError::PersistenceFailed)?),
        attempt_id: record
            .claimed_attempt_id
            .ok_or(AiError::PersistenceFailed)?,
        run_lease_generation: record
            .claimed_run_lease_generation
            .ok_or(AiError::PersistenceFailed)?,
        binding_claim_generation: record.claim_generation,
        binding_row_version: record.row_version,
        claim_expires_at: parse_time(record.claim_expires_at)?,
        through_message_sequence: record.through_message_sequence,
        transcript_fingerprint: record.transcript_fingerprint.clone(),
        principal_reference: persisted_reference,
        descriptor: descriptor_from_record(record)?,
    })
}

pub(super) fn cleanup_claim_from_record(
    record: &AiProviderSessionBindingRecord,
) -> Result<AiProviderSessionCleanupClaim, AiError> {
    validate_binding_record(record).map_err(map_orm)?;
    if record.state != AiProviderSessionState::CleanupInProgress.as_str() {
        return Err(AiError::Conflict);
    }
    Ok(AiProviderSessionCleanupClaim {
        binding_id: record.id,
        session_id: AiSessionId(record.session_id),
        scope: record_scope_from_binding(record),
        descriptor: descriptor_from_record(record)?,
        cleanup_worker_id: record
            .cleanup_owner
            .clone()
            .ok_or(AiError::PersistenceFailed)?,
        cleanup_generation: record.cleanup_generation,
        cleanup_expires_at: parse_time(record.cleanup_lease_expires_at)?,
        row_version: record.row_version,
    })
}

pub(super) fn binding_view(
    record: &AiProviderSessionBindingRecord,
) -> Result<AiProviderSessionBindingView, AiError> {
    validate_binding_record(record).map_err(map_orm)?;
    Ok(AiProviderSessionBindingView {
        binding_id: record.id,
        session_id: AiSessionId(record.session_id),
        scope: record_scope_from_binding(record),
        descriptor: descriptor_from_record(record)?,
        state: AiProviderSessionState::from_persisted(&record.state)
            .ok_or(AiError::PersistenceFailed)?,
        through_message_sequence: record.through_message_sequence,
        transcript_fingerprint: record.transcript_fingerprint.clone(),
        provider_expires_at: record
            .provider_expires_at
            .map(parse_required_time)
            .transpose()?,
        idle_expires_at: parse_required_time(record.idle_expires_at)?,
        absolute_expires_at: parse_required_time(record.absolute_expires_at)?,
        row_version: record.row_version,
        installed_offering_fingerprint: record.installed_offering_fingerprint.clone(),
    })
}

pub(super) fn descriptor_from_record(
    record: &AiProviderSessionBindingRecord,
) -> Result<AiProviderSessionDescriptor, AiError> {
    AiProviderSessionDescriptor::new(
        parse_provider_kind(&record.provider_kind)?,
        record.provider_profile_id.clone(),
        record.provider_model.clone(),
        record.registration_fingerprint.clone(),
        record.protocol_version.clone(),
        record.policy_fingerprint.clone(),
    )
}

pub(super) fn record_scope_from_binding(record: &AiProviderSessionBindingRecord) -> AiScope {
    AiScope {
        kind: record.scope_kind.clone(),
        id: record.scope_id.clone(),
        tenant_id: record.tenant_id.clone(),
    }
}

pub(super) fn validate_binding_record(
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

pub(super) fn validate_reason_code(reason_code: &str) -> Result<(), AiError> {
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

pub(super) fn parse_time(value: Option<i64>) -> Result<OffsetDateTime, AiError> {
    value
        .and_then(|value| OffsetDateTime::from_unix_timestamp(value).ok())
        .ok_or(AiError::PersistenceFailed)
}

pub(super) fn parse_required_time(value: i64) -> Result<OffsetDateTime, AiError> {
    OffsetDateTime::from_unix_timestamp(value).map_err(|_| AiError::PersistenceFailed)
}

pub(super) fn ai_error_to_orm(_error: AiError) -> OrmPublicError {
    OrmPublicError::new(OrmErrorCode::InternalError)
}
