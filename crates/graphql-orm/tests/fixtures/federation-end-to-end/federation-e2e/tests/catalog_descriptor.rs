#![cfg(feature = "sqlite")]
//! An authenticated router binds every subgraph descriptor to the composed
//! graph at startup. A generated catalogue exported unchanged must pass that
//! binding for managed-version, compare-and-swap, composite-key and keyset
//! entities, and a descriptor that drops one SDL argument must not.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use async_graphql::SDLExportOptions;
use graphql_orm::prelude::*;
use graphql_orm_router::{
    AuthenticatedPrincipal, AuthenticationError, AuthenticationProvider, RouterConfig,
    StaticSubgraph,
};
use graphql_orm_router_protocol::{
    CapabilitySet, Fingerprint, OperationDescriptor, SubgraphDescriptorBuilder,
};

#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(
    backend = "sqlite",
    table = "catalog_managed_records",
    plural = "CatalogManagedRecords",
    keyset = "created_at desc, id asc",
    upsert = "slug",
    aggregate = true
)]
pub struct CatalogManagedRecord {
    #[primary_key]
    #[sortable]
    pub id: String,
    #[unique]
    #[filterable(type = "string")]
    #[subscription_filterable]
    pub slug: String,
    #[filterable(type = "string")]
    pub title: String,
    #[filterable(type = "number")]
    #[sortable]
    pub created_at: i64,
    #[graphql_orm(version = "managed", default = "0")]
    pub row_version: i64,
}

#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(
    backend = "sqlite",
    table = "catalog_cas_records",
    plural = "CatalogCasRecords"
)]
pub struct CatalogCasRecord {
    #[primary_key]
    pub id: String,
    #[filterable(type = "string")]
    #[sortable]
    pub label: String,
    #[graphql_orm(version, default = "0")]
    pub revision: i64,
}

#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(
    backend = "sqlite",
    table = "catalog_composite_records",
    plural = "CatalogCompositeRecords",
    repository_mutations = true,
    keyset = "tenant_id asc, code asc",
    default_sort = "tenant_id ASC, code ASC"
)]
pub struct CatalogCompositeRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    pub tenant_id: String,
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    pub code: String,
    #[filterable(type = "string")]
    pub value: String,
}

schema_roots! {
    backend: "sqlite",
    query_custom_ops: [],
    entities: [CatalogManagedRecord, CatalogCasRecord, CatalogCompositeRecord],
}

const SUBGRAPH: &str = "catalog";

/// The one bearer token the fixture accepts.
const TOKEN: &str = "fixture-token";

/// Authenticates [`TOKEN`] as a caller holding ordinary scopes.
#[derive(Debug)]
struct FixtureToken;

impl AuthenticationProvider for FixtureToken {
    fn authenticate_bearer(
        &self,
        token: &str,
    ) -> Result<AuthenticatedPrincipal, AuthenticationError> {
        if token != TOKEN {
            return Err(AuthenticationError::invalid_credential(
                "unknown fixture token",
            ));
        }
        AuthenticatedPrincipal::new("fixture-caller", ["catalog.read", "catalog.write"], None)
    }
}

async fn federation_sdl() -> String {
    let pool = graphql_orm::sqlx::SqlitePool::connect("sqlite::memory:")
        .await
        .expect("SQLite test pool");
    // The catalogue describes the generated subscriptions, so the subgraph
    // must publish them to the router.
    schema_builder(graphql_orm::db::Database::new(pool))
        .enable_subscription_in_federation()
        .finish()
        .sdl_with_options(SDLExportOptions::new().federation())
}

fn descriptor_json(address: SocketAddr, sdl: &str, operations: Vec<OperationDescriptor>) -> String {
    let mut builder = SubgraphDescriptorBuilder::new(
        "catalog-service",
        SUBGRAPH,
        format!("http://{address}/graphql"),
        format!("http://{address}/sdl"),
        Fingerprint::sha256(sdl),
    )
    .expect("descriptor identity is valid")
    .capabilities(CapabilitySet {
        authorization_metadata: true,
        schema_fingerprints: true,
        ..CapabilitySet::default()
    })
    .require_semantic("authorizationMetadata");
    for operation in operations {
        builder = builder.operation(operation);
    }
    serde_json::to_string(&builder.build().expect("descriptor validates"))
        .expect("descriptor serializes")
}

struct RunningRouter {
    address: SocketAddr,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for RunningRouter {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Serves the subgraph with the generated descriptor, after `edit`, behind an
/// authenticated router, and returns the router once it has bound every
/// descriptor to the composed graph. With `serve`, the router also accepts
/// requests; a running router installs process-global tracing, so at most one
/// test in this binary serves.
async fn start_router(
    edit: impl FnOnce(&mut Vec<OperationDescriptor>),
    serve: bool,
) -> Result<RunningRouter, String> {
    let sdl = federation_sdl().await;
    let mut operations = graphql_orm_operation_catalog()
        .router_protocol_operations()
        .expect("generated catalogue exports protocol operations");
    edit(&mut operations);
    let address = subgraph_http::serve_with_descriptor(
        sdl.clone(),
        |address| descriptor_json(address, &sdl, operations),
        // A refusal must come from the router; this subgraph would answer.
        |_| async { r#"{"data":{}}"#.to_owned() },
    )
    .await;

    let router_address = std::net::TcpListener::bind(("127.0.0.1", 0))
        .and_then(|listener| listener.local_addr())
        .expect("reserve a router port");
    let (ready, ready_receiver) = std::sync::mpsc::channel();
    let (shutdown, shutdown_signal) = tokio::sync::oneshot::channel();
    let thread = std::thread::spawn(move || {
        ntex::rt::System::build()
            .name("catalog-descriptor-router")
            .build(ntex::rt::DefaultRuntime)
            .block_on(async move {
                let config = RouterConfig::new(router_address)
                    .with_authentication_provider(Arc::new(FixtureToken))
                    .with_subgraph(
                        StaticSubgraph::new(
                            SUBGRAPH,
                            format!("http://{address}/graphql"),
                            format!("http://{address}/sdl"),
                        )
                        .with_protocol_url(format!("http://{address}/descriptor")),
                    );
                let prepared = match config.prepare().await {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        let _ = ready.send(Err(error.to_string()));
                        return;
                    }
                };
                let _ = ready.send(Ok(()));
                if !serve {
                    return;
                }
                prepared
                    .run_until_shutdown(async move {
                        let _ = shutdown_signal.await;
                    })
                    .await
                    .expect("the router runs until it is asked to stop");
            });
    });
    let mut router = RunningRouter {
        address: router_address,
        shutdown: Some(shutdown),
        thread: Some(thread),
    };
    let prepared = tokio::task::spawn_blocking(move || {
        ready_receiver
            .recv_timeout(Duration::from_secs(30))
            .expect("the router reports its preparation result")
    })
    .await
    .expect("join the router preparation wait");
    if let Err(error) = prepared {
        // The router thread has already returned.
        router.shutdown = None;
        return Err(error);
    }
    Ok(router)
}

async fn wait_until_ready(client: &reqwest::Client, address: SocketAddr) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(response) = client
            .get(format!("http://{address}/readiness"))
            .send()
            .await
            && response.status().is_success()
        {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the router became ready within the deadline"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn authenticated_router_accepts_the_generated_descriptor_unchanged() {
    start_router(|_| {}, false)
        .await
        .expect("an authenticated router binds the generated descriptor");
}

#[tokio::test(flavor = "multi_thread")]
async fn authenticated_router_refuses_a_descriptor_missing_an_sdl_argument() {
    let error = start_router(
        |operations| {
            let update = operations
                .iter_mut()
                .find(|operation| operation.field_name == "updateCatalogManagedRecord")
                .expect("managed update is described");
            let before = update.arguments.len();
            update
                .arguments
                .retain(|argument| argument.name != "expectedVersion");
            assert_eq!(
                update.arguments.len() + 1,
                before,
                "expectedVersion is described"
            );
        },
        false,
    )
    .await
    .err()
    .expect("a stale descriptor must not bind");
    assert!(
        error.contains("authorization argument metadata is stale"),
        "unexpected refusal: {error}"
    );
}

/// A router may exempt only the planner-owned `_entities` and `_service`
/// fields from authorization binding. The generated descriptor still binds,
/// composite-key placeholder included, when nothing else is exempt.
#[tokio::test]
async fn generated_descriptor_describes_every_root_field_but_the_planner_owned_ones() {
    use async_graphql::parser::{
        parse_schema,
        types::{TypeKind, TypeSystemDefinition},
    };
    use graphql_orm_router_protocol::RootOperationType;
    use std::collections::BTreeSet;

    let sdl = federation_sdl().await;
    assert!(
        sdl.lines()
            .any(|line| { line.contains("@changedWhere(") && line.contains(r#""slug:String""#) })
    );
    let mut expected = BTreeSet::new();
    for definition in parse_schema(&sdl).expect("SDL parses").definitions {
        let TypeSystemDefinition::Type(definition) = definition else {
            continue;
        };
        let root = match definition.node.name.node.as_str() {
            "Query" => RootOperationType::Query,
            "Mutation" => RootOperationType::Mutation,
            "Subscription" => RootOperationType::Subscription,
            _ => continue,
        };
        let TypeKind::Object(object) = definition.node.kind else {
            continue;
        };
        for field in object.fields {
            let name = field.node.name.node.to_string();
            if !matches!(name.as_str(), "_entities" | "_service") {
                expected.insert((root, name));
            }
        }
    }
    let described = graphql_orm_operation_catalog()
        .router_protocol_operations()
        .expect("protocol export")
        .into_iter()
        .map(|operation| (operation.root_type, operation.field_name))
        .collect::<BTreeSet<_>>();
    assert!(expected.contains(&(
        RootOperationType::Mutation,
        "gomCatalogCompositeRecordWritesUnavailable".to_owned()
    )));
    assert_eq!(described, expected);
}

/// The composite-key placeholder is described with a requirement no caller
/// can hold, so the router refuses it before the subgraph sees it.
#[tokio::test(flavor = "multi_thread")]
async fn authenticated_router_refuses_the_composite_key_placeholder() {
    assert!(
        AuthenticatedPrincipal::new(
            "fixture-caller",
            [graphql_orm::graphql::orm::GRAPHQL_UNSATISFIABLE_SCOPE],
            None
        )
        .is_err(),
        "no principal can hold the unsatisfiable scope"
    );
    let router = start_router(|_| {}, true)
        .await
        .expect("an authenticated router binds the generated descriptor");
    let client = reqwest::Client::new();
    wait_until_ready(&client, router.address).await;
    let response: serde_json::Value = client
        .post(format!("http://{}/graphql", router.address))
        .bearer_auth(TOKEN)
        .json(&serde_json::json!({
            "query": "mutation { gomCatalogCompositeRecordWritesUnavailable }"
        }))
        .send()
        .await
        .expect("the router answers")
        .json()
        .await
        .expect("the router answers with JSON");
    assert_eq!(
        response["errors"][0]["extensions"]["code"], "FORBIDDEN",
        "{response}"
    );
    assert_eq!(
        response["errors"][0]["message"], "required scope is missing",
        "{response}"
    );
}

mod scaled_template {
    use graphql_orm::prelude::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "scaled_template_records",
        plural = "ScaledTemplateRecords"
    )]
    pub struct ScaledTemplateRecord {
        #[primary_key]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,
        #[filterable(type = "string")]
        #[sortable]
        pub label: String,
        #[filterable(type = "string")]
        pub status: String,
        #[filterable(type = "number")]
        #[sortable]
        pub priority: i64,
        #[filterable(type = "string")]
        pub category: String,
        #[filterable(type = "string")]
        pub notes: String,
    }

    schema_roots! {
        backend: "sqlite",
        query_custom_ops: [],
        entities: [ScaledTemplateRecord],
    }
}

fn replace_scaled_entity(text: &str, entity_name: &str) -> String {
    let lower_name = format!(
        "{}{}",
        entity_name[..1].to_ascii_lowercase(),
        &entity_name[1..]
    );
    text.replace("ScaledTemplateRecord", entity_name)
        .replace("scaledTemplateRecord", &lower_name)
        .replace("scaled_template_record", &lower_name)
}

fn rewrite_semantic_type_ref(
    type_ref: &GraphqlSemanticTypeRef,
    entity_name: &str,
) -> GraphqlSemanticTypeRef {
    match type_ref {
        GraphqlSemanticTypeRef::Named {
            name,
            kind,
            nullable,
        } => GraphqlSemanticTypeRef::Named {
            name: replace_scaled_entity(name, entity_name),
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
            item: Box::new(rewrite_semantic_type_ref(item, entity_name)),
        },
    }
}

/// Expands a single-entity macro-generated Federation SDL into `entity_count`
/// distinct entities (`ScaledEntity000`..`ScaledEntity{N-1}`), keeping shared
/// scalars/filters/directives and planner-owned root fields once while
/// replicating every entity type, input type, union member, and root field.
fn expand_generated_federation_sdl(template_sdl: &str, entity_count: usize) -> String {
    fn split_top_level_blocks(sdl: &str) -> Vec<String> {
        let mut blocks = Vec::new();
        let mut current = Vec::new();
        let mut brace_depth = 0_usize;
        let mut in_triple_quote = false;
        for line in sdl.lines() {
            if brace_depth == 0 && !in_triple_quote && line.trim().is_empty() {
                if !current.is_empty() {
                    blocks.push(current.join("\n"));
                    current.clear();
                }
                continue;
            }
            if line.matches("\"\"\"").count() % 2 == 1 {
                in_triple_quote = !in_triple_quote;
            }
            if !in_triple_quote {
                let mut in_string = false;
                let mut escaped = false;
                for ch in line.chars() {
                    if in_string {
                        if escaped {
                            escaped = false;
                        } else if ch == '\\' {
                            escaped = true;
                        } else if ch == '"' {
                            in_string = false;
                        }
                        continue;
                    }
                    match ch {
                        '"' => in_string = true,
                        '{' => brace_depth += 1,
                        '}' => brace_depth = brace_depth.saturating_sub(1),
                        _ => {}
                    }
                }
            }
            current.push(line);
        }
        if !current.is_empty() {
            blocks.push(current.join("\n"));
        }
        blocks
    }

    fn split_object_fields(body: &str) -> Vec<String> {
        let mut fields = Vec::new();
        let mut current = Vec::new();
        let mut paren_depth = 0_usize;
        let mut in_triple_quote = false;
        for line in body.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() && paren_depth == 0 && !in_triple_quote {
                continue;
            }
            current.push(line);
            if line.matches("\"\"\"").count() % 2 == 1 {
                in_triple_quote = !in_triple_quote;
            }
            if !in_triple_quote {
                let mut in_string = false;
                let mut escaped = false;
                for ch in line.chars() {
                    if in_string {
                        if escaped {
                            escaped = false;
                        } else if ch == '\\' {
                            escaped = true;
                        } else if ch == '"' {
                            in_string = false;
                        }
                        continue;
                    }
                    match ch {
                        '"' => in_string = true,
                        '(' => paren_depth += 1,
                        ')' => paren_depth = paren_depth.saturating_sub(1),
                        _ => {}
                    }
                }
                // Complete field signature line (not a standalone docstring).
                if paren_depth == 0 && !trimmed.starts_with('"') && trimmed.contains(':') {
                    fields.push(current.join("\n"));
                    current.clear();
                }
            }
        }
        if !current.is_empty() {
            fields.push(current.join("\n"));
        }
        fields
    }

    let entity_names: Vec<String> = (0..entity_count)
        .map(|index| format!("ScaledEntity{index:03}"))
        .collect();
    let mut output = Vec::new();
    for block in split_top_level_blocks(template_sdl) {
        let header = block
            .lines()
            .find(|line| !line.trim().is_empty() && !line.trim().starts_with('"'))
            .unwrap_or("")
            .trim();
        if header.starts_with("union _Entity =") {
            let members = entity_names.join(" | ");
            output.push(block.replace("ScaledTemplateRecord", &members));
            continue;
        }
        if header.starts_with("type Query")
            || header.starts_with("type Mutation")
            || header.starts_with("type Subscription")
        {
            let open = block.find('{').expect("root object opens with brace");
            let close = block.rfind('}').expect("root object closes with brace");
            let prefix = &block[..=open];
            let body = &block[open + 1..close];
            let mut expanded_fields = Vec::new();
            for field in split_object_fields(body) {
                let sig = field
                    .lines()
                    .find(|line| !line.trim().is_empty() && !line.trim().starts_with('"'))
                    .unwrap_or("")
                    .trim();
                let is_planner =
                    sig.starts_with("_entities(") || sig.starts_with("_service:");
                if is_planner || !field.contains("ScaledTemplateRecord") && !field.contains("scaledTemplateRecord") {
                    expanded_fields.push(field);
                } else {
                    for name in &entity_names {
                        expanded_fields.push(replace_scaled_entity(&field, name));
                    }
                }
            }
            output.push(format!("{prefix}\n{}\n}}", expanded_fields.join("\n")));
            continue;
        }
        if block.contains("ScaledTemplateRecord") || block.contains("scaledTemplateRecord") {
            for name in &entity_names {
                output.push(replace_scaled_entity(&block, name));
            }
        } else {
            output.push(block);
        }
    }
    output.join("\n\n")
}

/// Extends the 200-entity compact semantic-extension scale test all the way
/// through authenticated router preparation and supergraph publication against
/// matching generated Federation SDL, concrete authorization argument
/// contracts, and real schema fingerprints at the router's default limits.
#[tokio::test(flavor = "multi_thread")]
async fn authenticated_router_publishes_200_entity_generated_subgraph_at_default_limits() {
    use graphql_orm::graphql::orm::GRAPHQL_SEMANTIC_CATALOG_EXTENSION_NAME;
    use graphql_orm_router_protocol::{
        DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES, DescriptorExtension, ProtocolErrorKind,
        SubgraphDescriptor,
    };

    const ENTITY_COUNT: usize = 200;

    let pool = graphql_orm::sqlx::SqlitePool::connect("sqlite::memory:")
        .await
        .expect("SQLite test pool");
    let template_sdl = scaled_template::schema_builder(graphql_orm::db::Database::new(pool))
        .enable_subscription_in_federation()
        .finish()
        .sdl_with_options(SDLExportOptions::new().federation());
    let scaled_sdl = expand_generated_federation_sdl(&template_sdl, ENTITY_COUNT);
    assert!(
        scaled_sdl.len() < 2 * 1024 * 1024,
        "200-entity generated Federation SDL ({} bytes) must stay below default 2 MiB SDL cap",
        scaled_sdl.len()
    );

    // Replicate macro-generated protocol operations with their concrete
    // argument contracts and authorization requirements.
    let template_protocol_ops = scaled_template::graphql_orm_operation_catalog()
        .router_protocol_operations()
        .expect("template protocol operations export");
    let mut scaled_protocol_ops = Vec::with_capacity(ENTITY_COUNT * template_protocol_ops.len());
    for index in 0..ENTITY_COUNT {
        let entity_name = format!("ScaledEntity{index:03}");
        for op in &template_protocol_ops {
            let mut cloned = op.clone();
            cloned.field_name = replace_scaled_entity(&cloned.field_name, &entity_name);
            for arg in &mut cloned.arguments {
                arg.graphql_type = replace_scaled_entity(&arg.graphql_type, &entity_name);
            }
            scaled_protocol_ops.push(cloned);
        }
    }

    // Replicate macro-generated semantic metadata for all 200 entities.
    let base_semantic = scaled_template::__graphql_orm_try_semantic_catalog()
        .expect("template semantic catalogue");
    let template_entity = base_semantic
        .entities
        .iter()
        .find(|entity| entity.entity_name == "ScaledTemplateRecord")
        .expect("template semantic entity")
        .clone();
    let template_semantic_ops: Vec<_> = base_semantic
        .operations
        .iter()
        .filter(|op| op.generated_entity_name.as_deref() == Some("ScaledTemplateRecord"))
        .cloned()
        .collect();
    let mut entities = Vec::with_capacity(ENTITY_COUNT);
    let mut semantic_ops = Vec::with_capacity(ENTITY_COUNT * template_semantic_ops.len());
    for index in 0..ENTITY_COUNT {
        let entity_name = format!("ScaledEntity{index:03}");
        let mut entity = template_entity.clone();
        entity.entity_name = entity_name.clone();
        entity.description = replace_scaled_entity(&entity.description, &entity_name);
        entity.generated_input_members.clear();
        let mut fields = entity.fields.into_vec();
        for field in &mut fields {
            field.type_ref = rewrite_semantic_type_ref(&field.type_ref, &entity_name);
            if let Some(relationship) = &mut field.relationship {
                relationship.target = replace_scaled_entity(&relationship.target, &entity_name);
                for arg in &mut relationship.arguments {
                    arg.type_ref = rewrite_semantic_type_ref(&arg.type_ref, &entity_name);
                }
            }
        }
        entity.fields = fields.into_boxed_slice();
        entities.push(entity);

        for template_op in &template_semantic_ops {
            let arguments = template_op
                .arguments
                .iter()
                .map(|arg| GraphqlSemanticArgumentDescriptor {
                    graphql_name: arg.graphql_name.clone(),
                    description: replace_scaled_entity(&arg.description, &entity_name),
                    type_ref: rewrite_semantic_type_ref(&arg.type_ref, &entity_name),
                })
                .collect();
            let mut op = GraphqlSemanticOperationDescriptor::generated(
                template_op.kind,
                template_op
                    .generated_category
                    .expect("generated operation category"),
                entity_name.clone(),
                replace_scaled_entity(&template_op.field_name, &entity_name),
                replace_scaled_entity(&template_op.description, &entity_name),
                arguments,
                rewrite_semantic_type_ref(&template_op.result_type, &entity_name),
                template_op.has_authorization_policy,
            )
            .expect("scaled semantic operation validates");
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
            semantic_ops.push(op);
        }
    }

    let scaled_catalog = GraphqlSemanticCatalog::compose_descriptors(entities, semantic_ops)
        .expect("200-entity semantic catalogue composes");
    let inline_bytes = serde_json::to_vec(&scaled_catalog).unwrap().len();
    assert!(
        inline_bytes > DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES,
        "200-entity inline semantic JSON ({inline_bytes} bytes) must exceed 1 MiB"
    );

    let extension = scaled_catalog
        .router_protocol_extension()
        .expect("200-entity compact semantic extension fits within default 1 MiB cap");
    let extension_bytes = serde_json::to_vec(&extension.payload).unwrap().len();
    assert!(
        extension_bytes < DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES,
        "200-entity compact semantic extension ({extension_bytes} bytes) must stay below 1 MiB"
    );

    let sdl_for_descriptor = scaled_sdl.clone();
    let ops_for_descriptor = scaled_protocol_ops.clone();
    let ext_for_descriptor = extension.clone();
    let build_descriptor_json = move |address: SocketAddr| {
        let mut builder = SubgraphDescriptorBuilder::new(
            "scaled-catalog-service",
            SUBGRAPH,
            format!("http://{address}/graphql"),
            format!("http://{address}/sdl"),
            Fingerprint::sha256(&sdl_for_descriptor),
        )
        .expect("descriptor identity validates")
        .capabilities(CapabilitySet {
            authorization_metadata: true,
            subscriptions: true,
            schema_fingerprints: true,
        })
        .require_semantic("authorizationMetadata")
        .extension(ext_for_descriptor);
        for operation in ops_for_descriptor {
            builder = builder.operation(operation);
        }
        let descriptor = builder
            .build()
            .expect("200-entity SubgraphDescriptor validates under default 1 MiB extension cap");
        let encoded = serde_json::to_string(&descriptor).expect("descriptor serializes");
        assert!(
            encoded.len() < 2 * 1024 * 1024,
            "200-entity complete SubgraphDescriptor ({} bytes) must stay below default 2 MiB cap",
            encoded.len()
        );
        // Verify semantic extension round-trip preserves canonical fingerprint.
        let decoded = SubgraphDescriptor::from_json_compatible(&encoded)
            .expect("200-entity descriptor decodes under default cap");
        let payload = decoded
            .extensions
            .iter()
            .find(|ext| ext.name == GRAPHQL_SEMANTIC_CATALOG_EXTENSION_NAME)
            .expect("semantic extension survives")
            .payload
            .clone();
        let transported = GraphqlSemanticCatalog::from_extension_payload(payload)
            .expect("compact semantic extension decodes");
        assert_eq!(transported.entities.len(), ENTITY_COUNT);
        assert_eq!(transported.fingerprint, scaled_catalog.fingerprint);
        encoded
    };

    let address = subgraph_http::serve_with_descriptor(
        scaled_sdl,
        build_descriptor_json,
        |_| async { r#"{"data":{}}"#.to_owned() },
    )
    .await;

    // Publish the 200-entity subgraph through an authenticated router at
    // DEFAULT limits (2 MiB SDL, 2 MiB descriptor, 1 MiB extension) so
    // Federation composition and AuthorizationCatalog argument-contract
    // binding both execute against the real 200-entity SDL and descriptor.
    let router_address = std::net::TcpListener::bind(("127.0.0.1", 0))
        .and_then(|listener| listener.local_addr())
        .expect("reserve a router port");
    let (ready, ready_receiver) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        ntex::rt::System::build()
            .name("scaled-200-entity-router")
            .build(ntex::rt::DefaultRuntime)
            .block_on(async move {
                let config = RouterConfig::new(router_address)
                    .with_authentication_provider(Arc::new(FixtureToken))
                    .with_subgraph(
                        StaticSubgraph::new(
                            SUBGRAPH,
                            format!("http://{address}/graphql"),
                            format!("http://{address}/sdl"),
                        )
                        .with_protocol_url(format!("http://{address}/descriptor")),
                    );
                let result = config.prepare().await.map(|_| ()).map_err(|e| e.to_string());
                let _ = ready.send(result);
            });
    });
    let prepared = tokio::task::spawn_blocking(move || {
        ready_receiver
            .recv_timeout(Duration::from_secs(60))
            .expect("scaled router reports preparation result")
    })
    .await
    .expect("join scaled router preparation wait");
    thread.join().expect("scaled router thread exits cleanly");
    prepared.expect(
        "authenticated router at default limits must compose and publish the 200-entity subgraph",
    );

    // The default 1 MiB cap still refuses genuinely oversized extension payloads.
    let oversized = serde_json::json!({
        "blob": "z".repeat(DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES)
    });
    let error = DescriptorExtension::new(GRAPHQL_SEMANTIC_CATALOG_EXTENSION_NAME, 3, oversized)
        .expect_err("oversized extension payload must still be refused");
    assert_eq!(error.kind(), ProtocolErrorKind::InvalidDescriptor);
}
