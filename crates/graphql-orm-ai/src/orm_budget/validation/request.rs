//! Reservation request validation and idempotent replay matching.

use agql_auth::ResolvedPrincipal;
use time::OffsetDateTime;

use super::super::periods::canonical_second;
use super::super::records::reservation_amounts;
use super::super::types::AiBudgetServiceLimits;
use crate::persistence::AiBudgetReservationRecord;
use crate::{AiBudgetReservationRequest, AiError, AiScope};

pub(in crate::orm_budget) fn validate_reservation_request(
    principal: &ResolvedPrincipal,
    request: &AiBudgetReservationRequest,
    now: OffsetDateTime,
    limits: AiBudgetServiceLimits,
) -> Result<(), AiError> {
    validate_scope(&request.scope)?;
    if request.session_id.0.is_nil()
        || request.run_id.0.is_nil()
        || request.attempt_id.is_nil()
        || request.lease_generation <= 0
        || request.model.trim().is_empty()
        || request.model.len() > 200
        || request.pricing_policy_version.trim().is_empty()
        || request.pricing_policy_version.len() > 200
        || request.idempotency_key.trim().is_empty()
        || request.idempotency_key.len() > 256
        || request.estimate.runs != 1
        || !request.estimate.fits_within(limits.maximum_per_call)
    {
        return Err(AiError::InvalidInput(
            "invalid budget reservation request".to_owned(),
        ));
    }
    let expires_at = canonical_second(request.expires_at);
    let maximum_expiry = now
        .checked_add(limits.maximum_reservation_lifetime)
        .ok_or_else(|| AiError::InvalidConfiguration("budget time overflow".to_owned()))?;
    if expires_at <= now || expires_at > maximum_expiry {
        return Err(AiError::InvalidInput(
            "invalid budget reservation expiry".to_owned(),
        ));
    }
    if let Some(tenant_id) = principal.reference().tenant_id.as_deref()
        && request.scope.tenant_id.as_deref() != Some(tenant_id)
    {
        return Err(AiError::Forbidden);
    }
    Ok(())
}

fn validate_scope(scope: &AiScope) -> Result<(), AiError> {
    crate::domain::validate_ai_scope(scope, "invalid AI scope")
}

pub(in crate::orm_budget) fn reservation_matches_request(
    record: &AiBudgetReservationRecord,
    principal_kind: &str,
    principal_subject: &str,
    request: &AiBudgetReservationRequest,
    canonical_expiry: OffsetDateTime,
) -> bool {
    record.scope_kind == request.scope.kind
        && record.scope_id == request.scope.id
        && record.tenant_id == request.scope.tenant_id
        && record.principal_kind == principal_kind
        && record.principal_subject == principal_subject
        && record.session_id == request.session_id.0
        && record.run_id == request.run_id.0
        && record.attempt_id == request.attempt_id
        && record.lease_generation == request.lease_generation
        && record.provider_kind == request.provider_kind.as_str()
        && record.provider_model == request.model
        && record.reasoning_effort == request.reasoning_effort.as_str()
        && record.pricing_policy_version == request.pricing_policy_version
        && reservation_amounts(record).is_ok_and(|amounts| amounts == request.estimate)
        && record.expires_at == canonical_expiry.unix_timestamp()
}
