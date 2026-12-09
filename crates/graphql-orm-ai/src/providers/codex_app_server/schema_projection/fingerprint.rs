use std::collections::BTreeMap;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{ModelToolDefinition, ProviderError};

pub(super) fn codex_schema_projection_fingerprint(
    tool: &ModelToolDefinition,
    projected_schema: &Value,
) -> Result<String, ProviderError> {
    let canonical = canonical_json_value(json!({
        "format": "graphql-orm-ai/codex-dynamic-tool-schema-projection/v1",
        "descriptorFingerprint": tool.fingerprint,
        "canonicalSchema": tool.parameters,
        "projectedSchema": projected_schema,
    }));
    let encoded = serde_json::to_vec(&canonical).map_err(|_| ProviderError::Rejected)?;
    Ok(hex::encode(Sha256::digest(encoded)))
}

fn canonical_json_value(value: Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .into_iter()
                .map(|(key, value)| (key, canonical_json_value(value)))
                .collect::<BTreeMap<_, _>>()
                .into_iter()
                .collect(),
        ),
        Value::Array(values) => {
            Value::Array(values.into_iter().map(canonical_json_value).collect())
        }
        value => value,
    }
}
