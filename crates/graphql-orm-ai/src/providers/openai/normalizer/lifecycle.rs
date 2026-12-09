//! Response creation, completion, output-limit incomplete handling, and usage
//! validation for [`OpenAiEventNormalizer`].

use serde_json::Value;

use super::super::constants::{DROPPED_TOOL_NOTICE, OUTPUT_LIMIT_NOTICE};
use super::helpers::{
    optional_nested_u64, required_string, required_u64, valid_responses_reference,
};
use super::types::OpenAiEventNormalizer;
use crate::{ProviderError, ProviderEvent};

impl OpenAiEventNormalizer {
    pub(super) fn response_created(
        &mut self,
        event: &Value,
    ) -> Result<Vec<ProviderEvent>, ProviderError> {
        let response = event.get("response").ok_or(ProviderError::Rejected)?;
        let response_id = required_string(response, "id")?;
        if self.started
            || self.completed
            || !valid_responses_reference(&response_id)
            || !response
                .get("model")
                .and_then(Value::as_str)
                .is_some_and(|model| {
                    crate::providers::http::echoed_model_matches(&self.expected_model, model)
                })
        {
            return Err(ProviderError::Rejected);
        }
        self.started = true;
        self.response_id = Some(response_id.clone());
        Ok(vec![ProviderEvent::ResponseStarted {
            response_id: Some(response_id),
        }])
    }

    pub(super) fn response_completed(
        &mut self,
        event: &Value,
    ) -> Result<Vec<ProviderEvent>, ProviderError> {
        let response = event.get("response").ok_or(ProviderError::Rejected)?;
        let response_id = required_string(response, "id")?;
        if response_id != self.response_id.as_deref().ok_or(ProviderError::Rejected)?
            || !response
                .get("model")
                .and_then(Value::as_str)
                .is_some_and(|model| {
                    crate::providers::http::echoed_model_matches(&self.expected_model, model)
                })
            || response.get("status").and_then(Value::as_str) != Some("completed")
            || self
                .function_calls
                .values()
                .any(|state| !self.completed_calls.contains(&state.call_id))
            || self
                .builtin_calls
                .values()
                .any(|(call_id, _)| !self.completed_calls.contains(call_id))
        {
            return Err(ProviderError::Rejected);
        }
        let terminal = self.terminal_events(response, response_id)?;
        // Every request finished in a completed response, so the held
        // requests are released in their original order.
        let mut events = std::mem::take(&mut self.held_tool_events);
        events.extend(terminal);
        self.completed = true;
        Ok(events)
    }

    /// Completes a response that stopped at the output-token limit.
    ///
    /// The provider spent the tokens and ended the response early, so the
    /// turn completes metered with what was said and a visible notice that
    /// counts against the visible-text bound. Every function-call request in
    /// it is dropped and never dispatched: the stop can cut its arguments off,
    /// and a stored response that holds such a call is never continued from,
    /// because no tool result can follow a turn without tool calls. Any other
    /// incomplete reason, such as a content filter, is refused, as is a
    /// provider-run built-in call that did not finish.
    pub(super) fn response_incomplete(
        &mut self,
        event: &Value,
    ) -> Result<Vec<ProviderEvent>, ProviderError> {
        let response = event.get("response").ok_or(ProviderError::Rejected)?;
        let response_id = required_string(response, "id")?;
        if response_id != self.response_id.as_deref().ok_or(ProviderError::Rejected)?
            || !response
                .get("model")
                .and_then(Value::as_str)
                .is_some_and(|model| {
                    crate::providers::http::echoed_model_matches(&self.expected_model, model)
                })
            || response.get("status").and_then(Value::as_str) != Some("incomplete")
            || response
                .pointer("/incomplete_details/reason")
                .and_then(Value::as_str)
                != Some("max_output_tokens")
            || self
                .builtin_calls
                .values()
                .any(|(call_id, _)| !self.completed_calls.contains(call_id))
        {
            return Err(ProviderError::Rejected);
        }
        let terminal = self.terminal_events(response, response_id)?;
        let dropped = !self.function_calls.is_empty();
        self.held_tool_events.clear();
        let mut text = String::new();
        if self.answered_text {
            text.push_str("\n\n");
        }
        text.push_str(OUTPUT_LIMIT_NOTICE);
        if dropped {
            text.push_str(DROPPED_TOOL_NOTICE);
        }
        // The notice is visible text and counts against the same bound.
        self.record_visible_bytes(text.len())?;
        self.completed = true;
        let mut events = vec![ProviderEvent::TextDelta { text }];
        events.extend(terminal);
        Ok(events)
    }

    /// Exact usage and the terminal event of a finished response.
    fn terminal_events(
        &self,
        response: &Value,
        response_id: String,
    ) -> Result<[ProviderEvent; 2], ProviderError> {
        let usage = response.get("usage").ok_or(ProviderError::Rejected)?;
        let input_tokens = required_u64(usage, "input_tokens")?;
        let output_tokens = required_u64(usage, "output_tokens")?;
        let cached_input_tokens =
            optional_nested_u64(usage, &["input_tokens_details", "cached_tokens"])?;
        if cached_input_tokens > input_tokens
            || self
                .maximum_output_tokens
                .is_some_and(|maximum| output_tokens > maximum)
        {
            return Err(ProviderError::Rejected);
        }
        Ok([
            ProviderEvent::Usage {
                input_tokens,
                output_tokens,
                cached_input_tokens,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some(response_id),
            },
        ])
    }
}
