mod content_blocks;

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use self::content_blocks::{ContentBlockState, PendingToolCall};
use super::sse::SseFrame;
use super::wire::{classify_stream_error, optional_nullable_u64, required_u64, valid_event_type};
use crate::{ProviderError, ProviderEvent};

const MAXIMUM_STREAM_EVENTS: usize = 65_536;
const MAXIMUM_VISIBLE_TEXT_BYTES: usize = 64 * 1024 * 1024;

/// Appended when the turn stopped at the output-token limit.
const OUTPUT_LIMIT_NOTICE: &str =
    "The response stopped at the output limit, so it may be incomplete.";
/// Appended when the turn stopped because the context window was full.
const CONTEXT_WINDOW_NOTICE: &str =
    "The response stopped because the model's context window was full, so it may be incomplete.";
/// Appended when the provider paused the turn before it finished.
const PAUSED_TURN_NOTICE: &str = "The provider paused this turn before it finished, so the \
     response may be incomplete. Send a follow-up to continue.";
/// Appended when such a stop cut off one or more tool requests.
const DROPPED_TOOL_NOTICE: &str = " A tool request was cut off, so no tool was run.";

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
    #[cfg(test)]
    pub(super) visible_text_bytes: usize,
    #[cfg(not(test))]
    visible_text_bytes: usize,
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
            None => super::super::http::echoed_model_matches(&self.expected_model, model),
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
