//! Top-level SSE event dispatch for [`OpenAiEventNormalizer`].

use serde_json::Value;

use super::super::constants::MAXIMUM_RESPONSES_STREAM_EVENTS;
use super::helpers::{
    normalize_openai_citation, openai_stream_error, required_string, required_u32,
    valid_responses_event_type,
};
use super::types::OpenAiEventNormalizer;
use crate::{ProviderError, ProviderEvent};

impl OpenAiEventNormalizer {
    pub(in crate::providers::openai) fn normalize(
        &mut self,
        event: &Value,
    ) -> Result<Vec<ProviderEvent>, ProviderError> {
        self.wire_events = self
            .wire_events
            .checked_add(1)
            .filter(|count| *count <= MAXIMUM_RESPONSES_STREAM_EVENTS)
            .ok_or(ProviderError::Rejected)?;
        let event_type = event
            .get("type")
            .and_then(Value::as_str)
            .ok_or(ProviderError::Rejected)?;
        if !valid_responses_event_type(event_type) {
            return Err(ProviderError::Rejected);
        }
        match event_type {
            "response.created" => self.response_created(event),
            "response.failed" | "error" => Err(openai_stream_error(event)),
            _ if !self.started || self.completed => Err(ProviderError::Rejected),
            "response.output_text.delta" => {
                let text = required_string(event, "delta")?;
                self.record_visible_bytes(text.len())?;
                self.answered_text |= !text.is_empty();
                Ok(vec![ProviderEvent::TextDelta { text }])
            }
            "response.reasoning_summary_text.delta" => {
                let text = required_string(event, "delta")?;
                let maximum = self
                    .maximum_reasoning_summary_bytes
                    .ok_or(ProviderError::Rejected)?;
                self.reasoning_summary_bytes = self
                    .reasoning_summary_bytes
                    .checked_add(u64::try_from(text.len()).map_err(|_| ProviderError::Rejected)?)
                    .filter(|bytes| *bytes <= maximum)
                    .ok_or(ProviderError::Rejected)?;
                self.record_visible_bytes(text.len())?;
                Ok(vec![ProviderEvent::ReasoningSummaryDelta { text }])
            }
            "response.output_item.added" => self.output_item_added(event),
            "response.function_call_arguments.delta" => self.function_call_arguments_delta(event),
            "response.function_call_arguments.done" => {
                let item_id = required_string(event, "item_id")?;
                let arguments = required_string(event, "arguments")?;
                self.complete_function(&item_id, &arguments)
            }
            "response.output_item.done" => self.output_item_done(event),
            "response.output_text.annotation.added" => {
                let annotation = event.get("annotation").ok_or(ProviderError::Rejected)?;
                if annotation.get("type").and_then(Value::as_str) == Some("url_citation") {
                    let item_id = required_string(event, "item_id")?;
                    let output_index = required_u32(event, "output_index")?;
                    if self.message_output_indices.get(&item_id) != Some(&output_index) {
                        return Err(ProviderError::Rejected);
                    }
                    Ok(vec![ProviderEvent::Citation {
                        citation: normalize_openai_citation(
                            annotation,
                            &item_id,
                            output_index,
                            required_u32(event, "content_index")?,
                            None,
                        )?,
                    }])
                } else {
                    Ok(vec![ProviderEvent::Unknown {
                        event_type: event_type.to_owned(),
                    }])
                }
            }
            "response.web_search_call.completed"
            | "response.file_search_call.completed"
            | "response.code_interpreter_call.completed"
            | "response.image_generation_call.completed" => self.complete_builtin(event),
            "response.completed" => self.response_completed(event),
            "response.incomplete" => self.response_incomplete(event),
            _ => Ok(vec![ProviderEvent::Unknown {
                event_type: event_type.to_owned(),
            }]),
        }
    }
}
