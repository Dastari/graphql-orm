//! Durable evidence of output, provider dispatch, and tool effects.

use std::collections::HashSet;

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::MutationContext;
use uuid::Uuid;

use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persisted_state::ToolCallState;
use crate::persistence::{
    AiApprovalRecord, AiBudgetReservationRecord, AiBudgetReservationRecordWhereInput,
    AiMessageRecord, AiMessageRecordWhereInput, AiRunRecord, AiRunStepRecord,
    AiRunStepRecordWhereInput, AiToolCallRecord, AiToolCallRecordWhereInput,
};

/// Durable `AiRunRecord::error_code` written by owner cancellation when a tool
/// call was missing or row filtering could not be excluded for a started run,
/// so a subsequent retry refuses fail-closed without scanning the audit table.
pub(crate) const OWNER_CANCELLED_EFFECT_UNCERTAIN_CODE: &str = "owner_cancelled_effect_uncertain";

/// Returns whether one run already produced a durable assistant message.
///
/// This is the only evidence allowed to decide "already answered". It reads
/// committed rows in the caller's transaction and never consults worker state,
/// elapsed time, or a provider report.
pub(crate) async fn run_produced_assistant_output(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
    run_id: Uuid,
) -> Result<bool, OrmPublicError> {
    let rows = tx
        .query::<AiMessageRecord>()
        .filter(AiMessageRecordWhereInput {
            // Scoped by session first so the read stays inside one
            // conversation's indexed keyset rather than scanning globally.
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            run_id: Some(UuidFilter {
                eq: Some(run_id),
                ..Default::default()
            }),
            message_role: Some(StringFilter {
                eq: Some("assistant".to_owned()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    Ok(!rows.is_empty())
}

/// Returns whether committed budget rows leave any provider dispatch possible.
///
/// Absence is proof-bearing only when no reservation exists or every exact-run
/// reservation is durably `released`/`expired`. Any other value, including a
/// malformed future state, remains fail-closed as possible dispatch.
pub(crate) async fn run_provider_dispatch_possible(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run_id: Uuid,
) -> Result<bool, OrmPublicError> {
    let rows = tx
        .query::<AiBudgetReservationRecord>()
        .filter(AiBudgetReservationRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(run_id),
                ..Default::default()
            }),
            state: Some(StringFilter {
                not_in: Some(vec![
                    crate::AiBudgetReservationState::Released
                        .as_str()
                        .to_owned(),
                    crate::AiBudgetReservationState::Expired.as_str().to_owned(),
                ]),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    Ok(!rows.is_empty())
}

/// Returns whether committed tool-call rows leave a consequential
/// (non-read-only) application tool effect possible for this run.
///
/// Absence is proof-bearing only for unstarted runs (`lease_generation == 0`)
/// or when row filtering is excluded (`filtering_excluded`), the run was not
/// recorded as `owner_cancelled_effect_uncertain`, every `application_tool`
/// step has a visible tool call, and every visible non-read-only call never
/// reached execution: still awaiting native preparation or approval, control-
/// blocked, or closed while waiting for an approval that was never consumed.
/// Cancellation records an executing or source-retained call as `cancelled`,
/// and every other closure as `recovery_required`, without approval consumption
/// evidence, so such a call stays possible, as does any started run when row
/// filtering cannot be excluded (row policy, active PostgreSQL RLS, or SQL
/// Server), any unknown state, or an unbounded call set.
pub(crate) async fn run_consequential_tool_dispatch_possible(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
    filtering_excluded: bool,
) -> Result<bool, OrmPublicError> {
    if run.lease_generation == 0 {
        return Ok(false);
    }
    if run.error_code.as_deref() == Some(OWNER_CANCELLED_EFFECT_UNCERTAIN_CODE) {
        return Ok(true);
    }
    if !filtering_excluded {
        return Ok(true);
    }
    const MAXIMUM_CALLS: usize = 4_096;
    let calls = tx
        .query::<AiToolCallRecord>()
        .filter(AiToolCallRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(run.id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(MAXIMUM_CALLS as i64 + 1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if calls.len() > MAXIMUM_CALLS {
        return Ok(true);
    }
    let visible_call_ids = calls.iter().map(|call| call.id).collect::<HashSet<_>>();
    // An application-tool step whose tool call row cannot be read leaves the
    // tool's risk and dispatch state unknown, so a consequential effect stays
    // possible.
    let steps = tx
        .query::<AiRunStepRecord>()
        .filter(AiRunStepRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(run.id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(MAXIMUM_CALLS as i64 + 1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if steps.len() > MAXIMUM_CALLS {
        return Ok(true);
    }
    if steps
        .iter()
        .any(|step| step.step_kind == "application_tool" && !visible_call_ids.contains(&step.id))
    {
        return Ok(true);
    }
    for call in calls.iter().filter(|call| call.risk != "read_only") {
        let never_dispatched = match ToolCallState::from_persisted(&call.state) {
            Some(
                ToolCallState::ControlBlocked
                | ToolCallState::ApprovalPrepared
                | ToolCallState::WaitingApproval,
            ) => true,
            // One transaction consumes the approval and starts the call.
            Some(ToolCallState::Cancelled | ToolCallState::RecoveryRequired) => {
                match call.approval_id {
                    Some(approval_id) => tx
                        .find_by_id::<AiApprovalRecord>(&approval_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .is_some_and(|approval| {
                            approval.tool_call_id == call.id
                                && approval.consumed_uses == 0
                                && approval.consumed_at.is_none()
                                && approval.state != "consumed"
                        }),
                    None => false,
                }
            }
            _ => false,
        };
        if !never_dispatched {
            return Ok(true);
        }
    }
    Ok(false)
}
