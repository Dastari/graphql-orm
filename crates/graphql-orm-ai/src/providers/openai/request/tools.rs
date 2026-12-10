//! Function tool schema projection, deferred tool search, and built-in tool
//! collection for the OpenAI Responses API.

use serde_json::{Value, json};

use super::super::config::ResponsesFlavor;
use super::super::provider::OpenAiProvider;
use super::builtins::openai_builtin;
use crate::{ModelRequest, OpenAiStrictToolProjection, ProviderError};

impl OpenAiProvider {
    pub(super) fn project_tools(
        &self,
        request: &ModelRequest,
    ) -> Result<Vec<Value>, ProviderError> {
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
        Ok(tools)
    }
}
