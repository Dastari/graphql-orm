//! Read-only transactional validation for approval requests, native candidates, and parked waits.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::MutationContext;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::fencing::{
    coordinator_checkpoint_hash, load_and_validate_active_lease, persisted_state, valid_digest,
};
use crate::orm_runs::prepared::{PreparedApprovalProviderWait, PreparedApprovalRequest};
use crate::orm_runs::tool_calls::load_native_candidate;
use crate::orm_runs::types::AiRunLease;
use crate::persistence::{
    AiBudgetReservationRecord, AiNativeApprovalCandidateRecord, AiRunCheckpointRecord,
    AiRunCheckpointRecordWhereInput, AiRunRecord, AiSessionRecord, AiToolCallRecord,
};
use crate::{AiOrmBackend, AiRunState, AiToolCallId};

pub(super) struct ValidatedApprovalRequest {
    pub(super) current: AiRunRecord,
    pub(super) session: AiSessionRecord,
    pub(super) call: AiToolCallRecord,
    pub(super) native_candidate: Option<(AiNativeApprovalCandidateRecord, Uuid)>,
    pub(super) parked_provider_wait: Option<(PreparedApprovalProviderWait, AiRunCheckpointRecord)>,
}

pub(super) async fn validate_approval_request(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    lease: &AiRunLease,
    approval: &PreparedApprovalRequest,
    native_candidate_id: Option<AiToolCallId>,
    now: OffsetDateTime,
) -> Result<ValidatedApprovalRequest, OrmPublicError> {
    let current = load_and_validate_active_lease(tx, lease, now).await?;
    if persisted_state(&current)? != AiRunState::Running
        || approval.expires_at <= now.unix_timestamp()
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let session =
        crate::orm_support::heap_future(|| tx.find_by_id::<AiSessionRecord>(&lease.session_id.0))
            .await
            .map_err(OrmPublicError::from)?
            .ok_or_else(OrmPublicError::not_found)?;
    if session.state != "active"
        || session.deleted_at.is_some()
        || session.owner_principal_kind != approval.expected_owner_principal_kind
        || session.owner_subject != approval.expected_owner_subject
        || session.scope_kind != approval.expected_scope_kind
        || session.scope_id != approval.expected_scope_id
        || session.tenant_id != approval.expected_tenant_id
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let call = crate::orm_support::heap_future(|| {
        tx.find_by_id::<AiToolCallRecord>(&approval.tool_call_id)
    })
    .await
    .map_err(OrmPublicError::from)?
    .ok_or_else(OrmPublicError::not_found)?;
    if call.run_id != lease.run_id.0
        || call.lease_generation != lease.lease_generation
        || call.state
            != if native_candidate_id.is_some() {
                "approval_prepared"
            } else {
                "executing"
            }
        || call.approval_id.is_some()
        || call.argument_hash != approval.argument_hash
        || call.tool_fingerprint != approval.tool_fingerprint
        || call.risk == "read_only"
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let native_candidate = if let Some(id) = native_candidate_id {
        Some(
            crate::orm_support::heap_future(|| {
                validate_native_candidate(tx, lease, approval, &current, &session, &call, id)
            })
            .await?,
        )
    } else {
        None
    };
    let parked_provider_wait = if let Some(parked) = approval.parked_provider_wait.clone() {
        Some(
            crate::orm_support::heap_future(|| {
                validate_parked_provider_wait(
                    tx,
                    lease,
                    &current,
                    &call,
                    native_candidate_id.is_some(),
                    parked,
                )
            })
            .await?,
        )
    } else {
        None
    };
    Ok(ValidatedApprovalRequest {
        current,
        session,
        call,
        native_candidate,
        parked_provider_wait,
    })
}

async fn validate_native_candidate(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    lease: &AiRunLease,
    approval: &PreparedApprovalRequest,
    current: &AiRunRecord,
    session: &AiSessionRecord,
    call: &AiToolCallRecord,
    id: AiToolCallId,
) -> Result<(AiNativeApprovalCandidateRecord, Uuid), OrmPublicError> {
    if id.0 != call.id {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let candidate = load_native_candidate(tx, lease, id).await?;
    let checkpoint_id = current
        .latest_checkpoint_id
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
    let checkpoint = crate::orm_support::heap_future(|| {
        tx.query::<AiRunCheckpointRecord>()
            .filter(AiRunCheckpointRecordWhereInput {
                id: Some(UuidFilter {
                    eq: Some(checkpoint_id),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(1)
            .fetch_one()
    })
    .await
    .map_err(OrmPublicError::from)?
    .ok_or_else(OrmPublicError::not_found)?;
    let budget = crate::orm_support::heap_future(|| {
        tx.find_by_id::<AiBudgetReservationRecord>(&candidate.budget_reservation_id)
    })
    .await
    .map_err(OrmPublicError::from)?
    .ok_or_else(OrmPublicError::not_found)?;
    if candidate.binding_hash != approval.binding_hash
        || candidate.preview_hash != approval.action_preview_hash
        || candidate.protected_control_receipt.is_none()
        || candidate
            .control_receipt_hash
            .as_deref()
            .is_none_or(|hash| !valid_digest(hash))
        || candidate
            .control_egress_decision_id
            .is_none_or(|id| id.is_nil())
        || candidate
            .control_egress_manifest_hash
            .as_deref()
            .is_none_or(|hash| !valid_digest(hash))
        || checkpoint.run_id != current.id
        || checkpoint.attempt_id != lease.attempt_id
        || checkpoint.lease_generation != lease.lease_generation
        || checkpoint.checkpoint_kind != "native_approval_provider_turn_persisted"
        || checkpoint.budget_reservation_id != Some(candidate.budget_reservation_id)
        || checkpoint.provider_response_id != call.provider_response_id
        || checkpoint.protected_state.is_none()
        || !valid_digest(&checkpoint.checkpoint_hash)
        || budget.state != "committed"
        || budget.run_id != current.id
        || budget.session_id != session.id
        || budget.attempt_id != lease.attempt_id
        || budget.lease_generation != lease.lease_generation
        || budget.principal_kind != session.owner_principal_kind
        || budget.principal_subject != lease.principal_reference.subject
        || Some(budget.provider_kind.as_str()) != call.provider_kind.as_deref()
        || Some(budget.provider_model.as_str()) != call.provider_model.as_deref()
        || budget.scope_kind != session.scope_kind
        || budget.scope_id != session.scope_id
        || budget.tenant_id != session.tenant_id
        || budget.reconciled_at.is_none()
        || budget.actual_runs != Some(1)
        || [
            budget.actual_input_tokens,
            budget.actual_cached_input_tokens,
            budget.actual_output_tokens,
            budget.actual_tool_units,
            budget.actual_image_units,
            budget.actual_cost_microunits,
        ]
        .iter()
        .any(|amount| amount.is_none_or(|value| value < 0))
        || budget.actual_cached_input_tokens > budget.actual_input_tokens
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok((candidate, checkpoint_id))
}

async fn validate_parked_provider_wait(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    lease: &AiRunLease,
    current: &AiRunRecord,
    call: &AiToolCallRecord,
    has_native_candidate: bool,
    parked: PreparedApprovalProviderWait,
) -> Result<(PreparedApprovalProviderWait, AiRunCheckpointRecord), OrmPublicError> {
    let source = crate::orm_support::heap_future(|| {
        tx.query::<AiRunCheckpointRecord>()
            .filter(AiRunCheckpointRecordWhereInput {
                id: Some(UuidFilter {
                    eq: Some(parked.source_checkpoint_id),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(1)
            .fetch_one()
    })
    .await
    .map_err(OrmPublicError::from)?
    .ok_or_else(OrmPublicError::not_found)?;
    let expected_hash = coordinator_checkpoint_hash(
        lease.run_id,
        lease.attempt_id,
        lease.lease_generation,
        parked.parked_checkpoint_id,
        "approval_wait_parked",
        &parked.provider_kind,
        &parked.provider_model,
        parked.provider_response_id.as_deref(),
        parked.budget_reservation_id,
        &parked.protected_parked_checkpoint,
    )
    .map_err(|_| OrmPublicError::new(OrmErrorCode::Conflict))?;
    if current.latest_checkpoint_id != Some(source.id)
        || source.id != parked.source_checkpoint_id
        || source.run_id != current.id
        || source.attempt_id != lease.attempt_id
        || source.lease_generation != lease.lease_generation
        || source.checkpoint_kind
            != if has_native_candidate {
                "native_approval_provider_turn_persisted"
            } else {
                "provider_turn_persisted"
            }
        || source.checkpoint_hash != parked.source_checkpoint_fingerprint
        || source.provider_response_id != parked.provider_response_id
        || source.budget_reservation_id != Some(parked.budget_reservation_id)
        || call.provider_kind.as_deref() != Some(parked.provider_kind.as_str())
        || call.provider_model.as_deref() != Some(parked.provider_model.as_str())
        || call.provider_response_id != parked.provider_response_id
        || call.budget_reservation_id != Some(parked.budget_reservation_id)
        || expected_hash != parked.parked_checkpoint_fingerprint
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok((parked, source))
}
