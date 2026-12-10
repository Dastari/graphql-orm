//! Session ownership, run lease fencing, and reconciliation fencing checks.

use agql_auth::PrincipalReference;
use time::OffsetDateTime;

use crate::persistence::{AiBudgetReservationRecord, AiRunRecord, AiSessionRecord};
use crate::{AiBudgetReconciliation, AiBudgetReservationRequest, AiError, AiScope};

pub(in crate::orm_budget) fn validate_run_fence(
    run: &AiRunRecord,
    principal_reference: &PrincipalReference,
    request: &AiBudgetReservationRequest,
    now: OffsetDateTime,
    canonical_expiry: OffsetDateTime,
) -> Result<(), AiError> {
    let stored_reference: PrincipalReference =
        serde_json::from_value(run.principal_reference.clone())
            .map_err(|_| AiError::PersistenceFailed)?;
    if run.session_id != request.session_id.0
        || run.id != request.run_id.0
        || stored_reference != *principal_reference
        || run.state != "running"
        || run.attempt_id != Some(request.attempt_id)
        || run.lease_generation != request.lease_generation
        || run.lease_owner.as_deref().is_none_or(str::is_empty)
        || run
            .lease_expires_at
            .is_none_or(|expires| expires <= now.unix_timestamp())
        || run
            .lease_expires_at
            .is_none_or(|expires| canonical_expiry.unix_timestamp() > expires)
    {
        return Err(AiError::Conflict);
    }
    Ok(())
}

pub(in crate::orm_budget) fn validate_budget_session(
    session: &AiSessionRecord,
    principal_reference: &PrincipalReference,
    scope: &AiScope,
) -> Result<(), AiError> {
    let expected_principal_kind = match &principal_reference.kind {
        agql_auth::PrincipalReferenceKind::UserSession => "user".to_owned(),
        agql_auth::PrincipalReferenceKind::ApiToken { principal_kind } => {
            format!("api_token:{principal_kind}")
        }
    };
    if session.state != "active"
        || session.deleted_at.is_some()
        || session.owner_principal_kind != expected_principal_kind
        || session.owner_subject != principal_reference.subject
        || session.scope_kind != scope.kind
        || session.scope_id != scope.id
        || session.tenant_id != scope.tenant_id
        || principal_reference
            .tenant_id
            .as_ref()
            .is_some_and(|tenant_id| session.tenant_id.as_ref() != Some(tenant_id))
    {
        return Err(AiError::Forbidden);
    }
    Ok(())
}

pub(in crate::orm_budget) fn validate_reconciliation_fence(
    run: &AiRunRecord,
    reservation: &AiBudgetReservationRecord,
    principal_reference: &PrincipalReference,
    reconciliation: &AiBudgetReconciliation,
    now: OffsetDateTime,
) -> Result<(), AiError> {
    let stored_reference: PrincipalReference =
        serde_json::from_value(run.principal_reference.clone())
            .map_err(|_| AiError::PersistenceFailed)?;
    // A live attempt reconciles under its unexpired lease. Owner cancellation
    // clears the lease but keeps the cancelled attempt and generation, so that
    // exact stopped worker may still settle the usage of the provider call it
    // already made instead of leaving the full estimate reserved. Any other
    // closed attempt is settled by lease recovery once the reservation
    // expires.
    let live_attempt = run.state == "running"
        && run
            .lease_owner
            .as_deref()
            .is_some_and(|owner| !owner.is_empty())
        && run
            .lease_expires_at
            .is_some_and(|expires| expires > now.unix_timestamp());
    let cancelled_attempt = run.state == "cancelled";
    if run.id != reservation.run_id
        || run.session_id != reservation.session_id
        || stored_reference != *principal_reference
        || !(live_attempt || cancelled_attempt)
        || run.attempt_id != Some(reconciliation.attempt_id)
        || reservation.attempt_id != reconciliation.attempt_id
        || run.lease_generation != reconciliation.lease_generation
        || reservation.lease_generation != reconciliation.lease_generation
    {
        return Err(AiError::Conflict);
    }
    Ok(())
}
