//! White-box unit tests for `query_plans` internals.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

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
use sha2::{Digest, Sha256};

use crate::{
    AiError, DataClassification, GraphqlExecutionTargetId, GraphqlOperationContract,
    canonical_json::{canonical_json_bytes, json_byte_len},
    execution::ValidatedSemanticCatalog,
};

use super::*;

const SDL: &str = r#"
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

fn named(name: &str, nullable: bool) -> GraphqlSemanticTypeRef {
    GraphqlSemanticTypeRef::named(name, GraphqlSemanticTypeKind::Scalar, nullable)
}

fn scalar_field(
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

fn semantic_catalog() -> GraphqlSemanticCatalog {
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

fn query_sdl() -> String {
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

fn catalog() -> AiGraphqlQueryCapabilityCatalog {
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

fn aggregate_semantic_catalog() -> GraphqlSemanticCatalog {
    aggregate_semantic_catalog_bound("groupLimit")
}

fn aggregate_semantic_catalog_bound(bound_name: &'static str) -> GraphqlSemanticCatalog {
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

fn mutation_semantic_catalog() -> GraphqlSemanticCatalog {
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

fn subscription_semantic_catalog(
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

fn subscription_sdl() -> String {
    query_sdl().replace(
            "schema { query: Query }",
            "schema { query: Query, subscription: Subscription }\n        type Subscription { ParentChanged(id: ID): Parent!, HiddenTick: String! }",
        )
}

fn input_collision_name(name: &str, pascal: bool) -> String {
    if pascal {
        name.to_owned()
    } else {
        format!("{}{}", name[..1].to_ascii_lowercase(), &name[1..])
    }
}

fn collision_filter_input(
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
fn input_collision_fixture(pascal: bool) -> (String, GraphqlSemanticCatalog) {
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

fn input_collision_capabilities(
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

fn input_collision_capabilities_with(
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

fn input_collision_plan(pascal: bool) -> Value {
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
fn generated_root(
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

fn input_collision_recompose(semantics: GraphqlSemanticCatalog) -> GraphqlSemanticCatalog {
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

fn input_collision_nested_plan(compact: &Value) -> Value {
    json!({
        "arguments": compact["arguments"],
        "fields": compact["selections"].as_array().unwrap().iter()
            .map(|field| (field.as_str().unwrap().to_owned(), json!(true)))
            .collect::<Map<_, _>>(),
        "relationships": {},
        "maximumItems": compact["maximumItems"]
    })
}

fn assert_input_collision_plan_pair(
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

fn json_codec_capability(limits: AiGraphqlQueryCapabilityLimits) -> AiGraphqlQueryCapability {
    use graphql_orm_operation_catalog::{
        GraphqlSemanticFilterInputMetadata, GraphqlSemanticFilterInputOperator,
        GraphqlSemanticFilterOperator::*,
    };
    let names = [
        ("equals", SpatialEquals),
        ("disjoint", SpatialDisjoint),
        ("intersects", SpatialIntersects),
        ("touches", SpatialTouches),
        ("crosses", SpatialCrosses),
        ("within", SpatialWithin),
        ("contains", SpatialContains),
        ("overlaps", SpatialOverlaps),
    ];
    let mut sdl = String::from(
        "schema { query: Query } scalar JSON scalar RuntimeJson scalar Opaque \
            type Query { GetSpatialRecord(where: SpatialRecordWhereInput, runtimeText: RuntimeJson, opaque: Opaque, unprovenJson: JSON): SpatialRecord! } \
            type SpatialRecord { id: String!, location: JSON! } \
            input SpatialRecordWhereInput { location: SpatialFilter } input SpatialFilter { isNull: Boolean ",
    );
    for (name, _) in names {
        sdl.push_str(&format!("{name}: JSON "));
    }
    sdl.push('}');
    let mut operators = names
        .into_iter()
        .map(|(name, operator)| GraphqlSemanticFilterInputOperator {
            graphql_name: name.into(),
            operator,
            operand_type: named("JSON", true),
        })
        .collect::<Vec<_>>();
    operators.push(GraphqlSemanticFilterInputOperator {
        graphql_name: "isNull".into(),
        operator: IsNull,
        operand_type: named("Boolean", true),
    });
    let input = GraphqlSemanticFilterInputMetadata::new(
        GraphqlSemanticTypeRef::named("SpatialFilter", GraphqlSemanticTypeKind::Object, true),
        named("JSON", false),
        operators,
        Vec::new(),
    )
    .unwrap();
    let mut location = scalar_field(
        "location",
        GraphqlSemanticClassification::Internal,
        GraphqlSemanticExport::Exportable,
    );
    location.type_ref = named("JSON", false);
    location.filter_operators = input
        .operators
        .iter()
        .map(|op| op.operator)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    location.filter_input = Some(input);
    let arguments = [
        (
            "where",
            "SpatialRecordWhereInput",
            GraphqlSemanticTypeKind::Object,
        ),
        (
            "runtimeText",
            "RuntimeJson",
            GraphqlSemanticTypeKind::Scalar,
        ),
        ("opaque", "Opaque", GraphqlSemanticTypeKind::Scalar),
        ("unprovenJson", "JSON", GraphqlSemanticTypeKind::Scalar),
    ]
    .into_iter()
    .map(|(name, ty, kind)| GraphqlSemanticArgumentDescriptor {
        graphql_name: name.into(),
        description: "Explicit typed argument.".into(),
        type_ref: GraphqlSemanticTypeRef::named(ty, kind, true),
    })
    .collect();
    let operation = generated_root(
        "SpatialRecord",
        GraphqlOperationKind::Query,
        "GetSpatialRecord",
        "Read the public record.",
        arguments,
        GraphqlSemanticTypeRef::named("SpatialRecord", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .unwrap();
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [GraphqlEntitySemanticMetadata {
            generated_input_members: Vec::new(),
            entity_name: "SpatialRecord".into(),
            description: "Public spatial record.".into(),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: vec![
                scalar_field(
                    "id",
                    GraphqlSemanticClassification::Internal,
                    GraphqlSemanticExport::Exportable,
                ),
                location,
            ]
            .into_boxed_slice(),
            label_fields: Vec::new(),
            record_version: None,
        }],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [operation],
    )
    .unwrap();
    AiGraphqlQueryCapabilityCatalog::compile(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").unwrap(),
        &sdl,
        &semantics,
        limits,
    )
    .unwrap()
    .capabilities()
    .next()
    .unwrap()
    .clone()
}

fn assert_json_codec_admission(
    capability: &AiGraphqlQueryCapability,
    value: &Value,
    accepted: bool,
) {
    let arguments = json!({"where": {"location": {"intersects": value}}});
    let compact = capability.compile_compact(json!({"arguments": arguments, "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": ["id"]}));
    let nested = capability
        .compile(json!({"arguments": arguments, "fields": {"id": true}, "relationships": {}}));
    assert_eq!(compact.is_ok(), accepted);
    assert_eq!(nested.is_ok(), accepted);
    if accepted {
        let compact = compact.unwrap();
        let nested = nested.unwrap();
        assert_eq!(compact.variables(), &json!({"v0": arguments["where"]}));
        assert_eq!(compact.variables(), nested.variables());
        for plan in [&compact, &nested] {
            let schema = &plan.descriptor().argument_schema;
            assert!(schema.get("$defs").is_some());
            assert!(schema["properties"]["v0"].get("$defs").is_none());
            assert!(
                jsonschema::validator_for(schema)
                    .unwrap()
                    .is_valid(plan.variables())
            );
        }
        assert_eq!(
            compact.descriptor().document,
            format!(
                "query AiQuery_{}($v0: SpatialRecordWhereInput) {{ GetSpatialRecord(where: $v0) {{ id }} }}",
                &compact.plan_fingerprint()[..20]
            )
        );
    }
    let root = capability
        .schema
        .operation_root_field(GraphqlOperationKind::Query, "GetSpatialRecord")
        .unwrap();
    let mut context = CompileContext::new(capability);
    assert_eq!(
        context
            .compile_arguments(
                &root.arguments,
                &capability.operation.arguments,
                arguments.as_object().unwrap(),
                None,
                false,
                false,
                None,
                None,
                None,
            )
            .is_ok(),
        accepted
    );
    if !accepted {
        assert!(context.variables.is_empty());
    }
}

fn compile_shared_metric(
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

fn colliding_aggregate_fixture() -> (String, GraphqlSemanticCatalog) {
    let sdl = SDL
        .replace(
            "          name: String!\n",
            "          name: String!\n          NAME: String!\n",
        )
        .replace(
            "enum ParentAggregateField { id name amount credential }",
            "enum ParentAggregateField { id name NAME amount credential }",
        );
    let mut semantics = aggregate_semantic_catalog();
    let parent = semantics
        .entities
        .iter_mut()
        .find(|entity| entity.entity_name == "Parent")
        .expect("parent entity");
    let mut fields = parent.fields.to_vec();
    let mut private = scalar_field(
        "NAME",
        GraphqlSemanticClassification::Secret,
        GraphqlSemanticExport::NeverExport,
    );
    private.groupable = true;
    private.aggregate_operators = vec![GraphqlAggregateOperator::Count];
    private.aggregate_value_kind =
        Some(graphql_orm_operation_catalog::GraphqlAggregateValueKind::Text);
    let position = fields
        .iter()
        .position(|field| field.field_name == "name")
        .expect("name field");
    fields.insert(position + 1, private);
    parent.fields = fields.into_boxed_slice();
    let semantics =
        GraphqlSemanticCatalog::compose_descriptors(semantics.entities, semantics.operations)
            .expect("colliding aggregate catalogue validates");
    (sdl, semantics)
}

/// Sets the provider-contract ceiling for the current test thread.
struct ProviderSchemaCeiling;

impl ProviderSchemaCeiling {
    fn set(maximum: usize) -> Self {
        PROVIDER_SCHEMA_BYTES_OVERRIDE.with(|value| value.set(Some(maximum)));
        Self
    }
}

impl Drop for ProviderSchemaCeiling {
    fn drop(&mut self) {
        PROVIDER_SCHEMA_BYTES_OVERRIDE.with(|value| value.set(None));
    }
}

fn compact_bytes(capability: &AiGraphqlQueryCapability) -> usize {
    serde_json::to_vec(capability.compact_argument_schema())
        .expect("schema")
        .len()
}

fn two_root_catalog(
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

fn relation_filter_sdl(entities: usize, degree: usize, mark_last_transient: bool) -> String {
    let mut sdl = String::from(
        "directive @transientInput on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION\n\
             input StringFilter { eq: String ne: String in: [String!] }\n",
    );
    for i in 0..entities {
        let extra = if mark_last_transient && i + 1 == entities {
            "  transientNote: String @transientInput\n"
        } else {
            ""
        };
        sdl.push_str(&format!(
                "input E{i}WhereInput {{\n  id: StringFilter\n{extra}  and: [E{i}WhereInput!]\n  or: [E{i}WhereInput!]\n  not: E{i}WhereInput\n"
            ));
        for step in 1..=degree {
            let j = (i + step * 7 + step * step) % entities;
            if j != i {
                sdl.push_str(&format!("  rel{step}: [E{j}WhereInput!]\n"));
            }
        }
        sdl.push_str("}\n");
        sdl.push_str(&format!("type E{i} {{ id: ID! }}\n"));
    }
    sdl.push_str("type Query {\n");
    for i in 0..entities {
        sdl.push_str(&format!("  e{i}s(where: E{i}WhereInput): [E{i}!]!\n"));
    }
    sdl.push_str("}\n");
    sdl
}

#[test]
fn query_catalogue_validates_filter_roles_once() {
    FILTER_ROLE_VALIDATIONS.with(|count| count.set(0));
    let catalogue =
        two_root_catalog(AiGraphqlQueryCapabilityOptions::default()).expect("catalogue");
    assert_eq!(catalogue.capabilities().count(), 2);
    assert_eq!(FILTER_ROLE_VALIDATIONS.with(std::cell::Cell::get), 1);
}

#[test]
fn compact_selection_allowlist_stays_within_provider_limits_for_wide_graphs() {
    const LEVELS: usize = 4;
    const RELATIONSHIPS_PER_LEVEL: usize = 5;
    const SCALARS_PER_ENTITY: usize = 16;

    let mut sdl = String::from("schema { query: Query }\ntype Query { ReadRoot: Level0! }\n");
    let mut entities = Vec::new();
    for level in 0..LEVELS {
        let entity_name = format!("Level{level}");
        sdl.push_str(&format!("type {entity_name} {{\n"));
        let mut fields = Vec::new();
        for scalar in 0..SCALARS_PER_ENTITY {
            let name = format!("value{scalar}");
            sdl.push_str(&format!("  {name}: String!\n"));
            let mut field = scalar_field(
                &name,
                GraphqlSemanticClassification::Internal,
                GraphqlSemanticExport::Exportable,
            );
            field.description = format!("Public {name} value. {}", "x".repeat(900));
            fields.push(field);
        }
        if level + 1 < LEVELS {
            for relationship in 0..RELATIONSHIPS_PER_LEVEL {
                let field_name = format!("related{relationship}");
                let target = format!("Level{}", level + 1);
                sdl.push_str(&format!("  {field_name}: {target}!\n"));
                fields.push(GraphqlSemanticFieldMetadata {
                    field_name,
                    description: "A related public record.".to_owned(),
                    type_ref: GraphqlSemanticTypeRef::named(
                        &target,
                        GraphqlSemanticTypeKind::Object,
                        false,
                    ),
                    selectable: true,
                    filter_operators: Vec::new(),
                    filter_input: None,
                    sortable: false,
                    groupable: false,
                    aggregate_operators: Vec::new(),
                    aggregate_value_kind: None,
                    relationship: Some(GraphqlSemanticRelationshipDescriptor {
                        target,
                        cardinality: GraphqlSemanticRelationshipCardinality::One,
                        arguments: Vec::new(),
                        collection_bound: None,
                    }),
                    classification: GraphqlSemanticClassification::Internal,
                    export: GraphqlSemanticExport::Exportable,
                    has_field_policy: false,
                });
            }
        }
        sdl.push_str("}\n");
        entities.push(GraphqlEntitySemanticMetadata {
            generated_input_members: Vec::new(),
            entity_name,
            description: "One public graph level.".to_owned(),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: fields.into_boxed_slice(),
            label_fields: Vec::new(),
            record_version: None,
        });
    }
    let operation = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Query,
        "ReadRoot",
        "Read the bounded public graph root.",
        Vec::new(),
        GraphqlSemanticTypeRef::named("Level0", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("query semantics");
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        entities,
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [operation],
    )
    .expect("wide semantic graph");

    let capabilities = AiGraphqlQueryCapabilityCatalog::compile(
        "wide",
        GraphqlExecutionTargetId::parse("wide.graphql").expect("target"),
        &sdl,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("wide graph must retain a provider-sized compact contract");
    let capability = capabilities.capabilities().next().expect("capability");
    let compact = serde_json::to_vec(capability.compact_argument_schema()).expect("schema");
    assert!(compact.len() < MAXIMUM_PROVIDER_SCHEMA_BYTES);
    assert!(
        serde_json::to_vec(capability.argument_schema())
            .expect("execution schema")
            .len()
            > MAXIMUM_PROVIDER_SCHEMA_BYTES
    );
    let paths = capability
        .compact_argument_schema()
        .pointer("/properties/selections/items/enum")
        .and_then(Value::as_array)
        .expect("closed selection allowlist");
    assert_eq!(paths.len(), 2_496);
    assert!(paths.contains(&json!("related4.related4.related4.value15")));
}

#[test]
fn semantic_input_ownership_uses_shared_helper_references_not_entity_prefixes() {
    let (mut sdl, mut semantics) = input_collision_fixture(false);
    for entity_name in ["Page", "StringFilter"] {
        sdl.push_str(&format!(
            "\ntype {entity_name} {{ id: String!, title: String! }}"
        ));
        semantics.entities.push(GraphqlEntitySemanticMetadata {
            generated_input_members: Vec::new(),
            entity_name: entity_name.to_owned(),
            description: format!("A real {entity_name} entity, not an input helper."),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: ["id", "title"]
                .into_iter()
                .map(|name| {
                    scalar_field(
                        name,
                        GraphqlSemanticClassification::Internal,
                        if name == "title" {
                            GraphqlSemanticExport::NeverExport
                        } else {
                            GraphqlSemanticExport::Exportable
                        },
                    )
                })
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            label_fields: Vec::new(),
            record_version: None,
        });
    }
    let semantics = input_collision_recompose(semantics);
    let catalog = input_collision_capabilities(&sdl, &semantics);
    let capability = catalog.capabilities().next().unwrap();
    let plan = input_collision_plan(false);
    assert_input_collision_plan_pair(
        capability,
        plan.clone(),
        json!({"v0": {"limit": 1}, "v1": {"customerId": {"eq": "customer-1"}}}),
        "($v0: PageInput, $v1: SubscriptionWhereInput) { Subscriptions(page: $v0, where: $v1) { edges { node { id name customerId planName } } } }",
    );
    let mut invalid = plan;
    invalid["arguments"]["where"] = json!({"customerEmail": {"eq": "private"}});
    assert!(capability.compile_compact(invalid).is_err());

    let schema = FinishedSchema::parse(&sdl).unwrap();
    let Some(SchemaType::InputObject(page)) = schema.types.get("PageInput") else {
        panic!("page helper");
    };
    // A helper used as a custom entity input has conflicting provenance;
    // being a page elsewhere must not exempt private custom entity inputs.
    let mut mixed = semantics.clone();
    mixed.operations.push(
        GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Mutation,
            "ChangePage",
            "Change an explicitly described Page record.",
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "input".to_owned(),
                description: "Entity-owned input, not a pagination argument.".to_owned(),
                type_ref: GraphqlSemanticTypeRef::named(
                    "PageInput",
                    GraphqlSemanticTypeKind::Object,
                    false,
                ),
            }],
            GraphqlSemanticTypeRef::named("Page", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .unwrap(),
    );
    let mixed = input_collision_recompose(mixed);
    assert!(restrict_input_fields(&schema, &mixed, "PageInput", page).is_err());
    // A name that merely resembles a helper is a handwritten input and
    // discloses nothing undeclared.
    assert!(
        restrict_input_fields(&schema, &semantics, "PageSecretInput", page)
            .unwrap()
            .is_empty()
    );

    let mut custom = mixed;
    let operation = custom
        .operations
        .iter_mut()
        .find(|operation| operation.field_name == "ChangePage")
        .unwrap();
    operation.arguments[0].type_ref =
        GraphqlSemanticTypeRef::named("PageMutationInput", GraphqlSemanticTypeKind::Object, false);
    let custom = input_collision_recompose(custom);
    let custom_sdl = format!("{sdl}\ninput PageMutationInput {{ id: String, title: String }}");
    let custom_schema = FinishedSchema::parse(&custom_sdl).unwrap();
    let Some(SchemaType::InputObject(custom_fields)) = custom_schema.types.get("PageMutationInput")
    else {
        panic!("custom entity input");
    };
    // A handwritten entity-named input is not owned by its name prefix:
    // nothing is disclosed until the host declares the exact field.
    let restricted =
        restrict_input_fields(&custom_schema, &custom, "PageMutationInput", custom_fields).unwrap();
    assert!(restricted.is_empty());
    let declared_schema = custom_schema
        .clone()
        .bind_custom_input_disclosure(
            &AiCustomInputDisclosure::new()
                .with_exportable_field("PageMutationInput", "id")
                .unwrap(),
            &custom,
        )
        .unwrap();
    let restricted = restrict_input_fields(
        &declared_schema,
        &custom,
        "PageMutationInput",
        custom_fields,
    )
    .unwrap();
    assert_eq!(
        restricted.keys().map(String::as_str).collect::<Vec<_>>(),
        ["id"]
    );
    let unsafe_sdl = sdl.replace(
        "input PageInput { limit: Int, offset: Int }",
        "input PageInput { limit: Int, offset: Int, secret: String }",
    );
    let unsafe_schema = FinishedSchema::parse(&unsafe_sdl).unwrap();
    let Some(SchemaType::InputObject(unsafe_page)) = unsafe_schema.types.get("PageInput") else {
        panic!("modified page input");
    };
    // A shared generated page identity has one canonical contract.
    let error = restrict_input_fields(&unsafe_schema, &semantics, "PageInput", unsafe_page)
        .expect_err("generated page mismatch");
    assert!(error.to_string().contains("PageInput.secret"));
}

#[test]
fn semantic_input_ownership_rejects_transitive_custom_helper_conflicts() {
    for wrapped in [false, true] {
        let lookup_types = if wrapped {
            "input LookupInput { criteria: [LookupCriteriaInput!]! } \
                 input LookupCriteriaInput { criteria: PageInput }"
        } else {
            "input LookupInput { criteria: PageInput }"
        };
        let sdl = format!(
            r#"
                schema {{ query: Query }}
                type Query {{
                    Rows(page: PageInput): RowConnection!
                    GetPage(input: LookupInput!): Page!
                }}
                type RowConnection {{ edges: [RowEdge!]! }}
                type RowEdge {{ node: Row! }}
                type Row {{ id: String! }}
                type Page {{ id: String!, limit: Int! }}
                input PageInput {{ limit: Int, offset: Int }}
                {lookup_types}
                input CycleInput {{ next: CycleInput }}
                input CycleReachInput {{ next: CycleReachInput, criteria: PageInput }}
                "#
        );
        let public_id = || {
            scalar_field(
                "id",
                GraphqlSemanticClassification::Internal,
                GraphqlSemanticExport::Exportable,
            )
        };
        let mut private_limit = scalar_field(
            "limit",
            GraphqlSemanticClassification::Internal,
            GraphqlSemanticExport::NeverExport,
        );
        private_limit.type_ref = named("Int", false);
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
        let argument = |name: &str, ty: &str, nullable: bool| GraphqlSemanticArgumentDescriptor {
            graphql_name: name.to_owned(),
            description: format!("Typed {name} argument."),
            type_ref: GraphqlSemanticTypeRef::named(ty, GraphqlSemanticTypeKind::Object, nullable),
        };
        let operation = |name: &str, argument, result: &str| {
            let arguments = vec![argument];
            let result =
                GraphqlSemanticTypeRef::named(result, GraphqlSemanticTypeKind::Object, false);
            let description = format!("Read the reviewed {name} result.");
            if name == "Rows" {
                generated_root(
                    "Row",
                    GraphqlOperationKind::Query,
                    name,
                    description,
                    arguments,
                    result,
                    true,
                )
            } else {
                GraphqlSemanticOperationDescriptor::custom(
                    GraphqlOperationKind::Query,
                    name,
                    description,
                    arguments,
                    result,
                    true,
                )
            }
            .unwrap()
        };
        let semantics = GraphqlSemanticCatalog::compose_with_custom(
            [
                entity("Row", vec![public_id()]),
                entity("Page", vec![public_id(), private_limit]),
            ],
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            [
                operation("Rows", argument("page", "PageInput", true), "RowConnection"),
                operation("GetPage", argument("input", "LookupInput", false), "Page"),
            ],
        )
        .unwrap();
        // Handwritten lookup inputs disclose only declared fields. The
        // private declaration admits the lookup wrappers but not the page
        // limit; the public declaration adds the limit.
        let private_disclosure = if wrapped {
            AiCustomInputDisclosure::new()
                .with_exportable_field("LookupInput", "criteria")
                .unwrap()
                .with_exportable_field("LookupCriteriaInput", "criteria")
                .unwrap()
        } else {
            AiCustomInputDisclosure::new()
                .with_exportable_field("LookupInput", "criteria")
                .unwrap()
        };
        let public_disclosure = private_disclosure
            .clone()
            .with_exportable_field("PageInput", "limit")
            .unwrap();
        let schema = FinishedSchema::parse(&sdl)
            .unwrap()
            .bind_custom_input_disclosure(&private_disclosure, &semantics)
            .unwrap();

        // The unrelated bounded list remains a real helper positive control
        // even with a Page entity whose integer limit is NeverExport.
        let rows_sdl = sdl.replace("GetPage(input: LookupInput!): Page!", "");
        let mut rows_semantics = semantics.clone();
        rows_semantics
            .operations
            .retain(|operation| operation.field_name == "Rows");
        let rows_semantics = input_collision_recompose(rows_semantics);
        let rows = input_collision_capabilities(&rows_sdl, &rows_semantics);
        assert_input_collision_plan_pair(
            rows.capabilities().next().unwrap(),
            json!({"arguments": {}, "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": ["id"], "maximumItems": 1}),
            json!({"v0": {"limit": 1}}),
            "($v0: PageInput) { Rows(page: $v0) { edges { node { id } } } }",
        );

        let lookup_sdl = sdl.replace("Rows(page: PageInput): RowConnection!", "");
        let mut lookup_semantics = semantics.clone();
        lookup_semantics
            .operations
            .retain(|operation| operation.field_name == "GetPage");
        let lookup_semantics = input_collision_recompose(lookup_semantics);
        let mut public_semantics = lookup_semantics.clone();
        public_semantics
            .entities
            .iter_mut()
            .find(|entity| entity.entity_name == "Page")
            .unwrap()
            .fields
            .iter_mut()
            .find(|field| field.field_name == "limit")
            .unwrap()
            .export = GraphqlSemanticExport::Exportable;
        let public_semantics = input_collision_recompose(public_semantics);
        let public = input_collision_capabilities_with(
            &lookup_sdl,
            &public_semantics,
            public_disclosure.clone(),
        )
        .unwrap();
        let public = public.capabilities().next().unwrap();
        let criteria = if wrapped {
            json!({"criteria": [{"criteria": {"limit": 7}}]})
        } else {
            json!({"criteria": {"limit": 7}})
        };
        let compact = json!({"arguments": {"input": criteria}, "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": ["id"]});
        let nested = json!({
            "arguments": compact["arguments"], "fields": {"id": true}, "relationships": {}
        });
        // Same SDL/value/selection succeeds with public limit metadata:
        // privacy failures below cannot be unrelated type or bound errors.
        for compiled in [
            public.compile_compact(compact.clone()).unwrap(),
            public.compile(nested.clone()).unwrap(),
        ] {
            assert_eq!(compiled.variables(), &json!({"v0": criteria}));
            assert_eq!(
                compiled.descriptor().document,
                format!(
                    "query AiQuery_{}($v0: LookupInput!) {{ GetPage(input: $v0) {{ id }} }}",
                    &compiled.plan_fingerprint()[..20],
                )
            );
        }
        let private = input_collision_capabilities_with(
            &lookup_sdl,
            &lookup_semantics,
            private_disclosure.clone(),
        )
        .unwrap();
        let private = private.capabilities().next().unwrap();
        assert!(private.compile_compact(compact.clone()).is_err());
        assert!(private.compile(nested.clone()).is_err());
        let safe_criteria = if wrapped {
            json!({"criteria": [{"criteria": {}}]})
        } else {
            json!({"criteria": {}})
        };
        private
                .compile_compact(json!({
                    "arguments": {"input": safe_criteria}, "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": ["id"]
                }))
                .expect("public id without private input remains usable");

        assert!(matches!(
            input_collision_capabilities_with(&sdl, &semantics, private_disclosure.clone()),
            Err(AiError::InvalidConfiguration(message))
                if message == "query input semantic ownership is ambiguous"
        ));
        // Fresh readiness rejects the mixed roles. Also exercise the final
        // argument compiler behind previously valid provider schemas, so a
        // staged input definition cannot bypass the same ownership check.
        assert!(
            jsonschema::validator_for(public.compact_argument_schema())
                .unwrap()
                .is_valid(&compact)
        );
        assert!(
            jsonschema::validator_for(public.argument_schema())
                .unwrap()
                .is_valid(&nested)
        );
        let mut staged = public.clone();
        staged.schema = Arc::new(schema.clone());
        staged.semantic_catalog = ValidatedSemanticCatalog::new(&semantics).unwrap();
        staged.variable_schemas = VariableSchemas::default();
        for result in [staged.compile_compact(compact), staged.compile(nested)] {
            assert!(matches!(
                result,
                Err(AiError::InvalidConfiguration(message))
                    if message == "query input semantic ownership is ambiguous"
            ));
        }

        // Canonical relationship arguments carry their target's ownership
        // through the same nested input graph as root operation arguments.
        let mut relationship_semantics = rows_semantics;
        let row = relationship_semantics
            .entities
            .iter_mut()
            .find(|entity| entity.entity_name == "Row")
            .unwrap();
        let mut fields = row.fields.to_vec();
        fields.push(GraphqlSemanticFieldMetadata {
            field_name: "page".to_owned(),
            description: "Read the related Page record.".to_owned(),
            type_ref: GraphqlSemanticTypeRef::named("Page", GraphqlSemanticTypeKind::Object, true),
            selectable: true,
            filter_operators: Vec::new(),
            filter_input: None,
            sortable: false,
            groupable: false,
            aggregate_operators: Vec::new(),
            aggregate_value_kind: None,
            relationship: Some(GraphqlSemanticRelationshipDescriptor {
                target: "Page".to_owned(),
                cardinality: GraphqlSemanticRelationshipCardinality::One,
                arguments: vec![argument("input", "LookupInput", false)],
                collection_bound: None,
            }),
            classification: GraphqlSemanticClassification::Internal,
            export: GraphqlSemanticExport::Exportable,
            has_field_policy: true,
        });
        row.fields = fields.into_boxed_slice();
        let relationship_semantics = input_collision_recompose(relationship_semantics);
        let relationship_sdl = rows_sdl.replace(
            "type Row { id: String! }",
            "type Row { id: String!, page(input: LookupInput!): Page }",
        );
        let relationship_schema = FinishedSchema::parse(&relationship_sdl).unwrap();
        validate_semantic_entities_against_schema(&relationship_schema, &relationship_semantics)
            .expect("relationship control matches finished SDL");
        let Some(SchemaType::InputObject(page_fields)) = relationship_schema.types.get("PageInput")
        else {
            panic!("page input");
        };
        assert!(matches!(
            restrict_input_fields(
                &relationship_schema,
                &relationship_semantics,
                "PageInput",
                page_fields,
            ),
            Err(AiError::InvalidConfiguration(message))
                if message == "query input semantic ownership is ambiguous"
        ));

        assert!(input_type_reaches(
            &schema,
            &semantics,
            "[LookupInput!]!",
            "PageInput"
        ));
        assert!(!input_type_reaches(
            &schema,
            &semantics,
            "CycleInput!",
            "PageInput"
        ));
        assert!(input_type_reaches(
            &schema,
            &semantics,
            "[CycleReachInput!]!",
            "PageInput"
        ));
        let cycle_schema = FinishedSchema::parse(&sdl)
            .unwrap()
            .bind_custom_input_disclosure(
                &AiCustomInputDisclosure::new()
                    .with_exportable_field("CycleInput", "next")
                    .unwrap(),
                &semantics,
            )
            .unwrap();
        assert!(matches!(
            input_type_schema(
                &cycle_schema,
                &public_semantics,
                "CycleInput",
                None,
                AiGraphqlQueryCapabilityLimits::default(),
                0,
                &mut Vec::new(),
            ),
            Err(AiError::InvalidConfiguration(message))
                if message == "recursive query inputs are unsupported"
        ));
        let public_schema = FinishedSchema::parse(&sdl)
            .unwrap()
            .bind_custom_input_disclosure(&public_disclosure, &public_semantics)
            .unwrap();
        assert!(matches!(
            input_type_schema(
                &public_schema,
                &public_semantics,
                "LookupInput!",
                None,
                AiGraphqlQueryCapabilityLimits {
                    maximum_input_depth: 1,
                    ..AiGraphqlQueryCapabilityLimits::default()
                },
                0,
                &mut Vec::new(),
            ),
            Err(AiError::InvalidConfiguration(message))
                if message == "query input nesting is too deep"
        ));
    }
}

#[test]
fn capability_clones_share_validators_for_the_same_contract() {
    fn assert_unwind_safe<T: std::panic::UnwindSafe + std::panic::RefUnwindSafe>() {}
    assert_unwind_safe::<AiGraphqlQueryCapability>();

    let capability = json_codec_capability(AiGraphqlQueryCapabilityLimits::default());
    let cloned = capability.clone();
    assert!(std::ptr::eq(
        capability
            .compact_argument_schema
            .validator("invalid")
            .unwrap(),
        cloned.compact_argument_schema.validator("invalid").unwrap(),
    ));

    let integer = capability
        .variable_schema("Int!", Some("integer"), ServerPageSchema::None, None)
        .unwrap();
    let reused = cloned
        .variable_schema("Int!", Some("integer"), ServerPageSchema::None, None)
        .unwrap();
    assert!(Arc::ptr_eq(&integer, &reused));
    assert!(reused.validator.is_valid(&json!(42)));
    assert!(!reused.validator.is_valid(&json!("42")));

    let text = cloned
        .variable_schema("String!", Some("integer"), ServerPageSchema::None, None)
        .unwrap();
    assert!(text.validator.is_valid(&json!("42")));
    let renamed = cloned
        .variable_schema("Int!", Some("renamed"), ServerPageSchema::None, None)
        .unwrap();
    assert_eq!(renamed.value["description"], "renamed");
}

#[test]
fn canonical_json_final_variable_contract_resolves_refs_and_retains_closed_bounds() {
    fn assert_local_refs(root: &Value, schema: &Value, at_root: bool) {
        match schema {
            Value::Object(object) => {
                if !at_root {
                    assert!(!object.contains_key("$defs"));
                }
                if let Some(reference) = object.get("$ref") {
                    let reference = reference.as_str().unwrap();
                    assert!(reference.starts_with("#/$defs/canonical_json_"));
                    assert!(root.pointer(&reference[1..]).is_some(), "{reference}");
                }
                for child in object.values() {
                    assert_local_refs(root, child, false);
                }
            }
            Value::Array(values) => {
                for child in values {
                    assert_local_refs(root, child, false);
                }
            }
            _ => {}
        }
    }
    let limits = AiGraphqlQueryCapabilityLimits::default();
    let capability = json_codec_capability(limits);
    let geometry = json!({"type": "Point", "coordinates": [0, 0]});
    let arguments = json!({"where": {"location": {"intersects": geometry}}});
    let compact = capability
        .compile_compact(json!({"arguments": arguments, "selections": ["id"],
            "relationshipArguments": {}, "relationshipMaximumItems": {}}))
        .expect("complete compact compilation");
    let nested = capability
        .compile(json!({"arguments": arguments, "fields": {"id": true}, "relationships": {}}))
        .expect("complete nested compilation");
    for plan in [&compact, &nested] {
        let schema = &plan.descriptor().argument_schema;
        assert_eq!(schema["additionalProperties"], json!(false));
        assert_eq!(schema["required"], json!(["v0"]));
        assert!(schema.get("$defs").is_some());
        assert_local_refs(schema, schema, true);
        let validator = jsonschema::validator_for(schema).unwrap();
        assert!(validator.is_valid(plan.variables()));
        assert_eq!(plan.variables(), &json!({"v0": arguments["where"]}));
        let mut private_field = plan.variables().clone();
        private_field["v0"]["location"]["privateId"] = json!("secret");
        assert!(!validator.is_valid(&private_field));
        let mut unknown_variable = plan.variables().clone();
        unknown_variable["v1"] = json!("secret");
        assert!(!validator.is_valid(&unknown_variable));
        let mut excessive_depth = Value::Null;
        for _ in 0..limits.maximum_input_depth {
            excessive_depth = json!([excessive_depth]);
        }
        let mut invalid = plan.variables().clone();
        invalid["v0"]["location"]["intersects"] = excessive_depth;
        assert!(!validator.is_valid(&invalid));
        invalid["v0"]["location"]["intersects"] =
            Value::Array(vec![Value::Null; limits.maximum_list_items as usize + 1]);
        assert!(!validator.is_valid(&invalid));
    }
    for missing in ["relationshipArguments", "relationshipMaximumItems"] {
        let mut incomplete = json!({"arguments": arguments, "selections": ["id"],
                "relationshipArguments": {}, "relationshipMaximumItems": {}});
        incomplete.as_object_mut().unwrap().remove(missing);
        assert!(capability.compile_compact(incomplete).is_err());
    }
    let mut private_input = arguments;
    private_input["where"]["location"]["privateId"] = json!("secret");
    assert!(
        capability
            .compile_compact(json!({"arguments": private_input, "selections": ["id"],
            "relationshipArguments": {}, "relationshipMaximumItems": {}}))
            .is_err()
    );
    assert!(
        capability
            .compile(
                json!({"arguments": private_input, "fields": {"id": true}, "relationships": {}})
            )
            .is_err()
    );
}

#[test]
fn canonical_json_scalar_bounds_apply_before_planning_and_final_variable_clones() {
    let limits = AiGraphqlQueryCapabilityLimits {
        maximum_input_depth: 4,
        maximum_list_items: 8,
        maximum_string_bytes: 16,
        ..Default::default()
    };
    let capability = json_codec_capability(limits);
    for value in [
        json!(null),
        json!({}),
        json!([]),
        json!({"type": "Point", "coordinates": [0, 0]}),
        json!([[null]]),
        Value::Array(vec![Value::Null; 8]),
        json!("é".repeat(8)),
        json!({"éééééééé": true}),
    ] {
        assert_json_codec_admission(&capability, &value, true);
    }
    for value in [
        json!([[[null]]]),
        Value::Array(vec![Value::Null; 9]),
        json!("é".repeat(9)),
        json!({"ééééééééé": true}),
    ] {
        assert_json_codec_admission(&capability, &value, false);
    }
    let at_width = (0..8)
        .map(|i| (i.to_string(), Value::Null))
        .collect::<Map<_, _>>();
    assert_json_codec_admission(&capability, &Value::Object(at_width.clone()), true);
    let mut too_wide = at_width;
    too_wide.insert("extra".into(), Value::Null);
    assert_json_codec_admission(&capability, &Value::Object(too_wide), false);
    // Retained/provider schema is not runtime authority, including staged schemas.
    let mut staged = capability.clone();
    staged.argument_schema = ArgumentPlanSchema::Eager(PlanSchema::new(json!({"type": "object"})));
    staged.compact_argument_schema = PlanSchema::new(json!({"type": "object"}));
    assert_json_codec_admission(&staged, &json!([[[null]]]), false);
    for (name, value, accepted) in [
        ("runtimeText", json!("{\"a\":1}"), true),
        ("runtimeText", json!({"a": 1}), false),
        ("opaque", json!("text"), true),
        ("opaque", json!({"a": 1}), false),
        ("unprovenJson", json!("text"), true),
        ("unprovenJson", json!({"a": 1}), false),
    ] {
        let arguments = Value::Object(Map::from_iter([(name.into(), value)]));
        assert_eq!(capability.compile_compact(json!({"arguments": arguments, "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": ["id"]})).is_ok(), accepted);
        assert_eq!(
            capability
                .compile(
                    json!({"arguments": arguments, "fields": {"id": true}, "relationships": {}})
                )
                .is_ok(),
            accepted
        );
    }
    assert!(serde_json::from_str::<Value>("NaN").is_err());
    assert!(serde_json::from_str::<Value>("1e9999").is_err());
    assert!(serde_json::Number::from_f64(f64::INFINITY).is_none());
    // Local definitions live at the actual plan root and remain small.
    assert!(capability.argument_schema().get("$defs").is_some());
    assert!(
        serde_json::to_vec(capability.argument_schema())
            .unwrap()
            .len()
            < MAXIMUM_PROVIDER_SCHEMA_BYTES
    );
}

#[test]
fn canonical_json_scalar_node_and_escaped_serialization_boundaries_are_exact() {
    let limits = AiGraphqlQueryCapabilityLimits {
        maximum_list_items: 10_000,
        maximum_string_bytes: 1_048_576,
        ..Default::default()
    };
    let capability = json_codec_capability(limits);
    // Array root is one node: 4095 null children reaches exactly4096.
    assert_json_codec_admission(
        &capability,
        &Value::Array(vec![Value::Null; MAXIMUM_JSON_SCALAR_NODES - 1]),
        true,
    );
    assert_json_codec_admission(
        &capability,
        &Value::Array(vec![Value::Null; MAXIMUM_JSON_SCALAR_NODES]),
        false,
    );
    // Quotes count as two serialized bytes. Include the two outer quotes.
    assert_json_codec_admission(
        &capability,
        &json!("\"".repeat((MAXIMUM_JSON_SCALAR_BYTES - 2) / 2)),
        true,
    );
    assert_json_codec_admission(
        &capability,
        &json!("\"".repeat(MAXIMUM_JSON_SCALAR_BYTES / 2)),
        false,
    );
    assert_json_codec_admission(
        &capability,
        &json!("a".repeat(MAXIMUM_JSON_SCALAR_BYTES - 2)),
        true,
    );
    assert_json_codec_admission(
        &capability,
        &json!("a".repeat(MAXIMUM_JSON_SCALAR_BYTES - 1)),
        false,
    );
    let mut staged = capability;
    staged.argument_schema = ArgumentPlanSchema::Eager(PlanSchema::new(json!({"type": "object"})));
    staged.compact_argument_schema = PlanSchema::new(json!({"type": "object"}));
    assert_json_codec_admission(
        &staged,
        &json!("a".repeat(MAXIMUM_JSON_SCALAR_BYTES)),
        false,
    );
}

#[test]
fn canonical_operator_contract_rejects_p1_record_helpers_at_planning_and_final_validation() {
    use graphql_orm_operation_catalog::{
        GraphqlSemanticFilterInputMetadata, GraphqlSemanticFilterInputOperator,
        GraphqlSemanticFilterOperator,
    };
    let sdl = r#"
            schema { query: Query }
            type Query { GetStringFilter(where: StringFilterWhereInput): StringFilter! }
            type StringFilter { id: String!, privateId: String! }
            input StringFilterWhereInput { id: StringFilterInput }
            input StringFilterInput { eq: String }
        "#;
    let mut id = scalar_field(
        "id",
        GraphqlSemanticClassification::Internal,
        GraphqlSemanticExport::Exportable,
    );
    id.filter_operators = vec![GraphqlSemanticFilterOperator::Equal];
    id.filter_input = Some(
        GraphqlSemanticFilterInputMetadata::new(
            GraphqlSemanticTypeRef::named(
                "StringFilterInput",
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
    let operation = generated_root(
        "StringFilter",
        GraphqlOperationKind::Query,
        "GetStringFilter",
        "Read the public record.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "where".into(),
            description: "Typed public scalar filter.".into(),
            type_ref: GraphqlSemanticTypeRef::named(
                "StringFilterWhereInput",
                GraphqlSemanticTypeKind::Object,
                true,
            ),
        }],
        GraphqlSemanticTypeRef::named("StringFilter", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .unwrap();
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [GraphqlEntitySemanticMetadata {
            generated_input_members: Vec::new(),
            entity_name: "StringFilter".into(),
            description: "Reviewed record.".into(),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: vec![
                id,
                scalar_field(
                    "privateId",
                    GraphqlSemanticClassification::Internal,
                    GraphqlSemanticExport::NeverExport,
                ),
            ]
            .into_boxed_slice(),
            label_fields: Vec::new(),
            record_version: None,
        }],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [operation],
    )
    .unwrap();
    let catalog = input_collision_capabilities(sdl, &semantics);
    let capability = catalog.capabilities().next().unwrap();
    let compact = json!({"arguments": {"where": {"id": {"eq": "public"}}}, "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": ["id"]});
    let nested =
        json!({"arguments": compact["arguments"], "fields": {"id": true}, "relationships": {}});
    for plan in [
        capability.compile_compact(compact.clone()).unwrap(),
        capability.compile(nested.clone()).unwrap(),
    ] {
        assert_eq!(plan.variables(), &json!({"v0": {"id": {"eq": "public"}}}));
        assert_eq!(
            plan.descriptor().document,
            format!(
                "query AiQuery_{}($v0: StringFilterWhereInput) {{ GetStringFilter(where: $v0) {{ id }} }}",
                &plan.plan_fingerprint()[..20]
            )
        );
    }
    for (helper, fields, value) in [
        (
            "StringFilterRecordInput",
            "privateId: String",
            json!({"privateId": "secret"}),
        ),
        (
            "UnrelatedInput",
            "privateId: String",
            json!({"privateId": "secret"}),
        ),
        (
            "StringFilterInput",
            "eq: WrongOperand",
            json!({"eq": {"privateId": "secret"}}),
        ),
        (
            "StringFilterInput",
            "eq: String, privateId: String",
            json!({"eq": "public", "privateId": "secret"}),
        ),
        (
            "StringFilterInput",
            "unknown: String",
            json!({"unknown": "secret"}),
        ),
        (
            "StringFilterInput",
            "eq: String = \"implicit\"",
            json!({"eq": "public"}),
        ),
    ] {
        let malicious = sdl.replace("StringFilterInput", helper).replace(
            &format!("input {helper} {{ eq: String }}"),
            &format!("input {helper} {{ {fields} }}"),
        ) + "\ninput WrongOperand { privateId: String }";
        let mut changed = semantics.clone();
        changed.entities[0].fields[0]
            .filter_input
            .as_mut()
            .unwrap()
            .type_ref =
            GraphqlSemanticTypeRef::named(helper, GraphqlSemanticTypeKind::Object, true);
        let changed = input_collision_recompose(changed);
        assert!(
            AiGraphqlQueryCapabilityCatalog::compile(
                "inventory",
                GraphqlExecutionTargetId::parse("inventory.graphql").unwrap(),
                &malicious,
                &changed,
                AiGraphqlQueryCapabilityLimits::default()
            )
            .is_err(),
            "{helper}/{fields}"
        );
        let mut staged = capability.clone();
        staged.schema = Arc::new(FinishedSchema::parse(&malicious).unwrap());
        staged.semantic_catalog = ValidatedSemanticCatalog::new(&changed).unwrap();
        staged.variable_schemas = VariableSchemas::default();
        let supplied = json!({"where": {"id": value}}).as_object().unwrap().clone();
        let mut context = CompileContext::new(&staged);
        let root = staged
            .schema
            .operation_root_field(GraphqlOperationKind::Query, "GetStringFilter")
            .unwrap();
        assert!(
            context
                .compile_arguments(
                    &root.arguments,
                    &staged.operation.arguments,
                    &supplied,
                    None,
                    false,
                    false,
                    None,
                    None,
                    None,
                )
                .is_err()
        );
        let invalid_compact = json!({"arguments": supplied, "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": ["id"]});
        let invalid_nested =
            json!({"arguments": supplied, "fields": {"id": true}, "relationships": {}});
        assert!(staged.compile_compact(invalid_compact).is_err());
        assert!(staged.compile(invalid_nested).is_err());
    }
    // A truthful explicit enum operand also compiles; no object is treated
    // as an enum just because its type name resembles an operator helper.
    let enum_sdl = sdl
        .replace("id: String!", "id: FilterState!")
        .replace("eq: String", "eq: FilterState")
        + "\nenum FilterState { OPEN CLOSED }";
    let mut enums = semantics;
    enums.entities[0].fields[0].type_ref =
        GraphqlSemanticTypeRef::named("FilterState", GraphqlSemanticTypeKind::Enum, false);
    let contract = enums.entities[0].fields[0].filter_input.as_mut().unwrap();
    contract.value_type =
        GraphqlSemanticTypeRef::named("FilterState", GraphqlSemanticTypeKind::Enum, false);
    contract.operators[0].operand_type =
        GraphqlSemanticTypeRef::named("FilterState", GraphqlSemanticTypeKind::Enum, true);
    let enums = input_collision_recompose(enums);
    let enum_catalog = input_collision_capabilities(&enum_sdl, &enums);
    let enum_capability = enum_catalog.capabilities().next().unwrap();
    let args = json!({"where": {"id": {"eq": "OPEN"}}});
    enum_capability.compile_compact(json!({"arguments": args, "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": ["id"]})).unwrap();
    enum_capability
        .compile(json!({"arguments": args, "fields": {"id": true}, "relationships": {}}))
        .unwrap();
}

#[test]
fn semantic_input_ownership_preserves_public_prefix_scalar_and_closed_plans() {
    for pascal in [false, true] {
        let name = |value: &str| input_collision_name(value, pascal);
        let (sdl, semantics) = input_collision_fixture(pascal);
        let schema = FinishedSchema::parse(&sdl).expect("finished SDL");
        let Some(SchemaType::InputObject(raw_filters)) = schema.types.get("SubscriptionWhereInput")
        else {
            panic!("finished filter type");
        };
        let catalog = input_collision_capabilities(&sdl, &semantics);
        let capability = catalog.capabilities().next().expect("capability");
        let plan = input_collision_plan(pascal);
        let compiled = capability
            .compile_compact(plan.clone())
            .expect("public scalar filter");
        assert_eq!(
            compiled.variables(),
            &json!({
                "v0": { (name("Limit")): 1 },
                "v1": { (name("CustomerId")): { (name("Eq")): "customer-1" } }
            })
        );
        let suffix = format!(
            "($v0: PageInput, $v1: SubscriptionWhereInput) {{ Subscriptions({}: $v0, {}: $v1) {{ {} {{ {} {{ {} {} {} {} }} }} }} }}",
            name("Page"),
            name("Where"),
            name("Edges"),
            name("Node"),
            name("Id"),
            name("Name"),
            name("CustomerId"),
            name("PlanName"),
        );
        assert_eq!(
            compiled.descriptor().document,
            format!(
                "query AiQuery_{}{}",
                &compiled.plan_fingerprint()[..20],
                suffix
            )
        );
        let fields = ["Id", "Name", "CustomerId", "PlanName"]
            .into_iter()
            .map(|field| (name(field), json!(true)))
            .collect::<Map<_, _>>();
        let nested = json!({
            "arguments": plan["arguments"],
            "fields": fields,
            "relationships": {}, "maximumItems": 1
        });
        let nested = capability.compile(nested).expect("same closed nested plan");
        assert_eq!(nested.variables(), compiled.variables());
        assert!(nested.descriptor().document.ends_with(&suffix));
        // Exercise ordering through the actual compiler as well as filtering.
        let mut ordered = plan.clone();
        ordered["arguments"][name("OrderBy")] = json!([{ (name("CustomerId")): "ASC" }]);
        capability
            .compile_compact(ordered)
            .expect("public scalar ordering");

        for denied in ["CustomerEmail", "CustomerName", "Secret"] {
            let mut invalid = plan.clone();
            let value = match denied {
                "CustomerIsNull" => json!(true),
                "Customer" | "CustomerSome" => json!({
                    (name("Id")): { (name("Eq")): "customer-1" }
                }),
                _ => json!({ (name("Eq")): "private-value" }),
            };
            // Prove the negative uses a valid SDL value, so a type error
            // cannot stand in for semantic privacy enforcement. No
            // generated Customer root reaches CustomerWhereInput, so it is
            // handwritten here and needs a declaration to describe it.
            let raw_type = &raw_filters.get(&name(denied)).unwrap().ty;
            let raw_source = FinishedSchema::parse(&sdl)
                .unwrap()
                .bind_custom_input_disclosure(
                    &AiCustomInputDisclosure::new()
                        .with_exportable_field("CustomerWhereInput", name("Id"))
                        .unwrap(),
                    &semantics,
                )
                .unwrap();
            let raw_schema = input_type_schema(
                &raw_source,
                &semantics,
                raw_type,
                None,
                AiGraphqlQueryCapabilityLimits::default(),
                0,
                &mut Vec::new(),
            )
            .unwrap();
            assert!(
                jsonschema::validator_for(&raw_schema)
                    .unwrap()
                    .is_valid(&value)
            );
            invalid["arguments"][name("Where")] = json!({ (name(denied)): value });
            assert!(
                capability.compile_compact(invalid).is_err(),
                "private input {denied}"
            );
        }
        for unknown in ["CustomerIdExtra", "Customer_Id", "CUSTOMERID"] {
            let mut invalid = plan.clone();
            invalid["arguments"][name("Where")] =
                json!({ (unknown): { (name("Eq")): "customer-1" } });
            assert!(
                capability.compile_compact(invalid).is_err(),
                "unknown input {unknown}"
            );
        }
        for denied in ["CustomerEmail", "CustomerCount"] {
            let mut invalid = plan.clone();
            invalid["arguments"][name("OrderBy")] = json!([{ (name(denied)): "ASC" }]);
            assert!(
                capability.compile_compact(invalid).is_err(),
                "private ordering {denied}"
            );
        }
        for denied in ["CustomerEmail", "CustomerName", "Secret"] {
            let mut invalid = plan.clone();
            invalid["selections"] = json!([name(denied)]);
            assert!(
                capability.compile_compact(invalid).is_err(),
                "private selection {denied}"
            );
        }
        let mut invalid = plan.clone();
        invalid["selections"] = json!([format!("{}.{}", name("Customer"), name("Id"))]);
        assert!(capability.compile_compact(invalid).is_err());
        let mut unbounded = plan;
        unbounded.as_object_mut().unwrap().remove("maximumItems");
        assert!(capability.compile_compact(unbounded).is_err());
    }
}

#[test]
fn semantic_input_ownership_rejects_ambiguous_generated_entity_names() {
    let (sdl, mut semantics) = input_collision_fixture(true);
    let schema = FinishedSchema::parse(&sdl).unwrap();
    let mut overlap = semantics
        .entities
        .iter()
        .find(|entity| entity.entity_name == "Subscription")
        .unwrap()
        .clone();
    overlap.entity_name = "SubscriptionKeyset".to_owned();
    semantics.entities.push(overlap);
    // Both entities' generated roots reach the name, so both claims count.
    semantics.operations.push(
        generated_root(
            "SubscriptionKeyset",
            GraphqlOperationKind::Query,
            "SubscriptionKeysets",
            "Read reviewed subscription keyset records.",
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "OrderBy".to_owned(),
                description: "Reviewed keyset ordering.".to_owned(),
                type_ref: GraphqlSemanticTypeRef::named(
                    "SubscriptionKeysetOrderByInput",
                    GraphqlSemanticTypeKind::Object,
                    true,
                ),
            }],
            GraphqlSemanticTypeRef::named("Subscription", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .unwrap(),
    );
    semantics.operations.push(
        generated_root(
            "Subscription",
            GraphqlOperationKind::Query,
            "KeysetSubscriptions",
            "Read reviewed subscription keyset records.",
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "OrderBy".to_owned(),
                description: "Reviewed keyset ordering.".to_owned(),
                type_ref: GraphqlSemanticTypeRef::named(
                    "SubscriptionKeysetOrderByInput",
                    GraphqlSemanticTypeKind::Object,
                    true,
                ),
            }],
            GraphqlSemanticTypeRef::named("Subscription", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .unwrap(),
    );
    // Both Subscription + KeysetOrderByInput and SubscriptionKeyset +
    // OrderByInput claim the same name. Metadata order cannot choose one.
    for _ in 0..2 {
        assert!(matches!(
            restrict_input_fields(
                &schema,
                &semantics,
                "SubscriptionKeysetOrderByInput",
                &BTreeMap::new()
            ),
            Err(AiError::InvalidConfiguration(_))
        ));
        semantics.entities.reverse();
    }
}

#[test]
fn semantic_input_ownership_schema_is_independent_of_field_metadata_order() {
    let (sdl, mut semantics) = input_collision_fixture(true);
    let schema = FinishedSchema::parse(&sdl).unwrap();
    let input_schema = |catalog: &GraphqlSemanticCatalog| {
        input_type_schema(
            &schema,
            catalog,
            "SubscriptionWhereInput",
            None,
            AiGraphqlQueryCapabilityLimits::default(),
            0,
            &mut Vec::new(),
        )
        .unwrap()
    };
    let first = input_schema(&semantics);
    for entity in &mut semantics.entities {
        entity.fields.reverse();
    }
    let reordered = input_schema(&semantics);
    assert_eq!(first, reordered);
    assert_eq!(sha256_json(&first), sha256_json(&reordered));
}

#[test]
fn replayable_subscription_compiles_bounded_exact_condition() {
    let catalog = AiGraphqlSubscriptionCapabilityCatalog::compile(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        &subscription_sdl(),
        &subscription_semantic_catalog(GraphqlSubscriptionReplayMode::ReplayThenLive),
        AiGraphqlSubscriptionCapabilityLimits::default(),
    )
    .expect("replayable subscription capabilities");
    assert_eq!(catalog.capabilities().count(), 1);
    let capability = catalog.capabilities().next().expect("capability");
    assert_eq!(capability.field_name(), "ParentChanged");
    assert!(
        capability
            .base
            .argument_plan_schema()
            .validator
            .get()
            .is_some(),
        "catalogue validation should retain the compiled closed schema"
    );
    assert!(
        capability
            .base
            .compact_argument_schema
            .validator
            .get()
            .is_some(),
        "catalogue validation should retain the compiled compact schema"
    );
    let compiled = capability
        .compile(json!({
            "arguments": { "id": "parent-1" },
            "fields": { "id": true, "name": true },
            "relationships": {},
            "condition": { "field": "id", "operator": "equal", "value": "parent-1" },
            "timeoutSeconds": 60,
            "maximumEvents": 10
        }))
        .expect("bounded subscription plan");
    let condition_schema = &capability.condition_values["id"];
    let validator = condition_schema
        .validator
        .get()
        .and_then(Option::as_ref)
        .expect("closed plan cached the condition value validator");
    let cloned = capability.clone();
    let compact = json!({
        "arguments": { "id": "parent-1" },
        "selections": ["id", "name"],
        "relationshipArguments": {},
        "relationshipMaximumItems": {},
        "condition": { "field": "id", "operator": "equal", "value": "parent-1" },
        "timeoutSeconds": 60,
        "maximumEvents": 10
    });
    let compact_compiled = cloned
        .compile_compact(compact.clone())
        .expect("bounded compact subscription plan");
    assert_eq!(compact_compiled.condition(), compiled.condition());
    assert_eq!(compact_compiled.variables(), compiled.variables());
    assert!(std::ptr::eq(
        validator,
        cloned.condition_values["id"]
            .validator
            .get()
            .and_then(Option::as_ref)
            .expect("compact plan uses the same cached validator")
    ));
    let mut wrong_type = compact;
    wrong_type["condition"]["value"] = json!(false);
    assert!(matches!(
        cloned.compile_compact(wrong_type),
        Err(AiError::InvalidInput(_))
    ));
    assert!(compiled.descriptor().document.starts_with("subscription "));
    assert_eq!(compiled.timeout_seconds(), 60);
    assert_eq!(compiled.maximum_events(), 10);
    assert_eq!(
        compiled
            .descriptor()
            .graphql_contract
            .as_ref()
            .and_then(GraphqlOperationContract::semantic_operation)
            .map(|binding| binding.kind()),
        Some(crate::GraphqlGeneratedOperationKind::Subscription)
    );
    assert!(matches!(
        capability.compile(json!({
            "arguments": {}, "fields": { "name": true }, "relationships": {},
            "condition": { "field": "id", "operator": "equal", "value": "parent-1" },
            "timeoutSeconds": 60, "maximumEvents": 10
        })),
        Err(AiError::InvalidInput(_))
    ));
}

#[test]
fn capability_signatures_recover_input_type_names_once_per_capability() {
    // Broker describe and describe_type render a signature on every call.
    // Recovering its type names regenerates the whole compact schema, so
    // it must happen once per capability, not once per call.
    let catalogue = catalog();
    let capability = catalogue.capabilities().next().expect("capability");
    let first = capability.capability_signature().expect("signature");
    let shared = capability.shared_type_plan_schema().expect("shared");
    let clone = capability.clone();
    REGENERATED_TYPE_NAMES.with(|count| count.set(0));
    for _ in 0..3 {
        assert_eq!(capability.capability_signature().expect("signature"), first);
        assert_eq!(clone.capability_signature().expect("signature"), first);
        assert_eq!(
            capability.shared_type_plan_schema().expect("shared"),
            shared
        );
    }
    assert_eq!(REGENERATED_TYPE_NAMES.with(std::cell::Cell::get), 0);
}

#[test]
fn generated_link_and_subscription_filter_inputs_keep_their_generated_members() {
    let sdl = format!(
        "{}\n        input ChildKeyInput {{ id: String! }}\n        input ParentLinksInput {{ children: ParentChildrenLinkChangeInput }}\n        input ParentChildrenLinkChangeInput {{ set: [ChildKeyInput!], add: [ChildKeyInput!], remove: [ChildKeyInput!] }}\n        input SubscriptionFilterInput {{ actions: [ChangeAction!], dummy: Boolean }}\n        enum ChangeAction {{ CREATED UPDATED DELETED }}\n",
        query_sdl()
    );
    // Link SDL follows runtime/mutation.rs; subscription SDL follows
    // graphql/orm/query.rs (SubscriptionFilterInput and ChangeAction).
    let sdl = sdl.replace(
        "type Query {",
        "type Query { LinkParent(links: ParentLinksInput, filter: SubscriptionFilterInput): Parent",
    );
    let schema = FinishedSchema::parse(&sdl).expect("link schema parses");
    let mut semantics = semantic_catalog();
    semantics.operations.push(
        generated_root(
            "Parent",
            GraphqlOperationKind::Query,
            "LinkParent",
            "Change the links of one parent record.",
            vec![
                GraphqlSemanticArgumentDescriptor {
                    graphql_name: "links".to_owned(),
                    description: "Link changes.".to_owned(),
                    type_ref: GraphqlSemanticTypeRef::named(
                        "ParentLinksInput",
                        GraphqlSemanticTypeKind::Object,
                        true,
                    ),
                },
                GraphqlSemanticArgumentDescriptor {
                    graphql_name: "filter".to_owned(),
                    description: "Change filter.".to_owned(),
                    type_ref: GraphqlSemanticTypeRef::named(
                        "SubscriptionFilterInput",
                        GraphqlSemanticTypeKind::Object,
                        true,
                    ),
                },
            ],
            GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, true),
            true,
        )
        .unwrap(),
    );
    let semantics =
        GraphqlSemanticCatalog::compose_descriptors(semantics.entities, semantics.operations)
            .unwrap();
    compile_shared_metric(&sdl, &semantics)
        .expect("complete capability admits links, nested target keys and subscription filter");
    let restricted = |schema: &FinishedSchema, name: &str| {
        let Some(SchemaType::InputObject(fields)) = schema.types.get(name) else {
            panic!("{name} is defined");
        };
        restrict_input_fields(schema, &semantics, name, fields)
            .unwrap()
            .into_keys()
            .collect::<Vec<_>>()
    };
    assert_eq!(restricted(&schema, "ParentLinksInput"), ["children"]);
    assert_eq!(
        restricted(&schema, "ParentChildrenLinkChangeInput"),
        ["add", "remove", "set"]
    );
    assert_eq!(restricted(&schema, "SubscriptionFilterInput"), ["actions"]);

    // A link change over another type is not the generated shape.
    let forged =
        FinishedSchema::parse(&sdl.replace("set: [ChildKeyInput!], add", "set: [String!], add"))
            .unwrap();
    let Some(SchemaType::InputObject(fields)) = forged.types.get("ParentChildrenLinkChangeInput")
    else {
        panic!("link input");
    };
    let error = restrict_input_fields(&forged, &semantics, "ParentChildrenLinkChangeInput", fields)
        .expect_err("generated link mismatch");
    assert!(
        error
            .to_string()
            .contains("ParentChildrenLinkChangeInput.set")
    );

    // Runtime link inputs describe join-table collections, not to-one relations.
    let mut one = semantics.clone();
    let field = one
        .entities
        .iter_mut()
        .find(|entity| entity.entity_name == "Parent")
        .unwrap()
        .fields
        .iter_mut()
        .find(|field| field.field_name == "children")
        .unwrap();
    field.type_ref = GraphqlSemanticTypeRef::named("Child", GraphqlSemanticTypeKind::Object, true);
    let relation = field.relationship.as_mut().unwrap();
    relation.cardinality = GraphqlSemanticRelationshipCardinality::One;
    relation.arguments.clear();
    relation.collection_bound = None;
    let one = GraphqlSemanticCatalog::compose_descriptors(one.entities, one.operations).unwrap();
    for name in ["ParentLinksInput", "ParentChildrenLinkChangeInput"] {
        let Some(SchemaType::InputObject(fields)) = schema.types.get(name) else {
            panic!("{name}");
        };
        let error = restrict_input_fields(&schema, &one, name, fields)
            .expect_err("generated links require a collection");
        assert!(error.to_string().contains("ParentLinksInput.children"));
    }
}

#[test]
fn aggregate_field_names_match_exactly_and_never_admit_a_normalised_collision() {
    let (sdl, semantics) = colliding_aggregate_fixture();
    let entity = semantics
        .entities
        .iter()
        .find(|entity| entity.entity_name == "Parent")
        .expect("parent entity");
    assert_eq!(
        aggregate_semantic_field(entity, "NAME")
            .expect("exact private field")
            .export,
        GraphqlSemanticExport::NeverExport
    );
    assert!(aggregate_semantic_field(entity, "Name").is_err());

    let schema = FinishedSchema::parse(
            "schema { query: Query } type Query { x: String } enum ParentAggregateField { name NAME Name amount }",
        )
        .expect("enum schema parses");
    assert_eq!(
        restricted_enum_values(
            &schema,
            &semantics,
            "ParentAggregateField",
            &[
                "name".to_owned(),
                "NAME".to_owned(),
                "Name".to_owned(),
                "amount".to_owned(),
            ],
        )
        .expect("enum restriction"),
        vec!["name".to_owned(), "amount".to_owned()]
    );

    let catalog = AiGraphqlQueryCapabilityCatalog::compile(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        &sdl,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("aggregate capabilities compile");
    let capability = catalog
        .capabilities()
        .find(|capability| capability.is_aggregate())
        .expect("aggregate capability");
    for selected in ["NAME", "Name"] {
        assert!(
            capability
                .compile(json!({
                    "arguments": {
                        "groupBy": [selected],
                        "metrics": [{ "operator": "COUNT" }]
                    },
                    "maximumItems": 5
                }))
                .is_err(),
            "{selected} must not group through the exportable field"
        );
        assert!(
            capability
                .compile(json!({
                    "arguments": {
                        "groupBy": ["name"],
                        "metrics": [{ "operator": "COUNT", "field": selected }]
                    },
                    "maximumItems": 5
                }))
                .is_err(),
            "{selected} must not aggregate through the exportable field"
        );
    }
    capability
        .compile(json!({
            "arguments": {
                "groupBy": ["name"],
                "metrics": [{ "operator": "COUNT", "field": "name" }]
            },
            "maximumItems": 5
        }))
        .expect("exact exportable field still aggregates");
}

#[test]
fn an_oversized_query_schema_excludes_only_its_own_root() {
    let complete = two_root_catalog(AiGraphqlQueryCapabilityOptions::default()).expect("catalogue");
    assert!(complete.excluded_capabilities().is_empty());
    let mut sized = complete
        .capabilities()
        .map(|capability| (compact_bytes(capability), capability.clone()))
        .collect::<Vec<_>>();
    sized.sort_by_key(|(bytes, _)| *bytes);
    assert_eq!(sized.len(), 2);
    let (small_bytes, small) = &sized[0];
    let (large_bytes, large) = &sized[1];
    assert!(small_bytes < large_bytes);

    let _ceiling = ProviderSchemaCeiling::set(*small_bytes);
    let isolated = two_root_catalog(AiGraphqlQueryCapabilityOptions::default()).expect("catalogue");
    // The other root of the target still compiles, with the same identity.
    assert_eq!(isolated.capabilities().count(), 1);
    assert_eq!(
        isolated
            .capability(small.id())
            .expect("retained capability")
            .fingerprint(),
        small.fingerprint()
    );
    assert!(isolated.capability(large.id()).is_none());
    assert_ne!(isolated.fingerprint(), complete.fingerprint());
    // The exclusion is visible to operators.
    let [exclusion] = isolated.excluded_capabilities() else {
        panic!("one exclusion expected");
    };
    assert_eq!(exclusion.operation_kind(), GraphqlOperationKind::Query);
    assert_eq!(exclusion.field_name(), large.field_name());
    assert_eq!(
        exclusion.reason(),
        AiGraphqlCapabilityExclusionReason::ProviderSchemaTooLarge
    );
    assert_eq!(exclusion.schema_bytes(), *large_bytes);
    assert_eq!(exclusion.maximum_schema_bytes(), *small_bytes);
    assert!(exclusion.to_string().contains(large.field_name()));
}

#[test]
fn oversized_mutation_and_subscription_schemas_are_excluded_not_fatal() {
    let _ceiling = ProviderSchemaCeiling::set(64);
    let mutations = AiGraphqlMutationCapabilityCatalog::compile_with_options(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        SDL,
        &mutation_semantic_catalog(),
        AiGraphqlQueryCapabilityLimits::default(),
        AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
            AiCustomInputDisclosure::new()
                .with_exportable_field("ParentMutationInput", "name")
                .expect("declared field"),
        ),
    )
    .expect("mutation catalogue");
    assert_eq!(mutations.capabilities().count(), 0);
    assert_eq!(
        mutations
            .excluded_capabilities()
            .iter()
            .map(|exclusion| (exclusion.operation_kind(), exclusion.field_name()))
            .collect::<Vec<_>>(),
        [
            (GraphqlOperationKind::Mutation, "CreateParent"),
            (GraphqlOperationKind::Mutation, "UpdateParent"),
        ]
    );

    let subscriptions = AiGraphqlSubscriptionCapabilityCatalog::compile(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        &subscription_sdl(),
        &subscription_semantic_catalog(GraphqlSubscriptionReplayMode::ReplayThenLive),
        AiGraphqlSubscriptionCapabilityLimits::default(),
    )
    .expect("subscription catalogue");
    assert_eq!(subscriptions.capabilities().count(), 0);
    let [exclusion] = subscriptions.excluded_capabilities() else {
        panic!("one exclusion expected");
    };
    assert_eq!(
        exclusion.operation_kind(),
        GraphqlOperationKind::Subscription
    );
    assert_eq!(exclusion.field_name(), "ParentChanged");
}

#[test]
fn transient_input_reachability_scales_linearly_on_cross_referencing_schemas() {
    for (entities, degree) in [(40, 4), (200, 6)] {
        for mark_last_transient in [false, true] {
            let sdl = relation_filter_sdl(entities, degree, mark_last_transient);
            let started = std::time::Instant::now();
            let schema = FinishedSchema::parse(&sdl).expect("schema parses");
            let mut any_transient = false;
            for i in 0..entities {
                let root = schema
                    .operation_root_field(GraphqlOperationKind::Query, &format!("e{i}s"))
                    .expect("root");
                if root
                    .arguments
                    .values()
                    .any(|input| schema.input_has_transient(input))
                {
                    any_transient = true;
                }
                let elapsed = started.elapsed();
                assert!(
                    elapsed < std::time::Duration::from_secs(1),
                    "transient reachability exceeded 1s for entities={entities} degree={degree} root=e{i}s transient={mark_last_transient}: {elapsed:?}"
                );
            }
            assert_eq!(
                any_transient, mark_last_transient,
                "entities={entities} degree={degree} mark_last_transient={mark_last_transient}"
            );
        }
    }
}

#[test]
fn deep_non_transient_input_chain_is_not_treated_as_transient() {
    let build_chain = |depth: usize, transient_leaf: bool| {
        let mut sdl = String::from(
            "directive @transientInput on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION\n\
                 type Query { ping: Boolean! }\n\
                 type Record { id: ID! }\n",
        );
        for i in 0..depth {
            sdl.push_str(&format!(
                "input Chain{i} {{ leaf: String next: Chain{} }}\n",
                i + 1
            ));
        }
        let leaf_field = if transient_leaf {
            "leaf: String @transientInput"
        } else {
            "leaf: String"
        };
        sdl.push_str(&format!("input Chain{depth} {{ {leaf_field} }}\n"));
        sdl.push_str("type Mutation { change(input: Chain0!): Record! }\n");
        sdl
    };

    let clean_schema = FinishedSchema::parse(&build_chain(80, false)).expect("clean schema");
    let clean_root = clean_schema
        .operation_root_field(GraphqlOperationKind::Mutation, "change")
        .expect("mutation root");
    assert!(
        !clean_root
            .arguments
            .values()
            .any(|input| clean_schema.input_has_transient(input)),
        "deep non-transient input-object chain must not be treated as transient"
    );

    let marked_schema = FinishedSchema::parse(&build_chain(80, true)).expect("marked schema");
    let marked_root = marked_schema
        .operation_root_field(GraphqlOperationKind::Mutation, "change")
        .expect("mutation root");
    assert!(
        marked_root
            .arguments
            .values()
            .any(|input| marked_schema.input_has_transient(input)),
        "deep input-object chain ending in @transientInput must be detected as transient"
    );
}

#[test]
fn plan_schema_shares_arc_and_materializes_verbose_argument_schema_lazily() {
    let capability = json_codec_capability(AiGraphqlQueryCapabilityLimits::default());
    let cloned = capability.clone();

    // Compact plan schema shares its backing `Arc<Value>` across clones.
    assert!(Arc::ptr_eq(
        &capability.compact_argument_schema.value,
        &cloned.compact_argument_schema.value,
    ));

    // Verbose argument schema is not retained until requested, and clones
    // made before first access share the lazily materialized `PlanSchema`.
    match &capability.argument_schema {
        ArgumentPlanSchema::Lazy(cell) => assert!(cell.get().is_none()),
        ArgumentPlanSchema::Eager(_) => panic!("query capability should use lazy schema"),
    }
    let verbose = capability.argument_schema();
    assert_eq!(
        json_byte_len(verbose).expect("byte len"),
        capability.argument_schema_bytes
    );
    assert!(std::ptr::eq(verbose, cloned.argument_schema()));
    match (&capability.argument_schema, &cloned.argument_schema) {
        (ArgumentPlanSchema::Lazy(left), ArgumentPlanSchema::Lazy(right)) => {
            assert!(Arc::ptr_eq(left, right));
            assert!(left.get().is_some());
        }
        _ => panic!("clones should preserve lazy schema sharing"),
    }
}

#[test]
fn variable_schema_cache_evicts_lru_entries_beyond_capacity() {
    let capability = json_codec_capability(AiGraphqlQueryCapabilityLimits::default());

    // Populate 128 distinct cached schemas, keeping description "0" hot.
    let hot = capability
        .variable_schema("Int!", Some("0"), ServerPageSchema::None, None)
        .expect("hot schema");
    for index in 1..128 {
        let desc = index.to_string();
        capability
            .variable_schema("Int!", Some(&desc), ServerPageSchema::None, None)
            .expect("schema");
    }
    // Refresh "0" so "1" becomes the least-recently-used entry.
    let hot_again = capability
        .variable_schema("Int!", Some("0"), ServerPageSchema::None, None)
        .expect("hot hit");
    assert!(Arc::ptr_eq(&hot, &hot_again));

    // Inserting the 129th entry evicts the LRU entry ("1") and caches "128".
    let extra = capability
        .variable_schema("Int!", Some("128"), ServerPageSchema::None, None)
        .expect("129th schema");
    let extra_hit = capability
        .variable_schema("Int!", Some("128"), ServerPageSchema::None, None)
        .expect("129th schema cached");
    assert!(Arc::ptr_eq(&extra, &extra_hit));

    // Hot entry "0" was retained; cache size stays strictly bounded at 128.
    let hot_still_cached = capability
        .variable_schema("Int!", Some("0"), ServerPageSchema::None, None)
        .expect("hot retained");
    assert!(Arc::ptr_eq(&hot, &hot_still_cached));
    assert_eq!(
        capability.variable_schemas.0.lock().unwrap().entries.len(),
        128
    );
}

#[test]
fn subscription_catalog_compiles_without_wasted_query_mode_plan_schema() {
    let sdl = subscription_sdl();
    let semantic_catalog =
        subscription_semantic_catalog(GraphqlSubscriptionReplayMode::ReplayThenLive);
    let limits = AiGraphqlSubscriptionCapabilityLimits::default();

    TEST_BUILD_PLAN_SCHEMA_CALLS.with(|calls| calls.set(0));
    TEST_BUILD_COMPACT_PLAN_SCHEMA_CALLS.with(|calls| calls.set(0));

    let catalog = AiGraphqlSubscriptionCapabilityCatalog::compile(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
        &sdl,
        &semantic_catalog,
        limits,
    )
    .expect("replayable subscription catalog");

    let plan_calls = TEST_BUILD_PLAN_SCHEMA_CALLS.with(std::cell::Cell::get);
    let compact_calls = TEST_BUILD_COMPACT_PLAN_SCHEMA_CALLS.with(std::cell::Cell::get);
    let capability = catalog.capabilities().next().expect("capability");
    let schema = FinishedSchema::parse(&sdl).expect("schema");
    let operation = semantic_catalog
        .operations
        .iter()
        .find(|op| {
            op.kind == GraphqlOperationKind::Subscription
                && op.field_name == capability.field_name()
        })
        .expect("subscription op");
    let root_field = schema
        .operation_root_field(GraphqlOperationKind::Subscription, &operation.field_name)
        .expect("root field");
    let output = resolve_query_output(
        &schema,
        &semantic_catalog,
        operation,
        &root_field.ty,
        limits.query,
    )
    .expect("output");
    let observation = operation
        .subscription_observation
        .as_ref()
        .expect("observation");
    let max_duration = observation
        .maximum_duration_seconds
        .expect("duration")
        .min(limits.maximum_duration_seconds);
    let max_events = observation
        .maximum_events
        .expect("events")
        .min(limits.maximum_events);
    let (expected_plan, _) = subscription_plan_schema(
        &schema,
        &semantic_catalog,
        operation,
        &output,
        limits.query,
        max_duration,
        max_events,
    )
    .expect("expected plan schema");
    let expected_compact = compact_subscription_plan_schema(
        &schema,
        &semantic_catalog,
        operation,
        &output,
        limits.query,
        max_duration,
        max_events,
    )
    .expect("expected compact schema");
    let expected_fingerprint = sha256_json(&json!({
        "version": AI_GRAPHQL_SUBSCRIPTION_CAPABILITY_VERSION,
        "id": capability.id().as_str(),
        "target": "inventory.graphql",
        "schema": hex::encode(Sha256::digest(sdl.as_bytes())),
        "semantic_catalog": semantic_catalog.fingerprint,
        "operation": operation.fingerprint,
        "argument_schema": &expected_plan,
        "limits": limits,
        "maximum_duration_seconds": max_duration,
        "maximum_events": max_events,
    }));

    assert_eq!(capability.argument_schema(), &expected_plan);
    assert_eq!(capability.compact_argument_schema(), &expected_compact);
    assert_eq!(capability.fingerprint(), expected_fingerprint);
    assert_eq!(
        plan_calls, 1,
        "subscription compilation must not build and discard a query-mode argument_schema"
    );
    assert_eq!(
        compact_calls, 1,
        "subscription compilation must not build and discard a query-mode compact_argument_schema"
    );
}

#[test]
fn reused_schema_bytes_match_canonical_fingerprint_envelopes() {
    let closed = json!({
        "type": "object",
        "properties": { "z": { "enum": [3, "quoted\"\n☃", null, 0.25] }, "a": false },
    });
    let compact = json!({
        "type": "array",
        "items": { "enum": ["BY_NAME", "BY_ID"] },
    });
    let schemas = CapabilitySchemaBytes::new(&closed, &compact);
    for envelope in [
        json!({ "version": 3, "semantic_catalog": "catalog", "schema": "sdl", "id": "id" }),
        json!({
            "version": 1, "kind": "contract", "id": "id",
            "output": { "z": [], "a": {} }, "root_bound": null,
        }),
    ] {
        let mut original = envelope.clone();
        original["argument_schema"] = closed.clone();
        original["compact_argument_schema"] = compact.clone();
        assert_eq!(
            schemas.envelope_bytes(envelope),
            canonical_json_bytes(&original)
        );
    }
}

#[test]
fn pinned_query_catalogue_rejects_a_target_without_generated_roots() {
    use graphql_orm_operation_catalog::{
        GraphqlGeneratedResolverSource, GraphqlResolverCatalog, GraphqlResolverCatalogBindingV1,
        GraphqlServedField, GraphqlServedObjects,
    };

    let semantic = semantic_catalog();
    let export = GraphqlResolverCatalog::compose(
        &semantic,
        [GraphqlGeneratedResolverSource::new("Parent")
            .with_relation_fields(vec!["children".into()])],
        &GraphqlServedObjects::new()
            .with_object(
                "Parent",
                [GraphqlServedField::new("children", "ChildConnection!")
                    .with_argument("page", "PageInput")],
            )
            .with_object("Child", [])
            .with_object(
                "ChildConnection",
                [GraphqlServedField::new("edges", "[ChildEdge!]!")],
            )
            .with_object("ChildEdge", [GraphqlServedField::new("node", "Child!")]),
    )
    .expect("resolver catalogue");
    let binding = GraphqlResolverCatalogBindingV1::new(&export.fingerprint).unwrap();
    let catalog = AiGraphqlQueryCapabilityCatalog::compile_with_resolver_catalog(
        "inventory",
        GraphqlExecutionTargetId::parse("inventory.graphql").unwrap(),
        &query_sdl(),
        &semantic,
        AiGraphqlQueryCapabilityLimits::default(),
        AiGraphqlQueryCapabilityOptions::default(),
        &binding,
        &export.export_json().unwrap(),
    );
    // This fixture has a handwritten query root, outside the strict target.
    assert!(catalog.is_err());
}

/// The keyset fixture's `SubscriptionsKeyset` root, with `connection` as
/// the body of `SubscriptionConnection`.
fn keyset_root_with_connection(connection: &str) -> AiGraphqlQueryCapability {
    let (sdl, base) = input_collision_fixture(false);
    let sdl = sdl
        .replace(
            "type SubscriptionConnection { edges: [SubscriptionEdge!]! }",
            &format!(
                "type SubscriptionConnection {{ {connection} }}
                 type PageInfo {{ hasNextPage: Boolean!, endCursor: String }}"
            ),
        )
        .replace(
            "type Query {",
            "type Query {
                SubscriptionsKeyset(page: KeysetPageInput!): SubscriptionConnection!
             ",
        )
        + "\ninput KeysetPageInput { after: String, limit: Int, includeTotalCount: Boolean! = false }";
    let keyset = GraphqlSemanticOperationDescriptor::generated(
        GraphqlOperationKind::Query,
        GeneratedGraphqlOperationCategory::KeysetList,
        "Subscription",
        "SubscriptionsKeyset",
        "Read a bounded keyset page.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "page".to_owned(),
            description: "Page settings.".to_owned(),
            type_ref: GraphqlSemanticTypeRef::named(
                "KeysetPageInput",
                GraphqlSemanticTypeKind::Object,
                false,
            ),
        }],
        GraphqlSemanticTypeRef::named(
            "SubscriptionConnection",
            GraphqlSemanticTypeKind::Object,
            false,
        ),
        true,
    )
    .unwrap();
    let semantics = GraphqlSemanticCatalog::compose_descriptors(
        base.entities,
        base.operations.into_iter().chain([keyset]),
    )
    .unwrap();
    input_collision_capabilities(&sdl, &semantics)
        .capabilities()
        .find(|capability| capability.field_name() == "SubscriptionsKeyset")
        .unwrap()
        .clone()
}

#[test]
fn contract_fingerprint_covers_continuation_and_the_output_route() {
    let continuable =
        keyset_root_with_connection("edges: [SubscriptionEdge!]!, pageInfo: PageInfo!");
    let without_page_info = keyset_root_with_connection("edges: [SubscriptionEdge!]!");
    let renamed_route =
        keyset_root_with_connection("entries: [SubscriptionEdge!]!, pageInfo: PageInfo!");
    assert!(continuable.supports_continuation());
    assert!(!without_page_info.supports_continuation());
    assert!(renamed_route.supports_continuation());
    for changed in [&without_page_info, &renamed_route] {
        // The plan schemas the model is shown are the same; only the
        // resolved continuation or output route differs.
        assert_eq!(changed.argument_schema(), continuable.argument_schema());
        assert_eq!(
            changed.compact_argument_schema(),
            continuable.compact_argument_schema()
        );
        assert_ne!(
            changed.contract_fingerprint(),
            continuable.contract_fingerprint()
        );
    }
    // The same inputs give the same contract.
    assert_eq!(
        keyset_root_with_connection("edges: [SubscriptionEdge!]!, pageInfo: PageInfo!")
            .contract_fingerprint(),
        continuable.contract_fingerprint()
    );
}

#[test]
fn first_id_reads_reuse_validated_semantics_and_match_the_raw_binding() {
    use crate::execution::RAW_SEMANTIC_BINDINGS;

    let (sdl, semantics) = input_collision_fixture(false);
    let offset = input_collision_capabilities(&sdl, &semantics)
        .capabilities()
        .find(|capability| capability.field_name() == "Subscriptions")
        .unwrap()
        .clone();
    let keyset = keyset_root_with_connection("edges: [SubscriptionEdge!]!, pageInfo: PageInfo!");
    let plan = json!({
        "arguments": {},
        "relationshipArguments": {},
        "relationshipMaximumItems": {},
        "selections": ["id"],
        "maximumItems": 1,
    });

    for capability in [&offset, &keyset] {
        let paged = capability.supports_continuation();
        RAW_SEMANTIC_BINDINGS.with(|count| count.set(0));
        let compiled = if paged {
            capability.compile_compact_page(plan.clone(), None)
        } else {
            capability.compile_compact(plan.clone())
        }
        .expect("first ID read");
        let raw_binding_calls = RAW_SEMANTIC_BINDINGS.with(std::cell::Cell::get);
        let descriptor = compiled.descriptor();
        let actual = descriptor.graphql_contract.as_ref().unwrap();
        let mut unbound = actual.clone();
        unbound.semantic_operation = None;
        let expected = unbound
            .clone()
            .with_semantic_operation_kind(
                &capability.semantic_catalog,
                GraphqlOperationKind::Query,
                capability.field_name(),
                &descriptor.document,
            )
            .unwrap();
        assert_eq!(
            serde_json::to_vec(actual).unwrap(),
            serde_json::to_vec(&expected).unwrap(),
        );
        assert_eq!(raw_binding_calls, 0);

        let mut stale = (*capability.semantic_catalog).clone();
        stale.fingerprint = "0".repeat(64);
        assert!(
            unbound
                .with_semantic_operation_kind(
                    &stale,
                    GraphqlOperationKind::Query,
                    capability.field_name(),
                    &descriptor.document,
                )
                .is_err()
        );

        let mut too_many = plan.clone();
        too_many["maximumItems"] = json!(capability.limits.maximum_list_items + 1);
        for invalid in [too_many, json!({ "selections": ["id"] })] {
            let result = if paged {
                capability.compile_compact_page(invalid, None)
            } else {
                capability.compile_compact(invalid)
            };
            assert!(result.is_err());
        }
    }
}

#[test]
fn keyset_pages_select_server_page_info_and_take_a_server_cursor() {
    let (sdl, base) = input_collision_fixture(false);
    let sdl = sdl
        .replace(
            "type SubscriptionConnection { edges: [SubscriptionEdge!]! }",
            "type SubscriptionConnection { edges: [SubscriptionEdge!]!, pageInfo: PageInfo! }
             type PageInfo { hasNextPage: Boolean!, endCursor: String }",
        )
        .replace(
            "type Query {",
            "type Query {
                SubscriptionsKeyset(page: KeysetPageInput!): SubscriptionConnection!
             ",
        )
        + "\ninput KeysetPageInput { after: String, limit: Int, includeTotalCount: Boolean! = false }";
    assert!(sdl.contains("pageInfo: PageInfo!"), "{sdl}");
    let keyset = GraphqlSemanticOperationDescriptor::generated(
        GraphqlOperationKind::Query,
        GeneratedGraphqlOperationCategory::KeysetList,
        "Subscription",
        "SubscriptionsKeyset",
        "Read a bounded keyset page.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "page".to_owned(),
            description: "Page settings.".to_owned(),
            type_ref: GraphqlSemanticTypeRef::named(
                "KeysetPageInput",
                GraphqlSemanticTypeKind::Object,
                false,
            ),
        }],
        GraphqlSemanticTypeRef::named(
            "SubscriptionConnection",
            GraphqlSemanticTypeKind::Object,
            false,
        ),
        true,
    )
    .unwrap();
    let semantics = GraphqlSemanticCatalog::compose_descriptors(
        base.entities,
        base.operations.into_iter().chain([keyset]),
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
    assert!(keyset.supports_continuation());
    // An offset page belongs to the model's own arguments.
    assert!(!offset.supports_continuation());

    let plan = json!({
        "arguments": {},
        "relationshipArguments": {},
        "relationshipMaximumItems": {},
        "selections": ["id"],
        "maximumItems": 2,
    });
    let unpaged = keyset.compile_compact(plan.clone()).unwrap();
    assert!(!unpaged.is_page());
    assert!(!unpaged.descriptor().document.contains("pageInfo"));
    let first = keyset.compile_compact_page(plan.clone(), None).unwrap();
    assert!(first.is_page());
    assert!(
        first
            .descriptor()
            .document
            .contains("{ edges { node { id } } pageInfo { hasNextPage endCursor } }"),
        "{}",
        first.descriptor().document
    );
    assert_eq!(first.variables(), &json!({"v0": {"limit": 2}}));
    assert_ne!(first.plan_fingerprint(), unpaged.plan_fingerprint());
    // The page info is server state, not part of the disclosure.
    assert_eq!(
        first.disclosure_schema().fingerprint(),
        unpaged.disclosure_schema().fingerprint()
    );
    let next = keyset
        .compile_compact_page(plan.clone(), Some("cursor-1"))
        .unwrap();
    assert_eq!(
        next.variables(),
        &json!({"v0": {"limit": 2, "after": "cursor-1"}})
    );
    assert_ne!(next.plan_fingerprint(), first.plan_fingerprint());
    // Debug output of a page never carries its server-held cursor.
    assert!(!format!("{next:?}").contains("cursor-1"));
    assert!(format!("{unpaged:?}").contains("limit"));
    for cursor in [
        String::new(),
        "c".repeat(AI_GRAPHQL_QUERY_MAXIMUM_CURSOR_BYTES + 1),
        "cursor\n".to_owned(),
    ] {
        assert!(
            keyset
                .compile_compact_page(plan.clone(), Some(&cursor))
                .is_err()
        );
    }
    assert!(offset.compile_compact_page(plan.clone(), None).is_err());
    // The model still cannot address the keyset position.
    let mut supplied = plan.clone();
    supplied["arguments"]["page"] = json!({"after": "cursor-1"});
    assert!(keyset.compile_compact(supplied.clone()).is_err());
    assert!(keyset.compile_compact_page(supplied, None).is_err());

    let node = json!({"node": {"id": "subscription-1"}});
    let mut data = json!({"SubscriptionsKeyset": {
        "edges": [node.clone()],
        "pageInfo": {"hasNextPage": true, "endCursor": "cursor-2"},
    }});
    let page_info = next.take_page_info(&mut data).unwrap().unwrap();
    assert_eq!(page_info.next_cursor(), Some("cursor-2"));
    assert!(!format!("{page_info:?}").contains("cursor-2"));
    assert_eq!(
        data,
        json!({"SubscriptionsKeyset": {"edges": [node.clone()]}})
    );
    next.disclosure_schema()
        .evaluate_graphql_with_record_limit(&data, 10)
        .unwrap();
    // An unpaged query leaves its response alone.
    let mut untouched = data.clone();
    assert_eq!(unpaged.take_page_info(&mut untouched).unwrap(), None);
    assert_eq!(untouched, data);

    let last = |page_info: Value| {
        let mut data = json!({"SubscriptionsKeyset": {"edges": [], "pageInfo": page_info}});
        next.take_page_info(&mut data)
    };
    let end = last(json!({"hasNextPage": false, "endCursor": "cursor-3"}))
        .unwrap()
        .unwrap();
    assert_eq!(end.next_cursor(), None);
    let oversized = last(json!({
        "hasNextPage": true,
        "endCursor": "c".repeat(AI_GRAPHQL_QUERY_MAXIMUM_CURSOR_BYTES + 1),
    }))
    .unwrap()
    .unwrap();
    assert_eq!(oversized.next_cursor(), None);
    for malformed in [
        json!({"hasNextPage": true}),
        json!({"hasNextPage": "yes", "endCursor": null}),
        json!({"hasNextPage": true, "endCursor": 7}),
        json!({"hasNextPage": true, "endCursor": "c", "startCursor": "b"}),
    ] {
        assert!(last(malformed).is_err());
    }
    assert!(
        next.take_page_info(&mut json!({"SubscriptionsKeyset": {"edges": []}}))
            .is_err()
    );
    assert!(next.take_page_info(&mut json!({})).is_err());
    let empty = next
        .take_page_info(&mut json!({"SubscriptionsKeyset": null}))
        .unwrap()
        .unwrap();
    assert!(!empty.has_next_page);
}

#[test]
fn changed_where_ceiling_refusal_matches_unknown_predicate_error() {
    let sdl = r#"
        directive @changedWhere(
            eq: String!
            inclusion: String!
            maxItems: Int!
            fields: [String!]!
        ) on FIELD_DEFINITION

        schema { query: Query, subscription: Subscription }
        scalar ChangedWhereInput
        type Query { health: Boolean! }
        type Record {
            id: String!
            status: String!
        }
        type Subscription {
            RecordChanged(where: ChangedWhereInput): Record!
                @changedWhere(eq: "eq", inclusion: "in", maxItems: 4, fields: ["id:String", "status:String"])
        }
    "#;
    let entity = GraphqlEntitySemanticMetadata {
        entity_name: "Record".to_owned(),
        description: "Tracked record.".to_owned(),
        default_classification: GraphqlSemanticClassification::Public,
        fields: vec![
            scalar_field(
                "id",
                GraphqlSemanticClassification::Public,
                GraphqlSemanticExport::Exportable,
            ),
            scalar_field(
                "status",
                GraphqlSemanticClassification::Confidential,
                GraphqlSemanticExport::Exportable,
            ),
        ]
        .into_boxed_slice(),
        label_fields: Vec::new(),
        generated_input_members: Vec::new(),
        record_version: None,
    };
    let generated_sub = GeneratedGraphqlOperationDescriptor::generated_with_authorization(
        "tests::Record",
        "Record",
        "not_transportable",
        "sqlite",
        GraphqlOperationKind::Subscription,
        GeneratedGraphqlOperationCategory::Subscription,
        "RecordChanged",
        vec![
            GraphqlOperationArgumentDescriptor::generated_with_description(
                "where",
                "Changed filter.",
                "Option<ChangedWhereInput>",
                "ChangedWhereInput",
            ),
        ],
        "Record",
        "Record!",
        "changed-where-test-v1",
        graphql_orm_operation_catalog::GraphqlAuthorizationRequirement::Public,
    );
    let generated_sub: &'static [GeneratedGraphqlOperationDescriptor] =
        Box::leak(vec![generated_sub].into_boxed_slice());
    let composed = GraphqlSemanticCatalog::compose_with_custom(
        vec![entity.clone()],
        &GraphqlOperationCatalog::compose([(generated_sub, false, true)]),
        std::iter::empty(),
    )
    .expect("subscription semantics");
    let operation = composed
        .operations
        .into_iter()
        .next()
        .expect("generated subscription operation")
        .with_subscription_observation(GraphqlSubscriptionObservationDescriptor {
            replay_mode: GraphqlSubscriptionReplayMode::ReplayThenLive,
            maximum_duration_seconds: Some(120),
            maximum_events: Some(10),
            condition_fields: Vec::new(),
        })
        .expect("subscription observation");
    let semantics =
        GraphqlSemanticCatalog::compose_descriptors([entity], [operation]).expect("semantics");
    let catalog = AiGraphqlSubscriptionCapabilityCatalog::compile_with_options(
        "changed-where-uniform",
        GraphqlExecutionTargetId::parse("changed.graphql").expect("target"),
        sdl,
        &semantics,
        AiGraphqlSubscriptionCapabilityLimits {
            changed_where_target_maximum_items: Some(4),
            ..Default::default()
        },
        AiGraphqlQueryCapabilityOptions::default()
            .with_unguarded_changed_entities(["Record".to_owned()]),
    )
    .expect("subscription capability catalog");
    let capability = catalog.capabilities().next().expect("capability");
    let unprojected_where =
        capability.compact_argument_schema()["properties"]["arguments"]["properties"]["where"]
            ["properties"]
            .as_object()
            .expect("unprojected Changed where fields must exist");
    assert!(unprojected_where.contains_key("id"));
    assert!(unprojected_where.contains_key("status"));
    let (_signature, projected_schema) = capability
        .broker_projection(DataClassification::Internal)
        .expect("broker projection");
    let projected_where =
        projected_schema["properties"]["arguments"]["properties"]["where"]["properties"]
            .as_object()
            .expect("projected Changed where fields must include id");
    assert!(projected_where.contains_key("id"));
    assert!(!projected_where.contains_key("status"));

    let reset_counters = || {
        SUBSCRIPTION_PLAN_PREVALIDATIONS.with(|count| count.set(0));
        SUBSCRIPTION_SCHEMA_VALIDATIONS.with(|count| count.set(0));
        COMPACT_SUBSCRIPTION_SCHEMA_VALIDATIONS.with(|count| count.set(0));
    };
    let snapshot_counters = || {
        (
            SUBSCRIPTION_PLAN_PREVALIDATIONS.with(std::cell::Cell::get),
            COMPACT_SUBSCRIPTION_SCHEMA_VALIDATIONS.with(std::cell::Cell::get),
            SUBSCRIPTION_SCHEMA_VALIDATIONS.with(std::cell::Cell::get),
        )
    };

    let allowed_plan = json!({
        "arguments": {"where": {"id": {"eq": "rec-1"}}},
        "selections": ["id"],
        "relationshipArguments": {},
        "relationshipMaximumItems": {},
        "timeoutSeconds": 60,
        "maximumEvents": 2
    });
    let unknown_plan = json!({
        "arguments": {"where": {"unknownField": {"eq": "ready"}}},
        "selections": ["id"],
        "relationshipArguments": {},
        "relationshipMaximumItems": {},
        "timeoutSeconds": 60,
        "maximumEvents": 2
    });
    let unknown_invalid_operand = json!({
        "arguments": {"where": {"unknownField": {"eq": 123}}},
        "selections": ["id"],
        "relationshipArguments": {},
        "relationshipMaximumItems": {},
        "timeoutSeconds": 60,
        "maximumEvents": 2
    });
    let hidden_plan = json!({
        "arguments": {"where": {"status": {"eq": "ready"}}},
        "selections": ["id"],
        "relationshipArguments": {},
        "relationshipMaximumItems": {},
        "timeoutSeconds": 60,
        "maximumEvents": 2
    });
    let hidden_invalid_operand = json!({
        "arguments": {"where": {"status": {"eq": 123}}},
        "selections": ["id"],
        "relationshipArguments": {},
        "relationshipMaximumItems": {},
        "timeoutSeconds": 60,
        "maximumEvents": 2
    });

    // Standalone check_changed_where_ceiling rejects hidden and unknown
    // predicate fields through the exact same pre-compilation path.
    reset_counters();
    let standalone_unknown_err = capability
        .check_changed_where_ceiling(&unknown_plan, DataClassification::Internal)
        .expect_err("standalone ceiling check must reject unknown predicate field");
    let standalone_unknown_path = snapshot_counters();

    reset_counters();
    let standalone_hidden_err = capability
        .check_changed_where_ceiling(&hidden_plan, DataClassification::Internal)
        .expect_err("standalone ceiling check must reject hidden predicate field");
    let standalone_hidden_path = snapshot_counters();

    reset_counters();
    let standalone_hidden_operand_err = capability
        .check_changed_where_ceiling(&hidden_invalid_operand, DataClassification::Internal)
        .expect_err("standalone ceiling check must reject hidden predicate with bad operand");
    let standalone_hidden_operand_path = snapshot_counters();

    assert_eq!(standalone_unknown_path, (1, 0, 0));
    assert_eq!(standalone_hidden_path, standalone_unknown_path);
    assert_eq!(standalone_hidden_operand_path, standalone_unknown_path);
    assert_eq!(
        format!("{standalone_hidden_err:?}"),
        format!("{standalone_unknown_err:?}")
    );
    assert_eq!(
        format!("{standalone_hidden_operand_err:?}"),
        format!("{standalone_unknown_err:?}")
    );

    // Unified ceiling-checked compilation runs structural prevalidation
    // once and rejects hidden and unknown predicate fields before JSON
    // Schema validation with the exact same error and path.
    reset_counters();
    let unknown_err = capability
        .compile_compact_with_changed_where_ceiling(
            unknown_plan.clone(),
            DataClassification::Internal,
        )
        .expect_err("unknown predicate field must fail");
    let unknown_path = snapshot_counters();

    reset_counters();
    let unknown_operand_err = capability
        .compile_compact_with_changed_where_ceiling(
            unknown_invalid_operand,
            DataClassification::Internal,
        )
        .expect_err("unknown predicate field with bad operand must fail");
    let unknown_operand_path = snapshot_counters();

    reset_counters();
    let hidden_err = capability
        .compile_compact_with_changed_where_ceiling(
            hidden_plan.clone(),
            DataClassification::Internal,
        )
        .expect_err("hidden predicate field above ceiling must fail");
    let hidden_path = snapshot_counters();

    reset_counters();
    let hidden_operand_err = capability
        .compile_compact_with_changed_where_ceiling(
            hidden_invalid_operand,
            DataClassification::Internal,
        )
        .expect_err("hidden predicate field with bad operand must fail");
    let hidden_operand_path = snapshot_counters();

    assert_eq!(unknown_path, (1, 0, 0));
    assert_eq!(unknown_operand_path, unknown_path);
    assert_eq!(hidden_path, unknown_path);
    assert_eq!(hidden_operand_path, unknown_path);
    assert_eq!(format!("{hidden_err:?}"), format!("{unknown_err:?}"));
    assert_eq!(
        format!("{hidden_operand_err:?}"),
        format!("{unknown_err:?}")
    );
    assert_eq!(
        format!("{unknown_operand_err:?}"),
        format!("{unknown_err:?}")
    );
    assert!(matches!(
        hidden_err,
        AiError::InvalidInput(ref message)
            if message == "compact subscription plan does not match the capability schema"
    ));

    // Matches direct compile_compact error for unknown predicate fields.
    let direct_unknown_err = capability
        .compile_compact(unknown_plan)
        .expect_err("direct compile_compact must reject unknown predicate field");
    assert_eq!(format!("{hidden_err:?}"), format!("{direct_unknown_err:?}"));

    // Allowed predicate field prevalidates once, passes the ceiling check,
    // validates once against the compact schema, and compiles cleanly.
    reset_counters();
    capability
        .compile_compact_with_changed_where_ceiling(allowed_plan, DataClassification::Internal)
        .expect("predicate within ceiling must compile");
    assert_eq!(snapshot_counters(), (1, 1, 0));

    // Legacy plan shape uses the matching legacy schema-mismatch message
    // and the exact same pre-compilation path for hidden and unknown fields.
    let legacy_unknown = json!({
        "arguments": {"where": {"unknownField": {"eq": "ready"}}},
        "fields": {"id": true},
        "relationships": {},
        "timeoutSeconds": 60,
        "maximumEvents": 2
    });
    let legacy_hidden = json!({
        "arguments": {"where": {"status": {"eq": "ready"}}},
        "fields": {"id": true},
        "relationships": {},
        "timeoutSeconds": 60,
        "maximumEvents": 2
    });
    reset_counters();
    let legacy_unknown_err = capability
        .compile_compact_with_changed_where_ceiling(
            legacy_unknown.clone(),
            DataClassification::Internal,
        )
        .expect_err("legacy unknown predicate must fail");
    let legacy_unknown_path = snapshot_counters();

    reset_counters();
    let legacy_hidden_err = capability
        .compile_compact_with_changed_where_ceiling(legacy_hidden, DataClassification::Internal)
        .expect_err("legacy hidden predicate must fail");
    let legacy_hidden_path = snapshot_counters();

    assert_eq!(legacy_unknown_path, (1, 0, 0));
    assert_eq!(legacy_hidden_path, legacy_unknown_path);
    assert_eq!(
        format!("{legacy_hidden_err:?}"),
        format!("{legacy_unknown_err:?}")
    );
    assert_eq!(
        format!("{legacy_hidden_err:?}"),
        format!(
            "{:?}",
            capability
                .compile(legacy_unknown)
                .expect_err("legacy unknown predicate must fail")
        )
    );
}
