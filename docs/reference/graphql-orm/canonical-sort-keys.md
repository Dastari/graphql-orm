---
title: "Canonical cross-backend sort keys"
kind: reference
status: active
owner: graphql-orm-maintainers
last_reviewed: 2026-12-08
review_by: 2027-06-08
supersedes: []
---

# Canonical cross-backend sort keys

`SortNormalizer` lets an entity sort a `String` or `Option<String>` column by a
deterministic binary sort key stored in a hidden shadow column, giving identical
B-tree-indexed ordering and keyset pagination across SQLite, PostgreSQL, and
Microsoft SQL Server without changing the GraphQL schema or the stored source
value.

See [ADR-0017](../../decisions/ADR-0017-stored-canonical-sort-keys.md) for the
architectural rationale and
[Add a canonical sort key](../../how-to/add-canonical-sort-key.md) for the
step-by-step rollout workflow.

## Field attribute syntax

Declare `#[sortable]` together with `#[graphql_orm(sort_normalizer = Path)]` on
a `String` or `Option<String>` column:

```rust
use graphql_orm::{IpAddrSortNormalizer, SortNormalizer};

#[derive(GraphQLEntity, SimpleObject)]
#[graphql_entity(table = "devices", schema_policy = "managed")]
pub struct Device {
    #[primary_key]
    pub id: String,
    #[sortable]
    #[graphql_orm(sort_normalizer = IpAddrSortNormalizer)]
    pub ip_address: Option<String>,
}
```

- `sort_normalizer = Path` — path to a zero-sized marker type implementing
  `graphql_orm::SortNormalizer<str>`.
- `sort_column = "..."` (optional on owned schemas; **required** on
  `external_read_only` and `external_writable` schemas) — physical SQL name of
  the hidden binary shadow column. When omitted on owned schemas, defaults to
  `<db_column>__sort`.

## `SortNormalizer` trait contract

```rust
pub trait SortNormalizer<T: ?Sized = str>: 'static {
    const ID: &'static str;
    const MAX_LEN: usize;
    fn sort_key(value: &T) -> Vec<u8>;
}
```

- **`ID`**: stable, versioned identifier for the byte layout (for example
  `"graphql_orm.ip_addr.v1"`). Bump `ID` whenever the byte layout changes, and
  run `Database::rebuild_sort_keys` before relying on the new order.
- **`MAX_LEN`**: compile-time upper bound on output length (`1..=1024`).
  Determines the SQL Server `VARBINARY(MAX_LEN)` column width and bounds every
  generated key.
- **`sort_key(value)`**: must be pure, deterministic, and total (never panic on
  arbitrary input). Any output longer than `MAX_LEN` is deterministically
  truncated to `MAX_LEN` bytes at runtime. `Option::None` always maps to SQL
  `NULL` and never invokes `sort_key`.

## Built-in `IpAddrSortNormalizer` wire specification

`graphql_orm::IpAddrSortNormalizer` implements `SortNormalizer<str>` with:

- `ID = "graphql_orm.ip_addr.v1"`
- `MAX_LEN = 64`

The wire format is frozen for `v1` and orders values bytewise as
**IPv4 < IPv6 < unparseable strings** (`NULL` follows standard SQL / ORM
`NULLS` ordering):

| Input class | Encoded bytes | Length | Notes |
| --- | --- | --- | --- |
| Valid IPv4 (`std::net::Ipv4Addr`) | `0x04 \|\| octets[0..4]` | 5 bytes | Strict Rust `Ipv4Addr` parser (no leading-zero octets, no CIDR suffix) |
| Valid IPv6 (`std::net::Ipv6Addr`) | `0x06 \|\| octets[0..16]` | 17 bytes | Full 128-bit big-endian octets; IPv4-mapped `::ffff:a.b.c.d` parses as IPv6 (`0x06`), distinct from IPv4 (`0x04`); zone IDs (`%eth0`) and CIDR suffixes are unparseable |
| Unparseable string (including empty, whitespace-padded, CIDR, zone ID, hostname) | `0xFF \|\| raw_utf8[..min(len, 63)]` | 1..=64 bytes | Preserves deterministic UTF-8 byte order after all valid IP addresses without failing writes |

## Storage, schema, and migration layout

Each `sort_normalizer` field emits one hidden `ColumnDef` and one non-unique
B-tree `IndexDef`:

- **Column SQL type**: `BLOB` (SQLite), `BYTEA` (PostgreSQL),
  `VARBINARY(<MAX_LEN>)` (SQL Server).
- **Nullability**: always `NULL`able in DDL so existing populated tables can
  apply the additive column migration without a full-table rewrite before
  running `rebuild_sort_keys`.
- **Index**: non-unique B-tree index on the shadow column, named via the ORM's
  bounded generated identifier convention (`idx_<table>_<shadow_col>`).
- **Zero public exposure**: the shadow column has `api_name = ""`,
  `is_readable = false`, `is_filterable = false`, `is_sortable = false`, and is
  excluded from `column_names()`, GraphQL SDL, inputs, subscriptions, operation
  / semantic / resolver / client catalogues, and `RelationReadability`.

## Routed and non-routed surfaces

### Routed to the shadow column

- Generated `OrderBy` queries (ascending, descending, ties, `NULL`s).
- Batched relation `orderBy` queries.
- Configured `keyset = "..."` and runtime keyset pagination cursors:
  - The cursor encodes the normalized bytes as `KeysetValue::Bytes` and applies
    keyset predicates against the shadow column.
  - Authorization (`read_policy`, field capability) continues to check the
    source field's GraphQL `api_name`.
  - Cursors issued before adopting `sort_normalizer` on a field carry
    `KeysetValue::String` and are rejected with `OrmErrorCode::CursorInvalid`.
- Every ORM write path maintains Invariant I1 (shadow column equals
  `sort_key(source)` for `Some(s)` and `NULL` for `None`) **after**
  `WriteInputTransform` runs:
  - GraphQL `create`, nested `create`, `update`, `upsert`, `updateMany` / bulk
    updates, and `dependent_deletes` `SET NULL` updates.
  - Repository `insert`, `insert_if_absent`, `upsert`, `update`, `patch`,
    `update_many`, `compare_and_swap`, append-only `insert`, and composite-key
    writes.

### Not routed (stays on the source column)

- GraphQL `filter` inputs and SQL `WHERE` equality / `LIKE` / range predicates.
- `#[unique]` constraints, `DISTINCT`, and `GROUP BY`.
- `SearchDocument` indexing and `#[derived_scalar]` expressions.
- Runtime Schema IR (`runtime_schema`): sort-keyed entities are explicitly
  refused with `RuntimeSchemaDiagnosticCode::UnsupportedCapability`.

## Compile-time validation rules

The `GraphQLEntity` derive rejects invalid declarations at compile time:

1. Missing `#[sortable]` on the field (error suggests adding `#[sortable]`).
2. `#[graphql_orm(order = false)]` on the field.
3. `#[graphql_orm(private)]` on the field.
4. `#[primary_key]` field.
5. Rust type other than `String` or `Option<String>`.
6. Relation field (`#[has_one]`, `#[has_many]`, `#[belongs_to]`).
7. `#[skip_db]` field.
8. JSON field (`#[json_field]` / `#[graphql_orm(json)]`).
9. Explicit SQL `#[graphql_orm(default = "...")]` on the field (cannot be
   computed by Rust on database-applied defaults).
10. `#[transform(read = "...")]` on the field (read transforms would diverge
    from the stored sort key).
11. `sort_column` colliding with any declared column or another shadow column.
12. Resolved shadow column name exceeding the backend identifier length limit.
13. Resolved shadow column name using a reserved ORM internal prefix.
14. Missing explicit `sort_column = "..."` on `external_read_only` or
    `external_writable` entities.
15. `SortNormalizer::MAX_LEN == 0` or `SortNormalizer::MAX_LEN > 1024`.
16. Duplicate `sort_normalizer` / `sort_column` attributes, or `sort_column`
    without `sort_normalizer`.

## Security, privacy, and backup behavior

- **`read_policy`**: ordering and keyset pagination on the source field remain
  gated by the source field's `read_policy`; unauthorized callers receive the
  standard `AUTHZ_DENIED` error and never inspect the shadow column.
- **`sensitive`**: mutation hook `changes` automatically redact both the source
  field and the shadow column whenever the source field is marked
  `#[graphql_orm(sensitive)]`.
- **`#[backup(...)]`**:
  - `#[backup(include)]` (default): the shadow column is included in backups and
    restored directly.
  - `#[backup(exclude)]` or `#[backup(redact)]`: the shadow column is excluded
    from backups (`BackupPolicy::Exclude`) so sensitive normalized bytes are
    never leaked into backup artifacts. After restoring such a backup, run
    `Database::rebuild_sort_keys` to repopulate the shadow column from the
    restored or redacted source values.

## Backfill and verification API

Entities declaring at least one `sort_normalizer` field implement
`graphql_orm::SortKeyedEntity` (entities without `sort_normalizer` do not emit
this impl and have zero extra generated code).

- `Database::rebuild_sort_keys::<E>(SortKeyRebuildOptions)` walks the table in
  bounded primary-key keyset batches (default `batch_size = 500`), takes a
  per-batch locking read (`SelectLock::WriteDecision`; SQLite uses
  `TransactionMode::StateMachine`) so concurrent writes cannot interleave a
  stale overwrite, updates only rows whose stored shadow bytes differ from
  `sort_key(source)`, and returns `SortKeyRebuildReport { scanned, mismatched, updated }`.
  When `dry_run == false`, requires a writable `SchemaPolicy`
  (`allows_entity_writes() == true`).
- `Database::verify_sort_keys::<E>(SortKeyRebuildOptions)` forces
  `dry_run = true`, executes read-only batched fetches (permitted under
  `ExternalReadOnly`), and returns `SortKeyRebuildReport` with `updated == 0`
  and `mismatched` equal to the number of rows whose shadow column is `NULL` or
  drifted.
