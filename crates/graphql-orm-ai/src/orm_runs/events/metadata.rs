//! Content-free tagged event metadata envelopes for terminal and provider-session events.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};

use super::super::fencing::valid_safe_code;
use crate::{AiError, AiRunFailure, AiRunTerminalEvent, ProtectedContentEnvelope};

const TERMINAL_EVENT_METADATA_FORMAT: &str = "graphql-orm-ai-run-terminal-event-v1";
pub(in crate::orm_runs) const TERMINAL_EVENT_METADATA_FORMAT_V2: &str =
    "graphql-orm-ai-run-terminal-event-v2";
pub(crate) const PROVIDER_SESSION_EVENT_METADATA_FORMAT: &str =
    "graphql-orm-ai-provider-session-event-v1";

/// Stable event type disclosing that a retained provider thread stopped being
/// usable, so the model's context was reset even though the durable transcript
/// is continuous.
pub(crate) const PROVIDER_SESSION_RESET_EVENT: &str = "provider_session_reset";
/// Stable event type disclosing that a new provider session binding replaced a
/// prior one for the same session.
pub(crate) const PROVIDER_SESSION_REBOUND_EVENT: &str = "provider_session_rebound";

/// Opens any content-free tagged event metadata without consulting a scope
/// content key.
///
/// Returns `Ok(None)` for an event whose payload is ordinary protected content,
/// which the caller must open through the configured protector.
pub(crate) fn open_metadata_only_event(
    event_type: &str,
    protected_payload: &serde_json::Value,
) -> Result<Option<serde_json::Value>, AiError> {
    if matches!(
        event_type,
        PROVIDER_SESSION_RESET_EVENT | PROVIDER_SESSION_REBOUND_EVENT
    ) {
        return open_provider_session_event_metadata(protected_payload);
    }
    open_terminal_event_metadata(event_type, protected_payload)
}

/// Opens the content-free provider-session lifecycle envelope.
///
/// The reason class is a server-owned safe code describing *why* a retained
/// thread was dropped. It never carries provider, prompt, tool, cursor, or
/// authorization content, so it needs no scope content key.
fn open_provider_session_event_metadata(
    protected_payload: &serde_json::Value,
) -> Result<Option<serde_json::Value>, AiError> {
    let Some(value) = protected_payload
        .as_object()
        .and_then(|envelope| envelope.get("value"))
        .and_then(serde_json::Value::as_object)
    else {
        return Ok(None);
    };
    if value.get("format").and_then(serde_json::Value::as_str)
        != Some(PROVIDER_SESSION_EVENT_METADATA_FORMAT)
    {
        return Ok(None);
    }
    if protected_payload
        .get("protection")
        .and_then(serde_json::Value::as_str)
        != Some("database_managed")
        || protected_payload
            .as_object()
            .is_none_or(|object| object.len() != 2)
        || value.len() != 2
        || !value
            .get("reason")
            .and_then(serde_json::Value::as_str)
            .is_some_and(valid_safe_code)
    {
        return Err(AiError::PersistenceFailed);
    }
    Ok(Some(serde_json::Value::Object(value.clone())))
}

/// Builds the content-free provider-session lifecycle envelope.
pub(crate) fn provider_session_event_metadata(
    reason_code: &str,
) -> Result<serde_json::Value, OrmPublicError> {
    if !valid_safe_code(reason_code) {
        return Err(OrmPublicError::new(OrmErrorCode::InvalidInput));
    }
    serde_json::to_value(ProtectedContentEnvelope::DatabaseManaged {
        value: serde_json::json!({
            "format": PROVIDER_SESSION_EVENT_METADATA_FORMAT,
            "reason": reason_code,
        }),
    })
    .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))
}

/// Opens the deliberately content-free metadata envelope used by canonical
/// run terminal events without consulting a scope content key.
///
/// The run state and event type are already ordinary row metadata. The exact
/// tagged envelope adds no prompt, output, provider, tool, authorization, or
/// error content. All other event payloads continue through the configured
/// content-protection policy and protector.
pub(crate) fn open_terminal_event_metadata(
    event_type: &str,
    protected_payload: &serde_json::Value,
) -> Result<Option<serde_json::Value>, AiError> {
    let Some(value) = protected_payload
        .as_object()
        .and_then(|envelope| envelope.get("value"))
        .and_then(serde_json::Value::as_object)
    else {
        return Ok(None);
    };
    // Rows written before the failure record used the v1 shape and must stay
    // readable. Anything that is neither tagged shape falls through to the
    // configured content protector; anything that claims a tagged shape but
    // does not match it exactly fails closed.
    let expected_len = match value.get("format").and_then(serde_json::Value::as_str) {
        Some(TERMINAL_EVENT_METADATA_FORMAT) => 2,
        Some(TERMINAL_EVENT_METADATA_FORMAT_V2) => 3,
        _ => return Ok(None),
    };
    let terminal =
        AiRunTerminalEvent::from_event_type(event_type).ok_or(AiError::PersistenceFailed)?;
    if protected_payload
        .get("protection")
        .and_then(serde_json::Value::as_str)
        != Some("database_managed")
        || protected_payload
            .as_object()
            .is_none_or(|object| object.len() != 2)
        || value.len() != expected_len
        || value.get("state").and_then(serde_json::Value::as_str)
            != Some(terminal.run_state().as_str())
    {
        return Err(AiError::PersistenceFailed);
    }
    if expected_len == 3 && !valid_terminal_failure_record(value.get("failure")) {
        return Err(AiError::PersistenceFailed);
    }
    Ok(Some(serde_json::Value::Object(value.clone())))
}

/// Validates the bounded failure record without opening any protected content.
///
/// `null` is the successful-terminal case. Every other shape must be the exact
/// versioned record this crate writes.
fn valid_terminal_failure_record(failure: Option<&serde_json::Value>) -> bool {
    let Some(failure) = failure else {
        return false;
    };
    if failure.is_null() {
        return true;
    }
    let Some(record) = failure.as_object() else {
        return false;
    };
    record.len() == 5
        && record.get("version").and_then(serde_json::Value::as_u64)
            == Some(u64::from(crate::AI_RUN_FAILURE_VERSION))
        && record.get("ok") == Some(&serde_json::Value::Bool(false))
        && record
            .get("retryable")
            .is_some_and(serde_json::Value::is_boolean)
        && record
            .get("admission")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|admission| {
                matches!(
                    admission,
                    "allowed" | "refused_uncertain" | "refused_already_answered"
                )
            })
        && record
            .get("code")
            .is_some_and(|code| code.is_null() || code.as_str().is_some_and(valid_safe_code))
}

pub(super) fn terminal_event_metadata(
    terminal: AiRunTerminalEvent,
    failure: Option<&AiRunFailure>,
) -> Result<serde_json::Value, OrmPublicError> {
    serde_json::to_value(ProtectedContentEnvelope::DatabaseManaged {
        value: serde_json::json!({
            "format": TERMINAL_EVENT_METADATA_FORMAT_V2,
            "state": terminal.run_state().as_str(),
            "failure": failure.map(AiRunFailure::to_json),
        }),
    })
    .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))
}
