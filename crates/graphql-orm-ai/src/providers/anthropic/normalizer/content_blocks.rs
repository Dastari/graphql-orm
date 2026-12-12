use serde_json::Value;

use super::super::wire::{required_string, required_u64, valid_call_id};
use super::AnthropicEventNormalizer;
use crate::{ProviderError, ProviderEvent};

const MAXIMUM_TOOL_ARGUMENT_BYTES: usize = 16 * 1024 * 1024;
const MAXIMUM_TOOL_CALLS: usize = 64;

pub(super) enum ContentBlockState {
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
pub(super) struct PendingToolCall {
    pub(super) call_id: String,
    pub(super) tool_id: String,
    pub(super) fragments: Vec<String>,
    pub(super) arguments: Option<Value>,
}

impl AnthropicEventNormalizer {
    pub(super) fn content_start(
        &mut self,
        value: &Value,
    ) -> Result<Vec<ProviderEvent>, ProviderError> {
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

    pub(super) fn content_delta(
        &mut self,
        value: &Value,
    ) -> Result<Vec<ProviderEvent>, ProviderError> {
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

    pub(super) fn content_stop(
        &mut self,
        value: &Value,
    ) -> Result<Vec<ProviderEvent>, ProviderError> {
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
}
