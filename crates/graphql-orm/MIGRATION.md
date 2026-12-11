---
title: SQL Server field migration
kind: reference
status: active
owner: graphql-orm-maintainers
last_reviewed: 2026-12-06
review_by: 2027-02-01
supersedes: []
---

# graphql-orm migration

## Breaking release (unreleased)

### Reject SQL Server search declarations and legacy no-op attribute forms (#542)

**Action needed** in `graphql-orm` / `graphql-orm-macros` 0.297.0 for SQL Server
(`mssql`) entities that declared full-text search attributes or entities using
silently ignored legacy/no-op attribute forms.

`GraphQLEntity`, `RepositoryEntity`, `GraphQLSchemaEntity`, and
`GraphQLOperations` now reject `#[graphql_orm(search(...))]`, `searchable(...)`,
`search_json(...)`, `search_relation(...)`, `allow_search_document`,
`query_shapes` containing `"search"`, and `operation_authorization` targeting
`"search"` on `backend = "mssql"` with spanned compile-time errors. Remaining
legacy/no-op attribute forms (unknown options in entity/field `graphql_entity`,
`repository_entity`, `graphql_orm`, and `spatial`; standalone `#[index]` /
`#[unique_index]`; empty `#[graphql_orm()]` / `#[backup()]` / `#[transform()]` /
`#[filterable()]`; malformed `#[db_column]` and `#[filterable = "..."]`; and
unexpected arguments on bare field marker attributes) are also rejected at
compile time.

[Workspace migration guide](../../MIGRATION.md#reject-sql-server-search-declarations-and-legacy-no-op-attribute-forms-542)

### Require statically exposed relation fields for `search_relation` (#1139)

**Action needed** in `graphql-orm` / `graphql-orm-macros` 0.291.0 for entities
that declare `#[graphql_orm(search_relation(...))]` on a relation field that is
not statically exposed in GraphQL output.

`search_relation` now fails closed at compile time when the relation field is
not exposed on the entity's GraphQL object (including plain `GraphQLEntity`
without `SimpleObject` + `GraphQLRelations`), when an externally owned relation
carries `#[graphql(skip)]` or `#[graphql(skip_output)]` without a compile-time
`GraphQLRelations` / bare `#[graphql_complex_object]` exposure witness, or when
the relation or entity carries `#[graphql(visible = ...)]`, a custom
`#[graphql(guard = "...")]`, `#[graphql(inaccessible)]`, or
`#[graphql(flatten)]`. `#[graphql_policy_object]`'s bare ORM field-policy guard
remains accepted. Either expose the relation through `SimpleObject` +
`#[graphql(complex)]` + `GraphQLRelations` (mounting bare
`#[graphql_complex_object]` when using `compose_complex_object`), remove the
output restriction, or remove `search_relation`.

[Workspace migration guide](../../MIGRATION.md#require-statically-exposed-relation-fields-for-search_relation-1139)

### Per-table streaming backup restore source (#1130)

**Action needed** in `graphql-orm` / `graphql-orm-macros` 0.287.0 for callers
invoking `GraphqlOrmBackupRuntime::restore_backup_rows` or the free function
`graphql_orm::graphql::orm::restore_backup_rows` directly.

`restore_backup_rows` now takes a per-table streaming
`source: &mut S where S: BackupTableRowSource + ?Sized` instead of
`&BTreeMap<String, Vec<BackupRow>>`. Restore requests tables one at a time in
deterministic `(restore_order, table_name)` order inside a single atomic write
transaction, checking target emptiness for all tables inside the transaction
before inserting rows and rolling back all earlier tables if any table fails.
`BTreeMap<String, Vec<BackupRow>>` implements `BackupTableRowSource` by moving
each table's rows out on demand via `remove`.

Before:

```rust
database
    .restore_backup_rows(
        &backup_schema,
        &current_schema,
        &rows_by_table,
        &RestoreContext::empty_database(),
    )
    .await?;
```

After:

```rust
let mut source = rows_by_table; // or a custom `BackupTableRowSource`
database
    .restore_backup_rows(
        &backup_schema,
        &current_schema,
        &mut source,
        &RestoreContext::empty_database(),
    )
    .await?;
```

[Workspace migration guide](../../MIGRATION.md#per-table-streaming-backup-exportrestore-and-fail-closed-row-less-compaction-1130)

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
