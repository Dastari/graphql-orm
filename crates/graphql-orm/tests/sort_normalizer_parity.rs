#![cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![allow(dead_code)]

//! Live cross-backend parity acceptance suite for canonical sort keys (#1237 Slice 2).
//!
//! Exercises identical datasets and contracts across:
//! - SQLite (in-memory)
//! - PostgreSQL (test-owned disposable container via `support/owned_postgres.rs`)
//! - SQL Server (test-owned disposable container via `support/owned_mssql.rs`)
//!
//! Covers:
//! 1. Byte-identical `orderBy` (ASC/DESC), relation `orderBy`, `order_by_fields`,
//!    configured keyset, and runtime keyset forward/backward page sequences across
//!    page sizes `1`, `2`, `3`, and `full` with equal-key IPv6 duplicates, IPv4-mapped
//!    IPv6, `NULL`s, and non-NUL unparseable fallback strings.
//! 2. Live write-path Invariant I1 (`verify_sort_keys == 0`) across GraphQL & repository
//!    create/insert/insert_many, GraphQL & repository upsert (both insert and conflict
//!    update branches, explicitly hitting SQL Server's temp-table `UPDATE` with
//!    `VARBINARY(64)`), single update/patch (absent, unchanged self-heal, transformed,
//!    explicit `None`), bulk update (`update_where`, `update_where_bounded`, GraphQL
//!    bulk update), and composite-key writes.
//! 3. Live migration (`AddColumn` + `CreateIndex`), schema validation/diff zero-drift
//!    check (`BLOB` / `BYTEA` / `VARBINARY(64)`), locking `rebuild_sort_keys` /
//!    `verify_sort_keys` round-trip, and `ExternalReadOnly` refusal vs `dry_run`.
//! 4. Live SQL Server `VARBINARY` `0x00` right-padding parity assertion (`design-1237.md`
//!    §3.3 & `r2-m1`), confirming live engine behavior, valid IPv4/IPv6 immunity, and
//!    skip-free / duplicate-free keyset pagination even with trailing-NUL fallback rows.

#[cfg(feature = "_mssql")]
#[path = "support/owned_mssql.rs"]
mod owned_mssql;
#[cfg(feature = "postgres")]
#[path = "support/owned_postgres.rs"]
mod owned_postgres;

use async_graphql::{Request, SimpleObject, Variables};
use graphql_orm::db::Database;
#[cfg(any(feature = "sqlite", feature = "postgres"))]
use graphql_orm::graphql::orm::ApplyOptions;
use graphql_orm::graphql::orm::{
    Entity, EntityMetadata, MigrationRisk, MigrationStep, MutationLimit, OrderDirection,
    SchemaPolicy, SortKeyRebuildOptions, SqlValue, WriteBackend, WriteInputTransform,
};
use graphql_orm::graphql::pagination::{
    KeysetConnectionInput, KeysetPageInput, KeysetValue, decode_keyset_cursor,
};
use graphql_orm::prelude::*;
use serde::{Deserialize, Serialize};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

// ---------------------------------------------------------------------------
// Backend fixture owner + schema bootstrap
// ---------------------------------------------------------------------------

#[cfg(feature = "sqlite")]
struct OwnedFixture {
    db: Database<SqliteBackend>,
}

#[cfg(feature = "postgres")]
struct OwnedFixture {
    owner: owned_postgres::OwnedPostgres,
    pool: graphql_orm::sqlx::PgPool,
    db: Database<PostgresBackend>,
}

#[cfg(feature = "_mssql")]
struct OwnedFixture {
    owner: owned_mssql::OwnedSqlServer,
    pool: graphql_orm::db::mssql::MssqlPool,
    db: Database<MssqlBackend>,
}

impl OwnedFixture {
    async fn start(label: &str) -> TestResult<Self> {
        #[cfg(feature = "sqlite")]
        {
            let _ = label;
            let pool = graphql_orm::sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await?;
            let db = Database::builder(pool)
                .schema_policy(SchemaPolicy::Managed)
                .build();
            Ok(Self { db })
        }

        #[cfg(feature = "postgres")]
        {
            let owner = owned_postgres::OwnedPostgres::start(label)?;
            let pool = graphql_orm::sqlx::postgres::PgPoolOptions::new()
                .max_connections(4)
                .connect(&owner.url)
                .await?;
            let db = Database::builder(pool.clone())
                .schema_policy(SchemaPolicy::Managed)
                .build();
            Ok(Self { owner, pool, db })
        }

        #[cfg(feature = "_mssql")]
        {
            let _ = label;
            let owner = owned_mssql::OwnedSqlServer::start().await?;
            let pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable(
                &owner.connection_string,
            )
            .await?;
            let db = Database::builder(pool.clone())
                .schema_policy(SchemaPolicy::ExternalWritable)
                .build();
            Ok(Self { owner, pool, db })
        }
    }

    fn db_with_policy(&self, policy: SchemaPolicy) -> Database<DefaultBackend> {
        #[cfg(feature = "sqlite")]
        {
            Database::builder(self.db.pool().clone())
                .schema_policy(policy)
                .build()
        }
        #[cfg(feature = "postgres")]
        {
            Database::builder(self.pool.clone())
                .schema_policy(policy)
                .build()
        }
        #[cfg(feature = "_mssql")]
        {
            Database::builder(self.pool.clone())
                .schema_policy(policy)
                .build()
        }
    }

    async fn apply_entities(
        &self,
        version: &str,
        entities: &[&'static EntityMetadata],
        additive_only: bool,
    ) -> TestResult<graphql_orm::graphql::orm::PlannedMigration> {
        #[cfg(any(feature = "sqlite", feature = "postgres"))]
        {
            let plan = self
                .db
                .schema()
                .plan_migration_to_entities(version, "sort normalizer parity", entities)
                .await?;
            self.db
                .schema()
                .apply_migration(
                    &plan,
                    ApplyOptions {
                        additive_only,
                        ..ApplyOptions::default()
                    },
                )
                .await?;
            Ok(plan)
        }

        #[cfg(feature = "_mssql")]
        {
            let _ = additive_only;
            let planner_db = self.db_with_policy(SchemaPolicy::PlanOnly);
            let plan = planner_db
                .schema()
                .plan_migration_to_entities(version, "sort normalizer parity", entities)
                .await?;
            for statement in &plan.statements {
                owned_mssql::execute_batch(&self.owner.connection_string, statement).await?;
            }
            Ok(plan)
        }
    }

    async fn corrupt_shadow(&self, table: &str, id: &str) -> TestResult {
        #[cfg(feature = "sqlite")]
        {
            let sql = format!("UPDATE {table} SET ip_address__sort = X'DEADBEEF' WHERE id = ?");
            <SqliteBackend as WriteBackend>::execute_with_binds(
                self.db.pool(),
                &sql,
                &[SqlValue::String(id.to_string())],
            )
            .await?;
            Ok(())
        }

        #[cfg(feature = "postgres")]
        {
            let sql =
                format!("UPDATE {table} SET ip_address__sort = E'\\\\xDEADBEEF' WHERE id = $1");
            <PostgresBackend as WriteBackend>::execute_with_binds(
                self.db.pool(),
                &sql,
                &[SqlValue::String(id.to_string())],
            )
            .await?;
            Ok(())
        }

        #[cfg(feature = "_mssql")]
        {
            let sql = format!("UPDATE {table} SET ip_address__sort = 0xDEADBEEF WHERE id = @P1");
            <MssqlBackend as WriteBackend>::execute_with_binds(
                self.db.pool(),
                &sql,
                &[SqlValue::String(id.to_string())],
            )
            .await?;
            Ok(())
        }
    }

    fn cleanup(&mut self) -> TestResult {
        #[cfg(feature = "sqlite")]
        {
            Ok(())
        }
        #[cfg(feature = "postgres")]
        {
            self.owner.cleanup()
        }
        #[cfg(feature = "_mssql")]
        {
            self.owner.cleanup()
        }
    }
}

// ---------------------------------------------------------------------------
// 1. Entities for parity ordering, keyset pagination, and write paths
// ---------------------------------------------------------------------------

#[derive(
    SimpleObject,
    GraphQLEntity,
    GraphQLOperations,
    GraphQLRelations,
    Clone,
    Debug,
    PartialEq,
    Serialize,
    Deserialize,
)]
#[graphql(complex)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        table = "parity_sites",
        plural = "ParitySites",
        backend = "sqlite",
        schema_policy = "managed",
        policy = "open"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        table = "parity_sites",
        plural = "ParitySites",
        backend = "postgres",
        schema_policy = "managed",
        policy = "open"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        table = "dbo.parity_sites",
        plural = "ParitySites",
        backend = "mssql",
        schema_policy = "external_writable",
        policy = "open"
    )
)]
pub struct ParitySite {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    pub id: String,
    #[sortable]
    pub name: String,
    #[graphql(skip)]
    #[relation(
        target = "ParityDevice",
        from = "id",
        to = "site_id",
        multiple,
        nested_create
    )]
    pub devices: Vec<ParityDevice>,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        table = "parity_devices",
        plural = "ParityDevices",
        backend = "sqlite",
        schema_policy = "managed",
        upsert = "hostname",
        keyset = "ip_address asc, id asc",
        nested_create_keys = ["site_id"],
        policy = "open"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        table = "parity_devices",
        plural = "ParityDevices",
        backend = "postgres",
        schema_policy = "managed",
        upsert = "hostname",
        keyset = "ip_address asc, id asc",
        nested_create_keys = ["site_id"],
        policy = "open"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        table = "dbo.parity_devices",
        plural = "ParityDevices",
        backend = "mssql",
        schema_policy = "external_writable",
        upsert = "hostname",
        keyset = "ip_address asc, id asc",
        nested_create_keys = ["site_id"],
        policy = "open"
    )
)]
pub struct ParityDevice {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    #[filterable]
    pub id: String,
    #[filterable]
    #[cfg_attr(feature = "_mssql", graphql_orm(mssql_type = "NVARCHAR(450)"))]
    pub site_id: String,
    #[unique]
    #[filterable]
    #[sortable]
    pub hostname: String,
    #[filterable]
    #[sortable]
    #[graphql_orm(
        sort_normalizer = graphql_orm::graphql::orm::IpAddrSortNormalizer,
        sort_column = "ip_address__sort"
    )]
    pub ip_address: Option<String>,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        table = "tenant_parity_devices",
        plural = "TenantParityDevices",
        backend = "sqlite",
        schema_policy = "managed",
        repository_mutations = true,
        upsert = "tenant_id, code",
        policy = "open"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        table = "tenant_parity_devices",
        plural = "TenantParityDevices",
        backend = "postgres",
        schema_policy = "managed",
        repository_mutations = true,
        upsert = "tenant_id, code",
        policy = "open"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        table = "dbo.tenant_parity_devices",
        plural = "TenantParityDevices",
        backend = "mssql",
        schema_policy = "external_writable",
        repository_mutations = true,
        upsert = "tenant_id, code",
        policy = "open"
    )
)]
pub struct TenantParityDevice {
    #[primary_key]
    #[sortable]
    #[filterable]
    #[graphql_orm(auto_generated = false)]
    pub tenant_id: String,
    #[primary_key]
    #[sortable]
    #[filterable]
    #[graphql_orm(auto_generated = false)]
    pub code: String,
    #[sortable]
    #[graphql_orm(
        sort_normalizer = IpAddrSortNormalizer,
        sort_column = "ip_address__sort"
    )]
    pub ip_address: String,
}

#[cfg(feature = "sqlite")]
schema_roots! {
    backend: "sqlite",
    auth: "none",
    entities: [ParitySite, ParityDevice],
}
#[cfg(feature = "postgres")]
schema_roots! {
    backend: "postgres",
    auth: "none",
    entities: [ParitySite, ParityDevice],
}
#[cfg(feature = "_mssql")]
schema_roots! {
    backend: "mssql",
    schema_policy: "external_writable",
    auth: "none",
    entities: [ParitySite, ParityDevice],
}

// ---------------------------------------------------------------------------
// 2. Entities for migration, schema validation/diff, rebuild, and ExternalReadOnly
// ---------------------------------------------------------------------------

mod mig_before {
    use super::*;

    #[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, Serialize, Deserialize)]
    #[cfg_attr(
        feature = "sqlite",
        graphql_entity(
            table = "mig_parity_devices",
            plural = "MigParityDevices",
            backend = "sqlite",
            schema_policy = "managed",
            policy = "open"
        )
    )]
    #[cfg_attr(
        feature = "postgres",
        graphql_entity(
            table = "mig_parity_devices",
            plural = "MigParityDevices",
            backend = "postgres",
            schema_policy = "managed",
            policy = "open"
        )
    )]
    #[cfg_attr(
        feature = "_mssql",
        graphql_entity(
            table = "dbo.mig_parity_devices",
            plural = "MigParityDevices",
            backend = "mssql",
            schema_policy = "external_writable",
            policy = "open"
        )
    )]
    pub struct LegacyMigDevice {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: String,
        #[sortable]
        pub ip_address: Option<String>,
    }
}

mod mig_after {
    use super::*;

    #[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, Serialize, Deserialize)]
    #[cfg_attr(
        feature = "sqlite",
        graphql_entity(
            table = "mig_parity_devices",
            plural = "MigParityDevices",
            backend = "sqlite",
            schema_policy = "managed",
            policy = "open"
        )
    )]
    #[cfg_attr(
        feature = "postgres",
        graphql_entity(
            table = "mig_parity_devices",
            plural = "MigParityDevices",
            backend = "postgres",
            schema_policy = "managed",
            policy = "open"
        )
    )]
    #[cfg_attr(
        feature = "_mssql",
        graphql_entity(
            table = "dbo.mig_parity_devices",
            plural = "MigParityDevices",
            backend = "mssql",
            schema_policy = "external_writable",
            policy = "open"
        )
    )]
    pub struct OptedInMigDevice {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: String,
        #[sortable]
        #[cfg_attr(
            not(feature = "_mssql"),
            graphql_orm(sort_normalizer = IpAddrSortNormalizer)
        )]
        #[cfg_attr(
            feature = "_mssql",
            graphql_orm(
                sort_normalizer = IpAddrSortNormalizer,
                sort_column = "ip_address__sort"
            )
        )]
        pub ip_address: Option<String>,
    }
}

// ---------------------------------------------------------------------------
// 3. Entity for SQL Server VARBINARY 0x00 right-padding parity check (§3.3)
// ---------------------------------------------------------------------------

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        table = "padding_parity_devices",
        plural = "PaddingParityDevices",
        backend = "sqlite",
        schema_policy = "managed",
        keyset = "ip_address asc, id asc",
        policy = "open"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        table = "padding_parity_devices",
        plural = "PaddingParityDevices",
        backend = "postgres",
        schema_policy = "managed",
        keyset = "ip_address asc, id asc",
        policy = "open"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        table = "dbo.padding_parity_devices",
        plural = "PaddingParityDevices",
        backend = "mssql",
        schema_policy = "external_writable",
        keyset = "ip_address asc, id asc",
        policy = "open"
    )
)]
pub struct PaddingParityDevice {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    #[filterable]
    pub id: String,
    #[sortable]
    #[filterable]
    #[graphql_orm(
        sort_normalizer = IpAddrSortNormalizer,
        sort_column = "ip_address__sort"
    )]
    pub ip_address: Option<String>,
}

// ---------------------------------------------------------------------------
// Transforms & policies for write-path verification
// ---------------------------------------------------------------------------

struct IpRewriteTransform;

impl WriteInputTransform<DefaultBackend> for IpRewriteTransform {
    fn before_create<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database<DefaultBackend>,
        entity_name: &'static str,
        input: &'a mut (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            if entity_name == "ParityDevice" {
                let input = input
                    .downcast_mut::<CreateParityDeviceInput>()
                    .expect("CreateParityDeviceInput");
                if input.ip_address.as_deref() == Some("transform-me") {
                    input.ip_address = Some("198.51.100.42".to_string());
                }
            }
            Ok(())
        })
    }

    fn before_update<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database<DefaultBackend>,
        entity_name: &'static str,
        _existing_row: Option<&'a (dyn std::any::Any + Send + Sync)>,
        input: &'a mut (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            if entity_name == "ParityDevice" {
                let input = input
                    .downcast_mut::<UpdateParityDeviceInput>()
                    .expect("UpdateParityDeviceInput");
                if input.ip_address == Some(Some("transform-update".to_string())) {
                    input.ip_address = Some(Some("203.0.113.7".to_string()));
                }
            }
            Ok(())
        })
    }
}

struct AllowAllEntityPolicy;

impl EntityPolicy<DefaultBackend> for AllowAllEntityPolicy {
    fn can_access_entity<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database<DefaultBackend>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _access: EntityAccessKind,
        _surface: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

// ---------------------------------------------------------------------------
// Golden cross-backend dataset (fixed deterministic PKs)
// ---------------------------------------------------------------------------

/// Seed rows shared identically across SQLite, PostgreSQL, and SQL Server.
/// Deliberately inserted in scrambled order with equal-key IPv6 duplicates
/// assigned non-monotonic PKs so tie-breaking is exercised on every backend.
const PARITY_SEED: [(&str, &str, Option<&str>); 13] = [
    ("dev-01", "host-104", Some("192.0.2.104")),
    ("dev-02", "host-null-b", None),
    ("dev-03", "host-garbage", Some("not-an-ip")),
    ("dev-04", "host-v6-upper", Some("2001:DB8::1")),
    ("dev-05", "host-2", Some("192.0.2.2")),
    ("dev-06", "host-v4mapped", Some("::ffff:192.0.2.1")),
    ("dev-07", "host-100", Some("192.0.2.100")),
    ("dev-08", "host-v6-expanded", Some("2001:0db8::0001")),
    ("dev-09", "host-empty", Some("")),
    ("dev-10", "host-1", Some("192.0.2.1")),
    ("dev-11", "host-null-a", None),
    ("dev-12", "host-v6-compressed", Some("2001:db8::1")),
    ("dev-13", "host-10", Some("10.0.0.1")),
];

/// Exact byte-identical canonical ASC order (NULLS LAST, PK ASC tie-break)
/// expected on SQLite, PostgreSQL, and SQL Server:
///   10.0.0.1 < 192.0.2.1 < 192.0.2.2 < 192.0.2.100 < 192.0.2.104
///   < ::ffff:192.0.2.1 < (2001:db8::1 ties: dev-04, dev-08, dev-12)
///   < "" < "not-an-ip" < (NULL ties: dev-02, dev-11)
const EXPECTED_ASC_IDS: [&str; 13] = [
    "dev-13", // 10.0.0.1
    "dev-10", // 192.0.2.1
    "dev-05", // 192.0.2.2
    "dev-07", // 192.0.2.100
    "dev-01", // 192.0.2.104
    "dev-06", // ::ffff:192.0.2.1 (0x06 || 00..ffff:c000:0201)
    "dev-04", // 2001:DB8::1      (equal key, PK tie-break 1st)
    "dev-08", // 2001:0db8::0001  (equal key, PK tie-break 2nd)
    "dev-12", // 2001:db8::1      (equal key, PK tie-break 3rd)
    "dev-09", // ""               (0xFF)
    "dev-03", // "not-an-ip"      (0xFF || "not-an-ip")
    "dev-02", // NULL             (NULLS LAST, PK tie-break 1st)
    "dev-11", // NULL             (NULLS LAST, PK tie-break 2nd)
];

/// Exact byte-identical canonical DESC keyset order (NULLS LAST, PK ASC tie-break):
const EXPECTED_KEYSET_DESC_IDS: [&str; 13] = [
    "dev-03", // "not-an-ip"
    "dev-09", // ""
    "dev-04", // 2001:DB8::1      (equal key, PK ASC tie-break 1st)
    "dev-08", // 2001:0db8::0001  (equal key, PK ASC tie-break 2nd)
    "dev-12", // 2001:db8::1      (equal key, PK ASC tie-break 3rd)
    "dev-06", // ::ffff:192.0.2.1
    "dev-01", // 192.0.2.104
    "dev-07", // 192.0.2.100
    "dev-05", // 192.0.2.2
    "dev-10", // 192.0.2.1
    "dev-13", // 10.0.0.1
    "dev-02", // NULL             (NULLS LAST, PK ASC tie-break 1st)
    "dev-11", // NULL             (NULLS LAST, PK ASC tie-break 2nd)
];

/// Exact byte-identical non-null ASC order:
const EXPECTED_NON_NULL_ASC_IDS: [&str; 11] = [
    "dev-13", "dev-10", "dev-05", "dev-07", "dev-01", "dev-06", "dev-04", "dev-08", "dev-12",
    "dev-09", "dev-03",
];

/// Exact byte-identical non-null DESC order with PK DESC tie-break:
const EXPECTED_NON_NULL_DESC_IDS: [&str; 11] = [
    "dev-03", "dev-09", "dev-12", "dev-08", "dev-04", "dev-06", "dev-01", "dev-07", "dev-05",
    "dev-10", "dev-13",
];

fn cursor_envelope(cursor: &str) -> serde_json::Value {
    let hex = cursor
        .strip_prefix("gomk1.")
        .expect("keyset cursor must start with gomk1.");
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("valid cursor hex"))
        .collect();
    serde_json::from_slice(&bytes).expect("valid cursor json")
}

fn seed_ip_for(id: &str) -> Option<&'static str> {
    PARITY_SEED
        .iter()
        .find_map(|(row_id, _, ip)| (*row_id == id).then_some(*ip))
        .expect("known seed id")
}

// ---------------------------------------------------------------------------
// Section runners (executed inside one disposable container per backend)
// ---------------------------------------------------------------------------

async fn run_ordering_and_keyset_parity(fixture: &OwnedFixture) -> TestResult {
    let db = &fixture.db;
    let site = ParitySite::insert(
        db,
        CreateParitySiteInput {
            id: "site-1".to_string(),
            name: "dc-parity".to_string(),
        },
    )
    .await?;

    for (id, hostname, ip) in PARITY_SEED {
        ParityDevice::insert(
            db,
            CreateParityDeviceInput {
                id: id.to_string(),
                site_id: site.id.clone(),
                hostname: hostname.to_string(),
                ip_address: ip.map(str::to_string),
            },
        )
        .await?;
    }

    let verify = db.verify_sort_keys::<ParityDevice>().await?;
    assert_eq!(verify.scanned, PARITY_SEED.len() as u64);
    assert_eq!(verify.mismatched, 0);
    assert_eq!(verify.updated, 0);

    // 1. Repository `order_by_fields` ASC & DESC (non-nulls and exact PK tie-breaks).
    let repo_asc = ParityDevice::query(db.pool())
        .order_by_fields([
            (ParityDeviceOrderField::IpAddress, OrderDirection::Asc),
            (ParityDeviceOrderField::Id, OrderDirection::Asc),
        ])
        .fetch_all()
        .await?;
    let repo_asc_non_null: Vec<&str> = repo_asc
        .iter()
        .filter(|d| d.ip_address.is_some())
        .map(|d| d.id.as_str())
        .collect();
    assert_eq!(repo_asc_non_null, EXPECTED_NON_NULL_ASC_IDS);

    let repo_desc = ParityDevice::query(db.pool())
        .order_by_fields([
            (ParityDeviceOrderField::IpAddress, OrderDirection::Desc),
            (ParityDeviceOrderField::Id, OrderDirection::Desc),
        ])
        .fetch_all()
        .await?;
    let repo_desc_non_null: Vec<&str> = repo_desc
        .iter()
        .filter(|d| d.ip_address.is_some())
        .map(|d| d.id.as_str())
        .collect();
    assert_eq!(repo_desc_non_null, EXPECTED_NON_NULL_DESC_IDS);

    // 2. GraphQL `orderBy` ASC/DESC + relation loader `orderBy`.
    let schema = schema_builder(db.clone()).finish();
    let expected_non_null_keys: Vec<Vec<u8>> = EXPECTED_NON_NULL_ASC_IDS
        .iter()
        .map(|id| IpAddrSortNormalizer::sort_key(seed_ip_for(id).unwrap()))
        .collect();
    let mut expected_non_null_desc_keys = expected_non_null_keys.clone();
    expected_non_null_desc_keys.reverse();

    let gql_asc = schema
        .execute(
            r#"
            query {
                parityDevices(orderBy: { ipAddress: ASC }) {
                    edges { node { id ipAddress } }
                }
                paritySites {
                    edges {
                        node {
                            devices(orderBy: { ipAddress: ASC }) {
                                edges { node { id ipAddress } }
                            }
                        }
                    }
                }
            }
            "#,
        )
        .await;
    assert!(gql_asc.errors.is_empty(), "{:?}", gql_asc.errors);
    let data = gql_asc.data.into_json()?;
    let root_asc_keys: Vec<Vec<u8>> = data["parityDevices"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["node"]["ipAddress"].as_str())
        .map(IpAddrSortNormalizer::sort_key)
        .collect();
    let rel_asc_keys: Vec<Vec<u8>> = data["paritySites"]["edges"][0]["node"]["devices"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["node"]["ipAddress"].as_str())
        .map(IpAddrSortNormalizer::sort_key)
        .collect();
    assert_eq!(root_asc_keys, expected_non_null_keys);
    assert_eq!(rel_asc_keys, expected_non_null_keys);

    let gql_desc = schema
        .execute(
            r#"
            query {
                parityDevices(orderBy: { ipAddress: DESC }) {
                    edges { node { id ipAddress } }
                }
            }
            "#,
        )
        .await;
    assert!(gql_desc.errors.is_empty(), "{:?}", gql_desc.errors);
    let desc_keys: Vec<Vec<u8>> = gql_desc.data.into_json()?["parityDevices"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["node"]["ipAddress"].as_str())
        .map(IpAddrSortNormalizer::sort_key)
        .collect();
    assert_eq!(desc_keys, expected_non_null_desc_keys);

    // 3. Configured keyset (`ip_address asc, id asc`) forward & backward across
    //    page sizes 1, 2, 3, and full, asserting exact page boundaries, zero skips
    //    or duplicates, exact PK tie-breaks, and byte-identical cursor payloads.
    let expected_asc_vec: Vec<String> = EXPECTED_ASC_IDS.iter().map(|s| (*s).to_string()).collect();
    let expected_desc_vec: Vec<String> = EXPECTED_KEYSET_DESC_IDS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let full = EXPECTED_ASC_IDS.len();

    for page_size in [1usize, 2, 3, full] {
        let mut forward_pages: Vec<Vec<String>> = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let conn = ParityDevice::keyset_page(
                db,
                ParityDeviceWhereInput::default(),
                KeysetPageInput {
                    limit: Some(page_size as i64),
                    after: after.clone(),
                    include_total_count: false,
                },
            )
            .await?;

            // Validate every cursor carries the exact binary sort key + PK.
            for edge in &conn.edges {
                let envelope = cursor_envelope(&edge.cursor);
                let order_fp = envelope["order"].as_str().expect("cursor order string");
                let decoded = decode_keyset_cursor(&edge.cursor, order_fp, 2)
                    .expect("decode configured keyset cursor");
                let expected_key_val = seed_ip_for(&edge.node.id).map_or(KeysetValue::Null, |ip| {
                    KeysetValue::Bytes(IpAddrSortNormalizer::sort_key(ip))
                });
                assert_eq!(
                    decoded,
                    vec![expected_key_val, KeysetValue::String(edge.node.id.clone())]
                );
            }

            forward_pages.push(conn.edges.iter().map(|e| e.node.id.clone()).collect());
            if !conn.page_info.has_next_page {
                break;
            }
            after = conn.page_info.end_cursor.clone();
            assert!(after.is_some());
        }
        let expected_chunks: Vec<Vec<String>> = expected_asc_vec
            .chunks(page_size)
            .map(|c| c.to_vec())
            .collect();
        assert_eq!(
            forward_pages, expected_chunks,
            "configured keyset forward page mismatch at page_size={page_size}"
        );

        // Backward traversal via `last` + `before`.
        let mut backward_pages: Vec<Vec<String>> = Vec::new();
        let mut before: Option<String> = None;
        loop {
            let conn = ParityDevice::keyset_connection_page(
                db,
                ParityDeviceWhereInput::default(),
                KeysetConnectionInput {
                    first: None,
                    after: None,
                    last: Some(page_size as i64),
                    before: before.clone(),
                    include_total_count: false,
                },
            )
            .await?;
            backward_pages.push(conn.edges.iter().map(|e| e.node.id.clone()).collect());
            if !conn.page_info.has_previous_page {
                break;
            }
            before = conn.page_info.start_cursor.clone();
            assert!(before.is_some());
        }
        backward_pages.reverse();
        let backward_flat: Vec<String> = backward_pages.into_iter().flatten().collect();
        assert_eq!(
            backward_flat, expected_asc_vec,
            "configured keyset backward mismatch at page_size={page_size}"
        );
    }

    // 4. Runtime keyset (`KeysetOrderByInput`) for BOTH ASC and DESC across
    //    page sizes 1, 2, 3, and full, forward and backward.
    for (dir, expected_ids) in [
        (OrderDirection::Asc, &expected_asc_vec),
        (OrderDirection::Desc, &expected_desc_vec),
    ] {
        let order =
            ParityDeviceKeysetOrderByInput::ordered([(ParityDeviceOrderField::IpAddress, dir)])
                .expect("build runtime keyset order");
        for page_size in [1usize, 2, 3, full] {
            let mut forward_pages: Vec<Vec<String>> = Vec::new();
            let mut after = None;
            loop {
                let conn = ParityDevice::keyset_connection_page_ordered(
                    db,
                    ParityDeviceWhereInput::default(),
                    Some(order.clone()),
                    KeysetConnectionInput {
                        first: Some(page_size as i64),
                        after,
                        last: None,
                        before: None,
                        include_total_count: false,
                    },
                )
                .await
                .map_err(|e| format!("runtime keyset forward failed: {e:?}"))?;
                forward_pages.push(conn.edges.iter().map(|e| e.node.id.clone()).collect());
                if !conn.page_info.has_next_page {
                    break;
                }
                after = conn.page_info.end_cursor;
                assert!(after.is_some());
            }
            let expected_chunks: Vec<Vec<String>> =
                expected_ids.chunks(page_size).map(|c| c.to_vec()).collect();
            assert_eq!(
                forward_pages, expected_chunks,
                "runtime keyset forward {dir:?} page mismatch at page_size={page_size}"
            );

            let mut backward_pages: Vec<Vec<String>> = Vec::new();
            let mut before = None;
            loop {
                let conn = ParityDevice::keyset_connection_page_ordered(
                    db,
                    ParityDeviceWhereInput::default(),
                    Some(order.clone()),
                    KeysetConnectionInput {
                        first: None,
                        after: None,
                        last: Some(page_size as i64),
                        before,
                        include_total_count: false,
                    },
                )
                .await
                .map_err(|e| format!("runtime keyset backward failed: {e:?}"))?;
                backward_pages.push(conn.edges.iter().map(|e| e.node.id.clone()).collect());
                if !conn.page_info.has_previous_page {
                    break;
                }
                before = conn.page_info.start_cursor;
                assert!(before.is_some());
            }
            backward_pages.reverse();
            let backward_flat: Vec<String> = backward_pages.into_iter().flatten().collect();
            assert_eq!(
                &backward_flat, expected_ids,
                "runtime keyset backward {dir:?} mismatch at page_size={page_size}"
            );
        }
    }

    Ok(())
}

async fn run_write_path_i1_verification(fixture: &OwnedFixture) -> TestResult {
    let mut db = fixture.db.clone();
    db.set_write_input_transform(IpRewriteTransform);
    db.set_entity_policy(AllowAllEntityPolicy);
    let schema = schema_builder(db.clone()).finish();

    let assert_clean =
        |label: &'static str, report: graphql_orm::graphql::orm::SortKeyRebuildReport| {
            assert_eq!(
                report.mismatched, 0,
                "Invariant I1 violated after {label}: {report:?}"
            );
        };

    // 1. Nested GraphQL create (parent + child with valid IP and NULL).
    let nested = schema
        .execute(
            r#"
            mutation {
                createParitySite(input: {
                    id: "write-site",
                    name: "write-site",
                    devices: [
                        { id: "w-nested-1", hostname: "w-nested-1", ipAddress: "192.0.2.50" },
                        { id: "w-nested-null", hostname: "w-nested-null", ipAddress: null }
                    ]
                }) {
                    success
                    paritySite { id }
                }
            }
            "#,
        )
        .await;
    assert!(nested.errors.is_empty(), "{:?}", nested.errors);
    assert_clean(
        "nested_create",
        db.verify_sort_keys::<ParityDevice>().await?,
    );

    // 2. GraphQL create with WriteInputTransform rewriting `ip_address`.
    let created = schema
        .execute(
            r#"
            mutation {
                createParityDevice(input: {
                    id: "w-gql-create",
                    siteId: "write-site",
                    hostname: "w-gql-create",
                    ipAddress: "transform-me"
                }) {
                    success
                    parityDevice { id ipAddress }
                }
            }
            "#,
        )
        .await;
    assert!(created.errors.is_empty(), "{:?}", created.errors);
    assert_eq!(
        created.data.into_json()?["createParityDevice"]["parityDevice"]["ipAddress"],
        "198.51.100.42"
    );
    assert_clean(
        "graphql_create_with_transform",
        db.verify_sort_keys::<ParityDevice>().await?,
    );

    // 3. Repository `insert` and `insert_many`.
    ParityDevice::insert(
        &db,
        CreateParityDeviceInput {
            id: "w-repo-insert".to_string(),
            site_id: "write-site".to_string(),
            hostname: "w-repo-insert".to_string(),
            ip_address: Some("10.1.2.3".to_string()),
        },
    )
    .await?;
    assert_clean("repo_insert", db.verify_sort_keys::<ParityDevice>().await?);

    ParityDevice::insert_many(
        &db,
        vec![
            CreateParityDeviceInput {
                id: "w-repo-many-1".to_string(),
                site_id: "write-site".to_string(),
                hostname: "w-repo-many-1".to_string(),
                ip_address: Some("2001:db8::9".to_string()),
            },
            CreateParityDeviceInput {
                id: "w-repo-many-2".to_string(),
                site_id: "write-site".to_string(),
                hostname: "w-repo-many-2".to_string(),
                ip_address: None,
            },
        ],
    )
    .await?;
    assert_clean(
        "repo_insert_many",
        db.verify_sort_keys::<ParityDevice>().await?,
    );

    // 4. GraphQL upsert: insert branch THEN conflict update branch on unique `hostname`
    //    (explicitly exercises SQL Server's temp-table `UPDATE` with `VARBINARY(64)`).
    for (label, id, ip) in [
        ("graphql_upsert_insert", "w-gql-upsert-1", "192.0.2.10"),
        (
            "graphql_upsert_conflict_v6",
            "w-gql-upsert-2",
            "2001:db8::abcd",
        ),
        ("graphql_upsert_conflict_v4", "w-gql-upsert-3", "10.99.0.1"),
    ] {
        let res = schema
            .execute(
                Request::new(
                    r#"
                    mutation($id: String!, $ip: String!) {
                        upsertParityDevice(input: {
                            id: $id,
                            siteId: "write-site",
                            hostname: "w-gql-upsert-host",
                            ipAddress: $ip
                        }) {
                            success
                            parityDevice { hostname ipAddress }
                        }
                    }
                    "#,
                )
                .variables(Variables::from_json(serde_json::json!({
                    "id": id,
                    "ip": ip,
                }))),
            )
            .await;
        assert!(res.errors.is_empty(), "{label}: {:?}", res.errors);
        assert_eq!(
            res.data.into_json()?["upsertParityDevice"]["parityDevice"]["ipAddress"],
            ip
        );
        assert_clean(label, db.verify_sort_keys::<ParityDevice>().await?);
    }

    // 5. Repository upsert: insert branch, conflict update branch to new IP, and
    //    conflict update branch to NULL (`SqlValue::BytesNull` in MSSQL temp-table UPDATE).
    for (label, id, ip) in [
        ("repo_upsert_insert", "w-repo-upsert-1", Some("192.0.2.20")),
        (
            "repo_upsert_conflict_update",
            "w-repo-upsert-2",
            Some("2001:db8::20"),
        ),
        ("repo_upsert_conflict_null", "w-repo-upsert-3", None),
    ] {
        let row = ParityDevice::upsert(
            &db,
            CreateParityDeviceInput {
                id: id.to_string(),
                site_id: "write-site".to_string(),
                hostname: "w-repo-upsert-host".to_string(),
                ip_address: ip.map(str::to_string),
            },
        )
        .await?;
        assert_eq!(row.entity.ip_address.as_deref(), ip);
        assert_clean(label, db.verify_sort_keys::<ParityDevice>().await?);
    }

    // 6. Update semantics: absent leaves shadow untouched; unchanged value self-heals;
    //    changed value (including transform) updates shadow; explicit None clears shadow.
    let device_table = ParityDevice::TABLE_NAME;
    fixture.corrupt_shadow(device_table, "w-gql-create").await?;
    assert_eq!(db.verify_sort_keys::<ParityDevice>().await?.mismatched, 1);

    // Absent `ip_address`: touch neither source nor shadow.
    ParityDevice::update_by_id(
        &db,
        &"w-gql-create".to_string(),
        UpdateParityDeviceInput {
            hostname: Some("w-gql-create-renamed".to_string()),
            ..Default::default()
        },
    )
    .await?;
    assert_eq!(
        db.verify_sort_keys::<ParityDevice>().await?.mismatched,
        1,
        "absent ip_address must touch neither source nor shadow"
    );

    // Unchanged `ip_address`: rewrites shadow and self-heals I1.
    ParityDevice::update_by_id(
        &db,
        &"w-gql-create".to_string(),
        UpdateParityDeviceInput {
            ip_address: Some(Some("198.51.100.42".to_string())),
            ..Default::default()
        },
    )
    .await?;
    assert_clean(
        "update_unchanged_self_heal",
        db.verify_sort_keys::<ParityDevice>().await?,
    );

    // Changed `ip_address` through WriteInputTransform.
    let updated = ParityDevice::update_by_id(
        &db,
        &"w-gql-create".to_string(),
        UpdateParityDeviceInput {
            ip_address: Some(Some("transform-update".to_string())),
            ..Default::default()
        },
    )
    .await?
    .expect("updated device");
    assert_eq!(updated.ip_address.as_deref(), Some("203.0.113.7"));
    assert_clean(
        "update_changed_with_transform",
        db.verify_sort_keys::<ParityDevice>().await?,
    );

    // Explicit `None` clears both source and shadow to SQL NULL.
    let cleared = ParityDevice::update_by_id(
        &db,
        &"w-gql-create".to_string(),
        UpdateParityDeviceInput {
            ip_address: Some(None),
            ..Default::default()
        },
    )
    .await?
    .expect("cleared device");
    assert_eq!(cleared.ip_address, None);
    assert_clean(
        "update_explicit_none",
        db.verify_sort_keys::<ParityDevice>().await?,
    );

    // 7. GraphQL single update (partial patch).
    let gql_patch = schema
        .execute(
            r#"
            mutation {
                updateParityDevice(
                    id: "w-gql-create",
                    input: { ipAddress: "198.51.100.99" }
                ) {
                    success
                    parityDevice { ipAddress }
                }
            }
            "#,
        )
        .await;
    assert!(gql_patch.errors.is_empty(), "{:?}", gql_patch.errors);
    assert_clean(
        "graphql_patch",
        db.verify_sort_keys::<ParityDevice>().await?,
    );

    // 8. Bulk updates: repository `update_where` + GraphQL `updateParityDevices`.
    ParityDevice::update_where(
        &db,
        ParityDeviceWhereInput {
            id: Some(StringFilter {
                eq: Some("w-repo-insert".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        UpdateParityDeviceInput {
            ip_address: Some(Some("192.0.2.77".to_string())),
            ..Default::default()
        },
    )
    .await?;
    assert_clean(
        "repo_bulk_update_where",
        db.verify_sort_keys::<ParityDevice>().await?,
    );

    let gql_bulk = schema
        .execute(
            r#"
            mutation {
                updateParityDevices(
                    where: { id: { eq: "w-repo-insert" } },
                    input: { ipAddress: "192.0.2.88" }
                ) {
                    success
                    affectedCount
                }
            }
            "#,
        )
        .await;
    assert!(gql_bulk.errors.is_empty(), "{:?}", gql_bulk.errors);
    assert_clean(
        "graphql_bulk_update",
        db.verify_sort_keys::<ParityDevice>().await?,
    );

    // 9. Composite-key entity: insert, insert_if_absent, upsert (insert + conflict update),
    //    update_by_key, update_where_bounded, plus multi-batch composite-PK rebuild_sort_keys.
    TenantParityDevice::insert(
        &db,
        CreateTenantParityDeviceInput {
            tenant_id: "t1".to_string(),
            code: "a".to_string(),
            ip_address: "192.0.2.1".to_string(),
        },
    )
    .await?;
    assert_clean(
        "composite_insert",
        db.verify_sort_keys::<TenantParityDevice>().await?,
    );

    TenantParityDevice::insert_if_absent(
        &db,
        CreateTenantParityDeviceInput {
            tenant_id: "t1".to_string(),
            code: "b".to_string(),
            ip_address: "192.0.2.2".to_string(),
        },
    )
    .await?;
    assert_clean(
        "composite_insert_if_absent",
        db.verify_sort_keys::<TenantParityDevice>().await?,
    );

    for (label, ip) in [
        ("composite_upsert_insert", "192.0.2.3"),
        ("composite_upsert_conflict", "2001:db8::3"),
    ] {
        TenantParityDevice::upsert(
            &db,
            CreateTenantParityDeviceInput {
                tenant_id: "t1".to_string(),
                code: "c".to_string(),
                ip_address: ip.to_string(),
            },
        )
        .await?;
        assert_clean(label, db.verify_sort_keys::<TenantParityDevice>().await?);
    }

    TenantParityDevice::update_by_key(
        &db,
        &TenantParityDeviceKey {
            tenant_id: "t1".to_string(),
            code: "a".to_string(),
        },
        UpdateTenantParityDeviceInput {
            ip_address: Some("10.0.0.9".to_string()),
        },
    )
    .await?;
    assert_clean(
        "composite_update_by_key",
        db.verify_sort_keys::<TenantParityDevice>().await?,
    );

    TenantParityDevice::update_where_bounded(
        &db,
        TenantParityDeviceWhereInput {
            tenant_id: Some(StringFilter {
                eq: Some("t1".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        UpdateTenantParityDeviceInput {
            ip_address: Some("192.0.2.99".to_string()),
        },
        MutationLimit::new(10).unwrap(),
    )
    .await?;
    assert_clean(
        "composite_update_where_bounded",
        db.verify_sort_keys::<TenantParityDevice>().await?,
    );

    // Exercise composite-PK keyset batching inside `rebuild_sort_keys` (batch_size = 1).
    let composite_verify = db
        .rebuild_sort_keys::<TenantParityDevice>(SortKeyRebuildOptions {
            batch_size: 1,
            dry_run: true,
        })
        .await?;
    assert_eq!(composite_verify.scanned, 3);
    assert_eq!(composite_verify.mismatched, 0);

    Ok(())
}

async fn run_migration_validation_and_rebuild(fixture: &OwnedFixture) -> TestResult {
    // 1. Create the legacy table (without shadow column) and populate rows.
    fixture
        .apply_entities(
            "v1_mig_legacy",
            &[mig_before::LegacyMigDevice::metadata()],
            false,
        )
        .await?;

    let mig_rows: [(&str, Option<&str>); 7] = [
        ("mig-1", Some("192.0.2.104")),
        ("mig-2", Some("192.0.2.2")),
        ("mig-3", Some("192.0.2.100")),
        ("mig-4", Some("192.0.2.1")),
        ("mig-5", Some("2001:db8::1")),
        ("mig-6", Some("unparseable-host")),
        ("mig-7", None),
    ];
    for (id, ip) in mig_rows {
        mig_before::LegacyMigDevice::insert(
            &fixture.db,
            mig_before::CreateLegacyMigDeviceInput {
                id: id.to_string(),
                ip_address: ip.map(str::to_string),
            },
        )
        .await?;
    }

    // 2. Plan & apply additive upgrade to `OptedInMigDevice` (`AddColumn` + `CreateIndex`).
    let plan = fixture
        .apply_entities(
            "v2_mig_sort_key",
            &[mig_after::OptedInMigDevice::metadata()],
            true,
        )
        .await?;

    let expected_sql_type = {
        #[cfg(feature = "sqlite")]
        {
            "BLOB"
        }
        #[cfg(feature = "postgres")]
        {
            "BYTEA"
        }
        #[cfg(feature = "_mssql")]
        {
            "VARBINARY(64)"
        }
    };

    assert!(
        plan.steps.iter().any(|planned| matches!(
            &planned.step,
            MigrationStep::AddColumn { table_name, column }
            if table_name.contains("mig_parity_devices")
                && column.name.contains("ip_address__sort")
                && column.nullable
                && column.sql_type.eq_ignore_ascii_case(expected_sql_type)
        )),
        "expected AddColumn ({expected_sql_type}, nullable) for ip_address__sort, got: {:?}",
        plan.steps
    );
    assert!(
        plan.steps.iter().any(|planned| matches!(
            &planned.step,
            MigrationStep::CreateIndex { table_name, index }
            if table_name.contains("mig_parity_devices")
                && index.columns.iter().any(|c| c.contains("ip_address__sort"))
        )),
        "expected CreateIndex for ip_address__sort, got: {:?}",
        plan.steps
    );
    assert!(
        plan.steps.iter().all(|s| s.risk == MigrationRisk::Additive),
        "all upgrade steps must be Additive: {:?}",
        plan.steps
    );

    // 3. Before rebuild: 7 scanned, 6 non-null rows mismatched (NULL row matches NULL).
    let before_report = fixture
        .db
        .verify_sort_keys::<mig_after::OptedInMigDevice>()
        .await?;
    assert_eq!(before_report.scanned, 7);
    assert_eq!(before_report.mismatched, 6);
    assert_eq!(before_report.updated, 0);

    // 4. `ExternalReadOnly` refuses `rebuild_sort_keys(dry_run: false)` while permitting
    //    `verify_sort_keys` and `rebuild_sort_keys(dry_run: true)`.
    let ro_db = fixture.db_with_policy(SchemaPolicy::ExternalReadOnly);
    let ro_err = ro_db
        .rebuild_sort_keys::<mig_after::OptedInMigDevice>(SortKeyRebuildOptions {
            batch_size: 2,
            dry_run: false,
        })
        .await
        .expect_err("ExternalReadOnly must refuse rebuild_sort_keys writes");
    assert!(
        ro_err.to_string().contains("does not allow entity writes"),
        "unexpected ExternalReadOnly error: {ro_err}"
    );
    let ro_verify = ro_db
        .verify_sort_keys::<mig_after::OptedInMigDevice>()
        .await?;
    assert_eq!(ro_verify.scanned, 7);
    assert_eq!(ro_verify.mismatched, 6);
    assert_eq!(ro_verify.updated, 0);
    let ro_dry = ro_db
        .rebuild_sort_keys::<mig_after::OptedInMigDevice>(SortKeyRebuildOptions {
            batch_size: 2,
            dry_run: true,
        })
        .await?;
    assert_eq!(ro_dry.scanned, 7);
    assert_eq!(ro_dry.mismatched, 6);
    assert_eq!(ro_dry.updated, 0);

    // 5. Run locking `rebuild_sort_keys` in small batches of 2 (exercises PG `FOR UPDATE` +
    //    `LIMIT` + `$n` and MSSQL `WITH (UPDLOCK, HOLDLOCK)` + `OFFSET/FETCH` + `@Pn` +
    //    tiberius `&[u8]` `__gom_sk_0` decode).
    let rebuilt = fixture
        .db
        .rebuild_sort_keys::<mig_after::OptedInMigDevice>(SortKeyRebuildOptions {
            batch_size: 2,
            dry_run: false,
        })
        .await?;
    assert_eq!(rebuilt.scanned, 7);
    assert_eq!(rebuilt.mismatched, 6);
    assert_eq!(rebuilt.updated, 6);

    // 6. After rebuild: `verify_sort_keys` reports 0 mismatches.
    let after_report = fixture
        .db
        .verify_sort_keys::<mig_after::OptedInMigDevice>()
        .await?;
    assert_eq!(after_report.scanned, 7);
    assert_eq!(after_report.mismatched, 0);
    assert_eq!(after_report.updated, 0);

    // 7. Rebuilt ordering is canonical numeric order.
    let ordered = mig_after::OptedInMigDevice::query(fixture.db.pool())
        .order_by_fields([(
            mig_after::OptedInMigDeviceOrderField::IpAddress,
            OrderDirection::Asc,
        )])
        .fetch_all()
        .await?;
    let non_null_ips: Vec<&str> = ordered
        .iter()
        .filter_map(|d| d.ip_address.as_deref())
        .collect();
    assert_eq!(
        non_null_ips,
        vec![
            "192.0.2.1",
            "192.0.2.2",
            "192.0.2.100",
            "192.0.2.104",
            "2001:db8::1",
            "unparseable-host",
        ]
    );

    // 8. Post-apply schema validation and diff must report zero drift (`BLOB` / `BYTEA` /
    //    `VARBINARY(64)` round-trip).
    let validator_db = fixture.db_with_policy(SchemaPolicy::PlanOnly);
    let validation = validator_db
        .schema()
        .validate_against_entities(&[mig_after::OptedInMigDevice::metadata()])
        .await?;
    assert!(
        !validation.has_errors(),
        "post-apply schema validation reported errors: {validation:#?}"
    );
    assert!(
        !validation.diagnostics.iter().any(|d| {
            d.message.contains("ip_address__sort")
                || d.column
                    .as_deref()
                    .is_some_and(|c| c.contains("ip_address__sort"))
                || d.table
                    .as_deref()
                    .is_some_and(|t| t.contains("mig_parity_devices"))
        }),
        "post-apply schema validation reported drift on mig_parity_devices: {validation:#?}"
    );
    let replan = validator_db
        .schema()
        .plan_migration_to_entities(
            "v3_mig_noop",
            "zero-drift check",
            &[mig_after::OptedInMigDevice::metadata()],
        )
        .await?;
    assert!(
        replan.steps.is_empty(),
        "post-apply diff must report zero drift, got steps: {:#?}",
        replan.steps
    );

    Ok(())
}

async fn run_varbinary_padding_parity_check(fixture: &OwnedFixture) -> TestResult {
    // 1. Direct live engine comparison probe for `0x01` vs `0x0100`:
    //    - SQLite & PostgreSQL compare binary values bytewise then by length (`0x01 < 0x0100`).
    //    - SQL Server right-pads the shorter VARBINARY value with 0x00 (`0x01 = 0x0100`).
    #[cfg(feature = "sqlite")]
    {
        let eq_flag: i64 =
            graphql_orm::sqlx::query_scalar("SELECT CASE WHEN X'01' = X'0100' THEN 1 ELSE 0 END")
                .fetch_one(fixture.db.pool())
                .await?;
        assert_eq!(eq_flag, 0, "SQLite BLOB must treat 0x01 != 0x0100");
    }
    #[cfg(feature = "postgres")]
    {
        let eq_flag: i32 = graphql_orm::sqlx::query_scalar(
            "SELECT CASE WHEN E'\\\\x01'::bytea = E'\\\\x0100'::bytea THEN 1 ELSE 0 END",
        )
        .fetch_one(fixture.db.pool())
        .await?;
        assert_eq!(eq_flag, 0, "PostgreSQL BYTEA must treat 0x01 != 0x0100");
    }
    #[cfg(feature = "_mssql")]
    {
        let rows = <MssqlBackend as OrmBackend>::fetch_rows(
            fixture.db.pool(),
            "SELECT CASE WHEN CAST(0x01 AS VARBINARY(64)) = CAST(0x0100 AS VARBINARY(64)) \
             THEN 1 ELSE 0 END AS eq_flag, \
             CASE WHEN CAST(0xFF61 AS VARBINARY(64)) = CAST(0xFF6100 AS VARBINARY(64)) \
             THEN 1 ELSE 0 END AS fallback_eq_flag",
            &[],
        )
        .await?;
        let eq_flag: i32 = rows[0].try_get("eq_flag")?;
        let fallback_eq_flag: i32 = rows[0].try_get("fallback_eq_flag")?;
        assert_eq!(
            eq_flag, 1,
            "SQL Server live engine right-pads VARBINARY with 0x00: 0x01 = 0x0100"
        );
        assert_eq!(
            fallback_eq_flag, 1,
            "SQL Server live engine treats fallback 0xFF61 ('a') == 0xFF6100 ('a\\0')"
        );
    }

    // 2. Insert a dataset exercising:
    //    - Valid IPv4 & IPv6 addresses with trailing 0x00 octets (`0.0.0.0`, `192.0.2.0`,
    //      `::`, `2001:db8::`) — fixed-width per family, completely immune to 0x00 padding.
    //    - Trailing-NUL fallback strings (`"a"`, `"a\0"`, `"a\0\0"`) on SQLite and SQL Server.
    //      (PostgreSQL UTF-8 `TEXT` forbids embedded NUL bytes with SQLSTATE 22021, so PG
    //      tests valid trailing-zero IPs + non-NUL fallback strings.)
    //    - NULL rows.
    let mut rows: Vec<(&str, Option<&str>)> = vec![
        ("pad-v4-zero", Some("0.0.0.0")),
        ("pad-v4-tail", Some("192.0.2.0")),
        ("pad-v4-next", Some("192.0.2.1")),
        ("pad-v6-zero", Some("::")),
        ("pad-v6-tail", Some("2001:db8::")),
        ("pad-v6-next", Some("2001:db8::1")),
        ("pad-null-2", None),
        ("pad-null-1", None),
    ];
    #[cfg(feature = "postgres")]
    {
        rows.extend([
            ("pad-fb-b", Some("a")),
            ("pad-fb-a", Some("aa")),
            ("pad-fb-c", Some("b")),
        ]);
    }
    #[cfg(not(feature = "postgres"))]
    {
        // Assigned out-of-order PKs so SQL Server's 0x00-padded tie (PK order:
        // pad-fb-a, pad-fb-b, pad-fb-c) is observably distinct from SQLite's exact
        // length order (`"a"` = pad-fb-b < `"a\0"` = pad-fb-a < `"a\0\0"` = pad-fb-c).
        rows.extend([
            ("pad-fb-c", Some("a\0\0")),
            ("pad-fb-a", Some("a\0")),
            ("pad-fb-b", Some("a")),
        ]);
    }

    for (id, ip) in &rows {
        PaddingParityDevice::insert(
            &fixture.db,
            CreatePaddingParityDeviceInput {
                id: (*id).to_string(),
                ip_address: ip.map(str::to_string),
            },
        )
        .await?;
    }

    // `verify_sort_keys` compares exact stored `&[u8]` length & bytes in Rust, so even
    // SQL Server trailing-NUL fallback rows round-trip with 0 mismatches.
    let verify = fixture.db.verify_sort_keys::<PaddingParityDevice>().await?;
    assert_eq!(verify.scanned, rows.len() as u64);
    assert_eq!(verify.mismatched, 0);

    // Expected order for valid IPv4/IPv6 addresses (identical on ALL THREE backends —
    // proves valid IPv4/IPv6 keys with trailing 0x00 octets are completely immune).
    let expected_valid_ip_ids = [
        "pad-v4-zero",
        "pad-v4-tail",
        "pad-v4-next",
        "pad-v6-zero",
        "pad-v6-tail",
        "pad-v6-next",
    ];
    let expected_fallback_ids: [&str; 3] = {
        #[cfg(feature = "sqlite")]
        {
            // Exact byte+length comparison: `"a"` < `"a\0"` < `"a\0\0"`.
            ["pad-fb-b", "pad-fb-a", "pad-fb-c"]
        }
        #[cfg(feature = "postgres")]
        {
            // `"a"` < `"aa"` < `"b"`.
            ["pad-fb-b", "pad-fb-a", "pad-fb-c"]
        }
        #[cfg(feature = "_mssql")]
        {
            // SQL Server VARBINARY 0x00 right-padding makes `"a"`, `"a\0"`, `"a\0\0"`
            // compare equal; the PK tie-breaker orders them strictly by PK ASC!
            ["pad-fb-a", "pad-fb-b", "pad-fb-c"]
        }
    };
    let expected_asc: Vec<String> = expected_valid_ip_ids
        .into_iter()
        .chain(expected_fallback_ids)
        .chain(["pad-null-1", "pad-null-2"])
        .map(str::to_string)
        .collect();

    // Expected runtime keyset DESC order (NULLS LAST, PK ASC tie-breaker).
    let expected_desc: Vec<String> = {
        #[cfg(not(feature = "_mssql"))]
        let fallback_desc = {
            let mut v = expected_fallback_ids.to_vec();
            v.reverse();
            v
        };
        #[cfg(feature = "_mssql")]
        let fallback_desc = expected_fallback_ids.to_vec();
        // On MSSQL the three trailing-NUL fallbacks tie on shadow key, so PK ASC
        // keeps them in ["pad-fb-a", "pad-fb-b", "pad-fb-c"] even under DESC!
        let mut valid_desc = expected_valid_ip_ids.to_vec();
        valid_desc.reverse();
        fallback_desc
            .into_iter()
            .chain(valid_desc)
            .chain(["pad-null-1", "pad-null-2"])
            .map(str::to_string)
            .collect()
    };

    // Assert configured keyset forward & backward pagination across page sizes 1, 2, 3, full
    // is 100% skip-free and duplicate-free even across trailing-NUL ties on SQL Server.
    let full = expected_asc.len();
    for page_size in [1usize, 2, 3, full] {
        let mut collected = Vec::new();
        let mut after = None;
        loop {
            let conn = PaddingParityDevice::keyset_page(
                &fixture.db,
                PaddingParityDeviceWhereInput::default(),
                KeysetPageInput {
                    limit: Some(page_size as i64),
                    after,
                    include_total_count: false,
                },
            )
            .await
            .map_err(|e| format!("padding runtime keyset DESC forward failed: {e:?}"))?;
            collected.extend(conn.edges.iter().map(|e| e.node.id.clone()));
            if !conn.page_info.has_next_page {
                break;
            }
            after = conn.page_info.end_cursor;
        }
        assert_eq!(
            collected, expected_asc,
            "padding configured keyset forward mismatch at page_size={page_size}"
        );

        let mut back_pages: Vec<Vec<String>> = Vec::new();
        let mut before = None;
        loop {
            let conn = PaddingParityDevice::keyset_connection_page(
                &fixture.db,
                PaddingParityDeviceWhereInput::default(),
                KeysetConnectionInput {
                    first: None,
                    after: None,
                    last: Some(page_size as i64),
                    before,
                    include_total_count: false,
                },
            )
            .await
            .map_err(|e| format!("padding runtime keyset DESC backward failed: {e:?}"))?;
            back_pages.push(conn.edges.iter().map(|e| e.node.id.clone()).collect());
            if !conn.page_info.has_previous_page {
                break;
            }
            before = conn.page_info.start_cursor;
        }
        back_pages.reverse();
        let back_flat: Vec<String> = back_pages.into_iter().flatten().collect();
        assert_eq!(
            back_flat, expected_asc,
            "padding configured keyset backward mismatch at page_size={page_size}"
        );
    }

    // Assert runtime keyset DESC forward & backward pagination across page sizes 1, 2, 3, full.
    let desc_order = PaddingParityDeviceKeysetOrderByInput::ordered([(
        PaddingParityDeviceOrderField::IpAddress,
        OrderDirection::Desc,
    )])
    .expect("build desc keyset order");
    for page_size in [1usize, 2, 3, full] {
        let mut collected = Vec::new();
        let mut after = None;
        loop {
            let conn = PaddingParityDevice::keyset_connection_page_ordered(
                &fixture.db,
                PaddingParityDeviceWhereInput::default(),
                Some(desc_order.clone()),
                KeysetConnectionInput {
                    first: Some(page_size as i64),
                    after,
                    last: None,
                    before: None,
                    include_total_count: false,
                },
            )
            .await
            .map_err(|e| format!("padding runtime keyset DESC forward failed: {e:?}"))?;
            collected.extend(conn.edges.iter().map(|e| e.node.id.clone()));
            if !conn.page_info.has_next_page {
                break;
            }
            after = conn.page_info.end_cursor;
        }
        assert_eq!(
            collected, expected_desc,
            "padding runtime keyset DESC forward mismatch at page_size={page_size}"
        );

        let mut back_pages: Vec<Vec<String>> = Vec::new();
        let mut before = None;
        loop {
            let conn = PaddingParityDevice::keyset_connection_page_ordered(
                &fixture.db,
                PaddingParityDeviceWhereInput::default(),
                Some(desc_order.clone()),
                KeysetConnectionInput {
                    first: None,
                    after: None,
                    last: Some(page_size as i64),
                    before,
                    include_total_count: false,
                },
            )
            .await
            .map_err(|e| format!("padding runtime keyset DESC backward failed: {e:?}"))?;
            back_pages.push(conn.edges.iter().map(|e| e.node.id.clone()).collect());
            if !conn.page_info.has_previous_page {
                break;
            }
            before = conn.page_info.start_cursor;
        }
        back_pages.reverse();
        let back_flat: Vec<String> = back_pages.into_iter().flatten().collect();
        assert_eq!(
            back_flat, expected_desc,
            "padding runtime keyset DESC backward mismatch at page_size={page_size}"
        );
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Entry point: runs all four acceptance sections on one owned DB per backend
// ---------------------------------------------------------------------------

#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "requires a test-owned disposable database container"
)]
async fn live_cross_backend_canonical_sort_key_parity_acceptance() -> TestResult {
    let mut fixture = OwnedFixture::start("sort-normalizer-parity").await?;

    // Bootstrap schema for parity ordering, writes, composite keys, and padding check.
    fixture
        .apply_entities(
            "v1_sort_normalizer_parity",
            &[
                ParitySite::metadata(),
                ParityDevice::metadata(),
                TenantParityDevice::metadata(),
                PaddingParityDevice::metadata(),
            ],
            false,
        )
        .await?;

    let result = async {
        run_ordering_and_keyset_parity(&fixture).await?;
        run_write_path_i1_verification(&fixture).await?;
        run_migration_validation_and_rebuild(&fixture).await?;
        run_varbinary_padding_parity_check(&fixture).await?;
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;

    let cleanup = fixture.cleanup();
    result?;
    cleanup?;
    Ok(())
}
