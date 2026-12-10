//! Single-run expired-lease validation, classification, and quarantine
//! resolution.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::MutationContext;
use time::OffsetDateTime;
use uuid::Uuid;

use super::super::super::events::terminal_event_session;
use super::super::super::fencing::lease_from_record;
use super::super::super::types::AiRunServiceLimits;
use super::super::classification::{ExpiredLeaseTransition, classify_expired_lease};
use super::super::filtering::{
    is_recovery_state_invalid, missing_linked_row, recovery_state_invalid,
};
use super::candidates::is_expired_lease_recovery_state;
use super::commit::commit_expired_lease_recovery;
use crate::persistence::AiRunRecord;
use crate::{AiOrmBackend, AiRunState, AiRunTerminalEvent};

/// Outcome of reconciling one expired-lease candidate in its own transaction.
pub(super) enum ExpiredLeaseRecovery {
    /// The row changed or renewed after the scan; nothing was written.
    Unchanged,
    /// The row moved to the transition's state.
    Recovered(AiRunState, &'static str),
    /// The row's durable lease or checkpoint state was malformed and it was
    /// closed as `RecoveryRequired`.
    Quarantined,
}

/// Reconciles one scanned expired-lease candidate.
///
/// Malformed linked state cannot abort the whole pass: the row is closed as
/// `RecoveryRequired` with `lease_recovery_state_invalid`, which is never
/// replayed, and the caller continues with the next candidate.
pub(super) async fn recover_expired_run(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run_id: Uuid,
    now: OffsetDateTime,
    cutoff: i64,
    limits: AiRunServiceLimits,
    filtering_excluded: bool,
) -> Result<ExpiredLeaseRecovery, OrmPublicError> {
    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
    let Some(current) = tx
        .find_by_id::<AiRunRecord>(&run_id)
        .await
        .map_err(OrmPublicError::from)?
    else {
        return Ok(ExpiredLeaseRecovery::Unchanged);
    };
    if !is_expired_lease_recovery_state(&current.state)
        || current
            .lease_expires_at
            .is_some_and(|expires_at| expires_at > cutoff)
    {
        return Ok(ExpiredLeaseRecovery::Unchanged);
    }
    let lease = current
        .lease_expires_at
        .ok_or_else(recovery_state_invalid)
        .and_then(|_| lease_from_record(&current).map_err(|_| recovery_state_invalid()));
    let classified = match &lease {
        Ok(lease) => {
            classify_expired_lease(tx, &current, lease, now, limits, filtering_excluded).await
        }
        Err(error) => Err(error.clone()),
    };
    // Only an explicitly identified durable failure of the run's own stored
    // state quarantines it: a malformed lease, checkpoint, reservation, call,
    // step or approval linkage found by classification, or terminal-event
    // linkage (a missing or inconsistent session, an unreadable principal
    // reference) that the terminal event would refuse. Every other error (a
    // host policy refusal, a refused read, a database error) returns to the
    // caller, which leaves the run untouched.
    let classified = match classified {
        Ok(transition) if AiRunTerminalEvent::from_run_state(transition.next_state).is_some() => {
            match terminal_event_session(tx, &current).await? {
                Ok(_) => Ok(transition),
                // A session a registered row policy hides is not proven absent.
                Err(defect) if defect.code == OrmErrorCode::NotFound && !filtering_excluded => {
                    Err(missing_linked_row(false))
                }
                Err(_) => Err(recovery_state_invalid()),
            }
        }
        other => other,
    };
    let (transition, quarantined) = match classified {
        Ok(transition) => (transition, false),
        Err(error) if is_recovery_state_invalid(&error) => (
            ExpiredLeaseTransition {
                next_state: AiRunState::RecoveryRequired,
                outcome_code: "lease_recovery_state_invalid",
                next_retry_count: current.retry_count,
                next_attempt_at: None,
                provider_response_id: None,
            },
            true,
        ),
        Err(error) => return Err(error),
    };
    commit_expired_lease_recovery(tx, &current, lease, transition, quarantined, now).await
}
