//! Provider-session audit and sequenced session-stream disclosure helpers.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::ConditionalUpdateOutcome;
use time::OffsetDateTime;
use uuid::Uuid;

use super::record::AiProviderSessionBindingRecord;
use crate::AiOrmBackend;
use crate::persistence::{
    AiAuditEventRecord, AiSessionEventRecord, AiSessionRecord, AiSessionRecordWhereInput,
    CreateAiAuditEventRecordInput, CreateAiSessionEventRecordInput, UpdateAiSessionRecordInput,
};

pub(super) async fn append_audit(
    tx: &mut graphql_orm::graphql::orm::MutationContext<'_, AiOrmBackend>,
    action: &str,
    binding_id: Uuid,
    reason_code: &str,
    causation_id: Uuid,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "system".to_owned(),
        actor_subject: "provider-session-lifecycle".to_owned(),
        action: action.to_owned(),
        resource_kind: "ai_provider_session".to_owned(),
        resource_reference: binding_id.to_string(),
        outcome: "allowed".to_owned(),
        reason_code: reason_code.to_owned(),
        correlation_id: binding_id.to_string(),
        causation_id: Some(causation_id.to_string()),
        policy_version: None,
    })
    .await
    .map_err(OrmPublicError::from)?;
    let _ = now;
    Ok(())
}

/// Discloses that a retained provider thread stopped being usable, so the
/// model's context was reset even though the durable transcript stays
/// continuous.
///
/// The event carries only the server-owned reason class: never a cursor,
/// prompt, provider payload, tool argument, or authorization detail. It is
/// appended to the ordinary sequenced session stream so it replays,
/// retains, and authorizes exactly like every other session event.
pub(super) async fn append_provider_session_disclosure(
    tx: &mut graphql_orm::graphql::orm::MutationContext<'_, AiOrmBackend>,
    event_type: &str,
    session_id: Uuid,
    binding_id: Uuid,
    reason_code: &str,
    run_id: Option<Uuid>,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    let session = tx
        .find_by_id::<AiSessionRecord>(&session_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    // A deleting or removed session has no client to disclose to, and its
    // stream is being torn down; skip rather than fail the lifecycle write.
    if !matches!(session.state.as_str(), "active" | "archived")
        || session.deleted_at.is_some()
        || session.stream_head < 0
    {
        return Ok(());
    }
    let sequence = session
        .stream_head
        .checked_add(1)
        .filter(|sequence| *sequence <= i64::from(i32::MAX))
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
    if !matches!(
        tx.compare_and_swap::<AiSessionRecord>(
            &session.id,
            session.row_version,
            AiSessionRecordWhereInput::default(),
            UpdateAiSessionRecordInput {
                stream_head: Some(sequence),
                last_activity_at: Some(now.unix_timestamp()),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?,
        ConditionalUpdateOutcome::Updated(_)
    ) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
        id: Uuid::new_v4(),
        session_id: session.id,
        sequence,
        event_type: event_type.to_owned(),
        run_id,
        causation_id: Some(binding_id.to_string()),
        correlation_id: binding_id.to_string(),
        protected_payload: crate::orm_runs::provider_session_event_metadata(reason_code)?,
    })
    .await
    .map_err(OrmPublicError::from)?;
    tx.queue_event(crate::AiSessionWakeup {
        session_id: session.id,
        sequence,
    });
    Ok(())
}

pub(super) async fn append_cleanup_completion_audit(
    tx: &mut graphql_orm::graphql::orm::MutationContext<'_, AiOrmBackend>,
    record: &AiProviderSessionBindingRecord,
    observed_at: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    let reason_code = record
        .cleanup_reason_code
        .as_deref()
        .unwrap_or("provider_session_absence_confirmed");
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "system".to_owned(),
        actor_subject: "provider-session-lifecycle".to_owned(),
        action: "ai.provider_session.deleted".to_owned(),
        resource_kind: "ai_provider_session".to_owned(),
        resource_reference: record.id.to_string(),
        outcome: "allowed".to_owned(),
        reason_code: reason_code.to_owned(),
        correlation_id: format!(
            "claim-{}:cleanup-{}:absence-{}",
            record.claim_generation,
            record.cleanup_generation,
            observed_at.unix_timestamp()
        ),
        causation_id: Some(record.last_run_id.unwrap_or(record.session_id).to_string()),
        policy_version: None,
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(())
}
