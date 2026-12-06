#![cfg(all(
    feature = "runtime-graphql",
    any(feature = "sqlite", feature = "postgres")
))]

use chacha20poly1305::{
    ChaCha20Poly1305, KeyInit,
    aead::{Aead, Payload},
};
use futures::future::BoxFuture;
use graphql_orm::async_graphql::{
    self, Request, Variables,
    dynamic::{Field, FieldFuture, FieldValue, Object, TypeRef},
};
use graphql_orm::{
    db::Database,
    graphql::{orm::*, runtime::*},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
#[cfg(feature = "postgres")]
#[path = "support/owned_postgres.rs"]
mod owned_postgres;
#[cfg(feature = "postgres")]
type Backend = PostgresBackend;
#[cfg(all(feature = "sqlite", not(feature = "postgres")))]
type Backend = SqliteBackend;

static QUERY_COUNTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct DeferredDirective;
#[async_trait::async_trait]
impl async_graphql::CustomDirective for DeferredDirective {}
#[async_graphql::Directive(location = "Field")]
fn deferred_directive() -> impl async_graphql::CustomDirective {
    panic!("unsupported factory must never be invoked");
    #[allow(unreachable_code)]
    DeferredDirective
}

struct ReplaceSelection;
impl async_graphql::extensions::ExtensionFactory for ReplaceSelection {
    fn create(&self) -> Arc<dyn async_graphql::extensions::Extension> {
        Arc::new(Self)
    }
}
#[async_trait::async_trait]
impl async_graphql::extensions::Extension for ReplaceSelection {
    async fn parse_query(
        &self,
        context: &async_graphql::extensions::ExtensionContext<'_>,
        query: &str,
        variables: &Variables,
        next: async_graphql::extensions::NextParseQuery<'_>,
    ) -> async_graphql::ServerResult<async_graphql::parser::types::ExecutableDocument> {
        let _ = next.run(context, query, variables).await?;
        Ok(async_graphql::parser::parse_query("{parents{edges{node{tenant}}}}").unwrap())
    }
}

struct TestAead;
impl RuntimeCursorProtector for TestAead {
    fn seal<'a>(
        &'a self,
        context: &'a RuntimeCursorContext,
        plaintext: &'a str,
        limits: RuntimeCursorProtectionLimits,
    ) -> BoxFuture<'a, Result<RuntimeSealedCursor, RuntimeCursorProtectionError>> {
        Box::pin(async move {
            let cipher = ChaCha20Poly1305::new(&[23; 32].into());
            let nonce = graphql_orm::uuid::Uuid::new_v4();
            let nonce = &nonce.as_bytes()[..12];
            let mut bytes = nonce.to_vec();
            bytes.extend(
                cipher
                    .encrypt(
                        nonce.into(),
                        Payload {
                            msg: plaintext.as_bytes(),
                            aad: context.associated_data(),
                        },
                    )
                    .map_err(|_| RuntimeCursorProtectionError::InvalidCursor)?,
            );
            RuntimeSealedCursor::new("test-key", bytes, limits)
        })
    }
    fn open<'a>(
        &'a self,
        context: &'a RuntimeCursorContext,
        key: &'a str,
        bytes: &'a [u8],
        _: RuntimeCursorProtectionLimits,
    ) -> BoxFuture<'a, Result<String, RuntimeCursorProtectionError>> {
        Box::pin(async move {
            if key != "test-key" {
                return Err(RuntimeCursorProtectionError::CursorUnavailable);
            }
            if bytes.len() < 28 {
                return Err(RuntimeCursorProtectionError::InvalidCursor);
            }
            let cipher = ChaCha20Poly1305::new(&[23; 32].into());
            let value = cipher
                .decrypt(
                    (&bytes[..12]).into(),
                    Payload {
                        msg: &bytes[12..],
                        aad: context.associated_data(),
                    },
                )
                .map_err(|_| RuntimeCursorProtectionError::InvalidCursor)?;
            String::from_utf8(value).map_err(|_| RuntimeCursorProtectionError::InvalidCursor)
        })
    }
}
fn cid(s: &str) -> CollectionId {
    CollectionId::new(s).unwrap()
}
fn fid(s: &str) -> FieldId {
    FieldId::new(s).unwrap()
}
fn field(id: &str, name: &str, kind: RuntimeValueKind, nullable: bool) -> RuntimeField {
    RuntimeField {
        description: None,
        classification: None,
        export: None,
        id: fid(id),
        api_name: name.into(),
        physical_column: name.to_lowercase(),
        value_kind: kind,
        nullable,
        unique: name == "id",
        filterable: true,
        sortable: kind != RuntimeValueKind::Json,
        generated: false,
        default: None,
        format: None,
        auto_timestamp: None,
        auto_actor: None,
    }
}
fn schema() -> Arc<ValidatedRuntimeSchema> {
    schema_with_child_order(vec![])
}
fn schema_with_child_order(child_order: Vec<RuntimeOrderTerm>) -> Arc<ValidatedRuntimeSchema> {
    let mut parent = RuntimeCollection {
        node_identity: None,
        live_subscriptions: None,
        description: None,
        classification: None,
        id: cid("parent"),
        api_type_name: "Parent".into(),
        api_plural_name: "Parents".into(),
        physical_table: "gql_parents".into(),
        primary_key: vec![fid("parent.id")],
        append_only: false,
        retention_purge: false,
        fields: vec![
            field("parent.id", "id", RuntimeValueKind::Integer, false),
            field("parent.tenant", "tenant", RuntimeValueKind::String, false),
            field("parent.label", "label", RuntimeValueKind::String, false),
            field("parent.caption", "caption", RuntimeValueKind::String, false),
            field("parent.required", "required", RuntimeValueKind::Json, false),
            field("parent.document", "document", RuntimeValueKind::Json, true),
        ],
        relations: vec![],
        indexes: vec![],
        composite_unique: vec![],
        default_order: vec![],
        label_fields: Vec::new(),
        search: None,
    };
    let mut child = RuntimeCollection {
        node_identity: None,
        live_subscriptions: None,
        description: None,
        classification: None,
        id: cid("child"),
        api_type_name: "Child".into(),
        api_plural_name: "Children".into(),
        physical_table: "gql_children".into(),
        primary_key: vec![fid("child.id")],
        append_only: false,
        retention_purge: false,
        fields: vec![
            field("child.id", "id", RuntimeValueKind::Integer, false),
            field("child.tenant", "tenant", RuntimeValueKind::String, false),
            field("child.owner", "owner", RuntimeValueKind::Integer, false),
            field("child.label", "label", RuntimeValueKind::String, false),
        ],
        relations: vec![],
        indexes: vec![],
        composite_unique: vec![],
        default_order: child_order,
        label_fields: Vec::new(),
        search: None,
    };
    child.relations.push(RuntimeRelation {
        description: None,
        classification: None,
        export: None,
        id: RelationId::new("parent").unwrap(),
        api_name: "parent".into(),
        target: parent.id.clone(),
        key_pairs: vec![
            RelationKeyPair {
                source: fid("child.owner"),
                target: fid("parent.id"),
            },
            RelationKeyPair {
                source: fid("child.tenant"),
                target: fid("parent.tenant"),
            },
        ],
        cardinality: RelationCardinality::One,
        enforce_foreign_key: false,
        on_delete: None,
        join: None,
    });
    parent.relations.push(RuntimeRelation {
        description: None,
        classification: None,
        export: None,
        id: RelationId::new("children").unwrap(),
        api_name: "children".into(),
        target: child.id.clone(),
        key_pairs: vec![
            RelationKeyPair {
                source: fid("parent.id"),
                target: fid("child.owner"),
            },
            RelationKeyPair {
                source: fid("parent.tenant"),
                target: fid("child.tenant"),
            },
        ],
        cardinality: RelationCardinality::Many,
        enforce_foreign_key: false,
        on_delete: None,
        join: None,
    });
    Arc::new(
        RuntimeSchema {
            repository_only: false,
            format_version: 1,
            collections: vec![parent, child],
        }
        .validate()
        .unwrap(),
    )
}
struct Authority {
    deny_child: AtomicBool,
    deny_count: AtomicBool,
    calls: AtomicUsize,
    tenant: &'static str,
}
impl RuntimeReadAuthority for Authority {
    fn authorize<'a>(
        &'a self,
        check: RuntimeReadCheck<'a>,
    ) -> BoxFuture<'a, Result<RuntimeReadGrant, RuntimeGraphqlError>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if (self.deny_child.load(Ordering::SeqCst) && check.relation.is_some())
                || (self.deny_count.load(Ordering::SeqCst) && check.include_count)
            {
                return Err(RuntimeGraphqlError::denied());
            }
            // Internal keys may be used for deterministic order; never project tenant.
            if check
                .projection
                .iter()
                .any(|f| f.id().as_str().ends_with("tenant"))
            {
                return Err(RuntimeGraphqlError::denied());
            }
            if check
                .filter_operations
                .iter()
                .any(|(field, op)| field.id().as_str().ends_with("tenant") || *op == "contains")
                || check
                    .order
                    .terms()
                    .iter()
                    .any(|term| term.field().id().as_str().ends_with("tenant"))
            {
                return Err(RuntimeGraphqlError::denied());
            }
            if check.requested_order.iter().any(|term| {
                term.field.id().as_str().ends_with(".id") && !check.projection.contains(&term.field)
            }) {
                return Err(RuntimeGraphqlError::denied());
            }
            let tenant = check
                .schema
                .resolve_field(
                    check.collection,
                    &fid(&format!("{}.tenant", check.collection.id().as_str())),
                )
                .unwrap();
            let predicate = check
                .schema
                .runtime_compare(
                    check.collection,
                    &tenant,
                    RuntimeScalarOperator::Eq,
                    RuntimeValue::String(self.tenant.into()),
                    RuntimeQueryLimits::default(),
                )
                .unwrap();
            Ok(RuntimeReadGrant::new(Some(predicate)))
        })
    }
}
struct IntentAuthority {
    delegate: Arc<Authority>,
    deny: bool,
}
impl RuntimeReadAuthority for IntentAuthority {
    fn authorize<'a>(
        &'a self,
        check: RuntimeReadCheck<'a>,
    ) -> BoxFuture<'a, Result<RuntimeReadGrant, RuntimeGraphqlError>> {
        Box::pin(async move {
            assert_eq!(
                check
                    .filter_operations
                    .iter()
                    .map(|(field, op)| (field.id().as_str(), *op))
                    .collect::<Vec<_>>(),
                vec![("parent.label", "in"), ("parent.caption", "notIn")]
            );
            assert_eq!(check.logical_operators, vec!["and", "not", "or"]);
            if self.deny {
                return Err(RuntimeGraphqlError::denied());
            }
            self.delegate.authorize(check).await
        })
    }
}
fn request(
    schema: &ValidatedRuntimeSchema,
    authority: Arc<dyn RuntimeReadAuthority>,
    query: &str,
    variables: serde_json::Value,
) -> Request {
    Request::new(query)
        .variables(Variables::from_json(variables))
        .data(
            RuntimeGraphqlRequest::<Backend>::new(
                schema.fingerprint(),
                authority,
                None,
                RuntimeGraphqlLimits::default(),
            )
            .with_cursor_scope("trusted-north"),
        )
}
#[tokio::test]
async fn authorized_reads_counts_batched_relations_and_confidential_resume() {
    let _query_counts = QUERY_COUNTS.lock().await;
    #[cfg(feature = "postgres")]
    let mut owned = owned_postgres::OwnedPostgres::start("runtime-graphql-c").unwrap();
    #[cfg(feature = "postgres")]
    let database = Database::connect_postgres(&owned.url).await.unwrap();
    #[cfg(all(feature = "sqlite", not(feature = "postgres")))]
    let database = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    #[cfg(feature = "postgres")]
    let json_type = "JSONB";
    #[cfg(not(feature = "postgres"))]
    let json_type = "TEXT";
    graphql_orm::sqlx::query(&format!("CREATE TABLE gql_parents (id BIGINT PRIMARY KEY, tenant TEXT NOT NULL, label TEXT NOT NULL, caption TEXT NOT NULL DEFAULT 'caption', document {json_type}, required {json_type} NOT NULL DEFAULT 'null')")).execute(database.pool()).await.unwrap();
    graphql_orm::sqlx::query("CREATE TABLE gql_children (id BIGINT PRIMARY KEY, tenant TEXT NOT NULL, owner BIGINT NOT NULL, label TEXT NOT NULL)").execute(database.pool()).await.unwrap();
    graphql_orm::sqlx::query("INSERT INTO gql_parents(id,tenant,label,document) VALUES (1,'north','first','null'),(2,'north','second',NULL),(3,'south','private',NULL)").execute(database.pool()).await.unwrap();
    graphql_orm::sqlx::query("INSERT INTO gql_children VALUES (11,'north',1,'a'),(12,'north',1,'b'),(21,'north',2,'c'),(22,'north',2,'d'),(31,'south',1,'private'),(41,'north',99,'orphan')").execute(database.pool()).await.unwrap();
    let runtime = schema();
    let module = RuntimeGraphqlModule::compile(runtime.clone(), Default::default()).unwrap();
    let api = RuntimeGraphqlComposer::new(database.clone(), "Query", Default::default())
        .unwrap()
        .cursor_protection(
            Arc::new(TestAead),
            RuntimeCursorAudience::new("synthetic-tests").unwrap(),
            Default::default(),
        )
        .unwrap()
        .query_field(RuntimeHostField::new(
            "health",
            TypeRef::named_nn("Boolean"),
            |_| FieldFuture::new(async { Ok(Some(FieldValue::value(true))) }),
        ))
        .unwrap()
        .install(module)
        .unwrap()
        .finish()
        .unwrap();
    let authority = Arc::new(Authority {
        deny_child: AtomicBool::new(false),
        deny_count: AtomicBool::new(false),
        calls: AtomicUsize::new(0),
        tenant: "north",
    });
    // Response aliases must never be mistaken for physical/schema field identities.
    let aliases = api.execute(request(&runtime, authority.clone(),
        "{ parents(first:1) { edges { node { ... Swapped labelChildren:children(first:1) { edges { node { label } } } children:label label:caption caption:label } } total:totalCount pageInfo { endCursor:startCursor startCursor:endCursor previous:hasNextPage next:hasPreviousPage } } } fragment Swapped on Parent { caption:label }",
        serde_json::json!({}))).await;
    assert!(aliases.errors.is_empty(), "{:?}", aliases.errors);
    let aliases = aliases.data.into_json().unwrap();
    let node = &aliases["parents"]["edges"][0]["node"];
    assert_eq!(node["label"], "caption");
    assert_eq!(node["caption"], "first");
    assert_eq!(node["children"], "first");
    assert_eq!(node["labelChildren"]["edges"][0]["node"]["label"], "a");
    assert_eq!(aliases["parents"]["total"], "2");
    assert_eq!(aliases["parents"]["pageInfo"]["previous"], true);
    assert_eq!(aliases["parents"]["pageInfo"]["next"], false);
    let overlap = api.execute(request(&runtime, authority.clone(),
        "{ parents(first:1) { pageInfo:edges { cursor:node { label:children(first:1) { edges { node { parent:label label:parent { label } } } } children:label } node:cursor } edges:pageInfo { startCursor:hasNextPage endCursor:hasPreviousPage } } }",
        serde_json::json!({}))).await;
    assert!(overlap.errors.is_empty(), "{:?}", overlap.errors);
    let overlap = overlap.data.into_json().unwrap();
    let node = &overlap["parents"]["pageInfo"][0]["cursor"];
    assert_eq!(node["children"], "first");
    assert_eq!(node["label"]["edges"][0]["node"]["parent"], "a");
    assert_eq!(node["label"]["edges"][0]["node"]["label"]["label"], "first");
    assert_eq!(overlap["parents"]["edges"]["startCursor"], true);
    assert_eq!(overlap["parents"]["edges"]["endCursor"], false);
    // Requested fields/operators remain visible even when SQL lowering is constant.
    for filter in [
        "{tenant:{in:[]}}",
        "{tenant:{notIn:[]}}",
        "{not:{tenant:{in:[]}}}",
        "{or:[{label:{notIn:[]}},{and:[{tenant:{notIn:[]}}]}]}",
    ] {
        reset_query_count();
        let denied = api
            .execute(request(
                &runtime,
                authority.clone(),
                &format!("{{parents(where:{filter}){{totalCount edges{{node{{label}}}}}}}}"),
                serde_json::json!({}),
            ))
            .await;
        assert!(!denied.errors.is_empty(), "{filter}");
        assert_eq!(
            query_count(),
            0,
            "denied constant filters must precede ORM I/O"
        );
    }
    for (filter, count) in [
        ("{label:{in:[]}}", 0),
        ("{label:{notIn:[]}}", 2),
        ("{not:{label:{in:[]}}}", 2),
        ("{not:{label:{notIn:[]}}}", 0),
        (
            "{and:[{label:{notIn:[]}},{or:[{label:{in:[]}},{caption:{notIn:[]}}]}]}",
            2,
        ),
    ] {
        let allowed = api
            .execute(request(
                &runtime,
                authority.clone(),
                &format!("{{parents(where:{filter}){{totalCount edges{{node{{label}}}}}}}}"),
                serde_json::json!({}),
            ))
            .await;
        assert!(allowed.errors.is_empty(), "{:?}", allowed.errors);
        let allowed = allowed.data.into_json().unwrap();
        assert_eq!(allowed["parents"]["totalCount"], count.to_string());
        assert_eq!(allowed["parents"]["edges"].as_array().unwrap().len(), count);
    }
    for deny in [true, false] {
        reset_query_count();
        let audited = api.execute(request(&runtime, Arc::new(IntentAuthority {
            delegate: authority.clone(), deny,
        }), "{parents(where:{and:[{not:{label:{in:[]}}},{or:[{caption:{notIn:[]}}]}]}){totalCount edges{node{label}}}}",
            serde_json::json!({}))).await;
        if deny {
            assert!(!audited.errors.is_empty());
            assert_eq!(query_count(), 0);
        } else {
            assert!(audited.errors.is_empty(), "{:?}", audited.errors);
            assert_eq!(
                audited.data.into_json().unwrap()["parents"]["totalCount"],
                "2"
            );
        }
    }
    reset_query_count();
    let query = "{ health parents(first:2) { edges { cursor node { id label document required children(first:1) { edges { cursor node { label } } totalCount pageInfo { startCursor endCursor hasNextPage } } } } totalCount pageInfo { startCursor endCursor hasNextPage } } }";
    let response = api
        .execute(request(
            &runtime,
            authority.clone(),
            query,
            serde_json::json!({}),
        ))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = response.data.into_json().unwrap();
    assert_eq!(data["parents"]["totalCount"], "2");
    assert_eq!(data["parents"]["edges"][0]["node"]["document"], "null");
    assert!(data["parents"]["edges"][1]["node"]["document"].is_null());
    assert_eq!(data["parents"]["edges"][0]["node"]["required"], "null");
    assert_eq!(
        data["parents"]["edges"][0]["node"]["children"]["totalCount"],
        "2"
    );
    assert_eq!(
        query_count(),
        4,
        "one parent read/count and one batched child read/count"
    );
    let cursor = data["parents"]["edges"][0]["cursor"].as_str().unwrap();
    assert!(cursor.starts_with("gormgqlc1.test-key."));
    assert_eq!(data["parents"]["pageInfo"]["startCursor"], cursor);
    let forward = api
        .execute(request(
            &runtime,
            authority.clone(),
            "query($cursor:String!){ parents(first:1,after:$cursor){edges{node{id}}totalCount}}",
            serde_json::json!({"cursor":cursor}),
        ))
        .await;
    assert!(forward.errors.is_empty(), "{:?}", forward.errors);
    assert_eq!(
        forward.data.into_json().unwrap()["parents"]["edges"][0]["node"]["id"],
        "2"
    );
    let second_cursor = data["parents"]["edges"][1]["cursor"].as_str().unwrap();
    let backward = api
        .execute(request(
            &runtime,
            authority.clone(),
            "query($cursor:String!){parents(last:1,before:$cursor){edges{node{id}}}}",
            serde_json::json!({"cursor":second_cursor}),
        ))
        .await;
    assert!(backward.errors.is_empty(), "{:?}", backward.errors);
    assert_eq!(
        backward.data.into_json().unwrap()["parents"]["edges"][0]["node"]["id"],
        "1"
    );
    let nested = &data["parents"]["edges"][0]["node"]["children"]["edges"][0]["cursor"];
    let resumed = api.execute(request(&runtime, authority.clone(), "query($cursor:String!){parents(where:{id:{eq:\"1\"}}){edges{node{children(first:1,after:$cursor){edges{node{label}}}}}}}", serde_json::json!({"cursor":nested}))).await;
    assert!(resumed.errors.is_empty(), "{:?}", resumed.errors);
    assert_eq!(
        resumed.data.into_json().unwrap()["parents"]["edges"][0]["node"]["children"]["edges"][0]["node"]
            ["label"],
        "b"
    );
    reset_query_count();
    let wrong_parent = api.execute(request(&runtime, authority.clone(), "query($cursor:String!){parents(where:{id:{eq:\"2\"}}){edges{node{children(first:1,after:$cursor){edges{node{label}}}}}}}", serde_json::json!({"cursor":nested}))).await;
    assert!(!wrong_parent.errors.is_empty());
    assert_eq!(
        query_count(),
        1,
        "parent anchor acquired but child query denied"
    );
    authority.deny_child.store(true, Ordering::SeqCst);
    reset_query_count();
    let denied = api
        .execute(request(
            &runtime,
            authority.clone(),
            query,
            serde_json::json!({}),
        ))
        .await;
    assert!(!denied.errors.is_empty());
    assert_eq!(
        query_count(),
        0,
        "whole subtree authorization before parent I/O"
    );
    authority.deny_child.store(false, Ordering::SeqCst);
    authority.deny_count.store(true, Ordering::SeqCst);
    reset_query_count();
    let denied = api.execute(request(&runtime, authority.clone(), "{parents{... Counts edges{node{label}}}} fragment Counts on ParentConnection { totalCount }", serde_json::json!({}))).await;
    assert!(!denied.errors.is_empty());
    assert_eq!(query_count(), 0);
    let allowed = api
        .execute(request(
            &runtime,
            authority.clone(),
            "query($count:Boolean!){parents{totalCount @include(if:$count) edges{node{label}}}}",
            serde_json::json!({"count":false}),
        ))
        .await;
    assert!(allowed.errors.is_empty(), "{:?}", allowed.errors);
    assert_eq!(query_count(), 1);
    reset_query_count();
    let denied = api
        .execute(request(
            &runtime,
            authority.clone(),
            "{parents{edges{node{secret:tenant}}}}",
            serde_json::json!({}),
        ))
        .await;
    assert!(!denied.errors.is_empty());
    assert_eq!(query_count(), 0);
    for query in [
        "{parents(where:{tenant:{eq:\"north\"}}){edges{node{label}}}}",
        "{parents(orderBy:{field:tenant}){edges{node{label}}}}",
        "{parents(orderBy:{field:id}){edges{node{label}}}}",
        "{parents(where:{label:{contains:\"first\"}}){edges{node{label}}}}",
    ] {
        assert!(
            !api.execute(request(
                &runtime,
                authority.clone(),
                query,
                serde_json::json!({})
            ))
            .await
            .errors
            .is_empty()
        );
        assert_eq!(query_count(), 0);
    }
    let raw = api
        .execute(request(
            &runtime,
            authority.clone(),
            "{parents(after:\"gormrq1.raw\"){edges{node{label}}}}",
            serde_json::json!({}),
        ))
        .await;
    assert!(!raw.errors.is_empty());
    assert_eq!(query_count(), 0);
    let absent = api.execute("{parents{edges{node{label}}}}").await;
    assert!(!absent.errors.is_empty());
    assert_eq!(query_count(), 0);
    authority.deny_count.store(false, Ordering::SeqCst);
    reset_query_count();
    let deep = api
        .execute(request(
            &runtime,
            authority.clone(),
            "{parents{edges{node{children(first:1){edges{node{parent{label}}}}}}}}",
            serde_json::json!({}),
        ))
        .await;
    assert!(deep.errors.is_empty(), "{:?}", deep.errors);
    assert_eq!(query_count(), 3);
    assert_eq!(
        deep.data.into_json().unwrap()["parents"]["edges"][1]["node"]["children"]["edges"][0]["node"]
            ["parent"]["label"],
        "second"
    );
    let missing = api
        .execute(request(
            &runtime,
            authority.clone(),
            "{children(where:{id:{eq:\"41\"}}){edges{node{label parent{label}}}}}",
            serde_json::json!({}),
        ))
        .await;
    assert!(missing.errors.is_empty(), "{:?}", missing.errors);
    assert!(missing.data.into_json().unwrap()["children"]["edges"][0]["node"]["parent"].is_null());
    // Variable enum strings and GraphQL singleton-list coercion use the same typed order.
    let ordered = api.execute(request(&runtime, authority.clone(),
        "query($order:[ParentOrderInput!]){parents(orderBy:$order,where:{and:{not:{label:{eq:\"absent\"}}}}){edges{node{id}}}}",
        serde_json::json!({"order":{"field":"id","direction":"DESC","nulls":"LAST"}}))).await;
    assert!(ordered.errors.is_empty(), "{:?}", ordered.errors);
    assert_eq!(
        ordered.data.into_json().unwrap()["parents"]["edges"][0]["node"]["id"],
        "2"
    );
    // A later invalid alias cursor must be rejected before an earlier alias reads.
    reset_query_count();
    let invalid_alias = api
        .execute(request(
            &runtime,
            authority.clone(),
            "query($c:String!){a:parents{edges{node{id}}} b:parents(after:$c){edges{node{id}}}}",
            serde_json::json!({"c":format!("{}A", cursor)}),
        ))
        .await;
    assert!(!invalid_alias.errors.is_empty());
    assert_eq!(query_count(), 0);
    let wrong_order = api.execute(request(&runtime, authority.clone(),
        "query($c:String!){parents(after:$c,orderBy:{field:id,direction:DESC}){edges{node{id}}}}",
        serde_json::json!({"c":cursor}))).await;
    assert!(!wrong_order.errors.is_empty());
    assert_eq!(query_count(), 0);
    let scope_request = Request::new("query($c:String!){parents(after:$c){edges{node{id}}}}")
        .variables(Variables::from_json(serde_json::json!({"c":cursor})))
        .data(
            RuntimeGraphqlRequest::<Backend>::new(
                runtime.fingerprint(),
                authority.clone(),
                None,
                Default::default(),
            )
            .with_cursor_scope("revoked-partition"),
        );
    assert!(!api.execute(scope_request).await.errors.is_empty());
    assert_eq!(query_count(), 0);
    let mut newer = runtime.schema().clone();
    newer.collections[0].append_only = true;
    let newer = Arc::new(newer.validate().unwrap());
    let newer_api = RuntimeGraphqlComposer::new(database.clone(), "Query", Default::default())
        .unwrap()
        .cursor_protection(
            Arc::new(TestAead),
            RuntimeCursorAudience::new("synthetic-tests").unwrap(),
            Default::default(),
        )
        .unwrap()
        .install(RuntimeGraphqlModule::compile(newer.clone(), Default::default()).unwrap())
        .unwrap()
        .finish()
        .unwrap();
    let stale_cursor = newer_api
        .execute(request(
            &newer,
            authority.clone(),
            "query($c:String!){parents(after:$c){edges{node{id}}}}",
            serde_json::json!({"c":cursor}),
        ))
        .await;
    assert!(!stale_cursor.errors.is_empty());
    assert_eq!(query_count(), 0);
    let other_audience = RuntimeGraphqlComposer::new(database.clone(), "Query", Default::default())
        .unwrap()
        .cursor_protection(
            Arc::new(TestAead),
            RuntimeCursorAudience::new("different-audience").unwrap(),
            Default::default(),
        )
        .unwrap()
        .install(RuntimeGraphqlModule::compile(runtime.clone(), Default::default()).unwrap())
        .unwrap()
        .finish()
        .unwrap();
    let wrong_audience = other_audience
        .execute(request(
            &runtime,
            authority.clone(),
            "query($c:String!){parents(after:$c){edges{node{id}}}}",
            serde_json::json!({"c":cursor}),
        ))
        .await;
    assert!(!wrong_audience.errors.is_empty());
    assert_eq!(query_count(), 0);
    let south = Arc::new(Authority {
        deny_child: AtomicBool::new(false),
        deny_count: AtomicBool::new(false),
        calls: AtomicUsize::new(0),
        tenant: "south",
    });
    let other = api
        .execute(request(
            &runtime,
            south.clone(),
            "{parents{edges{node{label}}totalCount}}",
            serde_json::json!({}),
        ))
        .await;
    assert!(other.errors.is_empty());
    let other = other.data.into_json().unwrap();
    assert_eq!(other["parents"]["totalCount"], "1");
    assert_eq!(other["parents"]["edges"][0]["node"]["label"], "private");
    // Identical trusted cursor partition does not restore old predicates/authority.
    let changed = api
        .execute(request(
            &runtime,
            south,
            "query($c:String!){parents(after:$c){edges{node{label}}totalCount}}",
            serde_json::json!({"c":cursor}),
        ))
        .await;
    assert!(changed.errors.is_empty());
    assert_eq!(
        changed.data.into_json().unwrap()["parents"]["totalCount"],
        "1"
    );
    reset_query_count();
    let limited = RuntimeGraphqlLimits {
        max_statements: 1,
        ..Default::default()
    };
    let limited = Request::new("{parents{edges{node{label}}totalCount}}").data(
        RuntimeGraphqlRequest::<Backend>::new(
            runtime.fingerprint(),
            authority.clone(),
            None,
            limited,
        )
        .with_cursor_scope("trusted-north"),
    );
    assert!(!api.execute(limited).await.errors.is_empty());
    assert_eq!(query_count(), 0);
    let mut changed_schema = runtime.schema().clone();
    changed_schema.collections[0].append_only = true;
    let stale = Request::new("{parents{edges{node{label}}}}").data(
        RuntimeGraphqlRequest::<Backend>::new(
            changed_schema.validate().unwrap().fingerprint(),
            authority.clone(),
            None,
            Default::default(),
        )
        .with_cursor_scope("trusted-north"),
    );
    assert!(!api.execute(stale).await.errors.is_empty());
    assert_eq!(query_count(), 0);
    let invalid_value = api
        .execute(request(
            &runtime,
            authority,
            "{parents(where:{id:{eq:\"secret-invalid-value\"}}){edges{node{id}}}}",
            serde_json::json!({}),
        ))
        .await;
    assert!(!invalid_value.errors.is_empty());
    assert!(!format!("{:?}", invalid_value.errors).contains("secret-invalid-value"));
    assert_eq!(query_count(), 0);
    let composer = || {
        RuntimeGraphqlComposer::new(database.clone(), "Query", Default::default())
            .unwrap()
            .cursor_protection(
                Arc::new(TestAead),
                RuntimeCursorAudience::new("collisions").unwrap(),
                Default::default(),
            )
            .unwrap()
    };
    let module = || RuntimeGraphqlModule::compile(runtime.clone(), Default::default()).unwrap();
    let colliding = composer()
        .register(
            Object::new("Parent")
                .field(Field::new("ok", TypeRef::named("Boolean"), |_| {
                    FieldFuture::new(async { Ok(Some(Value::Boolean(true))) })
                }))
                .into(),
        )
        .unwrap()
        .install(module());
    assert!(
        matches!(colliding, Err(ref diagnostics) if diagnostics.0[0].code() == "name_collision")
    );
    assert!(
        composer()
            .install(module())
            .unwrap()
            .register(Object::new("Parent").into())
            .is_err()
    );
    assert!(
        composer()
            .register(async_graphql::dynamic::Scalar::new("String").into())
            .is_err()
    );
    assert!(
        composer()
            .register(async_graphql::dynamic::Scalar::new("RuntimeJson").into())
            .unwrap()
            .install(module())
            .is_err()
    );
    assert!(
        composer()
            .install(module())
            .unwrap()
            .query_field(RuntimeHostField::new(
                "parents",
                TypeRef::named("Boolean"),
                |_| FieldFuture::new(async { Ok(Some(Value::Boolean(true))) })
            ))
            .is_err()
    );
    assert!(
        RuntimeGraphqlComposer::new(database.clone(), "Query", Default::default())
            .unwrap()
            .install(module())
            .is_err()
    );
    assert!(matches!(
        composer().directive(deferred_directive),
        Err(error) if error.code() == "unsupported_capability"
    ));
    use async_graphql::dynamic::{Subscription, SubscriptionField, SubscriptionFieldFuture};
    use futures::StreamExt;
    let subscriptions = || {
        Subscription::new("HostSubscription").field(SubscriptionField::new(
            "pulse",
            TypeRef::named_nn("Boolean"),
            |_| {
                SubscriptionFieldFuture::new(async {
                    Ok(futures::stream::iter([Ok(FieldValue::value(true))]))
                })
            },
        ))
    };
    assert!(
        composer()
            .subscription_root(Subscription::new("Query"))
            .is_err()
    );
    assert!(
        composer()
            .subscription_root(subscriptions())
            .unwrap()
            .subscription_root(subscriptions())
            .is_err()
    );
    let composed = composer()
        .install(module())
        .unwrap()
        .subscription_root(subscriptions())
        .unwrap()
        .limit_directives(1)
        .finish()
        .unwrap();
    let response = composed
        .execute_stream("subscription { pulse }")
        .next()
        .await
        .unwrap();
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(response.data, async_graphql::value!({"pulse":true}));
    reset_query_count();
    let skipped = composed
        .execute("{ parents @skip(if:true) { edges { node { tenant } } } }")
        .await;
    assert!(skipped.errors.is_empty(), "{:?}", skipped.errors);
    assert_eq!(query_count(), 0);
    let limited = composed
        .execute("{ parents @skip(if:true) @include(if:false) { edges { node { label } } } }")
        .await;
    assert!(!limited.errors.is_empty());
    assert_eq!(query_count(), 0);
    let forged = composer()
        .query_field(RuntimeHostField::new(
            "forged",
            TypeRef::named("Parent"),
            |_| {
                FieldFuture::new(async {
                    Ok(Some(FieldValue::owned_any(
                        async_graphql::value!({"label":"private-forged-value"}),
                    )))
                })
            },
        ))
        .unwrap()
        .install(module())
        .unwrap()
        .finish()
        .unwrap();
    reset_query_count();
    let forged = forged.execute("{forged{label}}").await;
    assert!(!forged.errors.is_empty());
    assert!(!format!("{:?}", forged.errors).contains("private-forged-value"));
    assert_eq!(query_count(), 0);
    let guarded = composer()
        .extension(ReplaceSelection)
        .install(module())
        .unwrap()
        .finish()
        .unwrap();
    let guarded_authority = Arc::new(Authority {
        deny_child: AtomicBool::new(false),
        deny_count: AtomicBool::new(false),
        calls: AtomicUsize::new(0),
        tenant: "north",
    });
    reset_query_count();
    let changed_selection = guarded
        .execute(request(
            &runtime,
            guarded_authority,
            "{parents{edges{node{label}}}}",
            serde_json::json!({}),
        ))
        .await;
    assert!(!changed_selection.errors.is_empty());
    assert_eq!(
        query_count(),
        0,
        "host parse extensions cannot bypass final selection preflight"
    );
    let unprotected = RuntimeGraphqlModule::compile(
        runtime.clone(),
        RuntimeGraphqlOptions::default().with_cursor_profile(RuntimeCursorProfile::Unprotected),
    )
    .unwrap();
    let unprotected = RuntimeGraphqlComposer::new(database, "Query", Default::default())
        .unwrap()
        .install(unprotected)
        .unwrap()
        .finish()
        .unwrap();
    let authority = Arc::new(Authority {
        deny_child: AtomicBool::new(false),
        deny_count: AtomicBool::new(false),
        calls: AtomicUsize::new(0),
        tenant: "north",
    });
    let raw_response = unprotected
        .execute(request(
            &runtime,
            authority,
            "{parents(first:1){edges{cursor node{label}}}}",
            serde_json::json!({}),
        ))
        .await;
    assert!(raw_response.errors.is_empty());
    assert!(
        raw_response.data.into_json().unwrap()["parents"]["edges"][0]["cursor"]
            .as_str()
            .unwrap()
            .starts_with("gormrq1")
    );
    #[cfg(feature = "postgres")]
    owned.cleanup().unwrap();
}
use async_graphql::Value;

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_rls_context_is_propagated_to_read_count_and_relation_layers() {
    let _query_counts = QUERY_COUNTS.lock().await;
    struct Public;
    impl RuntimeReadAuthority for Public {
        fn authorize<'a>(
            &'a self,
            _: RuntimeReadCheck<'a>,
        ) -> BoxFuture<'a, Result<RuntimeReadGrant, RuntimeGraphqlError>> {
            Box::pin(async { Ok(RuntimeReadGrant::new(None)) })
        }
    }
    let mut owned = owned_postgres::OwnedPostgres::start("runtime-gql-rls").unwrap();
    let owner = Database::connect_postgres(&owned.url).await.unwrap();
    for sql in [
        "CREATE TABLE gql_parents(id BIGINT PRIMARY KEY,tenant TEXT NOT NULL,label TEXT NOT NULL,caption TEXT NOT NULL DEFAULT 'caption',document JSONB,required JSONB NOT NULL DEFAULT 'null')",
        "CREATE TABLE gql_children(id BIGINT PRIMARY KEY,tenant TEXT NOT NULL,owner BIGINT NOT NULL,label TEXT NOT NULL)",
        "INSERT INTO gql_parents(id,tenant,label,document) VALUES(1,'north','n',NULL),(2,'south','s',NULL)",
        "INSERT INTO gql_children VALUES(11,'north',1,'n-child'),(21,'south',2,'s-child')",
        "CREATE ROLE runtime_gql_reader NOLOGIN",
        "GRANT SELECT ON gql_parents,gql_children TO runtime_gql_reader",
        "ALTER TABLE gql_parents ENABLE ROW LEVEL SECURITY",
        "ALTER TABLE gql_children ENABLE ROW LEVEL SECURITY",
        "CREATE POLICY parents_tenant ON gql_parents USING(tenant=current_setting('app.tenant_id',true))",
        "CREATE POLICY children_tenant ON gql_children USING(tenant=current_setting('app.tenant_id',true))",
    ] {
        graphql_orm::sqlx::query(sql)
            .execute(owner.pool())
            .await
            .unwrap();
    }
    let pool = graphql_orm::sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .after_connect(|connection, _| {
            Box::pin(async move {
                graphql_orm::sqlx::query("SET ROLE runtime_gql_reader")
                    .execute(connection)
                    .await?;
                Ok(())
            })
        })
        .connect(&owned.url)
        .await
        .unwrap();
    let runtime = schema();
    let api = RuntimeGraphqlComposer::new(
        Database::<PostgresBackend>::new(pool.clone()),
        "Query",
        Default::default(),
    )
    .unwrap()
    .cursor_protection(
        Arc::new(TestAead),
        RuntimeCursorAudience::new("rls-test").unwrap(),
        Default::default(),
    )
    .unwrap()
    .install(RuntimeGraphqlModule::compile(runtime.clone(), Default::default()).unwrap())
    .unwrap()
    .finish()
    .unwrap();
    for (tenant, label) in [
        (Some("north"), Some("n")),
        (Some("south"), Some("s")),
        (None, None),
    ] {
        let auth = tenant.map(|tenant| DbAuthContext {
            tenant_id: Some(tenant.into()),
            ..Default::default()
        });
        let response = api.execute(Request::new("{parents{edges{node{label children{edges{node{label}}totalCount}}}totalCount}}")
            .data(RuntimeGraphqlRequest::<PostgresBackend>::new(runtime.fingerprint(), Arc::new(Public), auth, Default::default()).with_cursor_scope(tenant.unwrap_or("anonymous")))).await;
        if label.is_none() {
            // Without a DbAuthContext RLS would silently return no rows; the
            // request is refused as misconfigured instead (#559).
            assert_eq!(response.errors.len(), 1, "{:?}", response.errors);
            assert_eq!(response.errors[0].message, "authorization_misconfigured");
            continue;
        }
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        let data = response.data.into_json().unwrap();
        if let Some(label) = label {
            assert_eq!(data["parents"]["totalCount"], "1");
            assert_eq!(data["parents"]["edges"][0]["node"]["label"], label);
            assert_eq!(
                data["parents"]["edges"][0]["node"]["children"]["totalCount"],
                "1"
            );
            assert_eq!(
                data["parents"]["edges"][0]["node"]["children"]["edges"][0]["node"]["label"],
                format!("{label}-child")
            );
        } else {
            assert_eq!(data["parents"]["totalCount"], "0");
        }
    }
    // `LegacyPermissive` keeps the earlier behaviour: RLS alone filters.
    let mut legacy = Database::<PostgresBackend>::new(pool.clone());
    legacy.set_authorization_mode(graphql_orm::graphql::auth::AuthorizationMode::LegacyPermissive);
    let legacy = RuntimeGraphqlComposer::new(legacy, "Query", Default::default())
        .unwrap()
        .cursor_protection(
            Arc::new(TestAead),
            RuntimeCursorAudience::new("rls-test").unwrap(),
            Default::default(),
        )
        .unwrap()
        .install(RuntimeGraphqlModule::compile(runtime.clone(), Default::default()).unwrap())
        .unwrap()
        .finish()
        .unwrap();
    let response = legacy
        .execute(
            Request::new("{parents{totalCount}}").data(
                RuntimeGraphqlRequest::<PostgresBackend>::new(
                    runtime.fingerprint(),
                    Arc::new(Public),
                    None,
                    Default::default(),
                )
                .with_cursor_scope("anonymous"),
            ),
        )
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(
        response.data.into_json().unwrap()["parents"]["totalCount"],
        "0"
    );
    pool.close().await;
    owner.pool().close().await;
    owned.cleanup().unwrap();
}

/// A protected cursor is bound to the caller's `where` input: resuming under a
/// different filter, or under none, is refused exactly like any other
/// context mismatch, and an empty filter is the same as no filter.
#[tokio::test]
async fn protected_cursor_is_bound_to_the_callers_filter() {
    let _query_counts = QUERY_COUNTS.lock().await;
    #[cfg(feature = "postgres")]
    let mut owned = owned_postgres::OwnedPostgres::start("runtime-graphql-f").unwrap();
    #[cfg(feature = "postgres")]
    let database = Database::connect_postgres(&owned.url).await.unwrap();
    #[cfg(all(feature = "sqlite", not(feature = "postgres")))]
    let database = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    #[cfg(feature = "postgres")]
    let json_type = "JSONB";
    #[cfg(not(feature = "postgres"))]
    let json_type = "TEXT";
    graphql_orm::sqlx::query(&format!("CREATE TABLE gql_parents (id BIGINT PRIMARY KEY, tenant TEXT NOT NULL, label TEXT NOT NULL, caption TEXT NOT NULL DEFAULT 'caption', document {json_type}, required {json_type} NOT NULL DEFAULT 'null')")).execute(database.pool()).await.unwrap();
    graphql_orm::sqlx::query("CREATE TABLE gql_children (id BIGINT PRIMARY KEY, tenant TEXT NOT NULL, owner BIGINT NOT NULL, label TEXT NOT NULL)").execute(database.pool()).await.unwrap();
    graphql_orm::sqlx::query("INSERT INTO gql_parents(id,tenant,label,document) VALUES (1,'north','first','null'),(2,'north','second',NULL),(3,'north','third',NULL)").execute(database.pool()).await.unwrap();
    let runtime = schema();
    let module = RuntimeGraphqlModule::compile(runtime.clone(), Default::default()).unwrap();
    let api = RuntimeGraphqlComposer::new(database.clone(), "Query", Default::default())
        .unwrap()
        .cursor_protection(
            Arc::new(TestAead),
            RuntimeCursorAudience::new("synthetic-tests").unwrap(),
            Default::default(),
        )
        .unwrap()
        .install(module)
        .unwrap()
        .finish()
        .unwrap();
    let authority = Arc::new(Authority {
        deny_child: AtomicBool::new(false),
        deny_count: AtomicBool::new(false),
        calls: AtomicUsize::new(0),
        tenant: "north",
    });
    let query = "query($w:ParentWhereInput,$c:String){parents(first:1,where:$w,after:$c){edges{node{id}cursor}}}";
    let run = |filter: serde_json::Value, cursor: serde_json::Value| {
        api.execute(request(
            &runtime,
            authority.clone(),
            query,
            serde_json::json!({"w": filter, "c": cursor}),
        ))
    };
    let cursor_of = |response: async_graphql::Response| {
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        let data = response.data.into_json().unwrap();
        data["parents"]["edges"][0]["cursor"].clone()
    };
    let tenant = serde_json::json!({"label": {"in": ["first", "second", "third"]}});
    let label = serde_json::json!({"label": {"in": ["second", "third"]}});

    let filtered = cursor_of(run(tenant.clone(), serde_json::Value::Null).await);
    let resumed = run(tenant.clone(), filtered.clone()).await;
    assert!(resumed.errors.is_empty(), "{:?}", resumed.errors);
    assert_eq!(
        resumed.data.into_json().unwrap()["parents"]["edges"][0]["node"]["id"],
        "2"
    );
    for (name, filter) in [
        ("different filter", label.clone()),
        ("no filter", serde_json::Value::Null),
    ] {
        let refused = run(filter, filtered.clone()).await;
        assert_eq!(refused.errors.len(), 1, "{name}: {:?}", refused.errors);
    }

    let unfiltered = cursor_of(run(serde_json::Value::Null, serde_json::Value::Null).await);
    let refused = run(tenant, unfiltered.clone()).await;
    assert_eq!(refused.errors.len(), 1, "{:?}", refused.errors);
    // An empty filter is the same query as no filter.
    let empty = run(serde_json::json!({}), unfiltered).await;
    assert!(empty.errors.is_empty(), "{:?}", empty.errors);
    #[cfg(feature = "postgres")]
    owned.cleanup().unwrap();
}

// #580: a cursor carries the order values of its row. One stored string
// longer than `max_cursor_bytes` cannot be carried, so a page ordered by that
// field is refused with its own stable code, not the request's
// `resource_limit`. Other orders keep working.
#[tokio::test]
async fn a_stored_sort_key_too_long_for_a_cursor_refuses_the_page_with_a_stable_code() {
    let _query_counts = QUERY_COUNTS.lock().await;
    #[cfg(feature = "postgres")]
    let mut owned = owned_postgres::OwnedPostgres::start("runtime-graphql-k").unwrap();
    #[cfg(feature = "postgres")]
    let database = Database::connect_postgres(&owned.url).await.unwrap();
    #[cfg(all(feature = "sqlite", not(feature = "postgres")))]
    let database = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    #[cfg(feature = "postgres")]
    let json_type = "JSONB";
    #[cfg(not(feature = "postgres"))]
    let json_type = "TEXT";
    // 9,000 bytes: the hex cursor exceeds the 16 KiB a protected cursor may
    // carry. 20,000 bytes: the cursor itself exceeds `max_cursor_bytes`.
    for length in [9_000, 20_000] {
        graphql_orm::sqlx::query(&format!("CREATE TABLE gql_parents (id BIGINT PRIMARY KEY, tenant TEXT NOT NULL, label TEXT NOT NULL, caption TEXT NOT NULL DEFAULT 'caption', document {json_type}, required {json_type} NOT NULL DEFAULT 'null')")).execute(database.pool()).await.unwrap();
        graphql_orm::sqlx::query("CREATE TABLE gql_children (id BIGINT PRIMARY KEY, tenant TEXT NOT NULL, owner BIGINT NOT NULL, label TEXT NOT NULL)").execute(database.pool()).await.unwrap();
        let long = "k".repeat(length);
        graphql_orm::sqlx::query(&format!("INSERT INTO gql_parents(id,tenant,label) VALUES (1,'north','{long}'),(2,'north','short')")).execute(database.pool()).await.unwrap();
        graphql_orm::sqlx::query(&format!(
            "INSERT INTO gql_children VALUES (11,'north',1,'{long}'),(12,'north',1,'b')"
        ))
        .execute(database.pool())
        .await
        .unwrap();
        // Related children page in their collection's default order: the label.
        let runtime = schema_with_child_order(vec![RuntimeOrderTerm {
            field: fid("child.label"),
            direction: RuntimeOrderDirection::Asc,
        }]);
        // The breaking Rust API reports a typed cursor failure, on direct
        // reads, relation batches and query-to-relation error conversion.
        let parent = runtime.resolve_collection(&cid("parent")).unwrap();
        let child = runtime.resolve_collection(&cid("child")).unwrap();
        let relation = runtime
            .resolve_relation(&parent, &RelationId::new("children").unwrap())
            .unwrap();
        let parent_id = runtime.resolve_field(&parent, &fid("parent.id")).unwrap();
        let parent_label = runtime
            .resolve_field(&parent, &fid("parent.label"))
            .unwrap();
        let child_id = runtime.resolve_field(&child, &fid("child.id")).unwrap();
        let parent_projection = runtime.resolve_projection(&parent, &[parent_id]).unwrap();
        let child_projection = runtime.resolve_projection(&child, &[child_id]).unwrap();
        let limits = RuntimeQueryLimits {
            max_cursor_bytes: 2048,
            ..Default::default()
        };
        let long_order = runtime
            .runtime_order(
                &parent,
                Some(vec![RuntimeOrderInput {
                    field: parent_label,
                    direction: RuntimeOrderDirection::Asc,
                    nulls: RuntimeNullPlacement::Last,
                }]),
                limits,
            )
            .unwrap();
        let direct = runtime
            .runtime_read_request(
                &parent,
                &parent_projection,
                None,
                long_order,
                RuntimePageRequest::first(1, None),
                false,
                limits,
            )
            .unwrap();
        let query_error = database
            .execute_runtime_read(&direct, None)
            .await
            .unwrap_err();
        let query_code = query_error.code();
        assert_eq!(query_error.detail(), Some("cursor_key_too_large"));
        let converted_code = RuntimeRelationError::from(query_error).code();
        let ordinary_limits = RuntimeQueryLimits::default();
        let anchored = runtime
            .runtime_read_request_with_relation_keys(
                &parent,
                &parent_projection,
                None,
                runtime
                    .runtime_order(&parent, None, ordinary_limits)
                    .unwrap(),
                RuntimePageRequest::first(1, None),
                false,
                std::slice::from_ref(&relation),
                ordinary_limits,
            )
            .unwrap();
        let parents = database
            .execute_runtime_anchored_read(&anchored, None)
            .await
            .unwrap();
        let batch = runtime
            .runtime_relation_batch_request(
                &relation,
                parents.relation_parents(&relation).unwrap(),
                &child_projection,
                None,
                runtime
                    .runtime_order(&child, None, ordinary_limits)
                    .unwrap(),
                RuntimeRelationSelection::ToMany {
                    pages: vec![RuntimePageRequest::first(2, None)],
                    include_count: false,
                },
                RuntimeRelationLimits {
                    max_cursor_bytes: 2048,
                    ..Default::default()
                },
            )
            .unwrap();
        let relation_error = database
            .execute_runtime_relation_batch(&batch, None)
            .await
            .unwrap_err();
        assert_eq!(relation_error.detail(), Some("cursor_key_too_large"));
        assert_eq!(
            (query_code, relation_error.code(), converted_code),
            (
                RuntimeQueryErrorCode::CursorKeyTooLarge,
                RuntimeRelationErrorCode::CursorKeyTooLarge,
                RuntimeRelationErrorCode::CursorKeyTooLarge,
            )
        );
        let module = RuntimeGraphqlModule::compile(runtime.clone(), Default::default()).unwrap();
        let api = RuntimeGraphqlComposer::new(database.clone(), "Query", Default::default())
            .unwrap()
            .cursor_protection(
                Arc::new(TestAead),
                RuntimeCursorAudience::new("synthetic-tests").unwrap(),
                Default::default(),
            )
            .unwrap()
            .install(module)
            .unwrap()
            .finish()
            .unwrap();
        let authority = Arc::new(Authority {
            deny_child: AtomicBool::new(false),
            deny_count: AtomicBool::new(false),
            calls: AtomicUsize::new(0),
            tenant: "north",
        });
        let run = |query: &'static str| {
            api.execute(request(
                &runtime,
                authority.clone(),
                query,
                serde_json::json!({}),
            ))
        };
        let code = |response: &async_graphql::Response| {
            assert_eq!(response.errors.len(), 1, "{:?}", response.errors);
            let error = &response.errors[0];
            assert!(!error.message.contains("kkkk"), "no stored value is echoed");
            match error.extensions.as_ref().unwrap().get("code") {
                Some(async_graphql::Value::String(code)) => code.clone(),
                other => panic!("no code: {other:?}"),
            }
        };
        // Root page ordered by the long key.
        let refused = run("{parents(first:1,orderBy:{field:label}){edges{node{id}}}}").await;
        assert_eq!(code(&refused), "cursor_key_too_large");
        // Nested relation page ordered by the long key.
        let refused = run(
            "{parents(first:2,orderBy:{field:id}){edges{node{id children(first:2){edges{node{id}}}}}}}",
        )
        .await;
        assert_eq!(code(&refused), "cursor_key_too_large");
        // The same rows page normally in an order whose values fit.
        let served = run("{parents(first:1,orderBy:{field:id}){edges{node{id}cursor}}}").await;
        assert!(served.errors.is_empty(), "{:?}", served.errors);
        assert_eq!(
            served.data.into_json().unwrap()["parents"]["edges"][0]["node"]["id"],
            "1"
        );
        for table in ["gql_parents", "gql_children"] {
            graphql_orm::sqlx::query(&format!("DROP TABLE {table}"))
                .execute(database.pool())
                .await
                .unwrap();
        }
    }
    #[cfg(feature = "postgres")]
    owned.cleanup().unwrap();
}

#[cfg(all(feature = "sqlite", not(feature = "postgres")))]
#[tokio::test]
async fn static_hidden_columns_refuse_reads_before_permissive_authority() {
    use graphql_orm_macros::GraphQLSchemaEntity;

    #[derive(
        GraphQLSchemaEntity, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
    )]
    #[graphql_entity(
        table = "secrets",
        plural = "Secrets",
        aggregate = true,
        backend = "sqlite"
    )]
    struct Secret {
        #[primary_key]
        id: i64,
        public_value: i64,
        #[graphql_orm(private)]
        private_value: i64,
        #[graphql_orm(read = false)]
        nonread_value: i64,
        #[input_only]
        input_value: i64,
    }

    #[derive(
        GraphQLSchemaEntity, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
    )]
    #[graphql_entity(table = "holders", plural = "Holders", backend = "sqlite")]
    struct Holder {
        #[primary_key]
        id: i64,
        secret_id: i64,
        #[relation(target = "Secret", from = "secret_id", to = "id")]
        secret: Option<Secret>,
    }

    struct Permissive(AtomicUsize);
    impl RuntimeReadAuthority for Permissive {
        fn authorize<'a>(
            &'a self,
            _: RuntimeReadCheck<'a>,
        ) -> BoxFuture<'a, Result<RuntimeReadGrant, RuntimeGraphqlError>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(RuntimeReadGrant::new(None)) })
        }
    }
    let database = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    let authority = Arc::new(Permissive(AtomicUsize::new(0)));
    for field in ["privateValue", "nonreadValue", "inputValue"] {
        for query in [
            format!("{{secrets{{edges{{node{{{field}}}}}}}}}"),
            format!("{{holders{{edges{{node{{secret{{{field}}}}}}}}}}}"),
            format!("{{secretsAggregate{{sum{{{field}}}}}}}"),
        ] {
            // Model the host's complete conversion-to-execution path. Conversion
            // must refuse before compiling any schema or calling the authority.
            let attempt = async {
                let schema =
                    RuntimeSchema::from_static_entities(&[Holder::metadata(), Secret::metadata()])?;
                let schema = Arc::new(schema.validate().unwrap());
                let module =
                    RuntimeGraphqlModule::compile(schema.clone(), Default::default()).unwrap();
                let api =
                    RuntimeGraphqlComposer::new(database.clone(), "Query", Default::default())
                        .unwrap()
                        .cursor_protection(
                            Arc::new(TestAead),
                            RuntimeCursorAudience::new("static-hidden-tests").unwrap(),
                            Default::default(),
                        )
                        .unwrap()
                        .install(module)
                        .unwrap()
                        .finish()
                        .unwrap();
                Ok::<_, RuntimeSchemaDiagnostics>(
                    api.execute(request(
                        &schema,
                        authority.clone(),
                        &query,
                        serde_json::json!({}),
                    ))
                    .await,
                )
            }
            .await;
            let diagnostics = attempt.expect_err("hidden values must never reach execution");
            assert_eq!(diagnostics.diagnostics().len(), 3, "{query}");
            assert!(diagnostics.diagnostics().iter().all(|d| d.code
                == RuntimeSchemaDiagnosticCode::UnsupportedCapability
                && d.message.contains("statically unreadable")));
        }
    }
    let repository = RuntimeSchema::from_static_entities_for_repository(&[
        Holder::metadata(),
        Secret::metadata(),
    ])
    .unwrap();
    assert!(repository.repository_only);
    // The marker survives every ordinary round trip; a permissive authority
    // cannot admit any GraphQL module containing these internal columns.
    let wire = serde_json::to_vec(&repository).unwrap();
    let decoded: RuntimeSchema = serde_json::from_slice(&wire).unwrap();
    let validated = repository.validate().unwrap();
    assert!(decoded.repository_only);
    assert_eq!(
        validated.fingerprint(),
        decoded.clone().validate().unwrap().fingerprint()
    );
    for definition in [decoded, validated.into_schema()] {
        let error = RuntimeGraphqlModule::compile(
            Arc::new(definition.validate().unwrap()),
            Default::default(),
        )
        .err()
        .expect("repository schemas must not be served");
        assert_eq!(error.0[0].code(), "repository_only_schema");
    }
    assert_eq!(authority.0.load(Ordering::SeqCst), 0);
}

#[cfg(all(feature = "sqlite", not(feature = "postgres")))]
#[tokio::test]
async fn static_hidden_relations_refuse_reads_before_permissive_authority() {
    use graphql_orm_macros::GraphQLSchemaEntity;

    #[derive(
        GraphQLSchemaEntity, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
    )]
    #[graphql_entity(
        table = "relation_children",
        plural = "RelationChildren",
        backend = "sqlite"
    )]
    struct Child {
        #[primary_key]
        #[sortable]
        id: i64,
        parent_id: i64,
        value: i64,
    }

    #[derive(
        GraphQLSchemaEntity, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
    )]
    #[graphql_entity(
        table = "relation_parents",
        plural = "RelationParents",
        backend = "sqlite"
    )]
    struct Parent {
        #[primary_key]
        #[sortable]
        id: i64,
        #[graphql_orm(private)]
        #[relation(target = "Child", from = "id", to = "parent_id", multiple)]
        private_children: Vec<Child>,
        #[graphql_orm(read = false)]
        #[relation(target = "Child", from = "id", to = "parent_id", multiple)]
        nonread_children: Vec<Child>,
        #[input_only]
        #[relation(target = "Child", from = "id", to = "parent_id", multiple)]
        input_children: Vec<Child>,
        #[graphql(skip)]
        #[relation(target = "Child", from = "id", to = "parent_id", multiple)]
        skipped_children: Vec<Child>,
        #[graphql(skip_output)]
        #[relation(target = "Child", from = "id", to = "parent_id", multiple)]
        skipped_output_children: Vec<Child>,
        #[graphql(skip = false)]
        #[relation(target = "Child", from = "id", to = "parent_id", multiple)]
        public_children: Vec<Child>,
    }
    assert!(Parent::metadata().fields.iter().all(|f| f.is_readable));
    assert!(Child::metadata().fields.iter().all(|f| f.is_readable));
    assert_eq!(
        Parent::metadata()
            .relations
            .iter()
            .map(|r| r.is_readable)
            .collect::<Vec<_>>(),
        vec![false, false, false, false, false, true]
    );

    struct Permissive(AtomicUsize);
    impl RuntimeReadAuthority for Permissive {
        fn authorize<'a>(
            &'a self,
            _: RuntimeReadCheck<'a>,
        ) -> BoxFuture<'a, Result<RuntimeReadGrant, RuntimeGraphqlError>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(RuntimeReadGrant::new(None)) })
        }
    }
    let database = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    let authority = Arc::new(Permissive(AtomicUsize::new(0)));
    for field in [
        "privateChildren",
        "nonreadChildren",
        "inputChildren",
        "skippedChildren",
        "skippedOutputChildren",
    ] {
        for query in [
            format!(
                "{{relationParents{{edges{{node{{{field}{{edges{{node{{value}}}} totalCount}}}}}}}}}}"
            ),
            format!("{{relationParents{{edges{{node{{{field}{{value}}}}}}}}}}"),
            format!(
                "{{relationParents(where:{{{field}:{{some:{{value:{{eq:1}}}}}}}}){{edges{{node{{id}}}}}}}}"
            ),
            format!(
                "{{relationParents(orderBy:[{{{field}:{{count:ASC}}}}]){{edges{{node{{id}}}}}}}}"
            ),
            format!(
                "{{relationParents{{edges{{node{{{field}Aggregate{{count sum{{value}}}}}}}}}}}}"
            ),
            format!(
                "{{relationParents{{edges{{node{{{field}Connection{{edges{{node{{value}}}} totalCount}}}}}}}}}}"
            ),
        ] {
            // Model the host's complete conversion-to-execution path. Conversion
            // must refuse before compiling any schema or calling the authority.
            let attempt = async {
                let schema =
                    RuntimeSchema::from_static_entities(&[Parent::metadata(), Child::metadata()])?;
                let schema = Arc::new(schema.validate().unwrap());
                let module =
                    RuntimeGraphqlModule::compile(schema.clone(), Default::default()).unwrap();
                let api =
                    RuntimeGraphqlComposer::new(database.clone(), "Query", Default::default())
                        .unwrap()
                        .cursor_protection(
                            Arc::new(TestAead),
                            RuntimeCursorAudience::new("static-hidden-tests").unwrap(),
                            Default::default(),
                        )
                        .unwrap()
                        .install(module)
                        .unwrap()
                        .finish()
                        .unwrap();
                Ok::<_, RuntimeSchemaDiagnostics>(
                    api.execute(request(
                        &schema,
                        authority.clone(),
                        &query,
                        serde_json::json!({}),
                    ))
                    .await,
                )
            }
            .await;
            let diagnostics = attempt.expect_err("hidden values must never reach execution");
            assert_eq!(diagnostics.diagnostics().len(), 5, "{query}");
            assert!(
                diagnostics
                    .diagnostics()
                    .iter()
                    .any(|d| d.subject.as_deref() == Some(field)
                        && d.collection
                            .as_ref()
                            .is_some_and(|c| c.as_str() == "relation_parents")),
                "{diagnostics}"
            );
            assert!(diagnostics.diagnostics().iter().all(|d| d.code
                == RuntimeSchemaDiagnosticCode::UnsupportedCapability
                && d.subject.is_some()
                && d.message.contains("statically unreadable")));
        }
    }
    let repository = RuntimeSchema::from_static_entities_for_repository(&[
        Parent::metadata(),
        Child::metadata(),
    ])
    .unwrap();
    assert!(repository.repository_only);
    assert_eq!(repository.collections[0].relations.len(), 6);
    let mut public_parent = Parent::metadata().clone();
    public_parent.relations = public_parent
        .relations
        .iter()
        .filter(|r| r.is_readable)
        .cloned()
        .collect();
    let public = RuntimeSchema::from_static_entities(&[&public_parent, Child::metadata()]).unwrap();
    assert!(!public.repository_only);
    let public = Arc::new(public.validate().unwrap());
    let public_module = RuntimeGraphqlModule::compile(public.clone(), Default::default()).unwrap();
    // The marker survives every ordinary round trip; a permissive authority
    // cannot admit any GraphQL module containing these internal columns.
    let wire = serde_json::to_vec(&repository).unwrap();
    let decoded: RuntimeSchema = serde_json::from_slice(&wire).unwrap();
    let validated = repository.clone().validate().unwrap();
    assert_eq!(
        validated.structural_fingerprint(),
        decoded.clone().validate().unwrap().structural_fingerprint()
    );
    assert!(decoded.repository_only);
    assert_eq!(
        validated.fingerprint(),
        decoded.clone().validate().unwrap().fingerprint()
    );
    for definition in [repository, decoded, validated.into_schema()] {
        let error = RuntimeGraphqlModule::compile(
            Arc::new(definition.validate().unwrap()),
            Default::default(),
        )
        .err()
        .expect("repository schemas must not be served");
        assert_eq!(error.0[0].code(), "repository_only_schema");
    }
    assert_eq!(authority.0.load(Ordering::SeqCst), 0);
    for sql in [
        "CREATE TABLE relation_parents(id BIGINT PRIMARY KEY)",
        "CREATE TABLE relation_children(id BIGINT PRIMARY KEY,parent_id BIGINT NOT NULL,value BIGINT NOT NULL)",
        "INSERT INTO relation_parents VALUES (1)",
        "INSERT INTO relation_children VALUES (2,1,42)",
    ] {
        graphql_orm::sqlx::query(sql)
            .execute(database.pool())
            .await
            .unwrap();
    }
    let api = RuntimeGraphqlComposer::new(database, "Query", Default::default())
        .unwrap()
        .cursor_protection(
            Arc::new(TestAead),
            RuntimeCursorAudience::new("public-relations").unwrap(),
            Default::default(),
        )
        .unwrap()
        .install(public_module)
        .unwrap()
        .finish()
        .unwrap();
    let response = api
        .execute(request(
            &public,
            authority.clone(),
            "{relationParents{edges{node{publicChildren{edges{node{value}} totalCount}}}}}",
            serde_json::json!({}),
        ))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = response.data.into_json().unwrap();
    assert_eq!(
        data["relationParents"]["edges"][0]["node"]["publicChildren"]["edges"][0]["node"]["value"],
        "42"
    );
    assert_eq!(
        data["relationParents"]["edges"][0]["node"]["publicChildren"]["totalCount"],
        "1"
    );
    assert!(authority.0.load(Ordering::SeqCst) > 0);
}

#[cfg(all(feature = "sqlite", not(feature = "postgres")))]
#[tokio::test]
async fn delegated_complex_relation_skip_requires_an_exposed_generated_getter() {
    use async_graphql::{EmptyMutation, EmptySubscription, Object, SimpleObject};
    use graphql_orm_macros::{GraphQLEntity, GraphQLRelations};

    #[derive(GraphQLEntity, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
    #[graphql_entity(
        backend = "sqlite",
        table = "review_children",
        plural = "ReviewChildren"
    )]
    struct ReviewChild {
        #[primary_key]
        #[sortable]
        id: i64,
        public_value: String,
    }
    impl graphql_orm::graphql::loaders::BatchLoadEntity<SqliteBackend> for ReviewChild {
        fn batch_column() -> &'static str {
            "id"
        }
        fn batch_key_from_row(
            row: &graphql_orm::sqlx::sqlite::SqliteRow,
        ) -> graphql_orm::Result<String> {
            use graphql_orm::sqlx::Row;
            Ok(row.try_get::<i64, _>("id")?.to_string())
        }
    }

    #[derive(
        GraphQLEntity, SimpleObject, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize,
    )]
    #[graphql(complex)]
    #[graphql_entity(backend = "sqlite", table = "review_holders", plural = "ReviewHolders")]
    struct ReviewHolder {
        #[primary_key]
        #[sortable]
        id: i64,
        child_id: i64,
        #[graphql(skip)]
        #[relation(target = "ReviewChild", from = "child_id", to = "id")]
        hidden: Option<ReviewChild>,
    }
    // No GraphQLRelations: this valid handwritten output does not expose hidden.
    #[async_graphql::ComplexObject]
    impl ReviewHolder {
        async fn description(&self) -> &str {
            "holder"
        }
    }

    #[derive(
        GraphQLEntity,
        SimpleObject,
        GraphQLRelations,
        Clone,
        Debug,
        PartialEq,
        serde::Serialize,
        serde::Deserialize,
    )]
    #[graphql(complex)]
    #[graphql_entity(
        backend = "sqlite",
        table = "generated_review_holders",
        plural = "GeneratedReviewHolders"
    )]
    struct GeneratedReviewHolder {
        #[primary_key]
        #[sortable]
        id: i64,
        child_id: i64,
        #[graphql(skip)]
        #[relation(target = "ReviewChild", from = "child_id", to = "id")]
        hidden: Option<ReviewChild>,
    }

    struct StaticQuery;
    #[Object]
    impl StaticQuery {
        async fn holder(&self) -> ReviewHolder {
            ReviewHolder {
                id: 1,
                child_id: 2,
                hidden: None,
            }
        }
        async fn generated(&self) -> GeneratedReviewHolder {
            GeneratedReviewHolder {
                id: 1,
                child_id: 2,
                hidden: None,
            }
        }
    }
    let static_api =
        async_graphql::Schema::build(StaticQuery, EmptyMutation, EmptySubscription).finish();
    assert!(
        !static_api
            .execute("{holder{hidden{publicValue}}}")
            .await
            .errors
            .is_empty()
    );
    let sdl = static_api.sdl();
    let delegated_object = sdl
        .split("type ReviewHolder {")
        .nth(1)
        .unwrap()
        .split('}')
        .next()
        .unwrap();
    assert!(!delegated_object.contains("hidden"));
    let generated_object = sdl
        .split("type GeneratedReviewHolder {")
        .nth(1)
        .unwrap()
        .split('}')
        .next()
        .unwrap();
    assert!(generated_object.contains("hidden"));

    struct Permissive(AtomicUsize);
    impl RuntimeReadAuthority for Permissive {
        fn authorize<'a>(
            &'a self,
            _: RuntimeReadCheck<'a>,
        ) -> BoxFuture<'a, Result<RuntimeReadGrant, RuntimeGraphqlError>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(RuntimeReadGrant::new(None)) })
        }
    }
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    for sql in [
        "CREATE TABLE review_children(id BIGINT PRIMARY KEY,public_value TEXT NOT NULL)",
        "CREATE TABLE review_holders(id BIGINT PRIMARY KEY,child_id BIGINT NOT NULL)",
        "CREATE TABLE generated_review_holders(id BIGINT PRIMARY KEY,child_id BIGINT NOT NULL)",
        "INSERT INTO review_children VALUES(2,'RELATED_SECRET')",
        "INSERT INTO review_holders VALUES(1,2)",
        "INSERT INTO generated_review_holders VALUES(1,2)",
    ] {
        graphql_orm::sqlx::query(sql)
            .execute(database.pool())
            .await
            .unwrap();
    }
    let authority = Arc::new(Permissive(AtomicUsize::new(0)));
    assert!(
        ReviewHolder::metadata()
            .fields
            .iter()
            .all(|f| f.is_readable)
    );
    assert!(ReviewChild::metadata().fields.iter().all(|f| f.is_readable));
    let query = "{reviewHolders{edges{node{hidden{publicValue}}}}}";
    let attempt = async {
        let schema = RuntimeSchema::from_static_entities(&[
            ReviewHolder::metadata(),
            ReviewChild::metadata(),
        ])?;
        let schema = Arc::new(schema.validate().unwrap());
        let module = RuntimeGraphqlModule::compile(schema.clone(), Default::default()).unwrap();
        let api = RuntimeGraphqlComposer::new(database.clone(), "Query", Default::default())
            .unwrap()
            .cursor_protection(
                Arc::new(TestAead),
                RuntimeCursorAudience::new("review").unwrap(),
                Default::default(),
            )
            .unwrap()
            .install(module)
            .unwrap()
            .finish()
            .unwrap();
        Ok::<_, RuntimeSchemaDiagnostics>(
            api.execute(request(
                &schema,
                authority.clone(),
                query,
                serde_json::json!({}),
            ))
            .await,
        )
    }
    .await;
    let error = attempt.expect_err("delegated hidden relation must not return RELATED_SECRET");
    assert_eq!(error.diagnostics().len(), 1);
    assert_eq!(
        error.diagnostics()[0].code,
        RuntimeSchemaDiagnosticCode::UnsupportedCapability
    );
    assert_eq!(error.diagnostics()[0].subject.as_deref(), Some("hidden"));
    assert_eq!(authority.0.load(Ordering::SeqCst), 0);

    let schema = RuntimeSchema::from_static_entities(&[
        GeneratedReviewHolder::metadata(),
        ReviewChild::metadata(),
    ])
    .unwrap();
    assert!(!schema.repository_only);
    let schema = Arc::new(schema.validate().unwrap());
    let module = RuntimeGraphqlModule::compile(schema.clone(), Default::default()).unwrap();
    let api = RuntimeGraphqlComposer::new(database, "Query", Default::default())
        .unwrap()
        .cursor_protection(
            Arc::new(TestAead),
            RuntimeCursorAudience::new("generated-review").unwrap(),
            Default::default(),
        )
        .unwrap()
        .install(module)
        .unwrap()
        .finish()
        .unwrap();
    let response = api
        .execute(request(
            &schema,
            authority.clone(),
            "{generatedReviewHolders{edges{node{hidden{publicValue}}}}}",
            serde_json::json!({}),
        ))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(
        response.data.into_json().unwrap()["generatedReviewHolders"]["edges"][0]["node"]["hidden"]
            ["publicValue"],
        "RELATED_SECRET"
    );
    assert!(authority.0.load(Ordering::SeqCst) > 0);
}

#[cfg(all(feature = "sqlite", not(feature = "postgres")))]
#[tokio::test]
async fn static_conditional_relations_refuse_every_read_path_before_permissive_authority() {
    use graphql_orm_macros::GraphQLSchemaEntity;

    #[derive(
        GraphQLSchemaEntity, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
    )]
    #[graphql_entity(
        table = "relation_children",
        plural = "RelationChildren",
        backend = "sqlite"
    )]
    struct Child {
        #[primary_key]
        #[sortable]
        id: i64,
        parent_id: i64,
        value: i64,
    }

    #[derive(
        GraphQLSchemaEntity, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
    )]
    #[graphql_entity(
        table = "relation_parents",
        plural = "RelationParents",
        backend = "sqlite"
    )]
    struct Parent {
        #[primary_key]
        #[sortable]
        id: i64,
        kind: i64,
        #[relation(
            target = "Child",
            from = "id",
            to = "parent_id",
            multiple,
            source_condition(field = "kind", equals = 0),
            emit_fk = false
        )]
        source_children: Vec<Child>,
        #[relation(
            target = "Child",
            from = "id",
            to = "parent_id",
            multiple,
            target_condition(column = "value", equals = 99),
            emit_fk = false
        )]
        target_children: Vec<Child>,
        #[relation(
            target = "Child",
            from = "id",
            to = "parent_id",
            multiple,
            source_condition(field = "kind", equals = 0),
            target_condition(column = "value", equals = 99),
            emit_fk = false
        )]
        both_children: Vec<Child>,
        #[graphql(skip = false)]
        #[relation(target = "Child", from = "id", to = "parent_id", multiple)]
        public_children: Vec<Child>,
    }
    assert!(Parent::metadata().fields.iter().all(|f| f.is_readable));
    assert!(Child::metadata().fields.iter().all(|f| f.is_readable));
    assert!(Parent::metadata().relations.iter().all(|r| r.is_readable));
    assert_eq!(
        Parent::metadata()
            .relations
            .iter()
            .map(|r| (r.has_source_condition, r.has_target_condition))
            .collect::<Vec<_>>(),
        vec![(true, false), (false, true), (true, true), (false, false)]
    );

    struct Permissive(AtomicUsize);
    impl RuntimeReadAuthority for Permissive {
        fn authorize<'a>(
            &'a self,
            _: RuntimeReadCheck<'a>,
        ) -> BoxFuture<'a, Result<RuntimeReadGrant, RuntimeGraphqlError>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(RuntimeReadGrant::new(None)) })
        }
    }
    let database = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    let authority = Arc::new(Permissive(AtomicUsize::new(0)));
    // The same key exists, but neither the source discriminator nor the target
    // predicate admits it. Conversion must stop every access before authority.
    for sql in [
        "CREATE TABLE relation_parents(id BIGINT PRIMARY KEY,kind BIGINT NOT NULL)",
        "CREATE TABLE relation_children(id BIGINT PRIMARY KEY,parent_id BIGINT NOT NULL,value BIGINT NOT NULL)",
        "INSERT INTO relation_parents VALUES (1,2)",
        "INSERT INTO relation_children VALUES (2,1,42)",
    ] {
        graphql_orm::sqlx::query(sql)
            .execute(database.pool())
            .await
            .unwrap();
    }
    for field in ["sourceChildren", "targetChildren", "bothChildren"] {
        for query in [
            format!(
                "{{relationParents{{edges{{node{{{field}{{edges{{node{{value}}}} totalCount}}}}}}}}}}"
            ),
            format!("{{relationParents{{edges{{node{{{field}{{value}}}}}}}}}}"),
            format!(
                "{{relationParents(where:{{{field}:{{some:{{value:{{eq:1}}}}}}}}){{edges{{node{{id}}}}}}}}"
            ),
            format!(
                "{{relationParents(orderBy:[{{{field}:{{count:ASC}}}}]){{edges{{node{{id}}}}}}}}"
            ),
            format!(
                "{{relationParents{{edges{{node{{{field}Aggregate{{count sum{{value}}}}}}}}}}}}"
            ),
            format!(
                "{{relationParents{{edges{{node{{{field}Connection{{edges{{node{{value}}}} totalCount}}}}}}}}}}"
            ),
        ] {
            // Model the host's complete conversion-to-execution path. Conversion
            // must refuse before compiling any schema or calling the authority.
            let attempt = async {
                let schema =
                    RuntimeSchema::from_static_entities(&[Parent::metadata(), Child::metadata()])?;
                let schema = Arc::new(schema.validate().unwrap());
                let module =
                    RuntimeGraphqlModule::compile(schema.clone(), Default::default()).unwrap();
                let api =
                    RuntimeGraphqlComposer::new(database.clone(), "Query", Default::default())
                        .unwrap()
                        .cursor_protection(
                            Arc::new(TestAead),
                            RuntimeCursorAudience::new("static-hidden-tests").unwrap(),
                            Default::default(),
                        )
                        .unwrap()
                        .install(module)
                        .unwrap()
                        .finish()
                        .unwrap();
                Ok::<_, RuntimeSchemaDiagnostics>(
                    api.execute(request(
                        &schema,
                        authority.clone(),
                        &query,
                        serde_json::json!({}),
                    ))
                    .await,
                )
            }
            .await;
            let diagnostics = attempt.expect_err("conditional values must never reach execution");
            assert_eq!(diagnostics.diagnostics().len(), 3, "{query}");
            assert!(
                diagnostics
                    .diagnostics()
                    .iter()
                    .any(|d| d.subject.as_deref() == Some(field)
                        && d.collection
                            .as_ref()
                            .is_some_and(|c| c.as_str() == "relation_parents")),
                "{diagnostics}"
            );
            assert!(diagnostics.diagnostics().iter().all(|d| d.code
                == RuntimeSchemaDiagnosticCode::UnsupportedCapability
                && d.subject.is_some()
                && d.message.contains("source_condition or target_condition")));
        }
    }
    let diagnostics = RuntimeSchema::from_static_entities_for_repository(&[
        Parent::metadata(),
        Child::metadata(),
    ])
    .unwrap_err();
    assert_eq!(diagnostics.diagnostics().len(), 3);
    assert!(diagnostics.diagnostics().iter().all(|d| {
        d.code == RuntimeSchemaDiagnosticCode::UnsupportedCapability
            && d.collection
                .as_ref()
                .is_some_and(|c| c.as_str() == "relation_parents")
            && ["sourceChildren", "targetChildren", "bothChildren"]
                .contains(&d.subject.as_deref().unwrap())
    }));
    let mut public_parent = Parent::metadata().clone();
    public_parent.relations = public_parent
        .relations
        .iter()
        .filter(|r| !r.has_source_condition && !r.has_target_condition)
        .cloned()
        .collect();
    let public = RuntimeSchema::from_static_entities(&[&public_parent, Child::metadata()]).unwrap();
    assert!(!public.repository_only);
    let public = Arc::new(public.validate().unwrap());
    let public_module = RuntimeGraphqlModule::compile(public.clone(), Default::default()).unwrap();
    assert_eq!(authority.0.load(Ordering::SeqCst), 0);
    let api = RuntimeGraphqlComposer::new(database, "Query", Default::default())
        .unwrap()
        .cursor_protection(
            Arc::new(TestAead),
            RuntimeCursorAudience::new("public-relations").unwrap(),
            Default::default(),
        )
        .unwrap()
        .install(public_module)
        .unwrap()
        .finish()
        .unwrap();
    let response = api
        .execute(request(
            &public,
            authority.clone(),
            "{relationParents{edges{node{publicChildren{edges{node{value}} totalCount}}}}}",
            serde_json::json!({}),
        ))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = response.data.into_json().unwrap();
    assert_eq!(
        data["relationParents"]["edges"][0]["node"]["publicChildren"]["edges"][0]["node"]["value"],
        "42"
    );
    assert_eq!(
        data["relationParents"]["edges"][0]["node"]["publicChildren"]["totalCount"],
        "1"
    );
    assert!(authority.0.load(Ordering::SeqCst) > 0);
}

fn introspection_query_with_of_type_levels(levels: usize) -> String {
    let mut type_ref = String::from("kind name");
    for _ in 0..levels {
        type_ref = format!("kind name ofType {{ {type_ref} }}");
    }
    format!(
        r#"
        query IntrospectionQuery {{
          __schema {{
            description
            queryType {{ name kind }}
            mutationType {{ name kind }}
            subscriptionType {{ name kind }}
            types {{
              ...FullType
            }}
            directives {{
              name
              description
              isRepeatable
              locations
              args(includeDeprecated: true) {{
                ...InputValue
              }}
            }}
          }}
        }}

        fragment FullType on __Type {{
          kind
          name
          description
          specifiedByURL
          isOneOf
          fields(includeDeprecated: true) {{
            name
            description
            args(includeDeprecated: true) {{
              ...InputValue
            }}
            type {{
              ...TypeRef
            }}
            isDeprecated
            deprecationReason
          }}
          inputFields(includeDeprecated: true) {{
            ...InputValue
          }}
          interfaces {{
            ...TypeRef
          }}
          enumValues(includeDeprecated: true) {{
            name
            description
            isDeprecated
            deprecationReason
          }}
          possibleTypes {{
            ...TypeRef
          }}
        }}

        fragment InputValue on __InputValue {{
          name
          description
          type {{ ...TypeRef }}
          defaultValue
          isDeprecated
          deprecationReason
        }}

        fragment TypeRef on __Type {{
          {type_ref}
        }}
        "#
    )
}

#[tokio::test]
async fn default_max_depth_accepts_graphql_17_introspection_and_refuses_deeper_queries() {
    #[cfg(feature = "postgres")]
    let mut owned = owned_postgres::OwnedPostgres::start("runtime-graphql-depth").unwrap();
    #[cfg(feature = "postgres")]
    let database = Database::connect_postgres(&owned.url).await.unwrap();
    #[cfg(all(feature = "sqlite", not(feature = "postgres")))]
    let database = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    let runtime = schema();
    let build_api = |limits: RuntimeGraphqlLimits| {
        let module = RuntimeGraphqlModule::compile(runtime.clone(), Default::default()).unwrap();
        RuntimeGraphqlComposer::new(database.clone(), "Query", limits)
            .unwrap()
            .cursor_protection(
                Arc::new(TestAead),
                RuntimeCursorAudience::new("depth-tests").unwrap(),
                Default::default(),
            )
            .unwrap()
            .install(module)
            .unwrap()
            .finish()
            .unwrap()
    };

    // Standard graphql@17 getIntrospectionQuery() nests `ofType` 9 levels deep:
    // __schema -> types -> ...FullType -> fields -> args -> ...InputValue -> type -> ...TypeRef
    // -> 9 * ofType -> kind/name (depth 17 under GraphQL validation depth counting).
    let default_api = build_api(RuntimeGraphqlLimits::default());
    let introspection_depth_17 = introspection_query_with_of_type_levels(9);
    let accepted = default_api
        .execute(Request::new(&introspection_depth_17))
        .await;
    assert!(
        accepted.errors.is_empty(),
        "expected depth-17 introspection query to succeed under default limits, got: {:?}",
        accepted.errors
    );
    let data = accepted.data.into_json().unwrap();
    assert_eq!(data["__schema"]["queryType"]["name"], "Query");

    // Depth 20 (ofType nested 12 levels deep) stays within the default limit of 20.
    let at_limit = default_api
        .execute(Request::new(introspection_query_with_of_type_levels(12)))
        .await;
    assert!(
        at_limit.errors.is_empty(),
        "expected depth-20 query to succeed under default limits, got: {:?}",
        at_limit.errors
    );

    let assert_refused_validation = |response: async_graphql::Response, context: &str| {
        assert_eq!(
            response.errors.len(),
            1,
            "{context}, got: {:?}",
            response.errors
        );
        assert_eq!(response.errors[0].message, "invalid_graphql_input");
        let code = response.errors[0]
            .extensions
            .as_ref()
            .and_then(|ext| ext.get("code"));
        assert_eq!(
            code,
            Some(&async_graphql::Value::from("invalid_graphql_input")),
            "{context}"
        );
    };

    // Depth 21 (ofType nested 13 levels deep) exceeds default max_depth = 20 and is refused.
    let too_deep_query = introspection_query_with_of_type_levels(13);
    let too_deep = default_api.execute(Request::new(&too_deep_query)).await;
    assert_refused_validation(too_deep, "expected depth-21 query to be refused");

    // Per-request budgets above default max_depth = 20 are clamped by restricted_by
    // and cannot bypass the installed limit.
    let authority = Arc::new(Authority {
        deny_child: AtomicBool::new(false),
        deny_count: AtomicBool::new(false),
        calls: AtomicUsize::new(0),
        tenant: "north",
    });
    let looser_budget_request = Request::new(&too_deep_query).data(
        RuntimeGraphqlRequest::<Backend>::new(
            runtime.fingerprint(),
            authority,
            None,
            RuntimeGraphqlLimits {
                max_depth: 32,
                ..Default::default()
            },
        )
        .with_cursor_scope("depth-tests"),
    );
    let refused_looser_budget = default_api.execute(looser_budget_request).await;
    assert_refused_validation(
        refused_looser_budget,
        "expected per-request max_depth=32 to be clamped to default 20",
    );

    // Hosts that explicitly configure a stricter max_depth (e.g., previous default 16)
    // still refuse the depth-17 introspection query.
    let stricter_api = build_api(RuntimeGraphqlLimits {
        max_depth: 16,
        ..Default::default()
    });
    let refused_by_stricter = stricter_api
        .execute(Request::new(&introspection_depth_17))
        .await;
    assert_refused_validation(
        refused_by_stricter,
        "expected depth-17 query to be refused under max_depth=16",
    );

    // Composer::limit_depth(16) also preserves the stricter bound.
    let limit_depth_module =
        RuntimeGraphqlModule::compile(runtime.clone(), Default::default()).unwrap();
    let limit_depth_api = RuntimeGraphqlComposer::new(database, "Query", Default::default())
        .unwrap()
        .cursor_protection(
            Arc::new(TestAead),
            RuntimeCursorAudience::new("depth-tests-limit").unwrap(),
            Default::default(),
        )
        .unwrap()
        .limit_depth(16)
        .install(limit_depth_module)
        .unwrap()
        .finish()
        .unwrap();
    let refused_by_limit_depth = limit_depth_api
        .execute(Request::new(&introspection_depth_17))
        .await;
    assert_refused_validation(
        refused_by_limit_depth,
        "expected depth-17 query to be refused under limit_depth(16)",
    );
    #[cfg(feature = "postgres")]
    owned.cleanup().unwrap();
}
