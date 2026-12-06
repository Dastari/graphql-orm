---
title: SQL Server field migration
kind: reference
status: active
owner: graphql-orm-maintainers
last_reviewed: 2026-12-02
review_by: 2027-02-01
supersedes: []
---

# graphql-orm migration

## Breaking release (unreleased)

### Reject hidden and private target fields in search documents (#905)

**Action needed** in `graphql-orm` / `graphql-orm-macros` 0.284.0.
`search_relation(fields = [...])` rejects target fields that are
`#[graphql_orm(private)]`, `#[graphql_orm(read = false)]`, `#[input_only]`, or
output-restricted on externally owned targets (`#[graphql(complex)]`,
`schema_only = true`, or `RepositoryEntity`, including `#[graphql(skip)]`,
`#[graphql(skip_output)]`, `#[graphql(visible = ...)]`,
`#[graphql(guard = "...")]`, `#[graphql(inaccessible)]`, `#[graphql(flatten)]`,
and struct-level `visible` or custom `guard`) unless the persisted target field
explicitly opts in with `#[graphql_orm(allow_search_document)]`.
`allow_search_document` requires a persisted field and is incompatible with
`internal_key` and `server_only_key` columns.

Before:

```rust
#[derive(SimpleObject, GraphQLEntity)]
#[graphql(complex)]
#[graphql_entity(backend = "sqlite", table = "labels", plural = "Labels")]
struct Label {
    #[primary_key]
    id: String,
    note_id: String,
    #[graphql(skip)]
    #[graphql_orm(private)]
    secret_tag: String,
}
```

After (remove `"secret_tag"` from `search_relation(fields = [...])`, or add
the explicit opt-in on the persisted target field if search-match disclosure is
intended):

```rust
#[derive(SimpleObject, GraphQLEntity)]
#[graphql(complex)]
#[graphql_entity(backend = "sqlite", table = "labels", plural = "Labels")]
struct Label {
    #[primary_key]
    id: String,
    note_id: String,
    #[graphql(skip)]
    #[graphql_orm(private, allow_search_document)]
    secret_tag: String,
}
```

[Workspace migration guide](../../MIGRATION.md#reject-hidden-and-private-target-fields-in-search-documents-905)

### Cover internal keys in relation metadata and foreign-key refusals (#1112)

**Action needed** in `graphql-orm` / `graphql-orm-macros` 0.284.0 for hosts
constructing `RelationMetadata` directly or matching exhaustively on
`RuntimeSchemaDiagnosticCode`.

- Replace `has_server_only_keys: bool` with
  `key_visibility: &'static [RelationKeyVisibility]` (`Public`, `ServerOnly`,
  or `Internal`—one entry per `(from, to)` key pair matching `source_columns` /
  `target_columns`; empty or mismatched-length slices are refused fail-closed)
  and use `has_non_public_keys()`, `has_server_only_keys()`, or
  `has_internal_keys()` to query it.
- Keep `emit_foreign_key: false` whenever any key pair is `ServerOnly` or
  `Internal`.
- Update matches on `RuntimeSchemaDiagnosticCode::ServerOnlyRelationForeignKey`
  to `RuntimeSchemaDiagnosticCode::NonPublicRelationForeignKey`.

Before:

```rust
// RelationMetadata literal
has_server_only_keys: false,

// Diagnostic match
RuntimeSchemaDiagnosticCode::ServerOnlyRelationForeignKey => {}
```

After:

```rust
// RelationMetadata literal
key_visibility: &[RelationKeyVisibility::Public],

// Diagnostic match
RuntimeSchemaDiagnosticCode::NonPublicRelationForeignKey => {}
```

[Workspace migration guide](../../MIGRATION.md#cover-internal-keys-in-relation-metadata-and-foreign-key-refusals-1112)

### Declare SQL Server temporal storage (#521)

**Action needed.** Match `mssql_type` to the deployed column on writable
SQL Server String fields, including aliases, annotated with `#[date_field]`
or `#[filterable(type = "date")]`. Declare physical temporal storage with
`#[graphql_orm(mssql_type = "DATETIME")]` or, for example,
`#[graphql_orm(mssql_type = "DATETIMEOFFSET(7)")]`. Declare text storage with
`#[graphql_orm(mssql_type = "NVARCHAR(64)")]`, using the deployed width.

Generated insert, update and upsert use native parameters for temporal
columns and preserve the original string for text columns. A matching
declaration needs no data migration. Verify by reading back a stored
`2026-04-09` under MDY and DMY logins and checking exact text on the
text column.

`DATETIME` and `DATETIME2` store the local clock and read it back with a UTC
label. To preserve the instant of an offset timestamp, normalize it to UTC
before writing or use `DATETIMEOFFSET`. SQL Server rounds `DATETIME` to
1/300-second ticks and `SMALLDATETIME` to minutes. Generated mutations
validate the rounded range before mutation hooks run and report an invalid
field as `INVALID_INPUT`.

[Workspace migration guide](../../MIGRATION.md#declare-sql-server-temporal-storage-521)
