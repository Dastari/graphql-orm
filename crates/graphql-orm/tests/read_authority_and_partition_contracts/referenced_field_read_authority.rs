// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(feature = "sqlite")]

//! Every field that a read argument references (a `where` predicate, an
//! `orderBy` term, or a full-text search source) passes the same field read
//! policy as a selected field, on every generated surface. Relation traversal
//! enforces the target entity's auth mode and operation scopes.

use graphql_orm::async_graphql::{Request, Response};
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::prelude::*;
use std::any::Any;
use std::collections::HashSet;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

const PRIVATE_DETAIL: &str = "synthetic-private-detail";

/// A host callback failure propagated with `?`, rather than an authored
/// refusal: it carries a source and no public code.
fn host_failure() -> async_graphql::Error {
    std::io::Error::other(PRIVATE_DETAIL).into()
}

/// Field authority that denies a configurable set of policy keys, or fails
/// with a private host error for them.
#[derive(Clone, Default)]
struct FieldAuthority {
    denied: Arc<Mutex<HashSet<&'static str>>>,
    failing: Arc<Mutex<HashSet<&'static str>>>,
}
impl FieldAuthority {
    fn deny(&self, key: &'static str) {
        self.denied.lock().unwrap().insert(key);
    }
    fn fail(&self, key: &'static str) {
        self.failing.lock().unwrap().insert(key);
    }
    fn decide(&self, key: Option<&'static str>) -> async_graphql::Result<bool> {
        let Some(key) = key else { return Ok(true) };
        if self.failing.lock().unwrap().contains(key) {
            return Err(host_failure());
        }
        Ok(!self.denied.lock().unwrap().contains(key))
    }
}
impl FieldPolicy for FieldAuthority {
    fn can_read_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        policy: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move { self.decide(policy) })
    }
    fn can_read_repository_field<'a>(
        &'a self,
        _: Option<AccessContext<'a>>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        policy: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move { self.decide(policy) })
    }
    fn can_write_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

struct CountReads(Arc<AtomicUsize>);
impl ReadQueryObserver for CountReads {
    fn on_read(&self, _: &str, _: usize) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn subject() -> AuthSubject {
    AuthSubject::new("fixture-principal")
}
fn scoped(scopes: &[&str]) -> AuthSubject {
    AuthSubject::from_parts(
        "fixture-principal",
        Vec::new(),
        scopes.iter().map(|scope| (*scope).to_owned()).collect(),
        None,
    )
}
fn refused(response: &Response) -> bool {
    !response.errors.is_empty()
}
fn assert_no_private_detail(response: &Response) {
    let rendered = serde_json::to_string(response).unwrap();
    assert!(
        !rendered.contains(PRIVATE_DETAIL),
        "host callback detail reached the client: {rendered}"
    );
}
async fn execute_sql(db: &Database, statements: &[&str]) {
    for statement in statements {
        graphql_orm::sqlx::query(statement)
            .execute(db.pool())
            .await
            .unwrap();
    }
}

mod staff {
    use graphql_orm::async_graphql::SimpleObject;
    use graphql_orm::prelude::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "ref_members",
        plural = "RefMembers",
        auth = "none",
        default_sort = "id ASC"
    )]
    #[graphql_orm(search(index = true, tokenizer = "unicode61", min_token_len = 2))]
    pub struct RefMember {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,
        #[filterable(type = "string")]
        pub group_id: String,
        #[graphql_orm(searchable(weight = "A"))]
        #[filterable(type = "string")]
        #[sortable]
        pub name: String,
        #[graphql_orm(read_policy = "score.read")]
        #[filterable(type = "number")]
        #[sortable]
        pub score: i32,
        #[graphql_orm(read_policy = "notes.read")]
        #[graphql_orm(searchable(weight = "B", policy = "notes.search"))]
        pub notes: Option<String>,
    }
    impl BatchLoadEntity for RefMember {
        fn batch_column() -> &'static str {
            "group_id"
        }
        fn batch_key_from_row(row: &graphql_orm::DbRow) -> graphql_orm::Result<String> {
            DefaultBackend::try_get_string(row, "group_id")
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
    #[graphql_entity(
        backend = "sqlite",
        table = "ref_groups",
        plural = "RefGroups",
        auth = "none"
    )]
    pub struct RefGroup {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: String,
        #[graphql(skip)]
        #[relation(
            target = "RefMember",
            from = "id",
            to = "group_id",
            multiple,
            emit_fk = false
        )]
        pub members: Vec<RefMember>,
    }

    schema_roots! {
        backend: "sqlite",
        query_custom_ops: [],
        entities: [RefGroup, RefMember],
    }
}

async fn staff_db() -> (Database, FieldAuthority, Arc<AtomicUsize>) {
    let mut db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    let target =
        SchemaModel::from_entities(&[staff::RefGroup::metadata(), staff::RefMember::metadata()]);
    let plan = build_migration_plan(
        DatabaseBackend::Sqlite,
        &SchemaModel {
            extensions: Vec::new(),
            tables: Vec::new(),
        },
        &target,
    );
    for statement in &plan.statements {
        graphql_orm::sqlx::query(statement)
            .execute(db.pool())
            .await
            .unwrap();
    }
    execute_sql(
        &db,
        &[
            "INSERT INTO ref_groups (id) VALUES ('d')",
            "INSERT INTO ref_members (id, group_id, name, score, notes) VALUES ('e1','d','alpha',40,'plain'),('e2','d','beta',90,'needleword')",
        ],
    )
    .await;
    staff::RefMember::rebuild_search_index(&db).await.unwrap();
    let authority = FieldAuthority::default();
    db.set_field_policy(authority.clone());
    let reads = Arc::new(AtomicUsize::new(0));
    let db = db
        .with_authorized_scan_config(AuthorizedScanConfig::new([11; 32], 7, 64))
        .with_read_query_observer(CountReads(reads.clone()));
    (db, authority, reads)
}

#[tokio::test]
async fn every_filter_and_order_entry_point_authorizes_referenced_fields_before_sql() {
    let probes = [
        // Offset list ordering.
        "{ refMembers(orderBy: [{score: DESC}], page: {limit: 1}) { edges { node { id } } } }",
        // To-many relation filter and ordering.
        "{ refGroup(id: \"d\") { members(where: {score: {gt: 50}}) { pageInfo { totalCount } } } }",
        "{ refGroup(id: \"d\") { members(orderBy: {score: DESC}, page: {limit: 1}) { edges { node { id } } } } }",
        // Full-text search filter.
        "{ refMembersSearch(search: {query: \"alpha\"}, where: {score: {gt: 50}}) { edges { node { id } } } }",
    ];
    for probe in probes {
        let (db, authority, _) = staff_db().await;
        let schema = staff::schema_builder(db).finish();
        let allowed = schema.execute(Request::new(probe).data(subject())).await;
        assert!(allowed.errors.is_empty(), "{probe}: {:?}", allowed.errors);

        authority.deny("score.read");
        let denied = schema.execute(Request::new(probe).data(subject())).await;
        assert!(refused(&denied), "{probe} must refuse a denied field");
        let rendered = serde_json::to_string(&denied.data).unwrap();
        assert!(!rendered.contains("totalCount\":1"), "{probe}: {rendered}");
    }
}

#[tokio::test]
async fn offset_ordering_on_a_denied_field_is_refused_before_any_select() {
    let (db, authority, reads) = staff_db().await;
    authority.deny("score.read");
    let schema = staff::schema_builder(db).finish();
    let response = schema
        .execute(
            Request::new(
                "{ refMembers(orderBy: [{score: DESC}], page: {limit: 1}) { edges { node { id } } } }",
            )
            .data(subject()),
        )
        .await;
    assert!(refused(&response));
    assert_eq!(reads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn bulk_write_filters_on_a_denied_field_are_refused_without_writing() {
    for (field, mutation) in [
        (
            "updateRefMembers",
            "mutation { updateRefMembers(where: {score: {gt: 50}}, input: {name: \"renamed\"}) { success error affectedCount } }",
        ),
        (
            "deleteRefMembers",
            "mutation { deleteRefMembers(where: {score: {gt: 50}}) { success error deletedCount } }",
        ),
    ] {
        for deny in [true, false] {
            let (db, authority, _) = staff_db().await;
            if deny {
                authority.deny("score.read");
            }
            let schema = staff::schema_builder(db.clone()).finish();
            let response = schema.execute(Request::new(mutation).data(subject())).await;
            assert!(response.errors.is_empty(), "{field}: {:?}", response.errors);
            let data = response.data.into_json().unwrap();
            assert_eq!(data[field]["success"], !deny, "{field}: {data}");
            let unchanged: (i64,) = graphql_orm::sqlx::query_as(
                "SELECT COUNT(*) FROM ref_members WHERE name IN ('alpha','beta')",
            )
            .fetch_one(db.pool())
            .await
            .unwrap();
            assert_eq!(unchanged.0, if deny { 2 } else { 1 }, "{field}: {data}");
        }
    }
}

#[tokio::test]
async fn search_refuses_when_a_search_source_policy_is_denied() {
    let query =
        "{ refMembersSearch(search: {query: \"needleword\"}) { edges { score node { id } } } }";
    let (db, _, _) = staff_db().await;
    let schema = staff::schema_builder(db).finish();
    let allowed = schema.execute(Request::new(query).data(subject())).await;
    assert!(allowed.errors.is_empty(), "{:?}", allowed.errors);
    assert_eq!(
        allowed.data.into_json().unwrap()["refMembersSearch"]["edges"][0]["node"]["id"],
        "e2"
    );

    for key in ["notes.search", "notes.read"] {
        let (db, authority, reads) = staff_db().await;
        authority.deny(key);
        let schema = staff::schema_builder(db).finish();
        let response = schema.execute(Request::new(query).data(subject())).await;
        assert!(refused(&response), "{key} denial must refuse the search");
        assert_eq!(reads.load(Ordering::SeqCst), 0, "{key}");
    }
}

#[tokio::test]
async fn host_callback_errors_from_filter_and_field_reads_are_sanitized() {
    for query in [
        "{ refMembers(where: {score: {gt: 1}}) { edges { node { id } } } }",
        "{ refMembers { edges { node { id score } } } }",
        "{ refMembersSearch(search: {query: \"needleword\"}) { edges { node { id } } } }",
    ] {
        let (db, authority, _) = staff_db().await;
        authority.fail("score.read");
        authority.fail("notes.search");
        let schema = staff::schema_builder(db).finish();
        let response = schema.execute(Request::new(query).data(subject())).await;
        assert!(refused(&response), "{query}");
        assert_no_private_detail(&response);
    }
}

mod ledgers {
    use graphql_orm::async_graphql::SimpleObject;
    use graphql_orm::prelude::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "ref_ledgers",
        plural = "RefLedgers",
        auth = "none"
    )]
    #[graphql_orm(
        operation_authorization(categories = ["list"], all_scopes = ["ledgers.list"]),
        operation_authorization(categories = ["single_read"], all_scopes = ["ledgers.read"])
    )]
    pub struct RefLedger {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[filterable(type = "string")]
        #[sortable]
        pub id: String,
        #[filterable(type = "string")]
        pub owner_id: String,
        #[filterable(type = "number")]
        pub amount: i32,
    }
    impl BatchLoadEntity for RefLedger {
        fn batch_column() -> &'static str {
            "owner_id"
        }
        fn batch_key_from_row(row: &graphql_orm::DbRow) -> graphql_orm::Result<String> {
            DefaultBackend::try_get_string(row, "owner_id")
        }
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "ref_vaults",
        plural = "RefVaults",
        auth = "required"
    )]
    pub struct RefVault {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: String,
        pub owner_id: String,
    }
    impl BatchLoadEntity for RefVault {
        fn batch_column() -> &'static str {
            "owner_id"
        }
        fn batch_key_from_row(row: &graphql_orm::DbRow) -> graphql_orm::Result<String> {
            DefaultBackend::try_get_string(row, "owner_id")
        }
    }

    /// Declares read scopes only for shapes a traversal does not map to.
    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "ref_archives",
        plural = "RefArchives",
        auth = "none",
        keyset = "id asc",
        query_shapes = "single,keyset"
    )]
    #[graphql_orm(
        operation_authorization(categories = ["single_read"], all_scopes = ["archives.read"]),
        operation_authorization(categories = ["keyset_list"], all_scopes = ["archives.page"])
    )]
    pub struct RefArchive {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: String,
        pub owner_id: String,
    }
    impl BatchLoadEntity for RefArchive {
        fn batch_column() -> &'static str {
            "owner_id"
        }
        fn batch_key_from_row(row: &graphql_orm::DbRow) -> graphql_orm::Result<String> {
            DefaultBackend::try_get_string(row, "owner_id")
        }
    }

    /// Declares scopes only for the list shape.
    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "ref_badges",
        plural = "RefBadges",
        auth = "none",
        query_shapes = "list"
    )]
    #[graphql_orm(operation_authorization(categories = ["list"], all_scopes = ["badges.list"]))]
    pub struct RefBadge {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: String,
    }
    impl BatchLoadEntity for RefBadge {
        fn batch_column() -> &'static str {
            "id"
        }
        fn batch_key_from_row(row: &graphql_orm::DbRow) -> graphql_orm::Result<String> {
            DefaultBackend::try_get_string(row, "id")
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
    #[graphql_entity(
        backend = "sqlite",
        table = "ref_owners",
        plural = "RefOwners",
        auth = "none"
    )]
    pub struct RefOwner {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: String,
        pub ledger_id: String,
        pub badge_id: String,
        #[graphql(skip)]
        #[relation(
            target = "RefArchive",
            from = "id",
            to = "owner_id",
            multiple,
            emit_fk = false
        )]
        pub archives: Vec<RefArchive>,
        #[graphql(skip)]
        #[relation(target = "RefBadge", from = "badge_id", to = "id", emit_fk = false)]
        pub badge: Option<RefBadge>,
        #[graphql(skip)]
        #[relation(
            target = "RefLedger",
            from = "id",
            to = "owner_id",
            multiple,
            emit_fk = false
        )]
        pub ledgers: Vec<RefLedger>,
        #[graphql(skip)]
        #[relation(target = "RefLedger", from = "ledger_id", to = "id", emit_fk = false)]
        pub ledger: Option<RefLedger>,
        #[graphql(skip)]
        #[relation(
            target = "RefVault",
            from = "id",
            to = "owner_id",
            multiple,
            emit_fk = false
        )]
        pub vaults: Vec<RefVault>,
        /// To-one relation to a root-guarded target, with its own field policy.
        #[graphql(skip)]
        #[graphql_orm(read_policy = "guarded.ledger.read")]
        #[relation(target = "RefLedger", from = "ledger_id", to = "id", emit_fk = false)]
        pub guarded_ledger: Option<RefLedger>,
        /// To-many relation to a root-guarded target, with its own field policy.
        #[graphql(skip)]
        #[graphql_orm(read_policy = "guarded.ledgers.read")]
        #[relation(
            target = "RefLedger",
            from = "id",
            to = "owner_id",
            multiple,
            emit_fk = false
        )]
        pub guarded_ledgers: Vec<RefLedger>,
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "ref_holders",
        plural = "RefHolders",
        auth = "none"
    )]
    pub struct RefHolder {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: String,
        #[relation(
            target = "RefLedger",
            from = "id",
            to = "owner_id",
            multiple,
            filter,
            emit_fk = false,
            order_aggregate(name = "LedgerCount", aggregate = "count")
        )]
        pub ledgers: Vec<RefLedger>,
    }

    schema_roots! {
        backend: "sqlite",
        query_custom_ops: [],
        entities: [RefOwner, RefLedger, RefVault, RefHolder, RefArchive, RefBadge],
    }
}

async fn ledger_schema()
-> async_graphql::Schema<ledgers::QueryRoot, ledgers::MutationRoot, ledgers::SubscriptionRoot> {
    let db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    execute_sql(
        &db,
        &[
            "CREATE TABLE ref_owners (id TEXT PRIMARY KEY, ledger_id TEXT NOT NULL, badge_id TEXT NOT NULL)",
            "CREATE TABLE ref_archives (id TEXT PRIMARY KEY, owner_id TEXT NOT NULL)",
            "CREATE TABLE ref_badges (id TEXT PRIMARY KEY)",
            "INSERT INTO ref_archives VALUES ('a1','o')",
            "INSERT INTO ref_badges VALUES ('b1')",
            "CREATE TABLE ref_ledgers (id TEXT PRIMARY KEY, owner_id TEXT NOT NULL, amount INTEGER NOT NULL)",
            "CREATE TABLE ref_vaults (id TEXT PRIMARY KEY, owner_id TEXT NOT NULL)",
            "CREATE TABLE ref_holders (id TEXT PRIMARY KEY)",
            "INSERT INTO ref_owners VALUES ('o','l1','b1')",
            "INSERT INTO ref_ledgers VALUES ('l1','o',10),('l2','o',20)",
            "INSERT INTO ref_vaults VALUES ('v1','o')",
            "INSERT INTO ref_holders VALUES ('o'),('p')",
        ],
    )
    .await;
    ledgers::schema_builder(db).finish()
}

#[tokio::test]
async fn relation_traversal_enforces_the_target_operation_scopes() {
    let schema = ledger_schema().await;
    for (query, scope) in [
        (
            "{ refOwner(id: \"o\") { ledgers { edges { node { id } } } } }",
            "ledgers.list",
        ),
        ("{ refOwner(id: \"o\") { ledger { id } } }", "ledgers.read"),
        (
            "{ refHolders(where: {ledgers: [{amount: {gt: 15}}]}) { edges { node { id } } } }",
            "ledgers.list",
        ),
        (
            "{ refHolders(orderBy: [{LedgerCount: DESC}]) { edges { node { id } } } }",
            "ledgers.list",
        ),
    ] {
        let denied = schema.execute(Request::new(query).data(subject())).await;
        assert!(refused(&denied), "{query} must require {scope}");
        let rendered = serde_json::to_string(&denied.data).unwrap();
        assert!(!rendered.contains("\"l1\""), "{query}: {rendered}");

        let granted = schema
            .execute(Request::new(query).data(scoped(&[scope])))
            .await;
        assert!(granted.errors.is_empty(), "{query}: {:?}", granted.errors);
    }
}

#[tokio::test]
async fn traversal_into_an_undeclared_category_requires_every_declared_read_scope() {
    let schema = ledger_schema().await;
    for (query, required, leaked) in [
        // To-many maps to `list`, which the target does not declare: both of
        // its declared read categories (`single_read`, `keyset_list`) apply.
        (
            "{ refOwner(id: \"o\") { archives { edges { node { id } } } } }",
            &["archives.read", "archives.page"][..],
            "\"a1\"",
        ),
        // To-one maps to `single_read`, which the target does not declare.
        (
            "{ refOwner(id: \"o\") { badge { id } } }",
            &["badges.list"][..],
            "\"b1\"",
        ),
    ] {
        let denied = schema.execute(Request::new(query).data(subject())).await;
        assert!(refused(&denied), "{query} must require {required:?}");
        let rendered = serde_json::to_string(&denied.data).unwrap();
        assert!(!rendered.contains(leaked), "{query}: {rendered}");

        // Holding only some of the declared read scopes is not enough.
        for partial in required {
            if required.len() == 1 {
                break;
            }
            let response = schema
                .execute(Request::new(query).data(scoped(&[partial])))
                .await;
            assert!(refused(&response), "{query} with only {partial}");
            let rendered = serde_json::to_string(&response.data).unwrap();
            assert!(!rendered.contains(leaked), "{query}: {rendered}");
        }

        let granted = schema
            .execute(Request::new(query).data(scoped(required)))
            .await;
        assert!(granted.errors.is_empty(), "{query}: {:?}", granted.errors);
        let rendered = serde_json::to_string(&granted.data).unwrap();
        assert!(rendered.contains(leaked), "{query}: {rendered}");
    }
}

/// The resolver catalogue (#544) names a root as a traversal's requirement
/// only for the traversals the tests above and below show to enforce exactly
/// that root's requirement.
#[test]
fn resolver_catalogue_references_match_the_enforced_traversal_requirements() {
    use graphql_orm::graphql::orm::{GraphqlOperationKind, GraphqlResolverAuthorization};
    let resolvers = ledgers::graphql_orm_resolver_catalog().expect("resolver catalogue");
    let same_as = |root: &str| GraphqlResolverAuthorization::SameAsRoot {
        kind: GraphqlOperationKind::Query,
        field_name: root.to_owned(),
    };
    for (field, expected) in [
        // `list` and `single_read` declare fixed scopes.
        ("ledgers", same_as("refLedgers")),
        ("ledger", same_as("refLedger")),
        // No read category is declared: the auth mode alone applies.
        ("vaults", same_as("refVaults")),
        // The mapped category is undeclared while others are declared, so the
        // traversal requires more than any one root.
        ("archives", GraphqlResolverAuthorization::SubgraphOnly),
        ("badge", GraphqlResolverAuthorization::SubgraphOnly),
        // The same targets are `same_as_root` above, but a declared field
        // policy on the relation is enforced by the subgraph and is stricter
        // than any root's requirement.
        ("guardedLedger", GraphqlResolverAuthorization::SubgraphOnly),
        ("guardedLedgers", GraphqlResolverAuthorization::SubgraphOnly),
    ] {
        let relation = resolvers
            .relation("RefOwner", field)
            .unwrap_or_else(|| panic!("RefOwner.{field} is not catalogued"));
        assert_eq!(relation.authorization, expected, "RefOwner.{field}");
        assert_eq!(
            relation.has_field_policy,
            field.starts_with("guarded"),
            "RefOwner.{field}"
        );
    }
    let exported = resolvers.export_json().unwrap();
    for scope in ["ledgers.list", "ledgers.read", "archives.", "badges.list"] {
        assert!(!exported.contains(scope), "{scope} is disclosed");
    }
}

#[tokio::test]
async fn relation_traversal_enforces_the_target_auth_mode() {
    let schema = ledger_schema().await;
    let query = "{ refOwner(id: \"o\") { vaults { edges { node { id } } } } }";
    let anonymous = schema.execute(Request::new(query)).await;
    assert!(
        refused(&anonymous),
        "a required-auth target needs a subject"
    );
    let signed_in = schema.execute(Request::new(query).data(subject())).await;
    assert!(signed_in.errors.is_empty(), "{:?}", signed_in.errors);
}

mod repository_notes {
    use graphql_orm::prelude::*;

    #[derive(RepositoryEntity, Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
    #[repository_entity(backend = "sqlite", table = "ref_repo_notes", plural = "RefRepoNotes")]
    #[graphql_orm(search(index = true, tokenizer = "unicode61"))]
    pub struct RefRepoNote {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        pub id: String,
        #[graphql_orm(searchable(weight = "A"))]
        pub title: String,
        #[graphql_orm(read_policy = "note.body.read")]
        #[graphql_orm(searchable(weight = "B", policy = "note.body.search"))]
        pub body: Option<String>,
    }
}

#[tokio::test]
async fn repository_search_refuses_when_a_search_source_policy_is_denied() {
    use repository_notes::RefRepoNote;
    let mut db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    execute_sql(
        &db,
        &[
            "CREATE TABLE ref_repo_notes (id TEXT PRIMARY KEY, title TEXT NOT NULL, body TEXT)",
            "INSERT INTO ref_repo_notes VALUES ('n1','public title','needleword secret')",
        ],
    )
    .await;
    let authority = FieldAuthority::default();
    db.set_field_policy(authority.clone());
    let search = || SearchInput {
        query: "needleword".to_owned(),
        mode: Some(SearchMode::Plain),
        min_score: None,
    };
    let hits = RefRepoNote::search_db(&db, search())
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);

    authority.deny("note.body.search");
    let denied = RefRepoNote::search_db(&db, search()).fetch_all().await;
    assert!(
        denied.is_err(),
        "a denied search source must refuse the repository search"
    );
}

mod tagged_docs {
    use graphql_orm::prelude::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "ref_docs",
        plural = "RefDocs",
        auth = "none"
    )]
    #[graphql_orm(search(index = true, tokenizer = "unicode61", min_token_len = 2))]
    pub struct RefDoc {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: String,
        #[graphql_orm(searchable(weight = "A"))]
        pub title: String,
        #[relation(
            target = "RefTag",
            from = "id",
            to = "doc_id",
            multiple,
            filter,
            emit_fk = false
        )]
        pub tags: Vec<RefTag>,
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "ref_tags",
        plural = "RefTags",
        auth = "none"
    )]
    pub struct RefTag {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: String,
        pub doc_id: String,
        #[filterable(type = "string")]
        pub label: String,
    }

    schema_roots! {
        backend: "sqlite",
        query_custom_ops: [],
        entities: [RefDoc, RefTag],
    }
}

#[tokio::test]
async fn native_and_fallback_search_refuse_an_unprepared_relation_filter() {
    use tagged_docs::{RefDoc, RefDocWhereInput, RefTag, RefTagWhereInput};
    for native in [true, false] {
        let pool = graphql_orm::sqlx::SqlitePool::connect("sqlite::memory:")
            .await
            .unwrap();
        if native {
            let target = SchemaModel::from_entities(&[RefDoc::metadata(), RefTag::metadata()]);
            let plan = build_migration_plan(
                DatabaseBackend::Sqlite,
                &SchemaModel {
                    extensions: Vec::new(),
                    tables: Vec::new(),
                },
                &target,
            );
            for statement in &plan.statements {
                graphql_orm::sqlx::query(statement)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
        } else {
            for statement in [
                "CREATE TABLE ref_docs (id TEXT PRIMARY KEY, title TEXT NOT NULL)",
                "CREATE TABLE ref_tags (id TEXT PRIMARY KEY, doc_id TEXT NOT NULL, label TEXT NOT NULL)",
            ] {
                graphql_orm::sqlx::query(statement)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
        }
        for statement in [
            "INSERT INTO ref_docs VALUES ('a','orbit notes'),('b','orbit plans')",
            "INSERT INTO ref_tags VALUES ('t','a','kept')",
        ] {
            graphql_orm::sqlx::query(statement)
                .execute(&pool)
                .await
                .unwrap();
        }
        let db = Database::<SqliteBackend>::new(pool.clone());
        if native {
            RefDoc::rebuild_search_index(&db).await.unwrap();
        }
        let unprepared = RefDocWhereInput {
            tags: Some(vec![RefTagWhereInput {
                label: Some(StringFilter {
                    eq: Some("kept".to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            }]),
            ..Default::default()
        };
        let search = || SearchInput {
            query: "orbit".to_owned(),
            mode: Some(SearchMode::Plain),
            min_score: None,
        };
        let all = RefDoc::search(&pool, search())
            .filter(unprepared.clone())
            .fetch_all()
            .await;
        assert!(all.is_err(), "native={native}: {:?}", all.map(|h| h.len()));
        let connection = RefDoc::search(&pool, search())
            .filter(unprepared)
            .fetch_connection()
            .await;
        assert!(connection.is_err(), "native={native}");
    }
}

mod keyed {
    use graphql_orm::prelude::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "ref_keyed",
        plural = "RefKeyeds",
        auth = "none",
        federation_key
    )]
    pub struct RefKeyed {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: String,
    }

    schema_roots! {
        backend: "sqlite",
        query_custom_ops: [],
        entities: [RefKeyed],
    }
}

struct FailingEntityAndRowPolicy {
    fail_entity: bool,
}
impl EntityPolicy for FailingEntityAndRowPolicy {
    fn can_access_entity<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessKind,
        _: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        let fail = self.fail_entity;
        Box::pin(async move { if fail { Err(host_failure()) } else { Ok(true) } })
    }
}
impl RowPolicy for FailingEntityAndRowPolicy {
    fn read_visibility<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        Box::pin(async { Err(host_failure()) })
    }
    fn can_read_row<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        _: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Err(host_failure()) })
    }
    fn can_write_row<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        _: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

#[tokio::test]
async fn host_callback_errors_from_federation_and_list_visibility_are_sanitized() {
    for (fail_entity, query) in [
        (
            true,
            "{ _entities(representations: [{__typename: \"RefKeyed\", id: \"k\"}]) { ... on RefKeyed { id } } }",
        ),
        (
            false,
            "{ _entities(representations: [{__typename: \"RefKeyed\", id: \"k\"}]) { ... on RefKeyed { id } } }",
        ),
        (false, "{ refKeyeds { edges { node { id } } } }"),
    ] {
        let mut db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
        execute_sql(
            &db,
            &[
                "CREATE TABLE ref_keyed (id TEXT PRIMARY KEY)",
                "INSERT INTO ref_keyed VALUES ('k')",
            ],
        )
        .await;
        db.set_entity_policy(FailingEntityAndRowPolicy { fail_entity });
        db.set_row_policy(FailingEntityAndRowPolicy { fail_entity });
        let schema = keyed::schema_builder(db).finish();
        let response = schema.execute(Request::new(query).data(subject())).await;
        assert!(refused(&response), "{query}");
        assert_no_private_detail(&response);
    }
}

mod catalog {
    use graphql_orm::async_graphql::SimpleObject;
    use graphql_orm::prelude::*;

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
    #[graphql_entity(
        backend = "sqlite",
        table = "ref_catalogs",
        plural = "RefCatalogs",
        auth = "none"
    )]
    #[graphql_orm(search(index = true, tokenizer = "unicode61", min_token_len = 2))]
    pub struct RefCatalog {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: String,
        #[graphql_orm(searchable(weight = "A"))]
        pub title: String,
        #[graphql_orm(search_relation(fields = ["label"], policy = "labels.search"))]
        #[relation(
            target = "RefLabel",
            from = "id",
            to = "catalog_id",
            multiple,
            emit_fk = false
        )]
        pub labels: Vec<RefLabel>,
    }

    #[graphql_orm::async_graphql::ComplexObject]
    impl RefCatalog {}

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "ref_labels",
        plural = "RefLabels",
        auth = "none"
    )]
    #[graphql_orm(operation_authorization(categories = ["list"], all_scopes = ["labels.list"]))]
    pub struct RefLabel {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: String,
        pub catalog_id: String,
        #[graphql_orm(read_policy = "label.read")]
        pub label: String,
    }

    schema_roots! {
        backend: "sqlite",
        query_custom_ops: [],
        entities: [RefCatalog, RefLabel],
    }
}

#[tokio::test]
async fn relation_search_sources_require_the_relation_and_target_field_policies() {
    use catalog::{RefCatalog, RefLabel};
    let setup = || async {
        let mut db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
        let target = SchemaModel::from_entities(&[RefCatalog::metadata(), RefLabel::metadata()]);
        let plan = build_migration_plan(
            DatabaseBackend::Sqlite,
            &SchemaModel {
                extensions: Vec::new(),
                tables: Vec::new(),
            },
            &target,
        );
        for statement in &plan.statements {
            graphql_orm::sqlx::query(statement)
                .execute(db.pool())
                .await
                .unwrap();
        }
        execute_sql(
            &db,
            &[
                "INSERT INTO ref_catalogs (id, title) VALUES ('c1','plain title')",
                "INSERT INTO ref_labels (id, catalog_id, label) VALUES ('l1','c1','needleword')",
            ],
        )
        .await;
        RefCatalog::rebuild_search_index(&db).await.unwrap();
        let authority = FieldAuthority::default();
        db.set_field_policy(authority.clone());
        let db = db.with_authorized_scan_config(AuthorizedScanConfig::new([11; 32], 7, 64));
        (db, authority)
    };
    let search = || SearchInput {
        query: "plain".to_owned(),
        mode: Some(SearchMode::Plain),
        min_score: None,
    };
    let query = "{ refCatalogsSearch(search: {query: \"plain\"}) { edges { node { id } } } }";

    let (db, _) = setup().await;
    let hits = RefCatalog::search_db(&db, search())
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    let schema = catalog::schema_builder(db).finish();
    // The relation source traverses into the target: its `list` scope applies.
    let unscoped = schema.execute(Request::new(query).data(subject())).await;
    assert!(
        refused(&unscoped),
        "relation search text must require the target's traversal scope"
    );
    let allowed = schema
        .execute(Request::new(query).data(scoped(&["labels.list"])))
        .await;
    assert!(allowed.errors.is_empty(), "{:?}", allowed.errors);

    for key in ["labels.search", "label.read"] {
        let (db, authority) = setup().await;
        authority.deny(key);
        let repository = RefCatalog::search_db(&db, search()).fetch_all().await;
        assert!(repository.is_err(), "{key} denial must refuse search_db");
        let schema = catalog::schema_builder(db).finish();
        let response = schema
            .execute(Request::new(query).data(scoped(&["labels.list"])))
            .await;
        assert!(
            refused(&response),
            "{key} denial must refuse the search root"
        );
    }
}

#[tokio::test]
async fn row_dependent_field_policy_filters_graphql_search_hits_and_counts() {
    #[derive(Clone, Default)]
    struct RowDependentNotesPolicy {
        denied_row_id: &'static str,
    }

    impl FieldPolicy for RowDependentNotesPolicy {
        fn can_read_field<'a>(
            &'a self,
            _: &'a async_graphql::Context<'_>,
            _: &'a Database,
            entity: &'static str,
            field: &'static str,
            _: Option<&'static str>,
            record: Option<&'a (dyn Any + Send + Sync)>,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async move {
                if entity == "RefMember"
                    && field == "notes"
                    && let Some(member) = record.and_then(|r| r.downcast_ref::<staff::RefMember>())
                {
                    return Ok(member.id != self.denied_row_id);
                }
                Ok(true)
            })
        }

        fn can_read_repository_field<'a>(
            &'a self,
            _: Option<AccessContext<'a>>,
            _: &'a Database,
            entity: &'static str,
            field: &'static str,
            policy_key: Option<&'static str>,
            record: Option<&'a (dyn Any + Send + Sync)>,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async move {
                if entity == "RefMember"
                    && field == "notes"
                    && policy_key == Some("notes.search")
                    && let Some(member) = record.and_then(|r| r.downcast_ref::<staff::RefMember>())
                {
                    return Ok(member.id != self.denied_row_id);
                }
                Ok(true)
            })
        }

        fn can_write_field<'a>(
            &'a self,
            _: &'a async_graphql::Context<'_>,
            _: &'a Database,
            _: &'static str,
            _: &'static str,
            _: Option<&'static str>,
            _: Option<&'a (dyn Any + Send + Sync)>,
            _: Option<&'a (dyn Any + Send + Sync)>,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async { Ok(true) })
        }
    }

    for with_scan_config in [true, false] {
        let mut db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
        let target = SchemaModel::from_entities(&[
            staff::RefGroup::metadata(),
            staff::RefMember::metadata(),
        ]);
        let plan = build_migration_plan(
            DatabaseBackend::Sqlite,
            &SchemaModel {
                extensions: Vec::new(),
                tables: Vec::new(),
            },
            &target,
        );
        for statement in &plan.statements {
            graphql_orm::sqlx::query(statement)
                .execute(db.pool())
                .await
                .unwrap();
        }
        execute_sql(
            &db,
            &[
                "INSERT INTO ref_groups (id) VALUES ('d')",
                "INSERT INTO ref_members (id, group_id, name, score, notes) VALUES \
                 ('e1','d','alpha sharedterm',40,'plain'),\
                 ('e2','d','beta sharedterm',90,'needleword')",
            ],
        )
        .await;
        staff::RefMember::rebuild_search_index(&db).await.unwrap();
        db.set_field_policy(RowDependentNotesPolicy {
            denied_row_id: "e2",
        });
        let db = if with_scan_config {
            db.with_authorized_scan_config(AuthorizedScanConfig::new([11; 32], 7, 64))
        } else {
            db
        };

        // Repository search must also enforce row-dependent search policy keys.
        let repo_denied = staff::RefMember::search_db(
            &db,
            SearchInput {
                query: "needleword".to_owned(),
                mode: Some(SearchMode::Plain),
                min_score: None,
            },
        )
        .fetch_all()
        .await;
        assert!(
            repo_denied.is_err(),
            "row-dependent search policy denial must refuse matching repository hit"
        );

        let schema = staff::schema_builder(db).finish();

        // Searching a term that exists only in e2's row-denied notes field must
        // return no hits and totalCount 0 even when only `id` is selected.
        let hidden = schema
            .execute(Request::new(
                "{ refMembersSearch(search: {query: \"needleword\"}) { edges { node { id } } pageInfo { totalCount hasNextPage } } }",
            ))
            .await;
        assert!(
            hidden.errors.is_empty(),
            "with_scan_config={with_scan_config}: {:?}",
            hidden.errors
        );
        let hidden_json = hidden.data.into_json().unwrap();
        assert_eq!(
            hidden_json["refMembersSearch"]["edges"],
            serde_json::json!([]),
            "with_scan_config={with_scan_config}: row-denied search source must not surface hit"
        );
        assert_eq!(
            hidden_json["refMembersSearch"]["pageInfo"]["totalCount"],
            serde_json::json!(0),
            "with_scan_config={with_scan_config}: row-denied search source must not inflate totalCount"
        );
        assert_eq!(
            hidden_json["refMembersSearch"]["pageInfo"]["hasNextPage"],
            serde_json::json!(false),
        );

        // Searching a shared term returns only e1 and counts only e1.
        let shared = schema
            .execute(Request::new(
                "{ refMembersSearch(search: {query: \"sharedterm\"}, page: {limit: 1}) { edges { node { id } } pageInfo { totalCount hasNextPage } } }",
            ))
            .await;
        assert!(
            shared.errors.is_empty(),
            "with_scan_config={with_scan_config}: {:?}",
            shared.errors
        );
        let shared_json = shared.data.into_json().unwrap();
        assert_eq!(
            shared_json["refMembersSearch"]["edges"],
            serde_json::json!([{"node": {"id": "e1"}}]),
            "with_scan_config={with_scan_config}"
        );
        assert_eq!(
            shared_json["refMembersSearch"]["pageInfo"]["totalCount"],
            serde_json::json!(1),
            "with_scan_config={with_scan_config}"
        );
        assert_eq!(
            shared_json["refMembersSearch"]["pageInfo"]["hasNextPage"],
            serde_json::json!(false),
            "with_scan_config={with_scan_config}"
        );
    }
}

async fn seeded_staff_members(count: usize) -> Database {
    let db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    let target =
        SchemaModel::from_entities(&[staff::RefGroup::metadata(), staff::RefMember::metadata()]);
    let plan = build_migration_plan(
        DatabaseBackend::Sqlite,
        &SchemaModel {
            extensions: Vec::new(),
            tables: Vec::new(),
        },
        &target,
    );
    for statement in &plan.statements {
        graphql_orm::sqlx::query(statement)
            .execute(db.pool())
            .await
            .unwrap();
    }
    execute_sql(&db, &["INSERT INTO ref_groups (id) VALUES ('d')"]).await;
    for index in 0..count {
        graphql_orm::sqlx::query(
            "INSERT INTO ref_members (id, group_id, name, score, notes) VALUES (?1, 'd', ?2, 10, 'plain')",
        )
        .bind(format!("m{index:03}"))
        .bind(format!("member {index} commonterm"))
        .execute(db.pool())
        .await
        .unwrap();
    }
    staff::RefMember::rebuild_search_index(&db).await.unwrap();
    db
}

#[tokio::test]
async fn field_policy_search_scan_budget_returns_page_limit_exceeded_and_honours_unbounded() {
    let query = "{ refMembersSearch(search: {query: \"commonterm\"}, page: {limit: 2}) { edges { node { id } } pageInfo { totalCount hasNextPage } } }";

    // Exceeding `PaginationConfig::max_scanned_rows` without `AuthorizedScanConfig`
    // returns `PAGE_LIMIT_EXCEEDED`.
    let mut db = seeded_staff_members(12).await;
    db.set_field_policy(FieldAuthority::default());
    let limited_pagination = db.clone().with_pagination_config(PaginationConfig {
        max_scanned_rows: Some(5),
        ..PaginationConfig::default()
    });
    let response = staff::schema_builder(limited_pagination)
        .finish()
        .execute(Request::new(query).data(subject()))
        .await;
    assert_eq!(response.errors.len(), 1, "{response:?}");
    assert_eq!(
        response.errors[0].extensions.as_ref().unwrap().get("code"),
        Some(&async_graphql::Value::from("PAGE_LIMIT_EXCEEDED"))
    );

    // Exceeding `AuthorizedScanConfig` on a field-policy-only search scan also
    // returns `PAGE_LIMIT_EXCEEDED`.
    let limited_scan = db
        .clone()
        .with_authorized_scan_config(AuthorizedScanConfig::new([11; 32], 3, 5));
    let response = staff::schema_builder(limited_scan)
        .finish()
        .execute(Request::new(query).data(subject()))
        .await;
    assert_eq!(response.errors.len(), 1, "{response:?}");
    assert_eq!(
        response.errors[0].extensions.as_ref().unwrap().get("code"),
        Some(&async_graphql::Value::from("PAGE_LIMIT_EXCEEDED"))
    );

    // Matching the exact budget boundary succeeds without false refusal.
    let exact_boundary = db.clone().with_pagination_config(PaginationConfig {
        max_scanned_rows: Some(12),
        ..PaginationConfig::default()
    });
    let response = staff::schema_builder(exact_boundary)
        .finish()
        .execute(Request::new(query).data(subject()))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = response.data.into_json().unwrap();
    assert_eq!(data["refMembersSearch"]["pageInfo"]["totalCount"], 12);
    assert_eq!(data["refMembersSearch"]["pageInfo"]["hasNextPage"], true);

    // `PaginationConfig::max_scanned_rows: None` scans across multiple batches
    // without imposing a hidden cap.
    let mut db_many = seeded_staff_members(125).await;
    db_many.set_field_policy(FieldAuthority::default());
    let unbounded = db_many.with_pagination_config(PaginationConfig {
        max_scanned_rows: None,
        ..PaginationConfig::default()
    });
    let response = staff::schema_builder(unbounded)
        .finish()
        .execute(Request::new(query).data(subject()))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = response.data.into_json().unwrap();
    assert_eq!(data["refMembersSearch"]["pageInfo"]["totalCount"], 125);
    assert_eq!(
        data["refMembersSearch"]["edges"].as_array().unwrap().len(),
        2
    );
}

#[tokio::test]
async fn row_independent_field_policy_restores_native_search_fast_path() {
    #[derive(Clone)]
    struct CountingPolicy {
        row_independent: bool,
        record_checks: Arc<AtomicUsize>,
    }

    impl FieldPolicy for CountingPolicy {
        fn is_read_field_row_independent(
            &self,
            _: &'static str,
            _: &'static str,
            _: Option<&'static str>,
        ) -> bool {
            self.row_independent
        }

        fn can_read_field<'a>(
            &'a self,
            _: &'a async_graphql::Context<'_>,
            _: &'a Database,
            _: &'static str,
            field: &'static str,
            _: Option<&'static str>,
            record: Option<&'a (dyn Any + Send + Sync)>,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            if record.is_some() && matches!(field, "name" | "notes") {
                self.record_checks.fetch_add(1, Ordering::SeqCst);
            }
            Box::pin(async { Ok(true) })
        }

        fn can_write_field<'a>(
            &'a self,
            _: &'a async_graphql::Context<'_>,
            _: &'a Database,
            _: &'static str,
            _: &'static str,
            _: Option<&'static str>,
            _: Option<&'a (dyn Any + Send + Sync)>,
            _: Option<&'a (dyn Any + Send + Sync)>,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async { Ok(true) })
        }
    }

    let query = "{ refMembersSearch(search: {query: \"commonterm\"}, page: {limit: 2}) { edges { node { id } } pageInfo { totalCount } } }";

    // Default (`is_read_field_row_independent == false`) checks every hit.
    let mut db_default = seeded_staff_members(25).await;
    let default_checks = Arc::new(AtomicUsize::new(0));
    db_default.set_field_policy(CountingPolicy {
        row_independent: false,
        record_checks: default_checks.clone(),
    });
    let response = staff::schema_builder(db_default)
        .finish()
        .execute(Request::new(query).data(subject()))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert!(
        default_checks.load(Ordering::SeqCst) >= 25,
        "default policy must inspect every matching hit, got {}",
        default_checks.load(Ordering::SeqCst)
    );

    // Explicit opt-in (`is_read_field_row_independent == true`) uses the native
    // connection path directly without per-hit field callbacks.
    let mut db_fast = seeded_staff_members(25).await;
    let fast_checks = Arc::new(AtomicUsize::new(0));
    db_fast.set_field_policy(CountingPolicy {
        row_independent: true,
        record_checks: fast_checks.clone(),
    });
    let response = staff::schema_builder(db_fast)
        .finish()
        .execute(Request::new(query).data(subject()))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = response.data.into_json().unwrap();
    assert_eq!(data["refMembersSearch"]["pageInfo"]["totalCount"], 25);
    assert_eq!(
        data["refMembersSearch"]["edges"].as_array().unwrap().len(),
        2
    );
    assert_eq!(
        fast_checks.load(Ordering::SeqCst),
        0,
        "row-independent policy must take the single-query native fast path"
    );
}

#[tokio::test]
async fn row_dependent_field_policy_enforces_search_relation_target_rows() {
    use catalog::{RefCatalog, RefLabel};

    #[derive(Clone)]
    struct TargetRowLabelPolicy {
        denied_label_id: &'static str,
        row_independent: bool,
        target_record_checks: Arc<AtomicUsize>,
    }

    impl FieldPolicy for TargetRowLabelPolicy {
        fn is_read_field_row_independent(
            &self,
            _: &'static str,
            _: &'static str,
            _: Option<&'static str>,
        ) -> bool {
            self.row_independent
        }

        fn can_read_field<'a>(
            &'a self,
            _: &'a async_graphql::Context<'_>,
            _: &'a Database,
            entity: &'static str,
            field: &'static str,
            _: Option<&'static str>,
            record: Option<&'a (dyn Any + Send + Sync)>,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async move {
                if entity == "RefLabel"
                    && field == "label"
                    && let Some(label) = record.and_then(|r| r.downcast_ref::<RefLabel>())
                {
                    self.target_record_checks.fetch_add(1, Ordering::SeqCst);
                    return Ok(label.id != self.denied_label_id);
                }
                Ok(true)
            })
        }

        fn can_read_repository_field<'a>(
            &'a self,
            _: Option<AccessContext<'a>>,
            _: &'a Database,
            entity: &'static str,
            field: &'static str,
            _: Option<&'static str>,
            record: Option<&'a (dyn Any + Send + Sync)>,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async move {
                if entity == "RefLabel"
                    && field == "label"
                    && let Some(label) = record.and_then(|r| r.downcast_ref::<RefLabel>())
                {
                    self.target_record_checks.fetch_add(1, Ordering::SeqCst);
                    return Ok(label.id != self.denied_label_id);
                }
                Ok(true)
            })
        }

        fn can_write_field<'a>(
            &'a self,
            _: &'a async_graphql::Context<'_>,
            _: &'a Database,
            _: &'static str,
            _: &'static str,
            _: Option<&'static str>,
            _: Option<&'a (dyn Any + Send + Sync)>,
            _: Option<&'a (dyn Any + Send + Sync)>,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async { Ok(true) })
        }
    }

    let setup = |row_independent: bool| async move {
        let mut db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
        let target = SchemaModel::from_entities(&[RefCatalog::metadata(), RefLabel::metadata()]);
        let plan = build_migration_plan(
            DatabaseBackend::Sqlite,
            &SchemaModel {
                extensions: Vec::new(),
                tables: Vec::new(),
            },
            &target,
        );
        for statement in &plan.statements {
            graphql_orm::sqlx::query(statement)
                .execute(db.pool())
                .await
                .unwrap();
        }
        execute_sql(
            &db,
            &[
                "INSERT INTO ref_catalogs (id, title) VALUES ('c1','sharedcatalog first'),('c2','sharedcatalog second')",
                "INSERT INTO ref_labels (id, catalog_id, label) VALUES ('l1','c1','restrictedlabel'),('l2','c2','visiblelabel')",
            ],
        )
        .await;
        RefCatalog::rebuild_search_index(&db).await.unwrap();
        // Populate the denormalized search documents with the copied relation
        // chunks (`RefLabel.label`) so search queries can match relation text.
        let index = RefCatalog::search_index().unwrap();
        let tx = db.pool().begin().await.unwrap();
        let mut ctx = graphql_orm::graphql::orm::MutationContext::new(&db, tx);
        for (id, title, label) in [
            ("c1", "sharedcatalog first", "restrictedlabel"),
            ("c2", "sharedcatalog second", "visiblelabel"),
        ] {
            let doc = graphql_orm::graphql::orm::SearchDocument {
                entity_pk: id.to_owned(),
                entity_pk_json: serde_json::json!(id),
                chunks: vec![
                    graphql_orm::graphql::orm::SearchDocumentChunk {
                        source: graphql_orm::graphql::orm::SearchDocumentSource::Field {
                            field_name: "title",
                        },
                        weight: graphql_orm::graphql::orm::SearchWeight::A,
                        text: title.to_owned(),
                    },
                    graphql_orm::graphql::orm::SearchDocumentChunk {
                        source: graphql_orm::graphql::orm::SearchDocumentSource::RelationField {
                            relation_field: "labels",
                            target_field: "label",
                        },
                        weight: graphql_orm::graphql::orm::SearchWeight::B,
                        text: label.to_owned(),
                    },
                ],
            };
            graphql_orm::graphql::orm::upsert_search_document_on(&mut ctx, index, &doc)
                .await
                .unwrap();
        }
        ctx.commit_and_emit().await.unwrap();
        let checks = Arc::new(AtomicUsize::new(0));
        db.set_field_policy(TargetRowLabelPolicy {
            denied_label_id: "l1",
            row_independent,
            target_record_checks: checks.clone(),
        });
        (db, checks)
    };

    let (db, checks) = setup(false).await;
    // Repository search refuses hits whose copied target row is denied.
    let repo_denied = RefCatalog::search_db(
        &db,
        SearchInput {
            query: "restrictedlabel".to_owned(),
            mode: Some(SearchMode::Plain),
            min_score: None,
        },
    )
    .fetch_all()
    .await;
    assert!(
        repo_denied.is_err(),
        "repository search must refuse hits with a denied search_relation target row"
    );
    let repo_allowed = RefCatalog::search_db(
        &db,
        SearchInput {
            query: "visiblelabel".to_owned(),
            mode: Some(SearchMode::Plain),
            min_score: None,
        },
    )
    .fetch_all()
    .await
    .unwrap();
    assert_eq!(repo_allowed.len(), 1);
    assert_eq!(repo_allowed[0].entity.id, "c2");

    // GraphQL search omits hits whose copied target row denies the copied field
    // and excludes them from totalCount.
    let schema = catalog::schema_builder(db).finish();
    let hidden = schema
        .execute(
            Request::new(
                "{ refCatalogsSearch(search: {query: \"restrictedlabel\"}) { edges { node { id } } pageInfo { totalCount hasNextPage } } }",
            )
            .data(scoped(&["labels.list"])),
        )
        .await;
    assert!(hidden.errors.is_empty(), "{:?}", hidden.errors);
    let hidden_json = hidden.data.into_json().unwrap();
    assert_eq!(
        hidden_json["refCatalogsSearch"]["edges"],
        serde_json::json!([])
    );
    assert_eq!(
        hidden_json["refCatalogsSearch"]["pageInfo"]["totalCount"],
        0
    );
    assert_eq!(
        hidden_json["refCatalogsSearch"]["pageInfo"]["hasNextPage"],
        false
    );

    let shared = schema
        .execute(
            Request::new(
                "{ refCatalogsSearch(search: {query: \"sharedcatalog\"}) { edges { node { id } } pageInfo { totalCount } } }",
            )
            .data(scoped(&["labels.list"])),
        )
        .await;
    assert!(shared.errors.is_empty(), "{:?}", shared.errors);
    let shared_json = shared.data.into_json().unwrap();
    assert_eq!(
        shared_json["refCatalogsSearch"]["edges"],
        serde_json::json!([{"node": {"id": "c2"}}])
    );
    assert_eq!(
        shared_json["refCatalogsSearch"]["pageInfo"]["totalCount"],
        1
    );
    assert!(checks.load(Ordering::SeqCst) > 0);

    // When all local and relation sources are declared row-independent, the
    // native fast path runs with zero per-row target callbacks.
    let (db_fast, fast_checks) = setup(true).await;
    let schema_fast = catalog::schema_builder(db_fast).finish();
    let fast = schema_fast
        .execute(
            Request::new(
                "{ refCatalogsSearch(search: {query: \"sharedcatalog\"}) { edges { node { id } } pageInfo { totalCount } } }",
            )
            .data(scoped(&["labels.list"])),
        )
        .await;
    assert!(fast.errors.is_empty(), "{:?}", fast.errors);
    let fast_json = fast.data.into_json().unwrap();
    assert_eq!(fast_json["refCatalogsSearch"]["pageInfo"]["totalCount"], 2);
    assert_eq!(fast_checks.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn search_relation_target_checks_are_batched_per_candidate_batch_and_observed() {
    use catalog::{RefCatalog, RefLabel};
    use std::sync::Mutex;

    struct CaptureSql(Arc<Mutex<Vec<String>>>);
    impl ReadQueryObserver for CaptureSql {
        fn on_read(&self, sql: &str, _: usize) {
            self.0.lock().unwrap().push(sql.to_owned());
        }
    }

    struct BatchTargetLabelPolicy;
    impl FieldPolicy for BatchTargetLabelPolicy {
        fn can_read_field<'a>(
            &'a self,
            _: &'a async_graphql::Context<'_>,
            _: &'a Database,
            entity: &'static str,
            field: &'static str,
            _: Option<&'static str>,
            record: Option<&'a (dyn Any + Send + Sync)>,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async move {
                if entity == "RefLabel"
                    && field == "label"
                    && let Some(label) = record.and_then(|r| r.downcast_ref::<RefLabel>())
                {
                    return Ok(label.id != "l2" && label.id != "l4");
                }
                Ok(true)
            })
        }

        fn can_read_repository_field<'a>(
            &'a self,
            _: Option<AccessContext<'a>>,
            _: &'a Database,
            entity: &'static str,
            field: &'static str,
            _: Option<&'static str>,
            record: Option<&'a (dyn Any + Send + Sync)>,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async move {
                if entity == "RefLabel"
                    && field == "label"
                    && let Some(label) = record.and_then(|r| r.downcast_ref::<RefLabel>())
                {
                    return Ok(label.id != "l2" && label.id != "l4");
                }
                Ok(true)
            })
        }

        fn can_write_field<'a>(
            &'a self,
            _: &'a async_graphql::Context<'_>,
            _: &'a Database,
            _: &'static str,
            _: &'static str,
            _: Option<&'static str>,
            _: Option<&'a (dyn Any + Send + Sync)>,
            _: Option<&'a (dyn Any + Send + Sync)>,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async { Ok(true) })
        }
    }

    let mut db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    let target = SchemaModel::from_entities(&[RefCatalog::metadata(), RefLabel::metadata()]);
    let plan = build_migration_plan(
        DatabaseBackend::Sqlite,
        &SchemaModel {
            extensions: Vec::new(),
            tables: Vec::new(),
        },
        &target,
    );
    for statement in &plan.statements {
        graphql_orm::sqlx::query(statement)
            .execute(db.pool())
            .await
            .unwrap();
    }
    execute_sql(
        &db,
        &[
            "INSERT INTO ref_catalogs (id, title) VALUES \
             ('c1','batchcatalog allowedbatch 1'),\
             ('c2','batchcatalog denied 2'),\
             ('c3','batchcatalog allowedbatch 3'),\
             ('c4','batchcatalog denied 4'),\
             ('c5','batchcatalog allowedbatch 5')",
            "INSERT INTO ref_labels (id, catalog_id, label) VALUES \
             ('l1','c1','ok1'),\
             ('l2','c2','hidden2'),\
             ('l3','c3','ok3'),\
             ('l4','c4','hidden4'),\
             ('l5','c5','ok5')",
        ],
    )
    .await;
    RefCatalog::rebuild_search_index(&db).await.unwrap();
    db.set_field_policy(BatchTargetLabelPolicy);
    let observed = Arc::new(Mutex::new(Vec::new()));
    let db = db.with_read_query_observer(CaptureSql(observed.clone()));

    let schema = catalog::schema_builder(db.clone()).finish();
    // An all-allowed batch with exact key matches stays on the single-query
    // batched `IN (...)` fast path.
    let allowed_response = schema
        .execute(
            Request::new(
                "{ refCatalogsSearch(search: {query: \"allowedbatch\"}) { edges { node { id } } pageInfo { totalCount } } }",
            )
            .data(scoped(&["labels.list"])),
        )
        .await;
    assert!(
        allowed_response.errors.is_empty(),
        "{:?}",
        allowed_response.errors
    );
    let allowed_data = allowed_response.data.into_json().unwrap();
    assert_eq!(
        allowed_data["refCatalogsSearch"]["pageInfo"]["totalCount"],
        3
    );
    let allowed_target_queries = observed
        .lock()
        .unwrap()
        .iter()
        .filter(|sql| sql.contains("ref_labels"))
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(
        allowed_target_queries.len(),
        1,
        "all-allowed candidate batch must issue a single observed ref_labels batch query: {allowed_target_queries:?}"
    );
    assert!(
        allowed_target_queries[0].contains(" IN ("),
        "batched lookup must use IN (...): {}",
        allowed_target_queries[0]
    );

    // When a chunk contains denied target rows (`l2`, `l4`), exact-matched denied
    // keys (`c2`, `c4`) are denied immediately and the remaining not-yet-denied
    // keys (`c1`, `c3`, `c5`) are re-checked per key using database equality.
    observed.lock().unwrap().clear();
    let response = schema
        .execute(
            Request::new(
                "{ refCatalogsSearch(search: {query: \"batchcatalog\"}) { edges { node { id } } pageInfo { totalCount } } }",
            )
            .data(scoped(&["labels.list"])),
        )
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = response.data.into_json().unwrap();
    assert_eq!(data["refCatalogsSearch"]["pageInfo"]["totalCount"], 3);
    let ids = data["refCatalogsSearch"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|edge| edge["node"]["id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(ids.len(), 3);
    assert!(
        ids.iter()
            .all(|id| matches!(id.as_str(), "c1" | "c3" | "c5"))
    );

    let target_queries = observed
        .lock()
        .unwrap()
        .iter()
        .filter(|sql| sql.contains("ref_labels"))
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(
        target_queries.len(),
        4,
        "chunk with 2 exact-matched denials and 3 remaining keys must run 1 batch IN (...) query plus 3 per-key rechecks: {target_queries:?}"
    );
    assert!(
        target_queries[0].contains(" IN ("),
        "initial batched lookup must use IN (...): {}",
        target_queries[0]
    );
    assert!(
        target_queries[1..]
            .iter()
            .all(|sql| !sql.contains(" IN (") && sql.contains(" = ?")),
        "per-key rechecks must use WHERE col = ?: {target_queries:?}"
    );

    observed.lock().unwrap().clear();
    let repo_hits = RefCatalog::search_db(
        &db,
        SearchInput {
            query: "allowedbatch".to_owned(),
            mode: Some(SearchMode::Plain),
            min_score: None,
        },
    )
    .fetch_all()
    .await
    .unwrap();
    assert_eq!(repo_hits.len(), 3);
    let repo_target_queries = observed
        .lock()
        .unwrap()
        .iter()
        .filter(|sql| sql.contains("ref_labels"))
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(
        repo_target_queries.len(),
        1,
        "repository search must batch ref_labels checks per batch: {repo_target_queries:?}"
    );
    assert!(
        repo_target_queries[0].contains(" IN ("),
        "repository batched lookup must use IN (...): {}",
        repo_target_queries[0]
    );
}

#[tokio::test]
async fn search_relation_batch_denies_case_and_trailing_space_collation_variants() {
    use catalog::{RefCatalog, RefLabel};

    struct DenySpecificLabel(&'static str);
    impl FieldPolicy for DenySpecificLabel {
        fn can_read_field<'a>(
            &'a self,
            _: &'a async_graphql::Context<'_>,
            _: &'a Database,
            entity: &'static str,
            field: &'static str,
            _: Option<&'static str>,
            record: Option<&'a (dyn Any + Send + Sync)>,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async move {
                if entity == "RefLabel"
                    && field == "label"
                    && let Some(label) = record.and_then(|r| r.downcast_ref::<RefLabel>())
                {
                    return Ok(label.id != self.0);
                }
                Ok(true)
            })
        }

        fn can_write_field<'a>(
            &'a self,
            _: &'a async_graphql::Context<'_>,
            _: &'a Database,
            _: &'static str,
            _: &'static str,
            _: Option<&'static str>,
            _: Option<&'a (dyn Any + Send + Sync)>,
            _: Option<&'a (dyn Any + Send + Sync)>,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async { Ok(true) })
        }
    }

    for (collation, exact_key, variant_key) in
        [("NOCASE", "abc", "ABC"), ("RTRIM", "pad", "pad   ")]
    {
        let mut db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
        let target = SchemaModel::from_entities(&[RefCatalog::metadata(), RefLabel::metadata()]);
        let plan = build_migration_plan(
            DatabaseBackend::Sqlite,
            &SchemaModel {
                extensions: Vec::new(),
                tables: Vec::new(),
            },
            &target,
        );
        for statement in &plan.statements {
            let statement =
                if statement.contains("CREATE TABLE") && statement.contains("ref_labels") {
                    assert!(
                        statement.contains("catalog_id TEXT NOT NULL"),
                        "unexpected ref_labels DDL: {statement}"
                    );
                    statement.replace(
                        "catalog_id TEXT NOT NULL",
                        &format!("catalog_id TEXT NOT NULL COLLATE {collation}"),
                    )
                } else {
                    statement.clone()
                };
            graphql_orm::sqlx::query(&statement)
                .execute(db.pool())
                .await
                .unwrap();
        }
        execute_sql(
            &db,
            &[
                &format!(
                    "INSERT INTO ref_catalogs (id, title) VALUES \
                     ('{exact_key}','collationbatch first'),\
                     ('{variant_key}','collationbatch second'),\
                     ('other','collationbatch third')"
                ),
                &format!(
                    "INSERT INTO ref_labels (id, catalog_id, label) VALUES \
                     ('l_denied','{exact_key}','restricted'),\
                     ('l_ok','other','public')"
                ),
            ],
        )
        .await;
        RefCatalog::rebuild_search_index(&db).await.unwrap();
        db.set_field_policy(DenySpecificLabel("l_denied"));

        let schema = catalog::schema_builder(db).finish();
        let response = schema
            .execute(
                Request::new(
                    "{ refCatalogsSearch(search: {query: \"collationbatch\"}) { edges { node { id } } pageInfo { totalCount } } }",
                )
                .data(scoped(&["labels.list"])),
            )
            .await;
        assert!(
            response.errors.is_empty(),
            "{collation}: {:?}",
            response.errors
        );
        let data = response.data.into_json().unwrap();
        assert_eq!(
            data["refCatalogsSearch"]["edges"],
            serde_json::json!([{"node": {"id": "other"}}]),
            "{collation}: denied target row for '{exact_key}' must also deny collation-equivalent hit '{variant_key}'"
        );
        assert_eq!(
            data["refCatalogsSearch"]["pageInfo"]["totalCount"], 1,
            "{collation}: denied collation-equivalent hit must be excluded from totalCount"
        );
    }
}

#[tokio::test]
async fn search_relation_batch_denies_custom_collation_accent_width_nul_and_numeric_variants() {
    use catalog::{RefCatalog, RefLabel};
    use graphql_orm::sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    struct DenySpecificLabel(&'static str);
    impl FieldPolicy for DenySpecificLabel {
        fn can_read_field<'a>(
            &'a self,
            _: &'a async_graphql::Context<'_>,
            _: &'a Database,
            entity: &'static str,
            field: &'static str,
            _: Option<&'static str>,
            record: Option<&'a (dyn Any + Send + Sync)>,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async move {
                if entity == "RefLabel"
                    && field == "label"
                    && let Some(label) = record.and_then(|r| r.downcast_ref::<RefLabel>())
                {
                    return Ok(label.id != self.0);
                }
                Ok(true)
            })
        }

        fn can_write_field<'a>(
            &'a self,
            _: &'a async_graphql::Context<'_>,
            _: &'a Database,
            _: &'static str,
            _: &'static str,
            _: Option<&'static str>,
            _: Option<&'a (dyn Any + Send + Sync)>,
            _: Option<&'a (dyn Any + Send + Sync)>,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async { Ok(true) })
        }
    }

    fn fold_for_test_collation(input: &str) -> String {
        let mut normalized = String::with_capacity(input.len());
        for ch in input.chars() {
            let mapped = match ch {
                '\0' => continue,
                '\u{3000}' => ' ',
                '\u{FF01}'..='\u{FF5E}' => char::from_u32(ch as u32 - 0xFEE0).unwrap_or(ch),
                'é' | 'É' => 'e',
                other => other,
            };
            normalized.push(mapped.to_ascii_lowercase());
        }
        // Strip leading zeros from digit runs before dropping punctuation so
        // punctuation-ignoring and numeric-collation variants both equate.
        let mut numeric_stripped = String::with_capacity(normalized.len());
        let bytes = normalized.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i].is_ascii_digit() {
                let start = i;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                let trimmed = normalized[start..i].trim_start_matches('0');
                if trimmed.is_empty() {
                    numeric_stripped.push('0');
                } else {
                    numeric_stripped.push_str(trimmed);
                }
            } else {
                numeric_stripped.push(bytes[i] as char);
                i += 1;
            }
        }
        numeric_stripped
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric())
            .collect()
    }

    let cases: &[(&str, &str, &str)] = &[
        // (case_name, denied_target_key, variant_hit_key)
        ("accent_ascii_target", "cafe", "café"),
        ("accent_nonascii_target", "café", "cafe"),
        ("fullwidth_ascii_target", "ABC", "ＡＢＣ"),
        ("fullwidth_nonascii_target", "ＡＢＣ", "ABC"),
        ("nul_ascii_target", "nul", "nul\0"),
        ("nul_nonascii_target", "nul\0", "nul"),
        ("punctuation_and_leading_zero", "item-007", "ITEM_7"),
        ("numeric_date_leading_zero", "2026-01-05", "2026-1-5"),
    ];

    for &(case_name, target_key, variant_key) in cases {
        let options = SqliteConnectOptions::new()
            .in_memory(true)
            .collation("FOLD", |left, right| {
                fold_for_test_collation(left).cmp(&fold_for_test_collation(right))
            });
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        let mut db = Database::builder(pool).build();
        let target = SchemaModel::from_entities(&[RefCatalog::metadata(), RefLabel::metadata()]);
        let plan = build_migration_plan(
            DatabaseBackend::Sqlite,
            &SchemaModel {
                extensions: Vec::new(),
                tables: Vec::new(),
            },
            &target,
        );
        for statement in &plan.statements {
            let statement =
                if statement.contains("CREATE TABLE") && statement.contains("ref_labels") {
                    assert!(
                        statement.contains("catalog_id TEXT NOT NULL"),
                        "unexpected ref_labels DDL: {statement}"
                    );
                    statement.replace(
                        "catalog_id TEXT NOT NULL",
                        "catalog_id TEXT NOT NULL COLLATE FOLD",
                    )
                } else {
                    statement.clone()
                };
            graphql_orm::sqlx::query(&statement)
                .execute(db.pool())
                .await
                .unwrap();
        }
        for (id, title) in [
            (target_key, "collationbatch first"),
            (variant_key, "collationbatch second"),
            ("other", "collationbatch third"),
        ] {
            graphql_orm::sqlx::query("INSERT INTO ref_catalogs (id, title) VALUES (?1, ?2)")
                .bind(id)
                .bind(title)
                .execute(db.pool())
                .await
                .unwrap();
        }
        for (id, catalog_id, label) in [
            ("l_denied", target_key, "restricted"),
            ("l_ok", "other", "public"),
        ] {
            graphql_orm::sqlx::query(
                "INSERT INTO ref_labels (id, catalog_id, label) VALUES (?1, ?2, ?3)",
            )
            .bind(id)
            .bind(catalog_id)
            .bind(label)
            .execute(db.pool())
            .await
            .unwrap();
        }
        // Sanity check that SQLite's custom collation equates the variant key
        // with the denied target row.
        let matched_count: i64 = graphql_orm::sqlx::query_scalar(
            "SELECT COUNT(*) FROM ref_labels WHERE catalog_id = ?1",
        )
        .bind(variant_key)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(
            matched_count, 1,
            "{case_name}: sanity check expected FOLD collation to equate {variant_key:?} with {target_key:?}"
        );

        RefCatalog::rebuild_search_index(&db).await.unwrap();
        db.set_field_policy(DenySpecificLabel("l_denied"));

        let schema = catalog::schema_builder(db).finish();
        let response = schema
            .execute(
                Request::new(
                    "{ refCatalogsSearch(search: {query: \"collationbatch\"}) { edges { node { id } } pageInfo { totalCount } } }",
                )
                .data(scoped(&["labels.list"])),
            )
            .await;
        assert!(
            response.errors.is_empty(),
            "{case_name}: {:?}",
            response.errors
        );
        let data = response.data.into_json().unwrap();
        assert_eq!(
            data["refCatalogsSearch"]["edges"],
            serde_json::json!([{"node": {"id": "other"}}]),
            "{case_name}: denied target row for {target_key:?} must also deny collation-equivalent hit {variant_key:?} while keeping unrelated allowed hit visible"
        );
        assert_eq!(
            data["refCatalogsSearch"]["pageInfo"]["totalCount"], 1,
            "{case_name}: denied collation-equivalent hit must be excluded from totalCount"
        );
    }
}

#[tokio::test]
async fn search_relation_chunk_denial_uses_database_equality_and_preserves_unrelated_allowed_hits()
{
    use catalog::{RefCatalog, RefLabel};
    use graphql_orm::sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    struct DenyLabelIds(&'static [&'static str]);
    impl FieldPolicy for DenyLabelIds {
        fn can_read_field<'a>(
            &'a self,
            _: &'a async_graphql::Context<'_>,
            _: &'a Database,
            entity: &'static str,
            field: &'static str,
            _: Option<&'static str>,
            record: Option<&'a (dyn Any + Send + Sync)>,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async move {
                if entity == "RefLabel"
                    && field == "label"
                    && let Some(label) = record.and_then(|r| r.downcast_ref::<RefLabel>())
                {
                    return Ok(!self.0.contains(&label.id.as_str()));
                }
                Ok(true)
            })
        }

        fn can_write_field<'a>(
            &'a self,
            _: &'a async_graphql::Context<'_>,
            _: &'a Database,
            _: &'static str,
            _: &'static str,
            _: Option<&'static str>,
            _: Option<&'a (dyn Any + Send + Sync)>,
            _: Option<&'a (dyn Any + Send + Sync)>,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async { Ok(true) })
        }
    }

    // Custom collation equating ASCII `v` and `w` (like traditional Finnish/Swedish
    // tailorings) so printable-ASCII strings `vax` and `wax` compare equal.
    let setup = |denied_ids: &'static [&'static str]| async move {
        let options =
            SqliteConnectOptions::new()
                .in_memory(true)
                .collation("VW_TRAD", |left, right| {
                    let fold = |s: &str| s.to_ascii_lowercase().replace('w', "v");
                    fold(left).cmp(&fold(right))
                });
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        let mut db = Database::builder(pool).build();
        let target = SchemaModel::from_entities(&[RefCatalog::metadata(), RefLabel::metadata()]);
        let plan = build_migration_plan(
            DatabaseBackend::Sqlite,
            &SchemaModel {
                extensions: Vec::new(),
                tables: Vec::new(),
            },
            &target,
        );
        for statement in &plan.statements {
            let statement =
                if statement.contains("CREATE TABLE") && statement.contains("ref_labels") {
                    statement.replace(
                        "catalog_id TEXT NOT NULL",
                        "catalog_id TEXT NOT NULL COLLATE VW_TRAD",
                    )
                } else {
                    statement.clone()
                };
            graphql_orm::sqlx::query(&statement)
                .execute(db.pool())
                .await
                .unwrap();
        }
        for (id, title) in [
            ("vax", "dbdecide exact"),
            ("wax", "dbdecide variant"),
            ("café", "dbdecide nonascii_denied"),
            ("other", "dbdecide allowed_ascii"),
            ("naïve", "dbdecide allowed_nonascii"),
            ("nolabel", "dbdecide allowed_nolabel"),
        ] {
            graphql_orm::sqlx::query("INSERT INTO ref_catalogs (id, title) VALUES (?1, ?2)")
                .bind(id)
                .bind(title)
                .execute(db.pool())
                .await
                .unwrap();
        }
        for (id, catalog_id, label) in [
            ("l_vax", "vax", "restricted"),
            ("l_cafe", "café", "restricted"),
            ("l_other", "other", "public"),
            ("l_naive", "naïve", "public"),
        ] {
            graphql_orm::sqlx::query(
                "INSERT INTO ref_labels (id, catalog_id, label) VALUES (?1, ?2, ?3)",
            )
            .bind(id)
            .bind(catalog_id)
            .bind(label)
            .execute(db.pool())
            .await
            .unwrap();
        }
        RefCatalog::rebuild_search_index(&db).await.unwrap();
        db.set_field_policy(DenyLabelIds(denied_ids));
        db
    };

    // Case 1: denying `l_vax` must deny both `vax` and collation-equivalent `wax`
    // while keeping unrelated hits (`café`, `other`, `naïve`, `nolabel`) visible.
    let db_vw = setup(&["l_vax"]).await;
    let schema_vw = catalog::schema_builder(db_vw).finish();
    let response_vw = schema_vw
        .execute(
            Request::new(
                "{ refCatalogsSearch(search: {query: \"dbdecide\"}) { edges { node { id } } pageInfo { totalCount } } }",
            )
            .data(scoped(&["labels.list"])),
        )
        .await;
    assert!(response_vw.errors.is_empty(), "{:?}", response_vw.errors);
    let data_vw = response_vw.data.into_json().unwrap();
    let mut ids_vw = data_vw["refCatalogsSearch"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|edge| edge["node"]["id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    ids_vw.sort();
    assert_eq!(
        ids_vw,
        vec!["café", "naïve", "nolabel", "other"],
        "custom VW_TRAD collation must deny `vax` and `wax` without hiding unrelated allowed hits"
    );
    assert_eq!(data_vw["refCatalogsSearch"]["pageInfo"]["totalCount"], 4);

    // Case 2: denying a non-ASCII key (`café`) in the same chunk must not hide
    // unrelated allowed hits (`vax`, `wax`, `other`, `naïve`, `nolabel`).
    let db_nonascii = setup(&["l_cafe"]).await;
    let schema_nonascii = catalog::schema_builder(db_nonascii).finish();
    let response_nonascii = schema_nonascii
        .execute(
            Request::new(
                "{ refCatalogsSearch(search: {query: \"dbdecide\"}) { edges { node { id } } pageInfo { totalCount } } }",
            )
            .data(scoped(&["labels.list"])),
        )
        .await;
    assert!(
        response_nonascii.errors.is_empty(),
        "{:?}",
        response_nonascii.errors
    );
    let data_nonascii = response_nonascii.data.into_json().unwrap();
    let mut ids_nonascii = data_nonascii["refCatalogsSearch"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|edge| edge["node"]["id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    ids_nonascii.sort();
    assert_eq!(
        ids_nonascii,
        vec!["naïve", "nolabel", "other", "vax", "wax"],
        "denying a non-ASCII target key must not hide unrelated allowed hits in the same chunk"
    );
    assert_eq!(
        data_nonascii["refCatalogsSearch"]["pageInfo"]["totalCount"],
        5
    );
}

#[tokio::test]
async fn search_relation_nocase_mixed_case_batch_avoids_redundant_rechecks_and_caches_policy_by_pk()
{
    use catalog::{RefCatalog, RefLabel};
    use std::sync::Mutex;

    struct CaptureSql(Arc<Mutex<Vec<String>>>);
    impl ReadQueryObserver for CaptureSql {
        fn on_read(&self, sql: &str, _: usize) {
            self.0.lock().unwrap().push(sql.to_owned());
        }
    }

    #[derive(Clone)]
    struct CountingPrincipalLabelPolicy {
        label_checks: Arc<AtomicUsize>,
    }

    impl FieldPolicy for CountingPrincipalLabelPolicy {
        fn can_read_field<'a>(
            &'a self,
            ctx: &'a async_graphql::Context<'_>,
            _: &'a Database,
            entity: &'static str,
            field: &'static str,
            _: Option<&'static str>,
            record: Option<&'a (dyn Any + Send + Sync)>,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async move {
                if entity == "RefLabel"
                    && field == "label"
                    && let Some(label) = record.and_then(|r| r.downcast_ref::<RefLabel>())
                {
                    self.label_checks.fetch_add(1, Ordering::SeqCst);
                    let denied_id = ctx
                        .data_opt::<AuthSubject>()
                        .map(|subject| subject.subject())
                        .and_then(|subject| subject.strip_prefix("deny:"));
                    return Ok(denied_id != Some(label.id.as_str()));
                }
                Ok(true)
            })
        }

        fn can_write_field<'a>(
            &'a self,
            _: &'a async_graphql::Context<'_>,
            _: &'a Database,
            _: &'static str,
            _: &'static str,
            _: Option<&'static str>,
            _: Option<&'a (dyn Any + Send + Sync)>,
            _: Option<&'a (dyn Any + Send + Sync)>,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async { Ok(true) })
        }
    }

    let principal = |subject: &str| {
        AuthSubject::from_parts(subject, Vec::new(), vec!["labels.list".to_owned()], None)
    };

    let mut db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    let target = SchemaModel::from_entities(&[RefCatalog::metadata(), RefLabel::metadata()]);
    let plan = build_migration_plan(
        DatabaseBackend::Sqlite,
        &SchemaModel {
            extensions: Vec::new(),
            tables: Vec::new(),
        },
        &target,
    );
    for statement in &plan.statements {
        let statement = if statement.contains("CREATE TABLE") && statement.contains("ref_labels") {
            assert!(
                statement.contains("catalog_id TEXT NOT NULL"),
                "unexpected ref_labels DDL: {statement}"
            );
            statement.replace(
                "catalog_id TEXT NOT NULL",
                "catalog_id TEXT NOT NULL COLLATE NOCASE",
            )
        } else {
            statement.clone()
        };
        graphql_orm::sqlx::query(&statement)
            .execute(db.pool())
            .await
            .unwrap();
    }
    execute_sql(
        &db,
        &[
            "INSERT INTO ref_catalogs (id, title) VALUES \
             ('Alpha','nocaseperf first'),\
             ('Beta','nocaseperf second'),\
             ('Gamma','nocaseperf third'),\
             ('Delta','nocaseperf fourth')",
            "INSERT INTO ref_labels (id, catalog_id, label) VALUES \
             ('l_alpha','alpha','public1'),\
             ('l_beta_ok','beta','public2_extra'),\
             ('l_beta','beta','public2'),\
             ('l_gamma','gamma','public3'),\
             ('l_delta','delta','public4')",
        ],
    )
    .await;
    RefCatalog::rebuild_search_index(&db).await.unwrap();

    let label_checks = Arc::new(AtomicUsize::new(0));
    db.set_field_policy(CountingPrincipalLabelPolicy {
        label_checks: label_checks.clone(),
    });
    let observed = Arc::new(Mutex::new(Vec::new()));
    let db = db.with_read_query_observer(CaptureSql(observed.clone()));
    let schema = catalog::schema_builder(db).finish();
    let query = "{ refCatalogsSearch(search: {query: \"nocaseperf\"}) { edges { node { id } } pageInfo { totalCount } } }";

    // Case 1: All returned rows are allowed, even though none of the mixed-case
    // NOCASE keys byte-matches the stored lowercase target keys. This must stay
    // on the single batched IN (...) query with zero per-key rechecks.
    let all_allowed = schema
        .execute(Request::new(query).data(principal("allow-all")))
        .await;
    assert!(all_allowed.errors.is_empty(), "{:?}", all_allowed.errors);
    let all_allowed_json = all_allowed.data.into_json().unwrap();
    assert_eq!(
        all_allowed_json["refCatalogsSearch"]["pageInfo"]["totalCount"],
        4
    );
    let target_queries = observed
        .lock()
        .unwrap()
        .iter()
        .filter(|sql| sql.contains("ref_labels"))
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(
        target_queries.len(),
        1,
        "all-allowed mixed-case NOCASE chunk must issue a single batched IN (...) query without per-key rechecks: {target_queries:?}"
    );
    assert!(
        target_queries[0].contains(" IN ("),
        "batched lookup must use IN (...): {}",
        target_queries[0]
    );
    assert_eq!(
        label_checks.load(Ordering::SeqCst),
        5,
        "all-allowed chunk must evaluate each target row once"
    );

    // Case 2: When one target row (`l_beta`) is denied alongside an allowed
    // sibling row (`l_beta_ok`) on the same key, per-key rechecks run
    // (1 batch + 4 keys = 5 <= N + 1), deny `Beta`, keep the other 3 visible,
    // and reuse cached batch policy decisions by target PK without re-evaluating
    // any already-evaluated target row.
    observed.lock().unwrap().clear();
    label_checks.store(0, Ordering::SeqCst);
    let deny_beta = schema
        .execute(Request::new(query).data(principal("deny:l_beta")))
        .await;
    assert!(deny_beta.errors.is_empty(), "{:?}", deny_beta.errors);
    let deny_beta_json = deny_beta.data.into_json().unwrap();
    let mut beta_ids = deny_beta_json["refCatalogsSearch"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|edge| edge["node"]["id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    beta_ids.sort();
    assert_eq!(beta_ids, vec!["Alpha", "Delta", "Gamma"]);
    assert_eq!(
        deny_beta_json["refCatalogsSearch"]["pageInfo"]["totalCount"],
        3
    );
    let deny_queries = observed
        .lock()
        .unwrap()
        .iter()
        .filter(|sql| sql.contains("ref_labels"))
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(
        deny_queries.len(),
        5,
        "chunk with unmatched denial must run 1 batch IN (...) plus 4 per-key rechecks (<= N + 1): {deny_queries:?}"
    );
    assert_eq!(
        label_checks.load(Ordering::SeqCst),
        5,
        "per-key rechecks must reuse cached batch policy results by target primary key"
    );

    // Case 3: Subsequent requests for different principals must never observe
    // cached decisions from earlier requests.
    observed.lock().unwrap().clear();
    label_checks.store(0, Ordering::SeqCst);
    let deny_gamma = schema
        .execute(Request::new(query).data(principal("deny:l_gamma")))
        .await;
    assert!(deny_gamma.errors.is_empty(), "{:?}", deny_gamma.errors);
    let deny_gamma_json = deny_gamma.data.into_json().unwrap();
    let mut gamma_ids = deny_gamma_json["refCatalogsSearch"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|edge| edge["node"]["id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    gamma_ids.sort();
    assert_eq!(gamma_ids, vec!["Alpha", "Beta", "Delta"]);
    assert_eq!(
        deny_gamma_json["refCatalogsSearch"]["pageInfo"]["totalCount"],
        3
    );
    assert_eq!(
        label_checks.load(Ordering::SeqCst),
        5,
        "new request must evaluate target rows fresh once per row for the new principal"
    );
}
