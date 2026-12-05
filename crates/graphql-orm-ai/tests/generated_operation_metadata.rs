//! Generated application operation metadata and AI classification.

#![cfg(feature = "sqlite")]

use graphql_orm::prelude::*;
use graphql_orm_ai::*;
use serde_json::json;

mod application_surface {
    use graphql_orm::prelude::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "generated_operation_test_records",
        plural = "GeneratedOperationTestRecords"
    )]
    pub struct GeneratedOperationTestRecord {
        #[primary_key]
        pub id: String,
        #[filterable(type = "string")]
        #[sortable]
        pub label: String,
    }

    schema_roots! {
        backend: "sqlite",
        schema_policy: "managed",
        entities: [GeneratedOperationTestRecord],
    }
}

mod hidden_mutation_surface {
    use graphql_orm::prelude::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "hidden_generated_operation_test_records",
        plural = "HiddenGeneratedOperationTestRecords"
    )]
    pub struct HiddenGeneratedOperationTestRecord {
        #[primary_key]
        pub id: String,
        #[sortable]
        pub label: String,
    }

    schema_roots! {
        backend: "sqlite",
        schema_policy: "managed",
        generated_mutations: "none",
        entities: [HiddenGeneratedOperationTestRecord],
    }
}

struct AdmitTestApplication;

impl AiGeneratedGraphqlOperationPolicy for AdmitTestApplication {
    fn is_application_operation(&self, operation: &GraphqlResolverOperationDescriptor) -> bool {
        operation.table_name() == "generated_operation_test_records"
    }
}

fn disclosure_schema(root_field: &str) -> AiDisclosureSchema {
    let rule = AiDisclosureRule::exportable(DataClassification::Internal);
    AiDisclosureSchema::new(
        "generated-records-v1",
        AiDisclosureShape::object(
            rule,
            [(
                root_field.to_owned(),
                AiDisclosureShape::object(
                    rule,
                    [(
                        "edges".to_owned(),
                        AiDisclosureShape::list(
                            rule,
                            10,
                            AiDisclosureShape::object(
                                rule,
                                [(
                                    "node".to_owned(),
                                    AiDisclosureShape::object(
                                        rule,
                                        [("id".to_owned(), AiDisclosureShape::scalar(rule))],
                                    ),
                                )],
                            ),
                        ),
                    )],
                ),
            )],
        ),
    )
    .expect("generated disclosure schema should validate")
}

fn list_operation(catalog: &GraphqlOperationCatalog) -> &GraphqlResolverOperationDescriptor {
    catalog
        .exposed_operations()
        .find(|operation| {
            operation.category() == GeneratedGraphqlOperationCategory::List
                && operation.table_name() == "generated_operation_test_records"
        })
        .expect("generated list resolver should be exposed")
}

fn descriptor(document: &str, contract: GraphqlOperationContract) -> AiToolDescriptor {
    AiToolDescriptor::new(
        "generated.records.list",
        "List visible generated records",
        AiToolOperationKind::Query,
        document,
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }),
    )
    .expect("generated descriptor should validate")
    .with_result_projection("generated-records-projection-v1")
    .with_graphql_contract(contract)
}

#[test]
fn custom_contract_wire_shape_remains_backward_compatible() {
    let document = "query ReviewedCustomRoot { reviewedCustomRoot { id } }";
    let contract = GraphqlOperationContract::new(
        GraphqlExecutionTargetId::parse("local-application").expect("target ID"),
        "complete-host-schema-v1",
        "ReviewedCustomRoot",
        document,
        "custom-root-projection-v1",
        "custom-root-disclosure-v1",
    )
    .expect("custom operation contract should validate");
    let mut encoded = serde_json::to_value(&contract).expect("custom contract should serialize");
    assert!(encoded.get("generated_operation").is_none());

    encoded
        .as_object_mut()
        .expect("contract should encode as an object")
        .remove("generated_operation");
    let decoded: GraphqlOperationContract =
        serde_json::from_value(encoded).expect("legacy custom contract should decode");
    assert_eq!(decoded, contract);
}

#[test]
fn generated_registration_binds_exposure_document_and_host_classification() {
    let catalog = application_surface::graphql_orm_operation_catalog();
    let operation = list_operation(catalog);
    let sdl = format!(
        "type Query {{ {}: Connection! }} type Connection {{ edges: [Edge!]! }} type Edge {{ node: Record! }} type Record {{ id: ID! }}",
        operation.field_name()
    );
    let document = format!(
        "query ReviewedGeneratedRecords {{ {} {{ edges {{ node {{ id }} }} }} }}",
        operation.field_name()
    );
    let disclosure = disclosure_schema(operation.field_name());
    let contract = GraphqlOperationContract::new(
        GraphqlExecutionTargetId::parse("local-application").expect("target ID"),
        finished_schema_fingerprint(&sdl),
        "ReviewedGeneratedRecords",
        &document,
        "generated-records-projection-v1",
        disclosure.fingerprint().to_owned(),
    )
    .expect("base operation contract should validate")
    .with_generated_operation(
        catalog,
        GraphqlOperationKind::Query,
        operation.field_name(),
        &document,
    )
    .expect("generated operation should bind");

    let binding = contract
        .generated_operation()
        .expect("generated binding should be present");
    assert_eq!(binding.catalog_fingerprint(), catalog.fingerprint());
    assert_eq!(binding.operation_fingerprint(), operation.fingerprint());
    assert_eq!(binding.field_name(), operation.field_name());

    let tool = descriptor(&document, contract);
    let mut tool_catalog = AiToolCatalog::new();
    tool_catalog
        .register_generated_with_disclosure(
            &sdl,
            tool.clone(),
            disclosure.clone(),
            catalog,
            &AdmitTestApplication,
        )
        .expect("exact generated application operation should register");
    assert!(tool_catalog.descriptor(&tool.id).is_some());

    let mut legacy_catalog = AiToolCatalog::new();
    assert!(matches!(
        legacy_catalog.register_with_disclosure(&sdl, tool, disclosure),
        Err(AiError::InvalidConfiguration(_))
    ));
}

#[test]
fn generated_registration_rejects_policy_fingerprint_and_document_drift() {
    let catalog = application_surface::graphql_orm_operation_catalog();
    let operation = list_operation(catalog);
    let sdl = format!(
        "type Query {{ {}: Connection! }} type Connection {{ edges: [Edge!]! }} type Edge {{ node: Record! }} type Record {{ id: ID! }}",
        operation.field_name()
    );
    let document = format!(
        "query ReviewedGeneratedRecords {{ {} {{ edges {{ node {{ id }} }} }} }}",
        operation.field_name()
    );
    let disclosure = disclosure_schema(operation.field_name());
    let contract = GraphqlOperationContract::new(
        GraphqlExecutionTargetId::parse("local-application").expect("target ID"),
        finished_schema_fingerprint(&sdl),
        "ReviewedGeneratedRecords",
        &document,
        "generated-records-projection-v1",
        disclosure.fingerprint().to_owned(),
    )
    .expect("base operation contract should validate")
    .with_generated_operation(
        catalog,
        GraphqlOperationKind::Query,
        operation.field_name(),
        &document,
    )
    .expect("generated operation should bind");

    let mut denied_catalog = AiToolCatalog::new();
    assert!(matches!(
        denied_catalog.register_generated_with_disclosure(
            &sdl,
            descriptor(&document, contract.clone()),
            disclosure.clone(),
            catalog,
            &DenyAllAiGeneratedGraphqlOperationPolicy,
        ),
        Err(AiError::InvalidConfiguration(_))
    ));

    let mut encoded = serde_json::to_value(&contract).expect("generated contract should serialize");
    encoded["generated_operation"]["operation_fingerprint"] =
        serde_json::Value::String("0".repeat(64));
    let stale: GraphqlOperationContract =
        serde_json::from_value(encoded).expect("tampered contract shape remains decodable");
    let mut stale_catalog = AiToolCatalog::new();
    assert!(matches!(
        stale_catalog.register_generated_with_disclosure(
            &sdl,
            descriptor(&document, stale),
            disclosure,
            catalog,
            &AdmitTestApplication,
        ),
        Err(AiError::InvalidConfiguration(_))
    ));

    let extra_root = format!(
        "query ReviewedGeneratedRecords {{ {} {{ edges {{ node {{ id }} }} }} __typename }}",
        operation.field_name()
    );
    let extra_contract = GraphqlOperationContract::new(
        GraphqlExecutionTargetId::parse("local-application").expect("target ID"),
        finished_schema_fingerprint(&sdl),
        "ReviewedGeneratedRecords",
        &extra_root,
        "generated-records-projection-v1",
        "disclosure-v1",
    )
    .expect("base operation contract should validate");
    assert!(matches!(
        extra_contract.with_generated_operation(
            catalog,
            GraphqlOperationKind::Query,
            operation.field_name(),
            &extra_root,
        ),
        Err(ToolExecutionError::StaleContract)
    ));
}

#[test]
fn hidden_generated_mutation_cannot_be_bound() {
    use hidden_mutation_surface::HiddenGeneratedOperationTestRecord;

    let catalog = hidden_mutation_surface::graphql_orm_operation_catalog();
    let generated_create = HiddenGeneratedOperationTestRecord::generated_graphql_operations()
        .iter()
        .find(|operation| operation.category() == GeneratedGraphqlOperationCategory::Create)
        .expect("create resolver should be generated for diagnostics");
    assert!(
        catalog
            .resolve(
                GraphqlOperationKind::Mutation,
                generated_create.field_name()
            )
            .is_none()
    );
    let document = format!(
        "mutation ReviewedHiddenCreate {{ {}(input: {{ id: \"1\", label: \"hidden\" }}) {{ id }} }}",
        generated_create.field_name()
    );
    let contract = GraphqlOperationContract::new(
        GraphqlExecutionTargetId::parse("local-application").expect("target ID"),
        "complete-host-schema-v1",
        "ReviewedHiddenCreate",
        &document,
        "hidden-create-projection-v1",
        "hidden-create-disclosure-v1",
    )
    .expect("base operation contract should validate");
    assert!(matches!(
        contract.with_generated_operation(
            catalog,
            GraphqlOperationKind::Mutation,
            generated_create.field_name(),
            &document,
        ),
        Err(ToolExecutionError::StaleContract)
    ));
}

mod resolver_surface {
    use graphql_orm::async_graphql::{ComplexObject, SimpleObject};
    use graphql_orm::prelude::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "pinned_items",
        plural = "PinnedItems",
        auth = "none"
    )]
    pub struct PinnedItem {
        #[primary_key]
        #[sortable]
        pub id: String,
        pub title: String,
    }

    impl BatchLoadEntity<SqliteBackend> for PinnedItem {
        fn batch_column() -> &'static str {
            "id"
        }

        fn batch_key_from_row(
            row: &graphql_orm::sqlx::sqlite::SqliteRow,
        ) -> graphql_orm::Result<String> {
            SqliteBackend::try_get_string(row, "id")
        }
    }

    #[derive(
        GraphQLEntity,
        GraphQLOperations,
        GraphQLRelations,
        SimpleObject,
        Clone,
        Debug,
        serde::Serialize,
        serde::Deserialize,
    )]
    #[graphql(complex)]
    #[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
    #[graphql_entity(
        backend = "sqlite",
        table = "pinned_generated",
        plural = "PinnedGeneratedRecords",
        auth = "required"
    )]
    pub struct PinnedGeneratedRecord {
        #[primary_key]
        #[sortable]
        pub id: String,
        pub item_id: String,
        #[graphql(skip)]
        #[relation(target = "PinnedItem", from = "item_id", to = "id", emit_fk = false)]
        pub item: Option<PinnedItem>,
    }

    #[derive(
        GraphQLEntity,
        GraphQLOperations,
        SimpleObject,
        Clone,
        Debug,
        serde::Serialize,
        serde::Deserialize,
    )]
    #[graphql(complex)]
    #[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
    #[graphql_entity(
        backend = "sqlite",
        table = "pinned_handwritten",
        plural = "PinnedHandwrittenRecords",
        auth = "none"
    )]
    pub struct PinnedHandwrittenRecord {
        #[primary_key]
        #[sortable]
        pub id: String,
        pub item_id: String,
        #[graphql(skip)]
        #[relation(target = "PinnedItem", from = "item_id", to = "id", emit_fk = false)]
        pub item: Option<PinnedItem>,
    }

    #[cfg_attr(graphql_case_pascal, ComplexObject(rename_fields = "PascalCase"))]
    #[cfg_attr(not(graphql_case_pascal), ComplexObject)]
    impl PinnedHandwrittenRecord {
        async fn item(&self) -> Option<PinnedItem> {
            self.item.clone()
        }
    }

    schema_roots! {
        backend: "sqlite",
        schema_policy: "managed",
        entities: [PinnedItem, PinnedGeneratedRecord, PinnedHandwrittenRecord],
    }
}

#[tokio::test]
async fn pinned_target_uses_mounted_generated_and_registered_handwritten_resolvers() {
    use graphql_orm::graphql::orm::{
        GraphqlHandwrittenResolverRegistration, GraphqlResolverAuthorization,
        GraphqlResolverCatalogBindingV1,
    };

    let semantic = resolver_surface::graphql_orm_semantic_catalog();
    let root = |entity: &str| {
        semantic
            .operations
            .iter()
            .find(|operation| {
                operation.generated_entity_name.as_deref() == Some(entity)
                    && operation.generated_category
                        == Some(GeneratedGraphqlOperationCategory::SingleRead)
            })
            .unwrap()
    };
    let generated = root("PinnedGeneratedRecord");
    let handwritten = root("PinnedHandwrittenRecord");
    let item = root("PinnedItem");
    assert!(generated.has_authorization_policy);
    assert!(!item.has_authorization_policy);

    let unregistered = resolver_surface::graphql_orm_resolver_catalog().unwrap();
    let relation = unregistered
        .relations
        .iter()
        .find(|relation| {
            relation.type_name == "PinnedGeneratedRecord" && relation.target == "PinnedItem"
        })
        .unwrap();
    assert!(
        unregistered
            .relation("PinnedHandwrittenRecord", &relation.field_name)
            .is_none()
    );
    let registered = resolver_surface::graphql_orm_resolver_catalog_with_registrations([
        GraphqlHandwrittenResolverRegistration::new(
            "PinnedHandwrittenRecord",
            &relation.field_name,
            "PinnedItem",
            GraphqlResolverAuthorization::SameAsRoot {
                kind: GraphqlOperationKind::Query,
                field_name: item.field_name.clone(),
            },
        ),
    ])
    .unwrap();

    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    let schema = resolver_surface::schema_builder(database).finish();
    let queries = AiGraphqlQueryCapabilityCatalog::compile_with_resolver_catalog(
        "reviewed",
        GraphqlExecutionTargetId::parse("reviewed").unwrap(),
        &schema.sdl(),
        semantic,
        AiGraphqlQueryCapabilityLimits::default(),
        AiGraphqlQueryCapabilityOptions::default()
            .with_strict_query_roots([&generated.field_name, &handwritten.field_name])
            .unwrap(),
        &GraphqlResolverCatalogBindingV1::new(&registered.fingerprint).unwrap(),
        &registered.export_json().unwrap(),
    )
    .unwrap();

    let argument = &generated.arguments[0].graphql_name;
    let title = semantic
        .entities
        .iter()
        .find(|entity| entity.entity_name == "PinnedItem")
        .unwrap()
        .fields
        .iter()
        .find(|field| field.field_name.eq_ignore_ascii_case("title"))
        .unwrap();
    let plan = |argument: &str| {
        json!({
            "arguments": {argument: "record-1"},
            "selections": [format!("{}.{}", relation.field_name, title.field_name)],
            "relationshipArguments": {}, "relationshipMaximumItems": {}
        })
    };
    let generated = queries
        .capabilities()
        .find(|query| query.field_name() == generated.field_name)
        .unwrap();
    let compiled = generated.compile_compact(plan(argument)).unwrap();
    let request = graphql_orm::async_graphql::Request::new(&compiled.descriptor().document)
        .variables(graphql_orm::async_graphql::Variables::from_json(
            compiled.variables().clone(),
        ));
    let response = schema.execute(request).await;
    assert!(
        response.errors.iter().any(|error| {
            error.extensions.as_ref().is_some_and(|extensions|
        matches!(extensions.get("code"), Some(graphql_orm::async_graphql::Value::String(code))
            if code == "UNAUTHENTICATED")
    )
        }),
        "{:?}",
        response.errors
    );

    let compiled = queries
        .capabilities()
        .find(|query| query.field_name() == handwritten.field_name)
        .unwrap()
        .compile_compact(plan(&handwritten.arguments[0].graphql_name))
        .unwrap();
    assert!(compiled.descriptor().document.contains(&format!(
        "{} {{ {} }}",
        relation.field_name, title.field_name
    )));
}
