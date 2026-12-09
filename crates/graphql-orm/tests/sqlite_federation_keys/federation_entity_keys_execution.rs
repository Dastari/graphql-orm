// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(feature = "sqlite")]
//! `_entities` execution behaviour for generated Federation entity resolvers.
//!
//! The generated resolver reproduces the single-row read authorization chain,
//! so these tests pin which denials become `null` for one representation and
//! which fail the whole fetch. `_entities` resolves representations under
//! `try_join_all`, so any error aborts the entire fetch.

use graphql_orm::prelude::*;
use sqlx::sqlite::SqlitePoolOptions;
use std::sync::{Arc, Mutex};

mod zones {
    use super::*;

    #[derive(
        GraphQLEntity,
        GraphQLOperations,
        serde::Serialize,
        serde::Deserialize,
        Clone,
        Debug,
        PartialEq,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "zones",
        plural = "Zones",
        default_sort = "name ASC",
        read_policy = "zone.read",
        federation_key
    )]
    pub struct Zone {
        #[primary_key]
        pub id: String,

        #[filterable(type = "string")]
        #[sortable]
        pub name: String,

        #[graphql_orm(read_policy = "zone.note.read")]
        pub note: String,
    }

    schema_roots! {
        backend: "sqlite",
        query_custom_ops: [],
        entities: [Zone],
    }
}

mod guarded {
    use super::*;

    #[derive(
        GraphQLEntity,
        GraphQLOperations,
        serde::Serialize,
        serde::Deserialize,
        Clone,
        Debug,
        PartialEq,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "guarded_zones",
        plural = "GuardedZones",
        default_sort = "name ASC",
        auth = "required",
        federation_key
    )]
    pub struct GuardedZone {
        #[primary_key]
        pub id: String,

        #[filterable(type = "string")]
        #[sortable]
        pub name: String,
    }

    schema_roots! {
        backend: "sqlite",
        query_custom_ops: [],
        entities: [GuardedZone],
    }
}

use zones::Zone;

/// Entity policy that answers from an explicit allow list.
#[derive(Clone, Default)]
struct AllowListEntityPolicy {
    allowed: Arc<Mutex<Vec<String>>>,
}

impl AllowListEntityPolicy {
    fn allow(&self, key: &str) -> &Self {
        self.allowed.lock().expect("lock").push(key.to_string());
        self
    }
}

impl graphql_orm::graphql::orm::EntityPolicy for AllowListEntityPolicy {
    fn can_access_entity<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a graphql_orm::db::Database,
        _entity_name: &'static str,
        policy_key: Option<&'static str>,
        _kind: graphql_orm::graphql::orm::EntityAccessKind,
        _surface: graphql_orm::graphql::orm::EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            Ok(policy_key.is_none_or(|key| {
                self.allowed
                    .lock()
                    .expect("lock")
                    .iter()
                    .any(|allowed| allowed == key)
            }))
        })
    }
}

/// Row policy that hides one named zone.
#[derive(Clone, Default)]
struct HideNamedZone;

impl graphql_orm::graphql::orm::RowPolicy for HideNamedZone {
    fn can_read_row<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a graphql_orm::db::Database,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        _surface: graphql_orm::graphql::orm::EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let Some(zone) = row.downcast_ref::<Zone>() else {
                return Ok(false);
            };
            Ok(entity_name == "Zone"
                && policy_key == Some("zone.read")
                && zone.name != "restricted")
        })
    }

    fn can_write_row<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a graphql_orm::db::Database,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: graphql_orm::graphql::orm::EntityAccessSurface,
        _row: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move { Ok(false) })
    }
}

/// Field policy that refuses one field outright.
#[derive(Clone, Default)]
struct DenyNoteField;

impl graphql_orm::graphql::orm::FieldPolicy for DenyNoteField {
    fn can_read_field<'a>(
        &'a self,
        _ctx: &'a async_graphql::Context<'_>,
        _db: &'a graphql_orm::db::Database,
        _entity_name: &'static str,
        _field_name: &'static str,
        policy_key: Option<&'static str>,
        _record: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move { Ok(policy_key != Some("zone.note.read")) })
    }

    fn can_write_field<'a>(
        &'a self,
        _ctx: &'a async_graphql::Context<'_>,
        _db: &'a graphql_orm::db::Database,
        _entity_name: &'static str,
        _field_name: &'static str,
        _policy_key: Option<&'static str>,
        _record: Option<&'a (dyn std::any::Any + Send + Sync)>,
        _value: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move { Ok(true) })
    }
}

async fn zone_pool() -> sqlx::SqlitePool {
    zone_pool_with_options(SqlitePoolOptions::new()).await
}

async fn zone_pool_with_options(options: SqlitePoolOptions) -> sqlx::SqlitePool {
    let pool = options
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("SQLite test pool");
    sqlx::query("CREATE TABLE zones (id TEXT PRIMARY KEY, name TEXT NOT NULL, note TEXT NOT NULL)")
        .execute(&pool)
        .await
        .expect("create zones");
    for (id, name) in [
        ("zone-1", "north"),
        ("zone-2", "south"),
        ("zone-3", "restricted"),
    ] {
        sqlx::query("INSERT INTO zones (id, name, note) VALUES (?1, ?2, 'note')")
            .bind(id)
            .bind(name)
            .execute(&pool)
            .await
            .expect("seed zone");
    }
    pool
}

fn entities_query(ids: &[&str], selection: &str) -> String {
    let representations = ids
        .iter()
        .map(|id| format!("{{ __typename: \"Zone\", id: \"{id}\" }}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "query {{ _entities(representations: [{representations}]) {{ ... on Zone {{ {selection} }} }} }}"
    )
}

/// Build the zones schema with a caller identity present.
///
/// Generated resolvers default to requiring an authenticated subject when no
/// resolver auth mode is configured, exactly as the single-row read does.
fn zone_schema(database: graphql_orm::db::Database) -> zones::AppSchema {
    zones::schema_builder(database)
        .data(AuthSubject::new("user-1"))
        .finish()
}

fn allowing_policy() -> AllowListEntityPolicy {
    let policy = AllowListEntityPolicy::default();
    policy.allow("zone.read");
    policy
}

#[tokio::test]
async fn representation_hit_resolves_the_owned_entity() {
    let mut database =
        graphql_orm::db::Database::with_entity_policy(zone_pool().await, allowing_policy());
    database.set_row_policy(HideNamedZone);
    let schema = zone_schema(database);

    let response = schema.execute(entities_query(&["zone-1"], "id name")).await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let json = response.data.into_json().expect("json");
    assert_eq!(json["_entities"][0]["name"], "north");
}

#[tokio::test]
async fn missing_row_yields_null_for_that_representation() {
    let mut database =
        graphql_orm::db::Database::with_entity_policy(zone_pool().await, allowing_policy());
    database.set_row_policy(HideNamedZone);
    let schema = zone_schema(database);

    let response = schema
        .execute(entities_query(&["zone-1", "absent", "zone-2"], "id"))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let json = response.data.into_json().expect("json");
    assert_eq!(json["_entities"][0]["id"], "zone-1");
    assert!(json["_entities"][1].is_null(), "a miss resolves to null");
    assert_eq!(json["_entities"][2]["id"], "zone-2");
}

#[tokio::test]
async fn row_policy_denial_yields_null_rather_than_an_error() {
    let mut database =
        graphql_orm::db::Database::with_entity_policy(zone_pool().await, allowing_policy());
    database.set_row_policy(HideNamedZone);
    let schema = zone_schema(database);

    let response = schema
        .execute(entities_query(&["zone-1", "zone-3"], "id"))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let json = response.data.into_json().expect("json");
    assert_eq!(json["_entities"][0]["id"], "zone-1");
    assert!(
        json["_entities"][1].is_null(),
        "a row-policy denial is indistinguishable from a miss"
    );
}

#[tokio::test]
async fn entity_policy_denial_fails_the_whole_fetch() {
    let database = graphql_orm::db::Database::with_entity_policy(
        zone_pool().await,
        AllowListEntityPolicy::default(),
    );
    let schema = zone_schema(database);

    let response = schema
        .execute(entities_query(&["zone-1", "zone-2"], "id"))
        .await;
    assert!(
        !response.errors.is_empty(),
        "an entity-policy denial is an error, not a null"
    );
}

#[tokio::test]
async fn field_policy_denial_on_a_selected_key_neighbour_errors() {
    let mut database =
        graphql_orm::db::Database::with_entity_policy(zone_pool().await, allowing_policy());
    database.set_row_policy(HideNamedZone);
    database.set_field_policy(DenyNoteField);
    let schema = zone_schema(database);

    let denied = schema.execute(entities_query(&["zone-1"], "id note")).await;
    assert!(
        !denied.errors.is_empty(),
        "a field-level policy still runs inside the entity's own field resolvers"
    );
    assert_eq!(denied.errors[0].message, "forbidden");

    let allowed = schema.execute(entities_query(&["zone-1"], "id name")).await;
    assert!(allowed.errors.is_empty(), "{:?}", allowed.errors);
}

#[tokio::test]
async fn unauthenticated_callers_cannot_resolve_an_auth_required_entity() {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("SQLite test pool");
    sqlx::query("CREATE TABLE guarded_zones (id TEXT PRIMARY KEY, name TEXT NOT NULL)")
        .execute(&pool)
        .await
        .expect("create guarded_zones");
    sqlx::query("INSERT INTO guarded_zones (id, name) VALUES ('zone-1', 'north')")
        .execute(&pool)
        .await
        .expect("seed guarded zone");

    let query = "query { _entities(representations: [{ __typename: \"GuardedZone\", id: \"zone-1\" }]) \
                 { ... on GuardedZone { id name } } }";

    let anonymous = guarded::schema_builder(graphql_orm::db::Database::new(pool.clone()))
        .finish()
        .execute(query)
        .await;
    assert_eq!(
        anonymous.errors.first().map(|error| error.message.as_str()),
        Some("unauthenticated"),
        "{:?}",
        anonymous.errors
    );

    let authenticated = guarded::schema_builder(graphql_orm::db::Database::new(pool))
        .data(AuthSubject::new("user-1"))
        .finish()
        .execute(query)
        .await;
    assert!(
        authenticated.errors.is_empty(),
        "{:?}",
        authenticated.errors
    );
}

/// Records each policy and requires the test's step-up marker.
#[derive(Debug, Default)]
struct StepUpRequired(Mutex<Vec<String>>);

struct SteppedUp;

impl AssuranceRequirementEvaluator for StepUpRequired {
    fn enforce(
        &self,
        check: &graphql_orm::graphql::assurance::AssuranceCheck<'_>,
        _actor_class: AssuranceActorClass,
        policy_id: &str,
    ) -> async_graphql::Result<()> {
        self.0.lock().unwrap().push(policy_id.to_owned());
        if check.data_opt::<SteppedUp>().is_some() {
            return Ok(());
        }
        use async_graphql::ErrorExtensions;
        Err(
            async_graphql::Error::new("additional authentication is required")
                .extend_with(|_, extensions| extensions.set("code", "STEP_UP_REQUIRED")),
        )
    }
}

/// Entity resolvers run below `_entities`, so the assurance lookup must use the
/// entity's get-by-id root rather than the context field.
#[tokio::test]
async fn entity_resolvers_enforce_the_single_read_assurance_coordinate() {
    let database =
        graphql_orm::db::Database::with_entity_policy(zone_pool().await, allowing_policy());
    let mut builder = OperationAssuranceRegistry::builder(
        zones::graphql_orm_operation_catalog(),
        AssuranceSchemaConfig::legacy(),
    );
    builder
        .require(
            graphql_orm::graphql::orm::GraphqlOperationKind::Query,
            "zone",
            "read.recent-auth",
        )
        .unwrap();
    let evaluator = Arc::new(StepUpRequired::default());
    let registry = Arc::new(builder.build().unwrap());
    let schema = zones::schema_builder(database)
        .data(AuthSubject::new("user-1"))
        .data(AssuranceEnforcement::new(
            registry.clone(),
            evaluator.clone(),
        ))
        .finish();
    // The Federation SDL parses and every generated mutation root is registered.
    registry.ensure_schema_sdl(&schema.sdl()).unwrap();

    let response = schema.execute(entities_query(&["zone-1"], "id")).await;
    assert_eq!(response.errors.len(), 1, "{:?}", response.data);
    assert_eq!(
        response.errors[0].message,
        "additional authentication is required"
    );
    assert_eq!(evaluator.0.lock().unwrap().as_slice(), ["read.recent-auth"]);
    let direct = schema
        .execute("query { zone(id: \"zone-1\") { id } }")
        .await;
    assert_eq!(direct.errors.len(), 1, "{:?}", direct.data);
    assert_eq!(evaluator.0.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn entity_resolvers_enforce_list_query_assurance_before_reading() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let acquisitions = Arc::new(AtomicUsize::new(0));
    let (opened, reused) = (acquisitions.clone(), acquisitions.clone());
    let pool = zone_pool_with_options(
        SqlitePoolOptions::new()
            .after_connect(move |_, _| {
                opened.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(()) })
            })
            .before_acquire(move |_, _| {
                reused.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(true) })
            }),
    )
    .await;
    let mut database = graphql_orm::db::Database::with_entity_policy(pool, allowing_policy());
    database.set_row_policy(HideNamedZone);
    let mut builder = OperationAssuranceRegistry::builder(
        zones::graphql_orm_operation_catalog(),
        AssuranceSchemaConfig::legacy(),
    );
    builder
        .require(
            graphql_orm::graphql::orm::GraphqlOperationKind::Query,
            "zones",
            "read.recent-auth",
        )
        .unwrap();
    let unclassified = zones::schema_builder(database.clone())
        .data(AuthSubject::new("user-1"))
        .finish();
    let schema = zones::schema_builder(database)
        .data(AuthSubject::new("user-1"))
        .data(AssuranceEnforcement::new(
            Arc::new(builder.build().unwrap()),
            Arc::new(StepUpRequired::default()),
        ))
        .finish();
    let query = entities_query(&["zone-1"], "id");
    let before = acquisitions.load(Ordering::SeqCst);
    let response = schema.execute(&query).await;
    assert_eq!(response.errors.len(), 1, "{response:?}");
    assert_eq!(
        response.errors[0]
            .extensions
            .as_ref()
            .and_then(|ext| ext.get("code")),
        Some(&async_graphql::Value::from("STEP_UP_REQUIRED")),
    );
    assert_eq!(acquisitions.load(Ordering::SeqCst), before);

    for response in [
        schema
            .execute(async_graphql::Request::new(&query).data(SteppedUp))
            .await,
        unclassified.execute(&query).await,
    ] {
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        assert_eq!(
            response.data.into_json().unwrap()["_entities"][0]["id"],
            "zone-1"
        );
    }
    assert!(acquisitions.load(Ordering::SeqCst) > before);
}

/// A classification registered for `Query._entities` itself is enforced too.
#[tokio::test]
async fn entity_resolvers_also_enforce_a_registered_entities_coordinate() {
    let database =
        graphql_orm::db::Database::with_entity_policy(zone_pool().await, allowing_policy());
    let mut builder = OperationAssuranceRegistry::builder(
        zones::graphql_orm_operation_catalog(),
        AssuranceSchemaConfig::legacy(),
    );
    builder
        .register_custom(
            "custom:entities:v1",
            graphql_orm::graphql::orm::GraphqlOperationKind::Query,
            "_entities",
            AssuranceActorClass::Service,
        )
        .unwrap()
        .require(
            graphql_orm::graphql::orm::GraphqlOperationKind::Query,
            "_entities",
            "service.router",
        )
        .unwrap();
    let evaluator = Arc::new(StepUpRequired::default());
    let schema = zones::schema_builder(database)
        .data(AuthSubject::new("user-1"))
        .data(AssuranceEnforcement::new(
            Arc::new(builder.build().unwrap()),
            evaluator.clone(),
        ))
        .finish();

    let response = schema.execute(entities_query(&["zone-1"], "id")).await;
    assert_eq!(response.errors.len(), 1, "{:?}", response.data);
    assert_eq!(evaluator.0.lock().unwrap().as_slice(), ["service.router"]);
}
