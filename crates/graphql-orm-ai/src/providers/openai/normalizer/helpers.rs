//! JSON field extraction, citation normalization, identifier validation, and
//! stream error mapping helpers for OpenAI Responses API events.

use serde_json::Value;

use crate::{ProviderCitation, ProviderError};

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

pub(super) fn required_u32(value: &Value, field: &str) -> Result<u32, ProviderError> {
    let value = required_u64(value, field)?;
    u32::try_from(value).map_err(|_| ProviderError::Rejected)
}

pub(in crate::providers::openai) fn normalize_openai_citation(
    annotation: &Value,
    output_item_id: &str,
    output_index: u32,
    content_index: u32,
    maximum_end: Option<u32>,
) -> Result<ProviderCitation, ProviderError> {
    let title = match annotation.get("title") {
        None | Some(Value::Null) => None,
        Some(Value::String(title)) => Some(title.clone()),
        _ => return Err(ProviderError::Rejected),
    };
    let start_index = required_u32(annotation, "start_index")?;
    let end_index = required_u32(annotation, "end_index")?;
    if maximum_end.is_some_and(|maximum| end_index > maximum) {
        return Err(ProviderError::Rejected);
    }
    ProviderCitation::new(
        required_string(annotation, "url")?,
        title,
        output_item_id.to_owned(),
        output_index,
        content_index,
        start_index,
        end_index,
    )
}

pub(in crate::providers::openai) fn optional_nested_u64(
    value: &Value,
    path: &[&str],
) -> Result<u64, ProviderError> {
    let mut current = value;
    for segment in path {
        let object = current.as_object().ok_or(ProviderError::Rejected)?;
        let Some(next) = object.get(*segment) else {
            return Ok(0);
        };
        if next.is_null() {
            return Ok(0);
        }
        current = next;
    }
    current.as_u64().ok_or(ProviderError::Rejected)
}

pub(in crate::providers::openai) fn valid_responses_reference(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1_024
        && value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'"' | b'\\'))
}

pub(super) fn valid_responses_event_type(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 200
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

pub(in crate::providers::openai) fn openai_stream_error(event: &Value) -> ProviderError {
    match event
        .pointer("/response/error/code")
        .or_else(|| event.pointer("/error/code"))
        .or_else(|| event.get("code"))
        .and_then(Value::as_str)
    {
        Some("rate_limit_exceeded" | "insufficient_quota") => ProviderError::RateLimited,
        _ => ProviderError::Rejected,
    }
}
