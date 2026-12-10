/// Deepest nesting accepted in a newly published skill schema.
pub(crate) const MAXIMUM_PUBLISHED_SCHEMA_DEPTH: usize = 32;
/// Longest regular expression accepted in a newly published skill schema.
pub(crate) const MAXIMUM_PUBLISHED_SCHEMA_PATTERN_BYTES: usize = 256;

pub(crate) fn schema_exceeds_publication_bounds(value: &serde_json::Value) -> bool {
    !published_schema_within_bounds(value, 0)
}

fn published_schema_within_bounds(value: &serde_json::Value, depth: usize) -> bool {
    if depth > MAXIMUM_PUBLISHED_SCHEMA_DEPTH {
        return false;
    }
    match value {
        serde_json::Value::Object(object) => object.iter().all(|(key, nested)| {
            let pattern_within_bounds = match (key.as_str(), nested) {
                ("pattern", serde_json::Value::String(pattern)) => {
                    pattern.len() <= MAXIMUM_PUBLISHED_SCHEMA_PATTERN_BYTES
                }
                ("patternProperties", serde_json::Value::Object(patterns)) => patterns
                    .keys()
                    .all(|pattern| pattern.len() <= MAXIMUM_PUBLISHED_SCHEMA_PATTERN_BYTES),
                _ => true,
            };
            pattern_within_bounds && published_schema_within_bounds(nested, depth + 1)
        }),
        serde_json::Value::Array(values) => values
            .iter()
            .all(|nested| published_schema_within_bounds(nested, depth + 1)),
        _ => true,
    }
}
