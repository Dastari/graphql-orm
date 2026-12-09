// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
//! Generated `<Entity>Changed(Keys: [...])` observes a bounded set of complete keys.
//!
//! SQLite runs every scenario as its own test. PostgreSQL and SQL Server run
//! all scenarios in one ignored test against a single test-owned container,
//! resetting the tables between scenarios:
//!
//! ```sh
//! cargo test -p graphql-orm --no-default-features --features postgres --test keyed_changed_subscriptions -- --ignored
//! cargo test -p graphql-orm --no-default-features --features mssql --test keyed_changed_subscriptions -- --ignored
//! ```

use graphql_orm::async_graphql::{Request, Response};
use graphql_orm::futures::{FutureExt, Stream, StreamExt, future::poll_fn};
use graphql_orm::prelude::*;
use std::task::Poll;
use tokio::time::{Duration, timeout};

#[path = "support/graphql_case.rs"]
mod graphql_case;
use graphql_case::{argument_name, field_name, resolver_name};

#[cfg(feature = "_mssql")]
#[path = "support/owned_mssql.rs"]
mod owned_mssql;
#[cfg(feature = "postgres")]
#[allow(dead_code)]
#[path = "support/owned_postgres.rs"]
mod owned_postgres;

#[path = "support/subscription_time.rs"]
mod subscription_time;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(backend = "sqlite", table = "keyed_parents", plural = "KeyedParents")
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(backend = "postgres", table = "keyed_parents", plural = "KeyedParents")
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "keyed_parents",
        plural = "KeyedParents"
    )
)]
struct KeyedParent {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    owner: String,
    label: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(backend = "sqlite", table = "keyed_children", plural = "KeyedChildren")
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "keyed_children",
        plural = "KeyedChildren"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "keyed_children",
        plural = "KeyedChildren"
    )
)]
struct KeyedChild {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    #[filterable(type = "string")]
    #[subscription_filterable]
    parent_id: String,
    body: String,
    ticket_id: Option<String>,
    #[graphql(skip)]
    #[relation(
        target = "KeyedParent",
        from = "parent_id",
        to = "id",
        propagate_change = "up"
    )]
    parent: Option<KeyedParent>,
    #[graphql(skip)]
    #[relation(
        target = "KeyedTicket",
        from = "ticket_id",
        to = "id",
        propagate_change = "up"
    )]
    ticket: Option<KeyedTicket>,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "keyed_slots",
        plural = "KeyedSlots",
        repository_mutations = true
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "keyed_slots",
        plural = "KeyedSlots",
        repository_mutations = true
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "keyed_slots",
        plural = "KeyedSlots",
        repository_mutations = true
    )
)]
struct KeyedSlot {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    site: String,
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    name: String,
    owner: String,
    label: String,
}

/// Opted in to key-only delete signals (#666) and a started frame.
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "keyed_tickets",
        plural = "KeyedTickets",
        key_only_deletes,
        changed_started = true,
        changed_replay = true
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "keyed_tickets",
        plural = "KeyedTickets",
        key_only_deletes,
        changed_started = true,
        changed_replay = true
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "keyed_tickets",
        plural = "KeyedTickets",
        key_only_deletes,
        changed_started = true,
        changed_replay = true
    )
)]
struct KeyedTicket {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    id: String,
    owner: String,
    #[filterable(type = "string")]
    #[subscription_filterable]
    label: String,
}

#[cfg(feature = "sqlite")]
schema_roots! { backend: "sqlite", query_custom_ops: [], client_metadata: true, entities: [KeyedParent, KeyedChild, KeyedSlot, KeyedTicket], }
#[cfg(feature = "postgres")]
schema_roots! { backend: "postgres", query_custom_ops: [], client_metadata: true, entities: [KeyedParent, KeyedChild, KeyedSlot, KeyedTicket], }
// SQL Server generates no GraphQL mutations for composite keys; the test writes
// slots through the repository on every backend.
#[cfg(feature = "_mssql")]
schema_roots! {
    backend: "mssql",
    schema_policy: "external_writable",
    query_custom_ops: [],
    client_metadata: true,
    entities: [KeyedParent, KeyedChild, KeyedSlot, KeyedTicket],
    generated_mutations: "denylist",
    generated_mutation_denylist: [KeyedSlot],
}

struct AllowEntityPolicy;

impl EntityPolicy for AllowEntityPolicy {
    fn can_access_entity<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessKind,
        _: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

/// Parents and slots are readable only by their owner; children by anyone.
struct OwnerRowPolicy;

impl RowPolicy for OwnerRowPolicy {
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
            let subject = ctx
                .and_then(|ctx| ctx.auth_subject_opt())
                .map(|s| s.id.clone());
            let owner = row
                .downcast_ref::<KeyedParent>()
                .map(|row| row.owner.clone())
                .or_else(|| row.downcast_ref::<KeyedSlot>().map(|row| row.owner.clone()))
                .or_else(|| {
                    row.downcast_ref::<KeyedTicket>()
                        .map(|row| row.owner.clone())
                });
            Ok(match owner {
                Some(owner) => subject.as_deref() == Some(owner.as_str()),
                None => true,
            })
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

#[cfg(not(feature = "sqlite"))]
const TABLES: [&str; 4] = [
    "keyed_children",
    "keyed_parents",
    "keyed_slots",
    "keyed_tickets",
];

struct Fixture {
    db: Database,
    #[cfg(feature = "_mssql")]
    owner: owned_mssql::OwnedSqlServer,
}

impl Fixture {
    fn finish(self) -> TestResult {
        #[cfg(feature = "_mssql")]
        {
            let Self { db, mut owner } = self;
            drop(db);
            owner.cleanup()?;
        }
        Ok(())
    }
}

async fn fixture() -> Result<Fixture, Box<dyn std::error::Error>> {
    #[cfg(feature = "sqlite")]
    let mut db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:").await?;
    // The pool keeps the owned container alive; it is removed when the last clone drops.
    #[cfg(feature = "postgres")]
    let mut db = Database::new(owned_postgres::OwnedPostgres::pool("keyed-changed", 4).await?);
    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    {
        let plan = db
            .schema()
            .plan_migration_to_entities(
                "keyed-changed-init",
                "keyed changed subscriptions test",
                &[
                    KeyedParent::metadata(),
                    KeyedChild::metadata(),
                    KeyedSlot::metadata(),
                    KeyedTicket::metadata(),
                ],
            )
            .await?;
        db.schema()
            .apply_migration(&plan, ApplyOptions::default())
            .await?;
    }
    #[cfg(feature = "_mssql")]
    let (mut db, owner) = {
        let owner = owned_mssql::OwnedSqlServer::start().await?;
        owned_mssql::execute_batch(
            &owner.connection_string,
            "CREATE TABLE keyed_parents (id NVARCHAR(64) NOT NULL PRIMARY KEY, \
             owner NVARCHAR(64) NOT NULL, label NVARCHAR(64) NOT NULL); \
             CREATE TABLE keyed_children (id NVARCHAR(64) NOT NULL PRIMARY KEY, \
             parent_id NVARCHAR(64) NOT NULL, body NVARCHAR(64) NOT NULL, ticket_id NVARCHAR(64) NULL); \
             CREATE TABLE keyed_slots (site NVARCHAR(64) NOT NULL, name NVARCHAR(64) NOT NULL, \
             owner NVARCHAR(64) NOT NULL, label NVARCHAR(64) NOT NULL, PRIMARY KEY (site, name)); \
             CREATE TABLE keyed_tickets (id NVARCHAR(64) NOT NULL PRIMARY KEY, \
             owner NVARCHAR(64) NOT NULL, label NVARCHAR(64) NOT NULL);",
        )
        .await?;
        let pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(
            &owner.connection_string,
        )
        .await?;
        let db = Database::builder(pool)
            .schema_policy(SchemaPolicy::ExternalWritable)
            .build();
        (db, owner)
    };
    db.set_entity_policy(AllowEntityPolicy);
    db.set_row_policy(OwnerRowPolicy);
    Ok(Fixture {
        db,
        #[cfg(feature = "_mssql")]
        owner,
    })
}

#[cfg(not(feature = "sqlite"))]
async fn reset(db: &Database) -> graphql_orm::Result<()> {
    for table in TABLES {
        <DefaultBackend as WriteBackend>::execute_with_binds(
            db.pool(),
            &format!("DELETE FROM {table}"),
            &[],
        )
        .await?;
    }
    Ok(())
}

async fn parent(db: &Database, id: &str, owner: &str) -> graphql_orm::Result<()> {
    KeyedParent::insert(
        db,
        CreateKeyedParentInput {
            id: id.to_string(),
            owner: owner.to_string(),
            label: "created".to_string(),
        },
    )
    .await?;
    Ok(())
}

async fn touch(db: &Database, id: &str, label: &str) -> graphql_orm::Result<()> {
    KeyedParent::update_by_id(
        db,
        &id.to_string(),
        UpdateKeyedParentInput {
            label: Some(label.to_string()),
            ..Default::default()
        },
    )
    .await?
    .expect("parent exists");
    Ok(())
}

fn parent_subscription(arguments: &str) -> String {
    let changed = resolver_name("keyedParentChanged");
    let id = field_name("id");
    let change_kind = field_name("changeKind");
    let entity = field_name("keyedParent");
    let label = field_name("label");
    format!(
        "subscription {{ {changed}{arguments} {{ {id} {change_kind} {entity} {{ {label} }} }} }}"
    )
}

fn keys_argument(keys: &[&str]) -> String {
    let keys_arg = argument_name("keys");
    let list = keys
        .iter()
        .map(|key| format!("\"{key}\""))
        .collect::<Vec<_>>()
        .join(", ");
    format!("({keys_arg}: [{list}])")
}

type Events = std::pin::Pin<Box<dyn Stream<Item = Response> + Send>>;

/// Open a subscription as `actor`. Admission errors are the first item.
fn open(db: &Database, query: String, actor: &str) -> Events {
    Box::pin(
        schema_builder(db.clone())
            .finish()
            .execute_stream(Request::new(query).data(AuthSubject::new(actor))),
    )
}

/// Require the subscription to be admitted: no admission error is ready.
async fn admitted(stream: &mut Events) {
    poll_fn(|cx| match stream.poll_next_unpin(cx) {
        Poll::Pending => Poll::Ready(()),
        Poll::Ready(other) => panic!("subscription was not admitted: {other:?}"),
    })
    .await;
}

async fn refused(stream: &mut Events) -> Option<String> {
    let response = timeout(Duration::from_secs(3), stream.next())
        .await
        .expect("admission response")
        .expect("admission item");
    assert_eq!(response.errors.len(), 1, "{response:?}");
    response.errors[0]
        .extensions
        .as_ref()
        .and_then(|extensions| extensions.get("code"))
        .map(ToString::to_string)
}

async fn next_event(stream: &mut Events, changed: &str) -> serde_json::Value {
    let response = timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("an event within the timeout")
        .expect("stream open");
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    response.data.into_json().expect("json")[changed].clone()
}

fn parent_changed() -> &'static str {
    resolver_name("keyedParentChanged")
}

fn id_of(event: &serde_json::Value) -> String {
    event[field_name("id")]
        .as_str()
        .expect("event id")
        .to_string()
}

async fn keys_deliver_only_listed_keys(db: &Database) -> TestResult {
    for id in ["p1", "p2", "p3"] {
        parent(db, id, "alice").await?;
    }
    let mut stream = open(
        db,
        parent_subscription(&keys_argument(&["p1", "p3", "p1"])),
        "alice",
    );
    admitted(&mut stream).await;
    touch(db, "p2", "outside").await?;
    touch(db, "p1", "first").await?;
    touch(db, "p2", "outside").await?;
    touch(db, "p3", "second").await?;
    // Events arrive in write order, so an unlisted key would be seen first.
    // A duplicated key in the list is delivered once per write.
    let first = next_event(&mut stream, parent_changed()).await;
    assert_eq!(id_of(&first), "p1");
    let second = next_event(&mut stream, parent_changed()).await;
    assert_eq!(id_of(&second), "p3");
    Ok(())
}

async fn one_key_matches_like_key(db: &Database) -> TestResult {
    parent(db, "p1", "alice").await?;
    parent(db, "p2", "alice").await?;
    let mut stream = open(db, parent_subscription(&keys_argument(&["p1"])), "alice");
    admitted(&mut stream).await;
    touch(db, "p2", "outside").await?;
    touch(db, "p1", "inside").await?;
    let event = next_event(&mut stream, parent_changed()).await;
    assert_eq!(id_of(&event), "p1");
    assert_eq!(
        event[field_name("keyedParent")][field_name("label")],
        "inside"
    );
    Ok(())
}

async fn an_empty_list_matches_nothing(db: &Database) -> TestResult {
    parent(db, "p1", "alice").await?;
    let mut empty = open(db, parent_subscription(&keys_argument(&[])), "alice");
    admitted(&mut empty).await;
    let mut control = open(db, parent_subscription(""), "alice");
    admitted(&mut control).await;
    touch(db, "p1", "changed").await?;
    assert_eq!(
        id_of(&next_event(&mut control, parent_changed()).await),
        "p1"
    );
    assert!(
        timeout(Duration::from_millis(500), empty.next())
            .await
            .is_err(),
        "an empty Keys list delivered an event"
    );
    Ok(())
}

async fn the_maximum_is_accepted_and_one_more_is_refused(db: &Database) -> TestResult {
    assert_eq!(db.subscription_key_limit(), 500);
    parent(db, "p1", "alice").await?;
    let mut at_limit = (1..500).map(|n| format!("missing-{n}")).collect::<Vec<_>>();
    at_limit.push("p1".to_string());
    let at_limit = at_limit.iter().map(String::as_str).collect::<Vec<_>>();
    let mut stream = open(db, parent_subscription(&keys_argument(&at_limit)), "alice");
    admitted(&mut stream).await;
    touch(db, "p1", "at-limit").await?;
    assert_eq!(
        id_of(&next_event(&mut stream, parent_changed()).await),
        "p1"
    );

    let mut over = at_limit.clone();
    over.push("one-more");
    let mut refused_stream = open(db, parent_subscription(&keys_argument(&over)), "alice");
    assert_eq!(
        refused(&mut refused_stream).await.as_deref(),
        Some("\"INVALID_INPUT\"")
    );

    // The bound is configurable per database handle.
    let limited = db.clone().with_subscription_key_limit(2);
    let mut two = open(
        &limited,
        parent_subscription(&keys_argument(&["p1", "p2"])),
        "alice",
    );
    admitted(&mut two).await;
    let mut three = open(
        &limited,
        parent_subscription(&keys_argument(&["p1", "p2", "p3"])),
        "alice",
    );
    assert_eq!(
        refused(&mut three).await.as_deref(),
        Some("\"INVALID_INPUT\"")
    );
    Ok(())
}

async fn key_and_keys_together_are_refused(db: &Database) -> TestResult {
    let key_arg = argument_name("key");
    let keys_arg = argument_name("keys");
    let mut stream = open(
        db,
        parent_subscription(&format!(r#"({key_arg}: "p1", {keys_arg}: ["p1"])"#)),
        "alice",
    );
    assert_eq!(
        refused(&mut stream).await.as_deref(),
        Some("\"INVALID_INPUT\"")
    );
    Ok(())
}

async fn an_unreadable_key_is_indistinguishable_from_a_missing_one(db: &Database) -> TestResult {
    parent(db, "mine", "alice").await?;
    parent(db, "theirs", "bob").await?;
    // Admission reads no rows, so neither set reveals anything.
    let mut denied = open(
        db,
        parent_subscription(&keys_argument(&["theirs"])),
        "alice",
    );
    admitted(&mut denied).await;
    let mut missing = open(
        db,
        parent_subscription(&keys_argument(&["missing"])),
        "alice",
    );
    admitted(&mut missing).await;
    let mut mixed = open(
        db,
        parent_subscription(&keys_argument(&["theirs", "mine"])),
        "alice",
    );
    admitted(&mut mixed).await;
    touch(db, "theirs", "private").await?;
    touch(db, "mine", "public").await?;
    let event = next_event(&mut mixed, parent_changed()).await;
    assert_eq!(id_of(&event), "mine");
    assert!(!event.to_string().contains("private"));
    for stream in [&mut denied, &mut missing] {
        assert!(
            timeout(Duration::from_millis(300), stream.next())
                .await
                .is_err(),
            "an unreadable or missing key delivered an event"
        );
    }
    Ok(())
}

async fn propagated_parent_events_match_the_parents_key(db: &Database) -> TestResult {
    parent(db, "p1", "alice").await?;
    parent(db, "p2", "alice").await?;
    let mut stream = open(db, parent_subscription(&keys_argument(&["p1"])), "alice");
    admitted(&mut stream).await;
    for (id, parent_id) in [("c2", "p2"), ("c1", "p1")] {
        KeyedChild::insert(
            db,
            CreateKeyedChildInput {
                id: id.to_string(),
                parent_id: parent_id.to_string(),
                body: "child".to_string(),
                ticket_id: None,
            },
        )
        .await?;
    }
    let event = next_event(&mut stream, parent_changed()).await;
    assert_eq!(id_of(&event), "p1");
    assert_eq!(event[field_name("changeKind")], "PROPAGATED");
    Ok(())
}

async fn scalar_where_selects_the_requested_parent(db: &Database) -> TestResult {
    parent(db, "a", "alice").await?;
    parent(db, "b", "alice").await?;
    let changed = resolver_name("keyedChildChanged");
    let where_arg = argument_name("where");
    let parent_field = field_name("parentId");
    let eq = field_name("eq");
    let inclusion = field_name("in");
    let id = field_name("id");
    let mut by_eq = open(
        db,
        format!(
            r#"subscription {{ {changed}({where_arg}: {{ {parent_field}: {{ {eq}: "a" }} }}) {{ {id} }} }}"#
        ),
        "alice",
    );
    let mut by_in = open(
        db,
        format!(
            r#"subscription {{ {changed}({where_arg}: {{ {parent_field}: {{ {inclusion}: ["a", "also-a"] }} }}) {{ {id} }} }}"#
        ),
        "alice",
    );
    let mut by_empty_in = open(
        db,
        format!(
            r#"subscription {{ {changed}({where_arg}: {{ {parent_field}: {{ {inclusion}: [] }} }}) {{ {id} }} }}"#
        ),
        "alice",
    );
    for stream in [&mut by_eq, &mut by_in, &mut by_empty_in] {
        admitted(stream).await;
    }
    for (id, parent_id) in [("child-b", "b"), ("child-a", "a")] {
        KeyedChild::insert(
            db,
            CreateKeyedChildInput {
                id: id.to_string(),
                parent_id: parent_id.to_string(),
                body: "child".to_owned(),
                ticket_id: None,
            },
        )
        .await?;
    }
    for stream in [&mut by_eq, &mut by_in] {
        assert_eq!(id_of(&next_event(stream, changed).await), "child-a");
    }
    quiet(&mut by_empty_in, "empty inclusion").await;
    Ok(())
}

async fn composite_keys_match_on_the_complete_key(db: &Database) -> TestResult {
    for (site, name) in [("north", "a"), ("north", "b"), ("south", "a")] {
        KeyedSlot::insert(
            db,
            CreateKeyedSlotInput {
                site: site.to_string(),
                name: name.to_string(),
                owner: "alice".to_string(),
                label: "created".to_string(),
            },
        )
        .await?;
    }
    let changed = resolver_name("keyedSlotChanged");
    let keys_arg = argument_name("keys");
    let key_field = field_name("key");
    let site_field = field_name("site");
    let name_field = field_name("name");
    // Each part of a composite key also appears in another, unlisted key.
    let mut stream = open(
        db,
        format!(
            r#"subscription {{ {changed}({keys_arg}: [{{ {site_field}: "north", {name_field}: "a" }}]) {{ {key_field} {{ {site_field} {name_field} }} }} }}"#
        ),
        "alice",
    );
    admitted(&mut stream).await;
    let relabel = |site: &str, name: &str| {
        let key = KeyedSlotKey {
            site: site.to_string(),
            name: name.to_string(),
        };
        async move {
            KeyedSlot::update_by_key(
                db,
                &key,
                UpdateKeyedSlotInput {
                    label: Some("changed".to_string()),
                    ..Default::default()
                },
            )
            .await
        }
    };
    relabel("north", "b").await?;
    relabel("south", "a").await?;
    relabel("north", "a").await?;
    let event = next_event(&mut stream, changed).await;
    assert_eq!(event[key_field][site_field], "north");
    assert_eq!(event[key_field][name_field], "a");
    Ok(())
}

async fn unkeyed_subscriptions_are_unchanged(db: &Database) -> TestResult {
    parent(db, "p1", "alice").await?;
    parent(db, "p2", "alice").await?;
    let mut stream = open(db, parent_subscription(""), "alice");
    admitted(&mut stream).await;
    touch(db, "p2", "one").await?;
    touch(db, "p1", "two").await?;
    assert_eq!(
        id_of(&next_event(&mut stream, parent_changed()).await),
        "p2"
    );
    assert_eq!(
        id_of(&next_event(&mut stream, parent_changed()).await),
        "p1"
    );

    let sdl = schema_builder(db.clone()).finish().sdl();
    // Compare every generated subscription in this root against the finished
    // SDL, including scalar and complete composite key list types.
    use graphql_orm::async_graphql::parser::{
        parse_schema,
        types::{TypeKind, TypeSystemDefinition},
    };
    let document = parse_schema(&sdl)?;
    let descriptors = [
        KeyedParent::generated_graphql_operations(),
        KeyedChild::generated_graphql_operations(),
        KeyedSlot::generated_graphql_operations(),
        KeyedTicket::generated_graphql_operations(),
    ];
    for operation in descriptors
        .into_iter()
        .flatten()
        .filter(|op| op.kind() == GraphqlOperationKind::Subscription)
    {
        let field = document
            .definitions
            .iter()
            .filter_map(|definition| match definition {
                TypeSystemDefinition::Type(ty) => match &ty.node.kind {
                    TypeKind::Object(object) => Some(object),
                    _ => None,
                },
                _ => None,
            })
            .flat_map(|object| &object.fields)
            .find(|field| field.node.name.node.as_str() == operation.field_name())
            .expect("served subscription");
        let actual = field
            .node
            .arguments
            .iter()
            .map(|arg| (arg.node.name.node.to_string(), arg.node.ty.node.to_string()))
            .collect::<Vec<_>>();
        let expected = operation
            .arguments()
            .iter()
            .map(|arg| (arg.graphql_name().to_owned(), arg.graphql_type().to_owned()))
            .collect::<Vec<_>>();
        assert_eq!(actual, expected, "{}", operation.field_name());
        #[cfg(feature = "router-protocol")]
        {
            let exported = graphql_orm_operation_catalog().router_protocol_operations()?;
            let router = exported
                .iter()
                .find(|export| export.field_name == operation.field_name())
                .expect("exported subscription");
            let router_arguments = router
                .arguments
                .iter()
                .map(|arg| (arg.name.clone(), arg.graphql_type.clone()))
                .collect::<Vec<_>>();
            assert_eq!(
                router_arguments,
                actual,
                "router {}",
                operation.field_name()
            );
        }
    }
    let keys_arg = argument_name("keys");
    // The argument block of `name(...)` in the subscription root, whatever its layout.
    let arguments = |name: &str| {
        let start = sdl
            .find(&format!("\t{name}("))
            .unwrap_or_else(|| panic!("{name} in SDL"));
        let block = &sdl[start..];
        block[..block.find("):").expect("argument list end")].to_string()
    };
    let single = arguments(parent_changed());
    assert!(
        single.contains(&format!("{keys_arg}: [String!]")),
        "{single}"
    );
    let composite = arguments(resolver_name("keyedSlotChanged"));
    assert!(
        composite.contains(&format!("{keys_arg}: [KeyedSlotKeyInput!]")),
        "{composite}"
    );
    Ok(())
}

/// The next item must be the one sanitized error that ends the stream.
async fn ends_with(stream: &mut Events, code: &str) {
    let response = timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("an item within the timeout")
        .expect("the error item before the end");
    assert_eq!(response.errors.len(), 1, "{response:?}");
    let error = &response.errors[0];
    assert_eq!(
        error
            .extensions
            .as_ref()
            .and_then(|extensions| extensions.get("code"))
            .map(ToString::to_string)
            .as_deref(),
        Some(format!("\"{code}\"").as_str()),
        "{response:?}"
    );
    // No skipped count, identifier or payload.
    assert!(
        !error.message.chars().any(|c| c.is_ascii_digit()),
        "{}",
        error.message
    );
    assert!(response.data.into_json().is_ok_and(|data| data.is_null()));
    assert!(
        timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("the stream ends")
            .is_none(),
        "the stream continued after the error"
    );
}

async fn a_lagging_subscriber_gets_one_continuity_error_whatever_it_filters(
    db: &Database,
) -> TestResult {
    use graphql_orm::graphql::subscriptions::SUBSCRIPTION_CONTINUITY_LOST;
    // The shortest authority tick: a lagging stream ends on its next tick.
    let db = &db
        .clone()
        .with_subscription_authority_recheck_interval(Duration::from_secs(1));
    parent(db, "p1", "alice").await?;
    parent(db, "p2", "alice").await?;
    let filter = argument_name("filter");
    let actions = field_name("actions");
    let key = argument_name("key");
    let mut streams = vec![
        ("unkeyed", open(db, parent_subscription(""), "alice")),
        (
            "key",
            open(
                db,
                parent_subscription(&format!("({key}: \"p1\")")),
                "alice",
            ),
        ),
        (
            "keys",
            open(db, parent_subscription(&keys_argument(&["p1"])), "alice"),
        ),
        (
            "actions",
            open(
                db,
                parent_subscription(&format!("({filter}: {{ {actions}: [DELETED] }})")),
                "alice",
            ),
        ),
        // Every event is hidden from this subscriber by the row policy.
        ("policy-hidden", open(db, parent_subscription(""), "bob")),
        // Only propagated events reach this subscriber.
        (
            "propagated",
            open(db, parent_subscription(&keys_argument(&["p2"])), "alice"),
        ),
    ];
    for (_, stream) in &mut streams {
        admitted(stream).await;
    }
    // Without polling, commit more events than the channel holds.
    let overflow = db.event_channel_capacity() + 1;
    for index in 0..overflow {
        if index % 2 == 0 {
            touch(db, "p1", &format!("update {index}")).await?;
        } else {
            KeyedChild::insert(
                db,
                CreateKeyedChildInput {
                    id: format!("c{index}"),
                    parent_id: "p2".to_string(),
                    body: "child".to_string(),
                    ticket_id: None,
                },
            )
            .await?;
        }
    }
    // Lag is not reported when it is detected (#387): every stream stays
    // open until its next authority tick, whatever it filters.
    for (name, stream) in &mut streams {
        poll_fn(|cx| match stream.poll_next_unpin(cx) {
            Poll::Pending => Poll::Ready(()),
            Poll::Ready(other) => panic!("{name}: lag ended the stream at once: {other:?}"),
        })
        .await;
    }
    for (name, stream) in &mut streams {
        println!("lag scenario: {name}");
        ends_with(stream, SUBSCRIPTION_CONTINUITY_LOST).await;
    }
    Ok(())
}

async fn a_replaced_event_channel_ends_its_subscribers(db: &Database) -> TestResult {
    use graphql_orm::graphql::subscriptions::{SUBSCRIPTION_SOURCE_CLOSED, SubscriptionEvent};
    parent(db, "p1", "alice").await?;
    let mut stream = open(db, parent_subscription(""), "alice");
    admitted(&mut stream).await;
    touch(db, "p1", "before").await?;
    let event = next_event(&mut stream, parent_changed()).await;
    assert_eq!(id_of(&event), "p1");
    // Replacing the channel drops its only sender.
    let (sender, _) = tokio::sync::broadcast::channel::<
        SubscriptionEvent<KeyedParentChangedEvent, DefaultBackend>,
    >(8);
    db.register_event_sender(sender);
    ends_with(&mut stream, SUBSCRIPTION_SOURCE_CLOSED).await;
    // A new subscription uses the new channel.
    let mut fresh = open(db, parent_subscription(""), "alice");
    admitted(&mut fresh).await;
    touch(db, "p1", "after").await?;
    let event = next_event(&mut fresh, parent_changed()).await;
    assert_eq!(id_of(&event), "p1");
    Ok(())
}

struct CurrentSubscriber(std::sync::Arc<std::sync::atomic::AtomicBool>);
impl EntityPolicy for CurrentSubscriber {
    fn can_access_entity<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            Ok(surface != EntityAccessSurface::GraphqlSubscription
                || self.0.load(std::sync::atomic::Ordering::SeqCst))
        })
    }
}

async fn subscriber_loss_ends_direct_and_propagated_streams(db: &Database) -> TestResult {
    parent(db, "p1", "alice").await?;
    let allowed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let mut db = db
        .clone()
        .with_subscription_authority_recheck_interval(Duration::from_secs(1));
    db.set_entity_policy(CurrentSubscriber(allowed.clone()));
    for keyed in [false, true] {
        for propagated in [false, true] {
            allowed.store(true, std::sync::atomic::Ordering::SeqCst);
            let clock = subscription_time::ManualTime::pause();
            let args = if keyed {
                keys_argument(&["p1"])
            } else {
                String::new()
            };
            let mut stream = open(&db, parent_subscription(&args), "alice");
            admitted(&mut stream).await;
            allowed.store(false, std::sync::atomic::Ordering::SeqCst);
            if propagated {
                let input = CreateKeyedChildInput {
                    id: format!("child-{keyed}"),
                    parent_id: "p1".into(),
                    body: "hidden".into(),
                    ticket_id: None,
                };
                KeyedChild::insert(&db, input).await?;
            } else {
                touch(&db, "p1", "hidden").await?;
            }
            admitted(&mut stream).await;
            tokio::time::advance(Duration::from_secs(2)).await;
            drop(clock);
            ends_with(&mut stream, "FORBIDDEN").await;
        }
    }
    Ok(())
}

async fn aliased_roots_cannot_multiply_the_key_budget(db: &Database) -> TestResult {
    let mut limited = db.clone().with_subscription_key_limit(2);
    let allowed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    limited.set_entity_policy(CurrentSubscriber(allowed));
    let sender = limited.ensure_event_sender::<graphql_orm::graphql::subscriptions::SubscriptionEvent<KeyedParentChangedEvent>>();
    let field = parent_changed();
    let args = argument_name("keys");
    let root = <SubscriptionRoot as async_graphql::SubscriptionType>::type_name();
    for extra in [
        format!(
            "b: {field}({args}: [\"k3\", \"k4\"]) {{ id }} c: {field}({args}: [\"k5\", \"k6\"]) {{ id }}"
        ),
        format!(
            "...Roots }} fragment Roots on {root} {{ b: {field}({args}: [\"k3\", \"k4\"]) @skip(if: true) {{ id }}"
        ),
        format!(
            "... on {root} {{ b: {field}({args}: [\"k3\", \"k4\"]) @include(if: false) {{ id }} }}"
        ),
    ] {
        let mut stream = open(
            &limited,
            format!("subscription {{ a: {field}({args}: [\"k1\", \"k2\"]) {{ id }} {extra} }}"),
            "alice",
        );
        assert_eq!(
            refused(&mut stream).await.as_deref(),
            Some("\"subscription_root_limit_exceeded\"")
        );
        assert!(stream.next().await.is_none());
        assert_eq!(
            sender.receiver_count(),
            0,
            "admission opened an event receiver"
        );
    }
    Ok(())
}

fn ticket_subscription(arguments: &str) -> String {
    let changed = resolver_name("keyedTicketChanged");
    let id = field_name("id");
    let entity = field_name("keyedTicket");
    let label = field_name("label");
    let action = field_name("action");
    format!("subscription {{ {changed}{arguments} {{ {action} {id} {entity} {{ {label} }} }} }}")
}

/// No item is ready on the stream.
async fn quiet(stream: &mut Events, name: &str) {
    for _ in 0..20 {
        poll_fn(|cx| match stream.poll_next_unpin(cx) {
            Poll::Pending => Poll::Ready(()),
            Poll::Ready(other) => panic!("{name}: unexpected item: {other:?}"),
        })
        .await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// #666: the row policy grants no deleted preimage, so a delete releases no
/// row. With `key_only_deletes`, a subscriber whose `Key`/`Keys` filter names
/// the deleted key still gets `DELETED` with the key and no entity. Unkeyed
/// subscribers, other keys, and entities without the opt-in get nothing.
async fn key_only_deletes_reach_exact_key_subscribers_only(db: &Database) -> TestResult {
    for id in ["t1", "t2"] {
        KeyedTicket::insert(
            db,
            CreateKeyedTicketInput {
                id: id.to_string(),
                owner: "alice".to_string(),
                label: "created".to_string(),
            },
        )
        .await?;
    }
    parent(db, "p1", "alice").await?;
    let key = argument_name("key");
    let changed = resolver_name("keyedTicketChanged");
    let started_arg = argument_name("started");
    let started = field_name("started");
    let action = field_name("action");
    let change_kind = field_name("changeKind");
    let id = field_name("id");
    let source_entity = field_name("sourceEntity");
    let source_id = field_name("sourceId");
    let path = field_name("path");
    let entity = field_name("keyedTicket");
    let label = field_name("label");
    let mut with_started = open(
        db,
        format!(
            r#"subscription {{ {changed}({key}: "t1", {started_arg}: true) {{
                {started} {action} {change_kind} {id} {source_entity} {source_id} {path}
                {entity} {{ {label} }}
            }} }}"#
        ),
        "alice",
    );
    let mut by_keys = open(db, ticket_subscription(&keys_argument(&["t1"])), "alice");
    let mut by_key = open(
        db,
        ticket_subscription(&format!("({key}: \"t1\")")),
        "alice",
    );
    let mut other_key = open(db, ticket_subscription(&keys_argument(&["t2"])), "alice");
    let mut unkeyed = open(db, ticket_subscription(""), "alice");
    let (where_arg, eq) = (argument_name("where"), field_name("eq"));
    let mut by_key_and_where = open(
        db,
        ticket_subscription(&format!(
            r#"({key}: "t1", {where_arg}: {{ {label}: {{ {eq}: "created" }} }})"#
        )),
        "alice",
    );
    // Not opted in: a keyed subscriber of a deleted parent gets nothing.
    let mut not_opted_in = open(db, parent_subscription(&keys_argument(&["p1"])), "alice");
    for stream in [
        &mut by_keys,
        &mut by_key,
        &mut by_key_and_where,
        &mut other_key,
        &mut unkeyed,
        &mut not_opted_in,
    ] {
        admitted(stream).await;
    }
    assert_eq!(
        next_event(&mut with_started, changed).await,
        serde_json::json!({
            (started): true, (action): null, (change_kind): null, (id): null,
            (source_entity): null, (source_id): null, (path): [], (entity): null,
        })
    );

    assert!(KeyedTicket::delete_by_id(db, &"t1".to_string()).await?);
    assert!(KeyedParent::delete_by_id(db, &"p1".to_string()).await?);
    assert_eq!(
        next_event(&mut with_started, changed).await,
        serde_json::json!({
            (started): false, (action): "DELETED", (change_kind): "DIRECT", (id): "t1",
            (source_entity): null, (source_id): null, (path): [], (entity): null,
        })
    );
    quiet(&mut with_started, "keyed with a started frame").await;

    for (name, stream) in [("keys", &mut by_keys), ("key", &mut by_key)] {
        let event = next_event(stream, changed).await;
        assert_eq!(event[field_name("action")], "DELETED", "{name}: {event}");
        assert_eq!(id_of(&event), "t1", "{name}");
        // The key only: no row content is released.
        assert!(
            event[field_name("keyedTicket")].is_null(),
            "{name}: {event}"
        );
    }
    quiet(
        &mut by_key_and_where,
        "key-only delete cannot prove a Where predicate",
    )
    .await;
    quiet(&mut other_key, "another key").await;
    quiet(&mut unkeyed, "unkeyed").await;
    quiet(&mut not_opted_in, "entity without key_only_deletes").await;

    // A later write to another listed key is still delivered with its row.
    KeyedTicket::update_by_id(
        db,
        &"t2".to_string(),
        UpdateKeyedTicketInput {
            label: Some("after".to_string()),
            ..Default::default()
        },
    )
    .await?
    .expect("ticket exists");
    let event = next_event(&mut other_key, changed).await;
    assert_eq!(id_of(&event), "t2");
    assert_eq!(
        event[field_name("keyedTicket")][field_name("label")],
        "after"
    );
    Ok(())
}

/// Key-only delete authority: `mallory` loses entity access after admission,
/// `eve` may not read the key field, and the field policy fails for `erin`.
/// None of them gets a key-only event.
struct KeyOnlyAuthority(std::sync::Arc<std::sync::atomic::AtomicBool>);

fn actor_of(ctx: &async_graphql::Context<'_>) -> Option<String> {
    ctx.auth_subject_opt().map(|subject| subject.id.clone())
}

impl EntityPolicy for KeyOnlyAuthority {
    fn can_access_entity<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        entity: &'static str,
        _: Option<&'static str>,
        _: EntityAccessKind,
        _: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let revoked = self.0.load(std::sync::atomic::Ordering::SeqCst);
            Ok(!(revoked
                && entity == KeyedTicket::metadata().entity_name
                && ctx.and_then(actor_of).as_deref() == Some("mallory")))
        })
    }
}

impl FieldPolicy for KeyOnlyAuthority {
    fn can_read_field<'a>(
        &'a self,
        ctx: &'a async_graphql::Context<'_>,
        _: &'a Database,
        entity: &'static str,
        field: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let key_field =
                entity == KeyedTicket::metadata().entity_name && field.eq_ignore_ascii_case("id");
            match actor_of(ctx).as_deref() {
                // A failing field policy denies, as a refusal does.
                Some("erin") if key_field => Err(async_graphql::Error::new("policy store down")),
                Some("eve") if key_field => Ok(false),
                _ => Ok(true),
            }
        })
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
        Box::pin(async { Ok(true) })
    }
}

/// A key-only `DELETED` event is released only under current subscriber
/// authority: entity access, and read access to every key field through the
/// host field policy. A keyed subscriber without either gets nothing.
async fn key_only_deletes_require_entity_and_key_field_access(db: &Database) -> TestResult {
    KeyedTicket::insert(
        db,
        CreateKeyedTicketInput {
            id: "t3".to_string(),
            owner: "alice".to_string(),
            label: "created".to_string(),
        },
    )
    .await?;
    let revoked = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut restricted = db.clone();
    restricted.set_entity_policy(KeyOnlyAuthority(revoked.clone()));
    restricted.set_field_policy(KeyOnlyAuthority(revoked.clone()));
    let key = argument_name("key");
    let changed = resolver_name("keyedTicketChanged");
    let mut allowed = open(
        &restricted,
        ticket_subscription(&keys_argument(&["t3"])),
        "alice",
    );
    let mut without_access = open(
        &restricted,
        ticket_subscription(&keys_argument(&["t3"])),
        "mallory",
    );
    let mut without_key_field = open(
        &restricted,
        ticket_subscription(&format!("({key}: \"t3\")")),
        "eve",
    );
    let mut failing_field_policy = open(
        &restricted,
        ticket_subscription(&format!("({key}: \"t3\")")),
        "erin",
    );
    for stream in [
        &mut allowed,
        &mut without_access,
        &mut without_key_field,
        &mut failing_field_policy,
    ] {
        admitted(stream).await;
    }
    revoked.store(true, std::sync::atomic::Ordering::SeqCst);

    assert!(KeyedTicket::delete_by_id(db, &"t3".to_string()).await?);

    // The control subscriber proves the key-only event was emitted.
    let event = next_event(&mut allowed, changed).await;
    assert_eq!(event[field_name("action")], "DELETED", "{event}");
    assert_eq!(id_of(&event), "t3");
    assert!(event[field_name("keyedTicket")].is_null(), "{event}");
    quiet(&mut without_access, "subscriber without entity access").await;
    quiet(&mut without_key_field, "subscriber denied the key field").await;
    quiet(
        &mut failing_field_policy,
        "subscriber whose field policy fails",
    )
    .await;
    Ok(())
}

fn replay_subscription(after: Option<&str>) -> String {
    replay_subscription_with_key(after, None)
}

fn replay_subscription_with_key(after: Option<&str>, key: Option<&str>) -> String {
    replay_query(after, key, None)
}

fn replay_subscription_with_action(after: Option<&str>, action: &str) -> String {
    replay_query(after, None, Some(action))
}

fn replay_query(after: Option<&str>, key: Option<&str>, action: Option<&str>) -> String {
    let root = resolver_name("keyedTicketChanged");
    let mut args = [("after", after), ("key", key)]
        .into_iter()
        .filter_map(|(arg, value)| {
            value.map(|value| format!("{}: \"{value}\"", argument_name(arg)))
        })
        .collect::<Vec<_>>();
    if let Some(action) = action {
        let filter = argument_name("filter");
        let actions = field_name("actions");
        args.push(format!("{filter}: {{ {actions}: [{action}] }}"));
    }
    let args = if args.is_empty() {
        String::new()
    } else {
        format!("({})", args.join(", "))
    };
    let [id, cursor, started, ticket, label] =
        ["id", "cursor", "started", "keyedTicket", "label"].map(field_name);
    let kind = field_name("changeKind");
    format!(
        "subscription {{ {root}{args} {{ {id} {cursor} {started} {kind} {ticket} {{ {label} }} }} }}"
    )
}

async fn replay_ticket(db: &Database, id: &str, owner: &str) -> graphql_orm::Result<()> {
    KeyedTicket::insert(
        db,
        CreateKeyedTicketInput {
            id: id.into(),
            owner: owner.into(),
            label: "visible".into(),
        },
    )
    .await?;
    Ok(())
}

async fn replay_then_live_uses_current_row_authority(db: &Database) -> TestResult {
    let db = db
        .clone()
        .with_subscription_authority_recheck_interval(Duration::from_secs(1));
    let changed = resolver_name("keyedTicketChanged");
    let mut stream = open(&db, replay_subscription(None), "alice");
    admitted(&mut stream).await;
    replay_ticket(&db, "first", "alice").await?;
    let first = next_event(&mut stream, changed).await;
    let cursor = first[field_name("cursor")].as_str().expect("opaque cursor");
    drop(stream);
    replay_ticket(&db, "revoked", "alice").await?;
    replay_ticket(&db, "second", "alice").await?;
    KeyedTicket::update_by_id(
        &db,
        &"revoked".into(),
        UpdateKeyedTicketInput {
            owner: Some("bob".into()),
            ..Default::default()
        },
    )
    .await?;
    replay_ticket(&db, "third", "alice").await?;

    let mut resumed = open(&db, replay_subscription(Some(cursor)), "alice");
    assert_eq!(id_of(&next_event(&mut resumed, changed).await), "second");
    assert_eq!(id_of(&next_event(&mut resumed, changed).await), "third");
    assert_eq!(
        next_event(&mut resumed, changed).await[field_name("started")],
        true
    );
    replay_ticket(&db, "live", "alice").await?;
    assert_eq!(id_of(&next_event(&mut resumed, changed).await), "live");
    Ok(())
}

async fn replay_rechecks_field_visibility(db: &Database) -> TestResult {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    struct LabelVisibility(Arc<AtomicBool>);

    impl FieldPolicy for LabelVisibility {
        fn can_read_field<'a>(
            &'a self,
            _: &'a async_graphql::Context<'_>,
            _: &'a Database,
            _: &'static str,
            field: &'static str,
            _: Option<&'static str>,
            row: Option<&'a (dyn std::any::Any + Send + Sync)>,
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async move {
                let restricted = field.eq_ignore_ascii_case("label")
                    && row
                        .and_then(|row| row.downcast_ref::<KeyedTicket>())
                        .is_some_and(|row| row.id == "restricted-label");
                Ok(!restricted || self.0.load(Ordering::SeqCst))
            })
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
            Box::pin(async { Ok(true) })
        }
    }

    let allowed = Arc::new(AtomicBool::new(true));
    let mut db = db
        .clone()
        .with_subscription_authority_recheck_interval(Duration::from_secs(1));
    db.set_field_policy(LabelVisibility(allowed.clone()));
    let root = resolver_name("keyedTicketChanged");
    let mut stream = open(&db, replay_subscription(None), "alice");
    admitted(&mut stream).await;
    replay_ticket(&db, "label-checkpoint", "alice").await?;
    let checkpoint = next_event(&mut stream, root).await;
    replay_ticket(&db, "restricted-label", "alice").await?;
    assert_eq!(
        id_of(&next_event(&mut stream, root).await),
        "restricted-label"
    );
    drop(stream);

    allowed.store(false, Ordering::SeqCst);
    replay_ticket(&db, "unrestricted-label", "alice").await?;
    let mut resumed = open(
        &db,
        replay_subscription(checkpoint[field_name("cursor")].as_str()),
        "alice",
    );
    assert_eq!(
        id_of(&next_event(&mut resumed, root).await),
        "unrestricted-label"
    );
    assert_eq!(
        next_event(&mut resumed, root).await[field_name("started")],
        true
    );
    Ok(())
}

fn advertised_replay_bound() -> usize {
    use graphql_orm::graphql::orm::{GraphqlChangedReplayScope, GraphqlSubscriptionReplayMode};
    let root = resolver_name("keyedTicketChanged");
    let metadata = graphql_orm_client_metadata();
    let replay = metadata
        .entities
        .iter()
        .find_map(|entity| {
            entity
                .changed_stream
                .as_ref()
                .filter(|stream| stream.root_field == root)
        })
        .expect("ticket stream")
        .replay
        .as_ref()
        .expect("opted-in replay metadata");
    assert!(
        metadata
            .entities
            .iter()
            .filter_map(|entity| entity.changed_stream.as_ref())
            .filter(|stream| stream.root_field != root)
            .all(|stream| stream.replay.is_none())
    );
    assert_eq!(replay.scope, GraphqlChangedReplayScope::Process);
    let semantic = graphql_orm_semantic_catalog();
    let operation = semantic
        .operations
        .iter()
        .find(|operation| operation.field_name == root)
        .expect("ticket operation");
    assert_eq!(
        operation
            .subscription_observation
            .as_ref()
            .expect("observation")
            .replay_mode,
        GraphqlSubscriptionReplayMode::BestEffort
    );
    replay.maximum_events
}

async fn replay_loss_and_cursor_binding(db: &Database) -> TestResult {
    use graphql_orm::graphql::subscriptions::SUBSCRIPTION_REPLAY_RESET;
    let db = db
        .clone()
        .with_subscription_authority_recheck_interval(Duration::from_secs(1));
    let changed = resolver_name("keyedTicketChanged");
    let mut stream = open(&db, replay_subscription(None), "alice");
    admitted(&mut stream).await;
    replay_ticket(&db, "loss-checkpoint", "alice").await?;
    let checkpoint = next_event(&mut stream, changed).await;
    let cursor = checkpoint[field_name("cursor")]
        .as_str()
        .expect("opaque cursor");
    drop(stream);

    let mut different_principal = open(&db, replay_subscription(Some(cursor)), "bob");
    ends_with(&mut different_principal, SUBSCRIPTION_REPLAY_RESET).await;
    let tampered = format!("A{}", &cursor[1..]);
    let tampered = if tampered == cursor {
        format!("B{}", &cursor[1..])
    } else {
        tampered
    };
    let mut invalid = open(&db, replay_subscription(Some(&tampered)), "alice");
    ends_with(&mut invalid, SUBSCRIPTION_REPLAY_RESET).await;
    let mut different_key = open(
        &db,
        replay_subscription_with_key(Some(cursor), Some("loss-checkpoint")),
        "alice",
    );
    ends_with(&mut different_key, SUBSCRIPTION_REPLAY_RESET).await;

    // These writes are all hidden from Alice. Capacity loss must wait for the
    // independent tick even though no event in the gap is visible to her.
    for n in 0..=advertised_replay_bound() {
        replay_ticket(&db, &format!("hidden-{n}"), "bob").await?;
    }
    let clock = subscription_time::ManualTime::pause();
    let mut resumed = open(&db, replay_subscription(Some(cursor)), "alice");
    admitted(&mut resumed).await;
    tokio::time::advance(Duration::from_millis(950)).await;
    admitted(&mut resumed).await;
    tokio::time::advance(Duration::from_millis(200)).await;
    ends_with(&mut resumed, SUBSCRIPTION_REPLAY_RESET).await;
    drop(clock);
    Ok(())
}

async fn replay_preserves_the_exact_key_delete_rule(db: &Database) -> TestResult {
    let db = db
        .clone()
        .with_subscription_authority_recheck_interval(Duration::from_secs(1));
    let root = resolver_name("keyedTicketChanged");
    let mut keyed = open(
        &db,
        replay_subscription_with_key(None, Some("delete-key")),
        "alice",
    );
    let mut unkeyed = open(&db, replay_subscription(None), "alice");
    admitted(&mut keyed).await;
    admitted(&mut unkeyed).await;
    replay_ticket(&db, "delete-key", "alice").await?;
    let keyed_checkpoint = next_event(&mut keyed, root).await;
    let unkeyed_checkpoint = next_event(&mut unkeyed, root).await;
    drop(keyed);
    drop(unkeyed);
    KeyedTicket::delete_by_id(&db, &"delete-key".to_owned()).await?;

    let mut keyed = open(
        &db,
        replay_subscription_with_key(
            keyed_checkpoint[field_name("cursor")].as_str(),
            Some("delete-key"),
        ),
        "alice",
    );
    let mut unkeyed = open(
        &db,
        replay_subscription(unkeyed_checkpoint[field_name("cursor")].as_str()),
        "alice",
    );
    let deleted = next_event(&mut keyed, root).await;
    assert_eq!(id_of(&deleted), "delete-key");
    assert!(deleted[field_name("keyedTicket")].is_null());
    assert!(deleted[field_name("cursor")].is_string());
    assert_eq!(
        next_event(&mut keyed, root).await[field_name("started")],
        true
    );
    assert_eq!(
        next_event(&mut unkeyed, root).await[field_name("started")],
        true
    );
    Ok(())
}

async fn replay_and_live_visibility_and_reset_ticks_match(db: &Database) -> TestResult {
    use graphql_orm::graphql::subscriptions::SUBSCRIPTION_REPLAY_RESET;
    let db = db
        .clone()
        .with_subscription_authority_recheck_interval(Duration::from_secs(1));
    let root = resolver_name("keyedTicketChanged");
    let mut alice = open(&db, replay_subscription(None), "alice");
    let mut bob = open(&db, replay_subscription(None), "bob");
    admitted(&mut alice).await;
    admitted(&mut bob).await;
    replay_ticket(&db, "alice-checkpoint", "alice").await?;
    replay_ticket(&db, "bob-checkpoint", "bob").await?;
    let alice_checkpoint = next_event(&mut alice, root).await;
    let bob_checkpoint = next_event(&mut bob, root).await;
    let alice_query = replay_subscription(alice_checkpoint[field_name("cursor")].as_str());
    let bob_query = replay_subscription(bob_checkpoint[field_name("cursor")].as_str());
    drop((alice, bob));

    for n in 0..2 {
        replay_ticket(&db, &format!("bob-replay-{n}"), "bob").await?;
        replay_ticket(&db, &format!("alice-replay-{n}"), "alice").await?;
    }
    let mut alice = open(&db, alice_query.clone(), "alice");
    let mut bob = open(&db, bob_query.clone(), "bob");
    {
        let clock = subscription_time::ManualTime::pause();
        admitted(&mut alice).await;
        admitted(&mut bob).await;
        tokio::time::advance(Duration::from_millis(1150)).await;
        drop(clock);
    }
    for (actor, stream) in [("alice", &mut alice), ("bob", &mut bob)] {
        for n in 0..2 {
            assert_eq!(
                id_of(&next_event(stream, root).await),
                format!("{actor}-replay-{n}")
            );
        }
        assert_eq!(next_event(stream, root).await[field_name("started")], true);
    }
    for n in 0..2 {
        replay_ticket(&db, &format!("alice-live-{n}"), "alice").await?;
        replay_ticket(&db, &format!("bob-live-{n}"), "bob").await?;
        assert_eq!(
            id_of(&next_event(&mut bob, root).await),
            format!("bob-live-{n}")
        );
        assert_eq!(
            id_of(&next_event(&mut alice, root).await),
            format!("alice-live-{n}")
        );
    }
    drop((alice, bob));

    for n in 0..advertised_replay_bound() {
        replay_ticket(&db, &format!("other-{n}"), "carol").await?;
    }
    let clock = subscription_time::ManualTime::pause();
    let mut alice = open(&db, alice_query, "alice");
    let mut bob = open(&db, bob_query, "bob");
    admitted(&mut alice).await;
    admitted(&mut bob).await;
    tokio::time::advance(Duration::from_millis(950)).await;
    admitted(&mut alice).await;
    admitted(&mut bob).await;
    tokio::time::advance(Duration::from_millis(200)).await;
    ends_with(&mut alice, SUBSCRIPTION_REPLAY_RESET).await;
    ends_with(&mut bob, SUBSCRIPTION_REPLAY_RESET).await;
    drop(clock);
    Ok(())
}

fn separate_handle(db: &Database) -> Database {
    let mut other = Database::new(db.pool().clone());
    other.set_entity_policy(AllowEntityPolicy);
    other.set_row_policy(OwnerRowPolicy);
    other
}

async fn replay_refuses_cursors_from_another_handle_or_action_filter(db: &Database) -> TestResult {
    use graphql_orm::graphql::subscriptions::SUBSCRIPTION_REPLAY_RESET;
    let root = resolver_name("keyedTicketChanged");
    let mut stream = open(
        db,
        replay_subscription_with_action(None, "CREATED"),
        "alice",
    );
    admitted(&mut stream).await;
    replay_ticket(db, "checkpoint", "alice").await?;
    let checkpoint = next_event(&mut stream, root).await;
    let cursor = checkpoint[field_name("cursor")].as_str();

    let mut changed_filter = open(
        db,
        replay_subscription_with_action(cursor, "UPDATED"),
        "alice",
    );
    ends_with(&mut changed_filter, SUBSCRIPTION_REPLAY_RESET).await;

    let other = separate_handle(db);
    let mut other_handle = open(
        &other,
        replay_subscription_with_action(cursor, "CREATED"),
        "alice",
    );
    ends_with(&mut other_handle, SUBSCRIPTION_REPLAY_RESET).await;
    Ok(())
}

async fn replay_binds_and_reapplies_scalar_where(db: &Database) -> TestResult {
    use graphql_orm::graphql::subscriptions::SUBSCRIPTION_REPLAY_RESET;

    let db = db
        .clone()
        .with_subscription_authority_recheck_interval(Duration::from_secs(1));
    let root = resolver_name("keyedTicketChanged");
    let where_arg = argument_name("where");
    let after_arg = argument_name("after");
    let label = field_name("label");
    let eq = field_name("eq");
    let id = field_name("id");
    let started = field_name("started");
    let cursor_field = field_name("cursor");
    let query = |value: &str, after: Option<&str>| {
        let after = after
            .map(|after| format!(r#", {after_arg}: "{after}""#))
            .unwrap_or_default();
        format!(
            r#"subscription {{ {root}({where_arg}: {{ {label}: {{ {eq}: "{value}" }} }}{after}) {{ {id} {started} {cursor_field} }} }}"#
        )
    };

    let mut stream = open(&db, query("visible", None), "alice");
    admitted(&mut stream).await;
    replay_ticket(&db, "scalar-checkpoint", "alice").await?;
    let checkpoint = next_event(&mut stream, root).await;
    let cursor = checkpoint[cursor_field].as_str().expect("opaque cursor");
    drop(stream);

    let mut changed_filter = open(&db, query("other", Some(cursor)), "alice");
    ends_with(&mut changed_filter, SUBSCRIPTION_REPLAY_RESET).await;
    replay_ticket(&db, "scalar-moved", "alice").await?;
    KeyedTicket::update_by_id(
        &db,
        &"scalar-moved".into(),
        UpdateKeyedTicketInput {
            label: Some("other".into()),
            ..Default::default()
        },
    )
    .await?;
    replay_ticket(&db, "scalar-matches", "alice").await?;
    let mut resumed = open(&db, query("visible", Some(cursor)), "alice");
    assert_eq!(
        id_of(&next_event(&mut resumed, root).await),
        "scalar-matches"
    );
    assert_eq!(next_event(&mut resumed, root).await[started], true);
    Ok(())
}

async fn replay_rechecks_entity_access_at_the_tick(db: &Database) -> TestResult {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let allowed = Arc::new(AtomicBool::new(true));
    let mut db = db
        .clone()
        .with_subscription_authority_recheck_interval(Duration::from_secs(1));
    db.set_entity_policy(CurrentSubscriber(allowed.clone()));
    let root = resolver_name("keyedTicketChanged");
    let mut stream = open(&db, replay_subscription(None), "alice");
    admitted(&mut stream).await;
    replay_ticket(&db, "checkpoint", "alice").await?;
    let checkpoint = next_event(&mut stream, root).await;
    drop(stream);
    replay_ticket(&db, "unreleased", "alice").await?;

    let clock = subscription_time::ManualTime::pause();
    let mut resumed = open(
        &db,
        replay_subscription(checkpoint[field_name("cursor")].as_str()),
        "alice",
    );
    admitted(&mut resumed).await;
    allowed.store(false, Ordering::SeqCst);
    admitted(&mut resumed).await;
    tokio::time::advance(Duration::from_millis(1150)).await;
    ends_with(&mut resumed, "FORBIDDEN").await;
    drop(clock);
    Ok(())
}

async fn changed_where_field_policy_revocation_ends_idle_stream_on_recheck_tick(
    db: &Database,
) -> TestResult {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    struct WhereLabelPolicy(Arc<AtomicBool>);

    impl FieldPolicy for WhereLabelPolicy {
        fn can_read_field<'a>(
            &'a self,
            _: &'a async_graphql::Context<'_>,
            _: &'a Database,
            _: &'static str,
            field: &'static str,
            _: Option<&'static str>,
            _: Option<&'a (dyn std::any::Any + Send + Sync)>,
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async move {
                if field.eq_ignore_ascii_case("label") {
                    Ok(self.0.load(Ordering::SeqCst))
                } else {
                    Ok(true)
                }
            })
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
            Box::pin(async { Ok(true) })
        }
    }

    let allowed = Arc::new(AtomicBool::new(true));
    let mut db = db
        .clone()
        .with_subscription_authority_recheck_interval(Duration::from_secs(1));
    db.set_field_policy(WhereLabelPolicy(allowed.clone()));
    let root = resolver_name("keyedTicketChanged");
    let where_arg = argument_name("where");
    let label = field_name("label");
    let eq = field_name("eq");
    let id = field_name("id");
    let query = format!(
        r#"subscription {{ {root}({where_arg}: {{ {label}: {{ {eq}: "visible" }} }}) {{ {id} }} }}"#
    );

    let clock = subscription_time::ManualTime::pause();
    let mut stream = open(&db, query, "alice");
    admitted(&mut stream).await;
    allowed.store(false, Ordering::SeqCst);
    tokio::time::advance(Duration::from_millis(1150)).await;
    drop(clock);
    let next = tokio::time::timeout(Duration::from_millis(500), stream.next())
        .await
        .expect("revoking a where-filter field policy must end an idle Changed stream on the tick")
        .expect("stream must yield a terminal error");
    assert_eq!(next.data, async_graphql::Value::Null, "{next:?}");
    assert_eq!(next.errors.len(), 1, "{next:?}");
    assert_eq!(
        next.errors[0]
            .extensions
            .as_ref()
            .and_then(|ext| ext.get("code")),
        Some(&async_graphql::Value::from("FORBIDDEN")),
        "{next:?}"
    );
    assert!(stream.next().await.is_none());
    Ok(())
}

async fn replay_resets_an_age_expired_cursor_immediately(db: &Database) -> TestResult {
    use graphql_orm::graphql::subscriptions::SUBSCRIPTION_REPLAY_RESET;
    let root = resolver_name("keyedTicketChanged");
    let clock = subscription_time::ManualTime::pause();
    let mut stream = open(db, replay_subscription(None), "alice");
    admitted(&mut stream).await;
    replay_ticket(db, "checkpoint", "alice").await?;
    let checkpoint = next_event(&mut stream, root).await;
    drop(stream);
    tokio::time::advance(Duration::from_secs(120)).await;
    let mut resumed = open(
        db,
        replay_subscription(checkpoint[field_name("cursor")].as_str()),
        "alice",
    );
    let response = resumed
        .next()
        .now_or_never()
        .expect("no authority tick for an expired cursor")
        .expect("reset item");
    assert_eq!(response.data, async_graphql::Value::Null, "{response:?}");
    assert_eq!(response.errors.len(), 1, "{response:?}");
    assert_eq!(
        response.errors[0]
            .extensions
            .as_ref()
            .and_then(|ext| ext.get("code")),
        Some(&async_graphql::Value::from(SUBSCRIPTION_REPLAY_RESET)),
    );
    assert!(resumed.next().await.is_none());
    drop(clock);
    Ok(())
}

async fn eviction_during_replay_ends_with_continuity_lost(db: &Database) -> TestResult {
    use graphql_orm::graphql::subscriptions::SUBSCRIPTION_CONTINUITY_LOST;
    let db = db
        .clone()
        .with_subscription_authority_recheck_interval(Duration::from_secs(1));
    let root = resolver_name("keyedTicketChanged");
    let mut stream = open(&db, replay_subscription(None), "alice");
    admitted(&mut stream).await;
    replay_ticket(&db, "checkpoint", "alice").await?;
    let checkpoint = next_event(&mut stream, root).await;
    drop(stream);

    for n in 0..advertised_replay_bound() {
        replay_ticket(&db, &format!("retained-{n}"), "alice").await?;
    }

    let clock = subscription_time::ManualTime::pause();
    let mut resumed = open(
        &db,
        replay_subscription(checkpoint[field_name("cursor")].as_str()),
        "alice",
    );
    admitted(&mut resumed).await;
    tokio::time::advance(Duration::from_millis(1150)).await;
    assert_eq!(id_of(&next_event(&mut resumed, root).await), "retained-0");

    // Evict both the witness just delivered and the next unread witness.
    replay_ticket(&db, "new-0", "bob").await?;
    replay_ticket(&db, "new-1", "bob").await?;
    admitted(&mut resumed).await;
    tokio::time::advance(Duration::from_millis(1150)).await;
    ends_with(&mut resumed, SUBSCRIPTION_CONTINUITY_LOST).await;
    drop(clock);
    Ok(())
}

type TicketWitness =
    graphql_orm::graphql::subscriptions::SubscriptionEvent<KeyedTicketChangedEvent, DefaultBackend>;

async fn replay_enabled_live_stream_refuses_foreign_ring_witness(db: &Database) -> TestResult {
    use graphql_orm::graphql::subscriptions::SUBSCRIPTION_CONTINUITY_LOST;
    let db = db
        .clone()
        .with_subscription_authority_recheck_interval(Duration::from_secs(1));
    let other =
        separate_handle(&db).with_subscription_authority_recheck_interval(Duration::from_secs(1));
    let sender = tokio::sync::broadcast::channel::<TicketWitness>(8).0;
    db.register_event_sender(sender.clone());
    other.register_event_sender(sender);
    let mut stream = open(&other, replay_subscription(None), "alice");
    admitted(&mut stream).await;

    // A separately owned ring starts at the same sequence, on the same channel.
    replay_ticket(&db, "foreign", "alice").await?;
    ends_with(&mut stream, SUBSCRIPTION_CONTINUITY_LOST).await;
    Ok(())
}

async fn replay_enabled_live_stream_refuses_repeated_witness(db: &Database) -> TestResult {
    use graphql_orm::graphql::subscriptions::SUBSCRIPTION_CONTINUITY_LOST;
    let db = db
        .clone()
        .with_subscription_authority_recheck_interval(Duration::from_secs(1));
    let root = resolver_name("keyedTicketChanged");
    let (sender, mut copy) = tokio::sync::broadcast::channel::<TicketWitness>(8);
    db.register_event_sender(sender.clone());
    let clock = subscription_time::ManualTime::pause();
    let mut stream = open(&db, replay_subscription(None), "alice");
    admitted(&mut stream).await;
    replay_ticket(&db, "repeat", "alice").await?;
    assert_eq!(id_of(&next_event(&mut stream, root).await), "repeat");
    assert!(sender.send(copy.recv().await?).is_ok());
    // Detect the repeat even if authorizing it could have produced a pending future.
    // Running the stream through the next tick must yield continuity loss instead.
    drop(clock);
    ends_with(&mut stream, SUBSCRIPTION_CONTINUITY_LOST).await;
    Ok(())
}

async fn concurrent_publishes_replay_in_live_order(db: &Database) -> TestResult {
    let db = db
        .clone()
        .with_subscription_authority_recheck_interval(Duration::from_secs(1));
    let root = resolver_name("keyedTicketChanged");
    let mut live = open(&db, replay_subscription(None), "alice");
    admitted(&mut live).await;
    replay_ticket(&db, "checkpoint", "alice").await?;
    let checkpoint = next_event(&mut live, root).await;
    let (left, right) = tokio::join!(
        async {
            for id in ["left-1", "left-2"] {
                replay_ticket(&db, id, "alice").await?;
            }
            Ok::<_, graphql_orm::Error>(())
        },
        async {
            for id in ["right-1", "right-2"] {
                replay_ticket(&db, id, "alice").await?;
            }
            Ok::<_, graphql_orm::Error>(())
        }
    );
    left?;
    right?;
    let mut live_order = Vec::new();
    for _ in 0..4 {
        live_order.push(id_of(&next_event(&mut live, root).await));
    }
    let mut sorted = live_order.clone();
    sorted.sort();
    assert_eq!(sorted, ["left-1", "left-2", "right-1", "right-2"]);
    let mut resumed = open(
        &db,
        replay_subscription(checkpoint[field_name("cursor")].as_str()),
        "alice",
    );
    for id in live_order {
        assert_eq!(id_of(&next_event(&mut resumed, root).await), id);
    }
    assert_eq!(
        next_event(&mut resumed, root).await[field_name("started")],
        true
    );
    Ok(())
}

async fn replay_preserves_propagated_events(db: &Database) -> TestResult {
    let db = db
        .clone()
        .with_subscription_authority_recheck_interval(Duration::from_secs(1));
    let root = resolver_name("keyedTicketChanged");
    parent(&db, "parent", "alice").await?;
    let mut stream = open(&db, replay_subscription(None), "alice");
    admitted(&mut stream).await;
    replay_ticket(&db, "ticket", "alice").await?;
    let checkpoint = next_event(&mut stream, root).await;
    drop(stream);
    KeyedChild::insert(
        &db,
        CreateKeyedChildInput {
            id: "child".into(),
            parent_id: "parent".into(),
            body: "child".into(),
            ticket_id: Some("ticket".into()),
        },
    )
    .await?;

    let mut resumed = open(
        &db,
        replay_subscription(checkpoint[field_name("cursor")].as_str()),
        "alice",
    );
    let event = next_event(&mut resumed, root).await;
    assert_eq!(id_of(&event), "ticket");
    assert_eq!(event[field_name("changeKind")], "PROPAGATED");
    assert_eq!(
        next_event(&mut resumed, root).await[field_name("started")],
        true
    );
    Ok(())
}

macro_rules! scenarios {
    ($($scenario:ident),* $(,)?) => {
        #[cfg(feature = "sqlite")]
        mod sqlite_scenarios {
            $(
                #[tokio::test]
                async fn $scenario() -> super::TestResult {
                    let fixture = super::fixture().await?;
                    super::$scenario(&fixture.db).await?;
                    fixture.finish()
                }
            )*
        }

        #[cfg(not(feature = "sqlite"))]
        #[tokio::test]
        #[ignore = "starts a test-owned database container"]
        async fn every_scenario_on_an_owned_database() -> TestResult {
            let fixture = fixture().await?;
            $(
                reset(&fixture.db).await?;
                $scenario(&fixture.db)
                    .await
                    .map_err(|error| format!("{}: {error}", stringify!($scenario)))?;
                println!("keyed changed scenario passed: {}", stringify!($scenario));
            )*
            fixture.finish()
        }
    };
}

scenarios![
    aliased_roots_cannot_multiply_the_key_budget,
    subscriber_loss_ends_direct_and_propagated_streams,
    keys_deliver_only_listed_keys,
    one_key_matches_like_key,
    an_empty_list_matches_nothing,
    the_maximum_is_accepted_and_one_more_is_refused,
    key_and_keys_together_are_refused,
    an_unreadable_key_is_indistinguishable_from_a_missing_one,
    propagated_parent_events_match_the_parents_key,
    scalar_where_selects_the_requested_parent,
    composite_keys_match_on_the_complete_key,
    unkeyed_subscriptions_are_unchanged,
    a_lagging_subscriber_gets_one_continuity_error_whatever_it_filters,
    a_replaced_event_channel_ends_its_subscribers,
    key_only_deletes_reach_exact_key_subscribers_only,
    key_only_deletes_require_entity_and_key_field_access,
    replay_then_live_uses_current_row_authority,
    replay_rechecks_field_visibility,
    replay_loss_and_cursor_binding,
    replay_preserves_the_exact_key_delete_rule,
    replay_and_live_visibility_and_reset_ticks_match,
    replay_refuses_cursors_from_another_handle_or_action_filter,
    replay_binds_and_reapplies_scalar_where,
    changed_where_field_policy_revocation_ends_idle_stream_on_recheck_tick,
    replay_rechecks_entity_access_at_the_tick,
    replay_resets_an_age_expired_cursor_immediately,
    eviction_during_replay_ends_with_continuity_lost,
    replay_enabled_live_stream_refuses_foreign_ring_witness,
    replay_enabled_live_stream_refuses_repeated_witness,
    concurrent_publishes_replay_in_live_order,
    replay_preserves_propagated_events,
];
