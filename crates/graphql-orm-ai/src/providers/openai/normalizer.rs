//! Bounded Responses stream-event and citation normalization.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use crate::{
    ModelBuiltinTool, OpenAiStrictToolProjection, ProviderCitation, ProviderError, ProviderEvent,
};

const MAXIMUM_RESPONSES_STREAM_EVENTS: usize = 65_536;
const MAXIMUM_RESPONSES_TOOL_CALLS: usize = 64;
pub(super) const MAXIMUM_RESPONSES_VISIBLE_BYTES: usize = 64 * 1024 * 1024;
const MAXIMUM_RESPONSES_TOOL_ARGUMENT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug)]
struct FunctionCallState {
    call_id: String,
    arguments: String,
    projection: Option<OpenAiStrictToolProjection>,
}

#[derive(Clone, Debug)]
pub(super) struct OpenAiToolBinding {
    pub(super) tool_id: String,
    pub(super) projection: Option<OpenAiStrictToolProjection>,
}

pub(super) struct OpenAiEventNormalizer {
    expected_model: String,
    maximum_output_tokens: Option<u64>,
    tool_bindings: BTreeMap<String, OpenAiToolBinding>,
    allowed_builtin_kinds: BTreeSet<String>,
    maximum_reasoning_summary_bytes: Option<u64>,
    function_calls: BTreeMap<String, FunctionCallState>,
    builtin_calls: BTreeMap<String, (String, String)>,
    message_output_indices: BTreeMap<String, u32>,
    seen_call_ids: BTreeSet<String>,
    completed_calls: BTreeSet<String>,
    /// Function-call events held until the response completes. An
    /// output-limit stop can cut a request off, and a started call cannot be
    /// withdrawn once it reaches the executor.
    held_tool_events: Vec<ProviderEvent>,
    response_id: Option<String>,
    started: bool,
    completed: bool,
    answered_text: bool,
    pub(super) visible_bytes: usize,
    reasoning_summary_bytes: u64,
    wire_events: usize,
}

/// Appended when a response stopped at the output-token limit.
const OUTPUT_LIMIT_NOTICE: &str =
    "The response stopped at the output limit, so it may be incomplete.";
/// Appended when that stop cut off one or more function-call requests.
const DROPPED_TOOL_NOTICE: &str = " A tool request was cut off, so no tool was run.";

impl OpenAiEventNormalizer {
    pub(super) fn new(
        expected_model: String,
        maximum_output_tokens: Option<u64>,
        tool_bindings: BTreeMap<String, OpenAiToolBinding>,
        allowed_builtin_kinds: BTreeSet<String>,
        maximum_reasoning_summary_bytes: Option<u64>,
    ) -> Self {
        Self {
            expected_model,
            maximum_output_tokens,
            tool_bindings,
            allowed_builtin_kinds,
            maximum_reasoning_summary_bytes,
            function_calls: BTreeMap::new(),
            builtin_calls: BTreeMap::new(),
            message_output_indices: BTreeMap::new(),
            seen_call_ids: BTreeSet::new(),
            completed_calls: BTreeSet::new(),
            held_tool_events: Vec::new(),
            response_id: None,
            started: false,
            completed: false,
            answered_text: false,
            visible_bytes: 0,
            reasoning_summary_bytes: 0,
            wire_events: 0,
        }
    }

    pub(super) fn normalize(&mut self, event: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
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
            "response.function_call_arguments.delta" => {
                let item_id = required_string(event, "item_id")?;
                let state = self
                    .function_calls
                    .get_mut(&item_id)
                    .ok_or(ProviderError::Rejected)?;
                let delta = required_string(event, "delta")?;
                if state.arguments.len().saturating_add(delta.len())
                    > MAXIMUM_RESPONSES_TOOL_ARGUMENT_BYTES
                {
                    return Err(ProviderError::Rejected);
                }
                state.arguments.push_str(&delta);
                self.held_tool_events
                    .push(ProviderEvent::ToolArgumentsDelta {
                        call_id: state.call_id.clone(),
                        delta,
                    });
                Ok(Vec::new())
            }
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

    fn response_created(&mut self, event: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        let response = event.get("response").ok_or(ProviderError::Rejected)?;
        let response_id = required_string(response, "id")?;
        if self.started
            || self.completed
            || !valid_responses_reference(&response_id)
            || !response
                .get("model")
                .and_then(Value::as_str)
                .is_some_and(|model| {
                    super::super::http::echoed_model_matches(&self.expected_model, model)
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

    fn response_completed(&mut self, event: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        let response = event.get("response").ok_or(ProviderError::Rejected)?;
        let response_id = required_string(response, "id")?;
        if response_id != self.response_id.as_deref().ok_or(ProviderError::Rejected)?
            || !response
                .get("model")
                .and_then(Value::as_str)
                .is_some_and(|model| {
                    super::super::http::echoed_model_matches(&self.expected_model, model)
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
    fn response_incomplete(&mut self, event: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        let response = event.get("response").ok_or(ProviderError::Rejected)?;
        let response_id = required_string(response, "id")?;
        if response_id != self.response_id.as_deref().ok_or(ProviderError::Rejected)?
            || !response
                .get("model")
                .and_then(Value::as_str)
                .is_some_and(|model| {
                    super::super::http::echoed_model_matches(&self.expected_model, model)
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

    fn record_visible_bytes(&mut self, additional: usize) -> Result<(), ProviderError> {
        self.visible_bytes = self
            .visible_bytes
            .checked_add(additional)
            .filter(|bytes| *bytes <= MAXIMUM_RESPONSES_VISIBLE_BYTES)
            .ok_or(ProviderError::Rejected)?;
        Ok(())
    }

    pub(super) fn finish(&self) -> Result<(), ProviderError> {
        if self.started && self.completed {
            Ok(())
        } else {
            Err(ProviderError::Unavailable)
        }
    }

    fn output_item_added(&mut self, event: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        let item = event.get("item").ok_or(ProviderError::Rejected)?;
        let item_type = required_string(item, "type")?;
        let item_id = required_string(item, "id")?;
        if !valid_responses_reference(&item_id)
            || self.function_calls.contains_key(&item_id)
            || self.builtin_calls.contains_key(&item_id)
            || self.message_output_indices.contains_key(&item_id)
        {
            return Err(ProviderError::Rejected);
        }
        if item_type == "function_call" {
            let provider_name = required_string(item, "name")?;
            let binding = self
                .tool_bindings
                .get(&provider_name)
                .ok_or(ProviderError::Rejected)?
                .clone();
            let call_id = required_string(item, "call_id")?;
            if self.seen_call_ids.len() >= MAXIMUM_RESPONSES_TOOL_CALLS
                || !valid_responses_reference(&call_id)
                || !self.seen_call_ids.insert(call_id.clone())
            {
                return Err(ProviderError::Rejected);
            }
            self.function_calls.insert(
                item_id,
                FunctionCallState {
                    call_id: call_id.clone(),
                    arguments: match item.get("arguments") {
                        None => String::new(),
                        Some(value) => value
                            .as_str()
                            .filter(|value| value.len() <= MAXIMUM_RESPONSES_TOOL_ARGUMENT_BYTES)
                            .ok_or(ProviderError::Rejected)?
                            .to_owned(),
                    },
                    projection: binding.projection,
                },
            );
            self.held_tool_events.push(ProviderEvent::ToolCallStarted {
                call_id,
                tool_id: binding.tool_id,
            });
            return Ok(Vec::new());
        }
        if item_type == "message" {
            if item.get("role").and_then(Value::as_str) != Some("assistant") {
                return Err(ProviderError::Rejected);
            }
            self.message_output_indices
                .insert(item_id, required_u32(event, "output_index")?);
            return Ok(Vec::new());
        }
        if let Some(kind) = builtin_kind(&item_type) {
            if !self.allowed_builtin_kinds.contains(kind) {
                return Err(ProviderError::Rejected);
            }
            let call_id = item
                .get("call_id")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
                .ok_or(ProviderError::Rejected)?
                .to_owned();
            if self.seen_call_ids.len() >= MAXIMUM_RESPONSES_TOOL_CALLS
                || !valid_responses_reference(&call_id)
                || !self.seen_call_ids.insert(call_id.clone())
            {
                return Err(ProviderError::Rejected);
            }
            self.builtin_calls
                .insert(item_id, (call_id.clone(), kind.to_owned()));
            return Ok(vec![ProviderEvent::BuiltinToolStarted {
                call_id,
                kind: kind.to_owned(),
            }]);
        }
        Ok(Vec::new())
    }

    fn output_item_done(&mut self, event: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        let item = event.get("item").ok_or(ProviderError::Rejected)?;
        match item.get("type").and_then(Value::as_str) {
            Some("function_call") => {
                let item_id = required_string(item, "id")?;
                let arguments = required_string(item, "arguments")?;
                self.complete_function(&item_id, &arguments)
            }
            Some(item_type) if builtin_kind(item_type).is_some() => {
                self.complete_builtin_item(item)
            }
            _ => Ok(Vec::new()),
        }
    }

    fn complete_function(
        &mut self,
        item_id: &str,
        arguments: &str,
    ) -> Result<Vec<ProviderEvent>, ProviderError> {
        let state = self
            .function_calls
            .get(item_id)
            .ok_or(ProviderError::Rejected)?;
        if arguments.len() > MAXIMUM_RESPONSES_TOOL_ARGUMENT_BYTES
            || (!state.arguments.is_empty() && state.arguments != arguments)
        {
            return Err(ProviderError::Rejected);
        }
        let arguments: Value =
            serde_json::from_str(arguments).map_err(|_| ProviderError::Rejected)?;
        if !arguments.is_object() {
            return Err(ProviderError::Rejected);
        }
        let arguments = state
            .projection
            .as_ref()
            .map_or(Ok(arguments.clone()), |projection| {
                projection.normalize_arguments(&arguments)
            })?;
        if !self.completed_calls.insert(state.call_id.clone()) {
            return Ok(Vec::new());
        }
        self.held_tool_events
            .push(ProviderEvent::ToolCallCompleted {
                call_id: state.call_id.clone(),
                arguments,
            });
        Ok(Vec::new())
    }

    fn complete_builtin(&mut self, event: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        let item_id = event
            .get("item_id")
            .or_else(|| event.get("id"))
            .and_then(Value::as_str)
            .ok_or(ProviderError::Rejected)?;
        self.emit_builtin_completion(item_id)
    }

    fn complete_builtin_item(&mut self, item: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        let item_id = required_string(item, "id")?;
        self.emit_builtin_completion(&item_id)
    }

    fn emit_builtin_completion(
        &mut self,
        item_id: &str,
    ) -> Result<Vec<ProviderEvent>, ProviderError> {
        let (call_id, kind) = self
            .builtin_calls
            .get(item_id)
            .ok_or(ProviderError::Rejected)?;
        if !self.completed_calls.insert(call_id.clone()) {
            return Ok(Vec::new());
        }
        Ok(vec![ProviderEvent::BuiltinToolCompleted {
            call_id: call_id.clone(),
            result: json!({"kind": kind, "status": "completed"}),
        }])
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

fn required_u32(value: &Value, field: &str) -> Result<u32, ProviderError> {
    let value = required_u64(value, field)?;
    u32::try_from(value).map_err(|_| ProviderError::Rejected)
}

pub(super) fn normalize_openai_citation(
    annotation: &Value,
    output_item_id: &str,
    output_index: u32,
    content_index: u32,
    maximum_end: Option<u32>,
) -> Result<ProviderCitation, ProviderError> {
    let title = match annotation.get("title") {
        None | Some(Value::Null) => None,
        Some(Value::String(title)) => Some(title.clone()),
        _ => return Err(ProviderError::Rejected),
    };
    let start_index = required_u32(annotation, "start_index")?;
    let end_index = required_u32(annotation, "end_index")?;
    if maximum_end.is_some_and(|maximum| end_index > maximum) {
        return Err(ProviderError::Rejected);
    }
    ProviderCitation::new(
        required_string(annotation, "url")?,
        title,
        output_item_id.to_owned(),
        output_index,
        content_index,
        start_index,
        end_index,
    )
}

pub(super) fn optional_nested_u64(value: &Value, path: &[&str]) -> Result<u64, ProviderError> {
    let mut current = value;
    for segment in path {
        let object = current.as_object().ok_or(ProviderError::Rejected)?;
        let Some(next) = object.get(*segment) else {
            return Ok(0);
        };
        if next.is_null() {
            return Ok(0);
        }
        current = next;
    }
    current.as_u64().ok_or(ProviderError::Rejected)
}

pub(super) fn valid_responses_reference(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1_024
        && value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'"' | b'\\'))
}

fn valid_responses_event_type(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 200
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

pub(super) fn openai_stream_error(event: &Value) -> ProviderError {
    match event
        .pointer("/response/error/code")
        .or_else(|| event.pointer("/error/code"))
        .or_else(|| event.get("code"))
        .and_then(Value::as_str)
    {
        Some("rate_limit_exceeded" | "insufficient_quota") => ProviderError::RateLimited,
        _ => ProviderError::Rejected,
    }
}

fn builtin_kind(item_type: &str) -> Option<&'static str> {
    match item_type {
        "web_search_call" => Some("web_search"),
        "file_search_call" => Some("file_search"),
        "code_interpreter_call" => Some("code_interpreter"),
        "image_generation_call" => Some("image_generation"),
        _ => None,
    }
}

pub(super) fn model_builtin_kind(tool: &ModelBuiltinTool) -> &'static str {
    match tool {
        ModelBuiltinTool::WebSearch { .. } => "web_search",
        ModelBuiltinTool::FileSearch { .. } => "file_search",
        ModelBuiltinTool::CodeInterpreter => "code_interpreter",
        ModelBuiltinTool::ImageGeneration => "image_generation",
    }
}
