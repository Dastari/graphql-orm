//! Snapshot verification and transactional updates for cancelled approval waits.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use time::OffsetDateTime;

use super::cancellation_validation::validate_cancellation_graph;
use super::support::{
    ReconciledWaitOutcome, load_attempt_outcome_by_attempt_id, load_checkpoint_by_id,
};
use crate::orm_runs::prepared::PreparedApprovalWaitCancellation;
use crate::persistence::{
    AiApprovalRecord, AiApprovalRecordWhereInput, AiRunRecord, AiRunStepRecord,
    AiRunStepRecordWhereInput, AiSessionRecord, AiToolCallRecord, AiToolCallRecordWhereInput,
    UpdateAiApprovalRecordInput, UpdateAiRunStepRecordInput, UpdateAiToolCallRecordInput,
};
use crate::{AiOrmBackend, AiRunState};

/// Verified run, session, and wait-mode context for reconciling one wait cancellation.
pub(super) struct CancellationContext<'a> {
    pub(super) run: &'a AiRunRecord,
    pub(super) session: &'a AiSessionRecord,
    pub(super) expected_owner_principal_kind: &'a str,
    pub(super) expected_owner_subject: &'a str,
    pub(super) expected_scope_kind: &'a str,
    pub(super) expected_scope_id: &'a str,
    pub(super) expected_tenant_id: &'a Option<String>,
    pub(super) outcome_code: &'a str,
    pub(super) parked_wait: bool,
    pub(super) active_wait: bool,
    pub(super) now: OffsetDateTime,
}

/// Verifies snapshots, validates the cancellation graph, and applies terminal CAS updates.
pub(super) async fn apply_wait_cancellation(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    ctx: &CancellationContext<'_>,
    cancellation: PreparedApprovalWaitCancellation,
) -> Result<ReconciledWaitOutcome, OrmPublicError> {
    verify_cancellation_snapshots(tx, &cancellation).await?;
    let provider_response_id = validate_cancellation_graph(tx, ctx, &cancellation).await?;
    let PreparedApprovalWaitCancellation {
        call,
        step,
        approval,
        next_approval_state,
        call_state,
        ..
    } = cancellation;

    if let Some(next_state) = next_approval_state {
        let approval_update = tx
            .compare_and_swap::<AiApprovalRecord>(
                &approval.id,
                approval.row_version,
                AiApprovalRecordWhereInput::default(),
                UpdateAiApprovalRecordInput {
                    state: Some(next_state),
                    ..Default::default()
                },
            )
            .await
            .map_err(OrmPublicError::from)?;
        if !matches!(approval_update, ConditionalUpdateOutcome::Updated(_)) {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
    }
    let call_update = tx
        .compare_and_swap::<AiToolCallRecord>(
            &call.id,
            call.row_version,
            AiToolCallRecordWhereInput::default(),
            UpdateAiToolCallRecordInput {
                state: Some(call_state.clone()),
                completed_at: Some(Some(ctx.now.unix_timestamp())),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(call_update, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let step_update = tx
        .compare_and_swap::<AiRunStepRecord>(
            &step.id,
            step.row_version,
            AiRunStepRecordWhereInput::default(),
            UpdateAiRunStepRecordInput {
                state: Some(call_state),
                finished_at: Some(Some(ctx.now.unix_timestamp())),
                error_code: Some(Some(ctx.outcome_code.to_owned())),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(step_update, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(ReconciledWaitOutcome {
        final_state: AiRunState::Cancelled,
        approval_id: Some(approval.id),
        tool_call_id: Some(call.id),
        provider_response_id: Some(provider_response_id),
        audit_outcome: "cancelled",
    })
}

async fn verify_cancellation_snapshots(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    cancellation: &PreparedApprovalWaitCancellation,
) -> Result<(), OrmPublicError> {
    let current_call = tx
        .find_by_id::<AiToolCallRecord>(&cancellation.call.id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    let current_step = tx
        .find_by_id::<AiRunStepRecord>(&cancellation.step.id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    let current_approval = tx
        .find_by_id::<AiApprovalRecord>(&cancellation.approval.id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    let current_checkpoint = load_checkpoint_by_id(tx, cancellation.checkpoint.id)
        .await?
        .ok_or_else(OrmPublicError::not_found)?;
    let current_parked_checkpoint = match cancellation.parked_checkpoint.as_ref() {
        Some(parked) => Some(
            load_checkpoint_by_id(tx, parked.id)
                .await?
                .ok_or_else(OrmPublicError::not_found)?,
        ),
        None => None,
    };
    let current_attempt_outcome = match cancellation.attempt_outcome.as_ref() {
        Some(outcome) => Some(
            load_attempt_outcome_by_attempt_id(tx, outcome.attempt_id)
                .await?
                .ok_or_else(OrmPublicError::not_found)?,
        ),
        None => None,
    };
    if current_call != cancellation.call
        || current_step != cancellation.step
        || current_approval != cancellation.approval
        || current_checkpoint != cancellation.checkpoint
        || current_parked_checkpoint != cancellation.parked_checkpoint
        || current_attempt_outcome != cancellation.attempt_outcome
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}
