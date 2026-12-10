//! Provider-session claim, view, descriptor, and scope projections from persisted records.

use agql_auth::PrincipalReference;
use time::OffsetDateTime;

use super::super::record::AiProviderSessionBindingRecord;
use super::record::validate_binding_record;
use crate::orm_support::map_orm;
use crate::{
    AiError, AiProviderSessionBindingView, AiProviderSessionClaim, AiProviderSessionCleanupClaim,
    AiProviderSessionDescriptor, AiProviderSessionState, AiRunId, AiScope, AiSessionId,
    parse_provider_kind,
};

pub(in crate::orm_provider_session) fn claim_from_record(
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

pub(in crate::orm_provider_session) fn cleanup_claim_from_record(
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

pub(in crate::orm_provider_session) fn binding_view(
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

pub(in crate::orm_provider_session) fn descriptor_from_record(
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

pub(in crate::orm_provider_session) fn record_scope_from_binding(
    record: &AiProviderSessionBindingRecord,
) -> AiScope {
    AiScope {
        kind: record.scope_kind.clone(),
        id: record.scope_id.clone(),
        tenant_id: record.tenant_id.clone(),
    }
}

fn parse_time(value: Option<i64>) -> Result<OffsetDateTime, AiError> {
    value
        .and_then(|value| OffsetDateTime::from_unix_timestamp(value).ok())
        .ok_or(AiError::PersistenceFailed)
}

fn parse_required_time(value: i64) -> Result<OffsetDateTime, AiError> {
    OffsetDateTime::from_unix_timestamp(value).map_err(|_| AiError::PersistenceFailed)
}
