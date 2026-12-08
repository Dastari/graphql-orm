//! Chat Completions request validation and JSON payload encoding.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::config::ChatCompletionsCapabilities;
use super::constants::MAXIMUM_SCHEMA_BYTES;
use crate::{
    ModelContinuation, ModelContinuationMode, ModelConversationMessage, ModelInputBlock,
    ModelRequest, ModelToolDefinition, ProviderError,
};

pub(super) fn request_body(
    capabilities: &ChatCompletionsCapabilities,
    request: &ModelRequest,
) -> Result<Value, ProviderError> {
    dispatch_body(
        capabilities,
        request,
        &crate::ModelDispatchReferences::withheld(),
    )
}

pub(super) fn dispatch_body(
    capabilities: &ChatCompletionsCapabilities,
    request: &ModelRequest,
    references: &crate::ModelDispatchReferences,
) -> Result<Value, ProviderError> {
    request.validate()?;
    if request.input.is_empty()
        || request.maximum_output_tokens.is_none()
        || request.tools.iter().any(|tool| !tool.strict)
    {
        return Err(ProviderError::InvalidRequest);
    }
    if !request.builtin_tools.is_empty()
        || request.reasoning_summary.maximum_bytes().is_some()
        || request.tools.iter().any(|tool| tool.defer_loading)
        || (!request.tools.is_empty() && !capabilities.custom_tools)
        || (request.output_schema.is_some() && !capabilities.structured_output)
        || request
            .input
            .iter()
            .any(|block| matches!(block, ModelInputBlock::Attachment { .. }))
    {
        return Err(ProviderError::Unsupported);
    }
    if request.continuation_mode == ModelContinuationMode::ProviderRetained
        && (request.continuation.is_some()
            || !request.tools.is_empty()
            || request
                .input
                .iter()
                .any(|block| matches!(block, ModelInputBlock::ToolResult { .. })))
    {
        return Err(ProviderError::Unsupported);
    }
    let definitions = request
        .tools
        .iter()
        .map(|tool| (tool.tool_id.as_str(), tool))
        .collect::<BTreeMap<_, _>>();
    let instructions = match &request.continuation {
        Some(ModelContinuation::StatelessConversation { instructions, .. }) => instructions,
        Some(ModelContinuation::ProviderResponse { .. }) => {
            return Err(ProviderError::Unsupported);
        }
        None => &request.instructions,
    };
    let mut messages = Vec::new();
    if !instructions.is_empty() {
        messages.push(json!({"role": "system", "content": instructions.join("\n\n")}));
    }
    match &request.continuation {
        None => messages.push(user_message(&request.input, references)?),
        Some(ModelContinuation::StatelessConversation {
            messages: history, ..
        }) => {
            for message in history {
                messages.push(conversation_message(message, &definitions, references)?);
            }
            let Some(ModelConversationMessage::Assistant { tool_calls, .. }) = history.last()
            else {
                return Err(ProviderError::InvalidRequest);
            };
            if tool_calls.len() != request.input.len() {
                return Err(ProviderError::InvalidRequest);
            }
            for (call, input) in tool_calls.iter().zip(&request.input) {
                let ModelInputBlock::ToolResult {
                    call_id,
                    tool_id,
                    output,
                } = input
                else {
                    return Err(ProviderError::InvalidRequest);
                };
                if call_id != &call.call_id || tool_id != &call.tool_id {
                    return Err(ProviderError::InvalidRequest);
                }
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": call_id,
                    "content": output.to_string()
                }));
            }
        }
        Some(ModelContinuation::ProviderResponse { .. }) => {
            return Err(ProviderError::Unsupported);
        }
    }
    let maximum_output_tokens = request.maximum_output_tokens.unwrap_or_default();
    let mut body = json!({
        "model": request.model,
        "messages": messages,
        "stream": true,
        "stream_options": {"include_usage": true},
        "max_tokens": maximum_output_tokens
    });
    if !request.tools.is_empty() {
        body["tools"] = Value::Array(request.tools.iter().map(tool_definition).collect());
        body["parallel_tool_calls"] = Value::Bool(capabilities.parallel_tool_calls);
    }
    if let Some(schema) = &request.output_schema {
        if !schema.is_object()
            || serde_json::to_vec(schema)
                .map_or(true, |encoded| encoded.len() > MAXIMUM_SCHEMA_BYTES)
        {
            return Err(ProviderError::InvalidRequest);
        }
        body["response_format"] = json!({
            "type": "json_schema",
            "json_schema": {"name": "response", "schema": schema, "strict": true}
        });
    }
    Ok(body)
}

fn tool_definition(tool: &ModelToolDefinition) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": tool.provider_name,
            "description": tool.description,
            "parameters": tool.parameters,
            "strict": tool.strict
        }
    })
}

fn text_content(
    input: &[ModelInputBlock],
    references: &crate::ModelDispatchReferences,
) -> Result<String, ProviderError> {
    input
        .iter()
        .map(|block| match block {
            ModelInputBlock::Text { text } => Ok(text.clone()),
            ModelInputBlock::Json { value } => Ok(references.wire_json(value).to_string()),
            ModelInputBlock::Attachment { .. } => Err(ProviderError::Unsupported),
            ModelInputBlock::ToolResult { .. } => Err(ProviderError::InvalidRequest),
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|parts| parts.join("\n\n"))
}

fn user_message(
    input: &[ModelInputBlock],
    references: &crate::ModelDispatchReferences,
) -> Result<Value, ProviderError> {
    Ok(json!({"role": "user", "content": text_content(input, references)?}))
}

fn conversation_message(
    message: &ModelConversationMessage,
    definitions: &BTreeMap<&str, &ModelToolDefinition>,
    references: &crate::ModelDispatchReferences,
) -> Result<Value, ProviderError> {
    match message {
        ModelConversationMessage::User { content } => user_message(content, references),
        ModelConversationMessage::Assistant {
            content,
            tool_calls,
        } => {
            let mut message = json!({"role": "assistant", "content": content});
            if !tool_calls.is_empty() {
                let calls = tool_calls
                    .iter()
                    .map(|call| {
                        let definition = definitions
                            .get(call.tool_id.as_str())
                            .ok_or(ProviderError::InvalidRequest)?;
                        if definition.provider_name != call.provider_name
                            || definition.fingerprint != call.tool_fingerprint
                        {
                            return Err(ProviderError::InvalidRequest);
                        }
                        Ok(json!({
                            "id": call.call_id,
                            "type": "function",
                            "function": {
                                "name": call.provider_name,
                                "arguments": call.arguments.to_string()
                            }
                        }))
                    })
                    .collect::<Result<Vec<_>, ProviderError>>()?;
                message["tool_calls"] = Value::Array(calls);
            }
            Ok(message)
        }
        ModelConversationMessage::Tool {
            call_id,
            tool_id,
            provider_name,
            output,
        } => {
            let definition = definitions
                .get(tool_id.as_str())
                .ok_or(ProviderError::InvalidRequest)?;
            if definition.provider_name != *provider_name {
                return Err(ProviderError::InvalidRequest);
            }
            Ok(json!({
                "role": "tool",
                "tool_call_id": call_id,
                "content": output.to_string()
            }))
        }
    }
}
