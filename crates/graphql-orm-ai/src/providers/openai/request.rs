//! Responses request-header and request-body construction.

use std::collections::BTreeMap;

use base64::Engine;
use reqwest::header::{HeaderMap, HeaderName};
use serde_json::{Value, json};

use super::config::ResponsesFlavor;
use super::provider::OpenAiProvider;
use super::transport::insert_optional_header;
use crate::{
    AiProviderAttachmentRequest, ModelBuiltinTool, ModelContinuation, ModelInputBlock,
    ModelReasoningSummaryRequest, ModelRequest, ModelWebSearchDomainPolicy,
    OpenAiStrictToolProjection, ProviderError, ProviderRequestContext,
};

impl OpenAiProvider {
    pub(super) fn request_headers(&self) -> Result<HeaderMap, ProviderError> {
        let mut headers = HeaderMap::new();
        if self.flavor != ResponsesFlavor::OpenAi {
            return Ok(headers);
        }
        insert_optional_header(
            &mut headers,
            HeaderName::from_static("openai-organization"),
            self.config.organization.as_deref(),
        )?;
        insert_optional_header(
            &mut headers,
            HeaderName::from_static("openai-project"),
            self.config.project.as_deref(),
        )?;
        Ok(headers)
    }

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
        self.capabilities
            .validate_reasoning_effort(&request.model, request.reasoning_effort)?;
        // Stateless replay is available only where the declared capability
        // admits it: never with stored responses, on xAI, or for a compatible
        // profile without custom tools.
        let stateless = request.continuation_mode == crate::ModelContinuationMode::StatelessReplay;
        if stateless && !self.capabilities.stateless_continuation {
            return Err(ProviderError::Unsupported);
        }
        if request.reasoning_summary.maximum_bytes().is_some()
            && !self.capabilities.visible_reasoning_summaries
        {
            return Err(ProviderError::Unsupported);
        }
        if request.input.is_empty()
            || (self.flavor != ResponsesFlavor::OpenAi
                && (request.maximum_output_tokens.is_none()
                    || !request.builtin_tools.is_empty()
                    || request.tools.iter().any(|tool| !tool.strict)
                    || request
                        .input
                        .iter()
                        .any(|block| matches!(block, ModelInputBlock::Attachment { .. }))))
        {
            return Err(ProviderError::InvalidRequest);
        }
        if self.flavor == ResponsesFlavor::Compatible
            && ((!request.tools.is_empty() && !self.capabilities.custom_tools)
                || (request.output_schema.is_some() && !self.capabilities.structured_output))
        {
            return Err(ProviderError::Unsupported);
        }
        let mut content = Vec::with_capacity(request.input.len());
        let mut tool_outputs = Vec::new();
        let mut direct_input_bytes = 0_u64;
        for block in &request.input {
            match block {
                ModelInputBlock::Text { text } => {
                    content.push(json!({"type": "input_text", "text": text}));
                }
                ModelInputBlock::Json { value } => {
                    content.push(json!({
                        "type": "input_text",
                        "text": references.wire_json(value).to_string()
                    }));
                }
                ModelInputBlock::Attachment { mime, .. } => {
                    let attachment_request = AiProviderAttachmentRequest::try_from(block)
                        .map_err(|_| ProviderError::InvalidRequest)?;
                    let attachment = context.resolved_attachment(&attachment_request)?;
                    let is_supported_image = matches!(
                        mime.as_str(),
                        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
                    );
                    if mime.starts_with("image/") && !is_supported_image {
                        return Err(ProviderError::Unsupported);
                    }
                    if !mime.starts_with("image/")
                        && attachment_request.byte_count() >= 50 * 1024 * 1024
                    {
                        return Err(ProviderError::Unsupported);
                    }
                    direct_input_bytes = direct_input_bytes
                        .checked_add(attachment_request.byte_count())
                        .ok_or(ProviderError::InvalidRequest)?;
                    if direct_input_bytes > 50 * 1024 * 1024 {
                        return Err(ProviderError::Unsupported);
                    }
                    let encoded =
                        base64::engine::general_purpose::STANDARD.encode(attachment.bytes());
                    let data_url = format!("data:{mime};base64,{encoded}");
                    if is_supported_image {
                        content.push(json!({
                            "type": "input_image",
                            "image_url": data_url,
                            "detail": "auto"
                        }));
                    } else {
                        content.push(json!({
                            "type": "input_file",
                            "filename": attachment.safe_filename(),
                            "file_data": data_url
                        }));
                    }
                }
                ModelInputBlock::ToolResult {
                    call_id, output, ..
                } => {
                    tool_outputs.push(json!({
                        "type": "function_call_output",
                        "call_id": call_id,
                        "output": output.to_string()
                    }));
                }
            }
        }

        if request.tools.iter().any(|tool| tool.defer_loading)
            && (self.flavor != ResponsesFlavor::OpenAi
                || !self
                    .config
                    .native_tool_search_models
                    .contains(&request.model))
        {
            return Err(ProviderError::Unsupported);
        }
        let mut tools = Vec::with_capacity(request.tools.len() + request.builtin_tools.len() + 1);
        for tool in &request.tools {
            let parameters = if self.flavor == ResponsesFlavor::OpenAi && tool.strict {
                OpenAiStrictToolProjection::compile(&tool.parameters)?
                    .provider_schema()
                    .clone()
            } else {
                tool.parameters.clone()
            };
            let mut definition = json!({
                "type": "function",
                "name": tool.provider_name,
                "description": tool.description,
                "parameters": parameters
            });
            if self.flavor != ResponsesFlavor::XAi {
                definition["strict"] = Value::Bool(tool.strict);
            }
            if self.flavor == ResponsesFlavor::OpenAi && tool.defer_loading {
                definition["defer_loading"] = Value::Bool(true);
            } else if tool.defer_loading {
                return Err(ProviderError::Unsupported);
            }
            tools.push(definition);
        }
        if self.flavor == ResponsesFlavor::OpenAi
            && request.tools.iter().any(|tool| tool.defer_loading)
        {
            tools.push(json!({"type": "tool_search"}));
        }
        for builtin in &request.builtin_tools {
            tools.push(openai_builtin(builtin)?);
        }

        let mut input = Vec::with_capacity(usize::from(!content.is_empty()) + tool_outputs.len());
        let mut instructions = &request.instructions;
        if let Some(ModelContinuation::StatelessConversation {
            instructions: replayed,
            messages,
        }) = &request.continuation
        {
            if !stateless {
                return Err(ProviderError::InvalidRequest);
            }
            let definitions = request
                .tools
                .iter()
                .map(|tool| (tool.tool_id.as_str(), tool))
                .collect::<BTreeMap<_, _>>();
            for message in messages {
                stateless_input_items(message, &definitions, references, &mut input)?;
            }
            instructions = replayed;
        }
        if !content.is_empty() {
            input.push(json!({"role": "user", "content": content}));
        }
        input.extend(tool_outputs);
        let mut body = json!({
            "model": request.model,
            "input": input,
            "stream": true,
            "store": self.config.store_responses,
            "tools": tools,
            "parallel_tool_calls": self.capabilities.parallel_tool_calls
        });
        if let Some(ModelContinuation::ProviderResponse { response_id }) = &request.continuation {
            if !self.config.store_responses || stateless {
                return Err(ProviderError::Unsupported);
            }
            body["previous_response_id"] = Value::String(response_id.clone());
        }
        if !instructions.is_empty() {
            body["instructions"] = Value::String(instructions.join("\n\n"));
        }
        if let Some(maximum_output_tokens) = request.maximum_output_tokens {
            body["max_output_tokens"] = Value::from(maximum_output_tokens);
        }
        if let Some(maximum_builtin_tool_calls) = request.maximum_builtin_tool_calls {
            body["max_tool_calls"] = Value::from(maximum_builtin_tool_calls);
        }
        let mut reasoning = serde_json::Map::new();
        if let Some(effort) = request.reasoning_effort.wire_value() {
            reasoning.insert("effort".to_owned(), Value::String(effort.to_owned()));
        }
        if matches!(
            request.reasoning_summary,
            ModelReasoningSummaryRequest::Auto { .. }
        ) {
            reasoning.insert("summary".to_owned(), Value::String("auto".to_owned()));
        }
        if !reasoning.is_empty() {
            body["reasoning"] = Value::Object(reasoning);
        }
        if let Some(schema) = &request.output_schema {
            body["text"] = json!({
                "format": {
                    "type": "json_schema",
                    "name": "graphql_orm_ai_response",
                    "strict": true,
                    "schema": schema
                }
            });
        }
        Ok(body)
    }
}

/// Appends one stateless conversation message as Responses input items.
///
/// Assistant tool calls and tool results must match the exact reviewed
/// definitions offered in this request. Hidden reasoning is never replayed.
fn stateless_input_items(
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

fn openai_builtin(tool: &ModelBuiltinTool) -> Result<Value, ProviderError> {
    match tool {
        ModelBuiltinTool::WebSearch { domains } => match domains {
            ModelWebSearchDomainPolicy::PublicWeb => Ok(json!({"type": "web_search"})),
            ModelWebSearchDomainPolicy::AllowedDomains { domains } => Ok(json!({
                "type": "web_search",
                "filters": {"allowed_domains": domains}
            })),
            ModelWebSearchDomainPolicy::BlockedDomains { domains } => Ok(json!({
                "type": "web_search",
                "filters": {"blocked_domains": domains}
            })),
        },
        ModelBuiltinTool::FileSearch {
            store_ids,
            maximum_results,
        } => {
            if store_ids.is_empty()
                || store_ids.len() > 20
                || store_ids.iter().any(|id| id.is_empty() || id.len() > 200)
                || maximum_results.is_some_and(|value| value == 0 || value > 50)
            {
                return Err(ProviderError::InvalidRequest);
            }
            let mut value = json!({
                "type": "file_search",
                "vector_store_ids": store_ids
            });
            if let Some(maximum_results) = maximum_results {
                value["max_num_results"] = Value::from(*maximum_results);
            }
            Ok(value)
        }
        ModelBuiltinTool::CodeInterpreter => Ok(json!({
            "type": "code_interpreter",
            "container": {"type": "auto"}
        })),
        ModelBuiltinTool::ImageGeneration => Ok(json!({"type": "image_generation"})),
    }
}
