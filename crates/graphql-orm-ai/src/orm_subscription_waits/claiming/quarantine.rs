//! Claim-time quarantine of invalid waiters.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::ConditionalUpdateOutcome;
use uuid::Uuid;

use crate::orm_runs::{exact_state, missing_linked_row};
use crate::orm_subscription_waits::support::{
    run_step_row_version_only, tool_call_exact_state, waiter_exact_state,
};
use crate::persistence::{
    AiAuditEventRecord, AiRunRecord, AiRunStepRecord, AiSessionRecord, AiSubscriptionWaiterRecord,
    AiToolCallRecord, CreateAiAuditEventRecordInput, UpdateAiRunRecordInput,
    UpdateAiRunStepRecordInput, UpdateAiSubscriptionWaiterRecordInput, UpdateAiToolCallRecordInput,
};
use crate::{AiOrmBackend, AiRunState};

const REASON: &str = "subscription_wait_graph_invalid";
/// The state of the call and the step of an open wait.
const WAITING: &str = "waiting_subscription";

/// Closes a waiter that can never be claimed, the run that waits on it, and
/// the tool call it belongs to. `run` and `call` are the linked rows that were
/// found.
pub(super) async fn quarantine_waiter_candidate(
    tx: &mut graphql_orm::graphql::orm::MutationContext<'_, AiOrmBackend>,
    waiter: &AiSubscriptionWaiterRecord,
    run: Option<&AiRunRecord>,
    call: Option<&AiToolCallRecord>,
    missing_row_is_defect: bool,
    worker_id: &str,
    now: i64,
) -> Result<(), OrmPublicError> {
    let waiter_state = if run.is_some_and(|run| {
        AiRunState::from_persisted(&run.state).is_some_and(AiRunState::is_terminal)
    }) {
        "cancelled"
    } else {
        "recovery_required"
    };
    if !matches!(
        tx.compare_and_swap::<AiSubscriptionWaiterRecord>(
            &waiter.id,
            waiter.row_version,
            waiter_exact_state(&waiter.state),
            UpdateAiSubscriptionWaiterRecordInput {
                state: Some(waiter_state.to_owned()),
                claim_owner: Some(None),
                claim_expires_at: Some(None),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?,
        ConditionalUpdateOutcome::Updated(_)
    ) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    if let Some(run) = run
        && run.state == AiRunState::WaitingSubscription.as_str()
    {
        if !matches!(
            tx.compare_and_swap::<AiRunRecord>(
                &run.id,
                run.row_version,
                exact_state(&run.state),
                UpdateAiRunRecordInput {
                    state: Some(AiRunState::RecoveryRequired.as_str().to_owned()),
                    next_attempt_at: Some(None),
                    error_code: Some(Some(REASON.to_owned())),
                    ..Default::default()
                },
            )
            .await
            .map_err(OrmPublicError::from)?,
            ConditionalUpdateOutcome::Updated(_)
        ) {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        // Reconcile per-principal triage state when the owning session row is
        // present so a deferred `PendingTurnEnd` settle or settled marker never
        // stays stuck behind a quarantined subscription-wait run.
        if let Some(session) = tx
            .find_by_id::<AiSessionRecord>(&run.session_id)
            .await
            .map_err(OrmPublicError::from)?
        {
            crate::orm_support::heap_future(|| {
                crate::orm_session_triage::on_run_terminal(
                    tx,
                    &session,
                    run.id,
                    AiRunState::RecoveryRequired,
                    now,
                )
            })
            .await?;
        }
    }
    // A run that does not wait here keeps its call as it is.
    if run.is_none_or(|run| run.state == AiRunState::WaitingSubscription.as_str()) {
        match call {
            Some(call) if call.run_id == waiter.run_id => {
                close_waiting_call(tx, call, missing_row_is_defect, now).await?;
            }
            Some(_) => {}
            // The step has the ID of its call.
            None => {
                close_waiting_step(
                    tx,
                    waiter.tool_call_id,
                    waiter.run_id,
                    missing_row_is_defect,
                    now,
                )
                .await?;
            }
        }
    }
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "ai_worker".to_owned(),
        actor_subject: worker_id.to_owned(),
        action: "ai.subscription_wait.claim_quarantined".to_owned(),
        resource_kind: "ai_subscription_waiter".to_owned(),
        resource_reference: waiter.id.to_string(),
        outcome: waiter_state.to_owned(),
        reason_code: REASON.to_owned(),
        correlation_id: waiter.run_id.to_string(),
        causation_id: Some(waiter.id.to_string()),
        policy_version: None,
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(())
}

/// Closes the tool call of a quarantined wait, and its step, like any other
/// closed wait. Left open, they would keep retention from ever purging the
/// session: nothing examines a call whose run has closed.
async fn close_waiting_call(
    tx: &mut graphql_orm::graphql::orm::MutationContext<'_, AiOrmBackend>,
    call: &AiToolCallRecord,
    missing_row_is_defect: bool,
    now: i64,
) -> Result<(), OrmPublicError> {
    if call.state != WAITING || call.completed_at.is_some() {
        return Ok(());
    }
    if !matches!(
        tx.compare_and_swap::<AiToolCallRecord>(
            &call.id,
            call.row_version,
            tool_call_exact_state(&call.state),
            UpdateAiToolCallRecordInput {
                state: Some("recovery_required".to_owned()),
                authorization_code: Some(Some(REASON.to_owned())),
                completed_at: Some(Some(now)),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?,
        ConditionalUpdateOutcome::Updated(_)
    ) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    close_waiting_step(tx, call.id, call.run_id, missing_row_is_defect, now).await
}

/// Closes the step of a wait, if it belongs to `run_id` and still waits.
async fn close_waiting_step(
    tx: &mut graphql_orm::graphql::orm::MutationContext<'_, AiOrmBackend>,
    call_id: Uuid,
    run_id: Uuid,
    missing_row_is_defect: bool,
    now: i64,
) -> Result<(), OrmPublicError> {
    let Some(step) = tx
        .find_by_id::<AiRunStepRecord>(&call_id)
        .await
        .map_err(OrmPublicError::from)?
    else {
        if missing_row_is_defect {
            return Ok(());
        }
        return Err(missing_linked_row(false));
    };
    if step.run_id != run_id || step.state != WAITING {
        return Ok(());
    }
    if !matches!(
        tx.compare_and_swap::<AiRunStepRecord>(
            &step.id,
            step.row_version,
            run_step_row_version_only(),
            UpdateAiRunStepRecordInput {
                state: Some("recovery_required".to_owned()),
                finished_at: Some(Some(now)),
                error_code: Some(Some(REASON.to_owned())),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?,
        ConditionalUpdateOutcome::Updated(_)
    ) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}
