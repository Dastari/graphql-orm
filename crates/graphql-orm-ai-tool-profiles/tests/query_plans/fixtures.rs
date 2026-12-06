//! Shared GraphQL SDL and semantic catalogue fixtures for query-plan integration tests.

use graphql_orm_ai_tool_profiles::*;
use graphql_orm_operation_catalog::{
    AiMutationExecutionPolicy, GeneratedGraphqlOperationCategory,
    GeneratedGraphqlOperationDescriptor, GraphqlAggregateOperator, GraphqlEntitySemanticMetadata,
    GraphqlOperationArgumentDescriptor, GraphqlOperationCatalog, GraphqlOperationKind,
    GraphqlSemanticArgumentDescriptor, GraphqlSemanticCatalog, GraphqlSemanticClassification,
    GraphqlSemanticCollectionBound, GraphqlSemanticExport, GraphqlSemanticFieldMetadata,
    GraphqlSemanticOperationDescriptor, GraphqlSemanticRelationshipCardinality,
    GraphqlSemanticRelationshipDescriptor, GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
    GraphqlSubscriptionConditionField, GraphqlSubscriptionConditionOperator,
    GraphqlSubscriptionObservationDescriptor, GraphqlSubscriptionReplayMode,
};
use serde_json::{Map, Value, json};

pub(crate) const SDL: &str = r#"
        schema { query: Query, mutation: Mutation }
        type Query {
          ReadParent(id: ID!): Parent!
          ParentAggregate(groupLimit: Int!, groupBy: [String!]!, metrics: [ParentAggregateMetricInput!]!): [AggregateRow!]!
        }
        type Parent {
          id: String!
          name: String!
          amount: Int!
          credential: String!
          children(page: PageInput): ChildConnection!
        }
        type Child { id: String!, label: String! }
        type RestrictedLedger { restrictedTotal: String! }
        type ChildConnection { edges: [ChildEdge!]!, pageInfo: PageInfo! }
        type ChildEdge { node: Child!, cursor: String! }
        type PageInfo { totalCount: Int!, hasNextPage: Boolean! }
        type Mutation {
          CreateParent(input: ParentMutationInput!): Parent!
          UpdateParent(input: ParentMutationInput!): Parent!
          DeleteParent(id: ID!): Parent
          HiddenMutation: String!
        }
        input ParentMutationInput { name: String!, credential: String }
        input PageInput { limit: Int, offset: Int }
        enum GraphqlAggregateInputOperator { COUNT MIN MAX SUM }
        input ParentAggregateMetricInput { operator: GraphqlAggregateInputOperator!, field: ParentAggregateField }
        enum ParentAggregateField { id name amount credential }
        type AggregateRow { groups: [AggregateValue!]!, metrics: [AggregateValue!]! }
        type AggregateValue { field: String, operator: String, kind: String!, value: String }
    "#;

pub(crate) fn named(name: &str, nullable: bool) -> GraphqlSemanticTypeRef {
    GraphqlSemanticTypeRef::named(name, GraphqlSemanticTypeKind::Scalar, nullable)
}

pub(crate) fn scalar_field(
    name: &str,
    classification: GraphqlSemanticClassification,
    export: GraphqlSemanticExport,
) -> GraphqlSemanticFieldMetadata {
    GraphqlSemanticFieldMetadata {
        field_name: name.to_owned(),
        description: format!("Public {name} value."),
        type_ref: named("String", false),
        selectable: true,
        filter_operators: Vec::new(),
        filter_input: None,
        sortable: false,
        groupable: false,
        aggregate_operators: Vec::new(),
        aggregate_value_kind: None,
        relationship: None,
        classification,
        export,
        has_field_policy: false,
    }
}

pub(crate) fn semantic_catalog() -> GraphqlSemanticCatalog {
    let child = GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "Child".to_owned(),
        description: "A bounded child record.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![
            scalar_field(
                "id",
                GraphqlSemanticClassification::Internal,
                GraphqlSemanticExport::Exportable,
            ),
            scalar_field(
                "label",
                GraphqlSemanticClassification::Confidential,
                GraphqlSemanticExport::Exportable,
            ),
        ]
        .into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    };
    let mut name = scalar_field(
        "name",
        GraphqlSemanticClassification::Confidential,
        GraphqlSemanticExport::Exportable,
    );
    name.groupable = true;
    name.aggregate_operators = vec![
        GraphqlAggregateOperator::Count,
        GraphqlAggregateOperator::Min,
        GraphqlAggregateOperator::Max,
    ];
    name.aggregate_value_kind =
        Some(graphql_orm_operation_catalog::GraphqlAggregateValueKind::Text);
    let mut amount = scalar_field(
        "amount",
        GraphqlSemanticClassification::Restricted,
        GraphqlSemanticExport::Exportable,
    );
    amount.type_ref = named("Int", false);
    amount.groupable = true;
    amount.aggregate_operators = vec![
        GraphqlAggregateOperator::Count,
        GraphqlAggregateOperator::Min,
        GraphqlAggregateOperator::Max,
        GraphqlAggregateOperator::Sum,
    ];
    amount.aggregate_value_kind =
        Some(graphql_orm_operation_catalog::GraphqlAggregateValueKind::Integral);
    let parent = GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "Parent".to_owned(),
        description: "A public parent record.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![
            scalar_field(
                "id",
                GraphqlSemanticClassification::Internal,
                GraphqlSemanticExport::Exportable,
            ),
            name,
            amount,
            scalar_field(
                "credential",
                GraphqlSemanticClassification::Secret,
                GraphqlSemanticExport::NeverExport,
            ),
            GraphqlSemanticFieldMetadata {
                field_name: "children".to_owned(),
                description: "Bounded related child records.".to_owned(),
                type_ref: GraphqlSemanticTypeRef::list(
                    false,
                    Some(10),
                    GraphqlSemanticTypeRef::named("Child", GraphqlSemanticTypeKind::Object, false),
                ),
                selectable: true,
                filter_operators: Vec::new(),
                filter_input: None,
                sortable: false,
                groupable: false,
                aggregate_operators: Vec::new(),
                aggregate_value_kind: None,
                relationship: Some(GraphqlSemanticRelationshipDescriptor {
                    target: "Child".to_owned(),
                    cardinality: GraphqlSemanticRelationshipCardinality::Many,
                    arguments: vec![GraphqlSemanticArgumentDescriptor {
                        graphql_name: "page".to_owned(),
                        description: "Bounded relationship page.".to_owned(),
                        type_ref: GraphqlSemanticTypeRef::named(
                            "PageInput",
                            GraphqlSemanticTypeKind::Object,
                            true,
                        ),
                    }],
                    collection_bound: Some(GraphqlSemanticCollectionBound::pageable("page")),
                }),
                classification: GraphqlSemanticClassification::Confidential,
                export: GraphqlSemanticExport::Exportable,
                has_field_policy: true,
            },
        ]
        .into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    };
    let read = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Query,
        "ReadParent",
        "Read one reviewed parent record.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "id".to_owned(),
            description: "Exact public parent identity.".to_owned(),
            type_ref: named("ID", false),
        }],
        GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("custom query is valid");
    GraphqlSemanticCatalog::compose_with_custom(
        [parent, child],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [read],
    )
    .expect("semantic catalogue validates")
}

pub(crate) fn query_sdl() -> String {
    SDL.replace("schema { query: Query, mutation: Mutation }", "schema { query: Query }")
        .replace(
            "          ParentAggregate(groupLimit: Int!, groupBy: [String!]!, metrics: [ParentAggregateMetricInput!]!): [AggregateRow!]!\n",
            "",
        )
        .replace(
            "        type Mutation {\n          CreateParent(input: ParentMutationInput!): Parent!\n          UpdateParent(input: ParentMutationInput!): Parent!\n          DeleteParent(id: ID!): Parent\n          HiddenMutation: String!\n        }\n",
            "",
        )
}

pub(crate) fn catalog() -> AiGraphqlQueryCapabilityCatalog {
    let sdl = query_sdl();
    AiGraphqlQueryCapabilityCatalog::compile(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        &sdl,
        &semantic_catalog(),
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("automatic query capabilities compile")
}

pub(crate) fn aggregate_semantic_catalog() -> GraphqlSemanticCatalog {
    aggregate_semantic_catalog_bound("groupLimit")
}

pub(crate) fn aggregate_semantic_catalog_bound(bound_name: &'static str) -> GraphqlSemanticCatalog {
    let mut base = semantic_catalog();
    base.entities.push(GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "RestrictedLedger".to_owned(),
        description: "An unrelated restricted aggregate entity.".to_owned(),
        default_classification: GraphqlSemanticClassification::Restricted,
        fields: vec![scalar_field(
            "restrictedTotal",
            GraphqlSemanticClassification::Restricted,
            GraphqlSemanticExport::Exportable,
        )]
        .into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    });
    let generated = GeneratedGraphqlOperationDescriptor::generated(
        "tests::Parent",
        "Parent",
        "not_transportable",
        "sqlite",
        GraphqlOperationKind::Query,
        GeneratedGraphqlOperationCategory::Aggregate,
        "ParentAggregate",
        vec![
            GraphqlOperationArgumentDescriptor::generated_with_description(
                bound_name,
                "Positive maximum result groups.",
                "i32",
                "Int!",
            ),
            GraphqlOperationArgumentDescriptor::generated_with_description(
                "groupBy",
                "Reviewed aggregate grouping fields.",
                "Vec<String>",
                "[String!]!",
            ),
            GraphqlOperationArgumentDescriptor::generated_with_description(
                "metrics",
                "Reviewed aggregate metric expressions.",
                "Vec<ParentAggregateMetricInput>",
                "[ParentAggregateMetricInput!]!",
            ),
        ],
        "Vec<AggregateRow>",
        "[AggregateRow!]!",
        "aggregate-test-v1",
    );
    let generated: &'static [GeneratedGraphqlOperationDescriptor] =
        Box::leak(vec![generated].into_boxed_slice());
    GraphqlSemanticCatalog::compose_with_custom(
        base.entities,
        &GraphqlOperationCatalog::compose([(generated, false, false)]),
        base.operations.into_iter().filter(|operation| {
            operation.source
                == graphql_orm_operation_catalog::GraphqlSemanticOperationSource::Custom
        }),
    )
    .expect("aggregate semantic catalogue")
}

pub(crate) fn mutation_semantic_catalog() -> GraphqlSemanticCatalog {
    let base = semantic_catalog();
    let mutation = |field_name: &str,
                    policy: AiMutationExecutionPolicy,
                    argument_name: &str,
                    argument_type: GraphqlSemanticTypeRef,
                    nullable_result: bool| {
        GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Mutation,
            field_name,
            format!("Execute the reviewed {field_name} mutation."),
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: argument_name.to_owned(),
                description: format!("Reviewed {argument_name} value."),
                type_ref: argument_type,
            }],
            GraphqlSemanticTypeRef::named(
                "Parent",
                GraphqlSemanticTypeKind::Object,
                nullable_result,
            ),
            true,
        )
        .expect("custom mutation is valid")
        .with_ai_mutation_execution(policy)
        .expect("mutation policy is valid")
    };
    let hidden = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Mutation,
        "HiddenMutation",
        "Execute one structurally non-exportable mutation.",
        Vec::new(),
        named("String", false),
        true,
    )
    .expect("hidden mutation defaults fail-safe")
    .with_ai_mutation_execution(AiMutationExecutionPolicy::Automatic)
    .expect("hidden mutation policy is valid");
    GraphqlSemanticCatalog::compose_with_custom(
        base.entities,
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [
            mutation(
                "CreateParent",
                AiMutationExecutionPolicy::Automatic,
                "input",
                GraphqlSemanticTypeRef::named(
                    "ParentMutationInput",
                    GraphqlSemanticTypeKind::Object,
                    false,
                ),
                false,
            ),
            mutation(
                "UpdateParent",
                AiMutationExecutionPolicy::ApprovalRequired,
                "input",
                GraphqlSemanticTypeRef::named(
                    "ParentMutationInput",
                    GraphqlSemanticTypeKind::Object,
                    false,
                ),
                false,
            ),
            mutation(
                "DeleteParent",
                AiMutationExecutionPolicy::Prohibited,
                "id",
                named("ID", false),
                true,
            ),
            hidden,
        ],
    )
    .expect("mutation semantic catalogue validates")
}

pub(crate) fn subscription_semantic_catalog(
    replay_mode: GraphqlSubscriptionReplayMode,
) -> GraphqlSemanticCatalog {
    let base = semantic_catalog();
    let subscription = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Subscription,
        "ParentChanged",
        "Observe reviewed parent changes.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "id".to_owned(),
            description: "Optional public parent identity.".to_owned(),
            type_ref: named("ID", true),
        }],
        GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("subscription semantics")
    .with_subscription_observation(GraphqlSubscriptionObservationDescriptor {
        replay_mode,
        maximum_duration_seconds: Some(120),
        maximum_events: Some(20),
        condition_fields: vec![GraphqlSubscriptionConditionField {
            field_name: "id".to_owned(),
            operators: vec![GraphqlSubscriptionConditionOperator::Equal],
        }],
    })
    .expect("observation semantics");
    let hidden = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Subscription,
        "HiddenTick",
        "Observe one structurally non-exportable status tick.",
        Vec::new(),
        named("String", false),
        true,
    )
    .expect("hidden subscription defaults fail-safe")
    .with_subscription_observation(GraphqlSubscriptionObservationDescriptor {
        replay_mode: GraphqlSubscriptionReplayMode::ReplayThenLive,
        maximum_duration_seconds: Some(120),
        maximum_events: Some(20),
        condition_fields: Vec::new(),
    })
    .expect("hidden observation semantics");
    GraphqlSemanticCatalog::compose_with_custom(
        base.entities,
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        base.operations.into_iter().chain([subscription, hidden]),
    )
    .expect("subscription semantic catalogue")
}

pub(crate) fn subscription_sdl() -> String {
    query_sdl().replace(
            "schema { query: Query }",
            "schema { query: Query, subscription: Subscription }\n        type Subscription { ParentChanged(id: ID): Parent!, HiddenTick: String! }",
        )
}

pub(crate) fn input_collision_name(name: &str, pascal: bool) -> String {
    if pascal {
        name.to_owned()
    } else {
        format!("{}{}", name[..1].to_ascii_lowercase(), &name[1..])
    }
}

pub(crate) fn collision_filter_input(
    pascal: bool,
) -> graphql_orm_operation_catalog::GraphqlSemanticFilterInputMetadata {
    use graphql_orm_operation_catalog::{
        GraphqlSemanticFilterInputMetadata, GraphqlSemanticFilterInputOperator,
        GraphqlSemanticFilterOperator,
    };
    GraphqlSemanticFilterInputMetadata::new(
        GraphqlSemanticTypeRef::named("StringFilterInput", GraphqlSemanticTypeKind::Object, true),
        named("String", false),
        vec![
            GraphqlSemanticFilterInputOperator {
                graphql_name: input_collision_name("Eq", pascal),
                operator: GraphqlSemanticFilterOperator::Equal,
                operand_type: named("String", true),
            },
            GraphqlSemanticFilterInputOperator {
                graphql_name: input_collision_name("IsNull", pascal),
                operator: GraphqlSemanticFilterOperator::IsNull,
                operand_type: named("Boolean", true),
            },
        ],
        Vec::new(),
    )
    .unwrap()
}

// Finished SDL with the generated Where/OrderBy/Page/connection shapes.
// No database, framework patch, or consumer-authored catalogue filtering.
pub(crate) fn input_collision_fixture(pascal: bool) -> (String, GraphqlSemanticCatalog) {
    let mut sdl = r#"
            schema { query: Query }
            type Query {
                Subscriptions(@Where@: SubscriptionWhereInput,
                    @OrderBy@: [SubscriptionOrderByInput!], @Page@: PageInput): SubscriptionConnection!
            }
            type SubscriptionConnection { @Edges@: [SubscriptionEdge!]! }
            type SubscriptionEdge { @Node@: Subscription! }
            type Subscription {
                @Id@: String!, @Name@: String!, @CustomerId@: String!, @PlanName@: String!
                @CustomerEmail@: String!, @CustomerName@: String!, @Secret@: String!
                @Customer@: Customer
            }
            type Customer { @Id@: String! }
            type SubscriptionWhere { @CustomerId@: String! }
            input SubscriptionWhereInput {
                @Id@: StringFilterInput, @CustomerId@: StringFilterInput
                @CustomerEmail@: StringFilterInput, @CustomerName@: StringFilterInput
                @Secret@: StringFilterInput
                @And@: [SubscriptionWhereInput!], @Or@: [SubscriptionWhereInput!]
                @Not@: SubscriptionWhereInput
            }
            input CustomerWhereInput { @Id@: StringFilterInput }
            input SubscriptionOrderByInput {
                @CustomerId@: OrderDirection, @CustomerEmail@: OrderDirection
            }
            input StringFilterInput { @Eq@: String, @IsNull@: Boolean }
            input PageInput { @Limit@: Int, @Offset@: Int }
            enum OrderDirection { ASC DESC }
        "#
        .to_owned();
    for name in [
        "Where",
        "OrderBy",
        "Page",
        "Edges",
        "Node",
        "Id",
        "Name",
        "CustomerId",
        "PlanName",
        "CustomerEmail",
        "CustomerName",
        "Secret",
        "Customer",
        "CustomerSome",
        "CustomerIsNull",
        "CustomerCount",
        "And",
        "Or",
        "Not",
        "Eq",
        "IsNull",
        "Limit",
        "Offset",
    ] {
        sdl = sdl.replace(&format!("@{name}@"), &input_collision_name(name, pascal));
    }
    let mut fields = Vec::new();
    for name in [
        "Id",
        "Name",
        "CustomerId",
        "PlanName",
        "CustomerEmail",
        "CustomerName",
        "Secret",
    ] {
        let private = matches!(name, "CustomerEmail" | "CustomerName" | "Secret");
        let mut field = scalar_field(
            &input_collision_name(name, pascal),
            if name == "Secret" {
                GraphqlSemanticClassification::Secret
            } else {
                GraphqlSemanticClassification::Internal
            },
            if private {
                GraphqlSemanticExport::NeverExport
            } else {
                GraphqlSemanticExport::Exportable
            },
        );
        if !matches!(name, "Name" | "PlanName") {
            field.filter_input = Some(collision_filter_input(pascal));
            field.filter_operators = vec![
                graphql_orm_operation_catalog::GraphqlSemanticFilterOperator::Equal,
                graphql_orm_operation_catalog::GraphqlSemanticFilterOperator::IsNull,
            ];
        }
        field.sortable = true;
        fields.push(field);
    }
    fields.push(GraphqlSemanticFieldMetadata {
        field_name: input_collision_name("Customer", pascal),
        description: "Private customer relationship.".to_owned(),
        type_ref: GraphqlSemanticTypeRef::named("Customer", GraphqlSemanticTypeKind::Object, true),
        selectable: true,
        filter_operators: Vec::new(),
        filter_input: None,
        sortable: false,
        groupable: false,
        aggregate_operators: Vec::new(),
        aggregate_value_kind: None,
        relationship: Some(GraphqlSemanticRelationshipDescriptor {
            target: "Customer".to_owned(),
            cardinality: GraphqlSemanticRelationshipCardinality::One,
            arguments: Vec::new(),
            collection_bound: None,
        }),
        classification: GraphqlSemanticClassification::Internal,
        export: GraphqlSemanticExport::NeverExport,
        has_field_policy: true,
    });
    let entity =
        |name: &str, fields: Vec<GraphqlSemanticFieldMetadata>| GraphqlEntitySemanticMetadata {
            generated_input_members: Vec::new(),
            entity_name: name.to_owned(),
            description: format!("Reviewed {name} record."),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: fields.into_boxed_slice(),
            label_fields: Vec::new(),
            record_version: None,
        };
    let operation = generated_root(
        "Subscription",
        GraphqlOperationKind::Query,
        "Subscriptions",
        "Read one bounded subscription page.",
        [
            (
                "Where",
                GraphqlSemanticTypeRef::named(
                    "SubscriptionWhereInput",
                    GraphqlSemanticTypeKind::Object,
                    true,
                ),
            ),
            (
                "OrderBy",
                GraphqlSemanticTypeRef::list(
                    true,
                    None,
                    GraphqlSemanticTypeRef::named(
                        "SubscriptionOrderByInput",
                        GraphqlSemanticTypeKind::Object,
                        false,
                    ),
                ),
            ),
            (
                "Page",
                GraphqlSemanticTypeRef::named("PageInput", GraphqlSemanticTypeKind::Object, true),
            ),
        ]
        .into_iter()
        .map(|(name, type_ref)| GraphqlSemanticArgumentDescriptor {
            graphql_name: input_collision_name(name, pascal),
            description: format!("Typed {name} argument."),
            type_ref,
        })
        .collect(),
        GraphqlSemanticTypeRef::named(
            "SubscriptionConnection",
            GraphqlSemanticTypeKind::Object,
            false,
        ),
        true,
    )
    .expect("subscription list semantics");
    let mut customer_id = scalar_field(
        &input_collision_name("Id", pascal),
        GraphqlSemanticClassification::Internal,
        GraphqlSemanticExport::Exportable,
    );
    customer_id.filter_input = Some(collision_filter_input(pascal));
    customer_id.filter_operators = vec![
        graphql_orm_operation_catalog::GraphqlSemanticFilterOperator::Equal,
        graphql_orm_operation_catalog::GraphqlSemanticFilterOperator::IsNull,
    ];
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [
            entity("Subscription", fields),
            entity("Customer", vec![customer_id]),
            // A longer entity prefix must not steal SubscriptionWhereInput.
            entity(
                "SubscriptionWhere",
                vec![scalar_field(
                    &input_collision_name("CustomerId", pascal),
                    GraphqlSemanticClassification::Internal,
                    GraphqlSemanticExport::NeverExport,
                )],
            ),
        ],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [operation],
    )
    .expect("input collision semantics");
    (sdl, semantics)
}

pub(crate) fn input_collision_capabilities(
    sdl: &str,
    semantics: &GraphqlSemanticCatalog,
) -> AiGraphqlQueryCapabilityCatalog {
    AiGraphqlQueryCapabilityCatalog::compile(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        sdl,
        semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("input collision capabilities")
}

pub(crate) fn input_collision_capabilities_with(
    sdl: &str,
    semantics: &GraphqlSemanticCatalog,
    disclosure: AiCustomInputDisclosure,
) -> Result<AiGraphqlQueryCapabilityCatalog, AiError> {
    AiGraphqlQueryCapabilityCatalog::compile_with_options(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        sdl,
        semantics,
        AiGraphqlQueryCapabilityLimits::default(),
        AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(disclosure),
    )
}

pub(crate) fn input_collision_plan(pascal: bool) -> Value {
    let selections =
        ["Id", "Name", "CustomerId", "PlanName"].map(|name| input_collision_name(name, pascal));
    json!({
        "arguments": {
            (input_collision_name("Where", pascal)): {
                (input_collision_name("CustomerId", pascal)): {
                    (input_collision_name("Eq", pascal)): "customer-1"
                }
            }
        },
        "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": selections,
        "maximumItems": 1
    })
}

/// Builds a generated root of `entity`. Fixtures standing in for
/// generated roots must be generated: a generated-kind input name is
/// generated only when that entity's generated operations reach it.
pub(crate) fn generated_root(
    entity: &str,
    kind: GraphqlOperationKind,
    field_name: impl Into<String>,
    description: impl Into<String>,
    arguments: Vec<GraphqlSemanticArgumentDescriptor>,
    result_type: GraphqlSemanticTypeRef,
    has_authorization_policy: bool,
) -> Result<GraphqlSemanticOperationDescriptor, graphql_orm_operation_catalog::GraphqlSemanticError>
{
    GraphqlSemanticOperationDescriptor::generated(
        kind,
        GeneratedGraphqlOperationCategory::List,
        entity,
        field_name,
        description,
        arguments,
        result_type,
        has_authorization_policy,
    )
}

pub(crate) fn input_collision_recompose(
    semantics: GraphqlSemanticCatalog,
) -> GraphqlSemanticCatalog {
    let operations = semantics.operations.into_iter().map(|operation| {
        match operation.generated_entity_name.clone() {
            Some(entity)
                if operation.source
                    == graphql_orm_operation_catalog::GraphqlSemanticOperationSource::Generated =>
            {
                generated_root(
                    &entity,
                    operation.kind,
                    operation.field_name,
                    operation.description,
                    operation.arguments,
                    operation.result_type,
                    operation.has_authorization_policy,
                )
            }
            _ => GraphqlSemanticOperationDescriptor::custom(
                operation.kind,
                operation.field_name,
                operation.description,
                operation.arguments,
                operation.result_type,
                operation.has_authorization_policy,
            ),
        }
        .expect("rebind changed operation arguments")
    });
    GraphqlSemanticCatalog::compose_with_custom(
        semantics.entities,
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        operations,
    )
    .expect("rebound canonical semantics")
}

pub(crate) fn input_collision_nested_plan(compact: &Value) -> Value {
    json!({
        "arguments": compact["arguments"],
        "fields": compact["selections"].as_array().unwrap().iter()
            .map(|field| (field.as_str().unwrap().to_owned(), json!(true)))
            .collect::<Map<_, _>>(),
        "relationships": {},
        "maximumItems": compact["maximumItems"]
    })
}

pub(crate) fn assert_input_collision_plan_pair(
    capability: &AiGraphqlQueryCapability,
    plan: Value,
    variables: Value,
    document_suffix: &str,
) {
    let compact = capability
        .compile_compact(plan.clone())
        .expect("compact plan");
    let nested = capability
        .compile(input_collision_nested_plan(&plan))
        .expect("nested plan");
    for compiled in [&compact, &nested] {
        assert_eq!(compiled.variables(), &variables);
        assert_eq!(
            compiled.descriptor().document,
            format!(
                "query AiQuery_{}{}",
                &compiled.plan_fingerprint()[..20],
                document_suffix
            )
        );
    }
}

pub(crate) fn custom_input_fixture() -> (String, GraphqlSemanticCatalog) {
    let sdl = query_sdl()
            .replace(
                "          ReadParent(id: ID!): Parent!\n",
                "          ReadParent(id: ID!): Parent!\n          LookupParent(input: LookupInput, scoped: ParentLookupInput): Parent\n",
            )
            .replace(
                "        input PageInput { limit: Int, offset: Int }\n",
                "        input PageInput { limit: Int, offset: Int }\n        input LookupInput { name: String, ownerEmail: String }\n        input ParentLookupInput { name: String, credential: String }\n",
            );
    let mut semantics = semantic_catalog();
    let lookup = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Query,
        "LookupParent",
        "Look up one reviewed parent record.",
        vec![
            GraphqlSemanticArgumentDescriptor {
                graphql_name: "input".to_owned(),
                description: "Reviewed lookup criteria.".to_owned(),
                type_ref: GraphqlSemanticTypeRef::named(
                    "LookupInput",
                    GraphqlSemanticTypeKind::Object,
                    true,
                ),
            },
            GraphqlSemanticArgumentDescriptor {
                graphql_name: "scoped".to_owned(),
                description: "Reviewed scoped lookup criteria.".to_owned(),
                type_ref: GraphqlSemanticTypeRef::named(
                    "ParentLookupInput",
                    GraphqlSemanticTypeKind::Object,
                    true,
                ),
            },
        ],
        GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, true),
        true,
    )
    .expect("custom lookup is valid");
    semantics.operations.push(lookup);
    let semantics =
        GraphqlSemanticCatalog::compose_descriptors(semantics.entities, semantics.operations)
            .expect("custom lookup catalogue validates");
    (sdl, semantics)
}

pub(crate) fn custom_input_lookup_schema(options: AiGraphqlQueryCapabilityOptions) -> String {
    let (sdl, semantics) = custom_input_fixture();
    let catalog = AiGraphqlQueryCapabilityCatalog::compile_with_options(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        &sdl,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
        options,
    )
    .expect("custom lookup capabilities compile");
    let capability = catalog
        .capabilities()
        .find(|capability| capability.field_name() == "LookupParent")
        .expect("lookup capability");
    format!(
        "{}{}",
        capability.argument_schema(),
        capability.compact_argument_schema()
    )
}

/// A custom root over `Parent` taking one host-written input whose name
/// matches a generated input kind, with no generated root reaching it.
pub(crate) fn generated_name_fixture(
    input_sdl: &str,
    input_type: &str,
) -> (String, GraphqlSemanticCatalog) {
    // Drop the shared fixture's own definition of the same name.
    let sdl = query_sdl()
            .replace(
                "        input ParentAggregateMetricInput { operator: GraphqlAggregateInputOperator!, field: ParentAggregateField }\n",
                "",
            )
            .replace(
                "          ReadParent(id: ID!): Parent!\n",
                &format!(
                    "          ReadParent(id: ID!): Parent!\n          ProvisionParent(input: {input_type}!): Parent\n"
                ),
            )
            .replace(
                "        input PageInput { limit: Int, offset: Int }\n",
                &format!("        input PageInput {{ limit: Int, offset: Int }}\n        {input_sdl}\n"),
            );
    let mut semantics = semantic_catalog();
    semantics.operations.push(
        GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Query,
            "ProvisionParent",
            "Provision one reviewed parent record.",
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "input".to_owned(),
                description: "Host-written provisioning input.".to_owned(),
                type_ref: GraphqlSemanticTypeRef::named(
                    input_type,
                    GraphqlSemanticTypeKind::Object,
                    false,
                ),
            }],
            GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, true),
            true,
        )
        .expect("custom provisioning root"),
    );
    let semantics =
        GraphqlSemanticCatalog::compose_descriptors(semantics.entities, semantics.operations)
            .expect("generated-name catalogue validates");
    (sdl, semantics)
}

pub(crate) fn compile_generated_name_fixture(
    sdl: &str,
    semantics: &GraphqlSemanticCatalog,
    disclosure: AiCustomInputDisclosure,
) -> Result<AiGraphqlQueryCapabilityCatalog, AiError> {
    AiGraphqlQueryCapabilityCatalog::compile_with_options(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        sdl,
        semantics,
        AiGraphqlQueryCapabilityLimits::default(),
        AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(disclosure),
    )
}

pub(crate) fn provision_schema(catalog: &AiGraphqlQueryCapabilityCatalog) -> String {
    let capability = catalog
        .capabilities()
        .find(|capability| capability.field_name() == "ProvisionParent")
        .expect("provisioning capability");
    format!(
        "{}{}",
        capability.argument_schema(),
        capability.compact_argument_schema()
    )
}

/// The aggregate fixture plus one extra root over `Parent` taking
/// `ParentAggregateMetricInput`, optionally with a replaced input shape.
pub(crate) fn shared_metric_fixture(
    extra: GraphqlSemanticOperationDescriptor,
    metric_input: Option<&str>,
) -> (String, GraphqlSemanticCatalog) {
    let mut sdl = SDL.replace(
            "          ReadParent(id: ID!): Parent!\n",
            &format!(
                "          ReadParent(id: ID!): Parent!\n          {}(metric: ParentAggregateMetricInput!): Parent\n",
                extra.field_name
            ),
        );
    if let Some(metric_input) = metric_input {
        sdl = sdl.replace(
                "        input ParentAggregateMetricInput { operator: GraphqlAggregateInputOperator!, field: ParentAggregateField }\n",
                &format!("        {metric_input}\n"),
            );
    }
    let mut semantics = aggregate_semantic_catalog();
    semantics.operations.push(extra);
    let semantics =
        GraphqlSemanticCatalog::compose_descriptors(semantics.entities, semantics.operations)
            .expect("shared metric catalogue validates");
    (sdl, semantics)
}

pub(crate) fn metric_root_arguments() -> Vec<GraphqlSemanticArgumentDescriptor> {
    vec![GraphqlSemanticArgumentDescriptor {
        graphql_name: "metric".to_owned(),
        description: "One reviewed aggregate expression.".to_owned(),
        type_ref: GraphqlSemanticTypeRef::named(
            "ParentAggregateMetricInput",
            GraphqlSemanticTypeKind::Object,
            false,
        ),
    }]
}

pub(crate) fn compile_shared_metric(
    sdl: &str,
    semantics: &GraphqlSemanticCatalog,
) -> Result<AiGraphqlQueryCapabilityCatalog, AiError> {
    AiGraphqlQueryCapabilityCatalog::compile(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        sdl,
        semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
}

pub(crate) fn assert_metric_rules(catalog: &AiGraphqlQueryCapabilityCatalog, root: &str) {
    let capability = catalog
        .capabilities()
        .find(|capability| capability.field_name() == root)
        .expect("metric root capability");
    let described = format!(
        "{}{}",
        capability.argument_schema(),
        capability.compact_argument_schema()
    );
    assert!(!described.contains("credential"), "{described}");
    let plan = |metric: Value| {
        json!({
            "arguments": { "metric": metric },
            "fields": { "id": true },
            "relationships": {}
        })
    };
    capability
        .compile(plan(json!({ "operator": "SUM", "field": "amount" })))
        .expect("an exportable field with a supported operator compiles");
    for metric in [
        json!({ "operator": "MAX", "field": "credential" }),
        json!({ "operator": "SUM", "field": "name" }),
        json!({ "operator": "SUM" }),
    ] {
        assert!(
            capability.compile(plan(metric.clone())).is_err(),
            "{root} accepted {metric}"
        );
    }
}

/// A runtime-schema-style search composition: one root over `Parent`
/// taking a search input of the given SDL definition.
pub(crate) fn search_composition(
    search_type: &str,
    search_sdl: &str,
    generated: bool,
) -> (String, GraphqlSemanticCatalog) {
    let sdl = query_sdl()
            .replace(
                "          ReadParent(id: ID!): Parent!\n",
                &format!(
                    "          ReadParent(id: ID!): Parent!\n          SearchParents(search: {search_type}!): Parent\n"
                ),
            )
            .replace(
                "        input PageInput { limit: Int, offset: Int }\n",
                &format!(
                    "        input PageInput {{ limit: Int, offset: Int }}\n        {search_sdl}\n        enum RuntimeSearchMode {{ PLAIN PHRASE WEB PREFIX }}\n"
                ),
            );
    let arguments = vec![GraphqlSemanticArgumentDescriptor {
        graphql_name: "search".to_owned(),
        description: "Full-text search of one collection.".to_owned(),
        type_ref: GraphqlSemanticTypeRef::named(
            search_type,
            GraphqlSemanticTypeKind::Object,
            false,
        ),
    }];
    let result = GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, true);
    let operation = if generated {
        generated_root(
            "Parent",
            GraphqlOperationKind::Query,
            "SearchParents",
            "Search reviewed parent records.",
            arguments,
            result,
            true,
        )
    } else {
        GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Query,
            "SearchParents",
            "Search reviewed parent records.",
            arguments,
            result,
            true,
        )
    }
    .expect("search root");
    let mut semantics = semantic_catalog();
    semantics.operations.push(operation);
    let semantics =
        GraphqlSemanticCatalog::compose_descriptors(semantics.entities, semantics.operations)
            .expect("search catalogue validates");
    (sdl, semantics)
}

pub(crate) fn two_root_catalog(
    options: AiGraphqlQueryCapabilityOptions,
) -> Result<AiGraphqlQueryCapabilityCatalog, AiError> {
    AiGraphqlQueryCapabilityCatalog::compile_with_options(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &SDL.replace("schema { query: Query, mutation: Mutation }", "schema { query: Query }")
                .replace(
                    "        type Mutation {\n          CreateParent(input: ParentMutationInput!): Parent!\n          UpdateParent(input: ParentMutationInput!): Parent!\n          DeleteParent(id: ID!): Parent\n          HiddenMutation: String!\n        }\n",
                    "",
                ),
            &aggregate_semantic_catalog(),
            AiGraphqlQueryCapabilityLimits::default(),
            options,
        )
}
