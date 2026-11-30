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
use crate::{
    AiCapabilityIndexLimits, AiGraphqlQueryCapabilityCatalog, AiGraphqlQueryCapabilityLimits,
    AiGraphqlQueryCapabilityOptions, AiToolCatalog, GraphqlExecutionTargetId,
};

const WIDE_FIELDS: usize = 256;
const METADATA_CAP: u32 = 4096;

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
    let customers = entity(
        "Customer",
        vec![
            scalar("name"),
            relation("jobs", "Job", true),
            relation("handwrittenJobs", "Job", true),
            relation("undeclaredJobs", "Job", true),
            relation("resolverOnlyJobs", "Job", true),
            relation("scopedJob", "PrivateJob", false),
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
            ],
        )
        .with_object("Job", [GraphqlServedField::new("customer", "Customer!")])
        .with_object("PrivateJob", []);
    GraphqlResolverCatalog::compose_with_registrations(
        semantic,
        [
            GraphqlGeneratedResolverSource::new("Customer")
                .with_relation_fields(vec![
                    "jobs".into(),
                    "guardedJobs".into(),
                    "scopedJob".into(),
                ])
                .with_traversal_roots(None, Some("customer".into())),
            GraphqlGeneratedResolverSource::new("Job")
                .with_relation_fields(vec!["customer".into()])
                .with_traversal_roots(Some("jobs".into()), None),
            GraphqlGeneratedResolverSource::new("PrivateJob")
                .with_traversal_roots(None, Some("privateJob".into())),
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
async fn pinned_composed_query_is_bounded_and_rediscoverable() {
    let semantic = semantics();
    let first = reviewed_export(&semantic, false);
    let second = reviewed_export(&semantic, true);
    assert!(first.relation("Customer", "jobs").is_some());
    assert!(first.relation("Job", "customer").is_some());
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
    let discovery = || {
        fixture.broker.dispatch_discover(
            &fixture.principal,
            &fixture.run,
            &fixture.session,
            &DISCOVERY_ARGS,
        )
    };
    let describe = |candidate: serde_json::Value| async move {
        fixture.broker.dispatch_describe(
            &fixture.principal, &fixture.run, &fixture.session,
            &json!({"capabilityId": candidate["capabilityId"], "candidateReference": candidate["candidateReference"]}),
        ).await
    };
    let initial_discovery = discovery().await.unwrap();
    let initial = describe(initial_discovery["candidates"][0].clone())
        .await
        .unwrap();
    let execute = |loaded: &str| json!({"loadedReference": loaded, "operation": "customer", "selections": ["jobs.title"]});
    let mut tools = AiToolCatalog::new();
    tools.register_query_capability_catalog(&updated).unwrap();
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
    let stale = execute(initial.loaded_reference());
    *fixture.index.0.write().unwrap() = updated_index.clone();
    assert_input_error(&dispatch(stale).await.unwrap_err(), AI_CAPABILITY_STALE);
    assert_input_error(
        &describe(initial_discovery["candidates"][0].clone())
            .await
            .unwrap_err(),
        AI_CAPABILITY_STALE,
    );
    assert_eq!(executor_calls.load(Ordering::Relaxed), 0);
    assert_eq!(calls.load(Ordering::Relaxed), 0);

    // The same broker/session and run can discover after the export changes.
    let discovered = discovery().await.unwrap();
    let described = describe(discovered["candidates"][0].clone()).await.unwrap();
    let loaded = described.loaded_reference().to_owned();
    let signature = root.capability_signature().unwrap();
    let rendered = described
        .with_operation_signatures(vec![signature.summary()], METADATA_CAP)
        .unwrap()
        .into_model_result();
    async fn page(
        fixture: &EntityBrokerFixture,
        loaded: &str,
        signature: &crate::AiCapabilitySignature,
        ty: &str,
        offset: u32,
    ) -> serde_json::Value {
        fixture.broker.dispatch_describe_type(
            &fixture.principal, &fixture.run, &fixture.session,
            &json!({"loadedReference": loaded, "operation": "customer", "type": ty, "offset": offset, "limit": 8}),
        ).await.unwrap().render(signature).unwrap()
    }
    let relations = page(fixture, &loaded, &signature, "select", 0).await;
    assert!(
        relations["fields"]
            .as_array()
            .unwrap()
            .iter()
            .any(|field| field["name"] == "jobs"
                && field["type"] == "select.jobs"
                && field["targetEntity"] == "Job")
    );
    let first_page = page(fixture, &loaded, &signature, "select.jobs", 0).await;
    assert_eq!(first_page["fields"][0]["name"], "title");
    assert_eq!(first_page["total"], WIDE_FIELDS + 1);
    assert_eq!(first_page["nextOffset"], 8);
    let second_page = page(fixture, &loaded, &signature, "select.jobs", 8).await;
    assert_eq!(second_page["offset"], 8);
    assert_eq!(second_page["fields"].as_array().unwrap().len(), 8);

    let metadata = [discovered, rendered, relations, first_page, second_page];
    let mut total_bytes = 0;
    for response in &metadata {
        let serialized = serde_json::to_string(response).unwrap();
        assert!(serialized.len() <= METADATA_CAP as usize);
        for hidden in [
            "guardedJobs",
            "resolverOnlyJobs",
            "undeclaredJobs",
            "policyTitle",
            "privateTitle",
            "scopedJob",
        ] {
            assert!(!serialized.contains(hidden), "metadata disclosed {hidden}");
        }
        total_bytes += serialized.len();
    }
    let stats = fixture.session.amplification();
    assert_eq!(stats.discover_calls, 2);
    assert_eq!(stats.describe_calls, 2);
    assert_eq!(stats.describe_type_calls, 3);
    assert!(total_bytes < 6 * 1024);
    eprintln!(
        "pinned nested query: {METADATA_CAP} bytes per response, {total_bytes} metadata bytes across {} calls",
        metadata.len()
    );

    let oversized = fixture
        .broker
        .dispatch_describe_type(
            &fixture.principal,
            &fixture.run,
            &fixture.session,
            &json!({"loadedReference": loaded, "operation": "customer", "type": "select.jobs",
            "limit": crate::AI_CAPABILITY_TYPE_PAGE_MAXIMUM}),
        )
        .await
        .unwrap();
    assert_input_error(
        &oversized.render(&signature).unwrap_err(),
        "broker capability type page exceeds its bound; request a smaller limit",
    );
    assert_eq!(executor_calls.load(Ordering::Relaxed), 0);

    let response = dispatch(execute(&loaded)).await.unwrap();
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
    let result = denied
        .broker
        .dispatch_discover(
            &denied.principal,
            &denied.run,
            &denied.session,
            &DISCOVERY_ARGS,
        )
        .await
        .unwrap();
    assert_eq!(result["candidates"], json!([]));
}

static DISCOVERY_ARGS: std::sync::LazyLock<serde_json::Value> = std::sync::LazyLock::new(
    || json!({"text": "Customer jobs", "namespace": "composed", "maximumResults": 1}),
);
