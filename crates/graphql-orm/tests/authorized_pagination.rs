// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(feature = "sqlite")]
use graphql_orm::prelude::*;
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicI64, AtomicUsize, Ordering},
};

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "visibility_items",
    plural = "VisibilityItems",
    keyset = "priority asc nulls last, rank asc, id asc"
)]
#[graphql_orm(operation_authorization(categories = ["keyset_list"], all_scopes = ["records.page"]))]
struct VisibilityItem {
    #[primary_key]
    #[filterable(type = "uuid")]
    id: graphql_orm::uuid::Uuid,
    #[filterable(type = "number")]
    #[sortable]
    rank: i64,
    #[filterable(type = "number")]
    priority: Option<i64>,
    #[filterable(type = "string")]
    owner: String,
    #[graphql_orm(read_policy = "payload.read")]
    payload: String,
}
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "visibility_items",
    plural = "SiblingVisibilityItems",
    keyset = "priority asc nulls last, rank asc, id asc"
)]
#[graphql_orm(operation_authorization(categories = ["keyset_list"], all_scopes = ["records.page"]))]
struct SiblingVisibilityItem {
    #[primary_key]
    #[filterable(type = "uuid")]
    id: graphql_orm::uuid::Uuid,
    #[filterable(type = "number")]
    #[sortable]
    rank: i64,
    #[filterable(type = "number")]
    priority: Option<i64>,
    #[filterable(type = "string")]
    owner: String,
    #[graphql_orm(read_policy = "payload.read")]
    payload: String,
}
schema_roots! { query_custom_ops: [], entities: [VisibilityItem, SiblingVisibilityItem], }

#[derive(Clone, Copy)]
enum Mode {
    Callback,
    Partial,
    Complete,
    Unrestricted,
    Error,
}
#[derive(Clone)]
struct Policy {
    mode: Mode,
    minimum: Arc<AtomicI64>,
    evaluations: Arc<AtomicUsize>,
}
fn owner<'a>(ctx: Option<&'a async_graphql::Context<'_>>) -> &'a str {
    ctx.and_then(|ctx| ctx.data_opt::<String>())
        .map(String::as_str)
        .unwrap_or("a")
}
impl RowPolicy for Policy {
    fn read_visibility<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        entity: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        Box::pin(async move {
            if entity == "SiblingVisibilityItem" {
                let filter = SiblingVisibilityItemWhereInput {
                    owner: Some(StringFilter {
                        eq: Some(owner(ctx).to_string()),
                        ..Default::default()
                    }),
                    rank: matches!(self.mode, Mode::Complete).then(|| IntFilter {
                        gte: Some(self.minimum.load(Ordering::Relaxed) as i32),
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                return Ok(match self.mode {
                    Mode::Callback => ReadVisibility::CallbackOnly,
                    Mode::Partial => ReadVisibility::Prefilter(ReadPredicate::from_filter::<
                        SqliteBackend,
                        _,
                    >(&filter)?),
                    Mode::Complete => ReadVisibility::Complete(ReadPredicate::from_filter::<
                        SqliteBackend,
                        _,
                    >(&filter)?),
                    Mode::Unrestricted => ReadVisibility::Unrestricted,
                    Mode::Error => return Err(OrmPublicError::forbidden().into_graphql_error()),
                });
            }
            let filter = VisibilityItemWhereInput {
                owner: Some(StringFilter {
                    eq: Some(owner(ctx).to_string()),
                    ..Default::default()
                }),
                rank: matches!(self.mode, Mode::Complete).then(|| IntFilter {
                    gte: Some(self.minimum.load(Ordering::Relaxed) as i32),
                    ..Default::default()
                }),
                ..Default::default()
            };
            Ok(match self.mode {
                Mode::Callback => ReadVisibility::CallbackOnly,
                Mode::Partial => ReadVisibility::Prefilter(ReadPredicate::from_filter::<
                    SqliteBackend,
                    _,
                >(&filter)?),
                Mode::Complete => ReadVisibility::Complete(ReadPredicate::from_filter::<
                    SqliteBackend,
                    _,
                >(&filter)?),
                Mode::Unrestricted => ReadVisibility::Unrestricted,
                Mode::Error => return Err(OrmPublicError::forbidden().into_graphql_error()),
            })
        })
    }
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
            self.evaluations.fetch_add(1, Ordering::Relaxed);
            if let Some(row) = row.downcast_ref::<VisibilityItem>() {
                // A complete decision deliberately bypasses this callback.
                return Ok(!matches!(self.mode, Mode::Unrestricted | Mode::Complete)
                    && row.owner == owner(ctx)
                    && row.rank >= self.minimum.load(Ordering::Relaxed));
            }
            let row = row.downcast_ref::<SiblingVisibilityItem>().unwrap();
            Ok(!matches!(self.mode, Mode::Unrestricted | Mode::Complete)
                && row.owner == owner(ctx)
                && row.rank >= self.minimum.load(Ordering::Relaxed))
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
struct Capture(Arc<Mutex<Vec<(String, usize)>>>);
impl ReadQueryObserver for Capture {
    fn on_read(&self, sql: &str, rows: usize) {
        self.0.lock().unwrap().push((sql.to_string(), rows));
    }
}
impl Capture {
    fn take(&self) -> Vec<(String, usize)> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}
async fn setup(mode: Mode, min: i64, budget: u32) -> (Database, Policy, Capture) {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    sqlx::query("CREATE TABLE visibility_items (id TEXT PRIMARY KEY, rank INTEGER NOT NULL, priority INTEGER, owner TEXT NOT NULL, payload TEXT NOT NULL)")
        .execute(database.pool()).await.unwrap();
    for i in 0..120 {
        sqlx::query("INSERT INTO visibility_items VALUES (?, ?, ?, ?, ?)")
            .bind(graphql_orm::uuid::Uuid::from_u128(i + 1).to_string())
            .bind((i / 2) as i64)
            .bind(if i < 100 { Some(1_i64) } else { None })
            .bind(if i % 2 == 0 { "a" } else { "b" })
            .bind("x".repeat(1024))
            .execute(database.pool())
            .await
            .unwrap();
    }
    let policy = Policy {
        mode,
        minimum: Arc::new(AtomicI64::new(min)),
        evaluations: Arc::new(AtomicUsize::new(0)),
    };
    let capture = Capture::default();
    let mut database = database;
    database.set_row_policy(policy.clone());
    database.set_field_policy(ReadPayload);
    let database = database
        .with_authorized_scan_config(AuthorizedScanConfig::new([7; 32], 7, budget))
        .with_read_query_observer(capture.clone());
    (database, policy, capture)
}
async fn execute(db: &Database, user: Option<&str>, query: String) -> async_graphql::Response {
    let schema = schema_builder(db.clone()).finish();
    let request = async_graphql::Request::new(query);
    let request = if let Some(user) = user {
        request.data(user.to_string()).data(
            AuthSubject::builder(user)
                .scopes(vec!["records.page".into()])
                .build(),
        )
    } else {
        request
    };
    schema.execute(request).await
}
async fn data(db: &Database, user: &str, query: String) -> Value {
    let response = execute(db, Some(user), query).await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    response.data.into_json().unwrap()
}
fn scan_query(after: Option<&str>, limit: usize) -> String {
    format!(
        "{{ visibilityItemsScan(page: {{limit: {limit}, after: {}}}) {{ nodes {{ id rank owner priority }} pageInfo {{ status continuation totalCount }} }} }}",
        serde_json::to_string(&after).unwrap()
    )
}
fn assert_bounded(queries: &[(String, usize)], max: usize) {
    assert!(!queries.is_empty());
    for (sql, rows) in queries {
        if !sql.contains("COUNT(") {
            assert!(sql.contains("LIMIT"), "unbounded SQL: {sql}");
            assert!(*rows <= max, "{rows} rows: {sql}");
        }
    }
}

#[tokio::test]
async fn unrestricted_and_complete_execute_database_limits_and_authorized_counts() {
    for (mode, expected) in [(Mode::Unrestricted, 100), (Mode::Complete, 50)] {
        let (db, policy, capture) = setup(mode, 10, 30).await;
        let result = data(&db, "a", "{ visibilityItems(where: {rank: {gte: 10}}, orderBy: [{rank: DESC}], page: {limit: 5, offset: 2}) { edges { node { rank owner } } pageInfo { totalCount hasNextPage } } }".into()).await;
        assert_eq!(
            result["visibilityItems"]["pageInfo"]["totalCount"],
            expected
        );
        let ranks = result["visibilityItems"]["edges"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["node"]["rank"].as_i64().unwrap())
            .collect::<Vec<_>>();
        assert!(ranks.windows(2).all(|w| w[0] >= w[1]));
        assert_bounded(&capture.take(), 5);
        assert_eq!(policy.evaluations.load(Ordering::Relaxed), 0);
        let result = data(&db, "a", "{ visibilityItemsKeyset(page: {limit: 5, includeTotalCount: true}) { edges { node { owner rank } } pageInfo { totalCount hasNextPage } } }".into()).await;
        assert_eq!(
            result["visibilityItemsKeyset"]["pageInfo"]["totalCount"],
            if matches!(mode, Mode::Unrestricted) {
                120
            } else {
                50
            }
        );
        assert_bounded(&capture.take(), 6);
        data(&db, "a", "{ visibilityItemsKeyset(page: {limit: 5}) { edges { node { id } } pageInfo { totalCount } } }".into()).await;
        assert!(
            capture
                .take()
                .iter()
                .all(|(sql, _)| !sql.contains("COUNT("))
        );
    }
}

#[tokio::test]
async fn scan_crosses_denied_batches_and_traverses_equal_and_nullable_keys() {
    for mode in [Mode::Callback, Mode::Partial] {
        let (db, _, capture) = setup(mode, 40, 19).await;
        let first = data(&db, "a", scan_query(None, 6)).await;
        assert!(
            first["visibilityItemsScan"]["nodes"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            first["visibilityItemsScan"]["pageInfo"]["status"],
            "BUDGET_EXHAUSTED"
        );
        let mut cursor = first["visibilityItemsScan"]["pageInfo"]["continuation"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(cursor.starts_with("goms2."));
        let mut ids = std::collections::HashSet::new();
        let mut ranks = Vec::new();
        for _ in 0..30 {
            let result = data(&db, "a", scan_query(Some(&cursor), 6)).await;
            let page = &result["visibilityItemsScan"];
            for row in page["nodes"].as_array().unwrap() {
                assert_eq!(row["owner"], "a");
                assert!(
                    ids.insert(row["id"].as_str().unwrap().to_owned()),
                    "duplicate"
                );
                ranks.push(row["rank"].as_i64().unwrap());
            }
            if page["pageInfo"]["status"] == "EXHAUSTED" {
                assert!(page["pageInfo"]["continuation"].is_null());
                break;
            }
            cursor = page["pageInfo"]["continuation"]
                .as_str()
                .unwrap()
                .to_owned();
        }
        assert_eq!(ranks, (40..60).collect::<Vec<_>>());
        let queries = capture.take();
        assert_bounded(&queries, 7);
        assert!(queries.iter().all(|(sql, _)| !sql.contains("COUNT(")));
    }
}

async fn execute_with_subject(
    db: &Database,
    owner_tag: &str,
    subject: AuthSubject,
    db_auth: Option<DbAuthContext>,
    query: String,
) -> async_graphql::Response {
    let schema = schema_builder(db.clone()).finish();
    let mut request = async_graphql::Request::new(query)
        .data(owner_tag.to_string())
        .data(subject);
    if let Some(db_auth) = db_auth {
        request = request.data(db_auth);
    }
    schema.execute(request).await
}
fn assert_cursor_invalid_parity(response: &async_graphql::Response, context: &str) {
    assert_eq!(
        response.errors.len(),
        1,
        "{context}: expected single error, got {:?}",
        response.errors
    );
    let error = &response.errors[0];
    assert_eq!(error.message, "invalid cursor", "{context}: message");
    let extensions = error
        .extensions
        .as_ref()
        .expect("cursor invalid error should have extensions");
    assert_eq!(
        extensions.get("code"),
        Some(&async_graphql::Value::from("CURSOR_INVALID")),
        "{context}: code"
    );
    assert!(
        extensions.get("reason").is_none(),
        "{context}: scan cursor refusals must not expose a reason oracle: {extensions:?}"
    );
    assert_eq!(
        serde_json::to_value(extensions).unwrap(),
        serde_json::json!({ "code": "CURSOR_INVALID" }),
        "{context}: unexpected extensions shape: {extensions:?}"
    );
}
#[tokio::test]
async fn cursors_reauthorize_changes_and_refuse_cross_caller_and_tampering() {
    for mode in [Mode::Callback, Mode::Complete] {
        let (db, policy, _) = setup(mode, 0, 60).await;
        let subject_a_t1 = AuthSubject::builder("a")
            .tenant_id("tenant-1")
            .scopes(vec!["records.page".into()])
            .build();
        let subject_b_t1 = AuthSubject::builder("b")
            .tenant_id("tenant-1")
            .scopes(vec!["records.page".into()])
            .build();
        let subject_a_t2 = AuthSubject::builder("a")
            .tenant_id("tenant-2")
            .scopes(vec!["records.page".into()])
            .build();
        let first_resp =
            execute_with_subject(&db, "a", subject_a_t1.clone(), None, scan_query(None, 3)).await;
        assert!(first_resp.errors.is_empty(), "{:?}", first_resp.errors);
        let first = first_resp.data.into_json().unwrap();
        let cursor = first["visibilityItemsScan"]["pageInfo"]["continuation"]
            .as_str()
            .unwrap()
            .to_string();

        // Same principal and tenant continues and reauthorizes changed policy bounds.
        policy.minimum.store(30, Ordering::Relaxed);
        let same_resp = execute_with_subject(
            &db,
            "a",
            subject_a_t1.clone(),
            None,
            scan_query(Some(&cursor), 3),
        )
        .await;
        assert!(same_resp.errors.is_empty(), "{:?}", same_resp.errors);
        let same = same_resp.data.into_json().unwrap();
        for row in same["visibilityItemsScan"]["nodes"].as_array().unwrap() {
            assert_eq!(row["owner"], "a");
            assert!(row["rank"].as_i64().unwrap() >= 30);
        }

        // Different principal in the same tenant is refused identically to garbage.
        let wrong_principal =
            execute_with_subject(&db, "b", subject_b_t1, None, scan_query(Some(&cursor), 3)).await;
        assert_cursor_invalid_parity(&wrong_principal, "wrong principal");

        // Same principal in a different tenant is refused identically to garbage.
        let wrong_tenant =
            execute_with_subject(&db, "a", subject_a_t2, None, scan_query(Some(&cursor), 3)).await;
        assert_cursor_invalid_parity(&wrong_tenant, "wrong tenant");

        // Same principal and tenant on a different entity with identical keyset order is refused.
        let wrong_entity_query = format!(
            "{{ siblingVisibilityItemsScan(page: {{limit: 3, after: {}}}) {{ nodes {{ id }} pageInfo {{ status continuation }} }} }}",
            serde_json::to_string(&cursor).unwrap()
        );
        let wrong_entity =
            execute_with_subject(&db, "a", subject_a_t1.clone(), None, wrong_entity_query).await;
        assert_cursor_invalid_parity(&wrong_entity, "wrong entity");

        // Same principal and tenant with a different filter is refused.
        let wrong_filter_query = format!(
            "{{ visibilityItemsScan(where: {{rank: {{gte: 1}}}}, page: {{limit: 3, after: {}}}) {{ nodes {{ id }} pageInfo {{ status continuation }} }} }}",
            serde_json::to_string(&cursor).unwrap()
        );
        let wrong_filter =
            execute_with_subject(&db, "a", subject_a_t1.clone(), None, wrong_filter_query).await;
        assert_cursor_invalid_parity(&wrong_filter, "wrong filter");

        // Tampered and garbage cursors return the exact same error shape.
        let tampered = execute_with_subject(
            &db,
            "a",
            subject_a_t1.clone(),
            None,
            scan_query(Some(&format!("{cursor}00")), 3),
        )
        .await;
        assert_cursor_invalid_parity(&tampered, "tampered");

        let garbage = execute_with_subject(
            &db,
            "a",
            subject_a_t1.clone(),
            None,
            scan_query(Some("not-a-cursor"), 3),
        )
        .await;
        assert_cursor_invalid_parity(&garbage, "garbage");

        // Legacy goms1 cursors issued before the upgrade are refused identically.
        let legacy = execute_with_subject(
            &db,
            "a",
            subject_a_t1.clone(),
            None,
            scan_query(Some(&format!("goms1.{}", "00".repeat(48))), 3),
        )
        .await;
        assert_cursor_invalid_parity(&legacy, "legacy goms1 cursor");

        // Unauthenticated request fails auth.
        assert!(
            !execute(&db, None, scan_query(Some(&cursor), 3))
                .await
                .errors
                .is_empty()
        );
    }
}

#[tokio::test]
async fn scan_cursors_enforce_ttl_key_rotation_and_repository_binding_with_error_parity() {
    use std::time::Duration;

    let (base_db, _, _) = setup(Mode::Complete, 0, 60).await;
    let subject_a_t1 = AuthSubject::builder("a")
        .tenant_id("tenant-1")
        .scopes(vec!["records.page".into()])
        .build();

    // 1. Short TTL: fresh cursor works, then fails after expiry with exact error parity.
    let short_ttl_db = base_db.clone().with_authorized_scan_config(
        AuthorizedScanConfig::new([7; 32], 7, 60)
            .with_cursor_ttl(Duration::from_millis(60))
            .unwrap(),
    );
    let page1 = execute_with_subject(
        &short_ttl_db,
        "a",
        subject_a_t1.clone(),
        None,
        scan_query(None, 3),
    )
    .await;
    assert!(page1.errors.is_empty(), "{:?}", page1.errors);
    let expiring_cursor =
        page1.data.into_json().unwrap()["visibilityItemsScan"]["pageInfo"]["continuation"]
            .as_str()
            .unwrap()
            .to_string();
    assert!(expiring_cursor.starts_with("goms2.default."));

    tokio::time::sleep(Duration::from_millis(90)).await;
    let expired = execute_with_subject(
        &short_ttl_db,
        "a",
        subject_a_t1.clone(),
        None,
        scan_query(Some(&expiring_cursor), 3),
    )
    .await;
    assert_cursor_invalid_parity(&expired, "expired cursor");

    // 2. Key-ID rotation: k1 -> (k2 active, k1 accepted) -> k2 only.
    let k1_db = base_db.clone().with_authorized_scan_config(
        AuthorizedScanConfig::with_keys(AuthorizedPageKeys::new("k1", [1; 32]).unwrap(), 7, 60)
            .unwrap(),
    );
    let k1_page =
        execute_with_subject(&k1_db, "a", subject_a_t1.clone(), None, scan_query(None, 3)).await;
    assert!(k1_page.errors.is_empty(), "{:?}", k1_page.errors);
    let k1_cursor =
        k1_page.data.into_json().unwrap()["visibilityItemsScan"]["pageInfo"]["continuation"]
            .as_str()
            .unwrap()
            .to_string();
    assert!(k1_cursor.starts_with("goms2.k1."));

    let rotating_db = base_db.clone().with_authorized_scan_config(
        AuthorizedScanConfig::with_keys(
            AuthorizedPageKeys::new("k2", [2; 32])
                .unwrap()
                .accepting("k1", [1; 32])
                .unwrap(),
            7,
            60,
        )
        .unwrap(),
    );
    let rotated_page = execute_with_subject(
        &rotating_db,
        "a",
        subject_a_t1.clone(),
        None,
        scan_query(Some(&k1_cursor), 3),
    )
    .await;
    assert!(rotated_page.errors.is_empty(), "{:?}", rotated_page.errors);
    let k2_cursor =
        rotated_page.data.into_json().unwrap()["visibilityItemsScan"]["pageInfo"]["continuation"]
            .as_str()
            .unwrap()
            .to_string();
    assert!(k2_cursor.starts_with("goms2.k2."));

    let k2_only_db = base_db.clone().with_authorized_scan_config(
        AuthorizedScanConfig::with_keys(AuthorizedPageKeys::new("k2", [2; 32]).unwrap(), 7, 60)
            .unwrap(),
    );
    let removed_key = execute_with_subject(
        &k2_only_db,
        "a",
        subject_a_t1.clone(),
        None,
        scan_query(Some(&k1_cursor), 3),
    )
    .await;
    assert_cursor_invalid_parity(&removed_key, "removed key after rotation");

    let k2_continues = execute_with_subject(
        &k2_only_db,
        "a",
        subject_a_t1.clone(),
        None,
        scan_query(Some(&k2_cursor), 3),
    )
    .await;
    assert!(k2_continues.errors.is_empty(), "{:?}", k2_continues.errors);

    // 3. Repository DbAuthContext principal/tenant binding and cross-surface refusal.
    let auth_a_t1 = DbAuthContext::from_parts("a", vec![], vec![], Some("tenant-1".into()));
    let auth_b_t1 = DbAuthContext::from_parts("b", vec![], vec![], Some("tenant-1".into()));
    let auth_a_t2 = DbAuthContext::from_parts("a", vec![], vec![], Some("tenant-2".into()));
    let repo_page = EntityQuery::<VisibilityItem>::new()
        .fetch_authorized_scan(
            &base_db,
            None,
            Some(&auth_a_t1),
            AuthorizedScanInput {
                limit: Some(3),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let repo_cursor = repo_page.page_info.continuation.unwrap();
    assert!(repo_cursor.starts_with("goms2.default."));

    // Same DbAuthContext succeeds.
    assert!(
        EntityQuery::<VisibilityItem>::new()
            .fetch_authorized_scan(
                &base_db,
                None,
                Some(&auth_a_t1),
                AuthorizedScanInput {
                    after: Some(repo_cursor.clone()),
                    limit: Some(3),
                    ..Default::default()
                },
            )
            .await
            .is_ok()
    );

    // Different DbAuthContext principal, tenant, or absent auth all fail identically.
    for (label, other_auth) in [
        ("repo wrong principal", Some(&auth_b_t1)),
        ("repo wrong tenant", Some(&auth_a_t2)),
        ("repo missing auth", None),
    ] {
        let err = EntityQuery::<VisibilityItem>::new()
            .fetch_authorized_scan(
                &base_db,
                None,
                other_auth,
                AuthorizedScanInput {
                    after: Some(repo_cursor.clone()),
                    limit: Some(3),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.message, "invalid cursor", "{label}");
        assert_eq!(
            serde_json::to_value(err.extensions.as_ref().unwrap()).unwrap(),
            serde_json::json!({ "code": "CURSOR_INVALID" }),
            "{label}"
        );
    }

    // Repository cursor cannot be replayed in GraphQL, even with matching subject/auth.
    let cross_surface = execute_with_subject(
        &base_db,
        "a",
        subject_a_t1,
        Some(auth_a_t1.clone()),
        scan_query(Some(&repo_cursor), 3),
    )
    .await;
    assert_cursor_invalid_parity(&cross_surface, "repository cursor replayed in graphql");

    // GraphQL cursor cannot be replayed in repository path.
    let gql_cursor = k2_cursor;
    let err = EntityQuery::<VisibilityItem>::new()
        .fetch_authorized_scan(
            &k2_only_db,
            None,
            Some(&auth_a_t1),
            AuthorizedScanInput {
                after: Some(gql_cursor),
                limit: Some(3),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.message, "invalid cursor");
    assert_eq!(
        serde_json::to_value(err.extensions.as_ref().unwrap()).unwrap(),
        serde_json::json!({ "code": "CURSOR_INVALID" })
    );
}

#[tokio::test]
async fn bounded_offsets_stay_exact_and_provider_errors_fail_before_querying() {
    for mode in [Mode::Callback, Mode::Partial] {
        let (db, _, capture) = setup(mode, 40, 128).await;
        let result = data(&db, "a", "{ visibilityItems(page: {limit: 3, offset: 4}, orderBy: [{rank: ASC}]) { edges { cursor node { rank } } pageInfo { totalCount hasNextPage hasPreviousPage startCursor endCursor } } }".into()).await;
        assert_eq!(result["visibilityItems"]["pageInfo"]["totalCount"], 20);
        let page = &result["visibilityItems"]["pageInfo"];
        assert_eq!(page["hasNextPage"], true);
        assert_eq!(page["hasPreviousPage"], true);
        assert_eq!(page["startCursor"], "4");
        assert_eq!(page["endCursor"], "6");
        assert_eq!(result["visibilityItems"]["edges"][1]["cursor"], "5");
        assert_eq!(result["visibilityItems"]["edges"][0]["node"]["rank"], 44);
        let rows = capture.take();
        assert!(rows.iter().all(|(_, count)| *count <= 7));

        assert!(!execute(&db, Some("a"), "{ visibilityItemsScan(page: {limit: 3, includeTotalCount: true}) { nodes { id } } }".into()).await.errors.is_empty());
    }
    let (db, _, capture) = setup(Mode::Error, 0, 19).await;
    for query in [
        scan_query(None, 3),
        "{ visibilityItems(page: {limit: 3}) { edges {node {id}} } }".into(),
        "{ visibilityItemsKeyset(page: {limit: 3}) { edges {node {id}} } }".into(),
    ] {
        assert!(!execute(&db, Some("a"), query).await.errors.is_empty());
        assert!(capture.take().is_empty());
    }
}

#[tokio::test]
async fn predicate_composition_and_repository_paths() {
    let (db, _, _) = setup(Mode::Complete, 10, 30).await;
    let filter = VisibilityItemWhereInput {
        id: Some(UuidFilter {
            in_list: Some(vec![
                graphql_orm::uuid::Uuid::from_u128(23),
                graphql_orm::uuid::Uuid::from_u128(25),
            ]),
            ..Default::default()
        }),
        ..Default::default()
    };
    let p = ReadPredicate::from_filter::<SqliteBackend, _>(&filter).unwrap();
    let composed = p.clone().and(p.clone().or(p).unwrap()).unwrap();
    let rows = EntityQuery::<VisibilityItem>::new()
        .with_read_visibility(&ReadVisibility::Complete(composed))
        .unwrap()
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(
        ReadPredicate::from_filter::<SqliteBackend, _>(&VisibilityItemWhereInput::default())
            .is_err()
    );
    let page = VisibilityItem::keyset_page(
        &db,
        filter,
        KeysetPageInput {
            limit: Some(1),
            include_total_count: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(page.page_info.total_count, Some(2));
    assert!(page.page_info.has_next_page);
    let tail = VisibilityItem::keyset_connection_page(
        &db,
        VisibilityItemWhereInput::default(),
        KeysetConnectionInput {
            last: Some(3),
            include_total_count: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(tail.page_info.total_count, Some(50));
    assert_eq!(tail.edges.last().unwrap().node.rank, 59);
}

/// Reproduce: cargo test -p graphql-orm --release --test authorized_pagination benchmark -- --ignored --nocapture
#[tokio::test]
#[ignore = "large release-mode pagination benchmark"]
async fn benchmark() {
    for sparse in [false, true] {
        for mode in [Mode::Callback, Mode::Complete, Mode::Unrestricted] {
            let prefix = format!(
                "{}-{}-",
                if sparse { "sparse" } else { "dense" },
                match mode {
                    Mode::Callback => "callback",
                    Mode::Complete => "complete",
                    _ => "unrestricted",
                }
            );
            if std::env::var("PAGINATION_BENCH_CASE")
                .is_ok_and(|selected| !selected.starts_with(&prefix))
            {
                continue;
            }
            let (db, policy, capture) = setup(mode, if sparse { 279000 } else { 0 }, 4096).await;
            let db = db.with_authorized_scan_config(AuthorizedScanConfig::new([7; 32], 256, 4096));
            sqlx::query("DELETE FROM visibility_items")
                .execute(db.pool())
                .await
                .unwrap();
            sqlx::query("WITH RECURSIVE n(x) AS (VALUES(0) UNION ALL SELECT x+1 FROM n WHERE x<279286) INSERT INTO visibility_items SELECT printf('%08x-0000-0000-0000-%012x', x, x), x, 1, 'a', printf('%01024d', x) FROM n").execute(db.pool()).await.unwrap();
            sqlx::query("CREATE INDEX visibility_order ON visibility_items(CASE WHEN priority IS NULL THEN 1 ELSE 0 END, priority, CASE WHEN rank IS NULL THEN 1 ELSE 0 END, rank, CASE WHEN id IS NULL THEN 1 ELSE 0 END, id)")
                .execute(db.pool())
                .await
                .unwrap();
            for scan in [false, true] {
                let case = format!(
                    "{}-{}-{}",
                    if sparse { "sparse" } else { "dense" },
                    match mode {
                        Mode::Callback => "callback",
                        Mode::Complete => "complete",
                        _ => "unrestricted",
                    },
                    if scan { "scan" } else { "offset" }
                );
                if std::env::var("PAGINATION_BENCH_CASE").is_ok_and(|selected| selected != case) {
                    continue;
                }
                capture.take();
                policy.evaluations.store(0, Ordering::Relaxed);
                let started = std::time::Instant::now();
                let result = data(&db, "a", if scan {scan_query(None, 50)} else {"{ visibilityItems(page: {limit: 50}, orderBy: [{rank: ASC}]) { edges {node {id}} pageInfo {totalCount} } }".into()}).await;
                let elapsed = started.elapsed();
                let queries = capture.take();
                let fetched: usize = queries
                    .iter()
                    .filter(|(q, _)| !q.contains("COUNT("))
                    .map(|(_, n)| n)
                    .sum();
                println!(
                    "{}",
                    json!({"sparse":sparse,"mode":match mode {Mode::Callback=>"callback",Mode::Complete=>"complete",_=>"unrestricted"},"scan":scan,"status":result["visibilityItemsScan"]["pageInfo"]["status"],"max_batch_rows":queries.iter().filter(|(q,_)| !q.contains("COUNT(")).map(|(_,n)| *n).max().unwrap_or(0),"fetched_decoded":fetched,"policy_evaluations":policy.evaluations.load(Ordering::Relaxed),"queries":queries.len(),"ms":elapsed.as_secs_f64()*1000.0,"nodes":if scan {result["visibilityItemsScan"]["nodes"].as_array().unwrap().len()} else {result["visibilityItems"]["edges"].as_array().unwrap().len()}})
                );
            }
            db.pool().close().await;
        }
    }
}

#[derive(GraphQLEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(table = "visibility_grants", plural = "VisibilityGrants")]
struct VisibilityGrant {
    #[primary_key]
    id: graphql_orm::uuid::Uuid,
    #[filterable(type = "string")]
    #[sortable]
    owner: String,
    #[filterable(type = "string")]
    subject: String,
}

#[tokio::test]
async fn typed_relation_predicates_bind_values_and_reject_entity_mismatch() {
    let (db, _, _) = setup(Mode::Unrestricted, 0, 19).await;
    sqlx::query("CREATE TABLE visibility_grants (id TEXT PRIMARY KEY, owner TEXT, subject TEXT)")
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query("INSERT INTO visibility_grants VALUES ('00000000-0000-0000-0000-000000000001', 'b', 'reader')").execute(db.pool()).await.unwrap();
    let grants = ReadPredicate::from_filter::<SqliteBackend, _>(&VisibilityGrantWhereInput {
        subject: Some(StringFilter {
            eq: Some("reader".into()),
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap();
    assert!(
        EntityQuery::<VisibilityItem>::new()
            .with_read_visibility(&ReadVisibility::Complete(grants.clone()))
            .is_err()
    );
    assert!(
        ReadPredicate::related::<SqliteBackend, VisibilityItem, VisibilityGrant>(
            &[("owner; DROP TABLE visibility_items", "owner")],
            grants.clone()
        )
        .is_err()
    );
    let p = ReadPredicate::related::<SqliteBackend, VisibilityItem, VisibilityGrant>(
        &[("owner", "owner")],
        grants,
    )
    .unwrap();
    let query = EntityQuery::<VisibilityItem>::new()
        .with_read_visibility(&ReadVisibility::Complete(p))
        .unwrap();
    assert_eq!(query.count(&db).await.unwrap(), 60);
    let rows = query
        .paginate(&PageInput {
            limit: Some(3),
            offset: Some(0),
        })
        .fetch_all(&db)
        .await
        .unwrap();
    assert!(rows.iter().all(|r| r.owner == "b"));
}

#[tokio::test]
async fn exhausted_budget_boundary_and_scan_opt_in_are_explicit() {
    let (db, policy, capture) = setup(Mode::Callback, 100, 120).await;
    let first = data(&db, "a", scan_query(None, 3)).await;
    assert_eq!(
        first["visibilityItemsScan"]["pageInfo"]["status"],
        "BUDGET_EXHAUSTED"
    );
    assert_eq!(policy.evaluations.load(Ordering::Relaxed), 120);
    assert_eq!(capture.take().iter().map(|(_, n)| n).sum::<usize>(), 120);
    let cursor = first["visibilityItemsScan"]["pageInfo"]["continuation"]
        .as_str()
        .unwrap();
    let last = data(&db, "a", scan_query(Some(cursor), 3)).await;
    assert_eq!(
        last["visibilityItemsScan"]["pageInfo"]["status"],
        "EXHAUSTED"
    );
    assert!(
        last["visibilityItemsScan"]["nodes"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let disabled = Database::new(db.pool().clone());
    assert!(
        !execute(&disabled, Some("a"), scan_query(None, 3))
            .await
            .errors
            .is_empty()
    );
}

struct DenyEntity;
impl EntityPolicy for DenyEntity {
    fn can_access_entity<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessKind,
        _: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
}
struct ReadPayload;
impl FieldPolicy for ReadPayload {
    fn can_read_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
    fn can_write_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
    fn can_read_repository_field<'a>(
        &'a self,
        _: Option<AccessContext<'a>>,
        _: &'a Database,
        entity: &'static str,
        field: &'static str,
        key: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            Ok(entity == "VisibilityItem"
                && (key.is_none() || (field == "payload" && key == Some("payload.read"))))
        })
    }
}
struct DenyFields;
impl FieldPolicy for DenyFields {
    fn can_read_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
    fn can_write_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
}
#[tokio::test]
async fn unrestricted_decisions_do_not_bypass_scopes_entity_or_field_policies() {
    let (mut db, _, capture) = setup(Mode::Unrestricted, 0, 19).await;
    let schema = schema_builder(db.clone()).finish();
    for scopes in [vec![], vec!["records.*".into()]] {
        let response = schema
            .execute(
                async_graphql::Request::new(scan_query(None, 3))
                    .data(AuthSubject::builder("a").scopes(scopes).build()),
            )
            .await;
        assert!(!response.errors.is_empty());
        assert!(capture.take().is_empty());
    }
    db.set_entity_policy(DenyEntity);
    assert!(
        !execute(&db, Some("a"), scan_query(None, 3))
            .await
            .errors
            .is_empty()
    );
    assert!(capture.take().is_empty());
    let (mut db, _, _) = setup(Mode::Unrestricted, 0, 19).await;
    db.set_field_policy(DenyFields);
    assert!(
        !execute(
            &db,
            Some("a"),
            "{ visibilityItemsScan(page: {limit: 3}) { nodes { payload } } }".into()
        )
        .await
        .errors
        .is_empty()
    );
    assert!(
        VisibilityItem::authorized_scan(
            &db,
            VisibilityItemWhereInput::default(),
            AuthorizedScanInput::default()
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn empty_keyset_page_probes_include_authorized_cursor_boundary() {
    let (db, policy, _) = setup(Mode::Complete, 59, 19).await;
    let first = VisibilityItem::keyset_page(
        &db,
        VisibilityItemWhereInput::default(),
        KeysetPageInput {
            limit: Some(1),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let after = first.page_info.end_cursor;
    assert!(!first.page_info.has_next_page);
    let last = VisibilityItem::keyset_page(
        &db,
        VisibilityItemWhereInput::default(),
        KeysetPageInput {
            after: after.clone(),
            limit: Some(1),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(last.edges.is_empty());
    assert!(last.page_info.has_previous_page);
    policy.minimum.store(60, Ordering::Relaxed);
    let revoked = VisibilityItem::keyset_page(
        &db,
        VisibilityItemWhereInput::default(),
        KeysetPageInput {
            after,
            limit: Some(1),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(!revoked.page_info.has_previous_page);
}

#[tokio::test]
async fn callback_offset_budget_exhaustion_never_releases_partial_totals_or_nodes() {
    let (db, policy, capture) = setup(Mode::Callback, 0, 19).await;
    let response = execute(
        &db,
        Some("a"),
        "{ visibilityItems(page: {limit: 1}) { edges {node {id}} pageInfo {totalCount} } }".into(),
    )
    .await;
    assert_eq!(response.errors.len(), 1);
    assert_eq!(
        response.errors[0].extensions.as_ref().unwrap().get("code"),
        Some(&async_graphql::Value::from("AUTHORIZATION_MISCONFIGURED"))
    );
    assert_eq!(response.data, async_graphql::Value::Null);
    let reads = capture.take();
    assert_eq!(reads.iter().map(|(_, count)| *count).sum::<usize>(), 19);
    assert!(reads.iter().all(|(_, count)| *count <= 7));
    assert_eq!(policy.evaluations.load(Ordering::Relaxed), 19);
}

#[tokio::test]
async fn count_only_retains_residual_authorized_total() {
    let (db, _, _) = setup(Mode::Callback, 10, 128).await;
    let full = data(&db, "a", "{ visibilityItems(page: {limit: 3, offset: 4}) {edges {node {id}} pageInfo {totalCount hasNextPage}} }".into()).await;
    let count = data(
        &db,
        "a",
        "{ visibilityItems(page: {limit: 3, offset: 4}) {pageInfo {totalCount hasNextPage}} }"
            .into(),
    )
    .await;
    assert_eq!(
        count["visibilityItems"]["pageInfo"],
        full["visibilityItems"]["pageInfo"]
    );
    assert_eq!(count["visibilityItems"]["pageInfo"]["totalCount"], 50);
}

#[tokio::test]
async fn scan_cursors_bind_delegation_org_grants_policy_version_and_system_access() {
    let (db, _, capture) = setup(Mode::Complete, 0, 60).await;

    let base_subject = AuthSubject::builder("alice")
        .tenant_id("tenant-1")
        .organization_id("org-1")
        .actor_id("actor-1")
        .roles(vec!["admin".into(), "reader".into()])
        .scopes(vec!["records.page".into(), "records.extra".into()])
        .token_id("tok-1")
        .session_id("sess-1")
        .correlation_id("corr-1")
        .build();
    let base_system = SystemAccess::new("worker-alpha").with_capabilities(vec!["scan.all".into()]);

    let exec_gql = |subject: AuthSubject, system: Option<SystemAccess>, after: Option<&str>| {
        let db = db.clone();
        let query = scan_query(after, 3);
        async move {
            let schema = schema_builder(db).finish();
            let mut request = async_graphql::Request::new(query)
                .data("a".to_string())
                .data(subject);
            if let Some(system) = system {
                request = request.data(system);
            }
            schema.execute(request).await
        }
    };

    let page1 = exec_gql(base_subject.clone(), Some(base_system.clone()), None).await;
    assert!(page1.errors.is_empty(), "{:?}", page1.errors);
    let cursor = page1.data.into_json().unwrap()["visibilityItemsScan"]["pageInfo"]["continuation"]
        .as_str()
        .unwrap()
        .to_string();

    // Token refresh (token_id/session_id/correlation_id) and reordered/duplicate
    // roles/scopes must continue cleanly.
    let mut refreshed = base_subject.clone();
    refreshed.token_id = Some("tok-2".into());
    refreshed.session_id = Some("sess-2".into());
    refreshed.correlation_id = Some("corr-2".into());
    refreshed.roles = vec!["reader".into(), "admin".into(), "reader".into()];
    refreshed.scopes = vec!["records.extra".into(), "records.page".into()];
    let refreshed_resp = exec_gql(refreshed, Some(base_system.clone()), Some(&cursor)).await;
    assert!(
        refreshed_resp.errors.is_empty(),
        "token refresh and reordered grants should keep cursor valid: {:?}",
        refreshed_resp.errors
    );

    // Varying actor_id, organization_id, roles, scopes, SystemAccess name, or
    // SystemAccess capabilities must refuse with uniform CURSOR_INVALID and zero SQL.
    capture.take();
    let mut wrong_actor = base_subject.clone();
    wrong_actor.actor_id = Some("actor-2".into());
    assert_cursor_invalid_parity(
        &exec_gql(wrong_actor, Some(base_system.clone()), Some(&cursor)).await,
        "graphql wrong actor_id",
    );

    let mut wrong_org = base_subject.clone();
    wrong_org.organization_id = Some("org-2".into());
    assert_cursor_invalid_parity(
        &exec_gql(wrong_org, Some(base_system.clone()), Some(&cursor)).await,
        "graphql wrong organization_id",
    );

    let mut wrong_roles = base_subject.clone();
    wrong_roles.roles = vec!["reader".into()];
    assert_cursor_invalid_parity(
        &exec_gql(wrong_roles, Some(base_system.clone()), Some(&cursor)).await,
        "graphql changed roles",
    );

    let mut wrong_scopes = base_subject.clone();
    wrong_scopes.scopes = vec!["records.page".into()];
    assert_cursor_invalid_parity(
        &exec_gql(wrong_scopes, Some(base_system.clone()), Some(&cursor)).await,
        "graphql changed scopes",
    );

    let wrong_sys_name =
        SystemAccess::new("worker-beta").with_capabilities(vec!["scan.all".into()]);
    assert_cursor_invalid_parity(
        &exec_gql(base_subject.clone(), Some(wrong_sys_name), Some(&cursor)).await,
        "graphql changed SystemAccess name",
    );

    let wrong_sys_caps =
        SystemAccess::new("worker-alpha").with_capabilities(vec!["scan.limited".into()]);
    assert_cursor_invalid_parity(
        &exec_gql(base_subject.clone(), Some(wrong_sys_caps), Some(&cursor)).await,
        "graphql changed SystemAccess capabilities",
    );
    assert!(
        capture.take().is_empty(),
        "refused graphql cursors must not execute SQL"
    );

    // Repository surface: DbAuthContext actor_id, organization_id, roles, scopes,
    // policy_version, plus Database::with_system_access name & capabilities.
    let mut repo_auth = DbAuthContext::from_parts(
        "alice",
        vec!["admin".into()],
        vec!["records.page".into()],
        Some("tenant-1".into()),
    );
    repo_auth.organization_id = Some("org-1".into());
    repo_auth.actor_id = Some("actor-1".into());
    repo_auth.policy_version = Some("pv-1".into());
    repo_auth.token_id = Some("tok-1".into());
    let repo_db = db.clone().with_system_access(base_system.clone());

    let repo_cursor = EntityQuery::<VisibilityItem>::new()
        .fetch_authorized_scan(
            &repo_db,
            None,
            Some(&repo_auth),
            AuthorizedScanInput {
                limit: Some(3),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .page_info
        .continuation
        .unwrap();

    // Token refresh on repository DbAuthContext still works.
    let mut repo_refreshed = repo_auth.clone();
    repo_refreshed.token_id = Some("tok-2".into());
    repo_refreshed.session_id = Some("sess-2".into());
    repo_refreshed.correlation_id = Some("corr-2".into());
    assert!(
        EntityQuery::<VisibilityItem>::new()
            .fetch_authorized_scan(
                &repo_db,
                None,
                Some(&repo_refreshed),
                AuthorizedScanInput {
                    after: Some(repo_cursor.clone()),
                    limit: Some(3),
                    ..Default::default()
                },
            )
            .await
            .is_ok()
    );

    capture.take();
    let assert_repo_invalid = |err: async_graphql::Error, label: &str| {
        assert_eq!(err.message, "invalid cursor", "{label}");
        assert_eq!(
            serde_json::to_value(err.extensions.as_ref().unwrap()).unwrap(),
            serde_json::json!({ "code": "CURSOR_INVALID" }),
            "{label}"
        );
    };

    let mut repo_wrong_actor = repo_auth.clone();
    repo_wrong_actor.actor_id = Some("actor-2".into());
    let mut repo_wrong_org = repo_auth.clone();
    repo_wrong_org.organization_id = Some("org-2".into());
    let mut repo_wrong_roles = repo_auth.clone();
    repo_wrong_roles.roles = vec!["reader".into()];
    let mut repo_wrong_scopes = repo_auth.clone();
    repo_wrong_scopes.scopes = vec!["records.other".into()];
    let mut repo_wrong_pv = repo_auth.clone();
    repo_wrong_pv.policy_version = Some("pv-2".into());

    for (label, candidate_db, candidate_auth) in [
        (
            "repo wrong actor_id",
            repo_db.clone(),
            Some(repo_wrong_actor),
        ),
        (
            "repo wrong organization_id",
            repo_db.clone(),
            Some(repo_wrong_org),
        ),
        ("repo wrong roles", repo_db.clone(), Some(repo_wrong_roles)),
        (
            "repo wrong scopes",
            repo_db.clone(),
            Some(repo_wrong_scopes),
        ),
        (
            "repo wrong policy_version",
            repo_db.clone(),
            Some(repo_wrong_pv),
        ),
        (
            "repo wrong db system name",
            db.clone().with_system_access(
                SystemAccess::new("worker-beta").with_capabilities(vec!["scan.all".into()]),
            ),
            Some(repo_auth.clone()),
        ),
        (
            "repo wrong db system capabilities",
            db.clone().with_system_access(
                SystemAccess::new("worker-alpha").with_capabilities(vec!["scan.limited".into()]),
            ),
            Some(repo_auth.clone()),
        ),
        (
            "repo missing db system",
            db.clone(),
            Some(repo_auth.clone()),
        ),
    ] {
        let err = EntityQuery::<VisibilityItem>::new()
            .fetch_authorized_scan(
                &candidate_db,
                None,
                candidate_auth.as_ref(),
                AuthorizedScanInput {
                    after: Some(repo_cursor.clone()),
                    limit: Some(3),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_repo_invalid(err, label);
    }
    assert!(
        capture.take().is_empty(),
        "refused repo cursors must not execute SQL"
    );

    // GraphQL ctx DbAuthContext (ctx_auth) changes are also bound independently of AuthSubject.
    let mut ctx_auth_v1 = DbAuthContext::from_parts(
        "alice",
        vec!["admin".into()],
        vec!["records.page".into()],
        Some("tenant-1".into()),
    );
    ctx_auth_v1.policy_version = Some("pv-1".into());
    let mut ctx_auth_v2 = ctx_auth_v1.clone();
    ctx_auth_v2.policy_version = Some("pv-2".into());

    let ctx_auth_page1 = execute_with_subject(
        &db,
        "a",
        base_subject.clone(),
        Some(ctx_auth_v1.clone()),
        scan_query(None, 3),
    )
    .await;
    assert!(
        ctx_auth_page1.errors.is_empty(),
        "{:?}",
        ctx_auth_page1.errors
    );
    let ctx_auth_cursor =
        ctx_auth_page1.data.into_json().unwrap()["visibilityItemsScan"]["pageInfo"]["continuation"]
            .as_str()
            .unwrap()
            .to_string();

    let ctx_auth_same = execute_with_subject(
        &db,
        "a",
        base_subject.clone(),
        Some(ctx_auth_v1),
        scan_query(Some(&ctx_auth_cursor), 3),
    )
    .await;
    assert!(
        ctx_auth_same.errors.is_empty(),
        "{:?}",
        ctx_auth_same.errors
    );

    capture.take();
    let ctx_auth_changed = execute_with_subject(
        &db,
        "a",
        base_subject.clone(),
        Some(ctx_auth_v2),
        scan_query(Some(&ctx_auth_cursor), 3),
    )
    .await;
    assert_cursor_invalid_parity(&ctx_auth_changed, "graphql ctx_auth policy_version changed");
    let ctx_auth_removed = execute_with_subject(
        &db,
        "a",
        base_subject,
        None,
        scan_query(Some(&ctx_auth_cursor), 3),
    )
    .await;
    assert_cursor_invalid_parity(&ctx_auth_removed, "graphql ctx_auth removed");
    assert!(
        capture.take().is_empty(),
        "refused ctx_auth cursors must not execute SQL"
    );
}

mod custom_host_binding_tests {
    use super::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        table = "custom_bound_items",
        plural = "CustomBoundItems",
        auth = "none",
        keyset = "rank asc, id asc"
    )]
    struct CustomBoundItem {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "string")]
        #[sortable]
        id: String,
        #[filterable(type = "number")]
        #[sortable]
        rank: i64,
        #[filterable(type = "string")]
        owner: String,
    }

    schema_roots! { auth: "none", query_custom_ops: [], entities: [CustomBoundItem], }

    /// Host-defined caller context with no ORM AuthSubject / DbAuthContext / SystemAccess.
    #[derive(Clone, Debug)]
    struct HostCaller {
        user: String,
        tenant: String,
    }

    struct HostCallerPolicy;
    impl RowPolicy for HostCallerPolicy {
        fn read_visibility<'a>(
            &'a self,
            ctx: Option<&'a async_graphql::Context<'_>>,
            _: &'a Database,
            _: &'static str,
            _: Option<&'static str>,
            _: EntityAccessSurface,
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<ReadVisibility>>
        {
            Box::pin(async move {
                let owner = ctx
                    .and_then(|c| c.data_opt::<HostCaller>())
                    .map(|caller| caller.user.clone())
                    .unwrap_or_else(|| "a".to_string());
                let filter = CustomBoundItemWhereInput {
                    owner: Some(StringFilter {
                        eq: Some(owner),
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                Ok(ReadVisibility::Complete(ReadPredicate::from_filter::<
                    SqliteBackend,
                    _,
                >(&filter)?))
            })
        }
        fn can_read_row<'a>(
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

    async fn setup_custom_host() -> (Database, Capture) {
        let mut db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE custom_bound_items (id TEXT PRIMARY KEY, rank INTEGER NOT NULL, owner TEXT NOT NULL)",
        )
        .execute(db.pool())
        .await
        .unwrap();
        for i in 0..20 {
            sqlx::query("INSERT INTO custom_bound_items VALUES (?, ?, ?)")
                .bind(format!("row-{i:04}"))
                .bind(i as i64)
                .bind(if i % 2 == 0 { "a" } else { "b" })
                .execute(db.pool())
                .await
                .unwrap();
        }
        let capture = Capture::default();
        db.set_row_policy(HostCallerPolicy);
        let db = db
            .with_authorized_scan_config(AuthorizedScanConfig::new([9; 32], 4, 20))
            .with_read_query_observer(capture.clone());
        (db, capture)
    }

    fn custom_scan_query(after: Option<&str>, limit: usize) -> String {
        format!(
            "{{ customBoundItemsScan(page: {{limit: {limit}, after: {}}}) {{ nodes {{ id rank owner }} pageInfo {{ status continuation }} }} }}",
            serde_json::to_string(&after).unwrap()
        )
    }

    fn assert_misconfigured(response: &async_graphql::Response, label: &str) {
        assert_eq!(response.errors.len(), 1, "{label}: {:?}", response.errors);
        assert_eq!(
            response.errors[0]
                .extensions
                .as_ref()
                .and_then(|ext| ext.get("code")),
            Some(&async_graphql::Value::from("AUTHORIZATION_MISCONFIGURED")),
            "{label}: {:?}",
            response.errors
        );
    }

    #[tokio::test]
    async fn graphql_without_identity_or_host_binding_fails_closed_and_host_bindings_isolate_callers()
     {
        let (db, capture) = setup_custom_host().await;
        let schema = schema_builder(db.clone()).finish();
        let caller_a = HostCaller {
            user: "a".into(),
            tenant: "t1".into(),
        };
        let caller_b = HostCaller {
            user: "b".into(),
            tenant: "t1".into(),
        };

        // 1. Secure-by-default: GraphQL scan with custom context data only (no ORM identity
        //    and no ScanCursorBinding / with_binding_fn) fails closed before reading SQL.
        capture.take();
        let unconfigured = schema
            .execute(async_graphql::Request::new(custom_scan_query(None, 2)).data(caller_a.clone()))
            .await;
        assert_misconfigured(
            &unconfigured,
            "graphql scan without identity or host binding",
        );
        assert!(
            capture.take().is_empty(),
            "fail-closed GraphQL scan must not execute SQL"
        );

        // 2. Context-data ScanCursorBinding isolates callers on GraphQL.
        let binding_for = |caller: &HostCaller| {
            ScanCursorBinding::new(
                AuthorizedPageBinding::builder()
                    .component("user", &caller.user)
                    .component("tenant", &caller.tenant)
                    .build()
                    .unwrap(),
            )
        };
        let page1 = schema
            .execute(
                async_graphql::Request::new(custom_scan_query(None, 2))
                    .data(caller_a.clone())
                    .data(binding_for(&caller_a)),
            )
            .await;
        assert!(page1.errors.is_empty(), "{:?}", page1.errors);
        let cursor_a =
            page1.data.into_json().unwrap()["customBoundItemsScan"]["pageInfo"]["continuation"]
                .as_str()
                .unwrap()
                .to_string();
        assert!(cursor_a.starts_with("goms2.default."));

        // Same host binding continues cleanly.
        let page2 = schema
            .execute(
                async_graphql::Request::new(custom_scan_query(Some(&cursor_a), 2))
                    .data(caller_a.clone())
                    .data(binding_for(&caller_a)),
            )
            .await;
        assert!(page2.errors.is_empty(), "{:?}", page2.errors);

        // Different host binding is refused with uniform CURSOR_INVALID and zero SQL.
        capture.take();
        let replay_b = schema
            .execute(
                async_graphql::Request::new(custom_scan_query(Some(&cursor_a), 2))
                    .data(caller_b.clone())
                    .data(binding_for(&caller_b)),
            )
            .await;
        assert_cursor_invalid_parity(&replay_b, "graphql wrong ScanCursorBinding");
        assert!(capture.take().is_empty());

        // Missing host binding on replay also fails closed before SQL.
        let missing_on_replay = schema
            .execute(
                async_graphql::Request::new(custom_scan_query(Some(&cursor_a), 2))
                    .data(caller_a.clone()),
            )
            .await;
        assert_misconfigured(&missing_on_replay, "graphql missing host binding on replay");
        assert!(capture.take().is_empty());

        // Deliberately public/anonymous GraphQL scan works with an explicit host marker.
        let public_binding = ScanCursorBinding::new(
            AuthorizedPageBinding::builder()
                .component("audience", "public")
                .build()
                .unwrap(),
        );
        let pub_page = schema
            .execute(
                async_graphql::Request::new(custom_scan_query(None, 2))
                    .data(public_binding.clone()),
            )
            .await;
        assert!(pub_page.errors.is_empty(), "{:?}", pub_page.errors);
        let pub_cursor =
            pub_page.data.into_json().unwrap()["customBoundItemsScan"]["pageInfo"]["continuation"]
                .as_str()
                .unwrap()
                .to_string();
        let pub_next = schema
            .execute(
                async_graphql::Request::new(custom_scan_query(Some(&pub_cursor), 2))
                    .data(public_binding),
            )
            .await;
        assert!(pub_next.errors.is_empty(), "{:?}", pub_next.errors);

        // 3. AuthorizedScanConfig::with_binding_fn extracts host context on GraphQL
        //    and also applies on the repository surface.
        let policy_rev = Arc::new(AtomicI64::new(1));
        let rev_for_hook = policy_rev.clone();
        let hooked_db = db.clone().with_authorized_scan_config(
            AuthorizedScanConfig::new([9; 32], 4, 20).with_binding_fn(move |ctx, auth| {
                let rev = rev_for_hook.load(Ordering::Relaxed).to_string();
                if let Some(ctx) = ctx {
                    let Some(caller) = ctx.data_opt::<HostCaller>() else {
                        return Ok(None);
                    };
                    let binding = AuthorizedPageBinding::builder()
                        .component("user", &caller.user)
                        .component("tenant", &caller.tenant)
                        .component("policy-rev", &rev)
                        .build()
                        .map_err(AuthorizedPageBindingError::into_graphql_error)?;
                    Ok(Some(binding))
                } else {
                    let subject = auth
                        .and_then(|a| a.subject.as_deref())
                        .unwrap_or("repo-none");
                    let binding = AuthorizedPageBinding::builder()
                        .component("repo-subject", subject)
                        .component("policy-rev", &rev)
                        .build()
                        .map_err(AuthorizedPageBindingError::into_graphql_error)?;
                    Ok(Some(binding))
                }
            }),
        );
        let hooked_schema = schema_builder(hooked_db.clone()).finish();

        // Missing HostCaller returns Ok(None) -> GraphQL fails closed.
        capture.take();
        let missing_caller = hooked_schema
            .execute(async_graphql::Request::new(custom_scan_query(None, 2)))
            .await;
        assert_misconfigured(&missing_caller, "hook returning None without ORM identity");
        assert!(capture.take().is_empty());

        // HostCaller A issues cursor via hook, continues cleanly, refuses Caller B and rev bump.
        let hook_p1 = hooked_schema
            .execute(async_graphql::Request::new(custom_scan_query(None, 2)).data(caller_a.clone()))
            .await;
        assert!(hook_p1.errors.is_empty(), "{:?}", hook_p1.errors);
        let hook_cursor =
            hook_p1.data.into_json().unwrap()["customBoundItemsScan"]["pageInfo"]["continuation"]
                .as_str()
                .unwrap()
                .to_string();

        let hook_p2 = hooked_schema
            .execute(
                async_graphql::Request::new(custom_scan_query(Some(&hook_cursor), 2))
                    .data(caller_a.clone()),
            )
            .await;
        assert!(hook_p2.errors.is_empty(), "{:?}", hook_p2.errors);

        capture.take();
        let hook_wrong_caller = hooked_schema
            .execute(
                async_graphql::Request::new(custom_scan_query(Some(&hook_cursor), 2))
                    .data(caller_b.clone()),
            )
            .await;
        assert_cursor_invalid_parity(&hook_wrong_caller, "hook wrong HostCaller");

        policy_rev.store(2, Ordering::Relaxed);
        let hook_rev_bumped = hooked_schema
            .execute(
                async_graphql::Request::new(custom_scan_query(Some(&hook_cursor), 2))
                    .data(caller_a.clone()),
            )
            .await;
        assert_cursor_invalid_parity(&hook_rev_bumped, "hook policy revision changed");
        assert!(capture.take().is_empty());

        // Hook also enforces binding on the repository surface.
        let repo_hook_cursor = CustomBoundItem::authorized_scan(
            &hooked_db,
            CustomBoundItemWhereInput::default(),
            AuthorizedScanInput {
                limit: Some(2),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .page_info
        .continuation
        .unwrap();
        assert!(
            CustomBoundItem::authorized_scan(
                &hooked_db,
                CustomBoundItemWhereInput::default(),
                AuthorizedScanInput {
                    after: Some(repo_hook_cursor.clone()),
                    limit: Some(2),
                    ..Default::default()
                },
            )
            .await
            .is_ok()
        );
        policy_rev.store(3, Ordering::Relaxed);
        capture.take();
        let repo_hook_err = CustomBoundItem::authorized_scan(
            &hooked_db,
            CustomBoundItemWhereInput::default(),
            AuthorizedScanInput {
                after: Some(repo_hook_cursor),
                limit: Some(2),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
        assert_eq!(repo_hook_err.message, "invalid cursor");
        assert_eq!(
            serde_json::to_value(repo_hook_err.extensions.as_ref().unwrap()).unwrap(),
            serde_json::json!({ "code": "CURSOR_INVALID" })
        );
        assert!(capture.take().is_empty());

        // Hook returning an uncoded error is sanitized and executes no SQL.
        let erroring_db = db.clone().with_authorized_scan_config(
            AuthorizedScanConfig::new([9; 32], 4, 20)
                .with_binding_fn(|_, _| Err(async_graphql::Error::new("secret-internal-detail"))),
        );
        let erroring_schema = schema_builder(erroring_db).finish();
        capture.take();
        let err_resp = erroring_schema
            .execute(async_graphql::Request::new(custom_scan_query(None, 2)).data(caller_a))
            .await;
        assert_eq!(err_resp.errors.len(), 1);
        assert!(
            !err_resp.errors[0]
                .message
                .contains("secret-internal-detail")
        );
        assert!(capture.take().is_empty());

        // 4. Repository surface: EntityQuery::with_scan_cursor_binding and
        //    Database::with_scan_cursor_binding isolate repository callers too.
        let repo_bind_a = AuthorizedPageBinding::builder()
            .component("workspace", "ws-a")
            .build()
            .unwrap();
        let repo_bind_b = AuthorizedPageBinding::builder()
            .component("workspace", "ws-b")
            .build()
            .unwrap();

        let query_cursor = EntityQuery::<CustomBoundItem>::new()
            .with_scan_cursor_binding(repo_bind_a.clone())
            .fetch_authorized_scan(
                &db,
                None,
                None,
                AuthorizedScanInput {
                    limit: Some(2),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .page_info
            .continuation
            .unwrap();
        assert!(
            EntityQuery::<CustomBoundItem>::new()
                .with_scan_cursor_binding(repo_bind_a.clone())
                .fetch_authorized_scan(
                    &db,
                    None,
                    None,
                    AuthorizedScanInput {
                        after: Some(query_cursor.clone()),
                        limit: Some(2),
                        ..Default::default()
                    },
                )
                .await
                .is_ok()
        );
        capture.take();
        let query_wrong = EntityQuery::<CustomBoundItem>::new()
            .with_scan_cursor_binding(repo_bind_b.clone())
            .fetch_authorized_scan(
                &db,
                None,
                None,
                AuthorizedScanInput {
                    after: Some(query_cursor.clone()),
                    limit: Some(2),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(query_wrong.message, "invalid cursor");
        let query_missing = EntityQuery::<CustomBoundItem>::new()
            .fetch_authorized_scan(
                &db,
                None,
                None,
                AuthorizedScanInput {
                    after: Some(query_cursor),
                    limit: Some(2),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(query_missing.message, "invalid cursor");
        assert!(capture.take().is_empty());

        // Database::with_scan_cursor_binding works with generated Entity::authorized_scan.
        let db_a = db.clone().with_scan_cursor_binding(repo_bind_a);
        let db_b = db.clone().with_scan_cursor_binding(repo_bind_b);
        let db_cursor = CustomBoundItem::authorized_scan(
            &db_a,
            CustomBoundItemWhereInput::default(),
            AuthorizedScanInput {
                limit: Some(2),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .page_info
        .continuation
        .unwrap();
        assert!(
            CustomBoundItem::authorized_scan(
                &db_a,
                CustomBoundItemWhereInput::default(),
                AuthorizedScanInput {
                    after: Some(db_cursor.clone()),
                    limit: Some(2),
                    ..Default::default()
                },
            )
            .await
            .is_ok()
        );
        capture.take();
        for other_db in [&db_b, &db] {
            let err = CustomBoundItem::authorized_scan(
                other_db,
                CustomBoundItemWhereInput::default(),
                AuthorizedScanInput {
                    after: Some(db_cursor.clone()),
                    limit: Some(2),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
            assert_eq!(err.message, "invalid cursor");
            assert_eq!(
                serde_json::to_value(err.extensions.as_ref().unwrap()).unwrap(),
                serde_json::json!({ "code": "CURSOR_INVALID" })
            );
        }
        assert!(capture.take().is_empty());

        // 5. Issue-side cursor byte cap fails with AUTHORIZATION_MISCONFIGURED and raising
        //    with_max_cursor_bytes recovers.
        sqlx::query("INSERT INTO custom_bound_items VALUES (?, ?, ?)")
            .bind("x".repeat(400))
            .bind(-1_i64)
            .bind("a")
            .execute(db.pool())
            .await
            .unwrap();
        let tight_db = db.clone().with_authorized_scan_config(
            AuthorizedScanConfig::new([9; 32], 4, 20)
                .with_max_cursor_bytes(256)
                .unwrap(),
        );
        let tight_err = CustomBoundItem::authorized_scan(
            &tight_db,
            CustomBoundItemWhereInput::default(),
            AuthorizedScanInput {
                limit: Some(1),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
        assert_eq!(
            tight_err
                .extensions
                .as_ref()
                .and_then(|ext| ext.get("code")),
            Some(&async_graphql::Value::from("AUTHORIZATION_MISCONFIGURED"))
        );
        let raised_db = db.clone().with_authorized_scan_config(
            AuthorizedScanConfig::new([9; 32], 4, 20)
                .with_max_cursor_bytes(2048)
                .unwrap(),
        );
        let raised_page = CustomBoundItem::authorized_scan(
            &raised_db,
            CustomBoundItemWhereInput::default(),
            AuthorizedScanInput {
                limit: Some(1),
                ..Default::default()
            },
        )
        .await
        .expect("raising max_cursor_bytes should allow sealing the wide keyset cursor");
        let raised_cursor = raised_page
            .page_info
            .continuation
            .expect("raised scan should emit continuation");
        assert!(raised_cursor.len() > 256 && raised_cursor.len() <= 2048);
    }
}
