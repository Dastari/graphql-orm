//! Provenance, session, pending native candidate, and budget reservation validation.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::MutationContext;

use super::super::super::prepared::PreparedToolCallStart;
use super::super::super::types::AiRunLease;
use super::super::native_approvals::load_native_candidate;
use super::types::NativeBlockedCall;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::heap_future;
use crate::persistence::*;
use crate::{AiError, AiOrmBackend};

pub(super) fn validate_and_serialize_provenance(
    lease: &AiRunLease,
    call: &PreparedToolCallStart,
) -> Result<Option<serde_json::Value>, AiError> {
    if call.execution_provenance.is_some() && call.native_preflight_refusal.is_some() {
        return Err(AiError::Conflict);
    }
    if call
        .execution_provenance
        .as_ref()
        .is_some_and(|provenance| {
            provenance.session_id() != lease.session_id()
                || provenance.run_id() != lease.run_id()
                || provenance.tool_call_id().0 != call.id
                || provenance.attempt_id() != lease.attempt_id()
                || provenance.lease_generation() != lease.lease_generation()
                || provenance.provider_kind().as_str() != call.provider_kind
                || provenance.provider_model() != call.provider_model
                || provenance.provider_call_id() != call.provider_call_id
                || provenance.provider_response_id() != call.provider_response_id.as_deref()
                || provenance.budget_reservation_id().0 != call.budget_reservation_id
                || provenance.tool_fingerprint() != call.tool_fingerprint
                || provenance.argument_hash() != call.argument_hash
                || provenance.approval_id().is_some()
        })
    {
        return Err(AiError::Conflict);
    }
    let execution_provenance = call
        .execution_provenance
        .as_ref()
        .map(serde_json::to_value)
        .transpose()
        .map_err(|_| AiError::PersistenceFailed)?
        .or_else(|| {
            call.native_preflight_refusal
                .as_ref()
                .map(|refusal| refusal.to_json())
        });
    Ok(execution_provenance)
}

pub(super) fn session_matches_tool_start(
    session: &AiSessionRecord,
    call: &PreparedToolCallStart,
) -> bool {
    session.state == "active"
        && session.deleted_at.is_none()
        && session.owner_principal_kind == call.expected_owner_principal_kind
        && session.owner_subject == call.expected_owner_subject
        && session.scope_kind == call.expected_scope_kind
        && session.scope_id == call.expected_scope_id
        && session.tenant_id == call.expected_tenant_id
}

pub(super) async fn validate_pending_native_candidates(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    lease: &AiRunLease,
    call: &PreparedToolCallStart,
    blocked: Option<&NativeBlockedCall>,
) -> Result<(), OrmPublicError> {
    let pending = heap_future(|| {
        tx.query::<AiNativeApprovalCandidateRecord>()
            .filter(AiNativeApprovalCandidateRecordWhereInput {
                run_id: Some(UuidFilter {
                    eq: Some(lease.run_id.0),
                    ..Default::default()
                }),
                state: Some(StringFilter {
                    eq: Some("prepared".to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(2)
            .fetch_all()
    })
    .await
    .map_err(OrmPublicError::from)?;
    if let Some(blocked) = blocked {
        if pending.len() != 1 || pending[0].id != blocked.candidate_id.0 {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        let candidate =
            heap_future(|| load_native_candidate(tx, lease, blocked.candidate_id)).await?;
        if candidate.budget_reservation_id != call.budget_reservation_id
            || candidate.protected_control_receipt.is_none()
        {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
    } else if !pending.is_empty() {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

pub(super) async fn validate_native_budget_reservation(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    lease: &AiRunLease,
    current: &AiRunRecord,
    session: &AiSessionRecord,
    call: &PreparedToolCallStart,
) -> Result<(), OrmPublicError> {
    let budget =
        heap_future(|| tx.find_by_id::<AiBudgetReservationRecord>(&call.budget_reservation_id))
            .await
            .map_err(OrmPublicError::from)?
            .ok_or_else(OrmPublicError::not_found)?;
    if budget.state != "uncertain"
        || budget.run_id != current.id
        || budget.session_id != session.id
        || budget.attempt_id != lease.attempt_id
        || budget.lease_generation != lease.lease_generation
        || budget.principal_kind != session.owner_principal_kind
        || budget.principal_subject != lease.principal_reference.subject
        || budget.provider_kind != call.provider_kind
        || budget.provider_model != call.provider_model
        || budget.scope_kind != session.scope_kind
        || budget.scope_id != session.scope_id
        || budget.tenant_id != session.tenant_id
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}
