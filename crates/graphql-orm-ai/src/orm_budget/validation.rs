use agql_auth::{PrincipalReference, ResolvedPrincipal};
use time::OffsetDateTime;

use super::periods::canonical_second;
use super::records::{
    checked_add, record_to_reconciliation_result, reservation_actual, reservation_amounts,
    stored_amounts,
};
use super::types::AiBudgetServiceLimits;
use crate::persistence::{
    AiBudgetPolicyRecord, AiBudgetReservationRecord, AiRunRecord, AiSessionRecord,
};
use crate::{
    AiBudgetAmounts, AiBudgetReconciliation, AiBudgetReconciliationOutcome,
    AiBudgetReconciliationResult, AiBudgetReservationRequest, AiBudgetReservationState, AiError,
    AiScope, AiUsageRecordingDetails,
};

pub(super) fn validate_reservation_request(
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

pub(super) fn validate_run_fence(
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

pub(super) fn validate_budget_session(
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

pub(super) fn validate_reconciliation_fence(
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

pub(super) fn policy_applies(
    policy: &AiBudgetPolicyRecord,
    scope: &AiScope,
    principal_kind: &str,
    principal_subject: &str,
) -> bool {
    policy_scope_integrity(policy, scope)
        && policy
            .principal_kind
            .as_deref()
            .is_none_or(|kind| kind == principal_kind)
        && policy
            .principal_subject
            .as_deref()
            .is_none_or(|subject| subject == principal_subject)
}

pub(super) fn policy_scope_integrity(policy: &AiBudgetPolicyRecord, scope: &AiScope) -> bool {
    policy.scope_key
        == crate::ai_scope_key(&AiScope {
            kind: policy.scope_kind.clone(),
            id: policy.scope_id.clone(),
            tenant_id: policy.tenant_id.clone(),
        })
        && policy.scope_kind == scope.kind
        && policy.scope_id == scope.id
        && (policy.tenant_id.is_none() || policy.tenant_id == scope.tenant_id)
}

pub(super) fn validate_policy_capacity(
    policy: &AiBudgetPolicyRecord,
    reserved: AiBudgetAmounts,
    committed: AiBudgetAmounts,
) -> Result<(), AiError> {
    let total = checked_add(reserved, committed)?;
    let limits = [
        (policy.maximum_input_tokens, total.input_tokens),
        (policy.maximum_output_tokens, total.output_tokens),
        (policy.maximum_tool_units, total.tool_units),
        (policy.maximum_image_units, total.image_units),
        (policy.maximum_cost_microunits, total.cost_microunits),
        (policy.maximum_runs, total.runs),
    ];
    let mut has_limit = false;
    for (maximum, value) in limits {
        if let Some(maximum) = maximum {
            has_limit = true;
            let maximum = u64::try_from(maximum).map_err(|_| {
                AiError::InvalidConfiguration("negative AI budget policy limit".to_owned())
            })?;
            if value > maximum {
                return Err(AiError::BudgetDenied);
            }
        }
    }
    if !has_limit {
        return Err(AiError::InvalidConfiguration(
            "AI budget policy has no ceiling".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn reservation_matches_request(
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

pub(super) fn match_existing_reconciliation(
    record: &AiBudgetReservationRecord,
    state: AiBudgetReservationState,
    reconciliation: &AiBudgetReconciliation,
) -> Option<Result<AiBudgetReconciliationResult, AiError>> {
    let expected_state = match reconciliation.outcome {
        AiBudgetReconciliationOutcome::Commit => AiBudgetReservationState::Committed,
        AiBudgetReconciliationOutcome::ReleaseUnused => AiBudgetReservationState::Released,
        AiBudgetReconciliationOutcome::MarkUncertain => AiBudgetReservationState::Uncertain,
    };
    if state != expected_state {
        return None;
    }
    let actual = match reservation_actual(record) {
        Ok(actual) => actual,
        Err(error) => return Some(Err(error)),
    };
    if actual != reconciliation.actual {
        return Some(Err(AiError::Conflict));
    }
    let expected_cached_input = match reconciliation
        .cached_input_tokens
        .map(i64::try_from)
        .transpose()
    {
        Ok(value) => value,
        Err(_) => {
            return Some(Err(AiError::InvalidInput(
                "cached input exceeds storage".to_owned(),
            )));
        }
    };
    if record.actual_cached_input_tokens != expected_cached_input {
        return Some(Err(AiError::Conflict));
    }
    Some(record_to_reconciliation_result(record))
}

pub(super) fn validate_usage_recording_details(
    outcome: AiBudgetReconciliationOutcome,
    actual: Option<AiBudgetAmounts>,
    cached_input_tokens: Option<u64>,
    details: &AiUsageRecordingDetails,
) -> Result<(), AiError> {
    match outcome {
        AiBudgetReconciliationOutcome::Commit => {
            let actual = actual.ok_or_else(|| {
                AiError::InvalidInput("committed budget usage is required".to_owned())
            })?;
            let cached = cached_input_tokens.unwrap_or_default();
            let input_subchannels = cached
                .checked_add(details.cache_write_input_tokens)
                .ok_or_else(|| {
                    AiError::InvalidInput("input token sub-channel overflow".to_owned())
                })?;
            if input_subchannels > actual.input_tokens {
                return Err(AiError::InvalidInput(
                    "cached and cache-write input tokens exceed total input usage".to_owned(),
                ));
            }
            if details.reasoning_output_tokens > actual.output_tokens {
                return Err(AiError::InvalidInput(
                    "reasoning output tokens exceed total output usage".to_owned(),
                ));
            }
            let _ = i64::try_from(details.cache_write_input_tokens).map_err(|_| {
                AiError::InvalidInput("usage sub-channel exceeds storage".to_owned())
            })?;
            let _ = i64::try_from(details.reasoning_output_tokens).map_err(|_| {
                AiError::InvalidInput("usage sub-channel exceeds storage".to_owned())
            })?;
            if let Some(savings) = details.cache_savings_microunits {
                let _ = i64::try_from(savings).map_err(|_| {
                    AiError::InvalidInput("cache savings exceeds storage".to_owned())
                })?;
            }
            Ok(())
        }
        AiBudgetReconciliationOutcome::ReleaseUnused
        | AiBudgetReconciliationOutcome::MarkUncertain => {
            if details.cache_write_input_tokens != 0
                || details.reasoning_output_tokens != 0
                || details.cache_savings_microunits.is_some()
            {
                return Err(AiError::InvalidInput(
                    "non-committed budget reconciliation cannot include usage sub-channels"
                        .to_owned(),
                ));
            }
            Ok(())
        }
    }
}

pub(super) fn validate_reconciliation_actual(
    reserved: AiBudgetAmounts,
    actual: Option<AiBudgetAmounts>,
    cached_input_tokens: Option<u64>,
    outcome: AiBudgetReconciliationOutcome,
) -> Result<Option<AiBudgetAmounts>, AiError> {
    match outcome {
        AiBudgetReconciliationOutcome::Commit => {
            let actual = actual.ok_or_else(|| {
                AiError::InvalidInput("committed budget usage is required".to_owned())
            })?;
            if actual.runs != reserved.runs {
                return Err(AiError::InvalidInput(
                    "actual budget run count does not match reservation".to_owned(),
                ));
            }
            let cached_input_tokens = cached_input_tokens.ok_or_else(|| {
                AiError::InvalidInput("committed cached-token usage is required".to_owned())
            })?;
            if cached_input_tokens > actual.input_tokens {
                return Err(AiError::InvalidInput(
                    "cached input exceeds total input usage".to_owned(),
                ));
            }
            stored_amounts(actual)?;
            Ok(Some(actual))
        }
        AiBudgetReconciliationOutcome::ReleaseUnused => {
            if actual.is_some() || cached_input_tokens.is_some() {
                return Err(AiError::InvalidInput(
                    "unused budget release cannot include usage".to_owned(),
                ));
            }
            Ok(None)
        }
        AiBudgetReconciliationOutcome::MarkUncertain => {
            if let Some(actual) = actual {
                if actual.runs != reserved.runs {
                    return Err(AiError::InvalidInput(
                        "uncertain budget run count does not match reservation".to_owned(),
                    ));
                }
                if cached_input_tokens.is_some_and(|cached| cached > actual.input_tokens) {
                    return Err(AiError::InvalidInput(
                        "cached input exceeds uncertain input usage".to_owned(),
                    ));
                }
                stored_amounts(actual)?;
            } else if cached_input_tokens.is_some() {
                return Err(AiError::InvalidInput(
                    "cached input requires uncertain usage".to_owned(),
                ));
            }
            Ok(actual)
        }
    }
}
