//! External integration tests for [`AiDisclosureSchema`] encapsulation,
//! canonical serde round-trips, and tamper-refusal invariants.

use graphql_orm_ai_tool_profiles::{
    AiDisclosureRule, AiDisclosureSchema, AiDisclosureShape, AiError, DataClassification,
};
use serde_json::{Value, json};

fn sample_schema() -> AiDisclosureSchema {
    let public_rule = AiDisclosureRule::exportable(DataClassification::Public);
    let restricted_rule = AiDisclosureRule::never_export(DataClassification::Restricted);
    let root = AiDisclosureShape::object(
        public_rule,
        [
            ("id".to_owned(), AiDisclosureShape::scalar(public_rule)),
            (
                "secretNote".to_owned(),
                AiDisclosureShape::scalar(restricted_rule),
            ),
        ],
    );
    AiDisclosureSchema::new("records-v1", root).expect("sample disclosure schema must validate")
}

#[test]
fn disclosure_schema_serde_roundtrip_and_verified_parts_succeed() {
    let schema = sample_schema();
    assert_eq!(schema.version(), "records-v1");
    assert_eq!(schema.fingerprint().len(), 64);
    assert!(
        schema
            .fingerprint()
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
        "fingerprint must be 64 lowercase hex characters"
    );

    let encoded = serde_json::to_string(&schema).expect("disclosure schema must serialize");
    let decoded: AiDisclosureSchema =
        serde_json::from_str(&encoded).expect("untampered disclosure schema must deserialize");
    assert_eq!(decoded, schema);

    let rebuilt = AiDisclosureSchema::from_verified_parts(
        schema.version(),
        schema.root().clone(),
        schema.fingerprint(),
    )
    .expect("from_verified_parts must accept matching canonical fingerprint");
    assert_eq!(rebuilt, schema);
}

#[test]
fn disclosure_schema_refuses_tampered_fingerprint_version_or_shape() {
    let schema = sample_schema();
    let base: Value = serde_json::to_value(&schema).expect("serialize to value");

    // 1. Tampered fingerprint must be refused on Deserialize.
    let mut bad_fingerprint = base.clone();
    bad_fingerprint["fingerprint"] = json!("0".repeat(64));
    assert!(
        serde_json::from_value::<AiDisclosureSchema>(bad_fingerprint).is_err(),
        "Deserialize must refuse a tampered fingerprint"
    );

    // 2. Tampered version with the original fingerprint must be refused.
    let mut bad_version = base.clone();
    bad_version["version"] = json!("records-v2");
    assert!(
        serde_json::from_value::<AiDisclosureSchema>(bad_version).is_err(),
        "Deserialize must refuse a tampered version with stale fingerprint"
    );

    // 3. Tampered root shape (widening a forbidden field to exportable) with
    // the original fingerprint must be refused.
    let mut widened_root = base;
    widened_root["root"] = serde_json::to_value(AiDisclosureShape::scalar(
        AiDisclosureRule::exportable(DataClassification::Public),
    ))
    .expect("serialize widened root");
    assert!(
        serde_json::from_value::<AiDisclosureSchema>(widened_root).is_err(),
        "Deserialize must refuse a tampered root shape with stale fingerprint"
    );

    // 4. `from_verified_parts` must refuse mismatched fingerprints.
    assert!(matches!(
        AiDisclosureSchema::from_verified_parts(
            schema.version(),
            schema.root().clone(),
            "f".repeat(64),
        ),
        Err(AiError::InvalidConfiguration(_))
    ));

    // 5. `new` must refuse blank versions.
    assert!(matches!(
        AiDisclosureSchema::new("   ", schema.root().clone()),
        Err(AiError::InvalidConfiguration(_))
    ));
}
