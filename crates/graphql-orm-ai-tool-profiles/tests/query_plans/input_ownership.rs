//! Black-box tests for semantic input ownership, keyset provenance, canonical operators, and ordering.

use std::collections::BTreeSet;

use crate::fixtures::*;
use graphql_orm_ai_tool_profiles::*;
use graphql_orm_operation_catalog::{
    GeneratedGraphqlOperationCategory, GraphqlEntitySemanticMetadata, GraphqlOperationCatalog,
    GraphqlOperationKind, GraphqlSemanticArgumentDescriptor, GraphqlSemanticCatalog,
    GraphqlSemanticClassification, GraphqlSemanticExport, GraphqlSemanticOperationDescriptor,
    GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
};
use serde_json::{Value, json};

#[test]
fn keyset_page_provenance_preserves_capability_fingerprints_and_custom_disclosure() {
    let (sdl, base) = input_collision_fixture(false);
    let sdl = sdl.replace(
        "type Query {",
        "type Query {
                SubscriptionsKeyset(Page: KeysetPageInput!): SubscriptionConnection!
                LookupSubscription(criteria: KeysetPageInput!): Subscription!
             ",
    ) + "\ninput KeysetPageInput { after: String, limit: Int, includeTotalCount: Boolean! = false }";
    let keyset_type =
        GraphqlSemanticTypeRef::named("KeysetPageInput", GraphqlSemanticTypeKind::Object, false);
    let argument = |name: &str| GraphqlSemanticArgumentDescriptor {
        graphql_name: name.to_owned(),
        description: "Page settings.".to_owned(),
        type_ref: keyset_type.clone(),
    };
    let keyset = GraphqlSemanticOperationDescriptor::generated(
        GraphqlOperationKind::Query,
        GeneratedGraphqlOperationCategory::KeysetList,
        "Subscription",
        "SubscriptionsKeyset",
        "Read a bounded keyset page.",
        vec![argument("Page")],
        GraphqlSemanticTypeRef::named(
            "SubscriptionConnection",
            GraphqlSemanticTypeKind::Object,
            false,
        ),
        true,
    )
    .unwrap();
    let custom = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Query,
        "LookupSubscription",
        "Read a matching subscription.",
        vec![argument("criteria")],
        GraphqlSemanticTypeRef::named("Subscription", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .unwrap();
    let semantics = GraphqlSemanticCatalog::compose_descriptors(
        base.entities,
        base.operations.into_iter().chain([keyset, custom]),
    )
    .unwrap();
    let catalog = input_collision_capabilities(&sdl, &semantics);
    let capability = |root| {
        catalog
            .capabilities()
            .find(|capability| capability.field_name() == root)
            .unwrap()
    };
    let offset = capability("Subscriptions");
    let keyset = capability("SubscriptionsKeyset");
    let custom = capability("LookupSubscription");

    // Recorded against the same catalogue and SDL before enabling keyset execution.
    assert_eq!(
        catalog.fingerprint(),
        "9a07bed884292370bc8b29787dce261694183ee5e4ea7f89ffeda4646d8ed922"
    );
    assert_eq!(
        offset.fingerprint(),
        "b8007a33fe106c81c80249b6ea9b0b70fc1d6877045076b875e71f4232b031df"
    );
    assert_eq!(
        keyset.fingerprint(),
        "3bf02694833da0381fb8aef491b877260a59f5a13229855ee6ddbe53c1ffbc53"
    );
    assert_eq!(
        custom.fingerprint(),
        "8f06bd91404a3f0604c8691324f2ee70c619426888bf1e47fb23871185bcf0ab"
    );

    let page_plan = json!({
        "arguments": {},
        "relationshipArguments": {},
        "relationshipMaximumItems": {},
        "selections": ["id"],
        "maximumItems": 2,
    });
    for capability in [offset, keyset] {
        let compiled = capability.compile_compact(page_plan.clone()).unwrap();
        assert_eq!(compiled.variables(), &json!({"v0": {"limit": 2}}));
    }
    let custom_plan = json!({
        "arguments": {"criteria": {}},
        "relationshipArguments": {},
        "relationshipMaximumItems": {},
        "selections": ["id"],
    });
    assert!(custom.compile_compact(custom_plan.clone()).is_ok());
    for field in ["after", "limit", "includeTotalCount"] {
        assert!(
                custom.compact_argument_schema()["properties"]["arguments"]["properties"]
                    ["criteria"]["properties"]
                    .get(field)
                    .is_none()
            );
    }
    let mut denied = custom_plan.clone();
    denied["arguments"]["criteria"] = json!({"limit": 1});
    assert!(custom.compile_compact(denied).is_err());

    let declared = input_collision_capabilities_with(
        &sdl,
        &semantics,
        AiCustomInputDisclosure::new()
            .with_exportable_field("KeysetPageInput", "after")
            .unwrap(),
    )
    .unwrap();
    let custom = declared
        .capabilities()
        .find(|capability| capability.field_name() == "LookupSubscription")
        .unwrap();
    let mut declared_plan = custom_plan;
    declared_plan["arguments"]["criteria"] = json!({"after": "cursor"});
    assert_eq!(
        custom.compile_compact(declared_plan).unwrap().variables(),
        &json!({"v0": {"after": "cursor"}})
    );
}

#[test]
fn semantic_input_ownership_preserves_declared_keyset_primary_key_order() {
    let (mut sdl, mut semantics) = input_collision_fixture(false);
    sdl = sdl.replace(
        "input SubscriptionOrderByInput {",
        "input SubscriptionOrderByInput { id: OrderDirection,",
    );
    sdl.push_str(
        "\ninput SubscriptionKeysetOrderByInput { id: OrderDirection, \
             customerEmail: OrderDirection }",
    );
    semantics
        .entities
        .iter_mut()
        .find(|entity| entity.entity_name == "Subscription")
        .unwrap()
        .fields
        .iter_mut()
        .find(|field| field.field_name == "id")
        .unwrap()
        .sortable = false;
    // Ordinary OrderBy still requires sortable, even if SDL declares id.
    let ordinary =
        input_collision_capabilities(&sdl, &input_collision_recompose(semantics.clone()));
    let ordinary = ordinary.capabilities().next().unwrap();
    let mut plan = input_collision_plan(false);
    plan["arguments"]["orderBy"] = json!([{ "id": "DESC" }]);
    assert!(ordinary.compile_compact(plan.clone()).is_err());
    assert!(
        ordinary
            .compile(input_collision_nested_plan(&plan))
            .is_err()
    );
    let mut sortable = plan.clone();
    sortable["arguments"]["orderBy"] = json!([{ "customerId": "ASC" }]);
    ordinary
        .compile_compact(sortable)
        .expect("ordinary sortable field");

    sdl = sdl.replace(
        "[SubscriptionOrderByInput!]",
        "[SubscriptionKeysetOrderByInput!]",
    );
    let order = semantics.operations[0]
        .arguments
        .iter_mut()
        .find(|argument| argument.graphql_name == "orderBy")
        .unwrap();
    order.type_ref = GraphqlSemanticTypeRef::list(
        true,
        None,
        GraphqlSemanticTypeRef::named(
            "SubscriptionKeysetOrderByInput",
            GraphqlSemanticTypeKind::Object,
            false,
        ),
    );
    let catalog = input_collision_capabilities(&sdl, &input_collision_recompose(semantics));
    let capability = catalog.capabilities().next().unwrap();
    assert_input_collision_plan_pair(
        capability,
        plan.clone(),
        json!({
            "v0": [{"id": "DESC"}], "v1": {"limit": 1},
            "v2": {"customerId": {"eq": "customer-1"}}
        }),
        "($v0: [SubscriptionKeysetOrderByInput!], $v1: PageInput, $v2: SubscriptionWhereInput) { Subscriptions(orderBy: $v0, page: $v1, where: $v2) { edges { node { id name customerId planName } } } }",
    );
    for denied in ["customerEmail", "unknown", "ID"] {
        let mut invalid = plan.clone();
        invalid["arguments"]["orderBy"] = json!([{ (denied): "DESC" }]);
        assert!(
            capability.compile_compact(invalid.clone()).is_err(),
            "{denied}"
        );
        assert!(
            capability
                .compile(input_collision_nested_plan(&invalid))
                .is_err()
        );
    }
}

#[test]
fn semantic_input_ownership_preserves_canonical_scalar_filter_operator_boundaries() {
    for wrapped in [false, true] {
        let (argument_name, argument_type) = if wrapped {
            ("input", "LookupFilterInput!")
        } else {
            ("where", "StringFilterWhereInput")
        };
        let sdl = format!(
            r#"
                schema {{ query: Query }}
                type Query {{
                    GetStringFilter({argument_name}: {argument_type}): StringFilter!
                }}
                type StringFilter {{ id: String!, privateId: String!, name: String! }}
                input StringFilterWhereInput {{
                    id: StringFilterInput, privateId: StringFilterInput

                }}
                input StringFilterInput {{ eq: String, isNull: Boolean }}
                input LookupFilterInput {{ criteria: [StringFilterWhereInput!]! }}
                "#
        );
        let mut id = scalar_field(
            "id",
            GraphqlSemanticClassification::Internal,
            GraphqlSemanticExport::Exportable,
        );
        id.filter_input = Some(collision_filter_input(false));
        id.filter_operators = vec![
            graphql_orm_operation_catalog::GraphqlSemanticFilterOperator::Equal,
            graphql_orm_operation_catalog::GraphqlSemanticFilterOperator::IsNull,
        ];
        let mut private = id.clone();
        private.field_name = "privateId".to_owned();
        private.export = GraphqlSemanticExport::NeverExport;
        let name = scalar_field(
            "name",
            GraphqlSemanticClassification::Internal,
            GraphqlSemanticExport::Exportable,
        );
        let argument_type_ref = GraphqlSemanticTypeRef::named(
            if wrapped {
                "LookupFilterInput"
            } else {
                "StringFilterWhereInput"
            },
            GraphqlSemanticTypeKind::Object,
            !wrapped,
        );
        let operation = generated_root(
            "StringFilter",
            GraphqlOperationKind::Query,
            "GetStringFilter",
            "Read one reviewed StringFilter entity.",
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: argument_name.to_owned(),
                description: "Typed public id filter.".to_owned(),
                type_ref: argument_type_ref,
            }],
            GraphqlSemanticTypeRef::named("StringFilter", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .unwrap();
        let semantics = GraphqlSemanticCatalog::compose_with_custom(
            [GraphqlEntitySemanticMetadata {
                generated_input_members: Vec::new(),
                entity_name: "StringFilter".to_owned(),
                description: "Reviewed StringFilter record.".to_owned(),
                default_classification: GraphqlSemanticClassification::Internal,
                fields: vec![id, private, name].into_boxed_slice(),
                label_fields: Vec::new(),
                record_version: None,
            }],
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            [operation],
        )
        .unwrap();
        // The handwritten wrapper discloses its criteria only by declaration.
        let wrapper_disclosure = if wrapped {
            AiCustomInputDisclosure::new()
                .with_exportable_field("LookupFilterInput", "criteria")
                .unwrap()
        } else {
            AiCustomInputDisclosure::new()
        };
        let catalog =
            input_collision_capabilities_with(&sdl, &semantics, wrapper_disclosure.clone())
                .unwrap();
        let capability = catalog.capabilities().next().unwrap();
        let argument_value = |filter: Value| {
            if wrapped {
                json!({"criteria": [filter]})
            } else {
                filter
            }
        };
        let value = argument_value(json!({"id": {"eq": "public-id"}}));
        let compact = json!({
            "arguments": {(argument_name): value}, "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": ["id"]
        });
        let nested = json!({
            "arguments": compact["arguments"], "fields": {"id": true}, "relationships": {}
        });
        for compiled in [
            capability.compile_compact(compact.clone()).unwrap(),
            capability.compile(nested.clone()).unwrap(),
        ] {
            assert_eq!(compiled.variables(), &json!({"v0": value}));
            assert_eq!(
                compiled.descriptor().document,
                format!(
                    "query AiQuery_{}($v0: {argument_type}) {{ GetStringFilter({argument_name}: $v0) {{ id }} }}",
                    &compiled.plan_fingerprint()[..20],
                )
            );
        }
        // All three fields are declared with the same valid SDL helper;
        // privacy, filterability and canonical identity must reject them.
        for denied in ["privateId", "name", "unknown"] {
            let invalid_value = argument_value(json!({(denied): {"eq": "public-id"}}));
            let mut invalid_compact = compact.clone();
            invalid_compact["arguments"][argument_name] = invalid_value.clone();
            let mut invalid_nested = nested.clone();
            invalid_nested["arguments"][argument_name] = invalid_value;
            assert!(
                capability.compile_compact(invalid_compact).is_err(),
                "{denied}"
            );
            assert!(capability.compile(invalid_nested).is_err(), "{denied}");
        }
        let mut private_selection = compact.clone();
        private_selection["selections"] = json!(["privateId"]);
        assert!(capability.compile_compact(private_selection).is_err());
        let mut public_selection = compact;
        public_selection["selections"] = json!(["id", "name"]);
        capability
            .compile_compact(public_selection)
            .expect("non-filterable public name remains selectable");

        // Direct/custom nested uses of the same helper are still record
        // ownership candidates, independently of the canonical filter edge.
        for nested_custom in [false, true] {
            let custom_type = if nested_custom {
                "CustomFilterLookupInput"
            } else {
                "StringFilterInput"
            };
            let custom_sdl = sdl.replace(
                "type Query {",
                &format!("type Query {{ LookupStringFilter(input: {custom_type}!): StringFilter!"),
            ) + "\ninput CustomFilterLookupInput { criteria: StringFilterInput }";
            let mut custom = semantics.clone();
            custom.operations.push(
                GraphqlSemanticOperationDescriptor::custom(
                    GraphqlOperationKind::Query,
                    "LookupStringFilter",
                    "Read through an entity-owned custom input.",
                    vec![GraphqlSemanticArgumentDescriptor {
                        graphql_name: "input".to_owned(),
                        description: "Custom record input, not a scalar operator edge.".to_owned(),
                        type_ref: GraphqlSemanticTypeRef::named(
                            custom_type,
                            GraphqlSemanticTypeKind::Object,
                            false,
                        ),
                    }],
                    GraphqlSemanticTypeRef::named(
                        "StringFilter",
                        GraphqlSemanticTypeKind::Object,
                        false,
                    ),
                    true,
                )
                .unwrap(),
            );
            let custom = input_collision_recompose(custom);
            let custom_disclosure = if nested_custom {
                wrapper_disclosure
                    .clone()
                    .with_exportable_field("CustomFilterLookupInput", "criteria")
                    .unwrap()
            } else {
                wrapper_disclosure.clone()
            };
            assert!(matches!(
                input_collision_capabilities_with(&custom_sdl, &custom, custom_disclosure),
                Err(AiError::InvalidConfiguration(message))
                    if message == "query input semantic ownership is ambiguous"
            ));
        }
    }
}

#[test]
fn canonical_operator_contract_preserves_typed_auxiliary_byte_list_and_nullable_operands() {
    use graphql_orm_operation_catalog::{
        GraphqlSemanticFilterInputMetadata as Input,
        GraphqlSemanticFilterInputOperator as Operator,
        GraphqlSemanticFilterOperandObject as Operand, GraphqlSemanticFilterOperator::*,
    };
    let sdl = r#"
            schema { query: Query }
            type Query { GetRecord(where: RecordWhereInput): Record! }
            type Record { text: String!, date: String!, bytes: [Int!]! }
            input RecordWhereInput { text: TextInput, date: DateInput, bytes: ByteInput }
            input TextInput { eq: String, notIn: [String!], similar: SimilarityInput }
            input SimilarityInput { value: String! }
            input DateInput { between: DateRangeInput, gteRelative: RelativeDateInput }
            input DateRangeInput { start: String!, end: String! }
            input RelativeDateInput { days: Int! }
            input ByteInput { eq: [Int!], inList: [[Int!]!] }
        "#;
    let object_type =
        |name| GraphqlSemanticTypeRef::named(name, GraphqlSemanticTypeKind::Object, true);
    let operator = |name: &str, operator, operand_type| Operator {
        graphql_name: name.into(),
        operator,
        operand_type,
    };
    let operand = |name: &str, fields: &[(&str, &str)]| Operand {
        graphql_name: name.into(),
        fields: fields
            .iter()
            .map(|(name, ty)| GraphqlSemanticArgumentDescriptor {
                graphql_name: (*name).into(),
                description: "Typed filter operand.".into(),
                type_ref: graphql_orm_operation_catalog::parse_graphql_type(ty).unwrap(),
            })
            .collect(),
    };
    let bytes = GraphqlSemanticTypeRef::list(false, None, named("Int", false));
    let inputs = [
        (
            "text",
            named("String", false),
            Input::new(
                object_type("TextInput"),
                named("String", false),
                vec![
                    operator("eq", Equal, named("String", true)),
                    operator(
                        "notIn",
                        NotIn,
                        GraphqlSemanticTypeRef::list(true, None, named("String", false)),
                    ),
                    operator("similar", Similar, object_type("SimilarityInput")),
                ],
                vec![operand("SimilarityInput", &[("value", "String!")])],
            )
            .unwrap(),
        ),
        (
            "date",
            named("String", false),
            Input::new(
                object_type("DateInput"),
                named("String", false),
                vec![
                    operator("between", Between, object_type("DateRangeInput")),
                    operator("gteRelative", GteRelative, object_type("RelativeDateInput")),
                ],
                vec![
                    operand(
                        "DateRangeInput",
                        &[("start", "String!"), ("end", "String!")],
                    ),
                    operand("RelativeDateInput", &[("days", "Int!")]),
                ],
            )
            .unwrap(),
        ),
        (
            "bytes",
            bytes.clone(),
            Input::new(
                object_type("ByteInput"),
                bytes.clone(),
                vec![
                    operator(
                        "eq",
                        Equal,
                        GraphqlSemanticTypeRef::list(true, None, named("Int", false)),
                    ),
                    operator(
                        "inList",
                        In,
                        GraphqlSemanticTypeRef::list(true, None, bytes),
                    ),
                ],
                Vec::new(),
            )
            .unwrap(),
        ),
    ];
    let fields = inputs
        .into_iter()
        .map(|(name, ty, input)| {
            let mut field = scalar_field(
                name,
                GraphqlSemanticClassification::Internal,
                GraphqlSemanticExport::Exportable,
            );
            field.type_ref = ty;
            field.filter_operators = input
                .operators
                .iter()
                .map(|op| op.operator)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            field.filter_input = Some(input);
            field
        })
        .collect::<Vec<_>>();
    let operation = generated_root(
        "Record",
        GraphqlOperationKind::Query,
        "GetRecord",
        "Read the public record.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "where".into(),
            description: "Typed public filters.".into(),
            type_ref: object_type("RecordWhereInput"),
        }],
        GraphqlSemanticTypeRef::named("Record", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .unwrap();
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [GraphqlEntitySemanticMetadata {
            generated_input_members: Vec::new(),
            entity_name: "Record".into(),
            description: "Public filter record.".into(),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: fields.into_boxed_slice(),
            label_fields: Vec::new(),
            record_version: None,
        }],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [operation],
    )
    .unwrap();
    let catalog = input_collision_capabilities(sdl, &semantics);
    let capability = catalog.capabilities().next().unwrap();
    let arguments = json!({"where": {
        "text": {"eq": null, "notIn": ["excluded"], "similar": {"value": "public"}},
        "date": {"between": {"start": "2026-01-01", "end": "2026-12-31"}, "gteRelative": {"days": -7}},
        "bytes": {"eq": [0, 255], "inList": [[1, 2], []]}
    }});
    let compact = capability.compile_compact(json!({"arguments": arguments, "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": ["text"]})).unwrap();
    let nested = capability
        .compile(json!({"arguments": arguments, "fields": {"text": true}, "relationships": {}}))
        .unwrap();
    assert_eq!(compact.variables(), &json!({"v0": arguments["where"]}));
    assert_eq!(compact.variables(), nested.variables());
    for plan in [&compact, &nested] {
        assert_eq!(
            plan.descriptor().document,
            format!(
                "query AiQuery_{}($v0: RecordWhereInput) {{ GetRecord(where: $v0) {{ text }} }}",
                &plan.plan_fingerprint()[..20]
            )
        );
    }
    for invalid in [
        json!({"text": {"similar": {"value": "public", "privateId": "secret"}}}),
        json!({"date": {"between": {"start": "2026-01-01"}}}),
        json!({"bytes": {"eq": [null]}}),
        json!({"bytes": {"inList": [null]}}),
    ] {
        assert!(capability.compile_compact(json!({"arguments": {"where": invalid}, "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": ["text"]})).is_err());
        assert!(capability.compile(json!({"arguments": {"where": invalid}, "fields": {"text": true}, "relationships": {}})).is_err());
    }
    for invalid_sdl in [
        sdl.replace("value: String!", "value: String! privateId: String"),
        sdl.replace("days: Int!", "days: String!"),
        sdl.replace("inList: [[Int!]!]", "inList: [[Int]]"),
    ] {
        assert!(
            AiGraphqlQueryCapabilityCatalog::compile(
                "inventory",
                GraphqlExecutionTargetId::parse("inventory.graphql").unwrap(),
                &invalid_sdl,
                &semantics,
                AiGraphqlQueryCapabilityLimits::default()
            )
            .is_err()
        );
    }
}

#[test]
fn semantic_input_ownership_preserves_runtime_order_shape_and_restricts_field_enum() {
    let (mut sdl, mut semantics) = input_collision_fixture(false);
    let root_start = sdl.find("type Query {").unwrap();
    let root_end = root_start + sdl[root_start..].find('}').unwrap() + 1;
    sdl.replace_range(
        root_start..root_end,
        r#"type Query {
            Subscriptions(where: SubscriptionWhereInput, orderBy: [SubscriptionOrderInput!],
                first: Int, after: String, last: Int, before: String): SubscriptionConnection!
        }"#,
    );
    sdl = sdl.replace(
        "type Subscription {",
        "type Subscription { number: String!,",
    );
    sdl.push_str(
            r#"
            input SubscriptionOrderInput {
                field: SubscriptionOrderField!, direction: RuntimeOrderDirection,
                nulls: RuntimeNullPlacement
            }
            enum SubscriptionOrderField { number id customerId planName customerEmail customerName secret }
            enum RuntimeOrderDirection { ASC DESC }
            enum RuntimeNullPlacement { FIRST LAST }
        "#,
        );
    let entity = semantics
        .entities
        .iter_mut()
        .find(|entity| entity.entity_name == "Subscription")
        .unwrap();
    entity
        .fields
        .iter_mut()
        .find(|field| field.field_name == "name")
        .unwrap()
        .sortable = false;
    let mut number = scalar_field(
        "number",
        GraphqlSemanticClassification::Internal,
        GraphqlSemanticExport::Exportable,
    );
    number.sortable = true;
    entity.fields = entity
        .fields
        .iter()
        .cloned()
        .chain([number])
        .collect::<Vec<_>>()
        .into_boxed_slice();
    semantics.operations[0].arguments = [
        (
            "where",
            GraphqlSemanticTypeRef::named(
                "SubscriptionWhereInput",
                GraphqlSemanticTypeKind::Object,
                true,
            ),
        ),
        (
            "orderBy",
            GraphqlSemanticTypeRef::list(
                true,
                None,
                GraphqlSemanticTypeRef::named(
                    "SubscriptionOrderInput",
                    GraphqlSemanticTypeKind::Object,
                    false,
                ),
            ),
        ),
        ("first", named("Int", true)),
        ("after", named("String", true)),
        ("last", named("Int", true)),
        ("before", named("String", true)),
    ]
    .into_iter()
    .map(|(name, type_ref)| GraphqlSemanticArgumentDescriptor {
        graphql_name: name.to_owned(),
        description: format!("Runtime {name} argument."),
        type_ref,
    })
    .collect();
    let semantics = input_collision_recompose(semantics);
    let catalog = input_collision_capabilities(&sdl, &semantics);
    let capability = catalog.capabilities().next().unwrap();
    let mut plan = input_collision_plan(false);
    plan["selections"] = json!(["id", "number"]);
    plan["arguments"]["orderBy"] =
        json!([{ "field": "number", "direction": "ASC", "nulls": "LAST" }]);
    assert_input_collision_plan_pair(
        capability,
        plan.clone(),
        json!({"v0": 1, "v1": [{"field": "number", "direction": "ASC", "nulls": "LAST"}],
                "v2": {"customerId": {"eq": "customer-1"}}}),
        "($v0: Int, $v1: [SubscriptionOrderInput!], $v2: SubscriptionWhereInput) { Subscriptions(first: $v0, orderBy: $v1, where: $v2) { edges { node { id number } } } }",
    );
    for denied in ["customerEmail", "name", "secret", "unknown", "NUMBER"] {
        let mut invalid = plan.clone();
        invalid["arguments"]["orderBy"][0]["field"] = json!(denied);
        assert!(
            capability.compile_compact(invalid.clone()).is_err(),
            "{denied}"
        );
        assert!(
            capability
                .compile(input_collision_nested_plan(&invalid))
                .is_err()
        );
    }
    for (key, value) in [
        ("direction", "SIDEWAYS"),
        ("nulls", "MIDDLE"),
        ("unexpected", "private"),
    ] {
        let mut invalid = plan.clone();
        invalid["arguments"]["orderBy"][0][key] = json!(value);
        assert!(capability.compile_compact(invalid).is_err(), "{key}");
    }
    let mut descending = plan;
    descending["arguments"]["orderBy"][0]["direction"] = json!("DESC");
    descending["arguments"]["orderBy"][0]["nulls"] = json!("FIRST");
    capability
        .compile_compact(descending)
        .expect("remaining runtime operators");
    let malformed = sdl.replace("field: SubscriptionOrderField!", "field: String!");
    assert!(
        AiGraphqlQueryCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").unwrap(),
            &malformed,
            &semantics,
            AiGraphqlQueryCapabilityLimits::default(),
        )
        .is_err()
    );
}

#[test]
fn semantic_input_ownership_is_deterministic_and_rejects_stale_or_forged_bindings() {
    let (sdl, semantics) = input_collision_fixture(true);
    let first = input_collision_capabilities(&sdl, &semantics);
    let mut reordered = semantics.entities.clone();
    reordered.reverse();
    let reordered = GraphqlSemanticCatalog::compose_with_custom(
        reordered,
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        semantics.operations.clone(),
    )
    .expect("reordered canonical metadata");
    let second = input_collision_capabilities(&sdl, &reordered);
    assert_eq!(first.fingerprint(), second.fingerprint());
    let capability = first.capabilities().next().unwrap();
    let plan = input_collision_plan(true);
    let compiled = capability.compile_compact(plan.clone()).unwrap();
    let again = second
        .capabilities()
        .next()
        .unwrap()
        .compile_compact(plan.clone())
        .unwrap();
    assert_eq!(compiled.descriptor(), again.descriptor());
    assert_eq!(compiled.plan_fingerprint(), again.plan_fingerprint());

    let mut private = semantics.entities.clone();
    let subscription = private
        .iter_mut()
        .find(|entity| entity.entity_name == "Subscription")
        .unwrap();
    subscription
        .fields
        .iter_mut()
        .find(|field| field.field_name == "CustomerId")
        .unwrap()
        .export = GraphqlSemanticExport::NeverExport;
    let private = GraphqlSemanticCatalog::compose_with_custom(
        private,
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        semantics.operations.clone(),
    )
    .unwrap();
    let changed = input_collision_capabilities(&sdl, &private);
    assert_ne!(first.fingerprint(), changed.fingerprint());
    assert!(
        changed
            .capabilities()
            .next()
            .unwrap()
            .compile_compact(plan.clone())
            .is_err()
    );
    let contract = compiled.descriptor().graphql_contract.as_ref().unwrap();
    assert!(
        contract
            .resolve_semantic_operation(&semantics, &compiled.descriptor().document)
            .is_ok()
    );
    assert!(
        contract
            .resolve_semantic_operation(&private, &compiled.descriptor().document)
            .is_err()
    );
    let forged_document = compiled
        .descriptor()
        .document
        .replace("CustomerId", "CustomerEmail");
    assert!(
        contract
            .resolve_semantic_operation(&semantics, &forged_document)
            .is_err()
    );
    let mut forged_plan = plan;
    forged_plan["capabilityFingerprint"] = json!(compiled.capability_fingerprint());
    assert!(capability.compile_compact(forged_plan).is_err());
}

#[test]
fn handwritten_recursive_inputs_remain_unsupported() {
    for input_name in ["CustomRecursiveInput", "ParentWhereInput"] {
        let base = semantic_catalog();
        let search = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Query,
            "SearchParent",
            "Search reviewed parent records.",
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "input".to_owned(),
                description: "Recursive custom search expression.".to_owned(),
                type_ref: GraphqlSemanticTypeRef::named(
                    input_name,
                    GraphqlSemanticTypeKind::Object,
                    false,
                ),
            }],
            GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .expect("custom query semantics");
        let semantics = GraphqlSemanticCatalog::compose_with_custom(
            base.entities,
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            base.operations.into_iter().chain([search]),
        )
        .expect("recursive custom input semantics");
        let sdl = query_sdl()
            .replace(
                "ReadParent(id: ID!): Parent!",
                "ReadParent(id: ID!): Parent!\nSearchParent(input: CustomRecursiveInput!): Parent!",
            )
            .replace(
                "input PageInput { limit: Int, offset: Int }",
                "input PageInput { limit: Int, offset: Int }\ninput CustomRecursiveInput { next: CustomRecursiveInput }",
            ).replace("CustomRecursiveInput", input_name);
        assert!(matches!(
            AiGraphqlQueryCapabilityCatalog::compile_with_options(
                "inventory",
                GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
                &sdl,
                &semantics,
                AiGraphqlQueryCapabilityLimits::default(),
                AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
                    AiCustomInputDisclosure::new()
                        .with_declared_operation(GraphqlOperationKind::Query, "SearchParent")
                        .expect("declared operation"),
                ),
            ),
            Err(AiError::InvalidConfiguration(message))
                if message == "recursive query inputs are unsupported"
        ));
    }
}
