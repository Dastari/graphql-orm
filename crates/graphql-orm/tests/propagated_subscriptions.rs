// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(any(feature = "sqlite", feature = "postgres"))]

#[cfg(feature = "postgres")]
#[allow(dead_code)]
#[path = "support/owned_postgres.rs"]
mod owned_postgres;

use graphql_orm::async_graphql::{Request, Response, Schema};
use graphql_orm::futures::{StreamExt, future::poll_fn};
use graphql_orm::prelude::*;
use std::sync::OnceLock;
use std::task::Poll;
use tokio::time::{Duration, timeout};

#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[graphql_entity(
    table = "propagation_collections",
    plural = "PropagationCollections",
    default_sort = "name ASC"
)]
struct Collection {
    #[primary_key]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,

    #[filterable(type = "string")]
    #[sortable]
    pub name: String,

    #[sortable]
    pub created_at: i64,

    #[sortable]
    pub updated_at: i64,
}

#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[graphql_entity(
    table = "propagation_records",
    plural = "PropagationRecords",
    default_sort = "title ASC"
)]
struct Record {
    #[primary_key]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,

    #[filterable(type = "uuid")]
    pub collection_id: graphql_orm::uuid::Uuid,

    #[filterable(type = "string")]
    #[sortable]
    pub title: String,

    #[sortable]
    pub created_at: i64,

    #[sortable]
    pub updated_at: i64,

    #[graphql(skip)]
    #[relation(
        target = "Collection",
        from = "collection_id",
        to = "id",
        propagate_change = "up"
    )]
    pub collection: Option<Collection>,
}

#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[graphql_entity(
    table = "propagation_notes",
    plural = "PropagationNotes",
    default_sort = "id ASC"
)]
struct Note {
    #[primary_key]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,

    #[filterable(type = "uuid")]
    pub record_id: graphql_orm::uuid::Uuid,

    #[filterable(type = "string")]
    pub body: String,

    #[sortable]
    pub created_at: i64,

    #[sortable]
    pub updated_at: i64,

    #[graphql(skip)]
    #[relation(
        target = "Record",
        from = "record_id",
        to = "id",
        propagate_change = "up"
    )]
    pub record: Option<Record>,
}

#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[graphql_entity(
    table = "propagation_record_relationships",
    plural = "PropagationRecordRelationships",
    default_sort = "id ASC"
)]
struct RecordRelationship {
    #[primary_key]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,

    #[filterable(type = "uuid")]
    pub source_record_id: graphql_orm::uuid::Uuid,

    #[filterable(type = "uuid")]
    pub target_record_id: graphql_orm::uuid::Uuid,

    #[filterable(type = "string")]
    pub kind: String,

    #[sortable]
    pub created_at: i64,

    #[sortable]
    pub updated_at: i64,

    #[graphql(skip)]
    #[relation(
        target = "Record",
        from = "source_record_id",
        to = "id",
        propagate_change = "up",
        propagate_change_action = "updated"
    )]
    pub source_record: Option<Record>,

    #[graphql(skip)]
    #[relation(
        target = "Record",
        from = "target_record_id",
        to = "id",
        propagate_change = "up"
    )]
    pub target_record: Option<Record>,
}

#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[graphql_entity(
    table = "propagation_nodes",
    plural = "PropagationNodes",
    default_sort = "name ASC"
)]
struct Node {
    #[primary_key]
    pub id: String,

    #[filterable(type = "string")]
    #[sortable]
    pub name: String,

    #[filterable(type = "string")]
    pub parent_id: Option<String>,

    #[sortable]
    pub created_at: i64,

    #[sortable]
    pub updated_at: i64,

    #[graphql(skip)]
    #[relation(
        target = "Node",
        from = "parent_id",
        to = "id",
        propagate_change = "up"
    )]
    pub parent_node: Option<Box<Node>>,
}

schema_roots! {
    query_custom_ops: [],
    entities: [Collection, Record, Note, RecordRelationship, Node],
}

type TestSchema = Schema<QueryRoot, MutationRoot, SubscriptionRoot>;

fn test_mutex() -> &'static tokio::sync::Mutex<()> {
    static TEST_MUTEX: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    TEST_MUTEX.get_or_init(|| tokio::sync::Mutex::new(()))
}

#[cfg(feature = "sqlite")]
type TestPool = sqlx::SqlitePool;
#[cfg(feature = "postgres")]
type TestPool = sqlx::PgPool;

#[cfg(feature = "sqlite")]
async fn setup_pool() -> Result<TestPool, Box<dyn std::error::Error>> {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await?;
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&pool)
        .await?;
    sqlx::query(
        "CREATE TABLE propagation_collections (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            created_at INTEGER NOT NULL DEFAULT (unixepoch()),
            updated_at INTEGER NOT NULL DEFAULT (unixepoch())
        )",
    )
    .execute(&pool)
    .await?;
    sqlx::query(
        "CREATE TABLE propagation_records (
            id TEXT PRIMARY KEY,
            collection_id TEXT NOT NULL,
            title TEXT NOT NULL,
            created_at INTEGER NOT NULL DEFAULT (unixepoch()),
            updated_at INTEGER NOT NULL DEFAULT (unixepoch())
        )",
    )
    .execute(&pool)
    .await?;
    sqlx::query(
        "CREATE TABLE propagation_notes (
            id TEXT PRIMARY KEY,
            record_id TEXT NOT NULL,
            body TEXT NOT NULL,
            created_at INTEGER NOT NULL DEFAULT (unixepoch()),
            updated_at INTEGER NOT NULL DEFAULT (unixepoch())
        )",
    )
    .execute(&pool)
    .await?;
    sqlx::query(
        "CREATE TABLE propagation_record_relationships (
            id TEXT PRIMARY KEY,
            source_record_id TEXT NOT NULL,
            target_record_id TEXT NOT NULL,
            kind TEXT NOT NULL,
            created_at INTEGER NOT NULL DEFAULT (unixepoch()),
            updated_at INTEGER NOT NULL DEFAULT (unixepoch())
        )",
    )
    .execute(&pool)
    .await?;
    sqlx::query(
        "CREATE TABLE propagation_nodes (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            parent_id TEXT NULL,
            created_at INTEGER NOT NULL DEFAULT (unixepoch()),
            updated_at INTEGER NOT NULL DEFAULT (unixepoch())
        )",
    )
    .execute(&pool)
    .await?;
    Ok(pool)
}

#[cfg(feature = "postgres")]
async fn setup_pool() -> Result<TestPool, Box<dyn std::error::Error>> {
    let pool = owned_postgres::OwnedPostgres::pool("propagated-subscriptions", 5).await?;
    for table in [
        "propagation_record_relationships",
        "propagation_notes",
        "propagation_records",
        "propagation_collections",
        "propagation_nodes",
    ] {
        sqlx::query(&format!("DROP TABLE IF EXISTS {table} CASCADE"))
            .execute(&pool)
            .await?;
    }
    sqlx::query(
        "CREATE TABLE propagation_collections (
            id UUID PRIMARY KEY,
            name TEXT NOT NULL,
            created_at BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM NOW())::bigint),
            updated_at BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM NOW())::bigint)
        )",
    )
    .execute(&pool)
    .await?;
    sqlx::query(
        "CREATE TABLE propagation_records (
            id UUID PRIMARY KEY,
            collection_id UUID NOT NULL,
            title TEXT NOT NULL,
            created_at BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM NOW())::bigint),
            updated_at BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM NOW())::bigint)
        )",
    )
    .execute(&pool)
    .await?;
    sqlx::query(
        "CREATE TABLE propagation_notes (
            id UUID PRIMARY KEY,
            record_id UUID NOT NULL,
            body TEXT NOT NULL,
            created_at BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM NOW())::bigint),
            updated_at BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM NOW())::bigint)
        )",
    )
    .execute(&pool)
    .await?;
    sqlx::query(
        "CREATE TABLE propagation_record_relationships (
            id UUID PRIMARY KEY,
            source_record_id UUID NOT NULL,
            target_record_id UUID NOT NULL,
            kind TEXT NOT NULL,
            created_at BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM NOW())::bigint),
            updated_at BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM NOW())::bigint)
        )",
    )
    .execute(&pool)
    .await?;
    sqlx::query(
        "CREATE TABLE propagation_nodes (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            parent_id TEXT NULL,
            created_at BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM NOW())::bigint),
            updated_at BIGINT NOT NULL DEFAULT (EXTRACT(EPOCH FROM NOW())::bigint)
        )",
    )
    .execute(&pool)
    .await?;
    Ok(pool)
}

fn schema(database: graphql_orm::db::Database) -> TestSchema {
    schema_builder(database)
        .data(graphql_orm::graphql::auth::AuthSubject::new("test-user"))
        .finish()
}

async fn wait_until_pending<S>(stream: &mut S)
where
    S: graphql_orm::futures::Stream<Item = Response> + Unpin,
{
    poll_fn(|cx| match stream.poll_next_unpin(cx) {
        Poll::Pending => Poll::Ready(()),
        Poll::Ready(Some(response)) => {
            panic!(
                "subscription yielded before mutation: {:?}",
                response.errors
            )
        }
        Poll::Ready(None) => panic!("subscription stream ended before mutation"),
    })
    .await;
}

async fn next_json<S>(stream: &mut S) -> serde_json::Value
where
    S: graphql_orm::futures::Stream<Item = Response> + Unpin,
{
    let response = timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("subscription timed out")
        .expect("subscription stream ended unexpectedly");
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    response
        .data
        .into_json()
        .expect("subscription data should be json")
}

fn graphql_uuid(id: graphql_orm::uuid::Uuid) -> String {
    id.to_string()
}

#[cfg(feature = "sqlite")]
async fn set_node_parent(
    pool: &sqlx::SqlitePool,
    id: &str,
    parent_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE propagation_nodes SET parent_id = ? WHERE id = ?")
        .bind(parent_id)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

#[cfg(feature = "sqlite")]
async fn insert_node(
    pool: &sqlx::SqlitePool,
    id: &str,
    name: &str,
    parent_id: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO propagation_nodes (id, name, parent_id) VALUES (?, ?, ?)")
        .bind(id)
        .bind(name)
        .bind(parent_id)
        .execute(pool)
        .await?;
    Ok(())
}

#[cfg(feature = "postgres")]
async fn set_node_parent(
    pool: &sqlx::PgPool,
    id: &str,
    parent_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE propagation_nodes SET parent_id = $1 WHERE id = $2")
        .bind(parent_id)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

#[cfg(feature = "postgres")]
async fn insert_node(
    pool: &sqlx::PgPool,
    id: &str,
    name: &str,
    parent_id: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO propagation_nodes (id, name, parent_id) VALUES ($1, $2, $3)")
        .bind(id)
        .bind(name)
        .bind(parent_id)
        .execute(pool)
        .await?;
    Ok(())
}

#[tokio::test]
#[cfg_attr(
    feature = "postgres",
    ignore = "requires test-owned PostgreSQL container"
)]
async fn direct_entity_mutation_emits_direct_change_event() -> Result<(), Box<dyn std::error::Error>>
{
    let _guard = test_mutex().lock().await;
    let pool = setup_pool().await?;
    let schema = schema(graphql_orm::db::Database::new(pool));

    let mut stream = Box::pin(
        schema.execute_stream(
            Request::new(
                "subscription {
                    collectionChanged {
                        action
                        changeKind
                        sourceEntity
                        sourceId
                        path
                        collection { id name }
                    }
                }",
            )
            .data(graphql_orm::graphql::auth::AuthSubject::new("test-user")),
        ),
    );
    wait_until_pending(&mut stream).await;

    let created = schema
        .execute(
            Request::new(
                "mutation {
                    createCollection(input: { name: \"Main\" }) {
                        success
                        collection { id name }
                    }
                }",
            )
            .data(graphql_orm::graphql::auth::AuthSubject::new("test-user")),
        )
        .await;
    assert!(created.errors.is_empty(), "{:?}", created.errors);

    let json = next_json(&mut stream).await;
    assert_eq!(
        json["collectionChanged"]["action"].as_str(),
        Some("CREATED")
    );
    assert_eq!(
        json["collectionChanged"]["changeKind"].as_str(),
        Some("DIRECT")
    );
    assert!(json["collectionChanged"]["sourceEntity"].is_null());
    assert!(json["collectionChanged"]["sourceId"].is_null());
    assert_eq!(json["collectionChanged"]["path"], serde_json::json!([]));
    assert_eq!(
        json["collectionChanged"]["collection"]["name"].as_str(),
        Some("Main")
    );

    Ok(())
}

#[tokio::test]
#[cfg_attr(
    feature = "postgres",
    ignore = "requires test-owned PostgreSQL container"
)]
async fn child_mutation_emits_parent_propagated_event() -> Result<(), Box<dyn std::error::Error>> {
    let _guard = test_mutex().lock().await;
    let pool = setup_pool().await?;
    let schema = schema(graphql_orm::db::Database::new(pool));

    let created_collection = schema
        .execute(
            Request::new(
                "mutation {
                    createCollection(input: { name: \"Parent\" }) {
                        collection { id }
                    }
                }",
            )
            .data(graphql_orm::graphql::auth::AuthSubject::new("test-user")),
        )
        .await;
    assert!(
        created_collection.errors.is_empty(),
        "{:?}",
        created_collection.errors
    );
    let collection_id =
        created_collection.data.into_json()?["createCollection"]["collection"]["id"]
            .as_str()
            .expect("collection id")
            .to_string();

    let mut stream = Box::pin(
        schema.execute_stream(
            Request::new(
                "subscription {
                    collectionChanged {
                        action
                        changeKind
                        sourceEntity
                        sourceId
                        path
                        collection { id name }
                    }
                }",
            )
            .data(graphql_orm::graphql::auth::AuthSubject::new("test-user")),
        ),
    );
    wait_until_pending(&mut stream).await;

    let created_record = schema
        .execute(
            Request::new(format!(
                "mutation {{
                    createRecord(input: {{ collectionId: \"{collection_id}\", title: \"Child\" }}) {{
                        success
                        record {{ id }}
                    }}
                }}"
            ))
            .data(graphql_orm::graphql::auth::AuthSubject::new("test-user")),
        )
        .await;
    assert!(
        created_record.errors.is_empty(),
        "{:?}",
        created_record.errors
    );
    let record_id = created_record.data.into_json()?["createRecord"]["record"]["id"]
        .as_str()
        .expect("record id")
        .to_string();

    let json = next_json(&mut stream).await;
    assert_eq!(
        json["collectionChanged"]["action"].as_str(),
        Some("CREATED")
    );
    assert_eq!(
        json["collectionChanged"]["changeKind"].as_str(),
        Some("PROPAGATED")
    );
    assert_eq!(
        json["collectionChanged"]["sourceEntity"].as_str(),
        Some("Record")
    );
    assert_eq!(
        json["collectionChanged"]["sourceId"].as_str(),
        Some(record_id.as_str())
    );
    assert_eq!(
        json["collectionChanged"]["path"],
        serde_json::json!(["collection"])
    );
    assert_eq!(
        json["collectionChanged"]["collection"]["id"].as_str(),
        Some(collection_id.as_str())
    );

    Ok(())
}

#[tokio::test]
#[cfg_attr(
    feature = "postgres",
    ignore = "requires test-owned PostgreSQL container"
)]
async fn multi_parent_propagation_retains_distinct_paths_to_same_parent()
-> Result<(), Box<dyn std::error::Error>> {
    let _guard = test_mutex().lock().await;
    let pool = setup_pool().await?;
    let schema = schema(graphql_orm::db::Database::new(pool));

    let collection = schema
        .execute(
            Request::new(
                "mutation {
                    createCollection(input: { name: \"Scope\" }) {
                        collection { id }
                    }
                }",
            )
            .data(graphql_orm::graphql::auth::AuthSubject::new("test-user")),
        )
        .await;
    assert!(collection.errors.is_empty(), "{:?}", collection.errors);
    let collection_id = collection.data.into_json()?["createCollection"]["collection"]["id"]
        .as_str()
        .expect("collection id")
        .to_string();

    let first_record = schema
        .execute(
            Request::new(format!(
                "mutation {{
                    createRecord(input: {{ collectionId: \"{collection_id}\", title: \"One\" }}) {{
                        record {{ id }}
                    }}
                }}"
            ))
            .data(graphql_orm::graphql::auth::AuthSubject::new("test-user")),
        )
        .await;
    assert!(first_record.errors.is_empty(), "{:?}", first_record.errors);
    let first_record_id = first_record.data.into_json()?["createRecord"]["record"]["id"]
        .as_str()
        .expect("first record id")
        .to_string();

    let second_record = schema
        .execute(
            Request::new(format!(
                "mutation {{
                    createRecord(input: {{ collectionId: \"{collection_id}\", title: \"Two\" }}) {{
                        record {{ id }}
                    }}
                }}"
            ))
            .data(graphql_orm::graphql::auth::AuthSubject::new("test-user")),
        )
        .await;
    assert!(
        second_record.errors.is_empty(),
        "{:?}",
        second_record.errors
    );
    let second_record_id = second_record.data.into_json()?["createRecord"]["record"]["id"]
        .as_str()
        .expect("second record id")
        .to_string();

    let mut stream = Box::pin(
        schema.execute_stream(
            Request::new(
                "subscription {
                    recordChanged {
                        action
                        changeKind
                        sourceEntity
                        sourceId
                        path
                        record { id title }
                    }
                }",
            )
            .data(graphql_orm::graphql::auth::AuthSubject::new("test-user")),
        ),
    );
    wait_until_pending(&mut stream).await;

    let relationship = schema
        .execute(
            Request::new(format!(
                "mutation {{
                    createRecordRelationship(input: {{
                        sourceRecordId: \"{first_record_id}\"
                        targetRecordId: \"{second_record_id}\"
                        kind: \"related\"
                    }}) {{
                        recordRelationship {{ id }}
                    }}
                }}"
            ))
            .data(graphql_orm::graphql::auth::AuthSubject::new("test-user")),
        )
        .await;
    assert!(relationship.errors.is_empty(), "{:?}", relationship.errors);
    let relationship_id =
        relationship.data.into_json()?["createRecordRelationship"]["recordRelationship"]["id"]
            .as_str()
            .expect("relationship id")
            .to_string();

    let first_event = next_json(&mut stream).await["recordChanged"].clone();
    let second_event = next_json(&mut stream).await["recordChanged"].clone();
    let mut received = vec![
        (
            first_event["record"]["id"].as_str().unwrap().to_string(),
            first_event["path"][0].as_str().unwrap().to_string(),
            first_event["action"].as_str().unwrap().to_string(),
        ),
        (
            second_event["record"]["id"].as_str().unwrap().to_string(),
            second_event["path"][0].as_str().unwrap().to_string(),
            second_event["action"].as_str().unwrap().to_string(),
        ),
    ];
    received.sort();
    let mut expected = vec![
        (
            first_record_id.clone(),
            "sourceRecord".to_string(),
            "UPDATED".to_string(),
        ),
        (
            second_record_id.clone(),
            "targetRecord".to_string(),
            "CREATED".to_string(),
        ),
    ];
    expected.sort();
    assert_eq!(received, expected);
    assert_eq!(first_event["changeKind"].as_str(), Some("PROPAGATED"));
    assert_eq!(
        first_event["sourceEntity"].as_str(),
        Some("RecordRelationship")
    );
    assert_eq!(
        first_event["sourceId"].as_str(),
        Some(relationship_id.as_str())
    );
    assert_eq!(second_event["changeKind"].as_str(), Some("PROPAGATED"));
    assert_eq!(
        second_event["sourceId"].as_str(),
        Some(relationship_id.as_str())
    );

    let duplicate_stream = Box::pin(
        schema.execute_stream(
            Request::new(
                "subscription {
                    recordChanged {
                        changeKind
                        sourceId
                        path
                        record { id }
                    }
                }",
            )
            .data(graphql_orm::graphql::auth::AuthSubject::new("test-user")),
        ),
    );
    tokio::pin!(duplicate_stream);
    wait_until_pending(&mut duplicate_stream).await;

    let duplicate_relationship = schema
        .execute(
            Request::new(format!(
                "mutation {{
                    createRecordRelationship(input: {{
                        sourceRecordId: \"{first_record_id}\"
                        targetRecordId: \"{first_record_id}\"
                        kind: \"duplicate\"
                    }}) {{
                        recordRelationship {{ id }}
                    }}
                }}"
            ))
            .data(graphql_orm::graphql::auth::AuthSubject::new("test-user")),
        )
        .await;
    assert!(
        duplicate_relationship.errors.is_empty(),
        "{:?}",
        duplicate_relationship.errors
    );

    let duplicate_json = next_json(&mut duplicate_stream).await;
    assert_eq!(
        duplicate_json["recordChanged"]["record"]["id"].as_str(),
        Some(first_record_id.as_str())
    );
    assert_eq!(
        duplicate_json["recordChanged"]["changeKind"].as_str(),
        Some("PROPAGATED")
    );
    let alternate = next_json(&mut duplicate_stream).await;
    assert_eq!(
        alternate["recordChanged"]["record"]["id"],
        duplicate_json["recordChanged"]["record"]["id"]
    );
    assert_ne!(
        alternate["recordChanged"]["path"],
        duplicate_json["recordChanged"]["path"]
    );
    assert!(
        timeout(Duration::from_millis(250), duplicate_stream.next())
            .await
            .is_err(),
        "propagation emitted an extra event for the same path"
    );

    Ok(())
}

#[tokio::test]
#[cfg_attr(
    feature = "postgres",
    ignore = "requires test-owned PostgreSQL container"
)]
async fn propagation_action_is_selected_per_hop() -> Result<(), Box<dyn std::error::Error>> {
    let _guard = test_mutex().lock().await;
    let database = graphql_orm::db::Database::new(setup_pool().await?);
    let schema = schema(database.clone());

    let mut records = Vec::new();
    for name in ["Source", "Target"] {
        let collection =
            Collection::insert(&database, CreateCollectionInput { name: name.into() }).await?;
        records.push(
            Record::insert(
                &database,
                CreateRecordInput {
                    collection_id: collection.id,
                    title: name.into(),
                },
            )
            .await?,
        );
    }
    let [source, target] = records.as_slice() else {
        unreachable!("the fixture creates two records");
    };
    let mut record = Box::pin(schema.execute_stream(Request::new(format!(
        r#"subscription {{ recordChanged(key: "{}") {{ action path }} }}"#,
        source.id,
    ))));
    let mut collection = Box::pin(schema.execute_stream(Request::new(format!(
        r#"subscription {{ collectionChanged(key: "{}") {{ action path }} }}"#,
        source.collection_id,
    ))));
    wait_until_pending(&mut record).await;
    wait_until_pending(&mut collection).await;

    RecordRelationship::insert(
        &database,
        CreateRecordRelationshipInput {
            source_record_id: source.id,
            target_record_id: target.id,
            kind: "related".into(),
        },
    )
    .await?;

    assert_eq!(
        next_json(&mut record).await,
        serde_json::json!({"recordChanged": {"action": "UPDATED", "path": ["sourceRecord"]}}),
    );
    assert_eq!(
        next_json(&mut collection).await,
        serde_json::json!({
            "collectionChanged": {"action": "CREATED", "path": ["sourceRecord", "collection"]},
        }),
    );
    Ok(())
}

struct DenyRelationshipRead;

impl EntityPolicy for DenyRelationshipRead {
    fn can_access_entity<'a>(
        &'a self,
        ctx: Option<&'a graphql_orm::async_graphql::Context<'_>>,
        _: &'a graphql_orm::db::Database,
        entity: &'static str,
        _: Option<&'static str>,
        kind: EntityAccessKind,
        _: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, graphql_orm::async_graphql::Result<bool>> {
        Box::pin(async move {
            let denied = entity == "RecordRelationship"
                && kind == EntityAccessKind::Read
                && ctx.is_some_and(|ctx| ctx.data_opt::<Self>().is_some());
            Ok(!denied)
        })
    }
}

#[tokio::test]
#[cfg_attr(
    feature = "postgres",
    ignore = "requires test-owned PostgreSQL container"
)]
async fn opted_in_relation_reports_parent_updates() -> Result<(), Box<dyn std::error::Error>> {
    let _guard = test_mutex().lock().await;
    let pool = setup_pool().await?;
    let mut database = graphql_orm::db::Database::new(pool);
    database.set_entity_policy(DenyRelationshipRead);
    let schema = schema(database.clone());
    let collection = Collection::insert(
        &database,
        CreateCollectionInput {
            name: "Collection".into(),
        },
    )
    .await?;
    let source = Record::insert(
        &database,
        CreateRecordInput {
            collection_id: collection.id,
            title: "Source".into(),
        },
    )
    .await?;
    let target = Record::insert(
        &database,
        CreateRecordInput {
            collection_id: collection.id,
            title: "Target".into(),
        },
    )
    .await?;

    let parent_request = |filter| {
        Request::new(format!(
            r#"subscription {{
            recordChanged(key: "{}", {filter}) {{
                action changeKind sourceEntity sourceId path record {{ id }}
            }}
        }}"#,
            source.id
        ))
    };
    let mut all = Box::pin(schema.execute_stream(parent_request("")));
    let mut updated =
        Box::pin(schema.execute_stream(parent_request("filter: { actions: [UPDATED] }")));
    let mut created =
        Box::pin(schema.execute_stream(parent_request("filter: { actions: [CREATED] }")));
    let mut denied = Box::pin(schema.execute_stream(
        parent_request("filter: { actions: [UPDATED] }").data(DenyRelationshipRead),
    ));
    let mut child = Box::pin(schema.execute_stream(Request::new(
        "subscription { recordRelationshipChanged { action changeKind } }",
    )));
    for stream in [
        &mut all,
        &mut updated,
        &mut created,
        &mut denied,
        &mut child,
    ] {
        wait_until_pending(stream).await;
    }

    let created_relationship = schema
        .execute(Request::new(format!(
            r#"mutation {{
            createRecordRelationship(input: {{
                sourceRecordId: "{}"
                targetRecordId: "{}"
                kind: "related"
            }}) {{ recordRelationship {{ id }} }}
        }}"#,
            source.id, target.id
        )))
        .await;
    assert!(
        created_relationship.errors.is_empty(),
        "{:?}",
        created_relationship.errors
    );
    let relationship_id =
        created_relationship.data.into_json()?["createRecordRelationship"]["recordRelationship"]["id"]
            .as_str().expect("relationship id").to_string();

    let create_event = serde_json::json!({
        "recordChanged": {
            "action": "UPDATED", "changeKind": "PROPAGATED",
            "sourceEntity": "RecordRelationship", "sourceId": relationship_id,
            "path": ["sourceRecord"], "record": { "id": source.id },
        }
    });
    assert_eq!(next_json(&mut all).await, create_event);
    assert_eq!(next_json(&mut updated).await, create_event);
    assert_eq!(
        next_json(&mut child).await,
        serde_json::json!({
            "recordRelationshipChanged": { "action": "CREATED", "changeKind": "DIRECT" },
        })
    );
    assert!(
        timeout(Duration::from_millis(250), denied.next())
            .await
            .is_err()
    );

    let deleted = schema
        .execute(Request::new(format!(
            r#"mutation {{ deleteRecordRelationship(id: "{relationship_id}") {{ success }} }}"#,
        )))
        .await;
    assert!(deleted.errors.is_empty(), "{:?}", deleted.errors);
    assert_eq!(
        deleted.data.into_json()?["deleteRecordRelationship"]["success"],
        true
    );

    let delete_event = serde_json::json!({
        "recordChanged": {
            "action": "UPDATED", "changeKind": "PROPAGATED",
            "sourceEntity": null, "sourceId": null,
            "path": ["sourceRecord"], "record": { "id": source.id },
        }
    });
    assert_eq!(next_json(&mut all).await, delete_event);
    assert_eq!(next_json(&mut updated).await, delete_event);
    assert_eq!(next_json(&mut denied).await, delete_event);
    assert!(
        timeout(Duration::from_millis(250), created.next())
            .await
            .is_err()
    );

    Ok(())
}

#[tokio::test]
#[cfg_attr(
    feature = "postgres",
    ignore = "requires test-owned PostgreSQL container"
)]
async fn delete_propagation_requires_a_current_parent() -> Result<(), Box<dyn std::error::Error>> {
    let _guard = test_mutex().lock().await;
    let pool = setup_pool().await?;
    let database = graphql_orm::db::Database::new(pool);
    let schema = schema(database.clone());

    let collection = Collection::insert(
        &database,
        CreateCollectionInput {
            name: "Owned".to_string(),
        },
    )
    .await?;
    let record = Record::insert(
        &database,
        CreateRecordInput {
            collection_id: collection.id,
            title: "Document".to_string(),
        },
    )
    .await?;
    let note = Note::insert(
        &database,
        CreateNoteInput {
            record_id: record.id,
            body: "Hello".to_string(),
        },
    )
    .await?;

    let mut stream = Box::pin(
        schema.execute_stream(
            Request::new(
                "subscription {
                    recordChanged {
                        action
                        changeKind
                        sourceEntity
                        sourceId
                        path
                        record { id title }
                    }
                }",
            )
            .data(graphql_orm::graphql::auth::AuthSubject::new("test-user")),
        ),
    );
    wait_until_pending(&mut stream).await;

    let deleted = schema
        .execute(
            Request::new(format!(
                "mutation {{
                    deleteNote(id: \"{}\") {{
                        success
                    }}
                }}",
                graphql_uuid(note.id)
            ))
            .data(graphql_orm::graphql::auth::AuthSubject::new("test-user")),
        )
        .await;
    assert!(deleted.errors.is_empty(), "{:?}", deleted.errors);

    let json = next_json(&mut stream).await;
    let event = &json["recordChanged"];
    assert_eq!(event["action"], "DELETED");
    assert_eq!(event["changeKind"], "PROPAGATED");
    assert_eq!(event["record"]["id"], record.id.to_string());
    assert!(event["sourceEntity"].is_null());
    assert!(event["sourceId"].is_null());
    assert!(!json.to_string().contains(&note.id.to_string()));
    assert!(!json.to_string().contains("Hello"));
    assert!(
        timeout(Duration::from_millis(250), stream.next())
            .await
            .is_err()
    );

    Ok(())
}

#[tokio::test]
#[cfg_attr(
    feature = "postgres",
    ignore = "requires test-owned PostgreSQL container"
)]
async fn propagation_cycles_do_not_reemit_source_indefinitely()
-> Result<(), Box<dyn std::error::Error>> {
    let _guard = test_mutex().lock().await;
    let pool = setup_pool().await?;
    let database = graphql_orm::db::Database::new(pool.clone());
    let schema = schema(database.clone());

    insert_node(&pool, "node-a", "A", None).await?;
    insert_node(&pool, "node-b", "B", Some("node-a")).await?;
    let a = Node::get(&pool, &"node-a".to_string())
        .await?
        .expect("node a should exist");
    let b = Node::get(&pool, &"node-b".to_string())
        .await?
        .expect("node b should exist");
    set_node_parent(&pool, &a.id, &b.id).await?;

    let mut stream = Box::pin(
        schema.execute_stream(
            Request::new(
                "subscription {
                    nodeChanged {
                        action
                        changeKind
                        path
                        node { id name }
                    }
                }",
            )
            .data(graphql_orm::graphql::auth::AuthSubject::new("test-user")),
        ),
    );
    wait_until_pending(&mut stream).await;

    let deleted = schema
        .execute(
            Request::new(format!(
                "mutation {{
                    updateNode(id: \"{}\", input: {{ name: \"Updated\" }}) {{
                        success
                    }}
                }}",
                a.id
            ))
            .data(graphql_orm::graphql::auth::AuthSubject::new("test-user")),
        )
        .await;
    assert!(deleted.errors.is_empty(), "{:?}", deleted.errors);

    let direct = next_json(&mut stream).await;
    let propagated = next_json(&mut stream).await;
    assert_eq!(direct["nodeChanged"]["action"].as_str(), Some("UPDATED"));
    assert_eq!(direct["nodeChanged"]["changeKind"].as_str(), Some("DIRECT"));
    assert_eq!(
        direct["nodeChanged"]["node"]["id"].as_str(),
        Some(a.id.as_str())
    );
    assert_eq!(
        propagated["nodeChanged"]["changeKind"].as_str(),
        Some("PROPAGATED")
    );
    assert_eq!(
        propagated["nodeChanged"]["node"]["id"].as_str(),
        Some(b.id.as_str())
    );
    assert_eq!(
        propagated["nodeChanged"]["path"],
        serde_json::json!(["parentNode"])
    );
    assert!(
        timeout(Duration::from_millis(250), stream.next())
            .await
            .is_err(),
        "cycle propagation emitted an extra event after the direct and parent events"
    );

    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn propagation_stops_at_sixteen_authorized_hops() -> Result<(), Box<dyn std::error::Error>> {
    let _guard = test_mutex().lock().await;
    let pool = setup_pool().await?;
    for index in 0..40 {
        let id = format!("bounded-node-{index}");
        let parent = (index > 0).then(|| format!("bounded-node-{}", index - 1));
        insert_node(&pool, &id, "Bounded", parent.as_deref()).await?;
    }
    let database = graphql_orm::db::Database::new(pool);
    let schema = schema(database);
    let mut stream = Box::pin(
        schema.execute_stream(
            Request::new("subscription { nodeChanged { id path } }")
                .data(graphql_orm::graphql::auth::AuthSubject::new("test-user")),
        ),
    );
    wait_until_pending(&mut stream).await;
    let updated = schema.execute(Request::new(
        "mutation { updateNode(id: \"bounded-node-39\", input: {name: \"Updated\"}) { success } }"
    ).data(graphql_orm::graphql::auth::AuthSubject::new("test-user"))).await;
    assert!(updated.errors.is_empty(), "{:?}", updated.errors);
    for depth in 0..=16 {
        let event = next_json(&mut stream).await;
        assert_eq!(
            event["nodeChanged"]["path"].as_array().unwrap().len(),
            depth
        );
        assert_eq!(
            event["nodeChanged"]["id"],
            format!("bounded-node-{}", 39 - depth)
        );
    }
    assert!(
        timeout(Duration::from_millis(100), stream.next())
            .await
            .is_err(),
        "unbounded ancestor notification escaped"
    );
    Ok(())
}
