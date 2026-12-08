// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(any(feature = "sqlite", feature = "postgres"))]

use graphql_orm::async_graphql::{Schema, SimpleObject};
use graphql_orm::prelude::*;
use graphql_orm::sqlx::Row;

fn field_name(camel: &'static str, pascal: &'static str) -> &'static str {
    if cfg!(graphql_orm_field_case = "pascal") {
        pascal
    } else {
        camel
    }
}

fn argument_name(camel: &'static str, pascal: &'static str) -> &'static str {
    if cfg!(graphql_orm_argument_case = "pascal") {
        pascal
    } else {
        camel
    }
}

/// A reviewed public record used to validate semantic emission.
#[derive(
    GraphQLEntity,
    GraphQLRelations,
    GraphQLOperations,
    SimpleObject,
    serde::Serialize,
    serde::Deserialize,
    Clone,
    Debug,
)]
#[graphql_entity(
    table = "semantic_records",
    plural = "SemanticRecords",
    classification = "confidential",
    ai_mutations(create = "automatic", update = "approval_required")
)]
#[graphql(complex)]
struct SemanticRecord {
    /// Stable public record identity.
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    id: String,

    /// Human-readable record label.
    #[graphql_orm(description = "Human-readable record label.")]
    #[filterable(type = "string")]
    #[sortable]
    label: String,

    /// Protected credential material.
    #[graphql_orm(sensitive)]
    credential: String,

    #[graphql(skip)]
    #[graphql_orm(private)]
    implementation_marker: String,

    /// Bounded child records.
    #[graphql(skip)]
    #[relation(target = "SemanticRecord", from = "id", to = "parent_id", multiple)]
    children: Vec<SemanticRecord>,

    /// Optional parent record identity.
    #[filterable(type = "string")]
    parent_id: Option<String>,
}

impl graphql_orm::graphql::loaders::BatchLoadEntity for SemanticRecord {
    fn batch_column() -> &'static str {
        "id"
    }

    fn batch_key_from_row(row: &graphql_orm::DbRow) -> Result<String, graphql_orm::sqlx::Error> {
        row.try_get("id")
    }
}

#[derive(Default)]
struct ReviewedQueries;

#[derive(Default)]
struct ReviewedMutations;

#[derive(Default)]
struct ReviewedSubscriptions;

/// One resolver-owned search detail.
#[derive(SimpleObject, GraphQLSemanticObject)]
#[graphql_orm(classification = "internal")]
struct ReviewedSearchDetail {
    /// Public detail kind.
    kind: String,
    /// Public detail value.
    value: String,
}

/// One resolver-owned search hit.
#[derive(SimpleObject, GraphQLSemanticObject)]
#[graphql_orm(classification = "internal")]
struct ReviewedSearchResult {
    /// Public record number.
    card_no: i32,
    /// Public record code.
    card_code: String,
    /// Bounded resolver-owned details.
    #[graphql_orm(maximum_items = 12)]
    details: Vec<ReviewedSearchDetail>,
}

/// Bounded resolver-owned search payload.
#[derive(SimpleObject, GraphQLSemanticObject)]
#[graphql_orm(classification = "internal")]
struct ReviewedSearchPayload {
    /// Hard-bounded search hits.
    #[graphql_orm(maximum_items = 20)]
    items: Vec<ReviewedSearchResult>,
    /// Resolver elapsed time.
    elapsed_ms: i32,
    /// Total matching count.
    total_count: i32,
}

/// Reviewed status result.
#[derive(SimpleObject, GraphQLSemanticObject)]
#[graphql_orm(classification = "internal")]
struct ReviewedStatus {
    /// Bounded public status messages.
    #[graphql_orm(maximum_items = 4)]
    messages: Vec<String>,
    /// Provider credential used internally.
    #[graphql_orm(sensitive)]
    provider_credential: String,
}

#[graphql_orm_custom_operations(kind = "query", authorization = true)]
#[graphql_orm::async_graphql::Object]
impl ReviewedQueries {
    /// Returns a bounded resolver-owned search payload.
    #[graphql(name = "ReviewedSearch")]
    async fn reviewed_search(&self, query: String) -> ReviewedSearchPayload {
        let _ = query;
        ReviewedSearchPayload {
            items: Vec::new(),
            elapsed_ms: 0,
            total_count: 0,
        }
    }

    /// Returns a bounded service status value.
    #[graphql(name = "ReviewedStatus")]
    async fn reviewed_status(&self, limit: i32) -> ReviewedStatus {
        ReviewedStatus {
            messages: vec![format!("ok:{limit}")],
            provider_credential: "not executed in schema tests".to_owned(),
        }
    }

    /// Returns a public scalar status.
    #[graphql_orm(result_classification = "public", result_export = "exportable")]
    async fn public_scalar_status(&self) -> String {
        "ok".to_owned()
    }

    /// Returns a bounded restricted scalar list.
    #[graphql_orm(
        result_classification = "restricted",
        result_export = "exportable",
        result_maximum_items = 3
    )]
    async fn restricted_status_codes(&self) -> Vec<i32> {
        vec![1]
    }

    /// Returns a secret that is structurally unavailable to providers.
    #[graphql_orm(result_classification = "secret", result_export = "never_export")]
    async fn secret_scalar_status(&self) -> String {
        "hidden".to_owned()
    }

    /// Returns a non-secret value that remains structurally non-exportable.
    #[graphql_orm(result_classification = "restricted", result_export = "never_export")]
    async fn internal_only_scalar_status(&self) -> String {
        "internal".to_owned()
    }
}

#[graphql_orm_custom_operations(
    kind = "mutation",
    authorization = true,
    ai_execution = "approval_required"
)]
#[graphql_orm::async_graphql::Object]
impl ReviewedMutations {
    /// Applies one reviewed bounded status change.
    #[graphql_orm(result_classification = "internal", result_export = "exportable")]
    async fn apply_reviewed_status(&self, enabled: bool) -> bool {
        enabled
    }

    /// Applies and returns bounded restricted status codes.
    #[graphql_orm(
        result_classification = "restricted",
        result_export = "exportable",
        result_maximum_items = 2
    )]
    async fn apply_restricted_codes(&self, enabled: bool) -> Vec<i32> {
        if enabled { vec![1] } else { Vec::new() }
    }
}

#[graphql_orm_custom_operations(
    kind = "subscription",
    authorization = true,
    observation = "replay_then_live",
    maximum_duration_seconds = 300,
    maximum_events = 16
)]
#[graphql_orm::async_graphql::Subscription]
impl ReviewedSubscriptions {
    /// Observes replayable reviewed status values.
    async fn reviewed_status_changed(
        &self,
    ) -> impl graphql_orm::futures::Stream<Item = ReviewedStatus> {
        graphql_orm::futures::stream::empty()
    }

    /// Observes bounded restricted scalar-list events.
    #[graphql_orm(
        result_classification = "restricted",
        result_export = "exportable",
        result_maximum_items = 2
    )]
    async fn restricted_codes_changed(&self) -> impl graphql_orm::futures::Stream<Item = Vec<i32>> {
        graphql_orm::futures::stream::empty()
    }
}

schema_roots! {
    entities: [SemanticRecord],
    described_query_types: [ReviewedQueries],
    described_mutation_types: [ReviewedMutations],
    described_subscription_types: [ReviewedSubscriptions],
    semantic_types: [ReviewedSearchPayload, ReviewedSearchResult, ReviewedSearchDetail],
}

#[test]
fn entity_and_custom_root_semantics_are_canonical_and_safe() {
    let metadata = SemanticRecord::graphql_semantic_metadata().expect("entity semantics");
    assert_eq!(
        metadata.description,
        "A reviewed public record used to validate semantic emission."
    );
    assert_eq!(
        metadata.default_classification,
        GraphqlSemanticClassification::Confidential
    );
    assert!(metadata.fields.iter().all(
        |field| field.field_name != field_name("implementationMarker", "ImplementationMarker")
    ));

    let credential = metadata
        .fields
        .iter()
        .find(|field| field.field_name == field_name("credential", "Credential"))
        .expect("sensitive public field remains documented");
    assert_eq!(
        credential.classification,
        GraphqlSemanticClassification::Secret
    );
    assert_eq!(credential.export, GraphqlSemanticExport::NeverExport);

    let children = metadata
        .fields
        .iter()
        .find(|field| field.field_name == field_name("children", "Children"))
        .expect("relationship semantics");
    let relationship = children
        .relationship
        .as_ref()
        .expect("relationship descriptor");
    assert_eq!(
        relationship.cardinality,
        GraphqlSemanticRelationshipCardinality::Many
    );
    assert_eq!(
        relationship.collection_bound,
        Some(GraphqlSemanticCollectionBound::pageable(argument_name(
            "page", "Page"
        )))
    );
    assert!(matches!(
        children.type_ref,
        GraphqlSemanticTypeRef::List { maximum_items: Some(limit), .. }
            if limit == PaginationConfig::DEFAULT_MAX_LIMIT as u32
    ));
    let relationship_order = relationship
        .arguments
        .iter()
        .find(|argument| argument.graphql_name == argument_name("orderBy", "OrderBy"))
        .expect("relationship ordering contract");
    assert_eq!(
        relationship_order.type_ref,
        GraphqlSemanticTypeRef::named(
            "SemanticRecordOrderByInput",
            GraphqlSemanticTypeKind::Object,
            true,
        )
    );

    let catalog = graphql_orm_semantic_catalog();
    catalog.validate().expect("generated catalogue validates");
    assert_eq!(catalog.fingerprint.len(), 64);
    let custom = catalog
        .operations
        .iter()
        .find(|operation| operation.field_name == "ReviewedStatus")
        .expect("custom root semantics");
    assert_eq!(custom.source, GraphqlSemanticOperationSource::Custom);
    assert_eq!(custom.arguments[0].graphql_name, "limit");
    assert_eq!(custom.arguments[0].description, "Limit");
    assert_eq!(
        custom.description,
        "Returns a bounded service status value."
    );
    assert!(custom.result_disclosure.is_none());
    assert_eq!(custom.generated_entity_name, None);
    let public_scalar = catalog
        .operations
        .iter()
        .find(|operation| operation.field_name == "publicScalarStatus")
        .expect("public scalar semantics");
    assert_eq!(
        public_scalar.result_disclosure,
        Some(GraphqlSemanticResultDisclosure::new(
            GraphqlSemanticClassification::Public,
            GraphqlSemanticExport::Exportable,
        ))
    );
    let restricted_list = catalog
        .operations
        .iter()
        .find(|operation| operation.field_name == "restrictedStatusCodes")
        .expect("restricted list semantics");
    assert_eq!(
        restricted_list.result_disclosure,
        Some(
            GraphqlSemanticResultDisclosure::new(
                GraphqlSemanticClassification::Restricted,
                GraphqlSemanticExport::Exportable,
            )
            .with_maximum_items(3)
        )
    );
    for field_name in ["secretScalarStatus", "internalOnlyScalarStatus"] {
        let operation = catalog
            .operations
            .iter()
            .find(|operation| operation.field_name == field_name)
            .expect("non-exportable scalar semantics");
        assert_eq!(
            operation
                .result_disclosure
                .expect("scalar result disclosure")
                .export,
            GraphqlSemanticExport::NeverExport
        );
    }
    let restricted_subscription = catalog
        .operations
        .iter()
        .find(|operation| operation.field_name == "restrictedCodesChanged")
        .expect("restricted subscription semantics");
    assert_eq!(
        restricted_subscription
            .result_disclosure
            .expect("subscription result disclosure")
            .maximum_items,
        Some(2)
    );
    let status = catalog
        .entities
        .iter()
        .find(|entity| entity.entity_name == "ReviewedStatus")
        .expect("custom result semantics");
    let messages = status
        .fields
        .iter()
        .find(|field| field.field_name == "messages")
        .expect("bounded custom list");
    assert!(matches!(
        messages.type_ref,
        GraphqlSemanticTypeRef::List {
            maximum_items: Some(4),
            ..
        }
    ));
    let provider_credential = status
        .fields
        .iter()
        .find(|field| field.field_name == "providerCredential")
        .expect("sensitive custom field semantics");
    assert_eq!(
        provider_credential.classification,
        GraphqlSemanticClassification::Secret
    );
    assert_eq!(
        provider_credential.export,
        GraphqlSemanticExport::NeverExport
    );

    let subscription = catalog
        .operations
        .iter()
        .find(|operation| operation.field_name == "reviewedStatusChanged")
        .expect("custom subscription semantics");
    let observation = subscription
        .subscription_observation
        .as_ref()
        .expect("subscription observation semantics");
    assert_eq!(
        observation.replay_mode,
        GraphqlSubscriptionReplayMode::ReplayThenLive
    );
    assert_eq!(observation.maximum_duration_seconds, Some(300));
    assert_eq!(observation.maximum_events, Some(16));

    let automatic_create = catalog
        .operations
        .iter()
        .find(|operation| {
            operation.kind == GraphqlOperationKind::Mutation
                && operation.generated_category == Some(GeneratedGraphqlOperationCategory::Create)
        })
        .expect("generated create mutation semantics");
    assert_eq!(
        automatic_create.ai_mutation_execution,
        Some(AiMutationExecutionPolicy::Automatic)
    );
    assert_eq!(
        automatic_create.generated_entity_name.as_deref(),
        Some("SemanticRecord")
    );
    let approval_update = catalog
        .operations
        .iter()
        .find(|operation| {
            operation.kind == GraphqlOperationKind::Mutation
                && operation.generated_category == Some(GeneratedGraphqlOperationCategory::Update)
        })
        .expect("generated update mutation semantics");
    assert_eq!(
        approval_update.ai_mutation_execution,
        Some(AiMutationExecutionPolicy::ApprovalRequired)
    );
    let prohibited_delete = catalog
        .operations
        .iter()
        .find(|operation| {
            operation.kind == GraphqlOperationKind::Mutation
                && operation.generated_category == Some(GeneratedGraphqlOperationCategory::Delete)
        })
        .expect("generated delete mutation semantics");
    assert_eq!(
        prohibited_delete.ai_mutation_execution,
        Some(AiMutationExecutionPolicy::Prohibited)
    );
    let custom_mutation = catalog
        .operations
        .iter()
        .find(|operation| operation.field_name == "applyReviewedStatus")
        .expect("custom mutation semantics");
    assert_eq!(
        custom_mutation.ai_mutation_execution,
        Some(AiMutationExecutionPolicy::ApprovalRequired)
    );
    let restricted_mutation = catalog
        .operations
        .iter()
        .find(|operation| operation.field_name == "applyRestrictedCodes")
        .expect("restricted mutation semantics");
    assert_eq!(
        restricted_mutation
            .result_disclosure
            .expect("mutation result disclosure")
            .maximum_items,
        Some(2)
    );

    let payload = catalog.extension_payload().expect("extension payload");
    let decoded = GraphqlSemanticCatalog::from_extension_payload(payload).expect("payload decodes");
    assert_eq!(decoded.version, 3);
    let mut old_wire = decoded.clone();
    old_wire.version = 2;
    assert!(old_wire.validate().is_err());

    assert_eq!(decoded.fingerprint, catalog.fingerprint);
    let encoded = serde_json::to_string(&decoded).expect("semantic catalogue serializes");
    assert!(!encoded.contains("semantic_records"));
    assert!(!encoded.contains("implementation_marker"));

    let payload_entity = catalog
        .entities
        .iter()
        .find(|entity| entity.entity_name == "ReviewedSearchPayload")
        .expect("fixed-list payload semantics");
    let items = payload_entity
        .fields
        .iter()
        .find(|field| field.field_name == field_name("items", "Items"))
        .and_then(|field| field.relationship.as_ref())
        .expect("items relationship");
    assert_eq!(
        items.collection_bound,
        Some(GraphqlSemanticCollectionBound::server_fixed(20))
    );
    assert!(items.arguments.is_empty());
    let details = catalog
        .entities
        .iter()
        .find(|entity| entity.entity_name == "ReviewedSearchResult")
        .and_then(|entity| {
            entity
                .fields
                .iter()
                .find(|field| field.field_name == field_name("details", "Details"))
        })
        .and_then(|field| field.relationship.as_ref())
        .expect("details relationship");
    assert_eq!(
        details.collection_bound,
        Some(GraphqlSemanticCollectionBound::server_fixed(12))
    );
}

#[test]
fn semantic_descriptions_match_finished_schema_documentation() {
    let schema = Schema::build(
        QueryRoot::default(),
        MutationRoot::default(),
        SubscriptionRoot::default(),
    )
    .finish();
    let sdl = schema.sdl();
    assert!(sdl.contains("A reviewed public record used to validate semantic emission."));
    assert!(sdl.contains("Human-readable record label"));
    assert!(sdl.contains("Returns a bounded service status value."));
    assert!(sdl.contains("Observes replayable reviewed status values."));
    assert!(sdl.contains("\t\tLimit\n\t\t\"\"\"\n\t\tlimit: Int!"));
    assert!(!sdl.contains("implementationMarker"));
    assert!(sdl.contains("List SemanticRecord records"));
    assert!(
        !sdl.contains('#'),
        "generated SDL contains template residue"
    );
    let catalog = graphql_orm_semantic_catalog();
    catalog
        .validate()
        .expect("descriptions have fresh fingerprints");
    for operation in &catalog.operations {
        assert!(!operation.description.contains('#'));
        assert!(!operation.description.contains("one SemanticRecord records"));
        if operation.generated_entity_name.is_some() {
            assert!(sdl.contains(&operation.description));
        }
    }
}

#[test]
fn extra_or_stale_payload_metadata_fails_closed() {
    let catalog = graphql_orm_semantic_catalog();
    let mut payload = catalog.extension_payload().expect("extension payload");
    payload
        .as_object_mut()
        .expect("catalog payload object")
        .insert("unknown".to_owned(), serde_json::json!(true));
    assert_eq!(
        GraphqlSemanticCatalog::from_extension_payload(payload)
            .expect_err("unknown wire fields must fail")
            .message(),
        "semantic catalogue payload is invalid"
    );

    let mut stale = catalog.extension_payload().expect("extension payload");
    stale["entities"][0]["description"] = serde_json::json!("Changed description");
    assert_eq!(
        GraphqlSemanticCatalog::from_extension_payload(stale)
            .expect_err("fingerprint drift must fail")
            .message(),
        "semantic catalogue fingerprint is stale"
    );

    let mut missing_evidence = catalog.extension_payload().expect("extension payload");
    missing_evidence["fingerprint"] = serde_json::json!("");
    assert_eq!(
        GraphqlSemanticCatalog::from_extension_payload(missing_evidence)
            .expect_err("empty fingerprint evidence must fail")
            .message(),
        "semantic catalogue fingerprint is stale"
    );

    let mut changed_result = catalog.extension_payload().expect("extension payload");
    let operations = changed_result["operations"]
        .as_array_mut()
        .expect("operation array");
    let public_scalar = operations
        .iter_mut()
        .find(|operation| operation["field_name"] == "publicScalarStatus")
        .expect("public scalar operation");
    public_scalar["result_disclosure"]["classification"] = serde_json::json!("restricted");
    assert_eq!(
        GraphqlSemanticCatalog::from_extension_payload(changed_result)
            .expect_err("result disclosure drift must fail")
            .message(),
        "semantic operation fingerprint is stale"
    );
}

#[cfg(feature = "router-protocol")]
#[test]
fn semantic_catalogue_survives_complete_router_descriptor_transport() {
    use graphql_orm::graphql::orm::GRAPHQL_SEMANTIC_CATALOG_EXTENSION_NAME;
    use graphql_orm_router_protocol::{
        AuthorizationRequirement, Fingerprint, OperationDescriptor, RootOperationType,
        SubgraphDescriptor, SubgraphDescriptorBuilder,
    };

    let catalog = graphql_orm_semantic_catalog();
    let extension = catalog
        .router_protocol_extension()
        .expect("semantic extension validates");
    let descriptor = SubgraphDescriptorBuilder::new(
        "reviewed_service",
        "ReviewedService",
        "http://reviewed.internal/graphql",
        "http://reviewed.internal/.well-known/sdl",
        Fingerprint::sha256("reviewed-schema"),
    )
    .expect("subgraph identity validates")
    .operation(OperationDescriptor {
        root_type: RootOperationType::Query,
        field_name: "ReviewedStatus".to_owned(),
        arguments: Vec::new(),
        authorization: AuthorizationRequirement::Authenticated,
    })
    .extension(extension)
    .build()
    .expect("descriptor validates");
    let encoded = serde_json::to_string(&descriptor).expect("descriptor serializes");
    let decoded =
        SubgraphDescriptor::from_json_compatible(&encoded).expect("descriptor transport validates");
    let payload = decoded
        .extensions
        .iter()
        .find(|extension| extension.name == GRAPHQL_SEMANTIC_CATALOG_EXTENSION_NAME)
        .expect("semantic extension survives")
        .payload
        .clone();
    let transported = GraphqlSemanticCatalog::from_extension_payload(payload)
        .expect("transported semantics validate");
    assert_eq!(transported.fingerprint, catalog.fingerprint);
}

#[cfg(feature = "router-protocol")]
#[test]
fn generated_semantic_extension_scales_to_200_entities_under_default_cap() {
    use graphql_orm::graphql::orm::GRAPHQL_SEMANTIC_CATALOG_EXTENSION_NAME;
    use graphql_orm_router_protocol::{
        AuthorizationRequirement, DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES, DescriptorExtension,
        Fingerprint, OperationDescriptor, ProtocolErrorKind, RootOperationType, SubgraphDescriptor,
        SubgraphDescriptorBuilder,
    };

    let base_catalog = graphql_orm_semantic_catalog();
    let template_entity = base_catalog
        .entities
        .iter()
        .find(|entity| entity.entity_name == "SemanticRecord")
        .expect("macro-generated SemanticRecord entity")
        .clone();
    let template_ops: Vec<_> = base_catalog
        .operations
        .iter()
        .filter(|op| op.generated_entity_name.as_deref() == Some("SemanticRecord"))
        .cloned()
        .collect();
    assert!(
        !template_ops.is_empty(),
        "macro-generated SemanticRecord operations must exist"
    );

    let replace_entity = |text: &str, entity_name: &str| {
        let lower_name = format!(
            "{}{}",
            entity_name[..1].to_ascii_lowercase(),
            &entity_name[1..]
        );
        text.replace("SemanticRecord", entity_name)
            .replace("semanticRecord", &lower_name)
            .replace("semantic_record", &lower_name)
    };
    fn rewrite_type_ref(
        type_ref: &GraphqlSemanticTypeRef,
        replace: &impl Fn(&str) -> String,
    ) -> GraphqlSemanticTypeRef {
        match type_ref {
            GraphqlSemanticTypeRef::Named {
                name,
                kind,
                nullable,
            } => GraphqlSemanticTypeRef::Named {
                name: replace(name),
                kind: *kind,
                nullable: *nullable,
            },
            GraphqlSemanticTypeRef::List {
                nullable,
                maximum_items,
                item,
            } => GraphqlSemanticTypeRef::List {
                nullable: *nullable,
                maximum_items: *maximum_items,
                item: Box::new(rewrite_type_ref(item, replace)),
            },
        }
    }

    const ENTITY_COUNT: usize = 200;
    let mut entities = Vec::with_capacity(ENTITY_COUNT);
    let mut operations = Vec::with_capacity(ENTITY_COUNT * template_ops.len());
    for index in 0..ENTITY_COUNT {
        let entity_name = format!("ScaledEntity{index:03}");
        let rewrite = |text: &str| replace_entity(text, &entity_name);
        let mut entity = template_entity.clone();
        entity.entity_name = entity_name.clone();
        entity.description = rewrite(&entity.description);
        entity.generated_input_members.clear();
        let mut fields = entity.fields.into_vec();
        for field in &mut fields {
            field.type_ref = rewrite_type_ref(&field.type_ref, &rewrite);
            if let Some(relationship) = &mut field.relationship {
                relationship.target = rewrite(&relationship.target);
                for arg in &mut relationship.arguments {
                    arg.type_ref = rewrite_type_ref(&arg.type_ref, &rewrite);
                }
            }
        }
        entity.fields = fields.into_boxed_slice();
        entities.push(entity);

        for template_op in &template_ops {
            let arguments = template_op
                .arguments
                .iter()
                .map(|arg| GraphqlSemanticArgumentDescriptor {
                    graphql_name: arg.graphql_name.clone(),
                    description: rewrite(&arg.description),
                    type_ref: rewrite_type_ref(&arg.type_ref, &rewrite),
                })
                .collect();
            let mut op = GraphqlSemanticOperationDescriptor::generated(
                template_op.kind,
                template_op
                    .generated_category
                    .expect("generated operation category"),
                entity_name.clone(),
                rewrite(&template_op.field_name),
                rewrite(&template_op.description),
                arguments,
                rewrite_type_ref(&template_op.result_type, &rewrite),
                template_op.has_authorization_policy,
            )
            .expect("generated scaled operation validates");
            if let Some(disclosure) = template_op.result_disclosure {
                op = op
                    .with_result_disclosure(disclosure)
                    .expect("scaled result disclosure validates");
            }
            if let Some(policy) = template_op.ai_mutation_execution {
                op = op
                    .with_ai_mutation_execution(policy)
                    .expect("scaled mutation policy validates");
            }
            if let Some(observation) = &template_op.subscription_observation {
                op = op
                    .with_subscription_observation(observation.clone())
                    .expect("scaled subscription observation validates");
            }
            operations.push(op);
        }
    }

    let scaled_catalog = GraphqlSemanticCatalog::compose_descriptors(entities, operations)
        .expect("200-entity semantic catalogue must compose");
    let inline_bytes = serde_json::to_vec(&scaled_catalog).unwrap().len();
    assert!(
        inline_bytes > DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES,
        "200-entity inline JSON ({inline_bytes} bytes) should exceed 1 MiB"
    );

    let extension = scaled_catalog
        .router_protocol_extension()
        .expect("200-entity semantic extension must fit within default 1 MiB cap");
    let extension_bytes = serde_json::to_vec(&extension.payload).unwrap().len();
    assert!(
        extension_bytes < DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES,
        "200-entity semantic extension payload ({extension_bytes} bytes) must stay below 1 MiB"
    );

    let mut builder = SubgraphDescriptorBuilder::new(
        "scaled_service",
        "ScaledService",
        "http://scaled.internal/graphql",
        "http://scaled.internal/.well-known/sdl",
        Fingerprint::sha256("scaled-schema"),
    )
    .expect("subgraph identity validates")
    .extension(extension);
    for op in &scaled_catalog.operations {
        let root_type = match op.kind {
            GraphqlOperationKind::Query => RootOperationType::Query,
            GraphqlOperationKind::Mutation => RootOperationType::Mutation,
            GraphqlOperationKind::Subscription => RootOperationType::Subscription,
            other => panic!("unexpected GraphqlOperationKind: {other:?}"),
        };
        builder = builder.operation(OperationDescriptor {
            root_type,
            field_name: op.field_name.clone(),
            arguments: Vec::new(),
            authorization: AuthorizationRequirement::Authenticated,
        });
    }
    let descriptor = builder
        .build()
        .expect("200-entity SubgraphDescriptor must build under default cap");
    let encoded = serde_json::to_string(&descriptor).expect("descriptor serializes");
    assert!(
        encoded.len() < 2 * 1024 * 1024,
        "200-entity complete SubgraphDescriptor ({} bytes) must stay below default 2 MiB descriptor cap",
        encoded.len()
    );
    let decoded = SubgraphDescriptor::from_json_compatible(&encoded)
        .expect("200-entity SubgraphDescriptor must decode under default cap");
    let payload = decoded
        .extensions
        .iter()
        .find(|extension| extension.name == GRAPHQL_SEMANTIC_CATALOG_EXTENSION_NAME)
        .expect("semantic extension survives")
        .payload
        .clone();
    let transported = GraphqlSemanticCatalog::from_extension_payload(payload)
        .expect("200-entity compact semantic payload decodes");
    assert_eq!(transported.entities.len(), ENTITY_COUNT);
    assert_eq!(transported.fingerprint, scaled_catalog.fingerprint);

    // The 1 MiB cap must still refuse genuinely oversized payloads.
    let oversized = serde_json::json!({
        "blob": "z".repeat(DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES)
    });
    let error = DescriptorExtension::new(GRAPHQL_SEMANTIC_CATALOG_EXTENSION_NAME, 3, oversized)
        .expect_err("oversized extension payload must still be refused");
    assert_eq!(error.kind(), ProtocolErrorKind::InvalidDescriptor);
}

#[cfg(feature = "sqlite")]
mod described_generated_results {
    use super::*;

    type RecordResult = SemanticRecord;

    #[derive(Default)]
    struct RecordQueries;

    #[graphql_orm_custom_operations(kind = "query", authorization = true)]
    #[graphql_orm::async_graphql::Object]
    impl RecordQueries {
        /// Gets the reviewed record.
        async fn reviewed_record(&self) -> Option<RecordResult> {
            None
        }
    }

    #[derive(Default)]
    struct RecordMutations;

    #[graphql_orm_custom_operations(
        kind = "mutation",
        authorization = true,
        ai_execution = "approval_required"
    )]
    #[graphql_orm::async_graphql::Object]
    impl RecordMutations {
        /// Revises the reviewed record.
        async fn revise_reviewed_record(&self) -> Option<SemanticRecord> {
            None
        }
    }

    mod described {
        use super::*;

        schema_roots! {
            entities: [SemanticRecord],
            max_page_limit: 23,
            described_query_types: [RecordQueries],
            described_mutation_types: [RecordMutations],
        }
    }

    mod legacy {
        use super::*;

        schema_roots! {
            entities: [SemanticRecord],
            max_page_limit: 23,
            extra_query_types: [RecordQueries],
            extra_mutation_types: [RecordMutations],
            semantic_custom_operations: [RecordQueries, RecordMutations],
        }
    }

    #[tokio::test]
    async fn described_roots_use_schema_bound_generated_result_metadata() {
        let pool = graphql_orm::sqlx::SqlitePool::connect("sqlite::memory:")
            .await
            .expect("SQLite pool");
        let db = Database::builder(pool)
            .build()
            .with_pagination_config(PaginationConfig::secure().with_max_limit(Some(23)));
        let described_schema = described::schema_builder(db.clone()).finish();
        let legacy_schema = legacy::schema_builder(db).finish();
        assert_eq!(described_schema.sdl(), legacy_schema.sdl());

        let described_catalog =
            described::__graphql_orm_try_semantic_catalog().expect("described catalogue");
        let legacy_catalog =
            legacy::__graphql_orm_try_semantic_catalog().expect("legacy catalogue");
        described_catalog.validate().expect("canonical catalogue");
        assert_eq!(described_catalog, legacy_catalog);
        assert_eq!(described_catalog.entities.len(), 1);
        let children = described_catalog.entities[0]
            .fields
            .iter()
            .find(|field| field.field_name == field_name("children", "Children"))
            .expect("generated relationship");
        assert!(matches!(
            children.type_ref,
            GraphqlSemanticTypeRef::List {
                maximum_items: Some(23),
                ..
            }
        ));
        assert_eq!(
            described::graphql_orm_operation_catalog().router_export_fingerprint(),
            legacy::graphql_orm_operation_catalog().router_export_fingerprint(),
        );
    }

    mod conflict {
        use super::*;

        #[derive(SimpleObject, GraphQLSemanticObject)]
        #[graphql(name = "SemanticRecord")]
        struct HandwrittenRecord {
            /// Public value.
            value: String,
        }

        #[derive(Default)]
        struct ConflictingQueries;

        #[graphql_orm_custom_operations(kind = "query", authorization = true)]
        #[graphql_orm::async_graphql::Object]
        impl ConflictingQueries {
            /// Gets a different record type.
            async fn conflicting_record(&self) -> Option<HandwrittenRecord> {
                None
            }
        }

        schema_roots! {
            entities: [SemanticRecord],
            max_page_limit: 23,
            described_query_types: [ConflictingQueries],
        }
    }

    #[test]
    fn described_result_name_conflict_names_both_rust_types() {
        let error = conflict::__graphql_orm_try_semantic_catalog()
            .expect_err("unrelated types with the same GraphQL name must be refused")
            .to_string();
        assert!(
            error.contains(std::any::type_name::<SemanticRecord>()),
            "{error}"
        );
        assert!(error.contains("conflict::HandwrittenRecord"), "{error}");
    }
}
