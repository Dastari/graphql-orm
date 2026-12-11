use std::collections::BTreeMap;

use serde_json::Value;

use crate::providers::http::echoed_model_matches;
use crate::{ProviderError, ProviderEvent};

const MAXIMUM_STREAM_EVENTS: usize = 65_536;
const MAXIMUM_TOOL_CALLS: usize = 64;
const MAXIMUM_TOOL_ARGUMENT_BYTES: usize = 16 * 1024 * 1024;
const MAXIMUM_VISIBLE_TEXT_BYTES: usize = 64 * 1024 * 1024;
const MAXIMUM_CALL_ID_BYTES: usize = 128;

/// Appended when a turn stopped at the output-token limit.
const OUTPUT_LIMIT_NOTICE: &str =
    "The response stopped at the output limit, so it may be incomplete.";
/// Appended when that stop cut off one or more tool requests.
const DROPPED_TOOL_NOTICE: &str = " A tool request was cut off, so no tool was run.";

struct CallState {
    call_id: String,
    arguments: String,
}

/// Normalizes `chat.completion.chunk` events into provider events.
pub(super) struct ChunkNormalizer {
    expected_model: String,
    offered_tools: BTreeMap<String, String>,
    parallel_tool_calls: bool,
    calls: BTreeMap<u64, CallState>,
    /// Tool events held until the finish reason shows the requests are whole.
    held_tool_events: Vec<ProviderEvent>,
    started: bool,
    finished: bool,
    completed: bool,
    visible_bytes: usize,
    wire_events: usize,
}

impl ChunkNormalizer {
    pub(super) fn new(
        expected_model: String,
        offered_tools: BTreeMap<String, String>,
        parallel_tool_calls: bool,
    ) -> Self {
        Self {
            expected_model,
            offered_tools,
            parallel_tool_calls,
            calls: BTreeMap::new(),
            held_tool_events: Vec::new(),
            started: false,
            finished: false,
            completed: false,
            visible_bytes: 0,
            wire_events: 0,
        }
    }

    pub(super) fn normalize(&mut self, chunk: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        self.wire_events = self
            .wire_events
            .checked_add(1)
            .filter(|count| *count <= MAXIMUM_STREAM_EVENTS)
            .ok_or(ProviderError::Rejected)?;
        if self.completed
            || chunk.get("error").is_some()
            || !chunk
                .get("model")
                .and_then(Value::as_str)
                .is_some_and(|model| echoed_model_matches(&self.expected_model, model))
            || chunk
                .get("object")
                .is_some_and(|object| object.as_str() != Some("chat.completion.chunk"))
        {
            return Err(ProviderError::Rejected);
        }
        let mut events = Vec::new();
        if !self.started {
            self.started = true;
            events.push(ProviderEvent::ResponseStarted { response_id: None });
        }
        let choices = match chunk.get("choices") {
            None | Some(Value::Null) => &[][..],
            Some(Value::Array(choices)) => choices.as_slice(),
            Some(_) => return Err(ProviderError::Rejected),
        };
        for choice in choices {
            if choice.get("index").and_then(Value::as_u64) != Some(0) || self.finished {
                return Err(ProviderError::Rejected);
            }
            let delta = choice.get("delta").unwrap_or(&Value::Null);
            match delta.get("content") {
                None | Some(Value::Null) => {}
                Some(Value::String(text)) => {
                    if !text.is_empty() {
                        self.visible_bytes = self
                            .visible_bytes
                            .checked_add(text.len())
                            .filter(|bytes| *bytes <= MAXIMUM_VISIBLE_TEXT_BYTES)
                            .ok_or(ProviderError::Rejected)?;
                        events.push(ProviderEvent::TextDelta { text: text.clone() });
                    }
                }
                Some(_) => return Err(ProviderError::Rejected),
            }
            match delta.get("tool_calls") {
                None | Some(Value::Null) => {}
                Some(Value::Array(calls)) => {
                    // Held until the finish reason: a `length` stop can cut a
                    // request off, and a started call cannot be withdrawn.
                    let mut held = std::mem::take(&mut self.held_tool_events);
                    for call in calls {
                        self.tool_call_fragment(call, &mut held)?;
                    }
                    self.held_tool_events = held;
                }
                Some(_) => return Err(ProviderError::Rejected),
            }
            match choice.get("finish_reason") {
                None | Some(Value::Null) => {}
                Some(Value::String(reason)) => {
                    // A complete answer or a complete tool request ends a turn;
                    // servers differ on `stop` versus `tool_calls` after a tool
                    // call. A `length` stop spent the tokens and ends the turn
                    // early: it completes metered with a visible notice, and a
                    // tool request in it is dropped because its arguments may
                    // be cut off. Filtered output is refused.
                    if reason == "length" {
                        self.finished = true;
                        let dropped = !self.calls.is_empty();
                        self.calls.clear();
                        self.held_tool_events.clear();
                        let mut text = String::new();
                        if self.visible_bytes > 0 {
                            text.push_str("\n\n");
                        }
                        text.push_str(OUTPUT_LIMIT_NOTICE);
                        if dropped {
                            text.push_str(DROPPED_TOOL_NOTICE);
                        }
                        // The notice is visible text and counts against the
                        // same bound.
                        self.visible_bytes = self
                            .visible_bytes
                            .checked_add(text.len())
                            .filter(|bytes| *bytes <= MAXIMUM_VISIBLE_TEXT_BYTES)
                            .ok_or(ProviderError::Rejected)?;
                        events.push(ProviderEvent::TextDelta { text });
                        continue;
                    }
                    if !matches!(reason.as_str(), "stop" | "tool_calls") {
                        return Err(ProviderError::Rejected);
                    }
                    self.finished = true;
                    events.append(&mut self.held_tool_events);
                    for state in std::mem::take(&mut self.calls).into_values() {
                        let arguments: Value = serde_json::from_str(&state.arguments)
                            .ok()
                            .filter(Value::is_object)
                            .ok_or(ProviderError::Rejected)?;
                        events.push(ProviderEvent::ToolCallCompleted {
                            call_id: state.call_id,
                            arguments,
                        });
                    }
                }
                Some(_) => return Err(ProviderError::Rejected),
            }
        }
        match chunk.get("usage") {
            None | Some(Value::Null) => {}
            Some(usage) => {
                if !self.finished {
                    return Err(ProviderError::Rejected);
                }
                let input_tokens = usage
                    .get("prompt_tokens")
                    .and_then(Value::as_u64)
                    .ok_or(ProviderError::Rejected)?;
                let output_tokens = usage
                    .get("completion_tokens")
                    .and_then(Value::as_u64)
                    .ok_or(ProviderError::Rejected)?;
                let cached_input_tokens = usage
                    .get("prompt_tokens_details")
                    .and_then(|details| details.get("cached_tokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                if cached_input_tokens > input_tokens {
                    return Err(ProviderError::Rejected);
                }
                self.completed = true;
                events.push(ProviderEvent::Usage {
                    input_tokens,
                    output_tokens,
                    cached_input_tokens,
                });
                events.push(ProviderEvent::ResponseCompleted { response_id: None });
            }
        }
        Ok(events)
    }

    fn tool_call_fragment(
        &mut self,
        call: &Value,
        events: &mut Vec<ProviderEvent>,
    ) -> Result<(), ProviderError> {
        let index = call
            .get("index")
            .and_then(Value::as_u64)
            .ok_or(ProviderError::Rejected)?;
        let function = call.get("function").unwrap_or(&Value::Null);
        if !self.calls.contains_key(&index) {
            if self.calls.len() >= MAXIMUM_TOOL_CALLS
                || (!self.parallel_tool_calls && !self.calls.is_empty())
            {
                return Err(ProviderError::Rejected);
            }
            let provider_name = function
                .get("name")
                .and_then(Value::as_str)
                .ok_or(ProviderError::Rejected)?;
            let tool_id = self
                .offered_tools
                .get(provider_name)
                .ok_or(ProviderError::Rejected)?
                .clone();
            // Some local servers omit call IDs; the ID is opaque and only
            // pairs the call with its replayed result, so one is generated.
            let call_id = match call.get("id") {
                None | Some(Value::Null) => format!("chat-{}", uuid::Uuid::new_v4().simple()),
                Some(Value::String(id))
                    if !id.is_empty()
                        && id.len() <= MAXIMUM_CALL_ID_BYTES
                        && id.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')
                        }) =>
                {
                    id.clone()
                }
                Some(_) => return Err(ProviderError::Rejected),
            };
            if self.calls.values().any(|state| state.call_id == call_id) {
                return Err(ProviderError::Rejected);
            }
            events.push(ProviderEvent::ToolCallStarted {
                call_id: call_id.clone(),
                tool_id,
            });
            self.calls.insert(
                index,
                CallState {
                    call_id,
                    arguments: String::new(),
                },
            );
        } else if function
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|name| !name.is_empty())
        {
            // A later fragment cannot rename an open call.
            return Err(ProviderError::Rejected);
        }
        match function.get("arguments") {
            None | Some(Value::Null) => {}
            Some(Value::String(fragment)) => {
                if !fragment.is_empty() {
                    let state = self.calls.get_mut(&index).ok_or(ProviderError::Rejected)?;
                    if state.arguments.len() + fragment.len() > MAXIMUM_TOOL_ARGUMENT_BYTES {
                        return Err(ProviderError::Rejected);
                    }
                    state.arguments.push_str(fragment);
                    events.push(ProviderEvent::ToolArgumentsDelta {
                        call_id: state.call_id.clone(),
                        delta: fragment.clone(),
                    });
                }
            }
            Some(_) => return Err(ProviderError::Rejected),
        }
        Ok(())
    }

    pub(super) fn finish(&self) -> Result<(), ProviderError> {
        if !self.finished {
            return Err(ProviderError::Unavailable);
        }
        if !self.completed {
            // Settlement requires authoritative usage; an endpoint that never
            // reports it fails every turn instead of being estimated.
            tracing::warn!(
                target: "graphql_orm_ai::provider",
                "Chat Completions stream ended without usage; turn refused"
            );
            return Err(ProviderError::Rejected);
        }
        Ok(())
    }
}
