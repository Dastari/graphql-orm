//! Triage hooks triggered by queued user input and pending approval/reauth waits.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};

use super::super::events::{
    SESSION_SNOOZE_WOKE_EVENT, SESSION_TRIAGE_CHANGED_EVENT, append_triage_inbox_event,
};
use super::super::views::triage_record_id;
use crate::AiOrmBackend;
use crate::AiSessionSettledOverride;
use crate::orm_support::{heap_future, record_scope};
use crate::persistence::{
    AiSessionRecord, AiSessionTriageRecord, AiSessionTriageRecordWhereInput,
    UpdateAiSessionTriageRecordInput,
};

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
