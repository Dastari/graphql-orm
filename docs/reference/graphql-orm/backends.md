---
title: "Backend Features"
kind: reference
status: active
owner: graphql-orm-maintainers
last_reviewed: 2026-12-11
review_by: 2027-02-01
supersedes: []
---

# Backend Features

Backend features compile database support. They do not, by themselves, grant permission to mutate a
database schema. Schema ownership and migration behavior are controlled by runtime policy; see
[Schema Management](schema-management.md).

## Features

```toml
graphql-orm = { git = "https://github.com/Dastari/graphql-orm.git", rev = "<reviewed-full-40-character-commit-sha>", version = "0.143.0", default-features = false, features = ["sqlite"] }
```

Available backend features:

- `sqlite` - SQLite read/write/query/migration support using SQLx's SQLite
  driver and Tokio runtime; it does not activate `sqlx-postgres` or SQLx TLS
- `postgres` - PostgreSQL read/write/query/migration support using SQLx's
  PostgreSQL driver, Tokio runtime, and Rustls; it does not activate
  `sqlx-sqlite`
- `mssql` - Microsoft SQL Server reads and deliberate external-schema DML
  through Tiberius with native TLS; compatibility constructors remain physically
  read-only, and the feature activates neither SQLx SQLite nor SQLx PostgreSQL
- `mssql-rustls` - Microsoft SQL Server reads and deliberate external-schema
  DML through Tiberius with `rustls` + `ring` (without `aws-lc-sys`,
  `native-tls`, or `openssl-sys`); same capabilities and limits as `mssql`

SQLite and PostgreSQL also implement equivalent owned runtime-schema row
decoding with exact backend types. MSSQL static generated reads remain
supported, but MSSQL runtime-schema decoding is explicitly unsupported in this
release. See [Runtime records](runtime-records.md#backend-mappings).

SQL Server schema ownership remains external. `ExternalWritable` supports the
generated entity/repository DML and transaction contracts, but not managed
migrations, backup/restore, runtime-schema writes, managed full-text indexes,
or managed RLS. See [Microsoft SQL Server](mssql.md).

Optional non-backend features:

- `spatial` - opt-in support for `#[graphql_orm(spatial(...))]` columns,
  `#[filterable(type = "spatial")]` predicates, and the
  `graphql_orm::graphql::orm::spatial` GeoJSON/topology helpers (`geo`,
  `geo-types`, and `geojson`). Disabled by default so non-spatial builds on
  `sqlite`, `postgres`, and `mssql` do not compile or link geometry crates.
- `auth-agql` - optional bridge for accepted principals, safe `AuthSubject` /
  `DbAuthContext` projections, declared assurance and host-configured current
  authority checks. Use the reviewed revision in the workspace manifest; see the
  [generated dependency inventory](../workspace-packages.md) and
  [accepted-request workflow](agql-auth-bridge.md#accepted-request-and-current-authority).

The `mssql` and `mssql-rustls` features each activate optional `tiberius`,
`tokio-util`, and Tokio TCP support. See [SQL Server feature selection](mssql.md#feature-selection).

Generated calendar-date filters use the selected database's date clock:
PostgreSQL session `CURRENT_DATE`, SQL Server's server-local `GETDATE()`, and
SQLite UTC `date('now')`. These clocks are not silently unified. Configure the
PostgreSQL session or SQL Server deployment clock according to application
policy; the ORM does not hard-code an application timezone. SQLite spatial
fallback evaluates its residual predicates with one UTC date anchor matching
SQLite's date basis.

Normal application setup can stay on `graphql-orm` types:

```rust
let sqlite = graphql_orm::db::Database::<graphql_orm::SqliteBackend>::connect_sqlite(
    "sqlite://app.db",
)
.await?;

let postgres = graphql_orm::db::Database::<graphql_orm::PostgresBackend>::connect_postgres(
    std::env::var("DATABASE_URL")?,
)
.await?;
```

`graphql_orm::sqlx` remains re-exported for compatibility and advanced pool customization, but
generated repository helpers and runtime query APIs now return `graphql_orm::Result<T>`.

## Database client TLS and post-quantum key exchange

Rustls database client connections from `graphql-orm` (`postgres` and
`mssql-rustls`) use **classical TLS key exchange only** and do not negotiate
the hybrid post-quantum `X25519MLKEM768` group, while `mssql` (`native-tls`)
leaves group selection to the platform TLS library and is neither configured
nor tested for `X25519MLKEM768` by `graphql-orm`:

| Feature | TLS stack | Locked crates | Hybrid `X25519MLKEM768` |
| --- | --- | --- | --- |
| `postgres` | SQLx rustls, `ring` provider (`sqlx/runtime-tokio-rustls`) | `sqlx` 0.8.6 | No |
| `mssql-rustls` | Tiberius rustls, `ring`-only provider | `tiberius` 0.12.4 (workspace fork) | No |
| `mssql` | Platform native TLS (`native-tls`) | `tiberius` 0.12.4 (workspace fork) | Not configured by `graphql-orm` |
| `sqlite` | No network transport | n/a | n/a |

- `ring` has no ML-KEM implementation, so a rustls client built on the `ring`
  provider cannot offer `X25519MLKEM768`. `graphql-orm` currently selects the
  `ring` variant of each driver's TLS stack, and the Tiberius fork keeps
  `tokio-rustls` `ring`-only. The `mssql-rustls` and `postgres` features
  therefore negotiate classical key exchange (such as `X25519`) regardless of
  how the server is configured.
- With `mssql`, the operating system's TLS library (OpenSSL, Schannel or
  Security Framework) chooses the key-exchange groups. `graphql-orm` neither
  configures nor tests post-quantum groups on that path, so do not assume it
  negotiates a hybrid group.
- Adopting an `aws-lc-rs` provider with `rustls/prefer-post-quantum` for these
  database clients depends on the SQLx and Tiberius TLS stacks and is tracked
  in [#1467](https://github.com/Dastari/graphql-orm/issues/1467). Enabling an
  `aws-lc-rs` feature on the driver crates in your own manifest does not change
  this: `graphql-orm` already enables the `ring` variant, and Cargo features
  are additive.

Outbound HTTPS, JWKS, AI provider and S3 clients in the companion packages are
different. `graphql-orm-ai` (`provider-tls-aws-lc`), `graphql-orm-storage`
(`s3`) and `graphql-orm-router` prefer hybrid `X25519MLKEM768` with classical
`X25519` fallback through `rustls/prefer-post-quantum` (#1463). That change does
not reach database sessions opened by `graphql-orm`.

If your threat model requires post-quantum protection for database traffic
today, do not rely on database-client TLS alone. Protect the network path with a
layer that provides it: a private network or VPC, a loopback connection to a
co-located database, a WireGuard or IPsec tunnel configured for post-quantum
resistance, or a post-quantum-capable TLS proxy in front of the database. Keep
database-client TLS and certificate validation enabled as well. It still
authenticates the server and protects the session against classical attackers.

## Spatial Support

Spatial fields (`#[graphql_orm(spatial(...))]`), spatial `where` predicates
(`#[filterable(type = "spatial")]`), and `graphql_orm::graphql::orm::spatial`
require the opt-in `spatial` Cargo feature on `graphql-orm` (which activates
`graphql-orm-macros/spatial`, `geo`, `geo-types`, and `geojson`). Spatial
fields and topological `where` predicates are supported by the `postgres` and
`sqlite` backends with different execution models.

Postgres uses native PostGIS `geometry(<type>, <srid>)` columns. When `index = true`, managed
migrations create a GiST spatial index and predicates render to PostGIS functions.

SQLite stores spatial fields as GeoJSON in `TEXT` columns. Writes validate that the value is a
GeoJSON geometry of the declared type, and spatial predicates are evaluated in Rust after rows are
loaded. Other SQL-able filters in the same `where` input are still pushed into SQLite first so the
Rust topology check sees a smaller candidate set. This keeps application code portable, but it is not
spatial-indexed and can be inefficient on large tables. `index = true` is accepted on SQLite for
schema portability, but no SQLite index is created.

The `mssql` backend still rejects `#[graphql_orm(spatial(...))]` at compile time in this phase.

SQLite has several industry-standard spatial options, but they have different semantics and
deployment costs:

- SpatiaLite is the best fit for exact OGC-style predicates and `CreateSpatialIndex`. It requires
  extension loading, spatial metadata tables, and GEOS-backed functions.
- SQLite R*Tree is available through SQLite's R*Tree module and is useful for bounding-box
  prefiltering, but it does not provide exact topology predicates by itself.
- GeoPackage is an interoperable SQLite-based GIS container with geometry metadata and RTree
  conventions. It is useful for file exchange but heavier for ORM-managed application schemas.

The recommended future path for indexed exact SQLite predicates is an optional `spatialite` feature.
Plain R*Tree should be reserved for explicit bounding-box APIs or as a prefilter, not as the source
of exact `contains`/`within`/`overlaps` semantics.

## Full-Text Search Support

Full-text search is exposed through the same generated API on supported backends:

- Postgres uses a managed shadow table with `tsvector`, `tsquery`, `ts_rank_cd`, and a GIN index on
  `document_vector`. Native search is used for authenticated requests with `DbAuthContext` as well
  as anonymous requests.
- SQLite creates an FTS5 virtual table with the `unicode61` tokenizer by default. If native FTS
  execution is unavailable at runtime and fallback is enabled, query helpers can fall back to the
  deterministic Rust scorer over loaded entities.
- MSSQL rejects full-text search declarations (`search(...)`, `searchable(...)`,
  `search_json(...)`, `search_relation(...)`, `allow_search_document`,
  `query_shapes` containing `"search"`, and `operation_authorization` targeting
  `"search"`) at compile time; managed full-text execution and maintenance are
  supported on SQLite and PostgreSQL only.

Search documents are denormalized per entity. Local `searchable(...)` fields are maintained by
generated ORM writes. Writes made outside `graphql-orm` require an explicit rebuild before native
search indexes reflect the new data.

Native Postgres and SQLite FTS5 search paths push scoring, ordering, limit, offset, and count into
SQL. The Rust fallback path is reserved for missing native structures or explicit fallback use; it is
not used to mask arbitrary native search errors.

Postgres SQL shape:

```sql
CREATE TABLE __graphql_orm_search_articles (
  entity_pk TEXT PRIMARY KEY,
  entity_pk_json JSONB NOT NULL,
  document_text TEXT NOT NULL,
  document_vector TSVECTOR NOT NULL,
  updated_at BIGINT NOT NULL
);

CREATE INDEX idx_gom_search_articles_vector
ON __graphql_orm_search_articles
USING GIN (document_vector);
```

SQLite SQL shape:

```sql
CREATE VIRTUAL TABLE __graphql_orm_fts_articles
USING fts5(
  entity_pk UNINDEXED,
  weight_a,
  weight_b,
  weight_c,
  weight_d,
  document_text,
  tokenize = 'unicode61'
);
```

Future MySQL support should use `FULLTEXT` indexes for local fields and the same denormalized shadow
table strategy when related fields are included. Future MSSQL support should target full-text
catalogs and `CONTAINSTABLE`/`FREETEXTTABLE`; current MSSQL DML does not maintain a search index.

## Single-Backend Builds

When exactly one backend feature is enabled, the compatibility shorthand remains available:

- entities can omit `backend = "..."`
- `schema_roots!` can omit `backend`
- `graphql_orm::DbPool` and `graphql_orm::DbRow` are exported aliases

This keeps existing SQLite and PostgreSQL applications working unchanged.

## Multi-Backend Workspaces

Cargo feature unification can enable more than one backend on the same `graphql-orm` package. For
example, one workspace can have:

- `auth-service` using SQLite
- `legacy-reporting-service` using SQL Server

In that mode, backend selection must be explicit:

```rust
#[graphql_entity(
    backend = "mssql",
    table = "dbo.Jobs",
    plural = "Jobs",
    schema_policy = "external_read_only"
)]
pub struct Job {
    #[primary_key]
    #[graphql_orm(db_column = "JobId")]
    pub id: i32,
}

schema_roots! {
    backend: "mssql",
    schema_policy: "external_read_only",
    query_custom_ops: [],
    entities: [Job],
}
```

In multi-backend builds, `DbPool` and `DbRow` are intentionally not exported. Use explicit backend
types:

```rust
graphql_orm::db::Database::<graphql_orm::MssqlBackend>
graphql_orm::db::Database::<graphql_orm::SqliteBackend>
graphql_orm::db::Database::<graphql_orm::PostgresBackend>
```

When a single GraphQL service needs to compose entities from two or more distinct backends and
ownership policies (such as an `external_read_only` SQL Server root set paired with a `managed`
SQLite projection cache) into one unified GraphQL schema and catalogue, use
[`compose_schema_roots!`](composed-root-sets.md).

## Naming configuration

GraphQL naming is independent from backend features. It is selected per build
by the `GRAPHQL_ORM_RESOLVER_CASE`, `GRAPHQL_ORM_ARGUMENT_CASE` and
`GRAPHQL_ORM_FIELD_CASE` environment variables, which replaced the
`resolver-case-*`, `argument-case-*` and `field-case-*` features. See
[naming configuration](macros-and-attributes.md#naming-configuration).
