//! Closed notification envelopes, allowlist and content-free projections.

use serde::Deserialize;
use serde_json::{Value, json};

use super::constants::MAXIMUM_TEXT_BYTES;
use super::validation::{direct_reference, valid_reference};
use crate::ProviderError;
use crate::providers::harness_tolerance::{DroppedFields, DroppedUsageFields};

#[derive(Deserialize)]
pub(super) struct CodexAppServerNotificationEnvelope {
    pub(super) method: String,
    pub(super) params: Value,
    #[serde(default, rename = "emittedAtMs")]
    emitted_at_ms: OptionalNotificationTimestamp,
    // `id`, `result` and `error` would make this another kind of message.
    #[serde(default, rename = "id")]
    _id: Absent,
    #[serde(default, rename = "result")]
    _result: Absent,
    #[serde(default, rename = "error")]
    _error: Absent,
    #[serde(flatten)]
    _dropped: DroppedFields,
}

/// A field that must not be present, not even as `null`.
#[derive(Default)]
struct Absent;

impl<'de> Deserialize<'de> for Absent {
    fn deserialize<D>(_: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Err(serde::de::Error::custom("protocol field refused"))
    }
}

impl CodexAppServerNotificationEnvelope {
    pub(super) fn validate(&self) -> Result<(), ProviderError> {
        if self
            .emitted_at_ms
            .0
            .is_some_and(|emitted_at_ms| emitted_at_ms <= 0)
            || !self.params.is_object()
        {
            return Err(ProviderError::Rejected);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadStateChangedEnvelope {
    #[serde(rename = "method")]
    _method: String,
    pub(super) params: ReadStateChangedParams,
    #[serde(default, rename = "emittedAtMs")]
    _emitted_at_ms: OptionalNotificationTimestamp,
}

// Closed projection of the identical 0.165.0/0.166.0 read-marker schemas.
// References are display metadata, never lifecycle or execution evidence.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct ReadStateChangedParams {
    pub(super) thread_id: String,
    pub(super) read_state: ReadState,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct ReadState {
    pub(super) revision: String,
    pub(super) first_unread: Option<UnreadPosition>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, tag = "type", rename_all = "camelCase")]
pub(super) enum UnreadPosition {
    ThreadStart {},
    Turn {
        #[serde(rename = "turnId")]
        turn_id: String,
    },
}

#[derive(Default)]
struct OptionalNotificationTimestamp(Option<i64>);

impl<'de> Deserialize<'de> for OptionalNotificationTimestamp {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        i64::deserialize(deserializer).map(|value| Self(Some(value)))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DisabledRemoteControlStatusParams {
    #[serde(rename = "status")]
    _status: DisabledRemoteControlStatus,
    pub(super) server_name: String,
    pub(super) installation_id: String,
    #[serde(rename = "environmentId")]
    _environment_id: (),
    #[serde(flatten)]
    _dropped: DroppedFields,
}

#[derive(Deserialize)]
pub(super) struct DeprecationNoticeParams {
    pub(super) summary: String,
    pub(super) details: Option<String>,
    #[serde(flatten)]
    _dropped: DroppedFields,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RuntimeWarningParams {
    pub(super) thread_id: Option<String>,
    pub(super) message: String,
    #[serde(flatten)]
    _dropped: DroppedFields,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ThreadTokenUsageUpdatedParams {
    pub(super) thread_id: String,
    pub(super) turn_id: String,
    token_usage: ThreadTokenUsage,
    #[serde(flatten)]
    _dropped: DroppedFields,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadTokenUsage {
    last: TokenUsageBreakdown,
    total: TokenUsageBreakdown,
    model_context_window: Option<i64>,
    #[serde(flatten)]
    _dropped: DroppedFields,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenUsageBreakdown {
    input_tokens: i64,
    cached_input_tokens: i64,
    #[serde(default)]
    cache_write_input_tokens: i64,
    output_tokens: i64,
    reasoning_output_tokens: i64,
    total_tokens: i64,
    #[serde(flatten)]
    dropped: DroppedUsageFields,
}

impl TokenUsageBreakdown {
    fn validate(&self) -> Result<(), ProviderError> {
        if [
            self.input_tokens,
            self.cached_input_tokens,
            self.cache_write_input_tokens,
            self.output_tokens,
            self.reasoning_output_tokens,
            self.total_tokens,
        ]
        .into_iter()
        .any(|value| value < 0)
        {
            return Err(ProviderError::Rejected);
        }
        // An added counter is dropped only when it is a breakdown of the known
        // input and output. Tokens outside both would be lost to accounting.
        if self.dropped.any()
            && self.input_tokens.checked_add(self.output_tokens) != Some(self.total_tokens)
        {
            return Err(ProviderError::Rejected);
        }
        Ok(())
    }
}

pub(super) fn validate_thread_token_usage(
    params: &Value,
) -> Result<ThreadTokenUsageUpdatedParams, ProviderError> {
    let usage: ThreadTokenUsageUpdatedParams =
        serde_json::from_value(params.clone()).map_err(|_| ProviderError::Rejected)?;
    usage.token_usage.last.validate()?;
    usage.token_usage.total.validate()?;
    if !valid_reference(&usage.thread_id)
        || !valid_reference(&usage.turn_id)
        || usage
            .token_usage
            .model_context_window
            .is_some_and(|value| value < 0)
        || usage.token_usage.total.total_tokens < usage.token_usage.last.total_tokens
    {
        return Err(ProviderError::Rejected);
    }
    Ok(usage)
}

impl ThreadTokenUsageUpdatedParams {
    /// The known numeric fields only. Dropped fields never leave the actor.
    pub(super) fn project(&self) -> Value {
        let breakdown = |usage: &TokenUsageBreakdown| {
            json!({
                "inputTokens": usage.input_tokens,
                "cachedInputTokens": usage.cached_input_tokens,
                "cacheWriteInputTokens": usage.cache_write_input_tokens,
                "outputTokens": usage.output_tokens,
                "reasoningOutputTokens": usage.reasoning_output_tokens,
                "totalTokens": usage.total_tokens,
            })
        };
        json!({
            "threadId": self.thread_id,
            "turnId": self.turn_id,
            "tokenUsage": {
                "last": breakdown(&self.token_usage.last),
                "total": breakdown(&self.token_usage.total),
                "modelContextWindow": self.token_usage.model_context_window,
            },
        })
    }
}

#[derive(Deserialize)]
enum DisabledRemoteControlStatus {
    #[serde(rename = "disabled")]
    Disabled,
}

pub(super) fn allowed_notification(method: &str) -> bool {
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

// Snapshots can replay older turns. Carry only identifiers and closed lifecycle
// metadata, including for nested items. Live assistant output has its own path.
pub(super) fn project_thread_snapshot(payload: &Value) -> Value {
    let thread = &payload["thread"];
    let mut projected = json!({"thread": {"id": thread["id"]}});
    if let Some(turns) = thread.get("turns").and_then(Value::as_array) {
        projected["thread"]["turns"] = Value::Array(
            turns
                .iter()
                .filter(|turn| direct_reference(turn, "id").is_ok())
                .map(project_turn_snapshot)
                .collect(),
        );
    }
    projected
}

pub(super) fn project_turn_snapshot(turn: &Value) -> Value {
    let mut projected = json!({"id": turn["id"]});
    if let Some(status @ ("inProgress" | "completed" | "interrupted" | "failed")) =
        turn.get("status").and_then(Value::as_str)
    {
        projected["status"] = json!(status);
    }
    for key in ["startedAtMs", "completedAtMs", "durationMs"] {
        if let Some(value) = turn.get(key).and_then(Value::as_i64) {
            projected[key] = json!(value);
        }
    }
    if let Some(items) = turn.get("items").and_then(Value::as_array) {
        projected["items"] = Value::Array(items.iter().filter_map(project_snapshot_item).collect());
    }
    projected
}

fn project_snapshot_item(item: &Value) -> Option<Value> {
    let id = direct_reference(item, "id").ok()?;
    let kind = item.get("type")?.as_str()?;
    matches!(
        kind,
        "userMessage" | "agentMessage" | "reasoning" | "dynamicToolCall" | "webSearch" | "sleep"
    )
    .then(|| json!({"id": id, "type": kind}))
}

pub(super) fn project_message_lifecycle(method: &str, params: &Value) -> Value {
    let timestamp = if method == "item/started" {
        "startedAtMs"
    } else {
        "completedAtMs"
    };
    let item = &params["item"];
    let mut projected_item = json!({"id": item["id"], "type": item["type"]});
    if item["type"] == "agentMessage" {
        if let Some(text) = item
            .get("text")
            .and_then(Value::as_str)
            .filter(|text| text.len() <= MAXIMUM_TEXT_BYTES)
        {
            projected_item["text"] = json!(text);
        }
        if let Some(phase @ ("commentary" | "final_answer")) =
            item.get("phase").and_then(Value::as_str)
        {
            projected_item["phase"] = json!(phase);
        }
    }
    json!({
        "threadId": params["threadId"],
        "turnId": params["turnId"],
        (timestamp): params[timestamp],
        "item": projected_item,
    })
}

pub(super) fn validate_allowed_notification(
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
