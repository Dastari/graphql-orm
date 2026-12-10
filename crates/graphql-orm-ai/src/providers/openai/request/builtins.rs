//! Built-in tool wire projections and kind identifiers for the OpenAI
//! Responses API.

use serde_json::{Value, json};

use crate::{ModelBuiltinTool, ModelWebSearchDomainPolicy, ProviderError};

pub(super) fn openai_builtin(tool: &ModelBuiltinTool) -> Result<Value, ProviderError> {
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

pub(in crate::providers::openai) fn model_builtin_kind(tool: &ModelBuiltinTool) -> &'static str {
    match tool {
        ModelBuiltinTool::WebSearch { .. } => "web_search",
        ModelBuiltinTool::FileSearch { .. } => "file_search",
        ModelBuiltinTool::CodeInterpreter => "code_interpreter",
        ModelBuiltinTool::ImageGeneration => "image_generation",
    }
}
