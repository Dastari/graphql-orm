//! Exercises a reviewed broker query over two test-owned HTTP subgraphs.
#![cfg(feature = "sqlite")]

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use agql_auth::{
    AccessTokenMetadata, AuthPrincipal, AuthUser, CurrentPrincipalResolver, FixedClock,
    PrincipalReference, ResolvedPrincipal,
};
use async_graphql::{
    Context, EmptyMutation, EmptySubscription, ID, Object, Request, SDLExportOptions, Schema,
    SimpleObject,
};
use graphql_orm::graphql::orm::{
    GeneratedGraphqlOperationCategory, GeneratedGraphqlOperationDescriptor,
    GraphqlAuthorizationRequirement, GraphqlEntitySemanticMetadata, GraphqlGeneratedResolverSource,
    GraphqlOperationCatalog, GraphqlOperationKind, GraphqlResolverCatalog,
    GraphqlResolverCatalogBindingV1, GraphqlSemanticCatalog, GraphqlSemanticClassification,
    GraphqlSemanticCollectionBound, GraphqlSemanticExport, GraphqlSemanticFieldMetadata,
    GraphqlSemanticRelationshipCardinality, GraphqlSemanticRelationshipDescriptor,
    GraphqlSemanticTypeKind, GraphqlSemanticTypeRef, GraphqlServedField, GraphqlServedObjects,
};
use graphql_orm_ai::*;
use serde_json::{Value, json};
use uuid::Uuid;

#[path = "support/router.rs"]
mod router;
use router::{SCOPE_HEADER, start_router, wait_until_ready};

struct DeniedLookups(Arc<AtomicUsize>);

const READ_SCOPE: &str = "fixture.jobs.read";
const CAP: u32 = 4096;
const SDL: &str = "
type Query { customer: Customer!, jobs: [Job!]! }
type Customer { id: ID!, jobs: [Job!]! }
type Job { id: ID!, title: String!, customer: Customer! }
";

#[derive(SimpleObject)]
struct Customer {
    id: ID,
    jobs: Vec<JobRef>,
}

#[derive(SimpleObject)]
#[graphql(name = "Job", unresolvable = "id")]
struct JobRef {
    id: ID,
}

#[derive(SimpleObject)]
#[graphql(name = "Customer", unresolvable = "id")]
struct CustomerRef {
    id: ID,
}

struct Customers;

#[Object(name = "Query")]
impl Customers {
    async fn customer(&self) -> Customer {
        customer_with_id("customer-1".into())
    }

    #[graphql(entity)]
    async fn find_customer(&self, id: ID) -> Customer {
        customer_with_id(id)
    }
}

fn customer_with_id(id: ID) -> Customer {
    Customer {
        id,
        jobs: vec![JobRef { id: "job-1".into() }],
    }
}

struct Job(ID);

#[Object]
impl Job {
    async fn id(&self) -> &ID {
        &self.0
    }

    async fn title(&self, ctx: &Context<'_>) -> &str {
        ctx.data_unchecked::<Arc<AtomicUsize>>()
            .fetch_add(1, Ordering::Relaxed);
        "Remote job title"
    }

    async fn customer(&self) -> CustomerRef {
        CustomerRef {
            id: "customer-1".into(),
        }
    }
}

struct Jobs;

#[Object(name = "Query")]
impl Jobs {
    async fn jobs(&self, ctx: &Context<'_>) -> async_graphql::Result<Vec<Job>> {
        Ok(vec![read_job(ctx, "job-1".into())?])
    }

    #[graphql(entity)]
    async fn find_job(&self, ctx: &Context<'_>, id: ID) -> async_graphql::Result<Job> {
        read_job(ctx, id)
    }
}

fn read_job(ctx: &Context<'_>, id: ID) -> async_graphql::Result<Job> {
    if ctx.data_unchecked::<String>() == READ_SCOPE {
        Ok(Job(id))
    } else {
        ctx.data_unchecked::<DeniedLookups>()
            .0
            .fetch_add(1, Ordering::Relaxed);
        Err("Job lookup requires read scope".into())
    }
}

fn semantics() -> (GraphqlSemanticCatalog, GraphqlResolverCatalog) {
    use GeneratedGraphqlOperationCategory::{List, SingleRead};
    let operation = |entity, field, category, result| {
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
            "fixture-query",
            GraphqlAuthorizationRequirement::Public,
        )
    };
    let roots: &'static [_] = Box::leak(
        vec![
            operation("Customer", "customer", SingleRead, "Customer!"),
            operation("Job", "jobs", List, "[Job!]!"),
        ]
        .into_boxed_slice(),
    );
    let scalar = |field: &str, ty| GraphqlSemanticFieldMetadata {
        field_name: field.to_owned(),
        description: format!("Public {field}."),
        type_ref: GraphqlSemanticTypeRef::named(ty, GraphqlSemanticTypeKind::Scalar, false),
        selectable: true,
        filter_operators: vec![],
        filter_input: None,
        sortable: false,
        groupable: false,
        aggregate_operators: vec![],
        aggregate_value_kind: None,
        relationship: None,
        classification: GraphqlSemanticClassification::Public,
        export: GraphqlSemanticExport::Exportable,
        has_field_policy: false,
    };
    let relation = |field, target: &str, many| {
        let item = GraphqlSemanticTypeRef::named(target, GraphqlSemanticTypeKind::Object, false);
        GraphqlSemanticFieldMetadata {
            type_ref: if many {
                GraphqlSemanticTypeRef::list(false, Some(1), item)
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
                arguments: vec![],
                collection_bound: many.then_some(GraphqlSemanticCollectionBound::server_fixed(1)),
            }),
            ..scalar(field, "String")
        }
    };
    let entity = |name: &str, fields: Vec<_>| GraphqlEntitySemanticMetadata {
        entity_name: name.into(),
        description: format!("Reviewed {name} records."),
        default_classification: GraphqlSemanticClassification::Public,
        fields: fields.into_boxed_slice(),
        generated_input_members: vec![],
        label_fields: vec![],
        record_version: None,
    };
    let semantic = GraphqlSemanticCatalog::compose(
        [
            entity(
                "Customer",
                vec![scalar("id", "ID"), relation("jobs", "Job", true)],
            ),
            entity(
                "Job",
                vec![
                    scalar("id", "ID"),
                    scalar("title", "String"),
                    relation("customer", "Customer", false),
                ],
            ),
        ],
        &GraphqlOperationCatalog::compose([(roots, false, false)]),
    )
    .unwrap();
    let export = GraphqlResolverCatalog::compose(
        &semantic,
        [
            GraphqlGeneratedResolverSource::new("Customer")
                .with_relation_fields(vec!["jobs".into()])
                .with_traversal_roots(None, Some("customer".into())),
            GraphqlGeneratedResolverSource::new("Job")
                .with_relation_fields(vec!["customer".into()])
                .with_traversal_roots(Some("jobs".into()), None),
        ],
        &GraphqlServedObjects::new()
            .with_object("Customer", [GraphqlServedField::new("jobs", "[Job!]!")])
            .with_object("Job", [GraphqlServedField::new("customer", "Customer!")]),
    )
    .unwrap();
    assert!(export.relation("Customer", "jobs").is_some());
    assert!(export.relation("Job", "customer").is_some());
    (semantic, export)
}

struct Principal(AuthPrincipal);

#[async_trait::async_trait]
impl CurrentPrincipalResolver for Principal {
    async fn resolve(
        &self,
        reference: &PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        ResolvedPrincipal::new(
            reference.clone(),
            self.0.clone(),
            time::OffsetDateTime::UNIX_EPOCH,
        )
    }
}

struct Index(Arc<AiCapabilityIndex>);

impl AiCurrentCapabilityIndex for Index {
    fn current_index(&self, _: &AiCapabilityRunBinding) -> Result<Arc<AiCapabilityIndex>, AiError> {
        Ok(self.0.clone())
    }
}

struct Rights;

#[async_trait::async_trait]
impl AiCapabilityAuthorityPolicy for Rights {
    async fn authorize(
        &self,
        principal: &ResolvedPrincipal,
        _: &AiCapabilityIndex,
        _: &AiCapabilityIndexEntry,
        _: &AiCapabilityRunBinding,
    ) -> Result<AiCapabilityAuthorityDecision, AiError> {
        Ok(AiCapabilityAuthorityDecision {
            allowed: principal
                .principal()
                .scopes()
                .iter()
                .any(|scope| scope == READ_SCOPE),
            policy_fingerprint: "fixture-policy-v1".into(),
        })
    }
}

fn principal(name: &str, scopes: Vec<String>) -> AuthPrincipal {
    AuthPrincipal::from(
        AuthUser::new(name, Uuid::new_v4())
            .with_scopes(scopes)
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::UNIX_EPOCH + time::Duration::hours(1)),
                ..AccessTokenMetadata::default()
            }),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pinned_broker_query_returns_remote_job_title_through_the_router() {
    let customers = Schema::build(Customers, EmptyMutation, EmptySubscription).finish();
    let title_calls = Arc::new(AtomicUsize::new(0));
    let denied_lookups = Arc::new(AtomicUsize::new(0));
    let jobs = Schema::build(Jobs, EmptyMutation, EmptySubscription)
        .data(DeniedLookups(denied_lookups.clone()))
        .data(title_calls.clone())
        .finish();
    let customers = subgraph_http::serve(
        customers.sdl_with_options(SDLExportOptions::new().federation()),
        move |request| {
            let schema = customers.clone();
            async move {
                let request: Request = serde_json::from_str(&request.body).unwrap();
                serde_json::to_string(&schema.execute(request).await).unwrap()
            }
        },
    )
    .await;
    let jobs = subgraph_http::serve(
        jobs.sdl_with_options(SDLExportOptions::new().federation()),
        move |request| {
            let schema = jobs.clone();
            async move {
                let scopes = request.header(SCOPE_HEADER).unwrap_or_default().to_owned();
                let request: Request = serde_json::from_str(&request.body).unwrap();
                serde_json::to_string(&schema.execute(request.data(scopes)).await).unwrap()
            }
        },
    )
    .await;

    let router = start_router(customers, jobs).unwrap();
    assert!(
        router.composition_warnings.is_empty(),
        "{:?}",
        router.composition_warnings
    );
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap();
    wait_until_ready(&http, router.address).await;
    let (semantic, export) = semantics();
    let target = GraphqlExecutionTargetId::parse("routed").unwrap();
    let queries = AiGraphqlQueryCapabilityCatalog::compile_with_resolver_catalog(
        "routed",
        target.clone(),
        SDL,
        &semantic,
        AiGraphqlQueryCapabilityLimits::default(),
        AiGraphqlQueryCapabilityOptions::default()
            .with_strict_query_roots(["customer"])
            .unwrap(),
        &GraphqlResolverCatalogBindingV1::new(&export.fingerprint).unwrap(),
        &export.export_json().unwrap(),
    )
    .unwrap();
    let index = Arc::new(
        AiCapabilityIndex::compile(
            target,
            queries.finished_schema_fingerprint(),
            &semantic,
            Some(&queries),
            None,
            None,
            [],
            "fixture-policy-v1",
            AiCapabilityIndexLimits::default(),
        )
        .unwrap(),
    );
    let broker = |principal| {
        AiCapabilityDiscoveryBroker::new(
            Arc::new(Principal(principal)),
            Arc::new(Index(index.clone())),
            Arc::new(Rights),
            Arc::new(FixedClock::new(time::OffsetDateTime::UNIX_EPOCH)),
            time::Duration::seconds(60),
        )
        .unwrap()
    };
    let session = || {
        AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits {
            maximum_describe_bytes: CAP,
            ..AiCapabilityDeliveryLimits::default()
        })
        .unwrap()
    };
    let run = AiCapabilityRunBinding {
        session_id: AiSessionId::new(),
        run_id: AiRunId::new(),
        attempt_id: Uuid::new_v4(),
        lease_generation: 1,
        provider_kind: ProviderKind::OpenAi,
        provider_session_fingerprint: "routed-fixture".into(),
    };
    let allowed = principal("allowed", vec![READ_SCOPE.into()]);
    let restricted = principal("restricted", vec![]);
    let allowed_ref = allowed.reference();
    let restricted_ref = restricted.reference();
    let allowed = broker(allowed);
    let restricted = broker(restricted);
    let session = session();
    let search = json!({"text": "Customer jobs", "maximumResults": 1});
    let discovery = allowed
        .dispatch_discover(&allowed_ref, &run, &session, &search)
        .await
        .unwrap();
    let candidate = &discovery["candidates"][0];
    let description = allowed.dispatch_describe(
        &allowed_ref, &run, &session,
        &json!({"capabilityId": candidate["capabilityId"], "candidateReference": candidate["candidateReference"]}),
    ).await.unwrap();
    let root = queries.capabilities().next().unwrap();
    let signature = root.capability_signature().unwrap();
    let loaded = description.loaded_reference().to_owned();
    let described = description
        .with_operation_signatures(vec![signature.summary()], CAP)
        .unwrap()
        .into_model_result();
    let mut metadata = vec![discovery, described];
    for ty in ["select", "select.jobs"] {
        let page = allowed.dispatch_describe_type(&allowed_ref, &run, &session,
            &json!({"loadedReference": loaded, "operation": "customer", "type": ty, "limit": 8})).await.unwrap().render(&signature).unwrap();
        metadata.push(page);
    }
    assert!(
        metadata[2]["fields"]
            .as_array()
            .unwrap()
            .iter()
            .any(|field| field["targetEntity"] == "Job")
    );
    assert!(
        metadata[3]["fields"]
            .as_array()
            .unwrap()
            .iter()
            .any(|field| field["name"] == "title")
    );
    let mut bytes = 0;
    for reply in &metadata {
        let len = serde_json::to_vec(reply).unwrap().len();
        assert!(len <= CAP as usize);
        bytes += len;
    }
    assert!(bytes <= 4 * 1024);
    let authorized_metadata_bytes = bytes;
    let denied_discovery = restricted
        .dispatch_discover(&restricted_ref, &run, &session, &search)
        .await
        .unwrap();
    assert_eq!(denied_discovery["candidates"], json!([]));
    let denied_metadata_bytes = serde_json::to_vec(&denied_discovery).unwrap().len();
    assert!(denied_metadata_bytes <= CAP as usize);
    bytes += denied_metadata_bytes;
    assert_eq!(metadata.len() + 1, 5);
    eprintln!(
        "routed acceptance: 5 metadata attempts, {bytes} successful JSON bytes (4 authorized: {authorized_metadata_bytes}; 1 denied discovery: {denied_metadata_bytes}), 0 metadata errors, {CAP} bytes per reply"
    );
    let execute =
        json!({"loadedReference": loaded, "operation": "customer", "selections": ["jobs.title"]});
    assert!(
        restricted
            .authorize_broker_execution(&restricted_ref, &run, &session, &execute)
            .await
            .is_err()
    );
    assert_eq!(title_calls.load(Ordering::Relaxed), 0);
    let execution = allowed
        .authorize_broker_execution(&allowed_ref, &run, &session, &execute)
        .await
        .unwrap();
    let mut tools = AiToolCatalog::new();
    tools.register_query_capability_catalog(&queries).unwrap();
    let data = tools
        .compile_query_capability(
            execution.capability_id(),
            execution.capability_fingerprint(),
            execution.plan().clone(),
        )
        .unwrap();
    let request = json!({"query": data.descriptor().document, "variables": data.variables()});
    let send = |scope| {
        http.post(router.url())
            .header(SCOPE_HEADER, scope)
            .json(&request)
            .send()
    };
    let response: Value = send(READ_SCOPE).await.unwrap().json().await.unwrap();
    assert_eq!(
        response,
        json!({"data": {"customer": {"jobs": [{"title": "Remote job title"}]}}})
    );
    assert_eq!(title_calls.load(Ordering::Relaxed), 1);
    // A separate control request forces the remote resolver to enforce the
    // same scope even if a request reaches the router outside the broker.
    let denied: Value = send("").await.unwrap().json().await.unwrap();
    assert!(
        denied["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(
                |error| error["extensions"]["code"] == "DOWNSTREAM_SERVICE_ERROR"
                    && error["extensions"]["service"] == "readings"
            ),
        "{denied}"
    );
    assert_eq!(denied_lookups.load(Ordering::Relaxed), 1);
    assert!(!denied.to_string().contains("Remote job title"));
    assert_eq!(title_calls.load(Ordering::Relaxed), 1);
}
