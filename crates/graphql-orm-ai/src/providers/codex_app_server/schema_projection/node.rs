use std::collections::BTreeSet;

use serde_json::Value;

use super::constraints::{
    optional_number, optional_u64, projected_codex_description, validate_codex_schema_description,
};
use super::nullable_union::project_codex_nullable_scalar_union;
use super::object::project_codex_object_node;
use crate::ProviderError;

pub(in super::super) fn project_codex_schema_node(
    schema: &Value,
    depth: usize,
) -> Result<Value, ProviderError> {
    if depth > 16 {
        return Err(ProviderError::Rejected);
    }
    let object = schema.as_object().ok_or(ProviderError::Rejected)?;
    if let Some(one_of) = object.get("oneOf") {
        return project_codex_one_of(object, one_of);
    }
    if let Some(any_of) = object.get("anyOf") {
        return project_codex_any_of(object, any_of, depth);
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
        "object" => return project_codex_object_node(object, description, depth),
        "array" => return project_codex_array_node(object, description, depth),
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

fn project_codex_one_of(
    object: &serde_json::Map<String, Value>,
    one_of: &Value,
) -> Result<Value, ProviderError> {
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
    Ok(Value::Object(projected))
}

fn project_codex_any_of(
    object: &serde_json::Map<String, Value>,
    any_of: &Value,
    depth: usize,
) -> Result<Value, ProviderError> {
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
    Ok(projected)
}

fn project_codex_array_node(
    object: &serde_json::Map<String, Value>,
    description: &str,
    depth: usize,
) -> Result<Value, ProviderError> {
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
    let mut constraint_notes = Vec::new();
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
    let projected_description = projected_codex_description(description, &constraint_notes)?;
    if !projected_description.is_empty() {
        projected.insert(
            "description".to_owned(),
            Value::String(projected_description),
        );
    }
    Ok(Value::Object(projected))
}
