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
    AiAuditEventRecord, AiRunStepRecord, AiRunStepRecordWhereInput, AiToolCallRecord,
    AiToolCallRecordWhereInput, CreateAiAuditEventRecordInput, UpdateAiRunStepRecordInput,
    UpdateAiToolCallRecordInput,
};

/// How [`close_open_tool_calls_of_run`] handles a missing tool step row.
#[derive(Clone, Copy, Debug)]
pub(crate) enum MissingToolStepPolicy<'a> {
    /// Fail the transaction with [`missing_linked_row`] because row filtering
    /// may be hiding the step.
    FailIfMissing,
    /// Skip the missing step because row filtering has been excluded and the
    /// step is proven absent.
    SkipMissing,
    /// Close the tool call without its step and append a redacted audit event
    /// recording the skipped step (used for restore closure and active worker
    /// completion so a missing or hidden step cannot block closing the run).
    SkipAndAudit {
        actor_principal_kind: &'a str,
        actor_subject: &'a str,
        action: &'a str,
        reason_code: &'a str,
    },
}

impl MissingToolStepPolicy<'_> {
    pub(crate) fn from_filtering_excluded(filtering_excluded: bool) -> Self {
        if filtering_excluded {
            Self::SkipMissing
        } else {
            Self::FailIfMissing
        }
    }
}

/// Moves one tool call to a terminal closed state via CAS and returns the
/// updated record.
pub(crate) async fn close_tool_call_record(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    call: &AiToolCallRecord,
    state: &str,
    reason_code: &str,
    now: i64,
) -> Result<AiToolCallRecord, OrmPublicError> {
    let outcome = crate::orm_support::heap_future(|| {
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
                state: Some(state.to_owned()),
                authorization_code: Some(Some(reason_code.to_owned())),
                completed_at: Some(Some(now)),
                ..Default::default()
            },
        )
    })
    .await
    .map_err(OrmPublicError::from)?;
    let ConditionalUpdateOutcome::Updated(updated) = outcome else {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    };
    Ok(updated)
}

/// Moves one run step to a terminal closed state via CAS and returns the
/// updated record.
pub(crate) async fn close_run_step_record(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    step: &AiRunStepRecord,
    state: &str,
    finished_at: Option<i64>,
    error_code: Option<&str>,
) -> Result<AiRunStepRecord, OrmPublicError> {
    let outcome = crate::orm_support::heap_future(|| {
        tx.compare_and_swap::<AiRunStepRecord>(
            &step.id,
            step.row_version,
            AiRunStepRecordWhereInput::default(),
            UpdateAiRunStepRecordInput {
                state: Some(state.to_owned()),
                finished_at: finished_at.map(Some),
                error_code: error_code.map(|code| Some(code.to_owned())),
                ..Default::default()
            },
        )
    })
    .await
    .map_err(OrmPublicError::from)?;
    let ConditionalUpdateOutcome::Updated(updated) = outcome else {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    };
    Ok(updated)
}

/// Closes every still-open tool call of `run_id`, and its matching step, as
/// `recovery_required` in the caller's transaction.
///
/// The effect of an interrupted tool call is unknown: recording it as
/// `recovery_required` never claims that the tool ran or did not run, keeps
/// its approval, provenance, and retained output intact for operator review,
/// and lets session retention purge a deleted session.
///
/// Missing step handling follows `missing_step_policy`.
pub(crate) async fn close_open_tool_calls_of_run(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run_id: Uuid,
    reason_code: &str,
    now: i64,
    missing_step_policy: MissingToolStepPolicy<'_>,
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
        if step.is_none() && matches!(missing_step_policy, MissingToolStepPolicy::FailIfMissing) {
            return Err(missing_linked_row(false));
        }
        close_tool_call_record(tx, &call, "recovery_required", reason_code, now).await?;
        if let Some(step) = step {
            if step.run_id == run_id
                && step.lease_generation == call.lease_generation
                && step.finished_at.is_none()
            {
                close_run_step_record(tx, &step, "recovery_required", Some(now), Some(reason_code))
                    .await?;
            }
        } else if let MissingToolStepPolicy::SkipAndAudit {
            actor_principal_kind,
            actor_subject,
            action,
            reason_code: audit_reason,
        } = missing_step_policy
        {
            crate::orm_support::heap_future(|| {
                tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                    actor_principal_kind: actor_principal_kind.to_owned(),
                    actor_subject: actor_subject.to_owned(),
                    action: action.to_owned(),
                    resource_kind: "ai_run_step".to_owned(),
                    resource_reference: call.id.to_string(),
                    outcome: "skipped".to_owned(),
                    reason_code: audit_reason.to_owned(),
                    correlation_id: run_id.to_string(),
                    causation_id: Some(run_id.to_string()),
                    policy_version: None,
                })
            })
            .await
            .map_err(OrmPublicError::from)?;
        }
    }
    Ok(())
}
