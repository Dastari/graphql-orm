//! Triage cleanup hook triggered when a session is archived.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};

use super::super::views::triage_record_id;
use crate::AiOrmBackend;
use crate::AiSessionSettledOverride;
use crate::orm_support::heap_future;
use crate::persistence::{
    AiSessionRecord, AiSessionTriageRecord, AiSessionTriageRecordWhereInput,
    UpdateAiSessionTriageRecordInput,
};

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
