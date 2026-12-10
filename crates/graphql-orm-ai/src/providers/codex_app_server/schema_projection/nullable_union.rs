use std::collections::BTreeSet;

use serde_json::Value;

use super::constraints::{
    optional_number, optional_u64, projected_codex_description, validate_codex_schema_description,
};
use crate::ProviderError;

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

fn codex_scalar_union_accepts(value: &Value, schema_types: &BTreeSet<&str>) -> bool {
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
