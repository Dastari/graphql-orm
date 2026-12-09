use serde_json::Value;
use sha2::{Digest, Sha256};

use super::super::constants::{MAXIMUM_ITEM_TIMING_MS, MAXIMUM_TEXT_BYTES, valid_reference};
use crate::ProviderError;

pub(in super::super) fn direct_reference<'a>(
    value: &'a Value,
    key: &str,
) -> Result<&'a str, ProviderError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| valid_reference(value))
        .ok_or(ProviderError::Rejected)
}

pub(in super::super) fn validate_optional_reference(
    value: Option<&Value>,
) -> Result<Option<String>, ProviderError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if valid_reference(value) => Ok(Some(value.clone())),
        _ => Err(ProviderError::Rejected),
    }
}

pub(in super::super) fn opaque_reference_fingerprint(value: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"graphql-orm-ai/codex-app-server-opaque-reference/v1\0");
    digest.update((value.len() as u64).to_be_bytes());
    digest.update(value.as_bytes());
    hex::encode(digest.finalize())
}

pub(in super::super) fn nested_reference<'a>(
    value: &'a Value,
    object_key: &str,
    value_key: &str,
) -> Result<&'a str, ProviderError> {
    value
        .get(object_key)
        .and_then(Value::as_object)
        .and_then(|object| object.get(value_key))
        .and_then(Value::as_str)
        .filter(|value| valid_reference(value))
        .ok_or(ProviderError::Rejected)
}

pub(in super::super) fn allowed_notification(method: &str) -> bool {
    matches!(
        method,
        "thread/started"
            | "turn/started"
            | "item/started"
            | "item/completed"
            | "item/agentMessage/delta"
            | "thread/tokenUsage/updated"
            | "turn/completed"
    )
}

/// Validates the optional nested timing Codex 0.166.0 added to lifecycle items.
///
/// Codex 0.165.0 and earlier omit both fields, and the generated 0.166.0 schema
/// still does not list them, so absence stays valid. When they are present:
///
/// - `item/started` carries a positive integer `startedAtMs`, and `completedAtMs`
///   is null or absent.
/// - `item/completed` carries both as positive integers, with `completedAtMs` no
///   earlier than `startedAtMs`.
/// - Both are at most [`MAXIMUM_ITEM_TIMING_MS`].
///
/// Returns the item's start time so the caller can require the completion to
/// report the same one the start did. The values are display metadata; admitting
/// them grants nothing and no deadline or budget reads them.
pub(in super::super) fn validate_item_timing(
    method: &str,
    item: &serde_json::Map<String, Value>,
) -> Result<Option<i64>, ProviderError> {
    let timing = |value: &Value| {
        value
            .as_i64()
            .filter(|timing| (1..=MAXIMUM_ITEM_TIMING_MS).contains(timing))
            .ok_or(ProviderError::Rejected)
    };
    match (item.get("startedAtMs"), item.get("completedAtMs")) {
        (None, None) => Ok(None),
        (Some(started_at), None | Some(Value::Null)) if method == "item/started" => {
            timing(started_at).map(Some)
        }
        (Some(started_at), Some(completed_at)) if method == "item/completed" => {
            let started_at = timing(started_at)?;
            if timing(completed_at)? < started_at {
                return Err(ProviderError::Rejected);
            }
            Ok(Some(started_at))
        }
        _ => Err(ProviderError::Rejected),
    }
}

pub(in super::super) fn validate_allowed_notification(
    method: &str,
    params: &Value,
) -> Result<(), ProviderError> {
    let object = params.as_object().ok_or(ProviderError::Rejected)?;
    if matches!(method, "item/started" | "item/completed") {
        let timestamp_key = if method == "item/started" {
            "startedAtMs"
        } else {
            "completedAtMs"
        };
        if object
            .get(timestamp_key)
            .and_then(Value::as_i64)
            .is_none_or(|timestamp| timestamp <= 0)
        {
            return Err(ProviderError::Rejected);
        }
        let item_type = object
            .get("item")
            .and_then(Value::as_object)
            .and_then(|item| item.get("type"))
            .and_then(Value::as_str)
            .ok_or(ProviderError::Rejected)?;
        if !matches!(item_type, "userMessage" | "agentMessage") {
            return Err(ProviderError::Rejected);
        }
    }
    if method == "item/agentMessage/delta"
        && object
            .get("delta")
            .and_then(Value::as_str)
            .is_none_or(|delta| delta.len() > MAXIMUM_TEXT_BYTES)
    {
        return Err(ProviderError::Rejected);
    }
    Ok(())
}
