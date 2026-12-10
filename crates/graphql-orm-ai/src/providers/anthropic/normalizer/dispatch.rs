//! Top-level SSE event dispatch for [`AnthropicEventNormalizer`].

use serde_json::Value;

use super::super::constants::MAXIMUM_STREAM_EVENTS;
use super::super::transport::SseFrame;
use super::helpers::{classify_stream_error, valid_event_type};
use super::types::AnthropicEventNormalizer;
use crate::{ProviderError, ProviderEvent};

impl AnthropicEventNormalizer {
    pub(in crate::providers::anthropic) fn normalize(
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
}
