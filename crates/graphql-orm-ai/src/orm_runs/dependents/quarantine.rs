//! Quarantine of queued runs that can never be claimed.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};

use crate::orm_runs::{close_run_dependents_with_calls, exact_state};
use crate::persistence::{
    AiAuditEventRecord, AiRunRecord, AiSessionRecord, CreateAiAuditEventRecordInput,
    UpdateAiRunRecordInput,
};
use crate::{AiOrmBackend, AiRunState};

/// Closes a queued or retry-scheduled run whose durable claim state is
/// malformed, so it cannot block the bounded claim window.
pub(in crate::orm_runs) async fn quarantine_unclaimable_run(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    current: &AiRunRecord,
    worker_id: &str,
    now: i64,
) -> Result<(), OrmPublicError> {
    const CODE: &str = "claim_state_invalid";
    let update = tx
        .compare_and_swap::<AiRunRecord>(
            &current.id,
            current.row_version,
            exact_state(&current.state),
            UpdateAiRunRecordInput {
                recovery_examined_at: (current.recovery_examined_at != 0).then_some(0),
                state: Some(AiRunState::RecoveryRequired.as_str().to_owned()),
                attempt_id: Some(None),
                lease_owner: Some(None),
                lease_expires_at: Some(None),
                lease_heartbeat_at: Some(None),
                next_attempt_at: Some(None),
                error_code: Some(Some(CODE.to_owned())),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(update, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    close_run_dependents_with_calls(
        tx,
        current,
        AiRunState::RecoveryRequired,
        Some(CODE),
        now,
        false,
    )
    .await?;
    // Reconcile per-principal triage state when the owning session row is still
    // present so a deferred `PendingTurnEnd` settle or settled marker never
    // stays stuck behind a quarantined run.
    if let Some(session) = tx
        .find_by_id::<AiSessionRecord>(&current.session_id)
        .await
        .map_err(OrmPublicError::from)?
    {
        crate::orm_support::heap_future(|| {
            crate::orm_session_triage::on_run_terminal(
                tx,
                &session,
                current.id,
                AiRunState::RecoveryRequired,
                now,
            )
        })
        .await?;
    }
    // No terminal event or attempt outcome is written: both validate the very
    // linkage that is malformed here. The audit row and the run state are the
    // durable record; clients observe the state on their next read.
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "ai_worker".to_owned(),
        actor_subject: worker_id.to_owned(),
        action: "ai.run.claim_quarantined".to_owned(),
        resource_kind: "ai_run".to_owned(),
        resource_reference: current.id.to_string(),
        outcome: "denied".to_owned(),
        reason_code: CODE.to_owned(),
        correlation_id: current.id.to_string(),
        causation_id: None,
        policy_version: None,
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(())
}
