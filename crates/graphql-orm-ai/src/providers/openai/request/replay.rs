//! Stateless conversation replay mapping into OpenAI Responses input items.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::{ModelInputBlock, ProviderError};

/// Appends one stateless conversation message as Responses input items.
///
/// Assistant tool calls and tool results must match the exact reviewed
/// definitions offered in this request. Hidden reasoning is never replayed.
pub(super) fn stateless_input_items(
    message: &crate::ModelConversationMessage,
    definitions: &BTreeMap<&str, &crate::ModelToolDefinition>,
    references: &crate::ModelDispatchReferences,
    input: &mut Vec<Value>,
) -> Result<(), ProviderError> {
    match message {
        crate::ModelConversationMessage::User { content } => {
            let content = content
                .iter()
                .map(|block| match block {
                    ModelInputBlock::Text { text } => {
                        Ok(json!({"type": "input_text", "text": text}))
                    }
                    ModelInputBlock::Json { value } => Ok(json!({
                        "type": "input_text",
                        "text": references.wire_json(value).to_string()
                    })),
                    ModelInputBlock::Attachment { .. } | ModelInputBlock::ToolResult { .. } => {
                        Err(ProviderError::InvalidRequest)
                    }
                })
                .collect::<Result<Vec<_>, _>>()?;
            input.push(json!({"role": "user", "content": content}));
        }
        crate::ModelConversationMessage::Assistant {
            content,
            tool_calls,
        } => {
            if !content.is_empty() {
                input.push(json!({
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": content}]
                }));
            }
            for call in tool_calls {
                let definition = definitions
                    .get(call.tool_id.as_str())
                    .ok_or(ProviderError::InvalidRequest)?;
                if definition.provider_name != call.provider_name
                    || definition.fingerprint != call.tool_fingerprint
                {
                    return Err(ProviderError::InvalidRequest);
                }
                input.push(json!({
                    "type": "function_call",
                    "call_id": call.call_id,
                    "name": call.provider_name,
                    "arguments": call.arguments.to_string()
                }));
            }
        }
        crate::ModelConversationMessage::Tool {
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
            input.push(json!({
                "type": "function_call_output",
                "call_id": call_id,
                "output": output.to_string()
            }));
        }
    }
    Ok(())
}
