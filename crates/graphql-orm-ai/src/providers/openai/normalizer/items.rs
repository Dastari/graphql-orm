//! Output item, function-call argument accumulation, and built-in tool
//! normalization for [`OpenAiEventNormalizer`].

use serde_json::{Value, json};

use super::super::constants::{
    MAXIMUM_RESPONSES_TOOL_ARGUMENT_BYTES, MAXIMUM_RESPONSES_TOOL_CALLS,
};
use super::helpers::{required_string, required_u32, valid_responses_reference};
use super::types::{FunctionCallState, OpenAiEventNormalizer};
use crate::{ProviderError, ProviderEvent};

impl OpenAiEventNormalizer {
    pub(super) fn output_item_added(
        &mut self,
        event: &Value,
    ) -> Result<Vec<ProviderEvent>, ProviderError> {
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

    pub(super) fn function_call_arguments_delta(
        &mut self,
        event: &Value,
    ) -> Result<Vec<ProviderEvent>, ProviderError> {
        let item_id = required_string(event, "item_id")?;
        let state = self
            .function_calls
            .get_mut(&item_id)
            .ok_or(ProviderError::Rejected)?;
        let delta = required_string(event, "delta")?;
        if state.arguments.len().saturating_add(delta.len()) > MAXIMUM_RESPONSES_TOOL_ARGUMENT_BYTES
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

    pub(super) fn output_item_done(
        &mut self,
        event: &Value,
    ) -> Result<Vec<ProviderEvent>, ProviderError> {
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

    pub(super) fn complete_function(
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

    pub(super) fn complete_builtin(
        &mut self,
        event: &Value,
    ) -> Result<Vec<ProviderEvent>, ProviderError> {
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

fn builtin_kind(item_type: &str) -> Option<&'static str> {
    match item_type {
        "web_search_call" => Some("web_search"),
        "file_search_call" => Some("file_search"),
        "code_interpreter_call" => Some("code_interpreter"),
        "image_generation_call" => Some("image_generation"),
        _ => None,
    }
}
