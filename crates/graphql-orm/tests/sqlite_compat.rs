// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(feature = "sqlite")]

use async_graphql::{Schema, SimpleObject};
use graphql_orm::prelude::*;
use sqlx::Row;

/// The query counter is process-global, so every test that issues counted queries
/// holds this for its whole body.
static QUERY_COUNT_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(
    GraphQLEntity,
    GraphQLRelations,
    GraphQLOperations,
    SimpleObject,
    serde::Serialize,
    serde::Deserialize,
    Clone,
    Debug,
    PartialEq,
)]
#[graphql_entity(table = "users", plural = "Users", default_sort = "name ASC")]
#[graphql(complex)]
pub struct User {
    #[primary_key]
    pub id: String,

    #[filterable(type = "string")]
    #[sortable]
    pub name: String,

    #[filterable(type = "boolean")]
    pub active: bool,

    #[filterable(type = "number")]
    #[sortable]
    pub created_at: i64,

    #[sortable]
    pub updated_at: i64,

    #[graphql(skip)]
    #[relation(target = "Post", from = "id", to = "author_id", multiple)]
    pub posts: Vec<Post>,
}

#[derive(
    GraphQLEntity,
    GraphQLRelations,
    GraphQLOperations,
    SimpleObject,
    serde::Serialize,
    serde::Deserialize,
    Clone,
    Debug,
    PartialEq,
)]
#[graphql_entity(table = "posts", plural = "Posts", default_sort = "title ASC")]
#[graphql(complex)]
pub struct Post {
    #[primary_key]
    pub id: String,

    #[filterable(type = "string")]
    pub author_id: String,

    #[filterable(type = "string")]
    #[sortable]
    pub title: String,

    #[filterable(type = "boolean")]
    pub published: bool,

    #[sortable]
    pub created_at: i64,

    #[sortable]
    pub updated_at: i64,

    #[graphql(skip)]
    #[relation(target = "User", from = "author_id", to = "id")]
    pub author: Option<User>,
}

impl graphql_orm::graphql::loaders::BatchLoadEntity for User {
    fn batch_column() -> &'static str {
        "id"
    }

    fn batch_key_from_row(row: &graphql_orm::DbRow) -> Result<String, sqlx::Error> {
        row.try_get("id")
    }
}

impl graphql_orm::graphql::loaders::BatchLoadEntity for Post {
    fn batch_column() -> &'static str {
        "author_id"
    }

    fn batch_key_from_row(row: &graphql_orm::DbRow) -> Result<String, sqlx::Error> {
        row.try_get("author_id")
    }
}

schema_roots! {
    query_custom_ops: [],
    entities: [User, Post],
}

/// The same entities for a database whose maximum page limit is 2.
mod capped {
    use super::*;
    schema_roots! {
        max_page_limit: 2,
        query_custom_ops: [],
        entities: [User, Post],
    }
}

type TestSchema = Schema<QueryRoot, MutationRoot, SubscriptionRoot>;

async fn setup_pool() -> Result<sqlx::SqlitePool, Box<dyn std::error::Error>> {
    let pool = sqlx::SqlitePool::connect("sqlite::memory:").await?;
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&pool)
        .await?;

    sqlx::query(
        "CREATE TABLE users (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            active INTEGER NOT NULL,
            created_at INTEGER NOT NULL DEFAULT (unixepoch()),
            updated_at INTEGER NOT NULL DEFAULT (unixepoch())
        )",
    )
    .execute(&pool)
    .await?;

    sqlx::query(
        "CREATE TABLE posts (
            id TEXT PRIMARY KEY,
            author_id TEXT NOT NULL,
            title TEXT NOT NULL,
            published INTEGER NOT NULL,
            created_at INTEGER NOT NULL DEFAULT (unixepoch()),
            updated_at INTEGER NOT NULL DEFAULT (unixepoch()),
            FOREIGN KEY (author_id) REFERENCES users(id)
        )",
    )
    .execute(&pool)
    .await?;

    Ok(pool)
}

#[tokio::test]
async fn current_macros_work_against_graphql_orm_runtime() -> Result<(), Box<dyn std::error::Error>>
{
    let _guard = QUERY_COUNT_LOCK.lock().await;
    let pool = sqlx::SqlitePool::connect("sqlite::memory:").await?;
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&pool)
        .await?;

    sqlx::query(
        "CREATE TABLE users (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            active INTEGER NOT NULL,
            created_at INTEGER NOT NULL DEFAULT (unixepoch()),
            updated_at INTEGER NOT NULL DEFAULT (unixepoch())
        )",
    )
    .execute(&pool)
    .await?;

    sqlx::query(
        "CREATE TABLE posts (
            id TEXT PRIMARY KEY,
            author_id TEXT NOT NULL,
            title TEXT NOT NULL,
            published INTEGER NOT NULL,
            created_at INTEGER NOT NULL DEFAULT (unixepoch()),
            updated_at INTEGER NOT NULL DEFAULT (unixepoch()),
            FOREIGN KEY (author_id) REFERENCES users(id)
        )",
    )
    .execute(&pool)
    .await?;

    let database = graphql_orm::db::Database::new(pool.clone());
    let schema: TestSchema = schema_builder(database)
        .data(graphql_orm::graphql::auth::AuthSubject::new("test-user"))
        .finish();

    let create_user = schema
        .execute(
            "mutation {
                createUser(input: { name: \"Alice\", active: true }) {
                    success
                    user { id name }
                }
            }",
        )
        .await;
    assert!(create_user.errors.is_empty(), "{:?}", create_user.errors);
    let user_json = create_user.data.into_json()?;
    let user_id = user_json["createUser"]["user"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let create_post = schema
        .execute(format!(
            "mutation {{
                createPost(input: {{ authorId: \"{user_id}\", title: \"Hello\", published: true }}) {{
                    success
                    post {{ id title }}
                }}
            }}"
        ))
        .await;
    assert!(create_post.errors.is_empty(), "{:?}", create_post.errors);

    let nested = schema
        .execute(
            "query {
                users {
                    edges {
                        node {
                            name
                            posts {
                                edges { node { title } }
                            }
                        }
                    }
                }
            }",
        )
        .await;
    assert!(nested.errors.is_empty(), "{:?}", nested.errors);
    let nested_json = nested.data.into_json()?;
    assert_eq!(
        nested_json["users"]["edges"][0]["node"]["name"].as_str(),
        Some("Alice")
    );
    assert_eq!(
        nested_json["users"]["edges"][0]["node"]["posts"]["edges"][0]["node"]["title"].as_str(),
        Some("Hello")
    );

    let metadata = <User as graphql_orm::graphql::orm::Entity>::metadata();
    assert_eq!(metadata.entity_name, "User");
    assert_eq!(metadata.table_name, "users");
    assert_eq!(metadata.primary_key, "id");
    assert_eq!(metadata.fields.len(), 5);
    assert_eq!(metadata.relations.len(), 1);
    assert_eq!(metadata.relations[0].field_name, "posts");
    assert_eq!(metadata.relations[0].source_column, "id");
    assert_eq!(metadata.relations[0].target_column, "author_id");
    let schema_model = graphql_orm::graphql::orm::SchemaModel::from_entities(&[metadata]);
    assert_eq!(schema_model.tables.len(), 1);
    assert_eq!(schema_model.tables[0].table_name, "users");
    assert_eq!(schema_model.tables[0].foreign_keys.len(), 0);
    let introspected = graphql_orm::graphql::orm::introspect_schema(&pool).await?;
    assert_eq!(introspected.tables.len(), 2);
    let users_table = introspected
        .tables
        .iter()
        .find(|table| table.table_name == "users")
        .expect("users table should be introspected");
    assert_eq!(users_table.primary_key, "id");
    assert!(
        users_table
            .columns
            .iter()
            .any(|column| column.name == "name")
    );
    let posts_table = introspected
        .tables
        .iter()
        .find(|table| table.table_name == "posts")
        .expect("posts table should be introspected");
    assert!(
        posts_table
            .columns
            .iter()
            .any(|column| column.name == "author_id")
    );
    assert!(posts_table.foreign_keys.iter().any(|foreign_key| {
        foreign_key.source_columns().eq(["author_id"].into_iter())
            && foreign_key.target_table == "users"
            && foreign_key.target_columns().eq(["id"].into_iter())
    }));
    assert!(matches!(
        graphql_orm::graphql::orm::current_backend(),
        graphql_orm::graphql::orm::DatabaseBackend::Sqlite
    ));

    Ok(())
}

#[tokio::test]
async fn page_limit_cap_applies_to_top_level_and_nested_relation_lists()
-> Result<(), Box<dyn std::error::Error>> {
    let _guard = QUERY_COUNT_LOCK.lock().await;
    let pool = setup_pool().await?;
    let database = graphql_orm::db::Database::builder(pool)
        .max_page_limit(Some(2))
        .build();
    let schema = capped::schema_builder(database)
        .data(graphql_orm::graphql::auth::AuthSubject::new("test-user"))
        .finish();

    let mut user_ids = Vec::new();
    for name in ["Alice", "Bob", "Cara"] {
        let response = schema
            .execute(format!(
                "mutation {{
                    createUser(input: {{ name: \"{name}\", active: true }}) {{
                        user {{ id }}
                    }}
                }}"
            ))
            .await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        let data = response.data.into_json()?;
        user_ids.push(
            data["createUser"]["user"]["id"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }

    for title in ["A1", "A2", "A3"] {
        let response = schema
            .execute(format!(
                "mutation {{
                    createPost(input: {{ authorId: \"{}\", title: \"{title}\", published: true }}) {{
                        success
                    }}
                }}",
                user_ids[0]
            ))
            .await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
    }
    let response = schema
        .execute(format!(
            "mutation {{
                createPost(input: {{ authorId: \"{}\", title: \"B1\", published: true }}) {{
                    success
                }}
            }}",
            user_ids[1]
        ))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);

    let response = schema
        .execute(
            "query {
                users(orderBy: [{ name: ASC }], page: { limit: 10 }) {
                    edges {
                        node {
                            name
                            posts(orderBy: { title: ASC }, page: { limit: 10 }) {
                                edges { node { title } }
                                pageInfo { totalCount hasNextPage }
                            }
                        }
                    }
                    pageInfo { totalCount hasNextPage }
                }
            }",
        )
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = response.data.into_json()?;
    let users = data["users"]["edges"].as_array().unwrap();
    assert_eq!(users.len(), 2, "top-level list should be capped");
    assert_eq!(data["users"]["pageInfo"]["totalCount"].as_i64(), Some(3));
    assert_eq!(
        data["users"]["pageInfo"]["hasNextPage"].as_bool(),
        Some(true)
    );
    assert_eq!(users[0]["node"]["name"].as_str(), Some("Alice"));

    let alice_posts = users[0]["node"]["posts"]["edges"].as_array().unwrap();
    assert_eq!(
        alice_posts.len(),
        2,
        "nested relation list should be capped"
    );
    assert_eq!(
        users[0]["node"]["posts"]["pageInfo"]["totalCount"].as_i64(),
        Some(3)
    );
    assert_eq!(
        users[0]["node"]["posts"]["pageInfo"]["hasNextPage"].as_bool(),
        Some(true)
    );

    Ok(())
}

#[tokio::test]
async fn nested_relations_batch_with_and_without_args() -> Result<(), Box<dyn std::error::Error>> {
    let _guard = QUERY_COUNT_LOCK.lock().await;
    let pool = sqlx::SqlitePool::connect("sqlite::memory:").await?;
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&pool)
        .await?;

    sqlx::query(
        "CREATE TABLE users (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            active INTEGER NOT NULL,
            created_at INTEGER NOT NULL DEFAULT (unixepoch()),
            updated_at INTEGER NOT NULL DEFAULT (unixepoch())
        )",
    )
    .execute(&pool)
    .await?;

    sqlx::query(
        "CREATE TABLE posts (
            id TEXT PRIMARY KEY,
            author_id TEXT NOT NULL,
            title TEXT NOT NULL,
            published INTEGER NOT NULL,
            created_at INTEGER NOT NULL DEFAULT (unixepoch()),
            updated_at INTEGER NOT NULL DEFAULT (unixepoch()),
            FOREIGN KEY (author_id) REFERENCES users(id)
        )",
    )
    .execute(&pool)
    .await?;

    let database = graphql_orm::db::Database::new(pool.clone());
    let schema: TestSchema = schema_builder(database)
        .data(graphql_orm::graphql::auth::AuthSubject::new("test-user"))
        .finish();

    let mut user_ids = Vec::new();
    for name in ["Alice", "Bob", "Cara", "Dana"] {
        let response = schema
            .execute(format!(
                "mutation {{
                    createUser(input: {{ name: \"{name}\", active: true }}) {{
                        user {{ id }}
                    }}
                }}"
            ))
            .await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        let data = response.data.into_json()?;
        user_ids.push(
            data["createUser"]["user"]["id"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }

    for (author_id, title, published) in [
        (user_ids[0].clone(), "A1", true),
        (user_ids[0].clone(), "A3", true),
        (user_ids[0].clone(), "A2", true),
        (user_ids[1].clone(), "B1", false),
        (user_ids[1].clone(), "B2", true),
        (user_ids[2].clone(), "C1", true),
        (user_ids[3].clone(), "D1", true),
    ] {
        let response = schema
            .execute(format!(
                "mutation {{
                    createPost(input: {{ authorId: \"{author_id}\", title: \"{title}\", published: {} }}) {{
                        success
                    }}
                }}",
                if published { "true" } else { "false" }
            ))
            .await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
    }

    graphql_orm::graphql::orm::reset_query_count();

    let no_args = schema
        .execute(
            "query {
                users(orderBy: [{ name: ASC }]) {
                    edges {
                        node {
                            name
                            posts {
                                edges { node { title } }
                            }
                        }
                    }
                }
            }",
        )
        .await;
    assert!(no_args.errors.is_empty(), "{:?}", no_args.errors);
    let no_args_json = no_args.data.into_json()?;
    let edges = no_args_json["users"]["edges"].as_array().unwrap();
    assert_eq!(edges.len(), 4);
    assert!(
        graphql_orm::graphql::orm::query_count() < edges.len() + 2,
        "expected no-args relation loading to stay below N+1; got {} for {} parent rows",
        graphql_orm::graphql::orm::query_count(),
        edges.len()
    );

    graphql_orm::graphql::orm::reset_query_count();

    let arg_query = schema
        .execute(
            "query {
                users(orderBy: [{ name: ASC }]) {
                    edges {
                        node {
                            name
                            posts(
                                where: { published: { eq: true } }
                                orderBy: { title: DESC }
                                page: { limit: 1, offset: 0 }
                            ) {
                                edges { node { title } }
                                pageInfo { totalCount hasNextPage }
                            }
                        }
                    }
                }
            }",
        )
        .await;
    assert!(arg_query.errors.is_empty(), "{:?}", arg_query.errors);
    let arg_json = arg_query.data.into_json()?;
    let arg_edges = arg_json["users"]["edges"].as_array().unwrap();
    assert_eq!(arg_edges.len(), 4);
    assert_eq!(
        arg_edges[0]["node"]["posts"]["edges"][0]["node"]["title"].as_str(),
        Some("A3")
    );
    assert_eq!(
        arg_edges[0]["node"]["posts"]["pageInfo"]["totalCount"].as_i64(),
        Some(3)
    );
    assert_eq!(
        arg_edges[1]["node"]["posts"]["pageInfo"]["totalCount"].as_i64(),
        Some(1)
    );
    assert_eq!(
        arg_edges[2]["node"]["posts"]["pageInfo"]["totalCount"].as_i64(),
        Some(1)
    );
    assert_eq!(
        arg_edges[3]["node"]["posts"]["pageInfo"]["totalCount"].as_i64(),
        Some(1)
    );
    assert!(
        graphql_orm::graphql::orm::query_count() < arg_edges.len() + 2,
        "expected arg-aware relation loading to stay below N+1; got {} for {} parent rows",
        graphql_orm::graphql::orm::query_count(),
        arg_edges.len()
    );

    Ok(())
}
