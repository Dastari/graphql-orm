//! Anthropic Messages API request-body mapping, stateless conversation replay,
//! and strict custom tool projection.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::constants::MAXIMUM_REQUEST_BYTES;
use super::provider::AnthropicProvider;
use crate::{
    ModelContinuation, ModelContinuationMode, ModelConversationMessage, ModelInputBlock,
    ModelRequest, ProviderError,
};

impl AnthropicProvider {
    #[cfg(test)]
    pub(super) fn request_body(&self, request: &ModelRequest) -> Result<Value, ProviderError> {
        self.dispatch_body(request, &crate::ModelDispatchReferences::withheld())
    }

    pub(super) fn dispatch_body(
        &self,
        request: &ModelRequest,
        references: &crate::ModelDispatchReferences,
    ) -> Result<Value, ProviderError> {
        request.validate()?;
        if request.input.is_empty()
            || !request.builtin_tools.is_empty()
            || request.tools.iter().any(|tool| !tool.strict)
            || request
                .input
                .iter()
                .any(|block| matches!(block, ModelInputBlock::Attachment { .. }))
            || request.maximum_output_tokens.is_none()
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
        let (instructions, messages) = match &request.continuation {
            None => (
                request.instructions.as_slice(),
                vec![anthropic_user_message(&request.input, references)?],
            ),
            Some(ModelContinuation::StatelessConversation {
                instructions,
                messages,
            }) => {
                let mut mapped = anthropic_history(messages, &definitions, references)?;
                mapped.push(anthropic_current_tool_results(
                    messages,
                    &request.input,
                    &definitions,
                )?);
                (instructions.as_slice(), mapped)
            }
            Some(ModelContinuation::ProviderResponse { .. }) => {
                return Err(ProviderError::Unsupported);
            }
        };
        if messages.is_empty() {
            return Err(ProviderError::InvalidRequest);
        }

        let mut body = json!({
            "model": request.model,
            "max_tokens": request.maximum_output_tokens,
            "messages": messages,
            "stream": true
        });
        if !instructions.is_empty() {
            body["system"] = Value::String(instructions.join("\n\n"));
        }
        if !request.tools.is_empty() {
            body["tools"] = Value::Array(
                request
                    .tools
                    .iter()
                    .map(|tool| {
                        json!({
                            "name": tool.provider_name,
                            "description": tool.description,
                            "input_schema": tool.parameters,
                            "strict": tool.strict
                        })
                    })
                    .collect(),
            );
            body["tool_choice"] = json!({"type": "auto"});
        }
        if let Some(schema) = &request.output_schema {
            body["output_config"] = json!({
                "format": {
                    "type": "json_schema",
                    "schema": schema
                }
            });
        }
        if serde_json::to_vec(&body).map_or(true, |encoded| encoded.len() > MAXIMUM_REQUEST_BYTES) {
            return Err(ProviderError::InvalidRequest);
        }
        Ok(body)
    }
}

fn anthropic_user_message(
    input: &[ModelInputBlock],
    references: &crate::ModelDispatchReferences,
) -> Result<Value, ProviderError> {
    let content = input
        .iter()
        .map(|block| match block {
            ModelInputBlock::Text { text } => Ok(json!({"type": "text", "text": text})),
            ModelInputBlock::Json { value } => {
                Ok(json!({"type": "text", "text": references.wire_json(value).to_string()}))
            }
            ModelInputBlock::Attachment { .. } | ModelInputBlock::ToolResult { .. } => {
                Err(ProviderError::InvalidRequest)
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    if content.is_empty() {
        return Err(ProviderError::InvalidRequest);
    }
    Ok(json!({"role": "user", "content": content}))
}

fn anthropic_history(
    history: &[ModelConversationMessage],
    definitions: &BTreeMap<&str, &crate::ModelToolDefinition>,
    references: &crate::ModelDispatchReferences,
) -> Result<Vec<Value>, ProviderError> {
    let mut messages = Vec::new();
    let mut index = 0;
    while index < history.len() {
        match &history[index] {
            ModelConversationMessage::User { content } => {
                messages.push(anthropic_user_message(content, references)?);
                index += 1;
            }
            ModelConversationMessage::Assistant {
                content,
                tool_calls,
            } => {
                let mut blocks =
                    Vec::with_capacity(tool_calls.len() + usize::from(!content.is_empty()));
                if !content.is_empty() {
                    blocks.push(json!({"type": "text", "text": content}));
                }
                for call in tool_calls {
                    let definition = exact_definition(call, definitions)?;
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": call.call_id,
                        "name": definition.provider_name,
                        "input": call.arguments
                    }));
                }
                messages.push(json!({"role": "assistant", "content": blocks}));
                index += 1;
            }
            ModelConversationMessage::Tool { .. } => {
                let mut blocks = Vec::new();
                while let Some(ModelConversationMessage::Tool {
                    call_id,
                    tool_id,
                    provider_name,
                    output,
                }) = history.get(index)
                {
                    let definition = definitions
                        .get(tool_id.as_str())
                        .ok_or(ProviderError::InvalidRequest)?;
                    if definition.provider_name != *provider_name {
                        return Err(ProviderError::InvalidRequest);
                    }
                    blocks.push(json!({
                        "type": "tool_result",
                        "tool_use_id": call_id,
                        "content": output.to_string()
                    }));
                    index += 1;
                }
                if blocks.is_empty() {
                    return Err(ProviderError::InvalidRequest);
                }
                messages.push(json!({"role": "user", "content": blocks}));
            }
        }
    }
    Ok(messages)
}

fn anthropic_current_tool_results(
    history: &[ModelConversationMessage],
    input: &[ModelInputBlock],
    definitions: &BTreeMap<&str, &crate::ModelToolDefinition>,
) -> Result<Value, ProviderError> {
    let calls = match history.last() {
        Some(ModelConversationMessage::Assistant { tool_calls, .. }) => tool_calls,
        _ => return Err(ProviderError::InvalidRequest),
    };
    if calls.len() != input.len() {
        return Err(ProviderError::InvalidRequest);
    }
    let content = calls
        .iter()
        .zip(input)
        .map(|(call, block)| {
            exact_definition(call, definitions)?;
            let ModelInputBlock::ToolResult {
                call_id,
                tool_id,
                output,
            } = block
            else {
                return Err(ProviderError::InvalidRequest);
            };
            if call_id != &call.call_id || tool_id != &call.tool_id {
                return Err(ProviderError::InvalidRequest);
            }
            Ok(json!({
                "type": "tool_result",
                "tool_use_id": call_id,
                "content": output.to_string()
            }))
        })
        .collect::<Result<Vec<_>, ProviderError>>()?;
    Ok(json!({"role": "user", "content": content}))
}

fn exact_definition<'a>(
    call: &crate::ModelConversationToolCall,
    definitions: &'a BTreeMap<&str, &crate::ModelToolDefinition>,
) -> Result<&'a crate::ModelToolDefinition, ProviderError> {
    let definition = definitions
        .get(call.tool_id.as_str())
        .copied()
        .ok_or(ProviderError::InvalidRequest)?;
    if definition.provider_name != call.provider_name
        || definition.fingerprint != call.tool_fingerprint
    {
        return Err(ProviderError::InvalidRequest);
    }
    Ok(definition)
}
