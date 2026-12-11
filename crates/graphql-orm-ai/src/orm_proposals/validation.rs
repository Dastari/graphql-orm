use time::{Duration, OffsetDateTime};

use crate::{AiError, AiProposalAppliedOutcome};

pub(super) fn validate_sources(
    sources: &[crate::AiDataSourceRef],
    maximum_source_references: usize,
) -> Result<(), AiError> {
    if sources.len() > maximum_source_references
        || sources.iter().any(|source| {
            source.kind.is_empty()
                || source.kind.len() > 200
                || source.reference.is_empty()
                || source.reference.len() > 1_024
                || source.classification == crate::DataClassification::Secret
        })
    {
        return Err(AiError::InvalidInput(
            "proposal provenance is invalid".to_owned(),
        ));
    }
    let mut unique = sources.to_vec();
    unique.sort();
    unique.dedup();
    if unique.len() != sources.len() {
        return Err(AiError::InvalidInput(
            "proposal provenance contains duplicates".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn validate_expiry(
    expires_at: Option<OffsetDateTime>,
    now: OffsetDateTime,
    maximum_lifetime: Duration,
) -> Result<Option<OffsetDateTime>, AiError> {
    if let Some(expires_at) = expires_at
        && (expires_at <= now || expires_at - now > maximum_lifetime)
    {
        return Err(AiError::InvalidInput(
            "proposal expiry is invalid".to_owned(),
        ));
    }
    Ok(expires_at.map(canonical_second))
}

pub(super) fn validate_outcome(outcome: &AiProposalAppliedOutcome) -> Result<(), AiError> {
    if outcome.resource_type.trim().is_empty()
        || outcome.resource_type.len() > 200
        || outcome.resource_id.trim().is_empty()
        || outcome.resource_id.len() > 1_024
        || outcome.application_audit_ref.trim().is_empty()
        || outcome.application_audit_ref.len() > 1_024
        || outcome.applied_by_subject.trim().is_empty()
        || outcome.applied_by_subject.len() > 512
        || outcome.application_audit_ref.chars().any(char::is_control)
    {
        return Err(AiError::InvalidInput(
            "applied proposal outcome is invalid".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn canonical_second(value: OffsetDateTime) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(value.unix_timestamp())
        .expect("an existing OffsetDateTime timestamp remains representable")
}

pub(super) fn map_protection(error: crate::ContentProtectionError) -> AiError {
    match error {
        crate::ContentProtectionError::PolicyNotReady => AiError::RuntimeNotReady,
        _ => AiError::PersistenceFailed,
    }
}
