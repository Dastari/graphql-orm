// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(feature = "sqlite")]
//! Host scope matching for generated operation authorization (#207).
//!
//! - Exact matching stays the default.
//! - A host matcher decides each declared scope: hierarchical and
//!   administrator rules are host semantics, not ORM ones.
//! - The ORM keeps the declared any-of/all-of shape.
//! - A failing, panicking or missing matcher denies before any SQL runs.
//! - An open `Changed` subscription consults the current matcher at every
//!   event and authority recheck, so revocation applies to it.
//! - Row and tenant policy remain independent of any scope grant.
//! - The catalogues record `host_custom` from the same declarations.
//!
//! Every scope string and rule here is test-local.
use graphql_orm::async_graphql::{Request, Response, Schema};
use graphql_orm::futures::{Stream, StreamExt, future::poll_fn};
use graphql_orm::graphql::auth::{ScopeMatchError, ScopeMatchRequest, ScopeMatcher, ScopeMatching};
use graphql_orm::prelude::*;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use tokio::time::{Duration, timeout};

#[derive(
    GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[graphql_entity(
    table = "host_scope_records",
    plural = "HostScopeRecords",
    default_sort = "id ASC"
)]
#[graphql_orm(
    operation_authorization(
        categories = ["single_read", "list", "subscription"],
        any_scopes = [["org.records.read"], ["org.records.write", "org.audit.read"]]
    ),
    operation_authorization(categories = ["create"], all_scopes = ["org.records.write"])
)]
struct HostScopeRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[filterable(type = "string")]
    tenant: String,
    label: String,
}

schema_roots! { query_custom_ops: [], entities: [HostScopeRecord] }

/// A test-only host rule set: a granted `<prefix>.<action>` covers every
/// required `<prefix>.<...>.<action>`, `admin.all` covers everything, and a
/// revoked subject holds nothing.
#[derive(Clone, Default)]
struct HostRules {
    revoked: Arc<Mutex<BTreeSet<String>>>,
    unavailable: Arc<AtomicBool>,
    panics: Arc<AtomicBool>,
    /// Subjects for which the matcher fails, or panics.
    unavailable_for: Arc<Mutex<BTreeSet<String>>>,
    panics_for: Arc<Mutex<BTreeSet<String>>>,
    calls: Arc<AtomicUsize>,
}

impl HostRules {
    fn revoke(&self, subject: &str) {
        self.revoked.lock().unwrap().insert(subject.to_owned());
    }
}

fn covers(granted: &str, required: &str) -> bool {
    if granted == "admin.all" || granted == required {
        return true;
    }
    let (Some((granted_prefix, granted_action)), Some((required_prefix, required_action))) =
        (granted.rsplit_once('.'), required.rsplit_once('.'))
    else {
        return false;
    };
    granted_action == required_action
        && required_prefix
            .strip_prefix(granted_prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

impl ScopeMatcher for HostRules {
    fn matches(&self, request: ScopeMatchRequest<'_>) -> Result<bool, ScopeMatchError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(!request.required_scope().is_empty());
        let subject = request.subject().subject();
        if self.panics.load(Ordering::SeqCst) || self.panics_for.lock().unwrap().contains(subject) {
            panic!("test matcher failure");
        }
        if self.unavailable.load(Ordering::SeqCst)
            || self.unavailable_for.lock().unwrap().contains(subject)
        {
            return Err(ScopeMatchError::unavailable());
        }
        if self
            .revoked
            .lock()
            .unwrap()
            .contains(request.subject().subject())
        {
            return Ok(false);
        }
        Ok(request
            .granted_scopes()
            .iter()
            .any(|granted| covers(granted, request.required_scope())))
    }
}

/// Rows are visible only inside the subject's tenant.
struct TenantRows;

impl RowPolicy for TenantRows {
    fn can_read_row<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let tenant = ctx
                .and_then(|ctx| ctx.data_opt::<AuthSubject>())
                .and_then(|subject| subject.tenant_id.clone());
            Ok(row
                .downcast_ref::<HostScopeRecord>()
                .is_some_and(|record| Some(&record.tenant) == tenant.as_ref()))
        })
    }

    fn can_write_row<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        _: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

#[derive(Clone, Default)]
struct Reads(Arc<AtomicUsize>);

impl ReadQueryObserver for Reads {
    fn on_read(&self, _: &str, _: usize) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

struct Fixture {
    db: Database,
    reads: Reads,
}

async fn fixture(scope_matching: ScopeMatching) -> Fixture {
    let db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    for sql in [
        "CREATE TABLE host_scope_records (id TEXT PRIMARY KEY, tenant TEXT NOT NULL, label TEXT NOT NULL)",
        "INSERT INTO host_scope_records VALUES ('r1', 't1', 'one'), ('r2', 't2', 'two')",
    ] {
        sqlx::query(sql).execute(db.pool()).await.unwrap();
    }
    let reads = Reads::default();
    let mut db = db.with_read_query_observer(reads.clone());
    db.set_scope_matching(scope_matching);
    db.set_entity_policy(ScopeEntityPolicy::new(
        &["org.records.read", "org.audit.read"],
        &["org.records.write"],
    ));
    db.set_row_policy(TenantRows);
    db.set_subscription_authority_recheck_interval(Duration::from_secs(1));
    Fixture { db, reads }
}

fn subject(id: &str, tenant: &str, scopes: &[&str]) -> AuthSubject {
    AuthSubject::builder(id)
        .tenant_id(tenant)
        .scopes(scopes.iter().map(|scope| (*scope).to_owned()).collect())
        .build()
}

fn code(response: &Response) -> Option<String> {
    let error = response.errors.first()?;
    match error.extensions.as_ref()?.get("code")? {
        async_graphql::Value::String(code) => Some(code.clone()),
        _ => None,
    }
}

async fn read(schema: &AppSchema, id: &str, subject: AuthSubject) -> Response {
    schema
        .execute(
            Request::new(format!("{{ hostScopeRecord(id: \"{id}\") {{ id }} }}")).data(subject),
        )
        .await
}

fn read_id(response: &Response) -> Option<String> {
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    response.data.clone().into_json().unwrap()["hostScopeRecord"]["id"]
        .as_str()
        .map(str::to_owned)
}

async fn create(schema: &AppSchema, id: &str, tenant: &str, subject: AuthSubject) -> Response {
    schema
        .execute(
            Request::new(format!(
                "mutation {{ createHostScopeRecord(input: {{id: \"{id}\", tenant: \"{tenant}\", label: \"x\"}}) {{ success }} }}"
            ))
            .data(subject),
        )
        .await
}

fn writer(tenant: &str) -> AuthSubject {
    subject("writer", tenant, &["org.records.write", "org.audit.read"])
}

async fn registered<S: Stream<Item = Response> + Unpin>(stream: &mut S) {
    poll_fn(|cx| match stream.poll_next_unpin(cx) {
        Poll::Pending => Poll::Ready(()),
        other => panic!("subscription did not wait for its first event: {other:?}"),
    })
    .await;
}

fn changed_id(response: &Response) -> String {
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    response.data.clone().into_json().unwrap()["hostScopeRecordChanged"]["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn exact_matching_remains_the_default() {
    let Fixture { db, .. } = fixture(ScopeMatching::exact()).await;
    let schema = schema_builder(db.clone()).finish();
    assert_eq!(db.scope_matching_mode(), GraphqlScopeMatchingMode::Exact);
    assert_eq!(
        ScopeMatching::default().mode(),
        GraphqlScopeMatchingMode::Exact
    );

    let exact = read(
        &schema,
        "r1",
        subject("reader", "t1", &["org.records.read"]),
    )
    .await;
    assert_eq!(read_id(&exact).as_deref(), Some("r1"));
    // A broader scope is not the declared one under exact matching.
    for scopes in [&["org.read"][..], &["admin.all"], &["Org.Records.Read"]] {
        let denied = read(&schema, "r1", subject("reader", "t1", scopes)).await;
        assert_eq!(code(&denied).as_deref(), Some("FORBIDDEN"), "{scopes:?}");
    }

    let catalog = graphql_orm_operation_catalog()
        .clone()
        .with_scope_matching(db.scope_matching_mode());
    assert_eq!(&catalog, graphql_orm_operation_catalog());
    assert_eq!(catalog.scope_matching(), GraphqlScopeMatchingMode::Exact);
    let semantic = serde_json::to_value(graphql_orm_semantic_catalog()).unwrap();
    assert!(semantic.get("scope_matching").is_none());
}

#[tokio::test]
async fn host_matcher_decides_hierarchical_and_administrator_scopes() {
    let rules = HostRules::default();
    let Fixture { db, .. } = fixture(ScopeMatching::host_custom(rules.clone())).await;
    let schema = schema_builder(db).finish();

    for scopes in [
        &["org.records.read"][..],
        &["org.read"],
        &["admin.all"],
        &["unrelated.read", "org.read"],
    ] {
        let allowed = read(&schema, "r1", subject("reader", "t1", scopes)).await;
        assert_eq!(read_id(&allowed).as_deref(), Some("r1"), "{scopes:?}");
    }
    for scopes in [
        &["unrelated.read"][..],
        &["org.write"],
        &["or.read"],
        &["org.records.read.extra"],
        &[],
    ] {
        let denied = read(&schema, "r1", subject("reader", "t1", scopes)).await;
        assert_eq!(code(&denied).as_deref(), Some("FORBIDDEN"), "{scopes:?}");
    }
    assert!(rules.calls.load(Ordering::SeqCst) > 0);

    // No subject: refused before the matcher is asked.
    let before = rules.calls.load(Ordering::SeqCst);
    let anonymous = schema
        .execute(Request::new("{ hostScopeRecord(id: \"r1\") { id } }"))
        .await;
    assert_eq!(code(&anonymous).as_deref(), Some("UNAUTHENTICATED"));
    assert_eq!(rules.calls.load(Ordering::SeqCst), before);
}

#[tokio::test]
async fn any_and_all_requirements_keep_their_declared_shape() {
    let Fixture { db, .. } = fixture(ScopeMatching::host_custom(HostRules::default())).await;
    let schema = schema_builder(db).finish();

    // The second any-of alternative needs both of its scopes.
    let partial = read(&schema, "r1", subject("reader", "t1", &["org.write"])).await;
    assert_eq!(code(&partial).as_deref(), Some("FORBIDDEN"));
    let complete = read(
        &schema,
        "r1",
        subject("reader", "t1", &["org.write", "org.audit.read"]),
    )
    .await;
    assert_eq!(read_id(&complete).as_deref(), Some("r1"));

    // The all-of create requirement through the hierarchy.
    let denied = create(&schema, "r3", "t1", subject("w", "t1", &["org.read"])).await;
    assert_eq!(code(&denied).as_deref(), Some("FORBIDDEN"));
    let created = create(&schema, "r3", "t1", subject("w", "t1", &["org.write"])).await;
    assert!(created.errors.is_empty(), "{:?}", created.errors);
}

#[tokio::test]
async fn failing_panicking_or_missing_matchers_deny_before_sql() {
    let rules = HostRules::default();
    let Fixture { db, reads } = fixture(ScopeMatching::host_custom(rules.clone())).await;
    let schema = schema_builder(db.clone()).finish();
    let holder = || subject("reader", "t1", &["org.records.read"]);

    rules.unavailable.store(true, Ordering::SeqCst);
    let unavailable = read(&schema, "r1", holder()).await;
    assert_eq!(
        code(&unavailable).as_deref(),
        Some("AUTHORIZATION_MISCONFIGURED")
    );
    rules.unavailable.store(false, Ordering::SeqCst);

    rules.panics.store(true, Ordering::SeqCst);
    let panicked = read(&schema, "r1", holder()).await;
    assert_eq!(
        code(&panicked).as_deref(),
        Some("AUTHORIZATION_MISCONFIGURED")
    );
    let write = create(&schema, "r9", "t1", writer("t1")).await;
    assert_eq!(code(&write).as_deref(), Some("AUTHORIZATION_MISCONFIGURED"));
    rules.panics.store(false, Ordering::SeqCst);
    assert_eq!(reads.0.load(Ordering::SeqCst), 0, "no SQL may run");

    // A hand-built schema without the database's matcher must not fall back
    // to exact matching, even for a subject holding the exact scope; nor may
    // one carrying another matcher instance.
    for scope_matching in [
        None,
        Some(ScopeMatching::exact()),
        Some(ScopeMatching::host_custom(HostRules::default())),
    ] {
        let builder = Schema::build(
            QueryRoot::default(),
            MutationRoot::default(),
            SubscriptionRoot::default(),
        )
        .extension(graphql_orm::graphql::input_validation::GeneratedInputValidation)
        .data(db.clone());
        let builder = match scope_matching {
            Some(scope_matching) => builder.data(scope_matching),
            None => builder,
        };
        let missing = read(&builder.finish(), "r1", holder()).await;
        assert_eq!(
            code(&missing).as_deref(),
            Some("AUTHORIZATION_MISCONFIGURED")
        );
    }
    assert_eq!(reads.0.load(Ordering::SeqCst), 0, "no SQL may run");
    assert_eq!(rules.calls.load(Ordering::SeqCst), 3);

    // The same database's matcher, added by hand, is accepted.
    let by_hand = Schema::build(
        QueryRoot::default(),
        MutationRoot::default(),
        SubscriptionRoot::default(),
    )
    .extension(graphql_orm::graphql::input_validation::GeneratedInputValidation)
    .data(db.clone())
    .data(db.scope_matching().clone())
    .finish();
    let served = read(&by_hand, "r1", holder()).await;
    assert_eq!(read_id(&served).as_deref(), Some("r1"));
}

#[tokio::test]
async fn changed_subscriptions_follow_the_current_matcher() {
    let rules = HostRules::default();
    let Fixture { db, .. } = fixture(ScopeMatching::host_custom(rules.clone())).await;
    let schema = schema_builder(db).finish();
    let reader = || subject("reader", "t1", &["org.read"]);

    let mut stream = Box::pin(schema.execute_stream(
        Request::new("subscription { hostScopeRecordChanged { id } }").data(reader()),
    ));
    registered(&mut stream).await;
    let created = create(&schema, "before", "t1", writer("t1")).await;
    assert!(created.errors.is_empty(), "{:?}", created.errors);
    let delivered = timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("a held scope delivers")
        .unwrap();
    assert_eq!(changed_id(&delivered), "before");

    // Revoked after registration: the next event is withheld and the stream
    // ends with a refusal at the next authority check.
    rules.revoke("reader");
    let created = create(&schema, "after", "t1", writer("t1")).await;
    assert!(created.errors.is_empty(), "{:?}", created.errors);
    let refused = timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("revocation ends the stream")
        .unwrap();
    assert_eq!(code(&refused).as_deref(), Some("FORBIDDEN"), "{refused:?}");
    assert!(
        timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("an ended stream stays ended")
            .is_none()
    );

    // A revoked subject cannot register again.
    let mut again = Box::pin(schema.execute_stream(
        Request::new("subscription { hostScopeRecordChanged { id } }").data(reader()),
    ));
    let refused = timeout(Duration::from_secs(5), again.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(code(&refused).as_deref(), Some("FORBIDDEN"));
}

#[tokio::test]
async fn row_and_tenant_policy_stay_independent_of_scope_grants() {
    let Fixture { db, .. } = fixture(ScopeMatching::host_custom(HostRules::default())).await;
    let schema = schema_builder(db).finish();
    let admin = || subject("admin", "t1", &["admin.all"]);

    assert_eq!(
        read_id(&read(&schema, "r1", admin()).await).as_deref(),
        Some("r1")
    );
    assert_eq!(read_id(&read(&schema, "r2", admin()).await), None);

    let mut stream = Box::pin(schema.execute_stream(
        Request::new("subscription { hostScopeRecordChanged { id } }").data(admin()),
    ));
    registered(&mut stream).await;
    for (id, tenant) in [("other", "t2"), ("own", "t1")] {
        let created = create(&schema, id, tenant, writer(tenant)).await;
        assert!(created.errors.is_empty(), "{:?}", created.errors);
    }
    let delivered = timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("the own-tenant event is delivered")
        .unwrap();
    assert_eq!(changed_id(&delivered), "own");
}

#[test]
fn catalogues_record_host_custom_from_the_same_declarations() {
    let mode = ScopeMatching::host_custom(HostRules::default()).mode();
    assert_eq!(mode, GraphqlScopeMatchingMode::HostCustom);
    let exact = graphql_orm_operation_catalog();
    let host = exact.clone().with_scope_matching(mode);
    assert_eq!(host.scope_matching(), GraphqlScopeMatchingMode::HostCustom);
    assert_eq!(host.fingerprint(), exact.fingerprint());
    assert_ne!(
        host.authorization_fingerprint(),
        exact.authorization_fingerprint()
    );
    for (exact, host) in exact.operations().iter().zip(host.operations()) {
        assert_eq!(exact.field_name(), host.field_name());
        assert_eq!(exact.authorization(), host.authorization());
        let scoped = matches!(
            host.authorization(),
            GraphqlAuthorizationRequirement::AllScopes { .. }
                | GraphqlAuthorizationRequirement::AnyScopes { .. }
        ) && host.authorization() != &GraphqlAuthorizationRequirement::unsatisfiable();
        assert_eq!(
            host.scope_matching(),
            if scoped {
                GraphqlScopeMatchingMode::HostCustom
            } else {
                GraphqlScopeMatchingMode::Exact
            },
            "{}",
            host.field_name()
        );
    }

    let semantic = graphql_orm_semantic_catalog()
        .clone()
        .with_scope_matching(mode)
        .unwrap();
    let json = serde_json::to_value(&semantic).unwrap();
    assert_eq!(json["scope_matching"], serde_json::json!("host_custom"));
    assert_eq!(
        GraphqlSemanticCatalog::from_extension_payload(semantic.extension_payload().unwrap())
            .unwrap(),
        semantic
    );
    // The scope requirements still count as authorization policy for AI
    // tool profiles; host matching never reclassifies them as public.
    assert_eq!(
        semantic
            .operations
            .iter()
            .map(|operation| operation.has_authorization_policy)
            .collect::<Vec<_>>(),
        graphql_orm_semantic_catalog()
            .operations
            .iter()
            .map(|operation| operation.has_authorization_policy)
            .collect::<Vec<_>>()
    );
    // Composing from the host catalogue records the mode too.
    let composed = GraphqlSemanticCatalog::compose_with_custom(
        graphql_orm_semantic_catalog().entities.clone(),
        &host,
        [],
    )
    .unwrap();
    assert_eq!(
        composed.scope_matching,
        GraphqlScopeMatchingMode::HostCustom
    );
}

/// A host matcher that grants every scope it is asked about.
struct GrantsEverything;

impl ScopeMatcher for GrantsEverything {
    fn matches(&self, _: ScopeMatchRequest<'_>) -> Result<bool, ScopeMatchError> {
        Ok(true)
    }
}

/// An exact database must not be served with a host matcher that its schema
/// or request data carries: that matcher would decide every generated scope
/// while the database and its exported catalogues declare exact matching.
#[tokio::test]
async fn an_exact_database_refuses_a_host_matcher_in_schema_or_request_data() {
    let Fixture { db, reads } = fixture(ScopeMatching::exact()).await;
    let nobody = || subject("nobody", "t1", &[]);

    // A hand-built schema carrying a host matcher the database does not use.
    let hand_built = Schema::build(
        QueryRoot::default(),
        MutationRoot::default(),
        SubscriptionRoot::default(),
    )
    .extension(graphql_orm::graphql::input_validation::GeneratedInputValidation)
    .data(db.clone())
    .data(ScopeMatching::host_custom(GrantsEverything))
    .finish();
    let refused = read(&hand_built, "r1", nobody()).await;
    assert_eq!(
        code(&refused).as_deref(),
        Some("AUTHORIZATION_MISCONFIGURED"),
        "{refused:?}"
    );
    let refused = create(&hand_built, "r5", "t1", nobody()).await;
    assert_eq!(
        code(&refused).as_deref(),
        Some("AUTHORIZATION_MISCONFIGURED"),
        "{refused:?}"
    );

    // Request data shadows the generated schema's exact value.
    let generated = schema_builder(db.clone()).finish();
    let refused = generated
        .execute(
            Request::new("{ hostScopeRecord(id: \"r1\") { id } }")
                .data(nobody())
                .data(ScopeMatching::host_custom(GrantsEverything)),
        )
        .await;
    assert_eq!(
        code(&refused).as_deref(),
        Some("AUTHORIZATION_MISCONFIGURED"),
        "{refused:?}"
    );
    assert_eq!(reads.0.load(Ordering::SeqCst), 0, "no SQL may run");

    // The exact value, by hand or absent, still serves an exact database.
    for scope_matching in [None, Some(ScopeMatching::exact())] {
        let builder = Schema::build(
            QueryRoot::default(),
            MutationRoot::default(),
            SubscriptionRoot::default(),
        )
        .extension(graphql_orm::graphql::input_validation::GeneratedInputValidation)
        .data(db.clone());
        let builder = match scope_matching {
            Some(scope_matching) => builder.data(scope_matching),
            None => builder,
        };
        let served = read(
            &builder.finish(),
            "r1",
            subject("reader", "t1", &["org.records.read"]),
        )
        .await;
        assert_eq!(read_id(&served).as_deref(), Some("r1"));
    }
}

/// A matcher whose panic payload carries a marker that must never reach a
/// client.
struct PanicsWithSecret;

const PANIC_MARKER: &str = "SECRET_MATCHER_PANIC_TOKEN";

impl ScopeMatcher for PanicsWithSecret {
    fn matches(&self, _: ScopeMatchRequest<'_>) -> Result<bool, ScopeMatchError> {
        panic!("{PANIC_MARKER}");
    }
}

#[tokio::test]
async fn a_matcher_panic_payload_never_reaches_the_response() {
    let Fixture { db, reads } = fixture(ScopeMatching::host_custom(PanicsWithSecret)).await;
    let schema = schema_builder(db).finish();
    for response in [
        read(
            &schema,
            "r1",
            subject("reader", "t1", &["org.records.read"]),
        )
        .await,
        create(&schema, "r7", "t1", writer("t1")).await,
    ] {
        assert_eq!(
            code(&response).as_deref(),
            Some("AUTHORIZATION_MISCONFIGURED")
        );
        let rendered = serde_json::to_string(&response).unwrap();
        assert!(!rendered.contains(PANIC_MARKER), "{rendered}");
        assert!(!rendered.contains("panicked"), "{rendered}");
        assert!(!format!("{:?}", response.errors).contains(PANIC_MARKER));
    }
    let mut stream = Box::pin(schema.execute_stream(
        Request::new("subscription { hostScopeRecordChanged { id } }").data(subject(
            "reader",
            "t1",
            &["org.read"],
        )),
    ));
    let refused = timeout(Duration::from_secs(5), stream.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        code(&refused).as_deref(),
        Some("AUTHORIZATION_MISCONFIGURED")
    );
    assert!(
        !serde_json::to_string(&refused)
            .unwrap()
            .contains(PANIC_MARKER)
    );
    assert_eq!(reads.0.load(Ordering::SeqCst), 0, "no SQL may run");
}

/// A matcher that fails or panics while a `Changed` stream is open withholds
/// the next event and ends the stream with a continuity loss, not a refusal.
#[tokio::test]
async fn a_failing_or_panicking_matcher_ends_an_open_changed_subscription() {
    for panics in [false, true] {
        let rules = HostRules::default();
        let Fixture { db, .. } = fixture(ScopeMatching::host_custom(rules.clone())).await;
        let schema = schema_builder(db).finish();
        let mut stream = Box::pin(schema.execute_stream(
            Request::new("subscription { hostScopeRecordChanged { id } }").data(subject(
                "reader",
                "t1",
                &["org.read"],
            )),
        ));
        registered(&mut stream).await;
        let created = create(&schema, "before", "t1", writer("t1")).await;
        assert!(created.errors.is_empty(), "{:?}", created.errors);
        let delivered = timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("a held scope delivers")
            .unwrap();
        assert_eq!(changed_id(&delivered), "before");

        // The matcher now fails for the subscriber only; the writer still
        // publishes an event, which must be withheld.
        let failing = if panics {
            &rules.panics_for
        } else {
            &rules.unavailable_for
        };
        failing.lock().unwrap().insert("reader".to_owned());
        let created = create(&schema, "after", "t1", writer("t1")).await;
        assert!(created.errors.is_empty(), "{:?}", created.errors);
        let ended = timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("the authority recheck ends the stream")
            .unwrap();
        assert_eq!(
            code(&ended).as_deref(),
            Some("SUBSCRIPTION_CONTINUITY_LOST"),
            "panics: {panics}, {ended:?}"
        );
        assert!(
            !serde_json::to_string(&ended).unwrap().contains("after"),
            "{ended:?}"
        );
        assert!(
            timeout(Duration::from_secs(5), stream.next())
                .await
                .expect("an ended stream stays ended")
                .is_none()
        );
    }
}

/// The directive names on each generated root field of `sdl`.
fn root_directives(sdl: &str) -> Vec<(String, Vec<String>)> {
    use async_graphql::parser::types::{TypeKind, TypeSystemDefinition};
    let document = async_graphql::parser::parse_schema(sdl).unwrap();
    let mut fields = Vec::new();
    for definition in &document.definitions {
        let TypeSystemDefinition::Type(definition) = definition else {
            continue;
        };
        if !matches!(
            definition.node.name.node.as_str(),
            "Query" | "Mutation" | "Subscription"
        ) {
            continue;
        }
        let TypeKind::Object(object) = &definition.node.kind else {
            continue;
        };
        for field in &object.fields {
            if field.node.name.node.starts_with("hostScopeRecord")
                || field.node.name.node == "createHostScopeRecord"
            {
                fields.push((
                    field.node.name.node.to_string(),
                    field
                        .node
                        .directives
                        .iter()
                        .map(|directive| directive.node.name.node.to_string())
                        .collect(),
                ));
            }
        }
    }
    fields
}

#[tokio::test]
async fn host_matched_federation_sdl_keeps_authentication_and_drops_exact_scopes() {
    use graphql_orm::graphql::federation::federation_sdl_with_scope_matching;

    let Fixture { db, .. } = fixture(ScopeMatching::host_custom(HostRules::default())).await;
    let sdl = schema_builder(db.clone())
        .enable_subscription_in_federation()
        .finish()
        .sdl_with_options(async_graphql::SDLExportOptions::new().federation());
    let declared = [
        "createHostScopeRecord",
        "hostScopeRecord",
        "hostScopeRecordChanged",
        "hostScopeRecords",
    ];
    let generated = root_directives(&sdl);
    for name in declared {
        let (_, directives) = generated
            .iter()
            .find(|(field, _)| field == name)
            .unwrap_or_else(|| panic!("{name} in {sdl}"));
        assert!(
            directives
                .iter()
                .any(|directive| directive.ends_with("equiresScopes")),
            "{name}: {directives:?}"
        );
    }

    // An exact catalogue publishes the generated SDL unchanged.
    let exact = graphql_orm_operation_catalog();
    assert_eq!(
        federation_sdl_with_scope_matching(&sdl, exact).unwrap(),
        sdl
    );

    let host = exact.clone().with_scope_matching(db.scope_matching_mode());
    let published = federation_sdl_with_scope_matching(&sdl, &host).unwrap();
    assert!(!published.contains("org.records"), "{published}");
    let rewritten = root_directives(&published);
    assert_eq!(rewritten.len(), generated.len());
    for (field, directives) in rewritten {
        if declared.contains(&field.as_str()) {
            assert_eq!(
                directives,
                vec!["federation__authenticated".to_owned()],
                "{field}"
            );
        } else {
            // Undeclared categories are not host-matched and keep their SDL.
            assert!(
                generated.contains(&(field.clone(), directives.clone())),
                "{field}: {directives:?}"
            );
        }
    }
    assert_eq!(
        published
            .matches("directive @federation__authenticated on")
            .count(),
        1
    );
}
