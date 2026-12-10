//! JSON field extraction, identifier validation, and stream-error
//! classification helpers for Anthropic Messages API events.

use serde_json::Value;

use crate::ProviderError;

pub(super) fn required_string(value: &Value, field: &str) -> Result<String, ProviderError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(ProviderError::Rejected)
}

pub(super) fn required_u64(value: &Value, field: &str) -> Result<u64, ProviderError> {
    value
        .get(field)
        .and_then(Value::as_u64)
        .ok_or(ProviderError::Rejected)
}

pub(super) fn optional_nullable_u64(value: &Value, field: &str) -> Result<u64, ProviderError> {
    match value.get(field) {
        None | Some(Value::Null) => Ok(0),
        Some(value) => value.as_u64().ok_or(ProviderError::Rejected),
    }
}

pub(super) fn valid_call_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1_024
        && value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'"' | b'\\'))
}

pub(super) fn valid_event_type(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 200
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

pub(super) fn classify_stream_error(value: &Value) -> ProviderError {
    match value.pointer("/error/type").and_then(Value::as_str) {
        Some("authentication_error" | "permission_error") => ProviderError::CredentialUnavailable,
        Some("rate_limit_error") => ProviderError::RateLimited,
        Some("api_error" | "overloaded_error" | "timeout_error") => ProviderError::Unavailable,
        _ => ProviderError::Rejected,
    }
}
