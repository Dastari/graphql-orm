---
title: "ADR-0017: Stored canonical sort keys via SortNormalizer"
kind: decision
status: accepted
owner: workspace-maintainers
last_reviewed: 2026-12-08
review_by: 2027-06-08
supersedes: []
---

# ADR-0017: Stored canonical sort keys via `SortNormalizer`

## Context

`graphql-orm` targets SQLite, PostgreSQL, and Microsoft SQL Server with portable
GraphQL `OrderBy` queries, batched relation ordering, and opaque keyset
pagination cursors. String-typed domain values such as IPv4/IPv6 addresses,
semantic versions, or normalized natural keys sort lexicographically when stored
as plain `TEXT` / `NVARCHAR` columns (`"10.0.0.10"` before `"10.0.0.2"`), and
each database backend has incompatible native types, collation rules, and
expression indexing semantics:

1. **Runtime SQL expression ordering** (`ORDER BY <dialect expression>`) cannot
   use standard B-tree indexes across all three backends without dialect-specific
   expression/persisted computed columns, diverges in parsing edge cases between
   engines, and complicates keyset cursor comparison predicates.
2. **Backend-specific native column types** (such as PostgreSQL `inet`) break
   cross-backend portability, fail on unparseable legacy rows, and alter the
   GraphQL or storage representation of the source column.
3. **Database triggers or implicit migration backfills** fail under externally
   owned schemas (`ExternalWritable`, `ExternalReadOnly`), violate SQLite /
   PostgreSQL / SQL Server portability, and cannot execute host-defined Rust
   `SortNormalizer` implementations during DDL-only migration plans.

At the same time, introducing canonical sort keys must remain strictly
additive, preserve zero-overhead expansion for entities that do not opt in,
keep generated GraphQL SDL and client discovery metadata unchanged, and uphold
existing authorization (`read_policy`, `sensitive`), backup, and schema-policy
boundaries.

## Decision

1. **Managed binary shadow column:** A field annotated with `#[sortable]` and
   `#[graphql_orm(sort_normalizer = Path)]` (plus optional
   `sort_column = "..."`) declares a single hidden, nullable binary shadow
   column (`BLOB` on SQLite, `BYTEA` on PostgreSQL, and bucketed
   `VARBINARY(16 | 32 | 64 | 128 | 256)` on SQL Server—`VARBINARY(64)` for
   `IpAddrSortNormalizer`) with a default name of `<db_column>__sort` and an
   ordinary B-tree index. Bytewise lexicographical comparison on binary columns
   is identical across SQLite, PostgreSQL, and SQL Server for keys that satisfy
   the `SortNormalizer` padding-parity contract (fixed-width within a comparable
   kind, or no trailing `0x00`), since SQL Server compares `VARBINARY` values by
   right-padding the shorter value with `0x00`.
2. **Pure Rust `SortNormalizer` contract:** Normalization is defined by a
   synchronous, deterministic, total Rust trait (`SortNormalizer<T: ?Sized = str>`)
   with a stable versioned `ID: &'static str` and a bounded `MAX_LEN: usize`
   (`1..=256`, enforced at compile time; custom normalizers with `MAX_LEN > 64`
   on SQL Server tables with very wide composite clustered keys should verify
   staying within SQL Server's 1,700-byte nonclustered index key limit).
   `graphql-orm` ships one built-in normalizer, `IpAddrSortNormalizer`
   (`ID = "graphql_orm.ip_addr.v1"`, `MAX_LEN = 64`), encoding valid IPv4 as
   `0x04 || 4B`, valid IPv6 as `0x06 || 16B`, and unparseable strings as
   `0xFF || raw_utf8[..63]` so IPv4 < IPv6 < unparseable across every backend
   without failing writes.
3. **Write-time maintenance in Rust (Invariant I1):** Every ORM write path
   (GraphQL create/update/upsert/bulk/nested create, repository
   insert/insert-if-absent/upsert/update/patch/bulk/CAS, append-only insert, and
   composite-key writes) computes and binds the shadow column in Rust after
   `WriteInputTransform` runs and before SQL execution. Source fields with SQL
   `default` expressions, `#[transform(read = ...)]`, aliased physical
   `db_column`s, or foreign-key references from a relation declaring
   `on_delete = "set_null"` are rejected at compile time so database-side
   defaults, aliased writes, or `ON DELETE SET NULL` actions cannot bypass Rust
   normalization.
4. **Explicit host-run backfill and verification:** Schema migrations remain
   purely additive DDL (nullable column + index) with no breaking changes to
   `EntityMetadata` or `MigrationStep`. Hosts backfill existing rows and audit
   drift through `Database::rebuild_sort_keys::<E>(options)` (batched primary-key
   keyset scan with per-batch locking reads via `SelectLock::WriteDecision` /
   SQLite `TransactionMode::StateMachine`, updating only mismatched rows) and
   `Database::verify_sort_keys::<E>()` (read-only dry-run audit allowed under
   `ExternalReadOnly`).
5. **Ordering and cursor routing only:** Generated `OrderBy`, relation
   `orderBy`, and keyset pagination route exclusively to the shadow column and
   encode normalized `KeysetValue::Bytes` values inside opaque cursors while
   retaining the source field's GraphQL `api_name`, `read_policy`, and
   `sensitive` redaction (internal shadow columns are stripped from
   `MutationHook` `changes` payloads). Raw SQL `WHERE` / `filter`, `#[unique]`,
   `DISTINCT`, `GROUP BY`, `SearchDocument`, and `#[derived_scalar]` continue to
   target the source column unchanged.
6. **Zero exposure and fail-closed boundaries:** The shadow column is hidden
   from GraphQL SDL, inputs, `SELECT` projections, subscriptions, `MutationHook`
   `changes`, operation / semantic / resolver / client catalogues, and
   `RelationReadability`. Backup policy mirrors the source field
   (`#[backup(include)]` includes the shadow column; `#[backup(exclude)]`,
   `#[backup(redact)]`, and adapter-level `with_column_backup_policy`
   `Exclude` / `Redact` overrides exclude the shadow column so post-restore hosts
   run `rebuild_sort_keys`). Externally owned schemas require an explicit
   `sort_column = "..."` declaration. Runtime Schema IR (`runtime_schema`)
   refuses sort-keyed entities with `UnsupportedCapability` until dynamic
   normalizer registration is designed separately.

## Consequences

### Positive

- Identical, B-tree-indexed canonical ordering and keyset pagination across
  SQLite, PostgreSQL, and SQL Server without dialect-specific SQL functions or
  database triggers.
- Strictly additive SemVer-minor surface with zero macro expansion, SQL, SDL, or
  catalogue impact on entities that do not declare `sort_normalizer`.
- Custom host normalizers use the exact same trait, write maintenance, and
  `rebuild_sort_keys` / `verify_sort_keys` machinery as `IpAddrSortNormalizer`.
- Security and privacy guarantees (`read_policy`, `sensitive` redaction with
  internal shadow columns omitted from hook change payloads, and
  `#[backup(exclude | redact)]` / adapter-level column-policy overrides) stay
  intact with zero shadow-column leakage.

### Negative

- Adds one binary column and B-tree index per normalized field, increasing row
  and index storage proportionally to `MAX_LEN`.
- Adopting `sort_normalizer` on an existing populated table requires an explicit
  host-run `rebuild_sort_keys` pass after applying the additive migration, and
  invalidates previously issued keyset cursors for that sort field
  (`CURSOR_INVALID`).
- Out-of-band SQL writers bypassing the ORM must either compute the documented
  wire bytes or be followed by `rebuild_sort_keys` / `verify_sort_keys`.
- Changing a custom normalizer's byte layout requires a new `ID` and a full
  `rebuild_sort_keys` pass (and invalidates live keyset cursors for that field).

## Supersession

None. This is the initial accepted decision for stored canonical sort keys.
