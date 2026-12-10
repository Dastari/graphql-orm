//! Message start, stop-reason handling, usage accounting, and completion for
//! [`AnthropicEventNormalizer`].

use serde_json::Value;

use super::super::constants::{
    CONTEXT_WINDOW_NOTICE, DROPPED_TOOL_NOTICE, OUTPUT_LIMIT_NOTICE, PAUSED_TURN_NOTICE,
};
use super::helpers::{optional_nullable_u64, required_u64};
use super::types::AnthropicEventNormalizer;
use crate::{ProviderError, ProviderEvent};

impl AnthropicEventNormalizer {
    pub(in crate::providers::anthropic) fn message_start(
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

    pub(super) fn message_delta(
        &mut self,
        value: &Value,
    ) -> Result<Vec<ProviderEvent>, ProviderError> {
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

    pub(super) fn message_stop(&mut self) -> Result<Vec<ProviderEvent>, ProviderError> {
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
}
