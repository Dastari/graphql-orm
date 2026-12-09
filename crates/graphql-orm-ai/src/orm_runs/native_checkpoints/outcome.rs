//! New-fence validation of native approved execution outcomes.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::MutationContext;
use uuid::Uuid;

use super::cohort::cohort;
use super::source::{candidate, source};
use super::types::{NativeCheckError, NativeTurn, PendingPhase, conflict, missing};
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiApprovalRecord, AiBudgetReservationRecord, AiRunAttemptOutcomeRecord,
    AiRunAttemptOutcomeRecordWhereInput, AiToolCallRecord,
};

/// An outcome is new-fence evidence of the one approved effect, never a rebinding of old usage.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn outcome(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run_id: Uuid,
    session_id: Uuid,
    generation: i64,
    budget: &AiBudgetReservationRecord,
    response_id: Option<&str>,
    candidate_id: Uuid,
    expected_source: Option<Uuid>,
    expected_shape: Option<(usize, usize)>,
) -> Result<(), NativeCheckError> {
    let candidate = candidate(tx, candidate_id).await?;
    let source = source(tx, &candidate, budget, response_id).await?;
    if source.run_id != run_id
        || expected_source.is_some_and(|id| id != source.id)
        || source.lease_generation.checked_add(1) != Some(generation)
    {
        return Err(conflict());
    }
    let approval_id = candidate.final_approval_id.ok_or_else(conflict)?;
    let approval = tx
        .find_by_id::<AiApprovalRecord>(&approval_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(missing)?;
    let call = tx
        .find_by_id::<AiToolCallRecord>(&candidate_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(missing)?;
    if approval.tool_call_id != candidate_id
        || approval.session_id != session_id
        || approval.binding_hash != candidate.binding_hash
        || approval.action_preview_hash != candidate.preview_hash
        || approval.state != "consumed"
        || approval.maximum_uses != 1
        || approval.consumed_uses != 1
        || approval.consumed_at.is_none()
        || approval.decided_at.is_none()
        || approval.approver_subject.is_none()
        || approval.argument_hash != call.argument_hash
        || approval.tool_fingerprint != call.tool_fingerprint
        || call.authorization_policy_version.as_deref() != Some(approval.policy_version.as_str())
        || call.authorization_state_digest.as_deref()
            != Some(approval.authorization_state_digest.as_str())
    {
        return Err(conflict());
    }
    let attempt = tx
        .query::<AiRunAttemptOutcomeRecord>()
        .filter(AiRunAttemptOutcomeRecordWhereInput {
            attempt_id: Some(UuidFilter {
                eq: Some(source.attempt_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_one()
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(missing)?;
    if attempt.run_id != run_id
        || attempt.lease_generation != source.lease_generation
        || attempt.final_state != crate::AiRunState::WaitingApproval.as_str()
        || attempt.outcome_code != "approval_wait_parked"
        || attempt.provider_response_id.as_deref() != response_id
    {
        return Err(conflict());
    }
    cohort(
        tx,
        NativeTurn {
            run_id,
            attempt_id: source.attempt_id,
            generation: source.lease_generation,
            response_id: response_id.ok_or_else(conflict)?,
            budget,
        },
        &candidate,
        PendingPhase::Completed { generation },
        expected_shape,
    )
    .await?;
    Ok(())
}
