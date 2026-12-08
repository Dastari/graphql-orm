---
title: "Add a canonical sort key to an entity"
kind: reference
status: active
owner: graphql-orm-maintainers
last_reviewed: 2026-12-08
review_by: 2027-06-08
supersedes: []
---

# Add a canonical sort key to an entity

Use this guide when adding `#[graphql_orm(sort_normalizer = ...)]` to an
existing entity table so `OrderBy` and keyset pagination sort canonically
across SQLite, PostgreSQL, and SQL Server without downtime or full-table DDL
rewrites.

For the full contract and `IpAddrSortNormalizer` wire format, see the
[canonical sort keys reference](../reference/graphql-orm/canonical-sort-keys.md).

## 1. Annotate the field

Ensure the field is `String` or `Option<String>`, has `#[sortable]`, and add
`sort_normalizer`:

```rust
use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(table = "devices", schema_policy = "managed")]
pub struct Device {
    #[primary_key]
    pub id: String,
    #[sortable]
    #[graphql_orm(sort_normalizer = IpAddrSortNormalizer)]
    pub ip_address: Option<String>,
}
```

If the entity uses `schema_policy = "external_read_only"` or
`schema_policy = "external_writable"`, you must also specify the DBA-managed
column name explicitly:

```rust
#[sortable]
#[graphql_orm(
    sort_normalizer = IpAddrSortNormalizer,
    sort_column = "ip_address__sort"
)]
pub ip_address: Option<String>,
```

## 2. Plan and apply the additive migration

For owned schemas (`managed` / `plan_only`), run your normal schema migration
plan and apply step. The plan emits only:

1. One nullable binary column (`BLOB` / `BYTEA` / bucketed
   `VARBINARY(16 | 32 | 64 | 128 | 256)`, e.g. `VARBINARY(64)` for
   `IpAddrSortNormalizer`).
2. One non-unique B-tree index on that shadow column.

Existing rows initially have `NULL` in the shadow column; every new write
through the ORM immediately populates the shadow column.

## 3. Backfill existing rows

Run `Database::rebuild_sort_keys` from a host migration task or administrative
command:

```rust
use graphql_orm::graphql::orm::SortKeyRebuildOptions;

let report = db
    .rebuild_sort_keys::<Device>(SortKeyRebuildOptions {
        batch_size: 500,
        dry_run: false,
    })
    .await?;

tracing::info!(
    scanned = report.scanned,
    mismatched = report.mismatched,
    updated = report.updated,
    "canonical sort-key backfill complete"
);
```

- `rebuild_sort_keys` walks the table in primary-key keyset batches, locks each
  batch while computing and updating only mismatched rows, and is safe to re-run
  idempotently if interrupted.
- On `ExternalReadOnly` databases, skip step 3 (the external owner populates
  the column) and proceed directly to step 4.

## 4. Verify convergence

Confirm that zero rows remain `NULL` or drifted:

```rust
let verification = db.verify_sort_keys::<Device>().await?;

assert_eq!(verification.mismatched, 0);
assert_eq!(verification.updated, 0);
```

`verify_sort_keys` runs strictly read-only and works under every `SchemaPolicy`,
including `ExternalReadOnly`.

## Operational notes

- **In-flight keyset cursors:** Clients holding opaque keyset cursors generated
  for that sort field *before* enabling `sort_normalizer` will receive
  `CURSOR_INVALID` when resuming against the new release because the cursor
  payload changes from raw string values to normalized binary keys. Restart
  pagination from the beginning of the connection.
- **Backup restore with `#[backup(exclude)]` or `#[backup(redact)]`:** Shadow
  columns for excluded or redacted source fields are omitted from backups. Run
  `Database::rebuild_sort_keys` after restoring a backup so ordering converges
  with the restored database state.
- **Custom normalizer version upgrades:** If you change the byte encoding of a
  custom `SortNormalizer`, bump its `ID` constant and run `rebuild_sort_keys`
  followed by `verify_sort_keys` to rewrite every row to the new encoding.
