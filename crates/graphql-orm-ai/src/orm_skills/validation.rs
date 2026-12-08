use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;
use sha2::{Digest, Sha256};

use super::types::{
    MAXIMUM_INSTRUCTION_BYTES, MAXIMUM_LOGICAL_TYPES, MAXIMUM_SCHEMA_BYTES,
    MAXIMUM_TOOL_FINGERPRINTS, SkillChecksumContent, StoredUiIntentBinding,
};
use crate::{AiError, AiScope, AiSkillUiIntentBindingInput, AiUiIntentTypeId};

pub(super) fn validate_scope(scope: &AiScope) -> Result<(), AiError> {
    crate::domain::validate_ai_scope(scope, "invalid AI skill scope")
}

pub(super) fn validate_safe_text(
    value: &str,
    maximum_bytes: usize,
    allow_newlines: bool,
    field: &str,
) -> Result<(), AiError> {
    if value.is_empty()
        || value.len() > maximum_bytes
        || value.chars().any(|character| {
            character.is_control() && !(allow_newlines && matches!(character, '\n' | '\r' | '\t'))
        })
    {
        return Err(AiError::InvalidInput(format!("invalid {field}")));
    }
    Ok(())
}

pub(super) fn validate_version_label(value: &str) -> Result<(), AiError> {
    if value.is_empty()
        || value.len() > 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    {
        return Err(AiError::InvalidInput(
            "invalid skill version label".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn validate_instruction_text(value: &str) -> Result<(), AiError> {
    if value.trim().is_empty() || value.len() > MAXIMUM_INSTRUCTION_BYTES || value.contains('\0') {
        return Err(AiError::InvalidInput(
            "invalid skill instruction text".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn normalized_fingerprints(values: Vec<String>) -> Result<Vec<String>, AiError> {
    if values.len() > MAXIMUM_TOOL_FINGERPRINTS
        || values.iter().any(|value| {
            value.len() != 64
                || !value
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
    {
        return Err(AiError::InvalidInput(
            "invalid skill tool fingerprint list".to_owned(),
        ));
    }
    let original_len = values.len();
    let set = values.into_iter().collect::<BTreeSet<_>>();
    if set.len() != original_len {
        return Err(AiError::InvalidInput(
            "invalid skill tool fingerprint list".to_owned(),
        ));
    }
    Ok(set.into_iter().collect())
}

pub(super) fn normalized_logical_types(
    values: Vec<String>,
    field: &str,
) -> Result<Vec<String>, AiError> {
    if values.len() > MAXIMUM_LOGICAL_TYPES
        || values.iter().any(|value| {
            value.is_empty()
                || value.len() > 200
                || !value.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || matches!(byte, b'.' | b'-' | b'_')
                })
        })
    {
        return Err(AiError::InvalidInput(format!("invalid skill {field} list")));
    }
    let original_len = values.len();
    let values = values.into_iter().collect::<BTreeSet<_>>();
    if values.len() != original_len {
        return Err(AiError::InvalidInput(format!("invalid skill {field} list")));
    }
    Ok(values.into_iter().collect())
}

pub(super) fn normalized_ui_intent_bindings(
    values: Vec<AiSkillUiIntentBindingInput>,
) -> Result<Vec<StoredUiIntentBinding>, AiError> {
    normalized_stored_ui_intent_bindings(
        values
            .into_iter()
            .map(|binding| StoredUiIntentBinding {
                intent_type: binding.intent_type,
                descriptor_fingerprint: binding.descriptor_fingerprint,
            })
            .collect(),
    )
}

pub(super) fn normalized_stored_ui_intent_bindings(
    values: Vec<StoredUiIntentBinding>,
) -> Result<Vec<StoredUiIntentBinding>, AiError> {
    if values.len() > MAXIMUM_LOGICAL_TYPES {
        return Err(AiError::InvalidInput(
            "invalid skill UI intent binding list".to_owned(),
        ));
    }
    let original_len = values.len();
    let mut bindings = BTreeMap::new();
    for binding in values {
        AiUiIntentTypeId::parse(binding.intent_type.clone()).map_err(|_| {
            AiError::InvalidInput("invalid skill UI intent binding list".to_owned())
        })?;
        if binding.descriptor_fingerprint.len() != 64
            || !binding
                .descriptor_fingerprint
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            || bindings
                .insert(binding.intent_type.clone(), binding)
                .is_some()
        {
            return Err(AiError::InvalidInput(
                "invalid skill UI intent binding list".to_owned(),
            ));
        }
    }
    if bindings.len() != original_len {
        return Err(AiError::InvalidInput(
            "invalid skill UI intent binding list".to_owned(),
        ));
    }
    Ok(bindings.into_values().collect())
}

/// Validates a schema a principal is publishing.
///
/// A published schema is user-authored and is compiled again on every later
/// read, so beyond the size cap it must stay shallow and may not carry a long
/// regular expression. Stored versions are read with [`validate_schema`]
/// alone, so a version published before these bounds existed still loads.
pub(super) fn validate_published_schema(
    value: &serde_json::Value,
    field: &str,
) -> Result<(), AiError> {
    if crate::skills::schema_exceeds_publication_bounds(value) {
        return Err(AiError::InvalidInput(format!("invalid {field} schema")));
    }
    validate_schema(value, field)
}

pub(super) fn validate_schema(value: &serde_json::Value, field: &str) -> Result<(), AiError> {
    let encoded = serde_json::to_vec(value)
        .map_err(|_| AiError::InvalidInput(format!("invalid {field} schema")))?;
    if encoded.len() > MAXIMUM_SCHEMA_BYTES || jsonschema::validator_for(value).is_err() {
        return Err(AiError::InvalidInput(format!("invalid {field} schema")));
    }
    Ok(())
}

pub(super) fn validate_budget(
    steps: i64,
    duration_seconds: i64,
    output_tokens: i64,
    cost_microunits: Option<i64>,
) -> Result<(), AiError> {
    if !(1..=10_000).contains(&steps)
        || !(1..=604_800).contains(&duration_seconds)
        || !(1..=100_000_000).contains(&output_tokens)
        || cost_microunits.is_some_and(|value| !(0..=1_000_000_000_000_000).contains(&value))
    {
        return Err(AiError::InvalidInput(
            "invalid skill budget ceilings".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn skill_checksum(content: SkillChecksumContent<'_>) -> Result<String, AiError> {
    let value = json!({
        "format": "graphql-orm-ai-skill-v1",
        "version": content.version,
        "instructions": content.instructions,
        "allowed_tools": content.allowed_tools,
        "data_policy": content.data_policy,
        "activation_rule": content.activation_rule,
        "schemas": content.schemas,
        "budgets": content.budgets,
        "provenance": content.provenance,
    });
    let encoded =
        serde_json::to_vec(&canonical_json(&value)).map_err(|_| AiError::PersistenceFailed)?;
    Ok(hex::encode(Sha256::digest(encoded)))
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
                .collect::<std::collections::BTreeMap<_, _>>()
                .into_iter()
                .collect(),
        ),
        value => value.clone(),
    }
}
