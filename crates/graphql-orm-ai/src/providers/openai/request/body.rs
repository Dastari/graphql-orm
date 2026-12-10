//! Top-level OpenAI Responses API request validation and payload assembly.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::super::config::ResponsesFlavor;
use super::super::provider::OpenAiProvider;
use super::input::{EncodedRequestInput, encode_request_input};
use super::replay::stateless_input_items;
use crate::{
    ModelContinuation, ModelInputBlock, ModelReasoningSummaryRequest, ModelRequest, ProviderError,
    ProviderRequestContext,
};

impl OpenAiProvider {
    pub(in crate::providers::openai) fn request_body(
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

    pub(in crate::providers::openai) fn dispatch_body(
        &self,
        request: &ModelRequest,
        context: &ProviderRequestContext,
        references: &crate::ModelDispatchReferences,
    ) -> Result<Value, ProviderError> {
        let stateless = self.validate_dispatch_preconditions(request)?;
        let EncodedRequestInput {
            content,
            tool_outputs,
        } = encode_request_input(&request.input, context, references)?;
        let tools = self.project_tools(request)?;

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

    fn validate_dispatch_preconditions(
        &self,
        request: &ModelRequest,
    ) -> Result<bool, ProviderError> {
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
        Ok(stateless)
    }
}
