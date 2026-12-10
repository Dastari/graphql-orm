//! Budget reservation and native approval candidate record verification.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::RetentionContext;
use uuid::Uuid;

use super::group::hash;
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiBudgetReservationRecord, AiBudgetReservationRecordWhereInput,
    AiNativeApprovalCandidateRecord, AiNativeApprovalCandidateRecordWhereInput,
    AiRunCheckpointRetentionProjection, AiToolCallRecord,
};

pub(super) async fn load_committed_budget(
    tx: &mut RetentionContext<'_, AiOrmBackend>,
    budget_id: Uuid,
    session_id: Uuid,
    run_id: Uuid,
    source: &AiRunCheckpointRetentionProjection,
) -> Result<Option<AiBudgetReservationRecord>, OrmPublicError> {
    let budgets = tx
        .query::<AiBudgetReservationRecord>()
        .filter(AiBudgetReservationRecordWhereInput {
            id: Some(UuidFilter {
                eq: Some(budget_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if budgets.len() != 1 {
        return Ok(None);
    }
    let budget = &budgets[0];
    if budget.session_id != session_id
        || budget.run_id != run_id
        || budget.attempt_id != source.attempt_id
        || budget.lease_generation != source.lease_generation
        || budget.state != "committed"
        || budget.actual_runs != Some(1)
        || budget.reconciled_at.is_none_or(|at| at > source.created_at)
        || budget.created_at > source.created_at
        || budget.provider_kind.trim().is_empty()
        || budget.provider_model.trim().is_empty()
    {
        return Ok(None);
    }
    Ok(budgets.into_iter().next())
}

pub(super) async fn load_verified_candidate(
    tx: &mut RetentionContext<'_, AiOrmBackend>,
    run_id: Uuid,
    budget_id: Uuid,
    source: &AiRunCheckpointRetentionProjection,
    calls: &[AiToolCallRecord],
) -> Result<Option<AiNativeApprovalCandidateRecord>, OrmPublicError> {
    let cohort_ids = calls
        .iter()
        .filter(|call| call.run_id == run_id && call.budget_reservation_id == Some(budget_id))
        .map(|call| call.id)
        .collect::<Vec<_>>();
    if cohort_ids.is_empty() || cohort_ids.len() > 256 {
        return Ok(None);
    }
    let candidates = tx
        .query::<AiNativeApprovalCandidateRecord>()
        .filter(AiNativeApprovalCandidateRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(run_id),
                ..Default::default()
            }),
            id: Some(UuidFilter {
                in_list: Some(cohort_ids),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if candidates.len() != 1 {
        return Ok(None);
    }
    let candidate = &candidates[0];
    if candidate.id.is_nil()
        || candidate.run_id != run_id
        || candidate.budget_reservation_id != budget_id
        || candidate.attempt_id != source.attempt_id
        || candidate.lease_generation != source.lease_generation
        || !hash(&candidate.binding_hash)
        || !hash(&candidate.preview_hash)
        || candidate
            .control_receipt_hash
            .as_deref()
            .is_none_or(|value| !hash(value))
        || candidate
            .control_egress_manifest_hash
            .as_deref()
            .is_none_or(|value| !hash(value))
        || candidate
            .control_egress_decision_id
            .is_none_or(|id| id.is_nil())
        || candidate.payload_purged_at.is_none()
        || candidate.protected_preparation.is_some()
        || candidate.protected_control_receipt.is_some()
    {
        return Ok(None);
    }
    Ok(candidates.into_iter().next())
}
