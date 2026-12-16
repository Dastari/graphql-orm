//! Inbound item lifecycles and their nested timing.

use serde::Deserialize;
use serde_json::{Value, json};

use super::constants::{
    MAXIMUM_ITEM_TIMING_MS, MAXIMUM_TEXT_BLOCKS, MAXIMUM_WEB_SEARCH_FIELD_BYTES,
};
use super::protocol_actor::AiCodexAppServerProtocolActor;
use super::protocol_types::AiCodexAppServerInbound;
use super::validation::{direct_reference, valid_reference};
use super::web_search::{parse_web_search_action, parse_web_search_results};
use crate::ProviderError;
use crate::providers::harness_tolerance::{DroppedFields, tolerates_unknown_fields};

impl AiCodexAppServerProtocolActor {
    /// Validates an item's optional nested timing and binds its completion to the
    /// start time observed for the same item. See [`validate_item_timing`].
    fn bind_item_timing(
        &mut self,
        method: &str,
        item_id: &str,
        item: &serde_json::Map<String, Value>,
    ) -> Result<(), ProviderError> {
        let started_at = validate_item_timing(method, item)?;
        if method == "item/started" {
            if let Some(started_at) = started_at {
                self.started_item_timings
                    .insert(item_id.to_owned(), started_at);
            }
        } else if self.started_item_timings.remove(item_id) != started_at {
            return Err(ProviderError::Rejected);
        }
        Ok(())
    }

    pub(super) fn accept_dynamic_tool_lifecycle(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        if self.dynamic_tools.is_empty() {
            return Err(ProviderError::Rejected);
        }
        let params = params.as_object().ok_or(ProviderError::Rejected)?;
        let timestamp_key = if method == "item/started" {
            "startedAtMs"
        } else {
            "completedAtMs"
        };
        if !tolerates_unknown_fields(params, &["item", "threadId", "turnId", timestamp_key])
            || params.get(timestamp_key).and_then(Value::as_i64).is_none()
        {
            return Err(ProviderError::Rejected);
        }
        let thread_id = params
            .get("threadId")
            .and_then(Value::as_str)
            .filter(|value| valid_reference(value))
            .ok_or(ProviderError::Rejected)?;
        let turn_id = params
            .get("turnId")
            .and_then(Value::as_str)
            .filter(|value| valid_reference(value))
            .ok_or(ProviderError::Rejected)?;
        self.validate_active_turn(thread_id, turn_id)?;
        let item = params
            .get("item")
            .and_then(Value::as_object)
            .ok_or(ProviderError::Rejected)?;
        if !tolerates_unknown_fields(
            item,
            &[
                "arguments",
                "completedAtMs",
                "contentItems",
                "durationMs",
                "id",
                "namespace",
                "startedAtMs",
                "status",
                "success",
                "tool",
                "type",
            ],
        ) || item.get("type").and_then(Value::as_str) != Some("dynamicToolCall")
            || item.get("namespace").is_some_and(|value| !value.is_null())
        {
            return Err(ProviderError::Rejected);
        }
        let call_id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|value| valid_reference(value))
            .ok_or(ProviderError::Rejected)?;
        self.bind_item_timing(method, call_id, item)?;
        let provider_name = item
            .get("tool")
            .and_then(Value::as_str)
            .ok_or(ProviderError::Rejected)?;
        self.dynamic_tools
            .get(provider_name)
            .ok_or(ProviderError::Rejected)?;
        // Lifecycle metadata is not an execution request. Schema-invalid model
        // arguments are routed by item/tool/call to durable rejection instead
        // of killing the provider turn before it can receive a correction.
        item.get("arguments").ok_or(ProviderError::Rejected)?;
        let completed = method == "item/completed";
        if completed {
            if item.get("status").and_then(Value::as_str) != Some("completed")
                || item.get("success").and_then(Value::as_bool) != Some(true)
                || self.started_dynamic_calls.get(call_id).map(String::as_str)
                    != Some(provider_name)
                || self.responded_dynamic_calls.remove(call_id).as_deref() != Some(provider_name)
            {
                return Err(ProviderError::Rejected);
            }
            self.started_dynamic_calls.remove(call_id);
        } else if item.get("status").and_then(Value::as_str) != Some("inProgress")
            || item.get("success").is_some_and(|value| !value.is_null())
            || item
                .get("contentItems")
                .is_some_and(|value| !value.is_null())
            || self
                .started_dynamic_calls
                .insert(call_id.to_owned(), provider_name.to_owned())
                .is_some()
        {
            return Err(ProviderError::Rejected);
        }
        let _ = thread_id;
        Ok(AiCodexAppServerInbound::DynamicToolLifecycle {
            turn_id: turn_id.to_owned(),
            call_id: call_id.to_owned(),
            provider_name: provider_name.to_owned(),
            completed,
        })
    }

    // Codex 0.156.1 SleepThreadItem is display-only metadata for interruptible
    // clock.sleep. Admitting this notification neither invokes a tool nor grants
    // execution authority. The process guard still owns the unchanged absolute
    // turn deadline and interruption; durationMs never creates a host-side wait.
    pub(super) fn accept_sleep_lifecycle(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        self.validate_active_turn(
            direct_reference(params, "threadId")?,
            direct_reference(params, "turnId")?,
        )?;
        let object = params.as_object().ok_or(ProviderError::Rejected)?;
        let completed = method == "item/completed";
        let timestamp = if completed {
            "completedAtMs"
        } else {
            "startedAtMs"
        };
        if !tolerates_unknown_fields(object, &["item", "threadId", "turnId", timestamp])
            || object
                .get(timestamp)
                .and_then(Value::as_i64)
                .is_none_or(|value| value <= 0)
        {
            return Err(ProviderError::Rejected);
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct SleepItem {
            id: String,
            #[serde(rename = "type")]
            kind: SleepKind,
            duration_ms: u64,
            // Validated below by `bind_item_timing`, which also reads absence.
            #[serde(default, rename = "startedAtMs")]
            _started_at_ms: Option<Value>,
            #[serde(default, rename = "completedAtMs")]
            _completed_at_ms: Option<Value>,
            #[serde(flatten)]
            _dropped: DroppedFields,
        }
        #[derive(Deserialize)]
        enum SleepKind {
            #[serde(rename = "sleep")]
            Sleep,
        }
        let item: SleepItem =
            serde_json::from_value(object.get("item").cloned().ok_or(ProviderError::Rejected)?)
                .map_err(|_| ProviderError::Rejected)?;
        let SleepKind::Sleep = item.kind;
        if !valid_reference(&item.id) {
            return Err(ProviderError::Rejected);
        }
        self.bind_item_timing(
            method,
            &item.id,
            object
                .get("item")
                .and_then(Value::as_object)
                .ok_or(ProviderError::Rejected)?,
        )?;
        // Reuse exact turn/item identity and shared lifecycle flood accounting.
        self.accept_notification_binding(method, params)?;
        // Only the reviewed display fields leave the actor.
        let mut projected = json!({
            "threadId": params["threadId"],
            "turnId": params["turnId"],
            (timestamp): params[timestamp],
            "item": {"id": item.id, "type": "sleep", "durationMs": item.duration_ms},
        });
        for key in ["startedAtMs", "completedAtMs"] {
            if let Some(value) = params["item"].get(key) {
                projected["item"][key] = value.clone();
            }
        }
        Ok(AiCodexAppServerInbound::Notification {
            method: method.to_owned(),
            params: projected,
        })
    }

    pub(super) fn accept_empty_reasoning_lifecycle(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        self.validate_active_turn(
            direct_reference(params, "threadId")?,
            direct_reference(params, "turnId")?,
        )?;
        let params = params.as_object().ok_or(ProviderError::Rejected)?;
        let timestamp_key = if method == "item/started" {
            "startedAtMs"
        } else {
            "completedAtMs"
        };
        if !tolerates_unknown_fields(params, &["item", "threadId", "turnId", timestamp_key])
            || params
                .get(timestamp_key)
                .and_then(Value::as_i64)
                .is_none_or(|timestamp| timestamp <= 0)
        {
            return Err(ProviderError::Rejected);
        }
        let item = params
            .get("item")
            .and_then(Value::as_object)
            .ok_or(ProviderError::Rejected)?;
        if !tolerates_unknown_fields(
            item,
            &[
                "completedAtMs",
                "content",
                "id",
                "startedAtMs",
                "summary",
                "type",
            ],
        ) || item.get("type").and_then(Value::as_str) != Some("reasoning")
            || item
                .get("content")
                .is_some_and(|content| content.as_array().is_none_or(|content| !content.is_empty()))
            || item
                .get("summary")
                .is_some_and(|summary| summary.as_array().is_none_or(|summary| !summary.is_empty()))
        {
            return Err(ProviderError::Rejected);
        }
        let item_id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|item_id| valid_reference(item_id))
            .ok_or(ProviderError::Rejected)?;
        self.bind_item_timing(method, item_id, item)?;
        let completed = method == "item/completed";
        if completed {
            if self.started_items.remove(item_id).as_deref() != Some("reasoning")
                || self
                    .completed_items
                    .insert(item_id.to_owned(), "reasoning".to_owned())
                    .is_some()
            {
                return Err(ProviderError::Rejected);
            }
        } else if self.completed_items.contains_key(item_id)
            || self.accepted_item_lifecycle_starts >= MAXIMUM_TEXT_BLOCKS
            || self
                .started_items
                .insert(item_id.to_owned(), "reasoning".to_owned())
                .is_some()
        {
            return Err(ProviderError::Rejected);
        } else {
            self.accepted_item_lifecycle_starts += 1;
        }
        Ok(AiCodexAppServerInbound::ReasoningLifecycle { completed })
    }

    pub(super) fn accept_web_search_lifecycle(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Result<AiCodexAppServerInbound, ProviderError> {
        self.validate_active_turn(
            direct_reference(params, "threadId")?,
            direct_reference(params, "turnId")?,
        )?;
        let turn_id = direct_reference(params, "turnId")?.to_owned();
        let params = params.as_object().ok_or(ProviderError::Rejected)?;
        let timestamp_key = if method == "item/started" {
            "startedAtMs"
        } else {
            "completedAtMs"
        };
        if !tolerates_unknown_fields(params, &["item", "threadId", "turnId", timestamp_key])
            || params
                .get(timestamp_key)
                .and_then(Value::as_i64)
                .is_none_or(|timestamp| timestamp <= 0)
        {
            return Err(ProviderError::Rejected);
        }
        let item = params
            .get("item")
            .and_then(Value::as_object)
            .ok_or(ProviderError::Rejected)?;
        if !tolerates_unknown_fields(
            item,
            &[
                "action",
                "completedAtMs",
                "id",
                "query",
                "results",
                "startedAtMs",
                "type",
            ],
        ) || item.get("type").and_then(Value::as_str) != Some("webSearch")
        {
            return Err(ProviderError::Rejected);
        }
        let call_id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|value| valid_reference(value))
            .ok_or(ProviderError::Rejected)?
            .to_owned();
        self.bind_item_timing(method, &call_id, item)?;
        let completed = method == "item/completed";
        if !completed {
            let maximum_calls = self
                .active_web_search_maximum_calls
                .ok_or(ProviderError::Rejected)?;
            if item.get("action").is_some_and(|value| !value.is_null())
                || item.get("query").and_then(Value::as_str) != Some("")
                || item.get("results").is_some_and(|value| !value.is_null())
                || self.started_web_search_calls >= maximum_calls
                || self.completed_items.contains_key(&call_id)
                || self.accepted_item_lifecycle_starts >= MAXIMUM_TEXT_BLOCKS
                || self
                    .started_items
                    .insert(call_id.clone(), "webSearch".to_owned())
                    .is_some()
            {
                return Err(ProviderError::Rejected);
            }
            self.started_web_search_calls += 1;
            self.accepted_item_lifecycle_starts += 1;
            return Ok(AiCodexAppServerInbound::WebSearchLifecycle {
                turn_id,
                call_id,
                action: None,
                query: None,
                results: Vec::new(),
                completed: false,
            });
        }
        if self.started_items.remove(&call_id).as_deref() != Some("webSearch")
            || self
                .completed_items
                .insert(call_id.clone(), "webSearch".to_owned())
                .is_some()
        {
            return Err(ProviderError::Rejected);
        }
        let query = item
            .get("query")
            .and_then(Value::as_str)
            .filter(|query| query.len() <= MAXIMUM_WEB_SEARCH_FIELD_BYTES && !query.contains('\0'))
            .ok_or(ProviderError::Rejected)?
            .to_owned();
        let domain_policy = self
            .thread_web_search_domain_policy
            .as_ref()
            .ok_or(ProviderError::Rejected)?;
        let action = parse_web_search_action(item.get("action"), &query, domain_policy)?;
        let results = parse_web_search_results(item.get("results"), domain_policy)?;
        Ok(AiCodexAppServerInbound::WebSearchLifecycle {
            turn_id,
            call_id,
            action,
            query: Some(query),
            results,
            completed: true,
        })
    }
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
pub(super) fn validate_item_timing(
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
