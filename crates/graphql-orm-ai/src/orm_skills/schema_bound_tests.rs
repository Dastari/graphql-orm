use serde_json::json;

use super::validation::{validate_published_schema, validate_schema};
use crate::AiError;
use crate::skills::{MAXIMUM_PUBLISHED_SCHEMA_DEPTH, MAXIMUM_PUBLISHED_SCHEMA_PATTERN_BYTES};

fn nested(depth: usize) -> serde_json::Value {
    (0..depth).fold(
        json!({"type": "string"}),
        |inner, _| json!({"type": "object", "properties": {"child": inner}}),
    )
}

#[test]
fn published_schemas_bound_nesting_and_pattern_length() {
    let accepted = json!({
        "type": "object",
        "properties": {"code": {"type": "string", "pattern": "^[a-z]{1,8}$"}},
        "patternProperties": {"^x-": {"type": "string"}}
    });
    assert!(validate_published_schema(&accepted, "skill input").is_ok());
    assert!(validate_published_schema(&nested(8), "skill input").is_ok());

    let long = "a".repeat(MAXIMUM_PUBLISHED_SCHEMA_PATTERN_BYTES + 1);
    for rejected in [
        nested(MAXIMUM_PUBLISHED_SCHEMA_DEPTH),
        json!({"type": "string", "pattern": long}),
        json!({"type": "object", "patternProperties": {long.clone(): {"type": "string"}}}),
        json!({"allOf": [{"properties": {"deep": {"pattern": long}}}]}),
    ] {
        assert!(matches!(
            validate_published_schema(&rejected, "skill input"),
            Err(AiError::InvalidInput(_))
        ));
        // A version stored before the bounds existed is still readable.
        assert!(validate_schema(&rejected, "stored skill input").is_ok());
    }
}
