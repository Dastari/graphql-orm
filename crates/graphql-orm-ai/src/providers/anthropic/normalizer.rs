//! Anthropic Messages API SSE event normalization, tool-call buffering,
//! usage accounting, and stream-error classification.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::constants::{
    CONTEXT_WINDOW_NOTICE, DROPPED_TOOL_NOTICE, MAXIMUM_STREAM_EVENTS, MAXIMUM_TOOL_ARGUMENT_BYTES,
    MAXIMUM_TOOL_CALLS, MAXIMUM_VISIBLE_TEXT_BYTES, OUTPUT_LIMIT_NOTICE, PAUSED_TURN_NOTICE,
};
use super::transport::SseFrame;
use crate::providers::http;
use crate::{ProviderError, ProviderEvent};

enum ContentBlockState {
    Text,
    Tool {
        call_id: String,
        tool_id: String,
        fragments: Vec<String>,
        arguments: String,
    },
}

/// One closed `tool_use` block held back until the stop reason says whether
/// the request is complete. `arguments` is `None` when the accumulated input
/// is not a JSON object, which is what an output-limit cut leaves behind.
struct PendingToolCall {
    call_id: String,
    tool_id: String,
    fragments: Vec<String>,
    arguments: Option<Value>,
}

pub(super) struct AnthropicEventNormalizer {
    expected_model: String,
    /// The one other identifier the deployment accepts for `expected_model`.
    pinned_snapshot: Option<String>,
    offered_tools: BTreeMap<String, String>,
    blocks: BTreeMap<u64, ContentBlockState>,
    completed_indices: BTreeSet<u64>,
    call_ids: BTreeSet<String>,
    pending_tools: Vec<PendingToolCall>,
    started: bool,
    stop_reason: Option<String>,
    input_tokens: Option<u64>,
    cached_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    maximum_output_tokens: u64,
    maximum_visible_text_bytes: usize,
    pub(super) visible_text_bytes: usize,
    wire_events: usize,
}

impl AnthropicEventNormalizer {
    pub(super) fn new(
        expected_model: String,
        offered_tools: BTreeMap<String, String>,
        maximum_output_tokens: u64,
    ) -> Self {
        let maximum_visible_text_bytes = usize::try_from(
            maximum_output_tokens
                .saturating_mul(64)
                .min(MAXIMUM_VISIBLE_TEXT_BYTES as u64),
        )
        .unwrap_or(MAXIMUM_VISIBLE_TEXT_BYTES);
        Self {
            expected_model,
            pinned_snapshot: None,
            offered_tools,
            blocks: BTreeMap::new(),
            completed_indices: BTreeSet::new(),
            call_ids: BTreeSet::new(),
            pending_tools: Vec::new(),
            started: false,
            stop_reason: None,
            input_tokens: None,
            cached_input_tokens: None,
            output_tokens: None,
            maximum_output_tokens,
            maximum_visible_text_bytes,
            visible_text_bytes: 0,
            wire_events: 0,
        }
    }

    pub(super) fn with_pinned_snapshot(mut self, pinned_snapshot: Option<String>) -> Self {
        self.pinned_snapshot = pinned_snapshot;
        self
    }

    fn accepts_model(&self, model: Option<&str>) -> bool {
        model.is_some_and(|model| match self.pinned_snapshot.as_deref() {
            // A declared pin is exact: the requested identifier or the pinned
            // one, never another snapshot the alias later moves to.
            Some(pinned) => model == self.expected_model || model == pinned,
            None => http::echoed_model_matches(&self.expected_model, model),
        })
    }

    pub(super) fn normalize(
        &mut self,
        frame: SseFrame,
    ) -> Result<Vec<ProviderEvent>, ProviderError> {
        self.wire_events = self
            .wire_events
            .checked_add(1)
            .filter(|count| *count <= MAXIMUM_STREAM_EVENTS)
            .ok_or(ProviderError::Rejected)?;
        let value: Value =
            serde_json::from_str(&frame.data).map_err(|_| ProviderError::Rejected)?;
        let event_type = value
            .get("type")
            .and_then(Value::as_str)
            .ok_or(ProviderError::Rejected)?;
        if frame.event != event_type {
            return Err(ProviderError::Rejected);
        }
        match event_type {
            "message_start" => self.message_start(&value),
            "content_block_start" => self.content_start(&value),
            "content_block_delta" => self.content_delta(&value),
            "content_block_stop" => self.content_stop(&value),
            "message_delta" => self.message_delta(&value),
            "message_stop" => self.message_stop(),
            "ping" => Ok(Vec::new()),
            "error" => Err(classify_stream_error(&value)),
            other if self.started && self.stop_reason.is_none() && valid_event_type(other) => {
                Ok(vec![ProviderEvent::Unknown {
                    event_type: other.to_owned(),
                }])
            }
            _ => Err(ProviderError::Rejected),
        }
    }

    pub(super) fn message_start(
        &mut self,
        value: &Value,
    ) -> Result<Vec<ProviderEvent>, ProviderError> {
        let message = value.get("message").ok_or(ProviderError::Rejected)?;
        if self.started
            || message.get("role").and_then(Value::as_str) != Some("assistant")
            || !self.accepts_model(message.get("model").and_then(Value::as_str))
            || message
                .get("content")
                .and_then(Value::as_array)
                .is_none_or(|content| !content.is_empty())
        {
            return Err(ProviderError::Rejected);
        }
        let usage = message.get("usage").ok_or(ProviderError::Rejected)?;
        let uncached_input_tokens = required_u64(usage, "input_tokens")?;
        let cache_creation_input_tokens =
            optional_nullable_u64(usage, "cache_creation_input_tokens")?;
        let cache_read_input_tokens = optional_nullable_u64(usage, "cache_read_input_tokens")?;
        // Anthropic prices cache creation as a distinct billable class. The
        // provider-neutral ledger currently has total input plus a cached-read
        // subset, so accepting a cache write would make authoritative pricing
        // inexact. This adapter never emits cache-control directives and fails
        // closed if the provider nevertheless reports a write.
        if cache_creation_input_tokens != 0 {
            return Err(ProviderError::Rejected);
        }
        self.input_tokens = Some(
            uncached_input_tokens
                .checked_add(cache_read_input_tokens)
                .ok_or(ProviderError::Rejected)?,
        );
        self.cached_input_tokens = Some(cache_read_input_tokens);
        self.started = true;
        Ok(vec![ProviderEvent::ResponseStarted { response_id: None }])
    }

    fn content_start(&mut self, value: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        if !self.started || self.stop_reason.is_some() {
            return Err(ProviderError::Rejected);
        }
        let index = required_u64(value, "index")?;
        if self.blocks.contains_key(&index) || self.completed_indices.contains(&index) {
            return Err(ProviderError::Rejected);
        }
        let block = value.get("content_block").ok_or(ProviderError::Rejected)?;
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                let text = block
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or(ProviderError::Rejected)?;
                self.visible_text_bytes = self
                    .visible_text_bytes
                    .checked_add(text.len())
                    .filter(|bytes| *bytes <= self.maximum_visible_text_bytes)
                    .ok_or(ProviderError::Rejected)?;
                self.blocks.insert(index, ContentBlockState::Text);
                if text.is_empty() {
                    Ok(Vec::new())
                } else {
                    Ok(vec![ProviderEvent::TextDelta {
                        text: text.to_owned(),
                    }])
                }
            }
            Some("tool_use") => {
                if self.call_ids.len() >= MAXIMUM_TOOL_CALLS
                    || block
                        .get("input")
                        .is_none_or(|input| input.as_object().is_none_or(|input| !input.is_empty()))
                {
                    return Err(ProviderError::Rejected);
                }
                let call_id = required_string(block, "id")?;
                let provider_name = required_string(block, "name")?;
                let tool_id = self
                    .offered_tools
                    .get(&provider_name)
                    .cloned()
                    .ok_or(ProviderError::Rejected)?;
                if !valid_call_id(&call_id) || !self.call_ids.insert(call_id.clone()) {
                    return Err(ProviderError::Rejected);
                }
                // Tool events are held until the stop reason shows whether the
                // request was cut off; see `message_delta`.
                self.blocks.insert(
                    index,
                    ContentBlockState::Tool {
                        call_id,
                        tool_id,
                        fragments: Vec::new(),
                        arguments: String::new(),
                    },
                );
                Ok(Vec::new())
            }
            _ => Err(ProviderError::Rejected),
        }
    }

    fn content_delta(&mut self, value: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        if !self.started || self.stop_reason.is_some() {
            return Err(ProviderError::Rejected);
        }
        let index = required_u64(value, "index")?;
        let delta = value.get("delta").ok_or(ProviderError::Rejected)?;
        match (
            self.blocks.get_mut(&index),
            delta.get("type").and_then(Value::as_str),
        ) {
            (Some(ContentBlockState::Text), Some("text_delta")) => {
                let text = required_string(delta, "text")?;
                self.visible_text_bytes = self
                    .visible_text_bytes
                    .checked_add(text.len())
                    .filter(|bytes| *bytes <= self.maximum_visible_text_bytes)
                    .ok_or(ProviderError::Rejected)?;
                Ok(vec![ProviderEvent::TextDelta { text }])
            }
            (
                Some(ContentBlockState::Tool {
                    fragments,
                    arguments,
                    ..
                }),
                Some("input_json_delta"),
            ) => {
                let fragment = required_string(delta, "partial_json")?;
                if arguments.len().saturating_add(fragment.len()) > MAXIMUM_TOOL_ARGUMENT_BYTES {
                    return Err(ProviderError::Rejected);
                }
                arguments.push_str(&fragment);
                fragments.push(fragment);
                Ok(Vec::new())
            }
            _ => Err(ProviderError::Rejected),
        }
    }

    fn content_stop(&mut self, value: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        if !self.started || self.stop_reason.is_some() {
            return Err(ProviderError::Rejected);
        }
        let index = required_u64(value, "index")?;
        let block = self.blocks.remove(&index).ok_or(ProviderError::Rejected)?;
        if !self.completed_indices.insert(index) {
            return Err(ProviderError::Rejected);
        }
        if let ContentBlockState::Tool {
            call_id,
            tool_id,
            fragments,
            arguments,
        } = block
        {
            // An output-limit cut closes the block with partial input. Whether
            // that is acceptable depends on the stop reason that follows.
            self.pending_tools.push(PendingToolCall {
                call_id,
                tool_id,
                fragments,
                arguments: serde_json::from_str::<Value>(&arguments)
                    .ok()
                    .filter(Value::is_object),
            });
        }
        Ok(Vec::new())
    }

    fn message_delta(&mut self, value: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        if !self.started || !self.blocks.is_empty() || self.stop_reason.is_some() {
            return Err(ProviderError::Rejected);
        }
        let stop_reason = value
            .pointer("/delta/stop_reason")
            .and_then(Value::as_str)
            .ok_or(ProviderError::Rejected)?;
        let notice = match stop_reason {
            "tool_use" => {
                if self.pending_tools.is_empty()
                    || self
                        .pending_tools
                        .iter()
                        .any(|call| call.arguments.is_none())
                {
                    return Err(ProviderError::Rejected);
                }
                None
            }
            "end_turn" | "stop_sequence" | "refusal" => {
                if !self.pending_tools.is_empty() {
                    return Err(ProviderError::Rejected);
                }
                None
            }
            // The provider spent the tokens and ended the turn early. The turn
            // completes metered with what was said and a visible notice; any
            // tool request in it is dropped, never dispatched, because its
            // input may be cut off. `pause_turn` is normally a server-tool
            // pause; this adapter offers none, so the turn cannot be resumed
            // as-is and ends the same way.
            "max_tokens" => Some(OUTPUT_LIMIT_NOTICE),
            "model_context_window_exceeded" => Some(CONTEXT_WINDOW_NOTICE),
            "pause_turn" => Some(PAUSED_TURN_NOTICE),
            _ => return Err(ProviderError::Rejected),
        };
        self.output_tokens = value
            .pointer("/usage/output_tokens")
            .and_then(Value::as_u64);
        if self
            .output_tokens
            .is_none_or(|tokens| tokens > self.maximum_output_tokens)
        {
            return Err(ProviderError::Rejected);
        }
        self.stop_reason = Some(stop_reason.to_owned());
        let pending = std::mem::take(&mut self.pending_tools);
        if let Some(notice) = notice {
            let mut text = String::new();
            if self.visible_text_bytes > 0 {
                text.push_str("\n\n");
            }
            text.push_str(notice);
            if !pending.is_empty() {
                text.push_str(DROPPED_TOOL_NOTICE);
            }
            // The notice is visible text and counts against the same bound.
            self.visible_text_bytes = self
                .visible_text_bytes
                .checked_add(text.len())
                .filter(|bytes| *bytes <= self.maximum_visible_text_bytes)
                .ok_or(ProviderError::Rejected)?;
            return Ok(vec![ProviderEvent::TextDelta { text }]);
        }
        let mut events = Vec::new();
        for call in pending {
            let arguments = call.arguments.ok_or(ProviderError::Rejected)?;
            events.push(ProviderEvent::ToolCallStarted {
                call_id: call.call_id.clone(),
                tool_id: call.tool_id,
            });
            events.extend(call.fragments.into_iter().map(|delta| {
                ProviderEvent::ToolArgumentsDelta {
                    call_id: call.call_id.clone(),
                    delta,
                }
            }));
            events.push(ProviderEvent::ToolCallCompleted {
                call_id: call.call_id,
                arguments,
            });
        }
        Ok(events)
    }

    fn message_stop(&mut self) -> Result<Vec<ProviderEvent>, ProviderError> {
        if !self.started
            || !self.blocks.is_empty()
            || self.stop_reason.is_none()
            || self.input_tokens.is_none()
            || self.cached_input_tokens.is_none()
            || self.output_tokens.is_none()
        {
            return Err(ProviderError::Rejected);
        }
        self.started = false;
        Ok(vec![
            ProviderEvent::Usage {
                input_tokens: self.input_tokens.take().ok_or(ProviderError::Rejected)?,
                output_tokens: self.output_tokens.take().ok_or(ProviderError::Rejected)?,
                cached_input_tokens: self
                    .cached_input_tokens
                    .take()
                    .ok_or(ProviderError::Rejected)?,
            },
            ProviderEvent::ResponseCompleted { response_id: None },
        ])
    }

    pub(super) fn finish(&self) -> Result<(), ProviderError> {
        if !self.started && self.stop_reason.is_some() && self.blocks.is_empty() {
            Ok(())
        } else {
            Err(ProviderError::Unavailable)
        }
    }
}

fn required_string(value: &Value, field: &str) -> Result<String, ProviderError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(ProviderError::Rejected)
}

fn required_u64(value: &Value, field: &str) -> Result<u64, ProviderError> {
    value
        .get(field)
        .and_then(Value::as_u64)
        .ok_or(ProviderError::Rejected)
}

fn optional_nullable_u64(value: &Value, field: &str) -> Result<u64, ProviderError> {
    match value.get(field) {
        None | Some(Value::Null) => Ok(0),
        Some(value) => value.as_u64().ok_or(ProviderError::Rejected),
    }
}

fn valid_call_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1_024
        && value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'"' | b'\\'))
}

fn valid_event_type(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 200
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

fn classify_stream_error(value: &Value) -> ProviderError {
    match value.pointer("/error/type").and_then(Value::as_str) {
        Some("authentication_error" | "permission_error") => ProviderError::CredentialUnavailable,
        Some("rate_limit_error") => ProviderError::RateLimited,
        Some("api_error" | "overloaded_error" | "timeout_error") => ProviderError::Unavailable,
        _ => ProviderError::Rejected,
    }
}
