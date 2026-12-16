// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
//! Generated relations with explicit asymmetric server-side key pairs (#1018).
//!
//! Covers:
//! 1. Private source binding + public record identifier -> target that retains
//!    its existing public surface, typed filter, and inputs (`side = "source"`).
//! 2. Private source fingerprint (single-key) -> public, already authorized
//!    target column (`side = "source"`).
//! 3. Private source binding -> unreadable target that retains its typed filter
//!    and inputs (`side = "both"`).
//! 4. Inverse: readable source key -> unreadable target binding while target
//!    repository writes still set and update it (`side = "target"`), both
//!    to-one and to-many.
//!
//! SQLite runs directly. PostgreSQL and SQL Server use test-owned containers:
//!
//! ```sh
//! cargo test -p graphql-orm --no-default-features --features postgres --test internal_relation_keys -- --ignored
//! cargo test -p graphql-orm --no-default-features --features mssql --test internal_relation_keys -- --ignored
//! ```

use graphql_orm::async_graphql::SimpleObject;
use graphql_orm::prelude::*;
use serde_json::{Value, json};

#[path = "support/graphql_case.rs"]
mod graphql_case;
use graphql_case::{argument_name as a, field_name as f, resolver_name as r};

#[cfg(feature = "_mssql")]
#[path = "support/owned_mssql.rs"]
mod owned_mssql;
#[cfg(feature = "postgres")]
#[allow(dead_code)]
#[path = "support/owned_postgres.rs"]
mod owned_postgres;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// Target that retains its existing public surface, typed filter and inputs.
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "asymmetric_public_targets",
        plural = "AsymmetricPublicTargets",
        read_policy = "asymmetric.public_target.read",
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "asymmetric_public_targets",
        plural = "AsymmetricPublicTargets",
        read_policy = "asymmetric.public_target.read",
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "asymmetric_public_targets",
        plural = "AsymmetricPublicTargets",
        read_policy = "asymmetric.public_target.read",
        default_sort = "id ASC"
    )
)]
pub struct AsymmetricPublicTarget {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    pub binding: String,
    #[filterable(type = "string")]
    pub fingerprint: String,
    #[filterable(type = "string")]
    #[graphql_orm(read_policy = "asymmetric.target.label")]
    pub label: String,
    pub blocked: bool,
}

/// Target whose binding stays off public projections while retaining its typed
/// filter and write inputs (`read = false` on a derive-owned GraphQL object).
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "asymmetric_filtered_targets",
        plural = "AsymmetricFilteredTargets",
        read_policy = "asymmetric.filtered_target.read",
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "asymmetric_filtered_targets",
        plural = "AsymmetricFilteredTargets",
        read_policy = "asymmetric.filtered_target.read",
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "asymmetric_filtered_targets",
        plural = "AsymmetricFilteredTargets",
        read_policy = "asymmetric.filtered_target.read",
        default_sort = "id ASC"
    )
)]
pub struct AsymmetricFilteredTarget {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[graphql_orm(read = false, filter = "public")]
    #[filterable(type = "string")]
    pub binding: String,
    #[filterable(type = "string")]
    pub label: String,
    pub blocked: bool,
}

/// Source storing internal binding and internal fingerprint fields.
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
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "asymmetric_observations",
        plural = "AsymmetricObservations",
        read_policy = "asymmetric.observation.read",
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "asymmetric_observations",
        plural = "AsymmetricObservations",
        read_policy = "asymmetric.observation.read",
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "asymmetric_observations",
        plural = "AsymmetricObservations",
        read_policy = "asymmetric.observation.read",
        default_sort = "id ASC"
    )
)]
pub struct AsymmetricObservation {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    pub record_id: Option<String>,
    #[graphql(skip)]
    #[graphql_orm(private)]
    pub binding: String,
    #[graphql(skip)]
    #[graphql_orm(private)]
    pub fingerprint: Option<String>,
    #[graphql(skip)]
    #[serde(default)]
    #[relation(
        target = "AsymmetricPublicTarget",
        from = ["record_id", "binding"],
        to = ["id", "binding"],
        internal_key(from = "binding", to = "binding", side = "source"),
        emit_fk = false
    )]
    pub record: Option<AsymmetricPublicTarget>,
    #[graphql(skip)]
    #[serde(default)]
    #[relation(
        target = "AsymmetricPublicTarget",
        from = "fingerprint",
        to = "fingerprint",
        internal_key(from = "fingerprint", to = "fingerprint", side = "source"),
        emit_fk = false
    )]
    pub by_fingerprint: Option<AsymmetricPublicTarget>,
    #[graphql(skip)]
    #[serde(default)]
    #[relation(
        target = "AsymmetricFilteredTarget",
        from = ["record_id", "binding"],
        to = ["id", "binding"],
        internal_key(from = "binding", to = "binding", side = "both"),
        emit_fk = false
    )]
    pub filtered_record: Option<AsymmetricFilteredTarget>,
}

/// Inverse target: binding stays unreadable and off GraphQL projections while
/// target repository writes still create and update it.
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "asymmetric_repo_targets",
        plural = "AsymmetricRepoTargets",
        read_policy = "asymmetric.repo_target.read",
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "asymmetric_repo_targets",
        plural = "AsymmetricRepoTargets",
        read_policy = "asymmetric.repo_target.read",
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "asymmetric_repo_targets",
        plural = "AsymmetricRepoTargets",
        read_policy = "asymmetric.repo_target.read",
        default_sort = "id ASC"
    )
)]
pub struct AsymmetricRepoTarget {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[graphql(skip)]
    #[graphql_orm(private)]
    pub binding: String,
    #[filterable(type = "string")]
    #[sortable]
    #[graphql_orm(read_policy = "asymmetric.target.label")]
    pub label: String,
    pub blocked: bool,
}

/// Inverse source: key is readable on the source while target binding stays unreadable.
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
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "asymmetric_readable_sources",
        plural = "AsymmetricReadableSources",
        read_policy = "asymmetric.readable_source.read",
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "asymmetric_readable_sources",
        plural = "AsymmetricReadableSources",
        read_policy = "asymmetric.readable_source.read",
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "asymmetric_readable_sources",
        plural = "AsymmetricReadableSources",
        read_policy = "asymmetric.readable_source.read",
        default_sort = "id ASC"
    )
)]
pub struct AsymmetricReadableSource {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    pub target_id: Option<String>,
    #[filterable(type = "string")]
    pub binding: String,
    #[graphql(skip)]
    #[serde(default)]
    #[relation(
        target = "AsymmetricRepoTarget",
        from = ["target_id", "binding"],
        to = ["id", "binding"],
        internal_key(from = "binding", to = "binding", side = "target"),
        emit_fk = false
    )]
    pub target: Option<AsymmetricRepoTarget>,
    #[graphql(skip)]
    #[serde(default)]
    #[relation(
        target = "AsymmetricRepoTarget",
        from = ["binding"],
        to = ["binding"],
        internal_key(from = "binding", to = "binding", side = "target"),
        multiple,
        emit_fk = false
    )]
    pub targets_in_binding: Vec<AsymmetricRepoTarget>,
}

#[cfg(feature = "sqlite")]
graphql_orm::schema_roots!(
    backend: "sqlite",
    client_metadata: true,
    entities: [
        AsymmetricPublicTarget,
        AsymmetricFilteredTarget,
        AsymmetricObservation,
        AsymmetricRepoTarget,
        AsymmetricReadableSource
    ]
);
#[cfg(feature = "postgres")]
graphql_orm::schema_roots!(
    backend: "postgres",
    client_metadata: true,
    entities: [
        AsymmetricPublicTarget,
        AsymmetricFilteredTarget,
        AsymmetricObservation,
        AsymmetricRepoTarget,
        AsymmetricReadableSource
    ]
);
#[cfg(feature = "_mssql")]
graphql_orm::schema_roots!(
    backend: "mssql",
    schema_policy: "external_writable",
    client_metadata: true,
    entities: [
        AsymmetricPublicTarget,
        AsymmetricFilteredTarget,
        AsymmetricObservation,
        AsymmetricRepoTarget,
        AsymmetricReadableSource
    ]
);

#[cfg(feature = "sqlite")]
type Backend = SqliteBackend;
#[cfg(feature = "postgres")]
type Backend = PostgresBackend;
#[cfg(feature = "_mssql")]
type Backend = MssqlBackend;

const PART_A: &str = "partition-alpha";
const PART_B: &str = "partition-beta";

#[derive(Clone, Debug)]
struct Caller {
    /// Allowed partition bindings; `"both"` admits both partitions.
    scope: &'static str,
    allow_source: bool,
    allow_target: bool,
    allow_label: bool,
    residual_row_policy: bool,
}

impl Caller {
    fn both() -> Self {
        Self {
            scope: "both",
            allow_source: true,
            allow_target: true,
            allow_label: true,
            residual_row_policy: false,
        }
    }

    fn allows_binding(&self, binding: &str) -> bool {
        match self.scope {
            "both" => binding == PART_A || binding == PART_B,
            "a" => binding == PART_A,
            "b" => binding == PART_B,
            _ => false,
        }
    }
}

struct AsymmetricEntityPolicy;

impl EntityPolicy<Backend> for AsymmetricEntityPolicy {
    fn can_access_entity<'a>(
        &'a self,
        ctx: Option<&'a graphql_orm::async_graphql::Context<'_>>,
        _db: &'a Database<Backend>,
        entity: &'static str,
        _policy: Option<&'static str>,
        kind: EntityAccessKind,
        _surface: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, graphql_orm::async_graphql::Result<bool>> {
        Box::pin(async move {
            let Some(ctx) = ctx else {
                return Ok(true);
            };
            let caller = ctx.data_unchecked::<Caller>();
            if kind != EntityAccessKind::Read {
                return Ok(true);
            }
            let is_source = matches!(entity, "AsymmetricObservation" | "AsymmetricReadableSource");
            Ok(if is_source {
                caller.allow_source
            } else {
                caller.allow_target
            })
        })
    }
}

struct AsymmetricRowPolicy;

fn target_visibility_predicate<T: Entity + 'static>(
    scope: &str,
) -> graphql_orm::async_graphql::Result<ReadPredicate> {
    let unblocked =
        ReadPredicate::column::<Backend, T>("blocked", ReadPredicateOp::Eq, SqlValue::Bool(false))?;
    let binding_eq = |value: &str| {
        ReadPredicate::column::<Backend, T>(
            "binding",
            ReadPredicateOp::Eq,
            SqlValue::String(value.to_owned()),
        )
    };
    let scoped = match scope {
        "both" => binding_eq(PART_A)?.or(binding_eq(PART_B)?)?,
        "a" => binding_eq(PART_A)?,
        "b" => binding_eq(PART_B)?,
        _ => binding_eq("__never__")?,
    };
    unblocked.and(scoped)
}

impl RowPolicy<Backend> for AsymmetricRowPolicy {
    fn read_visibility<'a>(
        &'a self,
        ctx: Option<&'a graphql_orm::async_graphql::Context<'_>>,
        _db: &'a Database<Backend>,
        entity: &'static str,
        _policy: Option<&'static str>,
        _surface: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<
        'a,
        graphql_orm::async_graphql::Result<ReadVisibility>,
    > {
        Box::pin(async move {
            let Some(ctx) = ctx else {
                return Ok(ReadVisibility::Unrestricted);
            };
            let caller = ctx.data_unchecked::<Caller>();
            if matches!(entity, "AsymmetricObservation" | "AsymmetricReadableSource") {
                return Ok(ReadVisibility::Unrestricted);
            }
            if caller.residual_row_policy {
                return Ok(ReadVisibility::CallbackOnly);
            }
            let predicate = match entity {
                "AsymmetricPublicTarget" => {
                    target_visibility_predicate::<AsymmetricPublicTarget>(caller.scope)?
                }
                "AsymmetricFilteredTarget" => {
                    target_visibility_predicate::<AsymmetricFilteredTarget>(caller.scope)?
                }
                "AsymmetricRepoTarget" => {
                    target_visibility_predicate::<AsymmetricRepoTarget>(caller.scope)?
                }
                _ => return Ok(ReadVisibility::Unrestricted),
            };
            Ok(ReadVisibility::Complete(predicate))
        })
    }

    fn can_read_row<'a>(
        &'a self,
        ctx: Option<&'a graphql_orm::async_graphql::Context<'_>>,
        _db: &'a Database<Backend>,
        entity: &'static str,
        _policy: Option<&'static str>,
        _surface: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, graphql_orm::async_graphql::Result<bool>> {
        Box::pin(async move {
            let Some(ctx) = ctx else {
                return Ok(true);
            };
            let caller = ctx.data_unchecked::<Caller>();
            match entity {
                "AsymmetricPublicTarget" => {
                    let row = row.downcast_ref::<AsymmetricPublicTarget>().unwrap();
                    Ok(!row.blocked && caller.allows_binding(&row.binding))
                }
                "AsymmetricFilteredTarget" => {
                    let row = row.downcast_ref::<AsymmetricFilteredTarget>().unwrap();
                    Ok(!row.blocked && caller.allows_binding(&row.binding))
                }
                "AsymmetricRepoTarget" => {
                    let row = row.downcast_ref::<AsymmetricRepoTarget>().unwrap();
                    Ok(!row.blocked && caller.allows_binding(&row.binding))
                }
                _ => Ok(true),
            }
        })
    }

    fn can_write_row<'a>(
        &'a self,
        _ctx: Option<&'a graphql_orm::async_graphql::Context<'_>>,
        _db: &'a Database<Backend>,
        _entity: &'static str,
        _policy: Option<&'static str>,
        _surface: EntityAccessSurface,
        _row: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, graphql_orm::async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

struct AsymmetricFieldPolicy;

impl FieldPolicy<Backend> for AsymmetricFieldPolicy {
    fn can_read_field<'a>(
        &'a self,
        ctx: &'a graphql_orm::async_graphql::Context<'_>,
        _db: &'a Database<Backend>,
        _entity: &'static str,
        _field: &'static str,
        policy: Option<&'static str>,
        _row: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, graphql_orm::async_graphql::Result<bool>> {
        Box::pin(async move {
            let caller = ctx.data_unchecked::<Caller>();
            Ok(policy != Some("asymmetric.target.label") || caller.allow_label)
        })
    }

    fn can_write_field<'a>(
        &'a self,
        _ctx: &'a graphql_orm::async_graphql::Context<'_>,
        _db: &'a Database<Backend>,
        _entity: &'static str,
        _field: &'static str,
        _policy: Option<&'static str>,
        _current: Option<&'a (dyn std::any::Any + Send + Sync)>,
        _next: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, graphql_orm::async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

struct Fixture {
    db: Database<Backend>,
    #[cfg(feature = "postgres")]
    owner: owned_postgres::OwnedPostgres,
    #[cfg(feature = "_mssql")]
    owner: owned_mssql::OwnedSqlServer,
}

impl Fixture {
    fn finish(self) -> TestResult {
        #[cfg(feature = "postgres")]
        {
            let Self { db, mut owner } = self;
            drop(db);
            owner.cleanup()?;
        }
        #[cfg(feature = "_mssql")]
        {
            let Self { db, mut owner } = self;
            drop(db);
            owner.cleanup()?;
        }
        Ok(())
    }
}

async fn fixture() -> TestResult<Fixture> {
    #[cfg(feature = "sqlite")]
    let db = {
        let pool = graphql_orm::sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await?;
        Database::<SqliteBackend>::new(pool)
    };
    #[cfg(feature = "postgres")]
    let (db, owner) = {
        let owner = owned_postgres::OwnedPostgres::start("internal-relation-keys")?;
        let pool = graphql_orm::sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&owner.url)
            .await?;
        (Database::<PostgresBackend>::new(pool), owner)
    };
    #[cfg(feature = "_mssql")]
    let (db, owner) = {
        let owner = owned_mssql::OwnedSqlServer::start().await?;
        owned_mssql::execute_batch(
            &owner.connection_string,
            "CREATE TABLE [asymmetric_public_targets] (
                [id] NVARCHAR(128) NOT NULL PRIMARY KEY,
                [binding] NVARCHAR(128) NOT NULL,
                [fingerprint] NVARCHAR(128) NOT NULL,
                [label] NVARCHAR(256) NOT NULL,
                [blocked] BIT NOT NULL
            );
            CREATE TABLE [asymmetric_filtered_targets] (
                [id] NVARCHAR(128) NOT NULL PRIMARY KEY,
                [binding] NVARCHAR(128) NOT NULL,
                [label] NVARCHAR(256) NOT NULL,
                [blocked] BIT NOT NULL
            );
            CREATE TABLE [asymmetric_observations] (
                [id] NVARCHAR(128) NOT NULL PRIMARY KEY,
                [record_id] NVARCHAR(128) NULL,
                [binding] NVARCHAR(128) NOT NULL,
                [fingerprint] NVARCHAR(128) NULL
            );
            CREATE TABLE [asymmetric_repo_targets] (
                [id] NVARCHAR(128) NOT NULL PRIMARY KEY,
                [binding] NVARCHAR(128) NOT NULL,
                [label] NVARCHAR(256) NOT NULL,
                [blocked] BIT NOT NULL
            );
            CREATE TABLE [asymmetric_readable_sources] (
                [id] NVARCHAR(128) NOT NULL PRIMARY KEY,
                [target_id] NVARCHAR(128) NULL,
                [binding] NVARCHAR(128) NOT NULL
            );",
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

    #[cfg(not(feature = "_mssql"))]
    create_tables(&db).await?;
    seed_data(&db).await?;

    Ok(Fixture {
        db,
        #[cfg(any(feature = "postgres", feature = "_mssql"))]
        owner,
    })
}

#[cfg(not(feature = "_mssql"))]
async fn create_tables(db: &Database<Backend>) -> TestResult {
    let plan = db
        .schema()
        .plan_migration_to_entities(
            "internal-keys",
            "create asymmetric relation fixtures",
            &[
                AsymmetricPublicTarget::metadata(),
                AsymmetricFilteredTarget::metadata(),
                AsymmetricObservation::metadata(),
                AsymmetricRepoTarget::metadata(),
                AsymmetricReadableSource::metadata(),
            ],
        )
        .await?;
    db.schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await?;
    Ok(())
}

async fn seed_data(db: &Database<Backend>) -> TestResult {
    // Public targets in two distinct partitions plus one row-blocked target.
    for (id, binding, fingerprint, label, blocked) in [
        ("rec-a", PART_A, "fp-alpha-1", "Alpha Record", false),
        ("rec-b", PART_B, "fp-beta-1", "Beta Record", false),
        ("rec-hidden", PART_A, "fp-hidden", "Hidden Record", true),
    ] {
        AsymmetricPublicTarget::insert(
            db,
            CreateAsymmetricPublicTargetInput {
                id: id.into(),
                binding: binding.into(),
                fingerprint: fingerprint.into(),
                label: label.into(),
                blocked,
            },
        )
        .await?;
        AsymmetricFilteredTarget::insert(
            db,
            CreateAsymmetricFilteredTargetInput {
                id: id.into(),
                binding: binding.into(),
                label: label.into(),
                blocked,
            },
        )
        .await?;
    }

    // Observations:
    // - obs-match: same partition (PART_A) and matching fingerprint
    // - obs-cross: points to rec-b (PART_B) while carrying internal binding PART_A (must be excluded!)
    // - obs-missing: points to non-existent record and unmatched fingerprint
    // - obs-hidden: same partition (PART_A), target hidden by row visibility
    // - obs-null: null record_id and null fingerprint
    for (id, record_id, binding, fingerprint) in [
        ("obs-1-match", Some("rec-a"), PART_A, Some("fp-alpha-1")),
        ("obs-2-cross", Some("rec-b"), PART_A, Some("fp-beta-1")),
        (
            "obs-3-missing",
            Some("rec-absent"),
            PART_A,
            Some("fp-absent"),
        ),
        (
            "obs-4-hidden",
            Some("rec-hidden"),
            PART_A,
            Some("fp-hidden"),
        ),
        ("obs-5-null", None, PART_A, None),
    ] {
        AsymmetricObservation::insert(
            db,
            CreateAsymmetricObservationInput {
                id: id.into(),
                record_id: record_id.map(str::to_owned),
                binding: binding.into(),
                fingerprint: fingerprint.map(str::to_owned),
            },
        )
        .await?;
    }

    // Inverse targets: created and updated through the repository write API while
    // `binding` stays unreadable and off every public GraphQL surface.
    for (id, binding, label, blocked) in [
        ("rt-a1", PART_A, "Alpha 1", false),
        ("rt-a2", "temporary-binding", "Alpha 2", false),
        ("rt-b1", PART_B, "Beta 1", false),
        ("rt-hidden", PART_A, "Hidden Repo Target", true),
    ] {
        AsymmetricRepoTarget::insert(
            db,
            CreateAsymmetricRepoTargetInput {
                id: id.into(),
                binding: binding.into(),
                label: label.into(),
                blocked,
            },
        )
        .await?;
    }
    // Verify repository update can also set the unreadable binding column.
    AsymmetricRepoTarget::update_by_id(
        db,
        &"rt-a2".to_owned(),
        UpdateAsymmetricRepoTargetInput {
            binding: Some(PART_A.to_owned()),
            label: None,
            blocked: None,
        },
    )
    .await?;

    // Readable sources joining to the unreadable target binding.
    for (id, target_id, binding) in [
        ("rs-1-match", Some("rt-a1"), PART_A),
        ("rs-2-cross", Some("rt-b1"), PART_A),
        ("rs-3-missing", Some("rt-absent"), PART_A),
        ("rs-4-hidden", Some("rt-hidden"), PART_A),
        ("rs-5-beta", Some("rt-b1"), PART_B),
    ] {
        AsymmetricReadableSource::insert(
            db,
            CreateAsymmetricReadableSourceInput {
                id: id.into(),
                target_id: target_id.map(str::to_owned),
                binding: binding.into(),
            },
        )
        .await?;
    }

    Ok(())
}

fn configured(base: &Database<Backend>, mode: AuthorizationMode) -> Database<Backend> {
    let mut db = base
        .clone()
        .with_authorization_mode(mode)
        .with_authorized_scan_config(AuthorizedScanConfig::new([9; 32], 8, 64));
    db.set_entity_policy(AsymmetricEntityPolicy);
    db.set_row_policy(AsymmetricRowPolicy);
    db.set_field_policy(AsymmetricFieldPolicy);
    db
}

fn build_schema(
    db: Database<Backend>,
    direct: bool,
) -> graphql_orm::async_graphql::Schema<
    QueryRoot,
    MutationRoot,
    graphql_orm::async_graphql::EmptySubscription,
> {
    let builder = graphql_orm::async_graphql::Schema::build(
        QueryRoot::default(),
        MutationRoot::default(),
        graphql_orm::async_graphql::EmptySubscription,
    )
    .extension(graphql_orm::graphql::input_validation::GeneratedInputValidation)
    .data(db.clone());
    if direct {
        builder.finish()
    } else {
        builder
            .data(graphql_orm::graphql::loaders::relation_data_loader::<
                AsymmetricPublicTarget,
                Backend,
            >(db.clone()))
            .data(graphql_orm::graphql::loaders::relation_data_loader::<
                AsymmetricFilteredTarget,
                Backend,
            >(db.clone()))
            .data(graphql_orm::graphql::loaders::relation_data_loader::<
                AsymmetricRepoTarget,
                Backend,
            >(db))
            .finish()
    }
}

async fn run_query(
    db: &Database<Backend>,
    direct: bool,
    caller: Caller,
    query: &str,
) -> graphql_orm::async_graphql::Response {
    build_schema(db.clone(), direct)
        .execute(
            graphql_orm::async_graphql::Request::new(query)
                .data(graphql_orm::graphql::auth::AuthSubject::new(caller.scope))
                .data(caller),
        )
        .await
}

async fn verify_asymmetric_joins_and_parity(base: &Database<Backend>) -> TestResult {
    let modes = [
        AuthorizationMode::LegacyPermissive,
        AuthorizationMode::DeclaredPoliciesRequired,
        AuthorizationMode::ExplicitPolicyForAllExposedOperations,
    ];
    for mode in modes {
        let db = configured(base, mode);
        for residual in [false, true] {
            let mut caller = Caller::both();
            caller.residual_row_policy = residual;

            // 1. Source-internal (`side = "source"` + `side = "both"`) complete-tuple join
            //    and single-key fingerprint join. Caller is authorized for BOTH PART_A and PART_B,
            //    yet obs-2-cross (record_id = rec-b, binding = PART_A) MUST resolve to null for
            //    both `record` and `filteredRecord`!
            let obs_query = format!(
                "{{ {} {{ edges {{ node {{ {} {} {{ {} {} }} {} {{ {} {} }} {} {{ {} {} }} }} }} }} }}",
                r("asymmetricObservations"),
                f("id"),
                f("record"),
                f("id"),
                f("label"),
                f("byFingerprint"),
                f("id"),
                f("label"),
                f("filteredRecord"),
                f("id"),
                f("label"),
            );
            let batched = run_query(&db, false, caller.clone(), &obs_query).await;
            let direct = run_query(&db, true, caller.clone(), &obs_query).await;
            assert!(
                batched.errors.is_empty(),
                "mode={mode:?} residual={residual}: {:?}",
                batched.errors
            );
            assert!(
                direct.errors.is_empty(),
                "mode={mode:?} residual={residual}: {:?}",
                direct.errors
            );
            let batched_json = batched.data.into_json()?;
            let direct_json = direct.data.into_json()?;
            assert_eq!(
                batched_json, direct_json,
                "batched vs direct parity mismatch (observations, mode={mode:?}, residual={residual})"
            );

            let edges = batched_json[r("asymmetricObservations")]["edges"]
                .as_array()
                .ok_or("missing observation edges")?;
            let summary: Vec<_> = edges
                .iter()
                .map(|edge| {
                    let node = &edge["node"];
                    (
                        node[f("id")].as_str().unwrap_or_default().to_owned(),
                        node[f("record")][f("id")].as_str().map(str::to_owned),
                        node[f("byFingerprint")][f("id")]
                            .as_str()
                            .map(str::to_owned),
                        node[f("filteredRecord")][f("id")]
                            .as_str()
                            .map(str::to_owned),
                    )
                })
                .collect();
            assert_eq!(
                summary,
                vec![
                    (
                        "obs-1-match".into(),
                        Some("rec-a".into()),
                        Some("rec-a".into()),
                        Some("rec-a".into()),
                    ),
                    // Caller IS authorized for rec-b (as byFingerprint proves!),
                    // yet the complete tuple `(rec-b, PART_A)` excludes rec-b!
                    ("obs-2-cross".into(), None, Some("rec-b".into()), None,),
                    ("obs-3-missing".into(), None, None, None),
                    ("obs-4-hidden".into(), None, None, None),
                    ("obs-5-null".into(), None, None, None),
                ],
                "mode={mode:?} residual={residual}"
            );

            // 2. Inverse (`side = "target"`): readable source -> unreadable repo-writable target.
            //    Both to-one and to-many with pagination/filtering/ordering.
            let inv_query = format!(
                "{{ {} {{ edges {{ node {{ {} {} {} {{ {} {} }} {}({}: {{ {}: {{ eq: \"Alpha 2\" }} }}, {}: {{ limit: 5, offset: 0 }}) {{ edges {{ node {{ {} {} }} }} pageInfo {{ totalCount hasNextPage hasPreviousPage }} }} }} }} }} }}",
                r("asymmetricReadableSources"),
                f("id"),
                f("binding"),
                f("target"),
                f("id"),
                f("label"),
                f("targetsInBinding"),
                a("where"),
                f("label"),
                a("page"),
                f("id"),
                f("label"),
            );
            let batched = run_query(&db, false, caller.clone(), &inv_query).await;
            let direct = run_query(&db, true, caller.clone(), &inv_query).await;
            assert!(
                batched.errors.is_empty(),
                "mode={mode:?} residual={residual}: {:?}",
                batched.errors
            );
            assert!(
                direct.errors.is_empty(),
                "mode={mode:?} residual={residual}: {:?}",
                direct.errors
            );
            let batched_json = batched.data.into_json()?;
            let direct_json = direct.data.into_json()?;
            assert_eq!(
                batched_json, direct_json,
                "batched vs direct parity mismatch (inverse, mode={mode:?}, residual={residual})"
            );

            let inv_edges = batched_json[r("asymmetricReadableSources")]["edges"]
                .as_array()
                .ok_or("missing readable source edges")?;
            let inv_summary: Vec<_> = inv_edges
                .iter()
                .map(|edge| {
                    let node = &edge["node"];
                    let many_ids: Vec<String> = node[f("targetsInBinding")]["edges"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|e| e["node"][f("id")].as_str().unwrap().to_owned())
                        .collect();
                    let total = node[f("targetsInBinding")]["pageInfo"]["totalCount"]
                        .as_i64()
                        .unwrap();
                    (
                        node[f("id")].as_str().unwrap().to_owned(),
                        node[f("target")][f("id")].as_str().map(str::to_owned),
                        many_ids,
                        total,
                    )
                })
                .collect();
            assert_eq!(
                inv_summary,
                vec![
                    (
                        "rs-1-match".into(),
                        Some("rt-a1".into()),
                        vec!["rt-a2".into()],
                        1
                    ),
                    // Cross-partition target rt-b1 excluded by exact tuple `(rt-b1, PART_A)`,
                    // even though rs-5-beta proves caller is authorized to read rt-b1!
                    ("rs-2-cross".into(), None, vec!["rt-a2".into()], 1),
                    ("rs-3-missing".into(), None, vec!["rt-a2".into()], 1),
                    ("rs-4-hidden".into(), None, vec!["rt-a2".into()], 1),
                    ("rs-5-beta".into(), Some("rt-b1".into()), vec![], 0),
                ],
                "mode={mode:?} residual={residual}"
            );

            // Verify un-filtered to-many with page window (limit = 1, offset = 0) & parity
            // across both partitions (including rt-a2 updated via repository write API).
            let paged_query = format!(
                "{{ {}({}: \"rs-1-match\") {{ {}({}: {{ {}: DESC }}, {}: {{ limit: 1, offset: 0 }}) {{ edges {{ node {{ {} }} }} pageInfo {{ totalCount hasNextPage hasPreviousPage }} }} }} }}",
                r("asymmetricReadableSource"),
                a("id"),
                f("targetsInBinding"),
                a("orderBy"),
                f("id"),
                a("page"),
                f("id"),
            );
            let batched = run_query(&db, false, caller.clone(), &paged_query).await;
            let direct = run_query(&db, true, caller.clone(), &paged_query).await;
            assert!(batched.errors.is_empty(), "{:?}", batched.errors);
            assert!(direct.errors.is_empty(), "{:?}", direct.errors);
            let batched_json = batched.data.into_json()?;
            let direct_json = direct.data.into_json()?;
            assert_eq!(batched_json, direct_json, "paged to-many parity mismatch");
            let conn = &batched_json[r("asymmetricReadableSource")][f("targetsInBinding")];
            assert_eq!(conn["edges"][0]["node"][f("id")], "rt-a2");
            assert_eq!(conn["pageInfo"]["totalCount"], 2);
            assert_eq!(conn["pageInfo"]["hasNextPage"], true);
            assert_eq!(conn["pageInfo"]["hasPreviousPage"], false);

            // Unauthorized scope on to-many: caller scoped to PART_B querying a PART_A source
            // sees an empty connection with totalCount = 0, hasNextPage = false, and no errors.
            let mut scope_b_caller = Caller::both();
            scope_b_caller.scope = "b";
            scope_b_caller.residual_row_policy = residual;
            let batched_unauth = run_query(&db, false, scope_b_caller.clone(), &paged_query).await;
            let direct_unauth = run_query(&db, true, scope_b_caller, &paged_query).await;
            assert!(
                batched_unauth.errors.is_empty(),
                "mode={mode:?} residual={residual}: {:?}",
                batched_unauth.errors
            );
            assert!(
                direct_unauth.errors.is_empty(),
                "mode={mode:?} residual={residual}: {:?}",
                direct_unauth.errors
            );
            let batched_unauth_json = batched_unauth.data.into_json()?;
            let direct_unauth_json = direct_unauth.data.into_json()?;
            assert_eq!(
                batched_unauth_json, direct_unauth_json,
                "unauthorized to-many parity mismatch (mode={mode:?} residual={residual})"
            );
            let unauth_conn =
                &batched_unauth_json[r("asymmetricReadableSource")][f("targetsInBinding")];
            assert_eq!(unauth_conn["edges"].as_array().unwrap().len(), 0);
            assert_eq!(unauth_conn["pageInfo"]["totalCount"], 0);
            assert_eq!(unauth_conn["pageInfo"]["hasNextPage"], false);
            assert_eq!(unauth_conn["pageInfo"]["hasPreviousPage"], false);
        }

        // 3. Absence equivalence: missing, cross-partition mismatch, and row-hidden
        //    must return identical `(data, errors)` for single-item lookups.
        for direct in [false, true] {
            let mut results = Vec::new();
            for id in ["obs-2-cross", "obs-3-missing", "obs-4-hidden"] {
                let query = format!(
                    "{{ {}({}: \"{id}\") {{ {} {{ {} }} }} }}",
                    r("asymmetricObservation"),
                    a("id"),
                    f("record"),
                    f("id"),
                );
                let resp = run_query(&db, direct, Caller::both(), &query).await;
                results.push((resp.data.into_json()?, resp.errors.len()));
            }
            assert_eq!(
                results[0],
                (
                    json!({ r("asymmetricObservation"): { f("record"): null } }),
                    0
                )
            );
            assert_eq!(
                results[0], results[1],
                "mismatch vs missing diverged (direct={direct})"
            );
            assert_eq!(
                results[0], results[2],
                "mismatch vs row-hidden diverged (direct={direct})"
            );
        }

        // 4. Entity-level and field-level authorization are reapplied on both entities.
        for direct in [false, true] {
            // Source entity denied -> root query FORBIDDEN.
            let mut source_denied = Caller::both();
            source_denied.allow_source = false;
            let resp = run_query(
                &db,
                direct,
                source_denied,
                &format!(
                    "{{ {}({}: \"obs-1-match\") {{ {} }} }}",
                    r("asymmetricObservation"),
                    a("id"),
                    f("id"),
                ),
            )
            .await;
            assert!(!resp.errors.is_empty());
            assert_eq!(resp.errors[0].message, "forbidden");

            // Target entity denied -> relation FORBIDDEN, never naming internal key.
            let mut target_denied = Caller::both();
            target_denied.allow_target = false;
            let resp = run_query(
                &db,
                direct,
                target_denied,
                &format!(
                    "{{ {}({}: \"obs-1-match\") {{ {} {} {{ {} }} }} }}",
                    r("asymmetricObservation"),
                    a("id"),
                    f("id"),
                    f("record"),
                    f("id"),
                ),
            )
            .await;
            assert!(!resp.errors.is_empty());
            assert_eq!(resp.errors[0].message, "forbidden");
            let serialized_error = serde_json::to_string(&resp.errors)?;
            assert!(
                !serialized_error.to_ascii_lowercase().contains("binding"),
                "error payload leaked internal key name: {serialized_error}"
            );
            assert!(
                !serialized_error.contains(PART_A) && !serialized_error.contains(PART_B),
                "error payload leaked internal key value: {serialized_error}"
            );

            // Target field read policy denied -> FORBIDDEN on selected field.
            let mut field_denied = Caller::both();
            field_denied.allow_label = false;
            let resp = run_query(
                &db,
                direct,
                field_denied,
                &format!(
                    "{{ {}({}: \"rs-1-match\") {{ {} {} {{ {} {} }} }} }}",
                    r("asymmetricReadableSource"),
                    a("id"),
                    f("id"),
                    f("target"),
                    f("id"),
                    f("label"),
                ),
            )
            .await;
            assert!(!resp.errors.is_empty());
            assert_eq!(resp.errors[0].message, "forbidden");
        }
    }

    Ok(())
}

async fn verify_retained_surfaces_and_hidden_projections(base: &Database<Backend>) -> TestResult {
    let db = configured(base, AuthorizationMode::default());
    let schema = build_schema(db.clone(), false);
    let sdl = schema.sdl();

    // 1. Public target retains its typed filter on `binding` and `fingerprint`.
    let filter_query = format!(
        "{{ {}({}: {{ {}: {{ eq: \"{PART_A}\" }} }}) {{ edges {{ node {{ {} {} {} }} }} }} }}",
        r("asymmetricPublicTargets"),
        a("where"),
        f("binding"),
        f("id"),
        f("binding"),
        f("fingerprint"),
    );
    let resp = run_query(&db, false, Caller::both(), &filter_query).await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    let data = resp.data.into_json()?;
    assert_eq!(
        data[r("asymmetricPublicTargets")]["edges"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        data[r("asymmetricPublicTargets")]["edges"][0]["node"][f("id")],
        "rec-a"
    );

    // 2. Hidden-filtered target retains its typed filter on `binding` while
    //    keeping `binding` off its public GraphQL object projection!
    let hidden_filter_query = format!(
        "{{ {}({}: {{ {}: {{ eq: \"{PART_B}\" }} }}) {{ edges {{ node {{ {} {} }} }} }} }}",
        r("asymmetricFilteredTargets"),
        a("where"),
        f("binding"),
        f("id"),
        f("label"),
    );
    let resp = run_query(&db, false, Caller::both(), &hidden_filter_query).await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    let data = resp.data.into_json()?;
    assert_eq!(
        data[r("asymmetricFilteredTargets")]["edges"][0]["node"][f("id")],
        "rec-b"
    );

    // 3. Selecting internal fields on their internal side is rejected by GraphQL schema validation.
    for rejected in [
        format!(
            "{{ {} {{ edges {{ node {{ {} }} }} }} }}",
            r("asymmetricObservations"),
            f("binding")
        ),
        format!(
            "{{ {} {{ edges {{ node {{ {} }} }} }} }}",
            r("asymmetricObservations"),
            f("fingerprint")
        ),
        format!(
            "{{ {} {{ edges {{ node {{ {} }} }} }} }}",
            r("asymmetricFilteredTargets"),
            f("binding")
        ),
        format!(
            "{{ {} {{ edges {{ node {{ {} }} }} }} }}",
            r("asymmetricRepoTargets"),
            f("binding")
        ),
    ] {
        let resp = run_query(&db, false, Caller::both(), &rejected).await;
        assert!(
            !resp.errors.is_empty(),
            "internal field accepted: {rejected}\nSDL:\n{sdl}"
        );
        assert_eq!(resp.data.into_json()?, Value::Null);
    }

    // 3b. Verify SDL omits internal members from internal sides' object, filter, order, and input types.
    let sdl_field_names = |header: &str| -> Vec<String> {
        let start = sdl
            .find(header)
            .unwrap_or_else(|| panic!("missing SDL block `{header}` in:\n{sdl}"));
        let rest = &sdl[start + header.len()..];
        let end = rest.find("\n}").unwrap_or(rest.len());
        let mut in_doc = false;
        let mut names = Vec::new();
        for line in rest[..end].lines() {
            let trimmed = line.trim();
            if trimmed == "\"\"\"" {
                in_doc = !in_doc;
                continue;
            }
            if in_doc || trimmed.is_empty() || trimmed.starts_with('"') || trimmed.starts_with('#')
            {
                continue;
            }
            if let Some((head, _)) = trimmed.split_once(':') {
                let name = head.split('(').next().unwrap_or(head).trim();
                if !name.is_empty() {
                    names.push(name.to_ascii_lowercase());
                }
            }
        }
        names
    };
    for header in [
        "type AsymmetricObservation {",
        "input AsymmetricObservationWhereInput {",
        "input AsymmetricObservationOrderByInput {",
        "input CreateAsymmetricObservationInput {",
        "input UpdateAsymmetricObservationInput {",
    ] {
        let fields = sdl_field_names(header);
        assert!(
            !fields
                .iter()
                .any(|name| name == "binding" || name == "fingerprint"),
            "internal source field leaked into {header}: {fields:?}"
        );
    }
    for header in [
        "type AsymmetricRepoTarget {",
        "input AsymmetricRepoTargetWhereInput {",
        "input AsymmetricRepoTargetOrderByInput {",
        "input CreateAsymmetricRepoTargetInput {",
        "input UpdateAsymmetricRepoTargetInput {",
    ] {
        let fields = sdl_field_names(header);
        assert!(
            !fields.iter().any(|name| name == "binding"),
            "internal target field leaked into {header}: {fields:?}"
        );
    }
    // Filtered-hidden target keeps `binding` off its object type while retaining Where/Create/Update.
    assert!(
        !sdl_field_names("type AsymmetricFilteredTarget {")
            .iter()
            .any(|name| name == "binding"),
        "unreadable binding leaked into AsymmetricFilteredTarget object"
    );
    assert!(
        sdl_field_names("input AsymmetricFilteredTargetWhereInput {")
            .iter()
            .any(|name| name == "binding"),
        "AsymmetricFilteredTargetWhereInput should retain typed filter on binding"
    );
    assert!(
        sdl_field_names("input CreateAsymmetricFilteredTargetInput {")
            .iter()
            .any(|name| name == "binding"),
        "CreateAsymmetricFilteredTargetInput should retain input on binding"
    );

    // 4. Client metadata keeps every internal_key relation off client relation coordinates
    //    (every relationship emits `"no_exposed_key"`, never `"batchable"`).
    let metadata = serde_json::to_string(graphql_orm_client_metadata())?;
    assert!(
        !metadata.contains("\"batchable\""),
        "internal_key relation leaked batchable coordinates: {metadata}"
    );
    assert!(
        metadata.contains("\"no_exposed_key\""),
        "expected no_exposed_key in client metadata: {metadata}"
    );

    Ok(())
}

#[test]
fn static_runtime_conversion_refuses_internal_and_combined_foreign_keys() {
    use graphql_orm::graphql::orm::{
        OwnedSchemaModel, RelationKeyVisibility, RuntimeMigrationDiagnosticCode, RuntimeSchema,
        RuntimeSchemaDiagnosticCode,
    };

    let source = AsymmetricObservation::metadata();
    let relation = &source.relations[0];
    assert_eq!(
        relation.key_visibility,
        &[
            RelationKeyVisibility::Public,
            RelationKeyVisibility::Internal,
        ]
    );
    assert!(relation.has_internal_keys());
    assert!(relation.has_non_public_keys());
    assert!(!relation.has_server_only_keys());
    assert!(!relation.emit_foreign_key);
    assert!(AsymmetricObservation::relation_metadata()[0].has_internal_keys());
    assert!(!AsymmetricObservation::relation_metadata()[0].has_server_only_keys());

    // Baseline metadata without foreign-key emission reports no non-public FK diagnostic.
    let baseline = [source, AsymmetricPublicTarget::metadata()];
    for diagnostics in [
        RuntimeSchema::from_static_entities(&baseline).unwrap_err(),
        RuntimeSchema::from_static_entities_for_repository(&baseline).unwrap_err(),
    ] {
        assert!(
            !diagnostics
                .diagnostics()
                .iter()
                .any(|d| d.code == RuntimeSchemaDiagnosticCode::NonPublicRelationForeignKey),
            "baseline with emit_fk = false must not report NonPublicRelationForeignKey: {:?}",
            diagnostics.diagnostics()
        );
    }

    // Hand-built metadata combining internal_key (or both server_only_key and
    // internal_key) with emit_foreign_key = true must fail closed for both
    // to-one and to-many relations, naming the option(s) actually declared.
    let cases: [(&[RelationKeyVisibility], &str, &str); 2] = [
        (
            &[
                RelationKeyVisibility::Public,
                RelationKeyVisibility::Internal,
            ],
            "combines internal_key with emit_foreign_key",
            "server_only_key",
        ),
        (
            &[
                RelationKeyVisibility::ServerOnly,
                RelationKeyVisibility::Internal,
            ],
            "combines server_only_key and internal_key with emit_foreign_key",
            "",
        ),
    ];
    for (visibility, expected_phrase, forbidden_phrase) in cases {
        for is_multiple in [false, true] {
            let mut mutated = source.clone();
            mutated.relations[0].key_visibility = visibility;
            mutated.relations[0].is_multiple = is_multiple;
            mutated.relations[0].emit_foreign_key = true;
            let relation_name = mutated.relations[0].field_name;
            let entities = [&mutated, AsymmetricPublicTarget::metadata()];

            for diagnostics in [
                RuntimeSchema::from_static_entities(&entities).unwrap_err(),
                RuntimeSchema::from_static_entities_for_repository(&entities).unwrap_err(),
            ] {
                let diagnostic = diagnostics
                    .diagnostics()
                    .iter()
                    .find(|d| d.code == RuntimeSchemaDiagnosticCode::NonPublicRelationForeignKey)
                    .expect("NonPublicRelationForeignKey diagnostic");
                assert_eq!(diagnostic.code.as_str(), "non_public_relation_foreign_key");
                assert_eq!(diagnostic.subject.as_deref(), Some(relation_name));
                assert!(
                    diagnostic.message.contains(expected_phrase),
                    "expected `{expected_phrase}` in `{}`",
                    diagnostic.message
                );
                if !forbidden_phrase.is_empty() {
                    assert!(
                        !diagnostic.message.contains(forbidden_phrase),
                        "did not expect `{forbidden_phrase}` in `{}`",
                        diagnostic.message
                    );
                }
            }

            let err = OwnedSchemaModel::default()
                .with_static_entities(&entities)
                .expect_err("OwnedSchemaModel must refuse non-public FK");
            assert!(
                err.0.iter().any(|diagnostic| {
                    diagnostic.code == RuntimeMigrationDiagnosticCode::InvalidPhysicalContract
                        && diagnostic.collection.as_ref().map(|id| id.as_str())
                            == Some(source.table_name)
                        && diagnostic.subject.as_deref() == Some(relation_name)
                }),
                "expected InvalidPhysicalContract scoped to {}.{relation_name}, got {:?}",
                source.table_name,
                err.0
            );
        }
    }
}

#[test]
fn static_runtime_conversion_and_owned_model_refuse_mismatched_key_visibility_length() {
    use graphql_orm::graphql::orm::{
        OwnedSchemaModel, RelationKeyVisibility, RuntimeMigrationDiagnosticCode, RuntimeSchema,
        RuntimeSchemaDiagnosticCode,
    };

    let source = AsymmetricObservation::metadata();
    let invalid_slices: [&[RelationKeyVisibility]; 3] = [
        &[],
        &[RelationKeyVisibility::Public],
        &[
            RelationKeyVisibility::Public,
            RelationKeyVisibility::Public,
            RelationKeyVisibility::Public,
        ],
    ];
    for visibility in invalid_slices {
        for emit_foreign_key in [false, true] {
            let mut mutated = source.clone();
            mutated.relations[0].key_visibility = visibility;
            mutated.relations[0].emit_foreign_key = emit_foreign_key;
            let relation_name = mutated.relations[0].field_name;
            let entities = [&mutated, AsymmetricPublicTarget::metadata()];

            for diagnostics in [
                RuntimeSchema::from_static_entities(&entities).unwrap_err(),
                RuntimeSchema::from_static_entities_for_repository(&entities).unwrap_err(),
            ] {
                let diagnostic = diagnostics
                    .diagnostics()
                    .iter()
                    .find(|d| {
                        d.code == RuntimeSchemaDiagnosticCode::EmptyRelationKeys
                            && d.subject.as_deref() == Some(relation_name)
                    })
                    .unwrap_or_else(|| {
                        panic!(
                            "expected EmptyRelationKeys diagnostic for key_visibility len {} (emit_fk={emit_foreign_key}), got {:?}",
                            visibility.len(),
                            diagnostics.diagnostics()
                        )
                    });
                assert!(
                    diagnostic.message.contains("key_visibility"),
                    "unexpected diagnostic message: {}",
                    diagnostic.message
                );
            }

            let err = OwnedSchemaModel::default()
                .with_static_entities(&entities)
                .expect_err("OwnedSchemaModel must refuse mismatched key_visibility length");
            assert!(
                err.0.iter().any(|diagnostic| {
                    diagnostic.code == RuntimeMigrationDiagnosticCode::InvalidPhysicalContract
                        && diagnostic.collection.as_ref().map(|id| id.as_str())
                            == Some(source.table_name)
                        && diagnostic.subject.as_deref() == Some(relation_name)
                }),
                "expected InvalidPhysicalContract scoped to {}.{relation_name}, got {:?}",
                source.table_name,
                err.0
            );
        }
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn schema_manager_refuses_mismatched_key_visibility_length() -> TestResult {
    use graphql_orm::db::Database;
    use graphql_orm::graphql::orm::{EntityMetadata, RelationKeyVisibility, SchemaPolicy};
    use std::sync::LazyLock;

    static EMPTY_VISIBILITY_FK_SOURCE: LazyLock<EntityMetadata> = LazyLock::new(|| {
        let mut source = AsymmetricObservation::metadata().clone();
        source.relations[0].key_visibility = &[];
        source.relations[0].emit_foreign_key = true;
        source
    });
    static EMPTY_VISIBILITY_NO_FK_SOURCE: LazyLock<EntityMetadata> = LazyLock::new(|| {
        let mut source = AsymmetricObservation::metadata().clone();
        source.relations[0].key_visibility = &[];
        source.relations[0].emit_foreign_key = false;
        source
    });
    static SHORT_VISIBILITY_FK_SOURCE: LazyLock<EntityMetadata> = LazyLock::new(|| {
        let mut source = AsymmetricObservation::metadata().clone();
        source.relations[0].key_visibility = &[RelationKeyVisibility::Public];
        source.relations[0].emit_foreign_key = true;
        source
    });

    let pool = sqlx::SqlitePool::connect("sqlite::memory:").await?;
    let db = Database::new(pool).with_schema_policy(SchemaPolicy::Managed);

    for entities in [
        [
            &*EMPTY_VISIBILITY_FK_SOURCE,
            AsymmetricPublicTarget::metadata(),
        ],
        [
            &*EMPTY_VISIBILITY_NO_FK_SOURCE,
            AsymmetricPublicTarget::metadata(),
        ],
        [
            &*SHORT_VISIBILITY_FK_SOURCE,
            AsymmetricPublicTarget::metadata(),
        ],
    ] {
        let plan_err = db
            .schema()
            .plan_migration_to_entities(
                "v1-invalid-key-visibility",
                "mismatched key_visibility",
                &entities,
            )
            .await
            .expect_err("plan_migration_to_entities must refuse mismatched key_visibility");
        let plan_msg = plan_err.to_string();
        assert!(
            plan_msg.contains("key_visibility"),
            "unexpected plan error: {plan_msg}"
        );

        let validate_err = db
            .schema()
            .validate_against_entities(&entities)
            .await
            .expect_err("validate_against_entities must refuse mismatched key_visibility");
        let validate_msg = validate_err.to_string();
        assert!(
            validate_msg.contains("key_visibility"),
            "unexpected validate error: {validate_msg}"
        );
    }

    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn schema_manager_refuses_internal_and_combined_foreign_keys() -> TestResult {
    use graphql_orm::db::Database;
    use graphql_orm::graphql::orm::{EntityMetadata, RelationKeyVisibility, SchemaPolicy};
    use std::sync::LazyLock;

    static INTERNAL_FK_SOURCE: LazyLock<EntityMetadata> = LazyLock::new(|| {
        let mut source = AsymmetricObservation::metadata().clone();
        source.relations[0].emit_foreign_key = true;
        source
    });
    static COMBINED_FK_SOURCE: LazyLock<EntityMetadata> = LazyLock::new(|| {
        let mut source = AsymmetricObservation::metadata().clone();
        source.relations[0].key_visibility = &[
            RelationKeyVisibility::ServerOnly,
            RelationKeyVisibility::Internal,
        ];
        source.relations[0].emit_foreign_key = true;
        source
    });

    let pool = sqlx::SqlitePool::connect("sqlite::memory:").await?;
    let db = Database::new(pool).with_schema_policy(SchemaPolicy::Managed);

    for (entities, expected, forbidden) in [
        (
            [&*INTERNAL_FK_SOURCE, AsymmetricPublicTarget::metadata()],
            "combines internal_key with emit_foreign_key",
            "server_only_key",
        ),
        (
            [&*COMBINED_FK_SOURCE, AsymmetricPublicTarget::metadata()],
            "combines server_only_key and internal_key with emit_foreign_key",
            "",
        ),
    ] {
        let plan_err = db
            .schema()
            .plan_migration_to_entities("v1-invalid-non-public", "non-public FK", &entities)
            .await
            .expect_err("plan_migration_to_entities must refuse non-public FK");
        let plan_msg = plan_err.to_string();
        assert!(
            plan_msg.contains(expected) && plan_msg.contains("emit_fk = false"),
            "unexpected plan error: {plan_msg}"
        );
        if !forbidden.is_empty() {
            assert!(
                !plan_msg.contains(forbidden),
                "unexpected plan error: {plan_msg}"
            );
        }

        let validate_err = db
            .schema()
            .validate_against_entities(&entities)
            .await
            .expect_err("validate_against_entities must refuse non-public FK");
        let validate_msg = validate_err.to_string();
        assert!(
            validate_msg.contains(expected) && validate_msg.contains("emit_fk = false"),
            "unexpected validate error: {validate_msg}"
        );
        if !forbidden.is_empty() {
            assert!(
                !validate_msg.contains(forbidden),
                "unexpected validate error: {validate_msg}"
            );
        }
    }

    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn internal_relation_keys_on_sqlite() -> TestResult {
    let fixture = fixture().await?;
    verify_asymmetric_joins_and_parity(&fixture.db).await?;
    verify_retained_surfaces_and_hidden_projections(&fixture.db).await?;
    fixture.finish()
}

#[cfg(not(feature = "sqlite"))]
#[tokio::test]
#[ignore = "starts a test-owned database container"]
async fn internal_relation_keys_on_an_owned_database() -> TestResult {
    let fixture = fixture().await?;
    verify_asymmetric_joins_and_parity(&fixture.db).await?;
    verify_retained_surfaces_and_hidden_projections(&fixture.db).await?;
    fixture.finish()
}
