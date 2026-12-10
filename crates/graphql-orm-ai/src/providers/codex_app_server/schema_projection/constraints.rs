use serde_json::Value;

use crate::ProviderError;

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
