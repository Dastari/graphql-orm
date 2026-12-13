//! Closure of still-open tool calls and steps when a run leaves live execution.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use uuid::Uuid;

use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::missing_linked_row;
use crate::persisted_state::ToolCallState;
use crate::persistence::{
    AiRunStepRecord, AiRunStepRecordWhereInput, AiToolCallRecord, AiToolCallRecordWhereInput,
    UpdateAiRunStepRecordInput, UpdateAiToolCallRecordInput,
};

/// Closes every still-open tool call of `run_id`, and its matching step, as
/// `recovery_required` in the caller's transaction.
///
/// The effect of an interrupted tool call is unknown: recording it as
/// `recovery_required` never claims that the tool ran or did not run, keeps
/// its approval, provenance, and retained output intact for operator review,
/// and lets session retention purge a deleted session.
///
/// A step row that is not found is skipped only when `missing_row_is_defect`
/// proves nothing can be filtering this worker's reads; otherwise the call is
/// not closed without its step and the transaction fails with
/// [`missing_linked_row`].
pub(crate) async fn close_open_tool_calls_of_run(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run_id: Uuid,
    reason_code: &str,
    now: i64,
    missing_row_is_defect: bool,
) -> Result<(), OrmPublicError> {
    const MAXIMUM_CALLS: usize = 4_096;
    let calls = crate::orm_support::heap_future(|| {
        tx.query::<AiToolCallRecord>()
            .filter(AiToolCallRecordWhereInput {
                run_id: Some(UuidFilter {
                    eq: Some(run_id),
                    ..Default::default()
                }),
                state: Some(StringFilter {
                    in_list: Some(vec![
                        ToolCallState::Executing.as_str().to_owned(),
                        ToolCallState::SourceRetained.as_str().to_owned(),
                        ToolCallState::WaitingApproval.as_str().to_owned(),
                        ToolCallState::WaitingSubscription.as_str().to_owned(),
                    ]),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(MAXIMUM_CALLS as i64 + 1)
            .fetch_all()
    })
    .await
    .map_err(OrmPublicError::from)?;
    if calls.len() > MAXIMUM_CALLS {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    for call in calls {
        if call.completed_at.is_some() {
            continue;
        }
        let step = crate::orm_support::heap_future(|| tx.find_by_id::<AiRunStepRecord>(&call.id))
            .await
            .map_err(OrmPublicError::from)?;
        if step.is_none() && !missing_row_is_defect {
            return Err(missing_linked_row(false));
        }
        let call_update = crate::orm_support::heap_future(|| {
            tx.compare_and_swap::<AiToolCallRecord>(
                &call.id,
                call.row_version,
                AiToolCallRecordWhereInput {
                    state: Some(StringFilter {
                        eq: Some(call.state.clone()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                UpdateAiToolCallRecordInput {
                    state: Some("recovery_required".to_owned()),
                    authorization_code: Some(Some(reason_code.to_owned())),
                    completed_at: Some(Some(now)),
                    ..Default::default()
                },
            )
        })
        .await
        .map_err(OrmPublicError::from)?;
        if !matches!(call_update, ConditionalUpdateOutcome::Updated(_)) {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        if let Some(step) = step
            && step.run_id == run_id
            && step.lease_generation == call.lease_generation
            && step.finished_at.is_none()
        {
            let step_update = crate::orm_support::heap_future(|| {
                tx.compare_and_swap::<AiRunStepRecord>(
                    &step.id,
                    step.row_version,
                    AiRunStepRecordWhereInput::default(),
                    UpdateAiRunStepRecordInput {
                        state: Some("recovery_required".to_owned()),
                        finished_at: Some(Some(now)),
                        error_code: Some(Some(reason_code.to_owned())),
                        ..Default::default()
                    },
                )
            })
            .await
            .map_err(OrmPublicError::from)?;
            if !matches!(step_update, ConditionalUpdateOutcome::Updated(_)) {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            }
        }
    }
    Ok(())
}
