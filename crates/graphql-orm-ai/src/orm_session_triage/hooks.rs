use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use uuid::Uuid;

use super::events::{
    SESSION_SNOOZE_WOKE_EVENT, SESSION_TRIAGE_CHANGED_EVENT, append_triage_inbox_event,
};
use super::views::triage_record_id;
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{heap_future, record_scope};
use crate::persistence::{
    AiRunRecord, AiRunRecordWhereInput, AiSessionRecord, AiSessionTriageRecord,
    AiSessionTriageRecordWhereInput, UpdateAiSessionTriageRecordInput,
};
use crate::{AiRunState, AiSessionSettledOverride};

pub(super) enum SessionActiveRunStatus {
    Idle,
    Working,
    PendingAttention,
}

pub(super) async fn session_active_run_status(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
    excluding_run_id: Option<Uuid>,
) -> Result<SessionActiveRunStatus, OrmPublicError> {
    let active_states = vec![
        AiRunState::Queued.as_str().to_owned(),
        AiRunState::Leased.as_str().to_owned(),
        AiRunState::Running.as_str().to_owned(),
        AiRunState::WaitingApproval.as_str().to_owned(),
        AiRunState::WaitingTool.as_str().to_owned(),
        AiRunState::WaitingReauth.as_str().to_owned(),
        AiRunState::WaitingProvider.as_str().to_owned(),
        AiRunState::WaitingSubscription.as_str().to_owned(),
        AiRunState::RetryScheduled.as_str().to_owned(),
    ];
    let runs = heap_future(|| {
        tx.query::<AiRunRecord>()
            .filter(AiRunRecordWhereInput {
                session_id: Some(UuidFilter {
                    eq: Some(session_id),
                    ..Default::default()
                }),
                state: Some(StringFilter {
                    in_list: Some(active_states),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .default_order()
            .internal_limit(101)
            .fetch_all()
    })
    .await
    .map_err(OrmPublicError::from)?;
    let mut working = false;
    for run in runs {
        if excluding_run_id == Some(run.id) {
            continue;
        }
        if matches!(
            AiRunState::from_persisted(&run.state),
            Some(AiRunState::WaitingApproval | AiRunState::WaitingReauth)
        ) {
            return Ok(SessionActiveRunStatus::PendingAttention);
        }
        working = true;
    }
    if working {
        Ok(SessionActiveRunStatus::Working)
    } else {
        Ok(SessionActiveRunStatus::Idle)
    }
}

/// Automatically unsettles a session (clearing any pending turn-end settle) and
/// wakes an active snooze when a new user message or retry run is queued.
///
/// # Transaction invariant
///
/// Callers must invoke this hook inside the primary operation's
/// [`TransactionMode::StateMachine`](graphql_orm::graphql::orm::TransactionMode::StateMachine)
/// transaction (`BEGIN IMMEDIATE` on SQLite; `SERIALIZABLE` on PostgreSQL and
/// SQL Server). Because the transaction serializes writers across the
/// read-then-CAS sequence, the defensive `NotUpdated -> Conflict` branch cannot
/// trigger from a mid-transaction race; concurrent triage writes instead block
/// or surface a retryable database serialization failure. Propagating any error
/// rolls back the entire caller transaction so neither the primary write nor
/// the triage update can commit partially.
pub(crate) async fn on_user_input_queued(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session: &AiSessionRecord,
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
    let should_unsettle = record.settled_at.is_some()
        || record.settled_override.as_deref()
            == Some(AiSessionSettledOverride::PendingTurnEnd.as_str());
    let should_wake_snooze = record.snoozed_until.is_some();
    if !should_unsettle && !should_wake_snooze {
        return Ok(());
    }
    let updated = heap_future(|| {
        tx.compare_and_swap::<AiSessionTriageRecord>(
            &record.id,
            record.row_version,
            AiSessionTriageRecordWhereInput::default(),
            UpdateAiSessionTriageRecordInput {
                settled_at: should_unsettle.then_some(None),
                settled_override: should_unsettle.then_some(Some(
                    AiSessionSettledOverride::Unsettled.as_str().to_owned(),
                )),
                unsettled_at: should_unsettle.then_some(Some(now)),
                snoozed_until: should_wake_snooze.then_some(None),
                last_snooze_wake_at: should_wake_snooze.then_some(Some(now)),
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
    let scope = record_scope(session);
    if should_wake_snooze {
        append_triage_inbox_event(
            tx,
            &session.owner_principal_kind,
            &session.owner_subject,
            scope.clone(),
            session.id,
            SESSION_SNOOZE_WOKE_EVENT,
            "snooze_woke",
            "user_input",
            now,
        )
        .await?;
    }
    if should_unsettle {
        append_triage_inbox_event(
            tx,
            &session.owner_principal_kind,
            &session.owner_subject,
            scope,
            session.id,
            SESSION_TRIAGE_CHANGED_EVENT,
            "unsettled",
            "user_input",
            now,
        )
        .await?;
    }
    Ok(())
}

/// Automatically unsettles a session (and clears any pending turn-end settle)
/// when a run enters a pending approval/reauth wait that requires user
/// attention.
///
/// # Transaction invariant
///
/// Must run inside the caller's
/// [`TransactionMode::StateMachine`](graphql_orm::graphql::orm::TransactionMode::StateMachine)
/// transaction (see [`on_user_input_queued`]). Any hook error aborts and rolls
/// back the entire approval-park transaction without leaving a partial write.
pub(crate) async fn on_pending_approval(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session: &AiSessionRecord,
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
    let should_unsettle = record.settled_at.is_some()
        || record.settled_override.as_deref()
            == Some(AiSessionSettledOverride::PendingTurnEnd.as_str());
    if !should_unsettle {
        return Ok(());
    }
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

/// Clears active snooze and pending turn-end settle markers when a session is
/// archived so an archived session cannot wake back up into active triage.
///
/// # Transaction invariant
///
/// Must run inside the caller's
/// [`TransactionMode::StateMachine`](graphql_orm::graphql::orm::TransactionMode::StateMachine)
/// transaction (see [`on_user_input_queued`]). Any hook error aborts and rolls
/// back the entire archive transaction without leaving a partial write.
pub(crate) async fn on_session_archived(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session: &AiSessionRecord,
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
    let clear_pending = record.settled_override.as_deref()
        == Some(AiSessionSettledOverride::PendingTurnEnd.as_str());
    let clear_snooze = record.snoozed_until.is_some();
    if !clear_pending && !clear_snooze {
        return Ok(());
    }
    let updated = heap_future(|| {
        tx.compare_and_swap::<AiSessionTriageRecord>(
            &record.id,
            record.row_version,
            AiSessionTriageRecordWhereInput::default(),
            UpdateAiSessionTriageRecordInput {
                settled_override: clear_pending.then_some(None),
                snoozed_until: clear_snooze.then_some(None),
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
    Ok(())
}
