//! Black-box tests for custom input disclosure declarations, generated input names, metrics, and search.

use crate::fixtures::*;
use graphql_orm_ai_tool_profiles::*;
use graphql_orm_operation_catalog::{
    GraphqlOperationKind, GraphqlSemanticArgumentDescriptor, GraphqlSemanticCatalog,
    GraphqlSemanticClassification, GraphqlSemanticExport, GraphqlSemanticOperationDescriptor,
    GraphqlSemanticRelationshipCardinality, GraphqlSemanticRelationshipDescriptor,
    GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
};
use serde_json::json;

#[test]
fn undeclared_custom_input_fields_are_neither_described_nor_accepted() {
    let schema = custom_input_lookup_schema(AiGraphqlQueryCapabilityOptions::default());
    // Neither an unprefixed nor an entity-prefixed custom input discloses
    // a field without an explicit declaration.
    assert!(!schema.contains("ownerEmail"), "{schema}");
    assert!(!schema.contains("credential"), "{schema}");

    let (sdl, semantics) = custom_input_fixture();
    let catalog = AiGraphqlQueryCapabilityCatalog::compile(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        &sdl,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("custom lookup capabilities compile");
    let capability = catalog
        .capabilities()
        .find(|capability| capability.field_name() == "LookupParent")
        .expect("lookup capability");
    for arguments in [
        json!({ "input": { "ownerEmail": "someone@example.test" } }),
        json!({ "input": { "name": "reviewed" } }),
        json!({ "scoped": { "name": "reviewed" } }),
    ] {
        assert!(
            capability
                .compile(json!({
                    "arguments": arguments,
                    "fields": { "id": true },
                    "relationships": {}
                }))
                .is_err(),
            "{arguments}"
        );
    }
    capability
        .compile(json!({
            "arguments": {},
            "fields": { "id": true },
            "relationships": {}
        }))
        .expect("the operation remains usable without undeclared input fields");
}

#[test]
fn handwritten_inputs_stay_closed_when_also_reached_by_a_relationship_argument() {
    let (sdl, semantics) = custom_input_fixture();
    let sdl = sdl.replace(
            "          children(page: PageInput): ChildConnection!\n",
            "          children(page: PageInput): ChildConnection!\n          lookupChild(input: LookupInput): Child\n",
        );
    let mut entities = semantics.entities.clone();
    let parent = entities
        .iter_mut()
        .find(|entity| entity.entity_name == "Parent")
        .expect("parent entity");
    let mut fields = parent.fields.to_vec();
    let mut lookup_child = scalar_field(
        "lookupChild",
        GraphqlSemanticClassification::Internal,
        GraphqlSemanticExport::Exportable,
    );
    lookup_child.type_ref =
        GraphqlSemanticTypeRef::named("Child", GraphqlSemanticTypeKind::Object, true);
    lookup_child.relationship = Some(GraphqlSemanticRelationshipDescriptor {
        target: "Child".to_owned(),
        cardinality: GraphqlSemanticRelationshipCardinality::One,
        arguments: vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "input".to_owned(),
            description: "Reviewed lookup criteria.".to_owned(),
            type_ref: GraphqlSemanticTypeRef::named(
                "LookupInput",
                GraphqlSemanticTypeKind::Object,
                true,
            ),
        }],
        collection_bound: None,
    });
    fields.push(lookup_child);
    parent.fields = fields.into_boxed_slice();
    let semantics =
        GraphqlSemanticCatalog::compose_descriptors(entities, semantics.operations.clone())
            .expect("relationship lookup catalogue validates");
    let compile = |options: AiGraphqlQueryCapabilityOptions| {
        AiGraphqlQueryCapabilityCatalog::compile_with_options(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &sdl,
            &semantics,
            AiGraphqlQueryCapabilityLimits::default(),
            options,
        )
        .expect("relationship lookup capabilities compile")
    };
    let schemas = |catalog: &AiGraphqlQueryCapabilityCatalog| {
        catalog
            .capabilities()
            .map(|capability| {
                format!(
                    "{}{}",
                    capability.argument_schema(),
                    capability.compact_argument_schema()
                )
            })
            .collect::<String>()
    };

    // Neither the custom root nor the relationship describes or accepts an
    // undeclared field of the unprefixed handwritten input.
    let closed = compile(AiGraphqlQueryCapabilityOptions::default());
    let described = schemas(&closed);
    assert!(!described.contains("ownerEmail"), "{described}");
    let lookup = closed
        .capabilities()
        .find(|capability| capability.field_name() == "LookupParent")
        .expect("lookup capability");
    assert!(
        lookup
            .compile(json!({
                "arguments": { "input": { "ownerEmail": "someone@example.test" } },
                "fields": { "id": true },
                "relationships": {}
            }))
            .is_err()
    );
    let read = closed
        .capabilities()
        .find(|capability| capability.field_name() == "ReadParent")
        .expect("read capability");
    assert!(
        read.compile(json!({
            "arguments": { "id": "parent-1" },
            "fields": { "id": true },
            "relationships": {
                "lookupChild": {
                    "arguments": { "input": { "ownerEmail": "someone@example.test" } },
                    "fields": { "id": true },
                    "relationships": {}
                }
            }
        }))
        .is_err()
    );

    // The same input is declarable, and only the declared field opens.
    let declared = compile(
        AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
            AiCustomInputDisclosure::new()
                .with_exportable_field("LookupInput", "name")
                .expect("declared field"),
        ),
    );
    let described = schemas(&declared);
    assert!(described.contains("\"name\""), "{described}");
    assert!(!described.contains("ownerEmail"), "{described}");
}

#[test]
fn generated_kind_names_are_handwritten_unless_a_generated_root_reaches_them() {
    // A host-written create input, with no generated create root for the
    // entity, is closed: undeclared required fields fail compilation.
    let (sdl, semantics) = generated_name_fixture(
        "input CreateParentInput { name: String!, ownerEmail: String, password: String! }",
        "CreateParentInput",
    );
    assert!(matches!(
        compile_generated_name_fixture(&sdl, &semantics, AiCustomInputDisclosure::new()),
        Err(AiError::InvalidConfiguration(message))
            if message.contains("required custom input field ") && message.ends_with(" has no declared disclosure")
    ));
    let declared = compile_generated_name_fixture(
        &sdl,
        &semantics,
        AiCustomInputDisclosure::new()
            .with_exportable_field("CreateParentInput", "name")
            .unwrap()
            .with_exportable_field("CreateParentInput", "password")
            .unwrap(),
    )
    .expect("declared create input compiles");
    let described = provision_schema(&declared);
    assert!(described.contains("password"), "{described}");
    assert!(!described.contains("ownerEmail"), "{described}");

    // A host-written aggregate metric input with free string members is
    // not the generated metric contract and discloses nothing undeclared.
    let (sdl, semantics) = generated_name_fixture(
        "input ParentAggregateMetricInput { field: String, operator: String }",
        "ParentAggregateMetricInput",
    );
    let closed = compile_generated_name_fixture(&sdl, &semantics, AiCustomInputDisclosure::new())
        .expect("closed metric input compiles");
    let described = provision_schema(&closed);
    assert!(!described.contains("\"operator\""), "{described}");
    let capability = closed
        .capabilities()
        .find(|capability| capability.field_name() == "ProvisionParent")
        .expect("provisioning capability");
    assert!(
        capability
            .compile(json!({
                "arguments": { "input": { "field": "credential", "operator": "MAX" } },
                "fields": { "id": true },
                "relationships": {}
            }))
            .is_err()
    );
}

#[test]
fn a_declared_operation_that_reaches_no_handwritten_input_is_stale() {
    let (sdl, semantics) = custom_input_fixture();
    assert!(matches!(
        AiGraphqlQueryCapabilityCatalog::compile_with_options(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &sdl,
            &semantics,
            AiGraphqlQueryCapabilityLimits::default(),
            AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
                AiCustomInputDisclosure::new()
                    .with_declared_operation(GraphqlOperationKind::Query, "ReadParent")
                    .unwrap(),
            ),
        ),
        Err(AiError::InvalidConfiguration(message))
            if message == "declared custom operation reaches no handwritten input"
    ));
}

#[test]
fn canonical_metric_inputs_keep_generated_rules_on_every_root() {
    // A custom root sharing the generated aggregate metric input gets the
    // generated rules, never more.
    let custom = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Query,
        "MetricParent",
        "Read one parent through a reviewed metric.",
        metric_root_arguments(),
        GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, true),
        true,
    )
    .expect("custom metric root");
    let (sdl, semantics) = shared_metric_fixture(custom.clone(), None);
    assert_metric_rules(
        &compile_shared_metric(&sdl, &semantics).expect("shared metric compiles"),
        "MetricParent",
    );

    // A non-aggregate generated root using the metric input gets the same
    // rules.
    let listed = generated_root(
        "Parent",
        GraphqlOperationKind::Query,
        "MetricListParent",
        "Read one parent through a reviewed metric.",
        metric_root_arguments(),
        GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, true),
        true,
    )
    .expect("generated metric root");
    let (sdl, semantics) = shared_metric_fixture(listed, None);
    assert_metric_rules(
        &compile_shared_metric(&sdl, &semantics).expect("listed metric compiles"),
        "MetricListParent",
    );

    // A free-form metric shape is not the generated contract, even when a
    // generated aggregate root also uses it: report the host mismatch.
    let (sdl, semantics) = shared_metric_fixture(
        custom,
        Some(
            "input ParentAggregateMetricInput { operator: GraphqlAggregateInputOperator!, field: String }",
        ),
    );
    assert!(matches!(
        compile_shared_metric(&sdl, &semantics),
        Err(AiError::InvalidConfiguration(message))
            if message.contains("ParentAggregateMetricInput.field")
    ));
}

#[test]
fn generated_metric_mismatch_is_a_host_error_with_or_without_a_declaration() {
    let labelled = generated_root(
        "Parent",
        GraphqlOperationKind::Query,
        "LabelledParent",
        "Read one parent through a host-written metric.",
        metric_root_arguments(),
        GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, true),
        true,
    )
    .expect("host-labelled root");
    let (sdl, semantics) = shared_metric_fixture(
        labelled,
        Some("input ParentAggregateMetricInput { operator: String!, field: String }"),
    );
    assert!(matches!(
        compile_shared_metric(&sdl, &semantics),
        Err(AiError::InvalidConfiguration(message))
            if message.contains("ParentAggregateMetricInput.field")
    ));
    let declared = AiGraphqlQueryCapabilityCatalog::compile_with_options(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        &sdl,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
        AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
            AiCustomInputDisclosure::new()
                .with_exportable_field("ParentAggregateMetricInput", "operator")
                .unwrap(),
        ),
    )
    .expect_err("a declaration cannot change a generated contract");
    assert!(
        declared
            .to_string()
            .contains("ParentAggregateMetricInput.field")
    );
}

#[test]
fn generated_where_controls_require_consistent_case() {
    use graphql_orm_operation_catalog::{
        GraphqlSemanticFilterInputMetadata, GraphqlSemanticFilterInputOperator,
        GraphqlSemanticFilterOperator,
    };
    let sdl = format!(
        "{}\ninput ParentWhereInput {{ name: StringEqualsFilter, and: [ParentWhereInput!], Or: [ParentWhereInput!], not: ParentWhereInput }}\ninput StringEqualsFilter {{ eq: String }}",
        query_sdl().replace("ReadParent(id: ID!)", "ReadParent(input: ParentWhereInput)")
    );
    let mut semantics = semantic_catalog();
    let name = semantics
        .entities
        .iter_mut()
        .find(|entity| entity.entity_name == "Parent")
        .unwrap()
        .fields
        .iter_mut()
        .find(|field| field.field_name == "name")
        .unwrap();
    name.filter_operators = vec![GraphqlSemanticFilterOperator::Equal];
    name.filter_input = Some(
        GraphqlSemanticFilterInputMetadata::new(
            GraphqlSemanticTypeRef::named(
                "StringEqualsFilter",
                GraphqlSemanticTypeKind::Object,
                true,
            ),
            named("String", false),
            vec![GraphqlSemanticFilterInputOperator {
                graphql_name: "eq".into(),
                operator: GraphqlSemanticFilterOperator::Equal,
                operand_type: named("String", true),
            }],
            Vec::new(),
        )
        .unwrap(),
    );
    semantics.operations = vec![
        generated_root(
            "Parent",
            GraphqlOperationKind::Query,
            "ReadParent",
            "Read a parent record.",
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "input".into(),
                description: "Parent criteria.".into(),
                type_ref: GraphqlSemanticTypeRef::named(
                    "ParentWhereInput",
                    GraphqlSemanticTypeKind::Object,
                    true,
                ),
            }],
            GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .unwrap(),
    ];
    let semantics =
        GraphqlSemanticCatalog::compose_descriptors(semantics.entities, semantics.operations)
            .unwrap();
    let error =
        compile_shared_metric(&sdl, &semantics).expect_err("generated logical shape mismatch");
    assert!(error.to_string().contains("ParentWhereInput.Or"));
    let error = input_collision_capabilities_with(
        &sdl,
        &semantics,
        AiCustomInputDisclosure::new()
            .with_exportable_field("ParentWhereInput", "name")
            .unwrap(),
    )
    .expect_err("declarations do not change generated shape");
    assert!(error.to_string().contains("ParentWhereInput.Or"));
}

#[test]
fn host_and_generated_search_shapes_report_host_coordinates() {
    for (name, mode, values) in [
        ("HostSearchInput", "HostMode", "PLAIN PHRASE WEB PREFIX"),
        ("SearchInput", "SearchMode", "PLAIN"),
        ("SearchInput", "HostMode", "PLAIN PHRASE WEB PREFIX"),
    ] {
        let definition = format!(
            "input {name} {{ query: String!, mode: {mode}, minScore: Float }} enum {mode} {{ {values} }}"
        );
        let (sdl, semantics) = search_composition(name, &definition, true);
        let error = compile_shared_metric(&sdl, &semantics).expect_err("input contract mismatch");
        let message = error.to_string();
        assert!(message.contains(name));
        assert!(message.contains(if name == "HostSearchInput" {
            "query"
        } else {
            "mode"
        }));
    }
}

#[test]
fn generated_order_enum_mismatches_report_host_coordinates() {
    for suffix in ["OrderByInput", "KeysetOrderByInput"] {
        for required in [false, true] {
            let name = format!("Parent{suffix}");
            let definition = format!(
                "input {name} {{ name: HostSelector{} }} enum HostSelector {{ NAME OWNER_EMAIL }}",
                if required { "!" } else { "" }
            );
            let (sdl, mut semantics) = generated_name_fixture(&definition, &name);
            semantics
                .entities
                .iter_mut()
                .find(|entity| entity.entity_name == "Parent")
                .unwrap()
                .fields
                .iter_mut()
                .find(|field| field.field_name == "name")
                .unwrap()
                .sortable = true;
            let operation = semantics
                .operations
                .iter_mut()
                .find(|operation| operation.field_name == "ProvisionParent")
                .unwrap();
            *operation = generated_root(
                "Parent",
                operation.kind,
                operation.field_name.clone(),
                operation.description.clone(),
                operation.arguments.clone(),
                operation.result_type.clone(),
                true,
            )
            .unwrap();
            let semantics = GraphqlSemanticCatalog::compose_descriptors(
                semantics.entities,
                semantics.operations,
            )
            .unwrap();
            let result =
                compile_generated_name_fixture(&sdl, &semantics, AiCustomInputDisclosure::new());
            let error = result.expect_err("generated order contract mismatch");
            assert!(error.to_string().contains(&format!("{name}.name")));
        }
    }
}

#[test]
fn generated_search_inputs_compile_without_declarations() {
    for (search_type, search_sdl, query, mode) in [
        (
            "RuntimeSearchInput",
            "input RuntimeSearchInput { query: String!, mode: RuntimeSearchMode, minScore: Float }",
            "query",
            "mode",
        ),
        (
            "SearchInput",
            "input SearchInput { Query: String!, Mode: SearchMode, MinScore: Float } enum SearchMode { PLAIN PHRASE WEB PREFIX }",
            "Query",
            "Mode",
        ),
    ] {
        let (sdl, semantics) = search_composition(search_type, search_sdl, true);
        let catalog = compile_shared_metric(&sdl, &semantics)
            .expect("a generated search root compiles without any declaration");
        catalog
            .capabilities()
            .find(|capability| capability.field_name() == "SearchParents")
            .expect("search capability")
            .compile_compact(json!({
                "arguments": { "search": { (query): "bridge", (mode): "PLAIN" } },
                "selections": ["id"],
                "relationshipArguments": {},
                "relationshipMaximumItems": {}
            }))
            .expect("the generated search members are accepted");

        // Reached only by a custom root, the same shape is handwritten.
        let (sdl, semantics) = search_composition(search_type, search_sdl, false);
        assert!(matches!(
            compile_shared_metric(&sdl, &semantics),
            Err(AiError::InvalidConfiguration(message))
                if message.contains("required custom input field ") && message.ends_with(" has no declared disclosure")
        ));
    }

    // An extra member is not the generated shape, even on a generated root.
    let (sdl, semantics) = search_composition(
        "RuntimeSearchInput",
        "input RuntimeSearchInput { query: String!, mode: RuntimeSearchMode, minScore: Float, ownerEmail: String }",
        true,
    );
    assert!(matches!(
        compile_shared_metric(&sdl, &semantics),
        Err(AiError::InvalidConfiguration(message))
            if message.contains("RuntimeSearchInput.ownerEmail")
    ));
}

#[test]
fn declared_custom_input_fields_are_described_and_accepted_exactly() {
    let field_level = AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
        AiCustomInputDisclosure::new()
            .with_exportable_field("LookupInput", "name")
            .expect("declared field"),
    );
    let schema = custom_input_lookup_schema(field_level.clone());
    assert!(schema.contains("\"name\""), "{schema}");
    assert!(!schema.contains("ownerEmail"), "{schema}");
    assert!(!schema.contains("credential"), "{schema}");

    let operation_level = AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
        AiCustomInputDisclosure::new()
            .with_declared_operation(GraphqlOperationKind::Query, "LookupParent")
            .expect("declared operation"),
    );
    let schema = custom_input_lookup_schema(operation_level);
    assert!(schema.contains("ownerEmail"), "{schema}");
    assert!(schema.contains("credential"), "{schema}");

    let (sdl, semantics) = custom_input_fixture();
    let catalog = AiGraphqlQueryCapabilityCatalog::compile_with_options(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        &sdl,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
        field_level.clone(),
    )
    .expect("declared lookup capabilities compile");
    let capability = catalog
        .capabilities()
        .find(|capability| capability.field_name() == "LookupParent")
        .expect("lookup capability");
    capability
        .compile(json!({
            "arguments": { "input": { "name": "reviewed" } },
            "fields": { "id": true },
            "relationships": {}
        }))
        .expect("declared field is accepted");
    assert!(
        capability
            .compile(json!({
                "arguments": { "input": { "ownerEmail": "someone@example.test" } },
                "fields": { "id": true },
                "relationships": {}
            }))
            .is_err()
    );

    // Declarations are exact and fail closed when stale or misdirected.
    for disclosure in [
        AiCustomInputDisclosure::new()
            .with_exportable_field("LookupInput", "missing")
            .expect("well-formed coordinate"),
        AiCustomInputDisclosure::new()
            .with_exportable_field("ParentWhereInput", "name")
            .expect("well-formed coordinate"),
        AiCustomInputDisclosure::new()
            .with_declared_operation(GraphqlOperationKind::Query, "MissingLookup")
            .expect("well-formed coordinate"),
    ] {
        assert!(matches!(
            AiGraphqlQueryCapabilityCatalog::compile_with_options(
                "inventory",
                GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
                &sdl,
                &semantics,
                AiGraphqlQueryCapabilityLimits::default(),
                AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(disclosure),
            ),
            Err(AiError::InvalidConfiguration(_))
        ));
    }
    assert!(
        AiCustomInputDisclosure::new()
            .with_exportable_field("Lookup Input", "name")
            .is_err()
    );

    let encoded = serde_json::to_value(&field_level).expect("options encode");
    assert_eq!(
        encoded,
        json!({
            "maximumRelationshipArgumentDepth": 8,
            "customInputDisclosure": {
                "exportableFields": [{ "inputType": "LookupInput", "field": "name" }]
            }
        })
    );
    assert_eq!(
        serde_json::from_value::<AiGraphqlQueryCapabilityOptions>(encoded).expect("options decode"),
        field_level
    );
    assert_eq!(
        serde_json::to_value(AiGraphqlQueryCapabilityOptions::default())
            .expect("default options encode"),
        json!({ "maximumRelationshipArgumentDepth": 8 })
    );
}
