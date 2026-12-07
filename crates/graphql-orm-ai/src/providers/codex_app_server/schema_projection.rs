use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::constants::valid_identifier;
use crate::provider::ModelToolOffer;
use crate::{ModelToolDefinition, ProviderError};

pub(super) struct ProjectedCodexDynamicTools {
    pub(super) protocol_values: Vec<Value>,
    pub(super) definitions: BTreeMap<String, ModelToolOffer>,
    pub(super) fingerprints: BTreeMap<String, String>,
}

pub(super) fn project_codex_dynamic_tools(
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

pub(super) fn projected_closed_object_required(
    object: &serde_json::Map<String, Value>,
    properties: &serde_json::Map<String, Value>,
) -> Result<Vec<Value>, ProviderError> {
    let required = match object.get("required") {
        None => Vec::new(),
        Some(Value::Array(values)) => values.clone(),
        Some(_) => return Err(ProviderError::Rejected),
    };
    let mut required_names = BTreeSet::new();
    for value in &required {
        let name = value.as_str().ok_or(ProviderError::Rejected)?;
        if !properties.contains_key(name) || !required_names.insert(name.to_owned()) {
            return Err(ProviderError::Rejected);
        }
    }
    Ok(required)
}

pub(super) fn project_codex_argument_schema(schema: &Value) -> Result<Value, ProviderError> {
    let object = schema.as_object().ok_or(ProviderError::Rejected)?;
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "$schema" | "type" | "properties" | "required" | "additionalProperties"
        )
    }) || object
        .get("$schema")
        .is_some_and(|value| value.as_str() != Some("https://json-schema.org/draft/2020-12/schema"))
        || object.get("type").and_then(Value::as_str) != Some("object")
        || object.get("additionalProperties").and_then(Value::as_bool) != Some(false)
    {
        return Err(ProviderError::Rejected);
    }
    let properties = object
        .get("properties")
        .and_then(Value::as_object)
        .ok_or(ProviderError::Rejected)?;
    if properties.len() > 128 {
        return Err(ProviderError::Rejected);
    }
    let mut projected_properties = serde_json::Map::new();
    for (name, property) in properties {
        if !valid_identifier(name) {
            return Err(ProviderError::Rejected);
        }
        projected_properties.insert(name.clone(), project_codex_schema_node(property, 0)?);
    }
    let required = projected_closed_object_required(object, properties)?;
    Ok(json!({
        "type": "object",
        "properties": projected_properties,
        "required": required,
        "additionalProperties": false,
    }))
}

pub(super) fn project_codex_schema_node(
    schema: &Value,
    depth: usize,
) -> Result<Value, ProviderError> {
    if depth > 16 {
        return Err(ProviderError::Rejected);
    }
    let object = schema.as_object().ok_or(ProviderError::Rejected)?;
    if let Some(one_of) = object.get("oneOf") {
        if object
            .keys()
            .any(|key| !matches!(key.as_str(), "oneOf" | "description"))
        {
            return Err(ProviderError::Rejected);
        }
        let alternatives = one_of.as_array().ok_or(ProviderError::Rejected)?;
        if alternatives.is_empty() || alternatives.len() > 512 {
            return Err(ProviderError::Rejected);
        }
        let mut values = Vec::with_capacity(alternatives.len());
        let mut unique = BTreeSet::new();
        for alternative in alternatives {
            let alternative = alternative.as_object().ok_or(ProviderError::Rejected)?;
            if alternative
                .keys()
                .any(|key| !matches!(key.as_str(), "const" | "description"))
            {
                return Err(ProviderError::Rejected);
            }
            if let Some(description) = alternative.get("description") {
                validate_codex_schema_description(
                    description.as_str().ok_or(ProviderError::Rejected)?,
                )?;
            }
            let value = alternative
                .get("const")
                .and_then(Value::as_str)
                .ok_or(ProviderError::Rejected)?;
            if value.is_empty() || value.len() > 512 || !unique.insert(value) {
                return Err(ProviderError::Rejected);
            }
            values.push(Value::String(value.to_owned()));
        }
        let description = object
            .get("description")
            .map(|value| value.as_str().ok_or(ProviderError::Rejected))
            .transpose()?
            .unwrap_or_default();
        validate_codex_schema_description(description)?;
        let mut projected = serde_json::Map::from_iter([
            ("type".to_owned(), Value::String("string".to_owned())),
            ("enum".to_owned(), Value::Array(values)),
        ]);
        if !description.is_empty() {
            projected.insert(
                "description".to_owned(),
                Value::String(description.to_owned()),
            );
        }
        return Ok(Value::Object(projected));
    }
    if let Some(any_of) = object.get("anyOf") {
        if object
            .keys()
            .any(|key| !matches!(key.as_str(), "anyOf" | "description"))
        {
            return Err(ProviderError::Rejected);
        }
        let alternatives = any_of.as_array().ok_or(ProviderError::Rejected)?;
        let [value, null] = alternatives.as_slice() else {
            return Err(ProviderError::Rejected);
        };
        let (value, null) = if null.get("type").and_then(Value::as_str) == Some("null") {
            (value, null)
        } else if value.get("type").and_then(Value::as_str) == Some("null") {
            (null, value)
        } else {
            return Err(ProviderError::Rejected);
        };
        if null.as_object().is_none_or(|object| object.len() != 1) {
            return Err(ProviderError::Rejected);
        }
        let mut projected = project_codex_schema_node(value, depth + 1)?;
        if let Some(description) = object.get("description") {
            let description = description.as_str().ok_or(ProviderError::Rejected)?;
            validate_codex_schema_description(description)?;
            projected
                .as_object_mut()
                .ok_or(ProviderError::Rejected)?
                .insert(
                    "description".to_owned(),
                    Value::String(description.to_owned()),
                );
        }
        return Ok(projected);
    }
    if object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "type"
                | "description"
                | "enum"
                | "minLength"
                | "maxLength"
                | "minimum"
                | "maximum"
                | "properties"
                | "required"
                | "additionalProperties"
                | "items"
                | "minItems"
                | "maxItems"
                | "uniqueItems"
        )
    }) {
        return Err(ProviderError::Rejected);
    }
    if let Some(schema_types) = object.get("type").and_then(Value::as_array) {
        return project_codex_nullable_scalar_union(object, schema_types);
    }
    let schema_type = object
        .get("type")
        .and_then(Value::as_str)
        .ok_or(ProviderError::Rejected)?;
    if !matches!(
        schema_type,
        "string" | "integer" | "number" | "boolean" | "object" | "array"
    ) {
        return Err(ProviderError::Rejected);
    }
    let description = object
        .get("description")
        .map(|value| value.as_str().ok_or(ProviderError::Rejected))
        .transpose()?
        .unwrap_or_default();
    validate_codex_schema_description(description)?;
    let mut constraint_notes = Vec::new();
    match schema_type {
        "string" => {
            let minimum = optional_u64(object, "minLength")?;
            let maximum = optional_u64(object, "maxLength")?;
            if minimum
                .zip(maximum)
                .is_some_and(|(minimum, maximum)| minimum > maximum)
            {
                return Err(ProviderError::Rejected);
            }
            if let Some(minimum) = minimum {
                constraint_notes.push(format!("minimum length {minimum}"));
            }
            if let Some(maximum) = maximum {
                constraint_notes.push(format!("maximum length {maximum}"));
            }
        }
        "integer" | "number" => {
            let minimum = optional_number(object, "minimum")?;
            let maximum = optional_number(object, "maximum")?;
            if minimum
                .zip(maximum)
                .is_some_and(|(minimum, maximum)| minimum > maximum)
            {
                return Err(ProviderError::Rejected);
            }
            if let Some(minimum) = minimum {
                constraint_notes.push(format!("minimum {minimum}"));
            }
            if let Some(maximum) = maximum {
                constraint_notes.push(format!("maximum {maximum}"));
            }
        }
        "boolean" => {
            if object.contains_key("minLength")
                || object.contains_key("maxLength")
                || object.contains_key("minimum")
                || object.contains_key("maximum")
            {
                return Err(ProviderError::Rejected);
            }
        }
        "object" => {
            if object.contains_key("enum")
                || object.contains_key("minLength")
                || object.contains_key("maxLength")
                || object.contains_key("minimum")
                || object.contains_key("maximum")
                || object.contains_key("items")
                || object.contains_key("minItems")
                || object.contains_key("maxItems")
                || object.contains_key("uniqueItems")
                || object.get("additionalProperties").and_then(Value::as_bool) != Some(false)
            {
                return Err(ProviderError::Rejected);
            }
            let properties = object
                .get("properties")
                .and_then(Value::as_object)
                .ok_or(ProviderError::Rejected)?;
            if properties.len() > 128 {
                return Err(ProviderError::Rejected);
            }
            let mut projected_properties = serde_json::Map::new();
            for (name, property) in properties {
                if !valid_identifier(name) {
                    return Err(ProviderError::Rejected);
                }
                projected_properties.insert(
                    name.clone(),
                    project_codex_schema_node(property, depth + 1)?,
                );
            }
            let required = projected_closed_object_required(object, properties)?;
            let mut projected = serde_json::Map::from_iter([
                ("type".to_owned(), Value::String("object".to_owned())),
                ("properties".to_owned(), Value::Object(projected_properties)),
                ("required".to_owned(), Value::Array(required)),
                ("additionalProperties".to_owned(), Value::Bool(false)),
            ]);
            if !description.is_empty() {
                projected.insert(
                    "description".to_owned(),
                    Value::String(description.to_owned()),
                );
            }
            return Ok(Value::Object(projected));
        }
        "array" => {
            if object.contains_key("enum")
                || object.contains_key("minLength")
                || object.contains_key("maxLength")
                || object.contains_key("minimum")
                || object.contains_key("maximum")
                || object.contains_key("properties")
                || object.contains_key("required")
                || object.contains_key("additionalProperties")
            {
                return Err(ProviderError::Rejected);
            }
            let items = object.get("items").ok_or(ProviderError::Rejected)?;
            let minimum = optional_u64(object, "minItems")?;
            let maximum = optional_u64(object, "maxItems")?;
            if minimum
                .zip(maximum)
                .is_some_and(|(minimum, maximum)| minimum > maximum)
            {
                return Err(ProviderError::Rejected);
            }
            if object
                .get("uniqueItems")
                .is_some_and(|value| value.as_bool().is_none())
            {
                return Err(ProviderError::Rejected);
            }
            if let Some(minimum) = minimum {
                constraint_notes.push(format!("minimum items {minimum}"));
            }
            if let Some(maximum) = maximum {
                constraint_notes.push(format!("maximum items {maximum}"));
            }
            let mut projected = serde_json::Map::from_iter([
                ("type".to_owned(), Value::String("array".to_owned())),
                (
                    "items".to_owned(),
                    project_codex_schema_node(items, depth + 1)?,
                ),
            ]);
            if object.get("uniqueItems").and_then(Value::as_bool) == Some(true) {
                projected.insert("uniqueItems".to_owned(), Value::Bool(true));
            }
            let projected_description =
                projected_codex_description(description, &constraint_notes)?;
            if !projected_description.is_empty() {
                projected.insert(
                    "description".to_owned(),
                    Value::String(projected_description),
                );
            }
            return Ok(Value::Object(projected));
        }
        _ => unreachable!("schema type was closed above"),
    }
    let mut projected = serde_json::Map::new();
    projected.insert("type".to_owned(), Value::String(schema_type.to_owned()));
    if let Some(values) = object.get("enum") {
        let values = values.as_array().ok_or(ProviderError::Rejected)?;
        if schema_type != "string"
            || values.is_empty()
            || values.len() > 100
            || values.iter().any(|value| {
                value
                    .as_str()
                    .is_none_or(|value| value.is_empty() || value.len() > 200)
            })
        {
            return Err(ProviderError::Rejected);
        }
        projected.insert("enum".to_owned(), Value::Array(values.clone()));
    }
    let projected_description = projected_codex_description(description, &constraint_notes)?;
    if !projected_description.is_empty() {
        projected.insert(
            "description".to_owned(),
            Value::String(projected_description),
        );
    }
    Ok(Value::Object(projected))
}

pub(super) fn project_codex_nullable_scalar_union(
    object: &serde_json::Map<String, Value>,
    schema_types: &[Value],
) -> Result<Value, ProviderError> {
    if !(2..=5).contains(&schema_types.len())
        || object.keys().any(|key| {
            matches!(
                key.as_str(),
                "properties"
                    | "required"
                    | "additionalProperties"
                    | "items"
                    | "minItems"
                    | "maxItems"
                    | "uniqueItems"
            )
        })
    {
        return Err(ProviderError::Rejected);
    }
    let mut unique_types = BTreeSet::new();
    for schema_type in schema_types {
        let schema_type = schema_type.as_str().ok_or(ProviderError::Rejected)?;
        if !matches!(
            schema_type,
            "string" | "integer" | "number" | "boolean" | "null"
        ) || !unique_types.insert(schema_type)
        {
            return Err(ProviderError::Rejected);
        }
    }
    if !unique_types.contains("null") || unique_types.len() < 2 {
        return Err(ProviderError::Rejected);
    }

    let description = object
        .get("description")
        .map(|value| value.as_str().ok_or(ProviderError::Rejected))
        .transpose()?
        .unwrap_or_default();
    validate_codex_schema_description(description)?;

    let mut constraint_notes = Vec::new();
    let minimum_length = optional_u64(object, "minLength")?;
    let maximum_length = optional_u64(object, "maxLength")?;
    if (minimum_length.is_some() || maximum_length.is_some()) && !unique_types.contains("string") {
        return Err(ProviderError::Rejected);
    }
    if minimum_length
        .zip(maximum_length)
        .is_some_and(|(minimum, maximum)| minimum > maximum)
    {
        return Err(ProviderError::Rejected);
    }
    if let Some(minimum) = minimum_length {
        constraint_notes.push(format!("minimum length {minimum}"));
    }
    if let Some(maximum) = maximum_length {
        constraint_notes.push(format!("maximum length {maximum}"));
    }

    let minimum = optional_number(object, "minimum")?;
    let maximum = optional_number(object, "maximum")?;
    if (minimum.is_some() || maximum.is_some())
        && !unique_types.contains("integer")
        && !unique_types.contains("number")
    {
        return Err(ProviderError::Rejected);
    }
    if minimum
        .zip(maximum)
        .is_some_and(|(minimum, maximum)| minimum > maximum)
    {
        return Err(ProviderError::Rejected);
    }
    if let Some(minimum) = minimum {
        constraint_notes.push(format!("minimum {minimum}"));
    }
    if let Some(maximum) = maximum {
        constraint_notes.push(format!("maximum {maximum}"));
    }

    let mut projected =
        serde_json::Map::from_iter([("type".to_owned(), Value::Array(schema_types.to_vec()))]);
    if let Some(values) = object.get("enum") {
        let values = values.as_array().ok_or(ProviderError::Rejected)?;
        if values.is_empty()
            || values.len() > 100
            || values.iter().any(|value| {
                !codex_scalar_union_accepts(value, &unique_types)
                    || value
                        .as_str()
                        .is_some_and(|value| value.is_empty() || value.len() > 200)
            })
        {
            return Err(ProviderError::Rejected);
        }
        projected.insert("enum".to_owned(), Value::Array(values.clone()));
    }
    let projected_description = projected_codex_description(description, &constraint_notes)?;
    if !projected_description.is_empty() {
        projected.insert(
            "description".to_owned(),
            Value::String(projected_description),
        );
    }
    Ok(Value::Object(projected))
}

pub(super) fn codex_scalar_union_accepts(value: &Value, schema_types: &BTreeSet<&str>) -> bool {
    match value {
        Value::Null => schema_types.contains("null"),
        Value::Bool(_) => schema_types.contains("boolean"),
        Value::String(_) => schema_types.contains("string"),
        Value::Number(number) => {
            schema_types.contains("number")
                || (schema_types.contains("integer")
                    && (number.as_i64().is_some() || number.as_u64().is_some()))
        }
        Value::Array(_) | Value::Object(_) => false,
    }
}

pub(super) fn validate_codex_schema_description(description: &str) -> Result<(), ProviderError> {
    if description.len() > 2_000
        || description
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err(ProviderError::Rejected);
    }
    Ok(())
}

pub(super) fn projected_codex_description(
    description: &str,
    constraint_notes: &[String],
) -> Result<String, ProviderError> {
    let mut projected = description.to_owned();
    if !constraint_notes.is_empty() {
        if !projected.is_empty() {
            projected.push(' ');
        }
        projected.push_str("Accepted value constraints: ");
        projected.push_str(&constraint_notes.join(", "));
        projected.push('.');
    }
    if projected.len() > 4_096 {
        return Err(ProviderError::Rejected);
    }
    Ok(projected)
}

pub(super) fn optional_u64(
    object: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<u64>, ProviderError> {
    object
        .get(key)
        .map(|value| value.as_u64().ok_or(ProviderError::Rejected))
        .transpose()
}

pub(super) fn optional_number(
    object: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<f64>, ProviderError> {
    object
        .get(key)
        .map(|value| {
            value
                .as_f64()
                .filter(|value| value.is_finite())
                .ok_or(ProviderError::Rejected)
        })
        .transpose()
}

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

pub(super) fn canonical_json_value(value: Value) -> Value {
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
