//! Black-box tests for query capability compilation, compact plans, budgets, aggregates, and signatures.

use std::collections::BTreeSet;

use crate::fixtures::*;
use graphql_orm_ai_tool_profiles::*;
use graphql_orm_operation_catalog::{
    GraphqlEntitySemanticMetadata, GraphqlOperationCatalog, GraphqlOperationKind,
    GraphqlSemanticArgumentDescriptor, GraphqlSemanticCatalog, GraphqlSemanticClassification,
    GraphqlSemanticCollectionBound, GraphqlSemanticExport, GraphqlSemanticFieldMetadata,
    GraphqlSemanticOperationDescriptor, GraphqlSemanticRelationshipCardinality,
    GraphqlSemanticRelationshipDescriptor, GraphqlSemanticResultDisclosure,
    GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
};
use serde_json::{Value, json};

#[test]
fn compiles_exact_nested_query_and_disclosure_from_semantics() {
    let catalog = catalog();
    assert_eq!(catalog.capabilities().count(), 1);
    let capability = catalog.capabilities().next().expect("query capability");
    let encoded_schema = serde_json::to_string(capability.argument_schema()).expect("schema");
    assert!(encoded_schema.contains("Bounded related child records."));
    assert!(!encoded_schema.contains("credential"));

    let compiled = capability
        .compile(json!({
            "arguments": { "id": "parent-1" },
            "fields": { "id": true, "name": true },
            "relationships": {
                "children": {
                    "arguments": {},
                    "fields": { "id": true, "label": true },
                    "relationships": {},
                    "maximumItems": 2
                }
            }
        }))
        .expect("closed nested query compiles");
    assert!(
        compiled
            .descriptor()
            .document
            .contains("ReadParent(id: $v0)")
    );
    assert!(
        compiled
            .descriptor()
            .document
            .contains("children(page: $v1) { edges { node { id label } } }")
    );
    assert_eq!(compiled.variables()["v0"], json!("parent-1"));
    assert_eq!(compiled.variables()["v1"]["limit"], json!(2));
    assert!(
        compiled
            .descriptor()
            .graphql_contract
            .as_ref()
            .expect("contract")
            .semantic_operation()
            .is_some()
    );
    assert_eq!(
        compiled.descriptor().maximum_classification,
        DataClassification::Confidential
    );
    compiled
        .disclosure_schema()
        .evaluate(&json!({
            "ReadParent": {
                "id": "parent-1",
                "name": "Reviewed",
                "children": {
                    "edges": [
                        { "node": { "id": "child-1", "label": "First" } },
                        { "node": { "id": "child-2", "label": "Second" } }
                    ]
                }
            }
        }))
        .expect("exact selected result discloses");
}

#[test]
fn compact_paths_compile_the_same_nested_query_without_recursive_schema() {
    let catalog = catalog();
    let capability = catalog.capabilities().next().expect("query capability");
    let compact_schema =
        serde_json::to_string(capability.compact_argument_schema()).expect("compact schema");
    assert!(compact_schema.len() < 64 * 1024);
    assert!(compact_schema.contains("children.label"));
    assert!(compact_schema.contains("Bounded related child records."));
    assert!(!compact_schema.contains("credential"));
    assert_eq!(
        capability
            .compact_argument_schema()
            .pointer("/properties/selections/items/type"),
        Some(&json!("string"))
    );
    assert!(
        capability
            .compact_argument_schema()
            .pointer("/properties/selections/items/enum")
            .is_some()
    );
    assert!(
        capability
            .compact_argument_schema()
            .pointer("/properties/selections/items/oneOf")
            .is_none()
    );
    let compiled = capability
        .compile_compact(json!({
            "arguments": {"id": "parent-1"},
            "selections": ["id", "name", "children.id", "children.label"],
            "relationshipArguments": {"children": {}},
            "relationshipMaximumItems": {"children": 2}
        }))
        .expect("compact query compiles");
    assert!(
        compiled
            .descriptor()
            .document
            .contains("children(page: $v1) { edges { node { id label } } }")
    );
    assert_eq!(compiled.variables()["v1"]["limit"], json!(2));
}

#[test]
fn relationship_argument_projection_can_be_disabled_without_losing_deep_reads() {
    let catalog = AiGraphqlQueryCapabilityCatalog::compile_with_options(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        &query_sdl(),
        &semantic_catalog(),
        AiGraphqlQueryCapabilityLimits::default(),
        AiGraphqlQueryCapabilityOptions::new(0).expect("argument policy"),
    )
    .expect("bounded capability");
    let capability = catalog.capabilities().next().expect("query capability");
    assert_eq!(
        capability
            .compact_argument_schema()
            .pointer("/properties/relationshipArguments/properties"),
        Some(&json!({}))
    );
    assert!(
        capability
            .compact_argument_schema()
            .pointer("/properties/relationshipMaximumItems/properties/children")
            .is_some()
    );
    assert!(
        capability
            .compact_argument_schema()
            .pointer("/properties/selections/items/enum")
            .and_then(Value::as_array)
            .is_some_and(|paths| paths.contains(&json!("children.label")))
    );

    let plan = json!({
        "arguments": {"id": "parent-1"},
        "selections": ["id", "children.id", "children.label"],
        "relationshipArguments": {},
        "relationshipMaximumItems": {"children": 2}
    });
    assert!(
        jsonschema::validator_for(capability.compact_argument_schema())
            .expect("provider schema")
            .is_valid(&plan)
    );
    let compiled = capability
        .compile_compact(plan)
        .expect("deep query without relationship arguments");
    assert!(
        compiled
            .descriptor()
            .document
            .contains("children(page: $v1) { edges { node { id label } } }")
    );
    assert_eq!(compiled.variables()["v1"]["limit"], json!(2));
}

#[test]
fn relationship_argument_projection_rejects_excessive_depth() {
    let decoded = serde_json::from_value::<AiGraphqlQueryCapabilityOptions>(json!({
        "maximumRelationshipArgumentDepth": 0
    }))
    .expect("valid serialized projection policy");
    assert_eq!(decoded.maximum_relationship_argument_depth(), 0);
    assert!(matches!(
        AiGraphqlQueryCapabilityOptions::new(9),
        Err(AiError::InvalidConfiguration(_))
    ));
    assert!(
        serde_json::from_value::<AiGraphqlQueryCapabilityOptions>(json!({
            "maximumRelationshipArgumentDepth": 9
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<AiGraphqlQueryCapabilityOptions>(json!({
            "maximumRelationshipArgumentDepth": 0,
            "unexpected": true
        }))
        .is_err()
    );
}

#[test]
fn larger_opt_in_total_budget_admits_bounded_nested_records() {
    let mut semantics = semantic_catalog();
    let parent = semantics
        .entities
        .iter_mut()
        .find(|entity| entity.entity_name == "Parent")
        .unwrap();
    let children = parent
        .fields
        .iter_mut()
        .find(|field| field.field_name == "children")
        .unwrap();
    children.type_ref = GraphqlSemanticTypeRef::list(
        false,
        Some(10_000),
        GraphqlSemanticTypeRef::named("Child", GraphqlSemanticTypeKind::Object, false),
    );
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        semantics.entities,
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        semantics.operations,
    )
    .unwrap();
    let plan = json!({
        "arguments": {"id": "parent-1"},
        "selections": ["id", "children.id"],
        "relationshipArguments": {"children": {}},
        "relationshipMaximumItems": {"children": 10_000}
    });
    for maximum_records in [10_000, 100_000] {
        let limits = AiGraphqlQueryCapabilityLimits::new(
            4,
            64,
            64,
            8,
            4096,
            10_000,
            maximum_records,
            4 * 1024 * 1024,
            1024,
            16 * 1024 * 1024,
        )
        .unwrap();
        let catalogue = AiGraphqlQueryCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").unwrap(),
            &query_sdl(),
            &semantics,
            limits,
        )
        .unwrap();
        let capability = catalogue.capabilities().next().unwrap();
        let result = capability.compile_compact_correctable(plan.clone());
        if maximum_records == 10_000 {
            assert_eq!(
                result.unwrap_err().code,
                AiGraphqlQueryPlanFailureCode::ResultBudgetExceeded
            );
        } else {
            let compiled = result
                .expect("explicit larger total permits independently bounded nested collections");
            assert!(
                compiled
                    .disclosure_schema()
                    .maximum_graphql_record_count()
                    .unwrap()
                    > 10_000
            );
            assert_eq!(
                compiled.descriptor().maximum_result_records,
                maximum_records
            );
            assert_eq!(compiled.descriptor().maximum_result_bytes, 4 * 1024 * 1024);
        }
    }
    assert!(
        AiGraphqlQueryCapabilityLimits::new(
            4,
            64,
            64,
            8,
            4096,
            10_000,
            100_001,
            4 * 1024 * 1024,
            1024,
            16 * 1024 * 1024
        )
        .is_err()
    );
    assert_eq!(
        AiGraphqlQueryCapabilityLimits::default().maximum_result_records,
        100
    );
}

#[test]
fn compact_cross_field_budget_failure_returns_a_correction_envelope() {
    let sdl = query_sdl();
    let catalogue = AiGraphqlQueryCapabilityCatalog::compile(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        &sdl,
        &semantic_catalog(),
        AiGraphqlQueryCapabilityLimits {
            maximum_result_records: 2,
            ..AiGraphqlQueryCapabilityLimits::default()
        },
    )
    .expect("capability");
    let capability = catalogue.capabilities().next().expect("query capability");
    let plan = json!({
        "arguments": {"id": "parent-1"},
        "selections": ["id", "children.id"],
        "relationshipArguments": {"children": {}},
        "relationshipMaximumItems": {"children": 2}
    });
    assert!(
        jsonschema::validator_for(capability.compact_argument_schema())
            .expect("schema")
            .is_valid(&plan)
    );
    let correction = capability
        .compile_compact_correctable(plan)
        .expect_err("aggregate record budget must remain authoritative");
    assert_eq!(
        correction.code,
        AiGraphqlQueryPlanFailureCode::ResultBudgetExceeded
    );
    assert_eq!(correction.maximum_result_records, 2);
}

#[test]
fn hidden_unknown_unbounded_and_tampered_plans_fail_closed() {
    let catalog = catalog();
    let capability = catalog.capabilities().next().expect("query capability");
    for plan in [
        json!({
            "arguments": { "id": "parent-1" },
            "fields": { "credential": true },
            "relationships": {}
        }),
        json!({
            "arguments": { "id": "parent-1" },
            "fields": { "unknown": true },
            "relationships": {}
        }),
        json!({
            "arguments": { "id": "parent-1" },
            "fields": { "id": true },
            "relationships": {
                "children": {
                    "arguments": {}, "fields": { "id": true }, "relationships": {}
                }
            }
        }),
        json!({
            "arguments": { "id": "parent-1", "extra": true },
            "fields": { "id": true },
            "relationships": {}
        }),
    ] {
        assert!(matches!(
            capability.compile(plan),
            Err(AiError::InvalidInput(_))
        ));
    }
}

#[test]
fn identity_and_compilation_are_deterministic_and_schema_bound() {
    let first = catalog();
    let second = catalog();
    assert_eq!(first.fingerprint(), second.fingerprint());
    let first_capability = first.capabilities().next().expect("first capability");
    let second_capability = second.capabilities().next().expect("second capability");
    assert_eq!(first_capability.id(), second_capability.id());
    assert_eq!(
        first_capability.fingerprint(),
        second_capability.fingerprint()
    );
    let plan = json!({
        "arguments": { "id": "parent-1" },
        "fields": { "id": true },
        "relationships": {}
    });
    let first_query = first_capability.compile(plan.clone()).expect("first query");
    let second_query = second_capability.compile(plan).expect("second query");
    assert_eq!(
        first_query.plan_fingerprint(),
        second_query.plan_fingerprint()
    );
    assert_eq!(first_query.descriptor(), second_query.descriptor());
}

#[test]
fn custom_scalar_and_bounded_scalar_list_roots_compile() {
    let base = semantic_catalog();
    let health = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Query,
        "Health",
        "Read bounded public health status.",
        Vec::new(),
        named("String", false),
        true,
    )
    .expect("health semantics")
    .with_result_disclosure(GraphqlSemanticResultDisclosure::new(
        GraphqlSemanticClassification::Public,
        GraphqlSemanticExport::Exportable,
    ))
    .expect("health result disclosure");
    let tags = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Query,
        "Tags",
        "Read bounded public tags.",
        Vec::new(),
        GraphqlSemanticTypeRef::list(false, None, named("String", false)),
        true,
    )
    .expect("tag semantics")
    .with_result_disclosure(
        GraphqlSemanticResultDisclosure::new(
            GraphqlSemanticClassification::Restricted,
            GraphqlSemanticExport::Exportable,
        )
        .with_maximum_items(10),
    )
    .expect("tag result disclosure");
    let secret = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Query,
        "SecretStatus",
        "Read a non-exportable secret status.",
        Vec::new(),
        named("String", false),
        true,
    )
    .expect("secret defaults fail-safe");
    let never_export = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Query,
        "InternalOnlyStatus",
        "Read a structurally internal-only status.",
        Vec::new(),
        named("String", false),
        true,
    )
    .expect("internal-only semantics")
    .with_result_disclosure(GraphqlSemanticResultDisclosure::new(
        GraphqlSemanticClassification::Restricted,
        GraphqlSemanticExport::NeverExport,
    ))
    .expect("internal-only result disclosure");
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        base.entities,
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        base.operations
            .into_iter()
            .chain([health, tags, secret, never_export]),
    )
    .expect("scalar root semantics");
    let sdl = query_sdl().replace(
            "ReadParent(id: ID!): Parent!",
            "ReadParent(id: ID!): Parent!\nHealth: String!\nTags: [String!]!\nSecretStatus: String!\nInternalOnlyStatus: String!",
        );
    let catalog = AiGraphqlQueryCapabilityCatalog::compile(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        &sdl,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("scalar query capabilities");
    assert_eq!(catalog.capabilities().count(), 3);
    assert!(catalog.capabilities().all(|capability| {
        !matches!(
            capability.field_name(),
            "SecretStatus" | "InternalOnlyStatus"
        )
    }));
    let health = catalog
        .capabilities()
        .find(|capability| capability.field_name() == "Health")
        .expect("health capability")
        .compile(json!({ "arguments": {}, "fields": {}, "relationships": {} }))
        .expect("scalar plan");
    assert!(health.descriptor().document.contains("{ Health }"));
    let tags = catalog
        .capabilities()
        .find(|capability| capability.field_name() == "Tags")
        .expect("tags capability")
        .compile(json!({
            "arguments": {}, "fields": {}, "relationships": {}, "maximumItems": 5
        }))
        .expect("bounded scalar-list plan");
    assert!(tags.descriptor().document.contains("{ Tags }"));
    assert_eq!(
        tags.descriptor().maximum_classification,
        DataClassification::Restricted
    );
    tags.disclosure_schema()
        .evaluate(&json!({ "Tags": ["one", "two"] }))
        .expect("bounded scalar list discloses");
}

#[test]
fn capability_capacity_fails_instead_of_omitting_roots() {
    let limits = AiGraphqlQueryCapabilityLimits::new(
        4,
        64,
        64,
        8,
        4096,
        100,
        100,
        64 * 1024,
        1,
        4 * 1024 * 1024,
    )
    .expect("limits");
    let mut semantic = semantic_catalog();
    let duplicate = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Query,
        "AnotherParent",
        "Read another reviewed parent record.",
        Vec::new(),
        GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("operation");
    semantic = GraphqlSemanticCatalog::compose_with_custom(
        semantic.entities.clone(),
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        semantic.operations.into_iter().chain([duplicate]),
    )
    .expect("catalog");
    let sdl = query_sdl().replace(
        "ReadParent(id: ID!): Parent!",
        "ReadParent(id: ID!): Parent!\nAnotherParent: Parent!",
    );
    assert!(matches!(
        AiGraphqlQueryCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &sdl,
            &semantic,
            limits,
        ),
        Err(AiError::InvalidConfiguration(_))
    ));
}

#[test]
fn finished_schema_custom_query_without_semantics_fails_readiness() {
    let sdl = query_sdl().replace(
        "ReadParent(id: ID!): Parent!",
        "ReadParent(id: ID!): Parent!\nUndeclaredCustomRoot: String!",
    );
    assert!(matches!(
        AiGraphqlQueryCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &sdl,
            &semantic_catalog(),
            AiGraphqlQueryCapabilityLimits::default(),
        ),
        Err(AiError::InvalidConfiguration(_))
    ));
}

#[test]
fn generated_aggregate_root_uses_typed_arguments_and_fixed_projection() {
    let semantic = aggregate_semantic_catalog();
    let catalog = AiGraphqlQueryCapabilityCatalog::compile(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        SDL,
        &semantic,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("aggregate capabilities compile");
    let capability = catalog
        .capabilities()
        .find(|capability| capability.is_aggregate())
        .expect("aggregate capability");
    let compiled = capability
        .compile(json!({
            "arguments": {
                "groupBy": ["name"],
                "metrics": [{ "operator": "SUM", "field": "amount" }]
            },
            "maximumItems": 5
        }))
        .expect("aggregate query compiles");
    assert!(
        compiled
            .descriptor()
            .document
            .contains("ParentAggregate(groupBy: $v0, groupLimit: $v1, metrics: $v2)")
    );
    assert!(
        compiled
            .descriptor()
            .document
            .contains("groups { field operator kind value } metrics { field operator kind value }")
    );
    assert_eq!(compiled.variables()["v0"][0], json!("name"));
    assert_eq!(compiled.variables()["v1"], json!(5));
    assert_eq!(compiled.variables()["v2"][0]["operator"], json!("SUM"));
    assert_eq!(
        compiled.descriptor().maximum_classification,
        DataClassification::Restricted
    );
    compiled
        .disclosure_schema()
        .evaluate(&json!({
            "ParentAggregate": [{
                "groups": [{
                    "field": "name", "operator": null, "kind": "TEXT", "value": "A"
                }],
                "metrics": [{
                    "field": "amount", "operator": "SUM", "kind": "INTEGRAL", "value": "42"
                }]
            }]
        }))
        .expect("exact aggregate identities disclose");
    assert_eq!(
        compiled.disclosure_schema().evaluate(&json!({
            "ParentAggregate": [{
                "groups": [{
                    "field": "name", "operator": null, "kind": "TEXT", "value": "A"
                }],
                "metrics": [{
                    "field": "name", "operator": "SUM", "kind": "TEXT", "value": "42"
                }]
            }]
        })),
        Err(graphql_orm_ai_tool_profiles::AiDisclosureError::IdentityMismatch)
    );
}

#[test]
fn snake_aggregate_bound_is_server_injected_and_not_model_selected() {
    for name in ["group_limit", "GROUP_LIMIT"] {
        let sdl = SDL.replace("groupLimit", name);
        let semantic = aggregate_semantic_catalog_bound(name);
        let catalog = AiGraphqlQueryCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").unwrap(),
            &sdl,
            &semantic,
            AiGraphqlQueryCapabilityLimits::default(),
        )
        .expect("canonical aggregate bound spelling compiles");
        let capability = catalog.capabilities().find(|c| c.is_aggregate()).unwrap();
        let mut plan = json!({"arguments": {"groupBy": ["name"], "metrics": [{"operator": "SUM", "field": "amount"}]}, "maximumItems": 5});
        let compiled = capability.compile(plan.clone()).unwrap();
        let prefix = format!("{name}: $");
        let variable = compiled
            .descriptor()
            .document
            .split_once(&prefix)
            .unwrap()
            .1
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .next()
            .unwrap();
        assert_eq!(compiled.variables()[variable], json!(5));
        plan["arguments"][name] = json!(999);
        assert!(capability.compile(plan).is_err());
    }
}

#[test]
fn aggregate_disclosure_uses_only_owning_entity_and_exact_selected_fields() {
    let semantic = aggregate_semantic_catalog();
    let catalog = AiGraphqlQueryCapabilityCatalog::compile(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        SDL,
        &semantic,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("aggregate capabilities compile");
    let capability = catalog
        .capabilities()
        .find(|capability| capability.is_aggregate())
        .expect("aggregate capability");
    let confidential = capability
        .compile(json!({
            "arguments": {
                "groupBy": ["name"],
                "metrics": [{ "operator": "MIN", "field": "name" }]
            },
            "maximumItems": 2
        }))
        .expect("confidential aggregate compiles");
    let restricted = capability
        .compile(json!({
            "arguments": {
                "groupBy": ["name"],
                "metrics": [{ "operator": "SUM", "field": "amount" }]
            },
            "maximumItems": 2
        }))
        .expect("restricted aggregate compiles");
    assert_eq!(
        confidential.descriptor().maximum_classification,
        DataClassification::Confidential
    );
    assert_eq!(
        restricted.descriptor().maximum_classification,
        DataClassification::Restricted
    );
    assert_ne!(
        confidential.plan_fingerprint(),
        restricted.plan_fingerprint()
    );
    assert_ne!(
        confidential.disclosure_schema().fingerprint(),
        restricted.disclosure_schema().fingerprint()
    );
    assert_ne!(
        confidential.descriptor().result_projection,
        restricted.descriptor().result_projection
    );
    confidential
        .disclosure_schema()
        .evaluate(&json!({
            "ParentAggregate": [{
                "groups": [{
                    "field": "name", "operator": null, "kind": "TEXT", "value": "A"
                }],
                "metrics": [{
                    "field": "name", "operator": "MIN", "kind": "TEXT", "value": "A"
                }]
            }]
        }))
        .expect("selected confidential identities disclose");
    assert_eq!(
        confidential.disclosure_schema().evaluate(&json!({
            "ParentAggregate": [{
                "groups": [{
                    "field": "name", "operator": null, "kind": "TEXT", "value": "A"
                }],
                "metrics": [{
                    "field": "amount", "operator": "SUM", "kind": "INTEGRAL", "value": "7"
                }]
            }]
        })),
        Err(graphql_orm_ai_tool_profiles::AiDisclosureError::IdentityMismatch)
    );
}

#[test]
fn server_fixed_object_lists_compile_without_paging_arguments() {
    let mut base = semantic_catalog();
    base.entities.push(GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "SearchDetail".to_owned(),
        description: "One resolver-owned search detail.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![
            scalar_field(
                "type",
                GraphqlSemanticClassification::Internal,
                GraphqlSemanticExport::Exportable,
            ),
            scalar_field(
                "value",
                GraphqlSemanticClassification::Internal,
                GraphqlSemanticExport::Exportable,
            ),
        ]
        .into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    });
    base.entities.push(GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "SearchResult".to_owned(),
        description: "One resolver-owned search hit.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![
            GraphqlSemanticFieldMetadata {
                field_name: "cardNo".to_owned(),
                description: "Public card number.".to_owned(),
                type_ref: named("Int", false),
                selectable: true,
                filter_operators: Vec::new(),
                filter_input: None,
                sortable: false,
                groupable: false,
                aggregate_operators: Vec::new(),
                aggregate_value_kind: None,
                relationship: None,
                classification: GraphqlSemanticClassification::Internal,
                export: GraphqlSemanticExport::Exportable,
                has_field_policy: false,
            },
            scalar_field(
                "cardCode",
                GraphqlSemanticClassification::Internal,
                GraphqlSemanticExport::Exportable,
            ),
            GraphqlSemanticFieldMetadata {
                field_name: "details".to_owned(),
                description: "Resolver-owned details.".to_owned(),
                type_ref: GraphqlSemanticTypeRef::list(
                    false,
                    Some(4),
                    GraphqlSemanticTypeRef::named(
                        "SearchDetail",
                        GraphqlSemanticTypeKind::Object,
                        false,
                    ),
                ),
                selectable: true,
                filter_operators: Vec::new(),
                filter_input: None,
                sortable: false,
                groupable: false,
                aggregate_operators: Vec::new(),
                aggregate_value_kind: None,
                relationship: Some(GraphqlSemanticRelationshipDescriptor {
                    target: "SearchDetail".to_owned(),
                    cardinality: GraphqlSemanticRelationshipCardinality::Many,
                    arguments: Vec::new(),
                    collection_bound: Some(GraphqlSemanticCollectionBound::server_fixed(4)),
                }),
                classification: GraphqlSemanticClassification::Internal,
                export: GraphqlSemanticExport::Exportable,
                has_field_policy: false,
            },
        ]
        .into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    });
    base.entities.push(GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "SearchPayload".to_owned(),
        description: "Bounded resolver-owned search payload.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![
            GraphqlSemanticFieldMetadata {
                field_name: "elapsedMs".to_owned(),
                description: "Resolver elapsed time.".to_owned(),
                type_ref: named("Int", false),
                selectable: true,
                filter_operators: Vec::new(),
                filter_input: None,
                sortable: false,
                groupable: false,
                aggregate_operators: Vec::new(),
                aggregate_value_kind: None,
                relationship: None,
                classification: GraphqlSemanticClassification::Internal,
                export: GraphqlSemanticExport::Exportable,
                has_field_policy: false,
            },
            GraphqlSemanticFieldMetadata {
                field_name: "totalCount".to_owned(),
                description: "Total matching count.".to_owned(),
                type_ref: named("Int", false),
                selectable: true,
                filter_operators: Vec::new(),
                filter_input: None,
                sortable: false,
                groupable: false,
                aggregate_operators: Vec::new(),
                aggregate_value_kind: None,
                relationship: None,
                classification: GraphqlSemanticClassification::Internal,
                export: GraphqlSemanticExport::Exportable,
                has_field_policy: false,
            },
            GraphqlSemanticFieldMetadata {
                field_name: "items".to_owned(),
                description: "Hard-bounded search hits.".to_owned(),
                type_ref: GraphqlSemanticTypeRef::list(
                    false,
                    Some(5),
                    GraphqlSemanticTypeRef::named(
                        "SearchResult",
                        GraphqlSemanticTypeKind::Object,
                        false,
                    ),
                ),
                selectable: true,
                filter_operators: Vec::new(),
                filter_input: None,
                sortable: false,
                groupable: false,
                aggregate_operators: Vec::new(),
                aggregate_value_kind: None,
                relationship: Some(GraphqlSemanticRelationshipDescriptor {
                    target: "SearchResult".to_owned(),
                    cardinality: GraphqlSemanticRelationshipCardinality::Many,
                    arguments: Vec::new(),
                    collection_bound: Some(GraphqlSemanticCollectionBound::server_fixed(5)),
                }),
                classification: GraphqlSemanticClassification::Internal,
                export: GraphqlSemanticExport::Exportable,
                has_field_policy: false,
            },
        ]
        .into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    });
    let search = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Query,
        "SearchCards",
        "Search reviewed card records.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "query".to_owned(),
            description: "Exact public search text.".to_owned(),
            type_ref: named("String", false),
        }],
        GraphqlSemanticTypeRef::named("SearchPayload", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("search operation");
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        base.entities,
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        base.operations.into_iter().chain([search]),
    )
    .expect("search catalogue");
    let sdl = query_sdl().replace(
        "ReadParent(id: ID!): Parent!",
        "ReadParent(id: ID!): Parent!\nSearchCards(query: String!): SearchPayload!",
    ) + r#"
        type SearchPayload { items: [SearchResult!]! elapsedMs: Int! totalCount: Int! }
        type SearchResult { cardNo: Int! cardCode: String! details: [SearchDetail!]! }
        type SearchDetail { type: String! value: String! }
        "#;
    let catalog = AiGraphqlQueryCapabilityCatalog::compile(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        &sdl,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("search capability compiles");
    let capability = catalog
        .capabilities()
        .find(|capability| capability.field_name() == "SearchCards")
        .expect("search capability");
    assert!(
        capability
            .argument_schema()
            .pointer("/properties/relationships/properties/items/properties/maximumItems")
            .is_none()
    );
    let compiled = capability
        .compile(json!({
            "arguments": { "query": "Toby Martin" },
            "fields": { "elapsedMs": true, "totalCount": true },
            "relationships": {
                "items": {
                    "arguments": {},
                    "fields": { "cardCode": true, "cardNo": true },
                    "relationships": {
                        "details": {
                            "arguments": {},
                            "fields": { "type": true, "value": true },
                            "relationships": {}
                        }
                    }
                }
            }
        }))
        .expect("fixed-list plan compiles");
    assert!(compiled.descriptor().document.contains("items {"));
    assert!(!compiled.descriptor().document.contains("page:"));
    compiled
        .disclosure_schema()
        .evaluate(&json!({
            "SearchCards": {
                "elapsedMs": 1,
                "totalCount": 1,
                "items": [{
                    "cardNo": 1,
                    "cardCode": "A",
                    "details": [{"type": "phone", "value": "1"}]
                }]
            }
        }))
        .expect("authoritative fixed ceilings disclose");
    assert!(matches!(
        capability.compile(json!({
            "arguments": { "query": "Toby Martin" },
            "fields": { "elapsedMs": true },
            "relationships": {
                "items": {
                    "arguments": {},
                    "maximumItems": 10,
                    "fields": { "cardNo": true },
                    "relationships": {}
                }
            }
        })),
        Err(AiError::InvalidInput(_))
    ));
}

#[test]
fn capability_signature_is_compact_and_expands_every_named_type() {
    let catalogue = catalog();
    for capability in catalogue.capabilities() {
        let signature = capability.capability_signature().expect("signature");
        assert_eq!(
            &signature.plan_schema().expand().expect("expanded"),
            capability.compact_argument_schema(),
            "the signature is rendered from the unchanged closed schema"
        );
        let summary = signature.summary();
        assert!(
            summary["signature"]
                .as_str()
                .expect("signature text")
                .starts_with(&format!("{}(", capability.field_name()))
        );
        let summary_bytes = serde_json::to_vec(&summary).expect("summary").len();
        let schema_bytes = serde_json::to_vec(capability.compact_argument_schema())
            .expect("schema")
            .len();
        assert!(
            summary_bytes < schema_bytes,
            "{}: {summary_bytes} >= {schema_bytes}",
            capability.field_name()
        );
        for name in signature.type_names() {
            let page = signature
                .describe_type(
                    &name,
                    0,
                    graphql_orm_ai_tool_profiles::AI_CAPABILITY_TYPE_PAGE_MAXIMUM,
                )
                .unwrap_or_else(|| panic!("{name} expands"));
            assert_eq!(page["type"], name.as_str());
        }
        // Every input type the summary names is a GraphQL input type.
        for name in summary["inputTypes"].as_array().into_iter().flatten() {
            assert!(
                !name.as_str().expect("type name").starts_with("Type"),
                "{name} is named after its GraphQL input type"
            );
        }
    }
}

#[test]
fn query_roots_of_one_entity_share_one_entity_capability() {
    let semantics = semantic_catalog();
    let catalogue = catalog();
    let target = GraphqlExecutionTargetId::parse("inventory.graphql").expect("target");
    let index = graphql_orm_ai_tool_profiles::AiCapabilityIndex::compile(
        target,
        catalogue.finished_schema_fingerprint(),
        &semantics,
        Some(&catalogue),
        None,
        None,
        Vec::new(),
        "target-policy-v1",
        graphql_orm_ai_tool_profiles::AiCapabilityIndexLimits::default(),
    )
    .expect("index");
    let roots = catalogue.capabilities().collect::<Vec<_>>();
    let mut entities = BTreeSet::new();
    for root in &roots {
        // Each root keeps its own query entry, identity and fingerprint.
        let entry = index.entry(root.id()).expect("root entry");
        assert_eq!(
            entry.kind,
            graphql_orm_ai_tool_profiles::AiCapabilityKind::GeneratedQuery
        );
        assert_eq!(entry.capability_fingerprint, root.fingerprint());
        assert!(entry.operations.is_empty());
        let Some(entity) = index.entity_entry_of(root.id()) else {
            assert!(entry.entity_name.is_none());
            continue;
        };
        entities.insert(entity.id.clone());
        assert_eq!(
            entity.kind,
            graphql_orm_ai_tool_profiles::AiCapabilityKind::GeneratedEntity
        );
        assert_eq!(entity.entity_name, entry.entity_name);
        assert_eq!(
            entity.operation_shape,
            graphql_orm_ai_tool_profiles::AiCapabilityOperationShape::Entity
        );
        assert!(entity.id.as_str().starts_with("inventory.entity."));
        assert_eq!(
            index.operation_entry(&entity.id, root.field_name()),
            Some(entry)
        );
        // A grouped root is never a discoverable entry of its own.
        assert!(index.entries().all(|listed| &listed.id != root.id()));
    }
    assert!(!entities.is_empty());
    let standalone = roots
        .iter()
        .filter(|root| index.entity_entry_of(root.id()).is_none())
        .count();
    assert_eq!(
        index.entries().len(),
        entities.len() + standalone,
        "the index holds one entry per entity, not one per root"
    );
    assert_eq!(
        index
            .entries()
            .filter(|entry| entry.kind
                == graphql_orm_ai_tool_profiles::AiCapabilityKind::GeneratedEntity)
            .count(),
        entities.len()
    );
    // Deserialization rebuilds the grouped root entries exactly.
    let decoded: graphql_orm_ai_tool_profiles::AiCapabilityIndex =
        serde_json::from_str(&serde_json::to_string(&index).expect("encode")).expect("decode");
    assert_eq!(decoded, index);
    for root in &roots {
        assert_eq!(decoded.entry(root.id()), index.entry(root.id()));
    }
    // An index set resolves grouped roots to their owning index, and the
    // per-root ranking lists roots, never entity entries.
    let set = graphql_orm_ai_tool_profiles::AiCapabilityIndexSet::compile([std::sync::Arc::new(
        index.clone(),
    )])
    .expect("set");
    for root in &roots {
        assert_eq!(
            set.entry(root.id()).map(|(_, entry)| entry),
            index.entry(root.id())
        );
    }
    let query = graphql_orm_ai_tool_profiles::AiCapabilitySearchQuery {
        text: "parent".to_owned(),
        namespace: None,
        kind: Some(graphql_orm_ai_tool_profiles::AiCapabilityKind::GeneratedQuery),
        entity_or_operation: None,
        maximum_results: 32,
    };
    let operations = set.ranked_operation_matches(&query).expect("operations");
    assert!(!operations.is_empty());
    assert!(operations.iter().all(|candidate| {
        candidate.entry().kind == graphql_orm_ai_tool_profiles::AiCapabilityKind::GeneratedQuery
    }));
    let entity_matches = set
        .ranked_matches(&graphql_orm_ai_tool_profiles::AiCapabilitySearchQuery {
            kind: None,
            ..query
        })
        .expect("entities");
    assert!(entity_matches.iter().any(|candidate| {
        candidate.entry().kind == graphql_orm_ai_tool_profiles::AiCapabilityKind::GeneratedEntity
            && candidate.candidate().operations.len() == candidate.entry().operations.len()
    }));
}

#[test]
fn strict_query_roots_offer_only_the_listed_roots() {
    let open = two_root_catalog(AiGraphqlQueryCapabilityOptions::default()).expect("open");
    assert_eq!(
        open.capabilities()
            .map(AiGraphqlQueryCapability::field_name)
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["ParentAggregate", "ReadParent"])
    );

    let strict = two_root_catalog(
        AiGraphqlQueryCapabilityOptions::default()
            .with_strict_query_roots(["ReadParent"])
            .expect("options"),
    )
    .expect("strict");
    let [capability] = strict.capabilities().collect::<Vec<_>>()[..] else {
        panic!("one strict capability expected");
    };
    assert_eq!(capability.field_name(), "ReadParent");
    // Strict mode selects roots; it does not change an admitted root.
    assert_eq!(
        capability.fingerprint(),
        open.capability(capability.id())
            .expect("open root")
            .fingerprint()
    );
    assert_ne!(strict.fingerprint(), open.fingerprint());
    assert!(strict.excluded_capabilities().is_empty());

    let none = two_root_catalog(
        AiGraphqlQueryCapabilityOptions::default()
            .with_strict_query_roots(Vec::<String>::new())
            .expect("options"),
    )
    .expect("empty strict catalogue");
    assert_eq!(none.capabilities().count(), 0);
}

#[test]
fn strict_query_roots_refuse_unknown_and_malformed_names() {
    for root in ["MissingRoot", "readparent"] {
        assert!(matches!(
            two_root_catalog(
                AiGraphqlQueryCapabilityOptions::default()
                    .with_strict_query_roots([root])
                    .expect("options"),
            ),
            Err(AiError::InvalidConfiguration(message))
                if message == "strict query root is not an exportable public Query root"
        ));
    }
    assert!(
        AiGraphqlQueryCapabilityOptions::default()
            .with_strict_query_roots(["Read Parent"])
            .is_err()
    );
}

#[test]
fn strict_query_roots_survive_serialization_and_default_options_are_unchanged() {
    let default =
        serde_json::to_value(AiGraphqlQueryCapabilityOptions::default()).expect("default options");
    assert_eq!(default, json!({"maximumRelationshipArgumentDepth": 8}));
    assert_eq!(
        serde_json::from_value::<AiGraphqlQueryCapabilityOptions>(default)
            .expect("decode")
            .strict_query_roots(),
        None
    );

    let strict = AiGraphqlQueryCapabilityOptions::default()
        .with_strict_query_roots(["ReadParent"])
        .expect("options");
    let encoded = serde_json::to_value(&strict).expect("strict options");
    assert_eq!(encoded["strictQueryRoots"], json!(["ReadParent"]));
    assert_eq!(
        serde_json::from_value::<AiGraphqlQueryCapabilityOptions>(encoded).expect("decode"),
        strict
    );
    assert!(
        serde_json::from_value::<AiGraphqlQueryCapabilityOptions>(json!({
            "maximumRelationshipArgumentDepth": 8,
            "strictQueryRoots": ["not a name"],
        }))
        .is_err()
    );
}

#[test]
fn shared_type_plan_schema_names_graphql_input_types_and_is_lossless() {
    let (sdl, semantics) = input_collision_fixture(false);
    let catalog = input_collision_capabilities(&sdl, &semantics);
    let capability = catalog.capabilities().next().expect("capability");
    let shared = capability.shared_type_plan_schema().expect("shared types");

    assert_eq!(
        &shared.expand().expect("expanded"),
        capability.compact_argument_schema()
    );
    // The scalar filter is used by several fields and defined once,
    // under its GraphQL input type name.
    let filter = shared
        .type_definition("StringFilterInput")
        .expect("named scalar filter");
    assert!(filter["properties"].get("eq").is_some());
    let model_schema = shared.to_model_schema();
    let encoded = serde_json::to_string(&model_schema).expect("model schema");
    assert!(encoded.contains("\"#/types/StringFilterInput\""));
    assert!(
        encoded.len()
            < serde_json::to_string(capability.compact_argument_schema())
                .expect("compact")
                .len()
    );
    assert_eq!(
        model_schema[graphql_orm_ai_tool_profiles::AI_PLAN_SCHEMA_TYPES_KEY]["StringFilterInput"],
        *filter
    );
    // Rendering never touches the fingerprinted contract.
    assert_eq!(
        capability.fingerprint(),
        input_collision_capabilities(&sdl, &semantics)
            .capabilities()
            .next()
            .expect("capability")
            .fingerprint()
    );
}
