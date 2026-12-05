use std::sync::atomic::AtomicUsize;

use async_graphql::{
    Request, Variables,
    dynamic::{Field, FieldFuture, FieldValue, Object, Schema, TypeRef},
};
use graphql_orm_operation_catalog::{
    GRAPHQL_RESOLVER_CATALOG_FINGERPRINT_ALGORITHM, GeneratedGraphqlOperationCategory,
    GraphqlAuthorizationRequirement, GraphqlGeneratedResolverSource,
    GraphqlHandwrittenResolverRegistration, GraphqlResolverAuthorization, GraphqlResolverCatalog,
    GraphqlResolverCatalogBindingV1, GraphqlSemanticCollectionBound,
    GraphqlSemanticRelationshipCardinality, GraphqlSemanticRelationshipDescriptor,
    GraphqlServedField, GraphqlServedObjects, rfc8785_canonical_json,
};

use super::*;
use crate::AiCapabilityBrokerOperation::{Browse, Describe, DescribeType, Discover};
use crate::orm_tools::{BrokerCallFailure, BrokerMetadataRequest};
use crate::{
    AiCapabilityIndexLimits, AiGraphqlQueryCapabilityCatalog, AiGraphqlQueryCapabilityLimits,
    AiGraphqlQueryCapabilityOptions, AiToolCatalog, GraphqlExecutionTargetId,
};

const WIDE_FIELDS: usize = 256;
const METADATA_CAP: u32 = 4096;

#[derive(Default)]
struct MetadataPhase {
    success: Vec<usize>,
    errors: Vec<usize>,
}

impl MetadataPhase {
    async fn call(
        &mut self,
        request: &BrokerMetadataRequest<'_>,
        operation: AiCapabilityBrokerOperation,
        mode: AiCapabilityDeliveryMode,
        arguments: &serde_json::Value,
    ) -> Result<serde_json::Value, serde_json::Value> {
        let cap = request
            .maximum_output_bytes
            .min(request.session.limits().maximum_describe_bytes as usize);
        let (response, bytes) = match request.dispatch(operation, mode, arguments).await {
            Ok(reply) => (Ok(reply.output), &mut self.success),
            Err(failure) => {
                let (_, output, _) = failure.provider_failure(cap);
                (Err(output), &mut self.errors)
            }
        };
        let size = serde_json::to_vec(response.as_ref().unwrap_or_else(|error| error))
            .unwrap()
            .len();
        assert!(
            size <= cap,
            "{operation:?} returned {size} bytes at cap {cap}"
        );
        bytes.push(size);
        response
    }

    fn report(&self, label: &str, expected_success: usize, expected_errors: usize) -> usize {
        assert_eq!(self.success.len(), expected_success, "{label}");
        assert_eq!(self.errors.len(), expected_errors, "{label}");
        let success_bytes = self.success.iter().sum::<usize>();
        let error_bytes = self.errors.iter().sum::<usize>();
        eprintln!(
            "{label}: {} metadata attempts, {} successful JSON bytes across {:?}, {} error JSON bytes across {:?}",
            self.success.len() + self.errors.len(),
            success_bytes,
            self.success,
            error_bytes,
            self.errors,
        );
        success_bytes + error_bytes
    }
}

fn metadata<'a>(
    fixture: &'a EntityBrokerFixture,
    session: &'a AiCapabilityBrokerSession,
    catalog: &'a AiToolCatalog,
    maximum_output_bytes: usize,
) -> BrokerMetadataRequest<'a> {
    BrokerMetadataRequest {
        broker: &fixture.broker,
        principal: &fixture.principal,
        run: &fixture.run,
        session,
        catalog,
        deployment_egress_ceiling: crate::DataClassification::Public,
        maximum_output_bytes,
    }
}

fn describe_arguments(candidate: &serde_json::Value) -> serde_json::Value {
    json!({
        "capabilityId": candidate["capabilityId"],
        "candidateReference": candidate["candidateReference"],
    })
}

fn scalar(name: &str) -> GraphqlSemanticFieldMetadata {
    GraphqlSemanticFieldMetadata {
        field_name: name.into(),
        description: format!("Public {name}."),
        type_ref: GraphqlSemanticTypeRef::named("String", GraphqlSemanticTypeKind::Scalar, false),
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
    }
}

fn relation(name: &str, target: &str, many: bool) -> GraphqlSemanticFieldMetadata {
    let item = GraphqlSemanticTypeRef::named(target, GraphqlSemanticTypeKind::Object, false);
    GraphqlSemanticFieldMetadata {
        type_ref: if many {
            GraphqlSemanticTypeRef::list(false, Some(2), item)
        } else {
            item
        },
        relationship: Some(GraphqlSemanticRelationshipDescriptor {
            target: target.into(),
            cardinality: if many {
                GraphqlSemanticRelationshipCardinality::Many
            } else {
                GraphqlSemanticRelationshipCardinality::One
            },
            arguments: Vec::new(),
            collection_bound: many.then_some(GraphqlSemanticCollectionBound::server_fixed(2)),
        }),
        ..scalar(name)
    }
}

fn entity(name: &str, fields: Vec<GraphqlSemanticFieldMetadata>) -> GraphqlEntitySemanticMetadata {
    GraphqlEntitySemanticMetadata {
        entity_name: name.into(),
        description: format!("Reviewed {name} records."),
        default_classification: GraphqlSemanticClassification::Public,
        fields: fields.into_boxed_slice(),
        generated_input_members: Vec::new(),
        label_fields: Vec::new(),
        record_version: None,
    }
}

fn semantics() -> GraphqlSemanticCatalog {
    let generated = |entity, category, field, result, authorization| {
        GeneratedGraphqlOperationDescriptor::generated_with_authorization(
            entity,
            entity,
            field,
            "sqlite",
            GraphqlOperationKind::Query,
            category,
            field,
            Vec::new(),
            entity,
            result,
            "composed-query",
            authorization,
        )
    };
    use GeneratedGraphqlOperationCategory::{List, SingleRead};
    use GraphqlAuthorizationRequirement::{Authenticated, Public};
    let roots: &'static [_] = Box::leak(
        vec![
            generated("Customer", SingleRead, "customer", "Customer!", Public),
            generated("Job", List, "jobs", "[Job!]!", Public),
            generated("EmptyJob", SingleRead, "emptyJob", "EmptyJob!", Public),
            generated(
                "PrivateJob",
                SingleRead,
                "privateJob",
                "PrivateJob!",
                Authenticated,
            ),
        ]
        .into_boxed_slice(),
    );
    let mut guarded = relation("guardedJobs", "Job", true);
    guarded.has_field_policy = true;
    let mut policy_field = scalar("policyTitle");
    policy_field.has_field_policy = true;
    let mut hidden_leaf = scalar("hiddenLeaf");
    hidden_leaf.has_field_policy = true;
    let customers = entity(
        "Customer",
        vec![
            scalar("name"),
            relation("jobs", "Job", true),
            relation("handwrittenJobs", "Job", true),
            relation("undeclaredJobs", "Job", true),
            relation("resolverOnlyJobs", "Job", true),
            relation("scopedJob", "PrivateJob", false),
            relation("unselectableedge", "EmptyJob", false),
            guarded,
        ],
    );
    let jobs = entity(
        "Job",
        [
            scalar("title"),
            policy_field,
            relation("customer", "Customer", false),
        ]
        .into_iter()
        .chain((0..WIDE_FIELDS).map(|i| scalar(&format!("wide{i:03}"))))
        .collect(),
    );
    GraphqlSemanticCatalog::compose(
        [
            customers,
            jobs,
            entity("PrivateJob", vec![scalar("privateTitle")]),
            entity("EmptyJob", vec![hidden_leaf]),
        ],
        &GraphqlOperationCatalog::compose([(roots, false, false)]),
    )
    .unwrap()
}

fn reviewed_export(semantic: &GraphqlSemanticCatalog, register: bool) -> GraphqlResolverCatalog {
    let served = GraphqlServedObjects::new()
        .with_object(
            "Customer",
            [
                GraphqlServedField::new("jobs", "[Job!]!"),
                GraphqlServedField::new("handwrittenJobs", "[Job!]!"),
                GraphqlServedField::new("undeclaredJobs", "[Job!]!"),
                GraphqlServedField::new("resolverOnlyJobs", "[Job!]!"),
                GraphqlServedField::new("guardedJobs", "[Job!]!"),
                GraphqlServedField::new("scopedJob", "PrivateJob!"),
                GraphqlServedField::new("unselectableedge", "EmptyJob!"),
            ],
        )
        .with_object("Job", [GraphqlServedField::new("customer", "Customer!")])
        .with_object("PrivateJob", [])
        .with_object("EmptyJob", []);
    GraphqlResolverCatalog::compose_with_registrations(
        semantic,
        [
            GraphqlGeneratedResolverSource::new("Customer")
                .with_relation_fields(vec![
                    "jobs".into(),
                    "guardedJobs".into(),
                    "scopedJob".into(),
                    "unselectableedge".into(),
                ])
                .with_traversal_roots(None, Some("customer".into())),
            GraphqlGeneratedResolverSource::new("Job")
                .with_relation_fields(vec!["customer".into()])
                .with_traversal_roots(Some("jobs".into()), None),
            GraphqlGeneratedResolverSource::new("PrivateJob")
                .with_traversal_roots(None, Some("privateJob".into())),
            GraphqlGeneratedResolverSource::new("EmptyJob")
                .with_traversal_roots(None, Some("emptyJob".into())),
        ],
        &served,
        [GraphqlHandwrittenResolverRegistration::new(
            "Customer",
            "resolverOnlyJobs",
            "Job",
            GraphqlResolverAuthorization::SubgraphOnly,
        )]
        .into_iter()
        .chain(register.then(|| {
            GraphqlHandwrittenResolverRegistration::new(
                "Customer",
                "handwrittenJobs",
                "Job",
                GraphqlResolverAuthorization::SameAsRoot {
                    kind: GraphqlOperationKind::Query,
                    field_name: "jobs".into(),
                },
            )
        })),
    )
    .unwrap()
}

// Confirm the receiver also hides a guarded field in a valid older v1 export
// that referenced a root. The wire algorithm is fixed by v1.
fn legacy_guarded_export(
    export: &GraphqlResolverCatalog,
) -> (GraphqlResolverCatalogBindingV1, String) {
    let mut wire = export.extension_payload().unwrap();
    let guarded = wire["relations"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|relation| relation["field_name"] == "guardedJobs")
        .unwrap();
    assert_eq!(guarded["has_field_policy"], true);
    guarded["authorization"] =
        json!({"mode": "same_as_root", "kind": "query", "field_name": "jobs"});
    let mut input = wire.clone();
    input.as_object_mut().unwrap().remove("fingerprint");
    input["algorithm"] = json!(GRAPHQL_RESOLVER_CATALOG_FINGERPRINT_ALGORITHM);
    let fingerprint = hex::encode(Sha256::digest(rfc8785_canonical_json(&input).unwrap()));
    wire["fingerprint"] = json!(fingerprint);
    let binding = GraphqlResolverCatalogBindingV1::new(fingerprint).unwrap();
    (binding, serde_json::to_string(&wire).unwrap())
}

fn schema(calls: Arc<AtomicUsize>) -> Schema {
    let customer = Field::new("customer", TypeRef::named_nn("Customer"), |_| {
        FieldFuture::new(async { Ok(Some(FieldValue::owned_any(()))) })
    });
    let resolver_calls = calls.clone();
    let query = Object::new("Query")
        .field(Field::new(
            "customer",
            TypeRef::named_nn("Customer"),
            move |_| {
                let resolver_calls = resolver_calls.clone();
                FieldFuture::new(async move {
                    resolver_calls.fetch_add(1, Ordering::Relaxed);
                    Ok(Some(FieldValue::owned_any(())))
                })
            },
        ))
        .field(Field::new("jobs", TypeRef::named_nn_list_nn("Job"), |_| {
            FieldFuture::new(async { Ok(Some(FieldValue::list([FieldValue::owned_any(())]))) })
        }))
        .field(Field::new(
            "emptyJob",
            TypeRef::named_nn("EmptyJob"),
            |_| FieldFuture::new(async { Ok(Some(FieldValue::owned_any(()))) }),
        ))
        .field(Field::new(
            "privateJob",
            TypeRef::named_nn("PrivateJob"),
            |_| FieldFuture::new(async { Ok(Some(FieldValue::owned_any(()))) }),
        ));
    let scalar = |name: &str, value: &'static str| {
        Field::new(name, TypeRef::named_nn(TypeRef::STRING), move |_| {
            FieldFuture::new(async move { Ok(Some(FieldValue::value(value))) })
        })
    };
    let mut customers = Object::new("Customer").field(scalar("name", "Example"));
    for field in [
        "jobs",
        "handwrittenJobs",
        "undeclaredJobs",
        "resolverOnlyJobs",
        "guardedJobs",
    ] {
        customers = customers.field(Field::new(field, TypeRef::named_nn_list_nn("Job"), |_| {
            FieldFuture::new(async { Ok(Some(FieldValue::list([FieldValue::owned_any(())]))) })
        }));
    }
    customers = customers.field(Field::new(
        "scopedJob",
        TypeRef::named_nn("PrivateJob"),
        |_| FieldFuture::new(async { Ok(Some(FieldValue::owned_any(()))) }),
    ));
    customers = customers.field(Field::new(
        "unselectableedge",
        TypeRef::named_nn("EmptyJob"),
        |_| FieldFuture::new(async { Ok(Some(FieldValue::owned_any(()))) }),
    ));
    let mut jobs = Object::new("Job")
        .field(customer)
        .field(scalar("title", "Accessible title"))
        .field(scalar("policyTitle", "Restricted title"));
    for i in 0..WIDE_FIELDS {
        jobs = jobs.field(scalar(&format!("wide{i:03}"), "Wide"));
    }
    Schema::build("Query", None, None)
        .register(query)
        .register(customers)
        .register(jobs)
        .register(Object::new("EmptyJob").field(scalar("hiddenLeaf", "Protected")))
        .register(Object::new("PrivateJob").field(scalar("privateTitle", "Private")))
        .finish()
        .unwrap()
}

fn compile(
    sdl: &str,
    semantic: &GraphqlSemanticCatalog,
    pin: &GraphqlResolverCatalogBindingV1,
    export: &str,
) -> Result<AiGraphqlQueryCapabilityCatalog, AiError> {
    AiGraphqlQueryCapabilityCatalog::compile_with_resolver_catalog(
        "composed",
        GraphqlExecutionTargetId::parse("composed").unwrap(),
        sdl,
        semantic,
        AiGraphqlQueryCapabilityLimits::default(),
        AiGraphqlQueryCapabilityOptions::default()
            .with_strict_query_roots(["customer"])
            .unwrap(),
        pin,
        export,
    )
}

fn index(
    queries: &AiGraphqlQueryCapabilityCatalog,
    semantic: &GraphqlSemanticCatalog,
) -> Arc<AiCapabilityIndex> {
    Arc::new(
        AiCapabilityIndex::compile(
            GraphqlExecutionTargetId::parse("composed").unwrap(),
            queries.finished_schema_fingerprint(),
            semantic,
            Some(queries),
            None,
            None,
            [],
            "target-policy-v1",
            AiCapabilityIndexLimits::default(),
        )
        .unwrap(),
    )
}

#[tokio::test]
async fn stale_typed_index_cannot_supply_provider_metadata_or_execution() {
    use crate::{
        AiApplicationToolFailureCode, GraphqlExecutionTarget, GraphqlExecutionTargetClass,
    };

    let semantic = semantics();
    let export = reviewed_export(&semantic, false);
    let pin = GraphqlResolverCatalogBindingV1::new(&export.fingerprint).unwrap();
    let old_sdl = schema(Arc::new(AtomicUsize::new(0))).sdl();
    let active_sdl = format!("{old_sdl}\nextend type Query {{ version: Int! }}");
    let typed = compile(&old_sdl, &semantic, &pin, &export.export_json().unwrap()).unwrap();
    let index = index(&typed, &semantic);
    let broker_for = |sdl| {
        let mut targets = GraphqlExecutionTargetRegistry::new();
        targets
            .register(GraphqlExecutionTarget {
                id: index.target_id().clone(),
                class: GraphqlExecutionTargetClass::Local,
                audience: None,
                resource_type: None,
                resource_id: None,
                schema_fingerprint: crate::finished_schema_fingerprint(sdl),
            })
            .unwrap();
        Arc::new(targets)
    };
    let old_targets = broker_for(&old_sdl);
    let active_targets = broker_for(&active_sdl);
    let fixture = EntityBrokerFixture::with_principal(principal(), index);
    let active_broker = fixture.broker.clone().with_active_targets(active_targets);
    let original_broker = fixture.broker.clone().with_active_targets(old_targets);
    let mut catalog = AiToolCatalog::new();
    catalog.register_query_capability_catalog(&typed).unwrap();
    let session = AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default()).unwrap();
    let original_request = BrokerMetadataRequest {
        broker: &original_broker,
        ..metadata(&fixture, &session, &catalog, 32 * 1024)
    };
    let active_request = BrokerMetadataRequest {
        broker: &active_broker,
        ..metadata(&fixture, &session, &catalog, 32 * 1024)
    };
    let mode = AiCapabilityDeliveryMode::FixedBroker;
    let search = json!({"text": "customer", "maximumResults": 1});
    let found = original_request
        .dispatch(Discover, mode, &search)
        .await
        .unwrap();
    let describe = describe_arguments(&found.output["candidates"][0]);
    let described = original_request
        .dispatch(Describe, mode, &describe)
        .await
        .unwrap();
    let loaded = described.output["loadedReference"].as_str().unwrap();

    for (operation, args, expected) in [
        (
            Discover,
            search,
            AiApplicationToolFailureCode::CapabilityStale,
        ),
        (
            Browse,
            json!({"level": "namespaces"}),
            AiApplicationToolFailureCode::CapabilityStale,
        ),
        (
            Describe,
            describe,
            AiApplicationToolFailureCode::CapabilityStale,
        ),
        (
            DescribeType,
            json!({"loadedReference": loaded, "operation": "customer", "type": "select", "limit": 2}),
            AiApplicationToolFailureCode::SelectionStale,
        ),
    ] {
        original_request
            .dispatch(operation, mode, &args)
            .await
            .unwrap();
        let (code, _, _) = active_request
            .dispatch(operation, mode, &args)
            .await
            .unwrap_err()
            .provider_failure(32 * 1024);
        assert_eq!(code, expected, "{operation:?}");
    }

    let execute =
        json!({"loadedReference": loaded, "operation": "customer", "selections": ["name"]});
    original_broker
        .authorize_broker_execution(&fixture.principal, &fixture.run, &session, &execute)
        .await
        .unwrap();
    assert_input_error(
        &active_broker
            .authorize_broker_execution(&fixture.principal, &fixture.run, &session, &execute)
            .await
            .unwrap_err(),
        AI_CAPABILITY_SELECTION_STALE,
    );
}

#[tokio::test]
async fn bound_broker_refuses_index_whose_entries_belong_to_another_logical_target() {
    use crate::{
        AiApplicationToolFailureCode, GraphqlExecutionTarget, GraphqlExecutionTargetClass,
    };
    use graphql_orm_operation_catalog::{
        GraphqlEntitySemanticMetadata, GraphqlOperationCatalog, GraphqlOperationKind,
        GraphqlSemanticArgumentDescriptor, GraphqlSemanticCatalog, GraphqlSemanticClassification,
        GraphqlSemanticExport, GraphqlSemanticFieldMetadata, GraphqlSemanticOperationDescriptor,
        GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
    };

    let scalar = |field_name: &str, scalar_name: &str| GraphqlSemanticFieldMetadata {
        field_name: field_name.to_owned(),
        description: format!("Reviewed public {field_name}."),
        type_ref: GraphqlSemanticTypeRef::named(
            scalar_name,
            GraphqlSemanticTypeKind::Scalar,
            false,
        ),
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
    };
    let entity = GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "Record".to_owned(),
        description: "A reviewed application record.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![scalar("recordId", "ID"), scalar("subject", "String")].into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    };
    let argument = GraphqlSemanticArgumentDescriptor {
        graphql_name: "recordId".to_owned(),
        description: "Reviewed record identifier.".to_owned(),
        type_ref: GraphqlSemanticTypeRef::named("ID", GraphqlSemanticTypeKind::Scalar, false),
    };
    let operation = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Query,
        "GeneratedRecord",
        "Operate on one reviewed application record.",
        vec![argument],
        GraphqlSemanticTypeRef::named("Record", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .unwrap();
    let sdl = "schema { query: Query } type Query { GeneratedRecord(recordId: ID!): Record! } type Record { recordId: ID!, subject: String! }";
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [entity],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [operation],
    )
    .unwrap();
    let queries = AiGraphqlQueryCapabilityCatalog::compile(
        "records",
        GraphqlExecutionTargetId::parse("served-application").unwrap(),
        sdl,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .unwrap();
    let served_index = AiCapabilityIndex::compile(
        GraphqlExecutionTargetId::parse("served-application").unwrap(),
        queries.finished_schema_fingerprint(),
        &semantics,
        Some(&queries),
        None,
        None,
        [],
        "target-policy-v1",
        AiCapabilityIndexLimits::default(),
    )
    .unwrap();

    // Tamper the persisted JSON so the index header names `other-application`
    // while retaining the `served-application` capability entry (same SDL).
    let mut forged = serde_json::to_value(&served_index).unwrap();
    forged["target_id"] = json!("other-application");
    let forged_index: crate::AiCapabilityIndex = serde_json::from_value(forged).unwrap();
    assert_eq!(forged_index.target_id().as_str(), "other-application");
    assert_eq!(
        forged_index.schema_fingerprint(),
        crate::finished_schema_fingerprint(sdl)
    );

    let mut targets = GraphqlExecutionTargetRegistry::new();
    for id in ["served-application", "other-application"] {
        targets
            .register(GraphqlExecutionTarget {
                id: GraphqlExecutionTargetId::parse(id).unwrap(),
                class: GraphqlExecutionTargetClass::Local,
                audience: None,
                resource_type: None,
                resource_id: None,
                schema_fingerprint: crate::finished_schema_fingerprint(sdl),
            })
            .unwrap();
    }
    let mut catalog = AiToolCatalog::new();
    catalog.register_query_capability_catalog(&queries).unwrap();
    catalog.validate_typed_target_bindings(&targets).unwrap();

    let fixture = EntityBrokerFixture::with_principal(principal(), Arc::new(forged_index));
    let bound_broker = fixture
        .broker
        .clone()
        .with_active_targets(Arc::new(targets))
        .with_active_tool_catalog(&catalog);
    let session = AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default()).unwrap();
    let unbound_request = BrokerMetadataRequest {
        broker: &fixture.broker,
        ..metadata(&fixture, &session, &catalog, 32 * 1024)
    };
    let bound_request = BrokerMetadataRequest {
        broker: &bound_broker,
        ..metadata(&fixture, &session, &catalog, 32 * 1024)
    };
    let mode = AiCapabilityDeliveryMode::FixedBroker;
    let search = json!({"text": "record", "maximumResults": 1});

    // Obtain a real candidate and loadedReference from the unbound broker so
    // we can prove the bound broker blocks every stage (discover, browse,
    // describe, and execute) even when `other-application` pins the same SDL.
    let unbound_found = unbound_request
        .dispatch(Discover, mode, &search)
        .await
        .expect("unbound broker accepts forged index");
    let describe = describe_arguments(&unbound_found.output["candidates"][0]);
    let unbound_described = unbound_request
        .dispatch(Describe, mode, &describe)
        .await
        .expect("unbound broker describes forged entry");
    let loaded = unbound_described.output["loadedReference"]
        .as_str()
        .expect("loadedReference");

    for (operation, args, expected) in [
        (
            Discover,
            search,
            AiApplicationToolFailureCode::CapabilityStale,
        ),
        (
            Browse,
            json!({"level": "namespaces"}),
            AiApplicationToolFailureCode::CapabilityStale,
        ),
        (
            Describe,
            describe,
            AiApplicationToolFailureCode::CapabilityStale,
        ),
    ] {
        let (code, _, _) = bound_request
            .dispatch(operation, mode, &args)
            .await
            .expect_err("bound broker must refuse index entries belonging to another target")
            .provider_failure(32 * 1024);
        assert_eq!(code, expected, "{operation:?}");
    }

    let execute = json!({
        "loadedReference": loaded,
        "operation": "GeneratedRecord",
        "arguments": [{"name": "recordId", "value": "record-1"}],
        "selections": ["subject"]
    });
    assert_input_error(
        &bound_broker
            .authorize_broker_execution(&fixture.principal, &fixture.run, &session, &execute)
            .await
            .expect_err("bound broker must refuse execution for mismatched capability target"),
        AI_CAPABILITY_SELECTION_STALE,
    );
}

#[tokio::test]
async fn pinned_composed_query_is_bounded_and_rediscoverable() {
    let semantic = semantics();
    let first = reviewed_export(&semantic, false);
    let second = reviewed_export(&semantic, true);
    assert!(first.relation("Customer", "jobs").is_some());
    assert!(first.relation("Job", "customer").is_some());
    assert!(first.relation("Customer", "unselectableedge").is_some());
    assert!(first.relation("Customer", "handwrittenJobs").is_none());
    assert!(second.relation("Customer", "handwrittenJobs").is_some());
    let first_pin = GraphqlResolverCatalogBindingV1::new(&first.fingerprint).unwrap();
    let first_json = first.export_json().unwrap();
    let (second_pin, second_json) = legacy_guarded_export(&second);
    let calls = Arc::new(AtomicUsize::new(0));
    let schema = schema(calls.clone());
    let sdl = schema.sdl();
    for invalid in [
        "",
        "null",
        &second_json,
        &first_json.replace("\"version\":1", "\"version\":99"),
    ] {
        assert!(
            compile(&sdl, &semantic, &first_pin, invalid).is_err(),
            "{invalid}"
        );
    }
    assert!(
        compile(
            &sdl.replace("jobs: [Job!]!", "jobs: Job!"),
            &semantic,
            &first_pin,
            &first_json
        )
        .is_err()
    );
    let original = compile(&sdl, &semantic, &first_pin, &first_json).unwrap();
    let updated = compile(&sdl, &semantic, &second_pin, &second_json).unwrap();
    let root = updated.capabilities().next().unwrap();
    let compact = |selection: &str| {
        json!({"arguments": {}, "selections": [selection],
        "relationshipArguments": {}, "relationshipMaximumItems": {}})
    };
    for path in [
        "guardedJobs.title",
        "jobs.policyTitle",
        "resolverOnlyJobs.title",
        "undeclaredJobs.title",
        "scopedJob.privateTitle",
        "jobs.customer.name",
        "unselectableedge.hiddenLeaf",
    ] {
        assert!(root.compile_compact(compact(path)).is_err(), "{path}");
    }
    for hidden in [
        "guardedJobs",
        "resolverOnlyJobs",
        "undeclaredJobs",
        "scopedJob",
    ] {
        assert!(root.compile(json!({"arguments": {}, "fields": {},
            "relationships": {hidden: {"arguments": {}, "fields": {"title": true}, "relationships": {}}}})).is_err());
    }
    assert!(root.compile(json!({"arguments": {}, "fields": {},
        "relationships": {"unselectableedge": {"arguments": {}, "fields": {"hiddenLeaf": true}, "relationships": {}}}})).is_err());
    let registered = root
        .compile_compact(compact("handwrittenJobs.title"))
        .unwrap();
    assert!(
        registered
            .descriptor()
            .document
            .contains("handwrittenJobs { title }")
    );
    let typed = root.compile(json!({"arguments": {}, "fields": {},
        "relationships": {"jobs": {"arguments": {}, "fields": {"title": true}, "relationships": {}}}})).unwrap();
    assert!(typed.descriptor().document.contains("jobs { title }"));
    assert!(
        original
            .capabilities()
            .next()
            .unwrap()
            .compile_compact(compact("handwrittenJobs.title"))
            .is_err()
    );

    // This revision changes the reviewed export while preserving the exact
    // visible schemas. Held references must still bind the reviewed export.
    let modern_pin = GraphqlResolverCatalogBindingV1::new(&second.fingerprint).unwrap();
    let modern = compile(&sdl, &semantic, &modern_pin, &second.export_json().unwrap()).unwrap();
    let modern_root = modern.capabilities().next().unwrap();
    assert_eq!(root.argument_schema(), modern_root.argument_schema());
    assert_eq!(
        root.compact_argument_schema(),
        modern_root.compact_argument_schema()
    );
    assert_ne!(
        root.contract_fingerprint(),
        modern_root.contract_fingerprint()
    );

    let updated_index = index(&updated, &semantic);
    let entry = updated_index.entries().next().unwrap();
    assert_eq!(
        entry
            .relationships
            .iter()
            .map(|relation| relation.name.as_str())
            .collect::<Vec<_>>(),
        ["handwrittenJobs", "jobs"]
    );
    let mut fixture = EntityBrokerFixture::with_principal(principal(), index(&modern, &semantic));
    fixture.broker = fixture
        .broker
        .with_maximum_discovery_authorizations(2)
        .unwrap()
        .with_discovery_cache(Duration::minutes(1), 8)
        .unwrap();
    fixture.session = AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits {
        maximum_describe_bytes: METADATA_CAP,
        ..AiCapabilityDeliveryLimits::default()
    })
    .unwrap();

    let fixture = &fixture;
    let mut original_tools = AiToolCatalog::new();
    original_tools
        .register_query_capability_catalog(&modern)
        .unwrap();
    let mut tools = AiToolCatalog::new();
    tools.register_query_capability_catalog(&updated).unwrap();
    let original_request = metadata(
        fixture,
        &fixture.session,
        &original_tools,
        METADATA_CAP as usize,
    );
    let request = metadata(fixture, &fixture.session, &tools, METADATA_CAP as usize);
    let mode = AiCapabilityDeliveryMode::FixedBroker;
    let search_only = AiCapabilityBrokerSession::new(fixture.session.limits()).unwrap();
    let mut initial_load = MetadataPhase::default();
    let unavailable = initial_load
        .call(
            &metadata(
                fixture,
                &search_only,
                &original_tools,
                METADATA_CAP as usize,
            ),
            Discover,
            mode,
            &json!({"text": "unselectableedge", "maximumResults": 1}),
        )
        .await
        .unwrap();
    assert_eq!(unavailable["candidates"], json!([]));
    let initial_discovery = initial_load
        .call(&original_request, Discover, mode, &DISCOVERY_ARGS)
        .await
        .unwrap();
    let initial_candidate = describe_arguments(&initial_discovery["candidates"][0]);
    let initial = initial_load
        .call(&original_request, Describe, mode, &initial_candidate)
        .await
        .unwrap();
    let initial_bytes = initial_load.report("cyclic zero-leaf search and initial load", 3, 0);
    let execute = |loaded: &str| json!({"loadedReference": loaded, "operation": "customer", "selections": ["jobs.title"]});
    let executor_calls = AtomicUsize::new(0);
    let tools = &tools;
    let schema = &schema;
    let dispatches = &executor_calls;
    let dispatch = |arguments| async move {
        let execution = fixture.execute(arguments).await?;
        let compiled = tools.compile_query_capability(
            execution.capability_id(),
            execution.capability_fingerprint(),
            execution.plan().clone(),
        )?;
        dispatches.fetch_add(1, Ordering::Relaxed);
        Ok::<_, AiError>(
            schema
                .execute(
                    Request::new(&compiled.descriptor().document)
                        .variables(Variables::from_json(compiled.variables().clone())),
                )
                .await,
        )
    };
    let stale = execute(initial["loadedReference"].as_str().unwrap());
    *fixture.index.0.write().unwrap() = updated_index.clone();
    let stale_execute = dispatch(stale).await.unwrap_err();
    assert_input_error(&stale_execute, AI_CAPABILITY_STALE);
    let (_, stale_output, _) =
        BrokerCallFailure::from(stale_execute).provider_failure(METADATA_CAP as usize);
    let stale_execute_bytes = serde_json::to_vec(&stale_output).unwrap().len();
    assert!(stale_execute_bytes <= METADATA_CAP as usize);
    eprintln!(
        "cyclic stale execute: 1 attempt, {stale_execute_bytes} error JSON bytes, zero executor calls"
    );

    let cache_only = AiCapabilityBrokerSession::new(fixture.session.limits()).unwrap();
    let cached_request = metadata(fixture, &cache_only, tools, METADATA_CAP as usize);
    let mut staleness = MetadataPhase::default();
    for request in [&request, &cached_request] {
        let stale = staleness
            .call(request, Describe, mode, &initial_candidate)
            .await
            .unwrap_err();
        assert_eq!(
            stale["code"],
            json!(
                crate::classify_safe_application_tool_error(&AiError::InvalidInput(
                    AI_CAPABILITY_STALE.into()
                ))
                .unwrap()
                .as_str()
            ),
        );
        assert!(
            stale["correction"]
                .as_str()
                .unwrap()
                .contains("Call discover again")
        );
    }
    let stale_bytes = staleness.report("cyclic stale session and cache-only descriptions", 0, 2);
    assert_eq!(executor_calls.load(Ordering::Relaxed), 0);
    assert_eq!(calls.load(Ordering::Relaxed), 0);

    // The same broker/session and run can discover after the export changes.
    let mut recovery = MetadataPhase::default();
    let discovered = recovery
        .call(&request, Discover, mode, &DISCOVERY_ARGS)
        .await
        .unwrap();
    let candidate = describe_arguments(&discovered["candidates"][0]);
    let rendered = recovery
        .call(&request, Describe, mode, &candidate)
        .await
        .unwrap();
    let loaded = rendered["loadedReference"].as_str().unwrap();
    let mut cache_recovery = MetadataPhase::default();
    let cache_recovered = cache_recovery
        .call(&cached_request, Describe, mode, &candidate)
        .await
        .unwrap();
    assert!(cache_recovered["operations"][0]["signature"].is_string());
    assert_eq!(cache_only.amplification().discover_calls, 0);
    assert_eq!(cache_only.amplification().describe_calls, 1);
    let cache_bytes = cache_recovery.report("cyclic cache-only recovery", 1, 0);

    let page = |ty, offset, limit| json!({"loadedReference": loaded, "operation": "customer", "type": ty, "offset": offset, "limit": limit});
    let root_page = recovery
        .call(&request, DescribeType, mode, &page("select", 0, 8))
        .await
        .unwrap();
    assert!(
        root_page["fields"]
            .as_array()
            .unwrap()
            .iter()
            .any(|field| field["name"] == "jobs"
                && field["type"] == "select.jobs"
                && field["targetEntity"] == "Job")
    );
    let first_page = recovery
        .call(&request, DescribeType, mode, &page("select.jobs", 0, 8))
        .await
        .unwrap();
    assert_eq!(first_page["fields"][0]["name"], "title");
    assert_eq!(first_page["total"], WIDE_FIELDS + 1);
    assert_eq!(first_page["nextOffset"], 8);
    let second_page = recovery
        .call(&request, DescribeType, mode, &page("select.jobs", 8, 8))
        .await
        .unwrap();
    assert_eq!(second_page["offset"], 8);
    assert_eq!(second_page["fields"].as_array().unwrap().len(), 8);

    for response in [
        &initial_discovery,
        &initial,
        &discovered,
        &rendered,
        &cache_recovered,
        &root_page,
        &first_page,
        &second_page,
    ] {
        let serialized = serde_json::to_string(response).unwrap();
        for hidden in [
            "guardedJobs",
            "resolverOnlyJobs",
            "undeclaredJobs",
            "policyTitle",
            "privateTitle",
            "scopedJob",
            "unselectableedge",
            "hiddenLeaf",
        ] {
            assert!(!serialized.contains(hidden), "metadata disclosed {hidden}");
        }
    }
    let stats = fixture.session.amplification();
    assert_eq!(stats.discover_calls, 2);
    assert_eq!(stats.describe_calls, 2);
    assert_eq!(stats.describe_type_calls, 3);
    let recovered_bytes = recovery.report("cyclic same-session rediscovery, load and pages", 5, 0);
    assert!(recovered_bytes < 6 * 1024);

    let mut errors_and_retry = MetadataPhase::default();
    let absent_type = errors_and_retry
        .call(
            &request,
            DescribeType,
            mode,
            &page("select.unselectableedge", 0, 8),
        )
        .await
        .unwrap_err();
    assert!(
        absent_type["correction"]
            .as_str()
            .unwrap()
            .contains("type is not defined")
    );
    let oversized = errors_and_retry
        .call(
            &request,
            DescribeType,
            mode,
            &page("select.jobs", 0, crate::AI_CAPABILITY_TYPE_PAGE_MAXIMUM),
        )
        .await
        .unwrap_err();
    assert!(
        oversized["correction"]
            .as_str()
            .unwrap()
            .contains("smaller limit")
    );
    assert_eq!(executor_calls.load(Ordering::Relaxed), 0);

    let type_retry = errors_and_retry
        .call(&request, DescribeType, mode, &page("select.jobs", 0, 8))
        .await
        .unwrap();
    assert_eq!(type_retry, first_page);
    let retry_bytes =
        errors_and_retry.report("cyclic unknown type and type-page overflow/retry", 1, 2);

    let response = dispatch(execute(loaded)).await.unwrap();
    assert_eq!(executor_calls.load(Ordering::Relaxed), 1);
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(
        response.data.into_json().unwrap(),
        json!({"customer": {"jobs": [{"title": "Accessible title"}]}})
    );
    assert_eq!(calls.load(Ordering::Relaxed), 1);

    // Current caller denial applies even when the immutable index is shared.
    let denied =
        EntityBrokerFixture::with_principal(principal_named("restricted-user"), updated_index);
    denied.deny("customer");
    let mut denial = MetadataPhase::default();
    let result = denial
        .call(
            &metadata(&denied, &denied.session, tools, METADATA_CAP as usize),
            Discover,
            mode,
            &DISCOVERY_ARGS,
        )
        .await
        .unwrap();
    assert_eq!(result["candidates"], json!([]));
    let denied_bytes = denial.report("cyclic denied discovery", 1, 0);
    let total =
        initial_bytes + stale_bytes + cache_bytes + recovered_bytes + retry_bytes + denied_bytes;
    eprintln!(
        "cyclic total: {total} JSON bytes across 15 metadata attempts at {METADATA_CAP} bytes per reply; data calls separate"
    );
    assert!(total < 12 * 1024);
}

static DISCOVERY_ARGS: std::sync::LazyLock<serde_json::Value> = std::sync::LazyLock::new(
    || json!({"text": "Customer jobs", "namespace": "composed", "maximumResults": 1}),
);

#[tokio::test]
async fn wide_discovery_refuses_oversized_reply_before_issuing_references() {
    const CAP: u32 = 1024;
    let indexes = AiCapabilityIndexSet::compile((0..24).map(|ordinal| {
        let id = format!("wide-{ordinal}");
        generated_index_for(&id, &id, "target-policy-v1")
    }))
    .unwrap();
    let principal = principal();
    let reference = principal.reference();
    let broker = AiCapabilityDiscoveryBroker::new(
        Arc::new(Resolver(principal)),
        Arc::new(CurrentIndexes(RwLock::new(Arc::new(indexes)))),
        Arc::new(Authority {
            allowed: AtomicBool::new(true),
            policy_fingerprint: RwLock::new("policy-v1".into()),
        }),
        Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH)),
        Duration::seconds(30),
    )
    .unwrap()
    .with_maximum_discovery_authorizations(48)
    .unwrap()
    .with_discovery_cache(Duration::minutes(1), 8)
    .unwrap();
    let session = AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits {
        maximum_describe_bytes: CAP,
        ..AiCapabilityDeliveryLimits::default()
    })
    .unwrap();
    let run = run_binding();
    let catalog = AiToolCatalog::new();
    let mode = AiCapabilityDeliveryMode::FixedBroker;
    let mut calls = MetadataPhase::default();
    for app_cap in [16 * 1024, 768] {
        let request = BrokerMetadataRequest {
            broker: &broker,
            principal: &reference,
            run: &run,
            session: &session,
            catalog: &catalog,
            deployment_egress_ceiling: crate::DataClassification::Public,
            maximum_output_bytes: app_cap,
        };
        let overflow = calls
            .call(
                &request,
                Discover,
                mode,
                &json!({"text": "record", "maximumResults": 16}),
            )
            .await
            .unwrap_err();
        assert!(
            overflow["correction"]
                .as_str()
                .unwrap()
                .contains("smaller maximumResults")
        );
        assert!(
            broker
                .discovery_cache
                .as_ref()
                .unwrap()
                .entries
                .lock()
                .unwrap()
                .is_empty()
        );
        assert!(session.state().searches.is_empty());
        assert_eq!(session.amplification().discover_calls, 0);
    }
    let reply = calls
        .call(
            &BrokerMetadataRequest {
                broker: &broker,
                principal: &reference,
                run: &run,
                session: &session,
                catalog: &catalog,
                deployment_egress_ceiling: crate::DataClassification::Public,
                maximum_output_bytes: 768,
            },
            Discover,
            mode,
            &json!({"text": "record", "maximumResults": 1}),
        )
        .await
        .unwrap();
    assert_eq!(reply["candidates"].as_array().unwrap().len(), 1);
    assert_eq!(session.amplification().discover_calls, 1);
    calls.report(
        "wide discovery, 24 indexed entities, 1024 session / 768 app byte caps",
        1,
        2,
    );
}

#[tokio::test]
async fn provider_metadata_overflow_recovers_with_an_exact_browsed_operation() {
    const APP_CAP: usize = 1800;
    const ROOTS: usize = 12;
    let names = (0..ROOTS)
        .map(|i| format!("record{i:02}"))
        .collect::<Vec<_>>();
    let roots = names.iter().map(|name| {
        GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Query,
            name,
            format!(
                "Read one reviewed record through {name}. {}",
                "Reviewed text. ".repeat(8)
            )
            .trim(),
            Vec::new(),
            GraphqlSemanticTypeRef::named("Record", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .unwrap()
    });
    let semantic = GraphqlSemanticCatalog::compose_with_custom(
        [entity(
            "Record",
            std::iter::once(scalar("name"))
                .chain((0..8).map(|i| scalar(&format!("other{i}"))))
                .collect(),
        )],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        roots,
    )
    .unwrap();
    let roots_sdl = names
        .iter()
        .map(|name| format!("{name}: Record!"))
        .collect::<Vec<_>>();
    let fields_sdl = (0..8)
        .map(|i| format!("other{i}: String!"))
        .collect::<Vec<_>>();
    let sdl = format!(
        "type Query {{ {} }} type Record {{ name: String! {} }}",
        roots_sdl.join(" "),
        fields_sdl.join(" "),
    );
    let target = GraphqlExecutionTargetId::parse("composed").unwrap();
    let queries = AiGraphqlQueryCapabilityCatalog::compile(
        "composed",
        target,
        &sdl,
        &semantic,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .unwrap();
    let fixture = EntityBrokerFixture::with_principal(principal(), index(&queries, &semantic));
    fixture.deny(&names[1]);
    assert!(fixture.session.limits().maximum_describe_bytes as usize > APP_CAP);
    let mut tools = AiToolCatalog::new();
    tools.register_query_capability_catalog(&queries).unwrap();
    let mode = AiCapabilityDeliveryMode::FixedBroker;
    let request = metadata(&fixture, &fixture.session, &tools, APP_CAP);
    let mut calls = MetadataPhase::default();
    let discovery = calls
        .call(
            &request,
            Discover,
            mode,
            &json!({"text": "Record", "maximumResults": 1}),
        )
        .await
        .unwrap();
    let candidate = &discovery["candidates"][0];

    let describe = describe_arguments(candidate);
    let entity_reply = calls
        .call(&request, Describe, mode, &describe)
        .await
        .unwrap_err();
    assert_eq!(fixture.session.loaded_binding_count(), 0);
    assert_eq!(fixture.session.amplification().describe_calls, 0);
    let correction = entity_reply["correction"].as_str().unwrap();
    for instruction in [
        "level operations",
        "limit 1",
        "capabilityId",
        "candidateReference",
    ] {
        assert!(correction.contains(instruction), "{correction}");
    }

    let browse = |limit| {
        json!({
            "level": "operations", "namespace": candidate["namespace"], "entity": candidate["entity"],
            "offset": 0, "limit": limit,
        })
    };
    let searches = fixture.session.state().searches.len();
    let failed_browse = calls
        .call(&request, Browse, mode, &browse(ROOTS))
        .await
        .unwrap_err();
    assert!(
        failed_browse["correction"]
            .as_str()
            .unwrap()
            .contains("smaller limit")
    );
    assert_eq!(fixture.session.state().searches.len(), searches);
    assert_eq!(fixture.session.amplification().browse_calls, 0);
    assert_eq!(fixture.session.loaded_binding_count(), 0);

    let browsed = calls
        .call(&request, Browse, mode, &browse(1))
        .await
        .unwrap();
    assert_eq!(browsed["operations"][0]["operation"], names[0]);
    assert_eq!(browsed["nextOffset"], 1);
    let selected = &browsed["operations"][0];
    let substituted = calls
        .call(
            &request,
            Describe,
            mode,
            &json!({
                "capabilityId": fixture.root_id(&names[1]),
                "candidateReference": selected["candidateReference"],
            }),
        )
        .await
        .unwrap_err();
    assert!(
        substituted["correction"]
            .as_str()
            .unwrap()
            .contains("does not hold")
    );
    assert_eq!(fixture.session.loaded_binding_count(), 0);

    let description = calls
        .call(&request, Describe, mode, &describe_arguments(selected))
        .await
        .unwrap();
    assert_eq!(description["capabilityId"], selected["capabilityId"]);
    assert_eq!(description["operations"].as_array().unwrap().len(), 1);
    assert!(
        description["operations"][0]["signature"].is_string(),
        "{description}"
    );
    assert_eq!(fixture.session.loaded_binding_count(), 1);
    let loaded = &description["loadedReference"];
    let execution = fixture
        .execute(json!({
            "loadedReference": loaded, "operation": names[0], "selections": ["name"],
        }))
        .await
        .unwrap();
    assert_eq!(execution.capability_id(), &fixture.root_id(&names[0]));
    let query = tools
        .compile_query_capability(
            execution.capability_id(),
            execution.capability_fingerprint(),
            execution.plan().clone(),
        )
        .unwrap();
    assert!(query.descriptor().document.contains("record00 { name }"));
    assert!(
        fixture
            .execute(json!({
                "loadedReference": loaded, "operation": names[1], "selections": ["name"],
            }))
            .await
            .is_err()
    );

    // Revoking the exact root, then the grouping entity, defeats the same page reference.
    fixture.deny(&names[0]);
    assert!(
        calls
            .call(&request, Describe, mode, &describe_arguments(selected))
            .await
            .is_err()
    );
    fixture.authority.denied.write().unwrap().clear();
    fixture
        .authority
        .denied
        .write()
        .unwrap()
        .insert(candidate["capabilityId"].as_str().unwrap().to_owned());
    assert!(
        calls
            .call(&request, Describe, mode, &describe_arguments(selected))
            .await
            .is_err()
    );
    fixture.authority.denied.write().unwrap().clear();
    assert_eq!(fixture.session.loaded_binding_count(), 1);

    // Render a wide type under a smaller app cap, then page at that same cap.
    let type_args = |limit| json!({"loadedReference": loaded, "type": "select", "limit": limit});
    let type_request = metadata(&fixture, &fixture.session, &tools, 400);
    let type_reply = calls
        .call(&type_request, DescribeType, mode, &type_args(8))
        .await
        .unwrap_err();
    assert!(
        type_reply["correction"]
            .as_str()
            .unwrap()
            .contains("smaller limit")
    );
    assert_eq!(fixture.session.amplification().describe_type_calls, 0);
    assert_eq!(fixture.session.loaded_binding_count(), 1);
    let type_page = calls
        .call(&type_request, DescribeType, mode, &type_args(1))
        .await
        .unwrap();
    assert_eq!(type_page["fields"][0]["name"], "name");
    assert_eq!(type_page["nextOffset"], 1);

    let deferred_session = AiCapabilityBrokerSession::new(fixture.session.limits()).unwrap();
    let deferred_request = metadata(&fixture, &deferred_session, &tools, 1024);
    let deferred = |maximum| json!({"text": "Record", "maximumResults": maximum});
    let deferred_mode = AiCapabilityDeliveryMode::ClientDeferred;
    let failure = calls
        .call(&deferred_request, Discover, deferred_mode, &deferred(4))
        .await
        .unwrap_err();
    assert!(
        failure["correction"]
            .as_str()
            .unwrap()
            .contains("smaller maximumResults")
    );
    assert_eq!(deferred_session.loaded_binding_count(), 0);
    assert_eq!(deferred_session.amplification().discover_calls, 0);
    let reply = calls
        .call(&deferred_request, Discover, deferred_mode, &deferred(1))
        .await
        .unwrap();
    assert_eq!(reply["candidates"].as_array().unwrap().len(), 1);
    assert_eq!(deferred_session.loaded_binding_count(), 1);

    calls.report(
        "small app cap, operation retry and authority controls",
        5,
        7,
    );
}
