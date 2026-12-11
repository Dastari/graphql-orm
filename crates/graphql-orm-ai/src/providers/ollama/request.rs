//! Ollama `/api/chat` request-body encoding and stateless conversation mapping.

use std::collections::BTreeMap;

use base64::Engine;
use serde_json::{Value, json};

use super::provider::OllamaProvider;
use crate::{
    AiProviderAttachmentRequest, ModelContinuation, ModelContinuationMode,
    ModelConversationMessage, ModelInputBlock, ModelRequest, ProviderError, ProviderRequestContext,
};

const MAXIMUM_SCHEMA_BYTES: usize = 1024 * 1024;

impl OllamaProvider {
    #[cfg(test)]
    pub(super) fn request_body(
        &self,
        request: &ModelRequest,
        context: &ProviderRequestContext,
    ) -> Result<Value, ProviderError> {
        self.dispatch_body(
            request,
            context,
            &crate::ModelDispatchReferences::withheld(),
        )
    }

    pub(super) fn dispatch_body(
        &self,
        request: &ModelRequest,
        context: &ProviderRequestContext,
        references: &crate::ModelDispatchReferences,
    ) -> Result<Value, ProviderError> {
        request.validate()?;
        if request.input.is_empty() || !request.builtin_tools.is_empty() {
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
        let mut messages = Vec::new();
        let instructions = match &request.continuation {
            Some(ModelContinuation::StatelessConversation { instructions, .. }) => instructions,
            Some(ModelContinuation::ProviderResponse { .. }) => {
                return Err(ProviderError::Unsupported);
            }
            None => &request.instructions,
        };
        if !instructions.is_empty() {
            messages.push(json!({
                "role": "system",
                "content": instructions.join("\n\n")
            }));
        }

        match &request.continuation {
            None => messages.push(user_message(&request.input, context, references)?),
            Some(ModelContinuation::StatelessConversation {
                messages: history, ..
            }) => {
                for message in history {
                    messages.push(conversation_message(message, &definitions, references)?);
                }
                let calls = match history.last() {
                    Some(ModelConversationMessage::Assistant { tool_calls, .. }) => tool_calls,
                    _ => return Err(ProviderError::InvalidRequest),
                };
                if calls.len() != request.input.len() {
                    return Err(ProviderError::InvalidRequest);
                }
                for (call, input) in calls.iter().zip(&request.input) {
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
                        "tool_name": call.provider_name,
                        "content": output.to_string()
                    }));
                }
            }
            Some(ModelContinuation::ProviderResponse { .. }) => {
                return Err(ProviderError::Unsupported);
            }
        }

        let mut body = json!({
            "model": request.model,
            "messages": messages,
            "stream": true,
            "think": false,
            "keep_alive": format!("{}s", self.config.keep_alive.as_secs())
        });
        if !request.tools.is_empty() {
            body["tools"] = Value::Array(
                request
                    .tools
                    .iter()
                    .map(|tool| {
                        json!({
                            "type": "function",
                            "function": {
                                "name": tool.provider_name,
                                "description": tool.description,
                                "parameters": tool.parameters
                            }
                        })
                    })
                    .collect(),
            );
        }
        if let Some(schema) = &request.output_schema {
            if !schema.is_object()
                || serde_json::to_vec(schema)
                    .map_or(true, |encoded| encoded.len() > MAXIMUM_SCHEMA_BYTES)
            {
                return Err(ProviderError::InvalidRequest);
            }
            body["format"] = schema.clone();
        }
        if let Some(maximum_output_tokens) = request.maximum_output_tokens {
            let maximum_output_tokens = i64::try_from(maximum_output_tokens)
                .ok()
                .filter(|value| *value > 0 && *value <= i64::from(i32::MAX))
                .ok_or(ProviderError::InvalidRequest)?;
            body["options"] = json!({"num_predict": maximum_output_tokens});
        }
        Ok(body)
    }
}

fn user_message(
    input: &[ModelInputBlock],
    context: &ProviderRequestContext,
    references: &crate::ModelDispatchReferences,
) -> Result<Value, ProviderError> {
    let mut content = Vec::new();
    let mut images = Vec::new();
    for block in input {
        match block {
            ModelInputBlock::Text { text } => content.push(text.clone()),
            ModelInputBlock::Json { value } => {
                content.push(references.wire_json(value).to_string());
            }
            ModelInputBlock::Attachment { mime, .. } => {
                if !matches!(mime.as_str(), "image/png" | "image/jpeg" | "image/webp") {
                    return Err(ProviderError::Unsupported);
                }
                let attachment_request = AiProviderAttachmentRequest::try_from(block)
                    .map_err(|_| ProviderError::InvalidRequest)?;
                let attachment = context.resolved_attachment(&attachment_request)?;
                images.push(base64::engine::general_purpose::STANDARD.encode(attachment.bytes()));
            }
            ModelInputBlock::ToolResult { .. } => return Err(ProviderError::InvalidRequest),
        }
    }
    let mut message = json!({
        "role": "user",
        "content": content.join("\n\n")
    });
    if !images.is_empty() {
        message["images"] = Value::Array(images.into_iter().map(Value::String).collect());
    }
    Ok(message)
}

fn conversation_message(
    message: &ModelConversationMessage,
    definitions: &BTreeMap<&str, &crate::ModelToolDefinition>,
    references: &crate::ModelDispatchReferences,
) -> Result<Value, ProviderError> {
    match message {
        ModelConversationMessage::User { content } => {
            let content = content
                .iter()
                .map(|block| match block {
                    ModelInputBlock::Text { text } => Ok(text.clone()),
                    ModelInputBlock::Json { value } => Ok(references.wire_json(value).to_string()),
                    ModelInputBlock::Attachment { .. } | ModelInputBlock::ToolResult { .. } => {
                        Err(ProviderError::InvalidRequest)
                    }
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(json!({"role": "user", "content": content.join("\n\n")}))
        }
        ModelConversationMessage::Assistant {
            content,
            tool_calls,
        } => {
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
                        "type": "function",
                        "function": {
                            "name": call.provider_name,
                            "arguments": call.arguments
                        }
                    }))
                })
                .collect::<Result<Vec<_>, ProviderError>>()?;
            Ok(json!({
                "role": "assistant",
                "content": content,
                "tool_calls": calls
            }))
        }
        ModelConversationMessage::Tool {
            tool_id,
            provider_name,
            output,
            ..
        } => {
            let definition = definitions
                .get(tool_id.as_str())
                .ok_or(ProviderError::InvalidRequest)?;
            if definition.provider_name != *provider_name {
                return Err(ProviderError::InvalidRequest);
            }
            Ok(json!({
                "role": "tool",
                "tool_name": provider_name,
                "content": output.to_string()
            }))
        }
    }
}
