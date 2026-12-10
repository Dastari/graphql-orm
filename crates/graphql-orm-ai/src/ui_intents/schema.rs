use std::collections::BTreeMap;

use serde_json::json;
use sha2::{Digest, Sha256};

use super::descriptor::AiUiIntentTypeDescriptor;
use crate::AiError;

const JSON_SCHEMA_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";
const MAXIMUM_INTENT_SCHEMA_BYTES: usize = 1024 * 1024;
pub(super) const MAXIMUM_DISPLAY_METADATA_BYTES: usize = 64 * 1024;

pub(super) fn validate_schema_version(value: &str) -> Result<(), AiError> {
    if value.is_empty()
        || value.len() > 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    {
        return Err(AiError::InvalidConfiguration(
            "UI intent schema version is invalid".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn validate_schema(schema: &serde_json::Value) -> Result<(), AiError> {
    if schema.get("$schema").and_then(serde_json::Value::as_str) != Some(JSON_SCHEMA_2020_12)
        || serialized_len(schema)? > MAXIMUM_INTENT_SCHEMA_BYTES
        || jsonschema::validator_for(schema).is_err()
    {
        return Err(AiError::InvalidConfiguration(
            "UI intent schemas must be bounded valid JSON Schema 2020-12".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn descriptor_fingerprint(
    descriptor: &AiUiIntentTypeDescriptor,
) -> Result<String, AiError> {
    let value = json!({
        "format": "graphql-orm-ai-ui-intent-v1",
        "type": descriptor.id.as_str(),
        "schema_version": descriptor.schema_version,
        "schema": descriptor.schema,
        "maximum_payload_bytes": descriptor.maximum_payload_bytes,
    });
    let bytes = serde_json::to_vec(&canonical_json(&value)).map_err(|_| {
        AiError::InvalidConfiguration("UI intent descriptor is not serializable".to_owned())
    })?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

pub(super) fn serialized_len(value: &serde_json::Value) -> Result<usize, AiError> {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .map_err(|_| AiError::InvalidConfiguration("UI intent JSON is invalid".to_owned()))
}

fn canonical_json(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Array(values) => {
            serde_json::Value::Array(values.iter().map(canonical_json).collect())
        }
        serde_json::Value::Object(values) => serde_json::Value::Object(
            values
                .iter()
                .map(|(key, value)| (key.clone(), canonical_json(value)))
                .collect::<BTreeMap<_, _>>()
                .into_iter()
                .collect(),
        ),
        value => value.clone(),
    }
}
