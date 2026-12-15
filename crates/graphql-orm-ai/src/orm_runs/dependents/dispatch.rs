//! Durable evidence of output, provider dispatch, and tool effects.

use std::collections::HashSet;

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::MutationContext;
use uuid::Uuid;

use crate::orm_read_bounds::InternalReadBound as _;
use crate::persisted_state::ToolCallState;
use crate::persistence::{
    AiApprovalRecord, AiBudgetReservationRecord, AiBudgetReservationRecordWhereInput,
    AiMessageRecord, AiMessageRecordWhereInput, AiRunRecord, AiRunStepRecord,
    AiRunStepRecordWhereInput, AiToolCallRecord, AiToolCallRecordWhereInput,
};
use crate::{AiOrmBackend, AiRunTerminalEvent};

/// Whether a stored tool-call risk is consequential: anything that is not
/// declared read-only may change something, including an unknown value.
pub(crate) fn is_consequential_risk(risk: &str) -> bool {
    risk != "read_only"
}

/// `AiRunRecord::effect_free_generation` of a run that started a consequential
/// tool call. Lease generations start at one, so no generation can match it.
pub(crate) const CONSEQUENTIAL_CALL_STARTED: i64 = 0;

/// The `AiRunRecord::effect_free_generation` update for a claim that moves
/// `run` to the lease generation `generation`. `None` leaves the value alone.
///
/// The evidence carries over only from the generation right before, or starts
/// with the first claim of the run. A run that some generation did not keep it
/// for, for example one that an older version claimed, never gets it back.
pub(crate) fn carried_effect_free_generation(
    run: &AiRunRecord,
    generation: i64,
) -> Option<Option<i64>> {
    (run.lease_generation == 0 || run.effect_free_generation == Some(run.lease_generation))
        .then_some(Some(generation))
}

/// Durable `AiRunRecord::error_code` written by owner cancellation when a tool
/// call was missing or row filtering could not be excluded for a started run,
/// so a subsequent retry refuses fail-closed without scanning the audit table.
pub(crate) const OWNER_CANCELLED_EFFECT_UNCERTAIN_CODE: &str = "owner_cancelled_effect_uncertain";

/// Returns whether one run already produced a durable assistant message.
///
/// This is the only evidence allowed to decide "already answered". The run
/// row answers first: the transaction that stores an answer records it in
/// `AiRunRecord::assistant_output_generation`, so a handle that hides the
/// message rows still sees it. A run without that record, because no answer
/// was stored or a version that does not keep it stored one, is decided by the
/// assistant messages the caller's handle can read. Both are committed rows
/// read in the caller's transaction; worker state, elapsed time, and provider
/// reports are never consulted.
pub(crate) async fn run_produced_assistant_output(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
) -> Result<bool, OrmPublicError> {
    if run.assistant_output_generation.is_some() {
        return Ok(true);
    }
    let rows = tx
        .query::<AiMessageRecord>()
        .filter(AiMessageRecordWhereInput {
            // Scoped by session first so the read stays inside one
            // conversation's indexed keyset rather than scanning globally.
            session_id: Some(UuidFilter {
                eq: Some(run.session_id),
                ..Default::default()
            }),
            run_id: Some(UuidFilter {
                eq: Some(run.id),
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

/// Returns whether committed budget rows leave any provider dispatch possible
/// for `run`.
///
/// Absence is always proven for unstarted runs (`lease_generation == 0`): a
/// reservation is made only under a lease. For a started run, absence is
/// proof-bearing only when row filtering is excluded (`filtering_excluded`)
/// and no reservation exists or every exact-run reservation is durably
/// `released`/`expired`. A row policy, active PostgreSQL row-level security,
/// or SQL Server can hide a reservation, and no read tells hidden from absent,
/// so a started run then counts as possibly dispatched. Any other reservation
/// state, including a malformed future one, remains fail-closed as possible
/// dispatch.
pub(crate) async fn run_provider_dispatch_possible(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
    filtering_excluded: bool,
) -> Result<bool, OrmPublicError> {
    if run.lease_generation > 0 && !filtering_excluded {
        return Ok(true);
    }
    visible_provider_reservation_open(tx, run.id).await
}

/// Returns whether a visible budget row of `run_id` is not durably
/// `released`/`expired`.
///
/// This reads only what the caller's handle can see. A hidden reservation
/// reads as absent, so retry decisions use [`run_provider_dispatch_possible`].
pub(crate) async fn visible_provider_reservation_open(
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
/// (non-read-only) application tool effect possible for this run, which closed,
/// or is closing, as `terminal`.
///
/// Absence is always proven for unstarted runs (`lease_generation == 0`).
///
/// A failed or cancelled run answers from its own row when it can: a
/// consequential call is recorded in `effect_free_generation` by the
/// transaction that starts it, so neither a hidden call row nor a database that
/// cannot rule one out changes the answer. That transaction and the
/// cancellation both update the run row under its row version, so a
/// cancellation either sees the record of a call that started before it or
/// prevents the call from starting. A failed or cancelled run without that
/// evidence, because an attempt of it ran under a version that did not keep
/// it, is decided by its tool calls like every other run. A
/// `recovery_required` run is always decided by its tool calls.
///
/// The tool calls prove absence only when row filtering is excluded
/// (`filtering_excluded`), the run was not recorded as
/// `owner_cancelled_effect_uncertain`, every `application_tool` step has a
/// visible tool call, and every visible non-read-only call never reached
/// execution: still awaiting native preparation or approval, control-blocked,
/// or closed while waiting for an approval that was never consumed.
/// Cancellation records an executing or source-retained call as `cancelled`,
/// and every other closure as `recovery_required`, without approval consumption
/// evidence, so such a call stays possible, as does any started run when row
/// filtering cannot be excluded (row policy, active PostgreSQL RLS, or SQL
/// Server), any unknown state, or an unbounded call set.
pub(crate) async fn run_consequential_tool_dispatch_possible(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
    terminal: AiRunTerminalEvent,
    filtering_excluded: bool,
) -> Result<bool, OrmPublicError> {
    if run.lease_generation == 0 {
        return Ok(false);
    }
    if matches!(
        terminal,
        AiRunTerminalEvent::Failed | AiRunTerminalEvent::Cancelled
    ) {
        match run.effect_free_generation {
            Some(CONSEQUENTIAL_CALL_STARTED) => return Ok(true),
            Some(generation) if generation == run.lease_generation => return Ok(false),
            _ => {}
        }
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
    for call in calls
        .iter()
        .filter(|call| is_consequential_risk(&call.risk))
    {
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
