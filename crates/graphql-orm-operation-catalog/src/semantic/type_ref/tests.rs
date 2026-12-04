use super::*;
use crate::{
    GeneratedGraphqlOperationCategory, GeneratedGraphqlOperationDescriptor,
    GraphqlOperationArgumentDescriptor, GraphqlOperationCatalog, GraphqlOperationKind,
    semantic::{
        GraphqlEntitySemanticMetadata, GraphqlSemanticArgumentDescriptor, GraphqlSemanticCatalog,
        GraphqlSemanticClassification, GraphqlSemanticEntitySource, GraphqlSemanticError,
        GraphqlSemanticExport, GraphqlSemanticFieldMetadata, GraphqlSemanticOperationDescriptor,
        parse_graphql_type,
    },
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

// Far beyond what recursive glue survives on a default test thread.
const DEEP: usize = 100_000;
const NESTING_INVALID: &str = "semantic type nesting is invalid";

fn named() -> GraphqlSemanticTypeRef {
    GraphqlSemanticTypeRef::named("String", GraphqlSemanticTypeKind::Scalar, false)
}

fn nested(depth: usize) -> GraphqlSemanticTypeRef {
    (0..depth).fold(named(), |item, _| {
        GraphqlSemanticTypeRef::list(true, None, item)
    })
}

#[test]
fn deep_constructed_type_ref_drops() {
    drop(nested(DEEP));
}

#[test]
fn deep_constructed_type_ref_clones_and_compares() {
    let value = nested(DEEP);
    let copy = value.clone();
    assert!(value == copy);
    assert!(value != nested(DEEP - 1));
    let mut changed = copy;
    changed.set_leaf_kind(GraphqlSemanticTypeKind::Enum);
    assert!(value != changed);
    assert_eq!(value.leaf_kind(), Some(GraphqlSemanticTypeKind::Scalar));
    assert_eq!(changed.leaf_kind(), Some(GraphqlSemanticTypeKind::Enum));
    assert_eq!(value.validate(0).unwrap_err().message(), NESTING_INVALID);
}

#[test]
fn deep_constructed_type_ref_formats_a_bounded_debug_view() {
    let output = format!("{:?}", nested(DEEP));
    assert_eq!(output.matches("List {").count(), 17);
    assert!(!output.contains("Named"));
    assert!(output.len() < 2_048);
}

#[test]
fn type_ref_debug_view_within_the_limit_is_complete() {
    assert_eq!(
        format!("{:?}", GraphqlSemanticTypeRef::list(true, Some(2), named())),
        r#"List { nullable: true, maximum_items: Some(2), item: Named { name: "String", kind: Scalar, nullable: false } }"#
    );
    let output = format!("{:?}", nested(16));
    assert!(output.contains("Named"));
    assert!(!output.contains(".."));
}

#[test]
fn deep_constructed_type_ref_refuses_serialization() {
    for depth in [17, DEEP] {
        let value = nested(depth);
        for error in [
            serde_json::to_string(&value).unwrap_err(),
            serde_json::to_value(&value).unwrap_err(),
        ] {
            assert!(error.to_string().contains(NESTING_INVALID), "{error}");
        }
    }
    assert!(serde_json::to_string(&nested(16)).is_ok());
}

#[test]
fn operation_constructors_reject_deep_type_refs() {
    let custom = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Query,
        "labels",
        "Public labels.",
        Vec::new(),
        nested(DEEP),
        false,
    );
    assert_eq!(custom.unwrap_err().message(), NESTING_INVALID);
    let argument = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Query,
        "labels",
        "Public labels.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "filter".into(),
            description: "Public filter.".into(),
            type_ref: nested(DEEP),
        }],
        named(),
        false,
    );
    assert_eq!(argument.unwrap_err().message(), NESTING_INVALID);
}

// The catalogue is fingerprinted before its entities are validated.
#[test]
fn catalogue_composition_rejects_deep_entity_type_refs() {
    for depth in [17, DEEP] {
        let entity = GraphqlEntitySemanticMetadata {
            entity_name: "Record".into(),
            description: "Record result.".into(),
            default_classification: GraphqlSemanticClassification::Public,
            fields: Box::new([GraphqlSemanticFieldMetadata {
                field_name: "labels".into(),
                description: "Public labels.".into(),
                type_ref: nested(depth),
                selectable: true,
                filter_operators: Vec::new(),
                filter_input: None,
                sortable: false,
                groupable: false,
                aggregate_operators: Vec::new(),
                aggregate_value_kind: None,
                relationship: None,
                classification: GraphqlSemanticClassification::Public,
                export: GraphqlSemanticExport::Exportable,
                has_field_policy: false,
            }]),
            generated_input_members: Vec::new(),
            label_fields: Vec::new(),
            record_version: None,
        };
        let error = GraphqlSemanticCatalog::compose_descriptors([entity], []).unwrap_err();
        assert_eq!(error.message(), NESTING_INVALID);
    }
}

// A non-null `String` inside `depth` non-null lists.
fn signature(depth: usize) -> String {
    format!("{}String!{}", "[".repeat(depth), "]!".repeat(depth))
}

// Too small for one stack frame per level of a `DEEP` signature.
fn on_small_stack(test: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(test)
        .unwrap()
        .join()
        .unwrap();
}

#[derive(Clone, Copy, Debug)]
enum SignaturePosition {
    Argument,
    Result,
}

fn generated_roots(position: SignaturePosition, signature: String) -> GraphqlOperationCatalog {
    let (argument, result) = match position {
        SignaturePosition::Argument => (signature, "String!".to_owned()),
        SignaturePosition::Result => ("String".to_owned(), signature),
    };
    let operations: &'static [GeneratedGraphqlOperationDescriptor] =
        Box::leak(Box::new([GeneratedGraphqlOperationDescriptor::generated(
            "example::Record",
            "Record",
            "records",
            "sqlite",
            GraphqlOperationKind::Query,
            GeneratedGraphqlOperationCategory::List,
            "records",
            vec![GraphqlOperationArgumentDescriptor::generated(
                "labels", "Labels", argument,
            )],
            "Record",
            result,
            "records: Record",
        )]));
    GraphqlOperationCatalog::compose([(operations, false, false)])
}

fn record_entity() -> &'static GraphqlEntitySemanticMetadata {
    Box::leak(Box::new(GraphqlEntitySemanticMetadata {
        entity_name: "Record".into(),
        description: "Record result.".into(),
        default_classification: GraphqlSemanticClassification::Public,
        fields: Box::new([]),
        generated_input_members: Vec::new(),
        label_fields: Vec::new(),
        record_version: None,
    }))
}

fn compose_every_way(
    catalog: &GraphqlOperationCatalog,
) -> [Result<GraphqlSemanticCatalog, GraphqlSemanticError>; 3] {
    struct Record;
    let entity = record_entity();
    [
        GraphqlSemanticCatalog::compose([entity.clone()], catalog),
        GraphqlSemanticCatalog::compose_with_custom([entity.clone()], catalog, []),
        GraphqlSemanticCatalog::compose_with_custom_sources(
            [GraphqlSemanticEntitySource::of::<Record>(entity)],
            [],
            catalog,
            [],
            |entity| entity,
        ),
    ]
}

#[test]
fn parse_graphql_type_enforces_catalogue_depth_boundary() {
    let accepted = parse_graphql_type(&signature(MAXIMUM_TYPE_LIST_DEPTH)).unwrap();
    accepted.validate(0).unwrap();
    assert!(
        accepted
            == (0..MAXIMUM_TYPE_LIST_DEPTH).fold(
                GraphqlSemanticTypeRef::named("String", GraphqlSemanticTypeKind::Scalar, false),
                |item, _| GraphqlSemanticTypeRef::list(false, None, item),
            )
    );
    let error = parse_graphql_type(&signature(MAXIMUM_TYPE_LIST_DEPTH + 1)).unwrap_err();
    assert_eq!(error.message(), NESTING_INVALID);
}

#[test]
fn parse_graphql_type_refuses_a_very_deep_signature_on_a_small_stack() {
    let signature = signature(DEEP);
    on_small_stack(move || {
        let error = parse_graphql_type(&signature).unwrap_err();
        assert_eq!(error.message(), NESTING_INVALID);
    });
}

#[test]
fn catalogue_composition_enforces_signature_depth_boundary() {
    for position in [SignaturePosition::Argument, SignaturePosition::Result] {
        let accepted = generated_roots(position, signature(MAXIMUM_TYPE_LIST_DEPTH));
        for composed in compose_every_way(&accepted) {
            composed.unwrap();
        }
        let refused = generated_roots(position, signature(MAXIMUM_TYPE_LIST_DEPTH + 1));
        for composed in compose_every_way(&refused) {
            assert_eq!(composed.unwrap_err().message(), NESTING_INVALID);
        }
    }
}

#[test]
fn catalogue_composition_refuses_a_very_deep_signature_on_a_small_stack() {
    for position in [SignaturePosition::Argument, SignaturePosition::Result] {
        let catalog = generated_roots(position, signature(DEEP));
        on_small_stack(move || {
            for composed in compose_every_way(&catalog) {
                assert_eq!(composed.unwrap_err().message(), NESTING_INVALID);
            }
        });
    }
}
