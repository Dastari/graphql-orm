//! Triage reconciliation hook when a run reaches a terminal state.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use uuid::Uuid;

use super::super::events::{SESSION_TRIAGE_CHANGED_EVENT, append_triage_inbox_event};
use super::super::views::triage_record_id;
use super::active_runs::{SessionActiveRunStatus, session_active_run_status};
use crate::AiOrmBackend;
use crate::orm_support::{heap_future, record_scope};
use crate::persistence::{
    AiSessionRecord, AiSessionTriageRecord, AiSessionTriageRecordWhereInput,
    UpdateAiSessionTriageRecordInput,
};
use crate::{AiRunState, AiSessionSettledOverride};

/// Reconciles pending turn-end settle or auto-unsettle when a run reaches a
/// terminal state inside the run-transition transaction.
///
/// # Transaction invariant
///
/// Must run inside the caller's
/// [`TransactionMode::StateMachine`](graphql_orm::graphql::orm::TransactionMode::StateMachine)
/// transaction (see [`on_user_input_queued`]). Any hook error aborts and rolls
/// back the entire terminal run transition without leaving a partial write.
pub(crate) async fn on_run_terminal(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session: &AiSessionRecord,
    run_id: Uuid,
    final_state: AiRunState,
    now: i64,
) -> Result<(), OrmPublicError> {
    let triage_id = triage_record_id(
        session.id,
        &session.owner_principal_kind,
        &session.owner_subject,
    );
    let Some(record) = heap_future(|| tx.find_by_id::<AiSessionTriageRecord>(&triage_id))
        .await
        .map_err(OrmPublicError::from)?
    else {
        return Ok(());
    };
    let is_pending_settle = record.settled_override.as_deref()
        == Some(AiSessionSettledOverride::PendingTurnEnd.as_str());
    match final_state {
        AiRunState::Completed => {
            if !is_pending_settle || session.state != "active" || session.deleted_at.is_some() {
                return Ok(());
            }
            match session_active_run_status(tx, session.id, Some(run_id)).await? {
                SessionActiveRunStatus::Working => Ok(()),
                SessionActiveRunStatus::PendingAttention => {
                    let updated = heap_future(|| {
                        tx.compare_and_swap::<AiSessionTriageRecord>(
                            &record.id,
                            record.row_version,
                            AiSessionTriageRecordWhereInput::default(),
                            UpdateAiSessionTriageRecordInput {
                                settled_at: Some(None),
                                settled_override: Some(Some(
                                    AiSessionSettledOverride::Unsettled.as_str().to_owned(),
                                )),
                                unsettled_at: Some(Some(now)),
                                last_updated_at: Some(now),
                                ..Default::default()
                            },
                        )
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    append_triage_inbox_event(
                        tx,
                        &session.owner_principal_kind,
                        &session.owner_subject,
                        record_scope(session),
                        session.id,
                        SESSION_TRIAGE_CHANGED_EVENT,
                        "unsettled",
                        "pending_approval",
                        now,
                    )
                    .await
                }
                SessionActiveRunStatus::Idle => {
                    let updated = heap_future(|| {
                        tx.compare_and_swap::<AiSessionTriageRecord>(
                            &record.id,
                            record.row_version,
                            AiSessionTriageRecordWhereInput::default(),
                            UpdateAiSessionTriageRecordInput {
                                settled_at: Some(Some(now)),
                                settled_override: Some(Some(
                                    AiSessionSettledOverride::Settled.as_str().to_owned(),
                                )),
                                unsettled_at: Some(None),
                                last_updated_at: Some(now),
                                ..Default::default()
                            },
                        )
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    append_triage_inbox_event(
                        tx,
                        &session.owner_principal_kind,
                        &session.owner_subject,
                        record_scope(session),
                        session.id,
                        SESSION_TRIAGE_CHANGED_EVENT,
                        "settled",
                        "turn_completed",
                        now,
                    )
                    .await
                }
            }
        }
        AiRunState::Failed | AiRunState::Cancelled | AiRunState::RecoveryRequired => {
            if record.settled_at.is_none() && !is_pending_settle {
                return Ok(());
            }
            let reason = match final_state {
                AiRunState::Failed => "run_failed",
                AiRunState::Cancelled => "run_cancelled",
                AiRunState::RecoveryRequired => "run_recovery_required",
                _ => return Ok(()),
            };
            let updated = heap_future(|| {
                tx.compare_and_swap::<AiSessionTriageRecord>(
                    &record.id,
                    record.row_version,
                    AiSessionTriageRecordWhereInput::default(),
                    UpdateAiSessionTriageRecordInput {
                        settled_at: Some(None),
                        settled_override: Some(Some(
                            AiSessionSettledOverride::Unsettled.as_str().to_owned(),
                        )),
                        unsettled_at: Some(Some(now)),
                        last_updated_at: Some(now),
                        ..Default::default()
                    },
                )
            })
            .await
            .map_err(OrmPublicError::from)?;
            if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            }
            append_triage_inbox_event(
                tx,
                &session.owner_principal_kind,
                &session.owner_subject,
                record_scope(session),
                session.id,
                SESSION_TRIAGE_CHANGED_EVENT,
                "unsettled",
                reason,
                now,
            )
            .await
        }
        _ => Ok(()),
    }
}
