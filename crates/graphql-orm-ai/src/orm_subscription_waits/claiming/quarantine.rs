//! Claim-time quarantine of invalid waiters.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::ConditionalUpdateOutcome;

use crate::orm_runs::exact_state;
use crate::orm_subscription_waits::support::waiter_exact_state;
use crate::persistence::{
    AiAuditEventRecord, AiRunRecord, AiSessionRecord, AiSubscriptionWaiterRecord,
    CreateAiAuditEventRecordInput, UpdateAiRunRecordInput, UpdateAiSubscriptionWaiterRecordInput,
};
use crate::{AiOrmBackend, AiRunState};

pub(super) async fn quarantine_waiter_candidate(
    tx: &mut graphql_orm::graphql::orm::MutationContext<'_, AiOrmBackend>,
    waiter: &AiSubscriptionWaiterRecord,
    run: Option<&AiRunRecord>,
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
                    error_code: Some(Some("subscription_wait_graph_invalid".to_owned())),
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
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "ai_worker".to_owned(),
        actor_subject: worker_id.to_owned(),
        action: "ai.subscription_wait.claim_quarantined".to_owned(),
        resource_kind: "ai_subscription_waiter".to_owned(),
        resource_reference: waiter.id.to_string(),
        outcome: waiter_state.to_owned(),
        reason_code: "subscription_wait_graph_invalid".to_owned(),
        correlation_id: waiter.run_id.to_string(),
        causation_id: Some(waiter.id.to_string()),
        policy_version: None,
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(())
}
