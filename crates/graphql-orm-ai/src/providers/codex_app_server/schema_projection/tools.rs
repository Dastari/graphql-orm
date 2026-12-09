use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::fingerprint::codex_schema_projection_fingerprint;
use super::object::project_codex_argument_schema;
use crate::provider::ModelToolOffer;
use crate::{ModelToolDefinition, ProviderError};

pub(in super::super) struct ProjectedCodexDynamicTools {
    pub(in super::super) protocol_values: Vec<Value>,
    pub(in super::super) definitions: BTreeMap<String, ModelToolOffer>,
    pub(in super::super) fingerprints: BTreeMap<String, String>,
}

pub(in super::super) fn project_codex_dynamic_tools(
    tools: &[ModelToolDefinition],
) -> Result<ProjectedCodexDynamicTools, ProviderError> {
    let mut protocol_values = Vec::with_capacity(tools.len());
    let mut definitions = BTreeMap::new();
    let mut fingerprints = BTreeMap::new();
    for tool in tools {
        tool.validate()?;
        if !tool.strict
            || definitions
                .insert(
                    tool.provider_name.clone(),
                    ModelToolOffer::new(tool.clone()),
                )
                .is_some()
        {
            return Err(ProviderError::Rejected);
        }
        // The wire projection can omit constraints. Keep local admission
        // bound to the complete definition accepted for this tool.
        let projected_schema = project_codex_argument_schema(&tool.parameters)?;
        let fingerprint = codex_schema_projection_fingerprint(tool, &projected_schema)?;
        fingerprints.insert(tool.provider_name.clone(), fingerprint);
        protocol_values.push(json!({
            "type": "function",
            "name": tool.provider_name,
            "description": tool.description,
            "inputSchema": projected_schema,
            "deferLoading": false,
        }));
    }
    Ok(ProjectedCodexDynamicTools {
        protocol_values,
        definitions,
        fingerprints,
    })
}
