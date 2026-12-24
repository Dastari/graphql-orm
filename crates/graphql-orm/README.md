---
title: "graphql-orm"
kind: reference
status: active
owner: graphql-orm-maintainers
last_reviewed: 2026-12-21
review_by: 2027-02-01
supersedes: []
---

# `graphql-orm`

Version 0.356.0 pairs the runtime and macros for
[SQLite and PostgreSQL append-only collision checks](../../MIGRATION.md#append-only-object-collisions-1727)
(#1727, **Action needed** for pending plans and customized retention contexts).

Version 0.355.0 plans [new SQLite append-only tables](../../docs/reference/graphql-orm/schema-management.md#new-append-only-tables-on-sqlite)
with `CREATE` statements only, so a taken name fails the migration.

Version 0.354.0 adds opt-in [SQL Server transaction outcomes](../../docs/reference/graphql-orm/runtime-and-writes.md#sql-server-transaction-outcomes)
(#1716, **No action**) and [confirms how an external create ended](../../MIGRATION.md#external-create-outcomes-on-sql-server-1722)
before it says so (#1722, **Action needed** for hosts that use `external_create_receipt`).

Version 0.353.0 uses [shared relation resolvers](../../MIGRATION.md#shared-relation-resolvers-677)
to reduce compiler memory for entities with relations (#677, **No action**).

Version 0.352.0 adds [host-only filter contracts](../../MIGRATION.md#host-only-filter-contracts-1649)
(#1649, **Action needed** for Rust struct literals).
Generated and runtime schemas now describe the operators of host-only
`Where` members even when the corresponding output field is hidden.

Version 0.351.0 supports [commit gates for external SQL Server receipts](#supervising-a-fresh-external-create)
(#1697, **No action**).

Version 0.350.0 uses [shared subscription dispatch](../../MIGRATION.md#shared-subscription-dispatch-677)
to reduce generated code per entity (#677, **No action**).

Version 0.349.0 adds opt-in [external SQL Server create receipts](#external-sql-server-create-receipts)
(#1690, **No action**).

Version 0.348.0 adds opt-in [SQL Server commit gates](../../MIGRATION.md#sql-server-commit-gates-1689)
(#1689, **No action**).

Version 0.347.0 adds [hidden source keys for upward changes](../../MIGRATION.md#hidden-source-keys-for-upward-changes-1655)
(#1655, **No action**).

Version 0.346.0 adds opt-in [immutable create receipts](#immutable-create-receipts)
(#1680, **No action**).

Version 0.345.0 adds opt-in [SQLite create preparation](#sqlite-create-preparation)
(#1675, **No action**).

Version 0.344.0 reuses the `DatabaseOrderBy` defaults for
[unbound ordering](../../MIGRATION.md#unbound-ordering-677) to reduce
generated code (#677, **No action**).

Version 0.343.2 gives each compile test group a
[fresh trybuild lockfile](../../MIGRATION.md#compile-test-lockfiles-1666)
(#1666, **No action**).

Version 0.343.1 stabilizes the [SQLite no-wait cancellation tests](../../MIGRATION.md#sqlite-no-wait-cancellation-tests-1664)
(#1664, **No action**).

Version 0.343.0 adds [SQLite no-wait generated mutations](#sqlite-no-wait-generated-mutations)
(#1659, **No action**).

Version 0.342.1 fixes the [compile tests under PascalCase](../../MIGRATION.md#compile-tests-under-pascalcase-1650)
(#1650, **No action**). Run `GRAPHQL_ORM_FIELD_CASE=PascalCase cargo test -p graphql-orm --locked --test compile_ui` to check this configuration.

Version 0.342.0 adds opt-in same-table companion `Changed` witnesses
(`ChangedCompanion`, `Database::enable_changed_companion`, `changed_companions`,
`changed_source = "companion"`, and the companion opt-in for read-only
`compose_schema_roots!` sets) (#184, **No action**). Companion witnesses are
disabled by default, suppress direct `Deleted` events while propagating
delete-target hops upward, skip unmapped-column `Updated` writes, and never
alter `EntityMetadata` or migration fingerprints.
[Migration](../../MIGRATION.md#same-table-companion-changed-witnesses-184).

Version 0.341.0 adds [no-wait SQLite state machine transactions](#sqlite-no-wait-transactions)
for decisions that need refreshing after contention (#1651, **No action**).
[Migration](../../MIGRATION.md#sqlite-no-wait-state-machine-transactions-1651).

Version 0.340.1 fixes handwritten methods in `#[graphql_object_fields]`
impls (#1647, **No action**). You can use `#[graphql(guard = "Check")]` or
other supported method options without specifying `name`. The field follows
the entity's naming rule unless you supply an explicit name.

Version 0.340.0 fixes GHSA-6cxv-w26w-mh9p and GHSA-4pxr-w5rj-5m3f
(**Action needed — Breaking**). Plain and `object_fields` versions of
`GraphQLEntity` enforce a strict `#[graphql(...)]` allowlist. Only
`rename_fields` is accepted on structs and only `name`, `skip` and
`skip_output` on fields. All other options, including `guard`, `visible`,
`directive`, `requires_scopes`, `cache_control`, `inaccessible`, `tag`,
`flatten` and `complexity`, fail compilation. Use ORM policies for access
checks or [delegate to `SimpleObject`](../../MIGRATION.md#orm-owned-output-options-ghsa-4pxr-w5rj-5m3f)
with `#[graphql(complex)]`.

Enabled `#[graphql(skip)]` and `#[graphql(skip_output)]` hide persisted scalars
on ORM-owned and delegated GraphQL objects, including mutation results.
For readable fields excluded only from create and update inputs, use
`#[graphql_orm(skip_input)]` and review predicate, order and subscription
access. Relation storage skips still permit generated resolvers.
See the [migration guide](../../MIGRATION.md#scalar-output-skips-ghsa-6cxv-w26w-mh9p).

Version 0.339.0 adds opt-in SQL Server `IDENTITY` primary-key support for
generated creates via `#[graphql_orm(auto_generated = "mssql_identity")]` on
single-column non-nullable `i16`/`i32`/`i64` keys under `backend = "mssql"` and
`schema_policy = "external_writable"` (#1644; **No action**). The key is
omitted from create inputs and `INSERT` statements (no schema management or
`SET IDENTITY_INSERT`), verified before `INSERT` to be an `IDENTITY` column via
`COLUMNPROPERTY(OBJECT_ID(...), ..., 'IsIdentity')`, read back via
`SCOPE_IDENTITY()` in the same parameterized batch on the pinned transaction
connection (with `SCOPE_IDENTITY()` isolating cross-table trigger inserts and
result-set draining skipping extra trigger `SELECT` sets), verified against
exact integer bounds, and followed by post-image readback inside the caller
transaction while preserving `EntityPolicy`, `RowPolicy`, `FieldPolicy`,
`create_acknowledge = true`, `MutationPhase::Before` (empty `id == ""`, never
`"0"`)/`After` hooks, post-commit `Changed` events, `AFTER INSERT` trigger
compatibility, and fail-closed refusal of non-`IDENTITY` PKs, `NULL`
`SCOPE_IDENTITY()` (such as `INSTEAD OF INSERT` triggers), or incompatible
surfaces. See
[SQL Server IDENTITY primary keys](../../docs/reference/graphql-orm/mssql.md#sql-server-identity-primary-keys)
and
[Migration](../../MIGRATION.md#sql-server-identity-primary-keys-on-generated-creates-1644).

Version 0.338.0 (unreleased on `next/breaking`) ships breaking changes across
private repository predicates (#215), host scope matching (#207), and
conditional relation discriminators in `Changed` propagation witnesses (#211):

- **Separate private repository predicates from public GraphQL filters (#215;
  Action needed — Breaking):** Filterable/sortable columns marked
  `read = false`, `#[input_only]`, or `#[graphql(skip)]` default to
  repository-only fields (`#[graphql(skip)]` on `<Entity>WhereInput` /
  `<Entity>OrderByInput`) absent from public SDL and operation catalogs unless
  explicitly opted in with `filter = "public"` or `order = "public"` (breaking
  client queries/persisted operations that reference them, diagnosing empty
  `OrderByInput`, and invalidating outstanding keyset cursors for affected
  entities). `#[graphql_orm(private)]` continues to default to no filter/order
  (`Disabled`) unless `filter = "repository"` / `order = "repository"` is also
  specified. Readable `filter = "repository"` columns keep their generated
  database indexes, and keyset cursors bind only active repository-only
  predicate shape (never predicate values). See
  [Macros and attributes](../../docs/reference/graphql-orm/macros-and-attributes.md)
  and
  [Migration](../../MIGRATION.md#separate-private-repository-predicates-from-public-graphql-filters-215).
- **Host scope matching for generated operation authorization (#207; Action
  needed — Breaking only for `GraphqlSemanticCatalog` struct literals):**
  `DatabaseBuilder::scope_matching(ScopeMatching::host_custom(..))` installs a
  `ScopeMatcher` that decides each declared scope of generated operations,
  described custom roots and `ScopeEntityPolicy`; exact matching stays the
  default. The ORM keeps the any-of/all-of shape and every row, tenant, field
  and RLS policy, failures and mismatched schema data deny with
  `AUTHORIZATION_MISCONFIGURED`, `Database::admit_scope_matching` guards
  handwritten resolvers on hand-built schemas, and open `Changed` subscriptions
  follow the current matcher. A Federation subgraph publishes its SDL with
  `federation_sdl_with_scope_matching`, so routers keep refusing
  unauthenticated callers while the subgraph decides host-matched scopes. See
  [Host scope matching](../../docs/reference/graphql-orm/strict-authorization.md#host-scope-matching)
  and [Migration](../../MIGRATION.md#host-scope-matching-for-generated-operation-authorization-207).
- **Conditional relation discriminators in `Changed` propagation witnesses
  (#211; Action needed — Breaking if an upward-propagated relation uses
  `read = false` with unreadable keys or a `subscribe = false` /
  `#[graphql(skip)]` discriminator):** Preserves `source_condition` and
  `target_condition` discriminators in generated upward `Changed` propagation
  witnesses. Hoisted runtime helpers evaluate source and target predicates
  before queueing each hop and re-prove them against current committed rows and
  `RowPolicy`/`FieldPolicy` before releasing any event, suppressing false, null,
  or mutated discriminators even across colliding parent keys. See
  [Conditional Polymorphic Relations](../../docs/reference/graphql-orm/entities-and-relations.md#conditional-polymorphic-relations),
  [Subscription release authorization](../../docs/reference/graphql-orm/entities-and-relations.md#subscription-release-authorization),
  and
  [Migration](../../MIGRATION.md#conditional-relation-discriminators-in-changed-propagation-witnesses-211).

Version 0.337.0 adds opt-in relation-scoped `ReadPredicate` binding on
generated static GraphQL relations via `RowPolicy::relation_read_predicate`,
`RelationReadScope`, `ReadVisibility::narrow`, and
`Database::relation_read_visibility` (#248; **No action**) and extends
generated `Changed` propagation so updates that move a child away from a
propagated parent also invalidate the former parent after commit when the host
opts in via `RowPolicy::can_read_relation_transition` (#255; **No action**).
Existing `RowPolicy` implementations compile and behave identically. See
[Relation-Scoped Read Predicates](../../docs/reference/graphql-orm/strict-authorization.md#relation-scoped-read-predicates),
[committed relation transitions](../../docs/reference/graphql-orm/entities-and-relations.md#committed-relation-transitions),
and
[Migration](../../MIGRATION.md#03370-relation-scoped-read-predicates-and-committed-relation-transition-invalidation-248-255).

Version 0.336.0 exposes verified request and authenticated cursor-bound
`PolicyClock` values (`CursorPolicyClock`) to `RowPolicy` callbacks through
`PolicyAuthority::policy_clock` and `PolicyAuthority::cursor_policy_clock`
(#222; **No action**). On clock-bound authorized pages
(`EntityQuery::fetch_authorized_page_with_clock` and `fetch_authorized_page`
with `AuthorizedPageRequest::with_pinned_clock` / `with_exact_clock`), `gomp2`
continuation cursors are now authenticated and validated against
`AuthorizedPageBinding`, key ring, entity, filter fingerprint, and `cursor_ttl`
before `RowPolicy::read_visibility_with_authority` or
`RowPolicy::can_read_row_with_authority` runs, delivering the same verified
pinned clock across SQL-predicate and residual callbacks while re-checking
current entity, row, and field authorization on every page. Existing
`RowPolicy` implementations and generated SDL/fingerprints are unchanged. See
[Pagination migration](../../docs/reference/graphql-orm/pagination-migration.md#context-bound-authorized-pages-for-handwritten-resolvers-01620),
[Strict authorization](../../docs/reference/graphql-orm/strict-authorization.md),
and
[Migration](../../MIGRATION.md#03360-authenticated-cursor-bound-policy-clocks-for-row-policies-222).

Version 0.335.0 ships four opt-in changes (**No action**).

It lets two or more `compose_schema_roots!` root sets share one
backend, for example a read-only and an `external_writable` SQL Server set
reached through two logins in one schema. Each set on a shared backend declares
a distinct `source_label`, and its `Database` carries the same label
(`Database::with_source_label`, `DatabaseBuilder::source_label`). Every
generated resolver resolves the handle of its own entity's root set and never
substitutes one looked up by backend type; startup refuses a missing, swapped or
wrongly labelled handle, and on SQL Server a pool whose access mode contradicts
the set's policy. Handwritten resolvers use `request_root_set_database::<R>`.
Schemas with one root set per backend are unchanged (#1616). See
[Composed multi-backend root sets](../../docs/reference/graphql-orm/composed-root-sets.md#same-backend-root-sets)
and
[Migration](../../MIGRATION.md#1-same-backend-multi-source-composed-schemas-1616).

It generates GraphQL `create`, `update` and `delete` mutations for
composite-key entities that list them in `mutation_shapes`, addressed by the
complete key (#1617; **No action**).
[Migration](../../MIGRATION.md#2-composite-key-graphql-create-update-and-delete-mutations-1617).

It lets the `Before` hook of a generated create acknowledge an
idempotent retry without writing (`create_acknowledge = true`), returning
`replayed: true` and the earlier row re-read under the read policy (#1618;
**No action**). [Migration](../../MIGRATION.md#3-create-side-acknowledge-without-write-1618).

It adds a non-sensitive `cause` (`lock_timeout`, `pool_timeout`,
`driver`, `callback` and others) and `retryable` to every
`graphql_orm::internal_error` event without the detail opt-in, and an optional
`TransactionObserver` on `Database` that reports each ORM-managed write
transaction's lock wait, hold time, outcome and operation label (#1622;
**No action**).
[Migration](../../MIGRATION.md#4-classify-internal-error-causes-and-observe-transaction-lock-timing-1622).

Version 0.334.0 runs SQLite writes and migrations under the write lock from their
first statement, so they wait for `busy_timeout` behind another writer instead of
failing at once with `database is locked` (#1564; **Action needed** for some hooks).
[Migration](../../MIGRATION.md#run-sqlite-writes-under-the-write-lock-from-their-first-statement-1564).

Version 0.333.6 adds `MutationQuery::after_primary_key` for constant-size
primary-key paging inside a `MutationContext` transaction with keyset-aligned
value binding and collation handling across SQLite, PostgreSQL, and SQL Server,
preserving entity, row, and field read policies (#1577; **No action**).
[Migration](../../MIGRATION.md#03336-primary-key-paging-for-in-transaction-mutation-queries-1577).

Version 0.333.5 adds the field option `#[graphql_orm(enum_text)]`, which stores
an async-graphql enum as its GraphQL value names in a text column and shows the
enum type in generated inputs, outputs and the new `EnumFilter` (#1588;
**No action**).
[Migration](../../MIGRATION.md#03335-enum-columns-typed-in-generated-inputs-1588).

Version 0.333.3 consolidates 7 SQL Server owned-lane integration test binaries
into two themed harnesses (`read_predicate_closure_contracts` and
`portable_quoting_and_row_scopes`) with identical test coverage and no public
API, SDL, or runtime behavior changes (refs #771).
[Migration](../../MIGRATION.md#03333-consolidate-sql-server-owned-lane-integration-test-binaries-771).

Version 0.333.1 consolidates 18 PostgreSQL owned-lane integration test binaries
into four themed harnesses (`postgres_rls_contracts`,
`postgres_legacy_write_contracts`, `postgres_legacy_policy_subscriptions`, and
`postgres_legacy_schema_relations`) with identical test coverage and no public
API, SDL, or runtime behavior changes (refs #771).
[Migration](../../MIGRATION.md#03331-consolidate-postgresql-owned-lane-integration-test-binaries-771).

Version 0.333.0 starts SQLite managed search reset/backfill
(`reset_runtime_search`, `backfill_runtime_search`) and SQLite change-journal
upgrades (`ensure_change_journal_table`) with `BEGIN IMMEDIATE` while keeping
public `TransactionMode::Default` deferred for readers, awaits rollback before
returning errors in refused/failed SQLite change-journal upgrades and
`Database::transaction` / `Database::retention_transaction` setup failures, and
shares one `SqliteWriteLease` helper that releases the lease before deferred
after-commit callbacks and preserves caller-built single-connection
`sqlite::memory:` pools across cancellation and `RAISE(ROLLBACK)` (#1554).
[Migration](../../MIGRATION.md#03330-take-sqlite-write-locks-immediately-in-managed-search-and-journal-upgrades-1554).

Version 0.332.1 removes unconditional `sqlx/chrono` and `async-graphql/chrono`
enables from dev-dependencies (enabling `async-graphql/chrono` via the opt-in
`chrono` feature instead) and moves repeated inline dependencies to workspace
inheritance (#1539; **No action**). See
[ORM 0.332.1](../../MIGRATION.md#03321-gate-chrono-dev-dependencies-and-inherit-workspace-dependencies-1539).

Version 0.332.0 starts SQLite backup restore and import write transactions with
`BEGIN IMMEDIATE`, awaits rollback before returning errors (on SQLite and
PostgreSQL, preserving the original error even if rollback fails), and closes
unrecoverable SQLite restore connections without discarding clean
caller-built in-memory pools (#1534).
[Migration](../../MIGRATION.md#03320-take-sqlite-restore-write-locks-immediately-and-finish-rollback-before-returning-1534).

Version 0.331.0 makes keyset cursors carry the order value as it is stored, so a
traversal visits every row once for upper-case UUIDs and `...Z` dates on SQLite,
`CHAR(n)` and `citext` on PostgreSQL, and declared `VARCHAR` columns on SQL Server
(#1525). SQLite reads of `NULL` in a non-`Option` field fail with an error naming the
column instead of returning a default value (#1522).
[Migration](../../MIGRATION.md#03310-page-every-stored-form-and-reject-sqlite-nulls-in-required-columns-1522-1525-1546).

Version 0.330.2 replaces fixed waits, short timeouts, tight wall-clock
assertions, and a freed-port assumption in ORM tests with explicit signals,
paused virtual clocks, bounded polling, and generous bounds (refs #1542; test
changes only, no API, SDL, schema or behavior change).
[Migration](../../MIGRATION.md#03302-replace-fixed-waits-and-tight-timeouts-in-orm-tests-1542).

Version 0.330.1 fixes a panic of PostgreSQL connections with `sslmode=verify-ca` in
builds that contain both rustls providers (#1545). If you build such a pool
yourself, install a provider at startup.
[Migration](../../MIGRATION.md#03301-postgresql-sslmodeverify-ca-with-two-rustls-providers-1545) ·
[Two rustls providers](../../docs/reference/graphql-orm/backends.md#sslmodeverify-ca-with-two-rustls-providers).

Version 0.330.0 adds the opt-in `postgres-hybrid-tls` feature: PostgreSQL
connections that prefer hybrid post-quantum key exchange (`X25519MLKEM768`), with
classical fallback and a refusal to connect if another crate makes SQLx use
`ring` (refs #1467). Existing feature selections are unchanged.
[Migration](../../MIGRATION.md#03300-opt-in-hybrid-post-quantum-tls-for-postgresql-1467) ·
[Database client TLS](../../docs/reference/graphql-orm/backends.md#opting-in-on-postgresql).

Version 0.328.0 leaves the null rank and null checks out of keyset reads for
`NOT NULL` order columns, so a matching index can supply the order, and resumed
pages start at their position in it (#1517, #1520). Cursors, row order and SDL are
unchanged. On PostgreSQL, a filtered keyset read without a fitting index can
become much slower: check those reads before you upgrade.
[Migration](../../MIGRATION.md#03280-let-an-index-supply-the-order-of-keyset-reads-1517-1520) ·
[Indexes for keyset orders](../../docs/reference/graphql-orm/pagination-migration.md#indexes-for-keyset-orders).

Version 0.327.0 documents the public filter types, the core runtime modules
(`helpers`, `metadata`, `migration_types`, `mutation_*`, `policies`,
`schema_model`, `schema_snapshot`, `transient_input`) and the runtime schema,
query and mutation, backup, dialect and query-trait modules, the pagination,
loader, query-builder, execution, migration, relation, search and
`runtime-graphql` modules, and denies `missing_docs` crate-wide (#545;
documentation and lint attributes only, no API, SDL or behavior change).

Version 0.326.0 resolves the generated query and mutation roots through shared
runtime helpers instead of an async-graphql `#[Object]` expansion per entity,
which lowers the peak memory of compiling an entity crate (#677). No action is
needed: SDL, catalogues, public items and errors are unchanged.
[Migration](../../MIGRATION.md#03260-hand-emitted-query-and-mutation-roots-677).

Version 0.325.2 orders a timing-dependent test of an abandoned hook invocation
by an explicit signal (#1536; no API or behavior change).
[Migration](../../MIGRATION.md#03252-order-a-timing-dependent-hook-test-1536).

Version 0.325.1 documents the current database client TLS key-exchange posture:
`postgres` (SQLx rustls with `ring`) and `mssql-rustls` (Tiberius rustls with
`ring`) use classical key exchange only and do not offer hybrid post-quantum
`X25519MLKEM768`, while `mssql` (`native-tls`) leaves key-exchange group
selection to the platform TLS library (neither configured nor tested for
`X25519MLKEM768` by `graphql-orm`), unlike the outbound HTTPS, AI provider, S3
and router clients that prefer `X25519MLKEM768` since #1463. The documentation
also names network-layer mitigations (#1467; documentation only, no API or
behavior change). [Migration](../../MIGRATION.md#03251-document-database-client-tls-key-exchange-1467) ·
[Database client TLS](../../docs/reference/graphql-orm/backends.md#database-client-tls-and-post-quantum-key-exchange).

Version 0.325.0 updates the optional `auth-agql` bridge and tests to published
`agql-auth` `v0.29.0` (commit `b2083ad02642e9b338e85f71cb56ae620e4d716d`, with
`pqc` off by default) (#1462). Hosts that pass Auth types must adopt the same
`agql-auth` Git tag and follow the `0.28.x -> 0.29.0` API migration.
[Migration](../../MIGRATION.md#03250-adopt-agql-auth-v0290-and-opt-in-router-pqc-ml-dsa-1462).

Version 0.324.0 promotes the `next/breaking` batch onto `main`
(`workspace-2026.12.10.4`), adopting `agql-auth` `v0.28.1` / `jsonwebtoken 12`
(#1119), opt-in `spatial` (#1028), MSSQL search and legacy attribute rejections
(#542), `search_relation` static exposure and internal-key FK refusals (#1139,
#1112, #905), per-table streaming backup restore source (#1130), read snapshots
(#833), and dotted-column delimiting (#793), while preserving `main` 0.313.0–0.323.0
(`compose_schema_roots!`, `SortNormalizer` / `IpAddrSortNormalizer`, opt-in
`mssql-rustls`, SQLite rebuild `foreign_key_check` scoping, static SQL
templates, and hoisted write pipelines).
[Migration](../../MIGRATION.md#03240-promote-nextbreaking-with-agql-auth-v0281-and-breaking-batch-1119).

Version 0.313.0 updates the optional `auth-agql` bridge and tests to published
`agql-auth` `v0.28.1` (commit `1ea36861b9d0e553524dbfde36fb170d181d4045`, an
additive patch release on top of `v0.28.0` adding ACR/`context`-backed MFA
assurance without `amr`, Phase 0 post-quantum crypto-agility, and `base64 0.23.1`
unification) (#1119). Hosts that pass Auth types must adopt the same `agql-auth`
Git tag. [Migration](../../MIGRATION.md#adopt-agql-auth-v0281-1119).

Version 0.312.0 syncs `main` through `workspace-2026.12.07.4` (`0.289.0`–
`0.311.0`: `#1171` `transient_input` subset and `delete_expected_version`,
`#1179` `schema_roots!` ergonomics, `#1140` SQLite exact `INTEGER -> REAL`
live rebuild, `#724` sealed `write_pipeline`, `#771` consolidated SQLite test
harnesses, `#1030` internal monolith decompositions, and `serde_json 1.0.157`)
into the breaking release while preserving `agql-auth` `v0.28.0` /
`jsonwebtoken = "=12.0.0"`, opt-in `spatial` feature gating, and `#542` MSSQL
search and legacy attribute compile-time rejections.
[Migration](../../MIGRATION.md#sync-main-workspace-202612074-into-the-breaking-release).

Version 0.304.0 (skipping `0.298.0`–`0.303.0` on `main`) aligns the optional
`auth-agql` bridge and tests with published `agql-auth` `v0.28.0` (commit
`9069f57107e24d671e163173268d8a18adc35e07`) and `jsonwebtoken = "=12.0.0"`
(#1119). Hosts that pass Auth types must adopt the same `agql-auth` Git tag and
`jsonwebtoken` 12.
[Migration](../../MIGRATION.md#adopt-agql-auth-v0280-and-jsonwebtoken-12-1119).

Version 0.297.0 aligns with `graphql-orm-macros` 0.297.0 to reject full-text
search declarations on `backend = "mssql"` and remaining legacy/no-op attribute
forms at compile time with spanned diagnostics (#542).
[Migration](../../MIGRATION.md#reject-sql-server-search-declarations-and-legacy-no-op-attribute-forms-542).

Version 0.293.0 gates `geo`, `geo-types`, `geojson`,
`graphql_orm::graphql::orm::spatial`, and `#[graphql_orm(spatial(...))]`
support behind the opt-in `spatial` Cargo feature instead of enabling geometry
dependencies unconditionally under `sqlite`, removing `geo`/`rstar` from
non-spatial builds while preserving full spatial behavior when `spatial` is
enabled (#1028).
[Migration](../../MIGRATION.md#opt-in-spatial-feature-for-spatial-columns-and-queries-1028).

Version 0.291.0 aligns `search_relation` compile-time checks with relation-level
GraphQL output exposure (#1139), rejecting unexposed relations on plain
`GraphQLEntity` structs, skipped relations without a `GraphQLRelations` / bare
`#[graphql_complex_object]` exposure witness, and relations or entities
restricted by `visible`, custom `guard`, `inaccessible`, or `flatten`, while
keeping bare `#[graphql_policy_object]` guards supported.
[Migration](../../MIGRATION.md#require-statically-exposed-relation-fields-for-search_relation-1139).

Version 0.288.0 merges main's 0.282.0 to 0.286.0 changes (hoisted repository
write helpers, default runtime GraphQL `max_depth` 20, SQLite migration rebuild
fixes and opt-in opaque-index replacement) into the breaking line.
[Migration](../../MIGRATION.md#sync-main-workspace-202612061-into-the-breaking-release).

Version 0.287.0 replaces the full-in-memory `&BTreeMap<String, Vec<BackupRow>>`
argument on `GraphqlOrmBackupRuntime::restore_backup_rows` (and the free
function `restore_backup_rows`) with a per-table streaming
`BackupTableRowSource` so restore holds only one table's rows in memory at a
time while preserving single-transaction atomicity, TOCTOU-safe emptiness
checks, incremental cross-table reference verification, and self-cycle handling
(#1130).
[Migration](../../MIGRATION.md#per-table-streaming-backup-exportrestore-and-fail-closed-row-less-compaction-1130).

Version 0.284.0 extends `search_relation` compile-time readability checks to
externally owned hidden or guarded target fields (#905), and replaces
`RelationMetadata::has_server_only_keys` with per-pair
`RelationMetadata::key_visibility` (`RelationKeyVisibility`) and
`RuntimeSchemaDiagnosticCode::NonPublicRelationForeignKey` so runtime and schema
foreign-key refusals cover both `server_only_key` and `internal_key` relations
(and fail closed when `key_visibility` does not match the relation's key-pair
count) (#1112).
[Search migration](../../MIGRATION.md#reject-hidden-and-private-target-fields-in-search-documents-905) ·
[Relation-key migration](../../MIGRATION.md#cover-internal-keys-in-relation-metadata-and-foreign-key-refusals-1112).

Version 0.283.0 is the breaking line with main's 0.274.0 to 0.281.0 changes
merged in. [Migration](../../MIGRATION.md#sync-main-02810-into-the-breaking-release).

The breaking release (0.267.0) binds generated SQL Server writes to declared
physical temporal columns natively by default.
[Field migration](../../MIGRATION.md#declare-sql-server-temporal-storage-521).

Version 0.266.0 re-exports operation catalog 0.24.0, whose
`GraphqlSemanticTypeRef` now implements `Drop` and, with `parse_graphql_type`,
is limited to 16 nested lists.
[Migration](../../MIGRATION.md#limit-semantic-type-reference-nesting-1047)

Version 0.323.0 aligns with `graphql-orm-macros` 0.323.0 (optional
`mssql_feature = "<feature-name>"` argument on
`#[backend_selected_graphql_entity(...)]` for companion crates exposing both
`mssql` and `mssql-rustls`, fixes #1307) with multi-backend regression coverage
across `sqlite`, `postgres`, `mssql`, `mssql-rustls`, and `compile_ui`; runtime
APIs and GraphQL SDL are unchanged. See
[Migration](../../MIGRATION.md#03230-custom-sql-server-feature-selection-in-backend_selected_graphql_entity).

Version 0.322.0 aligns with `graphql-orm-macros` 0.322.0 (macro hygiene,
`default_sort` and `spatial(...)` validation, sanitized missing-database
lookups in generated relation filter/order preparation, and proc-macro
panic-avoidance follow-ups, refs #542) with regression coverage in
`sqlite_missing_database` and `compile_ui`; runtime APIs and GraphQL SDL are
unchanged. See
[Migration](../../MIGRATION.md#03220-macro-hygiene-attribute-validation-and-sanitized-relation-database-lookups).

Version 0.321.0 adds the opt-in `mssql-rustls` feature so SQL Server consumers
can select `tiberius/rustls` with `ring` (honoring any process-installed
`CryptoProvider::install_default()`) without `aws-lc-rs`, `aws-lc-sys`,
`async-native-tls`, `native-tls`, or `openssl-sys`, while keeping `mssql`
backwards-compatible on native TLS (fixes #1037). Under `mssql-rustls`, default
trust caches system CA certificates and returns a TLS error (without panicking)
if none are installed (or use `trust_cert_ca(..)`). The Tiberius pin moves to
`Dastari/tiberius` (`feature/query-notifications-rustls`, rev
`461d6b0d3146b7ba4d3ac9d698fbcb33b6a33c67`, moved from `first-assist/tiberius`),
based on upstream `prisma/tiberius` `main` commit `c1d2e74` plus the two rebased
query-notification commits and the `ring` / cached-roots / mutual-exclusion TLS
hardening commit. See [SQL Server feature selection](../../docs/reference/graphql-orm/mssql.md#feature-selection)
and [Migration](../../MIGRATION.md#03210-sql-server-tls-selection).

Version 0.320.0 deduplicates and scopes SQLite table-rebuild
`PRAGMA main.foreign_key_check` verification, eliminating `2N + 1` full-database
scans across `preflight()` and `apply()` in favor of a single transactional
pass over affected tables (`mutated_tables ∪ incoming_fk_child_tables`,
case-insensitively deduplicated and properly double-quote escaped) with
fail-closed fallback to unscoped `PRAGMA main.foreign_key_check` whenever
unrecognized raw SQL runs under `PRAGMA foreign_keys = OFF` (fixes #1248). See
[Migration](../../MIGRATION.md#03200-deduplicated-affected-table-scoped-sqlite-rebuild-foreign_key_check).

Version 0.319.0 completes canonical cross-backend sort keys (fixes #1237) with
the live SQLite, disposable PostgreSQL, and disposable SQL Server parity
acceptance suite (`tests/sort_normalizer_parity.rs`) wired into
`scripts/run-owned-database-lanes.sh` and CI's owned database lanes, live
empirical confirmation of SQL Server `VARBINARY` `0x00` right-padding parity,
and SQL Server primary-key identifier normalization in
`validate_schema_models`. See
[Canonical cross-backend sort keys](../../docs/reference/graphql-orm/canonical-sort-keys.md)
and
[Migration](../../MIGRATION.md#03190-live-cross-backend-canonical-sort-key-parity-acceptance-and-mssql-schema-validation-fixes).

Version 0.318.0 adds opt-in canonical cross-backend sort keys via
`SortNormalizer`, built-in `IpAddrSortNormalizer`
(`ID = "graphql_orm.ip_addr.v1"`, `MAX_LEN = 64`), `SortKeyColumn`,
`SortKeyedEntity`, `SortKeyRebuildOptions`, `SortKeyRebuildReport`, and
`Database::rebuild_sort_keys` / `Database::verify_sort_keys`, maintaining a
hidden indexed binary shadow column (`BLOB` / `BYTEA` / bucketed
`VARBINARY(16 | 32 | 64 | 128 | 256)`, `VARBINARY(64)` for
`IpAddrSortNormalizer`)
across all ORM write paths, `OrderBy`, relation `orderBy`, and keyset
pagination with zero overhead on entities that do not opt in (refs #1237). See
[Canonical cross-backend sort keys](../../docs/reference/graphql-orm/canonical-sort-keys.md),
[Add a canonical sort key](../../docs/how-to/add-canonical-sort-key.md), and
[Migration](../../MIGRATION.md#03180-canonical-cross-backend-sort-keys-with-sortnormalizer-and-ipaddrsortnormalizer).

Version 0.317.0 completes multi-backend root-set composition (#247) with the
live disposable SQL Server + SQLite acceptance suite
(`composed_root_sets_mssql_sqlite`), runnable example
`examples/composed_root_sets.rs` (`required-features = ["sqlite", "mssql"]`),
and tightened fail-closed per-set `graphql_orm_schema_target()` /
`graphql_orm_backup_entities()` emission (owned non-MSSQL policies `managed`,
`plan_only`, and `validate_only` only; omitted for `external_writable`,
`external_read_only`, and all SQL Server sets). See
[Composed multi-backend root sets](../../docs/reference/graphql-orm/composed-root-sets.md)
and
[Migration](../../MIGRATION.md#03170-composed-root-set-owned-helper-tightening-and-live-mssqlsqlite-acceptance).

Version 0.316.0 adds `compose_schema_roots!` (re-exported at the crate root and
in `prelude`) together with runtime types `GraphqlRootSet`,
`GraphqlRootSetDescriptor`, `GraphqlRootSetEntityExposure`,
`RootSetCompositionError`, `admit_root_set_database`, and
`interpretation_fingerprint_for_root_sets` for composing two or more distinct
backend/policy root sets into one GraphQL schema and merged discovery catalogue
with zero impact on existing `schema_roots!` users (refs #247). See
[Composed multi-backend root sets](../../docs/reference/graphql-orm/composed-root-sets.md)
and
[Migration](../../MIGRATION.md#03160-additive-multi-backend-root-set-composition-compose_schema_roots).

Version 0.315.0 (`0.314.0` folded in) consumes compile-time `&'static str` SQL
templates emitted by `graphql-orm-macros` 0.315.0 inside
`graphql_orm::__private::{repository_write, write_pipeline}` for static point
`SELECT`, `DELETE`, `INSERT`, `INSERT IF ABSENT`, `UPSERT`, and `UPDATE`
statements across SQLite, PostgreSQL, and SQL Server, avoiding runtime
identifier re-quoting, `.join(", ")`, `format!`, and `normalize_sql` lexing on
static queries; composite-key `INSERT` / `INSERT IF ABSENT` in multi-backend
builds now render with the entity's declared backend dialect rather than
falling back to SQLite `ON CONFLICT ... DO NOTHING` (refs #1030, #677). It
also gates PostgreSQL-only RLS / change-journal internals (~2,901 lines across
`rls/postgres.rs`, `journal_key.rs`, `backup/journal.rs`, `schema_manager.rs`,
and `dialect.rs`) behind `#[cfg(feature = "postgres")]` and SQL Server's
Unicode 3.2 identifier tables (439 lines across `mssql_identifier_tables.rs`
and `dialect.rs`) behind `#[cfg(feature = "mssql")]`, so single-backend builds
(such as default `sqlite`) skip ~3,340 lines of dead backend code (refs
#1030). Without `feature = "postgres"`, offline
`build_schema_target_rls_plan(DatabaseBackend::Postgres, Managed | PlanOnly, target)`
returns only the base `build_rls_policy_plan` statements. Public Rust API,
SemVer, GraphQL SDL, and authorization/policy/hook/CAS/journal invariants are
unchanged.
[Migration](../../MIGRATION.md#03150-static-sql-templates-schema-only-trait-deduplication-and-backend-gated-internals).

Version 0.313.0 (skipping `0.312.0`, reserved on `next/breaking`) adds shared
`#[doc(hidden)]` runtime helpers under
`graphql_orm::__private::{repository_write, write_pipeline}` for upsert
lookups, append-only readback, search index/document rebuilds and write
maintenance, direct changed-event queueing, propagation visited-set seeding,
and consolidated create/update/delete write-pipeline orchestration, aligning
with `graphql-orm-macros` 0.313.0 to eliminate ~330 expanded Rust lines and
~33 emitted async state machines per entity (refs #1030, #677). Public Rust
API, SemVer, GraphQL SDL, authorization, policy, hook, CAS, and journal
invariants are unchanged. Generated creates now derive the new primary key
after field-write authorization checks rather than before, keeping the
inserted row and its readback consistent.
[Migration](../../MIGRATION.md#03130-hoist-remaining-repository-write-and-write-pipeline-async-state-machines).

Version 0.311.0 (`0.307.0`–`0.310.0` folded into this release) decomposes the internal
`graphql::orm::authorized_pagination` monolith into a 68-line root plus 12
submodules under `src/graphql/orm/authorized_pagination/` and the internal
`graphql::orm::core` monolith into a 298-line root plus 17 submodules under
`src/graphql/orm/core/`, both with explicit visibility-preserving re-exports
(refs #1030). It groups the remaining 15 unreferenced, parallel-safe SQLite
integration tests into four themed harnesses with identical coverage (refs
#771; [Testing guide](../../docs/development/testing.md#orm-integration-test-harnesses)),
and aligns with `graphql-orm-macros` 0.311.0, which splits its internal
`entity.rs` and `operations.rs` monoliths. Generated Rust code, GraphQL SDL,
diagnostics, the public Rust API, and SemVer are unchanged.
[Migration](../../MIGRATION.md#03110-decompose-authorized-pagination-core-entity-and-operations-modules-and-consolidate-sqlite-test-harnesses-slice-4).

Version 0.306.0 (skipping `0.304.0`, reserved on `next/breaking` for #1119; `0.301.0`, `0.302.0`, `0.303.0`, and `0.305.0` are folded into this release) allows exact SQLite `INTEGER -> REAL` widening
during live table rebuilds on populated non-primary-key, non-rowid-alias,
non-generated columns when every widened integer row lies within the exact
IEEE-754 `f64` safe-integer range (`[-9007199254740992, 9007199254740992]`) and
round-trips losslessly (`CAST(new AS INTEGER) = old AND new = old`), while
keeping plan-time classification `MigrationRisk::Destructive` and keeping lossy
integers, `INTEGER PRIMARY KEY` / rowid-alias columns, `REAL -> INTEGER`,
non-integer stored values (`NULL`, `REAL`, `TEXT`, `BLOB`), and all unchanged
columns under exact verification (#1140). It completes the runtime write
pipeline centralization (#724, refs #677, #542): `dependent_deletes` single-row
`update`, root `delete`, dependent row selection, and cascade / `SET NULL`
prepare-and-apply steps now run inside `graphql_orm::__private::write_pipeline`,
and `MutationContext::__run_generated_write_hook` is narrowed to `pub(crate)` so
external crates cannot attach originating-request authority outside the
pipeline, with all authorization, `transient_input`, `delete_expected_version`,
hook ordering, rollback, journal, and SDL invariants unchanged. It also
decomposes the internal `graphql::orm::migrations` module into backend-gated
submodules (`preflight`, `diff`, `render`, `plan`, `catalog_shared`, `sqlite`,
`postgres`, `mssql`, and `tests`) and the internal `graphql::orm::query`
monolith into a thin module root plus 14 cohesive submodules under
`src/graphql/orm/query/` with no public API, SemVer, SQL rendering, filtering,
authorization, migration-semantics, or error changes (refs #1030), and groups 20
unreferenced, parallel-safe integration tests into four themed harnesses
(`backup_and_identifier_contracts`, `sqlite_catalogue_and_sync_contracts`,
`sqlite_sql_and_metadata_contracts`, and `sqlite_write_authority_contracts`)
with identical coverage (refs #771;
[Testing guide](../../docs/development/testing.md#orm-integration-test-harnesses)).
[Migration](../../MIGRATION.md#03060-sqlite-harnesses-migrations-and-query-module-decomposition-exact-integer-to-real-sqlite-rebuilds-and-sealed-dependent-delete-write-pipeline).

Version 0.300.0 improves `schema_roots!` ergonomics for large schemas (#1179):
custom query, mutation, and subscription root lists are chunked in groups of 12
(with hierarchical grouping above 12 chunks so no generated `MergedObject` or
`MergedSubscription` exceeds 12 fields while preserving exact GraphQL SDL),
`#[graphql_entity(..., queries = false)]` supports write-only/delivery entities
that expose generated mutations and hooks with zero public GraphQL `Query`
roots, and `schema_roots!` adds `generated_subscriptions: "all" | "none" |
"allowlist" | "denylist"` with `generated_subscription_allowlist` /
`generated_subscription_denylist` mirroring `generated_mutations` (skipping `0.297.0`, reserved on
`next/breaking`; `0.298.0` and `0.299.0` are folded in).
[Migration](../../MIGRATION.md#03000-large-schema-schema_roots-ergonomics-chunked-custom-roots-write-only-entities-and-subscription-exposure).
This release also folds in the centralized runtime write pipeline for generated
GraphQL nested creates (refs #724, #677) and 21 additional SQLite-only
integration tests grouped into four harnesses (refs #771;
[Testing guide](../../docs/development/testing.md#orm-integration-test-harnesses)),
neither of which changes public APIs.

Version 0.296.0 extends entity-level `transient_input` `on = ...` to support any
non-empty subset of `create`, `update`, `delete`, and `upsert` (delivering the
bounded, `secret`, `@transientInput` argument to `WriteInputTransform` and
`Before`/`After` `MutationHook` callbacks without persisting or leaking it) and
adds `delete_expected_version = "required"` (mirroring
`update_expected_version = "required"`) for atomic optimistic concurrency on
generated single-row deletes (#1171). It also moves generated GraphQL `upsert` execution into the doc-hidden
runtime write pipeline (`graphql_orm::__private::write_pipeline::__run_generated_upsert`),
preserving every authorization, hook, principal-bound key, transient-input,
`upsert_acknowledge`, rollback, journal, and SDL invariant while reducing
per-entity macro expansion size (refs #724, #677), and groups 15 SQLite-only
integration tests into three harnesses (`sqlite_authorization_contracts`,
`sqlite_federation_keys`, and `sqlite_write_exposure_contracts`) with no public
API or runtime changes (refs #771).
[Migration](../../MIGRATION.md#02960-transient-input-on-create-update-delete-and-required-delete-expected-version).
[Testing guide](../../docs/development/testing.md#orm-integration-test-harnesses).

Version 0.292.0 makes `ORDER BY` column deduplication handle quoted column names
containing dots or quote characters and apply dialect-aware case matching across
SQL Server, SQLite, and PostgreSQL, guards sort-deduplication placeholder counts
with debug assertions, and respawns the `Changed` subscription replay expiry
reaper when a replay ring is reused after a previous Tokio runtime shuts down
(refs #1030).
[Migration](../../MIGRATION.md#02920-dialect-aware-sort-deduplication-replay-reaper-recovery-and-inflector-removal).

Version 0.290.0 adds SQLite live table rebuild support for inline column-level
`CHECK (...)` and `CONSTRAINT <name> CHECK (...)` constraints during
`SetCheckConstraints` and `AlterColumn` migrations (preserving retained inline
checks and keeping unmodeled or ambiguous constraints fail-closed) and hardens
SQLite `CHECK` introspection tokenization (#1155).
[Migration](../../MIGRATION.md#02900-sqlite-live-rebuild-support-for-inline-column-check-constraints).

Version 0.289.0 fixes batched relation `ORDER BY` deduplication against grouping
foreign-key columns while preserving bound sort values, fixes qualified and
escaped identifier/sort parsing across `query`, `runtime_schema`, and macro
reserved-table checks, explicitly clears retention context and rolls back
poisoned `RetentionContext::commit_and_emit` transactions without masking the
poisoned error, and adds internal runtime performance improvements (skipping
unselected relation count/row SQL, removing duplicate `checked_filter()` calls,
sharing `Database<B>` state in `Arc<DatabaseInner<B>>`, replacing per-entity
1 Hz idle `ChangedReplay` polling with an on-demand expiry reaper, borrowing
column lists and skipping placeholder scans on plain sort clauses, and avoiding
per-byte hex and per-commit MSSQL `format!` allocations; refs #1030).
[Migration](../../MIGRATION.md#02890-batched-relation-ordering-sort-parsing-poisoned-retention-cleanup-and-runtime-performance).

Version 0.286.0 fixes SQLite live table rebuilds on legacy unquoted
`CONSTRAINT` names (#1143), supports SQLite `SetCompositeUniques` alongside
`CreateIndex`, `DropIndex`, and additive `AddColumn` steps on the same table
(#1144), and adds `OpaqueIndexReplacements` with `*_with_replacements`
`SchemaManager` planning methods for scoped opt-in replacement of reviewed
opaque catalog indexes while keeping `PlanOptions` unchanged, default planning
fail-closed, and replacement destructive (#1145).
[Migration](../../MIGRATION.md#02860-sqlite-migration-rebuild-fixes-and-opt-in-opaque-index-replacement).

Version 0.285.0 hoists the remaining generated repository write state machines
(`upsert`, `upsert_many`, `compare_and_swap`, append-only `insert`,
composite-key mutations, and standalone bounded write wrappers) into hardened
doc-hidden `graphql_orm::__private::repository_write` helpers, deduplicates
runtime bulk-update and bulk-delete loops, extends shared `scalar_object`
dispatch to entities with `federation_key` and `derived_scalar` fields, and
adds the `--shape write-modes` fixture to `scripts/measure-macro-expansion.py`
without changing generated public APIs, GraphQL SDL, or SQL.
It also raises `RuntimeGraphqlLimits::default().max_depth` from `16` to
`20` so standard `graphql@17` introspection queries (depth 17) succeed out of
the box while keeping all other defaults and `restricted_by` clamping intact.
[Migration](../../MIGRATION.md#02850-hoisted-repository-writes-and-default-runtime-graphql-max-depth-20).

Version 0.282.0 changes no behaviour: it covers the `search_relation`
primary-key policy cache for Uuid, Bool, Bytes and composite target keys and
corrects the notes on that cache.
[Migration](../../MIGRATION.md#02820-search-relation-primary-key-cache-coverage).

Version 0.281.0 optimizes batched `search_relation` field-policy checks by
triggering per-key database-equality rechecks only when a chunk contains a
denied target row and caching batch field-policy results per chunk by target
primary key.
[Migration](../../MIGRATION.md#02810-batched-search-relation-recheck-and-primary-key-policy-cache).

Version 0.280.0 redacts every `#[graphql_orm(sensitive)]` primary-key and
non-key field value in hook-facing `event.changes`, `event.id`, and
`EntityState::as_json()` across all mutation kinds for both GraphQL-generated
and repository-only entities (while keeping typed `event.before::<T>()` /
`event.after::<T>()` unredacted for GraphQL entities and preserving real row
keys in the SQLite change journal), and hardens doc-hidden
`graphql_orm::__private` helper functions with a closed per-backend
`RowLockMode`, explicit generated-code call marker (`GeneratedCallToken`), and
reduced visibility so no `__private` helper function accepts free-form SQL
fragment arguments.
[Migration](../../MIGRATION.md#02800-sensitive-mutation-hook-change-redaction-and-hardened-internal-write-helpers)

Version 0.278.0 adds periodic authority rechecks to idle runtime live streams,
rechecks `where`-filter field policies on derived `Changed` authority ticks,
binds PostgreSQL full-text search language as a `regconfig` parameter while
escaping backslashes in PostgreSQL RLS, journal, and migration DDL string
literals, enforces per-row field policies on local and `search_relation`
full-text search hits, and adds `FieldPolicy::is_read_field_row_independent`.
[Migration](../../MIGRATION.md#02780-live-subscription-rechecks-and-search-field-policies).

Version 0.276.0 adds
[transactional runtime point reads](../../docs/reference/graphql-orm/runtime-queries.md#transactional-locked-point-reads)
for write authorization on SQLite, PostgreSQL and SQL Server.

Version 0.275.0 adds shared generic runtime helpers for single-key repository
writes, bulk GraphQL mutations, per-field write policy tables, hand-emitted
input/enum/scalar-object dispatch, and reproducible macro-expansion
measurement (`scripts/measure-macro-expansion.py`) without changing generated
public APIs, GraphQL SDL, or SQL.
[Migration](../../MIGRATION.md#02750-reduced-per-entity-macro-expansion-and-shared-repository-write-runtime)

Version 0.274.0 adds 200-entity generated semantic extension scale and
cap-enforcement regression coverage aligned with
`graphql-orm-operation-catalog` 0.21.0 and `graphql-orm-router-protocol`
0.6.0. [Migration](../../MIGRATION.md#02740-semantic-extension-scale-coverage)

Version 0.273.0 preserves queued dispatch during cancelled generated writes,
corrects batched SQL Server temporal relations, and gives post-image row policies
a reader on the active write transaction.
[Migration](../../MIGRATION.md#02730-generated-write-dispatch-and-transaction-bound-policies).

Version 0.272.0 binds authorized scan cursors (`goms2`) in AEAD associated data
to ORM identity and grant types (`AuthSubject` id/user/tenant/organization/actor/roles/scopes,
`DbAuthContext` identity/roles/scopes/policy_version, `SystemAccess`
name/capabilities), optional host-authored bindings (`ScanCursorBinding` /
`AuthorizedScanConfig::with_binding_fn` on GraphQL and repository surfaces),
query surface, entity, order, filter, and optional `PolicyClock`. GraphQL scans
without an ORM identity or host binding fail closed with
`AUTHORIZATION_MISCONFIGURED`. Scan cursors enforce a configurable TTL (1-hour
default) and 8 KiB default cap (`with_max_cursor_bytes` up to 64 KiB), support
key-ID rotation (`AuthorizedScanConfig::with_keys`), invalidate pre-upgrade
`goms1` cursors, and remain positions rather than credentials.
[Migration](../../MIGRATION.md#02720-bind-authorized-scan-cursors-to-the-caller-and-add-expiry) ·
[Pagination reference](../../docs/reference/graphql-orm/pagination-migration.md#opt-in-bounded-scans)

Version 0.270.0 allows runtime Create to initialize a managed node version
without a schema default.
[Migration](../../MIGRATION.md#02700-runtime-create-without-a-version-default)

Version 0.269.0 preserves covering indexes and opaque filters in schema
diffs, and converts quoted portable PostgreSQL names to runtime schema IR.
[Migration](../../MIGRATION.md#02690-opaque-catalog-indexes).

Version 0.268.0 adds the opt-in `internal_key(from, to, side)` relation option
for asymmetric server-side join keys where one side stays off public
projections and relation coordinates while the other side or target repository
writes retain their existing surface.
See [asymmetric internal relation keys](../../docs/reference/graphql-orm/entities-and-relations.md#asymmetric-internal-relation-keys) ·
[Migration](../../MIGRATION.md#02680-asymmetric-internal-relation-keys).

Version 0.265.0 adds opt-in `#[graphql_orm(derived_scalar(...))]` server-derived
read scalars with generated `where` filters, `orderBy`, keyset cursor clock
binding, and `gomp2` clock-pinned authorized pages (`PolicyClock`,
`AuthorizedPageClock`, `EntityQuery::fetch_authorized_page_with_clock`).
[Migration](../../MIGRATION.md#02650-server-derived-scalar-filters-and-keyset-ordering) ·
[Macros reference](../../docs/reference/graphql-orm/macros-and-attributes.md#server-derived-scalars)

Version 0.264.0 runs standalone generated single-row GraphQL creates through a
shared runtime pipeline for authorization, insert, readback, and commit.
[Migration](../../MIGRATION.md#02640-standalone-graphql-creates).

Version 0.263.0 preserves typed read snapshot errors under Rust 1.99 Clippy.
[Migration](../../MIGRATION.md#02630-rust-199-clippy-compatibility).

Version 0.262.0 converts portable SQL Server static metadata to the runtime
schema IR. [Migration](../../MIGRATION.md#02620-sql-server-runtime-schema-conversion)

Version 0.261.0 sanitizes errors from generated resolvers when the schema
is missing the database registration, documents the runtime database and
backend APIs, and groups migration apply and SQL Server federation tests.
[Migration](../../MIGRATION.md#02610-generated-code-hygiene) ·
[Testing guide](../../docs/development/testing.md#orm-integration-test-harnesses)

Version 0.260.0 groups SQLite generated root tests in the
[`sqlite_generated_root_contracts` harness](../../docs/development/testing.md#orm-integration-test-harnesses).

Version 0.259.0 adds opt-in tightening of a legacy inline `TEXT PRIMARY KEY`
through the owned SQLite migration API.
[Migration](../../MIGRATION.md#02590-opt-in-sqlite-text-primary-key-tightening).

Version 0.258.0 points order expression name conflicts at the declared name.
[Migration](../../MIGRATION.md#02580-order-expression-diagnostics).

Version 0.257.0 adds opt-in scalar filters to generated Changed subscriptions.
[Migration](../../MIGRATION.md#02570-scalar-filters-on-changed-subscriptions).

Version 0.256.0 runs ordinary generated single-row GraphQL updates through a
shared runtime pipeline for authorization, write, readback, and commit.
[Migration](../../MIGRATION.md#02560-ordinary-graphql-updates).

Version 0.255.0 documents backend selection and planning for schema diffs.
[Migration](../../MIGRATION.md#02550-schema-diff-documentation).

Version 0.254.0 reports invalid upsert conflict targets at the `upsert` string.
[Migration](../../MIGRATION.md#02540-upsert-conflict-target-diagnostics).

Version 0.253.0 groups mutation lifecycle tests in the
[`mutation_lifecycle_contracts` harness](../../docs/development/testing.md#orm-integration-test-harnesses).

Version 0.252.0 runs ordinary generated single-row GraphQL deletes through a
shared runtime pipeline that preserves authorization, hook, and commit order.
[Migration](../../MIGRATION.md#02520-ordinary-graphql-deletes).

Version 0.251.0 uses post-commit event receipt to order the generated-upsert
test. [Migration](../../MIGRATION.md#02510-generated-upsert-test-ordering).

Version 0.250.0 groups SQLite closure SQL golden and collation tests in the
[`sqlite_closure_contracts` harness](../../docs/development/testing.md#orm-integration-test-harnesses).

Version 0.249.0 forbids unsafe code in the ORM library and narrows Clippy
exceptions to the affected items. Two integration fixtures retain scoped
unsafe-code exceptions.

Version 0.248.0 reports unknown or disabled backends at the backend string.
[Migration](../../MIGRATION.md#02480-backend-selection-diagnostics).

Version 0.245.0 shares forward and bidirectional transaction keyset execution.
[Migration](../../MIGRATION.md#02450-shared-transaction-keyset-pagination).

Version 0.244.0 resolves two Rust 1.99 diagnostics while retaining support for
Rust 1.97.1. [Migration](../../MIGRATION.md#02440-orm-compiler-diagnostics).

Version 0.243.0 adds `graphql_orm_resolver_catalog_with_registrations` for
[explicit handwritten relationship registrations](../graphql-orm-operation-catalog/README.md#register-a-handwritten-relationship-field).

Version 0.242.0 shares field-policy checks and output handling for
ordinary generated entity objects.
[Migration](../../MIGRATION.md#02420-shared-dispatch-for-generated-entity-fields).

Version 0.240.0 shares the field-policy checks for generated GraphQL upsert
and create on upsert-enabled entities.
[Migration](../../MIGRATION.md#02400-shared-create-and-upsert-field-policies).

Version 0.238.0 shares the SQL of nested closure read predicates over stable
filters and relations. Handwritten SQL shares evaluation sites only with an
explicit host guarantee.
[Migration](../../MIGRATION.md#02370-to-02380-nested-closure-targets).

Version 0.237.0 derives the authority of a generated GraphQL write from the
entity's configuration, issues it only after target admission and binds it to
one request, operation and `Database`. Generated mutations are unchanged.
[Migration](../../MIGRATION.md#02360-to-02370-bound-generated-write-authority)

Runtime schema conversion uses structured default order terms emitted by the
entity derives.
See the [migration guide](../../MIGRATION.md#10-validate-default-sorts-against-persisted-columns-542-942).

SQL Server index introspection and migration plans distinguish covering
indexes from their plain-key equivalents.
See the [migration guide](../../MIGRATION.md#breaking-release-unreleased).

In the next breaking ORM/macros release, SQL Server pools with native temporal
text binding enabled reject generated keyset orders on String-valued temporal
fields. See the [migration guide](../../MIGRATION.md#breaking-release-unreleased).

Version 0.235.0 preserves authorized direct queries for generated
relations without a compatible registered loader. See
[generated relation loaders](../../docs/reference/graphql-orm/entities-and-relations.md#current-authority-for-generated-relationship-targets).

Version 0.234.0 uses `time` 0.3 internally for date-time handling. Existing
chrono fields and stored date-time formats carry forward without migration.
See the [migration guide](../../MIGRATION.md#02330-to-02340-internal-date-time-engine).

Version 0.233.0 shares the SQL of nested closure read predicates built from
column tests. [Migration](../../MIGRATION.md#02320-to-02330-nested-closure-sql).

Version 0.232.0 aligns the receiver-admission test suite with the workspace's
jsonwebtoken 11 dependency. [Migration](../../MIGRATION.md#02310-to-02320-jwt-and-fixture-dependencies)

Version 0.231.0 moves the authorization sequence of generated GraphQL writes
into shared runtime functions, with unchanged checks and order.
[Migration](../../MIGRATION.md#02300-to-02310-generated-write-pipeline)

Version 0.230.0 shares offset list and aggregate execution across generated
resolvers.
See the [migration guide](../../MIGRATION.md#02290-to-02300-shared-generated-read-execution).

Version 0.228.0 redacts validation messages for generated transient mutation
arguments. [Migration](../../MIGRATION.md#02270-to-02280-transient-input-validation-errors)

Version 0.227.0 uses Unicode string binds for SQL Server filters, including
VARCHAR columns. The 0.215.0 ASCII VARCHAR conversion could change matches
under legacy `SQL_` collations. Windows-collation VARCHAR indexes can seek
with Unicode binds. See the [migration guide](../../MIGRATION.md#02260-to-02270-sql-server-varchar-and-bulk-update-validation)
if you relied on the 0.215.0 seek. Opt-in integer widths and unsigned
range validation remain.

Version 0.225.0 preserves opaque partial-index predicates in SQLite and
PostgreSQL schema comparisons. [Migration](../../MIGRATION.md#02240-to-02250-opaque-partial-index-predicates)

Version 0.224.0 lets a mutation hook's nested writes be authorized from the
originating request, as an opt-in, and passes an explicit `PolicyAuthority` to
entity, row and repository field policies. See the
[migration guide](../../MIGRATION.md#02230-to-02240-explicit-authority-for-hooks-and-workers).

Version 0.223.0 lets SQL Server seek on BIN2 Unicode key columns when using
generated exact string filters (#867).
[Migration](../../MIGRATION.md#02220-to-02230-sql-server-exact-string-filter-seeks)

Version 0.222.0 lets a generated upsert bind a private conflict key from the
verified request, carry a typed transient input for its transform and hooks,
and acknowledge a retry without writing.
See [principal-bound upserts](../../docs/reference/graphql-orm/runtime-and-writes.md#principal-bound-upserts).

Version 0.261.0 emits `@changedWhere` in the finished SDL for generated Changed
roots with opted-in scalar predicates. See
[Changed filter metadata](../../MIGRATION.md#refresh-changed-subscription-schema-pins-1004).

Version 0.221.0 adds `changed_replay = true` for generated Changed streams
with `changed_started = true`. Clients can resume from an opaque cursor
within the process-local retention window.
[Changed replay reference](../../docs/reference/graphql-orm/macros-and-attributes.md#bounded-replay)

Version 0.220.0 adds an opt-in PostgreSQL journal key encoding shared with
full backups. Call `Database::enable_canonical_change_journal_keys` as the
schema owner and start a fresh incremental chain. The legacy encoding remains
the default. See the [migration procedure](../../MIGRATION.md#02190-to-02200-canonical-postgresql-journal-keys).

Version 0.219.0 enforces target query assurance on indirect runtime GraphQL
reads and generated Federation entity lookups.
See the [migration guide](../../MIGRATION.md#02180-to-02190-indirect-query-assurance).

Version 0.218.0 lets a composite relation join on a server-only partition key
that stays off every generated GraphQL surface.
See [server-only partition keys](../../docs/reference/graphql-orm/entities-and-relations.md#server-only-partition-keys).

Version 0.217.0 enforces required query assurance when traversing generated
relations into the protected entity.
See the [migration guide](../../MIGRATION.md#02160-to-02170-relation-target-assurance).

Version 0.216.0 lets PostgreSQL choose the join for native search on
generated `#[graphql_rls]` entities with a column-based default sort. Both
RLS policies stay in force. See the [PostgreSQL search performance notes](../../docs/reference/graphql-orm/postgres.md#search-performance).

Version 0.215.0 adds opt-in declared SQL Server parameter types and corrects
column identifier parsing in ALTER COLUMN collation lookups.
See [SQL Server parameter types](../../docs/reference/graphql-orm/macros-and-attributes.md#sql-server-parameter-types).

Version 0.214.0 aligns the `auth-agql` bridge with published `agql-auth`
`v0.27.0`. Hosts that pass Auth types must adopt the same Git tag.
See the [migration guide](../../MIGRATION.md#02130-to-02140-agql-auth-v0270).

Version 0.213.0 fixes races in compile UI and consumer fixture test setup
(#887, #888). [Migration](../../MIGRATION.md#02120-to-02130-test-harness-coordination)

Version 0.212.0 supports a scoped SQLite column drop in owned migrations
with unrelated indexes and incoming foreign keys. See the
[migration note](../../MIGRATION.md#02110-to-02120-scoped-sqlite-column-drop).

Version 0.211.0 uses schema-bound semantic metadata for described roots
returning a registered generated entity (#883).
[Migration](../../MIGRATION.md#02100-to-02110-described-root-result-metadata)

Version 0.210.0 adds two opt-in options for generated updates. One makes
`ExpectedVersion` required. The other selects assurance per request from the
typed patch and the locked row. Other entities are unchanged. See the
[migration guide](../../MIGRATION.md#02090-to-02100-required-expectedversion-and-conditional-update-assurance-operation-catalogue-0130).

Version 0.209.0 exposes the read-only duplicate-key preflight for hosts
applying DDL externally. See the
[migration guide](../../MIGRATION.md#02080-to-02090-external-migration-preflight).

Version 0.208.0 adds [bounded set-based deletes](../../docs/reference/graphql-orm/runtime-and-writes.md#bounded-set-based-deletes)
to typed transactions on SQLite, PostgreSQL and writable SQL Server.

Version 0.207.0 renders SQLite closure read predicates in the original form
again (#876) and reduces SQL duplication for directly nested closure read
predicates on PostgreSQL and SQL Server. See the [migration note](../../MIGRATION.md#02060-to-02070-sqlite-closure-rendering-and-nested-closure-read-predicates).

Version 0.206.0 exposes full backup and restore on explicitly typed SQLite
and PostgreSQL handles in multi-backend builds. See the
[migration guide](../../MIGRATION.md#02050-to-02060-backend-typed-backup-runtime).

Version 0.205.0 reduces per-entity compile work for generated Changed
subscriptions by sharing their stream implementation. See the
[migration guide](../../MIGRATION.md#02040-to-02050-generated-changed-subscriptions).

Version 0.204.0 adds an opt-in for databases whose backup and restore are
owned by another product. See the [migration guide](../../MIGRATION.md#02030-to-02040-externally-managed-backup-and-restore).

Version 0.203.0 adds SQL Server prerequisites for durable AI stores. See the
[SQL Server DDL reference](../../docs/reference/graphql-orm/mssql.md#introspection-and-rendered-ddl).

Version 0.202.0 groups additional integration tests and documents the blocking
migration file writer. See the [test selectors](../../docs/development/testing.md).
See the [migration guide](../../MIGRATION.md#02010-to-02020-test-and-repository-hygiene).

Version 0.201.0 returns duplicate entity identities as errors from the
generated resolver catalogue and fallible schema builders. See the
[migration guide](../../MIGRATION.md#02000-to-02010-duplicate-entity-identities-operation-catalogue-0120).

Version 0.200.0 includes the
[standalone closure rendering update](../../MIGRATION.md#01990-to-02000-closure-read-predicates).

Version 0.199.0 adds derive-level opt-outs for generated mutations and Changed
subscriptions. See [omitting generated roots](../../docs/reference/graphql-orm/macros-and-attributes.md#omitting-generated-roots).
Generated mutations, entity getters, and relations return a curated field error
when the schema lacks the database.

Version 0.198.0 supports size checks for AI restore pages.
See the [migration guide](../../MIGRATION.md#01970-to-01980-restore-page-size-checks).

Version 0.197.0 preserves SQL Server driver diagnostics when decoding rows
and centralizes the decision for a missing authorization policy provider.
For handwritten SQL, bind a typed NULL that matches the destination column.
Runtime search supports collection columns named like its internal search
key and score.
See the [migration guide](../../MIGRATION.md#01960-to-01970-database-binding-and-decoding).

Version 0.196.0 adds opt-in [computed-field invalidations](../../docs/reference/graphql-orm/entities-and-relations.md#computed-field-invalidations)
when a committed related-state write should prompt an authorized client to
refetch a computed value. The signal contains the target ID and a public topic.

Version 0.195.0 groups selected ORM integration tests. The
[testing guide](../../docs/development/testing.md) lists the grouped selectors.

In version 0.194.0, `schema_roots!` also emits `graphql_orm_resolver_catalog()`: the generated
relationship fields and Federation entity resolvers of the schema, which no operation
catalogue lists. It is descriptive, names only what the SDL publishes, and
changes no existing catalogue or fingerprint. See
[generated resolver operation metadata](../../docs/reference/graphql-orm/resolver-operation-metadata.md#relation-and-entity-resolvers).

In version 0.193.0, the object `GraphQLEntity` generates can host handwritten
resolver fields: declare `#[graphql_orm(object_fields)]` on the entity and put
`#[graphql_object_fields]` on one impl of it. Entities that do not opt in are
unchanged.
See the [migration guide](../../MIGRATION.md#01920-to-01930-handwritten-fields-on-generated-objects).

Version 0.192.0 adds `propagate_change_action = "updated"` for upward relations.
See the [relation attribute reference](../../docs/reference/graphql-orm/macros-and-attributes.md#relations-and-foreign-keys).

Version 0.191.0 adds [read snapshot transactions](#read-snapshot-transactions)
for policy-aware reads on SQLite, PostgreSQL, and SQL Server.

In version 0.190.0, generated query roots, Changed subscriptions and the
NodeId object field return field errors when required schema data is missing.
The generated `schema_builder(database)` registers the data for its roots.
See the [migration guide](../../MIGRATION.md#01890-to-01900-generated-query-resolvers).

Version 0.189.0 qualifies generated root search filters with the entity table
(#799). See the [migration guide](../../MIGRATION.md#01880-to-01890-root-search-filter-binding).

Version 0.188.0 binds every column a read predicate renders to its own row: through the entity's
table path at the root of a statement, and through an alias no other scope uses inside a relation,
`not_related`, closure or count subquery. A column missing from a target table then fails the read
instead of resolving against an outer row (#796). The generated alias names are
reserved as table names, and a hand-written `ReadVisibilityFilter` may only hold single-row
expressions, with every column written through `__gom_self` where it is evaluated in a subquery.
See the [migration guide](../../MIGRATION.md#01870-to-01880-read-predicate-columns-bound-to-their-row).

Version 0.187.0 is the **breaking release**: every change that breaks hosts or
invalidates stored fingerprints ships in it, and the
[migration guide](../../MIGRATION.md#01860-to-01870-breaking-release) lists the
steps in upgrade order. In short:

- **Schema and storage.** Migration plans no longer drop tables the target
  does not declare; lossy column type changes and integrity-removing steps
  need `allow_destructive`; applying a plan refuses, before any statement
  runs, a new unique index whose key existing rows repeat
  (`UniqueIndexDuplicates`); the PostgreSQL change journal refuses `TRUNCATE`
  and unjournaled cascades.
- **Build and API.** GraphQL naming is selected by the
  `GRAPHQL_ORM_RESOLVER_CASE`, `GRAPHQL_ORM_ARGUMENT_CASE` and
  `GRAPHQL_ORM_FIELD_CASE` build variables instead of Cargo features; a schema
  built by hand from generated roots installs `GeneratedInputValidation`;
  each schema's maximum page limit is fixed at compile time
  (`schema_roots!(max_page_limit: N)`, 100 when omitted); host-side keyset
  pages and `paginate(PageInput)` reads refuse a limit above the maximum
  instead of returning fewer rows; `SqlValue` is non-exhaustive and gains
  `Temporal`; the policy-free relation preload API and direct relation
  data-loader use are removed.
- **Defaults.** Generated GraphQL bulk writes are narrowed to the caller's
  read visibility (`narrow_bulk_writes_to_read_visibility(false)` opts out;
  `mssql_snapshot_bulk_write_targets` stays a separate opt-in); a `Database`
  refuses a client page offset above 10,000 (`max_page_offset(None)` opts
  out); an uncoded host callback error reads as `INTERNAL_ERROR` unless the
  schema's `Database` opts in; `ReadPredicate::related` is three-valued, so
  its negation never admits a NULL key or an UNKNOWN-only relation, and
  `not_related` is `related(..).not()`; runtime GraphQL serves `RecordVersion`
  and integer live keys as `RuntimeInt64` strings.
- **Fingerprints.** With operation catalogue 0.10.0, generated-operation
  fingerprints no longer include the Rust module path: moving an entity keeps
  them, and every fingerprint changes once at this upgrade. `stable_type_id`
  is still accepted and no longer affects fingerprints.
- **Opt-in additions.** SQL Server binds chrono values natively, and pools can
  opt in to native binds for annotated temporal text and date filters with
  `MssqlPoolOptions::typed_temporal_parameters(true)`;
  `#[graphql_entity(key_only_deletes)]` adds a key-only delete signal for
  `Key`/`Keys` subscribers.

Upgrade ORM and macros together.

Version 0.186.0 fixes startup races in the owned PostgreSQL test harness.
See the [migration guide](../../MIGRATION.md#01850-to-01860-owned-postgresql-test-readiness).

Version 0.185.0 renders SQL Server filtered-index strings as Unicode literals,
including ASCII values. Filters introspected as opaque SQL are replayed
verbatim. See the
[migration guide](../../MIGRATION.md#01830-to-01850-sql-server-filtered-index-literals).

Version 0.182.0 fixes SQL identifier quoting: only exactly one well-formed delimited identifier
is passed through unchanged, and anything else is quoted as one literal name (#782); SQL Server
writes a name bare only under its regular-identifier rule (#783).
See the [migration guide](../../MIGRATION.md#01810-to-01820-sql-identifier-quoting).

Version 0.181.0 supports the transitive-closure read predicates on SQL Server, as an unrolled
breadth-first search with the same semantics as the recursive CTE on SQLite and PostgreSQL;
SQL Server accepts bounds up to `READ_PREDICATE_CLOSURE_MSSQL_MAX_DEPTH` (64). Read predicates
are budgeted at build: two nested closures, 1 MiB of rendered SQL, 256 expression levels, 10 nested
`CASE` expressions, and 32 nested and 128 total relations (a closure counting as 16), plus 75
subqueries, 9 nested and 9 total relations (a closure counting as 1) and 900 weighted levels on SQL
Server. Each statement's relation filters and count orderings may add 64 relations more (5 on SQL
Server), and a generated `orderBy` list holds at most 16 terms. `and`/`or` folds are flattened, and
lists render as balanced pairs.
See [read-predicate transitive closures](../../docs/reference/graphql-orm/pagination-migration.md#read-predicate-transitive-closures).

Version 0.180.0 adds the opt-in `DatabaseBuilder::mssql_snapshot_bulk_write_targets`, off by
default and separate from `narrow_bulk_writes_to_read_visibility`. With both on and
`READ_COMMITTED_SNAPSHOT` on, narrowed SQL Server bulk writes select their targets from
snapshots and lock only those keys, so they no longer lock or wait on hidden rows (#752). The
target set equals the rows matching at the validation snapshot, but the bulk write's transaction
is then not serializable. See the
[migration guide](../../MIGRATION.md#01791-to-01800-opt-in-sql-server-snapshot-bulk-write-targets).

Version 0.179.1 memory-caps test-owned PostgreSQL containers (test harness only; no runtime change).

Version 0.179.0 delimits a SQLite name that starts with U+FEFF, which SQLite would otherwise
read as whitespace, and adds seeded property suites for identifier quoting on every backend
and for canonical JSON defaults ([#725](https://github.com/Dastari/graphql-orm/issues/725)).

Version 0.177.0 adds the opt-in
`DatabaseBuilder::narrow_bulk_writes_to_read_visibility`, which narrows the
locking read of generated GraphQL `updateMany` and `deleteMany` to the SQL
predicate of the row policy's `read_visibility` when no
`write_target_prefilter` is declared, so rows outside the caller's read
visibility are not passed to row callbacks, and on PostgreSQL not locked
(#752). Off by default. The root delete of a `dependent_deletes` entity now
reports its `errorCode` under `mutation_error_codes` (#763). See the
[migration guide](../../MIGRATION.md#01760-to-01770-bulk-write-target-visibility-and-coded-dependent-delete-refusals).

Version 0.176.0 adds transitive-closure read predicates: `ReadPredicate::related_closure`,
`related_closure_all` and `related_closure_within`, rendered as a recursive CTE on SQLite and
PostgreSQL and refused on SQL Server.
See [read-predicate transitive closures](../../docs/reference/graphql-orm/pagination-migration.md#read-predicate-transitive-closures).

Version 0.174.0 adds fail-closed read-policy negation: `ReadPredicate::not_related`,
`ReadPredicate::is_null` and `is_not_null`, and refuses `not()` over a predicate that renders
the deny fallback `1 = 0` (an empty, over-limit or invalid filter list or value).
See [read-predicate negation and NULLs](../../docs/reference/graphql-orm/pagination-migration.md#read-predicate-negation-and-nulls).

Version 0.173.0 declares Rust 1.97.1 as the minimum supported compiler. CI verifies
the workspace and explicit backend/provider graphs with Rust 1.97.1.

Version 0.172.0 adds opt-in client-facing metadata: a build-time client
metadata export (`schema_roots!(client_metadata: true)`) with `Changed` stream
carried fields, lifetime fields and relationship key mappings, an opt-in
`Changed` started signal, an opt-in aggregate source entity, and
`graphql_orm_interpretation_fingerprint`. Defaults are unchanged. See
[client-facing schema metadata](../../docs/reference/graphql-orm/client-metadata.md)
and the [migration guide](../../MIGRATION.md#ormmacros-01720-and-operation-catalogue-081-client-facing-metadata).

Version 0.171.0 adds an opt-in client error contract with one code vocabulary
shared with the router: `SUBSCRIPTION_SELECTION_UNSUPPORTED` for an
unstreamable `Changed` selection
(`DatabaseBuilder::subscription_selection_unsupported_code`),
`extensions.outcome` on generated mutation errors
(`DatabaseBuilder::mutation_error_outcome`, see `MutationOutcome`), and
`errorCode` on the single-row results of entities declared with
`mutation_error_codes`. Nothing changes without them. See the
[error-code reference](../../docs/reference/graphql-orm/error-codes.md#one-vocabulary-with-the-router)
and the
[migration guide](../../MIGRATION.md#01700-to-01710-opt-in-client-error-contract).

Version 0.170.0 refuses, on generated static schemas, a value that is not an
object where an input object is expected, and on static and runtime schemas a
variable at a position the GraphQL rule does not allow, with
`invalid_graphql_input` before any resolver runs. Spec-valid requests are
unchanged. Clients that send such variable usages, and hosts that build
schemas from generated roots by hand, need action. See the
[migration guide](../../MIGRATION.md#01690-to-01700-input-object-values-on-static-schemas-and-bulk-write-filter-authority).

Version 0.169.0 adds an opt-in client page offset bound on every backend
(`DatabaseBuilder::max_page_offset`, refused with `PAGE_LIMIT_EXCEEDED`) and
fixes SQL Server details: a `DECIMAL(38,38)` value is a decode error instead
of a driver panic, introspection reads indexes, key `String` columns are
indexable `NVARCHAR(450)`, rendered `ALTER COLUMN` keeps the column's
collation, and the restore marker checks its key and constraint. See the
[migration guide](../../MIGRATION.md#01670-to-01690-sql-server-correctness-and-a-client-offset-bound).

Version 0.167.0 changes test code only: the macros unit tests no longer assume
the SQLite backend, so they run under each backend feature. No generated code
or behavior changes.

Version 0.166.0 adds opt-in transaction-bound dependent-effect verification.
`DependentDeleteGuard` compares declarations with the introspected delete plan
and enforces dependent row limits before writes. Generated physical opt-out and
bulk deletes refuse guarded requests. Unchanged hosts keep existing behavior.
See the [migration guide](../../MIGRATION.md#ormmacros-01660-guarded-dependent-deletes).

Version 0.165.0 makes snapshot restore atomic on SQLite and PostgreSQL,
resets restored runtime search indexes, and preserves denied fields on upsert.
MSSQL hosts must install `dbo.__graphql_orm_restore_marker` with
`MssqlPool::install_restore_marker()` and grant runtime roles SELECT before
serving ORM work. Missing or unreadable restore state fails closed with
`RestoreStateUnavailable`, whose reason names the fix. See the
[migration guide](../../MIGRATION.md#01640-to-01650-atomic-restore-search-reset-and-kept-values-on-ignored-denials).

Version 0.164.0 adds opt-in contract settings and one stable code. A GraphQL
page limit above the maximum can be refused with `PAGE_LIMIT_EXCEEDED` instead
of being reduced (`DatabaseBuilder::refuse_oversized_page_limit`), and
`schema_roots!(max_page_limit: N)` publishes the real maximum in the semantic
catalogue and refuses a `Database` configured differently. Runtime GraphQL can
serve `RecordVersion` and integer live keys as `RuntimeInt64` strings
(`with_int64_identity_strings`). A runtime page whose stored sort key is too
long for a cursor is refused with `cursor_key_too_large`. A subscriber that
lagged now ends on the next authority tick instead of at once. Defaults are
unchanged except for that timing. See the
[migration guide](../../MIGRATION.md#01630-to-01640-page-limits-64-bit-identities-cursor-keys-and-subscription-lag).

Version 0.163.0 lowers the compile cost of `GraphQLOperations`. The seven
per-entity wrapper objects (edges, connections, mutation results, change
events, bulk results and authorized scan pages) carry hand-emitted output
impls instead of a `SimpleObject` derive. Generated SDL, catalogues and
fingerprints are byte-identical; no action is needed. See the
[migration guide](../../MIGRATION.md#01590-to-01630-wrapper-object-compile-cost).

Version 0.162.0 adds context-bound authorized pages for handwritten GraphQL
resolvers and query builders. `EntityQuery::fetch_authorized_page` seals its
continuation with a service-owned key under a server-authored
`AuthorizedPageBinding`, refuses a continuation from a different context
before any row is read, and resolves entity, row and field authorization again
on every page. The API is additive and needs no action. See the
[migration guide](../../MIGRATION.md#01620-context-bound-authorized-pages) and the
[reference](../../docs/reference/graphql-orm/pagination-migration.md#context-bound-authorized-pages-for-handwritten-resolvers-01620).

Version 0.159.0 fixes PostgreSQL static tables declared with mixed-case bare
names. Table references follow PostgreSQL's historical folding, so migrations,
reads/writes, RLS and search helpers resolve the same table while declared
metadata and helper digests stay unchanged. Existing installs need no rename. See the
[migration guide](../../MIGRATION.md#01580-to-01590-postgresql-table-name-case).

Version 0.158.0 closes follow-ups from the recent batches. The runtime GraphQL
response budget reserves every selected layer's structure and stored fields
before a projected host object is copied, and the read path no longer copies
records before their bytes are reserved. On SQLite a runtime relation layer
with more than 999 bound values is sent as several statements, and one parent
group above that is refused before anything is sent. Search helper table names
are bounded to PostgreSQL's 63 bytes, which is breaking only for a searchable
base table name longer than 42 bytes or ending in `_` and 16 hexadecimal
digits: its helper table is renamed once. A helper table name that is already
taken is refused before a migration changes anything. A poisoned request error
buffer and an unknown aggregate operator are typed errors instead of panics.
See the
[migration guide](../../MIGRATION.md#01570-to-01580-runtime-budget-search-helper-names-and-typed-refusals).

Version 0.157.0 fixes data-safety defects in migrations, the change journal
and retention. One change is breaking: `export_changes` pages the change
journal by a new monotonic `seq` column (`ChangeWindow::after_sequence`,
`BackupChange::sequence`) instead of comparing random ids, which skipped and
repeated entries, and an existing journal needs its sequence added once.
PostgreSQL type aliases (`varchar(50)`, `int`, `timestamptz`) no longer plan
spurious column changes; a foreign key stays attached across a paired
widening; schema-qualified PostgreSQL entity tables re-plan; a SQLite plan may
remove a child foreign key together with the parent key it referenced; and
PostgreSQL inserts and retention purges work again for row-level security
without an `UPDATE` policy. See the
[migration guide](../../MIGRATION.md#01560-to-01570-migrations-change-journal-and-retention).

Version 0.156.0 fixes query, filter and relation-loading behaviour. Batched
nested relations use the target's `default_sort` when the request gives no
order; one failing key group no longer fails the rest of a shared `DataLoader`
batch; relation targets need no hand-written `BatchLoadEntity`; static filter
lists and patterns are bounded (1,000 operands, 1,000 UTF-16 code units);
placeholder counting and rebasing agree; full-text search finds binary-keyed
entities; projection queries bind relation-count order values; and SQL Server
named instances resolve through SQL Server Browser. Two changes alter results
or refuse requests that were accepted: the nested order and the filter limits.
Upgrade ORM/macros together; see the
[root migration guide](../../MIGRATION.md#01550-to-01560-queries-filters-and-relation-loading).

Version 0.155.0 (placeholder) makes the runtime GraphQL request guard and
async-graphql agree: variable defaults apply to `@skip`/`@include`, every
argument is validated with the values execution resolves, argument defaults are
checked at composition, and queries and mutations over `execute_stream` refuse
with `request_not_prepared`. Runtime GraphQL refuses operations on PostgreSQL
tables with row-level security without a `DbAuthContext`. Upgrade ORM/macros
together; see the
[root migration guide](../../MIGRATION.md#01520-to-01550-runtime-graphql-guard-and-row-level-security).

ORM 0.152.0 adds a conservative batched row-security probe for recovery and maintenance callers. Upgrade macros to the matching version; no data migration is needed.

Version 0.151.0 corrects SQL Server behaviour, with two breaking changes
for hosts (the error variant and the date text): server errors keep their
number and class (`MssqlServerError`), so constraint violations and deadlocks
are classified and a failed rollback no longer hides the real error; dates
read as RFC 3339; out-of-range `DECIMAL` values are decode errors; wide
relation batches stay under the 2,100-parameter limit; `limit: 0`, bracket
`LIKE` patterns, float and date keys, the upsert batch, foreign-key and
composite-unique DDL and a bare multi-column `default_sort` render correctly;
and connections follow an Azure SQL redirect. Upgrade ORM/macros together;
see the
[root migration guide](../../MIGRATION.md#01490-to-01510-sql-server-correctness).

Version 0.149.0 emits host-only generated input member contracts for AI
capability compilation. Readable members remain available; undisclosed members
stay closed, and a required undisclosed member omits only its capability with a
host diagnostic. Upgrade ORM/macros together and use catalogue 0.8.0. Existing
SDL and public catalogue bytes/fingerprints are unchanged; no data migration is
needed. See the [migration guide](../../MIGRATION.md#01470-to-01490-host-only-generated-input-contracts).

Version 0.147.0 (placeholder) puts every generated write on one authorized
path and gives hooks and workers an explicit authority. `Entity::insert` with a
bare pool no longer bypasses policies and hooks; generated GraphQL bulk writes
are bounded by `PaginationConfig::max_bulk_write_rows` and refused with
`PAGE_LIMIT_EXCEEDED` above it; custom `#[graphql(entity)]` resolvers enforce
operation assurance; `RowPolicy::write_target_prefilter`,
`Database::with_system_access`, `MutationContext::with_system_access`,
transaction extensions, `order_by_fields` with the generated `<Entity>OrderField`
enum and `schema_roots!` `require_policies` are new and opt-in. Upgrade ORM/macros together; see the
[root migration guide](../../MIGRATION.md#01440-to-01470-write-paths-hooks-and-authority).

Version 0.143.0 gives authorization one contract: every generated read path
asks the field policy about a field with or without a policy key;
`#[graphql_orm_custom_operations]` enforces the authorization it declares;
`schema_roots!` rejects a handwritten root field that collides with a generated
operation at compile time, and legacy `extra_*` roots declare their fields
with `#[graphql_orm_root_fields]`; repository field policy refusals keep their
public code; and diagnostics go through `tracing`. Upgrade ORM/macros
together; see the
[root migration guide](../../MIGRATION.md#01410-to-01430-one-authorization-contract).

Version 0.141.0 (placeholder) rejects `#[transform(write = "path")]` on
fields. If the entity compiled, that transform never ran and generated writes
stored the field's supplied values. Replace it with `WriteInputTransform` on
`Database` and remediate existing rows; upgrade runtime and macros together.
See the [migration guide](../../MIGRATION.md#01390-to-01410-write-transforms-fail-closed).

Version 0.139.0 (placeholder) adds optional
`#[graphql_entity(stable_type_id = "old_crate::models::Record")]` to preserve
the entity identity across Rust module/crate moves. Type and relation-target
spellings must also remain unchanged to preserve fingerprints. Default identities and
fingerprint algorithms are unchanged. Upgrade ORM/macros together; see the
[migration recipe](../../MIGRATION.md#01370-to-01390-optional-stable-entity-identity).

Version 0.136.0 (placeholder) keeps runtime and macros aligned. PostgreSQL
backup export and search rebuild fail when RLS would filter rows. Use a role
exempt from RLS; see the [migration guide](../../MIGRATION.md).

Version 0.133.0 refuses reserved runtime schema physical table names (catalog,
pragma, ORM and companion-package prefixes, and the exact names of SQLite
table-valued functions and SQL Server compatibility views), adds `validate_with_reserved_tables` for trusted code
that describes its own `graphql_orm_` tables, refuses NUL in string defaults,
and makes PostgreSQL runtime literal defaults independent of
`standard_conforming_strings`. See the
[root migration guide](../../MIGRATION.md#01320-to-01330-reserved-runtime-table-names).

Version 0.133.0 also makes Rust repository `limit` and `offset` count visible rows
when the row policy decides rows in Rust. `RepositoryQuery`, `tx.query::<T>()`
and `search_db` scan ordered batches until the page is complete, within
`PaginationConfig::max_scanned_rows` (default `10_000`), and fail with
`PAGE_LIMIT_EXCEEDED` instead of returning a short page. Reads without a
per-row Rust check keep one SQL query. Upgrade ORM/macros together; see the
[root migration guide](../../MIGRATION.md#01320-to-01330-repository-limits-and-offsets-count-visible-rows).

Version 0.132.0 hardens PostgreSQL catalog reads: they use catalog-defined
objects regardless of the session's `search_path`. RLS validation pins the
path to `pg_catalog, pg_temp` in a transaction of its own. Schema
introspection, the dependent-delete gate, the runtime migration's checks and
the plan's own `DO` blocks name every catalog relation, function, type and
operator with its schema. A partial index counts as a closed-set predicate
only when everything it depends on belongs to `pg_catalog`. RLS validation
also validates the change journal in whichever schema the connection resolves
it to, and looks for the search-document delete trigger on the table the base
path resolves to. Upgrade ORM/macros together; see the
[root migration guide](../../MIGRATION.md#01310-to-01320-postgresql-catalog-reads).

Version 0.131.0 fixes native search column collisions in repository and generated
GraphQL searches by hiding managed search-table columns from entity SQL.
Server-authored default-sort SQL passes through unchanged. Upgrade ORM/macros
together; see the
[root migration guide](../../MIGRATION.md#01300-to-01310-native-search-column-collisions).

Version 0.130.0 makes four authority defaults fail closed: generated
single-row reads apply the same row visibility as list reads, a field
`read_policy` on a `SimpleObject` entity requires `graphql_policy_object`, an
empty `ScopeEntityPolicy` scope list denies, and only a typed `AuthSubject`
authenticates a request. Upgrade ORM/macros together; see the
[root migration guide](../../MIGRATION.md#01290-to-01300-fail-closed-authority-defaults).

Version 0.129.0 authorizes every field that a `where`, `orderBy`, bulk-write
filter or full-text search source references with the same field read policy
as a selected field, enforces `searchable(policy)` keys at query time, and
makes relation traversal apply the target entity's auth mode and operation
scopes. Native search refuses invalid filters, and host callback failures on
the remaining generated paths are sanitized. Upgrade ORM/macros together; see
the [root migration guide](../../MIGRATION.md#01280-to-01290-field-authority-for-filters-ordering-search-and-relation-targets).

Version 0.128.0 makes Rust repository limits exact or refused. An explicit
`limit(n)` above the database's maximum page limit, or an unlimited
`fetch_all` that matches more rows than that maximum, fails with
`PAGE_LIMIT_EXCEEDED` instead of returning a silently truncated set, so a
`limit(bound + 1)` overflow check works with any bound. Transaction reads honour
the configured maximum. GraphQL page clamping is unchanged. Upgrade ORM/macros
together; see the
[root migration guide](../../MIGRATION.md#01270-to-01280-repository-limits-are-exact-or-refused).

Version 0.128.0 also makes SQL Server connections use full-session TLS with a
validated certificate by default, refuses weaker connection-string settings
unless they are opted into in code, resets pooled sessions after each
transaction, and adds pool timeouts. Upgrade ORM/macros together; see the
[root migration guide](../../MIGRATION.md#01270-to-01280-sql-server-encryption-and-pool-defaults).

Version 0.127.0 keeps a hook's deliberate public refusal (an ORM public `code`
extension, or an `OrmPublicError` returned with `?`) on repository writes,
retention purge, `Database::transaction` and generated GraphQL mutations, and
reports every other hook error to repository callers as a sanitized
`INTERNAL_ERROR`. The text of a carried refusal no longer contains the
internal transport token. Upgrade ORM/macros together; see the
[root migration guide](../../MIGRATION.md#01260-to-01270-repository-callers-keep-public-hook-refusal-codes).

Version 0.126.0 contains the following changes. Upgrade ORM/macros together;
see the [root migration guide](../../MIGRATION.md#01250-to-01260).

- Published Auth `v0.26.0` is selected for the `auth-agql` feature. Hosts
  that pass Auth types must select the same tag. The Auth update itself changes
  no ORM behavior and needs no data migration ([details](../../MIGRATION.md#agql-auth-0260)).
- Row policy applies to the rows generated writes target, write and return.
  The written row must satisfy `can_write_row`, update and upsert payloads
  release the row only to callers who may read it, and GraphQL writes treat
  rows the caller can neither read nor write as missing
  ([details](../../MIGRATION.md#row-policy-on-the-rows-generated-writes-target-write-and-return)).
- PostgreSQL RLS drift validation compares policies as PostgreSQL parses them,
  so a freshly applied target validates clean, and reports undeclared,
  `FOR ALL`, restrictive and role-limited policies and altered helper functions
  as errors. `#[graphql_rls]` `tenant` and `owner` must name a stored column
  ([details](../../MIGRATION.md#rls-drift-validation-compares-postgresqls-rendering)).
- Generated MSSQL writes, including compare-and-swap, work on tables with
  enabled triggers, and MSSQL `rows_affected` reports the statement's own count
  ([details](../../MIGRATION.md#mssql-writes-on-tables-with-triggers)).
- An entity without `default_sort` orders by its primary-key columns instead of
  a literal `id`, and combined `#[graphql(...)]` and `#[serde(...)]` options are
  read in any order. `#[backup]`, `#[transform]` and `#[filterable]` reject
  unknown options
  ([details](../../MIGRATION.md#primary-key-default-ordering-and-strict-attribute-options)).
- Entities whose create or update input has no public member compile: the
  empty input and the roots that need it are omitted. No compiling entity
  changes; see
  [read-only and zero-input entities](../../docs/reference/graphql-orm/macros-and-attributes.md#read-only-and-zero-input-entities).
- `RowPolicy::read_visibility_capability` is new. Generated schema builders
  refuse an exposed Keyset root when the row policy explicitly declares its
  entity `ResidualOnly`, and the new `try_schema_builder` returns that error.
  The default, `Unknown`, keeps existing roots;
  `Database::keyset_read_policy_diagnostics` reports them. Refused GraphQL
  Keyset requests carry a distinct `reason`
  ([details](../../MIGRATION.md#keyset-read-visibility-declarations-and-diagnostics)).
- Each generated operation-catalogue argument is derived from the resolver
  signature that produces the SDL, so a generated router descriptor binds
  unchanged. Managed-version update and delete descriptors gain
  `expectedVersion`. The hidden mutation field of an entity without generated
  writes is now `gom{Entity}WritesUnavailable` and is described with an
  unsatisfiable requirement. The SDL and catalogue fingerprints change
  ([details](../../MIGRATION.md#generated-catalogue-arguments-follow-the-sdl)).
- The generated `NodeId` and `RecordVersion` are served on a
  `#[graphql(complex)]` entity with typed computed fields and no relations,
  through `compose_complex_object` and `#[graphql_complex_object]`. A
  handwritten composed resolver that would shadow either field is now a
  compile error
  ([details](../../MIGRATION.md#nodeid-on-complex-objects-with-computed-fields)).

Version 0.125.0 records PostgreSQL change-journal entries in the database
instead of the runtime role, and journaled writes require the recorder
trigger. Upgrade ORM/macros together; see the
[root migration guide](../../MIGRATION.md#01250-postgresql-records-change-journal-entries-in-the-database).

Version 0.124.0 evaluates operation assurance for runtime GraphQL query and
mutation roots before request preparation, so a refused root reaches neither
the database nor host read authorization. Assurance evaluators now receive an
`AssuranceCheck`. Upgrade ORM/macros together; see the
[root migration guide](../../MIGRATION.md#01240-assurance-evaluators-take-a-request-check).

Version 0.123.0 makes runtime GraphQL reject date-time and JSON input whose
canonical form cannot be read back, and return every stored value the reader
can decode without the input limits. Upgrade ORM/macros together; see the
[root migration guide](../../MIGRATION.md#01230-runtime-date-time-and-json-input-must-be-readable).

Version 0.122.0 extends operation assurance to runtime GraphQL roots,
unregistered mutations under a default policy, Federation entity resolvers and
described custom roots. Upgrade ORM/macros together; see the
[root migration guide](../../MIGRATION.md#01220-operation-assurance-on-runtime-custom-and-federation-roots).

Version 0.121.0 makes schema stage application refuse destructive steps
unless `allow_destructive` is set, matching planned migrations. Upgrade
ORM/macros together; see the
[root migration guide](../../MIGRATION.md#01210-schema-stages-refuse-destructive-steps-by-default).

Version 0.120.0 fails closed when a GraphQL request reaches a PostgreSQL RLS
entity without `DbAuthContext`, reports runtime roles that bypass RLS, and
extends RLS to search documents and the change journal (GHSA-hr7v-hr83-2jj4,
GHSA-7gw2-974x-qhrh). Upgrade ORM/macros together; see the
[root migration guide](../../MIGRATION.md#01200-postgresql-rls-enforcement-and-orm-managed-table-coverage).

Version 0.119.0 orders PostgreSQL and MSSQL migration foreign keys around the
keys they reference, including cycles and self references. Upgrade runtime and
macros together; regenerate unapplied plans. See the [migration guide](../../MIGRATION.md#01190-foreign-key-dependency-ordering).

Version 0.118.0 makes `order_aggregate` count ordering count only related
rows the request may read, failing closed for policies SQL cannot express, and
rejects `order_aggregate` on relations with a `read_policy`
(GHSA-f7xj-6695-ww2q). See the
[root migration guide](../../MIGRATION.md#01180-authorized-relation-count-ordering).

Version 0.113.0 fixes SQLite internal-prefix introspection so user table
lookalikes remain visible to migrations. Upgrade ORM/macros together; see the
[root migration guide](../../MIGRATION.md#01130-sqlite-internal-name-introspection).

SQLite column/check/FK rebuilds preserve live DDL and row identity or refuse safely.

Version 0.112.0 keeps consumer fixture builds inside the caller’s `CARGO_TARGET_DIR/fixtures`, retaining workspace `target/fixtures` when unset. Upgrade ORM/macros together; no API or data migration is needed.

Version 0.111.0 corrects the MSSQL composite-key SDL regression assertion and adds CI execution coverage. Generated code and runtime behavior are unchanged; upgrade ORM/macros together. No data migration is needed.

Version 0.109.0 refreshes standalone fixture lockfiles for router 0.8.3.
Runtime and macro behavior are unchanged; no data migration is needed.

Version 0.108.0 aligns runtime and macros for composite unique migration steps.
See the [migration guide](../../MIGRATION.md#01080-composite-unique-migrations)
for exhaustive-match updates and duplicate-data handling.

In 0.277.0, to-one relations with server-only keys require `emit_fk = false`.
Static-to-runtime schema conversion and entity-driven schema validation and
migration planning also check this rule. See the
[migration guide](../../MIGRATION.md#disable-foreign-key-emission-for-server-only-relations-1082).

Version 0.107.0 records source/target predicate presence in static relation
metadata. Hand-built `RelationMetadata` literals require
`has_source_condition` and `has_target_condition`; derives populate them.
Both runtime conversion entry points refuse conditional relations because the
runtime IR cannot preserve their predicates. See the root migration guide.

ORM/macros 0.106.0 fixes SQLite migration preparation data loss: unproven
reserved rebuild tables are preserved with a diagnostic, and interrupted
transactional rebuilds recover through SQLite rollback. Upgrade both together.

Version 0.105.0 extends static readability protection to relation declarations.
Hand-built `RelationMetadata` literals require `is_readable`; derives set it.
Default runtime conversion refuses hidden relations, while trusted repository
conversion retains them behind the non-served marker. See the root migration guide.

Skipped delegated relations require proof of an exposed generated getter.
Handwritten complex output and unmounted wrappers fail closed; see the migration
guide for ownership and composition details.

Version 0.104.0 reports a macro-owned diagnostic for empty GraphQL order inputs. Add `#[sortable]` to a persisted field (for example the primary key); generated query and incoming relation contracts then remain consistent. See the [migration guide](../../MIGRATION.md#01030-to-01040-empty-order-input-diagnostic).

Version 0.103.0 retains static field readability in column metadata and refuses static-to-runtime conversion of unreadable columns. Rebuild derives together; hand-built metadata literals need `is_readable`. Runtime schema literals also need `repository_only: false`; the explicit trusted repository conversion sets this marker to true and runtime GraphQL refuses marked schemas. See the root migration guide. No data migration is needed.

Version 0.102.0 enforces append-only create field-write policies and shares committed-output entity/row read checks with ordinary creates. Missing declared providers fail closed; denied output does not undo a committed write. See the root migration guide for client and provider changes.

Version 0.102.0 fixes append-only composite-key creates and complete-key Changed events; no data migration is needed. See the root migration guide.

Version 0.99.0 revalidates the complete dependent-delete catalogue after hooks, before each prepared write and before commit. Catalogue drift refuses atomically; upgrade ORM/macros together. No data migration is needed.

Version 0.100.0 moves CacheSync authority termination to an independent jittered timer and adds separate subscriber/event callbacks. Event denials are silent; typed host failures end with continuity loss. Macros remain version-aligned with the runtime. See the root migration guide; no data migration is needed.

Version 0.98.0 rejects unreadable SimpleObject fields without an object skip, masks internal SQLx errors, and corrects generated singular descriptions. See the root migration guide; no data migration is needed. Readable relations require readable local/target keys and condition columns, proven across crates; unresolved columns or missing target metadata fail compilation. Generated Changed events require readable primary keys. `input_only` relation getters leave the SDL, and incompatible search/order declarations are compile errors; see the complete migration inventory.

Version 0.97.0 adds opt-in, bounded GraphQL dependent deletes on SQLite and PostgreSQL with single-column keys. Declare `dependent_deletes` on each participating entity and its declared deleting parents, then supply a bounded registry. No data migration is needed; see the root migration guide.

Version 0.96.0 bounds Changed operations to one root and requires admission on hand-built schemas. An independent jittered timer rechecks subscriber authority (30-second base; configurable 1–300 seconds): definite denial ends with FORBIDDEN, host failures with SUBSCRIPTION_CONTINUITY_LOST. Per-event denials remain silent. No data migration; see the root migration guide for configuration, client handling and timing limits.

Version 0.95.1 keeps in-memory SQLite schema and data across pooled connection replacement and makes release test coordination deterministic. Memory pools remain isolated unless the URL explicitly opts into `cache=shared`. No data migration is needed.

Version 0.95.0 adds opt-in runtime NodeId, managed versions and authorized keyed live subscriptions. Rust runtime collection literals need the two new optional fields; see the root migration guide. Existing serialized schemas and derived APIs are unchanged.

Version 0.95.0 also aligns searchable runtime list arguments in the semantic catalog with SDL.

Version 0.94.0 repairs backend test gating and native MSSQL CI coverage, and fixes paginated relation reads of SQL expression projections. No data migration is needed.
Version 0.94.0 documents the whole `NodeId`, managed-version and generated-relation declaration and pins it
with tests under default and Pascal-case names. `GraphQLRelations` without `#[graphql(complex)]` now reports one
compile error naming the fix; no data migration.
Version 0.94.0 masks source-bearing callback failures without a string `code` in generated
single-row mutations, matching bulk. Authored refusals retain their message and extensions.
See the root migration guide; no data migration is needed.
Version `0.94.0` adds shared exact receiver-purpose bindings and opt-in HTTP admission. Existing signed formats and generated SDL/catalogues are unchanged. No data migration is needed.

Version 0.93.0 documents `MutationContext::defer` as the after-commit callback and pins it with tests;
there is no API or behaviour change.

Version 0.93.0 runs write input transforms once per input row, including each
existing row in bulk updates, with independent outputs and atomic refusal.
Ordinary transaction writes report Repository; hook writes report InternalMutationHook.

Version 0.93.0 adds `mutation_shapes`, which selects the generated mutations an entity
exposes; omission changes nothing.

Version 0.93.0 delivers parent-authorized invalidations after child deletes (#290);
public delete provenance contains no child identity. No data migration is needed.

Version 0.92.0 runs post-commit notifications for GraphQL bulk writes and adds
`notify_on_error = "report"` for single-row success after notification failures.

Version 0.92.0 preserves application refusal messages and codes in generated bulk
write payloads, including denied fields. Bulk result SDL adds nullable `errorCode`.

Version 0.92.0 rejects generated policy-denied field writes by default.
Use `FieldPolicy::ignore_denied_field_write` to retain legacy omission for selected fields.
Version 0.92.0 uses RFC 3339 UTC implicit defaults for String timestamp fields;
integer timestamps retain epoch seconds. Existing defaults and rows are preserved.
See the [migration guide](../../MIGRATION.md#0911-to-0920-type-aware-implicit-timestamps).
Version 0.92.0 makes callback-denied to-one relations indistinguishable from absent targets and enforces relation-field read policies.
Version 0.92.0 binds keyset cursors to their entity and caller filter on every generated path; restart in-flight keyset paging.
See [keyset cursor binding](../../docs/reference/graphql-orm/pagination-migration.md#what-a-keyset-cursor-is-bound-to).

Version 0.92.0 adds opt-in authorized static collection filters with `#[relation(filter)]`.
Filtered keyset cursors are bound to caller-visible typed filter input; restart older filtered cursors.
See [related filters](../../docs/reference/graphql-orm/entities-and-relations.md#authorized-collection-filters).
Version 0.92.0 adds validated private-column and NULL-preserving negated read predicates.

Version 0.89.0 adds full-text search to runtime collections: an IR declaration, managed storage with
readiness and a resumable backfill, write maintenance, and a ranked runtime GraphQL `search` argument.
See [runtime search](../../docs/reference/graphql-orm/runtime-search.md).

Version 0.87.0 serves every managed record version as the fixed `RecordVersion: Int!` field as
well, and records record versions in the semantic catalogue (graphql-orm-operation-catalog 0.7.0).
See the [migration notes](../../MIGRATION.md#0860-to-0870-recordversion-and-catalogue-record-versions).

Version 0.86.0 adds the opt-in global record identity `#[graphql_entity(node_id)]` (`NodeId: ID!`
plus a resolvable `@key(fields: "NodeId")`), which graphql-orm-router 0.8.0 serves through
`node(NodeId)` and `nodes(NodeIds)`. No migration is needed.

Version 0.85.0 adds an optional `Keys` list to generated `<Entity>Changed` subscriptions, bounded
by `Database::subscription_key_limit()` (default 500). No migration is needed.

Version 0.84.0 adds managed record versions (`#[graphql_orm(version = "managed")]`), advanced by
every generated write, and an optional `ExpectedVersion` on generated update and delete. Bare
`version` fields are unchanged. No migration is needed.

Version 0.82.0 includes shareable aggregate result objects in federation SDL,
allowing two aggregate-enabled subgraphs to compose. No stored-data migration or
aggregate-policy change is required. See the
[aggregate migration](../../MIGRATION.md#0810-to-0820-shareable-aggregate-result-objects).

Version 0.82.0 adds opt-in `int64` static filters with native `i64` operands,
`Signed64` wire coercion and exact typed metadata. Existing `number` filters
remain 32-bit. See the [signed64 migration](../../MIGRATION.md#0810-to-0820-exact-static-signed64-filters).

Version 0.82.0 allows generated upward Changed hooks to cross Rust crate
boundaries for public entities. Repository-only hooks remain private; current
subscriber operation authority is checked independently at every source/hop,
including after serialization. Transaction/provenance semantics are retained. See the
[cross-crate migration](../../MIGRATION.md#0810-to-0820-generated-cross-crate-upward-changed-hooks).

Version 0.81.1 adds `RuntimeReadAuthority::release_mutation_result`, which lets a host
withhold a committed mutation's record (`record: null`, no error) from a caller who may
not view it. The default keeps the previous behaviour; no migration is needed.

Version 0.81.0 adds host-supplied runtime actor stamps (`RuntimeField::auto_actor`), written
from the write grant's actor (`RuntimeWriteGrant::with_actor`). See the
[migration guide](../../MIGRATION.md#0800-to-0810-runtime-actor-stamps).

Version 0.80.0 emits canonical typed filter contracts for the actual static
filter implementations, including `notIn`, similarity, date structures and
spatial predicates. Runtime metadata likewise describes its actual operator
surface. Upgrade runtime and macros together with operation catalog 0.6.0;
see the [wire-3 migration](../../MIGRATION.md#0780-to-0800-canonical-typed-filter-contracts).
No resolver policy, GraphQL filter SDL or database format changes.

Version 0.79.0 disables incidental async-graphql defaults while retaining
loaders, UUID, Decimal and explicit runtime GraphQL. This changes optional
reexport symbols and `UploadValue.content`; see the
[feature contract](../../docs/reference/graphql-features.md) and
[migration guide](../../MIGRATION.md#0780-to-0790-explicit-graphql-features).

Version 0.78.0 lets runtime GraphQL mutation payloads select to-many and many-to-many
relation pages. See the
[migration guide](../../MIGRATION.md#0770-to-0780-to-many-relations-in-mutation-payloads).

Version 0.77.0 backs up runtime `DateTime` columns (`BackupValueKind::DateTime`, now
`#[non_exhaustive]`), restores self-reference cycles, and adds `Database::database_identity()`. See
the [migration guide](../../MIGRATION.md#0760-to-0770-date-time-backups-and-self-reference-cycles).

Version 0.76.0 delimits reserved-word and irregular identifiers in generated SQL, so a
table or column named `order`, `join` or `select` works. See the
[migration guide](../../MIGRATION.md#0750-to-0760-delimited-reserved-word-identifiers).

Version 0.75.0 adds server-managed runtime timestamps (`RuntimeField::auto_timestamp`:
`OnCreate`, `OnCreateAndUpdate`). See the
[migration guide](../../MIGRATION.md#0740-to-0750-automatic-runtime-timestamps).

Version 0.74.0 bounds generated index names to PostgreSQL's 63-byte identifier
limit and refuses PostgreSQL plans that would truncate a declared name. See the
[migration guide](../../MIGRATION.md#0730-to-0740-bounded-postgresql-identifiers).

Version 0.73.0 lets runtime creates and updates carry many-to-many link changes in the same
transaction (`RuntimeMutationRequest::with_link_change`, opt-in GraphQL `links`). See the
[migration guide](../../MIGRATION.md#0720-to-0730-atomic-link-changes-in-writes).

Version 0.71.0 backs up composite-key tables and describes the link tables of many-to-many
relations (`join_table_backup_descriptors`). See the
[migration guide](../../MIGRATION.md#0701-to-0710-composite-key-backups-and-link-tables).

Version 0.70.1 drops a replaced foreign key before adding its replacement, so a changed delete
policy applies on PostgreSQL. See the
[migration guide](../../MIGRATION.md#0700-to-0701-foreign-key-replacement-order).

Version 0.70.0 refuses hidden and missing link targets with a uniform `denied`
before any write; a missing target no longer yields `constraint_violation`. See
the [migration guide](../../MIGRATION.md#0690-to-0700-uniform-refusal-of-hidden-and-missing-link-targets).

Version 0.69.0 adds many-to-many runtime relations: ORM-owned link tables,
batched join reads and authorized link writes. See the
[migration guide](../../MIGRATION.md#0680-to-0690-many-to-many-runtime-relations).

Version 0.68.0 adds validated, fingerprinted runtime collection label fields and
publishes them in the semantic catalogue. Rust struct literals of
`RuntimeCollection` need the new member; see the
[migration guide](../../MIGRATION.md#0670-to-0680-runtime-collection-label-fields).

Version 0.67.0 adds opt-in runtime relation filters (correlated `EXISTS` with
the target grant inside) and to-one relation selections in runtime mutation
payloads. See the
[migration guide](../../MIGRATION.md#0660-to-0670-runtime-relation-filters-and-payload-relations).

Version 0.66.0 lets runtime deletes opt in to authorized, ORM-performed
`Cascade`/`SetNull` dependent changes. See the
[migration guide](../../MIGRATION.md#0650-to-0660-opt-in-runtime-cascade-and-set-null-deletes).

Version 0.65.0 adds `#[graphql_policy_object]` to enforce current scalar field
policies on `SimpleObject` entities that use generated complex relations. Add
the attribute before the derives; existing relations and guards are preserved.
See the [migration guide](../../MIGRATION.md#0641-to-0650-scalar-policies-with-generated-relations).

Version 0.64.1 classifies SQLite foreign-key `RESTRICT` refusals as constraint
violations, matching PostgreSQL. See the
[migration guide](../../MIGRATION.md#0640-to-0641-sqlite-restrict-refusal-classification).

Generated keyset reads can order by sortable portable Decimal fields and
resume with exact values. See
[Decimal keyset ordering](../../docs/reference/graphql-orm/pagination-migration.md#decimal-keyset-ordering).

Version 0.62.0 adds optional typed runtime `orderBy` to generated keyset queries.
The scalar-only input, complete primary-key suffix, order-bound cursor and current
field authorization are described in the
[migration guide](../../MIGRATION.md#0610-to-0620-runtime-keyset-ordering).

Generated Changed delivery prepares the selected snapshot before yielding a
stream item. Late scalar refusals and policy errors, including nullable fields,
discard the entire event and private diagnostics without an error frame. A
later authorized event starts with clean response errors. After successful
serialization, delivery rechecks current source, target, key and selected-field
authority before yielding the prepared value.

Version 0.64.0 generates complete composite-key and read-only projection change
subscriptions independently of mutation exposure. Read-only and composite
`GraphQLOperations` entities derive both serde traits for their observer events. See the
[migration guide](../../MIGRATION.md#0630-to-0640-composite-and-read-only-changed).

Version 0.63.0 resolves generated upward propagation using complete relation
from/to tuples and revalidates the current mapping at release. See the
[migration guide](../../MIGRATION.md#0620-to-0630-propagation-relation-tuples).

Version 0.61.0 adds an optional typed `key` argument to generated single-primary-key
change subscriptions, preserving current authorization and action filtering. See the
[migration guide](../../MIGRATION.md#0600-to-0610-subscription-primary-key-selection).

Version 0.60.0 adds explicit generated query-shape selection for controlled
coexistence with recorded legacy roots. Defaults are unchanged; see the
[migration guide](../../MIGRATION.md#0590-to-0600-generated-query-shape-selection).

Version 0.58.0 extends explicit host-owned timestamps to public entities and String
values without replacing source timestamps with the mutation clock. See the
[migration guide](../../MIGRATION.md#0570-to-0580-public-host-owned-timestamps).

GraphQL-private configured ordering fields remain unavailable even when
`read = true` or `order = true` is explicitly set. Repository field policy and
permitted repository pagination retain their independent behavior.

Configured keyset cursors require current read authority for every order field
and complete primary-key suffix, even for cursor-only selections. Checks run
before queries and again against returned rows. Private, skipped or transformed
GraphQL order fields fail closed; repository field policy remains independent.

Version 0.59.0 supports static keyset reads with a complete composite-primary-key
tiebreaker tuple. Schema ownership and write posture are unchanged. See the
[migration guide](../../MIGRATION.md#0580-to-0590-composite-primary-key-keysets).

Version 0.57.0 adds exact SQL Server `MONEY` typed reads through
`#[graphql_orm(mssql_money)]`. The generated read projection casts the native
column to `DECIMAL(19,4)` under its original alias before decoding; ordinary
portable decimals retain their precision-18 limit. See the
[SQL Server reference](../../docs/reference/graphql-orm/mssql.md) and
[migration guide](../../MIGRATION.md#0560-to-0570-exact-sql-server-money-reads).

Version 0.56.0 adds runtime descriptions, classification and export with a runtime
semantic catalogue, and an exact runtime decimal kind; see the
[workspace migration](../../MIGRATION.md#0551-to-0560-runtime-descriptions-and-exact-decimals).
Macro output is unchanged.

Version 0.55.1 refreshes the backend-coexistence fixture lock for graphql-orm-ai
0.109.0. Source, public API, generated code, SDL and persistence are unchanged.

Version 0.55.0 pairs runtime/macros for typed runtime literal defaults, semantic field
formats and reviewed runtime GraphQL projections; see the
[workspace migration](../../MIGRATION.md#0540-to-0550-typed-literal-defaults-and-semantic-field-formats).

Version 0.54.1 pairs the runtime/macros with the reviewed Auth 0.22.1 signed
role-catalogue correction. Generated code, SDL and persistence are unchanged.
Adopt one coordinated published workspace/Auth source; see the
[workspace migration](../../MIGRATION.md#signed-role-catalogue-transport-bound).

Version 0.54.0 pairs runtime/macros for durable cache refresh coordination.
Generated status-entity subscriptions retain post-commit current authorization;
clients reconcile initial/query races and refetch after reconnect or gaps. See
[cache synchronization](../../docs/reference/graphql-orm/cache-sync.md).

Version 0.53.0 aligns ORM/macros for post-await current-authority revalidation
and owned custom release checks. Policies remain read-only admission callbacks;
resource ownership, deleted-preimage and commit fences remain host-owned. No
generated code, SDL or schema migration is added. See
[the bridge guide](../../docs/reference/graphql-orm/agql-auth-bridge.md).


Version 0.52.0 adds explicitly selected native Rust 1.98.1 owned replay evidence.
Historical entry points retain exact qualified 1.97.1 behavior. The two recipes
preserve compiler-native hashes and have separate admission; format 1, default-off
features, generated code and dependencies are unchanged. Upgrade ORM/macros
together; see the [migration guide](../../MIGRATION.md#0510-to-0520-explicit-native-rust-1981-replay-recipe).

Version 0.51.0 adds the runtime's default-off `owned-planning-replay` capability.
Upgrade ORM/macros together; generated code is unchanged. Explicit capture retains
complete sensitive schema evidence; offline verification returns passive facts.
See the [replay contract](../../docs/reference/graphql-orm/owned-planning-replay.md).

Version 0.50.2 aligns the paired runtime/macros release with published
`agql-auth` `v0.21.3`, retaining the same reviewed Auth commit. That release
required direct Auth dependencies to use the same tag and resolve one Auth
source in the lockfile. No runtime behavior, generated code or schema migration
is added. See [source alignment](../../MIGRATION.md#0501-to-0502-published-auth-source-alignment).

Version 0.50.1 adds checked original filter intent and conservative offline
runtime-record matching in the core runtime. Upgrade ORM/macros together; no
stored-data or schema migration is required. Matching does not authorize a row,
prove snapshot provenance or establish native RLS for a deleted record. See
[the filter migration guide](../../MIGRATION.md#0490-to-0500-checked-filter-intent-and-offline-matching).

The paired 0.48.3 release rejects unsupported PostgreSQL column constraint-flag
or spatial-metadata-only alterations before managed target DDL/history rows.
Legacy staged planning may initialize empty bookkeeping; direct/owned paths
reject before runtime preparation. Infallible previews remain structural views;
see the root migration guide for the supported boundary.

PostgreSQL migration default alterations are corrected in the paired 0.48.2
runtime/macros release: future omitted-value inserts use the changed default;
existing rows and recorded migration history are not rewritten. See the root
migration guide for guarded repair of previously incomplete applications.

`graphql-orm` turns annotated Rust structs into typed database metadata,
`async-graphql` objects, query/filter/order inputs, and—when requested—CRUD
resolver types. It supports managed SQLite and PostgreSQL schemas plus
read-only or deliberately `ExternalWritable` SQL Server integration for
externally owned tables.

Version 0.48.1 fixes PostgreSQL TEXT literal-default replanning and owned runtime
certification while retaining physical hashes, migration history and timestamp
contracts. See the [migration guide](../../MIGRATION.md).

It is not a database server, migration runner, HTTP framework, authorization
system, or a promise that a generated field is safe to expose. Applications
own connection lifecycle, schema-application decisions, request identity,
field/row policy, and HTTP transport.

Version 0.46.0 requires explicit finite scan budgets for generated residual-policy
offset lists and all generated fallback search, including database-RLS-only
deployments without a RowPolicy. Exact counts are returned only when
scanning completes; missing/exhausted budgets fail closed without partial data.
See the [bounded read migration](../../MIGRATION.md#0450-to-0460-bounded-protected-offset-and-search-reads)
for configuration and AI/tool consumer error handling.

Version 0.45.0 rechecks generated subscription authorization for each event,
releases current authorized live rows and requires bounded source provenance.
Denied fields/rows and missing proofs suppress the whole event, including
metadata. Deleted snapshots additionally require explicit default-deny
`RowPolicy::can_read_deleted_preimage` opt-in. A missing provider or ordinary read
permission alone does not authorize them, including under database RLS.
See the [subscription migration](../../MIGRATION.md#0441-to-0450-subscriptions-authorize-each-release)
for deleted preimages, raw event observers, propagation limits and action filters.

Version 0.337.0 also invalidates the former parent when an update moves a
child away from a propagated relation target, on every generated update path,
only after commit. The former parent's invalidation requires current source and
parent authority and the default-deny `RowPolicy::can_read_relation_transition`
opt-in, which receives the transaction-issued `RelationTransition`. See
[committed relation transitions](../../docs/reference/graphql-orm/entities-and-relations.md#committed-relation-transitions)
and the [0.337.0 migration](../../MIGRATION.md#03370-relation-scoped-read-predicates-and-committed-relation-transition-invalidation-248-255).

## Install from Git

Find the package manifest in the
[workspace package inventory](../../docs/reference/workspace-packages.md)
and the released version and source revision in the
[workspace release manifest](../../docs/operations/release/process.md#release-identities).

Packages are distributed from this repository at reviewed full revisions. Pin
the runtime and disable the default SQLite feature when selecting another
backend:

```toml
[dependencies]
graphql-orm = { git = "https://github.com/Dastari/graphql-orm.git", rev = "<reviewed-full-40-character-commit-sha>", default-features = false, features = ["sqlite"] }
```

If you depend directly on `agql-auth`, use the same Git URL and tag as the
reviewed workspace revision's [Cargo.toml](../../Cargo.toml). Refresh your
lockfile and verify that it resolves one Auth source. The workspace release
manifest records the locked Auth commit.

This unpublished package has no docs.rs release. Use this Git README and the
repository reference, or build matching local rustdoc with
`cargo doc -p graphql-orm --no-deps`.

| Feature | Enables | Important limit |
| --- | --- | --- |
| `sqlite` (default) | SQLx SQLite, Tokio runtime, migrations, GeoJSON spatial support | spatial predicates run in Rust; no SQLite spatial index is created |
| `postgres` | SQLx PostgreSQL + Rustls, migrations, native PostGIS/FTS paths | requires a PostgreSQL deployment and compatible extensions for spatial use; for your own pools with `sslmode=verify-ca`, [install a rustls provider](../../docs/reference/graphql-orm/backends.md#sslmodeverify-ca-with-two-rustls-providers) |
| `postgres-hybrid-tls` | the `postgres` backend with hybrid post-quantum TLS key exchange through `aws-lc-rs` | select it instead of `postgres`, never with it; needs server support; [reference](../../docs/reference/graphql-orm/backends.md#opting-in-on-postgresql) |
| `mssql` | Tiberius SQL Server with native TLS | compatibility constructors remain physically read-only; no managed migrations, backup/restore, search maintenance, or runtime-schema row decoding |
| `mssql-rustls` | Tiberius SQL Server with `rustls` + `ring` (no `aws-lc-sys`, `openssl-sys`, or `native-tls`) | same SQL Server capabilities and limits as `mssql`; honors `CryptoProvider::install_default()`; default trust caches OS CA roots and returns a TLS error if none are installed (or use `trust_cert_ca(..)`) |
| `change-journal` | change-journal API surface | does not itself configure a journal |
| `auth-agql` | one-way `agql-auth` bridge | does not install authentication or grant scopes |
| `receiver-admission` | exact delegated HTTP query admission; enables `auth-agql` | requires registered contracts and authoritative host adapters; [reference](../../docs/reference/receiver-admission.md) |
| `router-protocol` | project-neutral generated operation export | does not run a router |

GraphQL naming is not a feature: the `GRAPHQL_ORM_RESOLVER_CASE`,
`GRAPHQL_ORM_ARGUMENT_CASE` and `GRAPHQL_ORM_FIELD_CASE` environment variables
select it per build; see
[naming configuration](../../docs/reference/graphql-orm/macros-and-attributes.md#naming-configuration).
In a multi-backend dependency graph, select `backend = "sqlite" | "postgres" |
"mssql"` on each entity and in `schema_roots!`.

For SQL Server with rustls, set `default-features = false` and use
`features = ["mssql-rustls"]`. `mssql-rustls` uses `rustls` with `ring`
(honoring any process-installed `CryptoProvider::install_default()`), pulls no
`aws-lc-rs`, `aws-lc-sys`, `async-native-tls`, `native-tls`, or `openssl-sys`,
and under default trust caches system CA certificates and returns a TLS error
(without panicking) if none are installed (or use `trust_cert_ca(..)`). Select
exactly one SQL Server TLS feature across the dependency graph because Cargo
unifies features and Tiberius requires a single TLS implementation. The backend
name in macros is `"mssql"` with either feature.

`_mssql` is an internal shared feature used to gate SQL Server backend code
inside `graphql-orm` (`cfg(feature = "_mssql")`). Do not enable `_mssql`
directly in application manifests (selecting `_mssql` without `mssql` or
`mssql-rustls` fails at compile time); new SQL Server code inside `graphql-orm`
should gate on `cfg(feature = "_mssql")` rather than `cfg(feature = "mssql")`.

`postgres-hybrid-tls` compiles everything that `postgres` does: the build script
turns on `cfg(feature = "postgres")` for it, so PostgreSQL code gates on
`feature = "postgres"` alone. `_postgres` only shares the Cargo dependencies of
the two selections; do not enable it directly.

Companion capabilities remain separate packages rather than core features.
Depending on `graphql-orm` does not compile or link `graphql-orm-ai`,
`graphql-orm-storage`, `graphql-orm-backup`, or `graphql-orm-router`; add only
the companion crates an application uses. For the core crate itself, set
`default-features = false` and enable one database backend plus only the
optional bridges needed by the application.

Generated update, delete, predicate-write, and upsert helpers keep the
authoritative preimage, row/field policy, input transformation, hooks, and DML
on one pinned transaction. Predicate writes materialize the authorized primary
keys and never re-run a broad predicate after authorization. Top-level upserts
select `TransactionMode::StateMachine` automatically; an upsert composed inside
`Database::transaction` must explicitly select that mode so an absent-key
decision is fenced across every backend. See [runtime writes and repository
operations](../../docs/reference/graphql-orm/runtime-and-writes.md#repository-helpers).

### SQLite no-wait transactions

Use `try_state_machine_transaction` on `Database<SqliteBackend>` when a
decision made before the transaction should be refreshed if the writer
is busy. The callback takes the same boxed future as `transaction`.
`TryTransactionOutcome` is in the prelude.

```rust,ignore
let decision = prepare_decision().await?;
match db.try_state_machine_transaction(move |tx| {
    Box::pin(async move { apply_decision(tx, decision).await })
}).await? {
    TryTransactionOutcome::Committed(value) => use_result(value),
    TryTransactionOutcome::Contended => schedule_fresh_decision(),
}
```

The runner reuses an idle connection or opens one if the pool has room.
A fully checked-out pool returns `Contended` immediately. During pool growth,
checkout has a 100 ms limit or the shorter pool timeout. This includes setup
and `after_connect`, plus any wait behind another caller's transaction if it
takes the last slot. A timeout returns `Contended` and abandons setup. If
setup always exceeds the limit, retries will never open a connection.
See the [migration guide](../../MIGRATION.md#sqlite-no-wait-state-machine-transactions-1651)
for SQLx hook behavior.

ORM-owned SQLite reads, mutations and transactions return clean pool slots
before they finish. Raw `db.pool()` checkouts return asynchronously on drop,
and yielding is not enough because SQLx's return ping runs on SQLite's worker
thread. On a single-connection pool such as `Database::connect_sqlite("sqlite::memory:")`,
explicitly acquire the raw connection and call
`PoolConnection::return_to_pool().await` before an immediate
`try_state_machine_transaction`.

`Contended` means checkout was unavailable or timed out, or SQLite refused
`BEGIN IMMEDIATE` with a busy or locked result. The callback never ran and
nothing was written. The ORM never retries the callback. A closed pool and
failures after entry, including busy errors, return `Err(TransactionError)`.

SQLite's original `busy_timeout` applies again before the callback runs.
The usual mutation hooks, rollback, change journal and post-commit actions
apply. A `TransactionObserver` sees contention as `BeginFailed` with
`PoolTimeout` or `LockTimeout` and no hold duration. Ordinary
`transaction(TransactionMode::StateMachine, ...)` still waits.

### Immutable create receipts

Use `create_acknowledge = true` when a retry should return the **current**
readable row at a stable key. That hook runs after input transformation,
requires the row to exist and re-reads it by key after commit. A position in
a collection can now name a different row. For an immutable operation
result, opt a standalone generated create into `create_receipt`. The two
options are mutually exclusive. Nested creates cannot use either option.

For example, a host that manages its own journal can declare the following
on a composite-key entity. Here `Journal` is a host service, `Attempt` is
an input object holding the operation token, and `Receipt` contains only
fields the caller may see together.

```rust,ignore
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    table = "lines", plural = "Lines", default_sort = "batch_no ASC",
    auth = "required", mutation_shapes = "create,update,delete",
    transient_input(type = "Attempt", on = "create", name = "attempt"),
    create_receipt = "Receipt"
)]
struct Line {
    #[primary_key]
    #[sortable]
    batch_no: String,
    #[primary_key]
    line_no: i32,
    note: String,
}

#[derive(async_graphql::SimpleObject)]
struct Receipt {
    confirmation: String,
}

impl CreateReceipt<Line, CreateLineInput> for Receipt {
    async fn lookup(ctx: &async_graphql::Context<'_>, tx: &mut MutationContext<'_>,
                    input: &CreateLineInput) -> async_graphql::Result<Option<Self>> {
        ctx.data::<Journal>()?.lookup_exact(ctx, tx, input).await
    }

    async fn record(ctx: &async_graphql::Context<'_>, tx: &mut MutationContext<'_>,
                    input: &CreateLineInput, row: &Line) -> async_graphql::Result<Self> {
        ctx.data::<Journal>()?.insert_once(ctx, tx, input, row).await
    }

    async fn authorize_read(&self, ctx: &async_graphql::Context<'_>,
                            input: &CreateLineInput) -> async_graphql::Result<()> {
        ctx.data::<Journal>()?.require_current_access(ctx, input, self).await
    }
}
```

```graphql
mutation {
  createLine(input: {batchNo: "B", lineNo: 1, note: "first"}, attempt: {token: "t1"}) {
    receipt { confirmation }
    replayed
  }
}
```

The create result contains no entity. The same receipt type is used for
both outcomes. Other operations keep their usual result types.

1. Each alias goes through request validation, resolver authorization,
   entity admission and original input checks. Optional SQLite preparation
   still runs once before checkout and retains its guard through transaction
   completion. The ORM opens a state-machine transaction, attaches transient
   input and checks field write policy on the original input. A denial,
   including one normally ignored, refuses lookup. On a fresh create, field
   checks run again after transformation.
2. In `lookup`, read the application journal in the supplied transaction.
   Bind `tx.transient_input::<Attempt>()` to the authenticated principal,
   tenant, operation, original input and all material transient values.
   Verify exact equality even under permissive database collations. Return
   `Ok(None)` only for a new request. Reject mismatched, revoked, expired,
   ambiguous or pending evidence with `Err`. Keep lookup and preparation
   free of external effects. Never use a request-wide variable for a receipt.
3. For an authorized hit, return the stored receipt. The ORM rolls back
   the lookup transaction and skips transforms, entity reads, writes,
   mutation hooks, events and notifications. No current row is needed.
4. For a miss, the usual transactional transform, insert, post-image policy
   and hooks run. In `record`, persist the original binding and receipt
   atomically with that write. Use a unique constraint and suitable locking
   for concurrent requests. A conflict must fail the transaction. The ORM
   returns a fresh result only after successful commit. An unknown commit
   requires reconciliation against the journal.
5. After transaction completion, `authorize_read` must check current access
   to every disclosed field independently of entity read permission.
   Receipt callback errors become fixed refusals. A denial after commit
   withholds the receipt and cannot undo that write. Only a fresh, authorized
   result reaches `notify_with`.

See the [executable SQLite and SQL Server example](tests/support/create_receipt.rs)
for an application table, request binding and rollback tests.

### External SQL Server create receipts

Use `external_create_receipt = "Receipt"` on a standalone generated SQL
Server create when the host owns a separate journal and cannot change the
target schema. This replaces that create's result with `receipt` and
`replayed`. It cannot be combined with nested creates, `create_acknowledge`
or `create_receipt`. The [same-store contract](#immutable-create-receipts)
still requires the journal entry and target write to commit together.

The [working example](tests/mssql_owned_writes/external_receipt.rs) implements
`ExternalCreateReceipt<Line, CreateLineInput, Attempt>` and registers a
mutation hook. Its in-memory map models an external journal for testing.
In production use durable, serialized host transactions across all workers.
There is no distributed commit or automatic retry.

1. The ORM validates the request and bounded transient argument, checks
   authentication, scopes, assurance, entity access and original field
   policy, including denials normally ignored. In `admit`, authorize the
   operation and transient input before looking up the key. Bind the verified
   principal, tenant, operation, original arguments and all material transient
   values exactly. Protect sensitive bindings and receipts in storage and
   logs. With no transient argument, omit the third type parameter.
2. Serialize by operation key. Return `Replay(receipt)` only for an exact
   finalized match. Reject conflicts, pending claims, expired evidence and
   denials with an error. Replay skips target checkout, transforms, mutation
   hooks, events and notifications. Keep host policies and receipt resolvers
   independent of SQL Server for offline replay.
3. For a new operation durably record a pending claim **before** returning
   `Claimed(state)`. Use owned, invocation-local state for a serialization
   guard and receipt data. The normal create rechecks transformed fields.
   In the transactional After hook, borrow `tx.external_create_claim::<Claim>()`
   and capture the original result, for example in a `OnceLock`. Only the
   original create's Before and After hooks can borrow this claim. Nested
   hooks receive `None`. Avoid external I/O under target locks. The separate
   [commit gate](../../docs/reference/graphql-orm/runtime-and-writes.md#sql-server-commit-gates)
   remains a transaction-owner decision immediately before submission.
4. Only after acknowledged commit and connection release, the ORM emits
   queued events and calls `finalize` as the first deferred action. Persist
   and return the immutable receipt. Failure withholds the result and
   notification. The committed row and events remain. On both paths,
   `authorize_read` must independently check current access to every receipt
   field. Journal callback errors yield fixed refusals. Only a fresh,
   authorized result reaches `notify_with`.

The nonblocking `completed` callback observes the following local evidence
as the claim drops. It may run on a detached task. It must never panic or
perform I/O.

| Evidence | Meaning |
| --- | --- |
| `NotSubmitted` | The ORM submitted no COMMIT. Statements may have run and locks may remain. This does not confirm a rollback. |
| `RolledBack` | The server confirmed that it rolled back the transaction this create began. |
| `Indeterminate` | The row may be committed. Either COMMIT was submitted without an acknowledgement, or the server did not confirm that the transaction that ended is the one this create began. |
| `Acknowledged` | The server acknowledged the commit of the transaction this create began. Local finalization is unconfirmed. |
| `Finalized` | Both that commit and host finalization were confirmed. |

The ORM compares SQL Server's id of the transaction at the start of the create
with its id at the end. An insert trigger that commits or rolls back, a deadlock
or an error under `SET XACT_ABORT ON` ends the transaction early, and the
session then no longer shows how. SQL Server turns that setting on inside
triggers, so a `THROW` or a constraint violation in a trigger counts too. Such a
create is refused and reported as `Indeterminate`, so look the row up before you release its
claim. Do the same for `NotSubmitted`: a trigger may have committed the row
before a timeout. If a trigger also began another transaction, the create is
refused even though the server raised no error, and the claim is not finalized,
but the writes of both transactions can still be committed. SQL Server before 2016 has no
transaction ids: creates still work there and their claims are finalized, but
the evidence is never better than `Indeterminate`.

Cancellation during commit or finalization can leave work running. Use
`Database::drain_detached_writes` before orderly shutdown. Process loss can
prevent any callback, including during admission or between stores. Keep
unresolved claims blocked until the host reconciles them using independent
evidence. A mutable row key, timeout or missing response cannot establish
the outcome. Retain bindings and receipts for the full replay window and
prevent expired keys from silently becoming new operations.

#### Supervising a fresh external create

The generated create owns the transaction. To supervise it, implement either
or both optional methods on `ExternalCreateReceipt`. The defaults install no
gate and allow the transaction to proceed. Neither method runs on replay.

```rust,ignore
fn commit_gate(claim: &Claim) -> async_graphql::Result<Option<ExternalCreateCommitGate>> {
    let reservation = claim.reservation.clone();
    let supervisor = claim.supervisor.clone();
    Ok(Some(ExternalCreateCommitGate::new(
        move || reservation.try_acquire(),
        move |watch| supervisor.try_send(watch).map_err(|_| "watch handoff failed".into()),
    )))
}

async fn before_commit(claim: &Claim) -> async_graphql::Result<()> {
    claim.check_current_revision().await
}
```

1. After checkout, the ORM installs the gate and hands the watch to the
   host before input transforms, hooks and event staging. Deliver it to an
   independent supervisor, keyed to this invocation. Return an error if
   preparation or transfer fails. The ORM requests rollback and refuses the
   operation. Hooks still cannot install or replace a gate.
2. After successful transactional work, `before_commit` can perform a
   bounded asynchronous check. Failure requests rollback. The connection
   and locks are still held, so avoid waits on the same pool and do not
   finalize the journal here.
3. After any waits and transaction checks, the synchronous decision must
   recheck the reservation and return an owned permit or `None`. Keep it
   free of I/O. The ORM hands commit to the driver without another await.
   The permit lives through driver completion or disposal.

Read the [watch status](../../docs/reference/graphql-orm/runtime-and-writes.md#sql-server-commit-gates)
and `ExternalCreateOutcome` separately. A prevented submission can accompany
`NotSubmitted`, a confirmed `RolledBack` or `Indeterminate`. An acknowledged
target commit can accompany either `Acknowledged` or `Finalized`. For
example, dropping the caller after admission can leave the watch in
`InFlight` while the driver finishes and the journal still needs attention.

### SQLite create preparation

Use `transient_input(type = "Review", on = "create", prepare_create = "prepare")`
on a standalone SQLite entity when other writers take an application lock
before the SQLite writer. The ordinary transient transform runs inside
the transaction, and transaction extensions end before commit. Neither
provides this lock lifetime.

For an entity named `Note`, a host can return a private decision that owns
its guard. Here `Reviews` is a host service in GraphQL context data.

```rust,ignore
async fn prepare(
    ctx: &async_graphql::Context<'_>,
    input: &CreateNoteInput,
    review: &Review,
) -> async_graphql::Result<Decision> {
    let reviews = ctx.data::<Reviews>()?;
    let guard = reviews.lock(&input.id).await?;
    let approval = reviews.validate(input, review).await?;
    Ok(Decision { guard, approval })
}

// In the Note create Before hook, with the SQLite writer held:
let decision = tx.create_preparation::<Decision>()
    .ok_or_else(|| OrmPublicError::forbidden().into_graphql_error())?;
if !decision.approval.is_current_for(event) {
    return Err(OrmPublicError::forbidden().into_graphql_error());
}
```

With `required = false` the last parameter is `Option<&Review>`. The
callback runs even when the argument is absent. It receives the original
create input before transforms and field checks. It runs once per root
invocation, including each alias, after request and entity admission and
before pool checkout. A callback error becomes a fixed `FORBIDDEN` response.
Keep preparation repeatable and defer irreversible effects until commit.

On success the resolver acquires `BEGIN IMMEDIATE` before the normal
transactional transform, field checks and hooks. The
[no-wait marker](#sqlite-no-wait-generated-mutations) still applies to
checkout and writer acquisition. It puts no deadline on preparation.
Recheck expiry and the actual write in the hook, since the input may have
changed and acquisition may have taken time.

The result must be owned, `Send + Sync + 'static`. Only this create's
outer `Before` and `After` hooks can borrow it by type. The lease keeps it
through commit or rollback. Cancellation during preparation drops the
callback future. Once SQLite is working, cancellation can leave cleanup
or a submitted commit running. The guard follows that work to completion.
You can drop the request outside Tokio. Keep the runtime that polled the
request running until cleanup finishes.
The ORM never serializes the preparation or adds it to a row, change event,
journal, log or GraphQL result. Keep private values out of host logs,
public errors and row assignments too. Other writes retain their existing
behavior. Nested creates and other backends reject this option.

### SQLite no-wait generated mutations

For short-lived admission decisions, put `SqliteMutationNoWait` in request
data. Use a document with exactly one top-level mutation field, including
after fragment expansion. Keep the original response in process.

```rust,ignore
use graphql_orm::prelude::{SqliteMutationContention, SqliteMutationNoWait};

let request = async_graphql::Request::new(single_field_document)
    .data(current_authority)
    .data(SqliteMutationNoWait);
let response = schema.execute(request).await;
if let [error] = response.errors.as_slice() {
    match SqliteMutationContention::from_error(error) {
        Some(SqliteMutationContention::Pool) => report_pool_pressure(),
        Some(SqliteMutationContention::Writer) => report_writer_pressure(),
        None => handle_execution_error(error),
    }
}
```

Each generated SQLite field that owns its transaction tries to check out
a connection and take the writer with `BEGIN IMMEDIATE`. This includes bulk
updates and deletes. The [checkout budget and pool caveats](../../MIGRATION.md#sqlite-no-wait-state-machine-transactions-1651)
apply. The original timeout is restored before transaction hooks. Ordinary
policy, journal, rollback, observer and post-commit behavior still applies.
Repository writes, other backends and requests without the marker are unchanged.

Contention produces a field error with `SERVICE_UNAVAILABLE` and
`extensions.sqliteMutationContention` set to `pool` or `writer`. With outcome
reporting enabled the outcome is `refused`. Only the typed server result
above identifies this boundary. A code, extension or message alone can also
come from a callback. Closed pools, errors after entry, cancellation and
uncertain commits give no such assurance.

The field ran no transaction hooks and made no transaction writes on
contention. Authentication, entity admission and input callbacks may already
have run. Make those steps repeatable or deduplicate their side effects
before attempting a fresh request. Refresh the principal and decision
outside the writer. Never replay sibling fields or an entire batch. The
ORM performs no automatic retry.

### Host timestamps with `time`

Add `"time"` to the ORM dependency's features alongside your backend (for
example, `features = ["postgres", "time"]`) and add
`time = { version = "0.3", features = ["serde"] }` for entity serialization.
The ORM feature enables the SQLx and async-graphql `time` integrations.
Hosts with chrono fields enable the ORM's `chrono` feature alongside their
backend; the feature enables the SQLx, Tiberius (when MSSQL is enabled), and
async-graphql `chrono` integrations. Both host features can be enabled together.
See the [migration guide](../../MIGRATION.md#opt-into-chrono-host-fields-768).

```rust
use graphql_orm::prelude::*;
use time::OffsetDateTime;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(table = "reservations", plural = "Reservations", lifetime(field = "expires_at"))]
struct Reservation {
    #[primary_key]
    #[sortable]
    id: i64,
    #[graphql_orm(time_offset_datetime)]
    expires_at: Option<OffsetDateTime>,
}
```

The attribute selects `TIMESTAMPTZ` on PostgreSQL, `DATETIMEOFFSET` on
SQL Server, and RFC 3339 `TEXT` on SQLite. Fields without the attribute
keep their previous column mapping. An opted-in field can declare
`rfc3339_utc` lifetime metadata. See the
[migration notes](../../MIGRATION.md#02410-opt-in-host-timestamps-with-time)
for storage, precision and GraphQL wire behavior.

## Read snapshot transactions

Pass `TransactionMode::ReadSnapshot` to `Database::transaction` or
`transaction_with_auth` to select this isolation through the general runner.
Use `query`, `project`, `find_by_id`, `find_by_key`, `keyset_page` or
`keyset_connection_page` for policy-aware reads. The runner refuses mutations,
access to the pool or pinned executor, raw SQL and post-commit actions. Inspect typed refusals through
`TransactionError::read_snapshot_error()`.

Use `Database::read_snapshot_transaction` for related reads that need one
consistent database snapshot. The callback receives a `ReadSnapshotContext`
with entity queries, projections and primary-key lookups. Each
uses the same ORM read policies as an ordinary transaction. If the request
uses transaction-local database authorization, call
`read_snapshot_transaction_with_auth` with its `DbAuthContext`.

```rust,ignore
let (account, accounts) = db
    .read_snapshot_transaction(|tx| {
        Box::pin(async move {
            let account = tx.find_by_key::<Account>(&[SqlValue::Int(account_id)]).await?;
            let accounts = tx.query::<Account>().count().await?;
            Ok((account, accounts))
        })
    })
    .await?;
```

- SQLite uses a deferred `BEGIN`. The primary database and every
  file-backed attachment must use WAL and normal locking. A rollback-journal
  reader takes a SHARED lock that can block a concurrent commit, so the
  runner returns `ReadSnapshotError::SqliteWalRequired` for a file outside WAL
  mode and `ReadSnapshotError::SqliteNormalLockingRequired` for exclusive
  locking. Temporary schemas and in-memory attachments are exempt. In WAL
  mode the first read of each file establishes that file's snapshot, and
  writers on other connections can commit while it is open. Shared-cache
  connections are unsupported. See [SQLite WAL](https://www.sqlite.org/wal.html).
- PostgreSQL uses `REPEATABLE READ READ ONLY` with the same transaction-local
  RLS settings as `transaction_with_auth`. It provides a consistent snapshot
  with repeatable-read isolation. A read-only observer can still see a
  result with no equivalent serial order, even when concurrent writers use
  `SERIALIZABLE`. Hosts that need a serializable read can use PostgreSQL's
  `SERIALIZABLE READ ONLY DEFERRABLE` in a separate transaction. It lets
  ordinary data writers proceed and may wait for a safe snapshot before its
  first read. Both modes take normal read locks that can conflict with DDL.
  See [PostgreSQL transaction isolation](https://www.postgresql.org/docs/18/transaction-iso.html)
  and [transaction characteristics](https://www.postgresql.org/docs/18/sql-set-transaction.html).
  The [PostgreSQL SSI paper](https://drkp.net/papers/ssi-vldb12.pdf) gives an example of the read-only anomaly.
- SQL Server uses `SNAPSHOT` after checking the current database setting.
  `ReadSnapshotError::MssqlSnapshotIsolationRequired` means
  `ALLOW_SNAPSHOT_ISOLATION` is disabled or transitioning. Snapshot reads
  can still take schema-stability locks. The shared restore lock allows
  ordinary concurrent writers and excludes restores.

The context exposes typed reads. The pinned driver connection, raw SQL,
writes, savepoints and post-commit hooks are private to the ORM. Same-task
ORM writes through a captured handle return a refusal, and the runner
returns `ReadSnapshotError::WriteRefused` even if the callback catches it.
Snapshot read policies receive a database view without a pool. Clones of
that view retain the restriction. Use `Database::try_pool()` in policies
that need to handle the refusal explicitly. In unwind builds, a policy
that calls the infallible `pool()` fails the snapshot with
`ReadSnapshotError::WriteRefused`. Use the fallible accessor in builds
configured to abort on panic.
Nested ORM transactions on that task are refused. Use the context for
every read that must share the snapshot. Driver handles and spawned tasks
have their own scope. Decisions that perform a write belong in
`Database::transaction` with `TransactionMode::StateMachine`.

## Minimum entity

```rust
use graphql_orm::prelude::*;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug)]
#[graphql_entity(
    table = "accounts",
    plural = "Accounts",
    schema_policy = "managed",
    auth = "required"
)]
pub struct Account {
    #[primary_key]
    pub id: i64,

    #[filterable(type = "string")]
    #[sortable]
    #[graphql_orm(description = "Human-readable account label")]
    pub label: String,
}

schema_roots! {
    backend: "sqlite",
    schema_policy: "managed",
    auth: "required",
    entities: [Account],
}
```

The `plural` override also contributes to the Rust type names for
generated bulk mutation results, such as `UpdateAccountsResult`.

This declares the types and schema builders. Connect a
`Database::<SqliteBackend>`, choose whether to validate/plan/apply schema, and
put the resulting `AppSchema` behind an `async-graphql` HTTP integration. A
complete runnable path belongs in the workspace quickstart; this package
README remains project-neutral.

## Core concepts

- **Entity vs. repository entity:** `GraphQLEntity` creates a GraphQL surface;
  `RepositoryEntity` creates typed persistence APIs with no GraphQL types.
- **Schema policy:** managed SQLite/PostgreSQL schemas may be planned and
  explicitly applied. An externally owned SQL Server table uses
  `external_read_only` by default or deliberate `external_writable` DML;
  neither mode receives generated schema mutation.
- **Generated operations:** `GraphQLOperations` emits potential root fields;
  `schema_roots!` chooses which generated mutations are exposed and creates the
  schema builders plus discovery catalog.
- **Nested create:** opt a collection relation and its child entity into
  [atomic typed child creation](../../docs/reference/graphql-orm/runtime-and-writes.md#creating-a-parent-with-child-rows).
- **Authorization:** generated resolver authentication is `required`,
  `optional`, or `none`; row, field, repository, and database policy remain
  separate authoritative checks.
- **Operation metadata:** generated descriptors and fingerprints are discovery
  and drift evidence. They neither authorize a resolver nor disclose a field.
- **Semantic catalogue:** `graphql_orm_semantic_catalog()` is the canonical,
  versioned public API graph for descriptions, typed fields, relationships,
  capabilities, classification, export disposition, and root coordinates.
  It omits physical and policy internals and remains non-authoritative.
- **Typed aggregates:** every public persisted readable field participates in a
  closed generated aggregate-field enum. Repository code can group and compute
  multiple `COUNT`, `MIN`, `MAX`, and `SUM` expressions in the database;
  `aggregate = true` separately opts a schema into a generated bounded
  aggregate query root.
- **Conditional relations:** externally managed polymorphic references can use
  compile-time source or target discriminator conditions. Every generated
  resolver and batching path enforces the same bound-value predicate, and the
  declaration must disable physical foreign-key emission.
- **Server-defined ordering:** computed expressions and opt-in relation counts
  add direction-only fields to generated order inputs. Named expression binds
  can be supplied by an entity-owned function reading GraphQL server context;
  clients never provide SQL, identifiers, values, or aggregate functions.
  Missing primary-key columns are appended as deterministic pagination
  tie-breakers.
- **Federation entities:** `federation_key` opts an entity into a resolvable
  Apollo Federation v2 `@key`, generating a batched entity resolver that runs
  the same authorization chain as the single-row read. A joined field is
  authorized by the subgraph that owns the entity. The router's descriptor
  contract covers root fields; since router 0.16.0 it also refuses fields whose
  composed `@authenticated` or `@requiresScopes` the caller does not meet, but
  it grants nothing.
- **Checked calendar filters:** generated date predicates use half-open
  calendar ranges and recursively reject invalid spans, offsets, and ranges
  before database work. PostgreSQL uses session `CURRENT_DATE`, SQL Server uses
  server-local `GETDATE()`, and SQLite uses UTC `date('now')`.

## Errors and security boundaries

Generated queries, mutations, relations and Federation lookups use the shared
public error sanitizer. Top-level GraphQL errors expose a safe message and
`extensions.code`; existing mutation payload `error` strings contain only the
safe message. Backend SQL, schema and record diagnostics are not client fields.
Handwritten resolvers exposing low-level repository/loader failures must use
`graphql_error_from_sqlx`, `graphql_error_from_loader`, or `graphql_internal_error`
from `graphql::errors`.

Do not treat entity
descriptions, generated operation metadata, `auth = "required"`, or a tool
manifest as authorization. Install an `AuthSubject`/policy integration and
enforce row/field/database limits appropriate to the application.

## Documentation

The Rust API reference documents the database handle and builder in `db`
and the backend contracts in `graphql::orm`. Enable the backend you use when
building the reference locally, for example
`cargo doc -p graphql-orm --no-default-features --features sqlite --no-deps`.

- [Core reference index](../../docs/reference/graphql-orm/README.md)
- [Macro and attribute reference](../../docs/reference/graphql-orm/macros-and-attributes.md)
- [Backends and multi-backend workspaces](../../docs/reference/graphql-orm/backends.md)
- [Entities and relations](../../docs/reference/graphql-orm/entities-and-relations.md)
- [Typed grouped aggregates](../../docs/reference/graphql-orm/typed-aggregates.md)
- [Federation entities, keys, and operation roots](../../docs/reference/graphql-orm/federation.md)
- [Runtime predicates and keyset reads](../../docs/reference/graphql-orm/runtime-queries.md)
- [Runtime writes and repository operations](../../docs/reference/graphql-orm/runtime-and-writes.md)
- [Schema management](../../docs/reference/graphql-orm/schema-management.md)
- [Strict authorization](../../docs/reference/graphql-orm/strict-authorization.md)
- [SQL Server integration](../../docs/reference/graphql-orm/mssql.md)

SQL Server supports optional [native query notifications](../../docs/reference/graphql-orm/mssql.md#query-notifications) through an explicitly authorized, externally provisioned Broker connection.

## Authorization-aware pagination

Version 0.33 adds typed `RowPolicy::read_visibility` decisions, SQL-authorized
list/keyset pagination, and opt-in bounded callback scans on keyset-enabled
entities. Existing callback list offsets/counts remain exact. See the
[pagination guide](../../docs/reference/graphql-orm/pagination-migration.md)
for configuration, generic examples, continuation semantics, and limitations.

`RepositoryEntity` aggregate-field enums retain plain Rust `Clone`, `Copy`,
`Debug`, `Eq`, `Hash` and `PartialEq` traits and typed aggregate builders without
implementing GraphQL input/output traits. A repository consumer needs no direct
`async-graphql` dependency. The
[external consumer](tests/fixtures/repository-aggregate-consumer/src/lib.rs)
compiles scalar and composite keys on SQLite/PostgreSQL/MSSQL; its
[owned-backend tests](tests/fixtures/repository-aggregate-consumer/tests/owned_backend.rs)
execute grouped aggregates and denial before SQL on disposable SQLite/PostgreSQL.
Ordinary `GraphQLEntity` aggregate SDL remains unchanged.

Complete bounded SQLite text-group pages reuse generated aggregate enums and the
existing aggregate builder. See [typed aggregates](../../docs/reference/graphql-orm/typed-aggregates.md)
and the SQL-free private consumer example for native distinct identities, current
SQL visibility and typed continuation. Existing aggregate SDL/cursors are unchanged.

Repository-only Integer timestamps can use per-field `#[graphql_orm(timestamp = "host")]`.
See [host timestamp inputs, migration compatibility and cancellation limits](../../docs/reference/graphql-orm/repository-only-entities.md#host-managed-integer-timestamps).

Complete SQLite/PostgreSQL text-group pages and SQL-visible ordinary aggregates: see [typed aggregates](../../docs/reference/graphql-orm/typed-aggregates.md).

Owned runtime targets, explicit table ownership, read-only plans and guarded apply
are documented in [runtime migrations](../../docs/reference/graphql-orm/runtime-migrations.md).
Live capability checks reject FK actions/deferral the physical model cannot retain,
including incoming system/unowned constraints, and recheck on the apply transaction.
Static migration APIs remain unchanged.

Schema-bound runtime create/patch/delete with pinned authority, structural CAS,
atomic host journals and cancellation poisoning are documented in
[runtime mutations](../../docs/reference/graphql-orm/runtime-mutations.md).

The opt-in `runtime-graphql` feature provides [authorized dynamic reads and checked composition](../../docs/reference/graphql-orm/runtime-graphql.md), with host-owned authority and confidential cursors. It does not change static SDL or add mutations.

Authorization-aware loaders use complete structural partitions in 0.44.0.
External authorization keys use the versioned `auth-v2:` digest; invalidate old
cache identities when upgrading. SQL-value relation keys preserve binary bytes
and SQL types. See the [0.44.0 migration guide](../../MIGRATION.md#0431-to-0440-authorization-and-relation-partition-identities)
for host cache and manually constructed key changes.

Version 0.44.1 sanitizes generated backend failures and legacy mutation error
payloads. Match stable GraphQL public error codes rather than SQL/driver text;
see the [public error migration](../../MIGRATION.md#0440-to-0441-generated-resolver-public-errors).

Database authorization defaults to `DeclaredPoliciesRequired` in 0.47.0. Install
providers for marked policies; sensitive applications should select
`ExplicitPolicyForAllExposedOperations` and enforce tenant/business boundaries.
With `auth-agql`, retain a coherent full accepted principal and wrap sensitive
entity policies with immediate current-authority checks. See the
[current-authority bridge](../../docs/reference/graphql-orm/agql-auth-bridge.md)
and [upgrade guide](../../MIGRATION.md#0460-to-0470-current-authority-and-coherent-accepted-requests).

Version 0.90.0 fixes empty-list filter semantics, generated Changed catalogue
arguments and propagation path authorization. See the workspace
[MIGRATION.md](../../MIGRATION.md#0890-to-0900-restrictive-empty-filters-and-complete-change-provenance) before upgrading.

Version 0.90.1 permits declared subscription scopes on composite and read-only
Changed roots and fixes generated descriptions. It adds no migration steps; see
[the migration guide](../../MIGRATION.md#0900-to-0901-composite-subscription-authorization).

Version 0.92.0 adds a federation end-to-end test that serves generated aggregate counts from two subgraphs through the router. It changes no runtime behaviour and needs no migration; see [the migration guide](../../MIGRATION.md#0911-to-0920-aggregate-counts-from-two-subgraphs-test-only).

Version 0.91.1 only allocates a fresh package identity for fixture lockfiles that record AI 0.120.2. Generated code and runtime behaviour match 0.91.0.

Version 0.91.0 scores SQLite runtime search from each row's own document, so
hidden rows cannot affect visible scores, and fences the runtime search
backfill against a stale schema. See
[the migration guide](../../MIGRATION.md#0901-to-0910-isolated-runtime-search-ranking-and-fenced-backfill).

Version 0.92.0 pairs the runtime and macros for narrow-key paginated relation windows.

Version 0.92.0 pairs the runtime and macros for selection-aware static offset connections.
Version 0.92.0 adds the off-by-default macro `schema-export-only` feature for dedicated
SDL export builds. Runtime builds must leave it disabled; see
[schema export](../../docs/reference/graphql-orm/schema-export.md).

Version 0.93.0 shares generated scalar-filter SQL and semantic metadata builders to reduce consumer compile cost. SQL, binds, SDL and public contracts are unchanged; no data migration is needed.

Test-owned PostgreSQL infrastructure uses digest-pinned images.

See the [workspace testing guide](../../docs/development/testing.md) for the ORM
integration test harnesses and backend selectors, including the SQLite Federation
subgraph tests grouped in 0.246.0.
