//! A post-image policy's transaction-bound reads are decided for the write's
//! own caller (#1050).
//!
//! - A generated GraphQL write's [`PostImageReader`] reads with the caller's
//!   request context and the write's surface. Entity, row and field policies
//!   see that caller, never an ambient repository actor.
//! - A repository write's reader keeps the repository surface and the
//!   transaction's own authority.
//! - Reads share the write's connection, so a one-connection pool never waits
//!   on itself.
#![cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]

use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::auth::PolicyAuthority;
use graphql_orm::graphql::orm::PostImageReader;
use graphql_orm::prelude::*;
use std::any::Any;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "scoped_items",
    plural = "ScopedItems",
    default_sort = "id ASC"
)]
struct ScopedItem {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[filterable(type = "string")]
    owner: String,
    #[graphql_orm(read_policy = "scoped.secret")]
    secret: String,
}

schema_roots! { query_custom_ops: [], entities: [ScopedItem] }

const TIMEOUT: Duration = Duration::from_secs(10);
/// Requests without a context act as this fixed host actor, as a host that
/// treats internal calls as a service principal would.
const REPOSITORY_ACTOR: &str = "repo";

fn actor(ctx: Option<&async_graphql::Context<'_>>) -> String {
    ctx.and_then(|ctx| ctx.data_opt::<String>().cloned())
        .unwrap_or_else(|| REPOSITORY_ACTOR.to_string())
}

/// Every read decision, with the caller each saw.
#[derive(Clone, Debug, Default)]
struct Decisions {
    entity: Vec<(Option<String>, EntityAccessSurface)>,
    rows: Vec<(String, EntityAccessSurface)>,
    fields: Vec<String>,
}

#[derive(Debug, Default)]
struct Seen {
    all: Decisions,
    /// The decisions made by the post-image reader's read alone.
    reader: Decisions,
    visible: Vec<String>,
}

#[derive(Clone, Default)]
struct Policies {
    /// Refuse every context-free read, as `AgqlCurrentAuthorityEntityPolicy`
    /// does for a call that carries no request.
    strict: bool,
    seen: Arc<Mutex<Seen>>,
}

impl EntityPolicy for Policies {
    fn can_access_entity<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessKind,
        _: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        unreachable!("the ORM asks can_access_entity_with_authority")
    }

    fn can_access_entity_with_authority<'a>(
        &'a self,
        authority: PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            if kind == EntityAccessKind::Read {
                self.seen.lock().unwrap().all.entity.push((
                    ctx.and_then(|ctx| ctx.data_opt::<String>().cloned()),
                    surface,
                ));
            }
            if self.strict
                && ctx.is_none()
                && authority.hook_request().is_none()
                && authority.system().is_none()
            {
                return Err(OrmPublicError::unauthenticated().into_graphql_error());
            }
            Ok(true)
        })
    }
}

impl RowPolicy for Policies {
    fn can_read_row<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let actor = actor(ctx);
            self.seen
                .lock()
                .unwrap()
                .all
                .rows
                .push((actor.clone(), surface));
            Ok(row.downcast_ref::<ScopedItem>().unwrap().owner == actor)
        })
    }

    fn can_write_row<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move { Ok(row.downcast_ref::<ScopedItem>().unwrap().owner == actor(ctx)) })
    }

    fn can_write_post_image<'a>(
        &'a self,
        _: PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
        mut reader: PostImageReader<'a, '_>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let written = row.downcast_ref::<ScopedItem>().unwrap();
            if written.owner != actor(ctx) {
                return Ok(false);
            }
            let before = self.seen.lock().unwrap().all.clone();
            let visible = reader.query::<ScopedItem>().fetch_all().await;
            let mut seen = self.seen.lock().unwrap();
            seen.reader = Decisions {
                entity: seen.all.entity[before.entity.len()..].to_vec(),
                rows: seen.all.rows[before.rows.len()..].to_vec(),
                fields: seen.all.fields[before.fields.len()..].to_vec(),
            };
            let ids = visible
                .map_err(graphql_orm::graphql::errors::graphql_error_from_sqlx)?
                .iter()
                .map(|item| item.id.clone())
                .collect::<Vec<_>>();
            let found = ids.contains(&written.id);
            seen.visible = ids;
            Ok(found)
        })
    }
}

impl FieldPolicy for Policies {
    fn can_read_field<'a>(
        &'a self,
        ctx: &'a async_graphql::Context<'_>,
        _: &'a Database,
        _: &'static str,
        field: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let actor = actor(Some(ctx));
            if field == "secret" {
                self.seen.lock().unwrap().all.fields.push(actor.clone());
            }
            // Only the field's own GraphQL decision tells callers apart.
            Ok(field != "secret" || actor != "mallory")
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

    fn can_read_repository_field<'a>(
        &'a self,
        _: Option<graphql_orm::graphql::auth::AccessContext<'a>>,
        _: &'a Database,
        _: &'static str,
        field: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            if field == "secret" {
                self.seen
                    .lock()
                    .unwrap()
                    .all
                    .fields
                    .push(REPOSITORY_ACTOR.to_string());
            }
            Ok(true)
        })
    }

    fn can_write_repository_field<'a>(
        &'a self,
        _: Option<graphql_orm::graphql::auth::AccessContext<'a>>,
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

/// A one-connection pool: a reader that left the write's connection would
/// wait on that write for ever.
async fn database(policies: &Policies) -> Database {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    for sql in [
        "CREATE TABLE scoped_items (id TEXT PRIMARY KEY, owner TEXT NOT NULL, secret TEXT NOT NULL)",
        "INSERT INTO scoped_items (id, owner, secret) VALUES ('r1', 'repo', 's'), ('b1', 'bob', 's')",
    ] {
        sqlx::query(sql).execute(&pool).await.unwrap();
    }
    let mut db = Database::new(pool);
    db.set_entity_policy(policies.clone());
    db.set_row_policy(policies.clone());
    db.set_field_policy(policies.clone());
    db
}

fn schema(db: &Database, caller: &str) -> AppSchema {
    schema_builder(db.clone())
        .data(caller.to_string())
        .data(AuthSubject::new(caller))
        .finish()
}

async fn create(db: &Database, caller: &str, id: &str) -> async_graphql::Response {
    tokio::time::timeout(
        TIMEOUT,
        schema(db, caller).execute(format!(
            r#"mutation {{ createScopedItem(input: {{ id: "{id}", owner: "{caller}", secret: "x" }}) {{ success }} }}"#
        )),
    )
    .await
    .expect("a post-image read must not wait on its own write")
}

async fn stored(db: &Database) -> Vec<String> {
    sqlx::query_scalar("SELECT id FROM scoped_items ORDER BY id")
        .fetch_all(db.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn graphql_post_image_reads_see_only_the_callers_rows() {
    let policies = Policies::default();
    let db = database(&policies).await;

    let response = create(&db, "alice", "a1").await;
    assert!(response.errors.is_empty(), "{response:?}");

    {
        let seen = policies.seen.lock().unwrap();
        // The reader sees the caller's own uncommitted row, and neither the
        // repository actor's row nor another caller's.
        assert_eq!(seen.visible, ["a1"]);
        let alice = || ("alice".to_string(), EntityAccessSurface::GraphqlMutation);
        assert_eq!(
            seen.reader.entity,
            [(Some(alice().0), EntityAccessSurface::GraphqlMutation)]
        );
        assert_eq!(seen.reader.rows, [alice(), alice(), alice()]);
        // Field decisions use the GraphQL field policy with the caller.
        assert_eq!(seen.reader.fields, ["alice"]);
    }
    assert_eq!(stored(&db).await, ["a1", "b1", "r1"]);
}

#[tokio::test]
async fn graphql_post_image_reads_satisfy_a_strict_caller_policy() {
    let policies = Policies {
        strict: true,
        ..Policies::default()
    };
    let db = database(&policies).await;

    let response = create(&db, "bob", "b2").await;
    assert!(response.errors.is_empty(), "{response:?}");
    assert_eq!(policies.seen.lock().unwrap().visible, ["b1", "b2"]);
    assert_eq!(stored(&db).await, ["b1", "b2", "r1"]);
}

#[tokio::test]
async fn graphql_post_image_field_denial_refuses_the_write() {
    let policies = Policies::default();
    let db = database(&policies).await;

    let response = create(&db, "mallory", "m1").await;
    assert_eq!(response.errors.len(), 1, "{response:?}");
    assert_eq!(policies.seen.lock().unwrap().reader.fields, ["mallory"]);
    // The refused post-image rolls the write back.
    assert_eq!(stored(&db).await, ["b1", "r1"]);
}

#[tokio::test]
async fn repository_post_image_reads_keep_the_repository_scope() {
    let policies = Policies::default();
    let db = database(&policies).await;

    tokio::time::timeout(
        TIMEOUT,
        ScopedItem::insert(
            &db,
            CreateScopedItemInput {
                id: "r2".into(),
                owner: REPOSITORY_ACTOR.into(),
                secret: "x".into(),
            },
        ),
    )
    .await
    .expect("a post-image read must not wait on its own write")
    .unwrap();

    let seen = policies.seen.lock().unwrap();
    assert_eq!(seen.visible, ["r1", "r2"]);
    let repository = || {
        (
            REPOSITORY_ACTOR.to_string(),
            EntityAccessSurface::Repository,
        )
    };
    assert_eq!(
        seen.reader.entity,
        [(None, EntityAccessSurface::Repository)]
    );
    assert_eq!(seen.reader.rows, [repository(), repository(), repository()]);
    assert_eq!(seen.reader.fields, [REPOSITORY_ACTOR, REPOSITORY_ACTOR]);
}

#[tokio::test]
async fn repository_post_image_reads_keep_the_transactions_authority() {
    let policies = Policies {
        strict: true,
        ..Policies::default()
    };
    let db = database(&policies).await;
    // A strict policy refuses a context-free write without an authority.
    let error = ScopedItem::insert(
        &db,
        CreateScopedItemInput {
            id: "r2".into(),
            owner: REPOSITORY_ACTOR.into(),
            secret: "x".into(),
        },
    )
    .await
    .expect_err("a context-free write is refused by a strict entity policy");
    assert_eq!(OrmPublicError::from(error).code.as_str(), "UNAUTHENTICATED");

    // Under a named system access the write and its reader both carry it.
    let worker = db
        .clone()
        .with_system_access(graphql_orm::graphql::auth::SystemAccess::new("worker"));
    ScopedItem::insert(
        &worker,
        CreateScopedItemInput {
            id: "r2".into(),
            owner: REPOSITORY_ACTOR.into(),
            secret: "x".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(policies.seen.lock().unwrap().visible, ["r1", "r2"]);
    assert_eq!(stored(&db).await, ["b1", "r1", "r2"]);
}
