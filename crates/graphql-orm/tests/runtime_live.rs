//! Local identities and keyed live delivery on test-owned databases.
#![cfg(all(
    feature = "runtime-graphql",
    any(
        all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))),
        all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql")))
    )
))]
use graphql_orm::{
    async_graphql::{Request, Response, dynamic::Schema},
    db::Database,
    futures::{StreamExt, future::BoxFuture, stream::BoxStream},
    graphql::{orm::*, runtime::*},
};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Notify, broadcast},
    time::timeout,
};
#[cfg(feature = "postgres")]
#[allow(dead_code)]
#[path = "support/owned_postgres.rs"]
mod owned_postgres;
#[cfg(feature = "postgres")]
type Backend = PostgresBackend;
#[cfg(feature = "sqlite")]
type Backend = SqliteBackend;
fn fid(s: &str) -> FieldId {
    FieldId::new(s).unwrap()
}
fn field(name: &str, kind: RuntimeValueKind) -> RuntimeField {
    RuntimeField {
        id: fid(name),
        api_name: name.into(),
        physical_column: name.to_ascii_lowercase(),
        value_kind: kind,
        nullable: false,
        unique: false,
        filterable: true,
        sortable: true,
        generated: false,
        default: None,
        format: None,
        description: None,
        classification: None,
        export: None,
        auto_timestamp: None,
        auto_actor: None,
    }
}
fn definition() -> RuntimeSchema {
    let mut version = field("rowVersion", RuntimeValueKind::Integer);
    version.default = Some(RuntimeDefault::Literal("1".into()));
    RuntimeSchema {
        repository_only: false,
        format_version: RUNTIME_SCHEMA_FORMAT_VERSION,
        collections: vec![RuntimeCollection {
            id: CollectionId::new("records").unwrap(),
            api_type_name: "Record".into(),
            api_plural_name: "Records".into(),
            physical_table: "runtime_live_records".into(),
            primary_key: vec![fid("id")],
            append_only: false,
            retention_purge: false,
            fields: vec![
                field("id", RuntimeValueKind::String),
                field("title", RuntimeValueKind::String),
                field("tenant", RuntimeValueKind::String),
                version,
            ],
            relations: vec![],
            indexes: vec![],
            composite_unique: vec![],
            default_order: vec![],
            description: None,
            classification: None,
            label_fields: vec![],
            search: None,
            node_identity: Some(RuntimeNodeIdentity {
                version_field: fid("rowVersion"),
            }),
            live_subscriptions: Some(RuntimeLiveSubscriptions {
                subscription_key_limit: 2,
                deleted_images: true,
            }),
        }],
    }
}
struct Source {
    tx: broadcast::Sender<RuntimeLiveEvent>,
    subscribed: Notify,
    opened: std::sync::atomic::AtomicUsize,
}
impl RuntimeLiveSource for Source {
    fn subscribe(
        &self,
        _: &SchemaFingerprint,
        _: &CollectionId,
    ) -> Result<broadcast::Receiver<RuntimeLiveEvent>, RuntimeGraphqlError> {
        self.opened.fetch_add(1, Ordering::SeqCst);
        let receiver = self.tx.subscribe();
        self.subscribed.notify_one();
        Ok(receiver)
    }
}
#[derive(Default)]
struct Authority {
    registration_all: AtomicBool,
    registration_south: AtomicBool,
    registration_revoked: AtomicBool,
    unavailable: AtomicBool,
    revoked: AtomicBool,
    revoke_after_grant: AtomicBool,
    move_scope_after_grant: AtomicBool,
    use_south: AtomicBool,
    revoke_image_after_check: AtomicBool,
    deny_title: AtomicBool,
    allow_delete: AtomicBool,
    pause: AtomicBool,
    /// Pause the second delivery check of the next event: release
    /// authorization, after the event's read.
    pause_release: AtomicBool,
    release_armed: AtomicBool,
    entered: Notify,
    resume: Notify,
    purposes: Mutex<Vec<RuntimeReadPurpose>>,
    operation_checks: Mutex<Vec<(RuntimeReadPurpose, RuntimeReadPurpose)>>,
}
impl RuntimeReadAuthority for Authority {
    fn authorize_mutation_result<'a>(
        &'a self,
        check: RuntimeMutationOutputCheck<'a>,
    ) -> BoxFuture<'a, Result<(), RuntimeGraphqlError>> {
        Box::pin(async move {
            if self.revoked.load(Ordering::SeqCst) {
                return Err(RuntimeGraphqlError::denied());
            }
            let tenant = check
                .schema
                .resolve_field(check.collection, &fid("tenant"))
                .unwrap();
            if check.record.value(&tenant).ok() != Some(&RuntimeValue::String("north".into())) {
                return Err(RuntimeGraphqlError::denied());
            }
            Ok(())
        })
    }

    fn authorize<'a>(
        &'a self,
        check: RuntimeReadCheck<'a>,
    ) -> BoxFuture<'a, Result<RuntimeReadGrant, RuntimeGraphqlError>> {
        Box::pin(async move {
            self.purposes.lock().unwrap().push(check.purpose);
            self.operation_checks
                .lock()
                .unwrap()
                .push((check.purpose, check.operation_purpose));
            if check.purpose == RuntimeReadPurpose::SubscriptionDelivery
                && self.pause.swap(false, Ordering::SeqCst)
            {
                self.entered.notify_one();
                self.resume.notified().await;
            }
            if check.purpose == RuntimeReadPurpose::SubscriptionDelivery
                && self.pause_release.load(Ordering::SeqCst)
                && self.release_armed.swap(true, Ordering::SeqCst)
            {
                self.pause_release.store(false, Ordering::SeqCst);
                self.release_armed.store(false, Ordering::SeqCst);
                self.entered.notify_one();
                self.resume.notified().await;
            }
            if self.unavailable.load(Ordering::SeqCst) {
                return Err(RuntimeGraphqlError::unavailable());
            }
            if self.revoked.load(Ordering::SeqCst)
                || (check.purpose == RuntimeReadPurpose::SubscriptionRegistration
                    && self.registration_revoked.load(Ordering::SeqCst))
                || (self.deny_title.load(Ordering::SeqCst)
                    && check.projection.iter().any(|f| f.id() == &fid("title")))
            {
                return Err(RuntimeGraphqlError::denied());
            }
            if check.purpose == RuntimeReadPurpose::SubscriptionRegistration
                && self.registration_all.load(Ordering::SeqCst)
            {
                return Ok(RuntimeReadGrant::new(None));
            }
            let tenant = check
                .schema
                .resolve_field(check.collection, &fid("tenant"))
                .unwrap();
            let predicate = check
                .schema
                .runtime_compare(
                    check.collection,
                    &tenant,
                    RuntimeScalarOperator::Eq,
                    RuntimeValue::String(
                        if self.use_south.load(Ordering::SeqCst)
                            || (check.purpose == RuntimeReadPurpose::SubscriptionRegistration
                                && self.registration_south.load(Ordering::SeqCst))
                        {
                            "south".into()
                        } else {
                            "north".into()
                        },
                    ),
                    Default::default(),
                )
                .unwrap();
            if check.purpose == RuntimeReadPurpose::SubscriptionDelivery {
                if self.revoke_after_grant.swap(false, Ordering::SeqCst) {
                    self.revoked.store(true, Ordering::SeqCst);
                }
                if self.move_scope_after_grant.swap(false, Ordering::SeqCst) {
                    self.use_south.store(true, Ordering::SeqCst);
                }
            }
            Ok(RuntimeReadGrant::new(Some(predicate)))
        })
    }
    fn authorize_deleted_image<'a>(
        &'a self,
        check: RuntimeDeletedImageCheck<'a>,
    ) -> BoxFuture<'a, Result<(), RuntimeGraphqlError>> {
        Box::pin(async move {
            if !self.allow_delete.load(Ordering::SeqCst) {
                return Err(RuntimeGraphqlError::denied());
            }
            let tenant = check
                .schema
                .resolve_field(check.key.collection(), &fid("tenant"))
                .unwrap();
            if check.image.value(&tenant).ok() != Some(&RuntimeValue::String("north".into())) {
                return Err(RuntimeGraphqlError::denied());
            }
            if self.revoke_image_after_check.swap(false, Ordering::SeqCst) {
                self.allow_delete.store(false, Ordering::SeqCst);
            }
            Ok(())
        })
    }
}
struct Fixture {
    db: Database<Backend>,
    schema: Arc<ValidatedRuntimeSchema>,
    environment: Arc<RuntimeMutationEnvironment>,
    api: Schema,
    source: Arc<Source>,
    authority: Arc<Authority>,
    #[cfg(feature = "postgres")]
    _owned: owned_postgres::OwnedPostgres,
}
impl Fixture {
    async fn new() -> Self {
        Self::with_definition_and_recheck(definition(), Duration::from_secs(1)).await
    }
    async fn with_recheck_interval(recheck: Duration) -> Self {
        Self::with_definition_and_recheck(definition(), recheck).await
    }
    async fn with_definition(definition: RuntimeSchema) -> Self {
        Self::with_definition_and_recheck(definition, Duration::from_secs(1)).await
    }
    async fn with_definition_and_recheck(definition: RuntimeSchema, recheck: Duration) -> Self {
        #[cfg(feature = "postgres")]
        let owned = owned_postgres::OwnedPostgres::start("runtime-live").unwrap();
        #[cfg(feature = "postgres")]
        let db = Database::<Backend>::connect_postgres(&owned.url)
            .await
            .unwrap();
        #[cfg(feature = "sqlite")]
        let db = Database::<Backend>::connect_sqlite("sqlite::memory:")
            .await
            .unwrap();
        // The shortest authority tick: a lagging stream ends on its next tick.
        let db = db.with_subscription_authority_recheck_interval(recheck);
        let schema = Arc::new(definition.validate().unwrap());
        let target = schema
            .physical_schema::<Backend>(Default::default())
            .unwrap();
        let ownership = ManagedTableSet::new(schema.owned_table_names()).unwrap();
        let plan = db
            .schema()
            .plan_owned_migration(
                "init",
                "runtime live",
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
                .runtime_mutation_environment(schema.clone(), &target, &ownership)
                .await
                .unwrap(),
        );
        let insert = match schema.schema().collections[0].fields[0].value_kind {
            RuntimeValueKind::Integer => {
                "INSERT INTO runtime_live_records (id,title,tenant,rowversion) VALUES (1,'initial','north',1),(2,'other','north',1),(3,'secret','south',1)"
            }
            RuntimeValueKind::Uuid => {
                "INSERT INTO runtime_live_records (id,title,tenant,rowversion) VALUES ('11111111-1111-4111-8111-111111111111','initial','north',1),('22222222-2222-4222-8222-222222222222','other','north',1),('33333333-3333-4333-8333-333333333333','secret','south',1)"
            }
            RuntimeValueKind::Boolean => {
                "INSERT INTO runtime_live_records (id,title,tenant,rowversion) VALUES (TRUE,'initial','north',1),(FALSE,'secret','south',1)"
            }
            _ => {
                "INSERT INTO runtime_live_records (id,title,tenant,rowversion) VALUES ('visible','initial','north',1),('other','other','north',1),('hidden','secret','south',1)"
            }
        };
        graphql_orm::sqlx::query(insert)
            .execute(db.pool())
            .await
            .unwrap();
        let (tx, _) = broadcast::channel(8);
        let source = Arc::new(Source {
            tx,
            subscribed: Notify::new(),
            opened: Default::default(),
        });
        #[cfg(feature = "sqlite")]
        let match_profile = RuntimeMatchProfile::SqliteBinaryCanonical;
        #[cfg(feature = "postgres")]
        let match_profile = RuntimeMatchProfile::PostgresCUtf8;
        let module = RuntimeGraphqlModule::compile(
            schema.clone(),
            RuntimeGraphqlOptions::default()
                .with_legacy_int_identities()
                .with_cursor_profile(RuntimeCursorProfile::Unprotected)
                .with_live_source(
                    source.clone(),
                    RuntimeLiveProfile::ApplicationPolicy { match_profile },
                ),
        )
        .unwrap();
        let (api, catalog) = RuntimeGraphqlComposer::new(db.clone(), "Query", Default::default())
            .unwrap()
            .install(module)
            .unwrap()
            .finish_with_semantic_catalog()
            .unwrap();
        catalog.validate().unwrap();
        assert_eq!(
            catalog
                .entities
                .iter()
                .find(|e| e.entity_name == "Record")
                .unwrap()
                .record_version
                .as_ref()
                .unwrap()
                .mode,
            GraphqlRecordVersionMode::Managed
        );
        Self {
            db,
            schema,
            environment,
            api,
            source,
            authority: Arc::new(Authority::default()),
            #[cfg(feature = "postgres")]
            _owned: owned,
        }
    }
    fn request(&self, query: &str) -> Request {
        Request::new(query).data(RuntimeGraphqlRequest::<Backend>::new(
            self.schema.fingerprint(),
            self.authority.clone(),
            None,
            Default::default(),
        ))
    }
    fn collection(&self) -> RuntimeCollectionHandle {
        self.schema
            .resolve_collection(&CollectionId::new("records").unwrap())
            .unwrap()
    }
    fn field(&self, name: &str) -> RuntimeFieldHandle {
        self.schema
            .resolve_field(&self.collection(), &fid(name))
            .unwrap()
    }
    fn key(&self, key: &str) -> RuntimeKey {
        let fields = self.schema.schema().collections[0]
            .primary_key
            .iter()
            .map(|id| {
                (
                    self.schema.resolve_field(&self.collection(), id).unwrap(),
                    RuntimeValue::String(if id == &fid("tenant") {
                        "north".into()
                    } else {
                        key.into()
                    }),
                )
            })
            .collect::<Vec<_>>();
        self.schema
            .runtime_key(&self.collection(), &fields)
            .unwrap()
    }
    fn emit(&self, key: &str, action: RuntimeMutationAction, preimage: Option<RuntimeRecord>) {
        self.source
            .tx
            .send(RuntimeLiveEvent::Changed {
                key: self.key(key),
                action,
                preimage,
            })
            .unwrap();
    }
    async fn stream(&self, query: &str) -> BoxStream<'static, Response> {
        let mut stream = self.api.execute_stream(self.request(query)).boxed();
        tokio::select! { response = stream.next() => panic!("registration produced a frame: {response:?}"), () = self.source.subscribed.notified() => {} }
        stream
    }
    async fn image(&self, key: &str, fields: &[&str]) -> RuntimeRecord {
        let projection = self
            .schema
            .resolve_projection(
                &self.collection(),
                &fields.iter().map(|f| self.field(f)).collect::<Vec<_>>(),
            )
            .unwrap();
        let restriction = self
            .schema
            .runtime_and(&self.collection(), vec![], Default::default())
            .unwrap();
        let request = self
            .schema
            .runtime_key_read_request(
                &self.key(key),
                &projection,
                &restriction,
                None,
                Default::default(),
            )
            .unwrap();
        self.db
            .execute_runtime_key_read(&request, None)
            .await
            .unwrap()
            .unwrap()
    }
}
const LIVE: &str = r#"subscription { recordChanged(keys:["visible"]) { action id record { id title NodeId RecordVersion } } }"#;
async fn next(stream: &mut BoxStream<'static, Response>) -> Response {
    timeout(Duration::from_secs(10), stream.next())
        .await
        .unwrap()
        .expect("a positive baseline must deliver")
}
async fn no_delivery(stream: &mut BoxStream<'static, Response>) {
    assert!(
        timeout(Duration::from_millis(100), stream.next())
            .await
            .is_err(),
        "refused event must produce no frame"
    );
}
async fn baseline(f: &Fixture, stream: &mut BoxStream<'static, Response>) {
    f.emit("visible", RuntimeMutationAction::Update, None);
    let value = next(stream).await;
    assert!(value.errors.is_empty(), "{value:?}");
    assert_eq!(
        value.data.into_json().unwrap()["recordChanged"]["record"]["id"],
        "visible"
    );
}
#[tokio::test]
async fn node_identity_preserves_id_and_hidden_equals_missing() {
    let f = Fixture::new().await;
    for (key, visible) in [("visible", true), ("hidden", false), ("missing", false)] {
        let id = graphql_orm::graphql::federation::encode_node_id("Record", vec![key.into()]);
        let query = format!(
            "{{ node(NodeId:{}) {{ NodeId ... on Record {{ id title RecordVersion }} }} }}",
            serde_json::to_string(&id.0).unwrap()
        );
        let response = f.api.execute(f.request(&query)).await;
        assert!(response.errors.is_empty(), "{response:?}");
        let value = response.data.into_json().unwrap();
        if visible {
            assert_eq!(value["node"]["id"], key);
            assert_eq!(value["node"]["NodeId"], id.0);
            assert_eq!(value["node"]["RecordVersion"], 1);
        } else {
            assert_eq!(value, serde_json::json!({"node":null}));
        }
    }
    let list = f
        .api
        .execute(f.request("{ records { edges { node { id NodeId RecordVersion } } } }"))
        .await;
    assert!(list.errors.is_empty(), "{list:?}");
    let sdl = f.api.sdl();
    assert!(sdl.contains("NodeId: ID!"));
    assert!(sdl.contains("id: String!"));
    assert!(sdl.contains("RecordVersion: Int!"));
    assert!(sdl.contains("node(NodeId: ID!): Node"));
    let purposes = f.authority.purposes.lock().unwrap();
    assert!(purposes.contains(&RuntimeReadPurpose::Select));
    assert!(purposes.contains(&RuntimeReadPurpose::NodeLookup));
}
#[tokio::test]
async fn hidden_missing_and_other_key_events_produce_no_frames_after_positive_baseline() {
    let f = Fixture::new().await;
    let mut stream = f.stream("subscription { recordChanged(keys:[\"visible\",\"hidden\"]) { id record { id title } } }").await;
    baseline(&f, &mut stream).await;
    // The bound is on the list as sent, before deduplication or row access.
    let mut refused_stream = f
        .api
        .execute_stream(f.request(
            "subscription { recordChanged(keys:[\"visible\",\"visible\",\"visible\"]) { id } }",
        ))
        .boxed();
    let over = timeout(Duration::from_secs(10), refused_stream.next())
        .await
        .unwrap()
        .unwrap();
    assert!(!over.errors.is_empty());
    assert_eq!(over.data, graphql_orm::async_graphql::Value::Null);
    assert!(
        timeout(Duration::from_secs(10), refused_stream.next())
            .await
            .unwrap()
            .is_none()
    );
    f.emit("hidden", RuntimeMutationAction::Update, None);
    no_delivery(&mut stream).await;
    f.emit("other", RuntimeMutationAction::Update, None);
    no_delivery(&mut stream).await;
    f.authority.revoked.store(true, Ordering::SeqCst);
    f.emit("hidden", RuntimeMutationAction::Update, None);
    no_delivery(&mut stream).await;
    assert!(
        f.authority
            .purposes
            .lock()
            .unwrap()
            .contains(&RuntimeReadPurpose::SubscriptionRegistration)
    );
    assert!(
        f.authority
            .purposes
            .lock()
            .unwrap()
            .contains(&RuntimeReadPurpose::SubscriptionDelivery)
    );
}
#[tokio::test]
async fn field_denial_and_queued_policy_revocation_stop_delivery() {
    let f = Fixture::new().await;
    let mut stream = f.stream(LIVE).await;
    baseline(&f, &mut stream).await;
    f.authority.deny_title.store(true, Ordering::SeqCst);
    f.emit("visible", RuntimeMutationAction::Update, None);
    no_delivery(&mut stream).await;
    f.authority.deny_title.store(false, Ordering::SeqCst);
    let mut stream = f.stream(LIVE).await;
    baseline(&f, &mut stream).await;
    f.authority.pause.store(true, Ordering::SeqCst);
    f.emit("visible", RuntimeMutationAction::Update, None);
    let task = tokio::spawn(async move {
        no_delivery(&mut stream).await;
        stream
    });
    f.authority.entered.notified().await;
    f.authority.revoked.store(true, Ordering::SeqCst);
    f.authority.resume.notify_one();
    let _stream = task.await.unwrap();
}
#[tokio::test]
async fn reload_reads_current_state_and_visibility_loss_is_removed() {
    let f = Fixture::new().await;
    let mut stream = f.stream(LIVE).await;
    baseline(&f, &mut stream).await;
    graphql_orm::sqlx::query("UPDATE runtime_live_records SET title='current',rowversion=rowversion+1 WHERE id='visible'").execute(f.db.pool()).await.unwrap();
    f.emit("visible", RuntimeMutationAction::Update, None);
    let response = next(&mut stream).await;
    assert!(response.errors.is_empty(), "{response:?}");
    let value = response.data.into_json().unwrap();
    assert_eq!(value["recordChanged"]["record"]["title"], "current");
    assert_eq!(value["recordChanged"]["record"]["RecordVersion"], 2);
    let image = f
        .image("visible", &["id", "title", "tenant", "rowVersion"])
        .await;
    graphql_orm::sqlx::query(
        "UPDATE runtime_live_records SET tenant='south',rowversion=rowversion+1 WHERE id='visible'",
    )
    .execute(f.db.pool())
    .await
    .unwrap();
    f.emit("visible", RuntimeMutationAction::Update, None);
    no_delivery(&mut stream).await;
    f.authority.allow_delete.store(true, Ordering::SeqCst);
    f.emit("visible", RuntimeMutationAction::Update, Some(image));
    let response = next(&mut stream).await;
    assert!(response.errors.is_empty());
    let value = response.data.into_json().unwrap();
    assert_eq!(value["recordChanged"]["action"], "DELETED");
    assert!(value["recordChanged"]["record"].is_null());
    f.emit("visible", RuntimeMutationAction::Update, None);
    no_delivery(&mut stream).await;
}
#[tokio::test]
async fn deleted_images_require_complete_evidence_current_policy_and_application_profile() {
    let f = Fixture::new().await;
    let mut stream = f.stream(LIVE).await;
    baseline(&f, &mut stream).await;
    let image = f
        .image("visible", &["id", "title", "tenant", "rowVersion"])
        .await;
    let missing = f.image("visible", &["id"]).await;
    let foreign = f
        .image("hidden", &["id", "title", "tenant", "rowVersion"])
        .await;
    graphql_orm::sqlx::query("DELETE FROM runtime_live_records WHERE id='visible'")
        .execute(f.db.pool())
        .await
        .unwrap();
    f.emit("visible", RuntimeMutationAction::Delete, None);
    no_delivery(&mut stream).await;
    f.emit(
        "visible",
        RuntimeMutationAction::Delete,
        Some(image.clone()),
    );
    no_delivery(&mut stream).await;
    f.authority.allow_delete.store(true, Ordering::SeqCst);
    f.emit("visible", RuntimeMutationAction::Delete, Some(missing));
    no_delivery(&mut stream).await;
    f.emit("visible", RuntimeMutationAction::Delete, Some(foreign));
    no_delivery(&mut stream).await;
    f.emit("visible", RuntimeMutationAction::Delete, Some(image));
    let response = next(&mut stream).await;
    assert!(response.errors.is_empty(), "{response:?}");
    let value = response.data.into_json().unwrap();
    assert_eq!(value["recordChanged"]["id"], "visible");
    assert!(value["recordChanged"]["record"].is_null());
    let module = RuntimeGraphqlModule::compile(
        f.schema.clone(),
        RuntimeGraphqlOptions::default()
            .with_legacy_int_identities()
            .with_cursor_profile(RuntimeCursorProfile::Unprotected)
            .with_live_source(f.source.clone(), RuntimeLiveProfile::NativeRls),
    )
    .unwrap();
    let error = RuntimeGraphqlComposer::new(f.db.clone(), "Query", Default::default())
        .unwrap()
        .install(module)
        .err()
        .unwrap();
    assert_eq!(error.0[0].code(), "unsupported_deleted_image_profile");
}
/// Overflow the subscriber's receiver while its delivery authorization is
/// paused, then let the authorization finish.
async fn lag_during_authorization(
    f: &Fixture,
    mut stream: BoxStream<'static, Response>,
) -> tokio::task::JoinHandle<(Option<Response>, BoxStream<'static, Response>)> {
    f.authority.pause.store(true, Ordering::SeqCst);
    f.emit("visible", RuntimeMutationAction::Update, None);
    let task = tokio::spawn(async move {
        let value = stream.next().await;
        (value, stream)
    });
    f.authority.entered.notified().await;
    for _ in 0..32 {
        f.emit("visible", RuntimeMutationAction::Update, None);
    }
    task
}
fn terminal_code(response: &Response) -> String {
    assert_eq!(response.data, graphql_orm::async_graphql::Value::Null);
    assert_eq!(response.errors.len(), 1);
    match response.errors[0].extensions.as_ref().unwrap().get("code") {
        Some(graphql_orm::async_graphql::Value::String(code)) => code.clone(),
        other => panic!("terminal error has no code: {other:?}"),
    }
}
// #387: lag can be caused by writes the subscriber may not see, so it does not
// end the stream when it is detected. The end is held until the stream's next
// independent authority tick, and nothing is delivered meanwhile.
#[tokio::test]
async fn overflow_during_authorization_closes_at_the_authority_tick_before_any_partial_payload() {
    // Use a 5 s authority tick so even a multi-second setup stall before
    // pausing Tokio time cannot place the tick inside the 300 ms hold check;
    // once paused, the tick advances in virtual time.
    let f = Fixture::with_recheck_interval(Duration::from_secs(5)).await;
    let mut stream = f.stream(LIVE).await;
    baseline(&f, &mut stream).await;
    let mut task = lag_during_authorization(&f, stream).await;
    // Pause Tokio time so the lag-hold and authority-tick window depend only
    // on virtual time, not runner load.
    tokio::time::pause();
    let resumed = tokio::time::Instant::now();
    f.authority.resume.notify_one();
    assert!(
        timeout(Duration::from_millis(300), &mut task)
            .await
            .is_err(),
        "lag must not end the stream before the authority tick"
    );
    let (response, mut stream) = timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        terminal_code(&response.unwrap()),
        "SUBSCRIPTION_CONTINUITY_LOST"
    );
    assert!(resumed.elapsed() < Duration::from_secs(6));
    assert!(stream.next().await.is_none());
    tokio::time::resume();
}
#[tokio::test]
async fn lag_of_a_revoked_subscriber_ends_denied_at_the_authority_tick() {
    let f = Fixture::new().await;
    let mut stream = f.stream(LIVE).await;
    baseline(&f, &mut stream).await;
    let task = lag_during_authorization(&f, stream).await;
    // Authority is lost while the lag end is held.
    f.authority.revoked.store(true, Ordering::SeqCst);
    f.authority.resume.notify_one();
    let (response, mut stream) = timeout(Duration::from_secs(10), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(terminal_code(&response.unwrap()), "authorization_denied");
    assert!(stream.next().await.is_none());
}
#[tokio::test]
async fn host_restart_revision_and_source_close_use_terminal_error_then_complete() {
    let f = Fixture::new().await;
    for signal in [
        RuntimeLiveEvent::ContinuityLost,
        RuntimeLiveEvent::SourceClosed,
    ] {
        let mut stream = f.stream(LIVE).await;
        baseline(&f, &mut stream).await;
        let code = if matches!(signal, RuntimeLiveEvent::ContinuityLost) {
            "SUBSCRIPTION_CONTINUITY_LOST"
        } else {
            "SUBSCRIPTION_SOURCE_CLOSED"
        };
        f.source.tx.send(signal).unwrap();
        let response = next(&mut stream).await;
        assert_eq!(response.data, graphql_orm::async_graphql::Value::Null);
        assert_eq!(response.errors.len(), 1);
        assert_eq!(
            response.errors[0]
                .extensions
                .as_ref()
                .unwrap()
                .get("code")
                .unwrap()
                .to_string(),
            format!("\"{code}\"")
        );
        assert!(stream.next().await.is_none());
    }
    let mut stream = f.stream(LIVE).await;
    baseline(&f, &mut stream).await;
    let mut definition = definition();
    definition.collections[0].description = Some("new revision".into());
    let revised = definition.validate().unwrap();
    let collection = revised
        .resolve_collection(&CollectionId::new("records").unwrap())
        .unwrap();
    let field = revised.resolve_field(&collection, &fid("id")).unwrap();
    let key = revised
        .runtime_key(
            &collection,
            &[(field, RuntimeValue::String("visible".into()))],
        )
        .unwrap();
    f.source
        .tx
        .send(RuntimeLiveEvent::Changed {
            key,
            action: RuntimeMutationAction::Update,
            preimage: None,
        })
        .unwrap();
    let response = next(&mut stream).await;
    assert_eq!(response.data, graphql_orm::async_graphql::Value::Null);
    assert_eq!(
        response.errors[0]
            .extensions
            .as_ref()
            .unwrap()
            .get("code")
            .unwrap()
            .to_string(),
        "\"SUBSCRIPTION_CONTINUITY_LOST\""
    );
    assert!(stream.next().await.is_none());
}
#[test]
fn declarations_validate_roundtrip_and_reuse_existing_physical_column() {
    let enabled = definition().validate().unwrap();
    let mut plain = definition();
    plain.collections[0].node_identity = None;
    plain.collections[0].live_subscriptions = None;
    let serialized = serde_json::to_string(&plain).unwrap();
    assert!(!serialized.contains("node_identity"));
    assert!(!serialized.contains("live_subscriptions"));
    let plain = plain.validate().unwrap();
    assert_eq!(
        plain.canonical_bytes(),
        serde_json::from_str::<RuntimeSchema>(&serialized)
            .unwrap()
            .validate()
            .unwrap()
            .canonical_bytes()
    );
    assert_ne!(plain.fingerprint(), enabled.fingerprint());
    assert_ne!(
        plain.structural_fingerprint(),
        enabled.structural_fingerprint()
    );
    assert_eq!(
        plain
            .physical_schema::<Backend>(Default::default())
            .unwrap()
            .stable_hash(),
        enabled
            .physical_schema::<Backend>(Default::default())
            .unwrap()
            .stable_hash()
    );
    assert_eq!(
        enabled.fingerprint(),
        serde_json::from_str::<RuntimeSchema>(&serde_json::to_string(enabled.schema()).unwrap())
            .unwrap()
            .validate()
            .unwrap()
            .fingerprint()
    );
    let mut bad = definition();
    bad.collections[0].node_identity = None;
    assert!(bad.validate().is_err());
    let mut bad = definition();
    bad.collections[0]
        .live_subscriptions
        .as_mut()
        .unwrap()
        .subscription_key_limit = 0;
    assert!(bad.validate().is_err());
    let mut bad = definition();
    bad.collections[0]
        .node_identity
        .as_mut()
        .unwrap()
        .version_field = fid("title");
    assert!(bad.validate().is_err());
}

struct Write(RuntimeProjection);
impl RuntimeWriteAuthority<Backend> for Write {
    fn authorize_intent<'a>(
        &'a self,
        _: RuntimeWriteIntent<'a>,
        _: &'a mut MutationContext<'_, Backend>,
    ) -> BoxFuture<'a, Result<RuntimeWriteGrant, RuntimeMutationError>> {
        Box::pin(async move { RuntimeWriteGrant::new(self.0.clone(), None) })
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
}
impl Fixture {
    async fn write(
        &self,
        key: &str,
        title: &str,
        expected: Option<i64>,
        rollback: bool,
    ) -> Result<RuntimeMutationEffect, Box<TransactionError>> {
        let projection = self
            .schema
            .resolve_projection(
                &self.collection(),
                &[
                    self.field("id"),
                    self.field("title"),
                    self.field("tenant"),
                    self.field("rowVersion"),
                ],
            )
            .unwrap();
        let expected = expected.map(|version| {
            self.schema
                .runtime_compare(
                    &self.collection(),
                    &self.field("rowVersion"),
                    RuntimeScalarOperator::Eq,
                    RuntimeValue::Integer(version),
                    Default::default(),
                )
                .unwrap()
        });
        let key = self.key(key);
        let request = self
            .schema
            .runtime_update_request(
                key.clone(),
                &[(self.field("title"), RuntimeValue::String(title.into()))],
                expected,
                Some(projection.clone()),
                Default::default(),
            )
            .unwrap();
        let source = self.source.clone();
        let environment = self.environment.clone();
        self.db
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let effect = tx
                        .mutate_runtime(&environment, &request, &Write(projection))
                        .await
                        .map_err(graphql_orm::graphql::errors::OrmPublicError::from)?;
                    let event = RuntimeLiveEvent::from_effect(environment.schema(), &effect)
                        .map_err(graphql_orm::graphql::errors::OrmPublicError::from)?;
                    tx.defer(move |_| async move {
                        let _ = source.tx.send(event);
                        Ok::<(), std::convert::Infallible>(())
                    });
                    if rollback {
                        return Err(graphql_orm::graphql::errors::OrmPublicError::forbidden());
                    }
                    Ok(effect)
                })
            })
            .await
            .map_err(Box::new)
    }
}
#[tokio::test]
async fn committed_writes_advance_versions_cas_refuses_and_rollback_never_delivers() {
    let f = Fixture::new().await;
    let mut stream = f.stream(LIVE).await;
    baseline(&f, &mut stream).await;
    assert!(
        f.write("visible", "rolled back", Some(1), true)
            .await
            .is_err()
    );
    no_delivery(&mut stream).await;
    let row = f.image("visible", &["id", "rowVersion"]).await;
    assert_eq!(
        row.value(&f.field("rowVersion")).unwrap(),
        &RuntimeValue::Integer(1)
    );
    let effect = f
        .write("visible", "committed", Some(1), false)
        .await
        .unwrap();
    assert_eq!(
        effect.staged().value(&f.field("rowVersion")).unwrap(),
        &RuntimeValue::Integer(2)
    );
    let response = next(&mut stream).await;
    assert!(response.errors.is_empty(), "{response:?}");
    let value = response.data.into_json().unwrap();
    assert_eq!(value["recordChanged"]["record"]["title"], "committed");
    assert_eq!(value["recordChanged"]["record"]["RecordVersion"], 2);
    assert!(f.write("visible", "stale", Some(1), false).await.is_err());
    no_delivery(&mut stream).await;
    let effect = f
        .write("visible", "committed", Some(2), false)
        .await
        .unwrap();
    assert_eq!(
        effect.staged().value(&f.field("rowVersion")).unwrap(),
        &RuntimeValue::Integer(3)
    );
    assert!(next(&mut stream).await.errors.is_empty());
    let error = f
        .schema
        .runtime_update_request(
            f.key("visible"),
            &[(f.field("rowVersion"), RuntimeValue::Integer(100))],
            None,
            None,
            Default::default(),
        )
        .err()
        .unwrap();
    assert_eq!(error.code(), RuntimeMutationErrorCode::FieldDenied);
    graphql_orm::sqlx::query(
        "UPDATE runtime_live_records SET rowversion=9223372036854775807 WHERE id='visible'",
    )
    .execute(f.db.pool())
    .await
    .unwrap();
    assert!(f.write("visible", "overflow", None, false).await.is_err());
    no_delivery(&mut stream).await;
    let unchanged = f.image("visible", &["id", "title", "rowVersion"]).await;
    assert_eq!(
        unchanged.value(&f.field("title")).unwrap(),
        &RuntimeValue::String("committed".into())
    );
    assert_eq!(
        unchanged.value(&f.field("rowVersion")).unwrap(),
        &RuntimeValue::Integer(i64::MAX)
    );
}
#[tokio::test]
async fn committed_collection_events_keep_key_order() {
    let f = Fixture::new().await;
    let mut stream = f.stream("subscription { recordChanged(keys:[\"visible\",\"other\"]) { id record { id title } } }").await;
    baseline(&f, &mut stream).await;
    f.write("visible", "first", Some(1), false).await.unwrap();
    f.write("other", "second", Some(1), false).await.unwrap();
    for expected in ["visible", "other"] {
        let response = next(&mut stream).await;
        assert!(response.errors.is_empty(), "{response:?}");
        assert_eq!(
            response.data.into_json().unwrap()["recordChanged"]["id"],
            expected
        );
    }
    no_delivery(&mut stream).await;
}

#[tokio::test]
async fn composite_identity_and_same_id_in_another_tenant_stay_bound_to_the_complete_key() {
    let mut definition = definition();
    definition.collections[0].primary_key = vec![fid("tenant"), fid("id")];
    let f = Fixture::with_definition(definition).await;
    graphql_orm::sqlx::query(
        "INSERT INTO runtime_live_records (id,title,tenant) VALUES ('visible','foreign','south')",
    )
    .execute(f.db.pool())
    .await
    .unwrap();
    let mut stream = f.stream("subscription { recordChanged(keys:[{tenant:\"north\",id:\"visible\"}]) { id key { tenant id } record { id title } } }").await;
    baseline(&f, &mut stream).await;
    let foreign = f
        .schema
        .runtime_key(
            &f.collection(),
            &[
                (f.field("tenant"), RuntimeValue::String("south".into())),
                (f.field("id"), RuntimeValue::String("visible".into())),
            ],
        )
        .unwrap();
    f.source
        .tx
        .send(RuntimeLiveEvent::Changed {
            key: foreign,
            action: RuntimeMutationAction::Update,
            preimage: None,
        })
        .unwrap();
    no_delivery(&mut stream).await;
    for (tenant, visible) in [("north", true), ("south", false)] {
        let id = graphql_orm::graphql::federation::encode_node_id(
            "Record",
            vec![tenant.into(), "visible".into()],
        );
        let response = f
            .api
            .execute(f.request(&format!(
                "{{ node(NodeId:{}) {{ NodeId ... on Record {{ id }} }} }}",
                serde_json::to_string(&id.0).unwrap()
            )))
            .await;
        assert!(response.errors.is_empty(), "{response:?}");
        assert_eq!(
            !response.data.into_json().unwrap()["node"].is_null(),
            visible
        );
    }
}

#[tokio::test]
async fn graphql_transport_ws_uses_next_error_then_complete_without_private_extensions() {
    use graphql_orm::async_graphql::{
        Data,
        http::{WebSocket, WebSocketProtocols as Protocols},
    };
    let f = Fixture::new().await;
    for (signal, code) in [
        (
            RuntimeLiveEvent::ContinuityLost,
            "SUBSCRIPTION_CONTINUITY_LOST",
        ),
        (RuntimeLiveEvent::SourceClosed, "SUBSCRIPTION_SOURCE_CLOSED"),
    ] {
        let (input, receiver) = graphql_orm::futures::channel::mpsc::unbounded::<Vec<u8>>();
        let fingerprint = f.schema.fingerprint();
        let authority = f.authority.clone();
        let mut socket = WebSocket::new(f.api.clone(), receiver, Protocols::GraphQLWS)
            .on_connection_init(move |_| async move {
                let mut data = Data::default();
                data.insert(RuntimeGraphqlRequest::<Backend>::new(
                    fingerprint,
                    authority,
                    None,
                    Default::default(),
                ));
                Ok(data)
            });
        input
            .unbounded_send(
                serde_json::to_vec(&serde_json::json!({"type":"connection_init"})).unwrap(),
            )
            .unwrap();
        let ack: serde_json::Value =
            serde_json::from_str(&socket.next().await.unwrap().unwrap_text()).unwrap();
        assert_eq!(ack["type"], "connection_ack");
        input
            .unbounded_send(
                serde_json::to_vec(
                    &serde_json::json!({"type":"subscribe","id":"wire","payload":{"query": LIVE}}),
                )
                .unwrap(),
            )
            .unwrap();
        tokio::select! { value = socket.next() => panic!("unexpected registration frame: {value:?}"), () = f.source.subscribed.notified() => {} }
        f.emit("visible", RuntimeMutationAction::Update, None);
        let baseline: serde_json::Value =
            serde_json::from_str(&socket.next().await.unwrap().unwrap_text()).unwrap();
        assert_eq!(baseline["type"], "next");
        assert_eq!(
            baseline["payload"]["data"]["recordChanged"]["record"]["id"],
            "visible"
        );
        f.source.tx.send(signal).unwrap();
        let terminal: serde_json::Value =
            serde_json::from_str(&socket.next().await.unwrap().unwrap_text()).unwrap();
        assert_eq!(terminal["type"], "next");
        assert!(terminal["payload"]["data"].is_null());
        assert_eq!(terminal["payload"]["errors"].as_array().unwrap().len(), 1);
        assert_eq!(
            terminal["payload"]["errors"][0]["extensions"],
            serde_json::json!({"code":code})
        );
        let complete: serde_json::Value =
            serde_json::from_str(&socket.next().await.unwrap().unwrap_text()).unwrap();
        assert_eq!(complete, serde_json::json!({"id":"wire","type":"complete"}));
    }
}

#[derive(
    graphql_orm::GraphQLEntity,
    graphql_orm::GraphQLOperations,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql_entity(
    table = "runtime_live_derived",
    plural = "DerivedRecords",
    node_id,
    auth = "none"
)]
struct Record {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    title: String,
    tenant: String,
    #[graphql_orm(version = "managed", default = "0")]
    row_version: i64,
}
struct ParityQuery;
#[graphql_orm::async_graphql::Object]
impl ParityQuery {
    async fn record(&self) -> Record {
        Record {
            id: "visible".into(),
            title: "initial".into(),
            tenant: "north".into(),
            row_version: 1,
        }
    }
}
#[tokio::test]
#[cfg(not(any(
    graphql_orm_field_case = "pascal",
    graphql_orm_field_case = "snake",
    graphql_orm_resolver_case = "pascal",
    graphql_orm_resolver_case = "snake",
    graphql_orm_argument_case = "pascal",
    graphql_orm_argument_case = "snake"
)))]
async fn derived_and_runtime_share_identity_version_and_changed_client_shapes() {
    let f = Fixture::new().await;
    let derived = graphql_orm::async_graphql::Schema::build(
        ParityQuery,
        graphql_orm::async_graphql::EmptyMutation,
        RecordSubscriptions,
    )
    .data(f.db.clone())
    .finish();
    let response = derived
        .execute("{ record { NodeId RecordVersion id } }")
        .await;
    assert!(response.errors.is_empty(), "{response:?}");
    let expected = response.data.into_json().unwrap()["record"].clone();
    let response = f.api.execute(f.request("{ records(where:{id:{eq:\"visible\"}}) { edges { node { NodeId RecordVersion id } } } }")).await;
    assert!(response.errors.is_empty(), "{response:?}");
    assert_eq!(
        response.data.into_json().unwrap()["records"]["edges"][0]["node"],
        expected
    );
    for field in [
        "NodeId: ID!",
        "RecordVersion: Int!",
        "id: String!",
        "action: ChangeAction!",
        "changeKind: ChangeKind!",
        "record: Record",
        "keys: [String!]",
    ] {
        assert!(f.api.sdl().contains(field), "runtime lacks {field}");
        assert!(derived.sdl().contains(field), "derived lacks {field}");
    }
}

#[tokio::test]
async fn node_aliases_and_lists_share_global_admission_and_preserve_missing_nulls() {
    let f = Fixture::new().await;
    let a = graphql_orm::graphql::federation::encode_node_id("Record", vec!["visible".into()]);
    let b = graphql_orm::graphql::federation::encode_node_id("Record", vec!["other".into()]);
    let query = format!(
        "{{ a:node(NodeId:{}) {{ ...on Record {{ id }} }} b:node(NodeId:{}) {{ ...on Record {{ id }} }} records {{ totalCount }} }}",
        serde_json::to_string(&a.0).unwrap(),
        serde_json::to_string(&b.0).unwrap()
    );
    let response = f.api.execute(f.request(&query)).await;
    assert!(response.errors.is_empty(), "{response:?}");
    let data = response.data.into_json().unwrap();
    assert_eq!(data["a"]["id"], "visible");
    assert_eq!(data["b"]["id"], "other");
    assert_eq!(data["records"]["totalCount"], "2");
    f.authority.purposes.lock().unwrap().clear();
    let limits = RuntimeGraphqlLimits {
        max_statements: 1,
        ..Default::default()
    };
    let response = f
        .api
        .execute(
            Request::new(query).data(RuntimeGraphqlRequest::<Backend>::new(
                f.schema.fingerprint(),
                f.authority.clone(),
                None,
                limits,
            )),
        )
        .await;
    assert_eq!(response.data, graphql_orm::async_graphql::Value::Null);
    assert!(!response.errors.is_empty());
    assert!(
        f.authority.purposes.lock().unwrap().is_empty(),
        "admission precedes grants and I/O"
    );
}
#[tokio::test]
async fn repeated_event_field_aliases_are_bounded_before_any_payload_is_released() {
    let f = Fixture::new().await;
    let fields = (0..100)
        .map(|index| format!("a{index}:title"))
        .collect::<Vec<_>>()
        .join(" ");
    let query = format!(
        "subscription {{ recordChanged(keys:[\"visible\"]) {{ id record {{ id {fields} }} }} }}"
    );
    let limits = RuntimeGraphqlLimits {
        max_response_bytes: 10_000,
        ..Default::default()
    };
    let mut stream = f
        .api
        .execute_stream(
            Request::new(query).data(RuntimeGraphqlRequest::<Backend>::new(
                f.schema.fingerprint(),
                f.authority.clone(),
                None,
                limits,
            )),
        )
        .boxed();
    tokio::select! { response = stream.next() => panic!("unexpected registration frame: {response:?}"), () = f.source.subscribed.notified() => {} }
    f.emit("visible", RuntimeMutationAction::Update, None);
    let response = next(&mut stream).await;
    assert!(response.errors.is_empty(), "{response:?}");
    assert_eq!(
        response.data.into_json().unwrap()["recordChanged"]["record"]["a0"],
        "initial"
    );
    f.write("visible", &"large".repeat(100), Some(1), false)
        .await
        .unwrap();
    let response = next(&mut stream).await;
    assert_eq!(response.data, graphql_orm::async_graphql::Value::Null);
    assert_eq!(
        response.errors[0]
            .extensions
            .as_ref()
            .unwrap()
            .get("code")
            .unwrap()
            .to_string(),
        "\"SUBSCRIPTION_CONTINUITY_LOST\""
    );
    assert!(stream.next().await.is_none());
}
#[tokio::test]
async fn missing_subscribed_key_stays_quiet_after_positive_baseline() {
    let f = Fixture::new().await;
    let mut stream = f.stream("subscription { recordChanged(keys:[\"visible\",\"missing\"]) { id record { id title } } }").await;
    baseline(&f, &mut stream).await;
    f.emit("missing", RuntimeMutationAction::Update, None);
    no_delivery(&mut stream).await;
}

#[tokio::test]
async fn a_delete_event_reloads_a_recreated_row_instead_of_releasing_an_old_image() {
    let f = Fixture::new().await;
    let mut stream = f.stream(LIVE).await;
    baseline(&f, &mut stream).await;
    let image = f
        .image("visible", &["id", "title", "tenant", "rowVersion"])
        .await;
    graphql_orm::sqlx::query("DELETE FROM runtime_live_records WHERE id='visible'")
        .execute(f.db.pool())
        .await
        .unwrap();
    graphql_orm::sqlx::query("INSERT INTO runtime_live_records (id,title,tenant) VALUES ('visible','replacement','north')").execute(f.db.pool()).await.unwrap();
    f.authority.allow_delete.store(true, Ordering::SeqCst);
    f.emit("visible", RuntimeMutationAction::Delete, Some(image));
    let response = next(&mut stream).await;
    assert!(response.errors.is_empty(), "{response:?}");
    assert_eq!(
        response.data.into_json().unwrap()["recordChanged"]["record"]["title"],
        "replacement"
    );
}
#[tokio::test]
async fn native_profile_keeps_current_reads_but_never_releases_deleted_images() {
    let mut definition = definition();
    definition.collections[0]
        .live_subscriptions
        .as_mut()
        .unwrap()
        .deleted_images = false;
    let mut f = Fixture::with_definition(definition).await;
    let module = RuntimeGraphqlModule::compile(
        f.schema.clone(),
        RuntimeGraphqlOptions::default()
            .with_legacy_int_identities()
            .with_cursor_profile(RuntimeCursorProfile::Unprotected)
            .with_live_source(f.source.clone(), RuntimeLiveProfile::NativeRls),
    )
    .unwrap();
    f.api = RuntimeGraphqlComposer::new(f.db.clone(), "Query", Default::default())
        .unwrap()
        .install(module)
        .unwrap()
        .finish()
        .unwrap();
    let mut stream = f.stream(LIVE).await;
    baseline(&f, &mut stream).await;
    let image = f
        .image("visible", &["id", "title", "tenant", "rowVersion"])
        .await;
    graphql_orm::sqlx::query(
        "UPDATE runtime_live_records SET title='queued',rowversion=rowversion+1 WHERE id='visible'",
    )
    .execute(f.db.pool())
    .await
    .unwrap();
    let deleted = f
        .image("visible", &["id", "title", "tenant", "rowVersion"])
        .await;
    f.authority.allow_delete.store(true, Ordering::SeqCst);
    graphql_orm::sqlx::query("DELETE FROM runtime_live_records WHERE id='visible'")
        .execute(f.db.pool())
        .await
        .unwrap();
    f.emit("visible", RuntimeMutationAction::Update, Some(image));
    no_delivery(&mut stream).await;
    f.emit("visible", RuntimeMutationAction::Delete, Some(deleted));
    no_delivery(&mut stream).await;
}

#[tokio::test]
async fn numeric_uuid_and_boolean_node_keys_use_the_shared_canonical_wire_values() {
    for (kind, key, raw) in [
        (
            RuntimeValueKind::Integer,
            serde_json::json!(1),
            serde_json::json!("1"),
        ),
        (
            RuntimeValueKind::Uuid,
            serde_json::json!("11111111-1111-4111-8111-111111111111"),
            serde_json::json!("11111111-1111-4111-8111-111111111111"),
        ),
        (
            RuntimeValueKind::Boolean,
            serde_json::json!(true),
            serde_json::json!(true),
        ),
    ] {
        let mut definition = definition();
        definition.collections[0].fields[0].value_kind = kind;
        let f = Fixture::with_definition(definition).await;
        let id = graphql_orm::graphql::federation::encode_node_id("Record", vec![key.clone()]);
        let response = f
            .api
            .execute(f.request(&format!(
                "{{ node(NodeId:{}) {{ NodeId ...on Record {{ id }} }} }}",
                serde_json::to_string(&id.0).unwrap()
            )))
            .await;
        assert!(response.errors.is_empty(), "{response:?}");
        let data = response.data.into_json().unwrap();
        assert_eq!(data["node"]["id"], raw);
        assert_eq!(data["node"]["NodeId"], id.0);
        let mut stream = f
            .stream(&format!(
                "subscription {{ recordChanged(keys:[{key}]) {{ id record {{ id NodeId }} }} }}"
            ))
            .await;
        let value = match kind {
            RuntimeValueKind::Integer => RuntimeValue::Integer(1),
            RuntimeValueKind::Uuid => RuntimeValue::Uuid(
                graphql_orm::uuid::Uuid::parse_str(key.as_str().unwrap()).unwrap(),
            ),
            RuntimeValueKind::Boolean => RuntimeValue::Boolean(true),
            _ => unreachable!(),
        };
        f.source
            .tx
            .send(RuntimeLiveEvent::Changed {
                key: f
                    .schema
                    .runtime_key(&f.collection(), &[(f.field("id"), value)])
                    .unwrap(),
                action: RuntimeMutationAction::Update,
                preimage: None,
            })
            .unwrap();
        let response = next(&mut stream).await;
        assert!(response.errors.is_empty(), "{response:?}");
        let data = response.data.into_json().unwrap();
        assert_eq!(data["recordChanged"]["id"], key);
        assert_eq!(data["recordChanged"]["record"]["id"], raw);
    }
}
struct Producer {
    schema: Arc<ValidatedRuntimeSchema>,
    source: Arc<Source>,
}
impl RuntimeMutationHook<Backend> for Producer {
    fn before_commit<'a>(
        &'a self,
        tx: &'a mut MutationContext<'_, Backend>,
        effect: &'a RuntimeMutationEffect,
    ) -> BoxFuture<'a, Result<(), RuntimeMutationError>> {
        Box::pin(async move {
            let event = RuntimeLiveEvent::from_effect(&self.schema, effect)?;
            let source = self.source.clone();
            tx.defer(move |_| async move {
                let _ = source.tx.send(event);
                Ok::<(), std::convert::Infallible>(())
            });
            Ok(())
        })
    }
}
#[tokio::test]
async fn graphql_mutations_serve_identity_and_managed_versions_and_publish_after_commit() {
    let mut definition = definition();
    definition.collections[0]
        .fields
        .iter_mut()
        .find(|field| field.id == fid("rowVersion"))
        .unwrap()
        .default = None;
    let f = Fixture::with_definition(definition).await;
    let fields = [
        (f.field("id"), RuntimeValue::String("created".into())),
        (f.field("tenant"), RuntimeValue::String("north".into())),
    ];
    let create = |fields: &[_]| {
        f.schema
            .runtime_create_request(&f.collection(), fields, None, Default::default())
    };
    assert_eq!(
        create(&fields).err().unwrap().code(),
        RuntimeMutationErrorCode::MissingRequired
    );
    let mut fields = fields.to_vec();
    fields.push((f.field("title"), RuntimeValue::String("fresh".into())));
    fields.push((f.field("rowVersion"), RuntimeValue::Integer(42)));
    assert_eq!(
        create(&fields).err().unwrap().code(),
        RuntimeMutationErrorCode::FieldDenied
    );
    let match_profile = if Backend::DIALECT == DatabaseBackend::Sqlite {
        RuntimeMatchProfile::SqliteBinaryCanonical
    } else {
        RuntimeMatchProfile::PostgresCUtf8
    };
    let module = RuntimeGraphqlModule::compile(
        f.schema.clone(),
        RuntimeGraphqlOptions::default()
            .with_legacy_int_identities()
            .with_cursor_profile(RuntimeCursorProfile::Unprotected)
            .with_mutations(Default::default())
            .with_live_source(
                f.source.clone(),
                RuntimeLiveProfile::ApplicationPolicy { match_profile },
            ),
    )
    .unwrap();
    let api = RuntimeGraphqlComposer::new(f.db.clone(), "Query", Default::default())
        .unwrap()
        .mutation_root("Mutation")
        .unwrap()
        .install(module)
        .unwrap()
        .finish()
        .unwrap();
    assert!(
        !api.sdl()
            .split("input CreateRecordInput {")
            .nth(1)
            .unwrap()
            .split('}')
            .next()
            .unwrap()
            .contains("rowVersion")
    );
    let projection = f
        .schema
        .resolve_projection(
            &f.collection(),
            &[
                f.field("id"),
                f.field("tenant"),
                f.field("title"),
                f.field("rowVersion"),
            ],
        )
        .unwrap();
    let request = |query| {
        Request::new(query)
            .variables(graphql_orm::async_graphql::Variables::from_json(
                serde_json::json!({"schema":f.schema.fingerprint().to_string()}),
            ))
            .data(
                RuntimeGraphqlRequest::<Backend>::new(
                    f.schema.fingerprint(),
                    f.authority.clone(),
                    None,
                    Default::default(),
                )
                .with_mutation_environment(f.environment.clone())
                .with_write_authority(Arc::new(Write(projection.clone())))
                .with_mutation_hook(Arc::new(Producer {
                    schema: f.schema.clone(),
                    source: f.source.clone(),
                })),
            )
    };
    let mut stream = f.stream("subscription { recordChanged(keys:[\"created\"]) { action id record { id title NodeId RecordVersion } } }").await;
    let create_record = request(
        "mutation($schema:String!){createRecord(expectedSchema:$schema,input:{id:\"created\",title:\"fresh\",tenant:\"north\"}){record{id tenant NodeId RecordVersion}}}",
    );
    let (response, event) = tokio::join!(
        async {
            let response = api.execute(create_record).await;
            assert!(response.errors.is_empty(), "{response:?}");
            response
        },
        next(&mut stream)
    );
    let data = response.data.into_json().unwrap();
    assert_eq!(data["createRecord"]["record"]["RecordVersion"], 1);
    assert_eq!(
        data["createRecord"]["record"]["NodeId"],
        graphql_orm::graphql::federation::encode_node_id("Record", vec!["created".into()]).0
    );
    assert!(event.errors.is_empty(), "{event:?}");
    assert_eq!(
        event.data.into_json().unwrap()["recordChanged"]["record"]["title"],
        "fresh"
    );
    let update = "mutation($schema:String!){updateRecord(expectedSchema:$schema,key:{id:\"created\"},input:{title:\"updated\"},expected:{rowVersion:{eq:\"1\"}}){record{id tenant NodeId RecordVersion}}}";
    let response = api.execute(request(update)).await;
    assert!(response.errors.is_empty(), "{response:?}");
    assert_eq!(
        response.data.into_json().unwrap()["updateRecord"]["record"]["RecordVersion"],
        2
    );
    assert!(next(&mut stream).await.errors.is_empty());
    assert!(!api.execute(request(update)).await.errors.is_empty());
    no_delivery(&mut stream).await;
}

#[tokio::test]
async fn revocation_and_row_restriction_changes_after_the_first_grant_never_release_prepared_data()
{
    let f = Fixture::new().await;
    let mut stream = f.stream(LIVE).await;
    baseline(&f, &mut stream).await;
    f.authority.revoke_after_grant.store(true, Ordering::SeqCst);
    f.emit("visible", RuntimeMutationAction::Update, None);
    no_delivery(&mut stream).await;
    f.authority.revoked.store(false, Ordering::SeqCst);
    let mut stream = f.stream(LIVE).await;
    baseline(&f, &mut stream).await;
    f.authority
        .move_scope_after_grant
        .store(true, Ordering::SeqCst);
    f.emit("visible", RuntimeMutationAction::Update, None);
    let response = next(&mut stream).await;
    assert_eq!(response.data, graphql_orm::async_graphql::Value::Null);
    assert_eq!(
        response.errors[0]
            .extensions
            .as_ref()
            .unwrap()
            .get("code")
            .unwrap()
            .to_string(),
        "\"SUBSCRIPTION_CONTINUITY_LOST\""
    );
    assert!(stream.next().await.is_none());
}
#[tokio::test]
async fn deleted_image_permission_is_rechecked_at_the_release_fence() {
    let f = Fixture::new().await;
    let mut stream = f.stream(LIVE).await;
    baseline(&f, &mut stream).await;
    let image = f
        .image("visible", &["id", "title", "tenant", "rowVersion"])
        .await;
    graphql_orm::sqlx::query("DELETE FROM runtime_live_records WHERE id='visible'")
        .execute(f.db.pool())
        .await
        .unwrap();
    f.authority.allow_delete.store(true, Ordering::SeqCst);
    f.authority
        .revoke_image_after_check
        .store(true, Ordering::SeqCst);
    f.emit("visible", RuntimeMutationAction::Delete, Some(image));
    no_delivery(&mut stream).await;
}

#[derive(Default)]
struct CursorProbe(std::sync::atomic::AtomicUsize);
impl RuntimeCursorProtector for CursorProbe {
    fn seal<'a>(
        &'a self,
        _: &'a RuntimeCursorContext,
        _: &'a str,
        limits: RuntimeCursorProtectionLimits,
    ) -> BoxFuture<'a, Result<RuntimeSealedCursor, RuntimeCursorProtectionError>> {
        Box::pin(async move {
            self.0.fetch_add(1, Ordering::SeqCst);
            // A test sentinel, never a production encryption implementation.
            RuntimeSealedCursor::new("probe", vec![17; 32], limits)
        })
    }
    fn open<'a>(
        &'a self,
        _: &'a RuntimeCursorContext,
        _: &'a str,
        _: &'a [u8],
        _: RuntimeCursorProtectionLimits,
    ) -> BoxFuture<'a, Result<String, RuntimeCursorProtectionError>> {
        Box::pin(async { Err(RuntimeCursorProtectionError::InvalidCursor) })
    }
}
#[tokio::test]
async fn nested_point_and_live_cursors_use_final_composer_protection() {
    let mut definition = definition();
    definition.collections[0]
        .live_subscriptions
        .as_mut()
        .unwrap()
        .deleted_images = false;
    definition.collections[0].relations.push(RuntimeRelation {
        id: RelationId::new("self").unwrap(),
        api_name: "related".into(),
        target: CollectionId::new("records").unwrap(),
        key_pairs: vec![RelationKeyPair {
            source: fid("id"),
            target: fid("id"),
        }],
        cardinality: RelationCardinality::Many,
        enforce_foreign_key: false,
        on_delete: None,
        join: None,
        description: None,
        classification: None,
        export: None,
    });
    let mut f = Fixture::with_definition(definition).await;
    let protector = Arc::new(CursorProbe::default());
    let initial_protector = Arc::new(CursorProbe::default());
    let module = RuntimeGraphqlModule::compile(
        f.schema.clone(),
        RuntimeGraphqlOptions::default()
            .with_legacy_int_identities()
            .with_relation_filters()
            .with_live_source(f.source.clone(), RuntimeLiveProfile::NativeRls),
    )
    .unwrap();
    f.api = RuntimeGraphqlComposer::new(f.db.clone(), "Query", Default::default())
        .unwrap()
        .cursor_protection(
            initial_protector.clone(),
            RuntimeCursorAudience::new("runtime-live-initial").unwrap(),
            Default::default(),
        )
        .unwrap()
        .install(module)
        .unwrap()
        .cursor_protection(
            protector.clone(),
            RuntimeCursorAudience::new("runtime-live-test").unwrap(),
            Default::default(),
        )
        .unwrap()
        .finish()
        .unwrap();
    let id = graphql_orm::graphql::federation::encode_node_id(
        "Record",
        vec![serde_json::json!("visible")],
    )
    .0;
    let simple = f
        .api
        .execute(f.request(&format!("{{ node(NodeId: \"{id}\") {{ NodeId }} }}")))
        .await;
    assert!(simple.errors.is_empty(), "{simple:?}");
    assert_ne!(simple.data, graphql_orm::async_graphql::Value::Null);
    assert_eq!(
        protector.0.load(Ordering::SeqCst),
        0,
        "point roots have no page cursor"
    );
    let scoped = |query: String| {
        Request::new(query).data(
            RuntimeGraphqlRequest::<Backend>::new(
                f.schema.fingerprint(),
                f.authority.clone(),
                None,
                Default::default(),
            )
            .with_cursor_scope("trusted-test"),
        )
    };
    let selection = r#"related(where:{related:{some:{id:{eq:"visible"}}}},first:1) { edges { cursor node { id } } }"#;
    let nested = f
        .api
        .execute(scoped(format!(
            "{{ node(NodeId: \"{id}\") {{ ... on Record {{ {selection} }} }} }}"
        )))
        .await;
    assert!(nested.errors.is_empty(), "{nested:?}");
    let after_node = protector.0.load(Ordering::SeqCst);
    assert!(
        after_node > 0,
        "nested node connections must seal their cursors"
    );
    let query = format!(
        "subscription {{ recordChanged(keys:[\"visible\"]) {{ id record {{ {selection} }} }} }}"
    );
    let mut stream = f.api.execute_stream(scoped(query.clone())).boxed();
    tokio::select! { response = stream.next() => panic!("unexpected registration frame {response:?}"), () = f.source.subscribed.notified() => {} }
    f.emit("visible", RuntimeMutationAction::Update, None);
    let response = next(&mut stream).await;
    assert!(response.errors.is_empty(), "{response:?}");
    assert_eq!(
        response.data.into_json().unwrap()["recordChanged"]["id"],
        "visible"
    );
    assert!(
        protector.0.load(Ordering::SeqCst) > after_node,
        "live nested cursors must use final composer protection"
    );
    let refused = f
        .api
        .execute_stream(f.request(&query))
        .next()
        .await
        .unwrap();
    assert!(!refused.errors.is_empty());
    assert_eq!(
        refused.data,
        graphql_orm::async_graphql::Value::Null,
        "a missing trusted cursor scope cannot deliver data"
    );
    assert_eq!(
        initial_protector.0.load(Ordering::SeqCst),
        0,
        "replaced protection must never serve a cursor"
    );
    let checks = f.authority.operation_checks.lock().unwrap();
    for origin in [
        RuntimeReadPurpose::NodeLookup,
        RuntimeReadPurpose::SubscriptionRegistration,
        RuntimeReadPurpose::SubscriptionDelivery,
    ] {
        assert!(
            checks.iter().any(|(purpose, operation)| matches!(
                purpose,
                RuntimeReadPurpose::RelationFilter(_)
            ) && *operation == origin),
            "relation-filter checks lost their originating purpose: {origin:?}"
        );
    }
}

#[tokio::test]
async fn opting_into_existing_version_storage_is_an_owned_migration_noop() {
    let f = Fixture::new().await;
    let mut legacy = f.schema.schema().clone();
    legacy.collections[0].node_identity = None;
    legacy.collections[0].live_subscriptions = None;
    let json = serde_json::to_string(&legacy).unwrap();
    let legacy = Arc::new(legacy.validate().unwrap());
    let ownership = ManagedTableSet::new(["runtime_live_records".into()]).unwrap();
    for (label, schema) in [("existing-column", &legacy), ("node-opt-in", &f.schema)] {
        let target = schema
            .physical_schema::<Backend>(Default::default())
            .unwrap();
        let plan =
            f.db.schema()
                .plan_owned_migration(
                    label,
                    "existing version column",
                    &target,
                    &ownership,
                    PlanOptions::strict(),
                )
                .await
                .unwrap();
        assert!(
            plan.steps().is_empty(),
            "opt-in must not add or rewrite physical columns: {plan:?}"
        );
    }
    let from_legacy_json = Arc::new(
        serde_json::from_str::<RuntimeSchema>(&json)
            .unwrap()
            .validate()
            .unwrap(),
    );
    assert_eq!(legacy.canonical_bytes(), from_legacy_json.canonical_bytes());
    let compose = |schema, options| {
        RuntimeGraphqlComposer::new(f.db.clone(), "Query", Default::default())
            .unwrap()
            .install(RuntimeGraphqlModule::compile(schema, options).unwrap())
            .unwrap()
            .finish_with_semantic_catalog()
            .unwrap()
    };
    let (before, before_catalog) = compose(
        legacy,
        RuntimeGraphqlOptions::default().with_cursor_profile(RuntimeCursorProfile::Unprotected),
    );
    // Merely wiring an available source cannot change a collection's opt-out artifacts.
    let (after, after_catalog) = compose(
        from_legacy_json,
        RuntimeGraphqlOptions::default()
            .with_legacy_int_identities()
            .with_cursor_profile(RuntimeCursorProfile::Unprotected)
            .with_live_source(f.source.clone(), RuntimeLiveProfile::NativeRls),
    );
    assert_eq!(before.sdl().as_bytes(), after.sdl().as_bytes());
    assert_eq!(
        serde_json::to_vec(&before_catalog).unwrap(),
        serde_json::to_vec(&after_catalog).unwrap()
    );
    assert!(!after.sdl().contains("interface Node"));
    assert!(!after.sdl().contains("RecordVersion"));
}

#[tokio::test]
async fn composite_numeric_live_keys_share_mutation_inputs_including_create_only() {
    let mut definition = definition();
    definition.collections[0].fields[0].value_kind = RuntimeValueKind::Integer;
    definition.collections[0].primary_key = vec![fid("tenant"), fid("id")];
    definition.collections[0]
        .live_subscriptions
        .as_mut()
        .unwrap()
        .deleted_images = false;
    let mut f = Fixture::with_definition(definition).await;
    for update_delete in [true, false] {
        let mut mutations = RuntimeGraphqlMutationOptions::default();
        mutations.update = update_delete;
        mutations.delete = update_delete;
        let module = RuntimeGraphqlModule::compile(
            f.schema.clone(),
            RuntimeGraphqlOptions::default()
                .with_legacy_int_identities()
                .with_cursor_profile(RuntimeCursorProfile::Unprotected)
                .with_mutations(mutations)
                .with_live_source(f.source.clone(), RuntimeLiveProfile::NativeRls),
        )
        .unwrap();
        f.api = RuntimeGraphqlComposer::new(f.db.clone(), "Query", Default::default())
            .unwrap()
            .mutation_root("Mutation")
            .unwrap()
            .install(module)
            .unwrap()
            .finish_with_semantic_catalog()
            .unwrap()
            .0;
        let query = "subscription { recordChanged(keys:[{tenant:\"north\",id:1}]) { id key { tenant id } record { id } } }";
        let mut stream = f.stream(query).await;
        let key = |id| {
            f.schema
                .runtime_key(
                    &f.collection(),
                    &[
                        (f.field("tenant"), RuntimeValue::String("north".into())),
                        (f.field("id"), RuntimeValue::Integer(id)),
                    ],
                )
                .unwrap()
        };
        f.source
            .tx
            .send(RuntimeLiveEvent::Changed {
                key: key(1),
                action: RuntimeMutationAction::Update,
                preimage: None,
            })
            .unwrap();
        let response = next(&mut stream).await;
        assert!(response.errors.is_empty(), "{response:?}");
        let data = response.data.into_json().unwrap();
        assert_eq!(data["recordChanged"]["key"]["id"], 1);
        assert_eq!(data["recordChanged"]["record"]["id"], "1");
        f.source
            .tx
            .send(RuntimeLiveEvent::Changed {
                key: key(2),
                action: RuntimeMutationAction::Update,
                preimage: None,
            })
            .unwrap();
        no_delivery(&mut stream).await;
    }
}

// #528 (4): a browser reads a JSON number as a double, so a 64-bit key or
// version above 2^53 arrives changed. They are served as strings by default.
#[tokio::test]
async fn int64_identities_are_strings_by_default_and_int_only_on_legacy_opt_out() {
    const BIG: i64 = 9_007_199_254_740_993; // 2^53 + 1
    for composite in [false, true] {
        let mut definition = definition();
        definition.collections[0].fields[0].value_kind = RuntimeValueKind::Integer;
        if composite {
            definition.collections[0].primary_key = vec![fid("tenant"), fid("id")];
        }
        definition.collections[0]
            .live_subscriptions
            .as_mut()
            .unwrap()
            .deleted_images = false;
        let mut f = Fixture::with_definition(definition).await;
        graphql_orm::sqlx::query(&format!(
            "INSERT INTO runtime_live_records (id,title,tenant) VALUES ({BIG},'big','north')"
        ))
        .execute(f.db.pool())
        .await
        .unwrap();
        let key = if composite {
            f.schema
                .runtime_key(
                    &f.collection(),
                    &[
                        (f.field("tenant"), RuntimeValue::String("north".into())),
                        (f.field("id"), RuntimeValue::Integer(BIG)),
                    ],
                )
                .unwrap()
        } else {
            f.schema
                .runtime_key(
                    &f.collection(),
                    &[(f.field("id"), RuntimeValue::Integer(BIG))],
                )
                .unwrap()
        };
        for strings in [false, true] {
            // Strings are the default; the legacy `Int` form is an opt-out.
            let mut options = RuntimeGraphqlOptions::default()
                .with_cursor_profile(RuntimeCursorProfile::Unprotected)
                .with_mutations(RuntimeGraphqlMutationOptions::default())
                .with_live_source(f.source.clone(), RuntimeLiveProfile::NativeRls);
            if !strings {
                options = options.with_legacy_int_identities();
            }
            let module = RuntimeGraphqlModule::compile(f.schema.clone(), options).unwrap();
            let (api, catalog) =
                RuntimeGraphqlComposer::new(f.db.clone(), "Query", Default::default())
                    .unwrap()
                    .mutation_root("Mutation")
                    .unwrap()
                    .install(module)
                    .unwrap()
                    .finish_with_semantic_catalog()
                    .unwrap();
            catalog.validate().unwrap();
            f.api = api;
            let sdl = f.api.sdl();
            let scalar = if strings { "RuntimeInt64" } else { "Int" };
            assert!(sdl.contains(&format!("RecordVersion: {scalar}!")), "{sdl}");
            // Descriptions sit between names and types, so compare the SDL
            // without them and without whitespace.
            let compact = sdl
                .split("\"\"\"")
                .step_by(2)
                .collect::<String>()
                .split_whitespace()
                .collect::<String>();
            let keys_type = if composite { "RecordKeyInput" } else { scalar };
            assert!(
                compact.contains(&format!("recordChanged(keys:[{keys_type}!])")),
                "{sdl}"
            );
            let key_input = compact
                .split("inputRecordKeyInput{")
                .nth(1)
                .and_then(|rest| rest.split('}').next())
                .unwrap()
                .to_owned();
            assert!(key_input.contains(&format!("id:{scalar}!")), "{key_input}");
            let catalog = serde_json::to_string(&catalog).unwrap();
            assert_eq!(
                catalog.contains(r#""field_name":"RecordVersion","description":"Managed record version advanced by every runtime write","type_ref":{"shape":"named","name":"RuntimeInt64""#),
                strings,
                "{catalog}"
            );

            let literal = |quoted: bool| {
                let id = if quoted {
                    format!("\"{BIG}\"")
                } else {
                    BIG.to_string()
                };
                if composite {
                    format!("{{tenant:\"north\",id:{id}}}")
                } else {
                    id
                }
            };
            let selection = if composite {
                "id key { tenant id } record { id RecordVersion }"
            } else {
                "id record { id RecordVersion }"
            };
            let subscribe = |quoted: bool| {
                format!(
                    "subscription {{ recordChanged(keys:[{}]) {{ {selection} }} }}",
                    literal(quoted)
                )
            };
            // The other wire form is refused as input.
            let refused = f
                .api
                .execute_stream(f.request(&subscribe(!strings)))
                .boxed()
                .next()
                .await
                .unwrap();
            assert!(!refused.errors.is_empty(), "{refused:?}");

            let mut stream = f.stream(&subscribe(strings)).await;
            f.source
                .tx
                .send(RuntimeLiveEvent::Changed {
                    key: key.clone(),
                    action: RuntimeMutationAction::Update,
                    preimage: None,
                })
                .unwrap();
            let response = next(&mut stream).await;
            assert!(response.errors.is_empty(), "{response:?}");
            let data = response.data.into_json().unwrap();
            let event = &data["recordChanged"];
            let (expected_key, expected_version) = if strings {
                (serde_json::json!(BIG.to_string()), serde_json::json!("1"))
            } else {
                (serde_json::json!(BIG), serde_json::json!(1))
            };
            if composite {
                assert_eq!(event["key"]["id"], expected_key, "{event}");
            } else {
                assert_eq!(event["id"], expected_key, "{event}");
            }
            // Ordinary integer fields were strings already.
            assert_eq!(event["record"]["id"], BIG.to_string());
            assert_eq!(event["record"]["RecordVersion"], expected_version);
        }
    }
}

#[tokio::test]
async fn registration_admits_all_initial_key_reads_before_authority_or_io() {
    let f = Fixture::new().await;
    let mut stream = f.stream(LIVE).await;
    baseline(&f, &mut stream).await;
    f.authority.purposes.lock().unwrap().clear();
    let budget = RuntimeGraphqlLimits {
        max_statements: 1,
        ..Default::default()
    };
    let response = f
        .api
        .execute_stream(
            Request::new("subscription { recordChanged(keys:[\"visible\",\"other\"]) { id } }")
                .data(RuntimeGraphqlRequest::<Backend>::new(
                    f.schema.fingerprint(),
                    f.authority.clone(),
                    None,
                    budget,
                )),
        )
        .next()
        .await
        .unwrap();
    assert!(!response.errors.is_empty());
    assert_eq!(response.data, graphql_orm::async_graphql::Value::Null);
    assert!(f.authority.purposes.lock().unwrap().is_empty());
}

#[tokio::test]
async fn broader_registration_policy_cannot_turn_a_hidden_row_into_a_removal_frame() {
    let f = Fixture::new().await;
    f.authority.registration_all.store(true, Ordering::SeqCst);
    for key in ["hidden", "missing"] {
        let mut stream = f.stream(&format!("subscription {{ recordChanged(keys:[\"visible\",\"{key}\"]) {{ action id record {{ id title }} }} }}")).await;
        baseline(&f, &mut stream).await;
        f.emit(key, RuntimeMutationAction::Update, None);
        no_delivery(&mut stream).await;
        f.authority.revoked.store(true, Ordering::SeqCst);
        f.emit(key, RuntimeMutationAction::Update, None);
        no_delivery(&mut stream).await;
        f.authority.revoked.store(false, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn queued_revision_or_close_during_registration_precedes_policy_refusal() {
    for source_closed in [false, true] {
        let f = Fixture::new().await;
        let mut working = f.stream(LIVE).await;
        baseline(&f, &mut working).await;
        f.authority.pause.store(true, Ordering::SeqCst);
        let mut stream = f.stream(LIVE).await;
        let task = tokio::spawn(async move {
            let response = next(&mut stream).await;
            (response, stream)
        });
        f.authority.entered.notified().await;
        f.authority.revoked.store(true, Ordering::SeqCst);
        let event = if source_closed {
            RuntimeLiveEvent::SourceClosed
        } else {
            let mut revision = f.schema.schema().clone();
            revision.collections[0].description = Some("new revision".into());
            let revision = revision.validate().unwrap();
            let collection = revision
                .resolve_collection(&CollectionId::new("records").unwrap())
                .unwrap();
            let id = revision.resolve_field(&collection, &fid("id")).unwrap();
            RuntimeLiveEvent::Changed {
                key: revision
                    .runtime_key(&collection, &[(id, RuntimeValue::String("visible".into()))])
                    .unwrap(),
                action: RuntimeMutationAction::Update,
                preimage: None,
            }
        };
        f.source.tx.send(event).unwrap();
        f.authority.resume.notify_one();
        let (response, mut stream) = task.await.unwrap();
        assert_eq!(response.data, graphql_orm::async_graphql::Value::Null);
        assert_eq!(response.errors.len(), 1);
        let code = if source_closed {
            "SUBSCRIPTION_SOURCE_CLOSED"
        } else {
            "SUBSCRIPTION_CONTINUITY_LOST"
        };
        assert_eq!(
            response.errors[0]
                .extensions
                .as_ref()
                .unwrap()
                .get("code")
                .unwrap(),
            &graphql_orm::async_graphql::Value::String(code.into())
        );
        assert!(
            timeout(Duration::from_secs(10), stream.next())
                .await
                .unwrap()
                .is_none()
        );
    }
}

#[tokio::test]
async fn authorized_delete_queued_before_initial_visibility_is_not_lost() {
    let f = Fixture::new().await;
    let mut working = f.stream(LIVE).await;
    baseline(&f, &mut working).await;
    let image = f
        .image("visible", &["id", "title", "tenant", "rowVersion"])
        .await;
    f.authority.allow_delete.store(true, Ordering::SeqCst);
    f.authority.pause.store(true, Ordering::SeqCst);
    let mut stream = f.stream(LIVE).await;
    let task = tokio::spawn(async move { next(&mut stream).await });
    f.authority.entered.notified().await;
    graphql_orm::sqlx::query("DELETE FROM runtime_live_records WHERE id='visible'")
        .execute(f.db.pool())
        .await
        .unwrap();
    f.emit("visible", RuntimeMutationAction::Delete, Some(image));
    f.authority.resume.notify_one();
    let response = task.await.unwrap();
    assert!(response.errors.is_empty(), "{response:?}");
    let data = response.data.into_json().unwrap();
    assert_eq!(data["recordChanged"]["action"], "DELETED");
    assert_eq!(data["recordChanged"]["id"], "visible");
    assert!(data["recordChanged"]["record"].is_null());
}

// Retained adversarial regressions adapted from the independent review probes.
#[tokio::test]
async fn review_multiple_live_roots_are_refused_before_sources_or_authority() {
    let f = Fixture::new().await;
    let mut working = f.stream(LIVE).await;
    baseline(&f, &mut working).await;
    let mut queries = vec![
        r#"subscription {recordChanged(keys:["visible"]){id} recordChanged(keys:["visible"]){id}}"#.to_owned(),
        r#"subscription {...Roots} fragment Roots on Subscription {a:recordChanged(keys:["visible"]){id} ... on Subscription {b:recordChanged(keys:["missing"]){id}}}"#.to_owned(),
        r#"subscription {recordChanged(keys:["visible"]){id} b:recordChanged(keys:["hidden"]) @skip(if:true) {id}}"#.to_owned(),
        r#"subscription {recordChanged(keys:["visible"]){id} __typename}"#.to_owned(),
    ];
    for keys in [["visible", "other"], ["hidden", "missing"]] {
        queries.push(format!(
            "subscription {{ a: recordChanged(keys:[\"{}\",\"{}\"]) {{id}} b:recordChanged(keys:[\"k3\",\"k4\"]) {{id}} c:recordChanged(keys:[\"k5\",\"k6\"]) {{id}} }}",
            keys[0], keys[1]
        ));
    }
    for query in queries {
        let opened = f.source.opened.load(Ordering::SeqCst);
        f.authority.purposes.lock().unwrap().clear();
        let mut refused = f.api.execute_stream(f.request(&query)).boxed();
        let response = timeout(Duration::from_secs(5), refused.next())
            .await
            .expect("multi-root operation must refuse immediately")
            .unwrap();
        assert_eq!(response.data, graphql_orm::async_graphql::Value::Null);
        assert_eq!(
            response.errors[0].extensions.as_ref().unwrap().get("code"),
            Some(&graphql_orm::async_graphql::Value::String(
                "subscription_root_limit_exceeded".into()
            ))
        );
        assert!(
            timeout(Duration::from_secs(5), refused.next())
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(f.source.opened.load(Ordering::SeqCst), opened);
        assert!(f.authority.purposes.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn live_root_admission_counts_only_the_selected_operation() {
    let f = Fixture::new().await;
    let mut stream = f.api.execute_stream(f.request(r#"
        subscription Selected {recordChanged(keys:["visible"]){id record{id title}}}
        subscription Unused {a:recordChanged(keys:["visible"]){id} b:recordChanged(keys:["hidden"]){id}}
    "#).operation_name("Selected")).boxed();
    tokio::select! {
        response = stream.next() => panic!("registration produced a frame: {response:?}"),
        () = f.source.subscribed.notified() => {}
    }
    baseline(&f, &mut stream).await;
}

#[tokio::test]
async fn review_registration_and_delivery_both_restrict_every_event() {
    let f = Fixture::new().await;
    let mut working = f.stream(LIVE).await;
    baseline(&f, &mut working).await;
    f.authority.registration_south.store(true, Ordering::SeqCst);
    f.emit("visible", RuntimeMutationAction::Update, None);
    no_delivery(&mut working).await;
    for key in ["visible", "missing"] {
        let mut stream = f
            .stream(&format!(
                "subscription {{ recordChanged(keys:[\"{key}\"]) {{ id record {{title}} }} }}"
            ))
            .await;
        f.emit(key, RuntimeMutationAction::Update, None);
        no_delivery(&mut stream).await;
    }
}

#[tokio::test]
async fn review_revoked_registration_quietly_withholds_delivery() {
    let f = Fixture::new().await;
    let mut stream = f.stream(LIVE).await;
    baseline(&f, &mut stream).await;
    f.authority
        .registration_revoked
        .store(true, Ordering::SeqCst);
    f.emit("visible", RuntimeMutationAction::Update, None);
    no_delivery(&mut stream).await;
    f.authority
        .registration_revoked
        .store(false, Ordering::SeqCst);
    baseline(&f, &mut stream).await;
    // Revoke registration while delivery alone is still permitted and paused.
    // The final registration check must withhold this already queued event.
    f.authority.pause.store(true, Ordering::SeqCst);
    f.emit("visible", RuntimeMutationAction::Update, None);
    let task = tokio::spawn(async move {
        no_delivery(&mut stream).await;
        stream
    });
    f.authority.entered.notified().await;
    f.authority
        .registration_revoked
        .store(true, Ordering::SeqCst);
    f.authority.resume.notify_one();
    let mut stream = task.await.unwrap();
    f.authority
        .registration_revoked
        .store(false, Ordering::SeqCst);
    baseline(&f, &mut stream).await;
    f.source.tx.send(RuntimeLiveEvent::SourceClosed).unwrap();
    assert_terminal(&mut stream, "SUBSCRIPTION_SOURCE_CLOSED").await;
}

async fn assert_terminal(stream: &mut BoxStream<'static, Response>, code: &str) {
    let response = next(stream).await;
    assert_eq!(response.data, graphql_orm::async_graphql::Value::Null);
    assert_eq!(response.errors.len(), 1);
    assert_eq!(
        response.errors[0].extensions.as_ref().unwrap().get("code"),
        Some(&graphql_orm::async_graphql::Value::String(code.into()))
    );
    assert!(
        timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .is_none(),
        "a terminal error must be immediately followed by complete"
    );
}

#[tokio::test]
async fn review_nullable_image_is_present_evidence_for_delete_and_visibility_loss() {
    for action in [RuntimeMutationAction::Delete, RuntimeMutationAction::Update] {
        let mut definition = definition();
        let mut note = field("note", RuntimeValueKind::String);
        note.nullable = true;
        definition.collections[0].fields.push(note);
        let f = Fixture::with_definition(definition).await;
        let mut stream = f.stream("subscription { recordChanged(keys:[\"visible\"]) {action id record{id title note}} }").await;
        baseline(&f, &mut stream).await;
        let loaded = f
            .image("visible", &["id", "title", "tenant", "rowVersion", "note"])
            .await;
        let unloaded = f
            .image("visible", &["id", "title", "tenant", "rowVersion"])
            .await;
        assert_eq!(
            loaded.state(&f.field("note")).unwrap(),
            RuntimeFieldState::Null
        );
        assert_eq!(
            unloaded.state(&f.field("note")).unwrap(),
            RuntimeFieldState::Unloaded
        );
        let sql = if action == RuntimeMutationAction::Delete {
            "DELETE FROM runtime_live_records WHERE id='visible'"
        } else {
            "UPDATE runtime_live_records SET tenant='south',rowversion=rowversion+1 WHERE id='visible'"
        };
        graphql_orm::sqlx::query(sql)
            .execute(f.db.pool())
            .await
            .unwrap();
        f.authority.allow_delete.store(true, Ordering::SeqCst);
        f.emit("visible", action, Some(unloaded));
        no_delivery(&mut stream).await;
        f.emit("visible", action, Some(loaded));
        let response = next(&mut stream).await;
        assert!(response.errors.is_empty(), "{response:?}");
        let value = response.data.into_json().unwrap();
        assert_eq!(value["recordChanged"]["action"], "DELETED");
        assert_eq!(value["recordChanged"]["id"], "visible");
        assert!(value["recordChanged"]["record"].is_null());
    }
}

#[tokio::test]
async fn review_revocation_does_not_reveal_prior_key_visibility() {
    for key in ["visible", "hidden", "missing"] {
        let f = Fixture::new().await;
        let mut working = f.stream(LIVE).await;
        baseline(&f, &mut working).await;
        let mut target = f
            .stream(&format!(
                "subscription {{recordChanged(keys:[\"{key}\"]){{id record{{title}}}}}} "
            ))
            .await;
        no_delivery(&mut target).await; // finish registration before changing policy
        if key == "visible" {
            graphql_orm::sqlx::query(
                "UPDATE runtime_live_records SET tenant='south' WHERE id='visible'",
            )
            .execute(f.db.pool())
            .await
            .unwrap();
            f.emit(key, RuntimeMutationAction::Update, None);
            no_delivery(&mut target).await;
        }
        f.authority.revoked.store(true, Ordering::SeqCst);
        f.emit(key, RuntimeMutationAction::Update, None);
        no_delivery(&mut target).await;
    }
}

#[tokio::test]
async fn review_restriction_change_terminal_is_independent_of_prior_visibility() {
    for key in ["visible", "hidden", "missing"] {
        let f = Fixture::new().await;
        let mut working = f.stream(LIVE).await;
        baseline(&f, &mut working).await;
        let mut target = f
            .stream(&format!(
                "subscription {{recordChanged(keys:[\"{key}\"]){{id record{{title}}}}}} "
            ))
            .await;
        no_delivery(&mut target).await;
        if key == "hidden" {
            graphql_orm::sqlx::query(
                "UPDATE runtime_live_records SET tenant='north' WHERE id='hidden'",
            )
            .execute(f.db.pool())
            .await
            .unwrap();
        } else if key == "missing" {
            graphql_orm::sqlx::query("INSERT INTO runtime_live_records(id,title,tenant)VALUES('missing','now present','north')").execute(f.db.pool()).await.unwrap();
        }
        f.authority
            .move_scope_after_grant
            .store(true, Ordering::SeqCst);
        f.emit(key, RuntimeMutationAction::Update, None);
        assert_terminal(&mut target, "SUBSCRIPTION_CONTINUITY_LOST").await;
    }
}

#[tokio::test]
async fn review_reload_error_terminal_is_independent_of_prior_visibility() {
    for key in ["visible", "hidden", "missing"] {
        let f = Fixture::new().await;
        let mut working = f.stream(LIVE).await;
        baseline(&f, &mut working).await;
        let mut target = f
            .stream(&format!(
                "subscription {{recordChanged(keys:[\"{key}\"]){{id record{{title}}}}}} "
            ))
            .await;
        no_delivery(&mut target).await;
        graphql_orm::sqlx::query("DROP TABLE runtime_live_records")
            .execute(f.db.pool())
            .await
            .unwrap();
        f.emit(key, RuntimeMutationAction::Update, None);
        // On PostgreSQL a subscription without database context locks and
        // checks the table before each read; a dropped table fails that
        // admission, which ends it as misconfigured. Either way the terminal
        // does not depend on the key's prior visibility.
        #[cfg(feature = "postgres")]
        let terminal = "authorization_misconfigured";
        #[cfg(not(feature = "postgres"))]
        let terminal = "SUBSCRIPTION_CONTINUITY_LOST";
        assert_terminal(&mut target, terminal).await;
    }
}

#[tokio::test]
async fn authority_error_terminal_is_independent_of_prior_visibility() {
    for key in ["visible", "hidden", "missing"] {
        let f = Fixture::new().await;
        let mut working = f.stream(LIVE).await;
        baseline(&f, &mut working).await;
        let mut stream = f
            .stream(&format!(
                "subscription {{recordChanged(keys:[\"{key}\"]){{id record{{title}}}}}}"
            ))
            .await;
        no_delivery(&mut stream).await;
        f.authority.unavailable.store(true, Ordering::SeqCst);
        f.emit(key, RuntimeMutationAction::Update, None);
        assert_terminal(&mut stream, "SUBSCRIPTION_CONTINUITY_LOST").await;
    }
}

struct VersionWrite(Arc<ValidatedRuntimeSchema>);
impl RuntimeWriteAuthority<Backend> for VersionWrite {
    fn authorize_intent<'a>(
        &'a self,
        intent: RuntimeWriteIntent<'a>,
        _: &'a mut MutationContext<'_, Backend>,
    ) -> BoxFuture<'a, Result<RuntimeWriteGrant, RuntimeMutationError>> {
        Box::pin(async move {
            let definition = self
                .0
                .schema()
                .collections
                .iter()
                .find(|c| &c.id == intent.collection().id())
                .unwrap();
            let fields = definition
                .fields
                .iter()
                .map(|f| self.0.resolve_field(intent.collection(), &f.id).unwrap())
                .collect::<Vec<_>>();
            RuntimeWriteGrant::new(
                self.0
                    .resolve_projection(intent.collection(), &fields)
                    .unwrap(),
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
impl Fixture {
    async fn version_write(
        &self,
        request: RuntimeMutationRequest,
        expect_conflict: bool,
    ) -> Result<RuntimeMutationEffect, Box<TransactionError>> {
        let environment = self.environment.clone();
        let authority = VersionWrite(self.schema.clone());
        self.db
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let result = tx.mutate_runtime(&environment, &request, &authority).await;
                    if expect_conflict {
                        assert_eq!(
                            result
                                .as_ref()
                                .expect_err("stale expected version must refuse")
                                .code(),
                            RuntimeMutationErrorCode::Conflict
                        );
                    }
                    result.map_err(graphql_orm::graphql::errors::OrmPublicError::from)
                })
            })
            .await
            .map_err(Box::new)
    }
    async fn assert_version_and_stale_cas(&self, version: i64) {
        let row = self.image("visible", &["id", "title", "rowVersion"]).await;
        assert_eq!(
            row.value(&self.field("rowVersion")).unwrap(),
            &RuntimeValue::Integer(version)
        );
        assert_eq!(
            row.value(&self.field("title")).unwrap(),
            &RuntimeValue::String("initial".into())
        );
        let expected = self
            .schema
            .runtime_compare(
                &self.collection(),
                &self.field("rowVersion"),
                RuntimeScalarOperator::Eq,
                RuntimeValue::Integer(version - 1),
                Default::default(),
            )
            .unwrap();
        let request = self
            .schema
            .runtime_update_request(
                self.key("visible"),
                &[(self.field("title"), RuntimeValue::String("stale".into()))],
                Some(expected),
                None,
                Default::default(),
            )
            .unwrap();
        assert!(self.version_write(request, true).await.is_err());
        let row = self.image("visible", &["id", "title", "rowVersion"]).await;
        assert_eq!(
            row.value(&self.field("rowVersion")).unwrap(),
            &RuntimeValue::Integer(version)
        );
        assert_eq!(
            row.value(&self.field("title")).unwrap(),
            &RuntimeValue::String("initial".into())
        );
    }
}

#[tokio::test]
async fn link_only_writes_advance_record_version_and_refuse_stale_expected_cas() {
    let mut schema = definition();
    schema.collections[0].relations.push(RuntimeRelation {
        id: RelationId::new("links").unwrap(),
        api_name: "links".into(),
        target: CollectionId::new("records").unwrap(),
        key_pairs: vec![],
        cardinality: RelationCardinality::Many,
        enforce_foreign_key: false,
        on_delete: None,
        description: None,
        classification: None,
        export: None,
        join: Some(RuntimeJoinTable {
            physical_table: "runtime_live_links".into(),
            source: vec![RuntimeJoinColumn {
                field: fid("id"),
                column: "from_id".into(),
            }],
            target: vec![RuntimeJoinColumn {
                field: fid("id"),
                column: "to_id".into(),
            }],
        }),
    });
    let f = Fixture::with_definition(schema).await;
    let relation = f
        .schema
        .resolve_relation(&f.collection(), &RelationId::new("links").unwrap())
        .unwrap();
    // Positive write precedes each stale-CAS refusal, including removing all links.
    for (targets, version, expected_links) in [(vec![f.key("other")], 2, 1), (vec![], 3, 0)] {
        let request = f
            .schema
            .runtime_link_request(
                &relation,
                f.key("visible"),
                RuntimeLinkChange::Replace(targets),
                None,
                10,
                Default::default(),
            )
            .unwrap();
        let effect = f.version_write(request, false).await.unwrap();
        assert_eq!(
            effect.staged().value(&f.field("rowVersion")).unwrap(),
            &RuntimeValue::Integer(version)
        );
        f.assert_version_and_stale_cas(version).await;
        let count: i64 = graphql_orm::sqlx::query_scalar(
            "SELECT COUNT(*) FROM runtime_live_links WHERE from_id='visible'",
        )
        .fetch_one(f.db.pool())
        .await
        .unwrap();
        assert_eq!(count, expected_links);
    }
}

#[tokio::test]
async fn dependent_set_null_advances_record_version_and_refuses_stale_expected_cas() {
    let mut schema = definition();
    let mut parent_field = field("parentId", RuntimeValueKind::String);
    parent_field.nullable = true;
    schema.collections[0].fields.push(parent_field);
    schema.collections[0].relations.push(RuntimeRelation {
        id: RelationId::new("parent").unwrap(),
        api_name: "parent".into(),
        target: CollectionId::new("parents").unwrap(),
        key_pairs: vec![RelationKeyPair {
            source: fid("parentId"),
            target: fid("parent.id"),
        }],
        cardinality: RelationCardinality::One,
        enforce_foreign_key: true,
        on_delete: Some(DeletePolicy::SetNull),
        join: None,
        description: None,
        classification: None,
        export: None,
    });
    let mut parent = schema.collections[0].clone();
    parent.id = CollectionId::new("parents").unwrap();
    parent.api_type_name = "Parent".into();
    parent.api_plural_name = "Parents".into();
    parent.physical_table = "runtime_live_parents".into();
    parent.node_identity = None;
    parent.live_subscriptions = None;
    parent.relations.clear();
    let mut id = field("id", RuntimeValueKind::String);
    id.id = fid("parent.id");
    parent.fields = vec![id];
    parent.primary_key = vec![fid("parent.id")];
    schema.collections.push(parent);
    let f = Fixture::with_definition(schema).await;
    let parents = f
        .schema
        .resolve_collection(&CollectionId::new("parents").unwrap())
        .unwrap();
    let id = f.schema.resolve_field(&parents, &fid("parent.id")).unwrap();
    for (key, version) in [("parent1", 2), ("parent2", 3)] {
        #[cfg(feature = "sqlite")]
        let insert = "INSERT INTO runtime_live_parents (id) VALUES (?1)";
        #[cfg(feature = "postgres")]
        let insert = "INSERT INTO runtime_live_parents (id) VALUES ($1)";
        graphql_orm::sqlx::query(insert)
            .bind(key)
            .execute(f.db.pool())
            .await
            .unwrap();
        #[cfg(feature = "sqlite")]
        let attach = "UPDATE runtime_live_records SET parentid=?1 WHERE id='visible'";
        #[cfg(feature = "postgres")]
        let attach = "UPDATE runtime_live_records SET parentid=$1 WHERE id='visible'";
        graphql_orm::sqlx::query(attach)
            .bind(key)
            .execute(f.db.pool())
            .await
            .unwrap();
        let key = f
            .schema
            .runtime_key(&parents, &[(id.clone(), RuntimeValue::String(key.into()))])
            .unwrap();
        let request = f
            .schema
            .runtime_delete_request(key, None, None, Default::default())
            .unwrap()
            .with_dependent_changes(Default::default())
            .unwrap();
        let effect = f.version_write(request, false).await.unwrap();
        assert_eq!(effect.dependents().len(), 1);
        assert_eq!(
            effect.dependents()[0]
                .staged()
                .value(&f.field("rowVersion"))
                .unwrap(),
            &RuntimeValue::Integer(version)
        );
        assert_eq!(
            effect.dependents()[0]
                .staged()
                .state(&f.field("parentId"))
                .unwrap(),
            RuntimeFieldState::Null
        );
        f.assert_version_and_stale_cas(version).await;
        let row = f.image("visible", &["id", "parentId"]).await;
        assert_eq!(
            row.state(&f.field("parentId")).unwrap(),
            RuntimeFieldState::Null
        );
    }
}

/// Live subscriptions registered without a `DbAuthContext` are admitted again
/// before each event's reads. Enabling row-level security after registration
/// ends them with `authorization_misconfigured` and delivers nothing from that
/// event, for the table owner (which RLS would not restrict) and for a role
/// subject to RLS (which would read silently filtered rows) (#559).
#[cfg(feature = "postgres")]
#[tokio::test]
async fn enabling_rls_after_registration_ends_live_subscriptions_without_delivery() {
    let f = Fixture::new().await;
    for sql in [
        "CREATE ROLE runtime_live_reader NOLOGIN",
        "GRANT SELECT ON runtime_live_records TO runtime_live_reader",
    ] {
        graphql_orm::sqlx::query(sql)
            .execute(f.db.pool())
            .await
            .unwrap();
    }
    let reader_pool = graphql_orm::sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .after_connect(|connection, _| {
            Box::pin(async move {
                graphql_orm::sqlx::query("SET ROLE runtime_live_reader")
                    .execute(connection)
                    .await?;
                Ok(())
            })
        })
        .connect(&f._owned.url)
        .await
        .unwrap();
    let reader_api = RuntimeGraphqlComposer::new(
        Database::<Backend>::new(reader_pool.clone()),
        "Query",
        Default::default(),
    )
    .unwrap()
    .install(
        RuntimeGraphqlModule::compile(
            f.schema.clone(),
            RuntimeGraphqlOptions::default()
                .with_legacy_int_identities()
                .with_cursor_profile(RuntimeCursorProfile::Unprotected)
                .with_live_source(
                    f.source.clone(),
                    RuntimeLiveProfile::ApplicationPolicy {
                        match_profile: RuntimeMatchProfile::PostgresCUtf8,
                    },
                ),
        )
        .unwrap(),
    )
    .unwrap()
    .finish()
    .unwrap();
    let mut owner = f.stream(LIVE).await;
    let mut reader = reader_api.execute_stream(f.request(LIVE)).boxed();
    tokio::select! {
        response = reader.next() => panic!("registration produced a frame: {response:?}"),
        () = f.source.subscribed.notified() => {}
    }
    // Both deliver while the table has no row-level security.
    f.emit("visible", RuntimeMutationAction::Update, None);
    for stream in [&mut owner, &mut reader] {
        let value = next(stream).await;
        assert!(value.errors.is_empty(), "{value:?}");
        assert_eq!(
            value.data.into_json().unwrap()["recordChanged"]["record"]["id"],
            "visible"
        );
    }
    for sql in [
        "ALTER TABLE runtime_live_records ENABLE ROW LEVEL SECURITY",
        "CREATE POLICY tenant_rows ON runtime_live_records USING (tenant = current_setting('app.tenant_id', true))",
    ] {
        graphql_orm::sqlx::query(sql)
            .execute(f.db.pool())
            .await
            .unwrap();
    }
    f.emit("visible", RuntimeMutationAction::Update, None);
    assert_terminal(&mut owner, "authorization_misconfigured").await;
    assert_terminal(&mut reader, "authorization_misconfigured").await;
    reader_pool.close().await;
}

/// RLS enabled while a delivery waits on host authorization: before the
/// event's read (the check inside the read transaction refuses) or after it,
/// during release authorization (the check immediately before delivery
/// refuses). Either way the subscription ends with
/// `authorization_misconfigured` and the event delivers nothing, for the table
/// owner and for a role subject to RLS (#559).
#[cfg(feature = "postgres")]
#[tokio::test]
async fn rls_enabled_during_delivery_authorization_ends_without_delivery() {
    let f = Fixture::new().await;
    for sql in [
        "CREATE ROLE runtime_live_reader NOLOGIN",
        "GRANT SELECT ON runtime_live_records TO runtime_live_reader",
    ] {
        graphql_orm::sqlx::query(sql)
            .execute(f.db.pool())
            .await
            .unwrap();
    }
    let reader_pool = graphql_orm::sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .after_connect(|connection, _| {
            Box::pin(async move {
                graphql_orm::sqlx::query("SET ROLE runtime_live_reader")
                    .execute(connection)
                    .await?;
                Ok(())
            })
        })
        .connect(&f._owned.url)
        .await
        .unwrap();
    let reader_api = RuntimeGraphqlComposer::new(
        Database::<Backend>::new(reader_pool.clone()),
        "Query",
        Default::default(),
    )
    .unwrap()
    .install(
        RuntimeGraphqlModule::compile(
            f.schema.clone(),
            RuntimeGraphqlOptions::default()
                .with_legacy_int_identities()
                .with_cursor_profile(RuntimeCursorProfile::Unprotected)
                .with_live_source(
                    f.source.clone(),
                    RuntimeLiveProfile::ApplicationPolicy {
                        match_profile: RuntimeMatchProfile::PostgresCUtf8,
                    },
                ),
        )
        .unwrap(),
    )
    .unwrap()
    .finish()
    .unwrap();
    // Log every statement, so the test can see what each delivery ran.
    for sql in [
        "ALTER SYSTEM SET log_statement = 'all'",
        "SELECT pg_reload_conf()",
    ] {
        graphql_orm::sqlx::query(sql)
            .execute(f.db.pool())
            .await
            .unwrap();
    }
    for (role, api) in [("owner", &f.api), ("reader", &reader_api)] {
        for after_read in [false, true] {
            let case = format!(
                "{role}, paused {}",
                if after_read {
                    "after the read"
                } else {
                    "before the read"
                }
            );
            for sql in [
                "ALTER TABLE runtime_live_records DISABLE ROW LEVEL SECURITY",
                "DROP POLICY IF EXISTS tenant_rows ON runtime_live_records",
            ] {
                graphql_orm::sqlx::query(sql)
                    .execute(f.db.pool())
                    .await
                    .unwrap();
            }
            let mut stream = api.execute_stream(f.request(LIVE)).boxed();
            tokio::select! {
                response = stream.next() => panic!("{case}: registration produced a frame: {response:?}"),
                () = f.source.subscribed.notified() => {}
            }
            baseline(&f, &mut stream).await;
            if after_read {
                f.authority.pause_release.store(true, Ordering::SeqCst);
            } else {
                f.authority.pause.store(true, Ordering::SeqCst);
            }
            f.emit("visible", RuntimeMutationAction::Update, None);
            // Poll the stream so the delivery advances to the paused check.
            let task = tokio::spawn(async move {
                assert_terminal(&mut stream, "authorization_misconfigured").await;
            });
            timeout(Duration::from_secs(10), f.authority.entered.notified())
                .await
                .unwrap_or_else(|_| panic!("{case}: delivery never reached host authorization"));
            for sql in [
                "ALTER TABLE runtime_live_records ENABLE ROW LEVEL SECURITY",
                "CREATE POLICY tenant_rows ON runtime_live_records USING (tenant = current_setting('app.tenant_id', true))",
            ] {
                graphql_orm::sqlx::query(sql)
                    .execute(f.db.pool())
                    .await
                    .unwrap();
            }
            f.authority.resume.notify_one();
            task.await.unwrap_or_else(|error| panic!("{case}: {error}"));
            // After RLS was enabled the delivery locked the table and checked
            // it, and never read it.
            // PostgreSQL writes query logs before acknowledging a statement.
            // Wait for Docker to expose a marker emitted after the delivery ended.
            let marker = format!("gom_runtime_live_delivery_finished_{role}_{after_read}");
            graphql_orm::sqlx::query(&format!("DO $$ BEGIN RAISE LOG '{marker}'; END $$"))
                .execute(f.db.pool())
                .await
                .unwrap();
            let log = timeout(Duration::from_secs(5), async {
                let mut poll = tokio::time::interval(Duration::from_millis(20));
                loop {
                    poll.tick().await;
                    let log = f._owned.logs().unwrap();
                    if log.lines().any(|line| {
                        line.split_once("LOG:")
                            .is_some_and(|(_, message)| message.trim() == marker)
                    }) {
                        break log;
                    }
                }
            })
            .await
            .unwrap_or_else(|_| panic!("{case}: PostgreSQL log marker did not arrive"));
            let after = &log[log
                .rfind("ENABLE ROW LEVEL SECURITY")
                .unwrap_or_else(|| panic!("{case}: statement logging is off"))..];
            let reads = |text: &str| {
                text.lines()
                    .filter(|line| {
                        line.contains("execute")
                            && line.contains("SELECT")
                            && line.contains("FROM \"runtime_live_records\"")
                    })
                    .count()
            };
            assert!(
                reads(&log) > 0,
                "{case}: the baseline read is not in the log"
            );
            assert_eq!(reads(after), 0, "{case}: a read ran after RLS was enabled");
            if !after_read {
                assert!(
                    after.contains("LOCK TABLE \"runtime_live_records\" IN ACCESS SHARE MODE"),
                    "{case}: the read transaction took no lock"
                );
            }
        }
    }
    reader_pool.close().await;
}

#[tokio::test]
async fn live_composite_key_inputs_compile_public_query_capabilities() {
    use graphql_orm_ai_tool_profiles::*;
    for value_kind in [RuntimeValueKind::Integer, RuntimeValueKind::Uuid] {
        for live in [false, true] {
            let mut definition = definition();
            definition.collections[0].fields[0].value_kind = value_kind;
            definition.collections[0].primary_key.push(fid("tenant"));
            if !live {
                definition.collections[0].live_subscriptions = None;
            }
            let fixture = Fixture::with_definition(definition).await;
            #[cfg(feature = "sqlite")]
            let match_profile = RuntimeMatchProfile::SqliteBinaryCanonical;
            #[cfg(feature = "postgres")]
            let match_profile = RuntimeMatchProfile::PostgresCUtf8;
            let module = RuntimeGraphqlModule::compile(
                fixture.schema.clone(),
                RuntimeGraphqlOptions::default()
                    .with_legacy_int_identities()
                    .with_mutations(RuntimeGraphqlMutationOptions::default())
                    .with_cursor_profile(RuntimeCursorProfile::Unprotected)
                    .with_live_source(
                        fixture.source.clone(),
                        RuntimeLiveProfile::ApplicationPolicy { match_profile },
                    ),
            )
            .unwrap();
            let entities = module.semantic_entities();
            let (api, _) =
                RuntimeGraphqlComposer::new(fixture.db.clone(), "Query", Default::default())
                    .unwrap()
                    .mutation_root("Mutation")
                    .unwrap()
                    .install(module)
                    .unwrap()
                    .finish_with_semantic_catalog()
                    .unwrap();
            let mut sdl = api.sdl();
            let start = sdl.find("type Query {").unwrap();
            let end = start + sdl[start..].find("\n}").unwrap() + 2;
            sdl.replace_range(
                start..end,
                "type Query {\n inspectKey(key: RecordKeyInput): Record\n}",
            );
            let operation = GraphqlSemanticOperationDescriptor::generated(
                GraphqlOperationKind::Query,
                GeneratedGraphqlOperationCategory::SingleRead,
                "Record",
                "inspectKey",
                "Inspect a public record key.",
                vec![GraphqlSemanticArgumentDescriptor {
                    graphql_name: "key".into(),
                    description: "Generated key.".into(),
                    type_ref: GraphqlSemanticTypeRef::named(
                        "RecordKeyInput",
                        GraphqlSemanticTypeKind::Object,
                        true,
                    ),
                }],
                GraphqlSemanticTypeRef::named("Record", GraphqlSemanticTypeKind::Object, true),
                true,
            )
            .unwrap();
            let catalog =
                GraphqlSemanticCatalog::compose_descriptors(entities, [operation]).unwrap();
            let capabilities = AiGraphqlQueryCapabilityCatalog::compile(
                "live-keys",
                GraphqlExecutionTargetId::parse("live.keys").unwrap(),
                &sdl,
                &catalog,
                AiGraphqlQueryCapabilityLimits::default(),
            )
            .unwrap();
            assert_eq!(capabilities.capabilities().count(), 1);
            if live && value_kind == RuntimeValueKind::Uuid {
                let imitating = sdl.replacen("scalar UUID", "enum UUID { LABEL OTHER_COLUMN }", 1);
                assert_ne!(imitating, sdl);
                let error = AiGraphqlQueryCapabilityCatalog::compile(
                    "live-keys",
                    GraphqlExecutionTargetId::parse("live.keys").unwrap(),
                    &imitating,
                    &catalog,
                    AiGraphqlQueryCapabilityLimits::default(),
                )
                .expect_err("live key UUID is a scalar contract");
                assert!(error.to_string().contains("RecordKeyInput.id"));
            }
        }
    }
}

#[tokio::test]
async fn idle_live_stream_rechecks_authority_on_tick() {
    let f = Fixture::new().await;
    let mut stream = f.stream(LIVE).await;
    baseline(&f, &mut stream).await;
    f.authority.revoked.store(true, Ordering::SeqCst);
    let response = timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("idle live stream must recheck authority on the periodic tick")
        .expect("revoked live stream must emit a terminal error");
    assert_eq!(terminal_code(&response), "authorization_denied");
    assert!(
        timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .is_none(),
        "terminal authority error must end the stream"
    );
}

#[tokio::test]
async fn non_subscribed_events_do_not_prevent_periodic_authority_recheck() {
    let f = Fixture::new().await;
    let mut stream = f.stream(LIVE).await;
    baseline(&f, &mut stream).await;
    tokio::time::pause();
    f.authority.revoked.store(true, Ordering::SeqCst);
    let source = f.source.clone();
    let other_key = f.key("other");
    let emitter = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let _ = source.tx.send(RuntimeLiveEvent::Changed {
                key: other_key.clone(),
                action: RuntimeMutationAction::Update,
                preimage: None,
            });
        }
    });
    let response = timeout(Duration::from_secs(10), stream.next())
        .await
        .expect("non-subscribed key traffic must not defer authority recheck ticks")
        .expect("revoked live stream must emit a terminal error");
    emitter.abort();
    assert_eq!(terminal_code(&response), "authorization_denied");
    assert!(
        timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .is_none(),
        "terminal authority error must end the stream"
    );
    tokio::time::resume();
}
