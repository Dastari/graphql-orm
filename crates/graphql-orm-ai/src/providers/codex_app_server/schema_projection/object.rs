use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::super::constants::valid_identifier;
use super::node::project_codex_schema_node;
use crate::ProviderError;

fn projected_closed_object_required(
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

pub(super) fn project_codex_object_node(
    object: &serde_json::Map<String, Value>,
    description: &str,
    depth: usize,
) -> Result<Value, ProviderError> {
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
    Ok(Value::Object(projected))
}
