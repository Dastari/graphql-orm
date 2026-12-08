use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::MutationContext;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::AiOrmBackend;
use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::{AiError, AiScope, ProtectedContentEnvelope};

/// Closed metadata format for content-free triage inbox events.
const TRIAGE_EVENT_METADATA_FORMAT_V1: &str = "session_triage_event_v1";
/// Durable inbox event type for triage state changes.
pub(crate) const SESSION_TRIAGE_CHANGED_EVENT: &str = "session_triage_changed";
/// Durable inbox event type for snooze wakeups.
pub(crate) const SESSION_SNOOZE_WOKE_EVENT: &str = "session_snooze_woke";

#[allow(clippy::too_many_arguments)]
pub(super) async fn append_triage_inbox_event(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    principal_kind: &str,
    principal_subject: &str,
    scope: AiScope,
    session_id: Uuid,
    event_type: &str,
    action: &str,
    reason: &str,
    now: i64,
) -> Result<(), OrmPublicError> {
    let protected_payload = triage_event_metadata(action, reason)?;
    append_inbox_event(
        tx,
        PreparedAiInboxEvent {
            id: Uuid::new_v4(),
            principal_kind: principal_kind.to_owned(),
            principal_subject: principal_subject.to_owned(),
            scope,
            session_id,
            event_type: event_type.to_owned(),
            protected_payload,
            created_at: now,
        },
    )
    .await?;
    Ok(())
}

fn triage_event_metadata(action: &str, reason: &str) -> Result<Value, OrmPublicError> {
    serde_json::to_value(ProtectedContentEnvelope::DatabaseManaged {
        value: json!({
            "format": TRIAGE_EVENT_METADATA_FORMAT_V1,
            "action": action,
            "reason": reason,
        }),
    })
    .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))
}

/// Opens a content-free triage or snooze-wakeup inbox event envelope.
///
/// The payload carries only closed server-authored triage action and reason
/// codes — never conversation content, titles, or credentials — so background
/// workers and run transitions can emit inbox wakeups without holding a scope
/// encryption key. Anything claiming this format that fails exact validation
/// fails closed with [`AiError::PersistenceFailed`].
pub(crate) fn open_triage_inbox_event_metadata(
    event_type: &str,
    protected_payload: &Value,
) -> Result<Option<Value>, AiError> {
    let Some(value) = protected_payload
        .as_object()
        .and_then(|envelope| envelope.get("value"))
        .and_then(Value::as_object)
    else {
        return Ok(None);
    };
    if value.get("format").and_then(Value::as_str) != Some(TRIAGE_EVENT_METADATA_FORMAT_V1) {
        return Ok(None);
    }
    let valid_type = matches!(
        event_type,
        SESSION_TRIAGE_CHANGED_EVENT | SESSION_SNOOZE_WOKE_EVENT
    );
    let action = value.get("action").and_then(Value::as_str);
    let reason = value.get("reason").and_then(Value::as_str);
    let valid_action = match event_type {
        SESSION_SNOOZE_WOKE_EVENT => action == Some("snooze_woke"),
        SESSION_TRIAGE_CHANGED_EVENT => matches!(
            action,
            Some("settled" | "settle_pending" | "unsettled" | "pinned" | "unpinned" | "snoozed")
        ),
        _ => false,
    };
    let valid_reason = matches!(
        reason,
        Some(
            "manual"
                | "turn_completed"
                | "run_failed"
                | "run_cancelled"
                | "run_recovery_required"
                | "pending_approval"
                | "user_input"
                | "snooze_elapsed"
        )
    );
    if !valid_type
        || !valid_action
        || !valid_reason
        || protected_payload.get("protection").and_then(Value::as_str) != Some("database_managed")
        || protected_payload
            .as_object()
            .is_none_or(|object| object.len() != 2)
        || value.len() != 3
    {
        return Err(AiError::PersistenceFailed);
    }
    Ok(Some(Value::Object(value.clone())))
}
