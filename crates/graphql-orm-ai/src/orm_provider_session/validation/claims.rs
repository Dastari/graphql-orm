//! Provider-session active-claim and cleanup-claim fencing validation.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use time::OffsetDateTime;

use super::super::record::AiProviderSessionBindingRecord;
use super::projections::{descriptor_from_record, record_scope_from_binding};
use super::record::{ai_error_to_orm, validate_binding_record};
use crate::{
    AiProviderSessionClaim, AiProviderSessionCleanupClaim, AiProviderSessionState, AiRunLease,
};

pub(in crate::orm_provider_session) fn validate_active_claim(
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

pub(in crate::orm_provider_session) fn validate_claim_record_without_run(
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

pub(in crate::orm_provider_session) fn validate_cleanup_claim(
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
