//! Fenced CAS transition, quarantine recording, and outcome/event emission for
//! one reconciled expired lease.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use time::OffsetDateTime;

use super::super::super::dependents::close_run_dependents;
use super::super::super::events::{append_attempt_outcome, append_terminal_run_event};
use super::super::super::fencing::exact_state;
use super::super::super::types::AiRunLease;
use super::super::classification::ExpiredLeaseTransition;
use super::reconcile::ExpiredLeaseRecovery;
use crate::persistence::{
    AiAuditEventRecord, AiRunRecord, CreateAiAuditEventRecordInput, UpdateAiRunRecordInput,
};
use crate::{AiOrmBackend, AiRunState, AiRunTerminalEvent};

/// Persists the reconciled transition or quarantine state inside the caller's
/// transaction using optimistic CAS fencing.
pub(super) async fn commit_expired_lease_recovery(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    current: &AiRunRecord,
    lease: Result<AiRunLease, OrmPublicError>,
    transition: ExpiredLeaseTransition,
    quarantined: bool,
    now: OffsetDateTime,
) -> Result<ExpiredLeaseRecovery, OrmPublicError> {
    let update = tx
        .compare_and_swap::<AiRunRecord>(
            &current.id,
            current.row_version,
            exact_state(&current.state),
            UpdateAiRunRecordInput {
                recovery_examined_at: (current.recovery_examined_at != 0).then_some(0),
                state: Some(transition.next_state.as_str().to_owned()),
                attempt_id: Some(None),
                lease_owner: Some(None),
                lease_expires_at: Some(None),
                lease_heartbeat_at: Some(None),
                retry_count: Some(transition.next_retry_count),
                next_attempt_at: Some(transition.next_attempt_at),
                error_code: Some(
                    (transition.next_state != AiRunState::Completed)
                        .then_some(transition.outcome_code.to_owned()),
                ),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(update, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    if quarantined {
        // No attempt outcome or terminal event is written: both validate the
        // linkage that failed classification. The audit row and the run state
        // are the durable record; clients observe the state on their next read.
        // The run's approvals and parked provider session still close here.
        close_run_dependents(tx, current).await?;
        tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
            actor_principal_kind: "system".to_owned(),
            actor_subject: "run-lease-recovery".to_owned(),
            action: "ai.run.lease_recovery_quarantined".to_owned(),
            resource_kind: "ai_run".to_owned(),
            resource_reference: current.id.to_string(),
            outcome: "denied".to_owned(),
            reason_code: "lease_recovery_state_invalid".to_owned(),
            correlation_id: current.id.to_string(),
            causation_id: current.attempt_id.map(|attempt| attempt.to_string()),
            policy_version: None,
        })
        .await
        .map_err(OrmPublicError::from)?;
        return Ok(ExpiredLeaseRecovery::Quarantined);
    }
    let lease = lease?;
    append_attempt_outcome(
        tx,
        &lease,
        transition.next_state,
        transition.outcome_code.to_owned(),
        transition.provider_response_id,
        now,
    )
    .await?;
    if AiRunTerminalEvent::from_run_state(transition.next_state).is_some() {
        append_terminal_run_event(
            tx,
            current,
            transition.next_state,
            Some(transition.outcome_code),
            now,
        )
        .await?;
    }
    Ok(ExpiredLeaseRecovery::Recovered(
        transition.next_state,
        transition.outcome_code,
    ))
}
