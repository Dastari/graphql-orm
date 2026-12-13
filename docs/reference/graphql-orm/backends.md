---
title: "Backend Features"
kind: reference
status: active
owner: graphql-orm-maintainers
last_reviewed: 2026-12-13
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
  PostgreSQL driver, Tokio runtime, and Rustls with `ring`; it does not activate
  `sqlx-sqlite`. With `sslmode=verify-ca` the ORM's connect functions may install
  `ring` process-wide, and a pool that you build needs
  [a startup call](#sslmodeverify-ca-with-two-rustls-providers)
- `postgres-hybrid-tls` - the `postgres` backend with hybrid post-quantum TLS key
  exchange through `aws-lc-rs`; select it
  [instead of `postgres`](#opting-in-on-postgresql)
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

By default, rustls database connections from `graphql-orm` use **classical TLS
key exchange only**. PostgreSQL connections can opt in to the hybrid
post-quantum group `X25519MLKEM768`:

| Feature | TLS stack | Hybrid `X25519MLKEM768` |
| --- | --- | --- |
| `postgres` | SQLx 0.8.6 rustls, `ring` provider | No |
| `postgres-hybrid-tls` | SQLx 0.8.6 rustls, `aws-lc-rs` provider | Offered first, with classical fallback |
| `mssql-rustls` | Tiberius 0.12.4 (workspace fork) rustls, `ring` by default | No |
| `mssql` | Tiberius 0.12.4 (workspace fork), platform native TLS | Not configured or tested by `graphql-orm` |
| `sqlite` | No network transport | n/a |

`ring` has no ML-KEM implementation, so a rustls client built on it cannot
offer a hybrid group.

### Opting in on PostgreSQL

Select `postgres-hybrid-tls` **instead of** `postgres`:

```toml
graphql-orm = { git = "https://github.com/Dastari/graphql-orm.git", rev = "<reviewed-full-40-character-commit-sha>", default-features = false, features = ["postgres-hybrid-tls"] }
```

It is the same PostgreSQL backend: `backend = "postgres"` in macros, the same API
and the same `sslmode`, certificate and host name checks, root certificates and
TLS versions (1.2 and 1.3). Only the cryptographic provider changes. The build
needs a C compiler for `aws-lc-sys`. Other packages forward the selection as
`graphql-orm-ai/postgres-hybrid-tls`, `graphql-orm-ai-harnesses/postgres-hybrid-tls`
and `graphql-orm-backup/orm-postgres-hybrid-tls`.

**One crate can undo it.** Cargo combines the features of every crate in the
build, and SQLx uses `ring` whenever anything enables it, with or without
`aws-lc-rs`. The opt-in therefore guards against three cases:

- `postgres` and `postgres-hybrid-tls` together, also through a companion
  package, fail the build.
- A direct `sqlx` dependency with `runtime-tokio-rustls`, `tls-rustls` or any
  `tls-rustls-ring*` feature cannot be seen at compile time.
  `Database::connect_postgres` and `connect_postgres_with_options` inspect what
  SQLx offers and return `Error::Configuration` before they connect unless the
  hybrid group comes first. Use `sqlx/runtime-tokio` in your own manifest;
  `graphql-orm` supplies the TLS feature. `cargo tree -e features -i sqlx-core`
  names the crate responsible.
- A pool that your application builds itself is outside the ORM's control. The
  ORM logs an error when you wrap such a pool in `Database`, and reports nothing
  when you pass a `PgPool` directly to a query, schema introspection or a
  repository helper. Call `graphql_orm::db::verify_postgres_hybrid_tls()` at
  startup and stop if it fails:

```rust,ignore
graphql_orm::db::verify_postgres_hybrid_tls()?;
let pool = sqlx::PgPool::connect(&database_url).await?;
```

Do not enable a native TLS feature of `sqlx` either. The platform's library then
replaces `aws-lc-rs`, and its trust store replaces the bundled root certificates.
The check refuses this only if that library does not offer the hybrid group
first; OpenSSL 3.5 does offer it first.

**The server decides.** The check proves what the client offers. PostgreSQL then
applies its own order (`ssl_prefer_server_ciphers`, on by default), so configure
it too:

- PostgreSQL 18 with OpenSSL 3.5 or later supports the group, but does not enable
  it by default. List it first:
  `ssl_groups = 'X25519MLKEM768:X25519:prime256v1'`. If `X25519` comes first, the
  server selects classical key exchange even for a hybrid client.
- PostgreSQL 17 and earlier accept a single elliptic curve and cannot select the
  hybrid group. Connections still work through classical key exchange, and no
  error or log entry reports it.

`openssl s_client -starttls postgres -connect <host>:5432` (OpenSSL 3.5 or later)
prints `Negotiated TLS1.3 group: X25519MLKEM768` when the server is ready. To
check the application's own connections, capture one and read the key-share group
of the `ServerHello`: `0x11EC` (4588) is `X25519MLKEM768`.

**Encryption is still your setting.** The feature does not change `sslmode`. SQLx's
default, `prefer`, accepts a plaintext connection, and `require` does not verify the
server. Use `sslmode=verify-full` with `sslrootcert`. Hybrid key exchange protects
recorded traffic against later decryption; server certificates and their
signatures stay classical.

A build can also contain `ring` for another client, such as `mssql-rustls`,
without affecting PostgreSQL; see the next section for `sslmode=verify-ca`.

### `sslmode=verify-ca` with two rustls providers

Many builds contain both rustls providers: `ring` from the `postgres` feature and
`aws-lc-rs` from an HTTPS client. With `sslmode=verify-ca`, and only with that
mode, SQLx verifies certificates with rustls's process-wide provider. rustls
panics when a build has two providers and the process has not installed one.

For that mode, `Database::connect_postgres` and `connect_postgres_with_options`
install the provider of the selected feature, `ring` for `postgres` and
`aws-lc-rs` for `postgres-hybrid-tls`, if the process has none. They never replace
a provider that your application installed. Certificate checks are the same in both
cases.

rustls accepts one installation per process, so your application must install its
own provider before the first connect. During or after a `verify-ca` connect,
`install_default()` can return an error, and `install_default().expect(..)` then
panics. Install a provider at startup in these cases:

- **You build the `PgPool` yourself.** The ORM receives it after it has
  connected, so SQLx can panic before the ORM can help.
- **Other clients should use a different provider.** Clients that follow the
  process-wide provider use whatever is installed when they are created. Among
  them are `mssql-rustls`, the AI provider clients and the router's HTTP clients.
  With `ring`, they cannot offer hybrid `X25519MLKEM768`. Installing `aws-lc-rs`
  keeps it for them and does not change the key exchange of `postgres`, where SQLx
  still uses `ring`.

Add `rustls` 0.23 with the feature of the provider that you choose, and enable its
`prefer-post-quantum` feature if you want `aws-lc-rs` to offer the hybrid group
first:

```rust,ignore
// Before any database pool or HTTPS client is created.
rustls::crypto::aws_lc_rs::default_provider()
    .install_default()
    .expect("no other rustls provider is installed yet");
let pool = sqlx::PgPool::connect(&database_url).await?;
```

`rustls::crypto::ring::default_provider()` works the same way with the `ring`
feature. Use `sslmode=verify-full` where you can: `verify-ca` does not check the
host name.

### SQL Server

Hybrid key exchange for SQL Server is not supported yet and remains tracked in
[#1467](https://github.com/Dastari/graphql-orm/issues/1467). `mssql-rustls` uses
`ring` unless the process installs another provider; `graphql-orm` does not test
SQL Server with one. With `mssql`, the platform's TLS library (OpenSSL, Schannel
or Security Framework) chooses the groups, so do not assume that it negotiates a
hybrid one.

### Other clients and network protection

Outbound HTTPS, JWKS, AI provider and S3 clients in the companion packages are
separate. `graphql-orm-ai` (`provider-tls-aws-lc`), `graphql-orm-storage` (`s3`)
and `graphql-orm-router` prefer hybrid `X25519MLKEM768` with classical `X25519`
fallback (#1463). That does not affect database connections.

If you need post-quantum protection for database traffic that the table above
does not cover, protect the network path: a private network or VPC, a loopback
connection to a co-located database, a WireGuard or IPsec tunnel configured for
post-quantum resistance, or a post-quantum-capable TLS proxy in front of the
database. Keep database TLS and certificate validation enabled as well.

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
