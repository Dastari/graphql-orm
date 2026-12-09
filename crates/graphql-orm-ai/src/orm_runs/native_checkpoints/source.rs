//! Transactional native approval candidate lookup and settled source-checkpoint validation.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::MutationContext;
use uuid::Uuid;

use super::super::fencing::coordinator_checkpoint_hash;
use super::types::{NativeCheckError, SOURCE_KIND, conflict, missing};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiBudgetReservationRecord, AiNativeApprovalCandidateRecord, AiRunCheckpointRecord,
    AiRunCheckpointRecordWhereInput,
};
use crate::{AiOrmBackend, AiRunId};

pub(crate) async fn candidate(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    id: Uuid,
) -> Result<AiNativeApprovalCandidateRecord, NativeCheckError> {
    tx.find_by_id::<AiNativeApprovalCandidateRecord>(&id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(missing)
}

pub(crate) async fn source(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    candidate: &AiNativeApprovalCandidateRecord,
    budget: &AiBudgetReservationRecord,
    response_id: Option<&str>,
) -> Result<AiRunCheckpointRecord, NativeCheckError> {
    let id = candidate.settled_checkpoint_id.ok_or_else(conflict)?;
    let source = tx
        .query::<AiRunCheckpointRecord>()
        .filter(AiRunCheckpointRecordWhereInput {
            id: Some(UuidFilter {
                eq: Some(id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_one()
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(missing)?;
    let protected = source
        .protected_state
        .as_ref()
        .filter(|state| {
            serde_json::to_vec(state).is_ok_and(|bytes| bytes.len() <= 64 * 1024 * 1024)
        })
        .ok_or_else(conflict)?;
    if source.checkpoint_kind != SOURCE_KIND
        || source.run_id != candidate.run_id
        || source.attempt_id != candidate.attempt_id
        || source.lease_generation != candidate.lease_generation
        || source.budget_reservation_id != Some(candidate.budget_reservation_id)
        || source.budget_reservation_id != Some(budget.id)
        || source.assistant_message_id.is_some()
        || source.provider_response_id.as_deref() != response_id
        || budget.attempt_id != source.attempt_id
        || budget.lease_generation != source.lease_generation
        || coordinator_checkpoint_hash(
            AiRunId(source.run_id),
            source.attempt_id,
            source.lease_generation,
            source.id,
            SOURCE_KIND,
            &budget.provider_kind,
            &budget.provider_model,
            response_id,
            budget.id,
            protected,
        )
        .map_err(|_| conflict())?
            != source.checkpoint_hash
    {
        return Err(conflict());
    }
    Ok(source)
}
