---
title: GraphQL ORM macro and attribute reference
kind: reference
status: active
owner: graphql-orm-maintainers
last_reviewed: 2026-12-18
review_by: 2027-02-01
supersedes: []
---

# GraphQL ORM macro and attribute reference

This is the canonical syntax reference for the derives exported by
`graphql-orm`. It describes what the macro parser accepts in this revision;
the task-oriented guides explain when to use the options. `GraphQLEntity` and
`GraphQLOperations` produce a GraphQL surface. `RepositoryEntity` deliberately
does not.

## Derives and macros

| Item | Generates | Do not use it when |
| --- | --- | --- |
| `GraphQLEntity` | GraphQL object/input/filter/order types, row decoding, entity metadata, and query helpers | you need a repository-only entity |
| `GraphQLSchemaEntity` | schema/entity metadata for validation and planning | you need GraphQL or repository operations |
| `RepositoryEntity` | typed repository CRUD, filters, ordering, projections, and Rust write inputs | you need generated `async-graphql` types or resolvers |
| `GraphQLRelations` | relation resolver/loading implementations | the struct has no relation fields |
| `graphql_complex_object` | handwritten `ComplexObject` fields composed with generated relation, `NodeId` and `RecordVersion` fields | the entity does not opt into complex-object composition |
| `graphql_object_fields` | handwritten resolver fields added to the object `GraphQLEntity` generates | the entity does not declare `object_fields`, or owns its object through `SimpleObject` |
| `GraphQLOperations` | generated query, mutation, and subscription operation types plus discovery descriptors | the entity uses `#[repository_entity(...)]` |
| `schema_roots!` | `QueryRoot`, `MutationRoot`, `SubscriptionRoot`, `AppSchema`, schema builders, schema metadata helpers, and operation/semantic catalogs | no generated operation types participate in the schema |
| `compose_schema_roots!` | unified multi-backend `QueryRoot`/`MutationRoot`/`SubscriptionRoot`/`AppSchema`, typed `RootSetDatabases`, fallible `try_schema_builder*`, per-set submodules, and merged catalogues | the schema serves only one backend/policy root set (use `schema_roots!`) |
| `graphql_orm_custom_operations` | canonical semantic metadata beside one handwritten `async-graphql` root impl | the impl is not actually composed into the finished schema |
| `GraphQLSemanticObject` | canonical fields, descriptions, classifications, export rules, and bounded object/list shape for a handwritten result object | the object is private or never returned by a semantic root |
| `mutation_result!` | a `SimpleObject` mutation result with `success: bool`, optional `message`, and optional typed field | a normal application GraphQL object is more appropriate |

All entity derives require a struct. `GraphQLEntity` requires
`#[graphql_entity(...)]`; `RepositoryEntity` requires
`#[repository_entity(...)]`. They are mutually exclusive. `GraphQLRelations`
and `GraphQLOperations` cannot be combined with `RepositoryEntity`.

## Entity surface: `graphql_entity` and `repository_entity`

Both attributes accept the following options. `table` and `plural` are the
normal minimum for `GraphQLEntity`; repository entities have no GraphQL plural
surface. In a build with more than one backend feature, `backend` is required.

| Option | Value | Default / constraint |
| --- | --- | --- |
| `table` | string | physical table name |
| `plural` | string | GraphQL plural name |
| `description` | nonempty string | at most 1,024 bytes; no control characters |
| `classification` | `"public"`, `"internal"`, `"confidential"`, `"restricted"`, or `"secret"` | `"internal"`; inherited by ordinary public fields |
| `backend` | `"sqlite"`, `"postgres"`, or `"mssql"` | inferred only when exactly one backend feature is enabled |
| `default_sort` | comma-separated persisted physical columns with optional `ASC` or `DESC` per column | every primary-key column in declaration order (physical `db_column` names); `id` when keyed by `id` |
| `schema_policy` | `"managed"`, `"external_read_only"`, `"external_writable"`, `"validate_only"`, or `"plan_only"` | no declared policy |
| `auth` | `"required"`, `"optional"`, or `"none"` | schema-root mode, otherwise runtime compatibility default |
| `schema_only`, `append_only`, `repository_mutations`, `aggregate`, `backup` | boolean | `false`, except `backup` has no explicit declaration; `aggregate = true` opts into a bounded generated GraphQL aggregate root |
| `ai_mutations` | `(create = "…", upsert = "…", update = "…", update_many = "…", delete = "…", delete_many = "…")` | each value is `"automatic"`, `"approval_required"`, or `"prohibited"`; omitted categories are prohibited |
| `retention_purge` | nonempty policy-key string | absent |
| `keyset`, `read_policy`, `write_policy`, `notify`, `notify_with` | string | absent |
| `key_only_deletes` | flag | absent; a `Key`/`Keys` subscriber of the exact key gets a key-only `DELETED` event when a delete releases no row. Not allowed when a primary-key field declares a `read_policy`, sets `subscribe = false`, is `graphql(skip)` or is not GraphQL-readable. See [subscription release authorization](entities-and-relations.md#subscription-release-authorization) |
| `policy` | `"open"` | absent; records that the entity deliberately declares no `read_policy` or `write_policy`, for `schema_roots!` `require_policies`. No run-time effect; cannot be combined with a policy key |
| `notify_on_error` | `"propagate"` or `"report"` | `"propagate"`; single-row GraphQL notification failure policy |
| `mutation_error_codes` | flag | absent; generated single-row results gain a nullable `errorCode` and the bulk filter refusals a code; see [mutation result error codes](error-codes.md#mutation-result-error-codes) |
| `backup_export_order`, `backup_restore_order` | integer | absent |
| `nested_create_keys` | a Rust field name or an ordered array of Rust field names | absent; opts a child into [generated nested create](runtime-and-writes.md#creating-a-parent-with-child-rows) with those fields supplied by the parent |
| `upsert` | comma-separated columns | at least one column; may appear once |
| `upsert_bound_key` | `(field = "conflict_key_field", binding = "path::Type")` | absent; repeatable, once per field. The generated GraphQL upsert takes that private conflict-key member from `PrincipalKeyBinding::bind`, never from the client. Requires `mutation_shapes` without `create` and a column no other field or implicit writer shares; rejected on `repository_entity` and with nested creates. See [principal-bound conflict keys](runtime-and-writes.md#principal-bound-conflict-keys) |
| `transient_input` | `(type = "path::InputType", on = "create,update,delete,upsert", name = "argument", required = bool, max_bytes = n, max_nodes = n)` | absent; `on` is required and accepts any non-empty comma-separated subset of `create`, `update`, `delete`, `upsert`; `name` defaults to `transient`, `required` to `true`, `max_bytes` to 65536 and `max_nodes` to 1024. Adds a typed, size-bounded, `secret` argument that the input transform and hooks read and nothing stores. Bulk mutations (`update_many` / `delete_many`) do not carry entity-level `transient_input`; exclude them via `mutation_shapes` (or use `delete_expected_version = "required"`, which forbids `delete_many`) when enforcing a required transient input, and treat `ctx.transient_input()` as optional in hooks. See [transient mutation input](runtime-and-writes.md#transient-mutation-input) |
| `upsert_acknowledge` | `true` | absent; the generated GraphQL upsert's `Before` hook may answer with the existing row and `action: null` without writing. See [acknowledging a retry](runtime-and-writes.md#acknowledging-a-retry-without-writing) |
| `create_acknowledge` | `true` | absent; the generated GraphQL create's `Before` hook may name an existing row's key and end the create without writing; the row is re-read under the read policy and `<Entity>Result` gains `replayed: Boolean!`. Covers standard, composite-key (`mutation_shapes`) and `append_only` creates. Requires an available generated create; rejected on `repository_entity` and with nested creates. See [acknowledging a create replay](runtime-and-writes.md#acknowledging-a-create-replay-without-writing) |
| `unique_composite` | comma-separated columns | at least two columns; repeatable |
| `index`, `unique_index` | `"a,b"` or `(name = "…", columns = ["…"], directions = ["asc" | "desc"])` | at least one column; direction count must match columns |
| `federation_key` | marker, or `(fields = ["GraphQLField", …], assume_unique = bool)` | repeatable; rejected on `repository_entity` and schema-only entities |
| `lifetime` | `(field = "rust_field", format = "rfc3339_utc" \| "unix_seconds" \| "unix_milliseconds" \| "sqlite_utc_text")` | absent; names the field holding the record's expiry time for the [client metadata export](client-metadata.md#lifetime-fields); `format` is required for integer and `String` fields; descriptive only |
| `changed_started` | boolean | `false`; adds the argument `Started: Boolean` to the `Changed` root for the [started signal](client-metadata.md#started-signal-on-changed-streams); the event gains the field `Started: Boolean!` and its `Action`, `ChangeKind`, `Id` and `Key` become nullable |
| `changed_companions` | array of Rust type paths or string literals (`["ProjectionType", …]` or `[ProjectionType, …]`) | absent; codegen-only (does not alter `EntityMetadata` or migration fingerprints). Declares same-table read-only companion projections that receive post-commit `Changed` witnesses from this writable entity's generated writes once enabled via `Database::enable_changed_companion::<P>()`. Rejected on read-only entities; checks the table name, ordered key columns and Rust key types at compile time. Skips known disjoint updates after counting automatic version and timestamp assignments. See [companion witnesses](entities-and-relations.md#same-table-companion-witnesses) |
| `changed_source` | `"companion"` | absent; codegen-only. Marks a read-only projection whose `Changed` witnesses come from trusted same-process writes of a source entity over the same table. Valid only with `schema_policy = "external_read_only"`, enabled subscriptions (not `subscriptions = false`), and without `key_only_deletes`. Emits key-only `Direct` witnesses on `Created`/`Updated` (no raw observer snapshots), suppresses direct `Deleted` events, drives upward propagation with projection-typed provenance, and permits `compose_schema_roots!` read-only sets to set `generated_subscriptions: "all"` when every entity in the set declares it |
| `aggregate_source` | boolean | `false`; requires `aggregate = true`; the aggregate root returns `<Entity>AggregateResultRow` with a [`SourceEntity` field](client-metadata.md#aggregate-source-entity) |
| `node_id` | marker | generates the global `NodeId: ID!` field and a resolvable `@key(fields: "NodeId")`; see [global NodeId](federation.md#global-nodeid); rejected on `repository_entity`, schema-only entities and on float, nullable or read-policy primary-key fields |
| `update_expected_version` | `"required"` | absent; the generated update's `ExpectedVersion` becomes `Int!`. Requires a managed version and no generated `update_many` or `upsert`. See [required `ExpectedVersion`](#required-expectedversion) |
| `delete_expected_version` | `"required"` | absent; the generated delete's `ExpectedVersion` becomes `Int!`. Requires a managed version, no generated `delete_many`, and no relation declaring `on_delete = "cascade"`. See [required `ExpectedVersion`](#required-expectedversion) |
| `update_assurance` | `(select = "path::to::fn", levels = "policy,policy")` | absent; the generated update selects its assurance level per request. Requires no generated `update_many` or `upsert`. See [conditional update assurance](#conditional-update-assurance) |

The bare `federation_key` keys on the primary key in declaration order.
`fields` names exported GraphQL fields, which must be readable, non-null,
persisted scalars without a field-level read policy, and must form the primary
key or a declared unique constraint. `assume_unique = true` accepts a unique
constraint the ORM does not declare, and is rejected when one is declared.
Declaring a key requires `GraphQLOperations`, which owns the generated entity
resolver. See [federation](federation.md).

`schema_policy = "external_read_only"` suppresses generated mutations. The
generated `Changed` subscription stays in the schema. MSSQL requires `external_read_only` or
`external_writable`; the latter generates only capabilities implemented by the
external-schema DML contract. Schema policy controls schema ownership, not
application authorization. See [schema management](schema-management.md) and
[SQL Server](mssql.md).

### Entity-level `graphql_orm` options

The entity-level namespace is separate from `graphql_entity` so it can carry
schema/search metadata.

| Option | Accepted shape | Defaults and limits |
| --- | --- | --- |
| `search` | `(index = bool, language = "…", tokenizer = "…", min_token_len = integer, fallback = "enabled" | "disabled")` | defaults are supplied by the runtime; only these keys are accepted |
| `order_expression` | `(name = "GraphQLField", expression = "trusted SQL expression", parameters = "server_function_path")` | repeatable; `parameters` is required only when the expression contains `:named` binds; the client supplies only `ASC` or `DESC`; raw placeholders, comments, and statement separators are rejected |
| `derived_scalar` | `(name = "field", enum_type = "EnumPath", variants = [V1, V2, …], expression = "CASE WHEN … THEN … ELSE … END", graphql_name = "…", filterable = bool, sortable = bool, read_policy = "…", description = "…")` | repeatable; read-only, server-evaluated scalar over the entity's own persisted columns plus optional `:now` (`PolicyClock`); portable `CASE` grammar only; excluded from write inputs, bulk-write filters, migrations, backup, and `Changed` subscriptions. See [server-derived scalars](#server-derived-scalars) |
| `compose_complex_object` | marker | use with `#[graphql(complex)]` and `#[graphql_complex_object]` on the handwritten inherent impl; `GraphQLRelations` is needed only for relation fields |
| `object_fields` | marker | the generated object also hosts the resolvers of one `#[graphql_object_fields]` impl; not with `#[graphql(complex)]`, `schema_only` or `RepositoryEntity`. See [handwritten fields on a generated object](#handwritten-fields-on-a-generated-object) |
| `conditional_index` | `(name = "…", columns = ["…"], unique = bool, predicate_field = "…", predicate_values = ["…"])` | `columns`, `predicate_field`, and nonempty `predicate_values` are required |
| `projection` | `(name = "TypeName", fields = [field, …], private = true)` | all three facts are required; public projections are rejected |
| `operation_authorization` | described below | consumed by `GraphQLOperations` |

`#[graphql_rls(...)]` is the entity RLS declaration. Its detailed policy
semantics belong to [strict authorization](strict-authorization.md); it is
metadata for database policy generation, not a substitute for resolver and
row checks.

## Fields

The following attributes may be placed on fields. Unless an option says
otherwise, it is additive metadata; visibility and write capabilities are
still subject to entity policy and backend/schema-policy restrictions.

| Attribute | Accepted values and effect |
| --- | --- |
| `#[primary_key]` | marks a key field; generated single-record operations require a complete key |
| `#[filterable]` / `#[filterable(type = "…")]` | enables a filter; bare form selects `"string"` metadata, or `"enum"` on an `enum_text` field; only `type` is accepted |
| `#[sortable]`, `#[unique]` | enables ordering / declares a unique field |
| `#[graphql_orm(sort_normalizer = Path, sort_column = "…")]` | pairs with `#[sortable]` on `String` / `Option<String>` to store a canonical binary sort key in a hidden indexed shadow column (`<db_column>__sort` by default; `sort_column` required on external policies). See [canonical sort keys](canonical-sort-keys.md) |
| `#[db_column = "…"]` or `#[graphql_orm(db_column = "…")]` | chooses one physical column name |
| `#[graphql(name = "…")]` | chooses GraphQL field name; `#[serde(rename = "…")]` records the serialization name |
| `#[graphql(skip)]` | hides persisted scalar output and excludes generated create/update inputs unless `#[input_only]` is set. On relation storage the generated resolver remains eligible |
| `#[graphql(skip_output)]` | hides persisted scalar output while leaving write eligibility unchanged |
| `#[graphql_orm(skip_input)]` | excludes generated GraphQL create/update inputs while preserving reads and Rust repository inputs. See [read-only and zero-input entities](#read-only-and-zero-input-entities) |
| `#[skip_db]` | excludes a field from persisted row decoding |
| `#[input_only]` | keeps a writable field in inputs even where it is skipped from GraphQL reads |
| `#[graphql_orm(allow_search_document)]` | opts a persisted target field into generated relation search documents, including when its ordinary read exposure is disabled or restricted. Requires a persisted field and disqualifies the column from `server_only_key` and `internal_key`. Use only when search callers may discover matches on that text |
| `#[subscription_filterable]` | exposes a readable, subscribable scalar with an enabled `#[filterable]` declaration to [Changed subscription predicates](entities-and-relations.md#filtering-changed-subscriptions) |
| `#[graphql_orm(private)]` | removes generated read/filter/order/subscription exposure and inputs. On a `GraphQLEntity` + `SimpleObject` entity this requires `#[graphql(skip)]`, `#[graphql(skip_output)]` or `graphql_policy_object`; otherwise compilation fails. Metadata-only `GraphQLSchemaEntity` is exempt |
| `#[graphql_orm(sensitive)]` | emits `Secret` plus structural `NeverExport`; it does not by itself remove the field from ordinary GraphQL |
| `#[graphql_orm(classification = "…")]` | overrides the inherited public/internal/confidential/restricted/secret classification |
| `#[graphql_orm(non_exportable)]` | structurally excludes the field from external-provider result projections while retaining ordinary GraphQL visibility |
| `#[graphql_orm(description = "…")]` | nonempty semantic description, maximum 1,024 bytes |
| `#[graphql_orm(read = bool, write = bool, filter = bool \| "public" \| "repository", order = bool \| "public" \| "repository", subscribe = bool)]` | per-surface capability switches; `write = false` also skips input; `"repository"` emits a `#[graphql(skip)]` Rust-only filter/order field absent from GraphQL SDL and catalogs; `"public"` explicitly opts a non-private unreadable column into public GraphQL filter/order inputs |
| `#[graphql_orm(read_policy = "…", write_policy = "…")]` | policy identifiers for runtime enforcement |
| `#[graphql_orm(version)]` | compare-and-swap version (`i64`, one per entity). Only `compare_and_swap` advances it; ordinary inserts, updates and upserts leave it unchanged. Not writable and omitted from inputs. Same as `version = "cas"` |
| `#[graphql_orm(version = "managed")]` | managed record version (`i64`). See [managed versions](#managed-versions) |
| `#[graphql_orm(default = "SQL expression" \| false)]` | explicit SQL default or disables the implicit default; one declaration only |
| `#[graphql_orm(decimal(precision = P, scale = S))]` | required for `rust_decimal::Decimal`; portable precision is 1 through 18 and scale must not exceed precision |
| `#[graphql_orm(mssql_money)]` | SQL Server only: exact native `MONEY` field as `rust_decimal::Decimal` or `Option<Decimal>`; scale 4 and signed 64-bit scaled range; cannot be combined with `decimal(...)` |
| `#[graphql_orm(auto_generated = bool \| "mssql_identity")]` | `bool` selects client UUID generation (`true`) or caller-supplied keys (`false`); `"mssql_identity"` selects server-assigned SQL Server `IDENTITY` primary keys on `backend = "mssql"` with `schema_policy = "external_writable"` and a single non-nullable `i16`, `i32`, or `i64` primary key; verifies `IsIdentity = 1` before `INSERT`, delivers empty `event.id == ""` (never `"0"`) to `MutationPhase::Before` hooks and the real generated key to `MutationPhase::After` hooks (see [SQL Server IDENTITY primary keys](mssql.md#sql-server-identity-primary-keys)) |
| `#[date_field]`, `#[boolean_field]`, `#[json_field]`, `#[graphql_orm(json)]` | type metadata; JSON disables filter/order generation |
| `#[graphql_orm(enum_text)]` | stores an async-graphql `Enum`, or `Option` of one, as its GraphQL value names in a text column; inputs, outputs and the filter use the enum type. See [enum text fields](#enum-text-fields) |
| `#[transform(read = "…")]` | synchronous read transform; see [write transforms](#write-transforms) for rejected `write` declarations |
| `#[backup(include \| exclude \| redact)]` | per-field backup treatment; exactly one policy |

A literal dot in `db_column` requires one delimited identifier. Use
`#[graphql_orm(db_column = "\"event.code\"")]` on SQLite and PostgreSQL and
`#[graphql_orm(db_column = "[event.code]")]` on SQL Server. Double a closing
delimiter that is part of the physical name. Use the unqualified name for
an ordinary column and put any schema qualifier in the entity's `table`
attribute.

Since 0.340.0, plain `GraphQLEntity` and `#[graphql_orm(object_fields)]`
enforce a strict allowlist for `#[graphql(...)]` attributes.

| Location | Supported options |
| --- | --- |
| Struct | `rename_fields = "…"` |
| Field, including skipped and relation fields | `name = "…"`, `skip`, `skip_output` (both skips also accept a boolean literal) |

Use the identifiers as written, without an `r#` prefix. Every other option
fails compilation, including `guard`, `visible`, `directive`, `requires_scopes`,
`cache_control`, `inaccessible`, `tag`, `flatten`, `complexity` and unknown
options. Explicit defaults such as `visible = true` are also rejected.
Use `EntityPolicy`, `RowPolicy` or `FieldPolicy` for access checks,
`#[graphql_orm(read = false)]` or `#[graphql_orm(private)]` to hide a field,
and `#[graphql_orm(skip_input)]` for input exclusion.

Bare `#[graphql(complex)]` selects delegation to `SimpleObject`. The
allowlist does not apply to delegated objects, `GraphQLSchemaEntity`,
`schema_only`, repository entities or handwritten methods in
`#[graphql_object_fields]` impls. See the migration notes for
[GHSA-4pxr-w5rj-5m3f](../../../MIGRATION.md#orm-owned-output-options-ghsa-4pxr-w5rj-5m3f)
and [GHSA-6cxv-w26w-mh9p](../../../MIGRATION.md#scalar-output-skips-ghsa-6cxv-w26w-mh9p).

On a `GraphQLEntity` + `SimpleObject` entity, `private`, `read = false`, and `input_only` must
also remove the object getter. Add `#[graphql(skip)]` or `#[graphql(skip_output)]`, or place
`#[graphql_orm::graphql_policy_object]` before the derives and use
`#[graphql(complex)]`. `GraphQLEntity` rejects a missing skip rather than changing
SDL silently. `graphql_policy_object` installs these skips automatically.
Generated relation getters also honor `input_only`. `skip = false` does not
satisfy the object-skip requirement; combined attributes such as
`#[graphql(visible = false, skip)]` do.
`read_policy` is conditional authorization, not a static hiding declaration.
A `SimpleObject` getter applies no ORM column policy, so on a `GraphQLEntity` +
`SimpleObject` entity (with `#[graphql(complex)]` or `schema_only = true`) a
field `read_policy` without `graphql_policy_object` is a compile error. Place
`#[graphql_orm::graphql_policy_object]` before the derives, or add
`#[graphql(skip)]` or `#[graphql(skip_output)]` to the field. `graphql_policy_object` leaves an inert
`#[graphql_orm_policy_object]` marker and a hidden witness trait impl that the
derives assert, so a hand-written marker does not satisfy the check. It cannot be
applied when `SimpleObject` reaches the derive list through a `macro_rules!`
argument; name `SimpleObject` in the macro body or declare such entities
directly.
`skip_input`, `write = false`, `filter = false`, `order = false`, and
`subscribe = false` restrict their named surfaces and do not hide object getters.
`sensitive`, `classification`,
`non_exportable`, and backup redaction govern metadata/export/backup rather than
static object read visibility.

The skip requirement also applies to `GraphQLEntity` with `schema_only = true`,
which delegates object ownership. Rustc strips derive lists, so the check uses
these explicit ownership modes and works independently of derive order or
imports. The separate metadata-only `GraphQLSchemaEntity` derive retains its
existing contract: it does not own or validate `SimpleObject` getters. Hosts using
`GraphQLSchemaEntity` must explicitly skip any fields their object must hide.

Automatic reads require `read = true`, no `private` and no `input_only`.
On persisted scalars an enabled `skip` or `skip_output` (bare or `= true`)
also prevents reads, even with explicit `read = true`. This applies to
ORM-owned objects including `object_fields`, delegated objects and mutation
readback. Skipped columns retain their names for handwritten field collision
checks. Both `= false` forms preserve output. For compatibility `skip = false`
still excludes write inputs and keyset cursor fields, and neither false
form enables subscription selection. A disabled skip cannot replace the
policy guard for a delegated getter. Relation storage skips leave generated
resolvers eligible.

The read rule covers object and relation getters,
aggregate metrics and group-by/distinct fields, semantic scalar/relation
catalogues, search declarations, public keyset cursors, relation aggregate
ordering, relation filters, and subscription fields. Scalar `filterable` and
`sortable` columns follow the same boundary by default. For `read = false`,
`input_only`, `skip` or `skip_output` fields, the generated `<Entity>WhereInput`
and `<Entity>OrderByInput` mark the field `#[graphql(skip)]` so it stays absent
from public GraphQL SDL, input parsing, and operation catalogues while
remaining usable for trusted Rust repository queries (`EntityQuery`,
`RepositoryQuery`, `keyset_page`, `aggregate`, `ReadPredicate::from_filter`).
`#[graphql_orm(private)]` defaults to no filter or ordering (`Disabled`, no
`WhereInput` or `OrderByInput` field) unless `filter = "repository"` or
`order = "repository"` is also specified (independent of attribute order). Use
`filter = "repository"` / `order = "repository"` to declare repository-only
predicates explicitly on `private` or readable columns (keeping generated
single-column indexes while staying off `RuntimeSchema::from_static_entities`
public filters/sorts), or `filter = "public"` / `order = "public"` on a
non-private unreadable or `#[graphql(skip)]` column when public GraphQL
predicate or ordering exposure is intentionally granted. `private` fields
refuse `filter = "public"` and `order = "public"` at compile time. Keyset
cursors bind only the active shape (field paths and operator names, never
values) of repository-only predicates.

A readable relation requires every local `from` key, target `to` key, and
source/target condition column to be GraphQL-readable too, or compilation fails.
This includes every composite key component, both relation directions,
self-relations and targets in other crates. Make the relation unreadable with
`#[graphql_orm(read = false)]` (and skip its object getter), or make every
referenced column readable. Local keys and source conditions name Rust fields;
target keys and target conditions name physical database columns with matching
SQL quoting/case. Unresolved target columns fail compilation.

Entity derives emit hidden `GeneratedRelationReadability` metadata, and readable
relations prove target eligibility with const assertions. `GraphQLEntity` with
`schema_only = true` emits those assertions too, even without a generated object.
Combining it with `GraphQLRelations` retains the same checks and is supported.
Older macro targets
and hand-written targets without this metadata fail compilation; rebuild with
current macros or explicitly implement the trait for a hand-written target.
Its `COLUMNS` lists physical column names and their actual readability; omitted
columns fail closed. This metadata does not replace runtime authorization.
`RuntimeSchema::from_static_entities` refuses unreadable columns with
`UnsupportedCapability`. Trusted internal queries can use the explicit
repository-only conversion, whose schemas runtime GraphQL refuses to serve; see
[static conversion](runtime-schema-ir.md#static-conversion).

`GraphQLOperations` generates Changed events carrying the primary key, so every
primary-key component must be GraphQL-readable. An unreadable primary key is a
compile error even if skipped from the object. Make the key readable, or omit
`GraphQLOperations`/use `RepositoryEntity` for private persistence.
`RepositoryEntity` emits no GraphQL getters or events, so these key restrictions
do not apply to its persistence-only relations.

Validation metadata accepted inside `graphql_orm` is `min`, `max`,
`min_exclusive`, `max_exclusive` (numeric), `non_negative`, `min_length`,
`max_length`, `one_of = ["…"]`, and `gte_field`, `gt_field`, `lte_field`,
`lt_field` (field-name strings).

### Enum text fields

`#[graphql_orm(enum_text)]` declares a column that holds one value of a closed
enum. The host enum needs `#[derive(async_graphql::Enum)]` and no database trait:

```rust,ignore
#[derive(async_graphql::Enum, serde::Serialize, serde::Deserialize, Copy, Clone, Debug, Eq, PartialEq)]
pub enum JobState {
    Queued,
    InProgress,
    #[graphql(name = "FINISHED")]
    Done,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(table = "jobs", plural = "Jobs")]
pub struct Job {
    #[primary_key]
    pub id: String,
    #[graphql_orm(enum_text, default = "'QUEUED'")]
    #[filterable]
    #[sortable]
    pub state: JobState,
    #[graphql_orm(enum_text)]
    pub previous: Option<JobState>,
}
```

The column holds the GraphQL value name (`QUEUED`, `IN_PROGRESS`, `FINISHED`),
so `#[graphql(name = "…")]` and `rename_items` decide the stored text. serde
names do not. Renaming a GraphQL value therefore needs an update of the stored
rows. A `default`, a `conditional_index` predicate value and a relation
`target_condition` are database text and must use the GraphQL name; the macro
does not check them.

Outputs, create, update and upsert inputs, and `Changed` events use the enum
type. `#[filterable]` generates `<EnumName>EnumFilter` with `eq`, `ne`,
`inList`, `notIn` and `isNull`, shared by every field with that enum
(`EnumFilter<T>` in Rust). Comparisons never match a null column, also not
under `not`; list limits are those of [static filters](#static-filter-operand-limits).
Sorting, keyset pages and group order use the stored text, so the order is
alphabetical by name and not the order of the declaration. With
`aggregate = true` the field can be grouped and counted. `MIN` and `MAX` are
refused, because they would be the alphabetically first and last name.

`derived_scalar` expressions can test an `enum_text` column only with `IS NULL`
and `IS NOT NULL`; a comparison with a value is refused at compile time.

| Backend | Column type |
| --- | --- |
| SQLite, PostgreSQL | `TEXT` |
| SQL Server | `NVARCHAR(128) COLLATE Latin1_General_100_BIN2`, which can be indexed and compares exactly |

On SQL Server, `mssql_type` may select another `VARCHAR` or `NVARCHAR` length
for an existing column or for longer names. Filters stay exact on such a column
whatever its collation is, and the column can be an upsert conflict key under
any collation.

A read matches the stored text exactly, including its case. Text that is not a
value of the enum fails the read with a `ColumnDecode` error such as
``entity `Job` field `state`: the stored text is not a value of the GraphQL enum `JobState` ``.
Aggregate group keys are checked in the same way. The message never contains the
stored text, and a GraphQL client receives only the generic internal error. Find such rows with
`SELECT DISTINCT state FROM jobs`.

Mutation hooks see a change as `SqlValue::String` with the GraphQL name, and an
input transform sees the Rust enum. Backups and restores carry the stored text.
Restored text is checked when the row is read. State captured for hooks uses the
entity's `Serialize`, so there the enum has its serde name.

`RuntimeSchema::from_static_entities` refuses an entity with an `enum_text`
column with `UnsupportedCapability`: the runtime schema has no closed enum and
would show and write the column as any text.

These are refused at compile time: `json`, `spatial`, `date_field`,
`boolean_field`, `decimal`, `mssql_money`, `time_offset_datetime`, `relation`,
`skip_db`, `transform(read)`, `sort_normalizer`, `version`, `timestamp`,
`searchable`, `search_json`, `search_relation`, `subscription_filterable`,
numeric, length, `one_of` and field-comparison constraints, `backup(redact)`,
another filter type, a primary key, a relation key or source condition, a
federation or node key, an `upsert_bound_key`, a `created_at` or `updated_at`
column, and a field type that is not an async-graphql enum.

A field that stores an enum with `json` keeps its schema and its stored form. To
move it to `enum_text`, rewrite the rows as the
[migration notes](../../../MIGRATION.md#moving-an-enum-from-json-to-enum_text)
describe.

### Write transforms

`#[transform(write = "path")]` is rejected on every field, including optional,
typed, skipped, non-writable, generated and schema-only fields. Selecting only
GraphQL create operations does not remove the generated repository API.
If an entity with this attribute compiled, its write transform never ran:
values written through the field by generated writes were stored as supplied.
String-like fields with write transforms never compiled.

Use a `WriteInputTransform` installed on `Database` for GraphQL and repository
writes. It does not run for raw SQL, raw-pool writes, deletes or backup restore.
See [runtime write transforms](runtime-and-writes.md#hooks)
and the [migration guide](../../../MIGRATION.md#01390-to-01410-write-transforms-fail-closed)
for verified paths, existing-row remediation and restore behavior.
`#[transform(read = "path")]` remains supported and does not protect writes.

### Generated date-filter contract

`#[filterable(type = "date")]` generates exact `Eq`, `Ne`, `Lt`, `Lte`, `Gt`,
and `Gte` value comparisons plus structured date predicates. Exact values are
bound unchanged. Calendar predicates are sargable half-open ranges and never
wrap the persisted column in a cast or date function:

| Predicate | Calendar range |
| --- | --- |
| `IsToday` | `[today, tomorrow)` |
| `InPast` | before today |
| `InFuture` | at or after tomorrow |
| `RecentDays(N)` | `[today - (N - 1 days), tomorrow)` |
| `WithinDays(N)` | `[today, today + N days)` |
| `GteRelative(days: d)` | at or after the start of today plus `d` days |
| `LteRelative(days: d)` | before the start of today plus `d + 1` days |

`DateRangeInput.start` and `.end` are required and inclusive. Both must be
parseable date/timestamp values and the range cannot be reversed.
`RecentDays` and `WithinDays` accept 1 through 36,600. Relative offsets accept
-36,600 through 36,600. Generated filters validate recursively before database
work, including filters constructed directly in Rust; invalid direct SQL
rendering produces a false predicate and execution returns `INVALID_INPUT`.

PostgreSQL obtains today from session `CURRENT_DATE`, SQL Server from the
server-local date of `GETDATE()`, and SQLite from UTC `date('now')`. SQLite
spatial fallback uses one UTC anchor for its complete in-memory boolean tree
and preserves SQL NULL/unknown behavior. The runtime does not normalize exact
comparison strings or choose an application timezone.

Entity-level expression ordering is intended for computed fields whose SQL is
owned by the server declaration rather than accepted from a GraphQL request:

```rust,ignore
#[graphql_orm(order_expression(
    name = "Duration",
    expression = "COALESCE(finished_at, :as_of) - started_at",
    parameters = "duration_order_parameters"
))]
```

This adds `Duration: OrderDirection` to the generated order input and lowers it
to a parameterized `(COALESCE(finished_at, ?) - started_at) ASC|DESC`. The
named bind is resolved by an entity-owned synchronous function:

```rust,ignore
fn duration_order_parameters(
    ctx: &async_graphql::Context<'_>,
) -> async_graphql::Result<OrderExpressionParameters> {
    let as_of = ctx.data::<RequestClock>()?.unix_seconds;
    Ok(OrderExpressionParameters::new().bind("as_of", SqlValue::Int(as_of)))
}
```

Expressions are backend-specific trusted SQL. The public
input never accepts an expression, identifier, fragment, bind value, or other
client-provided SQL. The macro rewrites only declared `:name` tokens outside
SQL literals and identifiers, rejects raw backend placeholders, and fails the
request if the provider omits a declared value. Generated GraphQL resolvers
resolve providers from their server context. Programmatic callers with such an
order use `EntityQuery::order_by_with_context`; parameter-free orders retain
`order_by`. Because the expression is trusted server SQL, a subquery it makes
into another entity's table does not apply that entity's access or row
visibility policy; use `order_aggregate` for related-row counts instead. Entity and relation pagination append any missing primary-key
columns as ascending tie-breakers so equal computed values have stable
limit/offset windows.

### Server-derived scalars

Use entity-level `#[graphql_orm(derived_scalar(...))]` when a read-only computed
scalar must participate in generated `where` filters, `orderBy`, counts, and
keyset pagination before page slicing:

```rust,ignore
#[derive(graphql_orm::async_graphql::Enum, Copy, Clone, Debug, Eq, PartialEq)]
pub enum DeliveryWindowState {
    Cancelled,
    Expired,
    Open,
}

#[derive(GraphQLEntity, GraphQLOperations)]
#[graphql_entity(table = "delivery_windows", keyset = "state asc, id asc")]
#[graphql_orm(derived_scalar(
    name = "state",
    enum_type = "DeliveryWindowState",
    variants = [Cancelled, Expired, Open],
    expression = "CASE WHEN cancelled_at IS NOT NULL THEN Cancelled WHEN expires_at <= :now THEN Expired ELSE Open END",
    description = "Current server-derived delivery window state",
))]
pub struct DeliveryWindow {
    #[primary_key]
    pub id: String,
    pub expires_at: i64,
    pub cancelled_at: Option<i64>,
}
```

**Options.**

- `name` (required): Rust identifier for the derived field (`eval_<name>` method,
  generated `where` field, `orderBy` field, and keyset term).
- `expression` (required): compile-time portable `CASE WHEN <pred> THEN <result> ... ELSE <result> END`
  expression over the entity's own persisted columns and the bounded server
  clock parameter `:now`.
- `enum_type` (optional): GraphQL `Enum` Rust type returned by the field and its
  filter input. When omitted, the derived scalar returns `String`.
- `variants` (optional, with `enum_type`): explicit variant ordering used for
  SQL `ORDER BY` and keyset comparison ranks (`0, 1, 2, ...`). When omitted,
  ranks follow first-appearance order in `expression`. Enum comparisons and
  ordering use integer ranks in SQL so SQLite, PostgreSQL, and SQL Server never
  diverge on string collation.
- `graphql_name` (optional): overrides the derived GraphQL field name.
- `filterable` / `sortable` (optional, default `true`): controls whether the
  derived scalar appears in generated `WhereInput` (`eq`, `ne`, `inList`,
  `notIn`) and `OrderByInput` / `OrderField`.
- `read_policy` (optional): additional field-policy key checked on top of every
  referenced source column's own `read_policy`.
- `description` (optional): GraphQL schema description for the derived field.

**Server clock (`PolicyClock`).**

- `:now` is a server-supplied bound parameter, never client input. Attach one
  consistent `PolicyClock` to each GraphQL request's context data (or pass it
  to `EntityQuery::with_policy_clock` / `AuthorizedPageRequest::with_pinned_clock`
  / `AuthorizedPageRequest::with_exact_clock`).
- If a request filters, orders, keyset-pages, traverses a relation field with
  `where`/`orderBy`, or reads a `:now`-dependent derived scalar without a
  `PolicyClock` in scope, the ORM fails closed with
  `AUTHORIZATION_MISCONFIGURED`.
- Unsigned keyset (`gomk1`) and scan (`goms2`) cursors include the
  `PolicyClock` timestamp in their order fingerprint and refuse any clock
  change with `CURSOR_INVALID`. When a host injects a fresh `PolicyClock::now()`
  per request, generated `*Keyset` and `*Scan` roots over a clock-dependent
  derived scalar (including when the entity's default `keyset = "..."` names
  one) are therefore effectively single-page. For multi-page continuation
  across advancing wall clocks, use `EntityQuery::fetch_authorized_page_with_clock`
  with `AuthorizedPageRequest::with_pinned_clock(PolicyClock::now())` (`gomp2`,
  bounded by `AuthorizedPageConfig::cursor_ttl`), and return
  `AuthorizedClockPage::pinned_nodes()` (`PinnedClockNode`) so GraphQL getters
  and child relation fields evaluate under the page's pinned clock rather than
  the request's current clock. Nested related-row filters also re-evaluate at
  the verified pinned clock.

**Policy and safety guarantees.**

- **No filter/order oracle over guarded columns.** Filtering, ordering, keyset
  paging, or reading a derived scalar authorizes both the derived scalar's own
  `read_policy` and every referenced source column's `read_policy`. Referencing
  a `private`, `skip_graphql`, `input_only`, relation, `skip_db`, or
  `transform_read` column is rejected at compile time.
- **Classification and export inheritance.** A derived scalar inherits the
  strictest semantic classification (`Public` < `Internal` < `Confidential` <
  `Restricted` < `Secret`), `NeverExport` export policy, and `sensitive` flag
  from the entity and every referenced source column. Deriving over a
  `sensitive`, `secret`, or `non_exportable` column never downgrades its
  classification or advertises it as exportable.
- **Row policy composition.** Derived predicates and orders compose inside the
  same SQL query as row visibility predicates before pagination and counts.
- **Read-only surface.** Derived scalars are excluded from `CreateInput`,
  `UpdateInput`, persisted `columns()`, owned migrations, backup, and `Changed`
  subscriptions. Bulk-write mutations (`updateMany` / `deleteMany`) refuse
  filters containing derived scalar predicates. Declaring `write`, `writable`,
  `input`, `subscribe`, or `subscription_filterable` inside `derived_scalar` is
  a compile error; use a host `ComputedFieldTopic` for invalidation.

**Documented limits.**

- Expressions must use the portable `CASE WHEN ... THEN ... ELSE ... END`
  grammar over the entity's own persisted columns, string/integer/boolean
  literals, `IS [NOT] NULL`, `=`, `<>`/`!=`, `<`, `<=`, `>`, `>=`, `AND`, `OR`,
  `NOT`, parentheses, and `:now`. Raw SQL placeholders (`?`, `$1`, `@P1`),
  comments, semicolons, subqueries, table qualifiers, backend-specific
  functions (such as `NOW()` or `GETDATE()`), and unknown `:param` bindings are
  rejected at compile time.
- **Cross-backend comparison semantics.** String comparisons and string-valued
  derived outputs use binary/code-point collations (`COLLATE BINARY` on SQLite,
  `COLLATE pg_catalog."C"` on PostgreSQL, and `Latin1_General_100_BIN2` with
  trailing-space preservation on SQL Server; note that SQL Server orders by
  UTF-16 code units, which agrees with Rust `str` across U+0000..=U+D7FF and
  differs only when comparing supplementary-plane characters above U+FFFF
  against U+E000..=U+FFFF). Temporal comparisons (`#[date_field]` /
  `#[filterable(type = "date")] String`, `chrono::DateTime<Utc>`, and
  `time::OffsetDateTime`) normalize accepted ISO-8601/RFC 3339 shapes —
  date-only `YYYY-MM-DD` (midnight UTC), offset-less timestamps (interpreted as
  UTC regardless of PostgreSQL session `TimeZone`), `Z`/`UTC`, and
  `±HH`/`±HHMM`/`±HH:MM` offsets within `±14:00` — to microsecond UTC instants
  on SQLite, PostgreSQL, SQL Server, and Rust. Sub-microsecond digits are
  truncated, unparseable stored text evaluates to SQL `NULL` / Rust `UNKNOWN`
  (falling through to `ELSE`) rather than failing the query with a cast error,
  and `DateText` literals in `expression` are validated at compile time. Stored
  shapes accepted by the write path outside this grammar — leap seconds (`:60`),
  Unicode minus signs, offsets beyond `±14:00` or with non-zero seconds, more
  than 9 fractional digits, and UTC instants outside years `0001`–`9999` — are
  treated as unknown on every backend. Any non-ASCII character anywhere in the
  stored value, or surrounding whitespace other than space, tab, CR, or LF, also
  makes the derived comparison unknown.
- `:now` comparisons are supported against integer Unix-epoch (`i64`) columns
  and UTC/RFC 3339 temporal columns (`chrono::DateTime<Utc>`,
  `time::OffsetDateTime`, or ISO-8601 `DateText` strings).
- Generated filters support `eq`, `ne`, `inList`, and `notIn` (up to 1,000
  items per list operand). Queries containing derived-scalar filter or order
  terms — including root list, keyset, relation, and aggregate queries — cap
  total SQL Server statement parameters at 2,000 and return `INVALID_INPUT`
  rather than a driver error; non-derived queries are unchanged. Derived
  scalars are not groupable or aggregatable and are not indexed automatically
  by owned migrations.

### Relations and foreign keys

Use a relation field plus `GraphQLRelations`:

```rust,ignore
#[graphql(skip)]
#[relation(
    target = "Account",
    from = "account_id",
    to = "id",
    on_delete = "cascade",
    emit_fk = true
)]
pub account: Option<Account>;
```

An entity with generated relation fields derives `GraphQLRelations` and `SimpleObject` and declares
`#[graphql(complex)]`; it can't use the generated object, because `GraphQLEntity` and the relation
resolvers would both implement the GraphQL type. `GraphQLRelations` without `#[graphql(complex)]` is
a compile error that names this declaration. `complex` may appear anywhere among the options,
in one attribute or a separate one: `#[graphql(rename_fields = "PascalCase", complex)]` is
equivalent to `#[graphql(complex, rename_fields = "PascalCase")]`. A relation without `from` uses
the primary-key field as its source. The one exception is an entity with `schema_only = true`,
which has no generated object. A relation target needs no loader implementation: generated
relations take their keys from the relation, and every generated entity is a `RelationTarget`.
`BatchLoadEntity` is no longer used: `RelationLoader`'s single-column `Loader<String>` form,
which read rows without entity, row or field policy, was removed in the breaking release.
Existing implementations still compile and can be deleted.

An unconditional collection relation can opt into
[generated nested create](runtime-and-writes.md#creating-a-parent-with-child-rows)
with the `nested_create` flag and a matching `nested_create_keys` declaration
on the child.

`GraphQLRelations` adds generated `NodeId` (when `node_id` is enabled) and
`RecordVersion` (for an exported managed version) to its complex object.
They use the same encoding and declared version-field policy as generated objects.

This is the whole supported declaration for an entity with a generated `NodeId`, a managed
`RecordVersion` and a generated collection relation, with generated queries and subscriptions and
no generated mutations. Its parent is compiled under the default names and under all three
`PascalCase` naming variables by `crates/graphql-orm/tests/node_id_version_relations.rs`:

```rust,ignore
use graphql_orm::async_graphql::SimpleObject;
use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql(rename_fields = "PascalCase")]
#[graphql_entity(backend = "sqlite", schema_policy = "managed", node_id,
    table = "probe_children", plural = "ProbeChildren", default_sort = "id ASC", keyset = "id asc")]
pub struct ProbeChild {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[filterable(type = "string")]
    pub parent_id: String,
    #[graphql_orm(version = "managed", default = "0")]
    pub row_version: i64,
}

#[derive(GraphQLEntity, GraphQLOperations, GraphQLRelations, SimpleObject,
    Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql(complex, rename_fields = "PascalCase")]
#[graphql_entity(backend = "sqlite", schema_policy = "managed", node_id,
    table = "probe_parents", plural = "ProbeParents", default_sort = "id ASC", keyset = "id asc")]
pub struct ProbeParent {
    pub label: String,
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    pub id: String,
    #[graphql_orm(version = "managed", default = "0")]
    pub row_version: i64,
    #[graphql(skip)]
    #[serde(default)]
    #[relation(target = "ProbeChild", from = "id", to = "parent_id",
        multiple, emit_fk = false, propagate_change = "none")]
    pub children: Vec<ProbeChild>,
}

schema_roots! {
    backend: "sqlite",
    schema_policy: "managed",
    generated_mutations: "none",
    entities: [ProbeParent, ProbeChild],
}
```

`ProbeParent` exports `NodeId: ID!`, `RecordVersion: Int!`, its persisted scalars including
`RowVersion`, and `Children(...)`, a connection of `ProbeChild`. The child is a plain generated
object with the same identity and version. Neither entity needs a `BatchLoadEntity`
implementation. A relation field is not a `Changed`
payload field: `Changed` snapshots serve `NodeId`, `RecordVersion` and persisted scalars, and a
selection of `Children` is refused before registration.
A host row policy over a relation target also needs `Database::with_authorized_scan_config`.
`propagate_change = "up"` on a relation delivers a `PROPAGATED` event to the target's `Changed`
stream; `"none"` delivers none. Add `propagate_change_action = "updated"` to a
relation with `propagate_change = "up"` to report a child create or delete as
`UPDATED` on the surviving target. The subscription's action filter matches
`UPDATED` for those events. Each relation in a multi-hop path applies its own
setting. By default each relation uses the original mutation action. The child
keeps its direct event action, and propagated deletes continue to redact
`sourceEntity` and `sourceId`.
Both are available in `Changed` snapshots; relations and arbitrary computed fields
still require a query refresh. Selecting `NodeId` requires every primary-key field
to remain subscribable and pass its read policy.

`target`, `from`, and `to` are relation metadata. `from` and `to` take either
one string or an array of string literals for a composite key. `multiple`
changes the relation cardinality. `filter` opts an unconditional public collection into
authorized target-Where alternatives in generated roots; see
[authorized collection filters](entities-and-relations.md#authorized-collection-filters). `emit_fk` is a boolean; `on_delete` and
`propagate_change` are strings validated for the selected backend/policy.
Relations are not ordinary persisted fields. `server_only_key(from = "...", to = "...")`
marks one composite key pair whose target column stays off every generated GraphQL surface
while the generated join still uses it; see
[server-only partition keys](entities-and-relations.md#server-only-partition-keys).
`internal_key(from = "...", to = "...", side = "source" | "target" | "both")` opts a key
pair into an asymmetric server-side join (requiring `emit_fk = false`) where the declared
internal side stays off public projections and client relation coordinates while the other
side—or the target's repository write API and admitted non-read surfaces—keeps its existing
surface. Store internal key members in canonical form on both sides (SQL Server tuple
matching follows the column collation and ignores trailing spaces), and note what each
`side` still reveals through the opposite side's admitted surfaces (`side = "source"`
returns readable target values verbatim; `side = "both"` allows recovery through retained
target filters; `side = "target"` gives source creators an equality test against the target's
unreadable column); see
[asymmetric internal relation keys](entities-and-relations.md#asymmetric-internal-relation-keys).

`hidden_source_key(from = "...", to = "...")` marks one exact pair on an
unreadable, skipped to-one relation with `propagate_change = "up"` and
`emit_fk = false`. Repeat it for each hidden member. This also opts into
private deleted-row retention for authorization. See
[hidden source propagation](entities-and-relations.md#hidden-source-propagation)
for policy requirements, disclosure and limits.

An unconditional readable relation can add a correlated count to its parent
entity's generated order input:

```rust,ignore
#[relation(
    target = "StaffAssignment",
    from = "id",
    to = "policy_id",
    multiple,
    order_aggregate(name = "AssignedStaffCount", aggregate = "count")
)]
pub staff_assignments: Vec<StaffAssignment>;
```

`name` is the GraphQL order-input field and `aggregate` currently accepts only
`"count"`. The request supplies only `OrderDirection`; the macro obtains the
target table through `DatabaseEntity` and constructs the correlated aggregate
from `from`/`to`. The relation must remain public and readable. Combining
`order_aggregate` with `source_condition` or `target_condition` is rejected so
conditional predicates continue to use their bound-value resolver path.

The count includes only target rows the request may read. Generated list and
relation resolvers authorize each requested count term before any SQL, using
the same rules as `relation(filter)`: the relation field must be readable, the
target entity's read access is checked, and the target's complete SQL row
visibility is ANDed into the counted rows. A callback-only or prefilter
(residual) target policy cannot be expressed in one SQL count, so the request
fails closed with the sanitized `AUTHORIZATION_MISCONFIGURED` error; a denied
target entity fails with `FORBIDDEN`. Combining `order_aggregate` with a
relation `read_policy` is rejected at compile time, because a per-record field
policy cannot be enforced on an `ORDER BY` term that ranks every parent at
once.

Outside generated resolvers, an order input with a count term set has not been
authorized: `DatabaseOrderBy::validate_order` reports an error, its rendered
term counts no rows, and `EntityQuery` and the repository, projection,
write-hook and fallback search builders on it refuse to execute it. Native
full-text search ranks by relevance and the entity default sort and never
renders caller order terms.

When an entity already has handwritten complex fields, opt into one composed
`ComplexObject` implementation instead of applying async-graphql's attribute
directly:

```rust,ignore
#[derive(GraphQLEntity, GraphQLRelations, SimpleObject, Clone)]
#[graphql(complex)]
#[graphql_orm(compose_complex_object)]
struct Job {
    // persisted and relation fields
}

#[graphql_complex_object]
impl Job {
    async fn duration(&self) -> i64 {
        self.finished_at - self.started_at
    }
}
```

`graphql_complex_object` delegates schema and resolution for generated
relations through an internal flattened object, so handwritten fields and
batched relation resolvers share the one `async_graphql::ComplexObject` trait
implementation required by `SimpleObject`.

Composed objects also include the generated identity fields, and these always
win: `graphql_complex_object` mounts the generated object ahead of the handwritten
fields, so it resolves first, and again after them, so its definitions are the
advertised ones. A handwritten field that names a generated identity field
(`NodeId`, or `RecordVersion` for a managed version) is a compile error, and so is
a struct field or derived struct field with such a name, because `SimpleObject`
resolves its own fields before complex ones. The published name follows
async-graphql: an explicit `#[graphql(name = "…")]` is used as written and also
names every `derived(...)` copy. Otherwise the identifier, or a derived copy's
`derived(name = "…")`, is renamed by `rename_fields` (the impl's for methods, the
struct's for struct fields, camelCase by default); `GRAPHQL_ORM_FIELD_CASE` does
not apply. Derived copies of a skipped struct field are still published. Names
must be string literals, also when passed through `macro_rules!`. Remove such
fields. The declared managed column controls subscription preflight
policy.

An entity whose handwritten fields are typed computed values, with no relation
fields, uses the same layout without `GraphQLRelations`. `GraphQLEntity` then
mounts `NodeId` and `RecordVersion` itself, with the same encoding,
`@key(fields: "NodeId")` and `Changed` snapshot rules as a generated object.
`RecordVersion` checks the managed column's read policy. Deriving
`GraphQLRelations` on it as well is accepted and adds nothing.

The scalar fields of this shape come from `SimpleObject`, which applies no ORM
column read policy. A column `read_policy` without
`#[graphql_orm::graphql_policy_object]` is a compile error. When the database has
a field policy but no column declares a key, place the attribute before the
derives too, so every scalar field is checked. Skipping the managed version column with
`#[graphql(skip)]` or `#[graphql(skip_output)]` also removes `RecordVersion`.

```rust,ignore
#[graphql_orm::graphql_policy_object]
#[derive(GraphQLEntity, GraphQLOperations, SimpleObject, Clone)]
#[graphql(complex)]
#[graphql_orm(compose_complex_object)]
#[graphql_entity(table = "records", plural = "Records", node_id)]
struct Record {
    #[primary_key]
    id: String,
    scope_json: String,
    #[graphql_orm(version = "managed", default = "0", read_policy = "version.read")]
    version: i64,
}

#[graphql_complex_object]
impl Record {
    async fn scope(&self) -> async_graphql::Result<TypedScope> {
        Ok(serde_json::from_str(&self.scope_json)?)
    }
}
```

A plain `#[ComplexObject]` impl is the entire complex object, so nothing can add
`NodeId` to it: `node_id` on such an entity is a compile error that names this
composed declaration. `compose_complex_object` with `node_id` is also a compile
error when no `#[graphql_complex_object]` impl mounts the composed object, whether
`GraphQLEntity` or `GraphQLRelations` emits it. `tests/schema_and_storage_evolution_contracts/node_id_complex_object.rs`
covers the layout.

### Handwritten fields on a generated object

An entity whose GraphQL object `GraphQLEntity` generates (no `SimpleObject`, no
`#[graphql(complex)]`) can add handwritten resolver fields to that object:

```rust,ignore
#[derive(GraphQLEntity, GraphQLOperations, Clone)]
#[graphql_entity(table = "tickets", plural = "Tickets", read_policy = "tickets.read")]
#[graphql_orm(object_fields)]
struct Ticket {
    #[primary_key]
    #[graphql_orm(description = "Ticket identifier.")]
    id: String,
    status: String,
}

#[graphql_orm::graphql_object_fields]
impl Ticket {
    /// Outcome computed from related rows; null only together with a field error.
    #[graphql_orm(read_policy = "tickets.outcome")]
    async fn outcome(&self, ctx: &Context<'_>) -> async_graphql::Result<Option<Outcome>> {
        // for example a request-scoped DataLoader
    }
}
```

What stays the same. The generated fields, their descriptions and policies,
`RecordVersion` and `NodeId` are emitted exactly as without `object_fields`, in
the same order; the handwritten fields follow them. The type description is
the entity's. Filter, order, group and aggregate inputs, write inputs and the
`ColumnDef` list do not change. An entity that does not declare `object_fields`
generates byte-identical output.

Rules for the impl:

- One inherent, non-generic `impl` per entity carries the attribute, and the
  entity must declare `object_fields`. The impl is written in the entity's
  module, before or after the struct, or names the entity by path
  (`impl models::Ticket`). The attribute takes no arguments.
- Beside the attribute, the impl may carry only `allow`, `warn`, `deny`,
  `forbid`, `expect` and a whole-impl `cfg`. Any other attribute, `cfg_attr`
  included, is a compile error: it would be applied to the generated object
  after its resolvers were given their field check.
- A field is an `async fn` taking `&self` and returning
  `async_graphql::Result<T>` (or `FieldResult<T>`), so that a refused read is a
  field error. A `Context` parameter and arguments are optional.
- A field is named by the entity's naming rule (`rename_fields`,
  `GRAPHQL_ORM_FIELD_CASE`, serde `rename_all`), like a generated field,
  unless `#[graphql(name = "…")]` names it. A name that a generated field
  already has, `RecordVersion` and `NodeId` included, is a compile error. So
  is the name of any other declared entity field, such as a column marked
  `read = false` or `private`, or a relation field: the object does not serve
  it, but generated read paths decide that name by the entity field's policy.
- The doc comment is the field description, in the SDL and in metadata.
  Without one the description is derived from the method name.
- `#[graphql(skip)]` keeps a method as a plain helper. `flatten`, `entity` and
  `derived` are refused, and so is `cfg` on a single method.

Authorization. A handwritten field runs the checks a generated column field
runs, before its body: whether the field is available in the operation (see
below), then the field read decision for the row the object holds, with the
key declared by `#[graphql_orm(read_policy = "…")]` or none. A declared key
with no field policy provider is refused in the strict authorization modes, and
a policy callback failure is reported through the callback sanitizer, exactly
as for a generated field.

As with generated column fields, no entity or row decision is asked at the
field. Generated queries, relations, mutations, entity resolution and
subscriptions make both before the object exists, so on those paths a caller
who cannot read the row never reaches a handwritten field. An entity object
that a host resolver constructs or loads itself is the host's to authorize, for
handwritten and generated fields alike. What a handwritten resolver returns is
also its own: the ORM does not authorize rows it loads or objects it builds.

A refusal is the field's error and the body does not run. A field declared
`Option<T>` then resolves to an explicit `null`: its key stays in the response
and the error carries the field's path. Any other field returns the error,
which async-graphql reports at the field's path. async-graphql 7.2.1 then
leaves the key out of the parent object when another selected field of that
object resolves, and resolves the parent object to `null` when none does, as
it does for a refused non-null generated field. Declare a field that carries a
read policy as `Option<T>` (spelled so, not through a type alias) when clients
should see the key.

Trust boundary. The inserted check belongs to the method it is inserted in. An
attribute macro that the host places on its own handwritten method is host
code: it receives that method and can rewrite it, including the inserted
check, with the same trust as writing the method body. Such a macro cannot add
a field to the object. Attributes on the impl itself are restricted, as listed
above, because they would apply to the whole generated object.

Through a generated relation the decision is made earlier. The relation's
preflight asks the field decision for every selected field of the target row,
handwritten fields included, with the selected field's context. A denial
refuses the relation, exactly as a denied column of the target does, so no
part of the target object is released.

Subscriptions. A handwritten field is not available in generated `Changed`
subscriptions: selecting it refuses the stream at admission, like any computed
field. `#[graphql_orm(subscribe)]` makes it available, and is accepted only on
a field whose output type is a scalar, an enum, or an `Option` or list of
those; any other output type is a compile error, because an event is released
once its selected fields are proved and nothing proves what an object would
resolve below the field. The stream asks the field decision for the delivered
row before the event is released, the resolver asks it again, and the field
appears in the stream's `carried_fields`. Admission takes leaves of the
subscribed entity only: a relation is refused with everything below it, so a
handwritten field of a related entity cannot be selected in an event,
available or not.

Metadata. `Entity::computed_object_fields()` lists each field with its Rust
and GraphQL names, description, read policy key, subscription availability and
GraphQL type. The semantic catalogue lists it after the generated fields as
selectable, with no filter, ordering, grouping or aggregate, the entity's
classification and `NeverExport`, so AI query plans do not select it.

`tests/sqlite_schema_metadata/generated_object_fields.rs` and the `object_fields_*` UI fixtures cover
this shape.

Polymorphic references can add one fixed discriminator condition:

```rust,ignore
#[graphql(skip)]
#[relation(
    target = "Document",
    from = "reference_id",
    to = "id",
    source_condition(field = "reference_kind", equals = 1),
    emit_fk = false
)]
pub document: Option<Document>;
```

The reverse collection uses
`target_condition(column = "reference_kind", equals = 1)`. Condition values
accept string, integer, float, and boolean literals. `source_condition` names a
persisted scalar Rust field and must match its type; `target_condition` names a
physical target column. Either condition requires `emit_fk = false`. Fixed
conditions are always bound parameters and apply to every resolver,
batch-preload, and `propagate_change = "up"` witness path. On upward-propagated
relations, `source_condition` and `target_condition` columns must be statically
GraphQL-readable and subscribable and are re-proved against current committed
rows before release.

A generated to-many relationship exposes nullable `Where`, `OrderBy`, and
`Page` objects. In particular, its ordering contract is one nullable
`ChildOrderByInput`, because one relation-loader query accepts one composed
ordering object. A generated root list query remains different: it accepts a
nullable list of non-null order objects, `[ChildOrderByInput!]`. Resolver SDL
and `graphql_orm_semantic_catalog()` derive these relationship arguments from
one macro-owned contract; consumers must not normalize or rewrite either
shape.

### Search, spatial, and projections

Entity search is enabled by `#[graphql_orm(search(...))]`; fields can then use
these options:

| Field option | Values / defaults |
| --- | --- |
| `searchable` | `(weight = "A" | "B" | "C" | "D", alias = "…", policy = "…")`; weight defaults to `D` |
| `search_json` | `(path = "$.field", weight = "A" | "B" | "C" | "D", policy = "…")`; path is required and supports field segments and `[*]` |
| `search_relation` | `(fields = ["…"], weight = "A" | "B" | "C" | "D", max_items = integer, policy = "…", propagate_change = "up")`; fields are required and `max_items` defaults to 100 |
| `spatial` | `(kind = "geometry", geometry_type = "Geometry" | "Point" | "LineString" | "Polygon" | "MultiPoint" | "MultiLineString" | "MultiPolygon" | "GeometryCollection", srid = integer, index = bool, index_method = "gist")`; defaults: geometry, `Geometry`, 4326, false, GiST |

Unreadable fields (`private`, `read = false`, or `input_only`) cannot declare
scalar, JSON-path or relation search, and `search_relation` also requires the
relation field itself to be statically exposed in GraphQL output without custom
`visible` or `guard` restrictions (including a `GraphQLRelations` / bare
`#[graphql_complex_object]` witness when using `#[graphql(skip)]` or
`#[graphql(skip_output)]`). A protected searchable field needs an
explicit `policy`. Spatial fields require the opt-in `spatial` feature on
`graphql-orm` (otherwise the derive rejects `#[graphql_orm(spatial(...))]` at
compile time), are JSON-shaped, and cannot be ordered. The
[backend guide](backends.md#spatial-support) explains the PostgreSQL/SQLite
execution difference and the MSSQL compile-time limitation.



## Generated-operation authorization

Attach this to an entity that derives `GraphQLOperations`:

```rust,ignore
#[graphql_orm(operation_authorization(
    categories = ["single_read", "update"],
    all_scope_templates = ["records.{id}.read"]
))]
```

`categories` is required and contains generated categories: `list`,
`single_read`, `search`, `keyset_list`, `create`, `upsert`, `update`,
`update_many`, `delete`, `delete_many`, or `subscription`. Declare exactly one
of `all_scopes`, `any_scopes`, `all_scope_templates`, or
`any_scope_templates`. `all_*` is a nonempty string array; `any_*` is a
nonempty array of nonempty string arrays. Fixed scopes cannot contain
whitespace, control characters, or braces. Templates may use only balanced
`{argument}` placeholders naming supported non-null scalar root arguments.

This creates a generated resolver guard and operation-catalog metadata. It
does not authorize custom resolvers, replace field/row/database policy, or
make an arbitrary scope template safe.

Relation traversal into the entity enforces the same requirement: `list` for
to-many relation fields, related-row filters and `order_aggregate` counts, and
`single_read` for to-one relation fields. If that category is not declared but
another read category is, traversal requires every declared read category; a
templated category refuses traversal. See
[relation target auth mode and operation scopes](entities-and-relations.md#relation-target-auth-mode-and-operation-scopes).

## AI mutation execution classification

Mutation execution is prohibited by default. An entity may classify only the
generated categories it deliberately exposes:

```rust,ignore
#[graphql_entity(
    table = "reviewed_tasks",
    plural = "ReviewedTasks",
    ai_mutations(
        create = "automatic",
        update = "approval_required",
        delete = "prohibited"
    )
)]
struct ReviewedTask { /* public fields */ }
```

`automatic` is reserved for bounded low-consequence work under the current
user's ordinary resolver authority. `approval_required` prepares one exact
server-authored request for expiring one-shot human approval. `prohibited` is
absent from executable AI capabilities. The declaration changes only canonical
semantic metadata; it does not enable an AI runtime, satisfy tool/target policy,
or weaken resolver, field, row, tenant, assurance, or database authorization.

Handwritten mutations use the existing resolver macro rather than a separate
AI catalogue:

```rust,ignore
#[graphql_orm_custom_operations(
    kind = "mutation",
    all_scopes = ["changes.apply"],
    ai_execution = "approval_required"
)]
#[async_graphql::Object]
impl ApplicationMutations {
    /// Applies one reviewed bounded change.
    async fn apply_change(&self, input: ApplyChangeInput) -> ApplyChangeResult {
        // The declared scope was enforced before this body. Row, tenant and
        // business authorization remain the application's.
    }
}
```

`ai_execution` is accepted only for mutation roots and defaults to
`prohibited` when omitted.

## `schema_roots!`

```rust,ignore
schema_roots! {
    backend: "sqlite",
    schema_policy: "managed",
    auth: "required",
    generated_mutations: "allowlist",
    generated_mutation_allowlist: [Account],
    generated_subscriptions: "allowlist",
    generated_subscription_allowlist: [Account],
    federation: false,
    query_custom_ops: [],
    described_query_types: [ApplicationQueries],
    described_mutation_types: [ApplicationMutations],
    described_subscription_types: [ApplicationEvents],
    entities: [Account],
}
```

`schema_roots!` serves one backend marker and one `schema_policy`. To compose
two or more distinct backend/policy root sets into one GraphQL schema with typed
per-set `Database<B>` handles, per-set exposure rules, and unified catalogues,
use [`compose_schema_roots!`](composed-root-sets.md).

`entities` is required. The optional `backend`, `schema_policy`, and `auth`
take the same values as the entity options. `query_custom_ops`,
`described_query_types`, `described_mutation_types`, and
`described_subscription_types` are the single-source form for handwritten
roots annotated by `#[graphql_orm_custom_operations]`: each entry composes the
root and automatically includes its operation metadata and direct handwritten
result objects deriving `GraphQLSemanticObject`. The legacy
`extra_query_types`, `extra_mutation_types`, `extra_subscription_types`,
`semantic_custom_operations`, and `semantic_types` lists remain available for
incremental compatibility. A root in a `described_*` list cannot be repeated
in a legacy composition/semantic list.
`federation: true` calls `enable_federation()` on the schema builder. It is
needed only by a subgraph that declares no resolvable `@key` of its own and
participates in Federation purely through `unresolvable` reference stubs.
`client_metadata: true` also emits `graphql_orm_client_metadata()`, the
[client metadata export](client-metadata.md#client-metadata-export). Every
`schema_roots!` emits `graphql_orm_interpretation_fingerprint(salt)`; see the
[interpretation fingerprint](client-metadata.md#interpretation-fingerprint).

`schema_roots!` rejects root field name collisions at compile time. A merged root serves a field from
only one of its members, so a handwritten field with the name of a generated operation would replace
that operation, or be replaced by it, together with its validation and authorization. The build fails
with an error that names both sides:

```text
graphql-orm: handwritten Mutation root field `deleteItem` of `ApplicationMutations` collides with
the generated operation `deleteItem` of entity `Item`. A merged root serves only one of them, so one
would silently replace the other. Rename the handwritten field with `#[graphql(name = "...")]`, or
remove the generated operation with the entity's `query_shapes`/`mutation_shapes` or
`generated_mutations` in `schema_roots!`.
```

The check compares the exposed names: generated names follow `GRAPHQL_ORM_RESOLVER_CASE` and the
entity's selected shapes, and handwritten names follow `#[graphql(name = "...")]` and the root's
`rename_fields`, derived with the same routines async-graphql uses (so `fn s3bucket` is checked as
`s3Bucket`, the name it is served under). It covers the Query, Mutation and Subscription roots
separately, every `described_*` list, the legacy `extra_*` lists and `query_custom_ops`, two
handwritten roots that declare the same field, two entities whose generated operations share a
name (for example the same `plural`), and one entity that generates the same root field twice (a
`plural` equal to the entity's name). Every handwritten root therefore declares its field names:
`#[graphql_orm_custom_operations]` does it for a described root, and a root in a legacy list carries
`#[graphql_orm_root_fields]` directly before its `#[Object]` or `#[Subscription]` attribute:

```rust,ignore
#[graphql_orm_root_fields]
#[async_graphql::Object]
impl ManualMutations {
    async fn archive_everything(&self) -> bool {
        todo!()
    }
}
```

`#[graphql_orm_root_fields]` takes no arguments and adds no guard, description or metadata. It needs
a recognised root attribute (not an import alias) and a single `#[graphql(...)]` attribute per
resolver. `skip` and `entity` resolvers contribute no root field, `derived(name = "...")` contributes
its extra name, and a `flatten` resolver is refused because the flattened fields can't be named. A
`graphql` attribute applied through `cfg_attr` is refused on both kinds of handwritten root: it is
expanded after the macro has read the resolver, so its name would go unchecked. Put the whole
resolver under `#[cfg(...)]` instead; the declared name then follows the same condition. A legacy
root without the attribute fails to compile with a message that names it.

A root that is not an `#[Object]` or `#[Subscription]` impl, such as a `#[derive(MergedObject)]`
struct, implements `graphql::orm::GraphqlRootFieldNames` by hand and lists the root fields of every
member:

```rust,ignore
#[derive(async_graphql::MergedObject, Default)]
struct ReportingQueries(StatusQueries, ReportQueries);

impl graphql_orm::graphql::orm::GraphqlRootFieldNames for ReportingQueries {
    const ROOT_FIELD_NAMES: &'static [&'static str] = &["status", "report"];
}
```

A declaration is checked against the type when the schema is built: `schema_builder`,
`schema_builder_with_limits` and their `try_` forms compare every handwritten root's declared names
with the fields the type really exposes, and panic, naming the root and the fields, when one is
missing. An empty or incomplete manual list therefore cannot hide a collision, although it is found
at start-up rather than at compile time. A schema assembled by hand with `Schema::build` gets neither
check.

`max_page_limit: N` declares the maximum page limit of the `Database` the schema serves; a schema
that omits it has a maximum of 100. The module exposes it as `GRAPHQL_ORM_MAX_PAGE_LIMIT`, the
semantic catalogue publishes it as the ceiling of pageable relationship lists, the relation
complexity estimate caps pages at it, and the schema builders panic for a `Database` whose
`PaginationConfig::max_limit` is not that value. See
[page size](pagination-migration.md#page-size-reduced-by-default-refused-on-request).

`require_policies: true` is an opt-in review gate. Every entity in `entities` must then record a
policy decision in its declaration: an entity `read_policy` or `write_policy`, an
entity-level `auth = "none"`, or `#[graphql_entity(policy = "open")]` for an entity that is deliberately open to every subject the
schema's `auth` setting admits. An entity with none fails to compile with an error naming it. The
marker changes nothing at run time, accepts only `"open"`, and cannot be combined with a policy
key. The default, `false`, requires nothing.

`generated_mutations` defaults to `"all"`; it accepts
`"all"`, `"none"`, `"allowlist"`, or `"denylist"`. An allowlist/denylist
requires its matching nonempty list, and every listed entity must be in
`entities`. External-read-only roots use an empty mutation type regardless of requested
exposure. External-writable MSSQL roots may compose
generated DML and in-process subscriptions, but never schema-management roots.
This setting is per entity. It removes all of that entity's generated mutations and leaves repository
writes and `Changed` subscriptions in place. [#286](https://github.com/Dastari/graphql-orm/issues/286)
tracks selecting individual mutation categories.

`generated_subscriptions` mirrors `generated_mutations` for generated `Changed`
subscription roots. It defaults to `"all"` and accepts `"all"`, `"none"`,
`"allowlist"` (with nonempty `generated_subscription_allowlist: [...]`), or
`"denylist"` (with nonempty `generated_subscription_denylist: [...]`). Every
listed entity must appear in `entities` without duplicates. Listing an entity
that declares `subscriptions = false` in `generated_subscription_allowlist` is
a compile error. Excluded entities remain available to internal event streams
and propagation, while GraphQL SDL, `graphql_orm_operation_catalog()`,
`graphql_orm_semantic_catalog()`, `graphql_orm_client_metadata()`, and
`GeneratedSubscriptionAdmission` omit them. When no generated or custom
subscription root remains, `schema_builder(database)` uses `EmptySubscription`.

For large schemas, `schema_roots!` chunks both generated entity roots and
custom root lists (`query_custom_ops`, `extra_*_types`, `described_*_types`) in
groups of 12, and groups chunks hierarchically when more than 12 chunks exist,
so no generated `MergedObject` or `MergedSubscription` tuple exceeds 12 fields
while preserving exact GraphQL SDL field order. Up to 12 custom roots keep the
single `*RootCustomOpsChunk` wrapper type; larger custom root lists emit
numbered `*RootCustomOpsChunk0`, `*RootCustomOpsChunk1`, ... wrappers.

`schema_roots!` also emits `graphql_orm_semantic_catalog()`. The strict,
versioned value contains public API names, safe descriptions, typed field and
relationship shape, generated/custom root coordinates, and canonical
fingerprints. It contains no table/column names, Rust paths, policy keys, or
credentials and grants no authority. The optional `router-protocol` feature
can wrap it in a generic descriptor extension.

## Handwritten root semantic metadata

Place `#[graphql_orm_custom_operations]` directly before exactly one
`async-graphql` root attribute: `Object` for `kind = "query"` or
`kind = "mutation"`, and `Subscription` for `kind = "subscription"`. Write it as
`Object`, `async_graphql::Object`, `::async_graphql::Object`,
`graphql_orm::async_graphql::Object` or `::graphql_orm::async_graphql::Object`,
or the same forms of `Subscription`. A renamed import
such as `use async_graphql::Object as GqlObject`, a missing root attribute, a
kind mismatch or a second root attribute fails to compile, because the macro
must read the root's `guard` and `rename_fields`:

```rust,ignore
#[graphql_orm_custom_operations(kind = "query")]
#[async_graphql::Object]
impl ApplicationQueries {
    /// Returns one bounded public status value.
    #[graphql(name = "ApplicationStatus")]
    async fn status(&self, #[graphql(desc = "Maximum records")] limit: i32) -> String {
        todo!()
    }

    /// Returns a bounded exportable set of public status codes.
    #[graphql_orm(
        result_classification = "public",
        result_export = "exportable",
        result_maximum_items = 10
    )]
    async fn status_codes(&self) -> Vec<i32> {
        todo!()
    }
}
```

`kind` is required. Resolver and argument names honor explicit `#[graphql(name = "…")]`
attributes, then `async-graphql`'s default camel-case convention. Descriptions
use the same explicit/doc/fallback rules and are emitted into SDL. A generated
argument description is merged into the argument's existing `#[graphql(...)]`
options, so the argument keeps a single `graphql` attribute. Unknown attributes,
unbounded descriptions, malformed GraphQL types, duplicate root coordinates,
and stale fingerprints fail closed.

### Declared authorization is enforced

A described root is either explicitly public or carries a requirement that the
generated code enforces before the resolver body runs. The catalogue's
`has_authorization_policy` is `true` exactly when a requirement is enforced.

| Declaration | Enforced before the resolver body | `has_authorization_policy` |
| --- | --- | --- |
| none, or `authorization = true` | a typed `AuthSubject` in the GraphQL context, else `UNAUTHENTICATED` | `true` |
| `all_scopes = ["a", "b"]` | an `AuthSubject` holding every listed scope, else `FORBIDDEN` | `true` |
| `any_scopes = [["a"], ["b", "c"]]` | an `AuthSubject` satisfying one alternative, else `FORBIDDEN` | `true` |
| `authorization = false` | nothing: the root is public | `false` |

These are the admission checks a generated operation with `auth = "required"`
and the same fixed `operation_authorization` scopes runs, in the same order:
authentication and scopes, then operation assurance, then any host guard, then
the resolver. A `#[graphql(entity)]` resolver is served below `Query._entities`,
where no guard applies, so the attribute puts the same checks at the start of
its body: its declared authorization, then the assurance requirement
registered for its own coordinate, then any registered for `_entities`. It
therefore needs a named `&Context<'_>` argument and a `Result` return type,
public or not. Entity, row and field policies are not part of a handwritten
root; they remain the resolver's work. A declared requirement does not follow the schema-level `auth`
default, so `auth: "none"` in `schema_roots!` never opens a described root.
Scope strings follow the `operation_authorization` rules; scope templates are
not available on handwritten roots. `authorization = false` cannot be combined
with scopes.

A resolver's own declaration can only narrow its root's requirement. A
requirement that is weaker than, or different from, the root's must say so at
the resolver:

| Resolver declaration | Requirement the resolver carries |
| --- | --- |
| none | the root's |
| `#[graphql_orm(authorization = true)]` | the root's (authentication when the root is public) |
| `#[graphql_orm(all_scopes = [...])]` or `any_scopes = [[...]]` | the root's **and** these scopes |
| `#[graphql_orm(authorization(replace))]` | authentication only, instead of the root's |
| `#[graphql_orm(authorization(replace, all_scopes = [...]))]` (or `any_scopes`) | these scopes instead of the root's |
| `#[graphql_orm(authorization = false)]` | none: the resolver is public |

`authorization(...)` without `replace` does not compile, and neither does
`authorization(replace, ...)` combined with another authorization option.

```rust,ignore
#[graphql_orm_custom_operations(kind = "query", all_scopes = ["reports.read"])]
#[async_graphql::Object]
impl ReportQueries {
    /// Requires `reports.read`, from the root.
    async fn report(&self) -> Report { todo!() }

    /// Requires `reports.read` and `reports.export`.
    #[graphql_orm(all_scopes = ["reports.export"])]
    async fn exported_report(&self) -> Report { todo!() }

    /// Requires `reports.catalogue` only: an explicit replacement.
    #[graphql_orm(authorization(replace, all_scopes = ["reports.catalogue"]))]
    async fn report_catalogue(&self) -> Vec<String> { todo!() }

    /// Public.
    #[graphql_orm(authorization = false)]
    async fn report_formats(&self) -> Vec<String> { todo!() }
}
```

async-graphql applies no guard to a `#[graphql(entity)]` resolver, so a
declared requirement is enforced as the first statement of its body. Such a
resolver needs a named `&Context<'_>` argument and a `Result` return type, or
`#[graphql_orm(authorization = false)]`; otherwise it does not compile.
The check is `graphql::auth::enforce_declared_authorization`, and the guard is
`graphql::auth::DeclaredAuthorizationGuard`; both are public for handwritten
roots that are not described. Row, tenant and business authorization remain
the resolver's own work, and `authorization = false` leaves a host guard or a
check in the body in place while recording that the ORM enforces nothing.

A described subscription's guard is evaluated again while its stream is open.
async-graphql evaluates it once, when the stream is created; the macro then
evaluates the same composed guard (declared authorization, operation assurance
and the resolver's or root's host guard) before each item is released and on a
jittered timer (`DEFAULT_SUBSCRIPTION_AUTHORITY_RECHECK_INTERVAL`), so an idle
stream is closed too. What that does and does not cover:

- The declared authorization reads the `AuthSubject` accepted for the request
  or connection. That subject does not change while the stream is open, so a
  revoked session or a removed scope does **not** end the stream through the
  declaration alone: the subscriber keeps receiving items until the connection
  ends or the host closes it.
- Operation assurance is re-evaluated against the installed evaluator, and a
  host guard is re-evaluated as written. A guard that consults live authority,
  such as `AgqlCurrentAuthorityGuard` from the
  [current-authority bridge](agql-auth-bridge.md#accepted-request-and-current-authority),
  therefore ends the stream at the next item or timer tick after revocation.
  This is the route for revoking an open described subscription.
- A host guard that reads a resolver argument (or `self`) is evaluated once
  only, because the arguments belong to the resolver body by then; the
  generated guards are still re-evaluated.
- A handwritten stream has no error channel, so the stream ends without an
  error frame on the first refusal, and the pending item is not released.
- The timer uses the default interval, not
  `Database::subscription_authority_recheck_interval`, because a handwritten
  root is not bound to a database.

The macro moves the resolver's body into a hidden inherent method and gives
the resolver a `Context` argument if it had none; the GraphQL signature does
not change.

### Operation assurance

Each described root, except `#[graphql(entity)]` resolvers, also gets
`DeclaredAssuranceGuard::new(GraphqlOperationKind::…)` with the root's own kind,
so it enforces an installed `AssuranceEnforcement`. A root's own `guard` is kept
and composed after the generated guards, as
`DeclaredAuthorizationGuard::authenticated().and(DeclaredAssuranceGuard::new(…).and(<host guard>))`.
A root-level `guard` on the `Object` or `Subscription` attribute is composed the
same way into resolvers without their own guard. A described root takes a single
`#[graphql(...)]` attribute; async-graphql reads only the first, so the macro
rejects others. It also rejects `flatten` and `derived(...)` on described
resolvers, and `rename_fields` and `rename_args` on the root attribute, because
each would serve a field without its guard or under an uncatalogued field or
argument name. See
[operation assurance](../../architecture/operation-assurance.md).

Custom scalar and enum result leaves carry an explicit project-neutral
`result_disclosure`. Without a declaration they default to
`Secret`/`NeverExport` and are unavailable to generated AI capabilities while
remaining ordinary GraphQL roots. `result_classification` and `result_export`
must be declared together; `secret` cannot be exportable. Exportable scalar or
enum lists additionally require positive `result_maximum_items`. Use
`result_type_kind = "enum"` (or `"scalar"`) for a custom wrapper the macro
cannot classify from its Rust type. These facts are fingerprinted descriptive
metadata and grant no resolver or provider authority. Object results continue
to use selected `GraphQLSemanticObject` fields; any operation-level declaration
may only make the root stricter.

Handwritten result objects use the sibling derive. Public list fields require
an explicit positive maximum; sensitive fields are always secret and
non-exportable:

```rust,ignore
/// Current application status.
#[derive(async_graphql::SimpleObject, GraphQLSemanticObject)]
#[graphql_orm(classification = "internal")]
struct ApplicationStatus {
    /// Bounded status entries.
    #[graphql_orm(maximum_items = 10)]
    entries: Vec<String>,
    #[graphql_orm(sensitive)]
    provider_credential: String,
}
```

Object and field `description`/`classification` use the same bounded values as
entities. `non_exportable`, `sensitive`, `maximum_items`, and an exceptional
`type_kind = "scalar" | "enum" | "object"` override are accepted on fields.
Explicit `#[graphql(name = "…")]` and `rename_fields` match the SDL; otherwise
the ordinary `async-graphql` camel-case default is used.

For `GraphQLSemanticObject`, put descriptions in Rust documentation (preferred)
or `#[graphql(desc = "…")]`; those declarations are read by both
`SimpleObject` and the semantic derive. A separate `graphql_orm(description)`
is rejected here so SDL and semantic metadata cannot drift. A field hidden by
a handwritten `SimpleObject` must use `#[graphql(skip)]`; semantic-private
fields must likewise be absent from that finished GraphQL object.

Custom subscription roots may additionally declare truthful bounded
observation metadata:

```rust,ignore
#[graphql_orm_custom_operations(
    kind = "subscription",
    observation = "replay_then_live",
    maximum_duration_seconds = 300,
    maximum_events = 100
)]
#[async_graphql::Subscription]
impl ApplicationEvents {
    /// Observes bounded application events.
    async fn application_events(&self) -> impl futures::Stream<Item = ApplicationEvent> {
        // ...
    }
}
```

This metadata does not make delivery durable. A later waiter/runtime must bind
an authoritative source that implements the declared opaque cursor, watermark,
replay, and reset contract. Generated broadcast subscriptions are explicitly
`BestEffort` and have no bounded-wait registration limits.

## Naming configuration

Three build-time environment variables select generated GraphQL names,
independently of the selected database. Each takes one async-graphql rename
rule: `camelCase` (the default when unset or empty), `PascalCase`,
`snake_case`, `SCREAMING_SNAKE_CASE`, `lowercase` or `UPPERCASE`.

| Variable | Names it selects |
| --- | --- |
| `GRAPHQL_ORM_RESOLVER_CASE` | generated root query, mutation and subscription fields |
| `GRAPHQL_ORM_ARGUMENT_CASE` | generated field arguments |
| `GRAPHQL_ORM_FIELD_CASE` | generated object and input object fields, including the shared `PageInfo`, filter and search types |

The `graphql-orm` and `graphql-orm-macros` build scripts read the same
variables, so a build has exactly one naming contract, and an unknown value
fails the build. Because the shared runtime types are compiled once per build,
the choice is per build, not per crate: set it where the build is configured,
usually the host workspace's `.cargo/config.toml`:

```toml
[env]
GRAPHQL_ORM_RESOLVER_CASE = "PascalCase"
GRAPHQL_ORM_ARGUMENT_CASE = "PascalCase"
GRAPHQL_ORM_FIELD_CASE = "PascalCase"
```

Changing a variable rebuilds the two crates. `graphql-orm-ai` reads
`GRAPHQL_ORM_AI_CASE` for its own types; see its configuration reference.

These variables replaced the mutually exclusive `resolver-case-*`,
`argument-case-*` and `field-case-*` Cargo features (#508). Features must be
additive, and two dependants enabling different case features failed to
compile; see the [migration guide](../../../MIGRATION.md#01860-to-01870-breaking-release).

## Further reading

- [Core ORM reference index](README.md)
- [Entities and relations](entities-and-relations.md)
- [Runtime writes and repository operations](runtime-and-writes.md)
- [Schema management](schema-management.md)
- [Strict authorization](strict-authorization.md)
- [Federation entities, keys, and operation roots](federation.md)
- [Macro crate README](../../../crates/graphql-orm-macros/README.md)

## Generated query shapes

`#[graphql_entity(query_shapes = "list,keyset,scan")]` selects generated query
shapes for the entity. The available selectors are `single`, `list`, `keyset`,
`scan`, `search`, and `aggregate`; optional capabilities must be configured.
Omission preserves all current generated queries. Disabled shapes are absent
from both SDL and operation metadata. This selection does not alter repository
APIs, relations, mutations, subscriptions or authorization. See the
[migration guide](../../../MIGRATION.md#0590-to-0600-generated-query-shape-selection).
Mutations have their own selector, [`mutation_shapes`](#generated-mutation-shapes).

### Keyset roots and residual-only read policies

A generated Keyset root (`recordsKeyset`) serves a GraphQL request only when
`RowPolicy::read_visibility` returns `Complete` or `Unrestricted` for it. With
`CallbackOnly` or `Prefilter`, the request fails with code
`AUTHORIZATION_MISCONFIGURED`, the message
`KEYSET_READ_VISIBILITY_REFUSAL_MESSAGE` and the `reason` extension
`KEYSET_REQUIRES_COMPLETE_READ_VISIBILITY`
(`KEYSET_READ_VISIBILITY_REFUSAL_REASON`). The refusal suggests a bounded scan
or a `Complete` declaration, and says nothing about the policy itself. Keyset cannot advance
through rows a callback rejects.

`read_visibility` is asynchronous and request-dependent, so a row policy
declares what it can return, per entity and policy key, with
`RowPolicy::read_visibility_capability`:

| Declaration | Meaning | Exposed Keyset root |
| --- | --- | --- |
| `Unknown` (default) | Not declared | Kept; reported by `keyset_read_policy_diagnostics` |
| `ResidualOnly` | Every GraphQL request gets `CallbackOnly` or `Prefilter` | Refused at registration |
| `Complete` | Some GraphQL requests get `Complete` or `Unrestricted` | Kept |

The default keeps existing Keyset roots, including those whose policy returns
`Complete` without declaring it. Declaring `ResidualOnly` for an entity whose
Keyset root is exposed is a contradiction, so the generated builders refuse it:

- `try_schema_builder` and `try_schema_builder_with_limits` return a
  `KeysetReadPolicyError` naming the root, entity, policy key and fixes.
- `schema_builder` and `schema_builder_with_limits` panic with the same message.

The fallible builders use `KeysetReadPolicyReason::OperationCatalog` when
operation catalogue composition fails. In this case the error identifies the
repeated identity and both Rust types, and has no Keyset root or policy key.

The builders also refuse a Keyset root whose entity is missing from the entity
metadata. With no row policy installed, reads are `Unrestricted` and nothing
else is refused. A schema built directly with `Schema::build` skips this check;
call `Database::validate_keyset_read_policies(catalog, &entity_metadata)` for it.

`Database::keyset_read_policy_diagnostics(catalog, &entity_metadata)` lists every
exposed Keyset root the policy has not declared `Complete`, with a
`KeysetReadPolicyReason`. Log it at startup, or treat a non-empty result as an
error for a strict check that also refuses `Unknown`. The catalog identifies
Keyset roots by `query_shape() == Some(GeneratedGraphqlQueryShape::Keyset)`, not
by category, since bounded Scan roots share the `KeysetList` category.

For an entity whose policy needs residual checks, leave `keyset` out of its
shapes and page with the bounded scan, which supports residual checks:

```rust
#[derive(GraphQLEntity, GraphQLOperations)]
#[graphql_entity(
    table = "records",
    plural = "Records",
    read_policy = "record.read",
    keyset = "id asc",
    query_shapes = "single,list,scan"
)]
struct Record { /* ... */ }
```

Install finite scan bounds for that root. If the policy returns `Complete` or
`Unrestricted` for the entity on some requests, declare `Complete` instead. A
declaration never grants access or bypasses runtime checks: a request that
still gets residual visibility is refused as above. Standalone repository Keyset
helpers, which run without a request, keep their residual checks. See the
[0.126.0 migration guide](../../../MIGRATION.md#keyset-read-visibility-declarations-and-diagnostics).

## Omitting generated roots

Entities can omit their generated GraphQL query roots, write roots, Changed
subscription, or any combination of them.

```rust,ignore
#[derive(GraphQLEntity, GraphQLOperations)]
#[graphql_entity(table = "records", mutations = false, subscriptions = false)]
struct Record { /* entity fields */ }

#[derive(GraphQLEntity, GraphQLOperations)]
#[graphql_entity(
    table = "delivery_submissions",
    queries = false,
    subscriptions = false,
    mutation_shapes = "create",
    write_policy = "delivery.write"
)]
struct DeliverySubmission { /* write-only ingestion entity */ }
```

`queries`, `mutations`, and `subscriptions` all default to `true`. The derive
leaves out the opted-out resolvers and their GraphQL input and result types
where those types have no repository or relation use. Repository queries and
inputs, repository and transaction methods, `Before`/`After` mutation hooks,
`EntityMetadata` (migrations and backups), and change-event records remain
available. The existing `schema_roots!` entity list works with both opted-out
and enabled entities. SDL, operation and semantic catalogues, and Changed
stream metadata omit the disabled fields.

When an opt-out leaves `Mutation` or `Subscription` with no fields,
`schema_builder(database)` uses async-graphql's empty root type
(`EmptyMutation` or `EmptySubscription`) for that root. A manually assembled
schema can pass `EmptyMutation` or `EmptySubscription` in the corresponding
position. GraphQL schemas require at least one `Query` field, so `schema_roots!`
fails to compile if every entity sets `queries = false` and no custom query
root is composed.

Under `schema_roots!(require_policies: true)`, a write-only entity
(`queries = false`) with `write_policy = "..."` satisfies the policy-decision
gate without needing a `read_policy`, while still enforcing `write_policy` on
generated mutations. If a client selects the returned entity field on a
mutation result (for example `createDeliverySubmission { deliverySubmission { id } }`),
mutation output release still enforces `read_policy` and row read visibility;
selecting only `{ success error }` skips entity readback.

Remove stale declarations before opting out. `queries = false` conflicts with
`query_shapes`, `aggregate`, `aggregate_source`, `federation_key`,
`node_id`, and query operation authorization (`list`, `single_read`,
`keyset_list`, `search`). `mutations = false` conflicts with `mutation_shapes`,
dependent deletes, and GraphQL mutation authorization or AI policies.
`subscriptions = false` conflicts with `changed_started` and subscription
operation authorization.

## Generated mutation shapes

`#[graphql_entity(mutation_shapes = "create,update")]` selects which generated
mutations an entity exposes. The selectors are the `ai_mutations` and
`operation_authorization` categories: `create`, `upsert`, `update`,
`update_many`, `delete` and `delete_many`. Omission keeps every current mutation
and leaves the exported SDL byte-identical.

```rust
#[derive(GraphQLEntity, GraphQLOperations)]
#[graphql_entity(table = "orders", plural = "Orders", mutation_shapes = "create,update")]
struct Order { /* ... */ }
```

This exposes `createOrder` and `updateOrder` but not `deleteOrder`,
`updateOrders` or `deleteOrders`.

- **Absent everywhere.** A disabled mutation is not in the SDL and not in the
  operation or semantic catalogue, so the AI tool profile and router or
  federation exports derived from it omit it too. A client calling it gets a
  schema validation error, not an application refusal.
- **Compile-time checks.** An unknown or repeated selector, an empty value, a
  second `mutation_shapes`, or a category the entity does not generate is a
  compile error. That covers `upsert` without `upsert = "..."`, anything but
  `create` on an `append_only` entity (`mutation_shapes = "create"` there is
  accepted and redundant), any selector on an `external_read_only` or
  non-writable MSSQL entity, and `upsert`, `update_many` or `delete_many` on a
  composite-key entity. `operation_authorization`
  or `ai_mutations` naming a category the selection removes is also an error,
  since that policy could never apply.
- **Relation to `schema_roots!`.** `generated_mutations` (`none`, `allowlist`,
  `denylist`) removes an entity's whole `<Entity>Mutations` object from the
  root, and the attribute narrows within it. Both may be given: the
  entity-level setting wins, because a mutation exists only if both permit it.
  `mutation_shapes` is still validated when the root omits the entity.
  `append_only` is a fixed profile (create only); it is not a second selection
  mechanism, and `mutation_shapes` can only restate it.
- **Orphan types.** Input and result types are registered only through the
  operations that reference them, so a type only a disabled mutation used (for
  example the bulk result objects) disappears from the SDL. A type a remaining
  operation still uses stays; `UpdateXInput` is shared by `update` and
  `update_many`.
- **Unchanged.** Repository writes (`insert`, `update_by_id`, `delete_by_id`,
  `upsert` ...), relations, hooks, `Changed` subscriptions, propagation and
  authorization behave exactly as before.

See the [migration guide](../../../MIGRATION.md#0920-to-0930-generated-mutation-shape-selection).

## Read-only and zero-input entities

A GraphQL input object must declare at least one field. Each generated input
therefore exists only when it has a public member, and the roots that accept
it follow it. The rules apply to entities with the standard write surface and
to `append_only` entities:

| Case | Condition | Generated GraphQL surface |
| --- | --- | --- |
| Zero-create | no create field reaches `Create<Entity>Input`: each create column is a generated key, a managed timestamp, `skip_input`, `write = false` or a version | no `Create<Entity>Input`, no `create` or `upsert` root |
| Zero-update | no non-key column reaches `Update<Entity>Input`: each is a managed timestamp, `skip_input`, `write = false` or a version | no `Update<Entity>Input`, no `update` or `update_many` root |
| Both | zero-create and zero-update | only the input-free `delete` and `delete_many` roots (`append_only`: none) |
| `generated_mutations = "none"` | set on `schema_roots!` | no generated mutation root for any entity in that schema |

- **Writable fields.** A field is publicly writable on create when it is
  writable (`write` is not `false`), not `skip_input` (or it is
  `input_only`), not a managed timestamp and not a generated key. Update uses
  the same rule and never includes a key. `skip_input` and server-owned
  columns are never made public to fill an input, and no placeholder argument
  is added.
- **Read-only public entity.** An entity is read-only on the public GraphQL
  surface when its schema omits its generated mutations (`generated_mutations`
  or `mutation_shapes`), when it is `external_read_only`, composite-keyed or a
  non-writable MSSQL entity, or when it is zero-create and zero-update and the
  schema also omits `delete` and `delete_many`. Reads, relations and the
  `<entity>Changed` subscription are generated in every case.
- **Delete stays input free.** `delete` and `delete_many` take a key or a
  filter and no input, so zero-create and zero-update do not remove them.
  Remove them with `mutation_shapes` or `generated_mutations`.
- **Repository writes are unchanged.** `Create<Entity>Input` and
  `Update<Entity>Input` remain Rust repository inputs that include every
  repository-writable column, `skip_input` columns included. `insert`,
  `update_by_id`, `upsert`, transaction writes, hooks and the `Changed` events
  they emit behave as for any other entity.
- **Append-only.** An `append_only` entity without a public create field has
  no public mutation. Its `<Entity>Mutations` object holds only the
  introspection-hidden `gom{Entity}WritesUnavailable` placeholder that
  composite-key and read-only entities also carry, so `schema_roots!` can
  still merge it. The placeholder is described in the operation catalogue with
  category `Unavailable` and an unsatisfiable requirement, and refuses every
  request with `FORBIDDEN`.
- **Compile-time checks.** `mutation_shapes`, `operation_authorization` or
  `ai_mutations` naming `create`, `upsert`, `update` or `update_many` on an
  entity with no input for it is a compile error that names the missing
  writable fields. So is `dependent_deletes` on a zero-update entity, because
  it wraps the generated update.
- **Other inputs.** `<Entity>WhereInput` always has `and`, `or` and `not`, so
  it is never empty. `<Entity>OrderByInput` needs an orderable field, and an
  entity without one is a compile error that asks for `#[sortable]`.
  `aggregate = true` needs a public persisted readable field. The runtime
  GraphQL module applies its own rule: without client-writable fields its
  `create<Object>` takes no input and its update is omitted.

## Implicit timestamps

Fields named `created_at` and `updated_at` receive implicit SQL defaults unless
an explicit default or `default = false` is supplied. String and optional String
use RFC 3339 UTC; integers use epoch seconds. `#[date_field]` uses native
`NOW()`/`SYSUTCDATETIME()` defaults on PostgreSQL/MSSQL. Generated non-host-managed writes
refresh the physical `updated_at` column using its type. SQL defaults alone do not
refresh timestamps on raw SQL updates. Host management disables generated refresh.
Existing epoch defaults on text columns are retained without a schema change;
see the [upgrade and mixed-format paging contract](../../../MIGRATION.md#0911-to-0920-type-aware-implicit-timestamps).

## Host-owned timestamps

`#[graphql_orm(timestamp = "host")]` accepts ordinary `i64`, `String` and optional
forms on `GraphQLEntity` or `RepositoryEntity` fields whose Rust or physical name is
`created_at` or `updated_at`. It preserves supplied source timestamps through
generated writes, including an RFC3339 String mapped to physical `updated_at`.
The opt-in changes input/automatic-write behavior, not column types or defaults.
See the [migration contract](../../../MIGRATION.md#0570-to-0580-public-host-owned-timestamps)
and [repository example](repository-only-entities.md).

### Exact signed64 static filters

`#[filterable(type = "int64")]` requires `i64` or `Option<i64>` and generates
`Int64Filter`. See the [migration contract](../../../MIGRATION.md#0810-to-0820-exact-static-signed64-filters)
for coercion, SDK mappings, null/empty-list semantics and finite list bounds.
`number` continues to select the existing `IntFilter`.

### Static filter operand limits

One `inList` or `notIn` list of a `StringFilter`, `IntFilter`, `UuidFilter` or `BytesFilter` holds at
most `MAX_FILTER_LIST_OPERANDS` (1,000) operands, and a `contains`, `startsWith`, `endsWith` or
`similar` operand at most `MAX_FILTER_PATTERN_LENGTH` (1,000) UTF-16 code units. Each operand is a
bound parameter and each pattern a `LIKE` pattern, so the limits keep a filter inside SQL Server's
2,100 parameters and 8,000-byte patterns on every backend. Above a limit the request fails with
`INVALID_INPUT` before any SQL runs; the same check applies to filters built in Rust, through each
filter's `validate()` and the generated `WhereInput`'s `DatabaseFilter::validate`.

An empty `inList` matches no rows, and so does an `or: []`. A client filter may
still negate one: `not: { field: { inList: [] } }` matches every row the
request can already see. Row policy still applies, so this is not a way past
authorization; it is the plain negation of "matches nothing". Read policies are
stricter: `ReadPredicate::not()` refuses a predicate that renders this deny
fallback (see [read-predicate negation and NULLs](pagination-migration.md#read-predicate-negation-and-nulls)).

## Managed versions

`#[graphql_orm(version = "managed")]` declares a record version that every generated write advances
in the same statement:

- generated GraphQL `Update`;
- repository and transaction `update_by_id` and `update_where`;
- `update_by_key`, `update_if` and `update_where_bounded`;
- the update branch of `upsert`;
- `compare_and_swap`.

Each committed statement adds one, including two updates of the same row in one transaction. An
update that sets no field still advances the version, because the row was written. Insert,
`insert_if_absent` and the insert branch of `upsert` write the declared default. Deletes leave
no row, so the `Changed` event carries the last version.

The value is never caller-controlled: it is omitted from create and update inputs. A rolled-back
transaction leaves it unchanged. A write that would advance it past `i64::MAX` is refused with an
error and writes nothing, on every path and backend, including the update branch of an upsert.
`compare_and_swap` reports that case as `Conflict`.

Generated GraphQL `Update` and `Delete` for a managed entity accept an optional `ExpectedVersion`
(`Int`). When the current version differs, the mutation fails with `CONFLICT` and writes nothing.
Repository callers use `compare_and_swap` for the same check. To make the update's argument
mandatory, see [required `ExpectedVersion`](#required-expectedversion).

Concurrent writers never lose an increment: every committed write advances the version exactly
once. Generated writes read the row under a write lock and run serializably on PostgreSQL and
SQL Server, so a racing writer can instead be refused with a retryable `SERVICE_UNAVAILABLE`
error that writes nothing. Retry it: under `ExpectedVersion`, the retry then fails with `CONFLICT`,
so exactly one of several writers that expected the same version commits.

Only generated writes advance the version. Raw SQL, a database-enforced
`ON DELETE SET NULL` foreign key action, and backup restore (which keeps stored values) do not.

`Changed` events carry the entity as committed, so they include the new version. Clients can
use it to order writes: a result carrying an older version never replaces a newer one.

A bare `#[graphql_orm(version)]` keeps its compare-and-swap-only behaviour. Switching an existing
field to `managed` changes no column or default, so no migration is planned.

### `RecordVersion`

A managed entity also serves its version as a read-only `RecordVersion: Int!` field, so a client
can recognise each type's record version from the SDL, or from introspection through
graphql-orm-router, without per-type configuration:

```graphql
type Ticket {
  id: ID!
  rowVersion: Int!
  RecordVersion: Int!
}
```

- The name is always `RecordVersion` (`graphql_orm::graphql::orm::RECORD_VERSION_FIELD`); it does
  not follow `GRAPHQL_ORM_FIELD_CASE`. The declared field keeps its own name.
- It resolves the declared field's value and applies the same field read policy and subscription
  availability. Generated `Changed` payloads may select it.
- It has no column and no input, filter, order or aggregate entry.
- CAS-only `version` fields and repository-only and schema-only entities do not get it.
  Complex entities deriving `GraphQLRelations`, and `compose_complex_object` entities, receive it
  through their composed object, where a handwritten `RecordVersion` resolver is a compile error.
  A plain handwritten `#[ComplexObject]` without `GraphQLRelations` still needs its own resolver.
- A field whose GraphQL name is `RecordVersion` on an entity with a managed version is a compile
  error.

`Entity::managed_version_field()` returns the declared field's GraphQL name. The semantic catalogue
records both kinds of version in `GraphqlEntitySemanticMetadata::record_version`, which holds the
declared field and a mode of `managed` or `cas`. It is omitted when the entity has no version
field.

### Required `ExpectedVersion`

`#[graphql_entity(update_expected_version = "required")]` makes the generated single-row update
of a managed-version entity a compare-and-swap on every call:

```rust
#[graphql_entity(
    table = "reviews",
    plural = "Reviews",
    mutation_shapes = "create,update,delete",
    update_expected_version = "required"
)]
struct Review {
    #[primary_key]
    id: String,
    display_name: String,
    state: String,
    #[graphql_orm(version = "managed", default = "0")]
    row_version: i64,
}
```

- The SDL declares `ExpectedVersion: Int!` on the update. The operation catalogue argument has
  GraphQL type `Int!` and Rust type `i64`, so the operation's fingerprint changes once.
- An omitted or null value, including null for a non-null variable, is refused by GraphQL
  validation before the resolver runs. The request carries no ORM code; a router reports it as
  `GRAPHQL_VALIDATION_FAILED`. A stale value fails with `CONFLICT`. In every case nothing is
  written and no `Changed` event is committed.
- A matching value advances the version exactly once, as an optional `ExpectedVersion` does.
- Delete keeps its optional argument unless `delete_expected_version = "required"` is also declared.
  Repository and transaction writes are host writes and are unaffected; use `compare_and_swap` for
  the same check there.
- The derive refuses `update_expected_version = "required"` in these cases:
  - without a `version = "managed"` field;
  - without a generated update root (`mutations = false`, or `mutation_shapes` without `update`);
  - with `dependent_deletes`;
  - when the entity generates `update_many` or `upsert`. Select the remaining roots with
    [`mutation_shapes`](#generated-mutation-shapes).
  - with a relation declaring `on_delete = "set_null"`. Deleting the related row would clear this
    row's key in the database, or in a dependent-delete plan, without the version check. Use
    `restrict`, or `cascade`, which deletes the row instead.

  Each of those paths rewrites existing rows without a per-row `ExpectedVersion`.

`#[graphql_entity(delete_expected_version = "required")]` applies the same requirement to the
generated single-row delete of a managed-version entity:

- The SDL declares `ExpectedVersion: Int!` on the delete (and `i64` in the operation catalogue).
  Update keeps its optional argument unless `update_expected_version = "required"` is also declared.
- An omitted or null value is refused by GraphQL validation before the resolver runs. A missing row
  returns `NotFound`; a stale value fails with `CONFLICT` before any hook, dependent delete,
  change-journal entry, or notification runs; and the `DELETE` statement enforces
  `WHERE <pk> = ? AND <version> = <expected>` atomically across SQLite, PostgreSQL, and SQL Server.
- Works on both standalone single-row deletes and `dependent_deletes` roots.
- The derive refuses `delete_expected_version = "required"` without a `version = "managed"` field,
  without a generated `delete` root, when `delete_many` is generated (omit `delete_many` via
  `mutation_shapes` or use `dependent_deletes`), or when the entity declares a relation with
  `on_delete = "cascade"` (which would delete the row without its `ExpectedVersion`).
- `RuntimeSchema::from_static_entities` and `from_static_entities_for_repository` fail closed on
  entities declaring `delete_expected_version = "required"`, because the runtime IR does not
  represent required delete versions.

See [paths these options do not cover](#paths-the-update-options-do-not-cover).

Entities without the option keep their optional `ExpectedVersion`, SDL and catalogue.

## Conditional update assurance

`#[graphql_entity(update_assurance(select = "path", levels = "a,b"))]` lets the generated
single-row update choose the [operation assurance](../../architecture/operation-assurance.md)
policy it requires from the typed patch and the locked row. The operation's registry
classification is still checked before the row is read. The selected level is enforced as well.

```rust
#[graphql_entity(
    table = "reviews",
    plural = "Reviews",
    mutation_shapes = "create,update,delete",
    update_expected_version = "required",
    update_assurance(select = "review_assurance", levels = "write,elevated")
)]
struct Review { /* as above */ }

fn review_assurance(
    input: graphql_orm::graphql::assurance::UpdateAssuranceInput<'_, Review, UpdateReviewInput>,
) -> async_graphql::Result<&'static str> {
    match &input.patch().state {
        Some(state) if *state != input.current().state => Ok("elevated"),
        _ => Ok("write"),
    }
}
```

Each level is an assurance policy ID: the identifier an evaluator receives. Levels must be valid
policy IDs and must not repeat. The selector's path resolves where the entity is declared.

The update runs these steps in its transaction:

1. It locks the row, authorizes it and checks `ExpectedVersion`.
2. It applies write transforms and field policies to produce the patch it will write.
3. It calls `enforce_selected_assurance`. Without an `AssuranceEnforcement` in the schema, this
   refuses with `AUTHORIZATION_MISCONFIGURED` and the selector is never called.
4. It calls the selector once with `current()` (the locked row) and `patch()`
   (`Update<Entity>Input`). An undeclared level is refused with `AUTHORIZATION_MISCONFIGURED`.
   The evaluator then decides the returned level.
5. It runs the `Before` mutation hook, the `UPDATE`, the `After` hook and the commit.

A refusal or error at steps 3 or 4 returns before any ORM write. The transaction rolls back and
no `Changed` event is committed. No ORM write path runs before the selector: write transforms
can only read through the transaction, and mutation hooks run after the selection. Host SQL in a
`DatabaseFilter` or a policy predicate does run inside the same transaction. A side-effecting
database function called from it could write before the selector, and that write rolls back on
refusal too. A selector should be a pure function of the patch and the row.

A managed version that cannot advance past `i64::MAX` is refused before step 3, so the selector
does not run for such a row.

If the selector returns an error or panics, the client receives one fixed `INTERNAL_ERROR` with
the default message. Neither its message, extensions or source nor a panic payload reaches the
client. The error message is logged server-side; a panic payload is not formatted.

The evaluator decides the level for the operation's registered actor class, or interactive when
the operation is not registered. It enforces the level even when the registry exempts the
operation. The evaluator's own refusal, such as `FORBIDDEN` or `STEP_UP_REQUIRED`, passes
through unchanged.

**The selected level is observable.** A request either succeeds or is refused for step-up, so the
caller learns which level the selector chose. The selector receives the full locked row once the
principal's write access is authorized. Read authorization is not re-checked for it. Branch only
on the patch and on fields the writing principal may read.

The derive refuses the option in the same cases as a required `ExpectedVersion`, except that it
needs no managed version. A selector with the wrong signature is a type error at the generated
call.

### Paths the update options do not cover

Both options guard the generated GraphQL update only.

- Repository and transaction writes are trusted host writes.
- A delete, including a declared `cascade`, removes the row and is not guarded.
- `RuntimeSchema::from_static_entities` and `from_static_entities_for_repository` refuse an
  entity with either option with `UnsupportedCapability`. The runtime IR represents neither
  option, so a runtime update could otherwise rewrite the same table without them.
  - The refusal covers any metadata naming that table, including a copy. Tables are matched on
    their bare lowercase table name in any schema, because an unqualified name can resolve to
    another schema through `search_path`. An unrelated table with the same name in another
    schema is therefore refused too.
  - The table is recorded whenever `EntityMetadata::from_schema::<E>` or
    `from_schema_with_retention::<E>` builds metadata for the entity, including through the
    generated `metadata()`.
- **Host schema configuration must not bypass the checks.** The derive cannot see these cases,
  so they are the host's responsibility:
  - A foreign key that exists only in the database, outside the entity declarations. If it sets
    the guarded table's key to null when a parent is deleted, the row is rewritten without the
    checks.
  - A second mapping of the same physical table through another entity, or through a separate
    migration plan. It can install its own `SET NULL` foreign key or expose its own generated
    update.

  Do not map a guarded table through another entity or plan. Foreign keys into it must not use
  `SET NULL`.
- Runtime IR over a guarded table that the host writes by hand, deserializes, or builds from
  reconstructed metadata is host-authored. It bypasses these protections. Keeping it consistent
  with the guarded table is the host's responsibility.

The operation catalogue describes the selection with
`conditional_assurance()`. It returns the sorted levels and reports `is_conditional()`.
Callers and routers read it as advisory. They can prepare for the highest listed level, but only
the owning service knows which one a request needs. See
[conditional assurance](../../architecture/operation-assurance.md#conditional-assurance-on-generated-updates).

## Generated `Changed` subscriptions

Every generated `<Entity>Changed` subscription accepts three optional arguments:

- `Filter: { Actions }` delivers only the listed actions.
- `Key` observes one exact complete primary key.
- `Keys` observes a bounded set of complete keys, for example the records a client currently
  shows. Its element type is the same as `Key`: the key scalar for a single-column key, or
  `<Entity>KeyInput` for a composite key.

`Keys` rules:

- Supplying both `Key` and `Keys` fails with `INVALID_INPUT`.
- A list longer than `Database::subscription_key_limit()` fails with `INVALID_INPUT` at admission.
  The limit defaults to `DEFAULT_SUBSCRIPTION_KEY_LIMIT` (500). Change it with
  `set_subscription_key_limit`, `with_subscription_key_limit` or the builder's
  `subscription_key_limit`. The bound applies to the list as sent.
- Duplicates are ignored, and an empty list matches nothing.
- An event is delivered when its complete key is in the set, using the same comparison as `Key`.
  Every part of a composite key must match.
- A `PROPAGATED` event for a parent matches the parent's key, as it does for `Key`.

Admission reads no rows. Every delivered event is still authorized at delivery time, exactly as
for `Key`, including the key fields themselves. A key the subscriber cannot read never delivers
its events, and the subscriber cannot tell it apart from a key that does not exist.

graphql-ws cannot change the arguments of a live subscription. To change the set, subscribe with
the new `Keys` and then close the old subscription, debouncing rapid changes. While both are open,
an event for a key in both sets can arrive twice; drop the duplicate by record version (see
[managed versions](#managed-versions)). Refetch the records that were added, because events
written before the new subscription started are not replayed.
Unkeyed subscriptions, and subscriptions that pass only `Key`, behave as before.

### Delivery and continuity

Generated `Changed` subscriptions are process-local. By default they deliver
each event at most once and reconnects start a fresh live stream. Each entity type has
one bounded broadcast channel. Its capacity, `Database::event_channel_capacity()`, defaults to
`DEFAULT_EVENT_CHANNEL_CAPACITY` (256) events. Change it with `set_event_channel_capacity` or the
builder's `event_channel_capacity`, before the first subscription or event.

A subscriber never silently misses events. Continuity is checked at the channel, before the key,
`Keys`, `Actions`, row-policy and provenance filters. So keyed, unkeyed, action-filtered,
policy-suppressed and propagated subscriptions all behave the same way:

| What happened | The stream yields | Then |
| --- | --- | --- |
| The subscriber fell further behind than the channel holds | one error with `extensions.code` `SUBSCRIPTION_CONTINUITY_LOST` | ends |
| The channel closed, for example because `register_event_sender` replaced it | one error with `extensions.code` `SUBSCRIPTION_SOURCE_CLOSED` | ends |

- The error carries no skipped count, key or payload. It reveals only that the process-local
  channel overflowed or closed while this subscription was open, and never how many events were
  hidden from the subscriber.
- Over graphql-transport-ws, and through graphql-orm-router, the client receives a `next` frame
  whose payload is `{"data": null, "errors": [{..., "extensions": {"code": "SUBSCRIPTION_CONTINUITY_LOST"}}]}`,
  followed by `complete` for the same id. There is no protocol `error` frame.
- After either error, subscribe again first, then refetch the state the client shows. The error
  message says the same. Events committed between the new subscription and the refetch then still
  arrive. Refetching first would miss any write that lands before the new subscription starts.
  Drop duplicates by record version (`RecordVersion`).
- The capacity is per entity type and shared by every subscriber of that type. One bulk write of
  more rows than the capacity, such as an import or a sync, can make every subscriber of the type
  lag at once. All of them then end with `SUBSCRIPTION_CONTINUITY_LOST` and resync together. That
  is correct, but a host with bulk writers should either raise `event_channel_capacity` above its
  largest burst or expect every subscriber to resync. Clients should add jitter to their
  resubscribe and refetch so they don't all arrive at the same moment.
- Per-event row, field and provenance denials skip the event silently. The
  independent authority tick ends a stream with `FORBIDDEN` if the subscriber
  loses authority to observe the entity.
- The `GraphQLOperations` resolver method returns
  `Stream<Item = async_graphql::Result<ChangedPayload<_>>>`. The SDL type of the subscription field
  is unchanged for entities using the default delivery mode.

### Bounded replay

Set `changed_started = true, changed_replay = true` on a generated GraphQL
entity. A live or replayed change can then return a `Cursor` string. Save the
cursor of the last event applied. On reconnect, pass it as `After` with the
same authenticated identity, key selection and action filter. Use the schema's
configured argument and field names. The server replays the available events
the subscriber may read now, sends one `Started: true` frame with a null
cursor, and continues live. With no `After`, request `Started: true` to confirm
that the live subscription is listening before fetching initial state.

Each entity has one ring shared by all subscriptions of a `Database` and its
clones. It retains up to 128 events and 2 MiB of accounted witness storage.
Cursors and ring entries become ineligible for replay after two minutes.
Oldest entries are evicted first. An idle ring prunes expired entries on the
Tokio runtime that created it. If that runtime shuts down, or the ring was
created outside a Tokio runtime, an idle entity can retain deleted preimages
past two minutes until a later publish, subscription attachment, replay read,
or ring retirement. A reconnect holds at most one retained witness at a time
and scans at most one ring window.

Replay covers ORM events published on that handle family. Its internal
sequence increases in publication order after commit. Concurrent writes can
publish in a different order from database commits. SQLite, PostgreSQL and
SQL Server use the same publication rule. Cursors hide the sequence and are
sealed for the stream and its subscriber binding. A restart, another replica,
another database handle family or local channel replacement invalidates them.

Register a separate broadcast channel for each independently constructed
`Database` that uses replay. Clones of the same `Database` share both the
channel and the ring. Independently constructed handles keep separate rings
and cursor keys even if they register the same sender. A publication from
one handle family then reaches subscribers of the others as a foreign
witness. It is never added to their replay windows, and their open streams
end with `SUBSCRIPTION_CONTINUITY_LOST` at the authority recheck if they
remain authorized.

Replay and live events use the same checks for current resolver, entity, row,
field, key and provenance authority. A retained update uses the current row.
A retained delete uses its trusted preimage only with current preimage
authority. The same exact-key and key-field checks apply to key-only deletes.
An opted-in entity with a field type that lacks built-in accounting, such as
a custom enum or a geometry type, fails to compile until the field type
implements the hidden `graphql_orm::graphql::subscriptions::ChangedReplaySize`
trait. Include an upper bound on all owned heap allocations. For external
types that cannot implement the trait directly, use a local wrapper.
An oversized witness, such as a large delete preimage, or a value whose
storage cannot be measured, such as a JSON object in a delete preimage,
still travels through live authorization and clears the ring.

`SUBSCRIPTION_REPLAY_RESET` ends a resume whose cursor is malformed, expired,
belongs to another stream or epoch, or precedes a retention gap. It carries
no change or skipped count. Resumes with a valid, unexpired cursor wait for
the independent, jittered authority recheck before releasing either replay or
a capacity reset. The base interval defaults to 30 seconds.
`Database::with_subscription_authority_recheck_interval` configures the base
interval, clamped to 1–300 seconds, with up to 10% jitter added. The two-minute
maximum age includes that wait. Use a shorter interval for replay. A base
interval of 120 seconds or more makes every resume age out while waiting.
Current subscriber authority takes precedence at that check.

The reset bit is observable at authority-tick granularity. A subscriber
holding several reusable cursors can probe them in parallel and estimate when
total writes after a checkpoint crossed the 128-event bound, including hidden and
other-tenant writes. Byte eviction and ring clearing can also cause resets.
This timing disclosure is an accepted consequence of sharing one bounded
ring per entity and handle family.
If the stream loses continuity after opening, it ends with
`SUBSCRIPTION_CONTINUITY_LOST` as usual.

On a reset, discard the cursor, subscribe without `After`, wait for the
requested started frame, then refetch the displayed state. If an already
open stream loses continuity, a client can first attempt one resume using
its last applied cursor. Keep using record versions or idempotent updates
when applying changes to refetched state.

## Post-commit notifications

`notify_with = "handler"` (alias `notify`) calls
`async fn(&Context<'_>, &Pool, &Entity, ChangeAction) -> async_graphql::Result<()>`
after a generated GraphQL create, update, delete, upsert, update-many or
delete-many commits. Bulk update passes the updated row; delete passes the
deleted pre-image. Every selected row is notified even if earlier calls fail.
Rollbacks and refusals call no notifications.

Single-row failures propagate through `?` by default, after commit.
Opt into `notify_on_error = "report"` to send failures through
`Database::report_post_commit_error` / `PostCommitErrorHandler` and return
the normal success response. Install that handler to observe these failures.

Bulk responses in both modes retain `success: true` and the committed
`affectedCount` (update) or `deletedCount` (delete). Nullable
`notificationErrors` contains every failed call's safe message and nullable
code; null means no failures. These failures also reach the post-commit
error handler. Clients must not retry a committed write. Error text follows
the same authored-message/code rule as bulk refusals: source-bearing
`?` conversions without an authored code are masked, except a typed
`OrmPublicError`, which keeps its code and message (`INTERNAL_ERROR` keeps
only the default message).

GraphQL bulk writes on entities with notifications reject more than 1,000
matched rows before writing. Split larger work into explicit requests.
Handlers run sequentially; a separate batch API is unnecessary within this
bound. This bounds handler calls, not the cost or duration of each handler.

Repository writes have no GraphQL `Context` and do not call this
GraphQL-specific callback, matching existing single-row repository behavior.
This includes insert_many/upsert_many/replace_all,
update_where/delete_where/delete_all, bounded bulk update and
delete (single and composite keys), retention purge, and every
`MutationContext` path. Inside `Database::transaction`, use existing deferred
post-commit actions for repository side effects; they run only after the outer
commit and are discarded on rollback. Do not invoke this callback before
the outer commit.

## Stable entity identity

Generated operation fingerprints and the catalogue order do not depend on
where an entity is declared (fingerprint algorithm `graphql-orm-sha256-len-v2`).
Moving an entity to another module or crate keeps its fingerprints with no
declaration.

`#[graphql_entity(stable_type_id = "old_crate::models::Record")]` replaces the
default Rust module-path value returned by `entity_rust_type()`. It no longer
affects any fingerprint and may be removed. The shared entity parser also
accepts it on `#[repository_entity(...)]`; repository-only entities emit no
GraphQL operation descriptors.

The value is an opaque token. Use a string literal
of 1–1024 printable ASCII bytes without whitespace or control characters. Repeated declarations fail compilation. Distinct entities must have distinct identities;
catalogue composition panics on collisions and names both real Rust paths.
`diagnostic_rust_type()` retains that path independently of the identity returned
by `entity_rust_type()`. Neither value is hashed or exported.

To preserve persisted bindings during a move, field types, argument types and
relation targets must be
spelled identically before and after the move. The schema signature records
Rust source spellings, so qualifying a previously bare type or changing its
qualifier changes fingerprints even if it names the same type. Prefer imported
bare names, retain their spelling across modules/crates, and compare
`catalog().fingerprint()` before and after (via `graphql_orm_operation_catalog()`
or your catalogue accessor). See the
[migration guide](../../../MIGRATION.md#01860-to-01870-breaking-release).


## SQL Server parameter types

On a SQL Server entity, describe the physical type of a persisted field with
`#[graphql_orm(mssql_type = "VARCHAR(32)")]` or
`#[graphql_orm(mssql_type = "INT")]`. String fields accept VARCHAR and NVARCHAR
with a valid length or MAX. Integer fields accept TINYINT, SMALLINT, INT and
BIGINT. Nullable fields accept the same declarations. The declaration also
overrides the column type in schema metadata and generated DDL even with
typed binding disabled. The [SQL Server pool reference](mssql.md#typed-column-parameters)
lists which operands use the declared type and which retain Unicode binding.
