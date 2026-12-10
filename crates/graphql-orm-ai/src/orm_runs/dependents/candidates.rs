//! Abandonment of prepared native approval candidates when a run closes non-completed.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use uuid::Uuid;

use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiNativeApprovalCandidateRecord, AiNativeApprovalCandidateRecordWhereInput, AiRunStepRecord,
    AiRunStepRecordWhereInput, AiToolCallRecord, AiToolCallRecordWhereInput,
    UpdateAiNativeApprovalCandidateRecordInput, UpdateAiRunStepRecordInput,
    UpdateAiToolCallRecordInput,
};
use crate::{AiOrmBackend, AiRunState};

pub(crate) async fn abandon_native_approval_candidates(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run_id: Uuid,
    final_state: AiRunState,
    now: i64,
) -> Result<(), OrmPublicError> {
    let candidates = tx
        .query::<AiNativeApprovalCandidateRecord>()
        .filter(AiNativeApprovalCandidateRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(run_id),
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
        .await
        .map_err(OrmPublicError::from)?;
    if candidates.len() > 1 || (!candidates.is_empty() && final_state == AiRunState::Completed) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    for candidate in candidates {
        let call = tx
            .find_by_id::<AiToolCallRecord>(&candidate.id)
            .await
            .map_err(OrmPublicError::from)?
            .ok_or_else(OrmPublicError::not_found)?;
        let step = tx
            .find_by_id::<AiRunStepRecord>(&candidate.id)
            .await
            .map_err(OrmPublicError::from)?
            .ok_or_else(OrmPublicError::not_found)?;
        if call.run_id != run_id
            || step.run_id != run_id
            || call.lease_generation != candidate.lease_generation
            || step.lease_generation != candidate.lease_generation
            || call.state != "approval_prepared"
            || step.state != "approval_prepared"
            || call.approval_id.is_some()
            || candidate.final_approval_id.is_some()
        {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        if !matches!(
            tx.compare_and_swap::<AiToolCallRecord>(
                &call.id,
                call.row_version,
                AiToolCallRecordWhereInput::default(),
                UpdateAiToolCallRecordInput {
                    state: Some("cancelled".to_owned()),
                    authorization_code: Some(Some("native_approval_abandoned".to_owned())),
                    completed_at: Some(Some(now)),
                    ..Default::default()
                }
            )
            .await
            .map_err(OrmPublicError::from)?,
            ConditionalUpdateOutcome::Updated(_)
        ) || !matches!(
            tx.compare_and_swap::<AiRunStepRecord>(
                &step.id,
                step.row_version,
                AiRunStepRecordWhereInput::default(),
                UpdateAiRunStepRecordInput {
                    state: Some("cancelled".to_owned()),
                    finished_at: Some(Some(now)),
                    error_code: Some(Some("native_approval_abandoned".to_owned())),
                    ..Default::default()
                }
            )
            .await
            .map_err(OrmPublicError::from)?,
            ConditionalUpdateOutcome::Updated(_)
        ) || !matches!(
            tx.compare_and_swap::<AiNativeApprovalCandidateRecord>(
                &candidate.id,
                candidate.row_version,
                AiNativeApprovalCandidateRecordWhereInput::default(),
                UpdateAiNativeApprovalCandidateRecordInput {
                    state: Some("abandoned".to_owned()),
                    ..Default::default()
                }
            )
            .await
            .map_err(OrmPublicError::from)?,
            ConditionalUpdateOutcome::Updated(_)
        ) {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
    }
    Ok(())
}
