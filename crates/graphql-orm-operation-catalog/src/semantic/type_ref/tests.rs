use super::*;
use crate::{
    GraphqlOperationKind,
    semantic::{GraphqlSemanticOperationDescriptor, GraphqlSemanticTypeKind},
};

const NAMED: &str = r#"{"shape":"named","name":"String","kind":"scalar","nullable":false}"#;

fn nested_json(depth: usize) -> String {
    format!(
        "{}{NAMED}{}",
        r#"{"shape":"list","nullable":true,"item":"#.repeat(depth),
        "}".repeat(depth)
    )
}

#[test]
fn type_ref_rejects_ten_thousand_lists_with_json_depth_limit_disabled() {
    let positional = format!(
        "{}{NAMED}{}",
        r#"["list",true,null,"#.repeat(10_000),
        "]".repeat(10_000)
    );
    for json in [nested_json(10_000), positional] {
        let mut decoder = serde_json::Deserializer::from_str(&json);
        decoder.disable_recursion_limit();
        let error = GraphqlSemanticTypeRef::deserialize(&mut decoder).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("semantic type nesting is invalid")
        );
    }
}

#[test]
fn type_ref_decode_preserves_positional_input() {
    let positional = r#"["list",true,null,["named","String","scalar",false]]"#;
    let decoded: GraphqlSemanticTypeRef = serde_json::from_str(positional).unwrap();
    assert_eq!(serde_json::to_string(&decoded).unwrap(), nested_json(1));
    let extra_field = r#"["named","String","scalar",false,1]"#;
    assert!(serde_json::from_str::<GraphqlSemanticTypeRef>(extra_field).is_err());
}

#[test]
fn type_ref_decode_enforces_catalogue_depth_boundary() {
    let input = nested_json(16);
    let value: GraphqlSemanticTypeRef = serde_json::from_str(&input).unwrap();
    assert_eq!(serde_json::to_string(&value).unwrap(), input);
    assert!(serde_json::from_str::<GraphqlSemanticTypeRef>(&nested_json(17)).is_err());
}

#[test]
fn type_ref_preserves_wire_bytes_and_fingerprint() {
    let expected = format!(
        r#"{{"shape":"list","nullable":true,"maximum_items":32,"item":{{"shape":"list","nullable":false,"item":{NAMED}}}}}"#
    );
    let value = GraphqlSemanticTypeRef::list(
        true,
        Some(32),
        GraphqlSemanticTypeRef::list(
            false,
            None,
            GraphqlSemanticTypeRef::named("String", GraphqlSemanticTypeKind::Scalar, false),
        ),
    );
    assert_eq!(serde_json::to_string(&value).unwrap(), expected);
    assert_eq!(
        serde_json::from_str::<GraphqlSemanticTypeRef>(&expected).unwrap(),
        value
    );
    let operation = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Query,
        "labels",
        "Public labels.",
        Vec::new(),
        value,
        false,
    )
    .unwrap();
    assert_eq!(
        operation.fingerprint,
        "8b6526afbc5a0d92670303b7377f16d67fd2dd593cf2f74a49bb9781a75f4caa",
    );
}

#[test]
fn type_ref_decode_preserves_map_field_rules() {
    let reordered =
        format!(r#"{{"item":{NAMED},"maximum_items":null,"nullable":true,"shape":"list"}}"#);
    let expected = nested_json(1);
    for value in [
        serde_json::from_str::<GraphqlSemanticTypeRef>(&reordered).unwrap(),
        serde_json::from_value(serde_json::from_str(&reordered).unwrap()).unwrap(),
    ] {
        assert_eq!(serde_json::to_string(&value).unwrap(), expected);
    }

    for fields in [
        r#""shape":"named","#,
        r#""name":"String","#,
        r#""maximum_items":null,"#,
        r#""unknown":{},"#,
    ] {
        let invalid = format!("{{{fields}{}", &NAMED[1..]);
        assert!(serde_json::from_str::<GraphqlSemanticTypeRef>(&invalid).is_err());
    }
    for fields in [
        r#""maximum_items":null,"maximum_items":1,"#,
        r#""kind":"scalar","#,
        r#""name":"String","#,
    ] {
        let invalid = format!("{{{fields}{}", &expected[1..]);
        assert!(serde_json::from_str::<GraphqlSemanticTypeRef>(&invalid).is_err());
    }
    assert!(
        serde_json::from_str::<GraphqlSemanticTypeRef>(r#"{"shape":"list","nullable":true}"#)
            .is_err()
    );
}
