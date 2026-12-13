//! Operation assurance on runtime GraphQL roots.
//!
//! Runtime create/update/delete/link mutations, host mutation fields and
//! runtime query roots enforce the installed `AssuranceEnforcement` with their
//! own root coordinate before any write. A registry miss applies the configured
//! interactive mutation default, and strict classification refuses to finish a
//! composition whose mutation roots are not all registered.
//!
//! A request pre-pass evaluates the same check for every executed root before
//! request preparation, so a refused root reaches neither the database nor
//! the host read authority.
#![cfg(all(
    feature = "runtime-graphql",
    feature = "sqlite",
    not(any(feature = "postgres", feature = "_mssql"))
))]

use futures::future::BoxFuture;
use graphql_orm::async_graphql::{
    self, ErrorExtensions, Request, Variables,
    dynamic::{FieldFuture, FieldValue, Schema, TypeRef},
};
use graphql_orm::futures::StreamExt;
use graphql_orm::graphql::assurance::*;
use graphql_orm::graphql::runtime::*;
use graphql_orm::{graphql::orm::*, prelude::*};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;

type Backend = SqliteBackend;

const POLICY: &str = "interactive.recent-auth";

fn cid(s: &str) -> CollectionId {
    CollectionId::new(s).unwrap()
}
fn fid(s: &str) -> FieldId {
    FieldId::new(s).unwrap()
}
fn field(id: &str, name: &str, kind: RuntimeValueKind) -> RuntimeField {
    RuntimeField {
        description: None,
        classification: None,
        export: None,
        id: fid(id),
        api_name: name.into(),
        physical_column: name.to_lowercase(),
        value_kind: kind,
        nullable: false,
        unique: false,
        filterable: true,
        sortable: true,
        generated: false,
        default: None,
        format: None,
        auto_timestamp: None,
        auto_actor: None,
    }
}
fn collection(id: &str, name: &str, plural: &str) -> RuntimeCollection {
    RuntimeCollection {
        node_identity: None,
        live_subscriptions: None,
        description: None,
        classification: None,
        id: cid(id),
        api_type_name: name.into(),
        api_plural_name: plural.into(),
        physical_table: format!("ra_{id}"),
        primary_key: vec![fid(&format!("{id}.id"))],
        append_only: false,
        retention_purge: false,
        fields: vec![
            field(&format!("{id}.id"), "id", RuntimeValueKind::Integer),
            field(&format!("{id}.label"), "label", RuntimeValueKind::String),
        ],
        relations: vec![],
        indexes: vec![],
        composite_unique: vec![],
        default_order: vec![],
        label_fields: Vec::new(),
        search: None,
    }
}
/// Posts link to tags through `ra_post_tags`, so the module has every runtime
/// mutation root: `createPost`, `updatePost`, `deletePost` and `updatePostTagsLinks`.
/// Comments cascade from their post, and events carry a local `node` identity
/// and an `eventChanged` live subscription.
fn definition() -> RuntimeSchema {
    let mut post = collection("post", "Post", "Posts");
    let tag = collection("tag", "Tag", "Tags");
    let mut comment = collection("comment", "Comment", "Comments");
    comment
        .fields
        .push(field("comment.post", "postId", RuntimeValueKind::Integer));
    comment.relations.push(RuntimeRelation {
        description: None,
        classification: None,
        export: None,
        id: RelationId::new("post").unwrap(),
        api_name: "post".into(),
        target: cid("post"),
        key_pairs: vec![RelationKeyPair {
            source: fid("comment.post"),
            target: fid("post.id"),
        }],
        cardinality: RelationCardinality::One,
        enforce_foreign_key: true,
        on_delete: Some(DeletePolicy::Cascade),
        join: None,
    });
    let mut event = collection("event", "Event", "Events");
    let mut version = field("event.rowVersion", "rowVersion", RuntimeValueKind::Integer);
    version.default = Some(RuntimeDefault::Literal("1".into()));
    event.fields = vec![
        field("event.id", "id", RuntimeValueKind::String),
        field("event.label", "label", RuntimeValueKind::String),
        field("event.post", "postId", RuntimeValueKind::Integer),
        version,
    ];
    let mut event_post = comment.relations[0].clone();
    event_post.id = RelationId::new("event.post").unwrap();
    event_post.key_pairs[0].source = fid("event.post");
    event_post.enforce_foreign_key = false;
    event_post.on_delete = None;
    event.relations.push(event_post);
    event.node_identity = Some(RuntimeNodeIdentity {
        version_field: fid("event.rowVersion"),
    });
    event.live_subscriptions = Some(RuntimeLiveSubscriptions {
        subscription_key_limit: 2,
        deleted_images: false,
    });
    post.relations.push(RuntimeRelation {
        description: None,
        classification: None,
        export: None,
        id: RelationId::new("tags").unwrap(),
        api_name: "tags".into(),
        target: cid("tag"),
        key_pairs: vec![],
        cardinality: RelationCardinality::Many,
        enforce_foreign_key: false,
        on_delete: None,
        join: Some(RuntimeJoinTable {
            physical_table: "ra_post_tags".into(),
            source: vec![RuntimeJoinColumn {
                field: fid("post.id"),
                column: "post_id".into(),
            }],
            target: vec![RuntimeJoinColumn {
                field: fid("tag.id"),
                column: "tag_id".into(),
            }],
        }),
    });
    RuntimeSchema {
        repository_only: false,
        format_version: RUNTIME_SCHEMA_FORMAT_VERSION,
        collections: vec![post, tag, comment, event],
    }
}

/// Grants every field; counts every write authorization it is asked for.
#[derive(Clone)]
struct Writes {
    schema: Arc<ValidatedRuntimeSchema>,
    intents: Arc<AtomicUsize>,
}
impl RuntimeWriteAuthority<Backend> for Writes {
    fn authorize_intent<'a>(
        &'a self,
        check: RuntimeWriteIntent<'a>,
        _: &'a mut MutationContext<'_, Backend>,
    ) -> BoxFuture<'a, Result<RuntimeWriteGrant, RuntimeMutationError>> {
        Box::pin(async move {
            self.intents.fetch_add(1, Ordering::SeqCst);
            let handle = check.collection();
            let fields = self
                .schema
                .schema()
                .collections
                .iter()
                .find(|c| c.id == *handle.id())
                .unwrap()
                .fields
                .iter()
                .map(|f| self.schema.resolve_field(handle, &f.id).unwrap())
                .collect::<Vec<_>>();
            RuntimeWriteGrant::new(
                self.schema.resolve_projection(handle, &fields).unwrap(),
                None,
            )
        })
    }
    fn authorize_preimage<'a>(
        &'a self,
        _: RuntimePreimageCheck<'a>,
        _: &'a mut MutationContext<'_, Backend>,
    ) -> BoxFuture<'a, Result<(), RuntimeMutationError>> {
        Box::pin(async { Ok(()) })
    }
    fn authorize_result<'a>(
        &'a self,
        check: RuntimeResultCheck<'a>,
        _: &'a mut MutationContext<'_, Backend>,
    ) -> BoxFuture<'a, Result<RuntimeReturnGrant, RuntimeMutationError>> {
        Box::pin(async move { Ok(RuntimeReturnGrant::new(check.intent.returning().cloned())) })
    }
    fn link_target_visibility<'a>(
        &'a self,
        _: RuntimeLinkVisibilityCheck<'a>,
        _: &'a mut MutationContext<'_, Backend>,
    ) -> BoxFuture<'a, Result<Option<RuntimePredicate>, RuntimeMutationError>> {
        Box::pin(async { Ok(None) })
    }
    fn authorize_links<'a>(
        &'a self,
        _: RuntimeLinkCheck<'a>,
        _: &'a mut MutationContext<'_, Backend>,
    ) -> BoxFuture<'a, Result<(), RuntimeMutationError>> {
        Box::pin(async { Ok(()) })
    }
}

/// Grants every read; records the collection of every host read check.
struct Reads(Arc<Mutex<Vec<String>>>);
impl RuntimeReadAuthority for Reads {
    fn authorize_mutation_result<'a>(
        &'a self,
        _check: RuntimeMutationOutputCheck<'a>,
    ) -> BoxFuture<'a, Result<(), RuntimeGraphqlError>> {
        self.0.lock().unwrap().push("mutation result".into());
        Box::pin(async { Ok(()) })
    }
    fn authorize<'a>(
        &'a self,
        check: RuntimeReadCheck<'a>,
    ) -> BoxFuture<'a, Result<RuntimeReadGrant, RuntimeGraphqlError>> {
        self.0
            .lock()
            .unwrap()
            .push(check.collection.id().to_string());
        Box::pin(async { Ok(RuntimeReadGrant::new(None)) })
    }
}

/// Records every evaluated policy. Until `satisfied` is set it denies with
/// `STEP_UP_REQUIRED`; afterwards the caller has completed step-up.
#[derive(Clone, Debug, Default)]
struct StepUp {
    policies: Arc<Mutex<Vec<String>>>,
    satisfied: Arc<AtomicBool>,
}
impl AssuranceRequirementEvaluator for StepUp {
    fn enforce(
        &self,
        _check: &graphql_orm::graphql::assurance::AssuranceCheck<'_>,
        actor_class: AssuranceActorClass,
        policy_id: &str,
    ) -> async_graphql::Result<()> {
        assert_eq!(actor_class, AssuranceActorClass::Interactive);
        self.policies.lock().unwrap().push(policy_id.to_owned());
        if self.satisfied.load(Ordering::SeqCst) {
            return Ok(());
        }
        Err(
            async_graphql::Error::new("additional authentication is required")
                .extend_with(|_, extensions| extensions.set("code", "STEP_UP_REQUIRED")),
        )
    }
}

/// Counts live registrations; delivers nothing.
struct LiveSource {
    tx: tokio::sync::broadcast::Sender<RuntimeLiveEvent>,
    opened: AtomicUsize,
}
impl RuntimeLiveSource for LiveSource {
    fn subscribe(
        &self,
        _: &SchemaFingerprint,
        _: &CollectionId,
    ) -> Result<tokio::sync::broadcast::Receiver<RuntimeLiveEvent>, RuntimeGraphqlError> {
        self.opened.fetch_add(1, Ordering::SeqCst);
        Ok(self.tx.subscribe())
    }
}

struct Fixture {
    path: std::path::PathBuf,
    db: Database<Backend>,
    environment: Arc<RuntimeMutationEnvironment>,
    intents: Arc<AtomicUsize>,
    host_calls: Arc<AtomicUsize>,
    live: Arc<LiveSource>,
    /// Collections the host read authority was asked about.
    reads: Arc<Mutex<Vec<String>>>,
    /// Database connections handed out by the pool, one per statement or
    /// transaction.
    acquisitions: Arc<AtomicUsize>,
}
impl Fixture {
    async fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "graphql-orm-runtime-assurance-{}.sqlite",
            graphql_orm::uuid::Uuid::new_v4().simple()
        ));
        let url = format!("sqlite://{}?mode=rwc", path.display());
        let acquisitions = Arc::new(AtomicUsize::new(0));
        // A new connection runs `after_connect` and an idle one `before_acquire`,
        // so together they count every connection the pool hands out.
        let (opened, reused) = (acquisitions.clone(), acquisitions.clone());
        let pool = graphql_orm::sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(2)
            .after_connect(move |_, _| {
                opened.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(()) })
            })
            .before_acquire(move |_, _| {
                reused.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(true) })
            })
            .connect(&url)
            .await
            .unwrap();
        let db = Database::<Backend>::new(pool);
        let schema = Arc::new(definition().validate().unwrap());
        let target = schema
            .physical_schema::<Backend>(Default::default())
            .unwrap();
        let ownership = ManagedTableSet::new(schema.owned_table_names()).unwrap();
        let plan = db
            .schema()
            .plan_owned_migration(
                "init",
                "runtime assurance",
                &target,
                &ownership,
                PlanOptions::strict(),
            )
            .await
            .unwrap();
        db.schema()
            .apply_owned_migration(&plan, ApplyOptions::default())
            .await
            .unwrap();
        let environment = Arc::new(
            db.schema()
                .runtime_mutation_environment(schema, &target, &ownership)
                .await
                .unwrap(),
        );
        for sql in [
            "INSERT INTO ra_post (id, label) VALUES (1, 'first')",
            "INSERT INTO ra_tag (id, label) VALUES (10, 'red')",
            "INSERT INTO ra_comment (id, label, postid) VALUES (100, 'note', 1)",
            "INSERT INTO ra_event (id, label, postid) VALUES ('e1', 'opened', 1)",
        ] {
            Backend::fetch_rows(db.pool(), sql, &[]).await.unwrap();
        }
        Self {
            path,
            db,
            environment,
            intents: Default::default(),
            host_calls: Default::default(),
            live: Arc::new(LiveSource {
                tx: tokio::sync::broadcast::channel(4).0,
                opened: AtomicUsize::new(0),
            }),
            reads: Default::default(),
            acquisitions,
        }
    }
    fn schema(&self) -> &Arc<ValidatedRuntimeSchema> {
        self.environment.schema()
    }
    fn module(&self) -> RuntimeGraphqlModule {
        RuntimeGraphqlModule::compile(
            self.schema().clone(),
            RuntimeGraphqlOptions::default()
                .with_cursor_profile(RuntimeCursorProfile::Unprotected)
                .with_relation_filters()
                .with_live_source(self.live.clone(), RuntimeLiveProfile::NativeRls)
                .with_mutations({
                    let mut options = RuntimeGraphqlMutationOptions::default();
                    options.dependent_changes = Some(RuntimeDependentLimits::default());
                    options.links_in_writes = true;
                    options
                }),
        )
        .unwrap()
    }
    fn request(&self, query: &str) -> Request {
        let schema = self.schema();
        Request::new(query)
            .variables(Variables::from_json(
                json!({"schema": schema.fingerprint().to_string()}),
            ))
            .data(
                RuntimeGraphqlRequest::<Backend>::new(
                    schema.fingerprint(),
                    Arc::new(Reads(self.reads.clone())),
                    None,
                    Default::default(),
                )
                .with_mutation_environment(self.environment.clone())
                .with_write_authority(Arc::new(Writes {
                    schema: schema.clone(),
                    intents: self.intents.clone(),
                })),
            )
    }
    fn host_field(&self) -> RuntimeHostField {
        let calls = self.host_calls.clone();
        RuntimeHostField::new(
            "hostAction",
            TypeRef::named_nn(TypeRef::BOOLEAN),
            move |_| {
                let calls = calls.clone();
                FieldFuture::new(async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(Some(FieldValue::value(true)))
                })
            },
        )
    }
    fn composer(&self) -> RuntimeGraphqlComposer<Backend> {
        RuntimeGraphqlComposer::new(self.db.clone(), "Query", Default::default())
            .unwrap()
            .mutation_root("Mutation")
            .unwrap()
            .install(self.module())
            .unwrap()
            .mutation_field(self.host_field())
            .unwrap()
    }
    async fn run(&self, api: &Schema, query: &str) -> Value {
        serde_json::to_value(api.execute(self.request(query)).await).unwrap()
    }
    /// Runs a request and returns its response, the collections the host read
    /// authority checked and the database connections it acquired.
    async fn observe(&self, api: &Schema, query: &str) -> (Value, Vec<String>, usize) {
        self.reads.lock().unwrap().clear();
        let before = self.acquisitions.load(Ordering::SeqCst);
        let response = self.run(api, query).await;
        let reads = std::mem::take(&mut *self.reads.lock().unwrap());
        let acquired = self.acquisitions.load(Ordering::SeqCst) - before;
        (response, reads, acquired)
    }
    async fn count(&self, table: &str) -> i64 {
        let rows = Backend::fetch_rows(
            self.db.pool(),
            &format!("SELECT COUNT(*) AS n FROM {table}"),
            &[],
        )
        .await
        .unwrap();
        Backend::try_get_i64(&rows[0], "n").unwrap()
    }
    async fn label(&self) -> Option<String> {
        let rows = Backend::fetch_rows(
            self.db.pool(),
            "SELECT label FROM ra_post WHERE id = 1",
            &[],
        )
        .await
        .unwrap();
        rows.first()
            .map(|row| Backend::try_get_string(row, "label").unwrap())
    }
    async fn finish(self) {
        self.db.pool().close().await;
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", self.path.display()));
        }
    }
}

const MUTATIONS: &[(&str, &str)] = &[
    (
        "createPost",
        r#"mutation($schema: String!) { createPost(expectedSchema: $schema, input: {id: "2", label: "new"}) { record { id } } }"#,
    ),
    (
        "updatePost",
        r#"mutation($schema: String!) { updatePost(expectedSchema: $schema, key: {id: "1"}, input: {label: "changed"}) { record { id } } }"#,
    ),
    (
        "deletePost",
        r#"mutation($schema: String!) { deletePost(expectedSchema: $schema, key: {id: "1"}) { record { id } } }"#,
    ),
    (
        "updatePostTagsLinks",
        r#"mutation($schema: String!) { updatePostTagsLinks(expectedSchema: $schema, key: {id: "1"}, add: [{id: "10"}]) { record { id } } }"#,
    ),
    ("hostAction", "mutation { hostAction }"),
];

fn step_up_code(response: &Value) -> Option<&str> {
    response["errors"][0]["extensions"]["code"].as_str()
}

async fn assert_nothing_written(f: &Fixture, response: &Value, root: &str) {
    assert_eq!(
        step_up_code(response),
        Some("STEP_UP_REQUIRED"),
        "{root}: {response}"
    );
    assert_eq!(
        f.intents.load(Ordering::SeqCst),
        0,
        "{root} reached write authority"
    );
    assert_eq!(
        f.host_calls.load(Ordering::SeqCst),
        0,
        "{root} ran the host resolver"
    );
    assert_eq!(f.count("ra_post").await, 1, "{root} changed rows");
    assert_eq!(f.count("ra_post_tags").await, 0, "{root} changed links");
    assert_eq!(f.count("ra_comment").await, 1, "{root} changed dependents");
    assert_eq!(
        f.label().await.as_deref(),
        Some("first"),
        "{root} changed a row"
    );
}

/// A default interactive mutation policy covers runtime mutation roots even
/// when the registry was seeded only from its (here empty) static catalogue.
#[tokio::test]
async fn unregistered_runtime_mutations_apply_the_default_policy_before_any_write() {
    let f = Fixture::new().await;
    let evaluator = StepUp::default();
    let registry = OperationAssuranceRegistry::builder(
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        AssuranceSchemaConfig::legacy()
            .with_default_interactive_mutation_policy(POLICY)
            .unwrap(),
    )
    .build()
    .unwrap();
    let api = f
        .composer()
        .data(AssuranceEnforcement::new(
            Arc::new(registry),
            Arc::new(evaluator.clone()),
        ))
        .finish()
        .unwrap();
    for (root, query) in MUTATIONS {
        let response = f.run(&api, query).await;
        assert_nothing_written(&f, &response, root).await;
    }
    // The request pre-pass and the resolver each evaluate every root.
    assert_eq!(
        evaluator.policies.lock().unwrap().len(),
        MUTATIONS.len() * 2
    );
    assert!(
        evaluator
            .policies
            .lock()
            .unwrap()
            .iter()
            .all(|p| p == POLICY)
    );
    f.finish().await;
}

#[tokio::test]
async fn registered_runtime_roots_enforce_their_own_coordinates() {
    let f = Fixture::new().await;
    let evaluator = StepUp::default();
    let composer = f.composer();
    let mut builder = OperationAssuranceRegistryBuilder::new(
        AssuranceSchemaConfig::legacy()
            .with_default_interactive_mutation_policy(POLICY)
            .unwrap()
            .with_strict_mutation_classification(true),
    );
    composer
        .register_assurance_operations(&mut builder)
        .unwrap();
    builder
        .require(GraphqlOperationKind::Query, "posts", "read.recent-auth")
        .unwrap()
        .exempt(
            GraphqlOperationKind::Mutation,
            "hostAction",
            "host action is idempotent and harmless",
        )
        .unwrap();
    let registry = builder.build().unwrap();
    registry.audit().assert_complete();
    let manifest = registry.manifest();
    for (root, _) in MUTATIONS {
        let entry = manifest
            .operations
            .iter()
            .find(|entry| entry.field_name == *root)
            .unwrap_or_else(|| panic!("{root} is not registered"));
        assert_eq!(entry.operation_kind, GraphqlOperationKind::Mutation);
        let origin = if *root == "hostAction" {
            OperationAssuranceOrigin::Custom
        } else {
            OperationAssuranceOrigin::Runtime
        };
        assert_eq!(entry.origin, origin, "{root}");
    }
    assert!(
        manifest
            .operations
            .iter()
            .any(|entry| entry.field_coordinate == "Query.tags")
    );

    let api = composer
        .data(AssuranceEnforcement::new(
            Arc::new(registry),
            Arc::new(evaluator.clone()),
        ))
        .finish()
        .unwrap();
    for (root, query) in &MUTATIONS[..4] {
        let response = f.run(&api, query).await;
        assert_nothing_written(&f, &response, root).await;
    }
    // An explicit exemption runs; a required runtime query root is refused.
    let exempt = f.run(&api, "mutation { hostAction }").await;
    assert!(exempt.get("errors").is_none(), "{exempt}");
    assert_eq!(f.host_calls.load(Ordering::SeqCst), 1);
    let read = f.run(&api, "{ posts { edges { node { id } } } }").await;
    assert_eq!(step_up_code(&read), Some("STEP_UP_REQUIRED"), "{read}");
    assert_eq!(read["data"], Value::Null, "{read}");
    // An unclassified runtime query root keeps its legacy behaviour.
    let tags = f.run(&api, "{ tags { edges { node { label } } } }").await;
    assert!(tags.get("errors").is_none(), "{tags}");
    assert_eq!(
        evaluator.policies.lock().unwrap().as_slice(),
        [
            POLICY,
            POLICY,
            POLICY,
            POLICY,
            POLICY,
            POLICY,
            POLICY,
            POLICY,
            "read.recent-auth",
            "read.recent-auth"
        ]
    );
    f.finish().await;
}

#[tokio::test]
async fn strict_classification_refuses_unregistered_runtime_mutation_roots() {
    let f = Fixture::new().await;
    let strict = AssuranceSchemaConfig::legacy()
        .with_default_interactive_mutation_policy(POLICY)
        .unwrap()
        .with_strict_mutation_classification(true);
    // A strict registry that never saw the runtime roots cannot finish.
    let registry = OperationAssuranceRegistryBuilder::new(strict.clone())
        .build()
        .unwrap();
    let unregistered = f
        .composer()
        .data(AssuranceEnforcement::new(
            Arc::new(registry.clone()),
            Arc::new(StepUp::default()),
        ))
        .finish()
        .unwrap_err();
    assert_eq!(unregistered.code(), "assurance_unclassified");
    let missing = registry
        .ensure_mutation_roots_registered(MUTATIONS.iter().map(|(root, _)| *root))
        .unwrap_err();
    let AssuranceRegistryError::UnregisteredMutations(missing) = missing else {
        panic!("unexpected error");
    };
    assert_eq!(missing.len(), MUTATIONS.len());
    assert!(
        missing
            .iter()
            .any(|coordinate| coordinate.to_string() == "Mutation.updatePostTagsLinks")
    );

    // A registered host field needs an explicit exemption: the default only
    // covers interactive roots, so a service host field stays unclassified.
    let composer = f.composer();
    let mut builder = OperationAssuranceRegistryBuilder::new(strict);
    composer
        .register_assurance_operations(&mut builder)
        .unwrap();
    builder
        .set_actor_class(
            GraphqlOperationKind::Mutation,
            "hostAction",
            AssuranceActorClass::Service,
        )
        .unwrap();
    assert!(matches!(
        builder.clone().build(),
        Err(AssuranceRegistryError::IncompleteMutations(_))
    ));
    builder
        .exempt(
            GraphqlOperationKind::Mutation,
            "hostAction",
            "service host action",
        )
        .unwrap();
    let registry = builder.build().unwrap();
    composer
        .data(AssuranceEnforcement::new(
            Arc::new(registry),
            Arc::new(StepUp::default()),
        ))
        .finish()
        .unwrap();
    f.finish().await;
}

/// Runtime mutation roots are refused until step-up is met, then run: create
/// with opt-in links, update, link changes, a cascading delete and a host field.
#[tokio::test]
async fn runtime_mutations_run_once_assurance_is_satisfied() {
    let f = Fixture::new().await;
    let evaluator = StepUp::default();
    let composer = f.composer();
    let mut builder = OperationAssuranceRegistryBuilder::new(
        AssuranceSchemaConfig::legacy()
            .with_default_interactive_mutation_policy(POLICY)
            .unwrap()
            .with_strict_mutation_classification(true),
    );
    composer
        .register_assurance_operations(&mut builder)
        .unwrap();
    let api = composer
        .data(AssuranceEnforcement::new(
            Arc::new(builder.build().unwrap()),
            Arc::new(evaluator.clone()),
        ))
        .finish()
        .unwrap();
    let steps = [
        (
            "createPost",
            r#"mutation($schema: String!) { createPost(expectedSchema: $schema, input: {id: "2", label: "new"}, links: {tags: {add: [{id: "10"}]}}) { record { id } } }"#,
        ),
        MUTATIONS[1],
        MUTATIONS[3],
        MUTATIONS[2],
        MUTATIONS[4],
    ];
    for (root, query) in steps {
        let response = f.run(&api, query).await;
        assert_nothing_written(&f, &response, root).await;
    }

    evaluator.satisfied.store(true, Ordering::SeqCst);
    for (root, query) in steps {
        let response = f.run(&api, query).await;
        assert!(response.get("errors").is_none(), "{root}: {response}");
        // Each admitted root has its own effect, in order.
        let (posts, links, comments) = match root {
            "createPost" => (2, 1, 1),
            "updatePost" => {
                assert_eq!(f.label().await.as_deref(), Some("changed"));
                (2, 1, 1)
            }
            "updatePostTagsLinks" => (2, 2, 1),
            "deletePost" => (1, 1, 0),
            _ => (1, 1, 0),
        };
        assert_eq!(f.count("ra_post").await, posts, "{root}");
        assert_eq!(f.count("ra_post_tags").await, links, "{root}");
        assert_eq!(f.count("ra_comment").await, comments, "{root}");
    }
    // Post 2 was created with its tag link; post 1, its link and its cascaded
    // comment are gone; the host field ran.
    assert_eq!(f.count("ra_post").await, 1);
    assert_eq!(f.label().await, None);
    assert_eq!(f.count("ra_post_tags").await, 1);
    assert_eq!(f.count("ra_comment").await, 0);
    assert_eq!(f.host_calls.load(Ordering::SeqCst), 1);
    assert!(f.intents.load(Ordering::SeqCst) > 0);
    // Refused and admitted, each in the pre-pass and in the resolver.
    assert_eq!(evaluator.policies.lock().unwrap().len(), steps.len() * 4);
    f.finish().await;
}

/// `node` and the `eventChanged` live subscription enforce their own
/// coordinates: no lookup result and no live registration before step-up.
#[tokio::test]
async fn node_and_live_subscription_roots_enforce_their_coordinates() {
    let f = Fixture::new().await;
    let evaluator = StepUp::default();
    let composer = f.composer();
    let mut builder = OperationAssuranceRegistryBuilder::new(AssuranceSchemaConfig::legacy());
    composer
        .register_assurance_operations(&mut builder)
        .unwrap();
    builder
        .require(GraphqlOperationKind::Query, "node", "read.recent-auth")
        .unwrap()
        .require(
            GraphqlOperationKind::Subscription,
            "eventChanged",
            "live.recent-auth",
        )
        .unwrap();
    let api = composer
        .data(AssuranceEnforcement::new(
            Arc::new(builder.build().unwrap()),
            Arc::new(evaluator.clone()),
        ))
        .finish()
        .unwrap();
    let id = graphql_orm::graphql::federation::encode_node_id("Event", vec!["e1".into()]);
    let node = format!(
        "{{ node(NodeId: {}) {{ NodeId ... on Event {{ label }} }} }}",
        serde_json::to_string(&id.0).unwrap()
    );
    const LIVE: &str = r#"subscription { eventChanged(keys: ["e1"]) { id } }"#;

    let refused = f.run(&api, &node).await;
    assert_eq!(
        step_up_code(&refused),
        Some("STEP_UP_REQUIRED"),
        "{refused}"
    );
    assert_eq!(refused["data"]["node"], Value::Null, "{refused}");
    let mut stream = api.execute_stream(f.request(LIVE)).boxed();
    let first = tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("a refused subscription answers at once")
        .expect("one error frame");
    assert_eq!(first.errors.len(), 1, "{first:?}");
    assert_eq!(
        first.errors[0].message,
        "additional authentication is required"
    );
    drop(stream);
    assert_eq!(f.live.opened.load(Ordering::SeqCst), 0);

    evaluator.satisfied.store(true, Ordering::SeqCst);
    let admitted = f.run(&api, &node).await;
    assert!(admitted.get("errors").is_none(), "{admitted}");
    assert_eq!(admitted["data"]["node"]["label"], "opened");
    let mut stream = api.execute_stream(f.request(LIVE)).boxed();
    // An admitted registration subscribes and waits for events.
    tokio::time::timeout(Duration::from_secs(5), async {
        let wait_opened = async {
            while f.live.opened.load(Ordering::SeqCst) < 1 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            item = stream.next() => panic!("unexpected frame: {item:?}"),
            () = wait_opened => {}
        }
    })
    .await
    .expect("admitted subscription should open live source");
    let pending = tokio::time::timeout(Duration::from_millis(100), stream.next()).await;
    assert!(pending.is_err(), "unexpected frame: {pending:?}");
    assert_eq!(f.live.opened.load(Ordering::SeqCst), 1);
    assert_eq!(
        evaluator.policies.lock().unwrap().as_slice(),
        // `node` is checked by the request pre-pass and its resolver; a
        // subscription only by its resolver, before registration.
        [
            "read.recent-auth",
            "read.recent-auth",
            "live.recent-auth",
            "read.recent-auth",
            "read.recent-auth",
            "live.recent-auth"
        ]
    );
    drop(stream);
    f.finish().await;
}

/// The number of refused root occurrences, each with the resolver-level
/// public error shape.
fn step_up_errors(response: &Value) -> usize {
    let errors = response["errors"].as_array().cloned().unwrap_or_default();
    for error in &errors {
        assert_eq!(
            error["extensions"]["code"], "STEP_UP_REQUIRED",
            "{response}"
        );
        assert_eq!(error["message"], "additional authentication is required");
        assert_eq!(error["locations"].as_array().map(Vec::len), Some(1));
    }
    errors.len()
}

/// A query root or `node` that requires a policy the caller does not meet is
/// refused before request preparation: no host read check, no database
/// connection. Aliases, fragments and `@skip`/`@include` cannot hide one.
#[tokio::test]
async fn denied_query_roots_and_node_reach_neither_database_nor_read_authority() {
    let f = Fixture::new().await;
    let evaluator = StepUp::default();
    let composer = f.composer();
    let mut builder = OperationAssuranceRegistryBuilder::new(AssuranceSchemaConfig::legacy());
    composer
        .register_assurance_operations(&mut builder)
        .unwrap();
    builder
        .require(GraphqlOperationKind::Query, "posts", "read.recent-auth")
        .unwrap()
        .require(GraphqlOperationKind::Query, "node", "read.recent-auth")
        .unwrap();
    let api = composer
        .data(AssuranceEnforcement::new(
            Arc::new(builder.build().unwrap()),
            Arc::new(evaluator.clone()),
        ))
        .finish()
        .unwrap();
    let id = graphql_orm::graphql::federation::encode_node_id("Event", vec!["e1".into()]);
    let id = serde_json::to_string(&id.0).unwrap();
    const PAGE: &str = "edges { node { id label tags(first: 5) { edges { node { label } } } } }";
    let refused = [
        (format!("{{ posts {{ {PAGE} }} }}"), 1),
        (
            format!("{{ node(NodeId: {id}) {{ NodeId ... on Event {{ label }} }} }}"),
            1,
        ),
        // An alias that looks like an unclassified root, and an aliased `node`.
        (
            format!("{{ tags: posts {{ {PAGE} }} lookup: node(NodeId: {id}) {{ NodeId }} }}"),
            2,
        ),
        // Named, nested and inline fragments, and an `@include` that holds.
        (
            format!(
                "query {{ ...Outer ... on Query {{ inline: posts {{ {PAGE} }} }} \
                 ... @include(if: true) {{ included: node(NodeId: {id}) {{ NodeId }} }} }} \
                 fragment Outer on Query {{ ...Inner }} \
                 fragment Inner on Query {{ nested: posts {{ {PAGE} }} }}"
            ),
            3,
        ),
        // The same response key selected through a fragment and directly:
        // execution resolves, and refuses, both occurrences.
        (
            format!(
                "query {{ ...Twice twice: posts {{ edges {{ node {{ id }} }} }} }} \
                 fragment Twice on Query {{ twice: posts {{ {PAGE} }} }}"
            ),
            2,
        ),
    ];
    for (query, errors) in &refused {
        let (response, reads, acquired) = f.observe(&api, query).await;
        assert_eq!(step_up_errors(&response), *errors, "{query}: {response}");
        assert_eq!(
            reads,
            Vec::<String>::new(),
            "{query} reached the read authority"
        );
        assert_eq!(acquired, 0, "{query} reached the database");
    }

    // A refused root does not stop an unclassified one beside it, nor its own
    // reads leak: only `tags` is checked by the host and read.
    let (response, reads, acquired) = f
        .observe(
            &api,
            "{ tags { edges { node { label } } } \
               lookup: node(NodeId: \"x\") @skip(if: false) { NodeId } }",
        )
        .await;
    assert_eq!(step_up_errors(&response), 1, "{response}");
    assert_eq!(response["data"]["lookup"], Value::Null, "{response}");
    assert_eq!(response["data"]["tags"]["edges"][0]["node"]["label"], "red");
    assert_eq!(reads, ["tag"]);
    assert!(acquired > 0);

    // A root left out by `@skip` or `@include` is not refused.
    let (response, reads, _) = f
        .observe(
            &api,
            "query($no: Boolean = false) { posts @skip(if: true) { edges { node { id } } } \
               node(NodeId: \"x\") @include(if: $no) { NodeId } \
               tags { edges { node { label } } } }",
        )
        .await;
    assert!(response.get("errors").is_none(), "{response}");
    assert_eq!(reads, ["tag"]);

    // Once step-up is met the same roots are prepared and read.
    evaluator.satisfied.store(true, Ordering::SeqCst);
    let (response, reads, acquired) = f.observe(&api, &refused[2].0).await;
    assert!(response.get("errors").is_none(), "{response}");
    assert_eq!(
        response["data"]["tags"]["edges"][0]["node"]["label"],
        "first"
    );
    assert_eq!(response["data"]["lookup"]["NodeId"], id.trim_matches('"'));
    assert_eq!(reads, ["post", "tag", "event"]);
    assert!(acquired > 0);
    f.finish().await;
}

#[tokio::test]
async fn indirect_runtime_reads_enforce_the_target_query_assurance() {
    let f = Fixture::new().await;
    let evaluator = StepUp::default();
    let composer = f.composer();
    let mut builder = OperationAssuranceRegistryBuilder::new(AssuranceSchemaConfig::legacy());
    composer
        .register_assurance_operations(&mut builder)
        .unwrap();
    for root in ["events", "posts"] {
        builder
            .require(GraphqlOperationKind::Query, root, POLICY)
            .unwrap();
    }
    let api = composer
        .data(AssuranceEnforcement::new(
            Arc::new(builder.build().unwrap()),
            Arc::new(evaluator.clone()),
        ))
        .finish()
        .unwrap();
    let legacy = f
        .composer()
        .data(AssuranceEnforcement::new(
            Arc::new(
                OperationAssuranceRegistryBuilder::new(AssuranceSchemaConfig::legacy())
                    .build()
                    .unwrap(),
            ),
            Arc::new(StepUp::default()),
        ))
        .finish()
        .unwrap();
    let id = graphql_orm::graphql::federation::encode_node_id("Event", vec!["e1".into()]);
    let node = format!(
        r#"{{ lookup: node(NodeId: "{}") {{ ... on Event {{ label }} }} }}"#,
        id.0
    );
    const CHILD: &str = "{ comments { edges { node { ...CommentPost } } } } fragment CommentPost on Comment { related: post { label } }";
    const COUNT: &str =
        r#"{ comments(where: {post: {is: {label: {eq: "first"}}}}) { totalCount } }"#;
    const UPDATE: &str = r#"mutation($schema: String!) {
        updateComment(expectedSchema: $schema, key: {id: "100"}, input: {label: "updated"}) {
            record { label post { label } }
        }
    }"#;
    for (query, expected) in [
        (node.as_str(), json!({"lookup": {"label": "opened"}})),
        (
            CHILD,
            json!({"comments": {"edges": [{"node": {"related": {"label": "first"}}}]}}),
        ),
        (COUNT, json!({"comments": {"totalCount": "1"}})),
        (
            UPDATE,
            json!({"updateComment": {"record": {"label": "updated", "post": {"label": "first"}}}}),
        ),
    ] {
        evaluator.satisfied.store(false, Ordering::SeqCst);
        let (response, reads, acquired) = f.observe(&api, query).await;
        assert_eq!(step_up_errors(&response), 1, "{response}");
        assert!(reads.is_empty(), "{reads:?}");
        assert_eq!(acquired, 0, "{query}");

        evaluator.satisfied.store(true, Ordering::SeqCst);
        for schema in [&api, &legacy] {
            let (response, reads, acquired) = f.observe(schema, query).await;
            assert!(response.get("errors").is_none(), "{response}");
            assert_eq!(response["data"], expected);
            assert!(!reads.is_empty());
            assert!(acquired > 0);
        }
    }
    const LIVE: &str =
        r#"subscription { eventChanged(keys: ["e1"]) { event { post { label } } } }"#;
    evaluator.satisfied.store(false, Ordering::SeqCst);
    let before = f.acquisitions.load(Ordering::SeqCst);
    let mut stream = api.execute_stream(f.request(LIVE)).boxed();
    let refusal = tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        step_up_code(&serde_json::to_value(refusal).unwrap()),
        Some("STEP_UP_REQUIRED")
    );
    assert_eq!(f.acquisitions.load(Ordering::SeqCst), before);
    assert_eq!(f.live.opened.load(Ordering::SeqCst), 0);
    drop(stream);

    evaluator.satisfied.store(true, Ordering::SeqCst);
    let mut stream = api.execute_stream(f.request(LIVE)).boxed();
    tokio::time::timeout(Duration::from_secs(5), async {
        let wait_opened = async {
            while f.live.opened.load(Ordering::SeqCst) < 1 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            item = stream.next() => panic!("unexpected frame: {item:?}"),
            () = wait_opened => {}
        }
    })
    .await
    .expect("admitted subscription should open live source");
    let pending = tokio::time::timeout(Duration::from_millis(100), stream.next()).await;
    assert!(pending.is_err(), "unexpected frame: {pending:?}");
    assert_eq!(f.live.opened.load(Ordering::SeqCst), 1);
    drop(stream);
    f.finish().await;
}

/// A runtime mutation refused for assurance gets no host read authorization
/// for its payload or child layers, and opens no database connection.
#[tokio::test]
async fn denied_mutation_payload_layers_reach_neither_database_nor_read_authority() {
    let f = Fixture::new().await;
    let evaluator = StepUp::default();
    let composer = f.composer();
    let mut builder = OperationAssuranceRegistryBuilder::new(
        AssuranceSchemaConfig::legacy()
            .with_default_interactive_mutation_policy(POLICY)
            .unwrap()
            .with_strict_mutation_classification(true),
    );
    composer
        .register_assurance_operations(&mut builder)
        .unwrap();
    let api = composer
        .data(AssuranceEnforcement::new(
            Arc::new(builder.build().unwrap()),
            Arc::new(evaluator.clone()),
        ))
        .finish()
        .unwrap();
    const RECORD: &str = "record { id label tags(first: 5) { edges { node { label } } } }";
    let refused = [
        (
            format!(
                r#"mutation($schema: String!) {{ updatePost(expectedSchema: $schema, key: {{id: "1"}}, input: {{label: "changed"}}) {{ {RECORD} }} }}"#
            ),
            1,
        ),
        // Aliased roots inside named and inline fragments.
        (
            format!(
                r#"mutation($schema: String!) {{ ...Writes ... on Mutation {{ made: createPost(expectedSchema: $schema, input: {{id: "2", label: "new"}}) {{ {RECORD} }} }} }}
                fragment Writes on Mutation {{ changed: updatePost(expectedSchema: $schema, key: {{id: "1"}}, input: {{label: "changed"}}) {{ {RECORD} }} }}"#
            ),
            2,
        ),
    ];
    for (query, errors) in &refused {
        let (response, reads, acquired) = f.observe(&api, query).await;
        assert_eq!(step_up_errors(&response), *errors, "{query}: {response}");
        assert_eq!(
            reads,
            Vec::<String>::new(),
            "{query} reached the read authority"
        );
        assert_eq!(acquired, 0, "{query} reached the database");
        assert_nothing_written(&f, &response, "payload").await;
    }

    // Once step-up is met, the payload and child layers are authorized and read.
    evaluator.satisfied.store(true, Ordering::SeqCst);
    let (response, reads, acquired) = f.observe(&api, &refused[0].0).await;
    assert!(response.get("errors").is_none(), "{response}");
    assert_eq!(response["data"]["updatePost"]["record"]["label"], "changed");
    assert!(reads.contains(&"post".to_owned()), "{reads:?}");
    assert!(reads.contains(&"tag".to_owned()), "{reads:?}");
    assert!(acquired > 0);
    assert!(f.intents.load(Ordering::SeqCst) > 0);
    f.finish().await;
}

/// Denies only its first evaluation, as an evaluator whose state changes
/// between the request pre-pass and the resolver might.
#[derive(Debug, Default)]
struct DenyFirst(AtomicUsize);
impl AssuranceRequirementEvaluator for DenyFirst {
    fn enforce(
        &self,
        check: &graphql_orm::graphql::assurance::AssuranceCheck<'_>,
        _: AssuranceActorClass,
        _: &str,
    ) -> async_graphql::Result<()> {
        assert!(check.data_opt::<RuntimeGraphqlRequest<Backend>>().is_some());
        if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(
                async_graphql::Error::new("additional authentication is required")
                    .extend_with(|_, extensions| extensions.set("code", "STEP_UP_REQUIRED")),
            );
        }
        Ok(())
    }
}

/// The pre-pass decision binds: a root it refused stays refused, unread and
/// unrun, even when the resolver-level check would now admit it. Covers each
/// runtime resolver that returns the pre-pass refusal.
#[tokio::test]
async fn a_root_refused_before_preparation_stays_refused_in_its_resolver() {
    let f = Fixture::new().await;
    let id = graphql_orm::graphql::federation::encode_node_id("Event", vec!["e1".into()]);
    let node = format!(
        "{{ node(NodeId: {}) {{ NodeId }} }}",
        serde_json::to_string(&id.0).unwrap()
    );
    let cases = [
        (
            GraphqlOperationKind::Query,
            "posts",
            "{ posts { edges { node { id } } } }".to_owned(),
        ),
        (GraphqlOperationKind::Query, "node", node),
        (
            GraphqlOperationKind::Mutation,
            "updatePost",
            MUTATIONS[1].1.to_owned(),
        ),
        (
            GraphqlOperationKind::Mutation,
            "hostAction",
            MUTATIONS[4].1.to_owned(),
        ),
    ];
    for (kind, root, query) in &cases {
        let evaluator = Arc::new(DenyFirst::default());
        let composer = f.composer();
        let mut builder = OperationAssuranceRegistryBuilder::new(AssuranceSchemaConfig::legacy());
        composer
            .register_assurance_operations(&mut builder)
            .unwrap();
        builder.require(*kind, root, "read.recent-auth").unwrap();
        let api = composer
            .data(AssuranceEnforcement::new(
                Arc::new(builder.build().unwrap()),
                evaluator.clone(),
            ))
            .finish()
            .unwrap();
        let (response, reads, acquired) = f.observe(&api, query).await;
        assert_eq!(step_up_errors(&response), 1, "{root}: {response}");
        assert_eq!(response["data"][*root], Value::Null, "{root}: {response}");
        assert_eq!(
            reads,
            Vec::<String>::new(),
            "{root} reached the read authority"
        );
        assert_eq!(acquired, 0, "{root} reached the database");
        assert_nothing_written(&f, &response, root).await;
        // The resolver-level check ran too, and admitted.
        assert_eq!(evaluator.0.load(Ordering::SeqCst), 2, "{root}");
    }
    f.finish().await;
}

/// In one mutation operation, an admitted root commits and its payload is
/// authorized, while a refused root beside it is neither prepared nor run.
#[tokio::test]
async fn an_admitted_mutation_commits_beside_a_refused_one() {
    let f = Fixture::new().await;
    let evaluator = StepUp::default();
    let composer = f.composer();
    let mut builder = OperationAssuranceRegistryBuilder::new(AssuranceSchemaConfig::legacy());
    composer
        .register_assurance_operations(&mut builder)
        .unwrap();
    builder
        .require(GraphqlOperationKind::Mutation, "deletePost", POLICY)
        .unwrap();
    let api = composer
        .data(AssuranceEnforcement::new(
            Arc::new(builder.build().unwrap()),
            Arc::new(evaluator.clone()),
        ))
        .finish()
        .unwrap();
    // Only the refused root selects a `tags` child layer, so a `tag` read
    // check could come only from it.
    let (response, reads, _) = f
        .observe(
            &api,
            r#"mutation($schema: String!) {
                made: createPost(expectedSchema: $schema, input: {id: "2", label: "new"}) { record { id label } }
                gone: deletePost(expectedSchema: $schema, key: {id: "1"}) { record { id tags(first: 5) { edges { node { label } } } } }
            }"#,
        )
        .await;
    assert_eq!(step_up_errors(&response), 1, "{response}");
    assert_eq!(
        response["data"]["made"]["record"]["label"], "new",
        "{response}"
    );
    assert!(response["data"].get("gone").is_none(), "{response}");
    assert!(!reads.contains(&"tag".to_owned()), "{reads:?}");
    assert!(reads.contains(&"post".to_owned()), "{reads:?}");
    // The create committed; the delete and its cascade did not run.
    assert_eq!(f.count("ra_post").await, 2);
    assert_eq!(f.label().await.as_deref(), Some("first"));
    assert_eq!(f.count("ra_comment").await, 1);
    assert_eq!(f.intents.load(Ordering::SeqCst), 1);
    f.finish().await;
}

/// Passes enforcement to resolvers only through `NextExecute::run_with_data`,
/// which the request pre-pass cannot see.
struct EnforceThroughExecuteData(AssuranceEnforcement);
impl async_graphql::extensions::ExtensionFactory for EnforceThroughExecuteData {
    fn create(&self) -> Arc<dyn async_graphql::extensions::Extension> {
        Arc::new(EnforceThroughExecuteData(self.0.clone()))
    }
}
#[async_graphql::async_trait::async_trait]
impl async_graphql::extensions::Extension for EnforceThroughExecuteData {
    async fn execute(
        &self,
        ctx: &async_graphql::extensions::ExtensionContext<'_>,
        operation_name: Option<&str>,
        next: async_graphql::extensions::NextExecute<'_>,
    ) -> async_graphql::Response {
        let mut data = async_graphql::Data::default();
        data.insert(self.0.clone());
        next.run_with_data(ctx, operation_name, data).await
    }
}

/// Enforcement passed through `run_with_data` is never skipped: each runtime
/// resolver refuses. The pre-pass cannot see it, so preparation still reads.
#[tokio::test]
async fn enforcement_passed_through_execute_data_still_refuses_in_resolvers() {
    let f = Fixture::new().await;
    let evaluator = StepUp::default();
    let composer = f.composer();
    let mut builder = OperationAssuranceRegistryBuilder::new(
        AssuranceSchemaConfig::legacy()
            .with_default_interactive_mutation_policy(POLICY)
            .unwrap(),
    );
    composer
        .register_assurance_operations(&mut builder)
        .unwrap();
    builder
        .require(GraphqlOperationKind::Query, "posts", "read.recent-auth")
        .unwrap();
    let api = composer
        .extension(EnforceThroughExecuteData(AssuranceEnforcement::new(
            Arc::new(builder.build().unwrap()),
            Arc::new(evaluator.clone()),
        )))
        .finish()
        .unwrap();
    let (read, reads, _) = f.observe(&api, "{ posts { edges { node { id } } } }").await;
    assert_eq!(step_up_errors(&read), 1, "{read}");
    assert_eq!(read["data"], Value::Null, "{read}");
    assert_eq!(reads, ["post"], "the pre-pass cannot see execute data");
    for (root, query) in MUTATIONS {
        let response = f.run(&api, query).await;
        assert_nothing_written(&f, &response, root).await;
    }
    assert_eq!(
        evaluator.policies.lock().unwrap().len(),
        1 + MUTATIONS.len(),
        "only resolvers evaluate"
    );
    f.finish().await;
}

/// A query or mutation sent through `execute_stream` never reaches the request
/// guard's `execute` hook, so nothing is prepared. Every runtime root, ORM or
/// host, refuses with the one stable `request_not_prepared` code: no host
/// resolver, read or write authority, or database connection runs, and no
/// internal type name reaches the client (#578).
#[tokio::test]
async fn queries_and_mutations_over_execute_stream_refuse_unprepared() {
    let f = Fixture::new().await;
    let lookups = Arc::new(AtomicUsize::new(0));
    let calls = lookups.clone();
    let api = f
        .composer()
        .query_field(RuntimeHostField::new(
            "hostLookup",
            TypeRef::named_nn(TypeRef::BOOLEAN),
            move |_| {
                let calls = calls.clone();
                FieldFuture::new(async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(Some(FieldValue::value(true)))
                })
            },
        ))
        .unwrap()
        .finish()
        .unwrap();
    let id = graphql_orm::graphql::federation::encode_node_id("Event", vec!["e1".into()]);
    let id = serde_json::to_string(&id.0).unwrap();
    let mut operations = vec![
        (
            "posts".to_owned(),
            "{ posts { edges { node { id } } } }".to_owned(),
            1,
        ),
        (
            "node".to_owned(),
            format!("{{ node(NodeId: {id}) {{ NodeId }} }}"),
            1,
        ),
        ("hostLookup".to_owned(), "{ hostLookup }".to_owned(), 1),
        (
            "mixed".to_owned(),
            "{ hostLookup posts { edges { node { id } } } }".to_owned(),
            2,
        ),
    ];
    operations.extend(
        MUTATIONS
            .iter()
            .map(|(root, query)| ((*root).to_owned(), (*query).to_owned(), 1)),
    );
    for (root, query, errors) in &operations {
        f.reads.lock().unwrap().clear();
        let before = f.acquisitions.load(Ordering::SeqCst);
        let response = api
            .execute_stream(f.request(query))
            .next()
            .await
            .expect("one response");
        let response = serde_json::to_value(response).unwrap();
        let listed = response["errors"].as_array().cloned().unwrap_or_default();
        assert_eq!(listed.len(), *errors, "{root}: {response}");
        for error in &listed {
            assert_eq!(
                error["message"], "request_not_prepared",
                "{root}: {response}"
            );
            assert_eq!(
                error["extensions"]["code"], "request_not_prepared",
                "{root}: {response}"
            );
        }
        let text = response.to_string();
        assert!(
            !text.contains("graphql_orm") && !text.contains("does not exist"),
            "{root} exposed an internal type: {text}"
        );
        assert_eq!(*f.reads.lock().unwrap(), Vec::<String>::new(), "{root}");
        assert_eq!(
            f.acquisitions.load(Ordering::SeqCst),
            before,
            "{root} reached the database"
        );
        assert_eq!(f.intents.load(Ordering::SeqCst), 0, "{root}");
        assert_eq!(f.host_calls.load(Ordering::SeqCst), 0, "{root}");
        assert_eq!(lookups.load(Ordering::SeqCst), 0, "{root}");
    }
    assert_eq!(f.count("ra_post").await, 1);
    assert_eq!(f.count("ra_post_tags").await, 0);
    assert_eq!(f.label().await.as_deref(), Some("first"));
    // The same operations still run through `Schema::execute`.
    let response = f
        .run(&api, "{ hostLookup posts { edges { node { id } } } }")
        .await;
    assert!(response.get("errors").is_none(), "{response}");
    assert_eq!(lookups.load(Ordering::SeqCst), 1);
    f.finish().await;
}

impl Fixture {
    /// Runs `query` with exactly `variables`, returning the response and the
    /// collections the host read authority checked.
    async fn observe_with(
        &self,
        api: &Schema,
        query: &str,
        variables: Value,
    ) -> (Value, Vec<String>) {
        self.reads.lock().unwrap().clear();
        let mut request = self.request(query);
        request.variables = Variables::from_json(variables);
        let response = serde_json::to_value(api.execute(request).await).unwrap();
        (response, std::mem::take(&mut *self.reads.lock().unwrap()))
    }
}

/// `@skip`/`@include` read an omitted variable's operation default, in the
/// request guard and in execution alike: a root or field the guard leaves out
/// is not executed, and one it prepares is returned (#582).
#[tokio::test]
async fn skip_and_include_agree_with_execution_when_variable_defaults_apply() {
    let f = Fixture::new().await;
    let api = f.composer().finish().unwrap();
    const POSTS: &str = "posts { edges { node { id } } }";
    for (directive, default, variables, executed) in [
        ("skip", "true", json!({}), false),
        ("skip", "false", json!({}), true),
        ("skip", "true", json!({"v": false}), true),
        ("skip", "false", json!({"v": true}), false),
        ("include", "true", json!({}), true),
        ("include", "false", json!({}), false),
        ("include", "true", json!({"v": false}), false),
        ("include", "false", json!({"v": true}), true),
    ] {
        let query = format!(
            "query($v: Boolean = {default}) {{ posts @{directive}(if: $v) {{ edges {{ node {{ id }} }} }} tags {{ edges {{ node {{ label }} }} }} }}"
        );
        let (response, reads) = f.observe_with(&api, &query, variables.clone()).await;
        let case = format!("{directive} = {default} with {variables}");
        assert!(response.get("errors").is_none(), "{case}: {response}");
        assert_eq!(response["data"]["tags"]["edges"][0]["node"]["label"], "red");
        if executed {
            assert_eq!(
                response["data"]["posts"]["edges"][0]["node"]["id"], "1",
                "{case}: {response}"
            );
            assert_eq!(reads, ["post", "tag"], "{case}");
        } else {
            assert!(
                response["data"].get("posts").is_none(),
                "{case}: {response}"
            );
            assert_eq!(reads, ["tag"], "{case}: a skipped root was prepared");
        }
    }
    // A nested field the guard leaves out is not resolved either.
    for (directive, default, present) in [("skip", "true", false), ("include", "true", true)] {
        let query = format!(
            "query($v: Boolean = {default}) {{ posts {{ edges {{ node {{ id label @{directive}(if: $v) }} }} }} }}"
        );
        let (response, _) = f.observe_with(&api, &query, json!({})).await;
        assert!(response.get("errors").is_none(), "{query}: {response}");
        let node = &response["data"]["posts"]["edges"][0]["node"];
        assert_eq!(node.get("label").is_some(), present, "{query}: {response}");
    }
    // The same through a fragment spread and an inline fragment.
    let (response, reads) = f
        .observe_with(
            &api,
            &format!(
                "query($v: Boolean = true) {{ ...Posts @skip(if: $v) ... @include(if: $v) {{ tags {{ edges {{ node {{ label }} }} }} }} }} fragment Posts on Query {{ {POSTS} }}"
            ),
            json!({}),
        )
        .await;
    assert!(response.get("errors").is_none(), "{response}");
    assert!(response["data"].get("posts").is_none(), "{response}");
    assert_eq!(reads, ["tag"]);
    f.finish().await;
}

/// A host input object holding runtime scalars, for host-field arguments.
fn echo_input() -> async_graphql::dynamic::InputObject {
    use async_graphql::dynamic::{InputObject, InputValue};
    InputObject::new("EchoInput")
        .field(InputValue::new("when", TypeRef::named("RuntimeDateTime")))
        .field(InputValue::new("at", TypeRef::named("RuntimeDateTime")))
}

/// Host-field arguments are validated with the operation's variable defaults
/// applied, so a literal out of the runtime scalar bounds never reaches the
/// host resolver beside an omitted variable; a non-object value for a host
/// input object is refused too (#583).
#[tokio::test]
async fn host_field_arguments_are_validated_after_variable_defaults_apply() {
    let f = Fixture::new().await;
    let echoes = Arc::new(AtomicUsize::new(0));
    let calls = echoes.clone();
    let api = f
        .composer()
        .register(echo_input().into())
        .unwrap()
        .query_field(
            RuntimeHostField::new("echo", TypeRef::named_nn(TypeRef::BOOLEAN), move |_| {
                let calls = calls.clone();
                FieldFuture::new(async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(Some(FieldValue::value(true)))
                })
            })
            .argument("input", TypeRef::named("EchoInput"), None)
            .unwrap()
            .argument("inputs", TypeRef::named_list("EchoInput"), None)
            .unwrap(),
        )
        .unwrap()
        .finish()
        .unwrap();
    const FAR: &str = "+10000-01-01T00:00:00Z";
    for (query, variables) in [
        // An omitted variable with a default inside an object literal.
        (
            format!(
                "query($t: RuntimeDateTime = \"2020-01-01T00:00:00Z\") {{ echo(input: {{when: \"{FAR}\", at: $t}}) }}"
            ),
            json!({}),
        ),
        // ... inside a list literal.
        (
            format!(
                "query($t: RuntimeDateTime = \"2020-01-01T00:00:00Z\") {{ echo(inputs: [{{when: \"{FAR}\"}}, {{at: $t}}]) }}"
            ),
            json!({}),
        ),
        // An omitted nullable variable without a default.
        (
            format!("query($t: RuntimeDateTime) {{ echo(input: {{when: \"{FAR}\", at: $t}}) }}"),
            json!({}),
        ),
        // A non-object value for a host input object.
        ("{ echo(input: 5) }".to_owned(), json!({})),
        ("{ echo(inputs: [true]) }".to_owned(), json!({})),
        (
            "query($i: EchoInput) { echo(input: $i) }".to_owned(),
            json!({"i": "not an object"}),
        ),
    ] {
        let (response, _) = f.observe_with(&api, &query, variables).await;
        let errors = response["errors"].as_array().cloned().unwrap_or_default();
        assert_eq!(errors.len(), 1, "{query}: {response}");
        assert_eq!(
            errors[0]["message"], "invalid_graphql_input",
            "{query}: {response}"
        );
        assert!(!response.to_string().contains("10000"), "{response}");
        assert_eq!(
            echoes.load(Ordering::SeqCst),
            0,
            "{query} reached the host resolver"
        );
    }
    // Valid values, defaults included, still run.
    let (response, _) = f
        .observe_with(
            &api,
            "query($t: RuntimeDateTime = \"2020-01-01T00:00:00Z\") { echo(input: {when: \"2021-01-01T00:00:00Z\", at: $t}) }",
            json!({}),
        )
        .await;
    assert!(response.get("errors").is_none(), "{response}");
    assert_eq!(echoes.load(Ordering::SeqCst), 1);
    f.finish().await;
}

/// Argument defaults declared by the host are input the request never
/// validates, so composition checks every one of them against its type:
/// runtime scalar bounds, host input objects, and arguments of host types
/// added through `register` or `subscription_root` (#583).
#[tokio::test]
async fn composition_refuses_host_argument_defaults_outside_their_types() {
    use async_graphql::dynamic::{
        Field, InputValue, Object, Subscription, SubscriptionField, SubscriptionFieldFuture,
    };
    let f = Fixture::new().await;
    const FAR: &str = "+10000-01-01T00:00:00Z";
    let refused = |result: Result<Schema, RuntimeGraphqlError>| {
        assert_eq!(
            result.err().map(RuntimeGraphqlError::code),
            Some("invalid_composition")
        );
    };
    fn flag(_: async_graphql::dynamic::ResolverContext<'_>) -> FieldFuture<'_> {
        FieldFuture::new(async { Ok(Some(FieldValue::value(true))) })
    }
    // A host-field default typed with a host input object.
    refused(
        f.composer()
            .register(echo_input().into())
            .unwrap()
            .query_field(
                RuntimeHostField::new("echo", TypeRef::named_nn(TypeRef::BOOLEAN), flag)
                    .argument(
                        "input",
                        TypeRef::named("EchoInput"),
                        Some(async_graphql::value!({"when": FAR})),
                    )
                    .unwrap(),
            )
            .unwrap()
            .finish(),
    );
    refused(
        f.composer()
            .register(echo_input().into())
            .unwrap()
            .query_field(
                RuntimeHostField::new("echo", TypeRef::named_nn(TypeRef::BOOLEAN), flag)
                    .argument(
                        "input",
                        TypeRef::named("EchoInput"),
                        Some(async_graphql::value!(5)),
                    )
                    .unwrap(),
            )
            .unwrap()
            .finish(),
    );
    // An argument default of a host object added through `register`.
    let host_object = |default: &str| {
        Object::new("Clock").field(
            Field::new("tick", TypeRef::named(TypeRef::BOOLEAN), flag).argument(
                InputValue::new("at", TypeRef::named("RuntimeDateTime"))
                    .default_value(default.to_owned()),
            ),
        )
    };
    let with_object = |default: &str| {
        f.composer()
            .register(host_object(default).into())
            .unwrap()
            .query_field(RuntimeHostField::new(
                "clock",
                TypeRef::named("Clock"),
                |_| FieldFuture::new(async { Ok(None::<FieldValue>) }),
            ))
            .unwrap()
            .finish()
    };
    refused(with_object(FAR));
    assert!(with_object("2020-01-01T00:00:00Z").is_ok());
    // An argument default of a host subscription root field, beside a module
    // without live collections.
    let plain = Arc::new(
        RuntimeSchema {
            repository_only: false,
            format_version: RUNTIME_SCHEMA_FORMAT_VERSION,
            collections: vec![collection("tag", "Tag", "Tags")],
        }
        .validate()
        .unwrap(),
    );
    let with_subscription = |default: &str| {
        RuntimeGraphqlComposer::<Backend>::new(f.db.clone(), "Query", Default::default())
            .unwrap()
            .install(
                RuntimeGraphqlModule::compile(
                    plain.clone(),
                    RuntimeGraphqlOptions::default()
                        .with_cursor_profile(RuntimeCursorProfile::Unprotected),
                )
                .unwrap(),
            )
            .unwrap()
            .subscription_root(
                Subscription::new("HostSubscription").field(
                    SubscriptionField::new("pulse", TypeRef::named_nn(TypeRef::BOOLEAN), |_| {
                        SubscriptionFieldFuture::new(async {
                            Ok(futures::stream::iter([Ok(FieldValue::value(true))]))
                        })
                    })
                    .argument(
                        InputValue::new("at", TypeRef::named("RuntimeDateTime"))
                            .default_value(default.to_owned()),
                    ),
                ),
            )
            .unwrap()
            .finish()
    };
    refused(with_subscription(FAR));
    assert!(with_subscription("2020-01-01T00:00:00Z").is_ok());
    f.finish().await;
}

/// Without any subscription root, async-graphql refuses a streamed query
/// before preparation with its own uncoded message. It is still refused and
/// does no work; no placeholder subscription root changes the SDL (#578).
#[tokio::test]
async fn streamed_queries_without_a_subscription_root_are_refused_without_work() {
    let f = Fixture::new().await;
    let lookups = Arc::new(AtomicUsize::new(0));
    let calls = lookups.clone();
    let plain = Arc::new(
        RuntimeSchema {
            repository_only: false,
            format_version: RUNTIME_SCHEMA_FORMAT_VERSION,
            collections: vec![collection("tag", "Tag", "Tags")],
        }
        .validate()
        .unwrap(),
    );
    let api = RuntimeGraphqlComposer::<Backend>::new(f.db.clone(), "Query", Default::default())
        .unwrap()
        .install(
            RuntimeGraphqlModule::compile(
                plain.clone(),
                RuntimeGraphqlOptions::default()
                    .with_cursor_profile(RuntimeCursorProfile::Unprotected),
            )
            .unwrap(),
        )
        .unwrap()
        .query_field(RuntimeHostField::new(
            "hostLookup",
            TypeRef::named_nn(TypeRef::BOOLEAN),
            move |_| {
                let calls = calls.clone();
                FieldFuture::new(async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(Some(FieldValue::value(true)))
                })
            },
        ))
        .unwrap()
        .finish()
        .unwrap();
    assert!(!api.sdl().contains("type Subscription"));
    let request = || {
        Request::new("{ hostLookup tags { edges { node { id } } } }").data(RuntimeGraphqlRequest::<
            Backend,
        >::new(
            plain.fingerprint(),
            Arc::new(Reads(f.reads.clone())),
            None,
            Default::default(),
        ))
    };
    f.reads.lock().unwrap().clear();
    let before = f.acquisitions.load(Ordering::SeqCst);
    let response = api
        .execute_stream(request())
        .next()
        .await
        .expect("one response");
    let response = serde_json::to_value(response).unwrap();
    assert!(
        !response["errors"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .is_empty(),
        "{response}"
    );
    assert_eq!(response["data"], Value::Null, "{response}");
    assert!(!response.to_string().contains("graphql_orm"), "{response}");
    assert_eq!(*f.reads.lock().unwrap(), Vec::<String>::new());
    assert_eq!(f.acquisitions.load(Ordering::SeqCst), before);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    // `Schema::execute` serves the same request.
    let served = serde_json::to_value(api.execute(request()).await).unwrap();
    assert!(served.get("errors").is_none(), "{served}");
    assert_eq!(lookups.load(Ordering::SeqCst), 1);
    f.finish().await;
}

/// Tag labels returned by a `tags` query, or the error messages.
fn tag_labels(response: &Value) -> Result<Vec<String>, Vec<String>> {
    if let Some(errors) = response["errors"].as_array() {
        return Err(errors
            .iter()
            .map(|e| e["message"].as_str().unwrap_or_default().to_owned())
            .collect());
    }
    Ok(response["data"]["tags"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|edge| edge["node"]["label"].as_str().unwrap().to_owned())
        .collect())
}

/// Operation defaults of every shape reach ORM roots exactly as GraphQL
/// variable coercion defines them: objects, lists, enums and `null`, an
/// explicit `null` overriding a default, and a single value coerced to a
/// list (#582).
#[tokio::test]
async fn orm_arguments_receive_coerced_variable_defaults() {
    let f = Fixture::new().await;
    Backend::fetch_rows(
        f.db.pool(),
        "INSERT INTO ra_tag (id, label) VALUES (11, 'blue'), (12, 'green')",
        &[],
    )
    .await
    .unwrap();
    let api = f.composer().finish().unwrap();
    const PAGE: &str = "edges { node { label } }";
    let all = ["red", "blue", "green"];
    let cases: &[(&str, Value, &[&str])] = &[
        // An object default, overridden by an explicit value or `null`.
        (
            "query($w: TagWhereInput = {label: {eq: \"blue\"}}) { tags(where: $w, orderBy: [{field: id}]) { PAGE } }",
            json!({}),
            &["blue"],
        ),
        (
            "query($w: TagWhereInput = {label: {eq: \"blue\"}}) { tags(where: $w, orderBy: [{field: id}]) { PAGE } }",
            json!({"w": {"label": {"eq": "green"}}}),
            &["green"],
        ),
        (
            "query($w: TagWhereInput = {label: {eq: \"blue\"}}) { tags(where: $w, orderBy: [{field: id}]) { PAGE } }",
            json!({"w": null}),
            &all,
        ),
        // A `null` default, and an omitted nullable variable without one.
        (
            "query($w: TagWhereInput = null) { tags(where: $w, orderBy: [{field: id}]) { PAGE } }",
            json!({}),
            &all,
        ),
        (
            "query($l: String) { tags(where: {label: {eq: $l}}, orderBy: [{field: id}]) { PAGE } }",
            json!({}),
            &all,
        ),
        // A list default, and single values coerced to a one-element list.
        (
            "query($ids: [RuntimeInt64!] = [\"10\", \"12\"]) { tags(where: {id: {in: $ids}}, orderBy: [{field: id}]) { PAGE } }",
            json!({}),
            &["red", "green"],
        ),
        (
            "query($ids: [RuntimeInt64!] = \"11\") { tags(where: {id: {in: $ids}}, orderBy: [{field: id}]) { PAGE } }",
            json!({}),
            &["blue"],
        ),
        (
            "{ tags(where: {id: {in: \"11\"}}, orderBy: [{field: id}]) { PAGE } }",
            json!({}),
            &["blue"],
        ),
        // An enum default inside a list of input objects.
        (
            "query($d: RuntimeOrderDirection = DESC) { tags(orderBy: [{field: id, direction: $d}]) { PAGE } }",
            json!({}),
            &["green", "blue", "red"],
        ),
        (
            "query($d: RuntimeOrderDirection = DESC) { tags(orderBy: [{field: id, direction: $d}]) { PAGE } }",
            json!({"d": "ASC"}),
            &all,
        ),
    ];
    for (query, variables, expected) in cases {
        let query = query.replace("PAGE", PAGE);
        let (response, _) = f.observe_with(&api, &query, variables.clone()).await;
        assert_eq!(
            tag_labels(&response),
            Ok(expected.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>()),
            "{query} with {variables}"
        );
    }
    f.finish().await;
}

/// Host arguments are validated with the values execution resolves, for every
/// input shape: custom scalar validators, object, list, enum and `null`
/// defaults, omitted versus explicit `null`, single values coerced to a list,
/// and conflicting aliased fields (#583).
#[tokio::test]
async fn host_arguments_are_validated_for_every_input_shape() {
    use async_graphql::dynamic::{Enum, EnumItem, InputObject, InputValue, Scalar};
    let f = Fixture::new().await;
    // Every resolved argument map, exactly as the host resolver receives it.
    let resolved = Arc::new(Mutex::new(Vec::<Value>::new()));
    let echo = |name: &str| {
        let resolved = resolved.clone();
        RuntimeHostField::new(name, TypeRef::named_nn(TypeRef::BOOLEAN), move |ctx| {
            let arguments = async_graphql::Value::Object(ctx.args.as_index_map().clone());
            resolved
                .lock()
                .unwrap()
                .push(arguments.into_json().unwrap());
            FieldFuture::new(async move { Ok(Some(FieldValue::value(true))) })
        })
    };
    let api = f
        .composer()
        .register(
            Scalar::new("Even")
                .validator(|value| matches!(value, async_graphql::Value::Number(n) if n.as_i64().is_some_and(|n| n % 2 == 0)))
                .into(),
        )
        .unwrap()
        .register(
            Enum::new("EchoMode")
                .item(EnumItem::new("FAST"))
                .item(EnumItem::new("SLOW"))
                .into(),
        )
        .unwrap()
        .register(
            InputObject::new("EchoInput")
                .field(InputValue::new("when", TypeRef::named("RuntimeDateTime")))
                .field(InputValue::new("at", TypeRef::named("RuntimeDateTime")))
                .field(InputValue::new("even", TypeRef::named("Even")))
                .into(),
        )
        .unwrap()
        .query_field(
            echo("echo")
                .argument("input", TypeRef::named("EchoInput"), None)
                .unwrap()
                .argument("inputs", TypeRef::named_list("EchoInput"), None)
                .unwrap()
                .argument("even", TypeRef::named("Even"), None)
                .unwrap()
                .argument("mode", TypeRef::named("EchoMode"), None)
                .unwrap(),
        )
        .unwrap()
        .query_field(
            echo("need")
                .argument("value", TypeRef::named_nn("Even"), None)
                .unwrap(),
        )
        .unwrap()
        .finish()
        .unwrap();
    const FAR: &str = "\"+10000-01-01T00:00:00Z\"";
    const NEAR: &str = "\"2021-01-01T00:00:00Z\"";
    const NEAR_VALUE: &str = "2021-01-01T00:00:00Z";
    // `Some(arguments)`: accepted, and the resolver must receive exactly these
    // arguments. `None`: refused before the resolver runs.
    let cases: Vec<(String, Value, Option<Value>)> = vec![
        // A custom scalar with a validator: defaults, variables and literals.
        (
            "query($e: Even = 3) { echo(even: $e) }".into(),
            json!({}),
            None,
        ),
        (
            "query($e: Even = 4) { echo(even: $e) }".into(),
            json!({}),
            Some(json!({"even": 4})),
        ),
        (
            "query($e: Even) { echo(even: $e) }".into(),
            json!({"e": 5}),
            None,
        ),
        (
            "query($e: Even) { echo(even: $e) }".into(),
            json!({"e": 8}),
            Some(json!({"even": 8})),
        ),
        (
            format!("query($t: RuntimeDateTime = {NEAR}) {{ echo(input: {{even: 3, at: $t}}) }}"),
            json!({}),
            None,
        ),
        (
            format!("query($t: RuntimeDateTime = {NEAR}) {{ echo(input: {{even: 2, at: $t}}) }}"),
            json!({}),
            Some(json!({"input": {"even": 2, "at": NEAR_VALUE}})),
        ),
        // Object, list, enum and null defaults.
        (
            format!("query($i: EchoInput = {{when: {FAR}}}) {{ echo(input: $i) }}"),
            json!({}),
            None,
        ),
        (
            format!("query($i: EchoInput = {{when: {NEAR}}}) {{ echo(input: $i) }}"),
            json!({}),
            Some(json!({"input": {"when": NEAR_VALUE}})),
        ),
        (
            format!(
                "query($l: [EchoInput!] = [{{when: {NEAR}}}, {{when: {FAR}}}]) {{ echo(inputs: $l) }}"
            ),
            json!({}),
            None,
        ),
        (
            format!(
                "query($l: [EchoInput!] = [{{when: {NEAR}}}, {{even: 6}}]) {{ echo(inputs: $l) }}"
            ),
            json!({}),
            Some(json!({"inputs": [{"when": NEAR_VALUE}, {"even": 6}]})),
        ),
        (
            "query($m: EchoMode = FAST) { echo(mode: $m) }".into(),
            json!({}),
            Some(json!({"mode": "FAST"})),
        ),
        (
            "query($m: EchoMode = FAST) { echo(mode: $m) }".into(),
            json!({"m": "SLOW"}),
            Some(json!({"mode": "SLOW"})),
        ),
        (
            "query($m: EchoMode = FAST) { echo(mode: $m) }".into(),
            json!({"m": "MEDIUM"}),
            None,
        ),
        (
            "query($i: EchoInput = null) { echo(input: $i) }".into(),
            json!({}),
            Some(json!({"input": null})),
        ),
        // An omitted nullable variable without a default resolves to null.
        (
            "query($i: EchoInput) { echo(input: $i) }".into(),
            json!({}),
            Some(json!({"input": null})),
        ),
        // An explicit value overrides an object default; so does explicit null.
        (
            format!("query($i: EchoInput = {{when: {NEAR}}}) {{ echo(input: $i) }}"),
            json!({"i": {"even": 10}}),
            Some(json!({"input": {"even": 10}})),
        ),
        (
            format!("query($i: EchoInput = {{when: {NEAR}}}) {{ echo(input: $i) }}"),
            json!({"i": null}),
            Some(json!({"input": null})),
        ),
        // Omitted versus explicit null for a non-null argument with a default.
        (
            "query($e: Even = 4) { need(value: $e) }".into(),
            json!({}),
            Some(json!({"value": 4})),
        ),
        (
            "query($e: Even = 4) { need(value: $e) }".into(),
            json!({"e": null}),
            None,
        ),
        // A single value for a list argument: validated as a one-element list
        // and passed to the dynamic resolver as written.
        (
            format!("{{ echo(inputs: {{when: {FAR}}}) }}"),
            json!({}),
            None,
        ),
        (
            format!("{{ echo(inputs: {{when: {NEAR}}}) }}"),
            json!({}),
            Some(json!({"inputs": {"when": NEAR_VALUE}})),
        ),
        (
            format!("query($i: EchoInput = {{when: {NEAR}}}) {{ echo(inputs: $i) }}"),
            json!({}),
            Some(json!({"inputs": {"when": NEAR_VALUE}})),
        ),
        // Conflicting aliased fields.
        (
            "{ a: echo(even: 4) a: echo(even: 6) }".into(),
            json!({}),
            None,
        ),
        (
            "{ a: echo(even: 4) a: echo(even: 3) }".into(),
            json!({}),
            None,
        ),
    ];
    for (query, variables, expected) in cases {
        resolved.lock().unwrap().clear();
        let (response, _) = f.observe_with(&api, &query, variables.clone()).await;
        let received = std::mem::take(&mut *resolved.lock().unwrap());
        match expected {
            Some(arguments) => {
                assert!(
                    response.get("errors").is_none(),
                    "{query} with {variables}: {response}"
                );
                assert_eq!(received, [arguments], "{query} with {variables}");
            }
            None => {
                let errors = response["errors"].as_array().cloned().unwrap_or_default();
                assert_eq!(errors.len(), 1, "{query} with {variables}: {response}");
                assert_eq!(
                    errors[0]["message"], "invalid_graphql_input",
                    "{query}: {response}"
                );
                assert!(
                    received.is_empty(),
                    "{query} reached the host resolver: {received:?}"
                );
            }
        }
    }
    f.finish().await;
}

/// Replaces the request's document, as a persisted-document extension does,
/// either before parsing (`prepare_request`) or after it (`parse_query`).
struct Persisted {
    query: &'static str,
    after_parse: bool,
}
impl async_graphql::extensions::ExtensionFactory for Persisted {
    fn create(&self) -> Arc<dyn async_graphql::extensions::Extension> {
        Arc::new(Persisted {
            query: self.query,
            after_parse: self.after_parse,
        })
    }
}
#[async_graphql::async_trait::async_trait]
impl async_graphql::extensions::Extension for Persisted {
    async fn prepare_request(
        &self,
        ctx: &async_graphql::extensions::ExtensionContext<'_>,
        mut request: Request,
        next: async_graphql::extensions::NextPrepareRequest<'_>,
    ) -> async_graphql::ServerResult<Request> {
        if !self.after_parse {
            request.query = self.query.to_owned();
        }
        next.run(ctx, request).await
    }
    async fn parse_query(
        &self,
        ctx: &async_graphql::extensions::ExtensionContext<'_>,
        query: &str,
        variables: &Variables,
        next: async_graphql::extensions::NextParseQuery<'_>,
    ) -> async_graphql::ServerResult<async_graphql::parser::types::ExecutableDocument> {
        let document = next.run(ctx, query, variables).await?;
        if !self.after_parse {
            return Ok(document);
        }
        Ok(async_graphql::parser::parse_query(self.query).unwrap())
    }
}

/// A persisted document substituted before parsing gets its defaults like any
/// other. One substituted after parsing, whose defaulted variables the request
/// therefore lacks, is refused before any read or host resolver (#582, #583).
#[tokio::test]
async fn persisted_documents_get_defaults_or_are_refused() {
    let f = Fixture::new().await;
    const SKIPPED: &str = "query($v: Boolean = true) { posts @skip(if: $v) { edges { node { id } } } tags { edges { node { label } } } }";
    let api = |after_parse| {
        f.composer()
            .register(echo_input().into())
            .unwrap()
            .query_field(
                f.host_field_named("echo")
                    .argument("input", TypeRef::named("EchoInput"), None)
                    .unwrap(),
            )
            .unwrap()
            .extension(Persisted {
                query: SKIPPED,
                after_parse,
            })
            .finish()
            .unwrap()
    };
    let (response, reads) = f
        .observe_with(&api(false), "{ __typename }", json!({}))
        .await;
    assert!(response.get("errors").is_none(), "{response}");
    assert!(response["data"].get("posts").is_none(), "{response}");
    assert_eq!(reads, ["tag"]);
    let (response, reads) = f
        .observe_with(&api(true), "{ __typename }", json!({}))
        .await;
    assert_eq!(
        response["errors"][0]["message"], "invalid_graphql_input",
        "{response}"
    );
    assert_eq!(reads, Vec::<String>::new());
    // A host root alone is refused the same way, before its resolver runs.
    let host = f
        .composer()
        .register(echo_input().into())
        .unwrap()
        .query_field(
            f.host_field_named("echo")
                .argument("input", TypeRef::named("EchoInput"), None)
                .unwrap(),
        )
        .unwrap()
        .extension(Persisted {
            query: "query($t: RuntimeDateTime = \"2020-01-01T00:00:00Z\") { echo(input: {at: $t}) }",
            after_parse: true,
        })
        .finish()
        .unwrap();
    let before = f.host_calls.load(Ordering::SeqCst);
    let (response, _) = f.observe_with(&host, "{ __typename }", json!({})).await;
    assert_eq!(
        response["errors"][0]["message"], "invalid_graphql_input",
        "{response}"
    );
    assert_eq!(f.host_calls.load(Ordering::SeqCst), before);
    f.finish().await;
}

impl Fixture {
    /// A host query field counted in `host_calls`.
    fn host_field_named(&self, name: &str) -> RuntimeHostField {
        let calls = self.host_calls.clone();
        RuntimeHostField::new(name, TypeRef::named_nn(TypeRef::BOOLEAN), move |_| {
            let calls = calls.clone();
            FieldFuture::new(async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(Some(FieldValue::value(true)))
            })
        })
    }
}
