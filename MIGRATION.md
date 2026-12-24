---
title: "Migration Guide"
kind: reference
status: active
owner: workspace-maintainers
last_reviewed: 2026-12-21
review_by: 2027-02-01
supersedes: []
---

# Migration Guide

## 0.356.0

### Append-only object collisions (#1727)

Upgrade `graphql-orm` and `graphql-orm-macros` together. **Action needed** if
you have unapplied plans that change SQLite append-only enforcement or create
PostgreSQL append-only tables. Generate and review them again. The statements
and plan hashes changed. Old SQL files still contain unconditional drops.
Keep applied migration history intact.

- **SQLite.** Run `SetAppendOnly` through the ORM, including when using migration
  files. It now emits a `SELECT graphql_orm_drop_append_only_triggers(...)`
  directive. Only the ORM interprets it. A standalone SQLite client or older
  ORM cannot execute it. Inside the write transaction, the ORM checks each
  generated trigger name in `main` before removing it. A trigger on another
  table stops the migration and the error names the trigger. Same-table
  repairs still replace the generated triggers. An unrelated TEMP trigger can
  keep its name. A TEMP table that would receive the triggers still blocks apply.
- **Retention purge.** Adding protection to an unprotected SQLite table now
  shares the existing empty ORM context. A `CHECK` or foreign key on
  `__graphql_orm_retention_context` can prevent marker insertion and now
  invalidates that context. If you added either, follow the
  [context repair instructions](#new-append-only-tables-on-sqlite-1725)
  before upgrading. A destructive repair of existing protection can still
  recreate the context.
- **PostgreSQL.** A new append-only table reserves its zero-argument trigger
  function with `CREATE FUNCTION`. If the function already exists in the
  creation schema, PostgreSQL names it and rolls back the migration. Function
  maintenance for existing tables is unchanged.

If names conflict, preserve the existing object and its dependencies. Choose a
different table name or move the conflicting object in a separately reviewed
migration, then plan again. If an earlier release already replaced an object,
review its definition against your schema or backup. This upgrade cannot
reconstruct it. [Replay witnesses](docs/reference/graphql-orm/owned-planning-replay.md)
retain the historical statements.

## 0.355.0

### New append-only tables on SQLite (#1725)

**No action** is needed for deployed databases, except in the cases below. A
migration that was already applied keeps its history row and fingerprint, and it
is not planned or applied again. Keep `graphql-orm` and `graphql-orm-macros` at
0.355.0 together.

When a plan creates an `append_only` table on SQLite, its statements for that
table are now only `CREATE` statements. Earlier releases put
`DROP TRIGGER IF EXISTS` before each trigger. SQLite trigger names belong to the
whole database, so that drop could remove a trigger of another table or of your
application without an error. Now the migration fails if a table, index or trigger
name is taken, also when it is taken after planning. SQLite's error names the
object. The transaction rolls back, so existing objects and the migration
history stay as they were.

This applies to every planner: entities, schema targets, stages, ABI upgrades,
runtime collections, `build_migration_plan` and `render_migration_step`. The plan
hash covers the emitted statements, so an unapplied plan has a new hash. Plan and
review it again; do not edit it.

All tables with `retention_purge` share one table that the ORM owns,
`__graphql_orm_retention_context`. A plan for a new one now creates it with
`CREATE TABLE IF NOT EXISTS`; earlier releases dropped and recreated it. Modules
that are planned apart still work together, in any order. Before it commits, every
migration that creates such a table checks that the context is the ORM's own: one
column of the expected type, no rows, and no trigger or index on it. Runtime plans
can now add a second collection with `retention_purge`; earlier releases refused
this with `OwnershipMismatch`.

**Action needed** in these cases. The migration fails and changes nothing until you
act:

1. *You renamed an append-only table outside the ORM and create a new table under
   the old name.* The renamed table still owns the generated trigger and index
   names. In one transaction:
   - Drop its two triggers and create them again under the
     [names for its new table name](docs/reference/graphql-orm/schema-management.md#new-append-only-tables-on-sqlite).
   - With `retention_purge`, also put the new table name in the delete trigger's
     `WHERE table_name = '...'`. SQLite does not change that text in a rename.
     Otherwise a purge of the new table would also allow deletes on the renamed one.
   - Drop its indexes and create them again under other names.

   Then apply the plan.
2. *Two append-only tables have names that differ only in characters other than
   ASCII letters and digits*, such as `note_é` and `note_ü`. They need the same
   trigger names, and earlier releases protected only the last one created. Give the
   new table another name. A single plan also cannot replace one such table with the
   other: drop the old table in an earlier migration.
3. *`__graphql_orm_retention_context` is something other than the ORM's empty
   table.* Earlier releases replaced it. Repair it by hand, then plan and migrate
   again.
   Do not only drop it: until it exists again, `DELETE` fails on existing tables
   with `retention_purge`, and the next start can fail.
   - Your own trigger or index on it: drop only that trigger or index.
   - A leftover row: delete the row.
   - Anything else, for example a view or a changed table: in one transaction, drop
     that object and create the table with this statement:

     ```sql
     CREATE TABLE __graphql_orm_retention_context (table_name TEXT PRIMARY KEY NOT NULL);
     ```
4. *The connection that runs the migration has a TEMP table with the name of the
   append-only table.* SQLite would put the triggers on the TEMP table. Drop the TEMP
   table or use another connection. This check also covers turning `append_only` on
   for an existing table.

A trigger or index that you added to `__graphql_orm_retention_context` now counts as
a change to it. **Drop it before you upgrade.** Otherwise the schema reads as having
no `retention_purge`. Planned migrations and schema targets then refuse to start,
with a destructive `SetAppendOnly` step, and runtime collections with
`OwnershipMismatch`. Except for runtime collections, a new version whose plan lists
the existing `retention_purge` tables also repairs it when applied with
`allow_destructive`, and keeps rows and protection.

Apply plans with the ORM, and with 0.355.0 or later. Other tools and earlier
releases do not run the check, so with them an existing object named
`__graphql_orm_retention_context` would be used as it is.

Plans captured with an [owned planning replay witness](docs/reference/graphql-orm/owned-planning-replay.md)
keep the earlier statements, because the replay recipes freeze them. Stored
witnesses still verify.

## 0.354.0

### SQL Server transaction outcomes (#1716)

**No action** or database migration is needed. Keep `graphql-orm` and
`graphql-orm-macros` at 0.354.0 together. `transaction` and
`transaction_with_auth` keep their behaviour, errors and SQL.

To opt in for one call on SQL Server, replace `transaction_with_auth` with
`transaction_with_outcome`. It takes the same arguments and returns the same
`Result` beside an `MssqlTransactionOutcome`:

```rust,ignore
let (result, outcome) = db
    .transaction_with_outcome(TransactionMode::StateMachine, Some(&auth), callback)
    .await;
```

Only `RolledBack` confirms a rollback. Handle `Unknown`, any value added
later, and a call that never returned in the same way: reconcile before
repeating the work. Do not derive this from `TransactionError::commit_outcome()`,
which follows the error variant and also reports `RolledBack` when a callback
fails after its connection was lost. The [reference](docs/reference/graphql-orm/runtime-and-writes.md#sql-server-transaction-outcomes)
lists what each value proves. `TransactionMode::ReadSnapshot` is refused.
The proof needs SQL Server 2016 or later. On older servers, every transaction
that started is `Unknown`.

`Unknown` can accompany an `Ok` result. This happens when a procedure, trigger
or statement ended the transaction and began another one, which SQL Server does
not report as an error.

### External create outcomes on SQL Server (#1722)

**Action needed** only for hosts that use `external_create_receipt`. No source
change or database migration is needed.

`ExternalCreateOutcome::RolledBack` used to be reported whenever the cleanup
batch succeeded, even if an insert trigger had already committed the row. A host
that released its claim could then create the row twice. `RolledBack`,
`Acknowledged` and `Finalized` now need the server's confirmation that the
transaction that ended is the one the create began. Everything else is
`Indeterminate`.

1. Check how `ExternalCreateReceipt::completed` handles `Indeterminate` and
   `NotSubmitted`. Keep the claim and reconcile it by looking the row up. Do not
   release it. `NotSubmitted` has always meant only that the ORM sent no
   `COMMIT`: if a trigger committed and the query then timed out, the row exists.
2. Expect `Indeterminate` where you used to see `RolledBack` when the server
   ended the transaction itself: a trigger that commits or rolls back, a
   deadlock, a conversion error, or an error under `SET XACT_ABORT ON`. SQL
   Server turns that setting on in triggers, so this includes a constraint
   violation inside a trigger and a validation trigger that runs `THROW`.
   `RAISERROR` alone does not end the transaction. An ordinary refusal,
   constraint violation or hook error still reports `RolledBack`.
3. If a trigger ends the transaction and begins another one, the create is now
   refused and its claim is not finalized. It used to succeed. The writes of both
   transactions can still be committed. Remove transaction control from that
   trigger.
4. Review claims that were released on `RolledBack` for tables with such
   triggers.

A fresh external create makes one more round trip, which reads the transaction's
id. Before SQL Server 2016 there is no such id, so the evidence there is never
better than `Indeterminate`. The create itself still works.

## 0.353.0

### Shared relation resolvers (#677)

**No action** or database migration is needed. Keep `graphql-orm` and
`graphql-orm-macros` at matching versions. The 0.353.0 derive uses relation
helpers introduced in the 0.353.0 runtime.

`GraphQLRelations` used to write the whole authorization and loading sequence
into every relation field, and async-graphql's attribute macros expanded the
field glue around it. The runtime now holds the sequence once, and hosts
compile one copy per target entity instead of one per relation. A static field
table and shared helpers replace the expanded glue, as for the generated roots.
This lowers peak compiler memory in crates with many relations. The schema,
catalogues, public API, order of policy checks, relation batching, paging and
errors are unchanged. Schema-only entities keep async-graphql's `#[Object]`.

## Operation catalogue 0.26.1: host-only members of repeated entities (#1706)

**No action** for `graphql-orm-operation-catalog` 0.26.1. The public API,
serialized catalogues, equality, fingerprints and SDL are unchanged, so nothing
needs to be regenerated, approved again or migrated.

**Action needed** only if you compose one entity from two in-memory producers
that disagree: compose it from the live producer alone.

A host may compose the same entity more than once, for example from a
deserialized catalogue and from the live producer. The copies are equal,
because equality ignores the host-only `generated_input_members`. Composition
used to keep the first copy only, so a deserialized copy listed first dropped
the live members, and a later SDL check reported those inputs as undescribed.
The composed entity now keeps the members of every copy, in any order. This
covers `compose`, `compose_with_custom` and `compose_descriptors`, the
catalogues of `schema_roots!` and `compose_schema_roots!`, and runtime
compositions.

Members are compared per input object:

- An input object listed by only one copy is taken from that copy. Copies that
  describe different input objects are combined. If a stale in-memory copy lists
  an input object that the live producer no longer has, composition succeeds and
  the later SDL check refuses it.
- An input object listed by both copies must have the same members with the
  same types, in any order. A `filter_input` contract that one copy omits is
  taken from the other.
- Any other difference is refused with `conflicting generated undisclosed input
  contracts`, followed by the entity name. Previously, the first copy won
  silently. Such copies come from different producer versions or were edited by
  hand: compose the entity from one live producer.

## 0.352.0 (Breaking)

### Host-only filter contracts (#1649)

**Action needed — Breaking** in `graphql-orm-operation-catalog` 0.26.0 for
Rust code that constructs or exhaustively matches
`GraphqlGeneratedInputMember`, including through its re-export at
`graphql_orm::graphql::orm`. Other hosts only rebind.

1. Update `graphql-orm` and `graphql-orm-macros` to 0.352.0 and
   `graphql-orm-operation-catalog` to 0.26.0 together.
2. Add `filter_input: None` to existing struct literals. Include the field
   or `..` in patterns.
3. Optionally, supply `Some(contract)` for a `Where` member when the
   producer knows the operator grammar. Validation requires the contract to
   match the member's exact GraphQL type and rejects a contract on any other
   input family.
4. Review host code that compares `GraphqlGeneratedInputMember` values.
   Equality now includes the contract.

The derives and runtime schema now supply this contract for a hidden field
with `filter = "public"`, even when no readable field uses the same filter
input. Hosts comparing an SDL with a live semantic catalogue can inspect both
`entity.fields` and `entity.generated_input_members`. The latter remains
host-only and is absent from a deserialized catalogue.

Serialized catalogues, public fingerprints, catalogue wire versions, model
access and the GraphQL schema are unchanged, so nothing needs to be
regenerated or approved again for this change. No data migration is needed.

## 0.351.0

### Commit gates for external receipts (#1697)

**No action** or database migration is required. Keep `graphql-orm` and
`graphql-orm-macros` at 0.351.0 together. Existing `ExternalCreateReceipt`
implementations retain their behavior. To opt in, implement
[`commit_gate` and optionally `before_commit`](crates/graphql-orm/README.md#supervising-a-fresh-external-create)
on the receipt. Keep the watch outside the request and use the separate
completion evidence to reconcile the journal. The GraphQL shape is unchanged.

## 0.350.0

### Shared subscription dispatch (#677)

**No action** or database migration is needed. Keep `graphql-orm` and
`graphql-orm-macros` at matching versions. The 0.350.0 derive uses
subscription helpers introduced in the 0.350.0 runtime.

`GraphQLOperations` now implements `SubscriptionType` directly for generated
entity subscription roots. A static field table and shared runtime helpers
handle registration, argument decoding, stream setup, extension callbacks
and errors. This reduces repeated compiler work in applications with many
entities. The shared code boxes each stream item and its resolution future.
The schema, operation and semantic catalogues, public API, authorization
order and handwritten `#[Subscription]` roots are unchanged.

## 0.349.0

### External SQL Server create receipts (#1690)

**No action** for existing users of `graphql-orm` and `graphql-orm-macros`
0.349.0. No target DDL is required. Opting into
[`external_create_receipt`](crates/graphql-orm/README.md#external-sql-server-create-receipts)
changes the selected create result to `receipt` and `replayed`. Update its
clients and implement the host journal, disclosure, reconciliation and
retention policies before enabling it. A pending claim must survive process
loss. Same-store `create_receipt` still requires atomic persistence.

## 0.348.0

### SQL Server commit gates (#1689)

**No action** for existing users of `graphql-orm` and `graphql-orm-macros` 0.348.0.
No DDL, generated API or isolation change is required. To opt in, install
[`set_mssql_commit_gate`](docs/reference/graphql-orm/runtime-and-writes.md#sql-server-commit-gates)
once in the transaction owner before staging any events. Use a synchronous
local decision. Capture the watch outside the callback if cancellation is
possible. An admitted commit with no acknowledgement requires reconciliation
before retry. Transaction extensions still drop before the decision.

## 0.347.0

### Hidden source keys for upward changes (#1655)

**No action** for existing users of `graphql-orm` and `graphql-orm-macros` 0.347.0.
The default refusal and both existing internal join modes are unchanged.

To opt in, review [hidden source propagation](docs/reference/graphql-orm/entities-and-relations.md#hidden-source-propagation).
Each marked pair permits an authorized association to be inferred and opts
the source into bounded, private deleted-row retention. Install entity, row
and field policies for both surfaces. Use exact stored primary keys on both
ends and an untransformed source discriminator. Store join values and
discriminators canonically. A lossy decode suppresses hidden delete
notifications, including for noncanonical SQLite UUIDs, integer booleans
outside 0 and 1, or REAL values rounded to `f32`. A retention purge with a
mutation hook skips this edge. Implement the default-deny
`can_read_deleted_preimage` for delete notifications. Source observer events
lose their row snapshots and former parents receive no move history for this
edge. No DDL or public schema change is needed.

## 0.346.0

### Immutable generated create receipts (#1680)

**No action** for `graphql-orm` and `graphql-orm-macros` 0.346.0. The
existing create result and key acknowledgement contracts are unchanged.

To opt in, implement `CreateReceipt<Row, CreateRowInput>` on a GraphQL
output type and declare `create_receipt = "Receipt"` on the entity. This
changes the create result to `CreateRowReceiptResult { receipt replayed }`.
Update selections, regenerate the schema and review pinned operation
metadata. Other mutations keep their results. Supply an application journal,
exact request matching and a current receipt disclosure check. No framework
table or migration is added. See the [contract and example](crates/graphql-orm/README.md#immutable-create-receipts).

## 0.345.0

### SQLite create preparation (#1675)

**No action** for `graphql-orm` and `graphql-orm-macros` 0.345.0.
Existing creates keep their transaction timing. No schema or data migration
is required.

To prepare a standalone SQLite create, add `prepare_create = "path"` to
its `transient_input` declaration. The async callback runs after request
and entity admission, before checkout. Opting in moves writer acquisition
ahead of the input transform and hooks. Keep those callbacks short and
avoid taking the same guard twice. Check the prepared decision against
the final write and its current validity in the `Before` hook. Each retry
prepares anew, including after a no-wait refusal. See the
[callback and guard lifetime](crates/graphql-orm/README.md#sqlite-create-preparation).

## 0.344.0

### Unbound ordering (#677)

**No action** for `graphql-orm` and `graphql-orm-macros` 0.344.0.
Generated order inputs for stored columns and SQL expressions without
parameters now use the existing `DatabaseOrderBy` defaults to wrap the SQL
clause with an empty bind list. Inputs with parameter providers, derived
sorts or relation counts retain their specialized renderers. Ordering
precedence, field policy checks and GraphQL schemas are unchanged.

## 0.343.2

### Compile test lockfiles (#1666)

**No action** for `graphql-orm` and `graphql-orm-macros` 0.343.2.
The compile test harness removes only the generated project's `Cargo.lock`
under its existing exclusive lock. This avoids reusing a file that can pick up
zero-filled blocks during a copy on ZFS. The tracked lockfiles, compiler
expectations and runtime behavior are unaffected by this test procedure.

## 0.343.1

### SQLite no-wait cancellation tests (#1664)

**No action** for `graphql-orm` and `graphql-orm-macros` 0.343.1.
The state machine and generated mutation tests now cancel during the timeout
change and after a write, even when SQLite completes several operations in
one async poll. Runtime behavior, generated code and schemas are unchanged.

## 0.343.0

### SQLite no-wait generated mutations (#1659)

**No action** for `graphql-orm` and `graphql-orm-macros` 0.343.0.
Existing requests still wait. No schema or data migration is required.

Add `SqliteMutationNoWait` to a single-field request to take the SQLite
writer before transaction hooks, including on creates. Hooks that write
through another connection can then block on their own writer. Use the
transaction executor for that work. The [checkout rules](#sqlite-no-wait-state-machine-transactions-1651)
also apply here, including the growth budget, skipped SQLx idle checkout
hooks, busy handler replacement and connection loss on cancellation.

Use [the typed result](crates/graphql-orm/README.md#sqlite-no-wait-generated-mutations)
to distinguish a missed checkout or writer lock from a failure after entry.
Rebuild admission for the isolated field only when safe. The ORM never
replays a mutation.

## 0.342.1

### Compile tests under PascalCase (#1650)

**No action** for `graphql-orm` and `graphql-orm-macros` 0.342.1.
Only compile-test fixtures changed. Generated names, schemas and stored data
are unchanged. Keep your existing `GRAPHQL_ORM_FIELD_CASE` setting.

## 0.342.0

### Same-table companion `Changed` witnesses (#184)

**No action** for `graphql-orm` and `graphql-orm-macros` 0.342.0.
Existing entities, `EntityMetadata`, migration fingerprints, and read-only
`compose_schema_roots!` guards are unchanged unless you opt in.

To deliver generated `Changed` subscriptions for a read-only projection over a
writable entity's table:

1. Declare `schema_policy = "external_read_only"`, `subscriptions = true`, and
   `changed_source = "companion"` on the read-only projection (without
   `key_only_deletes`).
2. Declare `changed_companions = ["ProjectionType", ...]` on the writable
   source entity over the same table and primary key, and implement
   `ChangedCompanion<Source, Backend>` for the projection using an allowlist
   field copy. The ordered primary-key column names and Rust component types
   must match. A projector that changes a key value fails the write, including
   in release builds. Keep the projector pure because relation tracking can
   project both images more than once.
3. Call `database.enable_changed_companion::<ProjectionType>()` during startup
   on any handle sharing the database's event bus (applies across clones and
   `with_schema_policy` / `with_source_label` derivations).
4. In `compose_schema_roots!`, a read-only root set may set
   `generated_subscriptions: "all"` when every entity in the set declares
   `changed_source = "companion"`. External read-only sets without companion
   markers remain refused (#208).

The update filter includes automatic SQL assignments such as managed version
increments and implicit `updated_at`. A known disjoint update skips projection
and propagation. Unknown assignments remain eligible. **Propagation reads run
inside the transaction and a read error can fail the originating write.**

Direct and propagated companion witnesses wait for successful commit, even
when a callback calls `emit_queued_events()`. A hard delete skips the direct
witness but can invalidate a surviving parent. To authorize a former parent
after a move or detach, implement `RowPolicy::can_read_relation_transition`
for the projection types. The default denies historical edges.

Companion propagation emits no raw observer snapshots at any depth. Ordinary
writable-source observers retain their existing behaviour. Generated delivery
re-reads through projection policies. The Rust `SubscriptionEvent` channel
is trusted in-process infrastructure. Host code can construct a witness and
trigger a policy-checked re-read. See the
[companion delivery contract](docs/reference/graphql-orm/entities-and-relations.md#same-table-companion-witnesses).

## 0.341.0

### SQLite no-wait state machine transactions (#1651)

**No action** for `graphql-orm` and `graphql-orm-macros` 0.341.0.
Existing `Database::transaction(TransactionMode::StateMachine, ...)` calls
still wait for a connection and the SQLite writer.

Use `Database<SqliteBackend>::try_state_machine_transaction(callback)` when
a decision prepared outside a transaction would become stale while queued.
Only `Ok(TryTransactionOutcome::Contended)` guarantees the callback never
ran and no write occurred. Refresh the decision before retrying explicitly.
`Ok(TryTransactionOutcome::Committed(value))` returns the callback value.
Handle `Err(TransactionError)` as usual, including a closed pool, setup
failure or a busy error from the callback. The ORM never replays the callback.

The runner reuses an idle connection or opens one when the pool has spare
capacity, including on lazy pools and after idle eviction. It returns
`Contended` immediately when all slots are checked out. During growth, the
checkout limit is 100 ms or the pool's acquisition timeout, whichever is
shorter. This includes connection setup, `after_connect` and any wait behind
another caller's transaction if it takes the last slot. Timing out returns
`Contended` and abandons setup. If setup consistently exceeds the limit,
each retry times out before the connection opens.

ORM-owned SQLite reads, mutations and transactions eagerly return clean
checkouts before completion and before post-commit actions. Raw `db.pool()`
checkouts return asynchronously on drop, and yielding is not enough because
SQLx's return ping runs on SQLite's worker thread. On a single-connection
pool such as `Database::connect_sqlite("sqlite::memory:")`, explicitly
acquire the raw connection and call `PoolConnection::return_to_pool().await`
before an immediate `try_state_machine_transaction`.

For external pools, SQLx 0.8.6 `Pool::try_acquire` reuses idle connections
without the `test_before_acquire` ping or `before_acquire` hook. SQLx enforces
`max_lifetime` on return and during background maintenance. Pool growth uses
`Pool::acquire`, including `after_connect` for new connections and the usual
idle checks if a connection became available. Use the blocking runner if
your application relies on `before_acquire`.

A cancelled acquisition can discard a connection during a timeout change.
Use `Database::connect_sqlite` for in-memory databases that must survive
connection replacement. For external pools, use SQLite's standard busy
timeout. Setting it replaces any custom busy handler.

## 0.340.1

**No action** for `graphql-orm` and `graphql-orm-macros` 0.340.1 (#1647).
Keep any explicit `name` you added to a handwritten `#[graphql_object_fields]`
method as a workaround. Omitting it now works and applies the entity's
naming rule, which may change the published field name. The 0.340.0
restrictions on entity structs and their fields still apply.

## 0.340.0 (Breaking)

### Scalar output skips (GHSA-6cxv-w26w-mh9p)

**Action needed — Breaking** security hardening in `graphql-orm` and
`graphql-orm-macros` 0.340.0. Earlier ORM-owned objects could return persisted
scalars marked `#[graphql(skip)]`, `#[graphql(skip = true)]` or
`#[graphql(skip_output)]` to readers of the row, including on mutation
readback. Delegated objects could advertise absent fields in catalogues.

1. Audit those attributes, including `skip_output = true`. Keep them to hide
   the scalar on every generated object, including `object_fields` and the
   entity inside `Changed`. An enabled skip wins even with `read = true`.
   `skip` still excludes write inputs unless `#[input_only]` overrides it.
   `skip_output` leaves write eligibility unchanged. For internal columns
   consider `#[graphql_orm(private)]`. Review explicit public predicates,
   `allow_search_document` and handwritten resolvers separately.
2. If only create/update input exclusion was intended, **replace**
   `#[graphql(skip)]` with `#[graphql_orm(skip_input)]`. This can reopen
   filtering, ordering, keyset cursors and subscriptions. Reapply the
   restrictions you need, for example
   `#[graphql_orm(skip_input, filter = "repository", order = "repository", subscribe = false)]`
   on a filterable, sortable field. Check fixed cursor terms separately.
   Leave relation backing-field skips in place. Disabled skips keep fields
   readable, and `skip = false` still excludes write inputs. If a delegated
   field with `skip = false` has a `read_policy`, install `graphql_policy_object`
   to enforce the policy or enable the skip to remove the getter.
3. Generated operations require readable primary keys because events expose
   their identity. Use `RepositoryEntity` for private persistence. Review
   relation keys, remove incompatible search and subscription filter
   declarations, and replace any fixed keyset order using a hidden column.
   Skipping a managed version also hides `RecordVersion`.
4. Regenerate SDL, clients, operation fingerprints and catalogues. Remove
   selections of skipped fields and their aggregate variants. Review
   static-to-runtime schema conversion, which rejects unreadable fields.

### ORM-owned output options (GHSA-4pxr-w5rj-5m3f)

**Action needed — Breaking** in `graphql-orm` and `graphql-orm-macros` 0.340.0.
Earlier ORM-owned objects could expose fields despite a guard, omit a
federation directive from the SDL or ignore a private cache policy. Plain
`GraphQLEntity` and `#[graphql_orm(object_fields)]` now enforce a strict
`#[graphql(...)]` allowlist.

- On the struct, only `rename_fields` is supported.
- On fields, only `name`, `skip` and `skip_output` are supported. Use
  `#[graphql_orm(skip_input)]` for input exclusion.

Every other option fails compilation, even on skipped or relation fields
and even with explicit defaults such as `visible = true`. This includes
`guard`, `visible`, `directive` (including `federation_authenticated::apply()`
and `federation_requires_scopes::apply(...)`), `requires_scopes`,
`cache_control`, `inaccessible`, `tag`, `flatten`, `complexity`, `deprecation`,
`shareable`, `external`, `requires`, `provides`, `override_from`, `derived`,
`owned` and unknown options.

1. Audit affected reads and mutation results before removing any annotation.
   For conditional access use `EntityPolicy`, `RowPolicy` or `FieldPolicy`
   with the corresponding ORM policy declarations. To omit a field use
   `#[graphql_orm(read = false)]` or `#[graphql_orm(private)]`.
2. To keep async-graphql behavior, derive `SimpleObject` with
   `#[graphql(complex)]` and provide a `ComplexObject` implementation. Move
   handwritten `object_fields` resolvers to the delegated object. Use
   `flatten` and `complexity` only on fields. Verify directives and tags in
   the federation SDL, check response cache headers and test direct
   selections with a denied principal. Handwritten methods in
   `#[graphql_object_fields]` impls keep their async-graphql options.
3. On delegated objects using `graphql_policy_object`, remove
   `#[graphql(skip = false)]` from unreadable fields so the macro can install
   the required skip. Metadata-only `GraphQLSchemaEntity` leaves the object
   contract to its host.

## 0.339.0

### SQL Server IDENTITY primary keys on generated creates (#1644)

**No action** in `graphql-orm` and `graphql-orm-macros` `0.339.0`. Strictly
additive; existing `auto_generated = true`, `auto_generated = false`, and
default `id` behavior are unchanged.

- Externally managed writable SQL Server tables with a single integer `IDENTITY`
  primary key can opt in with `#[graphql_orm(auto_generated = "mssql_identity")]`
  on a non-nullable `i16`, `i32`, or `i64` primary-key field under
  `backend = "mssql"` and `schema_policy = "external_writable"`.
- Generated create inputs and `INSERT` statements omit the primary key (using
  `INSERT INTO ... DEFAULT VALUES` when no other columns are inserted), verify
  before `INSERT` that `COLUMNPROPERTY(OBJECT_ID(...), ..., 'IsIdentity') = 1`
  for the declared primary key, execute
  `SELECT CAST(SCOPE_IDENTITY() AS BIGINT) AS [__gom_identity]` in the same
  parameterized batch on the pinned transaction connection, verify exact integer
  bounds, and read back the full post-image inside the caller transaction.
- `SCOPE_IDENTITY()` isolates the returned key from `AFTER INSERT` trigger
  inserts into other `IDENTITY` tables, and draining preceding result sets
  skips extra or decoy trigger `SELECT` sets. Misconfigured non-`IDENTITY`
  primary keys (even when another column on the table is `IDENTITY`) and
  `INSTEAD OF INSERT` triggers that leave `SCOPE_IDENTITY()` as `NULL` fail
  closed and poison the transaction against commit. Incompatible combinations
  (`upsert`, `nested_create`, composite keys, `repository_mutations`,
  `schema_only`, non-`external_writable` schema policies, non-MSSQL backends)
  are refused at compile time.
- During `MutationPhase::Before` hooks on `mssql_identity` creates,
  `MutationEvent.id` is empty (`""`, never a fake `"0"`) because SQL Server has
  not assigned the key yet; `MutationPhase::After` receives the actual
  server-assigned key and post-image. `create_acknowledge = true` is supported
  for idempotent replay.

## 0.338.0 (Breaking)

### Separate private repository predicates from public GraphQL filters (#215)

**Action needed — Breaking** in `graphql-orm` and `graphql-orm-macros` `0.338.0`.
This reverses the earlier default that kept
explicit `#[filterable]` and `#[sortable]` terms public on unreadable columns:

- **Public SDL and input-field removal:** Columns marked `read = false`,
  `#[input_only]`, or `#[graphql(skip)]` (including `#[graphql(skip)]` without
  `read = false`) with `#[filterable(...)]` or `#[sortable]` no longer default
  into public GraphQL `WhereInput`, `OrderByInput`, `KeysetOrderByInput`, SDL,
  or semantic operation-catalog input members. Instead, the generated Rust
  `<Entity>WhereInput` and `<Entity>OrderByInput` retain their typed fields
  with `#[graphql(skip)]`, keeping them usable from trusted Rust repository
  callers (`EntityQuery`, `RepositoryQuery`, `keyset_page`, `aggregate`,
  `ReadPredicate::from_filter`) while keeping them off public GraphQL surfaces.
- **Client queries and persisted operations:** Existing GraphQL client queries,
  persisted operations, and pinned operation catalogs that filter or order by a
  `read = false`, `#[input_only]`, or `#[graphql(skip)]` column now fail GraphQL
  validation unless the host explicitly opts that field back in with
  `#[graphql_orm(filter = "public")]` or `#[graphql_orm(order = "public")]`.
  Regenerate and re-approve pinned SDL and operation catalogs where affected.
- **Empty `OrderByInput` compile diagnostic:** An entity whose only
  `#[sortable]` fields were unreadable or `#[graphql(skip)]` (and not opted into
  `order = "public"`) now fails to compile with an explicit empty-`OrderByInput`
  diagnostic instead of emitting an invalid empty GraphQL input object. Add a
  public `#[sortable]` field, opt an existing field into `order = "public"`, or
  remove the unusable public ordering surface.
- **Keyset cursor invalidation:** For any entity with at least one field that
  moved to repository-only exposure, the public `WhereInput` `to_value` identity
  no longer includes those omitted fields, so outstanding keyset cursors issued
  before the upgrade fail with `CURSOR_INVALID` after upgrade even when no
  repository-only predicate is active. Public-only entities (entities without
  repository-only filter fields) keep byte-identical cursor identities.
  Repository-only predicate **values** are never digested into client-visible
  cursor tokens; only active repository-only predicate **shape** (field paths
  and active operator names, recursing through `and`/`or`/`not` and relation
  filters) is bound.
- **`#[graphql_orm(private)]` default and explicit selectors:**
  `#[graphql_orm(private)]` continues to default to **no** filter or ordering
  (`Disabled`, no `WhereInput` or `OrderByInput` member) unless
  `filter = "repository"` or `order = "repository"` is also declared (in either
  attribute order, e.g. `#[graphql_orm(private, filter = "repository")]` or
  `#[graphql_orm(filter = "repository", private)]`). `private` fields always
  reject `filter = "public"` and `order = "public"` at compile time. Readable
  columns may also declare `filter = "repository"` / `order = "repository"` to
  restrict filtering or ordering to trusted Rust callers while keeping their
  automatic single-column database indexes and staying excluded from
  `RuntimeSchema::from_static_entities` public filters/sorts.
- **Hand-built column metadata literals:** `ColumnDef` and `FieldMetadata` add
  `is_repository_filterable` and `is_repository_sortable` so automatic index
  generation and trusted repository runtime conversion stay decoupled from
  public runtime GraphQL exposure. Hosts using `ColumnDef::new(...)` need no
  change; hand-written struct literals must include the two fields.
- **Protected-but-public filters and orderings:** Readable columns with
  `read_policy` remain publicly filterable/orderable and continue to enforce the
  current `FieldPolicy` before any SQL runs across root lists, nested
  `AND`/`OR`/`NOT`, count-only queries, GraphQL aliases, relation pages, nested
  relation filters, aggregates, and keyset cursor paths.

### Host scope matching for generated operation authorization (#207)

**Action needed** only for code that constructs
`graphql_orm_operation_catalog::GraphqlSemanticCatalog` (also re-exported as
`graphql_orm::graphql::orm::GraphqlSemanticCatalog`) with a struct literal:
add the new public field `scope_matching: GraphqlScopeMatchingMode::Exact`, or
build the catalogue with a `compose*` constructor instead. Adding a field to
this exhaustive struct is a Rust source break, so the change ships in the
breaking release with `graphql-orm-operation-catalog` 0.25.0. Hosts that only
use the `compose*` constructors, the generated catalogues or the serialized
forms need no action: exact, case-sensitive scope matching stays the default,
and exact catalogues keep every fingerprint and serialized byte.
`graphql-orm` and `graphql-orm-macros` 0.338.0 move in lockstep.

To keep a host's established scope semantics, such as hierarchical scopes or an
administrator scope, implement `graphql_orm::graphql::auth::ScopeMatcher` and
install it on the serving database:

```rust
use graphql_orm::graphql::auth::{ScopeMatchError, ScopeMatchRequest, ScopeMatcher, ScopeMatching};
use graphql_orm::graphql::federation::federation_sdl_with_scope_matching;

struct HostScopes;

impl ScopeMatcher for HostScopes {
    fn matches(&self, request: ScopeMatchRequest<'_>) -> Result<bool, ScopeMatchError> {
        // Delegate to the rules the host already applies elsewhere.
        Ok(request
            .granted_scopes()
            .iter()
            .any(|granted| host_rules_cover(granted, request.required_scope())))
    }
}

let db = Database::builder(pool)
    .scope_matching(ScopeMatching::host_custom(HostScopes))
    .build();
let schema = schema_builder(db.clone()).finish();
// Declare the same mode on every exported catalogue.
let catalog = graphql_orm_operation_catalog()
    .clone()
    .with_scope_matching(db.scope_matching_mode());
let semantic = graphql_orm_semantic_catalog()
    .clone()
    .with_scope_matching(db.scope_matching_mode())?;
// A Federation subgraph publishes the SDL that agrees with that catalogue.
let sdl = federation_sdl_with_scope_matching(
    &schema.sdl_with_options(SDLExportOptions::new().federation()),
    &catalog,
)?;
```

- The matcher decides one declared (or expanded template) scope at a time. The
  ORM keeps the any-of/all-of shape and never asks it about an empty
  requirement, an empty set, an unauthenticated request or the unsatisfiable
  placeholder scope. Entity, row and field policies, tenant restrictions,
  operation assurance and PostgreSQL RLS (`graphql_orm.has_scope` stays exact)
  are unchanged and independent of any grant.
- `Err` or a panic denies with `AUTHORIZATION_MISCONFIGURED`. The generated
  schema builders add the database's `ScopeMatching` to the schema data; a
  schema built by hand must add `db.scope_matching().clone()` too. Every
  generated entity access refuses, with `AUTHORIZATION_MISCONFIGURED` and
  before any SQL runs, a request whose schema or request data disagrees with
  its database: a missing or different host matcher on a host-matched
  database, or any host matcher on an exact database. `compose_schema_roots!`
  refuses root sets with different matchers
  (`RootSetCompositionError::ScopeMatchingMismatch`).
- A `#[graphql_orm_custom_operations]` root on a hand-built schema matches its
  declared scopes with the schema data's value, exactly when there is none. A
  handwritten resolver that reaches the pool, a repository or another resource
  without a generated entity access calls `db.admit_scope_matching(ctx)?`
  first.
- Open `Changed` subscriptions and described custom subscriptions ask the
  current matcher before each event and on the authority-recheck timer, so a
  matcher that reads current host state revokes an open stream; a matcher
  error or panic ends it with `SUBSCRIPTION_CONTINUITY_LOST`.
- A `host_custom` catalogue reports `scope_matching()` per scope-declaring
  operation, changes the authorization and router-export fingerprints (not the
  discovery fingerprint), and exports those requirements to the router protocol
  as `SubgraphOnly` custom policy. The semantic catalogue serializes
  `"scope_matching": "host_custom"` and binds it into its fingerprint; a
  consumer built before 0.25.0 refuses such a catalogue as an unknown field
  rather than assume exact matching.
- A Federation router also enforces the generated root `@requiresScopes`
  directives in the subgraph SDL with its own matcher (`graphql-orm-router`
  checks composed directives on root fields too, exactly by default). Publish
  the SDL of a host-matched subgraph through
  `graphql_orm::graphql::federation::federation_sdl_with_scope_matching` with
  the host-matched catalogue: it replaces those directives on host-matched root
  fields with `@federation__authenticated`, so the router still refuses
  unauthenticated callers and the subgraph decides the scopes. Published
  unchanged, the SDL fails closed: the router refuses callers only the host
  matcher admits. No router or router-protocol change is needed.

No database or AI schema module change. The generated SDL is unchanged; only
the opt-in host-matched export rewrites it.

### Conditional relation discriminators in Changed propagation witnesses (#211)

**Action needed — Breaking** in `graphql-orm` and `graphql-orm-macros` `0.338.0`
if any entity
declares either of two previously accepted shapes on an upward-propagated
relation (`propagate_change = "up"`):

1. A `read = false` relation with `propagate_change = "up"` whose local or
   target join keys are unreadable/private (now rejected at compile time).
2. A conditional `propagate_change = "up"` relation whose `source_condition` or
   `target_condition` column is `subscribe = false`, `#[graphql(skip)]`, or
   uses a custom subscription resolver (now rejected at compile time).

To migrate affected entities, either make the join key / discriminator column
statically GraphQL-readable and subscribable or remove `propagate_change = "up"`
from that relation. Hosts without those two shapes require no action:
`graphql-orm` and `graphql-orm-macros` 0.338.0 move in lockstep and preserve
existing unconditional `Changed` propagation.

- Upward relations (`#[relation(..., propagate_change = "up")]`) that also
  declare `source_condition(field = "...", equals = ...)` and/or
  `target_condition(column = "...", equals = ...)` now carry those static
  predicates in compact `PropagationEdge` descriptors and server-only
  `SubscriptionEventSource` provenance witnesses.
- At write/queue time, hoisted runtime helpers (`propagate_relation_hop`) check
  `source_condition` against the source row and apply `target_condition` when
  selecting candidate parents inside the mutation transaction. False, null, or
  unmatched discriminators suppress the hop cleanly without inferring parent
  ownership from colliding keys.
- At subscriber release time, `authorize_provenance` re-proves `source_condition`
  and `target_condition` against the current committed source and target rows
  for current-parent events (and re-proves `target_condition` plus
  `source_condition`/`target_condition` `FieldPolicy` authority for
  delete-origin and former-parent relation-transition events). Mutating a
  discriminator (for current-parent events), changing the target column,
  deleting the source row, rolling back the transaction, or revoking
  authorization between queueing and release suppresses delivery.
- Compile-time checks reject unknown, type-mismatched, private, unreadable, or
  unsubscribable condition columns on upward-propagated relations, and preserve
  existing `server_only_key` and `internal_key` propagation refusals.
- Read-only external parents (`schema_policy = "external_read_only"`) remain
  strictly read-only with no schema or target writes. See
  [Conditional Polymorphic Relations](docs/reference/graphql-orm/entities-and-relations.md#conditional-polymorphic-relations)
  and
  [Subscription release authorization](docs/reference/graphql-orm/entities-and-relations.md#subscription-release-authorization).

## Breaking release (AI 0.423.0, unreleased)

### Identify provider adapters by kind and profile (#1036)

**Action needed** in `graphql-orm-ai` `0.423.0` for hosts that implement
`AiProvider`, call a provider method of `AiRuntime` directly, or match on the
Codex-named variants of `ProviderError` or their diagnostic codes. Adapters are
identified by `ProviderAdapterId` (kind and provider profile), so one runtime can
hold several local harnesses; `AiProvider::adapter_id` replaces `provider_kind`,
and the errors have provider-neutral names and codes. A runtime with several
adapters of one kind needs the run selection reader on its executor. Unknown
informational fields and notifications of a harness no longer end the turn; the
rule is a heuristic on names and discriminator values, and reviewed harness
versions remain the primary guard. `graphql-orm-ai-harnesses` `0.11.0` follows with
no action. No database, GraphQL schema or `AI_SCHEMA_MODULE_VERSION` change beyond
the AI schema module `0.95.0` of AI 0.421.0. The
[AI migration guide](crates/graphql-orm-ai/MIGRATION.md#04210-to-04230-provider-adapters-by-identity-and-neutral-provider-errors-1036)
has the steps with before and after code.

## Breaking release (router 0.38.0, unreleased)

### 1. Move hosts that run the router themselves to ntex 4 (#1496)

**Action needed** in `graphql-orm-router` `0.38.0` for a program that awaits
`RouterConfig::prepare` or `PreparedRouter::run*` on its own ntex runtime. The
router now uses `hive-router` 0.3.27 and ntex 4, so change that program's own
dependency from `ntex = "3"` to `ntex = "=4.11.1"`. Otherwise it fails to compile
or gets a `RouterErrorKind::Runtime` error that names the fix. A program that
also depends on `hive-router` directly must move it to `=0.3.27`.

`graphql_orm_router::run`, `run_with_listener` and the `graphql-orm-router`
binary start the right runtime themselves. No configuration, Rust signature,
database or AI schema module changes.

Every router deployment should also check its HTTP clients, proxies, alerts and
subgraph timeouts: the router refuses some malformed requests and invalid input
that it accepted before, and some error codes and paths changed. Test your
largest operations as well: a new limit on planning cost can refuse operations
that nest selections on interfaces or unions several levels deep, and mutations
with many root fields that each need several subgraph requests. A field with
`@requires` on an entity type with more than one key, counted over all subgraphs,
can no longer be selected; if you need one, change the keys first or stay on the
0.37 releases. The
[router migration guide](crates/graphql-orm-router/MIGRATION.md#0379-to-0380-hive-router-0327-and-ntex-4-1496)
lists each change. Router 0.38.0 keeps everything 0.37.9 added, including
`subscriptions.maxResultBytes` and the per-connection WebSocket result budget;
coming from 0.37.8 or earlier, apply the router's 0.37.8 to 0.37.9 steps too.

## 0.337.0: relation-scoped read predicates and committed relation-transition invalidation (#248, #255)

**No action** required for existing schemas and hosts. `graphql-orm` and
`graphql-orm-macros` 0.337.0 move in lockstep with no SDL, fingerprint, or
existing trait-signature changes.

### Opt-in relation-scoped read predicates (#248)

`RowPolicy::relation_read_predicate` defaults to `Ok(None)`. To narrow a
specific generated static GraphQL relation with a server-owned `ReadPredicate`
(for example intersecting a source head identity and a current inventory
generation) without changing the target entity's global
`RowPolicy::read_visibility` or root-query audience:

1. Override `RowPolicy::relation_read_predicate` on your row policy and inspect
   the `RelationReadScope` descriptor (`parent_entity()`,
   `relation_rust_name()` or `relation_name()`, `target_entity()`,
   `is_multiple()`, `surface()`).
2. Return `Ok(Some(predicate))` for the target relation (using `ReadPredicate`
   constructors such as `ReadPredicate::column`, `ReadPredicate::related`, and
   `ReadPredicate::and`) and `Ok(None)` for all other relations.
3. The ORM validates the target entity, backend, and composition budgets,
   narrows the target's `ReadVisibility` with `ReadVisibility::narrow` (`AND`),
   keeps residual `can_read_row` checks intact for `CallbackOnly` and
   `Prefilter` targets, and applies the conjunction before per-parent
   pagination, authorized counts, `#[relation(filter)]`, and
   `#[relation(order_aggregate = ...)]`. Any hook error or over-budget
   predicate fails closed before child SQL executes.

A row policy that wraps another must forward `relation_read_predicate` to the
inner policy for host entities; otherwise the trait's default `Ok(None)`
shadows the inner policy's opt-in. `graphql-orm-ai` 0.424.1 does this for
`AiProjectionPolicy`.

See
[Relation-Scoped Read Predicates](docs/reference/graphql-orm/strict-authorization.md#relation-scoped-read-predicates)
for contract details.

### Former-parent invalidation for committed relation transitions (#255)

Generated `Changed` subscriptions now also learn when an update moves a child
away from a parent, but the former parent's invalidation is suppressed unless
the host opts in, so existing deployments deliver exactly what they delivered
before.

To invalidate former parents, override the new default-deny
`RowPolicy::can_read_relation_transition`. It is asked only after the
subscriber passed every current check on the source row and the former parent
(entity, read visibility including RLS, row, key, mapped relation and relation
fields, and the source's `Changed` operation scope and assurance). Decide with
the current request context whether this subscriber may learn that the source
row used to reference the former parent:

```rust
fn can_read_relation_transition<'a>(
    &'a self,
    ctx: Option<&'a async_graphql::Context<'_>>,
    _db: &'a Database,
    _surface: EntityAccessSurface,
    transition: &'a RelationTransition,
    source_row: &'a (dyn std::any::Any + Send + Sync),
    former_target_row: &'a (dyn std::any::Any + Send + Sync),
) -> BoxFuture<'a, async_graphql::Result<bool>> {
    Box::pin(async move {
        // Enforce tenant/owner rules that also cover the historical tuple.
        Ok(transition.is_committed() && same_tenant(ctx, source_row, former_target_row))
    })
}
```

`RelationTransition` is opaque and issued only by the committing transaction.
It exposes the source and target entities, relation, complete source key,
former and new mapped tuples, former and new target keys and its commit state.
Hosts that drain events early with `MutationContext::emit_queued_events` should
note that a transaction which moves a propagated relation away from an
existing parent now holds every queued event until commit.

A transaction releases one transition per source row and relation: its net
move from the tuple the transaction first found to the tuple it committed,
including moves made by mutation hooks. Intermediate moves are superseded
before commit and are never passed to `can_read_relation_transition`.

A row policy that wraps another must forward `can_read_relation_transition`
to the inner policy, as it forwards `can_read_deleted_preimage`; otherwise the
trait's default denial shadows the inner policy's opt-in. `graphql-orm-ai`
0.424.1 does this for `AiProjectionPolicy`.

## 0.336.0: authenticated cursor-bound policy clocks for row policies (#222)

**No action** required for existing schemas, hosts, or `RowPolicy`
implementations. `graphql-orm` and `graphql-orm-macros` 0.336.0 move in
lockstep with no SDL, cursor-format, or trait-signature changes.

Hosts whose `RowPolicy` enforces time-windowed row visibility (such as
timestamp-based expiry cutoffs) across multi-page continuations can opt in by
reading `PolicyAuthority::cursor_policy_clock` or
`PolicyAuthority::policy_clock` inside `RowPolicy::read_visibility_with_authority`
and `RowPolicy::can_read_row_with_authority`:

- On clock-bound authorized pages
  (`EntityQuery::fetch_authorized_page_with_clock` or `fetch_authorized_page`
  configured with `AuthorizedPageRequest::with_pinned_clock` /
  `with_exact_clock`), page 1 delivers the host-supplied request clock and
  continuations authenticate the `gomp2` cursor before invoking `RowPolicy`,
  delivering the verified pinned clock as `CursorPolicyClock::effective_clock`.
- Policies that strictly require a cursor-bound clock fail closed when
  `authority.cursor_policy_clock()` is `None` (including on `gomp1` pages).
- Current entity, row, and field authorization is still evaluated fresh on
  every page; a pinned cutoff clock never freezes caller authority.

## 0.335.0: same-backend multi-source schemas, composite-key and acknowledged GraphQL writes, and transaction lock observation (#1616, #1617, #1618, #1622)

**No action** required for existing schemas and hosts. `graphql-orm` and
`graphql-orm-macros` 0.335.0 move in lockstep and ship four independent,
opt-in changes.

### 1. Same-backend multi-source composed schemas (#1616)

**No action** required for existing schemas. A schema with one root set per
backend builds, registers and resolves its databases as before, and needs no
source label.

To serve two root sets from one backend, for example a read-only and an
`external_writable` SQL Server set behind two logins:

1. Give each set on the shared backend a distinct `source_label: "..."` in
   `compose_schema_roots!`. A shared backend without labels, or with a repeated
   or blank label, is a compile error.
2. Label each handle with the same value: `Database::with_source_label("...")`
   or `DatabaseBuilder::source_label("...")`. `try_schema_builder` refuses a
   missing label (`SourceLabelMissing`), another set's label
   (`SourceLabelMismatch`) and, for SQL Server, a pool opened for writes on a
   read-only set or a read-only pool on an `external_writable` set
   (`DatabaseAccessModeMismatch`).
3. In handwritten resolvers of such a schema, replace
   `ctx.data::<Database<B>>()` with
   `request_root_set_database::<schema::<label>::RootSet>(ctx)`: a shared
   backend has no handle looked up by backend type, and the ORM's own lookups by
   backend type alone fail closed there.

Every entity of a set is bound to that set's handle, and each set keeps its own
`Changed` event senders. Cross-set relations stay rejected, and a nested create,
relation filter or registered dependent-delete cascade that would reach another
set's handle is refused. `graphql-orm-macros` 0.335.0 moves in lockstep.
[Composed multi-backend root sets](docs/reference/graphql-orm/composed-root-sets.md#same-backend-root-sets)

### 2. Composite-key GraphQL create, update and delete mutations (#1617)

**No action** required. Existing composite-key entities, including those with
`repository_mutations = true`, keep their SDL, operation catalogue and Rust API.

- `graphql-orm-macros` (`0.335.0`) generates GraphQL mutations for a
  composite-key entity that lists them in `mutation_shapes`, for example
  `mutation_shapes = "create,update,delete"`:
  - `create<Entity>(input: Create<Entity>Input!)`, where the input carries
    every key field;
  - `update<Entity>(key: <Entity>KeyInput!, input: Update<Entity>Input!)`,
    where the update input has no key field;
  - `delete<Entity>(key: <Entity>KeyInput!)`.

  Entities with a managed version also get `expectedVersion: Int`, as
  single-key update and delete do.
- Each mutation targets exactly the complete key. Update and delete lock the
  row first, check the row policy on it, and run the exact-key statement in
  the same transaction as the field write policies, `WriteInputTransform`, the
  `MutationHook` `Before` and `After` calls, the check of the written row and
  the `Changed` event. A row that is missing or that the caller cannot see is
  reported as not found.
- The opt-in also generates the composite repository writes that
  `repository_mutations = true` generates. Both need a registered
  `EntityPolicy` provider: a database without one refuses the GraphQL
  mutations with `AUTHORIZATION_MISCONFIGURED`.
- The key fields must be at least two persisted, non-null, client-supplied
  fields. Listing `upsert`, `update_many` or `delete_many` is a compile error,
  as are a composite key on an `external_read_only` entity, on a SQL Server
  entity that is not `external_writable`, and a `transient_input` named like
  the `key` argument. A `#[primary_key]` on a `#[skip_db]` or relation field
  is also a compile error on an entity that declares `mutation_shapes` and at
  least two primary-key fields; earlier releases silently left such a field
  out of the key.
- A key field named `id` is client-supplied on these entities, so a secret or
  `non_exportable` `id` key is reported as a hidden `Create<Entity>Input`
  member.
- `graphql-orm` (`0.335.0`) runs the new mutations. Their hook events carry
  the complete key as the event id, in the `composite_key_id` form that
  composite creates already use.

### 3. Create-side acknowledge without write (#1618)

**No action** required. Entities without the new option keep their SDL,
operation catalogue, fingerprints and Rust API.

- `graphql-orm-macros` (`0.335.0`) accepts `create_acknowledge = true` on an
  entity with an available generated GraphQL create: a standard create, a
  composite-key create selected by `mutation_shapes` (#1617) or an
  `append_only` create with a single or composite key. The entity's
  `<Entity>Result` gains `replayed: Boolean!`, which is `false` for every
  write and refusal. Rust code that builds that result with a struct literal
  must add `replayed: false` after opting in; `ok` and `err` are unaffected.
  The option is a compile error without an available create, on
  `repository_entity` and with nested creates.
- `graphql-orm` (`0.335.0`) adds
  `MutationContext::acknowledge_create_without_write::<E>(key)` and
  `can_acknowledge_create_without_write::<E>()`, with `key` the entity's
  `<Entity>Key`, and the `CreateAcknowledge` trait the macro implements for
  opted-in entities. Only the `Before` hook of the entity's generated GraphQL
  create may acknowledge. The create then inserts nothing, skips the row
  post-image check, the `After` hook, the `Changed` event, the change journal
  and `notify_with`, and commits what the hook wrote. The named row must exist
  in the transaction, or the create rolls back with `CONFLICT`. The payload
  row is always re-read by key after the commit under the `GraphqlMutation`
  read policy, so a row the caller cannot read is `null`.
- Any other call is refused with `CONFLICT` and marks the transaction refused,
  as `acknowledge_without_write` is: another entity, a second call, the
  `After` phase, updates, deletes, upserts, repository and transaction writes
  and nested hook writes. An acknowledgeable create runs in a `StateMachine`
  transaction, like an upsert.

### 4. Classify internal-error causes and observe transaction lock timing (#1622)

**No action.** This change alters no GraphQL response, schema, migration or
signature.

- Every `graphql_orm::internal_error` event now has the fields `cause` and
  `retryable`, also without `GRAPHQL_ORM_LOG_INTERNAL_ERRORS`. A failed commit
  of `Database::transaction` or `Database::retention_transaction` adds
  `outcome = "unknown"`. Log pipelines that match on the exact field set of the
  event see the new fields; `detail` still appears only under the opt-in.
- A `TransactionError::Retryable` returned because the transaction could not
  begin now holds a public error whose `is_retryable()` is `true`, as one raised
  inside the callback already did. After a failed commit the public error's
  `is_retryable()` stays `false`, whatever the variant, and the event carries
  `retryable = false` with `outcome = "unknown"`: the server may have kept the
  write, so re-running non-idempotent work could apply it twice. A transaction
  refused and rolled back before `COMMIT` has no `outcome` field.
- To find long lock holders, install an observer and label the operations:

```rust
use graphql_orm::db::{TransactionObservation, TransactionOperationLabels, with_transaction_operation};
use std::time::Duration;

let db = db.with_transaction_observer(|observation: &TransactionObservation| {
    if observation.hold_duration > Some(Duration::from_millis(500)) {
        tracing::warn!(
            operation = observation.operation.as_deref(),
            outcome = observation.outcome.as_str(),
            lock_wait_ms = observation.lock_wait.as_millis() as u64,
            hold_ms = observation.hold_duration.map(|held| held.as_millis() as u64),
            "long write transaction"
        );
    }
});
let schema = schema_builder(db.clone())
    .extension(TransactionOperationLabels)
    .finish();
with_transaction_operation("nightly-import", run_import(&db)).await;
```

The observer runs inline when each transaction ends; keep it fast and
non-blocking. See
[runtime and writes](docs/reference/graphql-orm/runtime-and-writes.md#observing-transaction-lock-timing).

## Breaking release (ORM 0.334.0, unreleased)

### Run SQLite writes under the write lock from their first statement (#1564)

**Action needed** only for hosts on SQLite whose mutation hooks or write
transforms write through a second database connection, or do slow work, after
they have used the write's own transaction (`MutationContext` in a hook,
`WriteInputContext` in a transform). Everyone else: no action. PostgreSQL and SQL Server behave as before.

**What changes.** Generated and repository writes, `compare_and_swap`, writes by
composite key, search index rebuilds and migrations used to read first and ask
SQLite for the write lock later. If another connection was writing, SQLite
refused that at once with `database is locked`, whatever `busy_timeout` said.
They now hold the write lock from their first statement, so they wait for up to
the pool's `busy_timeout`.

**What can break.** A `Before` hook on a create still runs before the create's
first statement, and may write through another connection at that point. Once the
hook or transform has used the write's transaction, the write holds the lock:

- With a database file, the other connection waits for its `busy_timeout` and
  then fails with `database is locked`. This combination already failed before,
  either at that point or when the write itself ran.
- With a shared in-memory database and more than one connection, it used to work.
  SQLite now makes the second connection wait without a timeout, so the request
  hangs until it is dropped.
- Slow work in the hook, such as an HTTP call, now blocks other writers for as
  long as it takes.

**What to do.** Make the extra write part of the same transaction, or run it
after the commit:

```rust
// Before: a second connection, after a read through the hook's own context.
let rows = hook_ctx.fetch_rows("SELECT ...", &[]).await?;
sqlx::query("INSERT INTO audit_log (note) VALUES (?)").bind(note).execute(&pool).await?;

// Either: the same transaction. It commits and rolls back with the write.
hook_ctx.execute("INSERT INTO audit_log (note) VALUES (?)", &[SqlValue::String(note)]).await?;

// Or: after the commit, on any connection.
hook_ctx.defer(move |db| async move {
    sqlx::query("INSERT INTO audit_log (note) VALUES (?)")
        .bind(note)
        .execute(db.pool())
        .await
        .map(drop)
});
```

Move slow work to `defer` as well, or do it before the mutation.

**Also changed on SQLite, no action needed:**

- A failed write finishes its `ROLLBACK` before it returns, so the lock is free
  when the caller sees the error.
- A write or migration that is cancelled, times out, meets a full database or a
  `RAISE(ROLLBACK)` trigger never returns a connection to the pool with an open
  transaction, a held lock or foreign keys switched off.
- Reading the migration state, for example with `SchemaManager::current_version`,
  takes no write lock and works on a read-only database, as long as the
  migration history table exists in its current form.
- `Database::transaction(TransactionMode::Default, ...)` is unchanged: it stays
  deferred, so use `TransactionMode::StateMachine` when the callback reads before
  it writes.

## 0.333.6: primary-key paging for in-transaction mutation queries (#1577)

**No action** required for callers, schemas, or existing snapshots.

- `graphql-orm` (`0.333.6`) adds `MutationQuery::after_primary_key(&[SqlValue])`
  so callers paging inside a `MutationContext` transaction can restrict reads to
  rows strictly after a previous primary key in ascending primary-key order with
  constant query size instead of growing `not_in` lists, while preserving
  entity, row, and field read policies and scan-budget limits.
- Value binding and collation handling reuse the keyset cursor machinery so the
  predicate and `ORDER BY` agree across SQLite, PostgreSQL, and SQL Server
  (including PostgreSQL `CITEXT`/`CHAR`/ICU and SQL Server `VARCHAR`/`NVARCHAR`
  collations). Supported primary-key columns are non-null integers, UUIDs (in
  canonical lowercase text form on SQLite as written by the ORM), and
  non-temporal, non-decimal text columns; unsupported key types, mismatched
  `SqlValue` variants, nulls, wrong arity, and explicit ordering (`order_by`,
  `order_by_fields`, `default_order`) fail closed with `INVALID_INPUT`.
- `graphql-orm-macros` (`0.333.6`) moves in lockstep with no macro code changes.

## 0.333.5: enum columns typed in generated inputs (#1588)

**No action** required for callers, schemas, or existing snapshots.

- `graphql-orm` (`0.333.5`) and `graphql-orm-macros` (`0.333.5`) add the field
  option `#[graphql_orm(enum_text)]`. It stores an async-graphql enum as its
  GraphQL value names in a text column and shows the enum in generated inputs,
  outputs and filters. See
  [enum text fields](docs/reference/graphql-orm/macros-and-attributes.md#enum-text-fields).
- Entities without the option keep their SDL, migrations, catalogues and
  fingerprints. A field that stores an enum with `json` still shows `JSON` in its
  inputs.
- `RuntimeSchema::from_static_entities` refuses entities that use the option.
- Reading the semantic metadata of an entity with a filterable `derived_scalar`
  that has an `enum_type` panicked. The field and its filter now have the kind
  `Enum`. A derived enum with `filterable = false` keeps its metadata.
- On SQL Server, an upsert of an entity with `exact_string_filters = true` and a
  `String` in its conflict key failed with error 468 when the column had another
  collation than the database, which includes the `Latin1_General_100_BIN2` that
  the option declares. The batch now compares such a key with the parameter. The
  SQL of entities without the option is unchanged.

### Moving an enum from `json` to `enum_text`

A `json` field stores a JSON string under the enum's **serde** name, such as
`"in-review"` with the quotes. `enum_text` stores the **GraphQL** name, such as
`IN_REVIEW` without quotes. Changing only the attribute makes every existing row
fail to decode. The ORM does not rewrite the rows, and a generated migration does
not either: on PostgreSQL it would turn the quoted JSON into text.

1. Compare the two spellings of every variant: `#[serde(rename…)]` against
   `#[graphql(name…)]` and `rename_items`. The default serde name is the Rust
   name (`InReview`) and the default GraphQL name is `IN_REVIEW`.
2. List what is stored with `SELECT DISTINCT state FROM jobs`, and make sure that
   the mapping covers every value.
3. Stop the writers, take a backup, and run the statements for your database
   **before** you deploy the new attribute and before you plan a generated
   migration. Use your own names; these examples map `open`, `in-review` and
   `done` to `OPEN`, `IN_REVIEW` and `SIGNED_OFF`. `ELSE` keeps an unmapped value
   with its JSON quotes, so it fails on read and cannot become another value by
   accident. JSON `null` stays the text `null` and fails too; map it to SQL `NULL`
   yourself if your rows have it.
4. Run the query of step 2 again: only GraphQL names may be left.

SQLite:

```sql
UPDATE jobs SET state = CASE state
  WHEN '"open"' THEN 'OPEN'
  WHEN '"in-review"' THEN 'IN_REVIEW'
  WHEN '"done"' THEN 'SIGNED_OFF'
  ELSE state END;
```

PostgreSQL, where the `json` column is `JSONB`. Drop a column default first and
set it again as text afterwards:

```sql
ALTER TABLE jobs ALTER COLUMN state TYPE TEXT USING CASE state::text
  WHEN '"open"' THEN 'OPEN'
  WHEN '"in-review"' THEN 'IN_REVIEW'
  WHEN '"done"' THEN 'SIGNED_OFF'
  ELSE state::text END;
```

SQL Server, where the `json` column is `NVARCHAR(MAX)`. Keep `NULL` for an
optional field, and drop a default constraint before `ALTER COLUMN`:

```sql
UPDATE jobs SET state = CASE state COLLATE Latin1_General_100_BIN2
  WHEN N'"open"' THEN N'OPEN'
  WHEN N'"in-review"' THEN N'IN_REVIEW'
  WHEN N'"done"' THEN N'SIGNED_OFF'
  ELSE state END;
ALTER TABLE jobs ALTER COLUMN state
  NVARCHAR(128) COLLATE Latin1_General_100_BIN2 NOT NULL;
```

Backups and change data taken before the change hold the old form. Clients that
sent JSON must send the enum value instead, because the input type changes.

## 0.333.3: consolidate SQL Server owned-lane integration test binaries (#771)

**No action** required for callers, schemas, or existing snapshots.

- `graphql-orm` (`0.333.3`) and `graphql-orm-macros` (`0.333.3`) keep the same
  public Rust APIs, macro code generation, GraphQL SDL, catalogues, and runtime
  behavior.
- Seven `crates/graphql-orm/tests/` integration test binaries that run in the
  owned SQL Server lanes are consolidated into two themed harnesses
  (`read_predicate_closure_contracts` and `portable_quoting_and_row_scopes`)
  with identical test coverage and updated CI and lane-runner references.

## 0.333.1: consolidate PostgreSQL owned-lane integration test binaries (#771)

**No action** required for callers, schemas, or existing snapshots.

- `graphql-orm` (`0.333.1`) and `graphql-orm-macros` (`0.333.1`) keep the same
  public Rust APIs, macro code generation, GraphQL SDL, catalogues, and runtime
  behavior.
- Eighteen `crates/graphql-orm/tests/` integration test binaries that run on
  PostgreSQL in the owned lanes are consolidated into four themed harnesses
  (`postgres_rls_contracts`, `postgres_legacy_write_contracts`,
  `postgres_legacy_policy_subscriptions`, and
  `postgres_legacy_schema_relations`) with identical test coverage and updated
  CI, release, and lane-runner references.

## 0.333.0: take SQLite write locks immediately in managed search and journal upgrades (#1554)

**No action** required for callers, schemas, or existing snapshots.

- On SQLite, `RuntimeMigrationExecutor::reset_runtime_search` and
  `backfill_runtime_search` now run in `TransactionMode::StateMachine`
  (`BEGIN IMMEDIATE`). They acquire the write lock before reading search state
  or rows so a concurrent writer causes them to wait up to the pool's
  `busy_timeout` instead of failing immediately with `database is locked` on a
  read-to-write lock upgrade.
- Public `Database::transaction(TransactionMode::Default, ...)` remains deferred
  on SQLite so read-only application transactions do not serialize readers.
- Refused or failed SQLite change-journal upgrades
  (`ensure_change_journal_table`) now take `BEGIN IMMEDIATE` and finish their
  `ROLLBACK` before returning the error, preserving the original error even if
  rollback fails.
- Backup restore/import, SQLite change-journal upgrade, and
  `Database::transaction` / `Database::retention_transaction` (`StateMachine`
  mode) share a single `SqliteWriteLease` helper that releases the pooled
  connection after `COMMIT` and before emitting events or awaiting deferred
  after-commit callbacks. Dropping a cancelled future during or after
  `BEGIN IMMEDIATE` (including mid-`close_uncertain` after a failed commit or
  `RAISE(ROLLBACK, ...)`) queues rollback when needed, probes the connection,
  and settles SQLx's stuck transaction depth when SQLite already rolled back
  itself—preserving caller-built single-connection `sqlite::memory:` pools
  (`Database::new(pool)`) while closing connections that are unhealthy, still
  hold an unrecoverable open transaction, or lose cleanup on runtime shutdown.
  Dropping an active restore or write future outside a Tokio runtime panics
  inside SQLx (and closes the connection). Use
  `Database::connect_sqlite("sqlite::memory:")` when an in-memory database must
  survive connection retirement in those rarer cases.
- PostgreSQL and SQL Server isolation levels, lock acquisition, and
  change-journal upgrades are unchanged. In `Database::transaction` and
  `Database::retention_transaction`, setup failures before the callback runs
  (applying auth context, clearing retention context, or enabling the
  PostgreSQL change journal) now also await `ROLLBACK` before returning the
  original error (callback errors and refused writes already awaited
  `ROLLBACK`).

## 0.332.1: gate chrono dev-dependencies and inherit workspace dependencies (#1539)

**No action.** `graphql-orm` (`0.332.1`), `graphql-orm-macros` (`0.332.1`), and
`graphql-orm-operation-catalog` (`0.24.1`) keep the same public Rust APIs,
GraphQL SDL, catalogues, runtime behavior, and packaged dependency requirements
on default and non-chrono lanes. `graphql-orm`'s dev-dependencies no longer
enable `sqlx/chrono` or `async-graphql/chrono` outside `chrono` lanes; the
opt-in `graphql-orm/chrono` feature now enables `async-graphql/chrono` alongside
`sqlx/chrono` (matching `time`). Repeated inline dependencies now inherit from
`[workspace.dependencies]`. No schema or data migration is needed.

## 0.332.0: take SQLite restore write locks immediately and finish rollback before returning (#1534)

**No action** required for callers, schemas, or existing snapshots.

- On SQLite, `GraphqlOrmBackupRuntime::restore_backup_rows` and
  `GraphqlOrmBackupRuntime::import_table_rows` in `RestoreMode::EmptyDatabase`
  now open their transaction with `BEGIN IMMEDIATE` instead of a deferred
  `BEGIN`. They take the write lock before checking table emptiness, so a
  concurrent writer causes restore to wait up to the pool's `busy_timeout`
  rather than failing immediately with `database is locked` when upgrading from
  a read transaction to a write transaction.
- A refused or failed restore finishes its `ROLLBACK` before returning the
  error, and returns the original restore error even if the rollback itself
  fails (for example, when a trigger rolls the transaction back).
- **Caller-built single-connection `sqlite::memory:` pools (`Database::new(pool)`):**
  ordinary refused restores, failed commits that roll back cleanly, and
  restores cancelled after `BEGIN IMMEDIATE` on an active Tokio runtime keep
  the pooled connection open and preserve the in-memory database. In the rarer
  cases where the connection cannot safely return to the pool—cancellation
  while `BEGIN IMMEDIATE` itself is in flight, cancellation outside a Tokio
  runtime or while the runtime is shutting down, or a `RAISE(ROLLBACK, ...)`
  trigger / full database that leaves SQLx's transaction depth stuck (including
  when cancelled at that moment)—closing that sole connection clears the
  in-memory database. Use `Database::connect_sqlite("sqlite::memory:")`, which
  retains a keeper connection, when an in-memory database must survive
  connection retirement.
- `RestoreMode::DryRun` stays free of writes and takes no database lock.
- On PostgreSQL, a refused or failed restore now awaits `ROLLBACK` before
  returning the error, so on a stalled connection the original error arrives
  after the rollback finishes or times out; SQL statements, restore safety
  checks and their order, and SQL Server behaviour are unchanged.

## 0.331.0: page every stored form and reject SQLite NULLs in required columns (#1522, #1525, #1546)

**Action needed** on SQLite if a live table holds `NULL` in a column that an entity
reads as a non-`Option` field, and on SQL Server if a keyset orders by a `VARCHAR` or
`CHAR` column with an `SQL_` or binary collation that has no `mssql_type`. **No
action** otherwise. SDL, catalogues, order fingerprints, authorization predicates and
index plans are unchanged, and no database migration is needed.

### 1. SQLite `NULL` in a non-`Option` field (#1522)

`sqlx` skips its type check for `NULL` on SQLite, so such a read returned `0`, `0.0`,
`false`, `""` or an empty `Vec`. It now fails with `sqlx::Error::ColumnDecode`
(`UnexpectedNullError`) naming the column, as on PostgreSQL and SQL Server. The same
applies to `SqliteBackend::try_get_i64`, `try_get_f64` and `try_get_string`.
`Option<T>` fields still return `None`.

To find the rows before upgrading:

1. Run `SchemaManager::validate_against_entities` (or `validate_target`). It lists
   every live column that lacks its `NOT NULL` constraint as
   `SchemaDiagnosticKind::NullabilityMismatch`.
2. For each one, run `SELECT rowid, * FROM <table> WHERE <column> IS NULL`.
3. Backfill those rows and add the constraint, or declare the field `Option<T>`.

A host scalar may decode `NULL` to a value of its own. `sqlx` gives the ORM no way to
tell it from a newtype that passes `NULL` on to `i64`, so `NULL` in a required field
of that type fails too. Declare the field `Option<T>` and map `None` in the host:

```rust,ignore
// Before: Level decoded NULL to Level::Unknown.
level: Level,
// After: None is the former Level::Unknown.
level: Option<Level>,
```

### 2. Keyset cursors carry the stored value (#1525)

A cursor used to carry the decoded value of the last row. When that did not compare
equal to the stored value, the next page skipped rows, repeated them or never ended.
A cursor now carries the stored value, so these listings page completely in both
directions without changes to the data:

- **SQLite:** upper-case and unhyphenated UUIDs, RFC 3339 dates of runtime schemas in
  any accepted spelling (typed entities write `2024-01-01T00:00:00Z`), booleans other
  than `0` and `1`, `f32` fields, infinities, and values in another storage class.
- **PostgreSQL:** `CHAR(n)`, `citext` and domains over them, infinities and `NaN`. The
  cursor parameter takes the type of the column, so its index is still used.
- **SQL Server:** columns with `mssql_type = "VARCHAR(n)"`, `"VARCHAR(MAX)"` or
  `"CHAR(n)"` under every collation, and booleans in `INT` and `SMALLINT` columns.

Runtime-schema cursors also return every float exactly (#1546). Before, a listing
ordered by a float, or a search ordered by relevance, could refuse its own cursor as
invalid.

**Cursors issued by an earlier version.** A cursor over a canonical value is the same
in both versions. One over another stored form keeps its earlier, possibly wrong,
position: start such a listing again. During a rolling upgrade 0.328.0 refuses
runtime-schema cursors with a stored form, and cursors with an infinity, with `NaN` or
with a float that it could not read back exactly, as `CURSOR_INVALID`.

**Cursors that cannot continue.** The page is returned, and only continuing from the
row fails, with `CURSOR_INVALID`:

- A keyset connection orders by a field with `#[transform(read = "...")]`, and the
  transform changed the value by more than case or surrounding space. Generated
  GraphQL does not offer such orders. A connection cursor is readable, so it must not
  contain what the transform hides. Use an authorized scan, whose continuation is
  encrypted, or order by another field.
- A handwritten PostgreSQL entity returns `KeysetValue::String` for a column that is
  not text. Return the variant of the column type, such as `KeysetValue::Int`.

**SQL Server columns without `mssql_type`.** Their cursor bound is `NVARCHAR`, as in
0.328.0. Under an `SQL_` collation, or a binary collation with characters outside
ASCII, SQL Server sorts `VARCHAR` differently from `NVARCHAR`, and a traversal can
still skip rows. The ORM does not look up the type of each text column, because that
would add a query to every page. Find the columns with:

```sql
SELECT TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME, DATA_TYPE, COLLATION_NAME
FROM INFORMATION_SCHEMA.COLUMNS
WHERE DATA_TYPE IN ('varchar', 'char')
  AND (COLLATION_NAME LIKE 'SQL[_]%' OR COLLATION_NAME LIKE '%[_]BIN%');
```

Declare `#[graphql_orm(mssql_type = "VARCHAR(n)")]` (or `"CHAR(n)"`) on those that a
keyset orders by.

## 0.330.2: replace fixed waits and tight timeouts in ORM tests (#1542)

**No action** in `graphql-orm` / `graphql-orm-macros` `0.330.2`. Only test code
changes: no API, SDL, schema, dependency or runtime behavior changes, and no
database or AI schema-module migration is needed.

## 0.330.1: PostgreSQL `sslmode=verify-ca` with two rustls providers (#1545)

**No action** if the ORM opens your PostgreSQL connections, or if you do not use
`sslmode=verify-ca`. No API, SDL, schema or database migration is involved.

For `sslmode=verify-ca`, SQLx verifies certificates with rustls's process-wide
provider. A build with both `ring` and `aws-lc-rs`, for example the `postgres`
feature beside an HTTPS client, panicked there unless the application had installed
a provider. `Database::connect_postgres` and `connect_postgres_with_options` now
install the provider of the selected PostgreSQL feature, `ring` for `postgres`, if
the process has none. Certificate checks are unchanged.

If your application installs a provider itself, it must do so before the first
connect: during or after a `verify-ca` connect, `install_default()` can return an
error, so `install_default().expect(..)` can panic. Install one at startup if:

- your application builds its own `PgPool` with `sslmode=verify-ca`. That pool
  connects before the ORM sees it, so the panic remains possible; or
- HTTPS clients in the same process must keep hybrid post-quantum key exchange.
  Clients that follow the process-wide provider, such as the AI provider and
  router clients, use `ring` when they are created after such a connection.

```rust,ignore
rustls::crypto::aws_lc_rs::default_provider()
    .install_default()
    .expect("no other rustls provider is installed yet");
```

See [two rustls providers](docs/reference/graphql-orm/backends.md#sslmodeverify-ca-with-two-rustls-providers).

## 0.330.0: opt-in hybrid post-quantum TLS for PostgreSQL (#1467)

**No action.** The default features and every existing feature selection keep their
dependencies, TLS provider and behavior. No API, SDL, schema or database migration
is involved. `graphql-orm-ai` 0.411.0, `graphql-orm-ai-harnesses` 0.9.0 and
`graphql-orm-backup` 0.45.0 forward the new selection.

The new `postgres-hybrid-tls` feature is the `postgres` backend with SQLx's
`aws-lc-rs` provider. It offers the hybrid post-quantum group `X25519MLKEM768`
first and falls back to classical key exchange. To opt in:

1. Replace `postgres` with `postgres-hybrid-tls` on `graphql-orm`, `graphql-orm-ai`
   and `graphql-orm-ai-harnesses`, and `orm-postgres` with
   `orm-postgres-hybrid-tls` on `graphql-orm-backup`, in every crate of the build.
   Both selections together fail the build.
2. In your own `sqlx` dependency, replace `runtime-tokio-rustls` with
   `runtime-tokio`, and remove other `tls-*` features. SQLx prefers `ring` to
   `aws-lc-rs`, so otherwise the ORM refuses to connect with
   `Error::Configuration`. Native TLS features replace `aws-lc-rs` and its root
   certificates, and are refused only if the platform's library does not offer
   the hybrid group first.
3. If your application builds its own `PgPool`, call
   `graphql_orm::db::verify_postgres_hybrid_tls()` at startup. The ORM only logs
   an error when such a pool is wrapped in `Database`, and reports nothing for a
   `PgPool` that is passed to it directly.
4. On the server, use PostgreSQL 18 with OpenSSL 3.5 or later and put the hybrid
   group first: `ssl_groups = 'X25519MLKEM768:X25519:prime256v1'`. Other servers
   keep working with classical key exchange.

Your own `#[cfg(feature = "postgres")]` refers to your crate's features and does
not change. SQL Server connections are not covered; #1467 stays open for them.
See [Database client TLS](docs/reference/graphql-orm/backends.md#database-client-tls-and-post-quantum-key-exchange)
for verification steps and limits.

## 0.328.0: let an index supply the order of keyset reads (#1517, #1520)

**Action needed** on PostgreSQL for filtered keyset reads without a fitting index
(case 1), and on any backend for cases 2 and 3. GraphQL SDL,
schema targets, cursor format, order fingerprints and cursor binding are
unchanged, and a cursor issued by an earlier version continues at the same row.
No database or AI schema-module migration is needed.

Generated keyset pages, authorized scans, transaction keyset pages,
runtime-schema reads and runtime relation pages rendered a null rank
(`CASE WHEN column IS NULL THEN 1 ELSE 0 END`) and null checks for every order
column. No plain index could supply that order, so each page sorted every
matching row. For columns whose metadata is `nullable: false`:

- `ORDER BY` names the column alone, so a matching index supplies the order.
- The cursor predicate starts with a bound on the first order column, as in
  `a <= x AND (a < x OR (a = x AND b < y))`. A page starts at its position in the
  index instead of reading the rows before it.

Row order, caller filters and authorization predicates do not change. Nullable
columns, stored sort keys, derived scalars and handwritten `KeysetOrderColumn`
values keep their previous SQL; an order that starts with one gets no such bound.

1. **A filtered keyset read without a fitting index, on PostgreSQL.** Earlier
   versions always filtered first and sorted the result. The database can now also
   walk an index that starts with the order columns, the primary key's included, and
   apply the filter to each row. It does so when it expects to find the matches soon.
   If they sit at the far end of the order, it reads most of the table. This affects
   a first page, and a page near the end of the traversal that has to pass the rest
   of the table to fill up.

   Measured through the ORM with 300,000 rows, 1,500 matches that hold the oldest
   keys, page size 100, an index on the filter column and one on the order:

   | Read | 0.327.0 | 0.328.0 | 0.328.0 with a fitting index |
   |---|---|---|---|
   | PostgreSQL 17, first page, newest first | 4.4 ms | 19.0 ms | 1.9 ms |
   | PostgreSQL 17, later page, newest first | 4.2 ms | 3.3 ms | 2.7 ms |
   | PostgreSQL 17, last page, oldest first | 2.8 ms | 19.7 ms | 2.1 ms |
   | SQL Server 2022, first page, newest first | 31.5 ms | 16.5 ms | 3.4 ms |
   | SQL Server 2022, later page, newest first | 42.7 ms | 6.9 ms | 4.9 ms |
   | SQLite, first page, newest first | 4.6 ms | 4.1 ms | 3.6 ms |

   The cost on PostgreSQL grows with the table: with 1,000,000 rows, the first page
   went from 4 to 57 ms and the last page from 3 to 59 ms. Other data can be worse.
   When the matches are spread evenly, the new order is the faster one.

   SQL Server can choose the same kind of plan, but on this data no page took longer
   there than on 0.327.0 as long as a row lies behind it. A fitting index makes these
   reads faster there too.

   On both, a page with a cursor and no fitting index is slower when no row that the
   read may see is left behind it, because rows were deleted or changed since: 24 ms
   instead of 5 ms on PostgreSQL 17, and 386 ms instead of 43 ms on SQL Server 2022 for
   the first 15 or so runs.

   What to do: for each filtered keyset read on a large table, add an index on the
   columns filtered by equality followed by the keyset order, such as
   `(scope, created_at DESC, id DESC)`. To find affected reads on PostgreSQL, run
   `EXPLAIN (ANALYZE)` on the statement. An `Index Scan` whose `Filter` names your
   filter column, with a large `Rows Removed by Filter`, is this case; with a
   fitting index the column moves into `Index Cond`.
2. **A column that is declared `NOT NULL` but accepts `NULL` in the live
   database.** This can happen with an externally managed or hand-altered schema. A
   traversal that selects a row holding `NULL` in such an order column now fails or
   returns the row; it does not end without it. A row that the caller's filter or a
   row policy's SQL predicate excludes cannot cause the failure. A row that only a
   row callback would hide can: on PostgreSQL and SQL Server it does not decode, so
   the callback cannot judge it, as before. On SQLite only an authorized scan lets the
   callback decide; other keyset pages fail. On earlier versions PostgreSQL
   and SQL Server reads and runtime-schema reads failed with a decode error when
   they reached the row. Generated SQLite reads decode a `NULL` as the type's zero
   value (#1522); a cursor taken from such a row can still repeat rows, or pass over
   negative values. `SchemaManager::validate_against_entities` and
   `validate_target` report the difference as a `NullabilityMismatch` error. Run one
   of them, then either add the constraint or declare the field as `Option<T>`. For
   a runtime schema, set `nullable: true` on the field or add the constraint.
3. **An expression index built for the previous order.** If you created an index
   over the null-rank expressions, the rendered order no longer matches it. Replace
   it with a plain index as in case 1.

The check for case 2 costs one more statement on PostgreSQL and SQLite, and only
for the page that ends a resumed traversal in the direction that sorts `NULL`
last: ascending on PostgreSQL, descending on SQLite. A generated keyset page with a
cursor also runs it for the other direction when no row that the read may see is left
behind it. Other pages do not run it. It asks only whether such a row exists. An
authorized scan with a row callback reads the rows for the callback to judge, and
fails when there are 100 or more.

PostgreSQL 17 and SQLite read nothing for the check when the live column is
`NOT NULL`. PostgreSQL 16 and earlier use an index on the column, whatever its
collation; about 0.5 ms with a fitting index. Without an index they search the filtered
rows, which added about 3 ms for 15,000 matches. An observer sees the statement of a
generated read. SQL Server needs none.

A resumed page binds its first order value once more than before. Runtime reads
that sit exactly at `max_bind_parameters` need that limit raised by one for each
cursor.

**A page without a cursor no longer looks before itself.** Generated keyset pages
ran one more statement for `hasPreviousPage`, or for `hasNextPage` on a `last`
page. They now run it only when the request has an `after` or `before` cursor.
Without one, the flag is `false`, because such a page starts at the end of the
order. Transaction, runtime-schema and relation pages already worked this way, and
authorized scans have no such flag.

Rows that the caller's filter or a row policy hides never made this flag `true`,
and a callback that hides a row of the page still fails a repository read. The flag
could be `true` without a cursor in these cases, and is `false` now:

- A row was written before the first edge after the page's statement had run. If a
  row callback hid that row, the read failed with `forbidden`; it now succeeds.
- The first row's stored value does not compare equal to the value it decodes to,
  so the statement found the page's own row or a later one. Examples are `CHAR(n)`
  text on PostgreSQL, and a UUID stored as uppercase text or a `NULL` in a
  `NOT NULL` column on SQLite.

An observer sees one statement less for each first page.

**A page with a cursor only asks whether a row lies behind it.** The same statement
read the first such row in the page's order, which is the one farthest away for a
forward page. It is now `SELECT 1 AS found … LIMIT 1`, ordered outward from the page,
so it normally stops at the cursor's own row. It reads no column, and has the same
caller filter, row policy, cursor bound and auth context. The flag has the same value, with one difference: a row behind the
page that cannot be decoded no longer fails the page. A page that returns that row
still fails.

When a row callback applies, the statement still reads the first row in the page's
order, and the callback has to allow it, as before.

`KeysetOrderColumn::not_null()` is new. Use it in a handwritten
`AuthorizedKeysetEntity::KEYSET_ORDER` for a column whose constraint the database
enforces. With `order_sql` and `render_keyset_after`/`render_keyset_before`, your
own statement has no check for case 2 on PostgreSQL and SQLite.
`KeysetOrderColumn` implements `PartialEq`, and the marker is part of the value:
code that compares a generated `KEYSET_ORDER` with its own `KeysetOrderColumn`
values must add `.not_null()` to the matching columns.

See [Indexes for keyset orders](docs/reference/graphql-orm/pagination-migration.md#indexes-for-keyset-orders).

## 0.327.0: document the core ORM API and enforce `missing_docs` (#545)

**No action** in `graphql-orm` / `graphql-orm-macros` `0.327.0`. This release
adds documentation and lint attributes only: no signature, visibility, logic,
GraphQL SDL, schema or runtime behavior changes, and no database or AI
schema-module migration is needed.

The filter types, the `graphql::orm::core` modules `helpers`, `metadata`,
`migration_types`, `mutation_context`, `mutation_ops`, `mutation_query`,
`mutation_types`, `policies`, `schema_model`, `schema_snapshot` and
`transient_input`, and the `graphql::orm` modules `runtime_schema`,
`runtime_query`, `runtime_mutation`, `backup`, `dialect` and `query::traits` now
document every public item, and each module (together with `auth_context`,
`decimal`, `policy_handle`, `retention` and `sql_value`) denies `missing_docs`.
GraphQL input and enum types that async-graphql would otherwise describe in the
SDL are exempted item by item and documented at module level, so hosts'
reviewed SDL and schema fingerprints are unchanged. The `@transientInput`
directive function moved into a private module (re-exported at the same public
path) so its macro-generated items can carry the exemption; the generated code
and the directive's SDL are unchanged. Hosts that vendor or re-export these
types need not change anything.

The same release documents the remaining public API: the pagination, loader,
query builder and renderer modules (`query/*`, `authorized_pagination/*`,
`graphql::pagination`, `graphql::loaders`), `execution`, `migrations`,
`schema_manager`, `runtime_relation`, `runtime_key_read`, `runtime_backup`,
`search`, and the `runtime-graphql` module tree. A single crate-wide
`#![deny(missing_docs)]` in `lib.rs` now replaces the per-module attributes and
the `#![allow(missing_docs)]` in `graphql::federation`; it holds on `sqlite`,
`postgres`, `mssql`, `mssql-rustls` and with every optional feature enabled. The
GraphQL types `PageInfo`, `KeysetPageInput`, `AuthorizedScanInput`, `ScanStatus`
and `ScanPageInfo` are exempted item by item and described in module
documentation, as the filter types are. The `@changedWhere`,
`@federation__authenticated` and `@federation__requiresScopes` directive
functions moved into private modules (re-exported at the same public paths) so
their macro-generated items can carry the exemption; their generated code and
SDL are unchanged. Hosts need not change anything. Hosts that build with
`#![deny(missing_docs)]` of their own are not affected: the lint only covers
this crate.

## 0.326.0: hand-emitted query and mutation roots (#677)

**No action** in `graphql-orm` / `graphql-orm-macros` `0.326.0`. Update both
packages together, as always: the derives now name a hidden runtime module that
older `graphql-orm` releases do not have.

Entity derives no longer expand async-graphql's `#[Object]` for the generated
query and mutation roots. They emit the same objects directly, as field data
plus one dispatch arm per operation. These stay the same:

- SDL, the GraphQL registry metadata behind it, and the operation, resolver and
  semantic catalogues with their fingerprints;
- the names, paths and methods of the generated Rust root types;
- error text, codes, paths and locations, and the order in which argument
  decoding, context lookup and authority checks run;
- Federation entity resolution.

No database migration is needed. Hand-written `#[Object]` roots and resolvers
are unaffected.

## 0.325.2: order a timing-dependent hook test (#1536)

**No action** in `graphql-orm` / `graphql-orm-macros` `0.325.2`. Only a test
changes: no API, SDL, schema, dependency or runtime behavior changes, and no
database or AI schema-module migration is needed.

## 0.325.1: document database client TLS key exchange (#1467)

**No action** in `graphql-orm` / `graphql-orm-macros` `0.325.1`. This release
changes documentation only: no API, SDL, schema, dependency or runtime behavior
changes, and no database or AI schema-module migration is needed.

The ORM documentation now states the current database client TLS key-exchange
posture: `postgres` (SQLx rustls with `ring`) and `mssql-rustls` (Tiberius
rustls with `ring`) use classical key exchange only and do not offer hybrid
post-quantum `X25519MLKEM768`, while `mssql` (`native-tls`) leaves key-exchange
group selection to the platform TLS library (neither configured nor tested for
`X25519MLKEM768` by `graphql-orm`). Hosts that need post-quantum protection for
database traffic should use a network-layer control (private network,
WireGuard or IPsec configured for post-quantum resistance, or a
post-quantum-capable TLS proxy). See
[Database client TLS and post-quantum key exchange](docs/reference/graphql-orm/backends.md#database-client-tls-and-post-quantum-key-exchange).

## 0.325.0: adopt `agql-auth` `v0.29.0` and opt-in router `pqc` ML-DSA (#1462)

**Action needed** in `graphql-orm` / `graphql-orm-macros` `0.325.0`,
`graphql-orm-ai` `0.400.0`, `graphql-orm-ai-harnesses` `0.8.0`, and
`graphql-orm-router` `0.36.0` for hosts with direct `agql-auth` dependencies.
No database or AI schema-module migration is needed (`AI_SCHEMA_MODULE_VERSION`
remains `"0.92.0"`).

1. **Align direct `agql-auth` dependencies and lockfiles (`pqc` stays OFF by default):**

   ```toml
   agql-auth = { git = "https://github.com/Dastari/agql-auth.git", tag = "v0.29.0", version = "0.29.0" }
   ```

   Tag `v0.29.0` peels to full commit
   `b2083ad02642e9b338e85f71cb56ae620e4d716d`. Refresh your root and any nested
   `Cargo.lock` files so the host, ORM, AI, AI harnesses, and router share one
   `agql-auth` type universe. Default builds across every workspace crate pull
   zero `ml-dsa` / `module-lattice` / `shake` / `sponge-cursor` crates.
2. **Migrate direct `agql-auth` `0.28.x` callsites to `0.29.0`:**
   - `jsonwebtoken` types are removed from `agql-auth`'s public API: replace
     `jsonwebtoken::Algorithm` with `agql_auth::JwsAlgorithm`,
     `Arc<jsonwebtoken::DecodingKey>` with `agql_auth::VerificationKey`,
     `ResolvedKey` struct literals with `ResolvedKey::new` /
     `ResolvedKey::from_jwk_json`, `AccessTokenValidatorBuilder::allowed_algorithms`
     arguments with `agql_auth::JwsAlgorithm`, and
     `AccessTokenKeyResolver::known_algorithms` return types with
     `Option<Vec<agql_auth::JwsAlgorithm>>`.
   - `JwtSigningConfig` is now `#[non_exhaustive]` (add a wildcard arm or use
     `JwtSigningConfig::algorithm()`).
   - `JwtVerificationKey::public_key_pem()` now returns `Option<&str>`.
   - Hosts that neither name `jsonwebtoken` types on `agql-auth` surfaces nor
     exhaustively match `JwtSigningConfig` need only the dependency selector
     update.
3. **Opt-in ML-DSA verification in `graphql-orm-router` (`pqc` feature, OFF by default):**
   - Enable `features = ["pqc"]` (which enables `auth-agql` and `agql-auth/pqc`)
     and add `"ML-DSA-44"`, `"ML-DSA-65"`, or `"ML-DSA-87"` to
     `authentication.allowedAlgorithms` / `with_allowed_algorithms` to verify
     RFC 9964 ML-DSA bearer tokens and signed role-scope catalogues.
   - Without `pqc`, configuring any ML-DSA algorithm fails closed with
     `InvalidConfiguration`, ML-DSA tokens are refused, and mixed RS256 + AKP
     JWKS documents keep RS256 usable.
   - The `ml-dsa` 0.1.3 backend is pure Rust and constant-time by design, but
     **not independently audited and not FIPS 140-validated**; see
     [router migration guide](crates/graphql-orm-router/MIGRATION.md#0350-to-0360-adopt-agql-auth-v0290-and-opt-in-pqc-ml-dsa-verification-1462).

## 0.324.0: promote `next/breaking` with `agql-auth` `v0.28.1` and breaking batch (#1119)

**Action needed** when upgrading from `workspace-2026.12.10.4` (`graphql-orm`
`0.323.0`, `graphql-orm-ai` `0.397.0`, `graphql-orm-backup` `0.40.0`,
`graphql-orm-storage` `0.33.0`, `graphql-orm-router` `0.31.0`).

This promotion merges `main` (`48cec4b4d753`) into `next/breaking`
(`6cc1f1dba76e`) and ships all accumulated breaking changes at:
`graphql-orm` / `graphql-orm-macros` `0.324.0`, `graphql-orm-operation-catalog`
`0.24.0`, `graphql-orm-storage` `0.34.0`, `graphql-orm-backup` `0.44.0`,
`graphql-orm-ai-tool-profiles` `0.53.0`, `graphql-orm-ai` `0.398.0`,
`graphql-orm-ai-harnesses` `0.7.0`, `graphql-orm-router-protocol` `0.7.0`, and
`graphql-orm-router` `0.34.0`.

- Align direct `agql-auth` dependencies on `tag = "v0.28.1", version = "0.28.1"`
  (commit `1ea36861b9d0e553524dbfde36fb170d181d4045`, `jsonwebtoken 12`) and
  follow every **Action needed** section below in the breaking release batch.
- Apply `graphql-orm-ai` schema module version **`0.92.0`** (advancing from
  `main` `0.91.0` to add nullable `provider_tool_id` and
  `provider_tool_fingerprint` columns on `graphql_orm_ai_tool_calls`).
- All non-breaking `main` features through `workspace-2026.12.10.4` remain
  intact, including `compose_schema_roots!`, `SortNormalizer` /
  `IpAddrSortNormalizer`, opt-in `mssql-rustls`, SQLite rebuild
  `foreign_key_check` scoping, static SQL templates, hoisted write pipelines,
  and `serde >= 1.0.230`.

## Breaking release (unreleased)

### Adopt `agql-auth` `v0.28.1` (#1119)

**Action needed** in `graphql-orm` / `graphql-orm-macros` 0.313.0,
`graphql-orm-ai` 0.209.0, `graphql-orm-ai-harnesses` 0.7.0, and
`graphql-orm-router` 0.34.0 for hosts with direct `agql-auth` dependencies.
`agql-auth` `v0.28.1` is an additive patch release on top of `v0.28.0` with
zero breaking API changes vs `v0.28.0`. No database or AI schema-module
migration is needed (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`).

1. **Align direct `agql-auth` dependencies and lockfiles:**

   ```toml
   agql-auth = { git = "https://github.com/Dastari/agql-auth.git", tag = "v0.28.1", version = "0.28.1" }
   ```

   Tag `v0.28.1` peels to full commit
   `1ea36861b9d0e553524dbfde36fb170d181d4045`. Refresh your root and any nested
   `Cargo.lock` files so the host, ORM, AI, AI harnesses, and router resolve one
   `agql-auth` type universe.

2. **Notable additive changes in `agql-auth` `v0.28.1`:**
   - `RecentMfaPolicy` accepts host-accepted MFA assurance when `methods`
     (`amr`) is empty as long as a validated `acr` or `context` is recorded
     (while continuing to fail closed when `methods` is empty and both `acr`
     and `context` are `None`), and `AuthService::step_up_session` validates
     `SessionAssurance` before checking non-empty evidence.
   - Phase 0 post-quantum crypto-agility: RFC 9964 mixed-JWKS tolerance
     (`kty: "AKP"`), `HS384`/`HS512` (`StaticHs384Key`, `StaticHs512Key`,
     `AccessTokenValidatorBuilder::{hs384_secret, hs512_secret, accept_hmac}`),
     and RFC 6238 SHA-256/SHA-512 TOTP (`TotpAlgorithm`).
   - Dependency hygiene: `serde_json 1.0.157`, `serde 1.0.230`, direct
     `base64 0.23.1` (unifying with `jsonwebtoken 12`), and `uuid 1.29.3`.

### Sync main (`workspace-2026.12.07.4`) into the breaking release

**No action** beyond the breaking-release sections below and the synced `main`
entries (`0.289.0`–`0.311.0`).

- `graphql-orm` and `graphql-orm-macros` advance to **`0.312.0`** (above `main`
  `0.311.0` and previous `next/breaking` `0.304.0`).
- Companion packages advance to strictly exceed both lines where published
  source changed: `graphql-orm-storage` **`0.34.0`**,
  `graphql-orm-ai-tool-profiles` **`0.53.0`**, `graphql-orm-ai` **`0.208.0`**
  (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`), `graphql-orm-ai-harnesses`
  **`0.6.0`**, and `graphql-orm-router` **`0.33.0`**. Unchanged packages retain
  their versions (`graphql-orm-operation-catalog` `0.24.0`, `graphql-orm-backup`
  `0.44.0`, `graphql-orm-router-protocol` `0.7.0`).
- Preserves all `next/breaking` breaking changes (`agql-auth` `v0.28.0` /
  `jsonwebtoken = "=12.0.0"`, opt-in `spatial` feature gating, `#542` MSSQL
  search and legacy attribute compile-time rejections, `#1035` `tool-media-image`,
  `storage` `SecretString`, streaming backup restore) propagated cleanly across
  `main`'s decomposed `migrations/`, `query/`, `authorized_pagination/`,
  `core/`, `entity/`, `operations/`, and `query_plans/` submodules, alongside
  `main`'s `serde_json 1.0.157` update (`RUSTSEC-2026-0649`,
  `RUSTSEC-2026-0650`), `#1171`, `#1179`, `#1140`, `#724`, and `#771`.

### Adopt `agql-auth` `v0.28.0` and `jsonwebtoken` 12 (#1119)

**Action needed** in `graphql-orm` / `graphql-orm-macros` 0.304.0 (skipping
`0.298.0`–`0.303.0` on `main`), `graphql-orm-ai` 0.207.0,
`graphql-orm-ai-harnesses` 0.5.0 (skipping `0.4.0` on `main`), and
`graphql-orm-router` 0.32.0 (skipping `0.31.0` on `main`) for every host with
direct `agql-auth` or `jsonwebtoken` dependencies or custom
`CurrentPrincipalResolver` / `RefreshTokenStore` / `agql-auth` integration code.
No database or AI schema-module migration is needed (`AI_SCHEMA_MODULE_VERSION`
remains `0.91.0`).

1. **Align your direct `agql-auth` and `jsonwebtoken` dependencies:**

   ```toml
   agql-auth = { git = "https://github.com/Dastari/agql-auth.git", tag = "v0.28.0", version = "0.28.0" }
   jsonwebtoken = { version = "=12.0.0", features = ["rust_crypto"] }
   ```

   Tag `v0.28.0` peels to full commit
   `9069f57107e24d671e163173268d8a18adc35e07`. Refresh your root and any nested
   `Cargo.lock` files so the host, ORM, AI, AI harnesses, and router resolve one
   `agql-auth` type universe and one `jsonwebtoken` 12 dependency (note that
   `hive-router` `0.2.19` still retains a separate transitive `jsonwebtoken 11`
   edge inside the router's lockfile).

2. **Update code for `agql-auth` `v0.28.0` and `jsonwebtoken` 12 API breaks:**
   - `AuthPrincipal::User(Box<AuthUser>)` is now boxed: update construction from
     `AuthPrincipal::User(user)` to `AuthPrincipal::from(user)` or
     `AuthPrincipal::User(Box::new(user))`, and dereference by-value matches or
     `Data::insert` calls (`(**user).clone()` / `*user`) so `AuthUser` is stored
     unboxed in `async_graphql::Data`.
   - `AuthPrincipal`, `AuthPrincipalRef`, `AuthError`, `AuthUser`,
     `ApiTokenPrincipal`, `StoredUser`, `AuthConfig`, `ClientMetadata`, and
     other `agql-auth` models/configs are now `#[non_exhaustive]`: add fail-closed
     `_ => ...` match arms and use constructors + `with_*` builders
     (`AuthUser::new`, `ApiTokenPrincipal::new`, `StoredUser::new`).
   - `ResolvedPrincipal::new` now rejects expiry-less or expired principals
     (`AuthError::AccessTokenExpired` / `AuthError::ApiTokenExpired`) and
     `PrincipalReference::matches` now compares `self.audience` against
     `AuthUser.token_claims.audience`: ensure `CurrentPrincipalResolver`
     implementations populate `token_claims.expires_at` and (when resolving a
     namespace-projected or audience-bound user reference) `token_claims.audience`.
   - `AgqlCurrentAuthorityEnforcement::revalidate` now uses
     `revalidate_sensitive_principal_with_deadline`, clamping effective expiry
     to `min(accepted.expires_at, current.expires_at)` (for example when a
     delegation parent expires sooner than the delegated token) while continuing
     to fail closed on any narrowing of roles, scopes, authorization roles, MFA,
     or assurance.
   - `jsonwebtoken::EncodingKey::from_secret` and `DecodingKey::from_secret` now
     return `Result<_, Error>` (rejecting empty secrets).
   - `AuthError::Config` and `RefreshTokenStore::touch_refresh_token` were
     removed upstream, and `AuthService::issue_session(SessionIssueRequest)`
     replaces the older `issue_session_for_user*` methods. Review the upstream
     `agql-auth` `0.27.0` to `0.28.0` migration guide for complete store,
     delegation, and zeroization details.

### Reject SQL Server search declarations and legacy no-op attribute forms (#542)

**Action needed** in `graphql-orm` / `graphql-orm-macros` 0.297.0 for SQL Server
(`mssql`) entities that declared full-text search attributes, and for any entity
using previously ignored legacy/no-op attribute forms.

1. **SQL Server (`backend = "mssql"`) rejects full-text search declarations at
   compile time.** Previously, declaring search attributes on an `mssql` entity
   silently omitted native index maintenance and rebuild helpers while falling
   back to unindexed scans. In 0.297.0, `GraphQLEntity`, `RepositoryEntity`,
   `GraphQLSchemaEntity`, and `GraphQLOperations` emit a spanned compile error
   pointing at the offending attribute whenever an `mssql` entity declares any
   of:
   - `#[graphql_orm(search(...))]`
   - `#[graphql_entity(query_shapes = "...search...")]`
   - `#[graphql_orm(operation_authorization(categories = ["search"], ...))]`
   - `#[graphql_orm(searchable(...))]`
   - `#[graphql_orm(search_json(...))]`
   - `#[graphql_orm(search_relation(...))]`
   - `#[graphql_orm(allow_search_document)]`

   **How to update:** Remove full-text search declarations from SQL Server
   entities, or gate them behind your crate's own SQLite/PostgreSQL backend
   feature (for example `#[cfg_attr(any(feature = "my-sqlite", feature = "my-postgres"), ...)]`,
   rather than `not(feature = "mssql")`, which checks your crate's own features
   and breaks combined PostgreSQL + SQL Server builds). Full-text search on
   SQLite and PostgreSQL is unchanged.

2. **Legacy/no-op and malformed attribute forms are now compile errors.**
   Previously, several macro attribute parsers silently ignored unknown bare
   options or malformed attribute shapes instead of rejecting them:
   - Unknown options inside `#[graphql_entity(...)]`, `#[repository_entity(...)]`,
     entity-level `#[graphql_orm(...)]`, field-level `#[graphql_orm(...)]`, and
     `#[graphql_orm(spatial(...))]`.
   - Standalone `#[index(...)]` and `#[unique_index(...)]` attributes on structs
     or fields (move them inside `#[graphql_entity(index(...))]` or
     `#[repository_entity(index(...))]`).
   - Empty `#[graphql_orm()]`, `#[backup()]`, `#[transform()]`, and
     `#[filterable()]` attribute lists.
   - Malformed `#[db_column]` forms such as `#[db_column("col")]` or
     `#[db_column]` (use `#[db_column = "col"]` or
     `#[graphql_orm(db_column = "col")]`).
   - `#[filterable = "..."]` name-value form, which previously ignored the type
     and defaulted to `"string"` (use `#[filterable]` or
     `#[filterable(type = "...")]`), and duplicate `type = "..."` entries.
   - Arguments passed to bare field marker attributes (`#[primary_key]`,
     `#[sortable]`, `#[unique]`, `#[skip_db]`, `#[date_field]`,
     `#[boolean_field]`, `#[json_field]`, `#[input_only]`).

   **How to update:** Fix or remove any attribute flagged by the compiler using
   the spanned diagnostic message. No database or data migration is required.

### Opt-in `tool-media-image` feature for protected tool-result image decoding (#1035)

**Action needed** in `graphql-orm-ai` 0.205.0 / 0.206.0 for hosts that use
protected tool-result image decoding (`AiResolvedToolImage::new`,
`AiResolvedToolImage::decode_bounded`, `AiRuntimeBuilder::tool_result_media_resolver`,
or tools declaring `AiToolResultMediaPolicy`). No database or AI schema-module
migration is needed (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`; `0.204.0` is
reserved for `main`).

`graphql-orm-ai` now gates `image` (`=0.25.10`, JPEG/PNG codecs) behind the
opt-in `tool-media-image` feature instead of enabling it unconditionally. Builds
without `tool-media-image` exclude `image`, `zune-jpeg`, `png`, and `fdeflate`,
fail fast at startup in `AiRuntimeBuilder::build` with
`AiError::InvalidConfiguration` naming `tool-media-image` if any registered
tool declares `result_media` or any `tool_result_media_resolver` is configured
(0.206.0), and retain `AiError::Forbidden` defense-in-depth guards if
tool-result image decoding, media-tool preflight, or retained image reopening
is attempted.

Before:

```toml
graphql-orm-ai = { version = "0.203.0", default-features = false, features = ["sqlite", "provider-codex-app-server"] }
```

After (only for hosts using protected tool-result image decoding):

```toml
graphql-orm-ai = { version = "0.206.0", default-features = false, features = ["sqlite", "provider-codex-app-server", "tool-media-image"] }
```

See the [AI migration guide](crates/graphql-orm-ai/MIGRATION.md#opt-in-tool-media-image-feature-for-protected-tool-result-image-decoding-1035).

### Opt-in `spatial` feature for spatial columns and queries (#1028)

**Action needed** in `graphql-orm` / `graphql-orm-macros` 0.293.0 for hosts that
declare `#[graphql_orm(spatial(...))]` columns, `#[filterable(type = "spatial")]`
predicates, or call `graphql_orm::graphql::orm::spatial::*` directly.

Previously, `graphql-orm`'s default `sqlite` feature unconditionally enabled
`geo`, `geo-types`, and `geojson` (and compiled `graphql_orm::graphql::orm::spatial`)
even for applications that never declared a spatial column. In 0.293.0, spatial
support is gated behind an explicit opt-in `spatial` Cargo feature:

- **`graphql-orm`** removes `dep:geo`, `dep:geo-types`, and `dep:geojson` from
  `sqlite`, adds `spatial = ["graphql-orm-macros/spatial", "dep:geo", "dep:geo-types", "dep:geojson"]`,
  and gates `graphql_orm::graphql::orm::spatial` behind `#[cfg(feature = "spatial")]`.
  Non-spatial builds on `sqlite`, `postgres`, and `mssql` no longer compile or
  link `geo`, `geo-types`, `geojson`, or `rstar`.
- **`graphql-orm-macros`** adds the matching `spatial` feature and rejects
  `#[graphql_orm(spatial(...))]` at compile time on `sqlite` and `postgres`
  unless `graphql-orm`'s `spatial` feature is enabled (MSSQL continues to reject
  spatial fields as unsupported).
- Non-spatial SQLite in-memory filter evaluation (`DatabaseFilter::matches_entity`)
  continues to work without enabling `spatial`.

Before:

```toml
graphql-orm = { version = "0.291.0", default-features = false, features = ["sqlite"] }
```

After (only for hosts using spatial columns, spatial filters, or
`graphql_orm::graphql::orm::spatial`):

```toml
graphql-orm = { version = "0.293.0", default-features = false, features = ["sqlite", "spatial"] }
```

Hosts that do not declare spatial fields or import `graphql_orm::graphql::orm::spatial`
need no code or manifest changes beyond updating to 0.293.0. No database or data
migration is required.

### Require statically exposed relation fields for `search_relation` (#1139)

**Action needed** in `graphql-orm` / `graphql-orm-macros` 0.291.0 for entities
that declare `#[graphql_orm(search_relation(...))]` on a relation field that is
not statically exposed in GraphQL output.

`search_relation` previously checked only `field_meta.graphql_readable()`,
which allowed search documents to index target text through relations that were
hidden, guarded, unmounted, or never emitted on the entity's GraphQL object.
In 0.291.0, `search_relation` fails closed at compile time unless the relation
field itself is statically exposed without custom visibility or guards:

- **Plain `#[derive(GraphQLEntity)]` entities** (ORM-owned `#[Object]`, without
  `#[graphql(complex)]`, `schema_only = true`, or `RepositoryEntity`) do not
  emit relation resolvers on their generated GraphQL object and can no longer
  declare `search_relation`. Derive `SimpleObject` and `GraphQLRelations` with
  `#[graphql(complex)]` and `#[graphql(skip)]` on the relation field (or remove
  `search_relation`).
- **Externally owned outputs** (`#[graphql(complex)]`, `schema_only = true`,
  `GraphQLSchemaEntity`, `RepositoryEntity`) reject relation fields carrying
  `#[graphql(visible = ...)]`, `#[graphql(guard = "...")]`,
  `#[graphql(inaccessible)]`, or `#[graphql(flatten)]`, as well as entities
  with struct-level `#[graphql(visible = ...)]` or a custom
  `#[graphql(guard = "...")]` (the bare ORM guard added by
  `#[graphql_policy_object]` remains allowed because search enforces
  `FieldPolicy` at runtime).
- **Implementation-skipped relations** (`#[graphql(skip)]` or
  `#[graphql(skip_output)]`) on `#[graphql(complex)]` or `schema_only = true`
  entities are accepted only when `GraphQLRelations` exposes the relation field
  at compile time (`__GOM_EXPOSED_RELATION_FIELDS`); for
  `#[graphql_orm(compose_complex_object)]`, the entity must mount the generated
  relations via bare `#[graphql_complex_object]` (with no custom options).
  `RepositoryEntity` cannot derive `GraphQLRelations`, so `#[graphql(skip)]`
  and `#[graphql(skip_output)]` on a `search_relation` field are rejected.
- `RelationMetadata::is_readable` emitted by both `GraphQLEntity` and
  `GraphQLRelations` also now fails closed on struct-level `visible` / `guard`
  and field-level `visible` / `guard` / `inaccessible` / `flatten` attributes
  on generated relations.

Before (plain `GraphQLEntity` never exposes `labels` on `type Note`):

```rust
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "sqlite", table = "notes", plural = "Notes")]
#[graphql_orm(search(index = true))]
pub struct Note {
    #[primary_key]
    #[sortable]
    pub id: String,
    #[graphql_orm(searchable(weight = "A"))]
    pub title: String,
    #[graphql_orm(search_relation(fields = ["label"]))]
    #[relation(target = "Label", from = "id", to = "note_id", multiple, emit_fk = false)]
    pub labels: Vec<Label>,
}
```

After (expose `labels` through `SimpleObject` + `GraphQLRelations`, or remove
`search_relation`):

```rust
#[derive(
    GraphQLEntity,
    GraphQLOperations,
    GraphQLRelations,
    SimpleObject,
    Clone,
    Debug,
    serde::Serialize,
    serde::Deserialize,
)]
#[graphql(complex)]
#[graphql_entity(backend = "sqlite", table = "notes", plural = "Notes")]
#[graphql_orm(search(index = true))]
pub struct Note {
    #[primary_key]
    #[sortable]
    pub id: String,
    #[graphql_orm(searchable(weight = "A"))]
    pub title: String,
    #[graphql(skip)]
    #[graphql_orm(search_relation(fields = ["label"]))]
    #[relation(target = "Label", from = "id", to = "note_id", multiple, emit_fk = false)]
    pub labels: Vec<Label>,
}
```

No database or data migration is required.

### Cancel-safe streaming backup export sinks (#1148)

**No action** in `graphql-orm-backup` 0.44.0.

- Built-in `BackupTableExportSink` implementations (`StreamingTableUploadSink`
  in `create_full_backup*` and `CollectingPlanSink` in `plan_full_backup`) now
  pre-latch a cancellation sentinel before returning each `write_table` future
  and clear it only on `Ok(())` completion (preserving the underlying error
  detail on `Err`). Dropping or cancelling a `write_table` future before
  completion now poisons the sink so subsequent writes and finalization fail
  closed even if `export_full` returns `Ok(())`, preventing partial snapshots
  from sealing and cleaning up uploaded table payloads. See
  [Backup migration](crates/graphql-orm-backup/MIGRATION.md#0430-to-0440-cancel-safe-export-table-sinks-1148).

### Sync main workspace-2026.12.06.1 into the breaking release

**Action needed** for graphql-orm-ai ORM deployments: apply AI schema module
`0.91.0`. **No action** otherwise beyond the main sections named here.

ORM/macros 0.288.0 merges main's 0.282.0 to 0.286.0 changes into the breaking
line, with storage 0.31.0 (including main's 0.29.0 SMB write pipelining), AI
0.203.0 (including main's 0.200.0), router 0.30.0 (including main's 0.28.0;
0.29.0 stays reserved for main) and router-protocol 0.7.0. Operation catalog
0.24.0, backup 0.43.0, tool profiles 0.49.0 and AI harnesses 0.3.0 keep their
breaking-line versions. Hosts moving to the breaking release also follow the
main sections for
[0.282.0](#02820-search-relation-primary-key-cache-coverage),
[0.285.0](#02850-hoisted-repository-writes-and-default-runtime-graphql-max-depth-20)
and
[0.286.0](#02860-sqlite-migration-rebuild-fixes-and-opt-in-opaque-index-replacement),
the [storage SMB pipelining migration](crates/graphql-orm-storage/MIGRATION.md#0280-to-0290-smb-write-pipelining),
and the [AI 0.196.0 to 0.200.0 migration](crates/graphql-orm-ai/MIGRATION.md#01960-to-02000-scope-key-bounds-injectable-session-clock-and-usagewaiter-follow-ups)
(**Action needed** for hosts whose scopes can exceed 450 UTF-16 units per
component).

AI schema module `0.91.0` combines the breaking line's `0.89.0` (tool-call
`provider_tool_id` / `provider_tool_fingerprint` columns, the `"failed"`
adoption state and main's `0.88.0` session-triage tables) with main's `0.90.0`
(usage sub-channel columns and `(created_at DESC, id DESC)` index on
`graphql_orm_ai_usage_entries`, plus the append-only
`graphql_orm_ai_external_usage_entries` table). Where main's sections name
module `0.88.0` or `0.90.0`, a host on the breaking release applies `0.91.0`
instead. Because `0.91.0` changes the module fingerprint, the downgrade
boundary and the restore rules of the
[`0.89.0` module](#clamp-broker-changed-predicate-ceiling-and-unify-registration-errors-1043)
apply unchanged: roll back neither a live `0.91.0` store nor restore a newer
backup on an older build, and restore older-module backups through the reviewed
fingerprint-mismatch path.

### Per-table streaming backup export/restore and fail-closed row-less compaction (#1130)

**Action needed** in `graphql-orm` / `graphql-orm-macros` 0.287.0,
`graphql-orm-backup` 0.43.0, and `graphql-orm-ai` 0.201.0 for hosts that:

1. implement `GraphqlOrmBackupAdapter` or `BackupObjectIndex` directly;
2. call `GraphqlOrmBackupRuntime::restore_backup_rows`,
   `graphql_orm::graphql::orm::restore_backup_rows`, or
   `AiBackupRestorePreflight::restore_backup_rows` directly; or
3. call `compact_chain` on incremental chains containing `Create` or `Update`
   entries with `row: None`.

No database, repository, or AI schema-module migration is needed
(`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`, and existing snapshot manifests
and payload layouts are unchanged).

1. **Per-table streaming `GraphqlOrmBackupAdapter::{export_full, restore_full}`
   and `BackupObjectIndex::start_full_export_object_collection` (Backup 0.43.0).**
   - `GraphqlOrmBackupAdapter::export_full(&self, sink: &mut dyn BackupTableExportSink)`
     streams one `BackupTableExport` at a time into `sink` (which derives object
     references, encodes JSONL+zstd, enforces capacity limits, and uploads each
     table before requesting the next; `create_full_backup` holds the export read
     snapshot open across those uploads—noting PostgreSQL `xmin`/vacuum horizon
     and SQLite WAL checkpoint growth—and fails closed if `export_full` swallows
     a sink error; `Vec<BackupTableExport>` implements `BackupTableExportSink`
     for direct/in-memory callers).
   - `GraphqlOrmBackupAdapter::restore_full(&self, backup_schema, source: &mut dyn BackupTableExportSource, context)`
     pulls one table at a time via `source.table_names()` / `source.take_table(&table_name)`
     in the adapter's required foreign-key restore order while keeping all table
     imports inside one atomic write transaction (`Vec<BackupTableExport>`
     implements `BackupTableExportSource`). `restore_snapshot` fails closed if
     `restore_full` returns `Ok(())` without consuming every table in `source`.
     While stored-size and SHA-256 checksum checks still run up front, streaming
     decompression, `decompressed_bytes`/`stage_bytes` limit checks, JSON
     decoding, and row-count checks now run lazily per table, so a later-table
     failure arrives after earlier tables have been handed to `restore_full`:
     the bundled SQLite/PostgreSQL `OrmBackupAdapter` rolls back atomically,
     while custom non-transactional host adapters must roll back or clean up
     externally.
   - `BackupObjectIndex::objects_from_full_export(&self, tables: &[BackupTableExport])`
     is replaced by `BackupObjectIndex::start_full_export_object_collection(&self)
     -> Result<Box<dyn FullExportObjectCollector>, BackupError>`. Objectless or
     fixed-set indexes can return `Ok(Box::new(StaticFullExportObjectCollector::empty()))`
     or `StaticFullExportObjectCollector::new(refs)`.

   Before:

   ```rust
   #[async_trait]
   impl GraphqlOrmBackupAdapter for MyAdapter {
       async fn export_full(&self) -> Result<Vec<BackupTableExport>, BackupError> {
           Ok(self.load_all_tables().await?)
       }

       async fn restore_full(
           &self,
           backup_schema: GraphqlOrmBackupSchema,
           export: Vec<BackupTableExport>,
           context: RestoreContext,
       ) -> Result<(), BackupError> {
           self.apply_all_tables(backup_schema, export, context).await
       }
   }

   #[async_trait]
   impl BackupObjectIndex for EmptyObjectIndex {
       async fn objects_from_full_export(
           &self,
           _tables: &[BackupTableExport],
       ) -> Result<Vec<BackupObjectRef>, BackupError> {
           Ok(Vec::new())
       }
   }
   ```

   After:

   ```rust
   #[async_trait]
   impl GraphqlOrmBackupAdapter for MyAdapter {
       async fn export_full(
           &self,
           sink: &mut dyn BackupTableExportSink,
       ) -> Result<(), BackupError> {
           for table in self.stream_tables().await? {
               sink.write_table(table).await?;
           }
           Ok(())
       }

       async fn restore_full(
           &self,
           backup_schema: GraphqlOrmBackupSchema,
           source: &mut dyn BackupTableExportSource,
           context: RestoreContext,
       ) -> Result<(), BackupError> {
           self.apply_tables_in_one_transaction(backup_schema, source, context).await
       }
   }

   #[async_trait]
   impl BackupObjectIndex for EmptyObjectIndex {
       async fn start_full_export_object_collection(
           &self,
       ) -> Result<Box<dyn FullExportObjectCollector>, BackupError> {
           Ok(Box::new(StaticFullExportObjectCollector::empty()))
       }
   }
   ```

2. **Per-table streaming `BackupTableRowSource` on `restore_backup_rows`
   (ORM 0.287.0, AI 0.201.0).**
   `GraphqlOrmBackupRuntime::restore_backup_rows`, the free function
   `graphql_orm::graphql::orm::restore_backup_rows`, and
   `AiBackupRestorePreflight::restore_backup_rows` now take
   `source: &mut S where S: BackupTableRowSource + ?Sized` instead of
   `&BTreeMap<String, Vec<BackupRow>>`. `BTreeMap<String, Vec<BackupRow>>`
   implements `BackupTableRowSource` by moving each table's rows out on demand
   via `remove`, so in-memory callers only need to pass `&mut rows_by_table`
   (cloning first if they reuse the map).

   Before:

   ```rust
   database
       .restore_backup_rows(&backup_schema, &current_schema, &rows_by_table, &context)
       .await?;

   preflight
       .restore_backup_rows(
           &database,
           &metadata,
           &backup_schema,
           &current_schema,
           &rows_by_table,
           &context,
       )
       .await?;
   ```

   After:

   ```rust
   database
       .restore_backup_rows(&backup_schema, &current_schema, &mut rows_by_table, &context)
       .await?;

   preflight
       .restore_backup_rows(
           &database,
           &metadata,
           &backup_schema,
           &current_schema,
           &mut rows_by_table,
           &context,
       )
       .await?;
   ```

3. **Fail-closed refusal of row-less `Create` / `Update` changes in
   `compact_chain` (Backup 0.43.0).** `compact_chain` no longer silently ignores
   incremental `Create` or `Update` entries with `row: None`; it now refuses the
   chain fail-closed with `BackupError::MissingCompactionChangeRow` before
   writing any synthetic table payloads or manifest. Produce a fresh full
   snapshot (or ensure every incremental `Create`/`Update` includes its full
   `BackupRow` payload) before compacting.

See the detailed package migration sections:
- [Backup migration](crates/graphql-orm-backup/MIGRATION.md#0420-to-0430-per-table-streaming-full-exportrestore-and-fail-closed-row-less-compaction-1130)
- [ORM migration](crates/graphql-orm/MIGRATION.md#per-table-streaming-backup-restore-source-1130)
- [AI migration](crates/graphql-orm-ai/MIGRATION.md#per-table-streaming-source-for-aibackuprestorepreflightrestore_backup_rows-1130)

### Private AI disclosure-schema fields, default-off HTTP entity references, and local harness environment allowlist (#1063)

**Action needed** in AI tool profiles 0.49.0, AI 0.199.0, and AI harnesses
0.3.0. No database or AI schema-module migration is needed
(`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`).

1. **Private `AiDisclosureSchema` fields (tool profiles 0.49.0, AI 0.199.0).**
   `AiDisclosureSchema`'s `version`, `root`, and `fingerprint` fields are now
   private so every instance guarantees its invariants at construction. Construct
   instances with `AiDisclosureSchema::new` or
   `AiDisclosureSchema::from_verified_parts`, and read them with `version()`,
   `root()`, and `fingerprint()`.

   Before

   ```rust
   let schema = AiDisclosureSchema { version, root, fingerprint: expected };
   let fp = schema.fingerprint.clone();
   ```

   After

   ```rust
   let schema = AiDisclosureSchema::from_verified_parts(version, root, &expected)?;
   let fp = schema.fingerprint().to_owned();
   ```

2. **Default-off resolved entity references for HTTP providers (AI 0.199.0).**
   `OpenAiProvider` (streaming and background), `XAiProvider`,
   `OpenAiCompatibleProvider`, `AnthropicProvider`, `ChatCompletionsProvider`,
   and `OllamaProvider` now send unavailable markers for entity references by
   default, matching local-process adapters. Opt in per adapter with
   `with_resolved_entity_reference_delivery(maximum_age)` (the deprecated
   `with_entity_reference_delivery_age` alias continues to opt in with no
   behavior change for existing callers).

   Before

   ```rust
   let provider = OpenAiProvider::new(config, secrets)?;
   ```

   After

   ```rust
   let provider = OpenAiProvider::new(config, secrets)?
       .with_resolved_entity_reference_delivery(Duration::from_secs(30))?;
   ```

3. **Environment-variable allowlist for local harness processes (AI 0.199.0, AI
   harnesses 0.3.0).** `AiLocalHarnessRegistration` and
   `AiHarnessInstanceConfig` now carry an empty-by-default
   `AiHarnessEnvironmentAllowlist` (`with_environment_allowlist([...])?`), and
   `TokioHarnessCommandRunner::run` validates every `request.env` entry before
   spawning after `Command::env_clear()`. Hosts that require specific host
   variables (such as `LANG`, `TZ`, or `SSL_CERT_FILE`) must name them
   explicitly.

   Before

   ```rust
   let registration = AiLocalHarnessRegistration::new(/* ... */)?;
   ```

   After

   ```rust
   let registration = AiLocalHarnessRegistration::new(/* ... */)?
       .with_environment_allowlist(["LANG", "TZ"])?;
   ```

See the detailed package migration sections:
- [AI tool profiles migration](crates/graphql-orm-ai-tool-profiles/MIGRATION.md#private-aidisclosureschema-fields-and-validated-constructors-1063)
- [AI migration](crates/graphql-orm-ai/MIGRATION.md#private-disclosure-schema-fields-default-off-http-entity-references-and-local-harness-environment-allowlist-1063)
- [AI harnesses migration](crates/graphql-orm-ai-harnesses/MIGRATION.md#explicit-environment-variable-allowlist-for-local-harness-subprocesses-1063)

### Reject hidden and private target fields in search documents (#905)

**Action needed** in ORM/macros 0.284.0 for hosts whose `search_relation(fields = [...])`
copies a target field that is `#[graphql_orm(private)]`, `#[graphql_orm(read = false)]`,
`#[input_only]`, or output-restricted on an externally owned target entity
(`#[graphql(complex)]`, `schema_only = true`, or `RepositoryEntity`, including
`#[graphql(skip)]`, `#[graphql(skip_output)]`, `#[graphql(visible = ...)]`,
`#[graphql(guard = "...")]`, `#[graphql(inaccessible)]`, `#[graphql(flatten)]`,
or a struct-level `#[graphql(visible = ...)]` / custom `#[graphql(guard = "...")]`).

- Remove the target field from `search_relation(fields = [...])`, make it
  GraphQL-readable, or—only when search callers may discover matches on that
  text—opt the persisted target field in with
  `#[graphql_orm(allow_search_document)]`.
- `#[graphql_orm(allow_search_document)]` requires a persisted column (not
  `#[skip_db]` or `#[relation(...)]`) and cannot be combined with an
  `internal_key` or `server_only_key` column.
- If you remove a source from `search_relation(fields = [...])`, run the source
  entity's `rebuild_search_index` to clear its text from stored search documents.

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

#[derive(GraphQLEntity)]
#[graphql_entity(backend = "sqlite", table = "notes", plural = "Notes")]
#[graphql_orm(search(index = true))]
struct Note {
    #[primary_key]
    id: String,
    #[graphql_orm(search_relation(fields = ["secret_tag"]))]
    #[relation(target = "Label", from = "id", to = "note_id", multiple, emit_fk = false)]
    labels: Vec<Label>,
}
```

After (remove the hidden field from `search_relation`, or explicitly opt it in
on the target when search-match disclosure is intended):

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

See [ORM migration](crates/graphql-orm/MIGRATION.md#reject-hidden-and-private-target-fields-in-search-documents-905).

### Cover internal keys in relation metadata and foreign-key refusals (#1112)

**Action needed** in ORM/macros 0.284.0 for hosts that construct
`RelationMetadata` by hand, inspect `RelationMetadata::has_server_only_keys`,
or match exhaustively on `RuntimeSchemaDiagnosticCode`. Derived relations are
updated automatically when ORM and macros are upgraded together.

- `RelationMetadata::has_server_only_keys: bool` is replaced by
  `RelationMetadata::key_visibility: &'static [RelationKeyVisibility]`, with one
  entry (`Public`, `ServerOnly`, or `Internal`) per `(from, to)` key pair in
  `source_columns` / `target_columns`. Use `relation.has_non_public_keys()`,
  `relation.has_server_only_keys()`, or `relation.has_internal_keys()` to query it.
  Populate one entry for every key pair—do not pass `&[]` or a shorter/longer
  slice: static-to-runtime conversion (both default and repository modes),
  `OwnedSchemaModel::with_static_entities`, and entity-driven `SchemaManager`
  validation/planning fail closed whenever `key_visibility` is empty or its
  length does not match `source_columns` / `target_columns`.
- Keep `emit_foreign_key: false` whenever any key pair is `ServerOnly` or
  `Internal`. Static-to-runtime conversion, `OwnedSchemaModel::with_static_entities`,
  and entity-driven `SchemaManager` validation and migration planning refuse
  `emit_foreign_key: true` for both `server_only_key` and `internal_key`
  relations, naming the declared option(s) in the error message.
- `RuntimeSchemaDiagnosticCode::ServerOnlyRelationForeignKey`
  (`"server_only_relation_foreign_key"`) is replaced by
  `RuntimeSchemaDiagnosticCode::NonPublicRelationForeignKey`
  (`"non_public_relation_foreign_key"`).

Before:

```rust
let relation = RelationMetadata {
    has_source_condition: false,
    has_target_condition: false,
    has_server_only_keys: false,
    is_readable: true,
    field_name: "note",
    target_type: "notes",
    source_column: "note_id",
    target_column: "id",
    source_columns: &["note_id"],
    target_columns: &["id"],
    is_multiple: false,
    emit_foreign_key: true,
    on_delete: DeletePolicy::Restrict,
    propagate_change: RelationChangePropagation::None,
    search_fields: None,
};
```

After:

```rust
let relation = RelationMetadata {
    has_source_condition: false,
    has_target_condition: false,
    key_visibility: &[RelationKeyVisibility::Public],
    is_readable: true,
    field_name: "note",
    target_type: "notes",
    source_column: "note_id",
    target_column: "id",
    source_columns: &["note_id"],
    target_columns: &["id"],
    is_multiple: false,
    emit_foreign_key: true,
    on_delete: DeletePolicy::Restrict,
    propagate_change: RelationChangePropagation::None,
    search_fields: None,
};
```

For exhaustive matches on `RuntimeSchemaDiagnosticCode`:

```rust
// Before
RuntimeSchemaDiagnosticCode::ServerOnlyRelationForeignKey => { /* ... */ }

// After
RuntimeSchemaDiagnosticCode::NonPublicRelationForeignKey => { /* ... */ }
```

See [ORM migration](crates/graphql-orm/MIGRATION.md#cover-internal-keys-in-relation-metadata-and-foreign-key-refusals-1112).

### Backup schema module identity, non-exhaustive manifests, and required adapter hooks (#1097)

**Action needed** in Backup 0.42.0 for code that constructs
`BackupSnapshotManifest` with a struct literal (or destructures it without `..`)
or implements `GraphqlOrmBackupAdapter` directly (including delegating wrappers
around `OrmBackupAdapter`), and in AI 0.198.0 for hosts taking or restoring
portable AI backups that want newer-module backups refused automatically before
any row import. No schema or data migration is needed (`AI_SCHEMA_MODULE_VERSION`
remains `0.91.0`, and existing manifests without metadata remain byte-identical).

- **`BackupSnapshotManifest` is now `#[non_exhaustive]` and adds `metadata`
  (Backup 0.42.0):** construct manifests with `BackupSnapshotManifest::builder`
  (`BackupSnapshotManifestBuilder`) instead of struct literals, and add `..`
  when destructuring.

  Before:

  ```rust
  let manifest = BackupSnapshotManifest {
      format_version: BACKUP_FORMAT_VERSION,
      snapshot_id,
      parent_snapshot_id: None,
      created_at,
      app_id: "example-app".to_string(),
      app_version: "1.0.0".to_string(),
      graphql_orm_schema_version: "1".to_string(),
      graphql_orm_schema_hash: schema_hash,
      database_backend: "sqlite".to_string(),
      backup_kind: BackupKind::Full,
      database,
      objects: Vec::new(),
      tombstones: Vec::new(),
      checksum: String::new(),
      authentication: None,
  };
  ```

  After:

  ```rust
  let manifest = BackupSnapshotManifest::builder(snapshot_id, BackupKind::Full, database)
      .created_at(created_at)
      .app_id("example-app")
      .app_version("1.0.0")
      .graphql_orm_schema_version("1")
      .graphql_orm_schema_hash(schema_hash)
      .database_backend("sqlite")
      .build();
  ```

- **`GraphqlOrmBackupAdapter` requires `backup_metadata` and
  `validate_restore_metadata` (Backup 0.42.0):** default bodies are omitted so
  delegating wrappers must forward both methods explicitly (standalone adapters
  return `Ok(BTreeMap::new())` and `Ok(())`).

  Before:

  ```rust
  #[async_trait]
  impl GraphqlOrmBackupAdapter for MyWrapper {
      async fn schema_snapshot(&self) -> Result<GraphqlOrmBackupSchema, BackupError> {
          self.inner.schema_snapshot().await
      }
      // ... other adapter methods ...
  }
  ```

  After:

  ```rust
  #[async_trait]
  impl GraphqlOrmBackupAdapter for MyWrapper {
      fn backup_metadata(&self) -> Result<BTreeMap<String, String>, BackupError> {
          self.inner.backup_metadata()
      }

      fn validate_restore_metadata(
          &self,
          metadata: &BTreeMap<String, String>,
      ) -> Result<(), BackupError> {
          self.inner.validate_restore_metadata(metadata)
      }

      async fn schema_snapshot(&self) -> Result<GraphqlOrmBackupSchema, BackupError> {
          self.inner.schema_snapshot().await
      }
      // ... other adapter methods ...
  }
  ```

- **AI schema module backup identity and pre-import refusal (AI 0.198.0):**
  record `AiBackupSchemaModuleIdentity::current_metadata_entry()` under
  `AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY` via
  `BackupSnapshotConfig::with_metadata_entry` (and immediately take a new full
  backup because incremental chains require identical parent/child metadata),
  and validate on restore via `AiBackupRestorePreflight::for_current_module()`
  in a `RestoreMetadataValidator` registered on
  `RestoreSnapshotConfig::with_metadata_validator` (retaining the returned
  `AiBackupRestorePreflightDecision` so `decision.snapshot_module_fingerprint()`
  is passed to `reconcile_restore`). Newer-module backups, malformed metadata,
  and (under opt-in `require_identity(true)`) missing identities fail closed
  before any import or partial write; older-module backups, same-version
  fingerprint mismatches, and default pre-identity backups continue through
  `reconcile_restore` / `acknowledge_reviewed_restore`. Older
  `graphql-orm-backup` releases (before 0.42.0) reject manifests carrying
  `"metadata"` (`unknown field \`metadata\``). See the
  [backup migration](crates/graphql-orm-backup/MIGRATION.md#0410-to-0420-opaque-manifest-metadata-non_exhaustive-manifests-and-pre-restore-metadata-validation)
  and
  [AI migration](crates/graphql-orm-ai/MIGRATION.md#backup-schema-module-identity-and-pre-import-newer-module-refusal-1097).

### Sync main 0.281.0 into the breaking release

**Action needed** for graphql-orm-ai ORM deployments: apply AI schema module
`0.89.0`. **No action** otherwise beyond the main sections named here.

ORM/macros 0.283.0 merge main's 0.274.0 to 0.281.0 changes into the breaking
line, with operation catalog 0.24.0 (including main's 0.21.0), backup 0.41.0
(including main's 0.39.0), AI 0.197.0 (including main's 0.189.0 and 0.190.0),
router 0.27.0 (main's 0.26.0, renumbered), router-protocol 0.6.0 and AI
harnesses 0.2.0. Hosts moving to the breaking
release also follow the main sections below
([0.274.0](#02740-semantic-extension-scale-coverage) to
[0.281.0](#02810-batched-search-relation-recheck-and-primary-key-policy-cache),
including [sensitive hook-change redaction](#02800-sensitive-mutation-hook-change-redaction-and-hardened-internal-write-helpers))
and the [AI session-triage migration](crates/graphql-orm-ai/MIGRATION.md#01890-to-01900-session-triage-and-visit-tracking).

AI schema module `0.89.0` combines main's `0.88.0` session-triage tables with
the breaking line's tool-call columns and `"failed"` adoption state; see
[Clamp broker Changed predicate ceiling](#clamp-broker-changed-predicate-ceiling-and-unify-registration-errors-1043)
for the upgrade, downgrade and restore rules.

### Enforce format-3 manifest object-size bounds by default (#1074)

**Action needed** in Backup 0.41.0 for hosts that seal format-3 manifests
directly through `authenticate_manifest` with advisory or unmeasured
`ObjectBackupEntry::size_bytes` values, or that previously called the opt-in
`ManifestAuthenticator::with_object_size_limits_for_key`.

- Library-written format-3 manifests (`graphql-orm-backup` 0.17.0 and later)
  always record measured object sizes. Authenticated verification
  (`verify_manifest_and_objects*`), object restore (`restore_objects*`),
  snapshot restore preflight (`restore_snapshot*`), and deduplicated compaction
  (`compact_chain*`, retaining per-manifest provenance and keeping the smallest
  recorded size per `content_key` across enforcing manifests) now cap object
  reads at each entry's authenticated `size_bytes` by default (or
  `BackupCapacityLimits::object_bytes` if smaller), failing with
  `BackupError::CapacityExceeded { limit_bytes }` on oversized hints or trailing
  bytes past the recorded size (including at chunk-aligned boundaries).
- Deduplication comparison reads during backup creation (`create_full_backup*`,
  `create_incremental_backup*`) remain bounded by the confirmed source size.
- Historical format-1 and format-2 manifests continue to use
  `BackupCapacityLimits::object_bytes` without changes.
- `ManifestAuthenticator::with_object_size_limits_for_key` (shipped in
  `0.37.0`/`0.38.0`) is retained as a `#[deprecated]` validated no-op; callers
  can remove calls to it.
- Hosts that seal format-3 manifests themselves with advisory sizes must opt
  each affected registered key out explicitly with
  `ManifestAuthenticator::without_object_size_limits_for_key(&key)?` (and keep
  that opt-out while historical manifests sealed under that key remain
  readable). See the
  [backup migration](crates/graphql-orm-backup/MIGRATION.md#0390-to-0410-default-on-manifest-object-size-bounds-and-compaction-reads).

### Disable foreign-key emission for server-only relations (#1082)

**Action needed** in ORM/macros 0.277.0. Set `emit_fk = false` on every
to-one relation with a `server_only_key`, including declarations that relied
on the default, and remove `emit_fk = true` if set on a `multiple` relation
with a `server_only_key`. The relation still joins on the complete key. A
database foreign-key check on that tuple can disclose the existence of a target
row through a write to the source table.

Review deployed constraints on the affected tuple. Apply a migration to
remove the constraint from databases that serve client writes. The attribute
change updates the desired schema.

Removing the physical foreign key also removes database enforcement of
referential integrity and `on_delete` on that tuple:

- With `on_delete = "cascade"` or `on_delete = "set_null"`, deleting a target
  row leaves orphaned (or unmodified) source rows instead of cascading or
  nullifying them at the database level.
- With `on_delete = "restrict"` (the default), deleting a referenced target row
  now succeeds instead of being refused by the database.
- Static derives continue to accept `on_delete` alongside `emit_fk = false`
  (matching other `emit_fk = false` relations), so an existing `on_delete`
  attribute remains inert in DDL unless removed.
- Handle dependent cleanup, reassignment, or delete blocking in application
  code (for example, deleting or updating dependents through `MutationContext`
  in a `Before` hook).
- `StaticDependentDeletes` only discovers and applies dependent writes along
  single-column physical foreign keys (and `#[graphql_entity(dependent_deletes)]`
  rejects composite-key relations at compile time), so it does not cascade,
  nullify, or restrict a `server_only_key` relation. When
  `DependentDeleteGuard` is attached to the request context,
  `StaticDependentDeletes` also refuses target deletes if any registered entity
  has a to-one relation targeting the deleted entity (or a reachable cascade
  target) with `emit_foreign_key == false` and `on_delete != DeletePolicy::Restrict`
  (`cascade` or `set_null`), because the ORM cannot prove that non-FK delete
  policy on that path. Remove stale `on_delete = "cascade"` / `"set_null"`
  declarations from those relations when switching to `emit_fk = false`. On the
  runtime schema path, static-to-runtime conversion drops `on_delete` to `None`
  when `emit_foreign_key` is `false`, and
  `RuntimeMutationRequest::with_dependent_changes` acts only on physical foreign
  keys.

If you construct `RelationMetadata` directly, populate `key_visibility` with
one `RelationKeyVisibility` entry per `(from, to)` key pair and keep
`emit_foreign_key = false` whenever any pair is non-public (superseded in
0.284.0 by
[Cover internal keys in relation metadata and foreign-key refusals (#1112)](#cover-internal-keys-in-relation-metadata-and-foreign-key-refusals-1112),
which replaced `has_server_only_keys` with `key_visibility` and
`ServerOnlyRelationForeignKey` with `NonPublicRelationForeignKey`). Both
static-to-runtime conversion paths refuse the combination with
`non_public_relation_foreign_key` (and refuse empty or mismatched-length
`key_visibility` slices), and entity-driven schema validation and migration
planning (`SchemaManager::validate_against_entities`,
`SchemaManager::plan_migration_to_entities*`, and
`OwnedSchemaModel::with_static_entities`) refuse them as well. Infallible
direct constructors (`SchemaModel::from_entities`, `TableModel::from`,
`SchemaTarget::from_entities`, `SchemaStage::from_entities`, and
`backup_descriptors_from_entities`) read `emit_foreign_key` directly without
inspecting `key_visibility`. In exhaustive matches on
`RuntimeSchemaDiagnosticCode`, handle `NonPublicRelationForeignKey`.

### Clamp broker Changed predicate ceiling and unify registration errors (#1043)

**Action needed** in AI 0.188.0 and tool profiles 0.48.0 for ORM deployments
(AI schema module `0.89.0`), custom `AiAgentCheckpointAdopter` /
`AiAgentSupervisedCheckpointControl` implementations and wrappers, and callers
that match `AiError::EgressDenied` on brokered Changed subscription registration
or `check_changed_where_ceiling`, or inspect durable wait terminal codes.

- **AI schema module `0.89.0`.** This breaking release advances
  `AI_SCHEMA_MODULE_VERSION` to `0.89.0`, combining `#551`'s two additive
  nullable tool-call columns (`provider_tool_id`,
  `provider_tool_fingerprint`, no backfill) and `#1043`'s new persisted
  `"failed"` adoption state on `graphql_orm_ai_subscription_wait_adoptions`
  with the two additive session-triage tables of module `0.88.0` (AI
  `0.190.0`). Upgrading from released `0.88.0` adds only the two columns; from
  released `0.85.0` it adds the columns and the two tables; from the
  unreleased `0.86.0` or `0.87.0` integration modules it adds only the two
  tables. On in-place upgrade, apply `AiSchemaModule` `0.89.0` and let
  in-flight runs finish before `readiness_proof()` records the live `0.89.0`
  successor epoch. Older builds report fatal
  `AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH` at `reconcile_restore` on `0.89.0`
  backups (and `AI_RESTORE_COORDINATOR_CHECKPOINT_INVALID` for `"failed"`
  adoptions if the fingerprint check were bypassed); because
  `acknowledge_reviewed_restore` accepts fatal issues by design, operators must
  never acknowledge a newer-backup mismatch or roll back in place. To restore
  an older backup onto `0.89.0`, first restore it into a target that still has
  the schema it was taken from, because the portable restore requires the
  backup's schema hash to match the target's exactly; then apply the
  `AiSchemaModule` `0.89.0` migration plan, run `reconcile_restore` with the
  **authentic module fingerprint from the verified backup manifest**, review
  the expected fingerprint mismatch, and call `acknowledge_reviewed_restore` to
  open a live `0.89.0` epoch. A backup without pending waiters should show no
  coordinator-checkpoint issue. A backup with pending waiters (`waiting`,
  `claimed`, or `adopted` without a `consumed` adoption) always reports
  `AI_RESTORE_COORDINATOR_CHECKPOINT_INVALID`, because closure does not rewrite
  them; see the AI migration for what to check before acknowledging.
- **Required checkpoint-trait method.** `AiAgentCheckpointAdopter` and
  `AiAgentSupervisedCheckpointControl` require
  `subscription_adoption_egress_denied_closed` with no default implementation;
  non-subscription adapters return `Ok(false)` and wrappers around the bundled
  subscription checkpoint adapters must forward it to avoid `AiError::Conflict`
  and `LeaseLost` cleanup after an adoption-time egress denial closes the run.
- `AiCapabilityBrokerSession::with_changed_where_ceiling`,
  `AiGraphqlSubscriptionCapability::broker_projection`, and
  `AiGraphqlSubscriptionCapability::check_changed_where_ceiling` clamp `Secret`
  to `Restricted`. The runtime also clamps the broker predicate ceiling to
  `AiDeploymentEgressBoundary::maximum_classification` during describe,
  `describe_type`, and wait registration.
- Wait registration validates Changed predicate fields against the exact
  ceiling-projected predicate set before JSON Schema validation (via
  `AiGraphqlSubscriptionCapability::compile_compact_with_changed_where_ceiling`),
  so hidden and unknown predicate fields follow the same path and return the
  same `AiError::InvalidInput` schema-mismatch error.
- When destination egress policy denies a durable wait outcome (timeout,
  matched event, or event limit) at queueing or at adoption after recording the
  egress audit decision, the waiter, adoption (when present), tool call, step,
  and run close atomically in state `Failed` with terminal code
  `subscription_egress_denied`, and both read-only and supervised coordinators
  return `Failed` instead of `RecoveryRequired` (assuming any custom wrapper
  forwards `subscription_adoption_egress_denied_closed`). Audit-sink or
  pre-decision errors are never mapped to `subscription_egress_denied`.

See the
[AI migration](crates/graphql-orm-ai/MIGRATION.md#clamp-broker-changed-predicate-ceiling-and-unify-registration-errors-1043)
and
[tool-profiles migration](crates/graphql-orm-ai-tool-profiles/MIGRATION.md#uniform-changed-predicate-ceiling-refusal-1043).

### Wrap S3 secret access keys (#1045)

**Action needed** in Storage 0.30.0. Convert the value assigned to
`S3StorageConfig::secret_access_key` with `.into()` or pass a
`secrecy::SecretString`. See the
[storage migration](crates/graphql-orm-storage/MIGRATION.md#0300-zeroizing-s3-secret-access-keys).

### Limit semantic type reference nesting (#1047)

**Action needed** in operation catalog 0.24.0, which ORM 0.266.0 re-exports, for
code that moves a field out of a `GraphqlSemanticTypeRef` by value, or that
parses, decodes or serializes standalone types with more than 16 nested lists.
Upgrade ORM and macros together. Valid catalogues already meet the limit and
retain their wire format and fingerprints.

- `GraphqlSemanticTypeRef` implements `Drop`, so a pattern that binds `item` or
  `name` by value no longer compiles (E0509). Match by reference, and clone the
  part you need to keep:

  ```rust
  // Before: `while let GraphqlSemanticTypeRef::List { item, .. } = current { current = *item }`
  let mut current = &type_ref;
  while let GraphqlSemanticTypeRef::List { item, .. } = current {
      current = item;
  }
  ```

- Keep at most 16 list wrappers around the named type. Decoding a deeper value
  fails, and serializing one built in code now returns an error. Regenerate
  stored values that are deeper.
- `parse_graphql_type` refuses a signature with more than 16 nested lists with
  `semantic type nesting is invalid`, and catalogue composition returns that
  error for such an argument or result signature. Earlier releases returned a
  parsed value from the parser. Generated field, argument and input metadata
  over the limit never passed catalogue validation, and now panics as soon as
  it is built. Reduce the list nesting of the declared type.
- `Debug` output stops at the same limit and marks the omitted item with `..`.

### Validate AI tools against finished SDL (#912)

**Action needed** in AI 0.185.0 and tool profiles 0.47.0. Supply the finished
SDL when loading or registering GraphQL tools, recompile persisted capability
indexes for index format version 4, and keep GraphQL tool documents within the
128-level syntactic delimiter nesting limit. No AI schema-module or database
migration is needed.

Before

```rust
let manifest = AiGraphqlToolManifest::from_extension_payload(payload)?;
manifest.register_into(&mut tools, operation_catalog, operation_policy)?;
```

After

```rust
let manifest = AiGraphqlToolManifest::from_extension_payload(payload, finished_sdl)?;
manifest.register_into(finished_sdl, &mut tools, operation_catalog, operation_policy)?;
```

Source the exact finished SDL from the mounted owning schema, or verify its
fingerprint against an independently provisioned active owner and target pin.
Never load the SDL and manifest together from the same unverified bundle.
Matching hashes establish consistency with the supplied bytes. The deployment
establishes that those bytes describe the active schema.

`register_into_with_finished_schema` accepts the same arguments as before.
Federated hosts continue to pass active subgraph SDL to
`AiGraphqlToolManifestSet::aggregate` before registering the set.

Standalone GraphQL tools can still select interface fields and use fragments
on interfaces or unions when another operation declares transient inputs.
Registration checks the fields and fragments the tool uses. A variable that
can carry a marked input-object member is refused, including through lists and
non-null wrappers. Typed capabilities also refuse marked relationship
arguments and reachable input-object members. Document validation applies an
iterative pre-parse syntactic delimiter nesting limit of
`AI_GRAPHQL_TOOL_DOCUMENT_MAXIMUM_NESTING_DEPTH` (128, counting `[`, `{`, and
`(` outside strings, block strings, and comments) before invoking the GraphQL
parser, and traverses selections, named fragments, and inline input values
iteratively after parsing. The limit is sized for a thread stack of at
least 1 MiB in debug builds.

Install the independently verified fingerprint in
`GraphqlExecutionTargetRegistry`. Runtime construction refuses static
GraphQL descriptors and typed query, mutation, or subscription capabilities
whose target is missing or pinned to a different SDL. Rebuild typed catalogs
and recompile persisted broker indexes against the SDL actually served by each
target: `AI_CAPABILITY_INDEX_VERSION` is now `4`, index compilation refuses a
query, mutation, or subscription catalogue whose capabilities name a different
logical target than the index, and pre-version-4 persisted indexes are refused
on deserialization and index-set admission with a recompile error. Provider
dispatch checks offered definitions against the runtime catalog and active
pin. The runtime also checks each current broker index against its target
pin before returning metadata or admitting execution. Entries and grouped
operations whose capability IDs are present in the bound tool catalog must
belong to the index's logical target. This guard does not check entries
absent from that catalog, and they cannot execute.
`AiRuntime::bind_capability_broker` always binds the runtime's full catalog.
Direct broker hosts can enable the same checks with
`AiCapabilityDiscoveryBroker::with_active_targets`,
`AiCapabilityDiscoveryBroker::with_active_tool_catalog`, and
`GraphqlExecutionTargetRegistry::matches_schema`, and should bind their
complete catalog with `with_active_tool_catalog`. Use schema-aware
registration for any descriptor carrying a GraphQL document or contract.

For direct descriptor registration, bind the operation contract's schema
fingerprint with `finished_schema_fingerprint(finished_sdl)` and pass the
owning SDL to the catalog. Both methods refuse documents that map arguments
marked `@transientInput`.

```rust
// Before
tools.register_with_disclosure(descriptor, disclosure)?;
tools.register_generated_with_disclosure(descriptor, disclosure, operations, policy)?;

// After
tools.register_with_disclosure(finished_sdl, descriptor, disclosure)?;
tools.register_generated_with_disclosure(finished_sdl, descriptor, disclosure, operations, policy)?;
```

In custom implementations of `AiGraphqlToolManifestCatalog`, update the
three callbacks to accept the validation token instead of separate descriptor
and disclosure arguments.

```rust
// Before, callback calls used a descriptor and disclosure.
catalog.register_custom_manifest_entry(descriptor, disclosure)?;
catalog.register_generated_manifest_entry(descriptor, disclosure, operations, policy)?;
catalog.register_aggregated_manifest_entry(descriptor, disclosure)?;

// After, callbacks receive the entry supplied by the manifest or manifest set.
catalog.register_custom_manifest_entry(validated)?;
catalog.register_generated_manifest_entry(validated, operations, policy)?;
catalog.register_aggregated_manifest_entry(validated)?;
```

See the [catalog callback migration](crates/graphql-orm-ai-tool-profiles/MIGRATION.md#validate-ai-tools-against-finished-sdl-912).

### Declare SQL Server temporal storage (#521)

**Action needed.** Before upgrading ORM and macros together to 0.262.0,
inspect the deployed column types for writable SQL Server fields marked
`#[date_field]` or `#[filterable(type = "date")]`. Fields other than native
chrono or explicitly mapped `time::OffsetDateTime` types require `mssql_type`.
This includes `String` and `Option<String>` fields that use a Rust type alias.

```rust
#[graphql_orm(mssql_type = "DATETIME")]
#[filterable(type = "date")]
occurred_at: String,

#[graphql_orm(mssql_type = "NVARCHAR(64)")]
#[filterable(type = "date")]
source_timestamp: Option<String>,
```

Use the existing column's type and precision, for example `DATETIME2(7)`,
`DATETIMEOFFSET(3)`, `DATE`, or `TIME(7)`. You can also declare the type on
a plain String field that represents a temporal column. The declaration
updates generated schema metadata and DDL. Applying a declaration that
matches the deployed column requires no DDL or data migration.

Generated insert, update and upsert assignments send native SQL Server
parameters for declared temporal columns. Generated write targets and
readbacks use the declared precision to match the stored key.
Supply ISO dates, timestamps, or clock times. Include seconds when supplying
a time. `DATETIME` and `DATETIME2` store the local clock and decode it with a
UTC label. For example, `2026-04-09T00:30:00+05:30` reads back as
`2026-04-09T00:30:00Z`. To preserve the instant, normalize to UTC before
writing or use `DATETIMEOFFSET`.

SQL Server rounds `DATETIME` to 1/300-second (about 3.33 ms) ticks and
`SMALLDATETIME` to minutes. Generated mutations validate the range after
rounding and return `INVALID_INPUT` with the field name before mutation
hooks run. A value that rounds past midnight on the last supported date
is refused. In nested creates, child policies see the stored parent key
before the write transaction begins, and the request is refused before
writing if the child column cannot preserve it.

Declared text columns store the original input spelling even on pools
with `typed_temporal_parameters(true)`. That option still controls
temporal text operands in date filters, projection lookups and raw SQL.

Verify on a disposable copy using fresh MDY and DMY login sessions.
Insert, update and upsert an ambiguous date such as `2026-04-09` and read
the physical value back. Compare text-stored values to the exact input.
Review historical rows separately if a deployment used date-sensitive
text conversion. Upgrading changes future writes only.

### Refresh Changed subscription schema pins (#1004)

**Action needed** for deployments with opted-in scalar Changed predicates.
Generated subgraphs now emit `@changedWhere`, changing their SDL bytes and
schema fingerprints. Re-export the finished subgraph SDL and regenerate the
capability catalogue, index, and pinned descriptors. Update target schema
pins and fingerprint-based rule or approval references together, then
rediscover and describe the capabilities in active broker sessions. For
brokered filters, compile the subscription catalogue with trusted target
authorization metadata and bind the current provider's predicate ceiling
as described in the [AI migration guide](crates/graphql-orm-ai/MIGRATION.md#refresh-subscriptions-with-changed-filters-1004).

Drain or cancel affected durable waits before upgrading. A wait whose stored
schema binding no longer matches can return `Conflict`. A removed or
replaced broker capability can also close the wait as `capability_stale`.
Re-register the observation against the updated target and a fresh cursor.
No database schema or data migration is needed.

### Share AI capability entry metadata (#551)

**Action needed** for hosts that construct or mutate
`AiCapabilityIndexEntry`. Convert scalar and relationship vectors to
shared slices and wrap aggregate features in an `Arc`. The wire format
and fingerprints are unchanged. No data migration is needed.
[Construction and mutation examples](crates/graphql-orm-ai/MIGRATION.md#share-ai-capability-entry-metadata-551)

### Pin a reviewed AI query resolver export (#934)

**Action needed** for hosts who enable this opt-in. Provision the reviewed v1
resolver catalogue JSON and the independently configured expected fingerprint.
Publish the generated-query registry and capability index together. After an
export change, the provider must discover and describe the target again in
its current session. No data migration is needed.
[AI setup](crates/graphql-orm-ai/docs/capability-discovery-and-execution.md#pin-a-reviewed-query-resolver-catalogue)

Upgrade ORM and macros together to 0.265.0.

### Opt into chrono host fields (#768)

**Action needed** for hosts that persist chrono fields or construct chrono SQL
parameters. Add the ORM's `chrono` feature alongside the backend, for example
`features = ["postgres", "chrono"]`. Import chrono types from your own
`chrono` dependency. For GraphQL chrono scalars, keep async-graphql's
`chrono` feature enabled in the host.

Update matches on `TemporalValue::kind()` to use the payload-free
`TemporalKind` variants. Read the original spelling from
`TemporalValue::as_text()` and parse it when a typed value is needed.
Use `graphql_orm::graphql::orm::CalendarDate` for explicit calendar anchors
in handwritten `DatabaseFilter::matches_entity_at` implementations and calls
to `date_filter_matches_at` or `date_filter_truth_at`. Construct it with
`CalendarDate::from_ymd_opt` or get the current UTC date with
`CalendarDate::today_utc()`. Read the date components with `to_ymd()`.

Both host features can be enabled together. To switch a field to
`time::OffsetDateTime`, enable `time` and use the explicit
`#[graphql_orm(time_offset_datetime)]` storage mapping. Switching the field's
GraphQL scalar changes its UTC suffix from `+00:00` to `Z`. Hosts that
retain their field types need no data migration.

### 1. Match transaction modes with a wildcard (#833)

**Action needed.** Add a wildcard arm to exhaustive matches on
`TransactionMode`. Handle the modes your application supports explicitly and
return an error from `_ =>` for any other mode. The new `ReadSnapshot` mode
is available through `Database::transaction` and `transaction_with_auth`.
Use `TransactionError::read_snapshot_error()` to inspect typed refusals.
The dedicated snapshot methods still provide the narrower read-only context.

Propagate errors with `?` or handle refusal when calling
`MutationContext::database()`, `WriteInputContext::database()` or the hidden
SQLx `MutationContext::executor()`. A snapshot refuses access to the pool
and to the pinned executor. Typed entity and projection reads, including
forward and backward keyset pages, use the pinned connection.

Read policies called by a snapshot receive a pool-free database view,
including when they clone it. Use `Database::try_pool()` if a policy
can handle a refused pool lookup.

### 2. Review SQL Server keyset orders on opted-in pools (#521)

**Action needed.** On pools configured with
`MssqlPoolOptions::typed_temporal_parameters(true)`, remove String-valued
temporal fields from generated keyset orders. The ORM refuses these orders
because lexical order on text columns can differ from instant order and
legacy `datetime` cursors can lose precision. Use a different keyset order
or keep the pool's text binding default. Cursor encoding is unchanged.

If you construct `KeysetOrderColumn` with a struct literal, use `asc()` or
`desc()` and optionally `nulls_first()`. Use `temporal_text()` to mark a
custom order column subject to the same validation.

PostgreSQL runtime GraphQL date-times and backup restores bind typed
`TIMESTAMPTZ` values with the same UTC instants.

### 3. Declare dotted database columns explicitly (#793)

**Action needed.** Inspect each dotted `db_column` in the existing database
before upgrading. If the declaration was intended to refer to a column on
the entity's table, remove the qualifier and use the physical column name.
If an earlier migration created a column whose name contains a dot, delimit
the entire physical name as one identifier. For example, use
`#[graphql_orm(db_column = "\"a.b\"")]` on SQLite and PostgreSQL, or
`#[graphql_orm(db_column = "[a.b]")]` on SQL Server. Double each closing
delimiter that belongs to the name. The derive reports an error at an
ambiguous declaration so an upgrade cannot silently retarget a deployed column. A declaration that
matches the existing physical name needs no data migration.

### 4. Adopt the consuming Codex turn dispatch (#828)

**Action needed** for Codex app-server process implementations. The next
breaking graphql-orm-ai release moves all six turn methods to a consuming
dispatch. Use the protocol actor's `write_turn` with the shared process writer.
See the [AI migration guide](crates/graphql-orm-ai/MIGRATION.md#breaking-release-unreleased).
No data migration is needed.

### 5. Review private fields in generated search documents (#905)

**Action needed.** Remove a statically unreadable target field from
`search_relation(fields = [...])`, make the field GraphQL-readable, or mark
the persisted target field `#[graphql_orm(allow_search_document)]`. Choose
the opt-in only if callers who may search the source may also discover
matches on the target field's text. Existing search policies still apply.
If you remove a source, call the source entity's `rebuild_search_index` to
remove its text from existing search documents.

### 6. Review SQL Server covering indexes in schema plans (#880)

**Action needed.** Migrate `IndexDef` and `IndexModel` struct literals to
`IndexDef::new` and `IndexModel::new` (or `IndexModel::from(&index_def)`).
Use `..` in destructuring patterns.

Non-filtered SQL Server covering indexes (`INCLUDE` without a `WHERE` filter)
are now modeled directly through `included_columns`, superseding the
[0.269.0 opaque-catalog handling](#02690-opaque-catalog-indexes) that omitted
automatic drops and replacements for them: SQL Server plans distinguish a
non-filtered index with `INCLUDE` columns from a plain declaration, report a
mismatch, and on managed tables plan destructive drop/recreate replacement
steps. To keep a covering index in the target, declare its included columns
with `IndexDef::with_included_columns` or set `IndexModel::included_columns`.
Entity derives cannot declare included columns yet: if an administrator added
`INCLUDE` columns to a non-filtered index that a derived entity also declares,
either patch the `SchemaModel` before planning or accept the destructive
replacement.

Filtered SQL Server indexes whose `WHERE` predicate cannot be parsed into the
closed-set predicate model—including filtered covering indexes combining
`INCLUDE` and an unparseable `WHERE` clause—still retain opaque predicate
metadata: schema diffs omit automatic drops and replacements for them on
retained tables, and `try_build_migration_plan` refuses conflicting
declarations over them. PostgreSQL `INCLUDE` covering indexes (along with
unmodeled methods, operator classes, collations, and `NULLS` ordering) and
SQLite non-`BINARY` index collations likewise remain opaque catalog metadata.

### 7. Rebind once for capability broker version 3 (#551)

**Action needed** for fixed-broker hosts of graphql-orm-ai. The broker gains
`graphql.capabilities.browse` and continuation handles for generated keyset
roots. Every broker definition fingerprint and fixed-broker session binding
changes once, so retained fixed-broker sessions rebind once. Admit the five
new broker definition fingerprints wherever you list them by value. Add the
`Browse` arm to exhaustive `AiCapabilityBrokerOperation` matches. Capability,
catalogue, index and existing plan fingerprints are unchanged, and approvals
stay valid. See the [AI migration guide](crates/graphql-orm-ai/MIGRATION.md#capability-broker-version-3-551).
No data migration is needed.

### 8. Apply AI schema module 0.89.0 for brokered generated mutations (#551)

**Action needed** for hosts of the graphql-orm-ai ORM services. Apply AI
schema module 0.89.0 (superseding the unreleased 0.86.0 and 0.87.0 modules in
this breaking release): upgrading from released 0.85.0 or 0.88.0 adds two nullable tool-call columns to
record the provider-facing identity of a call routed through the fixed broker
alongside `#1043`'s persisted `"failed"` adoption state. There is
no backfill and existing rows stay direct calls. A fixed-broker session can
now opt in to generated mutations with
`AiCapabilityBrokerSession::with_brokered_mutations` under the classified
native supervised coordinator; the coordinator classifies, rule-checks and
approves the resolved mutation exactly as the direct definition, and
re-proves current rules immediately before dispatch. Construct
`OrmAiConsequentialToolCallService` with `with_rule_resolver` to execute
brokered approvals; without it they are refused. The
discover, browse and execute broker fingerprints change in this same
release. Approved generated mutations now execute instead of converging to
`RecoveryRequired`. See the [AI migration guide](crates/graphql-orm-ai/MIGRATION.md#generated-mutations-through-the-capability-broker-551).

Build the broker index from the compiled mutation catalogue in the running
process. The compiler rejects mutations with `@transientInput` arguments,
and restored index metadata cannot supply that check.

### 9. Describe fixed-broker candidates by reference (graphql-orm-ai)

**Action needed** for fixed-broker hosts of graphql-orm-ai, and for tests or
model guidance that read broker results. Fixed-broker discover results no
longer carry `indexFingerprint` or `candidateFingerprint`, and describe
results no longer echo `candidateFingerprint`: those fingerprints covered
operations host policy hides from the principal. Every discover candidate
now carries an opaque `candidateReference`, bound to the principal, AI
session, run, attempt and provider session that received it and to the exact
search snapshot it was issued with. Describe requires both `capabilityId` and
`candidateReference`; a legacy `candidateFingerprint`, `null` included, is
`selection_stale`. Discover and describe use disclosure
contracts `capability-broker-discover/v4` and
`capability-broker-describe/v4`. The describe definition fingerprint changes
in this same release, so admit the current five broker fingerprints where you
list them. The discovery cache no longer lets a later run describe an
earlier run's candidate; each run discovers again. `capability_stale` now
reports only a change to what the principal was shown; a change it cannot see
refreshes the binding. `with_maximum_discovery_authorizations` counts only
the admitted view. AI tool profiles 0.34.0 adds `contract_fingerprint` to
capabilities and index entries, so index, index-set and entry fingerprints
change once and eager, client-deferred and provider-deferred sessions rebind
once. Pinned rules for brokered mutations stop admitting them after any
catalogue edit until refreshed (known limitation). See the
[AI migration guide](crates/graphql-orm-ai/MIGRATION.md#run-bound-discover-candidate-references).
No data migration is needed.

### 10. Validate default sorts against persisted columns (#542, #942)

**Action needed.** Review each entity's `default_sort`. Use a comma-separated
list of persisted physical column names, each with optional `ASC` or `DESC`.
A column may be qualified with the entity's own table. Delimit names that
contain punctuation or whitespace using the database's identifier syntax.

Expressions such as `(SELECT …) ASC`, `pk + 0 DESC` and `column DESC NULLS LAST`
no longer compile. Sort by `pk DESC` directly for the arithmetic example.
Move derived values or null ranks into declared database columns and order
by those columns, or use an explicit backend-specific query for ordering
that needs SQL expressions.

Regenerate catalogues from the upgraded schema and refresh pinned client
interpretation fingerprints before deploying. The renderer quotes reserved
and uppercase identifiers, normalizes sort-clause spacing, and brackets SQL
Server table qualifiers.

For SQL Server entities without an explicit `default_sort`, the runtime
schema's default-order field IDs now use `table.id` in place of
`table.[id]`. Regenerate stored runtime schema documents derived from static
entities and refresh fingerprints and references that use those IDs.

Handwritten `DatabaseEntity` implementations that use runtime schema
conversion must supply `DEFAULT_SORT_TERMS` for a nonempty `DEFAULT_SORT`.
When constructing `EntityMetadata` directly, set `default_sort_terms` to the
corresponding column declarations and directions. Set each term's
`expression` to its backend-rendered column reference, including any table
qualifier and omitting the direction.

### 11. Opt in to brokered subscription waits (#551)

**Action needed** for fixed-broker hosts of graphql-orm-ai, and for hosts
whose rules list subscription fingerprints. A fixed-broker session can opt in
to generated subscriptions with
`AiCapabilityBrokerSession::with_brokered_subscriptions`; the host routes a
broker execute that resolves to one to
`OrmAiSubscriptionWaitService::register_wait` with
`AiSubscriptionWaitRegistrationContext::with_capability_delivery`, on a wait
service built with `with_capability_broker`, which re-admits the wait through
the host's broker at every claim, delivery and resumption. Configure the
broker with `with_revocation_version` and implement admission on checkpoint
adapters. Host-driven turns must apply final admission before dispatch.
The wait is classified by the resolved subscription's own fingerprint, keeps the
schema module 0.89.0 dual identity, and answers the provider's broker call.
The discover and execute broker fingerprints change in this same release.
Rule allowlists now admit a subscription by its capability fingerprint, and
a removed or replaced subscription, or broker entry, closes its wait as
`capability_stale` (coordinators record it at resumption too), and a session
that does not reach a loaded reference's family gets `selection_stale`.
This completes the #551 broker scope. See the
[AI migration guide](crates/graphql-orm-ai/MIGRATION.md#generated-subscriptions-through-the-capability-broker-551).
No schema or data migration is needed.

This batch also adds [typed Changed filters for eligible brokered waits](#refresh-changed-subscription-schema-pins-1004).
Direct GraphQL clients can continue using the opt-in scalar Changed `where` filter.

## 0.323.0: Custom SQL Server feature selection in backend_selected_graphql_entity

**No action.** Upgrade `graphql-orm` and `graphql-orm-macros` together. Existing
`#[backend_selected_graphql_entity(...)]` call sites that omit `mssql_feature`
continue to emit `#[cfg(feature = "mssql")]` byte-identically, and runtime
APIs, GraphQL SDL, catalogues, and migration plans are unchanged.

- **Optional `mssql_feature` for multi-TLS companion crates (fixes #1307):**
  companion crates that expose a single `mssql` feature forwarded to either
  `graphql-orm/mssql` or `graphql-orm/mssql-rustls` need no change. Companion
  crates that expose both `mssql` and `mssql-rustls` backed by a shared
  internal feature (for example `_mssql`) can now pass
  `mssql_feature = "_mssql"` on `#[backend_selected_graphql_entity(...)]` so
  the SQL Server entity branch is gated on `#[cfg(feature = "_mssql")]` instead
  of `#[cfg(feature = "mssql")]`.
- **Compile-time validation:** `mssql_feature` must be a single valid non-empty
  Cargo feature name string literal (and cannot collide with `"sqlite"` or
  `"postgres"`). Invalid, empty, or duplicate `mssql_feature` arguments fail at
  compile time with a spanned `syn::Error`, and `mssql_feature` is stripped
  before emitting `#[graphql_entity(...)]`.

## 0.322.0: Macro hygiene, attribute validation, and sanitized relation database lookups

**No action.** Upgrade `graphql-orm` and `graphql-orm-macros` together. Existing
valid entities, public Rust APIs, GraphQL SDL, catalogues, and migration-plan
formats are unchanged.

- **Sanitized missing-database errors in relation preparation (refs #542):**
  generated `#[relation(filter)]` and `#[relation(order_aggregate(...))]`
  `__gom_prepare_read` helpers now call
  `graphql_orm::db::request_database::<B>(ctx)?` instead of raw
  `ctx.data::<Database<B>>()?`, returning the sanitized `INTERNAL_ERROR` when a
  schema omits `Database<B>`.
- **Stricter nested attribute and `default_sort` validation:** unknown options
  inside `#[graphql_orm(spatial(...))]` and malformed `default_sort` clauses
  (empty/whitespace-only, non-whitespace control characters, or raw `;`, `--`,
  `/*`, `*/` sequences, including inside quoted names or string literals) now
  fail at compile time with a spanned `syn::Error` (standard SQL whitespace
  `\t`, `\n`, and `\r` in multi-line clauses remains accepted); previously
  discarded field-attribute parse errors now propagate instead of being ignored.
- **Prelude hygiene and panic avoidance:** emitted `String`, `Into`, `Some`,
  `vec!`, and `format!` references are fully qualified against user-crate
  shadowing, and remaining proc-macro `panic!` / bare `.unwrap()` paths are
  replaced with spanned `syn::Error` / guarded checks.

## 0.321.0: SQL Server TLS selection

**No action.** Upgrade `graphql-orm` and `graphql-orm-macros` together. The
existing `mssql` feature continues to select `tiberius/native-tls` with no
behavior or public API change.

- **Opt-in `rustls` for SQL Server (fixes #1037):** to use `rustls` with `ring`
  (honoring any process-installed `CryptoProvider::install_default()`) without
  linking `aws-lc-sys`, `native-tls`, `async-native-tls`, or `openssl-sys`,
  replace `"mssql"` with `"mssql-rustls"` in the `graphql-orm` dependency's
  feature list and keep `default-features = false` for a SQL Server-only build.
  Select exactly one SQL Server TLS feature (`mssql` or `mssql-rustls`) across
  the dependency graph; enabling both fails at compile time. Under
  `mssql-rustls`, default certificate trust caches system CA certificates once
  and returns a TLS error (without panicking) if no OS CA certificates are
  installed (or pass `TrustServerCertificateCA` / `trust_cert_ca(..)`).
- **Retained Tiberius fork revision:** pinned at `Dastari/tiberius`
  (`feature/query-notifications-rustls`, rev
  `461d6b0d3146b7ba4d3ac9d698fbcb33b6a33c67`, moved from
  `first-assist/tiberius`), based on upstream `prisma/tiberius` `main` commit
  `c1d2e74` (rustls 0.23 upgrade) plus the two rebased SQL batch
  query-notification commits and the `ring` / cached-roots / mutual-exclusion
  TLS hardening commit.
- **Macro backend naming unchanged:** entity attributes, `schema_roots!`, and
  `compose_schema_roots!` continue to declare `backend = "mssql"` with either
  `mssql` or `mssql-rustls`.

## 0.320.0: Deduplicated, affected-table-scoped SQLite rebuild foreign_key_check

**No action.** Upgrade `graphql-orm` and `graphql-orm-macros` together. Public Rust APIs, GraphQL SDL, catalogues, and
migration-plan formats are unchanged.

- **Eliminated redundant full-database SQLite FK scans during table rebuilds
  (fixes #1248):** `sqlite_unique_rebuild` no longer runs an unscoped
  `PRAGMA main.foreign_key_check` per rebuilt table inside `prepare_all()` /
  `preflight()`. Instead, `apply_sqlite_migration_statements_transactionally()`
  performs one authoritative transactional verification pass before `COMMIT`,
  running `PRAGMA main.foreign_key_check(<quoted_table>)` strictly on affected
  tables (`mutated_tables ∪ incoming_fk_child_tables`, including tables touched
  by `CREATE UNIQUE INDEX` / `DROP INDEX`, unioned across pre- and post-DDL
  catalogs, deduplicated case-insensitively, and properly double-quote escaped).
  Any unrecognized or multi-statement raw SQL executed while
  `PRAGMA foreign_keys = OFF` is active fails closed to an unscoped
  `PRAGMA main.foreign_key_check`.
- **Behavioral notes:**
  - Migrations that previously failed preflight due to pre-existing FK
    violations on **unrelated** tables (tables with no foreign-key relationship
    to any mutated table), or repair migrations that themselves remove a broken
    FK constraint (e.g., rebuilding to drop a broken FK or `DROP TABLE` on a
    broken child), now succeed as long as all affected tables pass post-DDL
    verification.
  - Pre-existing and rebuild-induced outgoing or incoming FK violations on
    affected tables are now reported inside `apply()` (`SQLite foreign_key_check
    failed after controlled rebuild during migration ...`) rather than during
    `preflight()` (`UnsupportedCapability`), rolling back schema, data, and
    migration history atomically (leaving at most an empty
    `__graphql_orm_migrations` table if the very first migration aborts).

## 0.319.0: Live cross-backend canonical sort-key parity acceptance and MSSQL schema-validation fixes

**No action.** Upgrade `graphql-orm` and `graphql-orm-macros` together. Existing
entities without `sort_normalizer` and unqualified sort-keyed tables have zero
generated code, SQL, index-name, GraphQL SDL, catalogue, or fingerprint changes.

- **Live cross-backend canonical sort-key parity acceptance (fixes #1237):**
  added `tests/sort_normalizer_parity.rs` and wired it into
  `scripts/run-owned-database-lanes.sh` (`sort-normalizer-parity`, `sqlite`,
  `postgres`, `mssql`) and CI's owned PostgreSQL and SQL Server lanes, verifying
  ordering, keyset pagination, every write path (including SQL Server temp-table
  `UPSERT` with `VARBINARY(64)`), additive migration, locking
  `rebuild_sort_keys` / `verify_sort_keys`, `ExternalReadOnly` refusal, and
  live SQL Server `VARBINARY` `0x00` right-padding parity. See
  [docs/reference/graphql-orm/canonical-sort-keys.md](docs/reference/graphql-orm/canonical-sort-keys.md).
- **Schema-qualified sort-key shadow index naming and SQL Server primary-key
  validation:** `graphql-orm-macros` now sanitizes schema separators and quote
  delimiters in generated sort-key shadow index names (for example
  `dbo.devices` emits `idx_dbo_devices_ip_address__sort` instead of containing
  a literal `.`), and `graphql-orm`'s `validate_schema_models` normalizes SQL
  Server bracket-quoted `PRIMARY_KEYS` against declared-form introspected
  primary keys so post-apply validation and diff report zero drift.

## 0.318.0: Canonical cross-backend sort keys with SortNormalizer and IpAddrSortNormalizer

**No action.** Upgrade `graphql-orm` and `graphql-orm-macros` together. Entities
that do not declare `#[graphql_orm(sort_normalizer = ...)]` have zero generated
code, SQL, GraphQL SDL, catalogue, or fingerprint changes.

- **Optional adoption of `SortNormalizer` / `IpAddrSortNormalizer` (refs #1237):**
  add `#[sortable]` and `#[graphql_orm(sort_normalizer = IpAddrSortNormalizer)]`
  (or a custom `SortNormalizer<str>`) to a `String` or `Option<String>` field
  to sort and paginate canonically across SQLite, PostgreSQL, and SQL Server via
  a hidden binary shadow column (`BLOB` / `BYTEA` / bucketed
  `VARBINARY(16 | 32 | 64 | 128 | 256)`, `VARBINARY(64)` for
  `IpAddrSortNormalizer`). For existing populated tables, apply the additive
  schema migration and then run
  `Database::rebuild_sort_keys::<Entity>(SortKeyRebuildOptions::default())`
  followed by `Database::verify_sort_keys::<Entity>()`. See
  [docs/reference/graphql-orm/canonical-sort-keys.md](docs/reference/graphql-orm/canonical-sort-keys.md)
  and
  [docs/how-to/add-canonical-sort-key.md](docs/how-to/add-canonical-sort-key.md).
- **Cursor invalidation when opting an existing field in:** enabling
  `sort_normalizer` on an existing sortable field switches keyset cursor values
  for that field from raw strings to normalized binary bytes; previously issued
  cursors for that sort field are rejected with `CURSOR_INVALID`.
- **Backup schema hash and restore when opting in:** enabling `sort_normalizer`
  adds the shadow column to `EntityBackupDescriptor.columns`, which changes
  `stable_schema_hash`. Backups taken before opt-in will fail schema comparison
  against the post-opt-in schema unless restored under the pre-opt-in schema
  first and then migrated forward. When a normalized field uses
  `#[backup(exclude)]`, `#[backup(redact)]`, or an adapter-level
  `OrmBackupAdapter::with_column_backup_policy` `Exclude` / `Redact` override
  (`graphql-orm-backup` `0.40.0+`), its shadow column is excluded from backups
  so normalized bytes are never leaked into backup artifacts; run
  `Database::rebuild_sort_keys` after restoring a backup to repopulate the
  shadow column.

## 0.317.0: Composed root-set owned-helper tightening and live MSSQL+SQLite acceptance

**No action.** Upgrade `graphql-orm` and `graphql-orm-macros` together. Existing
`schema_roots!` invocations, generated GraphQL SDL, catalogues, and fingerprints
are unchanged.

- **Owned-schema helper emission tightened for `compose_schema_roots!` (fixes #247):**
  per-set `graphql_orm_schema_target()` and `graphql_orm_backup_entities()` are
  now emitted strictly for owned non-MSSQL root sets (`managed`, `plan_only`,
  and `validate_only`) and omitted for externally owned sets
  (`external_writable` and `external_read_only`) as well as all SQL Server sets.
  See
  [docs/reference/graphql-orm/composed-root-sets.md](docs/reference/graphql-orm/composed-root-sets.md).

## 0.316.0: Additive multi-backend root-set composition (`compose_schema_roots!`)

**No action.** Upgrade `graphql-orm` and `graphql-orm-macros` together. Existing
`schema_roots!` invocations, generated GraphQL SDL, catalogues, and
fingerprints are 100% unchanged.

- **Optional adoption of `compose_schema_roots!` (refs #247):** services that
  compose entities across two or more distinct backends and ownership policies
  (for example, an `external_read_only` SQL Server root set alongside a
  `managed` SQLite projection cache with allowlisted `Changed` subscriptions and
  no public mutations) can adopt `compose_schema_roots!` directly instead of
  handwritten `MergedObject`/`MergedSubscription` wrappers. See
  [docs/reference/graphql-orm/composed-root-sets.md](docs/reference/graphql-orm/composed-root-sets.md).
- **Cursor / interpretation fingerprint note:** `compose_schema_roots!` computes
  `graphql_orm_interpretation_fingerprint(salt)` through
  `interpretation_fingerprint_for_root_sets`
  (`graphql-orm-composed-interpretation-sha256-v1`), which intentionally differs
  from single-set `schema_roots!` (`interpretation_fingerprint`). Moving an
  entity from a single-set schema to a composed schema changes the cursor
  interpretation fingerprint, while reordering or renaming root sets inside a
  composed schema preserves all catalogue and interpretation fingerprints.

## 0.315.0: Static SQL templates, schema-only trait deduplication, and backend-gated internals

**No action.** Upgrade `graphql-orm` and `graphql-orm-macros` together
(`0.314.0` is folded into this release). There are zero public Rust API,
SemVer, GraphQL SDL, SQL semantics, placeholder ordering, or
authorization/policy/hook/CAS/journal behavior changes compared with
`0.313.0`, except for the two notes below. Every unconditional public Rust
type, function, constant, and trait method is preserved across all feature
combinations (`cargo semver-checks` passes on `sqlite`, `postgres`, and
`mssql`).

- **Static `&'static str` SQL templates across SQLite, PostgreSQL, and SQL Server (refs #1030, #677):**
  `graphql-orm-macros` now pre-renders static `SELECT`, `DELETE`, `INSERT`,
  `INSERT IF ABSENT`, `UPSERT`, key-predicate, `UPDATE` prefix/where,
  managed-version, and CAS SQL templates with dialect-native placeholders
  (`?`, `$1..$N`, `@P1..@PN`) and identifier quoting at macro expansion time.
  `graphql_orm::__private::{repository_write, write_pipeline}` consume these
  constants directly instead of performing runtime identifier re-quoting,
  `.join(", ")`, `format!`, and `normalize_sql` lexing on static statements.
  Per-field `UPDATE` `SET` clauses and implicit `updated_at` assignments are
  likewise emitted as static string literals without per-field `format!`
  expansions, and dead `__gom_rebind_sql` emission is removed.
- **Composite-key inserts use the declared backend dialect (refs #1030):**
  composite-key `INSERT` and `INSERT IF ABSENT` statements in multi-backend
  builds now render with the entity's declared backend dialect rather than
  falling back to SQLite `ON CONFLICT ... DO NOTHING` syntax.
- **Deduplicated `schema_only` vs full entity trait emission (refs #1030):**
  `graphql-orm-macros` now emits `DatabaseEntity`, `DatabaseSchema`,
  `EntityRelations`, `Entity`, and `GraphqlSemanticResultTypeMetadata` through
  one shared helper in `entity/codegen_traits.rs` for both `schema_only` and
  full entity derives.
- **PostgreSQL RLS and change-journal internal gating (refs #1030):** split
  `crates/graphql-orm/src/graphql/orm/rls.rs` (3,056 lines) into an
  unconditional 917-line root plus a `#[cfg(feature = "postgres")]` submodule
  `rls/postgres.rs` (2,190 lines) for PostgreSQL search-table RLS DDL,
  change-journal recorder DDL, live probe/validation logic, and PostgreSQL RLS
  unit tests. Also gated `journal_key.rs` (303 lines), PostgreSQL recorder
  verification/diagnosis in `backup/journal.rs` (~336 lines), PostgreSQL RLS
  validation paths in `schema_manager.rs` (~65 lines), and
  `dialect::identifier_path_is_bare` (7 lines) behind
  `#[cfg(feature = "postgres")]` (~2,901 lines excluded from non-Postgres
  builds).
- **Offline PostgreSQL RLS plans without `feature = "postgres"`:** in builds
  without `feature = "postgres"`, offline
  `build_schema_target_rls_plan(DatabaseBackend::Postgres, Managed | PlanOnly, target)`
  returns only the base `build_rls_policy_plan` statements. Search-table RLS,
  change-log lockdown, and journal recorder DDL are omitted because they
  require `feature = "postgres"`; enable it when generating complete offline
  PostgreSQL plans.
- **SQL Server identifier-table gating (refs #1030):** gated
  `crates/graphql-orm/src/graphql/orm/mssql_identifier_tables.rs` (422 lines)
  and its binary-search lookup helper in `dialect.rs` (17 lines) behind
  `#[cfg(feature = "mssql")]` (439 lines excluded from non-MSSQL builds). When
  `feature = "mssql"` is disabled, `DatabaseBackend::Mssql::render_identifier`
  conservatively bracket-delimits non-ASCII identifiers; with
  `feature = "mssql"` enabled, Unicode 3.2 BMP regular-identifier rendering is
  unchanged.

## 0.313.0: Hoist remaining repository write and write-pipeline async state machines

**No action.** Upgrade `graphql-orm` and `graphql-orm-macros` together
(skipping `0.312.0`, reserved on `next/breaking`). There are zero public Rust
API, SemVer, GraphQL SDL, operation catalogue, authorization, policy, hook,
CAS, or change-journal behavior changes compared with `0.311.0`.

- **Repository write and mutation-context delegation (refs #1030, #677):**
  removed dead generated helpers
  (`__gom_authorize_repository_update_field_writes`, `__gom_emit_changed_event`)
  and redundant per-entity async wrappers (`__gom_fetch_by_*`,
  `__gom_*_with_mutation_context` across single-key, append-only, composite,
  CAS, and bounded writes). Generated `MutationContext*`, `RetentionPurge`,
  `SetDeleteModel`, and `GeneratedUpsertLookup` trait impls now return
  `Box::pin(...)` of the shared `graphql_orm::__private::repository_write`
  futures directly without extra `async move` state machines.
- **Search rebuild, changed-event queueing, and propagation hoisting (refs #1030, #677):**
  hoisted `rebuild_search_index`, `rebuild_search_document`, search write
  maintenance, direct changed-event queueing, and propagation visited-set
  seeding into `graphql_orm::__private::repository_write`. Entities without
  search maintenance or outgoing subscription propagation now emit a
  synchronous `__gom_queue_changed_event` and `std::future::ready(Ok(()))`
  propagation stub.
- **Write-pipeline trait and resolver trimming (refs #1030, #677):**
  consolidated create/update/delete row preparation, post-write readback, and
  change-event queueing inside `graphql_orm::__private::write_pipeline`,
  removing seven per-entity async trait methods on `GeneratedCreate`,
  `GeneratedUpdate`, and `GeneratedDelete` and removing nested
  `async { ... }.await` blocks from generated GraphQL mutation resolvers while
  keeping every error routed through `MutationOutcomeTracker::finish`.
  Generated creates now derive the new primary key after field-write
  authorization checks rather than before, keeping the inserted row and its
  readback consistent.
- **Measured macro-expansion reduction:** `-302` expanded lines (`-2.23%`) and
  `-34` async state machines (`-21.38%`) on `ordinary_write_pipeline` (1
  entity); `-3,966` expanded lines (`-3.22%`) and `-393` async state machines
  (`-23.79%`) on `write_pipeline_contracts` (12 entities).

## 0.311.0: Decompose authorized-pagination, core, entity, and operations modules and consolidate SQLite test harnesses (Slice 4)

**No action.** Upgrade `graphql-orm` and `graphql-orm-macros` together
(`0.307.0`–`0.310.0` folded into this release). Generated Rust code, GraphQL SDL, compile-time diagnostics and their
order and spans, operation catalogues, authorization invariants, the public
Rust API, and SemVer are byte-identical to 0.306.0.

- **Internal ORM `authorized_pagination` decomposition (refs #1030):** split
  the 7,647-line `graphql::orm::authorized_pagination` monolith into a 68-line
  module root plus 12 submodules under
  `crates/graphql-orm/src/graphql/orm/authorized_pagination/` (`row_sql.rs`,
  `policy_sql.rs`, `budget.rs`, `closure.rs`, `predicate.rs`,
  `relation_filter.rs`, `visibility.rs`, `keyset.rs`, `scan_cursor.rs`,
  `execution.rs`, `predicate_tests.rs`, and `scan_cursor_tests.rs`) with
  explicit visibility-preserving re-exports.
- **Internal ORM `core` decomposition (refs #1030):** split the 8,407-line
  `graphql::orm::core` monolith into a 298-line module root plus 17 submodules
  under `crates/graphql-orm/src/graphql/orm/core/` (`sql_value.rs`,
  `decimal.rs`, `auth_context.rs`, `mutation_types.rs`, `transient_input.rs`,
  `policy_handle.rs`, `mutation_context.rs`, `mutation_ops.rs`,
  `mutation_query.rs`, `retention.rs`, `policies.rs`, `helpers.rs`,
  `metadata.rs`, `schema_model.rs`, `schema_snapshot.rs`, `migration_types.rs`,
  and `tests.rs`) with explicit visibility-preserving re-exports.
- **Internal entity proc-macro decomposition (refs #1030):** split the
  13,275-line `crates/graphql-orm-macros/src/entity.rs` monolith into a 55-line
  module root plus 16 submodules under `crates/graphql-orm-macros/src/entity/`
  (`metadata.rs`, `entity_attrs.rs`, `field_attrs.rs`, `helpers.rs`,
  `policy_rls.rs`, `visibility.rs`, `sql_types.rs`, `projections.rs`,
  `filters.rs`, `row_decode.rs`, `codegen.rs`, `codegen_relations.rs`,
  `codegen_fields.rs`, `codegen_emit.rs`, `codegen_traits.rs`, and
  `tests.rs`), and refactored `generate_entity_tokens` into internal collect
  and emit phase helpers, with no changes to macro parsing rules, emitted
  tokens, error messages, or spans.
- **Internal operations proc-macro decomposition (refs #1030):** split the
  10,289-line `crates/graphql-orm-macros/src/operations.rs` monolith into a
  26-line module root plus 13 new submodules under
  `crates/graphql-orm-macros/src/operations/` (`append_and_composite.rs`,
  `authorization.rs`, `generate.rs`, `metadata.rs`, `primary_key.rs`,
  `repository_extensions.rs`, `sql_binds.rs`, `standard_surface.rs`,
  `subscriptions.rs`, `upsert.rs`, `validation.rs`, `write_fields.rs`, and
  `tests.rs`, alongside the existing `mutations`, `nested_create`, `queries`,
  and `standard_paths` submodules), and factored
  `generate_graphql_operations_unfiltered` into internal validator and emitter
  helpers while keeping diagnostic order unchanged. A doc-example parenthesis
  was also corrected.
- **SQLite integration test harnesses, Slice 4 (refs #771):** grouped the
  remaining 15 unreferenced, parallel-safe integration tests into four themed
  harnesses. Repository contributors can run them with
  `cargo test -p graphql-orm --test filter_spatial_and_redaction_contracts`,
  `cargo test -p graphql-orm --test read_authority_and_partition_contracts`,
  `cargo test -p graphql-orm --test schema_and_storage_evolution_contracts`, and
  `cargo test -p graphql-orm --test write_pipeline_contracts`.
  [Testing guide](docs/development/testing.md#orm-integration-test-harnesses)

## 0.306.0: SQLite harnesses, migrations and query module decomposition, exact INTEGER to REAL SQLite rebuilds, and sealed dependent-delete write pipeline

**No action.** Upgrade `graphql-orm` and `graphql-orm-macros` together
(skipping `0.304.0`, reserved on `next/breaking` for #1119; `0.301.0`, `0.302.0`, `0.303.0`, and `0.305.0` are folded into this release). Public APIs, generated GraphQL SDL, operation catalogues, callback
ordering, and authorization invariants remain unchanged.

- **Exact `INTEGER -> REAL` live rebuild verification on SQLite (#1140):**
  - Plan-time classification for SQLite `INTEGER -> REAL` column alterations
    remains `MigrationRisk::Destructive` (requiring explicit
    `allow_destructive: true`), because 64-bit signed integers with `|v| > 2^53`
    round in IEEE-754 `f64`.
  - At apply time, `sqlite_unique_rebuild` inspects `pragma_table_xinfo` for
    both source and rebuilt tables and scopes the relaxed post-copy check
    strictly to non-primary-key (`pk == 0`), non-rowid-alias, non-generated
    (`hidden == 0`) columns changing from integer affinity to real affinity.
  - Rows where `typeof(old) = 'integer'` and `typeof(new) = 'real'` pass iff
    `old BETWEEN -9007199254740992 AND 9007199254740992 AND CAST(new AS INTEGER) = old AND new = old`.
  - Lossy integers (`|v| > 2^53`, including `i64::MAX` and `i64::MIN`),
    `INTEGER PRIMARY KEY` / rowid-alias columns, `REAL -> INTEGER` or other
    affinity transitions, non-integer rows already stored in an `INTEGER`
    column (`NULL`, `REAL`, `TEXT`, `BLOB`), generated columns, and all
    unchanged columns continue to require exact `(typeof, COLLATE BINARY, CAST AS BLOB)`
    preservation and fail closed on mismatch.
- **Runtime write pipeline for `dependent_deletes` and sealed hook dispatch (closes #724, refs #677, #542):**
  generated `dependent_deletes` single-row `update` resolvers now reuse
  `__run_generated_update` / `__run_generated_update_with_transient`, and
  `dependent_deletes` root deletes, dependent row selection, and cascade /
  `SET NULL` prepare-and-apply steps delegate to the doc-hidden runtime helpers
  in `graphql_orm::__private::write_pipeline`
  (`__run_generated_dependent_delete`,
  `__run_generated_dependent_delete_with_transient`,
  `__select_dependent_rows`, and `__prepare_dependent_write`). This removes
  `Hook::dispatch` and token-stream re-parsing from `graphql-orm-macros`, cuts
  10,946 expanded Rust lines across 11 `dependent_deletes` entities
  (`tests/dependent_delete_repro.rs`, -995 lines/entity; 66 -> 0 generated hook
  dispatch calls; 30 -> 0 generated prepared/committed helper structs), and
  narrows `MutationContext::__run_generated_write_hook` to `pub(crate)` so host
  crates cannot attach originating-request authority outside the runtime write
  pipeline (unsupported callers that previously invoked the doc-hidden
  macro-internal `__run_generated_write_hook` directly must use
  `MutationContext::run_mutation_hook`).
- **Internal migrations module decomposition (refs #1030):** split the
  8,457-line `graphql::orm::migrations` monolith into focused submodules
  (`mod.rs`, `preflight.rs`, `diff.rs`, `render.rs`, `plan.rs`,
  `catalog_shared.rs`, `sqlite.rs`, `postgres.rs`, `mssql.rs`, and `tests.rs`)
  with module-level `#[cfg(feature = "...")]` gating on private SQLite,
  PostgreSQL, MSSQL, and shared SQLite/PostgreSQL catalog-parsing submodules.
  Migration planning, DDL rendering, introspection behavior, safety guards, and
  error messages are unchanged.
- **Internal query module decomposition (refs #1030):** split the 9,181-line
  `graphql::orm::query` monolith into a thin module root (`query.rs`) plus 14
  cohesive submodules under `crates/graphql-orm/src/graphql/orm/query/`
  (`traits.rs`, `repository.rs`, `expressions.rs`, `filter_sql.rs`,
  `pagination.rs`, `keyset.rs`, `render.rs`, `aggregate.rs`, `projection.rs`,
  `entity_query.rs`, `entity_query_read.rs`, `entity_query_write.rs`,
  `find.rs`, and `tests.rs`) with explicit visibility-preserving re-exports.
  SQL rendering, filtering, authorization checks, and error messages are
  unchanged.
- **SQLite integration test harnesses, slice 3 (refs #771):** repository
  contributors can run the grouped harnesses with
  `cargo test -p graphql-orm --test backup_and_identifier_contracts`,
  `cargo test -p graphql-orm --test sqlite_catalogue_and_sync_contracts`,
  `cargo test -p graphql-orm --test sqlite_sql_and_metadata_contracts`, and
  `cargo test -p graphql-orm --test sqlite_write_authority_contracts`.
  [Testing guide](docs/development/testing.md#orm-integration-test-harnesses)

## 0.300.0: Large-schema `schema_roots!` ergonomics (chunked custom roots, write-only entities, and subscription exposure)

**No action.** Upgrade `graphql-orm` and `graphql-orm-macros` together
(skipping `0.297.0`, reserved on `next/breaking`; `0.298.0` and `0.299.0` are folded into this release). Existing
`schema_roots!` invocations and entities that do not opt into the new controls
keep byte-identical generated GraphQL SDL, operation catalogues, and runtime
behavior.

- **Chunked custom operation root lists (#1179):** `schema_roots!` now chunks
  custom query, mutation, and subscription root lists (`query_custom_ops`,
  `extra_*_types`, and `described_*_types`) in groups of 12 (`*RootCustomOpsChunk0`,
  `*RootCustomOpsChunk1`, ... when more than 12 custom roots are supplied; up
  to 12 custom roots keep `*RootCustomOpsChunk`) and groups chunks
  hierarchically when total chunks exceed 12, preventing deep flat
  `MergedObject` / `MergedSubscription` expansions on large schemas while
  preserving exact GraphQL SDL field order.
- **Write-only / delivery entities (`queries = false`) (#1179):**
  `#[graphql_entity(..., queries = false)]` omits all generated GraphQL `Query`
  roots (`single`, `list`, `keyset`, `scan`, `search`, `aggregate`) for the
  entity while keeping generated mutations (for example `mutation_shapes = "create"`
  or `append_only = true`), transactional `Before`/`After` hooks, repository
  helpers, `EntityMetadata` (migrations and backups), and semantic metadata
  intact. Conflicting query declarations (`query_shapes`, `aggregate`,
  `aggregate_source`, `federation_key`, `node_id`, and query
  `operation_authorization` categories) and schemas where every entity sets
  `queries = false` with no custom query root are rejected at compile time.
  Under `require_policies: true`, a write-only entity with `write_policy`
  satisfies the policy gate without weakening mutation output readback checks.
- **Optional subscription allowlist / denylist / none (#1179):** `schema_roots!`
  now accepts `generated_subscriptions: "all" | "none" | "allowlist" | "denylist"`
  with `generated_subscription_allowlist: [...]` /
  `generated_subscription_denylist: [...]`, mirroring `generated_mutations`.
  Unknown entities, duplicates, mismatched mode/list pairs, empty lists, and
  entities declaring `subscriptions = false` inside
  `generated_subscription_allowlist` fail at compile time. SDL,
  `graphql_orm_operation_catalog()`, `graphql_orm_semantic_catalog()`,
  `graphql_orm_client_metadata()`, and `GeneratedSubscriptionAdmission` expose
  only permitted subscriptions, collapsing cleanly to `EmptySubscription` when
  no subscription root remains.
- **Runtime write pipeline for generated GraphQL nested creates (refs #724, #677):**
  generated GraphQL nested-create parent resolvers and `nested_create_keys`
  child implementations now delegate request admission, entity admission,
  50-row child bounds, parent `transient_input` attachment and variable-default
  refusal, parent/child `WriteInputTransform` hooks, bound-key tampering checks,
  field write-policy checks, duplicate child key detection, `Before`/`After`
  mutation hook dispatch, transactional DML and readback, post-image row write
  checks, held `Changed` event queueing, explicit rollback on failure, and
  tracked commit to the doc-hidden runtime helpers
  `graphql_orm::__private::write_pipeline::__run_generated_nested_create` and
  `__run_generated_nested_create_with_transient`. Parent resolvers keep the
  returned sealed `GeneratedNestedCreateState` alive through GraphQL output
  release, and child entities no longer emit inline async prepare/write methods
  or authority-bearing prepared structs, cutting 359 expanded Rust lines across
  a nested-create parent+child pair (`tests/nested_create.rs`, -180 lines/entity).
- **SQLite integration test harnesses, slice 2 (refs #771):** repository
  contributors can run the new grouped harnesses with
  `cargo test -p graphql-orm --test sqlite_lifecycle_and_subscription_contracts`,
  `cargo test -p graphql-orm --test sqlite_ordering_and_pagination`,
  `cargo test -p graphql-orm --test sqlite_read_visibility_contracts`, and
  `cargo test -p graphql-orm --test sqlite_schema_and_migration_contracts`.
  Public APIs and test coverage are unchanged.
  [Testing guide](docs/development/testing.md#orm-integration-test-harnesses)

## 0.296.0: Transient input on create, update, delete and required delete expected version

**No action.** Upgrade `graphql-orm` and `graphql-orm-macros` together
(skipping `0.293.0`–`0.295.0`, reserved on concurrent branches; `0.293.0` on `next/breaking`). Existing entities
that do not declare `transient_input` on `create`/`update`/`delete` or
`delete_expected_version = "required"` keep byte-identical generated GraphQL
SDL, operation catalogues, and runtime behavior.

- **Entity-level `transient_input` on `create`, `update`, `delete`, and `upsert` (#1171):**
  `#[graphql_entity(transient_input(type = "...", on = "create,update,delete,upsert", ...))]`
  now accepts any non-empty comma-separated subset of `create`, `update`,
  `delete`, and `upsert`. Each selected mutation gains the bounded, `secret`,
  `@transientInput`-annotated argument (supporting both scalar types such as
  `String` and `#[derive(InputObject)]` types, and optional `required = false`)
  and attaches the request value to `MutationContext` before
  `WriteInputTransform` (`create`/`update`/`upsert`) and `Before`/`After`
  `MutationHook` callbacks run. Values are never persisted, never appear in
  `MutationEvent`, `Changed` events, or the change journal, and are dropped
  before commit or rollback.
- **Required `delete_expected_version = "required"` (#1171):**
  mirroring `update_expected_version = "required"`, declaring
  `delete_expected_version = "required"` on a managed-version entity makes
  `expectedVersion` non-null (`Int!` / `i64`) on the generated single-row delete
  mutation (including `dependent_deletes` roots), refuses missing/null inputs at
  GraphQL validation, distinguishes `NotFound` from `Conflict`, enforces
  `WHERE <pk> = ? AND <version> = <expected>` atomically across SQLite,
  PostgreSQL, and SQL Server, rejects `delete_many` and `on_delete = "cascade"`
  relations at compile time, and fails closed in `RuntimeSchema` conversion.
- **Runtime write pipeline for generated GraphQL `upsert` (refs #724, #677):**
  generated GraphQL `upsert` resolvers now delegate their request admission,
  principal-bound key resolution/checks, entity admission, `before_upsert`
  input transform, transient input storage, locked target lookup and row write
  admission, field write policy checks (including ignored-denial column
  omission), `Before` hook dispatch and `upsert_acknowledge` handling, managed
  version headroom/advancement checks, transactional DML and readback,
  post-image row write check, `After` hook dispatch, change-event queueing, and
  tracked commit to the doc-hidden runtime helper
  `graphql_orm::__private::write_pipeline::__run_generated_upsert`. Resolvers
  keep the returned sealed `GeneratedUpsertState` alive through post-commit
  notifications and GraphQL output release, cutting ~229 expanded Rust lines
  per upsert entity (`write-modes` benchmark).
- **SQLite integration test harnesses (refs #771):** contributors can run the
  grouped SQLite-only harnesses with
  `cargo test -p graphql-orm --test sqlite_authorization_contracts`,
  `cargo test -p graphql-orm --test sqlite_federation_keys`, and
  `cargo test -p graphql-orm --test sqlite_write_exposure_contracts`. Test
  coverage is identical and there are no public API or runtime changes. See
  the [Testing guide](docs/development/testing.md#orm-integration-test-harnesses).

## 0.292.0: Dialect-aware sort deduplication, replay reaper recovery, and Inflector removal

**No action.** Upgrade `graphql-orm` and `graphql-orm-macros` together (skipping
`0.291.0`, reserved on `next/breaking`). Public APIs, GraphQL SDL, operation
catalogues, and authorization invariants remain unchanged.

- **Dialect-aware `ORDER BY` column deduplication (refs #1030):**
  batched relation and primary-key `ORDER BY` deduplication now compares parsed
  column names directly without re-parsing unquoted names, so quoted columns
  containing dots or quote characters (such as `[a.b]` or `["q"]`) deduplicate
  reliably. Matching is also dialect-aware: ASCII case-insensitive on SQL
  Server and SQLite (preventing SQL Server error 169 on case-differing column
  spellings), while PostgreSQL folds unquoted identifiers to lowercase and
  preserves exact case on double-quoted identifiers. Debug builds also assert
  that deduplicated sort clauses preserve exact bind-placeholder counts.
- **`Changed` replay expiry reaper recovery across runtimes (refs #1030):**
  reusing a subscription replay ring on a new Tokio runtime after an earlier
  runtime shuts down now detects the finished reaper handle and spawns a fresh
  expiry reaper instead of leaving the stale handle in place.
- **Direct `Inflector` dependency removed from `graphql-orm-macros` (refs #1030):**
  `graphql-orm-macros` no longer depends directly on the unmaintained
  `Inflector` crate; handwritten resolver, input, wrapper, and relation naming
  uses a local pure-Rust implementation matching `async-graphql-derive`
  byte-for-byte.

## 0.290.0: SQLite live rebuild support for inline column CHECK constraints

**No action.** Upgrade `graphql-orm` and `graphql-orm-macros` together. Public
APIs, GraphQL SDL, operation catalogues, and authorization invariants remain
unchanged.

- **SQLite live rebuilds with inline column-level `CHECK` constraints (#1155):**
  `sqlite_unique_rebuild::rewrite_table` now recognizes both unnamed inline
  `CHECK (...)` and named inline `CONSTRAINT <name> CHECK (...)` constraints on
  legacy SQLite column definitions (including multiple inline checks on one
  column and combinations with `NOT NULL`, `DEFAULT`, `UNIQUE`, `COLLATE`,
  `REFERENCES`, and `PRIMARY KEY`). `SetCheckConstraints` migrations strip only
  matched removed inline checks while leaving untouched column clauses intact,
  and `AlterColumn` migrations preserve retained inline `CHECK` constraints on
  altered columns rather than silently dropping them. Unmodeled, mismatched, or
  ambiguous inline constraints and unrelated unmodeled column clauses (such as
  `GENERATED ALWAYS AS (...)` or `COLLATE` on an altered column) continue to
  fail closed with `UnsupportedCapability`.
- **SQLite `CHECK` introspection tokenization (#1155):**
  `parse_sqlite_check_constraints` now tokenizes `CREATE TABLE` DDL with the
  SQLite scanner so constraint names only bind to an immediately preceding
  `CONSTRAINT <name>`, quoted/escaped constraint names are unescaped properly,
  bracket-quoted identifiers and SQL comments inside `CHECK (...)` expressions
  are handled cleanly, and trailing line comments keep their terminating newline.

## 0.289.0: Batched relation ordering, sort parsing, poisoned retention cleanup, and runtime performance

**No action.** Upgrade `graphql-orm` and `graphql-orm-macros` together. Public
APIs, GraphQL SDL, operation catalogues, and authorization invariants remain
unchanged.

- **Batched relation `ORDER BY` deduplication (refs #1030):**
  `load_relation_statement` and `load_relation_statement_by_match` now filter
  caller sort terms through `sort_terms_not_ordered_by` against grouping
  foreign-key columns and earlier sort terms while retaining `sort.values` in
  exact placeholder order, preventing SQL Server error 169 when caller ordering
  overlaps a foreign-key column.
- **Sort and identifier parsing fixes (refs #1030):**
  `query::unquote_identifier` now parses qualified paths and unescapes doubled
  delimiters instead of stripping outer delimiters across dots;
  `query::split_sort_terms` keeps doubled closing delimiters (`]]`, `""`, `` `` ``)
  inside quoted identifiers; `runtime_schema::parse_default_sort` splits on
  top-level commas and respects quoted/parenthesized column tokens (and unwraps
  double-quoted SQLite reserved names); and macro
  `backend_table_name_is_reserved` evaluates backend-specific delimiters and
  escapes instead of trimming arbitrary quote characters.
- **Poisoned `RetentionContext` cleanup (refs #1030):**
  `RetentionContext::commit_and_emit` now explicitly clears the retention context
  and awaits `rollback()` on the poisoned path (and on `clear_context()` failure)
  before returning the original error, instead of returning early and relying on
  `Drop`.
- **Internal runtime performance and dead macro helper cleanup (refs #1030):**
  batched relation loading skips building unselected `count_sql` / `row_sql`;
  `EntityQuery` validates its filter once per query instead of twice; `Database<B>`
  stores shared configuration inside `Arc<DatabaseInner<B>>` so `Database::clone()`
  performs one atomic increment while retaining a fresh `HandleIdentity` and
  copy-on-write mutation semantics; `ChangedReplay<T>` replaces per-entity 1 Hz
  idle polling tasks with an on-demand expiry-deadline reaper; `SELECT` rendering
  borrows entity column slices and skips placeholder scanning on placeholder-free
  sort clauses; hex encoding and MSSQL transaction commits avoid per-byte and
  per-commit heap allocations; and unused generated async helpers
  (`__gom_upsert_with_mutation_context`, append-only `__gom_fetch_by_id_on`, and
  composite `__gom_fetch_created_by_key_on`) are no longer emitted.

## 0.286.0: SQLite migration rebuild fixes and opt-in opaque index replacement

**No action.** Upgrade `graphql-orm` and `graphql-orm-macros` together.

- **Unquoted legacy SQLite `CONSTRAINT` names (#1143):** SQLite live table
  rebuilds now match `CONSTRAINT <name> CHECK (...)`, `FOREIGN KEY (...)`,
  `UNIQUE (...)`, and `PRIMARY KEY (...)` clauses whether `<name>` was unquoted
  in pre-existing `sqlite_master` DDL or double-quoted in synthesized rebuild
  DDL. Exact case sensitivity, special-character quoting, double-quoted
  expression literals, and unmodeled user constraints remain preserved, and
  mismatched or unknown constraints still fail closed.
- **SQLite `SetCompositeUniques` alongside indexes and additive columns (#1144):**
  `CreateIndex`, `DropIndex`, and additive `AddColumn` steps (without
  non-constant defaults or column-level `PRIMARY KEY`/`UNIQUE`) on the same
  SQLite table no longer mark `SetCompositeUniques` as an unsupported mixed
  rebuild. Additive `ALTER TABLE ADD COLUMN` statements run before the
  composite-unique rebuild (and are staged inside a rolled-back savepoint
  during preflight/preparation) and index steps run after the rebuild.
  Incompatible mixed steps on the same table (`AlterColumn`, `DropColumn`,
  `SetCheckConstraints`, foreign-key changes, non-constant-default `AddColumn`,
  `SetAppendOnly`, and search-index changes) continue to fail closed.
- **Opt-in replacement of reviewed opaque catalog indexes (#1145):**
  Adds `OpaqueIndexReplacements` (`new`, `allow`, `allow_all`, `is_empty`,
  `iter`) alongside additive `SchemaManager` planning methods
  (`plan_migration_to_entities_with_replacements`,
  `plan_migration_with_options_and_replacements`,
  `plan_schema_target_with_replacements`, and
  `plan_owned_migration_with_replacements`), leaving `PlanOptions` and existing
  planning methods unchanged. Default planning keeps failing closed on any
  conflicting opaque catalog index. When a conflicting `(table_name, index_name)`
  pair is explicitly allowlisted, planning emits `DropIndex` + `CreateIndex`,
  classified as `MigrationRisk::Destructive` and still requiring
  `ApplyOptions::allow_destructive = true` at apply time.

## 0.285.0: Hoisted repository writes and default runtime GraphQL max depth 20

**No action.** Upgrade `graphql-orm` and `graphql-orm-macros` together.
Except for the default runtime GraphQL depth limit described below, generated
public APIs, GraphQL SDL, operation catalogues, semantic catalogues,
policy/hook ordering, sensitive-field redaction, and SQL statements remain
unchanged.

- **Hoisted remaining repository write state machines:** following up on #1099
  (which already completed the initial single-key write hoisting and dead
  scalar getter cleanup from #1030 items 1–2), generated `upsert`,
  `upsert_many`, `compare_and_swap`, append-only `insert`, composite-key
  repository writes (`insert`, `insert_if_absent`, `update_by_key`,
  `delete_by_key`, `update_where_bounded`, `delete_where_bounded`, `update_if`,
  and `find_by_key_in_mutation_context`), and single-key standalone bounded
  wrappers now delegate to shared generic helpers in doc-hidden
  `graphql_orm::__private::repository_write` guarded by `GeneratedCallToken`
  and closed `RowLockMode` without free-form SQL fragment arguments.
- **Deduplicated internal bulk loops:** runtime bulk-update and bulk-delete
  loops in `repository_write.rs` now share common execution helpers across
  mutation-context and GraphQL authorization callers.
- **Extended `scalar_object` coverage:** entities with `federation_key` and
  `derived_scalar` attributes now use shared scalar-object dispatch (with
  context-aware derived-scalar resolution via doc-hidden
  `graphql_orm::__private::scalar_object`), preserving exact GraphQL SDL and
  policy/database error ordering.
- **Measurement fixture:** `scripts/measure-macro-expansion.py` adds
  `--shape write-modes` covering upsert, compare-and-swap, append-only,
  composite keys, `derived_scalar`, and `federation_key`.
- **Default runtime GraphQL depth:**
  `RuntimeGraphqlLimits::default().max_depth` is raised from `16` to `20`.
  Standard `graphql@17` introspection queries (`getIntrospectionQuery()`, which
  nests `ofType` nine levels deep to reach query depth 17) now succeed under
  default runtime GraphQL limits while queries deeper than `20` remain refused.
- All other default fields on `RuntimeGraphqlLimits` are unchanged, and
  `restricted_by` continues to clamp per-request budgets down to the installed
  limit (`20` by default) while preserving stricter caller-supplied values.
- Hosts that want to keep the previous limit of `16` can pass
  `RuntimeGraphqlLimits { max_depth: 16, ..Default::default() }` to
  `RuntimeGraphqlComposer::new` or call `RuntimeGraphqlComposer::limit_depth(16)`.

## 0.282.0: Search-relation primary-key cache coverage

**No action.** Upgrade ORM and macros together. Behaviour is unchanged.

- The chunk-local primary-key policy cache for batched `search_relation` checks
  is now tested for targets with Uuid, Bool, Bytes and composite primary keys
  on SQLite, PostgreSQL and SQL Server.
- Rows written outside the ORM can share a cache key (for example a non-STRICT
  SQLite `TEXT` key holding both `'a'` and `x'61'`). The batch read merges
  shared entries deny-wins, so without concurrent writes this can only
  over-deny. A row that first appears in a recheck, such as one inserted
  between the two reads, can reuse a colliding allowed row's decision; that
  needs both such a collision and a concurrent write.
- The batch read and the per-key rechecks of one chunk are separate
  statements. Under concurrent writes, a recheck row whose primary key is
  cached keeps the decision made on the version the batch read. The per-key
  checks that preceded batching were not atomic across keys either.

## 0.281.0: Batched search-relation recheck and primary-key policy cache

**No action.** Upgrade ORM and macros together.

- **Denial-only per-key rechecks on batched `search_relation` lookups:**
  batched `search_relation` target field-policy checks now run per-key
  `WHERE key = ?` rechecks only when at least one returned target row in the
  chunk is denied. Allowed chunks whose projected target keys differ
  byte-for-byte from chunk keys (for example under case-insensitive collations
  with mixed-case keys or SQL Server `NCHAR(n)` columns whose values retain
  trailing spaces) stay on the single batched query with identical semantics.
- **Chunk-local target primary-key policy cache:** when a chunk contains a
  denied row and runs per-key rechecks, target rows already evaluated in the
  batch are cached by their non-nullable primary key for the duration of that
  chunk (scoped strictly to the current request and principal, with monotonic
  deny-wins updates) so per-key rechecks avoid redundant field-policy
  evaluations.

## 0.280.0: Sensitive mutation-hook change redaction and hardened internal write helpers

**Action needed** if a `MutationHook` reads raw `#[graphql_orm(sensitive)]`
values from `event.id`, `event.changes`, or `EntityState::as_json()`, or if an
entity uses unsupported `#[serde(rename(...))]` / `#[serde(rename_all(...))]`
forms or `#[serde(flatten)]` on a sensitive field. Upgrade `graphql-orm` and
`graphql-orm-macros` together. Generated public APIs, GraphQL SDL, operation
catalogues, semantic catalogues, and SQL statements remain unchanged.

- Mutation-hook events (`MutationEvent`) dispatched to user hooks now redact
  every field marked `#[graphql_orm(sensitive)]` — both primary-key and non-key
  fields — in `event.changes` (`SqlValue::String("[redacted]")`), `event.id`
  (when any primary-key column is sensitive), and `EntityState::as_json()`
  across every mutation kind (`insert`, `update`, `update_where`, `upsert`,
  `delete`, `delete_where`, `delete_all`, set deletes, and retention purges)
  for both GraphQL-generated and repository-only entities.
- Typed hook state (`event.before::<T>()` and `event.after::<T>()`) continues
  to return the unredacted host struct for GraphQL entities; update hooks that
  previously parsed raw sensitive values from `event.id`, `event.changes`, or
  `as_json()` to read typed rows where host access is intended, or expect
  `"[redacted]"`. Repository-only entities with sensitive fields keep their
  existing redacted JSON-only state.
- Internal consumers such as the SQLite change journal continue to receive the
  real, distinct primary key for both GraphQL and repository-only entities.
- `#[serde(rename(serialize = "..."))]` and
  `#[serde(rename_all(serialize = "..."))]` are recognized when computing
  redacted JSON keys; unsupported serde rename options and `#[serde(flatten)]`
  on sensitive fields are rejected at derive time.
- Doc-hidden helper functions under `graphql_orm::__private` no longer accept
  free-form SQL lock clauses or `WHERE` fragments, require an explicit
  generated-code call marker (`GeneratedCallToken`) with a closed per-backend
  `RowLockMode` enum, and keep auth-bearing bulk write helpers crate-private
  (`pub(crate)`). Compile-time macro-emitted `const __GOM_INSERT_SQL` remains
  on the internal traits because `INSERT` templates embed backend-specific
  column expressions and are never caller-supplied at runtime. Application code
  must continue to call generated entity methods rather than
  `graphql_orm::__private`.

## 0.278.0: Live subscription rechecks and search field policies

**Action needed** for hosts that index hidden or output-restricted fields on
externally owned `SimpleObject` / `schema_only` entities, configure
non-identifier static `search(language = ...)` values, rely on hand-written
`SearchableEntity` / `schema_only` `search_relation` sources with a
`FieldPolicy`, or rely on row-independent `FieldPolicy` implementations serving
large native full-text search result sets without per-hit scans. Upgrade ORM
and macros together.

- **Periodic authority rechecks on runtime live subscriptions:** open runtime
  live subscription streams now evaluate authority on the database's jittered
  `subscription_authority_recheck_interval` even when no matching events arrive
  or traffic only targets non-subscribed keys. Lag endings continue to hold
  until the next independent tick and let lost authority take precedence.
- **Derived `Changed` `where`-filter field rechecks:** periodic authority ticks
  for generated `Changed` subscriptions now recheck field read policies for all
  fields referenced by a `where` filter, matching the initial admission and
  replay-resume checks.
- **Parameterized PostgreSQL search language, compile-time validation, and DDL
  escaping:** static `#[graphql_orm(search(language = "..."))]` values are now
  validated at compile time against the same lowercase ASCII identifier rule
  used by runtime schemas (`a-z`, `0-9`, `_`, max 63 characters). PostgreSQL
  search document upserts and full-text queries bind the configured search
  language as a `regconfig` query parameter instead of interpolating it into
  SQL. PostgreSQL RLS, change-journal, and migration DDL string literals
  (including append-only and retention function/owner statements with dynamic
  dollar-quote tags when needed) delegate to
  `DatabaseBackend::Postgres.render_string_literal` so backslashes are escaped
  consistently, SQLite drop-search-index metadata statements keep SQLite string
  literal syntax, and `search_index_config_json` serializes string fields with
  `serde_json`.
- **Exclude hidden or restricted externally owned object fields from search
  documents:** declaring `#[graphql_orm(searchable(...))]` or
  `#[graphql_orm(search_json(...))]` on a field whose GraphQL output is hidden
  or restricted on an externally owned `SimpleObject` (`#[graphql(complex)]`)
  or `schema_only` entity — including `#[graphql(skip)]`,
  `#[graphql(skip = true)]`, `#[graphql(skip_output)]`,
  `#[graphql(visible = false)]`, `#[graphql(visible = "<fn>")]`,
  `#[graphql(guard = ...)]`, `#[graphql(inaccessible)]`, and
  `#[graphql(flatten)]` (as well as object-level `visible` / `guard`
  restrictions) — now produces a compile error. Plain ORM `GraphQLEntity`
  structs where the ORM emits the GraphQL getter, explicitly un-hidden
  attributes such as `#[graphql(skip = false)]`, and fields gated by
  `#[graphql_orm(read_policy = "...")]` paired with a search policy remain
  accepted. Remove the search attribute or expose the field in GraphQL so only
  readable fields enter search documents.
- **Per-row field policies on local and `search_relation` search hits:**
  generated GraphQL searches evaluate installed `FieldPolicy` callbacks per
  candidate hit for local search sources (`searchable`, `search_json`, and local
  `search_relation` policies) and batch-load matching target rows of
  `search_relation` sources once per relation per candidate batch through the
  observed read path, keeping the batched lookup when every returned target row
  is allowed and maps exactly to a chunk key, re-checking each remaining
  not-yet-denied key in a chunk per key (`WHERE key = ?`) so the database's own
  equality attributes denied or unmatched target rows (matching pre-batching
  per-key behavior without hiding unrelated allowed hits), and omitting denied
  hits from both edges and `totalCount`.
  Repository searches (`Entity::search_db`) also check local search source
  policy keys and batch-check matching `search_relation` target rows per
  candidate batch. Relation-target rows that the caller cannot see under
  database RLS are not returned by the target lookup and therefore are not
  evaluated by per-hit field policies (pre-existing behavior; tracked with
  #905). Hand-written `SearchableEntity` implementations and `schema_only`
  entities that declare `search_relation` sources fail closed with
  `AUTHORIZATION_MISCONFIGURED` when a `FieldPolicy` is installed and any
  copied target field is not declared row-independent. When a field-policy-only
  search scan exceeds its scan budget, GraphQL search returns
  `PAGE_LIMIT_EXCEEDED`; when no `AuthorizedScanConfig` is set, it honours
  `PaginationConfig::max_scanned_rows` (including `None` for unbounded scans).
- **Opt-in single-query native fast path for row-independent field policies:**
  implement `FieldPolicy::is_read_field_row_independent` returning `true` for
  fields whose read decisions depend only on request or authority context and
  never inspect `record`. When every local and `search_relation` search source
  of an entity is declared row-independent, generated GraphQL search avoids
  batched target-table lookups and uses the single-query native connection path
  after the upfront source preflight check.

## 0.276.0: Transactional runtime point reads

**No action.** Upgrade ORM and macros together. Runtime write authorities that
need to check a referenced row can opt in to
[locked point reads](docs/reference/graphql-orm/runtime-queries.md#transactional-locked-point-reads)
on the active mutation transaction. Use `RuntimeRowLockMode::ForShare` when the
decision depends on a parent row's non-key fields.

## 0.275.0: Reduced per-entity macro expansion and shared repository write runtime

**No action.** Upgrade `graphql-orm` and `graphql-orm-macros` together.
Generated public Rust APIs, GraphQL SDL, operation catalogues, semantic
catalogues, and SQL statements remain unchanged.

The generated private per-field `async fn` getters of plain entities (including
those with `spatial`, managed `RecordVersion`, or `NodeId` fields) are no longer
emitted, so host code in the entity's own module that called one must read the
field directly (before: `record.count(ctx).await?`; after:
`record.count.clone()`), which does not run the field read check that the getter
ran.

- Single-key repository writes, `find_by_key`, `search_similar`, and GraphQL
  bulk mutations (`updateMany` / `deleteMany`) now delegate to shared generic
  runtime helpers in `graphql-orm`, and create/update field-write policy checks
  iterate over static per-entity field descriptor tables instead of expanding
  per-field `.await` chains in every method body.
- Generated `InputObject`, `Enum`, and remaining wrapper `SimpleObject` types
  are hand-emitted over shared runtime helpers in `graphql_orm::graphql`, and
  plain entity scalar dispatch uses static field tables covering `spatial`,
  managed `RecordVersion`, and `NodeId` fields without generating unused
  private async getters.
- Entities that do not declare related, derived-scalar, clock-dependent, or
  spatial filters emit no-op stubs for those helper checks rather than
  recursive traversals and boxed async state machines.

## Backup 0.39.0: Reject trailing bytes beyond authenticated object sizes

**No action** for untampered repositories. `graphql-orm-backup` 0.39.0 fixes
opt-in authenticated object-size limits
(`ManifestAuthenticator::with_object_size_limits_for_key`) so verification,
restore (both preflight and sink reads), and compaction pass the object stream
through after the up-front size-hint check instead of ending it at `size_bytes`.
Trailing bytes appended beyond the recorded size (including immediately after a
read chunk boundary) are now rejected with `BackupError::CapacityExceeded`
before hashing or forwarding to a sink, and compacted manifests record true
verified object sizes. The check still applies only when object-size limits are
enabled with `ManifestAuthenticator::with_object_size_limits_for_key`. See
[graphql-orm-backup MIGRATION.md](crates/graphql-orm-backup/MIGRATION.md#0380-to-0390-reject-trailing-bytes-beyond-authenticated-object-sizes).

## Operation catalog 0.21.0: Compact semantic extension encoding

**Action needed** for hosts that decode `graphql-orm.semantic-catalog`
extensions from producers emitting `compact-v1` payloads: upgrade semantic
catalogue readers to `graphql-orm-operation-catalog` 0.21.0+ before enabling
compact emission or publishing catalogues above 1 MiB inline. Older routers
accept an in-budget compact payload as opaque optional extension data, but
older semantic catalogue readers reject the `compact-v1` layout under extension
version 3.

**No action** for inline-only hosts whose catalogues stay within 1 MiB. Small
semantic catalogues continue to serialize in the existing inline v3 JSON
layout, so older readers decode them unchanged. Larger catalogues (above 1 MiB
inline, such as 60–200+ generated entities) automatically emit the deduplicated,
memory-bounded `compact-v1` v3 wire layout in
`GraphqlSemanticCatalog::extension_payload()` and `router_protocol_extension()`,
interning repeated filter grammars, type references, arguments, and strings so
200+ entities stay comfortably below the default 1 MiB router-protocol
extension cap. The encoder and decoder share compact table, aggregate, and
expanded-memory bounds; `router_protocol_extension_with_max_payload_bytes`
falls back to inline v3 when compact bounds cannot be met and the caller's
carrier budget allows inline encoding, and otherwise returns an encoding error.
`from_extension_payload` accepts both layouts and validates the identical
canonical `GraphqlSemanticCatalog` fingerprint.

## 0.274.0: Semantic extension scale coverage

**No action.** Upgrade ORM and macros together. Adds 200-entity generated
semantic extension scale and oversized-payload cap regression tests using
`graphql-orm-operation-catalog` 0.21.0 and `graphql-orm-router-protocol` 0.6.0.

## 0.273.0: Generated write dispatch and transaction-bound policies

Upgrade ORM and macros together.

- **No action** for batched SQL Server temporal relations. SQL Server uses
  database equality to associate relation results for string-shaped keys
  with undeclared SQL types.
- **No action** for existing live request behavior. To use caller task-local
  data in work that continues after cancellation, capture the required
  values when registering the deferred action.
- **Action needed** for graceful shutdown. A cancelled standalone generated
  write whose commit has started finishes on a Tokio task. Call
  `Database::drain_detached_writes()` after the server stops accepting
  requests and before the runtime is dropped, or that work ends at its next
  await point. At most `DatabaseBuilder::detached_write_concurrency` detached
  writes (default 64) run deferred actions at once; raise or lower it for slow
  actions. A detached commit failure is logged at error level under the
  `graphql_orm::post_commit` target and dispatches nothing.
- **Action needed** for post-image row policies that query state written by
  the active transaction. Move those reads to `RowPolicy::can_write_post_image`
  and use its transaction-bound reader. The reader decides every read for the
  write's caller: for a generated GraphQL write, entity, row and field policies
  receive the request context and the write's surface (for example
  `GraphqlMutation`), and field decisions use `FieldPolicy::can_read_field`.
  Repository writes read on the `Repository` surface under the transaction's
  own authority. Other policies keep their existing callbacks. See [written-row authorization](docs/reference/graphql-orm/strict-authorization.md#row-policy-on-generated-writes).

## 0.272.0: Bind authorized scan cursors to the caller and add expiry

**Action needed.** Upgrade `graphql-orm` and `graphql-orm-macros` together.
Outstanding `goms1` scan cursors issued before this upgrade are invalidated and
must be restarted from the first page; clients that pass an older `goms1` cursor
receive `CURSOR_INVALID`. During a rolling deploy, old replicas also refuse
`goms2` cursors issued by new replicas (and new replicas refuse `goms1` cursors
from old replicas), so clients bouncing between versions can see
`CURSOR_INVALID` in both directions until the rollout completes.

`AuthorizedScanConfig` now seals continuations with the `goms2.<key_id>.<sealed>`
XChaCha20-Poly1305 codec:

- **Exact caller, grant, and query binding in AEAD AAD.** Every scan
  continuation authenticates:
  - query surface (`graphql` vs `repository`), entity name, keyset order, filter
    identities, and optional `PolicyClock`;
  - `AuthSubject` (`id`, `user_id`, `tenant_id`, `organization_id`, `actor_id`,
    normalized `roles`, and normalized `scopes`);
  - `DbAuthContext` from GraphQL request context data and/or the explicit
    repository `auth` argument (`subject`, `user_id`, `tenant_id`,
    `organization_id`, `actor_id`, normalized `roles`, normalized `scopes`, and
    `policy_version`);
  - `SystemAccess` from GraphQL request context data and/or
    `Database::system_access()` (`name` and normalized `capabilities`); and
  - any host-authored binding contributed via `ScanCursorBinding` (in GraphQL
    `Request::data`, `EntityQuery::with_scan_cursor_binding`, or
    `Database::with_scan_cursor_binding`) or
    `AuthorizedScanConfig::with_binding_fn`.
  Per-token/request identifiers (`token_id`, `session_id`, `correlation_id`) are
  deliberately excluded so cursors survive token refresh; `claims` /
  `claims_json`, `assurance`, and custom host context types are not inspected
  automatically. A cursor issued under one combination of these bound inputs is
  refused for any other. The binding is not a credential: every page still
  re-evaluates entity, row, and field authorization.
- **Custom host context data and fail-closed GraphQL scans (Action needed for
  custom-auth or anonymous GraphQL scans).** On the GraphQL surface, if neither
  an ORM identity (`AuthSubject`, `DbAuthContext`, or `SystemAccess`) nor a host
  binding (`ScanCursorBinding` or `AuthorizedScanConfig::with_binding_fn`) is
  present, authorized scans fail closed with `AUTHORIZATION_MISCONFIGURED`
  before reading rows (matching `AuthorizedPageConfig`, which refuses empty
  bindings). Hosts that identify GraphQL callers only through custom context
  types (such as `CurrentUser` or `TenantId` under `auth = "none"` or
  `"optional"`), depend on custom claims/assurance, or serve deliberately
  public/anonymous GraphQL scans must supply a server-authored binding via
  `ScanCursorBinding` in `Request::data` or
  `AuthorizedScanConfig::with_binding_fn` (or use
  `EntityQuery::fetch_authorized_page` with an explicit
  `AuthorizedPageBinding`).
- **Cursor expiry and 8 KiB cursor cap (Action needed for wide keyset
  columns).** Continuations expire after `AuthorizedScanConfig::cursor_ttl`
  (default 1 hour, `AUTHORIZED_SCAN_DEFAULT_CURSOR_TTL`, matching
  `AuthorizedPageConfig`). Customize the lifetime (1 ms to 30 days) with
  `AuthorizedScanConfig::with_cursor_ttl`. Keyset positions whose sealed `goms2`
  cursor exceeds the 8 KiB default cap
  (`AUTHORIZED_SCAN_DEFAULT_MAX_CURSOR_BYTES`) now fail at issue with
  `AUTHORIZATION_MISCONFIGURED`; raise the cap (256 B to 64 KiB) with
  `AuthorizedScanConfig::with_max_cursor_bytes` when paging over long text or
  byte keyset columns.
- **Key-ID rotation.** Existing `AuthorizedScanConfig::new(key, batch_size, max_scanned_rows)`
  call sites keep compiling with `AUTHORIZED_SCAN_DEFAULT_KEY_ID` (`"default"`),
  a 1-hour TTL, and an 8 KiB cursor cap. To rotate keys without invalidating
  in-flight cursors, construct `AuthorizedScanConfig::with_keys(keys, batch_size, max_scanned_rows)?`
  with an `AuthorizedPageKeys` ring (adding the new key with `accepting`,
  promoting it to active while retaining the previous key for at least the
  cursor TTL, then removing the old key). Hosts migrating from
  `AuthorizedScanConfig::new` can retain the previous key under
  `AUTHORIZED_SCAN_DEFAULT_KEY_ID`.
- **Uniform refusal shape.** Binding mismatches, expired cursors, removed or
  unknown key identifiers, tampered or truncated tokens, and legacy `goms1`
  cursors all return the same `CURSOR_INVALID` error (`"invalid cursor"`, no
  `reason` extension).

See [Opt-in bounded scans](docs/reference/graphql-orm/pagination-migration.md#opt-in-bounded-scans).

## 0.270.0: Runtime Create without a version default

**No action.** Upgrade ORM and macros together. Runtime Create initializes
`node_identity.version_field` to `1` even without a schema default. The ORM
continues to reject client-supplied versions. Existing schema defaults may
stay in place.

## 0.269.0: Opaque catalog indexes

**Action needed** if a migration depended on automatically dropping or
replacing a live index with opaque metadata, or if an existing SQL Server
covering index shares its name with a plain declared index. Schema diffs omit
automatic drops and replacements for these indexes on retained tables.
PostgreSQL and SQL Server preserve covering index columns separately from
their ordered key columns. PostgreSQL also preserves unmodeled methods,
operator classes, collations, and NULLS ordering. SQLite preserves index
collations other than BINARY. Validation and the schema manager report an index
mismatch when a declared index shares the name and differs from the live
index. Review previous plans that touch these indexes, and use a
backend-specific migration if you intend to remove or replace one.

## 0.269.0: Quoted PostgreSQL identifiers

**No action.** PostgreSQL metadata such as `"records"` now converts to the
portable physical name `records` before runtime IDs are synthesized, including field references in search
metadata.

## 0.268.0: Asymmetric internal relation keys

**No action.** Upgrade ORM and macros together. `internal_key` is a new,
opt-in `#[relation(...)]` option generalizing `server_only_key` (#1018) for
joins where one side stays off public GraphQL projections and client relation
coordinates while the other side—or the target's repository write API and
admitted non-read surfaces—keeps its existing surface. Existing entities,
ordinary disclosure defaults, and hand-written
`GeneratedRelationReadability` implementations require no changes (the new
`INTERNAL_UNREADABLE_COLUMNS` and `INTERNAL_JOIN_COLUMNS` trait constants
default to empty and fail closed). For existing `server_only_key` targets,
non-ASCII or over-63-byte table names are now refused at compile time as
documented, and `nested_create` is refused directly (already refused in
practice via public create-field checks).

To opt in, declare
`internal_key(from = "source_field", to = "target_column", side = "source" | "target" | "both")`
with `emit_fk = false` on the relation. Store internal key members in canonical
form on both sides (on SQL Server, tuple matching follows the column collation
and ignores trailing spaces). Review what each `side` discloses before opting
in: a readable target column returns the source's private value verbatim
(`side = "source"`), retained target filters allow recovering a private source
value character by character through traversal (`side = "both"` / `"source"`),
and a client-writable readable source key gives creators a chosen-value
equality test against the target's unreadable column (`side = "target"`). See
[asymmetric internal relation keys](docs/reference/graphql-orm/entities-and-relations.md#asymmetric-internal-relation-keys).

## 0.265.0: Server-derived scalar filters and keyset ordering

**No action.** Upgrade ORM and macros together. Existing entities and cursors
are unaffected.

Entities that need generated `where` filters (`eq`, `ne`, `inList`, `notIn`),
`orderBy`, counts, and keyset cursors over a read-only server-computed scalar
(such as a lifecycle state derived from timestamp columns and the request clock)
can opt in with `#[graphql_orm(derived_scalar(...))]`.

- Supply one consistent `PolicyClock` per request in GraphQL request data (or
  via `EntityQuery::with_policy_clock` / `AuthorizedPageRequest::with_pinned_clock`
  / `AuthorizedPageRequest::with_exact_clock`) when filtering, ordering,
  traversing relation `where`/`orderBy`, or reading a clock-dependent derived
  scalar. Requests that omit `PolicyClock` fail closed with
  `AUTHORIZATION_MISCONFIGURED`.
- Unsigned keyset (`gomk1`) and scan (`goms1`) cursors bind the clock in the
  cursor fingerprint and refuse continuation under a different clock with
  `CURSOR_INVALID`. With a fresh `PolicyClock::now()` per request, generated
  `*Keyset` and `*Scan` roots over a clock-dependent derived scalar are
  effectively single-page; use `EntityQuery::fetch_authorized_page_with_clock`
  with `AuthorizedPageRequest::with_pinned_clock(PolicyClock::now())` (`gomp2`)
  for multi-page continuation across advancing wall clocks.
- Signed authorized pages (`EntityQuery::fetch_authorized_page_with_clock`) use
  the additive `gomp2` AEAD codec to pin the server clock across pages within
  the cursor TTL (or require an exact match with `AuthorizedPageClock::Exact`),
  refusing incompatible clocks with `CURSOR_INVALID` and
  `reason: "AUTHORIZED_PAGE_CURSOR_CLOCK_INCOMPATIBLE"`. Nested related-row
  filters re-evaluate at the verified pinned clock, and
  `AuthorizedClockPage::pinned_nodes()` (`PinnedClockNode`) scopes GraphQL
  derived scalar getters and child relation fields to that pinned clock.
- Derived scalars are read-only: they are omitted from create/update inputs,
  migrations, backup, and `Changed` subscriptions, refused in bulk-write
  filters, inherit the strictest classification, `NeverExport` export policy,
  and `sensitive` flag of their referenced source columns, and require read
  authority on every referenced source column as well as their own optional
  `read_policy`.
- String derived expressions use binary/code-point collations (`COLLATE BINARY`
  on SQLite, `COLLATE pg_catalog."C"` on PostgreSQL, and
  `Latin1_General_100_BIN2` with trailing-space preservation on SQL Server;
  note that SQL Server orders by UTF-16 code units rather than UTF-8 scalar
  value for supplementary-plane characters above U+FFFF compared against
  U+E000..=U+FFFF). Temporal derived expressions (`DateText`, `DateTime<Utc>`,
  and `OffsetDateTime`) normalize accepted ISO-8601/RFC 3339 shapes (date-only
  `YYYY-MM-DD` as midnight UTC, offset-less timestamps as UTC regardless of
  PostgreSQL session `TimeZone`, `Z`/`UTC`, and `±HH`/`±HHMM`/`±HH:MM` offsets
  within `±14:00`) to microsecond UTC instants on both SQL and Rust, mapping
  unparseable stored text to SQL `NULL` / Rust `UNKNOWN` (`ELSE` branch)
  instead of raising a cast error, and validating `DateText` literals at
  compile time. Stored shapes accepted by the write path outside this grammar —
  leap seconds (`:60`), Unicode minus signs, offsets beyond `±14:00` or with
  non-zero seconds, more than 9 fractional digits, and UTC instants outside
  years `0001`–`9999` — are treated as unknown on every backend. Any non-ASCII
  character anywhere in the stored value, or surrounding whitespace other than
  space, tab, CR, or LF, also makes the derived comparison unknown. Queries
  containing derived-scalar filter or order terms (root list, keyset, relation,
  and aggregate queries) cap total SQL Server statement parameters at 2,000 and
  return `INVALID_INPUT`; non-derived queries are unchanged.

See [Server-derived scalars](docs/reference/graphql-orm/macros-and-attributes.md#server-derived-scalars)
and [context-bound authorized pages](docs/reference/graphql-orm/pagination-migration.md#context-bound-authorized-pages-for-handwritten-resolvers-01620).

## 0.264.0: Standalone GraphQL creates

**No action.** Upgrade ORM and macros together. Standalone generated create
mutations use the shared runtime pipeline through commit. Authorization,
input transformation, hooks, change recording, and notifications run in the
same order.

## Operation catalog 0.20.0: Canonical hashing and type parsing

**No action.** All canonical JSON bytes, RFC 8785 encodings, SHA-256
fingerprints, and public lookup results remain identical for valid inputs.
Both canonical JSON writers and `parse_graphql_type` now run iteratively on
heap stacks without narrowing accepted nesting depth. `parse_graphql_type` now
rejects malformed repeated non-null markers (such as `String!!`), which the
GraphQL type grammar already forbids.

## 0.263.0: Rust 1.99 Clippy compatibility

**No action.** Upgrade ORM and macros together. Read snapshot errors retain
their existing variants and payloads. No schema or data migration is needed.

## 0.262.0: SQL Server runtime schema conversion

**No action.** Upgrade ORM and macros together. SQL Server static metadata
now converts to the runtime schema IR when its physical names are portable.
Previously, validation refused the bracketed names generated for tables and
primary-key references before it could produce a fingerprint. The fix
preserves existing validated runtime fingerprints, static schema and backup
hashes, and persisted runtime schemas. Hosts can keep existing bindings and
durable waits.

In a build with multiple backend features, use the
[explicit backend conversion methods](docs/reference/graphql-orm/runtime-schema-ir.md#static-conversion)
for SQL Server metadata.

## 0.261.0: Public API documentation

**No action.** Upgrade ORM and macros together. This release adds Rust API
documentation and enforces it in the completed modules and the macro library.

## 0.261.0: Integration test harnesses

**No action.** Upgrade ORM and macros together. Repository contributors can
select the tests with `--test migration_apply_contracts` or
`--test mssql_federation_contracts`.
[Testing guide](docs/development/testing.md#orm-integration-test-harnesses)

## 0.261.0: Generated code hygiene

**No action.** Upgrade ORM and macros together. Generated types and resolvers
resolve standard-library names and Serde through qualified paths. Declaration
errors for table and column names, relation targets, ordering names,
projections, and notification paths point to their literals. Generated
resolvers report a missing database registration as `INTERNAL_ERROR`, with
setup details available through the ORM's opt-in internal error logging.

## 0.260.0: SQLite generated root tests

**No action.** Upgrade ORM and macros together. Repository contributors can
run the grouped tests with
`cargo test -p graphql-orm --test sqlite_generated_root_contracts`.
[Testing guide](docs/development/testing.md#orm-integration-test-harnesses)

## 0.259.0: Opt-in SQLite text primary key tightening

**No action.** Upgrade ORM and macros together. To migrate an owned SQLite
rowid table from a single inline `TEXT PRIMARY KEY` to `TEXT NOT NULL PRIMARY KEY`,
plan with `SchemaManager::plan_owned_sqlite_text_primary_key_tightening` and name
the table in your managed set. Apply the plan with `apply_owned_migration` under
`SchemaPolicy::Managed`. The plan can also remove defaults from ordinary
non-null columns on that table and include ordinary indexes and independent
new tables.

Application checks the live DDL and rejects null keys before copying any rows.
The rebuild preserves rowids, original index definitions and incoming foreign
keys, including `ON DELETE CASCADE`, and verifies the result before committing.
Dependent views, temporary schema objects, unsupported table or history
definitions, and other structural changes cause refusal. Replan against the
same target and version at startup. Correct any null IDs before retrying.
For in-memory databases, use `Database::connect_sqlite` or
`Database::connect_sqlite_with_options` so an ORM-owned keeper preserves the
database if migration cancellation discards the leased connection.

The executor checks `PRAGMA main.journal_mode` on the acquired migration
connection before suspending foreign keys or writing and refuses `OFF`.
The host must prevent journal-mode changes on every connection to the same
database from before application starts through commit or rollback and
connection cleanup, including cleanup after cancellation. This fence must
cover other pools, connections sharing the SQLite pager, and custom pool
hooks. Configure replacement connections to enable foreign-key enforcement.

## 0.258.0: Order expression diagnostics

**No action.** Upgrade ORM and macros together. When an `order_expression`
duplicates a GraphQL ordering name or maps to an existing Rust order-input
field, the diagnostic points to its `name` string. Valid expressions keep
their generated schema and ordering behavior.

## 0.257.0: Scalar filters on Changed subscriptions

**No action.** Upgrade ORM and macros together. To expose a `where` argument on
a generated Changed field, add `#[subscription_filterable]` to an eligible
`#[filterable]` field. Existing subscriptions and action filters keep working.
[Subscription filters](docs/reference/graphql-orm/entities-and-relations.md#filtering-changed-subscriptions)

## 0.256.0: Ordinary GraphQL updates

**No action.** Upgrade ORM and macros together. Ordinary generated single-row
GraphQL updates keep the same schema, authorization, hooks, and commit effects.
No data migration is needed.

## Workspace dependency audit exception for RUSTSEC-2026-0620

**No action.** Stable builds already meet the conditions of the dated
`curve25519-dalek` 4.1.3 exception. Downstream builders using nightly must
select the serial backend while the exception is in effect.
[Build guidance](docs/reference/dependency-security-disposition.md#curve25519-dalek-avx-512-exception)

## 0.255.0: Schema diff documentation

**No action.** Upgrade ORM and macros together. The Rustdoc for
`diff_schema_models` and `diff_schema_models_for_backend` explains backend
selection and where schema comparison fits in migration planning.

## 0.254.0: Upsert conflict target diagnostics

**No action.** Upgrade ORM and macros together. Invalid conflict target errors
point to the `upsert` string. Existing declarations generate the same SQL,
GraphQL schema and catalogue fingerprints. No data migration is needed.

## 0.253.0: Mutation lifecycle tests

**No action.** Upgrade ORM and macros together. Repository contributors can
run the grouped SQLite tests with
`cargo test -p graphql-orm --test mutation_lifecycle_contracts`.
[Testing guide](docs/development/testing.md#orm-integration-test-harnesses)

## 0.252.0: Ordinary GraphQL deletes

**No action.** Upgrade ORM and macros together. Ordinary generated single-row
GraphQL deletes retain their schema, authorization, and hook behavior.

## 0.251.0: Generated upsert test ordering

**No action.** Upgrade ORM and macros together. The generated-upsert test uses
the existing post-commit event receipts. No schema or data migration is needed.

## 0.250.0: SQLite closure tests

**No action.** Upgrade ORM and macros together. Repository contributors can
run the grouped tests with `cargo test -p graphql-orm --test sqlite_closure_contracts`.
[Testing guide](docs/development/testing.md#orm-integration-test-harnesses)

## 0.249.0: Workspace lints (operation catalogue 0.19.0)

**No action.** Upgrade ORM and macros together. The lint changes apply to
workspace packages. Existing backend features, generated APIs, and resolver
catalogue fingerprints remain compatible.

## 0.248.0: Backend selection diagnostics

**No action.** Upgrade ORM and macros together. Errors for unknown or disabled
backends point to the explicit backend string in entity declarations and
`schema_roots!`. Existing backend names, aliases and feature selection keep
their current behavior.

## 0.246.0: SQLite Federation subgraph tests

**No action.** Upgrade ORM and macros together. Repository contributors can
run the grouped tests with `cargo test -p graphql-orm --test sqlite_federation_subgraphs`.
[Testing guide](docs/development/testing.md#orm-integration-test-harnesses)

## 0.245.0: Shared transaction keyset pagination

**No action.** Upgrade ORM and macros together. Generated forward and
bidirectional transaction keyset reads use one shared implementation. Existing
cursors remain valid, and no schema or data migration is required.

## 0.244.0: ORM compiler diagnostics

**No action.** Upgrade ORM and macros together. The ORM removes a needless
borrow in authorized pagination and uses `AtomicUsize::try_update` to reserve
runtime mutation response bytes. Rust 1.97.1 remains the supported baseline.

## 0.243.0: Handwritten resolver registrations (operation catalogue 0.18.0)

**No action.** Upgrade ORM and macros together. Hosts that want to export
handwritten relationship fields can opt in with
`graphql_orm_resolver_catalog_with_registrations`. The default export keeps
its existing fingerprint. Review and update a receiver's pin when adding
registrations to an export it uses.
[Registration contract](crates/graphql-orm-operation-catalog/README.md#register-a-handwritten-relationship-field)

## 0.242.0: Shared dispatch for generated entity fields

**No action.** Upgrade ORM and macros together. Ordinary generated entity
objects use shared GraphQL field dispatch with the same generated getters,
field policies, schema and metadata.

## 0.241.0: Opt-in host timestamps with `time`

**No action** for existing entities. The `chrono` feature is implied by
`postgres` and `mssql`, and the existing chrono APIs remain available.
To opt in, enable `graphql-orm/time`, add a direct `time = "0.3"`
dependency, and mark each persisted `OffsetDateTime` or
`Option<OffsetDateTime>` with `#[graphql_orm(time_offset_datetime)]`.
See the [field example](crates/graphql-orm/README.md#host-timestamps-with-time).

Before opting in an existing text column, plan a schema and data migration
to `TIMESTAMPTZ` on PostgreSQL or `DATETIMEOFFSET` on SQL Server. On
PostgreSQL, normalize existing values to valid timestamps with explicit
offsets, then run an explicit conversion:

```sql
ALTER TABLE reservations
    ALTER COLUMN expires_at TYPE TIMESTAMPTZ USING expires_at::timestamptz;
```

If the text column has a default, drop it before the type change and
recreate it with a timestamp expression if needed. Generated PostgreSQL
date comparisons and both `between` bounds cast their parameters to
`TIMESTAMPTZ`. PostgreSQL interprets date-only operands and timestamps
without an explicit offset in the session time zone. For a range with a
session-local bound, PostgreSQL resolves both endpoints before comparing them.
A reversed range with a session-local bound matches no rows.

PostgreSQL returns timestamps in UTC at microsecond precision and
rejects both infinities on read. Simple-query decoding normalizes the session's
rendered offset to UTC using PostgreSQL's ISO date style, the SQLx default.
SQL Server retains the stored offset at 100 ns precision and requires offsets
in whole minutes within ±14 hours.
SQLite stores RFC 3339 text, preserves the offset and uses text ordering,
which can differ from instant ordering. Generated `created_at` and
`updated_at` defaults and automatic `updated_at` assignments use the
backend's timestamp clock for opted-in fields, including on upsert conflicts.

The async-graphql `DateTime` scalar for `time` parses RFC 3339 and emits UTC
with `Z`. Opted-in values must have years in 0001–9999 both as stored or
supplied and after conversion to UTC. For example,
`9999-12-31T23:59:59-01:00` falls outside the supported UTC range.
Generated GraphQL reads return an error for out-of-range values. Review
the UTC wire spelling if you switch a field from chrono.
The SQL Server text-temporal option still controls text binds from
`#[date_field]`, date filters and `SqlValue::temporal_text`. Opted-in Rust
offset timestamp fields bind as typed values, including nulls.

## 0.240.0: Shared create and upsert field policies

**No action.** Upgrade ORM and macros together. The generated GraphQL
upsert and create for an upsert-enabled entity share the field-policy walk.
Policy callbacks still run in field declaration order with the same request,
proposed value, and existing row when the upsert finds one.

## 0.239.0: Plural-name diagnostics

**No action.** Upgrade ORM and macros together. An invalid
`#[graphql_entity(plural = "...")]` value that caused `GraphQLOperations`
to panic while generating bulk mutation result types now produces a
compile error at the string literal.

## 0.237.0 to 0.238.0: Nested closure targets

**No action.** Upgrade ORM and macros together. A read-predicate closure
whose target holds another closure can share the target's SQL when the
target is built from stable column tests, generated filters, relations and
their `and`, `or` and `not` combinations. The closure computes one
three-valued verdict per row. A relation contributes the greatest truth
among its related rows, FALSE when there is none and UNKNOWN when a key
column is NULL.

- **Handwritten SQL.** Nested closures keep the existing TRUE and FALSE
  evaluation sites by default, including fragments inside relations or
  generated relation filters. A host may implement
  `ReadVisibilityFilter::is_stable_for_closure` to enable sharing when
  repeated evaluations for the same row and binds always give the same
  verdict and have no side effects. On PostgreSQL, a standalone closure
  over a native Boolean target retains one evaluation at the anchor and
  one at the recursive step per reached row.
- **Eligibility.** Sharing also requires a target with supported negation,
  without the deny fallback `1 = 0`, whose row columns can be projected.
  Generated calendar-relative date filters keep the original sites because
  they depend on the database clock. On SQL Server, names outside ASCII or
  names that differ only by case prevent sharing. SQL Server tests each
  scalar condition for TRUE and FALSE when it encodes the target verdict.
- **Limits.** `READ_PREDICATE_CLOSURE_MAX_NESTING` (2),
  `READ_PREDICATE_MAX_RENDERED_BYTES` (1 MiB) and
  `READ_PREDICATE_MSSQL_MAX_NESTING` (75) are unchanged: they bound execution
  cost and a server limit, which the smaller SQL does not change. The
  composition budgets are measured on the SQL that is rendered, so a nested
  composition previously refused with `AUTHORIZATION_MISCONFIGURED` for its
  size, its `CASE` nesting or its relation total can now build. A closure
  that built before still builds: it keeps the original rendering when the
  shared one does not fit a limit.

## 0.16.0 to 0.17.0: Resolver catalogue receiver binding

**No action.** Existing resolver exports and fingerprints carry through the
upgrade. Receivers can opt in to `GraphqlResolverCatalogBindingV1` using a
reviewed resolver catalogue fingerprint and the corresponding semantic
catalogue. See the [receiver binding reference](crates/graphql-orm-operation-catalog/README.md#bind-a-resolver-catalogue-at-the-receiver).

## 0.236.0 to 0.237.0: Bound generated write authority

**No action** for supported callers: hosts that use the derives, the
repository API, `Database::transaction` and
`MutationContext::run_mutation_hook`. Upgrade ORM and macros together. The
SDL and catalogues are unchanged (#921).

The hidden write pipeline now reads a generated write's backend,
authentication mode, scope declarations and assurance coordinate from the
entity's generated configuration. The pipeline issues
`GeneratedWriteAuthority` after entity admission for creates and after target
admission for updates, deletes, upserts and bulk writes. The pipeline runs
target admission once per request admission. It binds the authority to one
request and invocation, one operation, one `Database` handle, one transaction and the
rows that were admitted. In an upsert's create branch, both hook events must
carry each conflict-key column once with the exact bind value used in the
locked lookup, including the serialized representation of JSON.

Generated mutations change in a few narrow cases:

- **Assurance coordinate.** A generated write always enforces the assurance
  requirement of its own root field. Before, a generated resolver enforced
  the requirement of the field being resolved, which is the same field
  unless a custom resolver calls a generated mutation resolver method under
  its own root. **Action needed** only for such a custom resolver: the
  caller must now satisfy the generated operation's requirement as well.
- **`Before` hook id of a single-row update.** The event's `id` is the stored
  key of the locked row, as the `After` event's already was. Before, it was
  the request's `id` argument. The two differ only where the database
  matches keys that are spelled differently, for example under a
  case-insensitive collation. **No action** unless a hook compares that id
  with the request's own spelling.
- **Field denial on an inserting upsert.** A denied write to a conflict field
  returns `FORBIDDEN` even if the optional field would otherwise be omitted
  under `ignore_denied_field_write`. The insert uses the key from the locked
  lookup. **No action.**

**Action needed** for host code that calls the hidden, macro-internal
pipeline functions directly, against their documentation. Their signatures
changed, so that code no longer compiles:

- `__admit_generated_write_request` takes an entity type,
  a `GeneratedWriteKind` and the scope template argument values. The request
  it returns is typed by the entity's backend. Authentication mode, scope
  declarations and the assurance coordinate come from that entity.
- `GeneratedWriteEntity::new` is replaced by `GeneratedWriteEntity::of::<T>()`.
- `__admit_entity` and `__admit_entity_bulk` take no entity and no backend,
  and `__admit_entity_on` is removed. A nested child is admitted through its
  parent's admission with `__admit_generated_nested_create_request`.
- `__lock_generated_write_target` and `__read_generated_write_target` are
  replaced by methods of the admission. An upsert's target admission is
  `__lookup_upsert_target`, which runs the locked lookup itself, followed by
  `__admit_upsert_target`.
- `bulk_write_targets` takes the request with its authority instead of the
  GraphQL context.

A hook dispatch whose authority does not match its request, invocation,
operation, entity, `Database`, transaction or row is now refused with an
error. Before, it ran the hook without request authority. These functions
are still not a supported API. Dispatch a hook from host code with
`MutationContext::run_mutation_hook`.
See
[what the pipeline does and does not enforce](docs/reference/graphql-orm/strict-authorization.md#what-the-pipeline-does-and-does-not-enforce).

## 0.235.0 to 0.236.0: ORM integration test harnesses

**No action.** Upgrade ORM and macros together. For workspace test commands
that target a moved test binary, use its new harness and filter by the original
module name. See the [integration test harnesses](docs/development/testing.md#orm-integration-test-harnesses).

## 0.234.0 to 0.235.0: Optional relation loaders

**No action.** Upgrade ORM and macros together. Generated relation
resolvers still use authorized direct queries when a compatible loader
is absent, including in handwritten schemas.

## 0.233.0 to 0.234.0: internal date-time engine

**No action.** Upgrade ORM and macros together. The internal engine uses
`time` 0.3 and preserves existing chrono signatures, canonical UTC strings,
backup row hashes, and database parameter formats.

## 0.232.0 to 0.233.0: Nested closure SQL

**No action.** Upgrade ORM and macros together. A nested read-predicate
closure built from column comparisons and NULL tests can share the inner
walk across the governed and reached rows. The verdict is still TRUE,
FALSE or UNKNOWN. Hand-written or generated filters and relation targets
retain their existing evaluation sites. The byte and weighted-relation
budgets are measured on the smaller shared rendering, so some nested
compositions previously refused with `AUTHORIZATION_MISCONFIGURED` now
build.

## 0.231.0 to 0.232.0: JWT and fixture dependencies

**No action.** Upgrade ORM and macros together. The ORM test suite uses
jsonwebtoken 11, the same major version as the router and agql-auth. The
full-stack macro fixture inherits the runtime and TLS features of its
selected ORM backend. No data migration is needed. See the
[dependency stack review](docs/reference/dependency-security-disposition.md#duplicate-crypto-and-http-stacks-498)
for the remaining upstream dependencies.

## 0.230.0 to 0.231.0: Generated write pipeline

**No action** for supported callers: hosts that use the derives, the
repository API, `Database::transaction` and
`MutationContext::run_mutation_hook`. Generated GraphQL writes call shared
runtime functions for their authorization sequence instead of inlining it
(#724). The checks, their order, the refusals, the SDL and the catalogues are
unchanged. Recompile with matching `graphql-orm` and `graphql-orm-macros`
versions, as for every release.

**Action needed** only for host code that called the hidden
`MutationContext::__run_generated_mutation_hook` directly, against its
documentation. The method is removed, so that code no longer compiles.
Replace the call with `MutationContext::run_mutation_hook(ctx, &event)`,
which runs the hook and the change journal record and attaches no request
authority. If the hook's nested writes relied on the originating request's
authority, authorize them explicitly instead: run them in
`MutationContext::with_system_access` under a named `SystemAccess` that the
policy admits, or move the write into a generated mutation.

Request authority for a hook now requires a `GeneratedWriteAuthority`, which
only the write pipeline's admission issues. The pipeline's entry points are
macro-internal and hidden; they are not a supported replacement. See
[what the pipeline does and does not enforce](docs/reference/graphql-orm/strict-authorization.md#what-the-pipeline-does-and-does-not-enforce).

## 0.229.0 to 0.230.0: Shared generated read execution

**No action.** Upgrade ORM and macros together. Generated list and aggregate
resolvers use shared execution helpers. Their schema, catalogue and
authorization contracts are unchanged.

## 0.228.0 to 0.229.0: Decimal keyset ordering

**No action.** Generated keyset `OrderBy` inputs now include sortable,
readable portable Decimal fields (#920). The SDL diff consists of those
additional input members. The corresponding input shapes and catalogue
fingerprints that include them change. Existing cursor order and filter
bindings carry through the upgrade.
Hand-written `AuthorizedKeysetEntity` implementations whose configured keyset
order contains a non-MONEY Decimal column must encode that value as canonical
Decimal text at the declared scale; the former scaled-integer encoding now
returns `CURSOR_INVALID`. `KeysetOrderByInput::ordered` now accepts sortable
Decimal fields instead of refusing them.
[Decimal keyset ordering](docs/reference/graphql-orm/pagination-migration.md#decimal-keyset-ordering)

## 0.227.0 to 0.228.0: Transient input validation errors

**No action.** Generated schema builders now return a fixed message when
async-graphql rejects a transient argument, its variable default, or another
argument that shares the variable.
[Transient mutation input](docs/reference/graphql-orm/runtime-and-writes.md#transient-mutation-input)

## 0.226.0 to 0.227.0: SQL Server VARCHAR and bulk update validation

**Action needed** for hosts that relied on the 0.215.0 VARCHAR seek on
columns using a legacy `SQL_` collation. Move the column to a Windows
collation after reviewing its comparison rules, or add a persisted computed
Unicode column and index it for the affected comparison.

Upgrade ORM and macros together. The 0.215.0 ASCII VARCHAR conversion could
match different rows under `SQL_` collations, including
`SQL_Latin1_General_CP1_CI_AS`. String filters now bind as NVARCHAR with
either pool setting. In the SQL Server fixture, a `SQL_` index scanned at
31 logical reads with NVARCHAR, compared with a 2-read VARCHAR seek in
0.215.0. The Windows CP1252 and UTF-8 VARCHAR indexes already sought with
NVARCHAR at 2 reads each. A tested VARCHAR rewrite with per-statement
collation and conversion checks used 10 reads on each Windows index.

Opt-in integer narrowing to INT, SMALLINT and TINYINT still uses BIGINT when
a signed comparison operand exceeds the declared width. Generated updates
and upserts, including transactional writes, return `INVALID_INPUT` for
out-of-range unsigned inputs before selecting targets. Updates validate the
input even when no rows match.
See [typed SQL Server parameters](docs/reference/graphql-orm/mssql.md#typed-column-parameters).

## 0.225.0 to 0.226.0: Generated nested create

**No action** unless opting in (#353). Add `nested_create` to the parent
collection relation and declare the child's `nested_create_keys`. For an
opted-in parent, regenerate the SDL and catalogues and update clients using
GraphQL variables to name the new `Create<Entity>WithChildrenInput` type.
The standalone child create keeps its shape. See
[creating a parent with child rows](docs/reference/graphql-orm/runtime-and-writes.md#creating-a-parent-with-child-rows).

## 0.224.0 to 0.225.0: Opaque partial-index predicates

**Action needed.** Review schema validation and migration plans before applying
the upgrade to existing databases. SQLite and PostgreSQL now retain filters
they cannot represent as portable predicates. SQL Server retains the presence
of a filter even when its definition is unavailable. For a same-name live
index whose filter differs from the declaration, a replacement plan contains
a destructive `DropIndex` followed by `CreateIndex`. Confirm who owns the index
and whether the declared index should replace it before applying the plan
with `allow_destructive`.

Re-plan against the live database after upgrading if you prepared the plan
before the upgrade. The owned apply path checks the source hash and refuses an
older plan when the live hash changes because introspection now retains its
filter.

`build_migration_plan` and `render_migration_step` return a refusal statement
that fails on execution when rendering would recreate an opaque predicate the
backend cannot reproduce. Opaque SQLite and PostgreSQL predicates are
inspection metadata. Use explicitly reviewed DDL to recreate one.

SQL Server `INCLUDE` columns are still unrepresented in the schema model.
The follow-up on `next/breaking` will add an included-columns field and mark
the public index structs `#[non_exhaustive]`.

## 0.223.0 to 0.224.0: explicit authority for hooks and workers

**No action.** Upgrade ORM and macros together. Existing policies decide
exactly as before: the new `*_with_authority` methods on `EntityPolicy`,
`RowPolicy` and `FieldPolicy` have defaults that call the existing methods
with the same arguments, and nothing is propagated unless the host opts in.

To let a mutation hook's nested writes be authorized from the GraphQL request
that caused them, set
`DatabaseBuilder::propagate_request_authority_to_hooks(true)` (or
`Database::with_request_authority_propagated_to_hooks(true)`) on the handle
the schema serves. Then:

- `ScopeEntityPolicy` applies its scope requirement to the originating
  subject for the hook's nested operations.
- A host `EntityPolicy` or `RowPolicy` reads `PolicyAuthority::hook_request()`
  in a `*_with_authority` method and decides. Repository field decisions do
  not receive the request. A policy that wraps another forwards
  the authority to the inner policy's `*_with_authority` method.
- Under `AgqlCurrentAuthorityPolicy`, also implement
  `AgqlBindingAuthorizer::authorize_hook_operation`; its default denies.

Do not call `MutationContext::__run_generated_mutation_hook` from host code.
It is macro-internal: it attaches the caller's request authority after only
an entity write-policy check, without the generated resolver's scope,
assurance or target admission. Host code that dispatches hooks itself uses
`run_mutation_hook`, which attaches none.
ORM/macros 0.228.0 remove that entry and issue the authority from the
runtime's own admission: see
[generated write pipeline](#02300-to-02310-generated-write-pipeline).

See [repository / system access](docs/reference/graphql-orm/strict-authorization.md#repository-system-access).

## 0.222.0 to 0.223.0: SQL Server exact string filter seeks

Upgrade ORM and macros together. With `exact_string_filters` enabled, SQL
Server can seek on declared BIN2 Unicode key columns for `eq` and nonempty
`in_list` filters (#867). The SQL text changes for every opted-in exact
comparison, including on non-BIN2 columns and for `ne` and `not_in`. This
also applies to the AI crate's opted-in entities. Review SQL Server plan
guides and Query Store forced plans for these queries because they match on
statement text. The generated SQL always converts the column to Unicode
for the exactness check, including the byte-length check on non-seek paths.

**Action needed** if a live column has drifted. Compare the live column
types with the ORM declarations for opted-in entities and review affected
read policies. On a live `VARCHAR` column declared as `NVARCHAR`, the old
length check compared bytes across encodings. It rejected true matches when
the byte counts differed, including every nonempty single-byte exact match.
It could also admit a space-padded value whose byte count happened to
match, such as stored `'bob   '` for operand `'bob'`. Exact comparisons now
accept the true match and reject the padded value. A read policy that
matches an owner exactly can now return rows to the true owner that it
previously denied. The upgrade itself requires no schema or data migration.

## 0.221.0 to 0.222.0: principal-bound upserts

**No action.** Upgrade ORM and macros together. `upsert_bound_key`,
`transient_input` and `upsert_acknowledge` are new, opt-in entity options.
Entities that declare none of them generate the same schema, SQL, hooks and
operation fingerprints as before. An entity that declares one changes its own
upsert's arguments and its operation `schema_signature`, so rebind a pinned
fingerprint for that entity. An upsert result can have `success: true` with
`action: null` only on an entity that declares `upsert_acknowledge`.
See [principal-bound upserts](docs/reference/graphql-orm/runtime-and-writes.md#principal-bound-upserts).

## 0.220.0 to 0.221.0: generated Changed replay

**No action.** Upgrade ORM and macros together. No data migration is needed.
To adopt replay, set `changed_started = true, changed_replay = true` on the
entity. Update clients to save `Cursor`, resume with `After` and resubscribe
without a cursor before refetching on `SUBSCRIPTION_REPLAY_RESET`. Operation
catalogue 0.16.0 describes the replay window in exported client metadata.

A resume waits for the authority tick within the advertised 120-second
window. Base intervals of 120 seconds or more make every resume age out.
The reset bit is visible at tick granularity. Parallel probes with reusable
cursors can estimate when total writes after a checkpoint cross the 128-event
bound, including hidden and other-tenant writes. An oversized delete preimage
or a value whose storage cannot be measured clears the ring.
[Changed replay reference](docs/reference/graphql-orm/macros-and-attributes.md#bounded-replay)

## 0.219.0 to 0.220.0: Canonical PostgreSQL journal keys

**No action.** The default uses the legacy journal recorder and full backup
key format. The opt-in is PostgreSQL-only and requires the
ORM `change-journal` feature.

1. Upgrade all recorder installers, writers and backup workers to compatible
   versions, including backup 0.31.0 if you use `OrmBackupAdapter`. Stop
   writes, deployments and backup jobs for the cutover. Complete and retain
   any legacy backups you need before changing the recorder.
2. With the usual journal search path, as the schema owner, install the
   recorder for all journaled entities using the schema target or
   `Database::ensure_change_journal_recorder`. Call
   `Database::enable_canonical_change_journal_keys().await?`. This reserves
   a sequence boundary for the resolved journal. A retry returns the same
   boundary. Legacy rows remain stored, and the old cursors are refused.
3. Enable the backup crate's `canonical-journal-keys` feature, construct
   `OrmBackupAdapter` with `with_canonical_change_journal_keys()`, and take a
   new full backup before resuming writes. Record the returned
   boundary as its initial journal checkpoint. If any canonical writes
   occurred before this full backup, capture a fresh checkpoint under
   quiescence at the full snapshot instead. Use the ORM adapter's
   `schema_snapshot` for the chain's schema identity. Delegate every host
   `schema_snapshot` call live to the ORM adapter so the after-export recheck
   sees key storage changes. To implement `export_incremental`, hold one read
   fence or stop writers and schema changes across the journal read and row
   export. While writes are stopped, call `Database::export_changes` with
   `ChangeWindow { after_sequence: Some(<parent checkpoint>), until: i64::MAX }`
   (`until` is a Unix timestamp in seconds), then index `OrmBackupAdapter::export_full` by
   `(table_name, primary_key)`. Keep the last action per exact key in
   sequence order. Pass delete keys through as tombstones. For a final create
   or update, use the matching exported row and fail if it is missing.
   Include object metadata from that same export and advance the checkpoint
   only after the incremental is committed.
4. Enable canonical mode on a canonical restore target before applying the
   backup. Keep a legacy-configured target available for retained legacy
   snapshots. After a restore, start a new incremental chain from a full
   snapshot and a current checkpoint.

Canonical keys support PostgreSQL's built-in `boolean`, `smallint`,
`integer`, `bigint`, `real`, `double precision`, `numeric`, `uuid`,
`timestamp`, `timestamptz`, `date`, `text`, `varchar`, `bytea`, and
`jsonb`. Other types, including `char(n)`, `citext`, `time`, `inet` and
domains, are refused at cutover or when installing a recorder in canonical
mode. Full export also checks single-key tables without recorders and still
requires portable column values. Composite-key tables are full-only. A
spelling change under a nondeterministic collation records an old-key delete
and a new-key create.

The backup schema identity includes live key types and type modifiers for
the adapter's single-key backup entities. Tables outside the backup do not
affect restore compatibility. The underlying error for a key storage
mismatch names the affected table and column.
Pause backup jobs during key DDL and take a new full backup and checkpoint
after every key storage type change, including a change later reverted. The
cutover is one-way because rounded legacy keys can lose the original value.
Build every compaction tool that handles canonical chains with the backup
crate's `canonical-journal-keys` feature for exact float decoding.

## 0.218.0 to 0.219.0: Indirect query assurance

**Action needed.** If you require assurance on a runtime collection query or
a generated entity query, handle `STEP_UP_REQUIRED` on indirect reads of the
same data. Runtime node lookups and relation layers, including mutation payload
relations, now check the target collection's query requirements before database
access. Generated Federation `_entities` checks every enabled query root for the
entity, in addition to its existing single-read and `_entities` checks.
Complete step-up before retrying a refused request. Hosts without query assurance
can upgrade without changing their queries or policies.

## 0.217.0 to 0.218.0: server-only relation join keys

**No action.** Upgrade ORM and macros together. `server_only_key` is a new,
opt-in relation option; existing relations, their checks and their SQL are
unchanged. Hand-written `GeneratedRelationReadability` implementations keep
compiling: the new `SERVER_ONLY_COLUMNS` constant defaults to empty, so they
cannot be a server-only target until they list the column. Store server-only
key members in canonical form on both sides (for example lower-case UUID text
on SQLite): a target stored in another spelling matches no row.
See [server-only partition keys](docs/reference/graphql-orm/entities-and-relations.md#server-only-partition-keys).

## 0.216.0 to 0.217.0: Relation target assurance

**Action needed.** A requirement on *any* generated query root of an entity
(list, get-by-id, keyset, scan, search or aggregate) now gates every generated
relation into that entity. If you require assurance on any generated query
root, clients traversing relations into that root's entity must satisfy the
same policy. Handle `STEP_UP_REQUIRED` on relation fields, mutation result
selections, and queries using related-row filters, relation-count ordering,
or related search sources. Related reads can be issued again after step-up.
If a relation field in a mutation result needs step-up, refresh it with a
separate query since the mutation may already have committed. Upgrade ORM
and macros together.

Runtime `node`, runtime child layers and generated `_entities` are covered from
0.219.0; see [Indirect query assurance](#02180-to-02190-indirect-query-assurance).

## Operation catalogue 0.15.0

**No action.** Generated relationships with a declared field policy export
`subgraph_only` in the resolver catalogue. The resolver catalogue fingerprint
changes for exports that previously referenced a target root for such a
relationship. Consumers of older exports should defer authorization to the
subgraph when `has_field_policy` is true. Rebind any pinned
resolver-catalogue fingerprint.

## 0.215.0 to 0.216.0: PostgreSQL RLS search

**No action.** Upgrade ORM and macros together. Native search on generated
PostgreSQL `#[graphql_rls]` entities with an unqualified, column-based
default sort can use a document primary-key probe or a bulk join. Both RLS
policies still apply. The change only affects ORM-generated queries, so hosts
need no database migration, index rebuild, or policy update. PostgreSQL
evaluates `@@` after the document policy, which prevents GIN from serving
the search. With 200,000 documents the median selective page at 10%
visibility went from 318 to 87 ms and its count from 276 to 79 ms. At full
visibility the common page went from 370 to 353 ms and its count from 252
to 238 ms. The full-visibility selective query still scanned documents and
its page went from 233 to 256 ms. Broad partial visibility can also be
slower. At 50% and 90% visibility the common page went from 280 to 418 ms
and from 422 to 628 ms, respectively. The 90%-visible common count went
from 300 to 546 ms. See the
[measured plans and costs](docs/reference/graphql-orm/postgres.md#search-performance).

## 0.214.0 to 0.215.0: SQL Server parameter types and column identifiers

**No action.** Upgrade ORM and macros together. SQL Server keeps the
existing Unicode string and BIGINT binds by default. To use each declared
type, add the matching `mssql_type` field attribute and enable
`MssqlPoolOptions::typed_parameters(true)` for the corresponding database.
The attribute overrides generated DDL independently of the pool setting.
Printable ASCII VARCHAR operands in ordinary comparison filters can use the
declared type. Authorization predicates, patterns, and non-ASCII text retain
Unicode binding. Generated unsigned operands outside their SQL Server range
return `INVALID_INPUT`. SQL Server ALTER COLUMN planning parses the column
identifier for its collation lookup.
See [SQL Server parameter types](docs/reference/graphql-orm/macros-and-attributes.md#sql-server-parameter-types).

## 0.213.0 to 0.214.0: agql-auth v0.27.0

**Action needed** for hosts with direct `agql-auth` dependencies. Upgrade
ORM/macros together and choose the same Auth Git tag in the same upgrade:

```toml
agql-auth = { git = "https://github.com/Dastari/agql-auth.git", tag = "v0.27.0", version = "0.27.0" }
```

Refresh the host lockfile and run `cargo tree -i agql-auth` with the host's
deployment features enabled. Cargo reports an ambiguous package specification
if multiple sources resolve in that graph. The tag resolves to
`71a3acee5942bd5b6aac57dcaccbb6391b383880`.
Cargo considers a different tag or a `rev` selector a different source, even
at the same commit. This matters when passing `AuthPrincipal` to
`auth_bundle_from_principal` or using the AI and router Auth integration types.

Auth 0.27 requires `typ = "access"` and `purpose = "access_token"` by default,
rejects legacy array scope claims by default, and requires the `Bearer` scheme
for Authorization values. Access tokens from the default 0.26 issuer already
carry both access markers. Hierarchical scope wildcards match whole segments.
Rewrite raw-prefix grants such as `records*` as `records.*` when they should
grant the whole subtree. API-token services reject a mismatched audience or
configured resource. An audience-bound token requires a declared audience.
Without a configured resource, the host still enforces the token's resource
binding.

**Action needed** for hosts using `with_exact_only_scope_patterns` or
equivalent configuration. In-segment wildcards now match literally. Rewrite
raw-prefix patterns such as `records*` as whole-segment patterns such as
`records.*` to protect the subtree.

**Action needed** for hosts building Auth guards. Every Auth user and
principal guard now fails closed for delegated tokens or tokens carrying an
`actor` claim unless the guard calls `.allow_delegated()`. Opt in on each
guard that is intended to accept these tokens. The Auth `RequireAll*` guards
and `has_all_scopes` helpers also fail closed on empty lists. Supply a
non-empty list where scopes or roles are required.

Hosts using Auth's rotating JWKS cache should explicitly set
`stale_policy: StaleKeyPolicy::Reject` to preserve fail-closed refresh behavior.
The new default, `UseStale`, permits cached keys after a failed refresh until
the cache TTL plus the one-hour default `max_stale` window. A host requiring
token confirmation must use a validator entry point that passes the verified
confirmation material.

Auth issuers must update their stores and rollout procedures. Auth 0.27 adds
user-wide refresh-session revocation and a default 90-day absolute lifetime for
new session families. Existing records without a family deadline end at their
recorded expiry. Completing a password reset revokes the user's refresh
sessions. Session-bound delegation requires a current enabled parent. Rehydrated
delegations retain their bindings, are capped at the earlier of parent and
delegated expiry, and intersect current grants with the original delegation's
grant ceiling. Pre-0.27 persisted delegation references lack the ceiling and
must be replaced through fresh authorization. Host token-status and current
authority checks still apply to accepted requests.

The ORM has no schema or data migration for this pin. For Auth-owned stores,
validators and login flows, follow the
[Auth 0.27 migration guide](https://github.com/Dastari/agql-auth/blob/v0.27.0/MIGRATION.md#0260-to-0270-security-hardening).

## 0.212.0 to 0.213.0: Test harness coordination

**No action.** Upgrade the ORM and macros together. This release fixes
parallel test execution in the workspace (#887, #888).

## 0.211.0 to 0.212.0: scoped SQLite column drop

**No action.** Upgrade ORM and macros together. An owned SQLite plan whose
only change is to drop a column now renders SQLite's native `DROP COLUMN`.
The plan is destructive and still requires `ApplyOptions::allow_destructive`.
Planning and application check the live foreign-key catalog and test SQLite's
native alterations against an empty copy of the schema. Planning reports
detected dependencies as `InvalidPhysicalContract`. A trial rename identifies
retained references that SQLite could silently rebind or ignore, including
`UPDATE OF` trigger events. The live drop proceeds only when the checks
verify that it preserves the retained physical schema.
This narrows the [0.111.0 column-removal restrictions](#01110-sqlite-columncheckfk-rebuild-preservation)
for the single-drop shape. Plans containing a drop and additional steps still
rebuild or refuse. Run SQLite migrations with no TEMP objects on other
connections, or use a dedicated migration connection with other connections closed.
Refs #882.

## 0.210.0 to 0.211.0: Described root result metadata

**No action.** Described roots returning an entity registered in
`schema_roots!` use the same schema-bound semantic metadata as the
generated roots (#883). Operation catalogue 0.14.0 uses local Rust type
identity to detect conflicting declarations. Existing valid SDL and
fingerprints retain their values.

## 0.209.0 to 0.210.0: required ExpectedVersion and conditional update assurance (operation catalogue 0.13.0)

**No action.** Both features are opt-in, and no data migration is needed.
Entities that declare neither option generate byte-identical SDL, operation
and semantic catalogues and fingerprints. Upgrade ORM and macros together.

To opt in, restrict the entity's roots with `mutation_shapes` so it generates
neither `update_many` nor `upsert`. Then add
`update_expected_version = "required"`, `update_assurance(select, levels)` or
both. The update's `ExpectedVersion` becomes `Int!`, so clients that omit it
must send it. A declared selection changes the update's operation and
router-export fingerprints. Regenerate exported SDL and catalogues, and
re-approve any bindings to that operation. Install `AssuranceEnforcement`
before you enable `update_assurance`: without it, every update of the entity
is refused with `AUTHORIZATION_MISCONFIGURED`.

The derive also refuses either option on an entity with a relation declaring
`on_delete = "set_null"`. Use `restrict` or `cascade` instead. The runtime IR
conversion (`RuntimeSchema::from_static_entities*`) refuses the entity.

Some schema configuration bypasses the checks, and the derive cannot see it,
so avoid it:

- Do not declare database-only foreign keys that set the table's keys to null.
- Do not map a guarded table through another entity or a separate migration
  plan. It could install its own `SET NULL` key or expose its own update.
- Do not use runtime IR over a guarded table that you write by hand or
  deserialize. It bypasses these protections.

The caller can observe the level a selector chooses, because the update either
succeeds or is refused for step-up. Write selectors that branch only on the
patch and on fields the writing principal may read. A selector error or panic
reaches the client only as `INTERNAL_ERROR`. No ORM write runs before the
selector. Host SQL in a filter or policy predicate runs inside the same
transaction, and any write it makes rolls back on refusal.
See [required `ExpectedVersion`](docs/reference/graphql-orm/macros-and-attributes.md#required-expectedversion)
and [conditional update assurance](docs/reference/graphql-orm/macros-and-attributes.md#conditional-update-assurance).

## 0.208.0 to 0.209.0: external migration preflight

**No action.** Upgrade ORM and macros together. Hosts applying DDL externally
can call `database.schema().preflight_unique_indexes(&plan).await?` before any
migration statements. Use a connection that can read all affected rows and
quiesce concurrent writes and schema changes through application. Repeated
keys return `UniqueIndexDuplicates`. No data migration is needed for this API.

## 0.207.0 to 0.208.0: bounded set-based deletes

**No action.** Upgrade ORM and macros together. Opt in per entity to call
`MutationContext::delete_keys_set_bounded` or `delete_where_set_bounded`
inside a `StateMachine` transaction. Existing delete APIs keep their
behavior. Review the
[set-delete contract](docs/reference/graphql-orm/runtime-and-writes.md#bounded-set-based-deletes)
before implementing `SetDeleteEntity`.

## 0.206.0 to 0.207.0: SQLite closure rendering and nested closure read predicates

**No action.** SQLite renders every closure read predicate, single-level and
nested, in the original form, byte for byte as before 0.200.0 (#876). Hosts
on 0.200.0 through 0.206.0 were exposed only if a SQLite closure walks a
pointer column whose collation treats values as equal that the key column
distinguishes, for example a `NOCASE` or `RTRIM` pointer joined to a `BINARY`
key. There, pointers such as `'a'` and `'A'`, or `'a'` and `'a '`, reached at
the same depth were followed only once. An `Any` closure could then deny a
row that the original rendering admits. A randomized search found no case
that admitted extra rows, but over-admission is not proven impossible: SQLite
does not guarantee which of several equal pointers it keeps.

On PostgreSQL and SQL Server, a root closure whose target is itself a closure
over built-in column tests and NULL checks can reuse the inner walk's
three-valued result, with fewer SQL fragments and bind parameters. PostgreSQL
and SQL Server single-level closures keep their 0.200.0 rendering. The policy
admits the same rows as the original rendering on SQLite, PostgreSQL, and SQL
Server, including text pointers and targets with declared collations and
binds whose type differs from the column's. Where PostgreSQL or SQL Server
cannot compare a pointer and key with different collations, both renderings
fail the statement. Composition limits still apply. Applications that
snapshot generated policy SQL may need to refresh those snapshots. Refs #785.

## 0.205.0 to 0.206.0: backend-typed backup runtime

**No action.** Upgrade ORM and macros together. SQLite and PostgreSQL
`Database<B>` handles expose full backup and restore even when Cargo enables
multiple ORM backends. Incremental backup still requires a single ORM backend
with `change-journal`: in a multi-backend build `ensure_change_journal_table`,
`ensure_change_journal_recorder` and `export_changes*` exist but always return
an error. Use backup 0.30.0 from the same reviewed workspace
revision to select a typed adapter with `orm-sqlite` or `orm-postgres`.

## 0.204.0 to 0.205.0: generated Changed subscriptions

**No action.** Upgrade ORM and macros together. Generated Changed
subscriptions use shared stream code. SDL, operation catalogues,
fingerprints, and the subscription authorization and delivery rules stay
the same.

## 0.203.0 to 0.204.0: externally managed backup and restore

**No action.** The default backup and restore behavior stays the same. No
data migration is needed. For a database whose backup and restore are owned
by another product, opt in with
`DatabaseBuilder::externally_managed_backup_restore(true)` on every handle.
Backup, restore, and explicit restore-fencing operations return
`BACKUP_RESTORE_EXTERNALLY_MANAGED`. Use the same reviewed workspace revision
for ORM and backup 0.29.0 if you use its ORM adapter.
See [backup ownership](docs/reference/graphql-orm/backup-runtime.md#externally-managed-backup-and-restore).

## 0.202.0 to 0.203.0: durable AI SQL Server prerequisites

**Action needed** for SQL Server hosts with `append_only = true` entities.
Regenerated plans now install an `AFTER UPDATE, DELETE` trigger that rejects
both operations. Before applying a plan, review cleanup jobs and foreign-key
cascades that delete rows from these tables. Change or disable those paths
and rehearse the migration on a copy. There is no trigger opt-out while an
entity remains append-only. Remove `append_only = true` only if the entity
should no longer have the append-only contract.

**Action needed** for SQL Server hosts whose declarations can resolve to the
same physical table. Regenerate the plan and resolve any identifier conflict
before applying it. Use one declaration for each physical table, including
when an unqualified name and a `dbo`-qualified name refer to the same object.

**No action** for SQLite or PostgreSQL ORM consumers. Update ORM and macros
together. No physical schema or data migration is required on these backends.

## 0.201.0 to 0.202.0: test and repository hygiene

**No action.** Upgrade ORM and macros together. Source checkouts can use the
[grouped test selectors](docs/development/testing.md) to run individual tests.

## 0.200.0 to 0.201.0: duplicate entity identities (operation catalogue 0.12.0)

**No action.** Upgrade ORM and macros together. The generated resolver
catalogue and `try_schema_builder*` report duplicate entity identities as
errors. Use unique `stable_type_id` values or distinct default Rust type paths
if you receive this error. Call `GraphqlOperationCatalog::try_compose` for
fallible composition of descriptor groups. Existing SDL, catalogue exports
and fingerprints are unchanged.

## 0.199.0 to 0.200.0: closure read predicates

**No action** for policy definitions or stored data. Only standalone closure
policies can render fewer SQL placeholders. Update assertions that compare
their exact SQL or bind count. Composed closures keep their existing SQL
and composition limits.
See [closure read predicates](docs/reference/graphql-orm/pagination-migration.md#read-predicate-transitive-closures).

## 0.198.0 to 0.199.0: generated mutation and subscription roots

**No action.** Default schemas retain their `MutationRoot` and
`SubscriptionRoot` Rust tuple structs, schema builder types, and SDL.

**No action for missing database handling.** Hand-built schemas missing the
database now receive field errors from generated mutations, entity getters,
and relation resolvers.

When you opt out with `mutations = false` or `subscriptions = false`, use
`schema_builder(database)` to omit a root whose last field is disabled.
For a manually assembled schema, pass async-graphql's `EmptyMutation` or
`EmptySubscription` for that root. Update clients and regenerate exported
schema and catalogues for the removed fields.
Repository inputs and repository and transaction writes still compile.
See [omitting generated roots](docs/reference/graphql-orm/macros-and-attributes.md#omitting-generated-roots).

## 0.197.0 to 0.198.0: restore page size checks

**No action.** Upgrade ORM and macros together. The AI restore collector
uses a size check before loading repository pages on SQLite and PostgreSQL.
When row policy or predicates require Rust evaluation, the opt-in guard
checks the whole candidate range through the scan ceiling or exhaustion
before loading rows. Spatial fields are measured in their normal projected
form. No data migration is needed.

## 0.196.0 to 0.197.0: database binding and decoding

**No action.** SQL Server selects compatible scalar conversions by wire type
and preserves the driver error when a read fails. Out-of-range column indexes
return an error. Boolean reads support `BIT`, `INT`, and `SMALLINT`. For
integer columns, zero is false, any nonzero value is true, and an optional
boolean reads SQL NULL as `None`.

**No action.** For handwritten binds, use `SqlValue::UuidNull` and
`SqlValue::BytesNull` for UUID and binary columns. `SqlValue::Null` binds
as text. Legacy text-backed array fields still decode incompatible JSON
as an empty list. Use explicit JSON storage for fallible decoding.

**No action.** Runtime search accepts collection columns named
`__gom_search_key` or `__gom_search_score`. Existing search cursors and
indexes remain compatible.

## 0.195.0 to 0.196.0: computed-field invalidations

**No action.** Upgrade ORM and macros together. To opt in, declare a topic and
its disclosure policy, register a subscription resolver and enqueue invalidations
from the trusted writer's transaction. Existing schema surfaces and Changed
streams require no configuration changes. [Subscription reference](docs/reference/graphql-orm/entities-and-relations.md#computed-field-invalidations)

## 0.194.0 to 0.195.0: integration test consolidation

**No action** for application hosts. For individual integration tests in source
checkouts, use the [grouped test selectors](docs/development/testing.md).

## 0.193.0 to 0.194.0: resolver catalogue (operation catalogue 0.11.0)

Upgrade ORM and macros together, with operation catalogue 0.11.0.

**No action.** `schema_roots!` emits one more function,
`graphql_orm_resolver_catalog()`, which returns
`Result<&GraphqlResolverCatalog, &GraphqlSemanticError>`, and the operation catalogue crate adds
`GraphqlResolverCatalog`, `rfc8785_canonical_json` and `rfc8785_json_hash`.
The SDL, the operation and semantic catalogues, the client metadata, the
router export and every existing fingerprint and receiver binding are
unchanged, so nothing stored needs to be regenerated. A module that already
defines an item named `graphql_orm_resolver_catalog` beside `schema_roots!`
must rename it.

## 0.192.0 to 0.193.0: handwritten fields on generated objects

**No action.** Upgrade ORM and macros together. Nothing changes for an entity
that does not declare `#[graphql_orm(object_fields)]`: its SDL, catalogues and
fingerprints are byte-identical. `Entity` gains the provided method
`computed_object_fields()`, which handwritten `Entity` implementations inherit.

To move an entity off the `SimpleObject` + `#[graphql(complex)]` +
`graphql_policy_object` workaround for a computed field, restore the plain
`GraphQLEntity` derive, add `#[graphql_orm(object_fields)]`, and replace
`#[ComplexObject]` (or `#[graphql_complex_object]`) on the impl with
`#[graphql_orm::graphql_object_fields]`. Each handwritten resolver must then
return `async_graphql::Result<T>`. Compare the SDL afterwards: descriptions
come from `#[graphql_orm(description = "…")]` and doc comments again, and
handwritten fields are named by the entity's naming rule unless
`#[graphql(name = "…")]` names them.

Authorization differs from `graphql_policy_object` in one respect. A
handwritten field asks what a generated column field asks: the field read
decision for its row, with its declared `read_policy` key or none. It does not
ask the entity or row decision again. Generated queries, relations, mutations,
entity resolution and subscriptions authorize the row before the object
exists. A host resolver that constructs or loads an entity object itself must
authorize that object itself, as it must for the generated column fields. A
refused field declared `Option<T>` is an explicit `null` with a path-specific
error. `subscribe` is accepted only on scalar or enum outputs, or an `Option`
or list of those.

Declaring `object_fields` adds the
handwritten fields to the entity's semantic catalogue entry, so that entity's
catalogue fingerprint changes once. See
[handwritten fields on a generated object](docs/reference/graphql-orm/macros-and-attributes.md#handwritten-fields-on-a-generated-object).

## 0.191.0 to 0.192.0: propagated parent actions

**No action.** Relations continue to use the source mutation's action by
default. To report child creates and deletes as `UPDATED` on a surviving
parent, set `propagate_change_action = "updated"` on the relation alongside
`propagate_change = "up"` and use `UPDATED` in the parent's subscription filter.

## 0.190.0 to 0.191.0: read snapshot transactions

**No action.** The snapshot runner is opt-in and uses the existing generated
read helpers. Before opting in, configure WAL and normal locking for the
SQLite primary database and every file-backed attachment, or enable
`ALLOW_SNAPSHOT_ISOLATION ON` on SQL Server.
See [snapshot transactions](crates/graphql-orm/README.md#read-snapshot-transactions).

## 0.189.0 to 0.190.0: generated query resolvers

Upgrade ORM and macros together.

- **Action needed** if a keyset order has an incomplete null-order clause
  (such as `x desc nulls`) or trailing tokens. Use
  `field asc|desc [nulls first|last]` for each comma-separated entry, ending
  with the complete primary key. The derive now rejects those declarations.
- **No action** for valid declarations. Generated queries, Changed
  subscriptions and the NodeId object field return a GraphQL field error
  when required schema data is missing. Hand-built schemas still register
  the matching `Database` and any generated Federation loaders they use.

## 0.188.0 to 0.189.0: root search filter binding

**No action** — generated root search qualifies client filter columns with the
entity table (#799). Search filters, search input, and stored documents require
no migration. If you snapshot generated search SQL, update the table-qualified
filter and projection references.

## 0.187.0 to 0.188.0: read-predicate columns bound to their row

Upgrade ORM and macros together. Read predicates now bind every column to
the row it describes (#796):

- at the root of a statement, through the entity's table path, such as
  `"records"."owner_id" = ?`;
- inside relation, `not_related`, closure and count subqueries, through an
  alias that no table or alias in scope has, such as
  `__gom_row_1."owner_id"`.

The governed row is a value inside the predicate, not text: the ORM's own
predicates and generated filters never have a row name substituted into
their SQL. Generated SQL text changes, but policies built with the
`ReadPredicate` constructors and generated where inputs admit exactly the
same rows. Hand-written filters are restricted, as described below.

- **Missing physical columns fail the read. Action needed** only if a
  table lacks a column that a read policy names, for example after schema
  drift or before a migration is applied. Relation, `not_related` and
  closure policies, generated related-row filters and relation-count
  orderings evaluate the target's predicate inside a correlated subquery.
  There, such a column used to resolve against an outer table that had a
  column of that name, so the policy was evaluated against the wrong row.
  The read now fails instead. Apply the pending migration.
- **Hand-written `ReadVisibilityFilter`: single-row expressions only.
  Action needed** if you implement `ReadVisibilityFilter` yourself and build
  a policy from it with `ReadPredicate::from_filter`. A hand-written clause
  may now only be a single-row boolean expression over the entity's own
  columns and bound parameters. The ORM binds generated SQL structurally;
  it cannot do that for SQL it did not write, where another table, alias or
  spelling can capture a name. A filter is refused with
  `AUTHORIZATION_MISCONFIGURED` when a clause holds, outside string
  constants:
  - `SELECT`, `FROM`, `JOIN`, `WITH`, `UNION`, `INTERSECT`, `EXCEPT`,
    `VALUES` or `TABLE`, so no subquery and no alias of its own. This also
    refuses `IS DISTINCT FROM`, `EXTRACT(... FROM ...)` and similar forms:
    write the comparison another way, or use a generated filter;
  - an unmatched parenthesis or bracket, or a semicolon. Each clause is
    validated on its own before it is combined, so it can close neither its
    own group nor the one it is composed into;
  - a comment (`--`, `/* */`, and `#` on MySQL);
  - a PostgreSQL `U&'...'` string or `U&"..."` identifier;
  - two string constants separated only by whitespace, or a string
    constant beside a dot;
  - a delimited identifier that names the row qualifier or a generated
    alias, such as `"__gom_self"` or `"__gom_row_1"`;
  - a byte-order mark or other non-ASCII whitespace;
  - on SQL Server, a `#` name;
  - on SQLite, `rowid`, `_rowid_` or `oid`, and `IN` over anything but a
    parenthesised list (`x IN t`, or `x IN (f(...))` for a function outside
    SQLite's common scalar ones). This is conservative: a valid scalar call
    such as `json_extract()` in the first list position is refused. Put a
    constant or parameter first, or wrap the call in parentheses:
    `x IN ((json_extract(doc, '$.a')), 2)`;
  - a numbered or named placeholder (`?1`, `$1`, `@p1`, `:name`, `@name`,
    `$name`), or a clause whose anonymous `?` placeholders and bind values
    differ in number. Only `?` composes, because the statement numbers
    placeholders in order across every predicate in it. A filter's
    conditions share one flat list of bind values
    (`DatabaseFilter::to_sql_conditions`); the total number of placeholders
    across all of them must equal the number of values. A surplus value
    used to be dropped silently;
  - the bare word `__gom_self` with no dot after it, or an unclosed string,
    identifier or dollar quote.

  **Threat model.** Hand-written policy SQL is trusted host code. The ORM
  guarantees that every clause it accepts is evaluated against exactly the
  row it governs and cannot change how it composes with other policies, and
  it refuses any construct its validator cannot classify with certainty.
  SQL deliberately obfuscated to defeat that classification is outside the
  guarantee. Known residuals:
  - SQLite reads the bare words `true` and `false` as a column of that name
    when one is visible: in the governed table or, inside a subquery, in an
    enclosing one. Do not write the bare literals in a policy that such a
    table can reach; compare with `1` and `0`.
  - SQL Server compares identifiers with the catalog's collation. The
    reserved-name check folds ASCII case only, so a table whose name equals
    a generated alias only under a wider collation equivalence
    (accent-insensitive, such as `__góm_visibility_1`, or
    width-insensitive) is not recognised as reserved; do not name a table
    that way.
  - A filter that overrides the macro-only `__gom_row_bound_filter` hook is
    rendered as generated code and is not validated.

  A policy that reads another table uses the structured builders. Before:

  ```rust
  // Refused: a subquery in hand-written SQL.
  struct OwnedByMember {
      user: String,
  }
  impl DatabaseFilter for OwnedByMember {
      fn to_sql_conditions(&self) -> (Vec<String>, Vec<SqlValue>) {
          (
              vec![
                  "EXISTS (SELECT 1 FROM members m WHERE m.team_id = records.team_id AND m.user_id = ?)"
                      .to_owned(),
              ],
              vec![SqlValue::String(self.user.clone())],
          )
      }
      // ...
  }
  let policy = ReadPredicate::from_filter::<Backend, _>(&OwnedByMember { user })?;
  ```

  After:

  ```rust
  let policy = ReadPredicate::related::<Backend, Record, Member>(
      &[("team_id", "team_id")],
      ReadPredicate::column::<Backend, Member>(
          "user_id",
          ReadPredicateOp::Eq,
          SqlValue::String(user),
      )?,
  )?;
  ```

  `not_related`, `related_closure` and `related_closure_all` cover absence
  and transitive relations the same way.
- **Hand-written filters in correlated subqueries must bind every column.
  Action needed** if a hand-written filter's predicate is evaluated inside
  a correlated subquery. That happens in two ways:
  - you pass the predicate as a relation, `not_related` or closure target;
  - the predicate is an entity's own read policy
    (`RowPolicy::read_visibility`), and a request uses a generated
    related-row filter (`where: { relation: [...] }`) or a relation-count
    ordering (`orderBy: [{ <Relation>Count: DESC }]`) whose target is that
    entity. Both embed the target's policy in a subquery of the source
    statement, without any call in your code.

  There every column must be written as `__gom_self.<column>`
  (`READ_PREDICATE_ROW`, a bare word followed by a dot), and `table_name`
  must return the entity's table. A filter with an unqualified column
  (`owner_id = ?`), a delimited one (`"owner_id" = ?`) or one qualified by
  anything else (`records.owner_id = ?`) is now refused in those places
  with `AUTHORIZATION_MISCONFIGURED`, instead of being evaluated with a
  column that could resolve against an outer row. Earlier revisions of this
  change documented that as a legacy fallback; it no longer exists. At the
  root of a statement, where no enclosing row exists, an unqualified column
  is still accepted. A word is read as a keyword only where its dialect
  reads it as one: `LIKE`, `IN`, `BETWEEN`, `ESCAPE`, `COLLATE` and `END`
  after an operand, `ILIKE`, `SIMILAR TO` and `IS [NOT] UNKNOWN` on
  PostgreSQL, `GLOB` and `REGEXP` on SQLite. Anywhere else it counts as a
  column, so `unknown = 0` is unbound. Numbers (also `.5`), bound
  parameters, function calls, `NULL` and
  the dialect's own constants (`TRUE`/`FALSE` except on SQL Server,
  `CURRENT_TIMESTAMP`, and `CURRENT_DATE`, `CURRENT_TIME`, `CURRENT_USER`,
  `LOCALTIMESTAMP` where the dialect has them) are not columns, so
  `__gom_self.expires_at > CURRENT_TIMESTAMP` is bound. The default
  `to_row_bound_filter_expression` returns
  `to_filter_expression`, so writing the qualifier there is enough.
  Generated where inputs need no change. Bulk writes do not accept
  related-row filters, so write-target selection never evaluates a policy
  in a relation subquery.
- **`ReadPredicate` columns on PostgreSQL. Action needed** only if a
  PostgreSQL entity declares a column without quotes in mixed case, such
  as `db_column = "OwnerId"`, and a policy names it with
  `ReadPredicate::column`, `is_null`, `is_not_null` or as a relation or
  closure key. Generated DDL and DML write that column bare, which
  PostgreSQL folds to `ownerid`; the predicate constructors quoted it
  as `"OwnerId"`, which names a different column. They now fold it first,
  as generated filters do. A column declared with quotes
  (`db_column = "\"OwnerId\""`) keeps its case.
- **Large policies. Action needed** only for a policy near the 1 MiB
  rendered-size budget (`READ_PREDICATE_MAX_RENDERED_BYTES`) or the
  per-statement relation budget. Each column term is longer by its
  qualifier plus one byte. At the root that is the rendered table path, and
  inside a subquery a row alias. Such a policy can now be refused with
  `AUTHORIZATION_MISCONFIGURED` when it is built. Express a long list of
  values on one column as `from_filter` with an `in_list`, which writes the
  qualifier once.
- **SQLite `rowid`, `_rowid_` and `oid`. Action needed** only if a SQLite
  entity declares a column with one of those names and a read policy names
  it. `ReadPredicate::column`, `is_null`, `is_not_null` and relation and
  closure keys now refuse it with `AUTHORIZATION_MISCONFIGURED`, as
  hand-written SQL does: every SQLite table has an implicit row id under
  those names, so if the declared column were missing from the table,
  SQLite would read the row id instead of failing the statement. Rename the
  column. Other backends are unchanged.
- **Table names read-policy SQL generates are reserved. Action needed**
  only if an entity's table is named `__gom_self`, `__gom_row_<n>`,
  `__gom_visibility_<n>`, `__gom_closure_<n>` or `__gom_closure_<n>_<suffix>`
  (in any case, quoted or not, with or without a schema). Those are the row
  aliases and closure expressions read-policy SQL renders; a table of such
  a name could take an alias's place or be shadowed by a closure's common
  table expression. The entity derive refuses the table with a compile
  error. A hand-built `Entity` over such a table is refused with
  `AUTHORIZATION_MISCONFIGURED` by every read-predicate constructor,
  related-row filter and count ordering, and when a predicate is attached
  to a statement over it, projections and aggregates included. Rename the table. Any other name, including
  others that start with `__gom_`, is accepted.
- **Relation-count ordering alias. Action needed** only if you compare the
  SQL text of a relation-count ordering. The counted rows are now named by
  an allocated alias (`__gom_visibility_<n>`) instead of the fixed
  `__graphql_orm_order_relation`, so a table of that name is an ordinary
  table. An ordering that was never authorized renders
  `(SELECT COUNT(*) FROM <table> WHERE 1 = 0)`.
- **Caller SQL beside a read policy. Action needed** only if a query that
  a read policy is composed with also carries caller SQL as described
  below. A policy is composed with a query when a row policy with a SQL
  predicate applies to it, when `EntityQuery::with_read_visibility` is
  called, and also when the query holds a generated related-row filter
  (`where: { relation: [...] }`) or relation-count ordering, which embed
  their target entity's policy in the query's own clause or ordering term.
  The caller SQL concerned:
  - has a different number of placeholders than bind values:
    `EntityQuery::where_clause` or `where_values`, the public
    `where_clauses` and `values` lists, or a hand-written `DatabaseFilter`
    whose `to_sql_conditions` returns more or fewer values than its
    conditions have placeholders; or
  - on SQLite, writes a numbered or named placeholder (`?1`, `:name`,
    `@name`, `$name`), or on SQL Server an `@name` variable, or on
    PostgreSQL `$name`. Write the anonymous `?`. SQL Server `@@name`
    system functions such as `@@SPID` are not parameters and stay
    accepted.

  The same holds for ordering terms, for a filter that returns an
  expression of its own from `to_filter_expression` (each clause must hold
  exactly its bind values), and for the filter of a `count()` inside a
  transaction.

  Such a query is now refused with `AUTHORIZATION_MISCONFIGURED` when it
  is rendered (list, count, aggregate, projection, search, delete and
  write-target statements). The policy and its bind values are kept apart
  from the caller's clauses and values and composed only at render, after
  the caller's are validated on their own. So after
  `with_read_visibility`, `EntityQuery::where_clauses` and `values` hold
  only the caller's own clauses and values, no longer the policy's; read
  the rendered statement instead (`try_build_delete_sql` and the like). Before, the lists were flat and
  shared: a clause `status = ?` with two values handed its second value to
  the policy's placeholder after it, and on SQLite a caller's `?1` left the
  policy's `?` reading the caller's first argument. PostgreSQL `$N` and SQL
  Server `@pN` stay accepted: every one is renumbered in order when the
  statement is rendered, and generated filters write them.

  A query with no read policy is unchanged: its SQL is passed through as
  written, so `status = ?1 OR previous_status = ?1` with one value still
  works on SQLite. `ReadPredicate::from_filter` calls a hand-written filter
  once, counts its placeholders with the lexer of the backend the predicate
  is for (not the build's default backend, which differed in a build with
  two backends), and builds the predicate from that one answer.
- **SQLite bracketed names in trusted SQL. Action needed** only if a
  trusted SQL fragment for SQLite holds `]]` inside a bracketed name.
  Placeholder counting now closes a SQLite `[...]` name at its first `]`,
  as SQLite does; it used to read `]]` as an escaped bracket, which only
  SQL Server has. Fragments without `]]` count the same.

## 0.186.0 to 0.187.0: breaking release

This release collects every change that breaks hosts or invalidates stored
fingerprints, bindings, approvals or sessions. It is the only breaking release
of this batch: the releases before it were additive, and their entries follow
this section, newest first.

**Who needs this section.** Every host. A host that upgrades from an older
release applies the entries below this section for the releases it skipped as
well; they are cumulative, and each is marked **Action needed** or **No
action**.

**Versions.** Upgrade all the packages you use in one deployment. A producer
and a consumer on different sides of this release do not agree on any
fingerprint.

| Package | Version in this release |
| --- | --- |
| `graphql-orm`, `graphql-orm-macros` | 0.187.0 |
| `graphql-orm-operation-catalog` | 0.10.0 |
| `graphql-orm-ai-tool-profiles` | 0.27.0 |
| `graphql-orm-ai` (AI schema module `0.83.0`) | 0.151.0 |
| `graphql-orm-backup` | 0.28.0 |
| `graphql-orm-router` | 0.17.0 |
| `graphql-orm-storage`, `graphql-orm-router-protocol` | unchanged |

**How to upgrade in one pass.** Every entry in parts 1 to 4 is marked
**Action needed** and says who it applies to; skip an entry whose condition
you do not meet. The parts are ordered by what they change. Work in two
stages: first make the Part 2 code changes, because replanning a migration
needs a build that compiles against the new release; then, at deployment, run
Part 1, Part 3 and Part 4 in that order.

1. [Part 1: schema and storage](#part-1-schema-and-storage). Replan pending
   migrations, re-apply the PostgreSQL change-journal recorder, and apply AI
   schema module `0.83.0`, with the new build and before any new worker
   starts.
2. [Part 2: build configuration and Rust API](#part-2-build-configuration-and-rust-api).
   Make the workspace compile again: naming variables, removed features and
   APIs, new enum variants and the compile-time page maximum. Do this first.
3. [Part 3: defaults and behaviour](#part-3-defaults-and-behaviour). Review
   each default that changed and either accept it or set the documented
   opt-out, before the first request is served.
4. [Part 4: fingerprints, bindings, approvals and sessions](#part-4-fingerprints-bindings-approvals-and-sessions).
   Regenerate exports and manifests, and let stored state that holds an old
   fingerprint rebind or be requested again.

Changes in this release that need no action are listed
[at the end](#also-in-this-release-no-action).

### Part 1: schema and storage

Do these as the first step of the deployment, with a build that already has
the Part 2 code changes: planning and applying need the new release. None of
them changes generated SDL.

#### 1.1 Migration plans: undeclared tables, lossy type changes and integrity removal (#441, #568, #569)

**Action needed** for every host that plans or applies migrations: replan
pending migrations with the new release before applying them. ORM and macros.
Generated SDL, operation catalogues and fingerprints are unchanged by this
entry. Stored plan hashes change for plans that contain a
reclassified step, because the hash covers each step's risk.

- **Plans no longer drop undeclared tables by default. Action needed** for
  hosts that rely on a default plan to remove a table whose entity was
  deleted. `PlanOptions::default()` is now `managed_tables_only()`, so
  `plan_migration`, `plan_migration_to_entities` and `plan_schema_target`
  ignore every live table the target does not declare. The ORM keeps no
  record of which tables it created, and the old default planned a
  `DROP TABLE` for a host's own tables too. To drop tables:
  - pass `PlanOptions::strict()` to the `_with_options` planner when every
    table the database (or PostgreSQL schema) holds is the ORM's; or
  - in a shared database, plan from a current model that names only the
    tables to remove:
    `plan_migration_with_options(version, description, &current, &target, PlanOptions::strict())`.
  Either way the drops are `Destructive` and need
  `ApplyOptions::allow_destructive`. Hosts that already pass
  `managed_tables_only()` or `strict()` explicitly see no change.
- **Schema stages and ABI upgrades drop only tables a stage declared. Action
  needed** only for hosts that used a stage to drop a table no stage ever
  declared. `plan_schema_stages`, `apply_schema_stages` and
  `plan_upgrade`/`apply_upgrade` now leave such tables out of the plan. A
  table that an earlier stage declared and a later stage omits is still
  dropped, as a destructive step.
- **Lossy column type changes are `Destructive`. Action needed** for hosts
  that apply type changes under `ApplyOptions::default()`. A type change is
  `Risky`, as before, only when it is a known lossless widening: a larger
  integer, an integer into a wide enough exact numeric or a float that holds
  it exactly, `REAL` into `DOUBLE PRECISION`, a numeric with at least the
  same integer digits and scale, and a longer or unlimited
  `VARCHAR`/`NVARCHAR`/`TEXT`. Every other type change, including one between
  types the classifier does not know, is now `Destructive`: PostgreSQL
  applies it with `ALTER COLUMN ... TYPE` and no `USING` clause, which rounds
  or truncates stored values (`DOUBLE PRECISION` to `INTEGER`, a smaller
  `NUMERIC` scale, `TIMESTAMPTZ` to `DATE`). Review the plan, then apply it
  with `allow_destructive: true`.
- **Integrity-removing steps are `Destructive`. Action needed** for hosts
  whose plans or stages contain them and apply under
  `ApplyOptions::default()`: `SetAppendOnly { enabled: false }`, `DropIndex`
  (the step does not say whether the index is unique), `DropForeignKey`, and
  a `SetCompositeUniques` or `SetCheckConstraints` step that removes or
  changes an existing constraint. Steps that only add a constraint stay
  `Risky`. This also covers changes the planner renders as a drop followed by
  a create, such as a changed index definition or a foreign key whose delete
  action changes. Review the plan, then apply it with
  `allow_destructive: true`.
- No new option was added: the existing `allow_destructive` gate covers all
  of the above, for planned migrations, schema targets, schema stages, ABI
  upgrades and owned (runtime) migrations.

Classification details that can change a plan you already reviewed:

- Removing column-level UNIQUE or
  primary-key enforcement is `Destructive` and requires `allow_destructive`.
  Of the append-only steps, only enabling retention purge can need it:
  `SetAppendOnly { enabled: true, retention_purge: true }` is `Destructive` on
  a table that is already append-only without purge, and when the prior state
  is unknown (the public `classify_migration_step`). It is `Additive` on a
  table without append-only enforcement. Enabling enforcement without purge,
  or turning purge off, stays `Additive`, and disabling append-only
  enforcement stays `Destructive`. `additive_only` refuses every
  `Destructive` step.

- Hosts that apply schema stages with `additive_only`
  or inspect `PlannedSchemaStage::steps()`: stages now classify against the
  schema they are planned from, exposed as the new public field
  `PlannedSchemaStage::source_schema`, instead of an empty schema. Enabling
  append-only enforcement in a stage is `Additive` again, and enabling purge
  on an append-only table needs `allow_destructive`. Code that builds a
  `PlannedSchemaStage` with a struct literal must set `source_schema`.

- Review type conversions using the actual backend. The
  classifier treats these as lossy, so they are `Destructive`: on SQL Server,
  `NVARCHAR` into `VARCHAR`, `CHARACTER VARYING` or `TEXT` (code-page types
  that may replace Unicode characters), any change into a length-less
  `VARCHAR`, `NVARCHAR`, `CHAR` or `NCHAR` (one character wide), and a
  numeric or integer into bare `DECIMAL`/`NUMERIC` that `(18,0)` cannot hold;
  on SQLite, bare `NUMERIC` is also read as `(18,0)`, and `INTEGER` is 64-bit,
  so `INTEGER` into `DOUBLE PRECISION` is lossy. PostgreSQL reads bare
  `NUMERIC` as unconstrained and a length-less `VARCHAR` as unlimited, as
  before. Without a backend, `classify_migration_step` admits a widening only
  when it is lossless on every backend.

#### 1.2 PostgreSQL change journal: TRUNCATE and unjournaled cascades are refused (#592)

**Action needed** only for hosts that build with the `change-journal` feature
on PostgreSQL. ORM and macros, and the backup ORM adapter.

- **Re-apply the schema target. Action needed.** The recorder now installs a
  `BEFORE TRUNCATE` statement trigger, `graphql_orm_change_journal_truncate`,
  on every journaled table. Until the schema target is applied again (or
  `Database::ensure_change_journal_recorder` is run) as the owner of the
  tables, `validate_target` reports
  `Missing change journal TRUNCATE guard` for each journaled table.
- **`TRUNCATE` on a journaled table is refused. Action needed** for hosts or
  operators that truncate entity tables. The statement fails with SQLSTATE
  `0A000` and a message that starts
  `graphql-orm change journal refuses TRUNCATE`, also when it reaches the
  table through `TRUNCATE ... CASCADE`. The journal cannot record a truncate,
  and an incremental restore would bring the rows back. Delete the rows
  instead. A transaction that runs
  `SET LOCAL graphql_orm.change_journal = 'off'` (the public constant
  `CHANGE_JOURNAL_SETTING`) declares that it writes without journaling and may
  truncate; take a full backup afterwards.
- **A cascade into a table without a recorder is refused. Action needed** for
  schemas where a table with a composite primary key (which the journal
  cannot record) has a foreign key to a journaled table with
  `ON DELETE CASCADE` or `SET NULL`. `plan_schema_target` and
  `ensure_change_journal_recorder` fail with `ChangeJournalCascadeGap`
  (`ChangeJournalCascadeGap::from_error`), `validate_target` reports
  `Unjournaled cascade`, and the recorder install also refuses, from the
  catalog, any such foreign key on a table no schema target declares
  (including `ON UPDATE` actions). `validate_target` reports the same for
  live tables, including constraints added outside the ORM after the recorder
  was installed. Give the table a single-column primary key, journal it, or
  make the foreign key restrict the delete and delete the rows through the
  ORM.
- **Backup adapter.** `OrmBackupAdapter::clear_restore_target` clears a
  PostgreSQL target inside a transaction that turns the journal setting off,
  so it keeps working on journaled databases. No action.
- SQLite records journal entries from the ORM's own writes and has no
  `TRUNCATE` statement; SQL Server has no change journal. Neither changes.
- **Action needed.** Never set `graphql_orm.change_journal = off` as a role-level
  or database-level default. The TRUNCATE guard reads the effective
  `current_setting`, so those defaults also disable the guard. Limit the opt-out
  to a trusted restore transaction using `SET LOCAL`, then take a full backup.

#### 1.3 AI schema module `0.83.0`, and migrations refuse repeated unique keys before DDL (#532)

**Action needed** for every host that composes `AiSchemaModule`: apply AI
schema module `0.83.0` before starting workers. The unique-key check below
also applies to every host migration that adds a unique index, with or without
AI.

Module `0.83.0` adds three unique indexes to module `0.82.0` (AI 0.147.0,
which added the stored-response ledger table), and no table or column:

| Table | Unique key |
| --- | --- |
| `graphql_orm_ai_approvals` | `tool_call_id` |
| `graphql_orm_ai_run_attempts` | `run_id, lease_generation` |
| `graphql_orm_ai_context_checkpoints` | `session_id, through_sequence` |

The runtime already wrote at most one row per key, so a healthy store has no
repeated key. Duplicates are not merged or deleted for you.

`SchemaManager::apply_migration` and `apply_schema_target` now look for rows
that repeat the key of a unique index the plan creates, before they run any
statement. If they find one they return an error that
`UniqueIndexDuplicates::from_error` reads; it names the table, the index and
the key columns and carries no row data. Nothing has changed at that point:
no DDL has run and the migration version is not recorded. This check applies
to every host migration that adds a unique index to an existing table, not
only to the AI module.

Host steps:

1. Plan and apply the AI module as usual
   (`plan_migration_to_entities(..., AiSchemaModule.entities())`, then
   `apply_migration`). The three steps are additive.
2. If the apply returns `UniqueIndexDuplicates`, find the repeated rows, for
   example
   `SELECT session_id, through_sequence, COUNT(*) FROM graphql_orm_ai_context_checkpoints GROUP BY session_id, through_sequence HAVING COUNT(*) > 1`,
   decide which row is authoritative, remove the others, and apply the same
   plan again. Repeated rows in these tables mean the store was written
   outside the runtime or restored inconsistently; investigate before
   deleting.
3. Expect the check to add one grouped read per new unique index to the
   apply. On a very large table, run it in a maintenance window.

Limits of the check: it covers `CREATE UNIQUE INDEX` on a table and columns
that exist before the plan. PostgreSQL and SQLite ignore rows with a `NULL`
key column, as their unique indexes do; SQL Server compares them. A unique
index over a column the same plan adds, a column-level `UNIQUE` and a
composite unique constraint are not checked; if rows violate one, the
database rejects the statement and the transactional apply rolls back.

Tool-call `idempotency_key` gets no index of its own. Every non-null value is
`ai-tool:` followed by the row's `provider_call_key`, which is already
unique, and mutation rows leave it `NULL`; SQL Server would admit only one
`NULL` under a second unique index.

The AI tables are a trusted store. Their integrity hashes are unkeyed and
detect accidental divergence only; see
[the AI security guide](crates/graphql-orm-ai/docs/security.md#database-trust-boundary).

**Webhook-receipt index replacement. Action needed** for hosts that compose
`AiSchemaModule` and upgrade a store whose webhook-receipt table still has a
legacy AI index. The upgrade
drops that index and creates the current composite one, and the drop is now
`Destructive` (entry 1.1). Pass the plan's options through
`AiSchemaModule::admit_index_replacements(&plan, options)`, which admits
destructive steps only when every one is that known index replacement. See the
[AI migration guide](crates/graphql-orm-ai/MIGRATION.md#01502-to-01510-breaking-release).

### Part 2: build configuration and Rust API

These make the workspace compile again. None changes stored data.

#### 2.1 GraphQL naming is selected by environment variables, not features (#508)

**Action needed** only for builds that enable a `resolver-case-*`,
`argument-case-*` or `field-case-*` feature of `graphql-orm` or
`graphql-orm-macros`, or the `graphql-case-pascal` feature of
`graphql-orm-ai`. ORM, macros and AI. No SDL, persistent schema or data
migration: the same settings produce the same names.

The 15 mutually exclusive naming features are removed, because Cargo features
must be additive: two dependants that enabled different case features failed
to compile. The build scripts of `graphql-orm` and `graphql-orm-macros` read
one value per group instead:

| Removed feature | Set instead |
| --- | --- |
| `resolver-case-pascal`, `-snake`, `-screaming-snake`, `-lower`, `-upper` | `GRAPHQL_ORM_RESOLVER_CASE` = `PascalCase`, `snake_case`, `SCREAMING_SNAKE_CASE`, `lowercase`, `UPPERCASE` |
| `argument-case-*` (same five) | `GRAPHQL_ORM_ARGUMENT_CASE` (same values) |
| `field-case-*` (same five) | `GRAPHQL_ORM_FIELD_CASE` (same values) |
| `graphql-orm-ai/graphql-case-pascal` | `GRAPHQL_ORM_AI_CASE=PascalCase` plus all three ORM variables `PascalCase` |

1. Remove the case features from every `Cargo.toml` that enables them. Cargo
   refuses an unknown feature, so a missed one fails the build loudly.
2. Set the variables once for the whole build, usually in the host
   workspace's `.cargo/config.toml`:

   ```toml
   [env]
   GRAPHQL_ORM_RESOLVER_CASE = "PascalCase"
   GRAPHQL_ORM_ARGUMENT_CASE = "PascalCase"
   GRAPHQL_ORM_FIELD_CASE = "PascalCase"
   # Only if graphql-orm-ai enabled graphql-case-pascal:
   GRAPHQL_ORM_AI_CASE = "PascalCase"
   ```

   Unset or empty means `camelCase`, the old default. An unknown value fails
   the build. Set them in CI and in any tool that builds the crate outside
   the workspace (an IDE, a container build) too, or those builds use
   camelCase.
3. If your crate forwarded the case features through its own features (for
   example `pascal = ["graphql-orm/field-case-pascal"]`), remove those
   features: Cargo cannot set an environment variable for the build.
4. If your own code was gated on such a feature (`#[cfg(feature =
   "pascal")]`), read the variable instead. A build script gives you a
   `cfg` and reruns when the value changes:

   ```rust
   // build.rs
   fn main() {
       println!("cargo::rerun-if-env-changed=GRAPHQL_ORM_FIELD_CASE");
       println!("cargo::rustc-check-cfg=cfg(app_pascal_fields)");
       if std::env::var("GRAPHQL_ORM_FIELD_CASE").as_deref() == Ok("PascalCase") {
           println!("cargo::rustc-cfg=app_pascal_fields");
       }
   }
   ```

   Then write `#[cfg(app_pascal_fields)]`. For a value only,
   `option_env!("GRAPHQL_ORM_FIELD_CASE")` works without a build script, but
   Cargo does not rebuild your crate when the variable changes, so prefer
   the build script. Code that only needs the served names can read the
   generated SDL instead. Inside graphql-orm's own tests the build script
   sets `cfg(graphql_orm_field_case = "pascal")` (and `resolver`/`argument`),
   with values `camel`, `pascal`, `snake`, `screaming_snake`, `lower` and
   `upper`; these cfgs are not visible to other crates.

`graphql-orm-ai` keeps its camelCase types unless `GRAPHQL_ORM_AI_CASE` is
`PascalCase`, exactly as before when its feature was off, so an ORM-only
PascalCase build keeps camelCase AI names.

The trybuild compile contracts of `graphql-orm` now run in one test binary,
`compile_ui`; run one with `cargo test -p graphql-orm --test compile_ui
<module>::` (the module is the old binary's name, for example
`dependent_delete_ui`). See
[naming configuration](docs/reference/graphql-orm/macros-and-attributes.md#naming-configuration).

#### 2.2 The `graphql-orm-macros` `mysql` feature is removed

**Action needed** only for a build that names the `mysql` feature of
`graphql-orm-macros` in a `Cargo.toml` or on the command line. Macros only.

The feature selected nothing: no generated code depended on it, and the ORM
has no MySQL backend. Remove it from the feature list; Cargo refuses an
unknown feature, so a missed one fails the build loudly. Keep exactly one of
`sqlite`, `postgres` or `mssql`, matching the `graphql-orm` backend feature.

#### 2.3 Hand-built schemas must install `GeneratedInputValidation` (#753)

**Action needed** only for hosts that build an `async_graphql::Schema` by hand
from generated roots (`QueryRoot`, `MutationRoot`, `SubscriptionRoot` or an
entity's generated query, mutation or subscription objects) instead of a
generated `schema_builder`. ORM and macros. No SDL, persistent schema or data
migration.

Generated resolvers that take an input object (lists, keyset and scan pages,
search, aggregates, `Changed` subscriptions, create, upsert, update, bulk
update and delete, and to-many relation fields) now refuse with
`INPUT_VALIDATION_REQUIRED` before authorization or any database work when the
schema does not install `GeneratedInputValidation`, the same way
`GeneratedSubscriptionAdmission` fails closed. Without the extension, a scalar,
list or enum sent for an input object passed async-graphql's validation and
failed at the field, uncoded, after earlier root fields of the operation may
already have written. Resolvers with only scalar arguments (single reads,
delete by id) are unchanged.

Add one line to each hand-built schema:

```rust
Schema::build(QueryRoot::default(), MutationRoot::default(), SubscriptionRoot::default())
    .extension(graphql_orm::graphql::input_validation::GeneratedInputValidation)
    // ... the rest of your builder
```

Generated `schema_builder`, `schema_builder_with_limits` and
`try_schema_builder_with_limits` already install it. See
[input object values](docs/reference/graphql-orm/entities-and-relations.md#input-object-values).

#### 2.4 A schema's maximum page limit is fixed at compile time (#674, #667)

**Action needed** if the `Database` a generated schema serves sets a maximum page limit other
than 100 (`DatabaseBuilder::max_page_limit`, `PaginationConfig::max_limit`,
`PaginationConfig::unbounded()` or `legacy()`). Every `schema_roots!` schema
now has a maximum: the one declared with `max_page_limit: N`, or 100. The
schema builders panic at start-up for a `Database` that applies another
maximum or none. Declare the maximum the database uses:
`schema_roots!(max_page_limit: 250, ...)`. The semantic catalogue then
publishes it for pageable relationship lists and the complexity estimate
uses it, so a schema that declares a maximum other than 100 gets a new
semantic fingerprint. `GRAPHQL_ORM_MAX_PAGE_LIMIT` is always `Some`.
A database without a page maximum can no longer back a generated schema;
give trusted reads their own maximum with `with_max_limit` instead
([#674](https://github.com/Dastari/graphql-orm/issues/674),
[#667](https://github.com/Dastari/graphql-orm/issues/667)).

#### 2.5 Host-side page reads refuse a limit above the maximum (#667)

ORM and macros. Rust code only; GraphQL clients are unaffected.

- **Keyset and scan pages. Action needed** if Rust code calls `Record::keyset_page`, `keyset_connection_page`,
  `keyset_page_ordered`, `tx.keyset_page`, `tx.keyset_connection_page`,
  `fetch_authorized_keyset*` or `fetch_authorized_scan` without a GraphQL
  context and with a limit above the maximum page limit. These calls used to
  return the maximum number of rows without saying so; they now fail with
  `PAGE_LIMIT_EXCEEDED`, like repository `limit(n)` since 0.128.0. Page with
  the cursor at or below the maximum, give the read its own maximum with
  `EntityQuery::<Record>::new().with_max_limit(n).fetch_authorized_keyset(...)`,
  or call the helper on a handle with a raised maximum. An omitted limit still
  uses the default limit, reduced to the maximum. GraphQL clients are
  unaffected: their oversized limits are reduced, or refused when
  `refuse_oversized_page_limit` is set (#667).
- **`paginate(PageInput)` reads. Action needed** if Rust code calls `EntityQuery::paginate(page)` followed by
  `fetch_all`, `fetch_all_with_auth`, `fetch_one`, `fetch_one_with_auth`,
  `fetch_connection`, `fetch_connection_with_auth` or
  `fetch_connection_selected_with_auth`, or `EntitySearchQuery::paginate(page)`
  followed by any fetch, with `page.limit` above the maximum page limit, or
  `EntityQuery::paginate(page)` followed by `fetch_all_on`/`fetch_one_on` with
  `page.limit` above `PaginationConfig::DEFAULT_MAX_LIMIT` (100; those executor
  reads cannot see the database's maximum). These reads used to return the
  maximum number of rows without saying so, whether or not
  `refuse_oversized_page_limit` was set; they now fail with
  `PAGE_LIMIT_EXCEEDED`, and a negative limit with `INVALID_INPUT`. A limit at
  or below the maximum is honoured exactly. Give one read a larger maximum
  with `EntityQuery::with_max_limit(n)`, and one search with
  `.pagination_config(config.with_max_limit(Some(n)))`. A custom resolver that
  passes a client-supplied `PageInput` to `paginate` must resolve it first,
  as generated resolvers now do:
  `db.client_pagination_config().resolve_client_page(page.as_ref(), true)?`,
  then paginate with the resolved `limit` and `offset`; the client's oversized
  limit is then reduced, or refused when the opt-in is set, as before.
  Generated GraphQL list roots, relations and search connections are
  unchanged (#667).

#### 2.6 `SqlValue` is non-exhaustive and gains `Temporal` (#521)

**Action needed** for downstream Rust code that inspects SQL values. Add a
wildcard arm to exhaustive matches on `graphql_orm::graphql::orm::SqlValue`
and handle unsupported values explicitly. The enum is now `#[non_exhaustive]`
and gains `Temporal` for dates and timestamps.

Generated writes include `SqlValue::Temporal` for chrono fields and annotated
temporal text fields in `MutationEvent.changes`. Host hooks that extract dates
with `if let SqlValue::String(_)` must handle `SqlValue::Temporal` too, even with
native SQL Server temporal text parameters disabled. Use
`TemporalValue::kind()` to inspect the parsed value or
`TemporalValue::as_text()` to recover its previous text spelling.

#### 2.7 Runtime cursor errors have their own code (#580)

**Action needed** for exhaustive
matches on `RuntimeQueryErrorCode` or `RuntimeRelationErrorCode`, and for
code that matches the 0.164.0 pair. Both enums gain `CursorKeyTooLarge`, so
an exhaustive match needs an arm. `RuntimeQueryError::code()` and
`RuntimeRelationError::code()` now return `CursorKeyTooLarge` for a stored
order value that cannot fit a cursor, not `ResourceLimit` with
`detail() == Some("cursor_key_too_large")` as in 0.164.0. A host that
matches `ResourceLimit` and then checks `detail()` must match
`CursorKeyTooLarge` instead; `detail()` still returns
`Some("cursor_key_too_large")`, and `as_str()` is `cursor_key_too_large`,
the code runtime GraphQL already returns.
Release 0.164.0 kept its Rust API compatible; the dedicated variant ships
only in this release
([#580](https://github.com/Dastari/graphql-orm/issues/580)).

#### 2.8 The policy-free relation preload API and direct relation data-loader use are removed (#445)

ORM and macros.

- **Relation preloads. Action needed** if code
  calls `load_relations`, `bulk_load_relations`, `load_relations_with_auth` or
  `bulk_load_relations_with_auth`, or implements
  `graphql_orm::graphql::orm::RelationLoader`. The trait and its generated
  implementations are gone: they filled relation fields without entity, row
  or field policy. Read related rows through the generated relation resolvers,
  the repository builders, or `tx.query::<T>()`, which apply policy. Delete
  any handwritten implementation; nothing calls it.
  ([#445](https://github.com/Dastari/graphql-orm/issues/445)).
- **Relation data loader. Action needed** if code uses `graphql::loaders::RelationLoader` directly. It loaded
  whatever key it was given with no entity, row or field policy; generated
  relation resolvers attach the authorized read to each key before loading.
  It is now generated-resolver plumbing:
  - `RelationLoader` is no longer in the prelude, and `RelationLoader::new`
    is gone.
  - `RelationQueryKey`, `CompositeRelationQueryKey` and
    `SelectedRelationQueryKey` have private fields, so a struct literal no
    longer compiles. Their `#[doc(hidden)]` constructors are generated-only
    and outside semver; a key built with one by hand applies no entity, row
    or field policy, so do not call them.
  - The `Loader<String>` impl (a bare batch-column `SELECT … WHERE column IN
    (…)`) is removed, so `load_one`/`load_many` with string keys no longer
    compiles.
  
  A handwritten schema whose objects use generated relation resolvers
  registers the loader with
  `.data(graphql_orm::graphql::loaders::relation_data_loader::<Target, Backend>(db))`
  in place of `DataLoader::new(RelationLoader::new(db), tokio::spawn)`;
  generated `schema_builder`s register it themselves. Read related rows
  through the generated relation resolvers, the repository builders or
  `tx.query::<T>()`, which apply policy. `BatchLoadEntity` is no longer used by
  the ORM; existing implementations still compile and can be deleted
  ([#445](https://github.com/Dastari/graphql-orm/issues/445)).

#### 2.9 Backup: result and error types (#610)

**Action needed** for struct literals, exhaustive destructuring and
wildcard-free matches on `PruneResult`, `DeleteSnapshotResult` and
`BackupError` of `graphql-orm-backup`. All three are now `#[non_exhaustive]`,
the results gain `deleted_snapshot_ids`, and an unadmitted snapshot is refused
with `BackupError::SnapshotNotAdmitted`. See the
[backup migration guide](crates/graphql-orm-backup/MIGRATION.md#0272-to-0280-breaking-release).

### Part 3: defaults and behaviour

The code compiles without these, but results or refusals change. Review each
one before the first request is served.

#### 3.1 Bulk writes are narrowed to read visibility by default (#752)

**Action needed** for hosts whose row policy lets a caller write rows it
cannot read, or whose `read_visibility` returns `Err` on the
`GraphqlMutation` surface. ORM and macros. No SDL, persistent schema or data
migration.

`DatabaseBuilder::narrow_bulk_writes_to_read_visibility` now defaults to
`true`. Release 0.177.0 added it as an opt-in. Generated GraphQL `updateMany`
and `deleteMany` add the SQL predicate of `RowPolicy::read_visibility`
(`Prefilter` or `Complete`, on the `GraphqlMutation` surface) to their locking
read when the row policy declares no `write_target_prefilter`. Rows outside
the caller's read visibility are then not passed to row callbacks or counted
against the bulk bound or scan budget, and on PostgreSQL they are not locked.
Every selected row is still classified by the row callbacks, so rows the
caller can read give the same payload and writes as before. Single-row and
repository writes are unchanged.

- Rows the caller may write but not read are now left out of a bulk write, as
  a missing row is. To keep them, declare a `write_target_prefilter` that
  selects every row the caller can read or write; it takes precedence in both
  modes.
- An error from `read_visibility` on the `GraphqlMutation` surface now refuses
  the bulk write. A policy that returns `Err` for some callers, such as
  write-only ones, must return `CallbackOnly` for them to keep their bulk
  writes working.
- To keep the previous target selection for one database, opt out with
  `DatabaseBuilder::narrow_bulk_writes_to_read_visibility(false)` (or
  `Database::with_narrow_bulk_writes_to_read_visibility(false)`).
- SQL Server: this default does **not** turn on
  `DatabaseBuilder::mssql_snapshot_bulk_write_targets`. That setting stays a
  separate opt-in, off by default, because it weakens the bulk write's
  transaction from serializable. A narrowed SQL Server bulk write keeps the
  single serializable `UPDLOCK, HOLDLOCK` read, which may lock rows a scan
  reads outside the predicate.

See [row policy on generated writes](docs/reference/graphql-orm/strict-authorization.md#row-policy-on-generated-writes).

#### 3.2 Client page offsets are bounded at 10,000 by default (#456)

**Action needed** only for clients or Rust reads that send a page offset above
10,000. ORM and macros. No SDL, persistent schema or data migration.

- `DatabaseBuilder::max_page_offset` (and `Database::with_max_page_offset`)
  now defaults to `PaginationConfig::DEFAULT_MAX_OFFSET`, `Some(10_000)`
  (`PaginationConfig::RECOMMENDED_MAX_OFFSET`). Release 0.169.0 added the
  bound as an opt-in with an unbounded default. A client page offset above
  the maximum is refused with `PAGE_LIMIT_EXCEEDED` and the message
  `requested offset N exceeds the maximum page offset 10000`, before any row
  is read. It covers the pages 0.169.0 listed: generated list roots, to-many
  relation pages and search pages (the native index included), custom
  resolvers that use `ClientPaginationConfig::resolve_client_page` or
  `admit_client_offset`, `EntityQuery::paginate(page)` through
  `fetch_connection*`, and `EntitySearchQuery::paginate(page)`.
- To keep the old behaviour, opt out explicitly with
  `DatabaseBuilder::max_page_offset(None)` (or
  `Database::with_max_page_offset(None)`); set another maximum with
  `max_page_offset(Some(n))`. Prefer keyset cursors for deep paging: every
  backend reads and discards the rows an offset skips.
- Unchanged: an offset that trusted code sets with a builder's own
  `offset(n)` (`search_db(...).offset(n)`, `EntitySearchQuery::offset`,
  repository `offset(n)`) is not bounded. A `ClientPaginationConfig` built
  directly from a `PaginationConfig`, as a pool or transaction without a
  `Database` uses, still has no offset maximum unless `with_max_offset` sets
  one. Keyset connections take no offset.

#### 3.3 Uncoded callback errors are internal errors (#682)

**Action needed** if an entity
policy, row policy, write-input transform or mutation hook returns a refusal
as plain text with no `code` extension, such as
`async_graphql::Error::new("seat taken")`, and clients are meant to read
that text. Generated GraphQL operations and `graphql_error_from_sqlx` used
to return the text as written; they now return `INTERNAL_ERROR` with the
default message and retain server-side diagnostics. The existing
`GRAPHQL_ORM_LOG_INTERNAL_ERRORS` setting controls logging of diagnostic
text. Give each deliberate refusal a public
code, for example
`OrmPublicError::with_message(OrmErrorCode::Conflict, "seat taken").into_graphql_error()`
(or return the `OrmPublicError` with `?`); it then keeps its code and
message on every surface. An error with an application-defined `code`
extension is still rendered as written by GraphQL. At relation boundaries
(relation authorization, including a relation field's read policy) an
authored error without a public code stays `FORBIDDEN` with no message, as
before. To restore the old rendering for one schema, opt in on the
`Database` it serves: `DatabaseBuilder::expose_uncoded_callback_messages(true)`
or `Database::with_uncoded_callback_messages_exposed(true)`. Generated
`schema_builder`s install the `graphql::errors::UncodedCallbackMessages`
extension from that setting, so another schema in the process keeps the
default; a handwritten schema installs the extension itself. Repository
callers see the default message either way
([#682](https://github.com/Dastari/graphql-orm/issues/682)).

#### 3.4 `ReadPredicate::related` is three-valued; its negation fails closed (#770)

**Action needed** only for row policies that negate
`ReadPredicate::related(..)`, directly or inside an `and`/`or` tree, for
example `related(keys, p).not()?`, or that put a relation inside the target of
a `not_related` or of a negated closure. ORM and macros. No SDL, persistent schema
or data migration.

`related(keys, target)` is now three-valued. For each source row it is
UNKNOWN when a key column is NULL, TRUE when a related row has `target` TRUE,
UNKNOWN when none does but one has `target` UNKNOWN, and FALSE otherwise.

- Positive uses admit exactly the same rows as before, and render the same
  single correlated `EXISTS (<related rows where target>)`, because only TRUE
  admits a row. This holds for a positive relation or closure over any
  target that contains no negation.
- A negation, including one that reaches the relation through `and` or `or`
  under `not()`, renders the rows where the relation is FALSE:
  `<every source key IS NOT NULL> AND NOT EXISTS (<related rows where target
  is TRUE or UNKNOWN>)`. It used to render as `NOT EXISTS (<related rows
  where target>)` and admitted rows whose relation key is NULL, or whose
  related rows only leave `target` UNKNOWN (for example `secret = 1` on a
  NULL `secret`). Such a policy can now return fewer rows. PostgreSQL plans
  the new negation as an anti-join, like the old one.
- A policy that means to admit NULL keys must say so with an explicit `or`
  over a NULL test of the key:
  `related(keys, p).not()?.or(ReadPredicate::is_null::<B, S>("key")?)?`.
  `ReadPredicate::is_null` (release 0.174.0) also works for keys that are
  private or not filterable.
- `ReadPredicate::not_related(keys, p)` (release 0.174.0) is now exactly
  `related(keys, p)?.not()`. It renders the form above instead of a `CASE`
  over two `EXISTS` probes, binding the target's values once instead of
  twice. Code that compares its rendered SQL or counts its bind values must
  be updated. It admits the same rows as before when `p` contains no
  relation. When `p` itself contains a `related` (or the positive side of a
  `not_related`), it can admit fewer; see the next item.
- **Compositions that return fewer rows.** A relation that used to be FALSE
  for a row with a NULL key, or for a row whose related rows only leave the
  target UNKNOWN, is now UNKNOWN for that row, and the UNKNOWN propagates
  outwards. Two compositions that were not negations of a bare `related`
  therefore change:
  - nested `not_related`:
    `not_related(outer_keys, related(inner_keys, q))`. A source row whose
    related row has a NULL inner key (or only UNKNOWN inner matches) used to
    be admitted, because that related row counted as "does not match". The
    related row is now "might match", so the source row is denied. The same
    holds for `related(outer_keys, related(inner_keys, q)).not()`;
  - a negated closure over a relation target:
    `related_closure(keys, related(inner_keys, q)).not()` (and the `All`
    forms). A closure whose reached rows are FALSE or UNKNOWN, with at least
    one UNKNOWN, used to be FALSE and was admitted by the negation; it is now
    UNKNOWN and denied.

  Both fail closed: they can deny a row, never admit one that was denied. To
  treat a related row with a NULL inner key as "does not match" again, say so
  on the inner target, where FALSE wins over UNKNOWN:
  `ReadPredicate::is_not_null::<B, T>("inner_key")?.and(related(inner_keys, q))?`.
  A related row whose inner matches are only UNKNOWN stays UNKNOWN; decide
  that case in `q` (for example with `is_null` on the compared column).
- Double negation is the identity: `p.not()?.not()?` renders `p`, not
  `NOT (NOT (p))`. A policy that cannot be negated is still refused with
  `AUTHORIZATION_MISCONFIGURED`: a predicate that renders the deny fallback
  `1 = 0` anywhere (an empty `in_list`), also inside a relation target, and a
  negation over the composition budget.
- A negated relation nests one `CASE` for each relation level it negates,
  and `READ_PREDICATE_MAX_CASE_NESTING` is 10 on every backend (SQL Server's
  own limit). A chain of more than ten nested `related` calls still builds
  and admits the same rows, but `not()` over it is now refused with
  `AUTHORIZATION_MISCONFIGURED`. Before, a chain up to the relation limit (32
  nested, 9 on SQL Server) could be negated. A `not_related` chain now stops
  at twenty levels instead of five (nine instead of two on SQL Server).

Review each negated relation policy, each `not_related` whose target contains
a relation and each negated closure over a relation target, and add the
explicit NULL alternative where rows without a relation key should stay
visible.

#### 3.5 Runtime `RecordVersion` and integer live keys are strings (#528)

**Action needed** for runtime GraphQL modules with a node identity or live subscriptions on an
integer key. `RecordVersion`, the `…Changed` `keys` argument, the members of
`…KeyInput` and the event `id` and `key` members are now typed
`RuntimeInt64`: sent as decimal strings and accepted only as strings. The
SDL, the semantic catalogue and their fingerprints change, so router
descriptors must be regenerated and stored approvals bound to the old
fingerprint re-approved. Clients must send and compare these values as
strings. To keep the old SDL while clients move, compile the module with
`RuntimeGraphqlOptions::with_legacy_int_identities()`. Static (derived)
entities are unchanged
([#528](https://github.com/Dastari/graphql-orm/issues/528), item 4).

AI tool profiles and AI compile runtime live key inputs under both forms, so a
UUID- or integer-keyed runtime collection with live subscriptions keeps its
capability catalogue under the new default.

#### 3.6 Router: nested `@authenticated` and `@requiresScopes` are enforced (#729, #485)

**Action needed** for authenticated `graphql-orm-router` hosts whose
subgraph SDL carries `@authenticated` or `@requiresScopes` below the root,
on a field or a type, and whose clients select those fields without the
authority they name. The router now evaluates the composed directives on
every selected field (nested object fields, joined entity fields, interface
and union members, fragments and aliases) and refuses the whole operation
before any subgraph request, with `UNAUTHENTICATED` or `FORBIDDEN` and the
refused selection's response path. It used to evaluate only root fields'
descriptors and leave nested fields to the subgraph. Root fields are now
also checked against their SDL directives. When several subgraphs declare
`@requiresScopes` on one type or field, every declaration must hold, and a
field of an implementation inherits the rules declared on its interface or
on an `@interfaceObject` type.
- A graph is refused when it is built if a `@requiresScopes` argument is an
  empty list, contains an empty set, or contains a scope that is not a
  non-empty string; if a directive named `requiresScopes` or
  `authenticated` (or an import alias of either), with or without a
  `<prefix>__`, does not resolve to Federation's directive; or if either
  directive is placed on an argument, input field, enum value, union, input
  object or the schema. Fix such declarations before upgrading.
- Find the directives in each subgraph's SDL and confirm every client that
  selects such a field presents a bearer and, for `@requiresScopes`, one
  complete scope set. A field selected through an interface needs the rules
  of every implementation of it.
- A client that should still receive the rest of an operation must move the
  protected selection into its own operation; the router does not null a
  refused field.
- Keep subgraph guards and policies: the router check grants nothing.
See the [router migration guide](crates/graphql-orm-router/MIGRATION.md#0168-to-0170-breaking-release).
Anonymous development mode is unchanged.

Releases before this one never enforced SDL `@authenticated` or
`@requiresScopes` on nested fields, whatever an older changelog said (#485),
so a deployment that relied on that claim was protected only by its subgraph
guards. Keep those guards and policies after the upgrade too.

#### 3.7 HighImpact approvals always require step-up; approval lifetime has a ceiling (#465)

**Action needed** for every host that uses AI approvals. AI.

- An approval of a `HighImpact` tool call always requires recent MFA. The
  `recent_mfa_required` argument can add step-up to any approval and can no
  longer waive it for a `HighImpact` call. This holds on every request path:
  `OrmAiApprovalService::request_approval`, the supervised coordinator
  (`AiSupervisedAgentCoordinatorLimits`), parked retained-provider waits and
  prepared native approvals.
- Pending `HighImpact` approvals staged before the upgrade without the flag
  are also gated: every decision on them (approve, deny, revoke) requires
  recent MFA, and `AiApprovalView.recent_mfa_required` reports `true`.
- `AiApprovalServiceLimits::new` refuses a `maximum_approval_lifetime` above
  `AI_APPROVAL_LIFETIME_CEILING` (7 days). The default stays 24 hours
  (`AI_DEFAULT_MAXIMUM_APPROVAL_LIFETIME`) and is host-configurable up to the
  ceiling. The cap applies when an approval is requested; an approval that is
  already pending keeps its recorded expiry.

Host steps:

1. Make sure every principal who decides `HighImpact` approvals can satisfy
   your `RecentMfaPolicy`, and that your approval UI starts step-up when
   `recentMfaRequired` is `true` or a decision returns the recent-MFA error.
2. If you construct `AiApprovalServiceLimits` with a lifetime above 7 days,
   lower it. Construction now fails with `AiError::InvalidConfiguration`.
3. Pending `HighImpact` approvals of host-defined tools stay valid but need
   step-up to decide. Tell approvers, or let those approvals expire and
   request them again. Pending approvals of generated-operation tools are
   stale after this release whatever their impact, because the tool
   fingerprint they are bound to changes (4.1); they cannot be consumed and
   must be requested again.

### Part 4: fingerprints, bindings, approvals and sessions

Everything that must be regenerated or re-established is in this part, and it
all happens once, in this release. In short:

| Stored state | What happens at the upgrade |
| --- | --- |
| Operation, catalogue and router-export fingerprints | Change once for every entity (4.1). Regenerate exports and replace recorded literals |
| AI tool manifests | Regenerate; a manifest that names `graphql-orm-sha256-len-v1` is refused as stale (4.1) |
| Tool bindings, pending approvals of generated-operation tools, durable subscription waits | Stale; let them finish or expire before the upgrade, or request them again afterwards (4.1) |
| Pending `HighImpact` approvals | Of host-defined tools: stay valid, but every decision needs recent MFA (3.7). Of generated-operation tools: stale, like every approval bound to an old fingerprint (4.1) |
| Retained provider sessions, every delivery mode | Rebind once through cleanup-and-rebind (4.1 to 4.3) |
| Retained fixed-broker sessions | Rebind once, then no longer rebind on catalogue or schema changes (4.2) |
| Broker definition fingerprints listed by value | Admit the four new ones (4.3) |
| Capability selections and loaded references | `selection_stale`; the model discovers and describes again (4.2, 4.3) |
| Runtime GraphQL SDL, catalogue and descriptors of modules with integer identities | Change with `RuntimeInt64`; regenerate and re-approve (3.5) |
| Semantic fingerprint of a schema that declares `max_page_limit` other than 100 | Changes (2.4) |

#### 4.1 Generated-operation fingerprints no longer include the Rust module path (#683)

**Action needed** for every host. ORM, macros, operation catalogue, AI tool
profiles and AI. Every generated-operation fingerprint, catalogue fingerprint
and router-export fingerprint changes once, for every entity.

`GRAPHQL_OPERATION_FINGERPRINT_ALGORITHM` is now `graphql-orm-sha256-len-v2`.
Version 1 hashed `module_path!()` plus the struct name (or a declared
`stable_type_id`) and sorted the catalogue by it, so moving an entity to
another module or crate changed its identity. Version 2 identifies an
operation by its entity name, table, backend, root coordinate, arguments,
result type and schema signature, and sorts the catalogue by those values.
Authorization fingerprints keep their values and algorithm name.

Host steps:

1. Upgrade ORM, macros, the operation catalogue, AI tool profiles and AI in
   one deployment. A producer and a consumer on different algorithm versions
   do not agree on any fingerprint.
2. Regenerate everything you export or store from the catalogue: router
   descriptors and schema exports, and AI tool manifests. A manifest that
   names `graphql-orm-sha256-len-v1` is refused as stale.
3. Treat stored state that holds an old fingerprint as stale: tool bindings,
   pending approvals of generated-operation tools, durable subscription waits
   and retained provider sessions. Let pending approvals and waits finish or
   expire before the upgrade where you can; afterwards request them again.
   Retained provider sessions rebind once through the existing
   cleanup-and-rebind lifecycle.
4. Replace any fingerprint you compare against a recorded literal. To detect
   which algorithm produced a fingerprint, read the operation algorithm name
   (`GRAPHQL_OPERATION_FINGERPRINT_ALGORITHM`, exported as
   `operation_fingerprint_algorithm`), not the router-export label: that
   label (`GRAPHQL_ROUTER_EXPORT_FINGERPRINT_ALGORITHM`) keeps its `v1` name
   although every router-export fingerprint changes.
5. `stable_type_id` is still accepted on `#[graphql_entity(...)]` and
   `#[repository_entity(...)]`, and still detects two entity groups that
   claim one identity, but it no longer changes any fingerprint. You may
   remove it. `entity_rust_type()` and `diagnostic_rust_type()` are diagnostic
   values only.

Still true after the upgrade: the schema signature records field types,
argument types and relation targets as spelled in source. Changing
`crate::types::Status` to `other_crate::types::Status` changes fingerprints
even when both name the same type. Keep those spellings identical across a
move (imported bare names are safest) and compare `catalog().fingerprint()`
before and after.

#### 4.2 Fixed-broker sessions survive catalogue changes; stale selections have two codes (#551)

**Action needed** for hosts that use the AI capability broker. AI and AI tool
profiles. Retained fixed-broker provider sessions rebind once at the
upgrade and then stop rebinding when the catalogue or a schema changes.

- A `FixedBroker` `AiProviderCapabilitySessionBinding` now covers the broker
  protocol version, the static bootstrap tools, the delivery mode and the
  provider identity. It no longer covers the capability index, and the fixed
  broker definitions (four, see 4.3) no longer hash it. `EagerExact`,
  `ProviderDeferred` and `ClientDeferred` are unchanged: their definitions are
  derived from the catalogue, so their bindings still rotate with it.
- `AiProviderCapabilitySessionBinding::capability_index_fingerprint` and
  `capability_index_set_fingerprint` return `Option<&str>`, `None` for a
  fixed broker. `capability_broker_definitions()` takes no argument and
  returns the definitions directly.
- Describe and execute still check the current index, schema, catalogue,
  entry, target-policy and host-policy fingerprints on every call. A drifted
  selection now fails with the model-facing code `capability_stale`, including
  at execute, which used to report `authorization_denied`. The error is
  `AiError::InvalidInput` carrying `AI_CAPABILITY_STALE`.
- A selection the run does not hold (a candidate discovery never returned to
  it, or an unknown or expired `loadedReference`) now has its own code,
  `selection_stale`
  (`AiApplicationToolFailureCode::SelectionStale`, `AI_CAPABILITY_SELECTION_STALE`).
  It used to share `capability_stale`. Both are retryable and both results
  carry a fixed `correction` telling the model to discover and describe again.

Host steps:

1. Update calls to the two accessors and to `capability_broker_definitions`.
   `AiProviderCapabilitySessionBinding::new` keeps its signature; for a fixed
   broker the index fingerprint you pass is validated and then ignored.
2. Deploy. Each retained fixed-broker session rebinds once, because its
   binding fingerprint and broker definition fingerprints changed. Plan for
   one cleanup-and-rebind per retained session.
3. Admit the new fixed broker definition fingerprints wherever you list them
   by value, for example in hierarchical rule policy.
4. If you read tool failure codes (logs, dashboards, UI, tests), handle
   `selection_stale` next to `capability_stale`, and expect `capability_stale`
   where a drifted execute used to report `authorization_denied`.
5. Remove any step that resets retained chats after a schema change. It is no
   longer needed for fixed-broker sessions.

#### 4.3 Capability broker version 2: compact signatures, entity capabilities and the fixed-broker default (#551)

**Action needed** for hosts that use the AI capability broker. AI and AI tool
profiles. No SDL, persistent schema or data migration.

What changes for the model: discover returns one `generated_entity`
candidate per entity, listing its operations; describe returns one compact
typed signature per operation instead of the plan schema; the new
`graphql.capabilities.describe_type` operation expands one named input type,
`select` or `select.<path>` at a time, in pages; and `describe_type` and
execute take the entity's `operation`. Plans are still validated against the
unchanged closed schema. Discovery scores only the posting lists of the
query's terms, with the same fixed per-entry weights and no catalogue-wide
statistic.

Fingerprints, bindings and sessions:

- `AI_CAPABILITY_BROKER_VERSION` is `2`. The fixed broker definitions (now
  four) and every `FixedBroker` session binding change once, so each retained
  fixed-broker session rebinds once through cleanup-and-rebind. It is the
  same single rebind as in 4.2; nothing else was added to the binding, and
  catalogue or schema changes keep fixed-broker sessions afterwards.
- The capability index is version 3 and groups each entity's query roots, so
  index and index-set fingerprints change once. Bindings of `EagerExact`,
  `ProviderDeferred` and `ClientDeferred` sessions hash the index set; they
  already rebind once in this release for the fingerprint change (4.1).
- Generated query capability fingerprints, tool manifests and approvals are
  not changed by this entry. Mutations do not join the broker.
- A selection or loaded reference from before the upgrade is
  `selection_stale`; after a catalogue change a held one is
  `capability_stale`, at describe, `describe_type` and execute alike.

Host steps:

1. Deploy AI and tool profiles together, and admit the four new broker
   definition fingerprints wherever you list them by value.
2. Make host capability policy decide `GeneratedEntity` entries as well as
   root entries, in every delivery mode. Discover asks about each matching
   entity and its grouped roots in one batch and lists, and ranks on, only
   the roots you admit; describe, `describe_type` and execute ask about the
   entity and each root again; client-deferred discovery, load and execute
   need a root's entity admitted too. A policy that admits only root IDs
   discovers nothing until it decides entity entries.
3. Large surfaces now default to the fixed broker when the provider supports
   both it and `ProviderDeferred`. To keep native deferred loading, set
   `AiCapabilityDeliveryLimits::prefer_fixed_broker_for_large_surfaces` to
   `false` (or call `with_provider_deferred_for_large_surfaces()`); a stored
   configuration without the field now reads as `true`. Changing the mode
   rebinds retained sessions, so decide before the upgrade's single rebind.
4. Update exhaustive matches and struct literals, and any model guidance that
   names `planSchema`. Details: the
   [AI migration guide](crates/graphql-orm-ai/MIGRATION.md#01502-to-01510-breaking-release)
   and the
   [tool profiles migration guide](crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0261-to-0270-breaking-release).

### Also in this release: no action

These ship with the release and change nothing until a host opts in.

#### SQL Server native temporal parameters (#521)

**No action** to retain the previous behavior for existing temporal text
writes and date filters. SQL Server binds chrono values natively. To enable
native binding for temporal text as well, pass
`MssqlPoolOptions::new().typed_temporal_parameters(true)` when connecting
your SQL Server pool and use that pool to build the `Database`.

- On an `NVARCHAR(MAX)` field declared with `#[filterable(type = "date")]`,
  writes may store SQL Server's text spelling. Filter comparisons convert
  stored text to temporal values, changing lexical comparisons to temporal
  comparisons. One row with non-ISO text that SQL Server cannot convert can
  fail the whole query.
- An offset-bearing filter compared with `datetime2` or `datetime` compares
  instants with the stored column treated as UTC. Previously SQL Server
  dropped the filter offset and compared wall-clock times. This can change
  which rows filters and read policies admit.
- At database compatibility level 130 or later, conversion of a legacy
  `datetime` column to a higher-precision type can expose its 1/300-second
  ticks. An `eq` or `BETWEEN` operand at the displayed millisecond can stop
  matching. Native parameters can also change rounding on writes.

The [SQL Server reference](docs/reference/graphql-orm/mssql.md#native-temporal-parameters)
lists supported formats. A future breaking release can enable native
temporal text parameters by default.

#### Router: opt-in refusal outcome (#764)

**No action.** `graphql-orm-router` only. The new `refusalOutcome` setting
(`RouterConfig::with_refusal_outcome(true)`) is off by default and changes no
response until a host enables it. With it, each error of an operation the
router refused before sending any subgraph request carries
`extensions.outcome: "refused"`, the value generated services send with
`DatabaseBuilder::mutation_error_outcome(true)`, so a client handles both the
same way. An absent `outcome` still means unknown. See the
[router migration guide](crates/graphql-orm-router/MIGRATION.md#0168-to-0170-breaking-release)
and the [shared vocabulary](docs/reference/graphql-orm/error-codes.md#router-refusal-outcome).

#### Key-only delete signals per entity (#666)

**No action**; this is an opt-in. ORM and macros. `#[graphql_entity(key_only_deletes)]` sends a `DELETED` event
with the key and a null entity to a `Changed` subscriber whose `Key` or
`Keys` argument names the deleted row's complete key, when the delete
releases no row because the row policy grants no deleted preimage. Unkeyed
subscribers get nothing, as before. Before each key-only event, the
subscriber's resolver authentication, scopes, assurance and entity access
are checked, and so is read access to every key field through the host
field policy (with no record). Row policy cannot be, because the row is
gone. A subscriber with entity and key-field access who names a key
therefore learns that a row with that key was deleted, whether or not it
could read the row. Opt in only where that is acceptable. The attribute is
a compile error when a primary-key field declares a `read_policy`, sets
`subscribe = false`, is `graphql(skip)`, or is not GraphQL-readable
([#666](https://github.com/Dastari/graphql-orm/issues/666)).

#### AI: runtime live keys compile under default identities

**No action.**
With live subscriptions and a node identity, a runtime collection with a
UUID key failed every query, mutation and subscription capability catalogue
under the new default identities (`InvalidConfiguration("generated input
<Object>KeyInput.<field> differs from its canonical contract")`). Tool
profiles accept the default `RuntimeInt64` and the legacy `Int`
identity alike, and AI adopts them.

## 0.185.0 to 0.186.0: Owned PostgreSQL test readiness

**No action.** Upgrade ORM and macros together. The readiness check runs in the
owned PostgreSQL test harness. No data migration is needed.

## 0.183.0 to 0.185.0: SQL Server filtered-index literals

**Action needed** if your code compares or pins rendered SQL Server
filtered-index DDL text or you have an index with a lossy predicate.
Regenerate the expected DDL and review pending plans.
Closed-set string predicates now render ASCII literals as `N'open'` instead
of `'open'`, with the same value. The same prefix preserves non-ASCII values
outside the database code page when a migration recreates an index. Opaque
predicates read from `sys.indexes.filter_definition` are emitted verbatim.
The upgrade itself changes no existing indexes. If a declared filter used
non-ASCII values outside the database collation's code page, SQL Server
may have stored a replacement value such as `'??'`. The next migration
plan for that declaration rebuilds the index once with the correct `N'…'`
filter. For a unique filtered index, check for duplicate keys among rows
that match the corrected filter before applying the plan, and apply the
plan inside a transaction.

## 0.182.0 to 0.183.0: install documentation

**No action.** Upgrade ORM and macros together. The README and workspace
documentation now describe how to select a reviewed Git revision; the
dependency-direction guide in `AGENTS.md` matches Cargo metadata. No data
migration is needed. The operation catalog's 0.9.0 to 0.9.1 update refreshes
install documentation and requires no migration.

## 0.181.0 to 0.182.0: SQL identifier quoting

Upgrade ORM and macros together. Generated code and statement text are
unchanged for every name that rendered as exactly one identifier before,
except for the per-backend path splitting below.

- **Malformed delimited input is quoted as one literal name (#782). Action
  needed** only if code passes a qualified path that is already quoted, such
  as `"app"."users"`, to the single-identifier `quote_identifier` or
  `render_identifier`. Those calls now treat it as one name, because it is not
  one delimited identifier; pass the path to `quote_identifier_path` or
  `render_identifier_path`, which keep each well-formed part unchanged, or a
  table-qualified column to the new `DatabaseBackend::quote_column_identifier`,
  which keeps its column part. Inside the workspace, read predicates
  (`ReadPredicate::column`, `is_null`, `is_not_null` and the relation,
  `not_related` and closure joins) and the `exclude_blank` group-page filter
  did this with a table-qualified `db_column` such as `"t"."c"`; they now
  render its column part (the group filter, its path). Generated
  dependent-delete selection now receives its column already rendered: the
  root's declared key as its column part, and each dependent's foreign-key
  column, which is read from the catalogue, as one name, so a column
  literally named `parent.ref` is never shortened to `ref`. Input that is
  exactly one well-formed delimited identifier, such as `"Mixed Case"` or
  `[order]`, is still returned unchanged.
- **A table-qualified `db_column` must name its own entity's table (#782).
  Action needed** only if a `db_column` has a qualifier that does not name
  the declaring entity's table (its table name, or its schema and table
  name), such as `db_column = "\"parents\".\"owner\""` on a `children`
  entity. The derives now refuse it at compile time, because generated
  filters, sorts and projections render the declared path as written and
  would reference the other table, including from inside a correlated
  subquery. Read predicates (`ReadPredicate::column`, `is_null`,
  `is_not_null`, relation and closure keys) also refuse such a column with
  `AUTHORIZATION_MISCONFIGURED` when the policy is built. The qualifier is
  compared as each backend compares identifiers: PostgreSQL by resolved name
  and SQLite without ASCII case. SQL Server compares the exact text even
  under a case-insensitive collation, so a qualifier such as `[Children]` on
  a table declared `children` is refused there: write the qualifier in the
  table's declared case, or leave the column unqualified. The qualifier must
  match a suffix of the *declared* table path: `main.parents.owner` on an
  entity declared with `table = "parents"` is now a compile error, even
  though SQLite accepts it. Declare `table = "main.parents"`, or write
  `parents.owner`.
- **Declared names that only look delimited are refused (#782). Action
  needed** only if a `table` or `db_column` attribute has a path part that
  starts and ends with a delimiter but is not one well-formed delimited
  identifier for the backend, such as `"a"b"`, `[a]]` or `[a] , [b]`, or a
  name that contains NUL. Most such parts were an unterminated identifier and
  failed with a syntax error; `[a] , [b]` was accepted by SQL Server where a
  column list was expected, as two columns rather than one. The derive now
  fails with an error naming the part. Double every closing delimiter inside
  the part, or write the name without delimiters and let the renderer quote
  it.
- **Paths are split with each backend's own delimiters (#782). Action
  needed** only if a declared or rendered path has a part that the old
  shared splitter read as delimited but the database does not: a PostgreSQL
  part that starts with `[` or a backtick, a SQLite `[...]` part with `]`
  inside, or a SQL Server part that starts with a backtick. Such a part is now
  split at its dots as the database reads it. For example, PostgreSQL
  `[s.t` now names table `t` in schema `[s` (`"[s".t`), where it was one
  name (`"[s.t"`), and SQL Server `` `a.b` `` is now `` [`a].[b`] ``. Write
  the part in the backend's own delimited form, such as `"[s.t"` on
  PostgreSQL, to keep one name. Paths using each backend's own forms are
  unchanged.
- **Empty and NUL names (#782). No action.** SQLite still accepts `""`, `[]`
  and two backticks as an empty name, and they are passed through unchanged.
  PostgreSQL and SQL Server refuse an empty delimited identifier, so there
  `""` or `[]` is now quoted as a literal two-character name instead of being
  passed through to a syntax error. A delimited name that contains NUL is no
  longer passed through; SQLite and PostgreSQL refuse NUL in any statement.
- **SQL Server brackets names outside the regular-identifier rule (#783). No
  action.** Names that SQL Server refused bare, such as `x²` or `雪🦀`, are now
  bracketed and work. Every name SQL Server accepted bare keeps its exact
  text, so existing migration plans, their hashes and stored statement
  fingerprints are unchanged.
- **Introspection reports catalogue names that re-render as themselves
  (#782). Action needed** only if code stores or compares introspected model
  names (`TableModel::table_name`, `ForeignKeyModel::target_table` and
  `constraint_name`, index names and columns) by text for objects whose
  catalogue name needs delimiting, or a PostgreSQL foreign-key target in
  another schema. Other ordinary names are reported exactly as before, so
  plans for them are unchanged. These change:
  - SQL Server quotes every raw schema, table and column name, and reports an
    index, index column, filtered-index predicate column or foreign-key
    constraint name that is itself bracketed or contains a dot delimited
    (`[[ix]]]`, `[a.b]`), and reads a filtered index's predicate on a
    non-ASCII or bracketed column name instead of panicking or treating it
    as unfiltered, so a table
    literally named `[ledger]` is no longer read as `ledger`, and dropping or
    recreating an introspected index or constraint names the same object.
  - PostgreSQL reports a table name with a dot (`"local.parent"`) or a
    leading `"` delimited, as it already did for names bare SQL would fold
    (`"Local"`), and reports foreign-key targets the same way: in the current
    schema, and in another schema with the schema always delimited
    (`"Archive"."Parent"`, `"plain_other".target`). A target such as
    `Local`, `local.parent` or `Archive.Parent` previously resolved to a
    different table or none, so a plan could see a spurious foreign-key
    change. An ordinary cross-schema target such as `plain_other.target`
    already resolved correctly and is now reported as
    `"plain_other".target`; code that compares that text must accept the
    delimited schema.
  - SQLite `PRAGMA` introspection and the PostgreSQL search-metadata read
    delimit the raw names they address.

## 0.180.0 to 0.181.0: closure read predicates on SQL Server

Upgrade ORM and macros together and recompile entities: generated where
inputs render their nested lists as balanced pairs and share a
per-statement relation budget. No data migration is needed. See
[read-predicate transitive closures](docs/reference/graphql-orm/pagination-migration.md#read-predicate-transitive-closures).

- **`related_closure`, `related_closure_all` and `related_closure_within` on
  SQL Server (#779). No action.** They were refused on SQL Server with
  `AUTHORIZATION_MISCONFIGURED` and are now supported there, with the same
  semantics as on SQLite and PostgreSQL. A SQL Server policy that collects a
  closure in memory can switch to them. `related_closure_within` accepts at
  most `READ_PREDICATE_CLOSURE_MSSQL_MAX_DEPTH` (64) hops on SQL Server; the
  default bound (64) is the same on every backend. Index the key columns,
  normally the primary key. SQLite and PostgreSQL are unchanged.
- **Read-predicate composition budget (#779). Action needed** only if a
  policy would exceed a limit:
  - closures nested more than two deep (`READ_PREDICATE_CLOSURE_MAX_NESTING`);
  - over 1 MiB of rendered SQL (`READ_PREDICATE_MAX_RENDERED_BYTES`), which in
    practice means deeply nested `not_related` or a very wide `or` of
    closures;
  - over 256 levels of expression nesting
    (`READ_PREDICATE_MAX_EXPRESSION_DEPTH`), such as a long `not()` chain or
    deeply alternating `and(or(and(...)))`. Folds of one kind are flattened
    and do not count;
  - over 10 nested `CASE` expressions (`READ_PREDICATE_MAX_CASE_NESTING`),
    such as more than five nested `not_related`;
  - over 32 nested relations or 128 relations in total on SQLite and
    PostgreSQL (`READ_PREDICATE_MAX_RELATION_NESTING`,
    `READ_PREDICATE_MAX_RELATIONS`), or over 9 of either on SQL Server
    (`READ_PREDICATE_MSSQL_MAX_RELATION_NESTING`,
    `READ_PREDICATE_MSSQL_MAX_RELATIONS`). Each closure counts as 16
    relations, or 1 on SQL Server;
  - on SQL Server, over 75 nested subquery levels
    (`READ_PREDICATE_MSSQL_MAX_NESTING`) or over 900 weighted levels
    (`READ_PREDICATE_MSSQL_MAX_NESTING_UNITS`). For example, more than four
    `related` around a 64-hop closure;
  - more than 1 MiB of policy SQL, or more than 64 relations (5 on SQL
    Server), from the generated relation filters and relation-count
    orderings of one statement (`READ_PREDICATE_MAX_STATEMENT_RELATION_BYTES`,
    `READ_PREDICATE_MAX_STATEMENT_RELATIONS`,
    `READ_PREDICATE_MSSQL_MAX_STATEMENT_RELATIONS`). Each count ordering
    counts at least one. A client request with more relation filters or count
    orderings than that is refused. **On SQL Server in particular**, a target
    that clients filter by (a generated relation filter) or count-order by
    must keep its own policy to **4 relations or fewer**, closures counting
    1 each: a relation filter or a count ordering costs its target's policy
    plus one, against a statement budget of 5. Otherwise every such filter or
    ordering is refused with `AUTHORIZATION_MISCONFIGURED`, and several in
    one request share the same 5;
  - more than 16 terms in a generated `orderBy` list (`MAX_ORDER_BY_TERMS`),
    refused as `INVALID_INPUT`.

  Such a policy is now refused with `AUTHORIZATION_MISCONFIGURED` when it is
  built or, for relation filters, when the request is prepared. Before, it
  rendered an oversized statement, ran for minutes, overflowed the stack,
  exhausted PostgreSQL memory, or on SQL Server failed every read or
  exhausted the server's resources. Also set PostgreSQL `statement_timeout`
  (and on SQL Server a query timeout): the limits are measured on tested
  shapes, not a proof for every plan and data volume. Flatten the
  composition, use a shorter `related_closure_within` bound, or split the
  policy. Policies within the limits are unchanged.
- **`and`/`or` folds no longer overflow the stack (#779). No action.** A
  `p = p.or(q)?` fold over a few thousand terms used to build a predicate
  whose render overflowed a 2 MiB stack and aborted the process. Folds are
  now flattened, and every `and`/`or` list of three or more operands,
  including in generated where inputs, renders as balanced parenthesised
  pairs. The rendered SQL groups operands differently but means the same, and
  bind order is unchanged. Long generated `or` lists that SQLite refused past
  its 1,000-deep expression limit now run.

## 0.179.1 to 0.180.0: opt-in SQL Server snapshot bulk-write targets

Upgrade ORM and macros together and recompile entities: generated bulk writes
pass the runtime a key accessor. No data migration is needed.

- **SQL Server snapshot bulk-write targets (#752). No action** (opt-in).
  `DatabaseBuilder::mssql_snapshot_bulk_write_targets(true)` is new and off
  by default; with it off, every bulk write behaves as before, including
  narrowed SQL Server bulk writes, which keep the serializable
  `UPDLOCK, HOLDLOCK` read. With it and
  `narrow_bulk_writes_to_read_visibility` on, generated GraphQL
  `updateMany`/`deleteMany` on SQL Server read their candidates in a snapshot
  without a lock, lock only those keys exclusively, and validate the
  candidates in a second snapshot, so they no longer lock or wait on hidden
  rows. This applies where the database has `READ_COMMITTED_SNAPSHOT` on and
  the target is a base table with a unique index on the key alone, row locks
  allowed on every index, and a `uniqueidentifier`, `nvarchar`/`nchar` or
  integer key. Before you turn it on:
  - the bulk write's transaction is then **not serializable**. The target set
    equals the rows that match at the validation snapshot, but another
    transaction can commit a row that starts to match, with other changes,
    without waiting; later reads in the same bulk write (hooks, field
    authorizers, triggers) can see those changes while the row is not written;
  - a concurrent change to the candidates refuses the write with
    `errorCode = "SERVICE_UNAVAILABLE"` (marked retryable); retry the mutation;
  - the candidates are locked exclusively until the write ends; readers that
    hold their locks (`REPEATABLE READ`, `SERIALIZABLE`, `UPDLOCK`) wait.

  See [row policy on generated writes](docs/reference/graphql-orm/strict-authorization.md#row-policy-on-generated-writes).

## 0.179.0 to 0.179.1: test-owned PostgreSQL memory cap

**No action.** Upgrade ORM and macros together. Test-owned PostgreSQL containers
are memory-capped (`--memory 4g --memory-swap 4g`); the library, generated code,
stored data and configuration are unchanged.

## 0.177.0 to 0.179.0: identifier quoting and canonical JSON properties

Upgrade ORM and macros together.

- **SQLite names that start with U+FEFF (#725). Action needed** only if a
  SQLite entity, column or index name declared in your schema begins with a
  byte-order mark (U+FEFF). It is now delimited, so it names the declared
  object; before, SQLite dropped the mark and used the rest of the name. If an
  existing database holds such an object under the shortened name, rename it
  to the declared name. Every other name renders as before.
- **Property suites (#725). No action.** The new tests change no API or
  stored data.

## 0.176.0 to 0.177.0: bulk-write target visibility and coded dependent-delete refusals

Upgrade ORM and macros together and recompile entities. No data migration is
needed.

- **Bulk writes narrowed to read visibility (#752). No action** (opt-in).
  `DatabaseBuilder::narrow_bulk_writes_to_read_visibility(true)` makes
  generated GraphQL `updateMany`/`deleteMany` add the SQL predicate of
  `RowPolicy::read_visibility` (`Prefilter` or `Complete`, `GraphqlMutation`
  surface) to their locking read when no `write_target_prefilter` is
  declared, so rows outside the caller's read visibility are not passed to row
  callbacks or counted, and on PostgreSQL not locked (on SQL Server a scan
  still locks rows it reads). Off by default; bulk writes are unchanged
  without it. Before you turn it on:
  - rows the caller may write but not read are left out of narrowed bulk
    writes; return a `write_target_prefilter` that selects every row the
    caller can read or write to keep them (it takes precedence in both modes);
  - an error from `read_visibility` on the `GraphqlMutation` surface refuses
    the bulk write, so return `CallbackOnly` instead of `Err` for callers, such
    as write-only ones, whose bulk writes must keep working.
  The default is planned to become on in the next breaking release. See
  [row policy on generated writes](docs/reference/graphql-orm/strict-authorization.md#row-policy-on-generated-writes).
- **Dependent-delete root `errorCode` (#763). No action.** An entity with
  `dependent_deletes` and `mutation_error_codes` reports `NOT_FOUND` (or the
  refusing step's code) where its root delete refusal had a null `errorCode`.
  Clients that treated null as "unknown" now see the code a direct delete
  reports.

## 0.175.0 to 0.176.0: transitive read-policy closures

Upgrade ORM and macros together. Generated code is unchanged. See
[read-predicate transitive closures](docs/reference/graphql-orm/pagination-migration.md#read-predicate-transitive-closures).

- **`ReadPredicate::related_closure`, `related_closure_all` and
  `related_closure_within` (#772). No action.** These are new, additive
  constructors. A policy that collects a closure in memory and turns it into
  an OR term per row can switch to `related_closure_all::<Backend,
  Entity>(&[("parent_id", "id")], p)` ("no reachable row fails `p`") or
  `related_closure` ("some reachable row matches `p`"). Both are available on
  SQLite and PostgreSQL. On SQL Server they are refused with
  `AUTHORIZATION_MISCONFIGURED`, so keep the existing approach there.

## 0.173.0 to 0.174.0: read-policy negation

Upgrade ORM and macros together. Generated code is unchanged. See
[read-predicate negation and NULLs](docs/reference/graphql-orm/pagination-migration.md#read-predicate-negation-and-nulls).

- **`ReadPredicate::not_related`, `is_null` and `is_not_null` (#766). No
  action.** `not_related::<Backend, Source, Target>(keys, target)` is the
  fail-closed "no related row matching `target`": a row with a NULL key, or
  with a related row whose target predicate is UNKNOWN, is not admitted; add
  `.or(ReadPredicate::is_null::<Backend, Source>("key")?)?` to admit NULL keys.
  `is_null` and `is_not_null` validate the column like `column`.
- **Negating the deny fallback is refused (#766). Action needed** only if a
  policy calls `.not()` on a predicate that can render the generated deny
  fallback `1 = 0`: an empty `in_list` or `or` list, a filter that fails
  validation (such as a list over `MAX_FILTER_LIST_OPERANDS`, 1,000,
  operands), an invalid filter value, or a relation over any of these. A deny
  list computed per request is the usual case. Previously, negating such a
  predicate admitted all rows; it is now refused, and the request fails with
  `AUTHORIZATION_MISCONFIGURED`. When the list is empty, omit the negated
  term, use `ReadPredicate::is_not_null` to admit every row with a value, or
  return `ReadVisibility::Unrestricted` deliberately; keep a deny list within
  the operand limit. Policies that never negate such a predicate are
  unaffected, and generated client filters (`not: { field: { inList: [] } }`)
  are unchanged.
- **NULL rule (#766). No action.** `not()` keeps SQL three-valued logic: a
  NULL compared column stays UNKNOWN and is never admitted by negation.
  `related(..).not()` is unchanged (two-valued `NOT EXISTS`, which admits rows
  with a NULL key or only UNKNOWN related rows); switch absence policies to
  `not_related` if those rows must be denied.

## 0.172.0 to 0.173.0: process and toolchain

**Action needed:** use Rust 1.97.1 or newer (development/CI pin 1.97.1).
No data migration is needed. Tiberius remains on the reviewed 0.12.4 revision.
Release operators must supply a same-repository merged PR URL or approved
review URL for scoped publication and router binary distribution.

## ORM/macros 0.172.0 and operation catalogue 0.8.1: client-facing metadata

Upgrade ORM and macros together and recompile entities. Without the new
options, generated SDL, operation catalogues, semantic catalogues and their
fingerprints are unchanged. See
[client-facing schema metadata](docs/reference/graphql-orm/client-metadata.md).

- **Client metadata export (#340, #670, #672). No action.**
  `schema_roots!(client_metadata: true)` emits
  `graphql_orm_client_metadata()`, a separate document bound to the semantic
  catalogue by its fingerprint. It lists the fields each generated `Changed`
  stream can carry, each declared lifetime field and each public relationship's
  key mapping (`batchable`, `not_batchable` for conditional or policy-guarded
  relationships, or `no_exposed_key` when a key field is not public, has a
  field policy or is classified `secret`). Export it at build time with
  `GraphqlClientMetadata::export_json`. The semantic catalogue is unchanged.
- **Lifetime fields (#670). No action.**
  `#[graphql_entity(lifetime(field = "...", format = "..."))]` names the field
  holding a record's expiry time. Integer and `String` fields must state their
  `format`. The ORM never enforces expiry.
- **Started signal (#341). Action needed** only for clients of an entity you
  opt in with `changed_started = true`. That entity's `Changed` root gains
  `Started: Boolean`, its `<Entity>ChangedEvent` gains `Started: Boolean!`,
  and its `Action`, `ChangeKind`, `Id` and `Key` fields become nullable so a
  started frame can leave them null. Events still fill them, and a subscriber
  that does not pass `Started: true` receives no started frame, but typed
  client code generated from the old schema sees the nullability change.
  Regenerate it.
- **Aggregate source entity (#372). Action needed** only for clients of an
  entity you opt in with `aggregate_source = true`. Its aggregate root returns
  `[<Entity>AggregateResultRow!]!`, with the shared row's fields plus an
  always-null `SourceEntity: <Entity>`, in place of
  `[GraphqlAggregateResultRow!]!`. Documents keep validating; typed client
  code and AI capability approvals that name the result type must be
  regenerated.
- **Interpretation fingerprint (#671). Action needed** only if a host already
  defines an item named `graphql_orm_interpretation_fingerprint` in the
  `schema_roots!` scope: rename it, because every `schema_roots!` now emits a
  function of that name (and, with `client_metadata: true`,
  `graphql_orm_client_metadata`). The fingerprint changes when a release may
  read existing cursors, keys or `NodeId` values differently, and does not
  depend on the order of `entities:`. The ORM does not serve it; a host may
  serve it as the `graphql-orm-interpretation` response header and in
  `connection_ack`.
- **Operation catalogue 0.8.1. No action.** The client metadata types are
  additive (`GraphqlClientMetadata` and its members, all non-exhaustive with
  constructors). No existing type, wire format or fingerprint changes.
- **Multi-page reads (#673). No action.** The pagination reference now states
  that each page is an independent read and why there is no snapshot token.

## 0.170.0 to 0.171.0: opt-in client error contract

Upgrade ORM and macros together and recompile entities. Without the new
settings, generated SDL, responses, operation catalogues and fingerprints are
unchanged. See [one vocabulary with the router](docs/reference/graphql-orm/error-codes.md#one-vocabulary-with-the-router).

- **Unsupported subscription selection code. No action.** Opt in with
  `DatabaseBuilder::subscription_selection_unsupported_code(true)` to refuse an
  unstreamable generated `Changed` selection with
  `SUBSCRIPTION_SELECTION_UNSUPPORTED` instead of `INVALID_INPUT`. Before
  enabling it, update clients that treat `INVALID_INPUT` on a stream as a
  selection refusal.
- **Mutation error outcome. No action.** Opt in with
  `DatabaseBuilder::mutation_error_outcome(true)` to add `extensions.outcome`
  (`refused`, `failed`, `committed` or `unknown`) to every generated mutation
  root error. Under it, a bulk write whose commit fails returns a top-level
  error instead of `success: false`; clients should read an absent `outcome`
  as `unknown`. An `outcome` set by a host callback is replaced while the
  setting is on.
- **Mutation result error codes. No action.** Add `mutation_error_codes` to an
  entity's `#[graphql_entity(...)]` to add a nullable `errorCode` to its
  single-row results and a code to its bulk filter refusals. Refresh pinned
  SDL and generated client types for that entity. Rust code that builds the
  entity's `…Result` with a struct literal must then add `error_code: None`;
  `ok` and `err` are unchanged.

## 0.169.0 to 0.170.0: input-object values on static schemas and bulk-write filter authority

Upgrade ORM and macros together and recompile entities. Generated SDL,
operation catalogues and fingerprints are unchanged.

- **Input-object values on generated `schema_builder` schemas. No action.**
  A request that sends a scalar, list or enum where an input object is
  expected (as a literal, a variable or a variable default, at any depth) is
  now refused as a whole before any resolver runs, with message and
  `extensions.code` `invalid_graphql_input`. It used to fail while that field
  resolved, with an uncoded async-graphql coercion message, after earlier
  fields had run. The check covers field arguments; directive arguments
  (`@include`, `@skip` and custom directives) are left to async-graphql.
  Spec-valid requests behave as before.
- **Client documents with a variable at a position the GraphQL rule does not
  allow. Action needed** only for clients that send such documents.
  async-graphql 7.2.1 never applies the rule "All Variable Usages Are
  Allowed" (its validator does not pass argument values on to it, in either
  `ValidationMode`), so such a request used to run whenever its value happened
  to coerce. Generated static schemas and runtime GraphQL schemas, whose
  guard uses the same checker, now refuse it before any resolver runs.
  Examples: a variable of another type, a nullable variable without a default
  at a required argument, a list of nullable items where the items must be
  non-null, and a nullable variable, or one that is `null` or omitted, as the
  member of a oneof input object. To spot affected documents, look for
  responses with `extensions.code` `invalid_graphql_input` and no data where
  the same document used to run; declare each variable with the type of the
  position it is used in. A variable that is not a list may still stand where
  a list is expected when the list's item type admits it, since execution
  coerces its value to a one-element list.
- **Schemas built by hand from generated roots. Action needed.** Such a
  schema does not get this check: generated roots do not install it
  themselves. Add
  `.extension(graphql_orm::graphql::input_validation::GeneratedInputValidation)`
  to the `Schema::build(..)` chain. Without it the schema keeps async-graphql's
  behaviour above.
- **Bulk-write filter authority. No action.** Generated `updateMany` and
  `deleteMany` keep authorizing every filter field with its read policy before
  any SQL, as they have since 0.129.0, and report a denial in the payload
  with the list query's message and code. This release adds SQLite and
  PostgreSQL tests and reference documentation. The repository helpers
  (`update_where`, `delete_where` and their bounded and `MutationContext`
  forms) still run host-built filters without field read checks; a host
  resolver that passes a client-supplied filter to one should call
  `authorize_read_fields` first.

## 0.167.0 to 0.169.0: SQL Server correctness and a client offset bound

Upgrade ORM and macros together. Generated SDL, operation catalogues and
fingerprints are unchanged.

- **Client page offsets. No action.** `DatabaseBuilder::max_page_offset(Some(n))`
  (or `Database::with_max_page_offset`) refuses a client page offset above `n`
  with `PAGE_LIMIT_EXCEEDED` on every backend, for generated list roots,
  to-many relation pages, search pages and custom resolvers that use
  `ClientPaginationConfig::resolve_client_page`. Without it offsets stay
  unbounded. Each backend scans the rows an offset skips, so public services
  should set a bound, for example `PaginationConfig::RECOMMENDED_MAX_OFFSET`
  (10,000), and page deeper with keyset cursors.
- **Search page limit refusal. No action**, unless clients of a service with
  `refuse_oversized_page_limit(true)` relied on a generated GraphQL search
  over a native SQLite or PostgreSQL index reducing an oversized
  `page.limit`: such a search is now refused with `PAGE_LIMIT_EXCEEDED`, as
  the other generated pages and the scan path already were since 0.164.0.
- **SQL Server `DECIMAL(38,38)`. No action.** A non-NULL value in a column
  declared with scale 38 used to panic inside the driver while the row was
  read. The statement now fails with `sqlx::Error::Decode` and its connection
  is closed. The panic hook still reports the driver's assertion; cast such a
  column in a view to read it.
- **SQL Server introspection. Action needed** only for hosts that read
  `introspect_mssql_schema` or diff it against a model. Tables now carry their
  ordinary and unique indexes, so a model without them plans `DropIndex`. A
  table without a primary key has an empty `primary_key`, `primary_keys` and
  `default_sort` instead of `[id]`.
- **SQL Server key strings. Action needed** only for hosts that compare
  `ColumnDef::sql_type` of SQL Server entities or render DDL from them. A
  `String` field that is a primary key, unique, a declared index or composite
  unique member, or a foreign-key source is now `NVARCHAR(450)` (indexable)
  instead of `NVARCHAR(MAX)`, and a Rust type with no mapping is
  `NVARCHAR(MAX)` instead of `TEXT`. Recompile entities. Reads and writes are
  unchanged. A plan against a live table now compares those columns with
  `NVARCHAR(450)`: a live `NVARCHAR(MAX)` column (which SQL Server cannot
  have indexed) plans an `AlterColumn` to `NVARCHAR(450)`, classified
  `Risky` because it changes the column type; a live column of another length
  plans one as before, with the new target.
- **SQL Server `ALTER COLUMN`. No action.** A rendered alteration to a
  character type is now an `EXEC sys.sp_executesql` batch that keeps the
  column's live collation, instead of a plain `ALTER COLUMN` that reset it to
  the database default. Review rendered plans with that in mind.
- **SQL Server restore marker. Action needed** only for hosts that created
  `dbo.__graphql_orm_restore_marker` by hand in a different shape:
  `install_restore_marker` now also requires the primary key to be exactly
  `marker_key` and the `CHECK (marker_key = 1)` constraint, as in the
  documented DDL. Recreate such a table (while no restore is in progress). A
  statement refused while a restore holds the lock now reports
  `RestoreInProgress` with an empty `restore_id` when the marker cannot then
  be read, where it used to report `RestoreStateUnavailable`.
- **SQL Server routing. No action.** A second routing redirect is refused with
  `sqlx::Error::Protocol` saying only one redirect is followed; the message
  used to be the driver's.

## ORM/macros 0.167.0: test-only, backend-agnostic macros unit tests

**No action.** Generated code, schemas and runtime behavior are unchanged. The
macros unit tests no longer assume the SQLite backend (#735).

## ORM/macros 0.166.0: guarded dependent deletes

**No action** for unchanged hosts. No data or schema migration is needed.
For the opt-in AI dependent-effect policy, implement the authenticated
executor's `execute_registered_with_effect_guard` method and attach its guard
to request data. The ORM checks the physical graph and locked row counts before
writes; mismatched or unknown effects refuse and excess bounds roll back.
Unsupported physical opt-out, bulk and unprovable ORM-managed paths refuse.

The opt-in epoch anchor now requires atomic `compare_exchange` and an exclusive
`lock_rotation` lease shared across processes through commit and finalization.
Existing unanchored hosts are unaffected.

## AI 0.145.0 to 0.146.0 and tool profiles 0.23.0 to 0.24.0: capability scale

Upgrade AI and tool profiles together. No SDL, schema or data migration, and
ORM/macros 0.166.0 provide transaction-bound effect verification. Details are in the
[AI migration guide](crates/graphql-orm-ai/MIGRATION.md#01450-to-01460-capability-scale)
and the
[tool profiles migration guide](crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0230-to-0240-capability-scale).

- **Delivery-mode selection. No action.** Existing hosts keep native deferred
  selection and their exact retained binding. Opt in with
  `AiCapabilityDeliveryLimits::prefer_fixed_broker_for_large_surfaces` to
  prefer the fixed broker above the eager limits; opting in requires rebinding.
- **Describe output. No action.** Fixed-broker `describe` returns repeated
  input types once under `planSchema.types`. Execute arguments and all
  fingerprints are unchanged.
- **Oversized generated roots. No action.** One oversized root is excluded
  and reported instead of failing its target; check
  `excluded_capabilities()` at startup.
- **Static tools behind the broker, epoch anchor, dependent-effect policy,
  strict query roots. No action.** All four are opt-in.

## 0.164.0 to 0.165.0: atomic restore, search reset and kept values on ignored denials

Upgrade ORM and macros together. Generated SDL, operation catalogues and
fingerprints are unchanged.

- **Upsert with an ignored field-write denial. Action needed** only for hosts
  that return `true` from `FieldPolicy::ignore_denied_field_write` and relied
  on a denied optional field being cleared. A GraphQL upsert that resolves to
  an existing row now leaves the denied column out of the conflict update, so
  its stored value is kept; it used to be written as `NULL`. This applies to
  fields with a declared `write_policy` and to key-less optional fields, on
  SQLite, PostgreSQL and SQL Server. An upsert that inserts, updates, bulk
  updates and required fields are unchanged. To clear such a field, allow the
  write in `can_write_field`. `MutationEvent::changes` of that upsert no
  longer lists the column. Recompile entities to pick up the generated code.
- **Snapshot restore is one transaction. No action.** On PostgreSQL and SQLite
  `restore_backup_rows` (and the backup adapter's `restore_full`) now commits
  all tables together or not at all. A failed restore no longer needs the
  target cleared before a retry. Row-hash validation runs before the commit; a
  mismatch used to be reported after the table was already committed. Very
  large restores hold one transaction for their whole duration: size the
  PostgreSQL `statement_timeout` and `idle_in_transaction_session_timeout` of
  the restoring role accordingly.
- **Restore resets runtime search. Action needed** only for hosts that restore
  the tables of searchable runtime collections with `restore_backup_rows`:
  the restore leaves each such index `building`, so run
  `backfill_runtime_search` for those collections before serving search.
  Hosts that import runtime rows another way should call the new
  `SchemaManager::reset_runtime_search` afterwards.
- **SQL Server infrastructure. Action needed** for every MSSQL host.
  As schema owner, run `MssqlPool::install_restore_marker()` during schema
  installation, before runtime work. It creates the fixed
  `dbo.__graphql_orm_restore_marker` table without clearing existing rows.
  Grant the runtime role `SELECT` on that table; the restore role also needs
  `INSERT` and `DELETE`. `install_restore_marker` needs an external-writable
  pool, is idempotent, and is safe to run from several replicas at once. A
  missing or unreadable table means restore state unavailable and fails
  closed, refusing every statement with an error carrying the new
  `RestoreStateUnavailable` (`RestoreStateUnavailable::from_error`), not
  `RestoreInProgress`. Its `reason` is `MarkerNotInstalled` (call
  `MssqlPool::install_restore_marker()` or run the DDL below),
  `PermissionDenied` (grant the runtime role `SELECT`), `ConnectionFailed`
  (the database could not be reached; retry, no marker fix needed) or `Other`
  (for example a table of the wrong shape). The message names the fix and never
  holds SQL text; the cause is its `source()`. Only a real restore in progress,
  or a stale marker row, reports `RestoreInProgress`. Every SQL Server ORM
  transaction and autocommit statement now takes a shared application lock
  (`sp_getapplock`, resource `graphql_orm_restore`) in the batch that begins
  it, and checks for a restore marker. Transactions and autocommit reads pay
  no extra round trip; an autocommit write (a raw statement outside a
  transaction) pays one short batch to release the lock. `sp_getapplock` is
  granted to `public`. Raw
  statements sent through the ORM run inside that wrapper batch; a statement
  that must be alone in its batch (`CREATE VIEW`, `CREATE PROCEDURE`,
  `CREATE TRIGGER` and similar) is sent unwrapped.
- **Restoring a SQL Server database. Action needed** to get the exclusion:
  call `Database::begin_restore(restore_id, wait)`, run the restore's
  statements through the returned `MssqlRestore` guard (`execute`,
  `fetch_rows`), then `finish()`. Statements a host runs on its own
  connections are not covered by the lock. While the restore runs, and after
  a restore whose process died, ORM work fails with an error carrying
  `RestoreInProgress` (`RestoreInProgress::from_error`); after a crash, call
  `Database::resume_restore(restore_id, wait)`, complete the restore or
  remove its partial rows through the guard, and `finish()`. The marker must
  exist before runtime work begins; it is never
  created lazily by a restore. For SQL-only schema installation use:
  `CREATE TABLE dbo.__graphql_orm_restore_marker (marker_key TINYINT NOT NULL PRIMARY KEY CHECK (marker_key = 1), restore_id NVARCHAR(200) NOT NULL, started_at BIGINT NOT NULL)`.
  Then `GRANT SELECT ON OBJECT::dbo.__graphql_orm_restore_marker TO [runtime_role]`.
  If upgrading an unreleased build with an unqualified marker, quiesce all
  access and reconcile any old marker into the canonical table before restarting;
  do not clear a stale marker until its partial restore has been recovered.
- Backup users also upgrade to
  [backup 0.26.0](crates/graphql-orm-backup/MIGRATION.md#to-0260-host-held-snapshot-records).

## 0.163.0 to 0.164.0: page limits, 64-bit identities, cursor keys and subscription lag

Upgrade runtime and macros together. No schema or data migration is needed.
Generated SDL, operation catalogues and fingerprints are unchanged unless you
turn on one of the new settings.

- **Subscription lag ends on the authority tick. Action needed** only if a
  client or test expects the end at once. A generated `Changed` stream or a
  runtime live stream whose receiver fell behind used to end immediately with
  `SUBSCRIPTION_CONTINUITY_LOST`. It now stops delivering and ends on its next
  jittered authority tick, up to one recheck period later (30 to 33 seconds by
  default; `Database::with_subscription_authority_recheck_interval`, 1 to 300
  seconds). At the tick a subscriber whose authority is gone ends with
  `FORBIDDEN` (generated) or `authorization_denied` (runtime); any other ends
  with `SUBSCRIPTION_CONTINUITY_LOST` as before. Clients still resubscribe and
  refetch. A runtime live client must now treat `authorization_denied` as a
  terminal frame. Source closure, host continuity signals and schema-revision
  changes still end at once.
- **Runtime cursor keys that are too long. Action needed** only if you match
  those codes. A runtime page whose row has order values too long for a cursor
  used to fail through runtime GraphQL with `invalid_request` (above
  `max_cursor_bytes`) or `invalid_cursor` (above the cursor protection bounds),
  and a host `RuntimeRelationError::code()` returned `InvalidRequest`. Runtime
  GraphQL now returns `cursor_key_too_large`. Host `RuntimeQueryError` and
  `RuntimeRelationError` both return `ResourceLimit` with
  `detail() == Some("cursor_key_too_large")`; match that pair instead of
  `invalid_request`, `invalid_cursor` or `InvalidRequest`. The public enums
  and existing `PaginationConfig` struct literals remain source-compatible.
  Dedicated enum variants (and any `#[non_exhaustive]` change) belong to
  `next/breaking`, in `breaking/orm-contract`.
- **Refusing oversized page limits. No action.** Off by default. To let a
  client tell a reduced page from a last page, set
  `DatabaseBuilder::refuse_oversized_page_limit(true)`: an explicit GraphQL
  page limit above the maximum then fails with `PAGE_LIMIT_EXCEEDED`. So does
  a Rust `EntityQuery::paginate(page)` connection read (`fetch_connection`,
  `fetch_connection_with_auth`, `fetch_connection_selected_with_auth`), which
  is no longer reduced.
- **Declared maximum page limit. No action.** Optional
  `schema_roots!(max_page_limit: N)` publishes `N` in the semantic catalogue
  and the complexity estimate and refuses a `Database` configured differently.
  Declaring a maximum other than 100 changes the semantic catalogue and so its
  fingerprint.
- **Host-side reads above the page maximum. No action.** Repository and
  transaction builders have been exact or refused since 0.128.0;
  `with_max_limit(n)` gives one read its own maximum. The keyset helpers still
  reduce an oversized limit; `EntityQuery::with_max_limit(n)` now applies to
  them, and a handle with a raised maximum works as before. See
  [page size](docs/reference/graphql-orm/pagination-migration.md#page-size-reduced-by-default-refused-on-request).
  The next breaking release turns the remaining silent reduction into an error.
- **64-bit identities as strings. No action.** Off by default.
  `RuntimeGraphqlOptions::with_int64_identity_strings()` types runtime
  `RecordVersion` and integer live keys as `RuntimeInt64` strings. It changes
  the SDL and fingerprints. The next breaking release makes it the default.
- **Router nested directives (changelog correction). No action** in code. The
  router has never enforced SDL `@authenticated` or `@requiresScopes` on
  nested fields, contrary to how the 0.18.0 changelog read. Keep
  `auth = "required"` and policies on every entity a join can reach; do not
  rely on a router rule on the parent query. Enforcement is tracked in
  [#729](https://github.com/Dastari/graphql-orm/issues/729).
- **Keyset cursor documentation. No action.** Static keyset cursors were never
  tamper-evident; the documentation now says so. Do not treat a cursor as
  proof of anything: authorization is applied to every page.

## 0.159.0 to 0.163.0: wrapper object compile cost

- **Hand-emitted wrapper objects.** No action. Upgrade ORM and macros
  together. The generated edge, connection, mutation result, change event,
  bulk delete and bulk update result, and authorized scan page types no longer
  derive `async_graphql::SimpleObject`; the macros emit the equivalent output
  impls. Generated SDL, operation and semantic catalogues and fingerprints are
  byte-identical, and the types keep their fields, derives other than
  `SimpleObject`, and `async fn` field getters. The new hidden
  `graphql_orm::graphql::wrapper_object` module is for generated code only.

## 0.162.0: context-bound authorized pages

**No action.** Upgrade ORM and macros together. This release only adds API:
generated pagination, `EntityQuery::fetch_authorized_scan`,
`AuthorizedScanConfig` and every existing cursor are unchanged, and no schema,
data or generated SDL changes.

To adopt the new API in a handwritten resolver, a host:

1. generates a random 32-byte secret owned by the service, stores it in the
   service's encrypted settings, and installs it with
   `Database::with_authorized_page_config(AuthorizedPageConfig::new(AuthorizedPageKeys::new(key_id, key)?, batch_size, max_scanned_rows)?)`
   on every replica. Never derive the key from a provider credential or a
   client value;
2. builds an `AuthorizedPageBinding` from server state on every request and
   calls `EntityQuery::fetch_authorized_page` with
   `AuthorizedPageRequest::new(binding).after(after).limit(limit)`.

See [context-bound authorized pages](docs/reference/graphql-orm/pagination-migration.md#context-bound-authorized-pages-for-handwritten-resolvers-01620)
for the binding, bounds, errors and key rotation.

## 0.158.0 to 0.159.0: PostgreSQL table-name case

Upgrade ORM and macros together. Static PostgreSQL table references now agree
with the historical `CREATE TABLE` rendering: a bare, non-reserved component
of `table = "MixedNotes"` resolves to `mixednotes`. Quoted table references in
indexes and DML fold the component before quoting it. Introspection resolves
each declared path with the same SQL semantics and reports the physical table
under its declared name, so an unchanged entity plans no migration.

Quoting every declaration verbatim would redirect an existing folded install
to a different, case-sensitive table. This release keeps the existing table,
declared metadata, generated constants, search-helper digests and search
metadata identities. Lower-case names keep their existing statement rendering.
Already delimited components and names that require quoting retain their
previous spelling; SQLite and SQL Server are unchanged. No table rename or
data copy is required. Recompile entities to use the corrected generated DML.
Generated GraphQL names are unchanged.

Bare declarations remain confined to `current_schema()` during planning; a
same-named table later in `search_path` is not adopted or changed. Qualified
paths may name another schema. Two PostgreSQL declarations that resolve to
one identifier are refused before DDL with `TableIdentifierConflict`
(`TableIdentifierConflict::from_error`), even without search indexes. Owned
planning uses its existing `TargetCollision` diagnostic.
Dependent-delete ownership checks use resolved catalog names while preserving
declared metadata. PostgreSQL users of the optional backup adapter should also
upgrade to [backup 0.23.0](crates/graphql-orm-backup/MIGRATION.md#to-0230-postgresql-mixed-case-table-restore).

## 0.157.0 to 0.158.0: runtime budget, search helper names and typed refusals

Upgrade runtime and macros together. Generated SDL, operation catalogues and
fingerprints are unchanged. One entry needs action, and only from hosts with a
searchable base table whose name is longer than 42 bytes or ends in `_` and 16
lowercase hexadecimal digits.

- **Search helper table names (breaking for unusual base table names).**
  `search_table_name(table)` is now at most 63 bytes, PostgreSQL's identifier
  limit, and distinct base tables no longer share a helper name unless their
  sanitized names are equal.
  - **Unchanged:** a base table name of up to 42 bytes that does not end in
    `_` and 16 lowercase hexadecimal digits keeps
    `__graphql_orm_search_<table>`. Its installed search table keeps working
    with no step.
  - **Renamed:** every other base table gets a digest name, up to 46 bytes of
    `__graphql_orm_search_<table>`, then `_` and 16 hexadecimal digits of the
    SHA-256 of the whole base table name. This covers base table names longer
    than 42 bytes, and shorter ones such as `events_2026111512345678` or
    `x_0123456789abcdef`, whose plain helper name could otherwise equal the
    digest name of a long table. Digits alone count as hexadecimal.
  - To check a database, list the searchable base tables and compare each
    installed helper table with the new name:
    `SELECT table_name FROM __graphql_orm_search_metadata`, then call
    `graphql_orm::graphql::orm::search_table_name` for each. Only the names
    that differ need the step below.
  - PostgreSQL stored the helper table of a long base table under the first
    63 bytes of the old name, and that of a short digest-like base table under
    its plain name. Rename it once, as its owner, before serving with this
    release:
    `ALTER TABLE "<old helper name>" RENAME TO "<new name>"`.
    For an entity with row-level security, the base table's search delete
    trigger stores the helper table's name and the helper table's policy
    names are derived from it. After the rename, apply the schema target's
    row-level security again, which recreates the trigger and creates the
    policies under their new names, and run `validate_target`; drop the
    policies left under the old names.
  - SQLite hosts that use the fallback search table (not FTS5) for such a base
    table rename `__graphql_orm_search_<table>` in the same way. FTS5 tables
    (`__graphql_orm_fts_<table>`) keep their names.
  - Two searchable tables that agree in their first 42 bytes could not both be
    indexed on PostgreSQL before; both can be now.
- **Search helper table conflicts are refused up front.** Planning or applying
  a migration that creates a search index now fails before any statement when
  the helper table name is taken: by another base table of the same target
  or plan (two base tables whose sanitized names are equal, such as
  `alias-notes` and `alias_notes`, still share a helper name), or by an
  existing table that the search metadata does not record for this base
  table. An existing table whose name differs only in case counts: SQLite
  ignores ASCII case in table names, and PostgreSQL folds the unquoted helper
  name to lower case. Static planning and apply return `SearchHelperTableConflict`
  (`SearchHelperTableConflict::from_error(&error)`); runtime migrations report
  `TargetCollision` with the helper table as the diagnostic's subject. These
  migrations failed before as well, part-way, with the database's own error.
  A host that created a table under a helper name itself must rename it.
- **Runtime GraphQL response budget.** Nothing to change. A request's layers
  are all read before any host projector runs, where a parent layer's
  projector used to run before its child layers were read. A projector that
  counts its calls is called the same number of times for a served response,
  and is not called at all when the stored fields and structure alone exceed
  `max_response_bytes`.
- **Runtime relation layers on SQLite.** A layer that binds more than 999
  values runs as several statements instead of one; a host that counts
  statements per layer sees more of them for such a layer. One parent group
  that alone binds more than 999 values, which takes a filter of 999 values
  or raised query limits, is refused with `resource_limit` before any
  statement runs. On a SQLite build that accepts more variables such a
  request was served before; reduce the filter, or split it across requests.
- **Typed refusals.** Nothing to change. Code that expected a panic from a
  poisoned request error buffer now receives `INTERNAL_ERROR`.
- **Tests under two backends.** Twelve test targets and one example that
  generate code for a single backend are now compiled only when exactly one
  of `sqlite` and `postgres` is enabled. No CI lane or documented command
  enabled both for them.

## 0.156.0 to 0.157.0: migrations, change journal and retention

Upgrade runtime and macros together. Generated SDL, operation catalogues and
fingerprints are unchanged. The first entry is breaking for hosts that export
the change journal and needs one schema step.

- **Change journal export (breaking).** Journal entries are now ordered by a
  `seq` column that the database assigns; ids are random and never ordered
  entries, so an incremental export could skip or repeat them.
  - Replace `ChangeWindow { after_snapshot_id, until }` with
    `ChangeWindow { after_sequence, until }`, and store the `sequence` of the
    last `BackupChange` an export returns as the next `after_sequence`.
    `BackupChange` has the new `sequence` field; update struct literals.
  - Add the column once, as the role that owns the journal: call
    `ensure_change_journal_recorder` (or `ensure_change_journal_table`), or on
    PostgreSQL apply the schema target. Existing entries are numbered by
    `changed_at` and then by storage order. SQLite rebuilds the journal table
    in one transaction, which a failure or a cancelled call rolls back. The
    rebuild needs the table name `__graphql_orm_change_log_sequenced` for its
    duration; if any object already has that name the call changes nothing and
    fails with an error `ChangeJournalUpgradeConflict::from_error` recognises
    (rename or remove that object, then call again); PostgreSQL adds an identity column under an `ACCESS
    EXCLUSIVE` lock, which rewrites the journal. Until this has run,
    `export_changes` fails rather than ordering by id. A PostgreSQL role that
    does not own the journal cannot add the column, and the call then leaves
    the journal unchanged.
  - A position saved from an earlier export is an entry id and cannot be
    converted. Take a full backup after upgrading and start incremental exports
    from the position the first new export returns.
  - A `BackupChange` serialized by an earlier release deserializes with
    `sequence: 0`, which is never a journal position. A serialized
    `ChangeWindow` from an earlier release deserializes with
    `after_sequence: None`, which exports from the beginning of the journal.
  - Run PostgreSQL exports on the primary. A standby cannot see the primary's
    open write transactions, so `export_changes` refuses to run on one.
  - `until` now ends the export at the first entry recorded later. It used to
    leave such entries out while returning later-positioned ones.
  - On PostgreSQL an export waits for journaled write transactions that were
    open when it started, for up to 30 seconds, and otherwise fails with an
    error `ChangeExportTimedOut::from_error` recognises, having exported
    nothing. Retry it; use `export_changes_with_wait` to choose the limit. A
    long-open write transaction, or an unresolved prepared transaction that
    journaled a write, delays exports. The export role still needs only
    `SELECT` on the journal.
- **PostgreSQL type aliases.** No action. A model that declares `varchar(50)`,
  `int`, `decimal(10,2)`, `timestamptz` or another alias no longer plans an
  `AlterColumn` against the name PostgreSQL reports. Hosts that worked around
  this by declaring `character varying(n)` can keep doing so. A stored plan
  that contains such spurious steps should be planned again.
- **PostgreSQL foreign keys across a paired widening.** No action. When both
  members of a foreign key widen within one base type, the plan now holds two
  `AlterColumn` steps and no `DropForeignKey`/`AddForeignKey` pair.
- **Schema-qualified PostgreSQL tables.** No action for hosts that could not
  re-plan such targets. The `source_schema_hash` of a plan for a target with
  schema-qualified tables now covers those tables, so
  `ApplyOptions::expected_current_schema_hash` values recorded for such
  targets change once. A schema-qualified table that leaves the target is not
  dropped by a plan; drop it with explicit SQL. A custom
  `IntrospectionBackend` needs no change: `introspect_schema_including` has a
  default implementation.
- **SQLite key removal.** No action. A plan that removes a child's foreign key
  together with the parent's composite UNIQUE key it referenced now applies in
  one step; the two-plan workaround still works.
- **PostgreSQL inserts and retention under row-level security.** No action.
  Inserts into entities whose row-level security has no `UPDATE` policy, and
  `RetentionContext::purge`, work again. Their reads no longer lock rows:
  the created row is already locked by its own transaction, and a retention
  transaction is serializable and refuses a purge whose deleted row count
  differs from the count it selected.
## 0.155.0 to 0.156.0: queries, filters and relation loading

Upgrade runtime and macros together. No schema or data migration is needed.
Generated SDL, operation catalogues and fingerprints are unchanged.

- **Nested relation order (behaviour change).** A to-many relation field
  selected without `orderBy` now returns each parent's rows in the target
  entity's `default_sort` whether or not the relation is batched; the primary
  key is the final tie-break. The batched path used to ignore `default_sort`
  and order by primary key. Clients that relied on primary-key order for an
  entity whose `default_sort` is something else should pass an explicit
  `orderBy`. A target without `default_sort` orders by its primary key, as
  before. Hand-built `CompositeRelationQueryKey` and `RelationQueryKey` values
  with empty `sorts` get the same default.
- **Filter operand limits (breaking for clients).** `inList` and `notIn` on
  `StringFilter`, `IntFilter`, `UuidFilter` and `BytesFilter` accept at most
  `MAX_FILTER_LIST_OPERANDS` (1,000) operands each. `contains`, `startsWith`,
  `endsWith` and `similar` accept at most `MAX_FILTER_PATTERN_LENGTH` (1,000)
  UTF-16 code units. Above either limit the request fails with
  `INVALID_INPUT`; a Rust query built with such a filter fails the same way
  when it is fetched. Split a longer list into several requests, or filter on
  a relation or range instead. `eq` and `ne` operands are not limited.
- **Relation targets.** Delete hand-written `BatchLoadEntity` implementations
  that exist only to satisfy generated relations, or keep them: both compile.
  Code that names the bound of `RelationLoader`'s relation-key loaders should
  use `RelationTarget<B>`. `scan_authorized_relation` takes the same bound.
- **Isolated batch outcomes.** Generated resolvers call
  `load_one(IsolatedLoad(key))` on the registered `DataLoader`. A host that
  replaces the generated `DataLoader<RelationLoader<T, B>>` or
  `DataLoader<FederationKeyLoader<T, B>>` with its own instance of the same
  type needs no change. Host code that calls the loaders directly may keep the
  plain keys (one error fails the call) or switch to `IsolatedLoad`.
- **Trusted SQL fragments (behaviour change).** In a fragment passed to
  `where_values`, `FilterExpression::trusted_fragment` or
  `SqlDialect::normalize_sql`, only `?`, `$<digits>` and `@p<digits>` are
  placeholders. A bare `$` or `@p` used to be rewritten as one on PostgreSQL
  and SQL Server; write `?` instead. Placeholder-like text inside a comment or
  a PostgreSQL dollar-quoted string is now left alone, and on PostgreSQL
  `[...]` is an array subscript whose contents are scanned. Use
  `count_placeholders_for(backend, sql)` when the fragment is not written for
  the default backend.
- **Keyset predicate text.** `render_keyset_after` wraps its result in
  parentheses. Generated code is unaffected; a host that compares the text
  should expect the extra pair.
- **Relation key equality.** `CompositeRelationQueryKey` and
  `RelationQueryKey` are equal only when their `filter`, `sorts` and
  `pagination` are equal too. Generated keys already derive their signatures
  from those values.
- **SQL Server named instances.** `server=host\INSTANCE` without a port now
  asks SQL Server Browser on UDP 1434 for the instance's TCP port. The host
  must allow that request. With a port (`server=host\INSTANCE,1500`) the
  connection is direct and the instance name is ignored, as before.

## 0.152.0 to 0.155.0: runtime GraphQL guard and row-level security

Upgrade runtime and macros together. No schema or data migration is needed.
Generated SDL, operation catalogues and fingerprints are unchanged. Only runtime
GraphQL compositions (`runtime-graphql`) change behaviour.

**Breaking: PostgreSQL RLS tables need a `DbAuthContext`.** A runtime query,
`node` lookup, mutation or live subscription registration whose module includes
a table with row-level security enabled now fails with
`authorization_misconfigured` unless the request carries a `DbAuthContext`
(`RuntimeGraphqlRequest::new(.., Some(auth), ..)`). The check reads
`pg_class.relrowsecurity` for the module's collection, link and search tables,
and for mutations the tables of verified incoming dependencies, so RLS enabled
outside the ORM counts. It is per module: a module that mixes RLS and non-RLS
tables needs the context for all of its roots. Pass a `DbAuthContext` on every
request (an anonymous one where no principal exists), put a trusted internal
schema's requests under `SystemAccess::new("<name>")` in the request data, or
keep the old behaviour with `AuthorizationMode::LegacyPermissive` on the
composer's `Database`. A live subscription registered without context is
checked again in each event's read transactions (which lock the tables they
read `IN ACCESS SHARE MODE`, waiting at most two seconds, before checking and
reading them) and immediately before each delivery, and ends with
`authorization_misconfigured` once RLS is enabled on its module's tables or a
lock times out: one lock statement and one catalog query per read transaction,
and one catalog query per 256 module tables per delivered event, for such
subscriptions on PostgreSQL only. SQLite and other backends are
unaffected.

**Serve runtime queries and mutations with `Schema::execute`.** Over
`execute_stream` a query or mutation is always refused: when the schema has a
subscription root, every runtime query and mutation root, including
`RuntimeHostField` roots, refuses with `request_not_prepared`; without one,
async-graphql refuses the request with its own uncoded message. ORM roots
already failed there (with an error naming an internal type); host roots ran
without the operation-assurance pre-pass and now refuse too. Route queries and
mutations of a streaming transport through `Schema::execute`; live
subscriptions keep using `execute_stream`.

**Variable defaults apply to `@skip`/`@include`.** Each omitted variable's
operation default (or `null` for an omitted nullable variable without one) is
written into the request before validation. `query($v: Boolean = true)` sent
without variables now skips `@skip(if: $v)` selections and includes
`@include(if: $v)` selections, as GraphQL specifies. Clients that relied on
async-graphql's earlier raw-variable evaluation should pass the variable
explicitly. An explicit `null` directive condition is refused with
`invalid_graphql_input`.

**Breaking: host arguments are validated with the resolved values.** A runtime
scalar outside its input bounds in a literal next to an omitted variable, a
non-object value for an input object, or a missing non-null value is refused
with `invalid_graphql_input` before any resolver runs; such requests previously
reached host resolvers. `RuntimeGraphqlComposer::finish` returns
`invalid_composition` for an argument default that is not a valid value of its
type, on a `RuntimeHostField`, a type added with `register` or a host
`subscription_root`. Fix the default; for runtime scalars it must satisfy the
same bounds as request input.

**Other fixes.** Link mutations whose `link_target_visibility` predicate filters
through a relation now run. PostgreSQL `timestamptz` values `infinity`,
`-infinity` and years past 262143 decode as an `InvalidValue` record error
instead of panicking; runtime GraphQL reports it as a failed read. A page that
repeats one projected value is charged for every copy against
`max_response_bytes`, so a budget that admitted it before may now return
`cost_exceeded`.

## 0.151.0 to 0.152.0: batched row-security probe

Upgrade ORM and macros together. No data migration is needed. The new optional
backend method `RlsIntrospectionBackend::probe_row_security` preserves path order
and duplicates. Its default returns unknown entries, so existing backend
implementations remain conservative. Only a complete list of `Some(false)`
values excludes backend row security; errors, missing entries and `None` never do.
An inactive result does not prove a relation exists or that an ORM row policy
permits reads. PostgreSQL uses catalog-qualified functions and operators even
when an untrusted schema precedes `pg_catalog` on the search path. SQLite reports
inactive security without catalog lookups.
See the [AI migration guide](crates/graphql-orm-ai/MIGRATION.md#01420-to-01430-runtime-and-provider-bug-batch)
when upgrading AI to 0.143.0.

## 0.149.0 to 0.151.0: SQL Server correctness

Upgrade runtime and macros together. No schema or data migration is needed.
Generated SDL, operation catalogues and fingerprints are unchanged. Every
change applies to the `mssql` backend only, except where it says "all
backends". The entries marked "breaking" need host changes.

- **Errors (breaking).** An error SQL Server reports is now `sqlx::Error::Database`
  holding `graphql_orm::db::mssql::MssqlServerError`; it was
  `sqlx::Error::Protocol` with the driver's text. Code that matched on
  `Protocol` or searched the message for an error number should use
  `as_database_error()` with `code()`, `kind()`, or a downcast to
  `MssqlServerError::number()`. The message no longer names the server, the
  procedure or the line. I/O and TLS failures are `sqlx::Error::Io` and
  `sqlx::Error::Tls`. Unique (2627, 2601), foreign-key and check (547)
  violations now reach GraphQL clients as `CONSTRAINT_VIOLATION` instead of
  `INTERNAL_ERROR`.
- **Retries.** A transaction is reported as retryable for errors 1205, 1222,
  3960, 41301, 41302, 41305, 41325, 41839, 40501, 40197 and 40613, matched by
  number. It was any error whose text contained `1205`, `3960` or `40501`.
- **Transactions.** When a statement fails inside `Database::transaction` or
  `transaction_with_auth` (any backend), the callback's error is returned even
  if the rollback fails; the rollback failure is logged through `tracing`.
  On SQL Server the callback's error used to be replaced by `INTERNAL_ERROR`
  ("transaction is no longer active"). After a statement the server refused,
  the transaction keeps its connection, refuses further statements and the
  commit, and rolls back normally.
- **Dates (breaking).** A `datetime2`, `datetime` or `smalldatetime` column mapped to
  `String` reads as RFC 3339 in UTC, `2026-11-09T12:34:56Z`; it was
  `2026-11-09 12:34:56`. A `datetimeoffset` column, which used to fail to
  decode, reads with its offset. Clients and host code that parsed the old
  text must accept RFC 3339. A fraction of the legacy `datetime` type reads
  as the millisecond SQL Server shows (`.997`). `date` and `time` values are
  unchanged, and values are still bound as text.
- **Decimals.** A `DECIMAL` value with more than 28 decimal places or a
  mantissa above 96 bits is a column decode error; it used to panic. One
  panic remains: a non-NULL value in a column declared with scale 38
  (`DECIMAL(38,38)`) panics inside the driver while the row is read.
- **Pagination.** `limit: 0` returns an empty page; SQL Server used to reject
  the statement. Offsets are not capped.
- **Aggregates and relation keys.** Group keys and text `MIN`/`MAX` render
  without loss: floats with 17 significant digits, date and time types as
  ISO 8601, text without the 4,000-character cut. A grouped `datetime` key
  that read `Nov  9 2026 12:34PM` now reads `2026-11-09T12:34:56`. Float
  relation keys match their parents on every backend, and string relation
  keys longer than 4,000 characters are no longer cut.
- **Batches (all backends).** A relation, Federation key or single-column
  batch whose bound values would exceed the backend's limit (2,000 on SQL
  Server, 32,000 elsewhere) runs as several statements. Results are
  unchanged; `query_count` is higher for such a batch. A request whose own
  filter and sort values leave no room for a single key fails with
  `INVALID_INPUT`; on SQL Server it used to fail at the server.
- **Upsert.** The rendered SQL Server upsert (`render_upsert_sql`,
  `build_upsert_sql`) opens and commits its own transaction when none is open
  and stops at a failed update. It must stay a batch of its own.
- **DDL text.** Rendered SQL Server plans spell `DeletePolicy::Restrict` as
  `ON DELETE NO ACTION`, wrap each composite-unique drop in
  `EXEC sys.sp_executesql` so a plan can run as one batch, add columns with
  `ALTER TABLE ... ADD`, and state `NULL` or `NOT NULL` in `ALTER COLUMN`.
  Introspection reports `decimal`, `numeric`, `varchar`, `char`, `nchar`,
  `binary` and `varbinary` types with their length or precision, reads
  foreign keys with their delete action, and keeps a `.` inside a table
  name. A plan diffed against an introspected SQL Server schema no longer
  reports those columns as changed, and now reports foreign keys the model
  does not declare as drops. Ordinary indexes are still not read.
- **`default_sort`.** An explicit SQL Server `default_sort` without
  whitespace, such as `"a,b"`, orders by `[a], [b]`. It used to render the
  single identifier `[a,b]` and fail at run time.
- **`LIKE` patterns (all backends).** `escape_like_pattern` and the
  `contains`, `startsWith` and `endsWith` filters also escape `[`. On SQL
  Server `contains: "[draft]"` used to match any one of those letters. SQLite
  and PostgreSQL results are unchanged.
- **Connections.** The pool and the notification connection follow one
  routing redirect (Azure SQL's Redirect connection policy).
- **Notifications (breaking).** `MssqlQueryNotificationConnection::receive` is
  at-least-once and hosts must be idempotent. It returns a message while the
  transaction that received it is still open; the receive is committed at the
  start of the next `receive` or `register`, by the new `acknowledge()`, or
  by the new `close()`. It used to commit before returning, so a failure
  between the two batches lost the message. What a host must change:
  - Call `close()` (or `acknowledge()`) before dropping a connection after a
    handled message, including the reconnect of a re-arm loop. A message
    that is never acknowledged is delivered again.
  - Until it is acknowledged, a message's conversation group stays locked
    for other receivers. Call `acknowledge()` after handling a message when
    the next `receive` does not follow promptly.
  - Keep the connection value after an error or a cancelled call; it opens a
    new session by itself. `uncertain_acknowledgements()` counts
    acknowledgements whose outcome is unknown.
  - SQL Server disables a queue after five consecutive rolled-back receives
    (poison-message handling). Unacknowledged drops, crashes, failed
    acknowledgements and cancelled receives of a waiting message each count,
    so a receive-and-reconnect loop that never acknowledges disables a
    healthy queue. Re-enable it with `ALTER QUEUE ... WITH STATUS = ON`, or
    create the queue with `POISON_MESSAGE_HANDLING (STATUS = OFF)` if endless
    redelivery is acceptable.

## 0.147.0 to 0.149.0: host-only generated input contracts

Upgrade ORM/macros together to 0.149.0 and operation catalogue to 0.8.0.
`GraphqlEntitySemanticMetadata` gains `generated_input_members`. Macros and
runtime producers supply the exact input identity, member, type and required
flag for generated members that remain undisclosed, including configured
relation-count ordering aliases and entity-level order expressions. Handwritten struct
literals initialize this field with `Vec::new()` unless the host supplies a
producer contract. This is a breaking Rust struct-literal change.

The sidecar is host-only in-memory data: serde serialization/deserialization,
SDL and router-protocol extensions omit it, and Debug formatting redacts its
contents. It is not serialized anywhere. Entity and catalogue equality also exclude
these contracts and compare public metadata. A JSON or extension round trip
therefore remains equal, with the same fingerprint and an empty sidecar.
Missing producer contracts for unreadable generated members return a host
configuration error during capability compilation. A catalogue containing only
readable generated members continues to compile after the round trip. Hosts using public JSON/extension
payloads for AI compilation must reattach the producer's sidecar (for example,
from `Entity::graphql_semantic_metadata()`) after deserialization. The entire
catalogue is a trusted host assertion; its public fields and Deserialize
implementation do not prove resolver behavior.

Existing SDL, operation catalogue bytes and operation fingerprints are
unchanged. Public semantic catalogue bytes and semantic fingerprints are
also unchanged: the host-only sidecar is excluded from the canonical public
encoding and fingerprint. No persistent schema or data migration is needed. The hidden-member contract
cannot represent a non-null member with a default: its required flag must be
the inverse of outer nullability. Current generators emit no such hidden member.

Tool profiles 0.23.0 retains readable input members while keeping these
producer members closed. A required undisclosed member omits only the affected
capability; query, mutation and subscription catalogues return its input/member
coordinates through host-only `diagnostics()`. Do not log or send these
coordinates to a model, and do not declare undisclosed generated members with
`AiCustomInputDisclosure`. Provide their values through a host-authored path.
Generated input shape drift returns a host configuration error naming the type
and first mismatching member; rebuild matching producer metadata and SDL.

## Operation catalogue 0.8.0 (breaking): generated catalogue trust boundary

`GraphqlEntitySemanticMetadata` adds the public `generated_input_members`
field; existing struct literals must add it. ORM, tool-profiles and AI select
catalogue 0.8.0 through their workspace requirements (AI also declares it
directly). The router and router-protocol crates neither depend on the catalogue
nor re-export its structs. Their generic descriptor extension can carry its
public JSON payload; that encoding excludes the host-only sidecar.

`GraphqlSemanticOperationDescriptor::generated` asserts that the resolver is
the ORM generated resolver. Generated reach also follows relationship arguments
and entity metadata. A custom root reusing a real generated input receives that
entity's generated disclosure even when its resolver interprets members
differently. Input shape checks limit disclosure, not resolver interpretation.

## 0.144.0 to 0.147.0: write paths, hooks and authority

Upgrade runtime and macros together. No schema or data migration is needed.
Generated SDL, operation catalogues and fingerprints are unchanged.

**Breaking: `Entity::insert` with a bare pool takes the authorized path.** The
generated repository helper `Entity::insert(provider, input)` accepts any
`PoolProvider`. Called with a `Database` it always ran entity, row and field
policy, the write transform, mutation hooks and the written-row check. Called
with a bare pool (`Entity::insert(&pool, input)` or
`Entity::insert(db.pool(), input)`) it ran a raw `INSERT` with none of them,
outside a transaction. It now behaves as the same call on a default handle
over that pool (`Database::new(pool)`; for a SQL Server pool opened for entity
writes, the handle `connect_ado_external_writable` returns), with nothing
installed:

| Entity | Before | Now |
| --- | --- | --- |
| no `write_policy`, no field `write_policy` | raw `INSERT` | inserted through the generated path, in a transaction; result unchanged |
| declares a `write_policy`, or a field with one | raw `INSERT` | `AUTHORIZATION_MISCONFIGURED` under the default mode: a bare pool has no provider |
| any entity, SQL Server pool | raw `INSERT`, refused by a read-only pool | unchanged outcome: a pool opened with `connect_ado_external_writable` stands for an `ExternalWritable` handle, any other pool for the read-only default (`FORBIDDEN`) |

Hooks, transforms and `Changed` events installed on your `Database` still do
not run for a bare pool, because the pool does not carry them. Pass the
`Database` instead: `Entity::insert(&db, input)`. Test fixtures that seed rows
of policy-protected entities through a pool should seed through a `Database`
with the policies they need, or with SQL.

**Breaking: generated GraphQL bulk writes are bounded.** `updateMany` and
`deleteMany` loaded and locked every row their filter matched. Each bulk
mutation field may now write at most `PaginationConfig::max_bulk_write_rows`
rows, default `10_000`. When more rows the caller may write match, the write is
refused before any row changes and the payload reports `success: false` with
`errorCode = "PAGE_LIMIT_EXCEEDED"`; nothing is truncated and the message
names no count. A bulk write under the bound returns what it returned before;
its rows are now locked and written in primary-key order.

- The bound counts rows after visibility. A row the caller can neither read
  nor write is not counted, so for a fixed set of rows the caller may write the
  payload does not depend on other matching rows.
- With a `RowPolicy` installed, or a filter part the ORM evaluates in Rust
  (SQLite spatial predicates), the candidates are read and classified in pages
  of 500 instead of in one read. That scan takes at most
  `PaginationConfig::max_scanned_rows` candidates (default `10_000`), the
  budget authorized reads already use; a scan that would need more is refused
  with the same `PAGE_LIMIT_EXCEEDED` scan-budget refusal a read gets, before
  any row changes. Hosts whose bulk filters match more candidates than the
  budget, mostly hidden ones, should raise the budget in trusted code or return
  a `write_target_prefilter` (below), which keeps hidden rows out of the scan.
- Raise, lower or remove the bound per handle:
  `Database::builder(pool).max_bulk_write_rows(Some(50_000))`, or
  `db.with_pagination_config(PaginationConfig::default().with_max_bulk_write_rows(None))`.
  `PaginationConfig::unbounded()` and `DatabaseBuilder::unbounded_pagination()`
  already mean "no bounds" and remove it too.
- The bound is per bulk mutation field. A request with several aliased bulk
  mutations may write up to the bound in each; there is no request-wide budget.
- Clients should treat `PAGE_LIMIT_EXCEEDED` on a bulk mutation as "narrow the
  filter and retry in parts".
- `PaginationConfig` has a new public field, `max_bulk_write_rows`. A struct
  literal that lists every field needs it, or `..Default::default()`.
- Repository `update_where`, `delete_where` and their transaction forms are
  trusted code and are **not** bounded. Use `update_where_bounded` and
  `delete_where_bounded` where a worker needs a ceiling.
- The existing 1,000-row bound for `notify_with` bulk writes is unchanged and
  still counts only the rows the caller may write.

**New: SQL prefilter for write targets.** A generated GraphQL update or delete
locks the rows its key or filter selects and then asks `can_write_row` and
`can_read_row` about each; a row the caller can neither write nor read is
treated as missing. Those hidden rows were still selected `FOR UPDATE` and
passed to the callbacks first. A row policy that can express "rows this caller
can read or write" in SQL now returns it from the new, optional
`RowPolicy::write_target_prefilter`:

```rust,ignore
fn write_target_prefilter<'a>(
    &'a self,
    ctx: Option<&'a async_graphql::Context<'_>>,
    _db: &'a Database,
    _entity_name: &'static str,
    _write_policy: Option<&'static str>,
    _surface: EntityAccessSurface,
) -> BoxFuture<'a, async_graphql::Result<Option<ReadPredicate>>> {
    Box::pin(async move {
        let tenant = tenant_of(ctx)?;
        Ok(Some(ReadPredicate::column::<DefaultBackend, Invoice>(
            "tenant_id",
            ReadPredicateOp::Eq,
            SqlValue::String(tenant),
        )?))
    })
}
```

Rows outside the predicate are never selected, locked or passed to a callback
on `update`, `delete`, `updateMany` and `deleteMany`. The predicate only
narrows: every selected row is still classified by the callbacks, so it cannot
grant a write, and a row it leaves out is treated as missing even if the
callbacks would have allowed it. The default returns `None`, which keeps the
previous behaviour. Repository writes do not ask. A `RowPolicy` wrapper that
delegates to another policy should forward this method.

**Breaking: custom entity resolvers enforce operation assurance.** A
`#[graphql(entity)]` method in a `#[graphql_orm_custom_operations]` root is
served below `Query._entities`, where async-graphql applies no guard. It was
catalogued, so a host could classify its coordinate with an assurance
requirement, and nothing enforced it. The attribute now makes the resolver's
body start with its declared authorization (as since 0.143.0), then the
requirement registered for the resolver's own coordinate, then any registered
for `Query._entities`: the same order generated entity resolvers use. Two
things follow:

- A public (`authorization = false`) entity resolver now also needs a named
  `&Context<'_>` argument and a `Result` return type; without them it does not
  compile. Protected ones already did.
- A requirement you registered for such a coordinate, or for `_entities`,
  starts being enforced on Federation entity resolution. A host with no
  `AssuranceEnforcement` installed sees no change.

**New: named authority for workers and hooks (part of
[#291](https://github.com/Dastari/graphql-orm/issues/291)).** Repository
writes, transactions and the writes a mutation hook makes still reach entity,
row and field policies with `ctx = None` on `EntityAccessSurface::Repository`.
What is new is a typed label the caller can present and the policy can read:

```rust,ignore
// A trusted worker: every repository call and transaction on this handle.
let worker = db.clone().with_system_access(
    SystemAccess::new("retention-worker").with_capabilities(vec!["lines.purge".into()]),
);

// A mutation hook, for the writes it makes inside the scope.
hook_ctx
    .with_system_access(SystemAccess::new("order-cleanup"), |tx| {
        Box::pin(async move { tx.delete_where::<OrderLine>(lines).await })
    })
    .await?;

// A policy decides on it.
fn can_access_entity<'a>(&'a self, ctx: Option<&'a Context<'_>>, db: &'a Database, /* ... */)
    -> BoxFuture<'a, async_graphql::Result<bool>> {
    Box::pin(async move {
        Ok(match (ctx, db.system_access()) {
            (Some(ctx), _) => request_may(ctx),
            (None, Some(access)) => access.name == "order-cleanup",
            (None, None) => false, // no authority, as before
        })
    })
}
```

`FieldPolicy::can_read_repository_field` and `can_write_repository_field`
receive `Some(AccessContext::System(..))` from a labelled handle or scope,
where they received `None`. Nothing else changes for existing hosts: the label
grants nothing unless a policy looks at it, an unlabelled call is exactly what
it was, and no surface or callback signature changed. The scope ends when its
future completes; if that future is dropped first, the transaction can no
longer commit. Inside a scope every policy check of a write uses the scope's
access, the check of the row as written included, so a broadly privileged
handle that enters a narrower scope is held to the narrower one. Keep a labelled handle out of GraphQL schema data. A separate
`EntityAccessSurface` for hook writes and carrying the originating request's
`Context` into nested writes are not part of this release; both would change
what existing policies observe.

**New: ordered sorts for Rust callers
([#694](https://github.com/Dastari/graphql-orm/issues/694)).** One generated
`<Entity>OrderByInput` value with several fields set sorts in the entity's
field declaration order, not in the order the fields are written; that has not
changed, for Rust callers or GraphQL clients, and is now documented. To state
precedence, chain one `order_by` call per field or use the new ordered form:

```rust,ignore
use ThingOrderField as Field;
EntityQuery::<Thing>::new()
    .order_by_fields([(Field::ExpiresAt, Asc), (Field::Id, Asc)])
    .fetch_all(&db)
    .await?;

// Keyset pages: the cursor's key order follows the list.
let order = ThingKeysetOrderByInput::ordered([(Field::ExpiresAt, Asc), (Field::Id, Asc)])?;
Thing::keyset_page_ordered(&db, filter, Some(order), page).await?;
```

Every entity derive now generates `<Entity>OrderField`, a Rust-only enum with
one variant per order-input field, and every generated query builder has
`order_by_fields`. If a module already defines a type named
`<Entity>OrderField` next to an entity, rename it. Review code that passes a
multi-field `OrderByInput` and relies on a particular primary sort key: reads
that take "the earliest N" or the first row are the ones that silently depend
on declaration order. The generated SDL is unchanged.

**New: `require_policies` in `schema_roots!`.** An entity with no
`read_policy` or `write_policy` is open to every subject the schema's `auth`
setting admits, and nothing told "deliberately open" from "nobody decided".
Opt in per schema:

```rust,ignore
#[graphql_entity(table = "tags", plural = "Tags", policy = "open")]
struct Tag { /* ... */ }

schema_roots! {
    require_policies: true,
    entities: [Invoice, Tag],
}
```

With the setting on, every listed entity must declare `read_policy`,
`write_policy`, an entity-level `auth = "none"` or the new `policy = "open"` marker, or the build fails with an
error naming the entity. The marker is a review signal only: it changes no
behaviour and cannot be combined with a policy key. Without the setting,
nothing changes.

**New: transaction-scoped extensions.** The code that begins a transaction can
attach typed values that the mutation hook reads for that transaction's
writes:

```rust,ignore
db.transaction(TransactionMode::StateMachine, |tx| {
    Box::pin(async move {
        tx.insert_extension(ReviewedStep { ticket })?;
        tx.update_by_id::<Ledger>(&id, input).await?;
        Ok(())
    })
})
.await?;

// In MutationHook::on_mutation:
if hook_ctx.extension::<ReviewedStep>().is_none() {
    return Err(/* fenced */);
}
```

An extension lives in its `MutationContext`: single, bulk and nested writes of
that transaction see it, and it is dropped before the commit or the rollback.
Deferred post-commit actions, queued events, other transactions, other
`Database` handles and generated GraphQL mutations never see one. A mutation
hook reads extensions but cannot insert or remove them (`CONFLICT`). Hosts
that do not use the API are unaffected.

## 0.141.0 to 0.143.0: one authorization contract

Upgrade runtime and macros together. No schema or data migration is needed.
Regenerate router descriptors and AI capability manifests if a handwritten
root's authorization declaration changes: `has_authorization_policy` is part of
each operation's fingerprint.

**A `FieldPolicy` is asked about every field it can deny, on reads and
writes.** Generated scalar getters, `RecordVersion`, `NodeId`, relation fields,
the selected fields of relation targets and `search_relation` sources now call
`can_read_field` for fields without a `read_policy` too, with
`policy_key = None`. Filters, ordering, aggregates, search sources and
repository reads already did. Generated writes ask with the field's
`write_policy` key or `None` as well, and the two surfaces differ in which
fields they ask about. The repository writes of a `GraphQLOperations` entity
(`insert`, `insert_many`, `insert_if_absent`, `update_by_id`, `update_by_key`,
`update_where`, `update_if`, `compare_and_swap`, `upsert`, `upsert_many` and
their transaction forms) call `can_write_repository_field` for every field
host code writes. GraphQL create, update, upsert and bulk update call
`can_write_field` for a field with a `write_policy` as before, and for a
key-less field when the client supplied it. One case goes further: an upsert
that resolves to an existing row asks about every field its update writes,
supplied or not (details below). Check what your provider returns for `None`:

- A provider that allows key-less fields (`None => Ok(true)`) sees no change
  in results.
- A provider that denies unknown keys (`_ => Ok(false)`) already refused every
  `where` and `orderBy` on key-less fields; it now refuses those fields when
  they are selected or written as well. Allow `None` explicitly, or keep the
  denial and give the fields you mean to protect a policy key.
- A provider that decides by entity and field name is now obeyed on every
  generated path. `NodeId` asks for the field name `NodeId` and for each
  primary-key field it encodes, each under a field context of its own name.

How often the provider is called for a selected field depends on the path. A
root list or get-by-key read asks once per selected field per row. A relation
asks twice per selected target field per row: the relation loader checks the
loaded targets before the relation resolves, and each target field's getter
asks again. A `Changed` event also asks twice: once when the event is checked
before release, and once in the getter. A write asks once per field it asks
about (per row for a bulk update).

**Repository writes ask about declared keys as well.** This is the larger
change for hosts that write through the repository. Before 0.143.0 only
`upsert` and repository-only entities asked the repository write decision, so
`Entity::insert` or `update_by_id` wrote a field with a `write_policy` without
asking. They now ask about every field the host code writes (ORM-managed
columns such as a managed version are not asked about), and the default
`can_write_repository_field` denies a declared key, exactly as the default
`can_read_repository_field` already denied a declared read key. A refusal is
`FORBIDDEN` and names the field (`write denied for field <name>`, and
`deniedWriteField` when rendered as a GraphQL error);
`AUTHORIZATION_MISCONFIGURED` without a field provider in a strict mode.

What the callback receives: generated repository reads and writes always pass
`access: None`. The ORM has no trusted identity to give it: it does not know
whether a hook, a worker, a migration or a custom resolver made the call. Do
not treat `None` as system authority, and do not deny it wholesale either if
your own hooks, jobs or seed code write through the repository. Decide on the
entity name, field name and policy key the callback does receive: allow the
entities and fields trusted host code writes, and keep GraphQL clients out
through `can_write_field`, entity policy and row policy, which do see the
request. A provider that returns `Ok(false)` whenever `access` is `None`
refuses every generated repository write, including those of the workspace's
companion crates on entities it knows nothing about:

- **`graphql-orm-ai` 0.139.0** answers repository field decisions for its own
  records itself, so its persistence works whatever your `FieldPolicy`
  returns. Upgrade it with the ORM; nothing else is needed. Records the host
  writes through the `database()` handle a service returns still follow your
  policy.
- **`graphql-orm-backup`** needs nothing: its ORM adapter exports and restores
  rows through the snapshot and restore SQL, not through generated repository
  writes, so it never asks a field decision.
- `graphql-orm-storage`, the router packages and the tool profiles do not use
  generated repository writes.

GraphQL writes ask less than repository writes do. They ask `can_write_field`
about a field that declares a `write_policy` exactly as before, and about a
key-less field only when it is part of the GraphQL input type and the client
supplied it (a required create input is always supplied). With one exception
they never ask about a key-less field the client cannot send (`skip_input`,
host-managed timestamps, managed versions) or about a value only an input
transform or hook set, and they never also ask the repository decision.

The exception is an upsert that resolves to an existing row. Its update sets
every writable input field outside the primary key and the upsert key,
`skip_input` fields and host-managed timestamps included, so an optional field
the client left out is written as `NULL` and a `skip_input` field as its
default. ORM-managed timestamps and the managed version are not asked about. The statement is unchanged; the decision is now asked
for each of those fields, with the current row and the value about to be
written (`None` for an omitted optional field), whether or not the value
differs from the stored one. A key-less field the client omitted was not asked
before. An upsert that inserts keeps the client-supplied rule. A provider that
denies a key-less field by name now refuses an upsert onto an existing row
unless it allows that field for the caller. The remedy is in the policy: it
receives the current row and the value about to be written, so it can allow
the write when the two are equal or the caller is entitled to change the
field. Sending the field's current value does not avoid the question (a sent
value is asked about too, and a client cannot send a `skip_input` field or a
host-managed timestamp at all); it only keeps the update from writing `NULL`
over an optional field the client means to keep.

`ignore_denied_field_write` and the optional-field rules for fields with a
declared key are unchanged: such optional create and upsert fields are asked
even when absent, and an update asks the keyed fields it supplies.

Without a provider nothing changes: a key-less field is readable and writable
in every mode.

**Plain `SimpleObject` entities are outside the field read rule.** An entity
that derives `SimpleObject` (with `#[graphql(complex)]` or
`schema_only = true`) and does not carry
`#[graphql_orm::graphql_policy_object]` has its scalar getters generated by
async-graphql, so the ORM cannot ask the provider when such a field is
selected on a root read. A field `read_policy` there is already a compile
error; a provider that denies a key-less field by name is not consulted, and
nothing reports that at run time. If a name-based policy must cover an
entity's fields, apply `graphql_policy_object` to it (before the derives), or
let the ORM generate the object by dropping `SimpleObject`. The relation
loader does check the selected fields of a `SimpleObject` target, and
filters, ordering, aggregates and writes ask for these entities like any
other.

**A missing field provider is a misconfiguration in both strict modes.** Under
`ExplicitPolicyForAllExposedOperations`, a field that declares a policy key
with no `FieldPolicy` installed now fails with `AUTHORIZATION_MISCONFIGURED`,
as it already did under `DeclaredPoliciesRequired`. It was `FORBIDDEN`. Code
that matched `FORBIDDEN` for this case sees the new code.

**Described roots enforce their declaration.** Every resolver of a
`#[graphql_orm_custom_operations]` root now requires a typed `AuthSubject` in
the GraphQL context unless the root says otherwise, including when the
attribute has no `authorization` argument:

```rust,ignore
// Requires an authenticated subject (the default).
#[graphql_orm_custom_operations(kind = "query")]
// Requires an authenticated subject holding both scopes.
#[graphql_orm_custom_operations(kind = "mutation", all_scopes = ["notes.write", "notes.audit"])]
// Requires either alternative.
#[graphql_orm_custom_operations(kind = "query", any_scopes = [["reports.admin"], ["reports.read"]])]
// Public: the ORM checks nothing and the catalogue records no policy.
#[graphql_orm_custom_operations(kind = "query", authorization = false)]
```

A resolver's own `#[graphql_orm(...)]` declaration can only narrow its root's
requirement, unless it says that it replaces it or is public:

```rust,ignore
#[graphql_orm_custom_operations(kind = "mutation", all_scopes = ["notes.write"])]
#[graphql_orm::async_graphql::Object]
impl NoteMutations {
    /// Requires `notes.write` and `notes.audit`: scopes are added.
    #[graphql_orm(all_scopes = ["notes.audit"])]
    async fn audit_note(&self) -> bool { /* ... */ }

    /// Requires only `notes.read`: an explicit replacement.
    #[graphql_orm(authorization(replace, all_scopes = ["notes.read"]))]
    async fn peek_note(&self) -> bool { /* ... */ }

    /// Public, explicitly.
    #[graphql_orm(authorization = false)]
    async fn health(&self) -> String { /* ... */ }
}
```

A root whose callers authenticate through something other than `AuthSubject`
(a host guard, a check in the resolver body) fails with `UNAUTHENTICATED`
until it either installs the subject or declares `authorization = false`.
With `authorization = false` the host's own checks still run; the catalogue
then reports `has_authorization_policy: false`, because the ORM enforces
nothing for that root. A `#[graphql(entity)]` resolver on a protected root
needs a named `&Context<'_>` argument and a `Result` return type.

A described subscription's guard is evaluated again while its stream is open:
before each item is released and on a timer, and the stream ends, without an
error frame, when it refuses. The guard is the declared authorization,
operation assurance and the resolver's or root's host guard. The declared
authorization reads the `AuthSubject` accepted for the request or connection,
which does not change while the stream is open, so a revoked session or scope
does not end the stream by itself: attach a host guard that consults live
authority (for example `AgqlCurrentAuthorityGuard`), or use an assurance
policy, and the stream ends at the next item or timer tick. Without one, a
revoked subject keeps receiving items until the connection ends or the host
closes it. A host guard that reads a resolver argument is evaluated once
only. The resolver gains a `Context` argument if it had none; its GraphQL
signature is unchanged. The returned stream now borrows the request context,
so a described subscription whose return type opts out of that
(`impl Stream<Item = T> + 'static` or `+ use<>`) must drop the bound.
`#[Object(rename_args = ...)]` is refused on a described root, like
`rename_fields`.

**Handwritten roots declare their field names.** Add
`#[graphql_orm_root_fields]` directly before `#[Object]` or `#[Subscription]`
on every root listed in `extra_query_types`, `extra_mutation_types`,
`extra_subscription_types` or `query_custom_ops`:

```rust,ignore
#[graphql_orm_root_fields]
#[graphql_orm::async_graphql::Object]
impl ManualMutations {
    async fn archive_everything(&self) -> bool { /* ... */ }
}
```

Without it `schema_roots!` fails with "`ManualMutations` is composed by
`schema_roots!` but does not declare its root field names". The attribute
needs a recognised root attribute (not an import alias), a single
`#[graphql(...)]` attribute per resolver, no `#[graphql(flatten)]` resolver
and no `graphql` attribute applied through `cfg_attr` (the macro would not see
it; put the whole resolver under `#[cfg(...)]` instead). The same `cfg_attr`
rule now applies to described roots.

A root that is not an `#[Object]` or `#[Subscription]` impl, such as a
`#[derive(MergedObject)]` struct, implements the trait by hand and lists the
fields of every member:

```rust,ignore
#[derive(MergedObject, Default)]
struct ReportingQueries(StatusQueries, ReportQueries);

impl graphql_orm::graphql::orm::GraphqlRootFieldNames for ReportingQueries {
    const ROOT_FIELD_NAMES: &'static [&'static str] = &["status", "report"];
}
```

The generated schema builders compare every handwritten root's declaration
with the fields the type really exposes, and panic when one is missing from
it, so an incomplete manual list cannot hide a collision.

If a handwritten field has the name of a generated operation, two entities
generate the same root field (for example through the same `plural`), or one
entity generates the same root field twice (a `plural` equal to its name), the
build now fails with both names; before, one of the two was served and the
other never ran. Rename the handwritten field with `#[graphql(name = "...")]`,
give one entity another `plural`, or remove the generated operation with the
entity's `query_shapes` or `mutation_shapes`, or `generated_mutations` in
`schema_roots!`.

**Policy callback errors keep their class and lose their text.** A
`can_read_repository_field` or `can_write_repository_field` refusal that
carries an ORM public `code` (or is a typed `OrmPublicError` returned with
`?`) now reaches repository callers with that code; it was `INTERNAL_ERROR`.
Any other error from these callbacks, including a plain
`async_graphql::Error::new(text)`, is `INTERNAL_ERROR` with the default
message, so its text never reaches a client, also when a custom resolver maps
the repository error with `graphql_error_from_sqlx`. At a relation boundary
the rule is the one `graphql_error_from_callback` and `Changed` subscriptions
use: an error the policy authored itself (no source, with or without a
host-specific code) is a refusal and reads `FORBIDDEN`, or `UNAUTHENTICATED`
with that code, as before; an error propagated with `?` from something else,
or one that carries `INTERNAL_ERROR` or `SERVICE_UNAVAILABLE`, now keeps that
class instead of reading `FORBIDDEN`. No text crosses the boundary.

**Diagnostics use `tracing`.** Install a `tracing` subscriber to keep the
lines that went to standard error. `GRAPHQL_ORM_LOG_INTERNAL_ERRORS` still
gates the diagnostic text: without it an internal error event carries only its
code. Enable the `graphql_orm::internal_error` target at `ERROR` for failures
and `DEBUG` for refusals.

## 0.139.0 to 0.141.0: write transforms fail closed

Upgrade ORM and macros together (0.141.0 is a placeholder). Every generated
entity field with `#[transform(write = "path")]` now fails compilation at the
`write` key. If an entity with `transform(write)` compiled, the transform never
ran: every value written through that field by any generated write path was
stored as supplied. Affected field kinds include bool, integer and float (and
their `Option` forms), UUID, JSON / non-byte `Vec`, `Vec<u8>`, decimal and spatial
fields. String-like fields with write transforms never compiled.

Replace the field attribute with the existing `WriteInputTransform` mechanism
on `Database`, installed using `Database::with_write_input_transform` or
`set_write_input_transform`. Implement the create, update and upsert callbacks
needed by your entity; upsert invokes `before_upsert` on both branches, rather
than invoking create/update callbacks. See the
[runtime write-transform contract](docs/reference/graphql-orm/runtime-and-writes.md#hooks).
The generated paths verified in `operations.rs` are:

- GraphQL `create`, `update`, `update_many` and `upsert`.
- Repository `insert` through a `Database`, `insert_many`, and the inserted rows
  of `replace_all`; `upsert` and `upsert_many`.
- Repository `update_by_id`, `update_where`, `update_where_bounded` and
  `compare_and_swap`; composite-key `insert`, `insert_if_absent`,
  `update_by_key`, `update_if` and `update_where_bounded`.
- Their generated transaction / `MutationContext` forms, which delegate to the
  same helpers. Bulk updates transform a separate input for each matched row;
  empty matches invoke no transform. Conditional writes and insert-if-absent
  can invoke the transform on an attempt that ultimately writes no row.

`WriteInputTransform` does not run for raw SQL or raw-pool writes, deletes, or
backup restore. Restore writes snapshot values verbatim, so older snapshots
restore untransformed rows even after the replacement is installed. Plan
remediation for restored data as well as the current database.

After installing the replacement, backfill existing rows. Treat values that
were meant to be protected as exposed and rotate them. A paired
`#[transform(read = "path")]` will see a mix of transformed and untransformed
rows until the backfill completes. Read transforms remain supported. Entities
without write-transform attributes retain their SDL and operation catalogues.

## 0.137.0 to 0.139.0: optional stable entity identity

Upgrade ORM and macros together; catalogue is 0.7.4.

Declare `#[graphql_entity(stable_type_id = "old_crate::old_module::Record")]`
(or `#[repository_entity(stable_type_id = "...")]`) before or when moving an
entity. Use the exact previous descriptor's `entity_rust_type()` value, including
the old crate, module and type name. Keep this value after the move. The value
is an opaque token, normally the old Rust path: use a string literal of 1–1024
printable ASCII bytes without whitespace or control characters. Duplicate
declarations are rejected.

Omitting the option preserves the module-path identity and all existing
fingerprints byte for byte. Choosing a new identity intentionally invalidates
persisted operation/catalogue bindings. Using the old value preserves the entity
identity input, but other fingerprint inputs must also stay unchanged. Field
types, argument types and relation targets must be spelled identically in source
before and after the move, including across crates: the schema signature records
their Rust spelling. For example, changing `crate::types::Status` to
`old_crate::types::Status` changes fingerprints even if both name the same type.
Prefer imported bare names (such as `Status`) and retain those spellings after
moving. Compare `catalog().fingerprint()` before and after the move (using the
generated `graphql_orm_operation_catalog()` helper or your catalogue accessor).
No database migration is required. The fingerprint algorithms, names, input
order and default module path are unchanged.

Catalogue composition panics on repeated entity identities, naming both Rust
types. Assign distinct identities to distinct entities. Generated descriptors
retain their real Rust path as separate diagnostic metadata outside every
fingerprint and serialized export; `entity_rust_type()` remains the identity
used by the existing hash/sort contract, and `diagnostic_rust_type()` exposes
the real path. Semantic catalogues and AI/router bindings consume the resulting
operation fingerprints; they do not independently generate a Rust identity.

## 0.136.0 to 0.137.0: smaller generated update code

Upgrade runtime and macros together. No action is needed: no schema, data,
SDL, catalogue, generated Rust API or behaviour change.

- The derives emit the per-field UPDATE assignment list once per entity, in a
  private helper (`__gom_push_update_assignments`), and call it from every
  generated update path. Names starting with `__gom_` are reserved for
  generated code; do not call them.

## 0.133.0 to 0.136.0: administrative backup and search reads

Upgrade ORM and macros together; 0.136.0 is a placeholder pending sequential merges. PostgreSQL backup export, restore emptiness checks and search rebuild now fail for roles subject to RLS. `SET LOCAL row_security = off` refuses filtering; it does not bypass policies. Use a role exempt from RLS for administrative operations (superuser, `BYPASSRLS`, or an owner without forced RLS). A permissive policy does not qualify. No schema migration is required.

Single-document search rebuild releases its guarded PostgreSQL read transaction before host row/field callbacks run, then opens the index write transaction. The callbacks authorize the exact fetched row used to build the document; the source may change before the later index write, as with the earlier rebuild behavior. Hosts can rebuild again after concurrent source updates.

## 0.132.0 to 0.133.0: reserved runtime table names

Upgrade runtime and macros together, and AI to 0.136.0 if you use it. No data
migration is needed.

### Reserved table names

`RuntimeSchema::validate` now refuses a collection `physical_table` or a
join-table `physical_table` that starts with `pg_`, `sqlite_`, `pragma_`,
`__graphql_orm_` or `graphql_orm_` (`RESERVED_PHYSICAL_TABLE_PREFIXES`), or that
is one of the exact names in `RESERVED_PHYSICAL_TABLE_NAMES`: SQLite's
table-valued functions `dbstat`, `generate_series`, `json_each`, `json_tree`,
`jsonb_each` and `jsonb_tree`, and SQL Server's backward-compatibility views
such as `sysobjects`, `syscolumns`, `sysindexes`, `sysusers`, `syslogins` and
`sysdatabases` (the constant's documentation has the full list). Collections
report `InvalidPhysicalName`; join relations report `InvalidJoinTable`. A
prefix is reserved only at the start of a name, and the exact names only
exactly, so `app_pg_roles`, `system_settings` and `sysobjects_archive` are
unaffected.

Companion packages and repository-only code that describe their own
`graphql_orm_` tables use
`RuntimeSchema::validate_with_reserved_tables(&["graphql_orm_…", …])` with the
exact table names. The allowance is a code argument and is never read from a
stored definition. It cannot admit any other reserved prefix or name.

A stored catalog with any other reserved name no longer validates. There is no
rename in the runtime planner, so move the data first:

1. Change the definition to a new, unreserved `physical_table`.
2. Plan and apply the owned migration, which creates the new table.
3. Copy the rows from the old table with host SQL, then drop the old table
   when nothing else uses it. `ManagedTableSet::new` is host-trusted ownership,
   not a definition, and still accepts the old reserved-prefixed name (other
   than `__graphql_orm_`), so you can keep it in the set to review the guarded
   drop, or leave it out afterwards.

### Runtime schemas carry table authority

This is unchanged by design. `physical_table` is authority-bearing: a runtime
schema can name any other application table and read or write it with the
host connection's privileges, and PostgreSQL names are not schema-qualified.
Accept runtime schema definitions only from trusted sources, and share a table
with a static entity or another schema only on purpose.

### Literal defaults

PostgreSQL runtime literal defaults that contain a backslash are now written
as `E'…'` escape strings, and every bytes default as `E'\\x…'::bytea`, so
default values are preserved exactly under either `standard_conforming_strings`
setting. Owned PostgreSQL introspection reads the session's setting with the
catalog and interprets deparsed defaults accordingly, so plans do not depend on
it. Introspection changes no session state. Columns that earlier releases created
with the plain `'…'` spelling compare equal to the new target, so replanning an
existing database plans no change. Target schema and plan hashes for schemas
with such defaults change. No action is needed.

A string default that contains a NUL character is now refused at validation
on every backend: `RuntimeSchema::validate` reports `InvalidDefault` with
`RuntimeDefaultProblem::NulCharacter`, and no physical schema is produced for
it. Remove the NUL character from the default.

## 0.132.0 to 0.133.0: repository limits and offsets count visible rows

Upgrade runtime and macros together. No schema or data migration is needed.

When the row policy decides rows in Rust, `limit(n)` and `offset(k)` count the
rows `can_read_row` allows, and a page is either complete or the read fails.
The row policy decides rows in Rust when a row policy is installed and
`RowPolicy::read_visibility` returns `CallbackOnly` or `Prefilter` for the
Repository surface (the default `read_visibility` returns `CallbackOnly`).
`Entity::query(&db)` and `tx.query::<T>()` add a `Prefilter` or `Complete`
predicate to their SQL, so a `Complete` decision keeps one SQL query. The
search executors do not receive the predicate, so `search_db` also counts
visible hits under `Complete`. This applies to
`Entity::query(&db)` (`RepositoryQuery`), `tx.query::<T>()` (`fetch_all` and
`fetch_one`) and `search_db` (`RepositorySearchQuery`), including
`fetch_first` and `fetch_optional_one`:

- A page holds up to `n` visible rows; a shorter page means no more visible
  rows match.
- `offset(k)` skips `k` visible rows, so consecutive pages cover the visible
  rows.
- `fetch_optional_one` fails when two rows are visible.

The read scans ordered batches of candidate rows until the page is complete.
A scan, limited or not, takes at most `PaginationConfig::max_scanned_rows`
candidate rows, `10_000` by default, plus one look-ahead row. Unlimited reads
under a residual decision are bounded as follows:

- `Entity::query(&db)` and `tx.query::<T>()`: both the existing `max_limit`
  rule (counting matching rows after the skipped ones, before row policy) and
  the candidate budget apply, and whichever is reached first refuses the read
  with `PAGE_LIMIT_EXCEEDED`.
- `search_db`: only the candidate budget applies. Unlimited search has no
  `max_limit` refusal, as before; an unlimited search that needs no scan stays
  unbounded.

The budget bounds scans only: reads
with no row policy, or with an `Unrestricted` (or, outside `search_db`,
`Complete`) decision, run as one query as before and are not refused by it.
If the row callback refuses a row of such a bounded page, the read rescans,
and the first query's rows count against that rescan's budget. When that budget runs out before the page
is complete and more rows remain, the read fails with `PAGE_LIMIT_EXCEEDED`.
Skipped rows count, so a deep `offset` can reach it. Fallback (Rust-scored)
search reads at most `max_scanned_rows + 1` candidates once and fails with
`PAGE_LIMIT_EXCEEDED` when more exist. If a trusted read reaches the budget:

- raise it for that read: `.with_max_scanned_rows(n)`;
- raise it for a handle:
  `database.clone().with_pagination_config(database.pagination_config().with_max_scanned_rows(Some(n)))`;
- or narrow the read with a filter.

`PaginationConfig` has a new public field, `max_scanned_rows`. Code that builds
it with a struct literal must set the field; prefer the constructors
(`default()`, `secure()`, `legacy()`, `explicit_only`, `unbounded()`) and the
`with_*` methods. `unbounded()` sets no scan budget.

Batches are separate SQL reads continued by offset, so rows written between
them can be skipped or returned twice. Read inside a
`TransactionMode::StateMachine` transaction when a page must be stable.

Reads without a per-row Rust check are unchanged: with no row policy installed,
or an `Unrestricted` decision, `LIMIT` and `OFFSET` stay in SQL. Unlimited
`fetch_all` keeps its fail-closed refusal, which counts rows before row policy.

The primary-key tiebreak appended to ordered reads now counts only a term that
orders directly by the key column. An order such as `CASE WHEN id > 0 THEN 0
END ASC` now also gets the key tiebreak; orders that already had a direct key
term are unchanged.

`limit(0)` on `Entity::query(&db)`, `tx.query::<T>()` and `search_db` now
returns an empty page without reading, after entity authorization, the read
decision and limit validation.

Two changes apply even with no row policy installed:

- MySQL renders an unlimited read with an offset as
  `LIMIT 18446744073709551615 OFFSET n`, and SQLite as `LIMIT -1 OFFSET n`,
  because both reject a bare `OFFSET`.
- `search_db` now resolves the Repository-surface read decision before it
  runs the search. Under `AuthorizationMode::DeclaredPoliciesRequired`, an
  entity that declares a read policy but has no row policy provider is refused
  with `AUTHORIZATION_MISCONFIGURED` before any read, even when the search
  would have returned no hits. It was previously refused only when a hit was
  checked.

## 0.131.0 to 0.132.0: PostgreSQL catalog reads

Upgrade runtime and macros together. No schema or data migration is needed.

- PostgreSQL catalog reads use catalog-defined objects regardless of the
  session's `search_path`. RLS validation pins the path in a transaction of
  its own. Schema introspection, the dependent-delete gate, the runtime
  migration's checks and the change-journal recorder check name every catalog
  relation, function, type and operator with its schema. No action is needed.
- A partial index counts as a closed-set predicate only when its operator
  classes are catalog defaults and every operator, function, type and
  collation it depends on belongs to `pg_catalog`.
  Introspection reports any other partial index without a predicate, which
  plans as drift, and runtime migrations refuse the table. Recreate such an
  index with the catalog's `=`.
- The plan's PostgreSQL `DO` blocks (RLS, unique-constraint removal,
  append-only storage) now name catalog objects and operators with their
  schema. Already-applied migrations, their recorded history and the live
  schema are unaffected, and nothing needs re-applying. **Previously stored
  plans keep their old SQL: regenerate them to get the hardened statements.**
  A regenerated plan for such a change has different statement text and plan
  hash, so review it again if you compare plan hashes.
- `RlsIntrospectionBackend::introspect_rls` is deprecated. It keys tables by a
  flattened name and omits `FOR ALL` policies. Use `introspect_rls_target` and
  `introspect_rls_enforcement`, which target validation already uses.
- The change journal is validated in whichever schema the connection's
  `search_path` resolves `__graphql_orm_change_log` to. For a journal outside
  `public`, its policies, RLS enablement and enforcement for the validating
  role are now checked. Re-apply the schema target with the schema owner if
  validation reports them.
- The search-document delete trigger must be on the table the base entity's
  path resolves to. Re-apply the schema target if validation reports it
  missing.
- Code that builds the doc-hidden `LiveRlsEnforcement` directly sets
  `change_journal_table` instead of `row_security_active` and `policy_names`,
  and keys `search_delete_triggers` by quoted schema and table, as
  `change_journal_triggers` already is.

## 0.130.0 to 0.131.0: native search column collisions

Upgrade ORM and macros together. No schema or data migration is needed.
Native searches now accept entity sort and filter columns whose names overlap
managed search columns: the search table's columns are no longer visible to
entity SQL. Default-sort SQL is passed through unchanged, including correlated
subqueries and typed literals. Existing relevance and primary-key order is
preserved. The macros version remains aligned with the runtime.

## 0.129.0 to 0.130.0: fail-closed authority defaults

Upgrade runtime and macros together. No schema or data migration is needed.

**Single-row reads use list-read row visibility.** Generated get-by-key roots,
`NodeId` lookups and Federation `_entities` now resolve
`RowPolicy::read_visibility` as generated list reads do. The SQL predicate
restricts the row; `can_read_row` runs only for `CallbackOnly` and `Prefilter`
decisions. A provider that returns `Complete` and keeps `can_read_row`
permissive now hides rows outside the predicate on these reads too. A provider
that returns `Complete` or `Unrestricted` but relied on `can_read_row` to refuse
single-row reads must return `Prefilter` (or `CallbackOnly`) instead, so the
callback keeps running. Providers that implement only `can_read_row` are
unchanged: the default decision is `CallbackOnly`.

**Mutation payloads use it too.** A generated create, update or upsert releases
its committed row only when the caller could read it in a list: after the
commit the row is re-read by key under the `GraphqlMutation`-surface predicate,
and that re-read row is the one `can_read_row` checks (for a residual decision)
and the payload carries, so a concurrent change after the commit shows in the
payload. Otherwise the payload's entity
field is `null` and `success` stays `true`. A caller that may write a row it
cannot read under a `Complete` predicate no longer receives it. Read the row
through a query the caller may make instead.

**Repository reads apply the repository predicate.** `find_by_key`, `find_by_id`,
`RepositoryQuery` reads and transactional entity reads
(`MutationContext::query().fetch_all` / `fetch_one`) add the
`Repository`-surface predicate from `read_visibility` to their SQL and still
call `can_read_row` for every row. Typed projections already applied it.
Generated writes look up their target rows with an internal locking fetch that
checks `can_read_row` only, and
`MutationContextFindByKey::find_by_key_in_mutation_context` wraps the same
fetch for hosts, so it stays a trusted host surface. A
provider whose `read_visibility` returns a narrower predicate for the
`Repository` surface than its row callback allows now narrows these reads.

**Provider errors are sanitized.** An error that an `EntityPolicy`,
`read_visibility` or `can_read_row` propagates with `?` (a database failure, for
example) is now mapped to a safe public error on these reads, including
Federation `_entities` and `NodeId`, as on other callback paths. An authored
refusal with an ORM public `code` extension still renders as written.
`_entities` and `NodeId` resolve the read decision before they look at the
loaded row, so a refusal is the same for an existing and a missing key.

**A declared read key needs a row provider outside `LegacyPermissive`.** Without
a `RowPolicy`, an entity with an entity-level `read_policy` key no longer reads
as `Unrestricted`:

- Under `DeclaredPoliciesRequired`, the default, every read of the entity fails
  with `AUTHORIZATION_MISCONFIGURED` before its row decision is applied: lists,
  single-row reads, relation loads, relation filters and counts, generated
  search roots, aggregates and group pages, typed projections, repository reads
  and counts, and Keyset roots. On get-by-key, `_entities` and `NodeId` an
  existing and a missing key answer alike.
- Under `ExplicitPolicyForAllExposedOperations`, every read defers to
  `can_read_row`, which refuses. Single-row reads return `null`, a list or
  search root with an authorized scan configuration returns no rows, and paths
  that need SQL-only visibility (offset lists and search roots without a scan
  configuration, relation filters and counts, aggregates and group pages,
  projections, repository counts and Keyset roots) fail with
  `AUTHORIZATION_MISCONFIGURED`.
- **Generated `Changed` subscriptions for such an entity silently deliver
  nothing** in either strict mode. Each event's authorization fails and the
  event is dropped; the subscriber sees no error. The runtime prints one
  warning per process to standard error the first time it drops an event this
  way. Install a row provider before relying on these subscriptions.
- Generated schema builders refuse an exposed Keyset root for such an entity
  (`KeysetReadPolicyReason::MissingRowPolicy`).

This fallback is separate from the relation-target and search authority added
in [0.129.0](#01280-to-01290-field-authority-for-filters-ordering-search-and-relation-targets): relation traversal and search sources still need the
target's auth mode, operation scopes and field policies when a row provider is
installed.

Install a `RowPolicy` for these entities. One whose `read_visibility` returns
`Unrestricted`, and whose `can_read_row` allows, for entities without row
isolation is enough; the default `CallbackOnly` decision would still need an
authorized scan configuration for offset lists.

**Residual decisions on SQL-only paths are typed.** Typed projections,
repository counts, aggregates and group pages that get a `CallbackOnly` or
`Prefilter` decision now fail with `OrmErrorCode::AuthorizationMisconfigured`
instead of an untyped `sqlx::Error::Protocol`. Read the code with
`OrmPublicError::from`, not the message text.

**`SimpleObject` column read policies need `graphql_policy_object`.** On a
`GraphQLEntity` + `SimpleObject` entity with `#[graphql(complex)]` or
`schema_only = true`, a field `#[graphql_orm(read_policy = "...")]` is a compile
error unless the struct has `#[graphql_orm::graphql_policy_object]` before its
derives. The `SimpleObject` getter served the field without checking the
policy. Add the attribute (it requires `#[graphql(complex)]`), or
`#[graphql(skip)]` the field. The attribute leaves an inert `#[graphql_orm_policy_object]`
marker and a hidden witness trait impl that the derives assert, so writing the
marker by hand does not satisfy the check. The attribute cannot be applied when
`SimpleObject` reaches the derive list through a `macro_rules!` argument; name
`SimpleObject` in the macro body or write such entities out directly.

**`ScopeEntityPolicy` empty scope lists deny.** The policy now holds
`read: ScopeRequirement` and `write: ScopeRequirement`. `new` and `optional`
build `ScopeRequirement::AnyOf(scopes)`; an empty list admits no subject. To
admit any authenticated subject, use `ScopeEntityPolicy::authenticated()` or
`.with_read(ScopeRequirement::AnyAuthenticated)` /
`.with_write(ScopeRequirement::AnyAuthenticated)`. A request without a subject
is never admitted: `optional` now denies it rather than allowing an empty list.
Code that read `read_scopes`/`write_scopes`, or used `Default` (which was
`authenticated()`), must switch to these names. `ScopeEntityPolicy` is the entity-access scope
mechanism; generated roots and relation traversal also check
`operation_authorization` scopes, and a request must satisfy both (see
[the 0.129.0 scope note](#01280-to-01290-field-authority-for-filters-ordering-search-and-relation-targets)).

```rust
// Before: any authenticated subject could read.
ScopeEntityPolicy::new(&[], &["records.write"]);
// After:
ScopeEntityPolicy::new(&[], &["records.write"])
    .with_read(ScopeRequirement::AnyAuthenticated);
```

**Attach a typed `AuthSubject`.** `AuthExt::auth_subject`, `auth_subject_opt`
and `auth_user_id` no longer read a bare `String` from GraphQL context data, so
generated resolvers treat a request carrying only a `String` id as
unauthenticated. Attach the subject instead:

```rust
// Before
let request = request.data(user_id.clone());
// After
let request = request.data(AuthSubject::new(user_id.clone()));
```

Hosts that also read the `String` in their own policies can keep attaching it
beside the subject.

## 0.128.0 to 0.129.0: field authority for filters, ordering, search and relation targets

Upgrade runtime and macros together. No schema or data migration is needed.

Authority defaults are made fail closed in 0.130.0; see
[0.129.0 to 0.130.0: fail-closed authority defaults](#01290-to-01300-fail-closed-authority-defaults).
Two scope mechanisms then apply side by side. `ScopeEntityPolicy` is an entity
access policy that runs on every surface, including relation traversal through
the target's entity access check. `operation_authorization` scopes guard the
generated roots and, from this release, relation traversal into the entity.
A traversal must satisfy both. The single-row reads that the authority-defaults
change moves onto list-read row visibility also keep the callback-error
sanitization described below.

### Referenced filter and order fields need read authority

Generated resolvers now authorize every field that a `where`, `orderBy` or
bulk-write filter names, with the field's read policy, before any SQL. This
covers root list `orderBy`, to-many relation `where` and `orderBy`, the
generated search `where`, and `updateMany`/`deleteMany`. A caller who may not
read a field gets `FORBIDDEN` when filtering or ordering by it, even if the
query selects other fields only; a bulk write returns the refusal in its
payload (`success: false`) and changes nothing. Review clients that filtered
or sorted on policy-protected fields they cannot read.

These checks run before any row is read, so the field policy receives no
record (`record` is `None`), as root list filter checks already did. A policy
that grants a field only for particular records must also decide the
record-less case.

Host resolvers that accept generated filter or order inputs should call the
public `graphql_orm::graphql::orm::authorize_read_fields::<Entity, Backend>(db,
ctx, fields)` with `DatabaseFilter::referenced_fields` and
`DatabaseOrderBy::referenced_fields` before building any SQL. Handwritten `DatabaseOrderBy`
implementations keep the empty default. `order_expression` terms are trusted
author SQL and are not checked field by field.

### Search policies are enforced

`searchable(policy = "...")` and `search_json(policy = "...")` keys are now
checked at query time, through `FieldPolicy::can_read_field` for the
generated `…Search` root and `FieldPolicy::can_read_repository_field` for
`Entity::search_db`, with the search key as `policy_key`. Each local
source also needs its field read policy. A `search_relation` source needs the
relation's read policy and search key, read access to the target entity and
the read policy of each copied target field; on the GraphQL search root it
also needs the target's traversal auth mode and operation scopes. A caller denied any source can no
longer search the entity at all (`FORBIDDEN`). Make sure the field policy
provider grants the search keys to callers who should search. A handwritten
`SearchableEntity` for an entity with relation search sources must implement
`search_relation_source_policies`, or searches fail with
`AUTHORIZATION_MISCONFIGURED`.

Search source checks run before any row is read, with no record (`record` is
`None`). A policy that grants a protected field only for particular rows must
deny the record-less case: allowing `None` lets the caller search that field's
text in every visible row.

`Entity::search_db(&database, …)` on a `GraphQLOperations` entity now returns
the policy-aware `RepositorySearchQuery` instead of the unchecked
`EntitySearchQuery`, so it checks entity access, every search source, and row
and field policies on each hit, like the repository-entity form. It offers
`with_auth`, `filter`, `order_by`, `default_order`, `limit`, `offset` and
`fetch_all`; `limit` is exact or refused, as for every repository builder
since 0.128.0. Code that needs connections or unchecked access must use the
trusted `Entity::search(pool, …)` builder, which applies no policies.

`search_relation(fields = [...])` names are now checked at compile time
against the target's persisted Rust fields. Fix or remove any name the
compiler reports.

### Relation targets apply their own auth mode and scopes

A relation field, related-row filter or `order_aggregate` count now enforces
the target entity's `auth` mode and fixed `operation_authorization` scopes:
`list` for to-many traversal and `single_read` for to-one traversal. For
example, a public `owners { ledgers { ... } }` now needs the scopes declared
for the ledger entity's `list` category. Grant those scopes to callers who
traverse the relation. If the target does not declare the mapped category but
declares another read category (`list`, `single_read`, `keyset_list`,
`search` or `subscription`), traversal requires every declared
read category's requirement together; declare `list` or `single_read`
explicitly to require exactly its scopes. A target category declared with
scope templates refuses traversal; use fixed scopes for categories that relations reach, or
expose the target through its root query. `GraphQLEntity` and
`RepositoryEntity` now implement `RelationTraversalAuthorization` for every
entity; a handwritten relation target must implement it too.

### Native search refuses invalid filters

Native PostgreSQL and SQLite full-text search now returns `INVALID_INPUT` for
an invalid filter, such as a related-row filter that was not prepared for the
request, instead of running without it. The fallback path already refused.

### Sanitized host callback failures

Host callback failures on generated federation `_entities`, list visibility,
scalar field reads, filter authorization and the keyset and subscription
helpers are sanitized like the rest of the generated surface. A failure
propagated with `?` (one that carries a source and no `code` extension) now
reads as `INTERNAL_ERROR` with the default message. Authored refusals with a
public `code` are unchanged.

## 0.127.0 to 0.128.0: repository limits are exact or refused

Upgrade runtime and macros together. No schema or data migration is needed.

Rust repository builders no longer reduce a limit to the database's maximum
page limit (`PaginationConfig::max_limit`, `100` by default). This covers
`Entity::query(&db)`, `tx.query::<T>()`, `tx.project::<P>()`,
`P::query(&db)`, `search_db`, `write_ctx.query::<T>()`, the pool-bound
`Entity::query(pool)` and `EntitySearchQuery::limit`:

- `limit(n)` with `n` above the maximum now fails with `PAGE_LIMIT_EXCEEDED`
  instead of returning `max_limit` rows. A negative `n` fails with
  `INVALID_INPUT` instead of returning no rows. The pool-bound builder checks
  against `PaginationConfig::DEFAULT_MAX_LIMIT`.
- `fetch_all` without a limit on `Entity::query(&db)`, `tx.query::<T>()` and
  the projection builders, and repository-only `find_all` and `find_many`,
  now read up to `max_limit` rows instead of `default_limit` (50), and fail
  with `PAGE_LIMIT_EXCEEDED` when more rows match.
- `paginate(PageInput)` on `tx.query::<T>()` and `write_ctx.query::<T>()` no
  longer clamps `page.limit`.

Find affected reads by running the application's tests: each one now fails
instead of truncating. Then fix each read in one of these ways:

- Page through the set with `limit` and `offset`, at most `max_limit` rows a
  page.
- Give one trusted read its own maximum, without changing GraphQL limits:
  `.with_max_limit(bound + 1).limit(bound + 1)`. This works on every builder
  listed above.
- Raise the maximum for every read on one handle:
  `database.clone().with_pagination_config(database.pagination_config().with_max_limit(Some(n)))`.
- Raise `DatabaseBuilder::max_page_limit` if GraphQL clients may also request
  larger pages.

The pool-bound `Entity::query(pool)` cannot see a `Database`, so only the
first two remedies apply to it. Either add `.with_max_limit(n)` to the read,
or move it to the `Database`-bound `Entity::query(&db)` (a `RepositoryEntity`)
or to `tx.query::<T>()`, where all four apply.

The generated `search_similar` helper now refuses a `limit` above
`SIMILAR_SEARCH_MAX_LIMIT` (`1_000`) with `PAGE_LIMIT_EXCEEDED`, and a negative
`limit` with `INVALID_INPUT`. It now scores all of its five-per-result
candidates; it previously stopped at 100 candidates.

An unlimited `fetch_all` that matches more rows than the maximum fails before
row policy is applied, so rows the caller cannot see can cause the refusal.
The error message names no row count.

Code that reads `bound + 1` rows to detect an overflow needs no change beyond
that: it now sees the extra row or gets an error. To apply GraphQL page
semantics to a client-supplied `PageInput` in a custom resolver, resolve it
first with `database.pagination_config().resolve_page(Some(&page), true)`.

GraphQL connections still clamp `page.limit`, and still report the remaining
rows through `pageInfo`. Transaction reads now honour a raised
`max_page_limit`; they previously stopped at 100 rows.

## 0.127.0 to 0.128.0: SQL Server encryption and pool defaults

Upgrade runtime and macros together. No schema or data migration is needed.
Only the `mssql` feature changes.

SQL Server connections now require TLS for the whole session and validate the
server certificate. A connection string without `Encrypt` previously gave
login-only TLS; it now behaves like `Encrypt=true`. A server whose certificate
does not chain to a trusted root, or does not match the host name in `server=`,
now fails to connect. Install its root in the platform store, or add
`TrustServerCertificateCA=/absolute/path/ca.pem`, and connect with the name on
the certificate.

`MssqlPool::connect_ado*`, `Database::connect_ado*` and
`MssqlQueryNotificationConnection::connect_ado` now return
`sqlx::Error::Configuration` for:

- `Encrypt=false` or `no`, and `TrustServerCertificate=true` or `yes`, unless
  the matching opt-in is set in code (below);
- `Encrypt=DANGER_PLAINTEXT`, `strict`, `mandatory` or `optional`;
- `TrustServerCertificate=true` together with `TrustServerCertificateCA`;
- `Integrated Security` set to `true`, `yes` or `SSPI`;
- keys the driver would ignore that name a security setting, such as
  `Encryption`, `Trust Server Certificate`, `HostNameInCertificate` or
  `Authentication`.

To keep a weaker mode deliberately, for example against a disposable local
server, opt in through `MssqlPoolOptions`:

```rust
use graphql_orm::db::mssql::{MssqlPool, MssqlPoolOptions, MssqlTransportPolicy};

let options = MssqlPoolOptions::new().transport(
    MssqlTransportPolicy::verified().insecure_allow_unverified_certificate(),
);
let pool = MssqlPool::connect_ado_external_writable_with(connection_string, options).await?;
let database = graphql_orm::db::Database::<graphql_orm::MssqlBackend>::builder(pool)
    .schema_policy(graphql_orm::graphql::orm::SchemaPolicy::ExternalWritable)
    .build();
```

`insecure_allow_login_only_encryption()` admits `Encrypt=false`. With a
caller-built `tiberius::Config` it keeps that `Config`'s level, which can be
plaintext. For the notification connection, use
`MssqlQueryNotificationConnection::connect_ado_with_transport(connection_string,
queue, policy, connect_timeout)`. `connect_ado` now gives up after 15 seconds.

Pools built with `MssqlPool::new` and the other `tiberius::Config`
constructors now raise the configuration's encryption level to `Required`. A
`Config` from `tiberius::Config::from_ado_string` without `Encrypt` was
login-only before. Pass `MssqlPoolOptions` with
`insecure_allow_login_only_encryption()` to `with_options` to keep the level
you set.

The pool now has bounds. Acquiring a connection fails with
`sqlx::Error::PoolTimedOut` after 30 seconds, and opening one fails after 15
seconds. Idle connections close after 10 minutes and all connections after 30
minutes. Change them with `MssqlPoolOptions` and `connect_ado_with`,
`connect_ado_external_writable_with`, `with_options` or
`with_options_external_writable`. There is no statement timeout unless you set
`query_timeout`.

Each pooled connection now starts at `READ COMMITTED` with `NOCOUNT OFF` and
`IMPLICIT_TRANSACTIONS OFF`, and is reset the same way after every transaction.
Reads that ran after a state-machine transaction on the same connection were
previously `SERIALIZABLE`. Raw SQL that relied on a server default of
`NOCOUNT ON` now receives row counts. Raw SQL that leaves a transaction open
fails (SQL Server error 266) and its work is rolled back when the pool resets
the session; an ORM transaction never nests inside a leftover transaction and
never reports a commit that left `@@TRANCOUNT` above zero. The reset does not clear temporary tables,
`SESSION_CONTEXT`, `USE` or other session state it does not list; set
`SESSION_CONTEXT` for row-level security in every transaction.

See the [SQL Server reference](docs/reference/graphql-orm/mssql.md#connections).

## 0.126.0 to 0.127.0: repository callers keep public hook refusal codes

Upgrade runtime and macros together. No schema or data migration is needed.

A `MutationHook` error on a repository write, retention purge or
`Database::transaction` now reaches the caller with its code and message when
it is a deliberate public refusal: its `code` extension is an ORM public code
(for example `OrmPublicError::with_message(OrmErrorCode::Conflict, "...")
.into_graphql_error()`), or it is an `OrmPublicError` returned with `?`. The
second form previously read as `INTERNAL_ERROR`, as did any refusal from a
retention purge hook.

Any other hook error, including one with an application-defined code, now has
`code == InternalError` and the default `message` on repository paths.
Previously `message` held the hook's text. `into_graphql_error()` and
generated GraphQL mutations still render such a refusal as the hook wrote it.
Hosts that read `OrmPublicError::message` for an application-defined refusal
should give it an ORM public code, or render it with `into_graphql_error()`.

A typed `OrmPublicError` that a hook, row policy or input transform returns
with `?` now keeps its code and message for GraphQL clients too, in generated
single-row and bulk mutations and in `notificationErrors`. For example,
`Err(OrmPublicError::with_message(OrmErrorCode::Conflict, "seat taken"))?`
now renders `"seat taken"` with code `CONFLICT` instead of `"internal error"`
with `INTERNAL_ERROR`. Review callbacks that build an `OrmPublicError` from
text that is not safe for clients. `INTERNAL_ERROR`, from a string `code` or a
typed error, now always renders the default message; previously an explicit
`code: "INTERNAL_ERROR"` rendered the callback's own message.

Entity-access and retention row-write refusals on repository reads and writes
now keep their public code, so a denied entity write reads as `FORBIDDEN`
instead of `INTERNAL_ERROR`.

The `Display` text of a carried public refusal is now the code's default
message and code, such as `error occurred while decoding: forbidden
(FORBIDDEN)`, and no longer contains `graphql-orm-public:<CODE>`. Code that
matched that token should use `OrmPublicError::from_sqlx`. A hook that turns a
refused nested write into `async_graphql::Error::new(error.to_string())` shows
clients that safe text without a `code` extension; return the error with `?`
instead to keep the code.

## 0.125.0 to 0.126.0

ORM runtime/macros 0.126.0 and operation catalogue 0.7.3 ship together with AI
0.133.0, tool profiles 0.22.0 and router 0.11.0. Upgrade ORM and macros
together. Each subsection below names whether a schema or data migration is
needed; the AI, tool-profile and router changes have their own migration
guides under `crates/`.

### agql-auth 0.26.0

ORM/macros 0.126.0, AI 0.133.0 and router 0.11.0 select published Auth
`v0.26.0` instead of `v0.24.0`. The annotated tag
`04c514280d685a8975d63a8a6b9a1e0db11f503f` peels to commit
`7d016f6a6bc3e697382e2e05865f596862189240`. Every direct Auth host must select:

```toml
agql-auth = { git = "https://github.com/Dastari/agql-auth.git", tag = "v0.26.0", version = "0.26.0" }
```

Cargo treats each tag as a separate source, so Auth types from a `v0.24.0`
selector no longer match the types that ORM `auth-agql`, AI and router
`auth-agql` accept. Change the host selector, run `cargo update -p agql-auth`,
and check that `cargo tree -i agql-auth` shows one `0.26.0` source locked to the
commit above. Upgrade ORM/macros, AI and router together.

Auth 0.25.0 and 0.26.0 only add opt-in APIs: the fixed-audience delegation
facade and the refresh-reuse grace window, which is off by default. The ORM,
AI and router do not use either, so the Auth update itself changes none of
their behavior. A host that
wants them opts in on its own `AuthService`. Auth's own dependencies are
unchanged, so no other locked package moves. No data, schema or wire migration
is needed.

The [official release](https://github.com/Dastari/agql-auth/releases/tag/v0.26.0)
was published on 2026-11-08. Its `v0.26.0.json` records version `0.26.0`, the
commit above and Auth Cargo.lock SHA-256
`95588a5ad25f2df4068fa2e44e17f28c67f9e97457d9dc7dd8da7da1e3b98a58`. The JSON
SHA-256 is `c62b84823b125183db6824cbd69866b5f97c9b7c5273efd3bdb1a200f87af7d2`,
matching the release's `SHA256SUMS`. The workspace release manifest retains
the tag and full locked commit together.

### Row policy on the rows generated writes target, write and return

Upgrade runtime and macros together. No schema or data migration is required.
Review hosts that install a `RowPolicy`; nothing changes without one, or with a
policy that allows every write.

**The written row must be writable.** `can_write_row` now also receives the
row as a generated create, update, upsert or bulk update wrote it, before the
`After` hook, and a refusal rolls the write back with `FORBIDDEN`. This applies
to GraphQL, repository and transaction writes on every key shape. A policy that
allowed creating or moving rows it would refuse to write afterwards now refuses
those writes. For example, a tenant check over a client-writable tenant column
now rejects a create or update that sets another tenant. Repository and hook
writes call the policy with `ctx = None` and `EntityAccessSurface::Repository`
for the new row too, so a policy that refuses that surface now also refuses
repository creates. Allow the rows the host writes there, or write them through
a path the policy allows. Dependent-delete `set_null` updates check the nulled
child row as well. A refused written row also blocks the commit of a
caller-owned transaction: `commit_and_emit` rolls back and returns `FORBIDDEN`,
and `Database::transaction` returns `TransactionError::Rejected` with
`FORBIDDEN`, even when the caller ignored the error. A generated write that
fails after changing rows, such as an `After` hook refusal, now also leaves a
caller-owned transaction uncommittable. Hosts that caught such errors and
committed anyway must roll back instead.

**A `write_policy` needs a row provider in every mode.** An entity that
declares an entity-level `write_policy` uses it as its row write policy key.
In every `AuthorizationMode`, its generated creates, updates, upserts, deletes
and bulk writes now fail with `AUTHORIZATION_MISCONFIGURED` before any lookup
when no `RowPolicy` is installed. So do retention purges, and dependent
deletes check every registered entity before selecting any row. Install one; a provider that allows the rows
of entities without row isolation is enough. Most affected:

- **Create-only and append-only entities** that declare only an entity-level
  `write_policy` and run without a row provider. Their creates previously
  succeeded in every mode, and now fail.
- **`LegacyPermissive` databases** without a row provider. Their writes of
  these entities were previously allowed.
- **`ExplicitPolicyForAllExposedOperations` databases** without a row
  provider. Updates and deletes of these entities previously returned
  `FORBIDDEN`, or "Entity not found" for an absent id, and now return
  `AUTHORIZATION_MISCONFIGURED`.

Under `DeclaredPoliciesRequired`, updates and deletes already failed this way
after their lookup; they now fail before it, and creates fail too.

**Payloads need read access.** Generated GraphQL update and upsert payloads
release the committed row only to callers who may read it. When `can_read_row`
refuses the row, the entity field is `null` and `success` stays `true`. When
the caller lacks entity read access, the mutation field fails with an error
carrying `extensions.outcome = "committed"` and is `null` as a whole. So a
principal with entity-level write access but no read access that selects the
entity now gets an error. Such clients must select only `success`, and read the
row through a query they are allowed to make.

**Hidden rows look missing.** A generated GraphQL update or delete of a row the
caller can neither read nor write now returns `success: false` with
`error: "Entity not found"` instead of a `FORBIDDEN` error. `updateMany` and
`deleteMany` leave such rows out instead of failing with `errorCode =
"FORBIDDEN"`, so a filter that matched them now succeeds for the caller's other
rows. A bulk write that relied on such a row to refuse the whole operation
needs a narrower filter or a host-side check. Readable rows the caller may not
write still refuse as before. `can_read_row` (and the entity read policy) now
run for each targeted row that `can_write_row` refuses, so both must be cheap
and side-effect free. Repository helpers are unchanged here. For a dependent
delete only the root row is treated this way. A hidden dependent child still
makes the whole delete refuse with `Dependent delete refused`.

See [row policy on generated writes](docs/reference/graphql-orm/strict-authorization.md#row-policy-on-generated-writes).

### RLS drift validation compares PostgreSQL's rendering

`validate_target` now compares RLS policy expressions as PostgreSQL parses them,
so a freshly applied target validates clean. It is stricter elsewhere:

- Any policy on an RLS entity or search-document table that the target does not
  declare is an `Error`, including `FOR ALL` and restrictive policies. Move such
  policies into the entity's `#[graphql_rls]` predicates or drop them. Policies
  graphql-orm generated for operations you have since removed are dropped when
  you re-apply the target.
- A declared policy must be `PERMISSIVE`, apply to `PUBLIC` and keep its
  command.
- The `graphql_orm` helper functions must match what the plan installs;
  re-apply the target if validation reports one as differing.
- The validating role needs the `TEMP` privilege on the database (PostgreSQL
  grants it to `PUBLIC` by default). Without it, or on a read-only standby,
  policies are reported as "could not be compared". The temporary views are
  rolled back, but DDL event triggers and `log_statement = 'ddl'` see them.
- Expressions are compared with `search_path` pinned to `pg_catalog, pg_temp`.
  Custom `predicate = "..."` text must schema-qualify every function, operator,
  table and type outside `pg_catalog`: write `app.is_member(tenant_id)`, not
  `is_member(tenant_id)`. Unqualified names are reported as "could not be
  compared". Re-apply the target after qualifying them.

`#[graphql_rls]` `tenant` and `owner` must name a stored column of the entity,
by field name or `db_column`, written exactly as declared (a quoted
`db_column` keeps its quotes). Qualified or other values no longer compile. Generated predicates now wrap each condition in parentheses; the
policies PostgreSQL stores are unchanged, so re-applying is not required for
validation to pass.

Clients that matched `INTERNAL_ERROR` for row-level security `WITH CHECK`
refusals now receive `FORBIDDEN`.

### MSSQL writes on tables with triggers

Upgrade runtime and macros together. SQLite and PostgreSQL are unchanged.

Generated MSSQL writes, including compare-and-swap, now succeed on tables with
enabled triggers. Code that runs raw MSSQL batches of several statements through
`execute` and reads `rows_affected` now receives the final statement's count
instead of the sum of every statement's count. Run one statement per `execute`
when each count matters. Counts from statements inside triggers are no longer
included.

### Primary-key default ordering and strict attribute options

Upgrade ORM/macros together.

- An entity without `default_sort` orders by its primary-key columns, in
  declaration order. Entities keyed by `id` keep their default. The old default
  failed at runtime for any other key. You can remove `default_sort = "<key> ASC"`
  workarounds or keep them. Regenerate stored catalogues and SDL documentation
  for affected entities, because `EntityMetadata::default_sort` changes.
- An entity whose `id` key has `db_column` and no `#[primary_key]` now reports
  that column in `PRIMARY_KEYS` and its default sort.
- `#[backup(...)]` accepts only one of `include`, `exclude` or `redact`.
  `#[transform(...)]` accepts only `write` and `read`. `#[filterable(...)]`
  accepts only `type`. Remove any other option, which was previously ignored.
- Malformed `#[graphql(...)]` metadata on an entity, field or described custom
  root argument is a compile error. Fix the reported syntax.
- An upsert target that names only the first column of a composite primary key
  is rejected. Name the whole key, or a declared unique index.

No data migration is needed.

### Entities without public write fields

Upgrade runtime and macros together. No change is required: every entity that
compiled with 0.125.0 generates the same schema.

An entity whose create or update input would have no public member now
compiles. Before, `GraphQLOperations` emitted an empty input object for it,
even under `generated_mutations: "none"`, and the build failed. Such an entity
now has no `Create<Entity>Input` with `create` and `upsert`, or no
`Update<Entity>Input` with `update` and `update_many`. Its reads, relations,
`<entity>Changed` subscription, Rust repository inputs and repository or
transaction writes are generated as for any entity. If you worked around the
failure with a placeholder writable column or argument, you can remove it.
See [read-only and zero-input entities](docs/reference/graphql-orm/macros-and-attributes.md#read-only-and-zero-input-entities).

### Keyset read-visibility declarations and diagnostics

Upgrade ORM/macros together, with operation catalog 0.7.3. No data migration is
needed, and existing schemas build unchanged unless a row policy opts in to the
new declaration.

- `RowPolicy::read_visibility_capability(entity_name, policy_key)` is a new
  defaulted method. Its default, `ReadVisibilityCapability::Unknown`, keeps
  every Keyset root registered, as before. Declare `Complete` when
  `read_visibility` returns `Complete` or `Unrestricted` for the entity on some
  GraphQL requests, or `ResidualOnly` when it never does.
- With `ResidualOnly` declared, the generated builders refuse an exposed Keyset
  root for that entity. `try_schema_builder` and
  `try_schema_builder_with_limits` return the `KeysetReadPolicyError`, and
  `schema_builder` and `schema_builder_with_limits` panic with it. Leave
  `keyset` out of the entity's `query_shapes` (for example
  `query_shapes = "single,list,scan"`), install finite scan bounds and page with
  the scan root.
- `Database::keyset_read_policy_diagnostics` lists Keyset roots whose entity is
  still `Unknown`. Such a root works only on requests where `read_visibility`
  returns `Complete` or `Unrestricted`. Log the list at startup, or treat a
  non-empty list as an error to make the check strict.
- A schema built directly with `Schema::build` skips the check. Call
  `Database::validate_keyset_read_policies` with the catalog and entity
  metadata. It also refuses a Keyset root whose entity is missing from that
  metadata.
- A GraphQL Keyset request refused for `CallbackOnly` or `Prefilter` visibility
  keeps code `AUTHORIZATION_MISCONFIGURED`. Its message is now
  `KEYSET_READ_VISIBILITY_REFUSAL_MESSAGE`, and it carries the `reason`
  extension `KEYSET_REQUIRES_COMPLETE_READ_VISIBILITY`. Clients that match the
  previous message, "authorization is misconfigured", should match the code or
  reason instead.
- A `schema_roots!` module now also defines `try_schema_builder` and
  `try_schema_builder_with_limits`. Rename any host function with those names
  in the same module.

See [Keyset roots and residual-only read policies](docs/reference/graphql-orm/macros-and-attributes.md#keyset-roots-and-residual-only-read-policies).

### Generated catalogue arguments follow the SDL

Upgrade runtime, macros and graphql-orm-operation-catalog 0.7.3 together. No
database or schema migration is needed.

- Each generated catalogue descriptor now lists exactly the arguments its
  resolver declares. On an entity with a managed `version`, the update and
  delete descriptors gain the optional `expectedVersion` argument. Remove any
  host code that copied argument metadata from the SDL into the catalogue or
  router descriptor, or recomputed descriptor fingerprints after doing so.
- Argument descriptions now equal the SDL descriptions. Subscription `key` and
  `keys` arguments carry the resolver text, and the scan root's `where` and
  `page` arguments now have descriptions in the SDL too.
- An entity that serves no generated writes, such as a composite-key or
  entity-level read-only entity in a writable schema, still contributes one
  hidden mutation field. It was `gomCompositeKeyWritesUnavailable`, shared by
  every such entity and absent from the catalogue. It is now
  `gom{Entity}WritesUnavailable`, one per entity, and it is a catalogue
  operation of the new category `GeneratedGraphqlOperationCategory::Unavailable`.
  It has no leading underscore, because routers that drop underscore root
  fields from their binding contract would refuse its descriptor.
  Its authorization requirement is
  `GraphqlAuthorizationRequirement::unsatisfiable()`, which no caller can hold,
  its AI mutation policy is `Prohibited`, and its resolver refuses every
  request with `FORBIDDEN`. Routers accept the generated descriptor whether
  or not they exempt underscore root fields, so a composite-key entity no
  longer needs to be
  excluded from generated mutations. `OperationAssuranceRegistry::builder`
  records it as exempt, so strict classification needs no host entry, and
  `ensure_schema_sdl` now covers it. `GraphqlOperationCatalog::operations()`
  lists it even where the schema root omits mutations, unexposed like the
  root's other mutations; use `exposed_operations()` to read what is served.
  Update any SDL snapshot that includes the old name, and any exhaustive
  handling of catalogue categories.
- The finished SDL changes, through the scan descriptions and the
  placeholder, and so do the generated catalogue, authorization and
  router-export fingerprints for every entity. After upgrading:
  1. regenerate and republish router descriptors from the new build;
  2. regenerate AI capability manifests and tool profiles from the new SDL;
  3. re-approve pending AI approvals. An approval records the target schema
     fingerprint, so one created before the upgrade is refused after it. This
     fails closed.

### NodeId on complex objects with computed fields

Upgrade runtime and macros together. No data conversion is required.

A `#[graphql(complex)]` `SimpleObject` entity with handwritten computed fields
can now declare `node_id` and a managed version without `GraphQLRelations`.
Mark the entity `#[graphql_orm(compose_complex_object)]` and replace
`#[ComplexObject]` on the handwritten impl with `#[graphql_complex_object]`:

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
}

#[graphql_complex_object]
impl Record {
    async fn scope(&self) -> async_graphql::Result<TypedScope> {
        Ok(serde_json::from_str(&self.scope_json)?)
    }
}
```

The `SimpleObject` scalar fields apply column read policies only with
`#[graphql_orm::graphql_policy_object]` before the derives, as on any complex
`SimpleObject` entity; keep or add it when a column declares `read_policy` or the
database has a field policy.

Two declarations that compiled before now fail to compile:

- A `#[graphql_complex_object]` resolver whose GraphQL name is `NodeId`, or
  `RecordVersion` on an entity with a managed version. The composed object
  generates these fields, and the handwritten resolver would be served in place of
  the policy-checked generated one. The handwritten resolver must be removed. A
  struct field or derived struct field published under one of these names is
  refused too, because `SimpleObject` resolves struct fields first.

  The published name follows async-graphql. An explicit
  `#[graphql(name = "…")]` is used as written, and also names every
  `derived(...)` copy of that field or method. Otherwise the identifier (the
  method or field name, or a derived copy's `derived(name = "…")`) is renamed by
  `rename_fields`: the impl's for complex-object methods, the struct's for struct
  fields, camelCase by default either way. The `field-case-*` features do not
  apply. Derived copies of a struct field are published even when the field
  itself is skipped; a skipped method has no published copies.

  `name`, `derived(name)` and `rename_fields` values must be string literals,
  also when passed through `macro_rules!`, and every `#[graphql(...)]` on these
  fields and methods must parse.

  The generated fields now also resolve ahead of any handwritten composed field,
  including fields of a handwritten `#[graphql(flatten)]` object, and are the
  advertised definitions.
- `compose_complex_object` with `node_id` and relation fields whose handwritten
  impl uses `#[ComplexObject]` rather than `#[graphql_complex_object]`. The
  composed object was never mounted, so `NodeId` was declared as a key without a
  field. Switch the impl to `#[graphql_complex_object]`.

A `GraphQLRelations` derive kept only to mount these fields on an entity with no
relation fields may be removed; keeping it adds nothing.

## AI 0.130.0 to 0.131.0: legacy delegated stored principal references

Runs and session-title work queued before 0.130.0 with a delegated or
sessionless principal reference now fail closed automatically. Workers refuse
to resolve such a reference, and the claim paths close these rows with
`principal_reference_delegated` before any provider, tool, approval or host
callback. The 0.130.0 manual cleanup remains valid but is no longer required.
Hosts that match error codes should add `principal_reference_delegated`. No
data migration is needed. See the
[AI migration guide](crates/graphql-orm-ai/MIGRATION.md#01300-to-01310-legacy-delegated-stored-principal-references).

## AI 0.129.0 to 0.130.0: delegated and sessionless session credentials

Message submission, every other `OrmAiSessionService` root, attachment roots and inbox pages refuse
`SessionBoundDelegation` and `Sessionless` request credentials, and credentials
with no grant kind that carry an actor or exact operation binding, with
`AI_REAUTHORIZATION_FAILED`. This applies whether or not run authorization or
submission admission is installed, and these roots cannot be receiver-admission
targets. Clients that sent such tokens to submit messages, manage sessions or
attachments, or read session, message, event or inbox pages must send the
user's own session access token. Review title work queued before the upgrade
as well as runs. No data migration is needed. See the
[AI migration guide](crates/graphql-orm-ai/MIGRATION.md#01290-to-01300-delegated-and-sessionless-session-credentials).

## AI 0.128.0 to 0.129.0: delegated and sessionless request credentials

Approval, proposal and run-control roots refuse `SessionBoundDelegation` and
`Sessionless` request credentials, and credentials with no grant kind that
carry an actor or exact operation binding, with `AI_REAUTHORIZATION_FAILED`. Clients
that sent such tokens to approve, review, cancel, retry, read previews or open
session and inbox streams must send the user's own session access token. No
data migration is needed. See the
[AI migration guide](crates/graphql-orm-ai/MIGRATION.md#01280-to-01290-delegated-and-sessionless-request-credentials).

## AI 0.127.0 to 0.128.0: enforced runtime closure after restore

Apply AI schema module `0.77.0` before restarting all workers. No row data
migration is needed. Open each runtime with
`OrmAiRuntimeRecoveryService::open_start_gate` on the store its workers use,
instead of a host-built `AiRuntimeReadinessReport`; claims refuse with
`RuntimeNotReady` until the store has a live epoch. After upgrading in place,
call `acknowledge_in_place_upgrade` once. If the store was restored from a
backup, use `reconcile_restore` + `acknowledge_reviewed_restore` instead.
Choosing the in-place path for a restored store re-opens consumed approvals.
See the
[AI migration guide](crates/graphql-orm-ai/MIGRATION.md#01270-to-01280-enforced-runtime-closure-after-restore).

## 0.125.0: PostgreSQL records change-journal entries in the database

Upgrade runtime and macros together. This affects PostgreSQL deployments that
enable the `change-journal` feature. SQLite is unchanged.

On PostgreSQL the database now records change-journal entries through a row
trigger on each single-key entity table. The runtime role no longer writes
`__graphql_orm_change_log` and needs no privilege on it.

There is no mixed-version window. Applying the 0.125.0 plan drops the journal
`INSERT` policy and revokes the grants that 0.124.x writers use, so their
journaled writes fail immediately. A 0.125.0 writer's journaled writes fail
until the plan has been applied. During any overlap between the two, journaled
writes fail. Cut over in this order:

1. Stop every 0.124.x process that writes through a journal-enabled
   `Database`.
2. As the role that owns the entity tables and the journal, apply the schema
   target (`plan_schema_target` and `apply_schema_target` with the
   `change-journal` feature), or call
   `database.ensure_change_journal_recorder(&graphql_orm_entity_metadata())`.
   Either one:
   - creates the journal and the registry `graphql_orm.change_journal_tables`
     if they are missing, and binds each single-key table in the registry;
   - drops the `INSERT` policy that 0.120.0 added;
   - revokes every table or column privilege other than `SELECT` that a role
     other than its owner holds on the journal, and on the registry;
   - grants `SELECT` on the registry, and `USAGE` on schema `graphql_orm`, to
     `PUBLIC`, so every runtime role can run the pre-write check;
   - creates `graphql_orm.record_change_journal_entry()`, revokes `EXECUTE` on
     it from every role other than its owner, and drops any trigger calling it
     under another name;
   - installs the `graphql_orm_change_journal` trigger on every single-key
     table.

   `ensure_change_journal_table` alone does not install the recorder, and a
   0.125.0 writer that starts before this step fails every journaled write
   with an error naming the missing registry.

   If a journal or registry grant survives the revoke, for example one made
   by another grantor, the plan raises and rolls back without applying
   anything. Revoke that grant as its grantor, then apply the plan again.
3. Revoke what the plan does not manage: any `TRIGGER` privilege that
   runtime roles hold on entity tables, and any recorder trigger that
   validation reports which the applying role could not drop. Nothing drops a
   correctly named recorder trigger on a table outside the target; validation
   reports it as a warning, because another schema target may manage that
   table. Drop it if none does. `SELECT`
   grants on the journal are kept and survive re-applying the plan; with no
   policies they read nothing unless the role also has `BYPASSRLS`, so grant
   `SELECT` to a dedicated `BYPASSRLS` export role if one reads the journal,
   and revoke it from runtime roles. Runtime roles need `USAGE` on schema
   `graphql_orm`, which the plan grants to `PUBLIC`; if you revoke that,
   grant `USAGE` to each runtime role instead. Do not grant `EXECUTE` on the
   recorder: a blanket `GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA graphql_orm`
   includes it, and journaled writes by that role then fail.
4. Run `validate_target` with the runtime pool and refuse to serve on errors.
   It reports:
   - a remaining journal policy;
   - journal table or column privileges beyond `SELECT`, and `EXECUTE` on the
     recorder;
   - a trigger or rule on the journal;
   - a missing or modified recorder function;
   - a missing registry, one not owned by the recorder's owner, and registry
     table or column privileges beyond `SELECT` held by other roles;
   - for each single-key table of the target, a missing registry binding, one
     whose table no longer exists, one bound to another table than the ORM's
     writes reach, or one with another entity or key column;
   - a missing, altered or differently named recorder trigger, one recording
     into another journal, or one on a table outside the target;
   - a runtime role that acts as the journal owner.
5. Start the 0.125.0 processes.

Re-apply the schema target whenever entity tables are added, so new tables
get the trigger.

Behaviour changes:

- Only rows changed in ORM write transactions on a journal-enabled `Database`
  are recorded. Raw SQL outside those transactions and migrations are not, and
  restore imports never are, even with a role default that turns recording on.
- `changed_at` uses the database clock in whole seconds, not the application
  clock.
- An update that changes a primary key records a `delete` of the old key and
  a `create` of the new one.
- Tables owned by a different role than the recorder function fail journaled
  writes. Keep the journal, the entity tables and the recorder under one
  schema-owner role.
- Partitioned tables are not supported for the journal: a partitioned
  journal, or a partitioned entity table, makes journaled writes fail.
- The journal requires PostgreSQL 13 or later.
- Each journaled table is bound in the owner-maintained registry
  `graphql_orm.change_journal_tables` to the table the ORM's writes reach:
  the declared path is rendered as the ORM renders it, so `Users` binds to
  `users` and `"Users"` to `"Users"`. A bare entity table name must resolve
  in the journal's schema, which is where both the ORM's unqualified names and
  the journal resolve; the plan fails for a bare-named table elsewhere, so
  qualify its table path. Re-apply the target after renaming or moving an
  entity table.

## 0.124.0: assurance evaluators take a request check

Upgrade runtime and macros together. No data conversion is required.

`AssuranceRequirementEvaluator::enforce` now receives an `AssuranceCheck`
instead of an `async_graphql::Context`. Runtime GraphQL calls it before request
preparation, where no field context exists, and again in the resolver:

```rust
impl AssuranceRequirementEvaluator for HostEvaluator {
    fn enforce(
        &self,
        check: &AssuranceCheck<'_>,
        actor_class: AssuranceActorClass,
        policy_id: &str,
    ) -> async_graphql::Result<()> {
        let principal = check.data_opt::<HostPrincipal>();
        // ...
    }
}
```

To upgrade:

1. Replace the `ctx: &async_graphql::Context<'_>` parameter with
   `check: &AssuranceCheck<'_>`, and `ctx.data_opt::<T>()` with
   `check.data_opt::<T>()`. `check.kind()` and `check.field_name()` name the
   root being checked. `AssuranceCheck` is in `graphql::assurance` and the
   prelude.
2. Install `AssuranceEnforcement` itself in schema data (`SchemaBuilder::data`,
   `RuntimeGraphqlComposer::data` or `finish_schema`), request data
   (`Request::data`) or session data. Do not pass it only through
   `NextExecute::run_with_data`. Resolver checks still find it there and
   refuse, but the runtime pre-pass cannot, so request preparation would read
   before the refusal.
3. Put the evaluator's inputs in the same places. A resolver check also sees
   `run_with_data` data, as `Context::data_opt` does, but the runtime pre-pass
   does not. Neither sees field arguments or the selection. The pre-pass
   decides from what it can see, and a refusal it returns stands.
4. Remove side effects from the evaluator, such as counting attempts or
   consuming a one-time grant. Runtime GraphQL evaluates each query and
   mutation root twice, and the root runs only if both evaluations admit it.
   If the pre-pass admits and the resolver then refuses, for example because
   step-up expired in between, the root is refused after its preparation reads
   and host read-authority callbacks have run. Nothing is written or returned.

Behaviour changes when an `AssuranceEnforcement` is installed on a runtime
GraphQL composition:

- A query or mutation root the evaluator refuses is no longer prepared: no
  database read, host `RuntimeReadAuthority::authorize`, payload or child-layer
  authorization, write authorization or host resolver call happens for it.
  Hosts that counted those callbacks for refused callers will see fewer.
- The refusal keeps its code, message and location. Other roots of the same
  operation are prepared and run as before.

## 0.123.0: runtime date-time and JSON input must be readable

**Behaviour change: some runtime GraphQL inputs that used to be accepted are rejected.**

Runtime GraphQL now accepts a `RuntimeDateTime` or `RuntimeJson` value only when
its canonical form, the form that is stored and returned, can be read back on
every backend:

- A date-time whose UTC year after offset normalization and microsecond
  rounding is outside 0001 to 9999 is rejected with `invalid_graphql_input`.
  Examples: `9999-12-31T23:59:59.9999995Z` (rounds into year 10000),
  `9999-12-31T23:30:00-01:00` and `0001-01-01T00:00:00+01:00`. The leap second
  `9999-12-31T23:59:60Z` is rejected too, because PostgreSQL stores it as year
  10000. `9999-12-31T23:59:59.9999994Z` and `0001-01-01T00:00:00Z` are still
  accepted.
- A JSON document is rejected when the text SQLite or PostgreSQL returns would
  exceed `RuntimeScalarLimits::max_text_bytes`, even when its input text fits.
  serde_json prints `1e15` back as `1000000000000000.0`, and PostgreSQL returns
  `1e16` as `10000000000000000` and `1e42` as `9.999999999999999e+41`. Both
  backends' results are checked whichever backend is in use. A document
  containing the largest f64 values, such as `1.7976931348623157e308`, is
  rejected because PostgreSQL returns it in a form serde_json cannot read.
- A `RuntimeHostField::argument` default typed with a runtime scalar, directly
  or in a list, must now decode with the composer's scalar limits, or
  `query_field` and `mutation_field` fail with `invalid_composition`. Request
  values for host field arguments are bounded as before.
- `RuntimeDateTime::parse` and `parse_exact` return
  `RuntimeRecordErrorCode::InvalidValue` for the same date-times. Runtime create
  and update requests refuse a date-time that is not `is_portable()`, so a
  deserialized or previously stored out-of-range value can be read and compared
  but not written.

Output no longer applies the input limits. Every stored value the reader can
decode is returned as stored, including in NOT NULL fields: out-of-range
date-times written by earlier releases, and JSON, bytes or strings longer than
the input limits, for example after a limit was lowered. `max_response_bytes`
still bounds each response. Clients that tightened `RuntimeScalarLimits` to cap
output should use `RuntimeGraphqlLimits::max_response_bytes`.

No schema migration is required. Clients cannot send an out-of-range stored
date-time back as input, so you may want to find and correct those rows. On
SQLite, where earlier releases could store them as text:

```sql
SELECT id, at FROM my_table
WHERE at IS NOT NULL
  AND (length(at) <> 27 OR at LIKE '0000-%' OR at LIKE '9999-12-31T23:59:60%');
```

On PostgreSQL, which refused the other forms but stored the final leap second
of 9999 as year 10000:

```sql
SELECT id, at FROM my_table WHERE at >= '10000-01-01 00:00:00+00';
```

To find JSON documents near the input bound, compare `length(document)` on
SQLite, which stores the canonical text. On PostgreSQL `length(document::text)`
is only approximate: `jsonb` prints numbers without exponents and adds spaces,
while the runtime reader re-serializes compactly.

## 0.122.0: operation assurance on runtime, custom and Federation roots

**Upgrade warning: more mutations can now demand step-up.**
Upgrade runtime and macros together. No data conversion is required.

Behaviour changes when an `AssuranceEnforcement` is installed:

- Runtime GraphQL roots enforce assurance with their own root coordinate.
  This covers create, update, delete and `update<Object><Relation>Links`
  mutations, `RuntimeHostField` query and mutation roots, collection roots,
  `node` and live `…Changed` subscriptions. Mutations are checked before any
  write. Collection roots and `node` read during request preparation, so for
  those assurance withholds the result.
- A mutation the registry does not contain is evaluated against
  `default_interactive_mutation_policy`, as if it were registered as
  interactive. Previously it was allowed. Strict classification still rejects
  it as misconfigured. Without a default, non-strict schemas keep the old
  behaviour.
- Federation entity resolvers enforce the entity's get-by-id query root, for
  example `Query.zone`, so a requirement on that root now applies to
  `_entities` fetches too. A classification registered for `Query._entities`
  itself is still enforced as well.
- `#[graphql_orm_custom_operations]` installs
  `DeclaredAssuranceGuard::new(GraphqlOperationKind::…)` with the root's own
  kind on every described root. An existing `guard` is kept and composed after
  it, as `DeclaredAssuranceGuard::new(…).and(<host guard>)`, so a host guard
  cannot replace or weaken the assurance check. A guard on the root's
  `Object`/`Subscription` attribute is composed the same way into resolvers
  without their own guard. A described root must use a single
  `#[graphql(...)]` attribute; async-graphql ignores any others, and the macro
  now rejects them. Described resolvers also cannot use `flatten` or
  `derived(...)`, and the root attribute cannot use `rename_fields`. Describe
  flattened or derived fields as resolvers of their own, and name renamed
  resolvers with `#[graphql(name = "...")]`.
- A described root must carry exactly one async-graphql root attribute of its
  kind, directly below `#[graphql_orm_custom_operations]`:

  ```rust
  #[graphql_orm_custom_operations(kind = "mutation")]
  #[async_graphql::Object]
  impl AdminMutations { /* ... */ }
  ```

  Use `Object` for `kind = "query"` and `kind = "mutation"`, and
  `Subscription` for `kind = "subscription"`. The accepted paths are `Object`,
  `async_graphql::Object`, `::async_graphql::Object`,
  `graphql_orm::async_graphql::Object` or `::graphql_orm::async_graphql::Object`,
  and the same forms of `Subscription`. These now fail
  to compile:
  - a missing root attribute;
  - an import alias such as `use async_graphql::Object as GqlObject` with
    `#[GqlObject]`;
  - the wrong kind, such as `#[Object]` with `kind = "subscription"`;
  - a second root attribute;
  - `#[Object]` or `#[Subscription]` placed above
    `#[graphql_orm_custom_operations]`.

  Replace an alias with one of the accepted paths and keep the macro above
  the root attribute. Otherwise the macro could not read the root's `guard`
  or `rename_fields`.

To upgrade:

1. Register runtime roots before building the registry, then classify them:

   ```rust
   let mut builder = OperationAssuranceRegistryBuilder::new(config);
   composer.register_assurance_operations(&mut builder)?;
   builder.exempt(GraphqlOperationKind::Mutation, "syncInventory", "service job")?;
   let enforcement = AssuranceEnforcement::new(Arc::new(builder.build()?), evaluator);
   let schema = composer.data(enforcement).finish()?;
   ```

   Static schemas that also serve runtime roots can build the registry from
   `graphql_orm_operation_catalog()` and call the same method. Coordinates
   the builder already holds keep their registration.
2. For static schemas, finish through `enforcement.finish_schema(builder)`, or
   call `registry.ensure_schema_sdl(&schema.sdl())` in a schema test. Under
   strict classification this fails with `UnregisteredMutations` for any
   unregistered Mutation root field.
3. Exempt machine, service and safety-teardown mutations that the default now
   covers. Before relying on the default, check that custom mutations outside
   `#[graphql_orm_custom_operations]` carry `DeclaredAssuranceGuard`.
4. Exhaustive matches on `OperationAssuranceOrigin` or `AssuranceRegistryError`
   need arms for `Runtime`, `UnregisteredMutations` and `InvalidSchema`.
   Manifest entries for runtime module roots use the origin `"runtime"`.

## 0.121.0: schema stages refuse destructive steps by default

**Behaviour change: stage applies that used to drop tables or columns are now refused.**

`SchemaStageRunner::apply_schema_stages` previously applied every planned step,
including `DropTable` and `DropColumn` for anything live in the database but
absent from a stage target. It now applies with `ApplyOptions::default()`, like
`SchemaManager::apply_migration`. A pending stage with a destructive step fails
with `Migration <stage version> contains destructive step ...; set
allow_destructive to apply it` before any stage SQL runs, and earlier pending
stages in the same call are not applied either. `apply_upgrade` now also
risk-checks every stage before applying any, and checks
`expected_current_schema_hash` once against the live baseline. Previously it
compared the hash with each stage's planned source, so a multi-stage upgrade
applied its first stage and then failed.

If your stages intentionally remove tables or columns, review the plan and opt in:

```rust
use graphql_orm::graphql::orm::{ApplyOptions, SchemaStageRunner};

let planned = database.plan_schema_stages(&stages).await?;
for stage in &planned {
    println!("{} {:?}", stage.version, stage.highest_risk());
}
database
    .apply_schema_stages_with_options(
        &stages,
        ApplyOptions {
            allow_destructive: true,
            ..ApplyOptions::default()
        },
    )
    .await?;
```

Startup paths that must only create missing structures can pass
`additive_only: true`, which refuses any step that is not additive.
`expected_current_schema_hash` compares against the live introspected schema;
`record_history: false` is refused because stage progress is tracked in history;
`require_clean_schema` applies to ABI upgrades only.

If a refusal is unexpected, the database likely holds tables or columns that
the stage target does not describe: a newer release's schema after a rollback,
or unmanaged host tables. Do not opt in for those; add them to the stage target
or keep them out of the staged database. Choosing which tables a destructive
plan may drop is tracked separately in
[#441](https://github.com/Dastari/graphql-orm/issues/441).

Custom `SchemaStageRunner` implementations must add
`apply_schema_stages_with_options`; `apply_schema_stages` now has a default body
that calls it with `ApplyOptions::default()`. Upgrade runtime and macros
together. No data conversion is required.

## 0.120.0: PostgreSQL RLS enforcement and ORM-managed table coverage

Upgrade runtime and macros together. These changes fix GHSA-hr7v-hr83-2jj4 and
GHSA-7gw2-974x-qhrh and apply to PostgreSQL targets with `#[graphql_rls]`
entities. SQLite, MSSQL and PostgreSQL schemas without RLS entities are
unchanged.

**GraphQL requests without `DbAuthContext` now fail.** Under the default
`AuthorizationMode::DeclaredPoliciesRequired`, and under
`ExplicitPolicyForAllExposedOperations`, a generated resolver that reaches an
RLS entity returns `AUTHORIZATION_MISCONFIGURED` when the request carries no
`DbAuthContext`. Attach `DbAuthContext::from_subject(...)` to every request
that touches RLS entities. A trusted internal schema that deliberately runs
without a principal attaches `SystemAccess::new("<name>")` instead.
`LegacyPermissive` keeps the old behaviour. Repository APIs are unchanged. The
check also applies when a non-RLS root reaches an RLS entity through a relation
filter, relation count ordering or a static dependent delete.

`SystemAccess` only skips the ORM-side check: under a correctly validated
runtime role the database still hides RLS rows. Static dependent deletes of RLS
entities run with `row_security = off` and therefore need a separate
`BYPASSRLS` pool, which `validate_rls_enforcement` reports as an error on that
pool. Authorize the root row with entity and row policies there, and validate
enforcement against the runtime pool instead.

**Validation now reports roles that bypass RLS.** `validate_target` returns
`Error` diagnostics when the pool's role is a superuser or has `BYPASSRLS`,
or owns an RLS table where RLS is not active for it (for example an entity with
`force = false`). Validate with the runtime pool rather than the migration
pool, and call `database.schema().validate_rls_enforcement(&target)` at service
start; refuse to serve on errors. If the runtime role owns the tables, move
ownership to a separate schema owner role, or keep `force = true`. Do not grant
`BYPASSRLS` or superuser to the runtime role.

**Re-plan and apply the schema target.** `plan_schema_target` now also emits:

- `ENABLE`/`FORCE ROW LEVEL SECURITY` and four policies on each RLS entity's
  `__graphql_orm_search_<table>`, plus a `graphql_orm_search_delete` trigger on
  the base table and the `graphql_orm.delete_search_document()` function. The
  trigger names the search table by schema, so apply the plan after the search
  table exists; a base delete raises while the search table is missing;
- RLS with an `INSERT`-only policy on an existing `__graphql_orm_change_log`.

Apply the plan as the schema owner. Until it is applied, `validate_target`
reports the missing search-table and journal policies. Hosts that call
`build_rls_policy_plan` directly should switch to
`build_schema_target_rls_plan`, which takes the full `SchemaTarget`.

**Only privileged roles can read the change journal.** The runtime role keeps
`INSERT` on `__graphql_orm_change_log`, so it can still append entries, but it
can no longer read, update or delete them.
`export_changes` must run as the table owner or a `BYPASSRLS` role; a role
subject to RLS now gets a PostgreSQL error instead of an empty export. Create
the journal with the schema owner: if the runtime role creates and owns it,
validation reports it as not enforced. `ensure_change_journal_table` secures an
unsecured journal, which requires ownership; a non-owner calling it on an
already-secured journal is unaffected.

**Search on RLS entities is slower.** PostgreSQL cannot use the search GIN
index beneath a row-security policy because `@@` is not leakproof, so each
search scans the search document table and probes the base primary key per
document. In a 200,000-document measurement, selective searches went from
about 8 ms to about 470 ms. Review capacity for large RLS search tables before
upgrading. An index-preserving design is tracked in
[#555](https://github.com/Dastari/graphql-orm/issues/555).

Search documents become visible only while the base row is visible to the
session. For a search-indexed RLS entity, a create whose new row the caller
cannot see under the entity's `SELECT` policy now fails on the search document
write.

No data conversion is required.

## 0.119.0: foreign-key dependency ordering

Upgrade runtime and macros together, then regenerate unapplied PostgreSQL and
MSSQL plans. Regenerated plans drop dependent foreign keys before removing or
replacing the key they rely on, and attach new or detached foreign keys after
all target keys exist. On MSSQL, altering or dropping a column that a foreign
key references or uses also detaches that foreign key. On PostgreSQL, only a
paired type change detaches it: a source column and its referenced column both
change type. Re-adding it revalidates the referencing rows. Default,
nullability and one-sided type changes keep it attached. Plans that change a referenced key now contain extra
`DropForeignKey`/`AddForeignKey` steps, and re-adding a foreign key revalidates
the referencing rows.

New tables keep inline foreign keys whose referenced key already exists.
Cycles, self references to a separately created unique index, and references to
keys added in the same plan become trailing `AddForeignKey` steps. Those steps
are `Risky`, so `ApplyOptions::additive_only` refuses such plans; previously
PostgreSQL rejected them outright. A deferred `AddForeignKey` on a table that
the same plan creates is still classified `Risky`, although it cannot reject
rows. PostgreSQL managed apply remains one transaction. MSSQL rendering does
not add managed apply support. Rendered MSSQL plans and migration files contain
no transaction or `XACT_ABORT` wrapper, so the host's executor must supply
atomicity. SQLite plans are unchanged. No API or data conversion is required.

## 0.118.0: authorized relation count ordering

Upgrade runtime and macros together. No data migration is needed.

`order_aggregate` count terms (GHSA-f7xj-6695-ww2q) now count only the target
rows the current request may read:

- Generated GraphQL list and relation resolvers check the relation field, the
  target entity's read access and its SQL row visibility before running SQL.
  Results change only where the target has a row policy: hidden children no
  longer contribute to the count.
- A target whose read visibility is `CallbackOnly` or `Prefilter` cannot be
  counted in SQL. Requests that order by such a count now fail with
  `AUTHORIZATION_MISCONFIGURED`. Return `Complete` SQL visibility for the target,
  or remove the `order_aggregate`. A denied target fails with `FORBIDDEN`.
- `order_aggregate` on a relation that also declares
  `#[graphql_orm(read_policy = "...")]` no longer compiles. Remove one of them;
  a per-record relation policy cannot be enforced on an `ORDER BY` count.
- Generated order inputs with count terms gain a hidden
  `__gom_relation_counts` field. Build them with `..Default::default()`.
- Programmatic queries (`EntityQuery` and the repository, projection,
  write-hook and fallback search builders on it) refuse an order input with a
  count term set, because no request has authorized it;
  `DatabaseOrderBy::validate_order` reports this.
  Trusted host code that needs raw counts should write its own SQL.
  Handwritten `DatabaseOrderBy` implementations need no change: the new
  method defaults to `Ok(())`.

## 0.113.0: SQLite internal-name introspection

**Upgrade warning: newly visible unmanaged tables can be dropped by strict plans.**

SQLite tables whose names only looked like internal `sqlite_` tables, such as
`sqliteXcustomer` and `sqlite-customer` (including ASCII case variants), are now
visible to introspection. Like any other unmanaged table, a table absent from
the target entity metadata is proposed for `DROP TABLE` by default strict
`PlanOptions`. Default apply refuses that destructive plan, but applying with
`allow_destructive: true` **drops the table and its rows**.

Use `PlanOptions::managed_tables_only()` or rename these tables before upgrading.
Renaming removes the accidental introspection exemption too: keep renamed
unmanaged tables out of destructive strict plans. Review generated plans before
applying them. The general unmanaged-table ownership safeguard is tracked in
[#441](https://github.com/Dastari/graphql-orm/issues/441); this release does not
implement that safeguard.

Upgrade runtime and macros together. The literal reserved `sqlite_` prefix
remains excluded case-insensitively. No data conversion is required.

## 0.111.0 to 0.112.0: isolated consumer fixture builds

Upgrade ORM/macros together. No API or data migration is needed. Consumer
fixture runners now place shared builds in `$CARGO_TARGET_DIR/fixtures` when
set; relative paths resolve from the runner’s working directory. With no
override, workspace `target/fixtures` remains the default.

## 0.111.0: SQLite column/check/FK rebuild preservation

Upgrade runtime and macros together. These rebuilds now emit an executor-only
`graphql_orm_rebuild_table` directive. Execute plans through the ORM, rather than
passing the directive to an external SQLite client. The executor patches changed
clauses in the original main-schema CREATE TABLE, preserving unrelated live DDL,
explicit rowids, sequence history and original indexes/triggers. It verifies
retained values and storage classes before replacing the original table.

This deliberately changes previously successful lossy migrations into refusals.
The #410 physical-schema restrictions also apply here: WITHOUT ROWID,
virtual/shadow tables, views/TEMP triggers, fully shadowed rowid aliases,
ambiguous catalog identifiers and main/TEMP reserved-name collisions refuse.
Names never prove ownership and no colliding objects are deleted. Foreign-key
pragma state is restored on success/failure; cancelled transactions roll back.

Changed clauses must match the modeled original exactly after token normalization;
for example changing a column that also has an unmodeled COLLATE or inline FK,
or replacing an FK with unmodeled ON UPDATE/deferrability, refuses rather than
silently losing those properties. Primary-key changes refuse unless the live table is transactionally proven empty,
has no incoming foreign keys and has no AUTOINCREMENT declaration. This permits
empty legacy placeholders to adopt a composite key without rewriting existing
identities; targeted live clauses must still match exactly. Column removals
with indexes/triggers, incoming FKs or references in retained clauses refuse.
Separate search-index/append-only changes from rebuilds. For refused
shapes, use an explicitly reviewed custom migration preserving their full DDL.
After applying, introspect and replan against the target; no further work should
remain. Earlier release notes describe the contracts at those releases.

## 0.109.0 to 0.110.0: MSSQL composite-key regression coverage

Upgrade ORM/macros together. This release corrects a formatting-sensitive test
assertion and executes the composite-key target in MSSQL CI. Generated SDL,
lookup argument names, order and types, and runtime behavior are unchanged.
No application changes or data migration are needed.

## 0.109.0: fixture lockfiles for router 0.8.3

Upgrade ORM and macros together. Standalone fixture lockfiles are refreshed for
router 0.8.3; no application code or data migration is required.

## 0.108.0: composite unique migrations

Exhaustive matches on `MigrationStep` must handle the new
`SetCompositeUniques` variant. The macros version stays aligned with the runtime;
no derive syntax changes are required. Replay consumers must support the new
`setCompositeUniques` wire step before importing plans that contain it.

Changes to `unique_composite` now generate migration work. SQLite
composite-unique-only changes use an ORM-executed live-DDL rebuild directive
(`graphql_orm_rebuild_composite_unique`), expanded under the migration transaction.
Do not execute that directive directly in a SQLite client: it deliberately fails
there instead of falling back to lossy model-derived SQL. Metadata and data
operations explicitly target the main schema. The executor copies explicit rowids and writable columns, retains generated-column definitions,
collations and FK actions, restores AUTOINCREMENT history and replays the original
indexes/triggers. Generated values and storage classes are checked before the
original table is dropped. Unsupported DDL, WITHOUT ROWID, virtual/shadow tables,
views/TEMP triggers, delimiter-shaped catalog names, fully shadowed rowid aliases,
case-insensitive TEMP source/rebuild-name collisions, incoming FK removals
without a retained exact ordered constraint/primary key, existing FK violations,
and other changes to the same table in that plan refuse with a sanitized `UnsupportedCapability`
error. Separate composite-unique changes from other table changes; the older
non-composite rebuild path has separate preservation defects tracked in #412.
This guarantee is specific to this new directive; it does not extend the physical
model or claim preservation for the older rebuild operations.

SQLite and PostgreSQL treat a UNIQUE declaration identical to the ordered
primary key as already enforced, matching their CREATE TABLE behavior. SQL Server
retains a separate UNIQUE constraint. Column order remains significant.

PostgreSQL alters UNIQUE constraints. MSSQL SQL
rendering resolves existing constraint names from the catalog; managed MSSQL
application remains unsupported and fails closed as before. Adding a constraint
fails atomically if existing rows conflict. Resolve duplicate rows explicitly
before retrying; migrations never discard conflicting rows. Review newly
non-empty plans, including removals previously treated as no-ops.

SQLite runtime preparation retains #417’s diagnostic-only handling of literal
reserved names without ownership evidence. The live-DDL rewrite checks reserved
name collisions before mutation and never deletes a colliding table.

## 0.106.0 to 0.107.0: conditional relation conversion

Upgrade ORM/macros together. Public `RelationMetadata` literals now require
`has_source_condition: bool` and `has_target_condition: bool`. Matching derives
populate both flags from the declarations, including readable generated
relations whose SimpleObject storage slots carry implementation skips.
For hand-built metadata, set each flag to whether that predicate exists; use
`false` for both only for unconditional relations. These flags record presence,
not an executable predicate or a claim that the condition is always true.

The runtime relation IR represents key equality and cardinality, but cannot
represent static source guards/discriminators or target filters. Both
`RuntimeSchema::from_static_entities` and
`RuntimeSchema::from_static_entities_for_repository` now refuse any such
relation with a collection/field-scoped `UnsupportedCapability` diagnostic.
The trusted repository marker cannot restore missing query semantics.
Conversion fails before related objects, connections/edges, nested filters,
orderings or counts/aggregates can be served, regardless of host authority.

Regenerate stored converted catalogs from current static metadata: older
runtime documents cannot reconstruct predicates discarded by prior conversion.
Use static resolvers for conditional relations until the runtime IR supports
their exact semantics; do not clear the flags to admit conversion.
Ordinary unconditional readable relations remain supported. There is no
runtime wire-field change or database migration. AI is unchanged.

## 0.105.0 to 0.106.0: SQLite rebuild cleanup data safety

Upgrade ORM/macros together; no data migration is required. Preparation no longer
removes tables based on the `__graphql_orm_` prefix and `_new` suffix. These names
are now matched literally and are only diagnostic candidates, never ownership
proof. Existing migration history records contain no per-rebuild ownership
marker; even a matching schema and an existing original table cannot authorize
deletion. Unproven tables are preserved with a stderr diagnostic. Inspect their
provenance and recover any data manually before resolving a name collision.
Unrelated migrations continue; a rebuild using an occupied name refuses and
rolls back. Genuine interrupted ORM rebuilds recover through SQLite's transaction
rollback, which covers rebuild DDL, copied rows and history together.

## 0.104.0 to 0.105.0: static relation readability

Breaking/security: public `RelationMetadata` literals now require
`is_readable: bool`. There is no implicit default for Rust literals: use
`true` only for output-eligible declarations and `false` for hidden ones.
Matching ORM/macros derives populate it automatically. Effective `private`,
`read = false`, `input_only`, delegated/metadata-only `skip` and
`skip_output`, and unrepresented output restrictions fail closed. False
boolean skip flags remain readable. Generated relation resolvers own their
output, so their SimpleObject implementation skips do not hide those relations.

The default `RuntimeSchema::from_static_entities` refuses unreadable relations
with field-scoped `UnsupportedCapability` diagnostics, independently of public
keys/target columns and host authority. This blocks related objects, nested
filters/orderings, aggregates/counts and connection/edge paths before serving.
The trusted `from_static_entities_for_repository` path retains relations behind
the existing whole-schema `repository_only` marker; runtime GraphQL compilation
always refuses it, including after clone, serialization and revalidation.
Do not clear the marker or copy internal collections into served schemas.

Regenerate stored converted catalogs from current static metadata. Existing
runtime documents cannot reconstruct static relation visibility. No database
migration or runtime wire-field change is required. Ordinary readable relations
retain their behavior; AI needs no code or version change.

Relation getter ownership is proven by generated output, not by the entity
derive alone. Skipped relations on delegated or handwritten complex objects
without an exposed generated getter refuse conversion. Composed wrappers count
only when `graphql_complex_object` mounts them without unrepresented output
options; otherwise conversion fails closed. Schema-only objects with generated
relation output retain that proven eligibility. Scalar ownership already
delegates complex objects and continues to honor their output skips.

## 0.103.0 to 0.104.0: empty order input diagnostic

Upgrade ORM/macros together. A GraphQL entity must have at least one orderable field. If the generated order input would be empty, the macro now names the entity and asks for `#[sortable]` on a persisted field; adding it to the primary key is sufficient. Explicit order expressions and relation order aggregates also provide order fields. Repository-only and schema-only declarations remain exempt.

Generated query and cross-entity relation APIs require a concrete order input, so this release diagnoses unsupported empty inputs rather than omitting only some arguments and leaving SDL, catalogues and Rust signatures inconsistent. No successful schema or data migration changes. Default ordering and primary-key keyset pagination are unchanged; the non-`id` default-sort issue (#404) remains separate.

## 0.102.0 to 0.103.0: static-to-runtime readability

Breaking: `ColumnDef` and `FieldMetadata` literals now require `is_readable`.
Set it to the actual static output eligibility: false for `private`,
`read = false`, or `input_only` columns. Delegated SimpleObject/complex output
also records effective `graphql(skip)` / `skip = true`, `skip_output` and
flattening. False boolean flags do not hide a field. Custom visibility/guards,
inaccessible output and field read policies cannot be preserved by conversion,
so their scalar columns fail closed too. Metadata-only and repository derives
conservatively honor output attributes while retaining ordinary readable
columns; ORM-owned getters retain their generated
read behavior, where SimpleObject skip attributes only excluded inputs.
Relation implementation skips do not change the shared relation predicate. Rebuild entities with matching
0.103.0 ORM/macros; derives populate the flag automatically.
`ColumnDef::new` and the typed constructors retain their readable default;
use `.readable(false)` for hidden hand-built columns.

`RuntimeSchema::from_static_entities` now refuses the entire conversion with
field-scoped `UnsupportedCapability` diagnostics if any persisted column is
unreadable. The runtime IR cannot yet represent this structural restriction.
Handle this diagnostic and continue serving the static schema, or defer served runtime
conversion until structural readability is supported. Do not remove restrictions
or discard diagnostics to enable conversion. A permissive host authority cannot
override this refusal, including for relations and aggregates. Ordinary readable
conversions, persisted data, and runtime wire metadata are unchanged; no data
migration is needed.

Trusted, server-authored repository queries can instead use the explicitly named
`RuntimeSchema::from_static_entities_for_repository`. It retains private columns
and marks the whole schema `repository_only: true`. Runtime GraphQL module
compilation always refuses marked schemas, even if an authority grants every
field. The marker survives serde and participates in both fingerprints. Do not
clear it or copy internal collections into a served schema. This API grants no
authorization and does not make returned repository values safe to disclose.

Regenerate previously converted stored runtime catalogs from current static
metadata before serving them. Old runtime documents contain no static output
eligibility provenance: deserialization cannot reconstruct hidden or skipped
columns. If regeneration refuses conversion, serve the static schema instead
of falling back to the previous converted catalog.

Rust `RuntimeSchema` literals now require `repository_only: false` for ordinary
schemas. Older serialized schemas default to false and keep their existing
bytes/fingerprints. No runtime field wire contract or database schema changes.

## 0.100.0 to 0.102.0: create authorization and append-only composite keys

Breaking/security: append-only GraphQL creates now enforce field-write policies like ordinary creates. Install a field-policy provider for declared write policies: strict mode returns `AUTHORIZATION_MISCONFIGURED` before inserting when it is absent, and denied required or optional writes fail with `FORBIDDEN` by default. The existing explicit legacy field-omission option is preserved.

Append-only GraphQL creates now use the ordinary create resolver pipeline. `before_create` runs once with GraphQL-origin `WriteInputContext` and the request context before field-write policies check transformed values. Mutation hooks receive `Some(ctx)` in both Before and After phases; request-dependent validation and tenant shaping therefore behave like ordinary creates. Rust repository inserts retain their repository context.

Append-only transaction failures now appear in GraphQL `errors` with the same public code and extensions as ordinary creates, rather than as `success: false` and a string in the result payload. Update clients to inspect structured GraphQL errors. Configured `notify_with` callbacks run after commit and output authorization, including for append-only creates. Rolled-back creates do not notify. An output-authorization refusal can prevent notification even though the write committed.

Ordinary and append-only GraphQL creates now use the same output read checks. Install entity and row policy providers for declared entity read policies. Missing read providers return `AUTHORIZATION_MISCONFIGURED`; entity denial returns `FORBIDDEN`; row denial returns a successful result with a null entity. Status-only selections do not require output read providers. Denied output also discards buffered host diagnostics. Output authorization occurs after commit, so these refusals do not roll back the write. Output errors include `outcome: "committed"` and `retryable: false`; do not retry the create. Field output guards continue to apply. Review clients that assumed write access also granted read access.

Append-only composite-key entities now compile and expose create only. All key components, including a component named `id`, must be non-nullable, writable and host-supplied. Explicitly generated components and read-only schema policies produce a compile error. Readback and Changed subscriptions preserve the complete key. No data migration is needed.

## 0.98.0 to 0.99.0: dependent-delete catalogue integrity

Upgrade ORM/macros together. No data migration is needed. Opted-in generated
SQLite/PostgreSQL dependent deletes now repeat full physical catalogue validation
after preparation hooks, before every prepared write, and before commit. A changed
physical schema snapshot or failed validation returns only
`Dependent delete refused` and rolls back all transactional rows, DDL and queued
events. This includes persistent/temporary triggers, new FKs and cascading tables,
and changes from After hooks between writes or after the final write.

Keep DDL outside dependent-delete hooks. This does not make arbitrary hook DDL a
supported schema migration mechanism: even unrelated modeled schema changes
conservatively refuse. See the [comparison contract](docs/reference/graphql-orm/entities-and-relations.md#orm-driven-dependent-deletes).
Row/depth bounds, direct dependent authority and after-commit callbacks are unchanged.
External hook side effects cannot be rolled back; defer them until commit.

## 0.99.0 to 0.100.0: CacheSync authority timing

No data migration. Macros stay version-aligned without expansion changes.
CacheSync event denials/failures now suppress signals silently. The independent
Database subscription authority timer (default 30 seconds, clamped 1–300 seconds,
plus independently sampled 0–10% jitter) alone terminates authority. Configure
`with_subscription_authority_recheck_interval` before creating streams.
Existing `changes` callbacks must be safe to call without notices and may have
one event check and one timer check in flight. Use `changes_with_authority`
for separate current-partition and event checks; never put event-specific
refusals in the current-authority callback. Both checks enforce complete
partition policy. Denied initial/gap reconciliation remains pending until a
later authorized signal.

Handle timer `FORBIDDEN` by regaining authority, and
`SUBSCRIPTION_CONTINUITY_LOST` by recovering the host and resubscribing/refetching.
Source-free authored refusals count as denial; preserve typed sources or known
infrastructure codes for host failures. Private details are removed. Polling,
scheduling, host latency and backpressure can delay checks/delivery; this is
not a constant-time or hard wall-clock guarantee. The bounded process-local
channel and authorized lag/refetch timing are unchanged.

## 0.97.0 to 0.98.0: unreadable fields, relations and safe errors

Breaking: `GraphQLEntity` now rejects `private`, `read = false`, or `input_only`
fields on `SimpleObject` entities without `#[graphql(skip)]`. This also applies
to `GraphQLEntity` with `schema_only = true`, which delegates object ownership;
add explicit skips there as well. The metadata-only `GraphQLSchemaEntity` derive
remains exempt from this object-getter check. The compiler names the affected field. Add `#[graphql(skip)]` to each such field, or place
`#[graphql_orm::graphql_policy_object]` before the derives (with
`#[graphql(complex)]`) to install the skips and scalar policy guards. For example:

```rust,ignore
#[graphql_orm(private)]
#[graphql(skip)]
secret: String,
```

Generated relation getters now also honor `input_only`; remove that attribute
from a relation intended to remain readable. `graphql_policy_object` also installs
output skips on private and non-read relation fields; drop client selections of
those formerly exposed relations. `#[graphql(skip = false)]` does not
satisfy the skip requirement; replace it with `#[graphql(skip)]` on unreadable
fields. Existing input/filter exclusions for `skip = false` on ordinary public
fields are preserved. Combined GraphQL attributes with an effective
`skip` do.

Breaking: readable relations now reject every local and target key marked
`private`, `read = false`, or `input_only`, including every composite component,
both relation directions and targets in other crates. The same compile error
applies to unreadable `source_condition(field = ...)` and
`target_condition(column = ...)` columns: conditions can reveal equality even
without selecting the hidden column. The compiler identifies the entity,
relation and column. Make the relation unreadable with
`#[graphql_orm(read = false)]` and `#[graphql(skip)]` (or
`graphql_policy_object`), or remove `private`/`input_only` and set `read = true`
on every column it reads.

The same target-column assertions now run for `GraphQLEntity` with
`schema_only = true`; disabling the generated object does not waive relation
readability checks. A readable relation onto a private target column now fails
compilation on this path too. The repairs above also apply here, including
when `GraphQLRelations` is derived alongside the schema-only entity.

Unresolved physical target columns, including self-targets, are compile errors:
use a declared physical database column name with matching SQL quoting and case.
Rust field names apply to local `from` keys and source conditions; physical
column names apply to target `to` keys and target conditions. Generated
`GeneratedRelationReadability` metadata proves target readability across crate
boundaries. Targets built with older macros or hand-written targets without this
metadata fail compilation. Rebuild target crates with the current ORM/macros 0.98 revision, or for a
hand-written target explicitly implement
`graphql_orm::graphql::orm::GeneratedRelationReadability`, listing physical
columns and their actual static eligibility:

```rust,ignore
impl graphql_orm::graphql::orm::GeneratedRelationReadability for CustomTarget {
    const COLUMNS: &'static [(&'static str, bool)] = &[("id", true), ("secret", false)];
}
```

Omitted columns fail closed. Do not mark a hidden column readable to bypass the
check. The hidden `generated_relation_column_is_readable` const helper performs
the generated proofs; consumers normally use the derives without calling it.

Breaking: `GraphQLOperations` rejects unreadable primary keys because generated
Changed events expose them as `id`. Remove `private`/`input_only` and set
`read = true` on every primary-key component, or omit `GraphQLOperations`/use
`RepositoryEntity` for private persistence. An object skip alone cannot hide
a Changed-event key. No data migration is needed.

Aggregate/group-by fields and semantic catalogues now exclude `input_only`.
`input_only` relation getters are also removed from SDL: drop former selections
or make the relation readable. These declarations now produce compile errors:
`search_relation` on an unreadable relation; `order_aggregate` on an `input_only`
relation; `searchable` on an `input_only` scalar; and `search_json` on
`read = false` or `input_only` scalars. Remove those declarations or make their
fields readable. Existing private/non-read scalar search refusals remain in
force. Explicit scalar filter/sort grants on `read = false` retain their
documented behavior.

Operation catalog 0.7.2 preserves the legacy implicit descriptions byte for
byte, so ORM/macros 0.95/0.96 consumers retain their descriptions and fingerprints
when updating only that dependency. ORM/macros 0.98 explicitly supply the
corrected descriptions; their SDL and catalogue wording agree, including the
bounded authorization-scan description.

Internal SQLx adapter errors now use safe messages and error codes rather than
raw database diagnostics. Generated single-record operation descriptions use
singular wording. This changes SDL, schema hashes, operation catalogue
fingerprints and any signed metadata derived from them: regenerate exported
schemas, catalogues and consumer snapshots. No data migration is needed.

## 0.96.0 to 0.97.0: optional dependent deletes

No data migration is needed. Existing opt-out SQL and foreign-key DDL are
unchanged. To run dependent hooks and Changed subscriptions, declare
`dependent_deletes` on each participating GraphQL entity and attach a
`StaticDependentDeletes::<Backend>::new(RuntimeDependentLimits::new(rows, depth)?)`
registry registering each entity with `.register::<Entity>()?` to schema data.
Opted-in root deletes require the registry and registration of that exact Rust
entity type; another entity/view sharing its physical table cannot substitute. Their bulk GraphQL delete and catalog
entry are omitted to prevent an authorization/limit bypass; remove explicit
`delete_many` shape, operation-authorization and AI-policy declarations, and call
the bounded single-row deletes. Repository delete helpers retain physical behavior. This release supports SQLite and
PostgreSQL single-column primary-key references; composite keys and MSSQL opt-ins
are rejected. Unknown physical dependents and cycles refuse the entire delete.

**Declare and opt in every deleting ancestor.** An opted-in entity's declared
`cascade` or `set_null` relation requires its parent to implement
`StaticDeleteEntity` for the same backend when it is non-`multiple`, or when it is
`multiple` with `emit_fk = true`. Non-`multiple` relations also require this when
`emit_fk = false`. The derive emits a compile-time
obligation, including when the parent is imported from another crate. Mark that
parent with `#[graphql_entity(dependent_deletes)]` and generate its writable
operations too; do not remove the check to retain a physical cascade.

**Database-only foreign keys are not compiler-checkable.** If no relation is
declared in code and the parent stays opted out, those children are deleted or
set null physically, with no dependent hooks or Changed events, even if the child
is opted in and registered. Opt the parent in too; planning then refuses unknown
or unmodeled dependencies instead of falling back to physical writes. Audit
other write aliases and trusted repository/raw-SQL delete surfaces as well.

Refusal versus success inherently reveals whether the root has dependents the
caller cannot write. The refusal hides dependent identity and count; it cannot
hide that binary outcome. Review that disclosure for the exposed root.

Each dependent enforces its own mutation assurance coordinate, including strict
classification, while preserving the caller's request context. Root admission
checks its entity/row policy before graph locks; direct root not-found results
and version-conflict errors retain their existing shape. Only dependent failures
become `Dependent delete refused`.

SQLite requires matching FK column affinities and implicit BINARY collation.
Because SQLite column metadata omits collation, any `COLLATE` token in a
registered table's stored SQL conservatively refuses (even explicit BINARY or a
comment/quoted token). PostgreSQL requires matching declared types/type modifiers
and identical deterministic collations for collatable types. Extension/domain
key types (including citext) and blank-padded character keys refuse because their
equality with bound values is not modeled. Change an incompatible schema through
an explicit reviewed migration, or keep that graph opted out; the ORM never
rewrites it automatically. These checks protect both discovery and the final
referencer recheck.

PostgreSQL registered relations must be ordinary standalone heap tables. Before
each write, only the relation-kind, inheritance/partition and rewrite-rule guard
from planning is repeated: it refuses inheritance parents/children,
partitioned tables/partitions, non-`_RETURN` rewrite rules, views and foreign
tables. Trigger validation, physical-FK validation and hidden-FK detection run
only during planning. SQLite performs no per-write catalogue revalidation; it
has no PostgreSQL inheritance, partitioning, rewrite RULE or foreign-table
equivalent, and registered SQLite views refuse planning.

**Mutation hooks must not run DDL during a dependent delete.** Hooks are trusted
host code. Creating triggers (including SQLite TEMP triggers), adding foreign
keys or creating cascading tables inside a hook is unsupported and is not
detected: no full catalogue recheck runs after hooks. Such changes can introduce physical writes
outside the authorized plan. The narrower PostgreSQL guard catches a newly
installed rewrite rule, but this is not general hook-DDL protection. Keep DDL
outside dependent-delete hooks; broader revalidation is tracked in
[#391](https://github.com/Dastari/graphql-orm/issues/391).

The root's Before hook runs before dependent authorization, so a refused cascade
may already have caused side effects outside the database, as with a direct
delete whose SQL later fails; defer external work until after commit.

Existing `notify_with` callbacks run after the graph commits with the original
GraphQL context. Native RLS that can hide dependents refuses rather than cascading
unseen rows. All dependent field-policy denials refuse the delete. Unmodeled database triggers
on registered tables refuse planning; retain those schemas opted out or move the
behavior to explicitly authorized ORM mutation hooks before opting in.

## 0.95.1 to 0.96.0: Changed admission and subscriber revocation

Clients selecting a generated static/derived `Changed` root must select exactly
one root-field occurrence per operation, even with aliases, fragments or
`@skip`/`@include`. Split multi-root operations into separate subscriptions.
Detect refusal through `errors[].extensions.code == "subscription_root_limit_exceeded"`;
admission happens before event receivers open or record reads. Generated
`schema_builder` helpers install admission automatically. Manually assembled
schemas must add `.extension(GeneratedSubscriptionAdmission(vec!["recordChanged"]))`
from `graphql_orm::graphql::subscriptions`, listing every generated Changed
field's actual GraphQL name; this also covers skipped generated roots alongside
custom sibling sources. A generated resolver without this request-private admission
mark refuses before opening a receiver or calling authority policies, with
`SUBSCRIPTION_ADMISSION_REQUIRED`. A root name missing from the configured
extension is treated the same way. Generated schema builders are unaffected.

Generated keyed, unkeyed and propagated streams now recheck the subscriber's own
resolver authentication, scopes, assurance and entity access on an independent
timer. A definite denial produces one sanitized `FORBIDDEN` error and ends;
reauthenticate or regain authority, then subscribe and refetch. Typed host/DB
errors and infrastructure error categories instead produce
`SUBSCRIPTION_CONTINUITY_LOST`; resubscribe and refetch when the host recovers.
Both use a router `next` frame with `errors`, then `complete`.

The base period defaults to 30 seconds. Configure before building the schema,
for example
`db.with_subscription_authority_recheck_interval(Duration::from_secs(10))`;
use `Database::set_subscription_authority_recheck_interval` or the
`DatabaseBuilder::subscription_authority_recheck_interval` option as alternatives.
Values clamp to 1–300 seconds. Each period adds independent 0–10% positive
jitter (default scheduled delay 30–33 seconds). Existing streams retain their
setting. Timers require stream polling, and host latency/backpressure can delay
checks and delivery; this is not a hard wall-clock revocation deadline.

No write, including an unmatched, action-filtered or row-hidden write, triggers
a forbidden frame or resets the timer. All per-event subscriber and delivery
fence denials remain silent, as do row/key/field/provenance denials. Diagnostics
buffered by a host policy during a dropped event are discarded and
cannot appear on later frames; hosts need no changes for this correction.
Closure and continuity-loss signals retain their existing timing properties.
Lag is checked before filtering: hidden write volume can exceed the shared
channel capacity and trigger `SUBSCRIPTION_CONTINUITY_LOST`, even before a revoked
subscriber's next timer check. The frame omits keys, payloads and skipped-event
counts, but its occurrence and timing remain observable (Related to
[#387](https://github.com/Dastari/graphql-orm/issues/387)).
Hosts must expose current session expiry/revocation through current checks and
preserve typed errors or infrastructure codes for host failures; source-free
authored refusals count as denials, not infrastructure failures.

Runtime-IR live authority still uses an undifferentiated host grant/denial API,
so its denials withhold events silently. CacheSync is unchanged; its separate
event-triggered termination channel is tracked in [#384](https://github.com/Dastari/graphql-orm/issues/384).
No data migration is needed.

## 0.95.0 to 0.95.1: in-memory SQLite lifetime

No data migration or caller changes are needed. ORM-owned in-memory SQLite pools
now disable idle/lifetime retirement, keep at least one pooled connection and
retain an unleased shared-cache keeper for the pool lifetime. Replaced connections
see the same schema and rows. Memory URLs use shared cache internally, but every
pool receives a unique internal name unless the URL explicitly requests
`cache=shared`. Only that opt-in retains a named URL's name and permits sharing
between pools. Omitting `cache` and specifying `cache=private` both retain
isolation. Explicit pool sizes remain supported. Raw pools passed to `Database::new` retain caller-owned lifetime rules.
A pool still fails normally when closed; memory databases are not durable across
process exit. Router 0.8.2 adds optional owned-listener startup (`run_with_listener` and Unix
`--listen-stdin`) for race-free executable tests; default startup is unchanged.

## 0.94.0 to 0.95.0: opt-in runtime identity and live contracts

Breaking Rust IR construction: add `node_identity: None` and
`live_subscriptions: None` to existing `RuntimeCollection` literals. Handle the
new `InvalidNodeIdentity` and `InvalidLiveSubscriptions` diagnostic variants in
exhaustive matches. `RuntimeReadPurpose` also gains `NodeLookup`,
`SubscriptionRegistration` and `SubscriptionDelivery`; authorize these explicitly
if using exhaustive purpose dispatch. Use `RuntimeReadCheck::operation_purpose`
for that distinction on relation-filter targets as well. Older serialized schemas omit both declarations and keep
byte-identical canonical fingerprints, SDL and operation catalogs. No data
migration is needed for existing consumers that remain opted out.

Opted-in hosts select an existing integer version column, remove it from client
write inputs, compare it through `expected`, and rebuild the runtime mutation
environment/request fingerprint. If a column is needed, add/backfill it through
an ordinary owned migration first. The original `id` is preserved. Live collections use derived `Int`/`UUID`
scalars in shared mutation/subscription key inputs; stored scalar fields retain
their existing runtime types. Install a
trusted committed-event source and current registration/delivery authority; wire
publication through existing transaction hooks and `MutationContext::defer`.
Every reload and release intersects current registration and delivery eligibility,
so authorizers must allow repeated checks for both purposes without a frame.
Each subscription operation containing a generated runtime live root must select
exactly one root-field occurrence, including aliases, fragments, repeated fields
and skipped fields. Split multi-root operations into separate subscriptions;
detect refusal by `subscription_root_limit_exceeded`. The key limit bounds that
single root's list entries before deduplication. A revoked or field-denied grant
quietly withholds events and leaves the stream open, matching derived behavior.
Other grant errors, reload errors and restrictions changing at a prepared
row/removal's final release terminate uniformly with a continuity error then
completion, without remembered
key visibility. Loaded nullable NULLs qualify as captured-image evidence;
unloaded fields still deny. These corrections need no data migration.
Every removal requires the `deleted_images` opt-in and an authorized captured
pre-image, including an update that reloads after deletion. Native-RLS profiles
serve visible current-row updates but do not emit removals.
Deleted images require independent application policy and an asserted canonical
storage profile; native-RLS profiles explicitly refuse that opt-in. Custom opaque
subscription roots cannot yet be mixed with generated live roots; this fails at
composition, rather than dropping either root's fields. Derived behavior is unchanged.

Regenerate opted-in client schemas/catalogs, handle uppercase continuity errors
with resubscribe/refetch, and keep database-auth/cursor partitions current.
The automatic AI query compiler keeps typed lists usable; the polymorphic node
root is deliberately not provider-exportable. See the canonical
[runtime subscriptions guide](docs/reference/graphql-orm/runtime-subscriptions.md)
for declarations, producer ordering, evidence rules and client compatibility.
AI 0.124.0 updates compatible fixtures only; no persistent AI schema migration.

## 0.94.0 to 0.95.0: runtime search catalog parity

No data migration or consumer code change is needed. Runtime-schema hosts that
compose searchable collections with `finish_with_semantic_catalog` can now do
so without an SDL/catalog argument mismatch. Regenerate saved semantic catalogs
and operations for those compositions; detect the correction by checking that
the searchable list descriptor contains `search: RuntimeSearchInput`.
Non-searchable collections and relation-page arguments are unchanged. Existing
query authorization, search bounds and backend support remain unchanged.

## AI 0.123.0 to 0.124.0: media fixture isolation

No consumer action or data migration is needed. Only tests change: media fixtures
share a guard around the process-wide bounded decoder pool. Real turns still
refuse a busy pool with `ToolExecutionFailed`, which can surface as a safe
provider failure; no authorization, budget, lease or effect-replay rule changes.

## AI 0.123.0 to 0.124.0: optional Codex read-marker tolerance

No data migration is needed. Strict hosts need no change. Process adapters may
opt in with `AiCodexAppServerProtocolActor::with_ignored_read_state_notifications()`
and discard `IgnoredNotification` without reporting progress or resetting liveness.
Only the closed read-marker payload qualifies; unknown methods, requests and item
kinds remain refused, as do cleanup frames. Detect ignored traffic through
`ignored_notification_count()` and method-only tracing warnings (32 per actor).
Version readiness remains authoritative (Related to #333). See the
[AI migration guide](crates/graphql-orm-ai/MIGRATION.md) for the complete contract.

## 0.93.0 to 0.94.0: paginated relations over SQL expression columns

Upgrade if you run ORM 0.92.0 or 0.93.0 with a paginated relation whose target has a column read through a SQL expression: MSSQL `mssql_money`, confirmed by a native test, or a PostgreSQL spatial column, which takes the same code path but was not run. Those relations return `INTERNAL_ERROR` on those two versions. The failure exposes no data. Detect it by that error on a paginated relation whose target declares `mssql_money` or a spatial field. No data migration is needed, and unpaginated reads were not affected. Test fixtures and CI backend lanes also change, with no consumer effect.

## 0.93.0 to 0.94.0: relations beside a generated object

This is breaking for one shape. No data migration. Entities that already compile need no change, with one exception: a
`GraphQLSchemaEntity` that also derives `GraphQLRelations` and has relation fields now fails to compile
with a message naming `schema_only = true`; add `schema_only = true` to its `#[graphql_entity(...)]`.
An entity that derives `GraphQLEntity` with `GraphQLRelations` and relation fields but no
`#[graphql(complex)]` never compiled; it now reports one error. Derive `async_graphql::SimpleObject`,
add `#[graphql(complex)]` and `#[graphql(skip)]` on each relation field, and give each target a
`BatchLoadEntity` impl; `node_id` and a managed version then work on that entity. See
[relations and foreign keys](docs/reference/graphql-orm/macros-and-attributes.md#relations-and-foreign-keys).
Detect it with `cargo check`: the error starts "GraphQLRelations needs a complex object".

## 0.93.0 to 0.94.0: single-row callback error privacy

This security-improving public error contract change is breaking for consumers
reading driver text from generated single-row create, update, upsert or delete
errors, including default propagating `notify_with` failures. Generated field-policy and
entity-policy callback boundaries and generated single-row row-read callbacks
follow the same rule; clients reading their driver text are also affected. Those callbacks now
use the bulk refusal classifier: when `async_graphql::Error.source` is `Some`
and there is no string `extensions.code`, the client receives the safe ORM
category/message/code. Direct SQLx sources use the same SQLx category mapping as
bulk; other sources receive `internal error` / `INTERNAL_ERROR`.

Here “source” means the error's own type-erased `source` field is populated,
not that `std::error::Error::source()` on the wrapped value returns another error.
The blanket `From<T: Display>` used by `?` populates it even for a leaf error.
A host's custom `From` returning `Error::new` leaves it empty and remains an
authored refusal, even without a code. Authored messages, codes and all extensions
are preserved, including source-bearing errors with an explicit string code.

Audit callback `?` conversions and client assertions that match database text.
For text intentionally safe for clients, explicitly return `Error::new(message)`
or set a string `code` extension. Detect the change by testing failing callbacks:
responses now carry safe ORM codes instead of driver details. Internal diagnostics
follow the existing bulk server-only reporting path controlled by
`GRAPHQL_ORM_LOG_INTERNAL_ERRORS`; no new logging destination is added.
Notifications still run after commit, so a propagated notification error does
not undo a committed write. No data migration or SDL change is needed.

## 0.93.0 to 0.94.0: exact receiver-purpose admission (opt in)

No data migration is needed. Existing callers and signed operation formats are unchanged.
Hosts adopting admission enable ORM `receiver-admission` (which enables `auth-agql`), register exact reviewed named queries,
issue `graphql_orm_receiver_purpose` with `ReceiverPurposeV1::bind`, and call
`AgqlReceiverRegistry::admit` on bounded raw HTTP JSON before constructing request context.
Use the sealed result to obtain scopes or `into_request`. Old tokens without the claim
are refused on this new path. A token carrying the claim cannot skip admission: the ORM's
identity paths refuse it or give it no authority, on every route. Credentials without the claim
are unchanged, and nothing issues that claim unless a host adopts this. Supply authoritative
parent-session and current scope/tenant policy adapters. See
[receiver admission reference](docs/reference/receiver-admission.md).

## Codex executable version admission (AI 0.123.0)

Opt in to exact release matching; no declaration preserves existing behavior.
No data migration is needed; `AI_SCHEMA_MODULE_VERSION` is unchanged because
this is an in-memory policy.

```rust,ignore
let registration = registration.with_supported_versions(
    AiCodexAppServerSupportedVersions::exact(["0.165.0", "0.166.0"])?
);
let status = pool.check_version_readiness(&registration).await;
if !status.is_ready() {
    // Feed status.reason_code() into existing service readiness; admit no model work.
}
```

On a Codex self-update, review the new release and update both the allow-list and
the registration's executable SHA-256/version. Missing, malformed, failed, unsupported
or identity-mismatched observations fail closed when declared. Custom factories must
implement `observe_version` and attach fresh `AiCodexAppServerVersionObservation`
through `AiCodexAppServerLaunchedProcess::with_version_observation` on every launch;
the additive defaults report missing. Readiness never uses credentials or model budget.
Launch refusal is proven pre-transport; strict deletion and fresh absence confirmation
remain available without turn authority. See the [provider contract](crates/graphql-orm-ai/docs/provider-sessions-and-hosted-activity.md#codex-executable-version-admission-ai-01230) for image-binding,
isolation, bounds, failure codes and migration details.

## 0.92.0 to 0.93.0: after-commit callback documented

No action and no data migration is needed. `MutationContext::defer` keeps its signature and behaviour; it
gains rustdoc and tests. Applications that spawn a delayed task from a hook to wake a worker can switch
to `hook_ctx.defer`, which runs after the commit and never after a rollback, and should keep the durable
job row in the transaction because the callback is lost by a crash after commit. See
[After-commit work](docs/reference/graphql-orm/runtime-and-writes.md#after-commit-work).

## 0.92.0 to 0.93.0: transforms once per input row

This is a breaking behavior change: ORM/macros move together to 0.93.0.
No data migration is needed. Search for `WriteInputTransform` implementations.
Review non-idempotent transforms (appending, counting, allocating, or external
side effects): repository insert now calls once instead of twice; bulk update
calls once per matched row instead of once for the first row. Each row starts
with the original input, and row-dependent outputs are written independently.
Remove duplicate-call compensation. Applications can remove blanket bulk-update
refusals or duplicate per-row hook validation added solely because transforms
could not see every existing row. Keep the actual validation in `before_update`.
A refusal rolls back the whole bulk write and GraphQL returns `success: false`,
the authored message and `errorCode`. Ordinary transaction/helper writes now
report `Repository`; `InternalMutationHook` is reserved for writes executing
inside mutation hooks. Do not use origin to compensate for duplicate calls.
External side effects are not transactional; defer them until after commit.
Fixes #284.

## 0.92.0 to 0.93.0: generated mutation shape selection

Nothing changes unless you add `mutation_shapes`. An application that refuses unwanted generated mutations at run time can now remove them from the schema instead:

```rust
#[graphql_entity(table = "orders", plural = "Orders", mutation_shapes = "create,update")]
struct Order { /* ... */ }
```

The schema then has `createOrder` and `updateOrder` only. Selectors are `create`, `upsert`, `update`, `update_many`, `delete` and `delete_many`. Disabled mutations vanish from the SDL and the operation and semantic catalogues (so AI tool profiles and router exports omit them), along with input and result types that only they used. Clients must refresh pinned SDL and generated types only for entities that opt in, and any client still calling a removed mutation now gets a validation error. Repository APIs, relations, hooks, `Changed` subscriptions and authorization are unchanged. `schema_roots!` `generated_mutations` still removes an entity's whole mutation object and wins over `mutation_shapes`; `append_only` entities accept only `create`. A selector the entity cannot generate, or an `operation_authorization` or `ai_mutations` category the selection removes, fails to compile. No data or schema migration is needed.

## AI 0.121.0 to 0.122.0: failure classification and retry refusal

GraphQL retry refusals retain `AI_CONFLICT` and add the content-free
`extensions.retryRefusal` reason. Rust callers can match `AiError::RetryRefused`.
Closed local preflight refusals (validation, authorization, context, attachments,
and audits) now report `provider_pre_transport_failed` after
capacity is released. Generic persistence failures remain uncertain.
No data migration is needed; AI schema module remains `0.76.0`.

Retries of `provider_pre_transport_failed` and `provider_budget_denied` now also
require committed evidence that no turn in the whole run may have dispatched.
A clean last turn cannot authorize replay of an earlier possible effect.

## AI 0.121.0 to 0.122.0: catalogue-change regression coverage

No consumer action or data migration is needed. This patch adds regression tests
only; runtime behavior and AI schema module version remain unchanged.

## 0.92.0 to 0.93.0: child-delete parent invalidations

No data migration is needed. Consumers of `Changed` on relations configured with
`propagate_change = "up"` now receive child-delete invalidations when they can
read the current parent, even if they cannot read the child. Refresh authorized
parent queries on `changeKind: PROPAGATED`, including `action: DELETED`. Use
`changeKind` to distinguish a child invalidation from a direct parent deletion;
do not remove the parent solely because the action is `DELETED`. Detect
this case by null `sourceEntity` and `sourceId`; `id`/`key` identify only the parent.
Remove parent-touch hooks or client signals added as a #290 workaround to avoid
redundant refreshes. A bulk deletion of N children emits N events per parent/path,
matching current updates; no transaction coalescing is introduced. Subsequent hops
still require current intermediate rows and relation authorization, within the
existing 16-hop/256-target bounds. Missing or deleted parents emit nothing.
Direct deleted-preimage authorization is unchanged; no key-only direct-delete
opt-in is added.

## 0.92.0 to 0.93.0: generated compile cost

No consumer action or data migration is needed. ORM/macros share internal SQL and semantic metadata builders; filter SQL, bind order, NULL handling, SDL and public contracts are unchanged.

## 0.91.1 to 0.92.0: bulk post-commit notifications

**ORM/macros 0.92.0:** existing `notify_with` handlers now run once per committed GraphQL bulk row. Search for `notify_with` (or `notify`) on entities using bulk mutations and review handler cost and idempotency. A GraphQL bulk write matching more than 1,000 rows on an entity with a handler used to succeed and now refuses before writing, with `success: false` and `errorCode: INVALID_INPUT`, so split larger batches. Otherwise bulk writes with handlers return committed counts plus nullable `notificationErrors`; do not retry when `success` is true. Single-row callers can opt into `notify_on_error = "report"` and install `PostCommitErrorHandler`. Refresh pinned SDL/client types and initialize `notification_errors` in bulk result struct literals (or use constructors). No data migration is needed. Fixes #330 and #331.

## 0.91.1 to 0.92.0: bulk refusal payloads

Two details of this rule. A callback failure that reached its `async_graphql::Error` through `?`, so with a source and no `code` extension, is not an authored refusal: its text stays private, and the bulk client sees the safe category. Give a refusal a message with `Error::new`, or set a `code`, to have it reach the client. And repository callers that matched `sqlx::Error::Protocol` to find a public refusal should use `OrmPublicError::from_sqlx`, because a refusal now travels as a private type inside `sqlx::Error::Decode`. Its text still contains the stable `graphql-orm-public:<CODE>`.

No data migration is needed. Generated bulk update/delete refusals from hooks,
row policies, transforms and field policies now return `success: false`, the
original `error` message, and nullable `errorCode` with the original string code.
Unexpected database failures retain safe messages and codes. Select `errorCode`
in bulk client queries; refresh pinned SDL and generated client types. Error
codes absent from the callback remain null. Bulk result Rust struct literals
must initialize `error_code` (or use the existing constructors).

SQLx adapters now carry refusals with a private typed error rather than a protocol
string. Use `graphql_error_from_sqlx` to recover the authored GraphQL message/code;
do not match `graphql-orm-public:` strings in SQLx errors.

## 0.91.1 to 0.92.0: rejected field writes fail the mutation

No data migration or schema change is needed. Consumers are affected if a generated
mutation with a field `write_policy` receives `false` from `can_write_field` and
previously relied on success after dropping that input. Search entity declarations
for `write_policy`, inspect their `FieldPolicy` implementations, and test denied
optional create/upsert inputs and denied optional or required update inputs.

By default these writes now fail with a forbidden error naming the GraphQL field,
including bulk updates, and write nothing. Single-row denials are GraphQL errors with
`extensions.code = "FORBIDDEN"` and `extensions.deniedWriteField` containing the
public field name. Bulk denials use the payload `error` and `errorCode = "FORBIDDEN"`
with the public field name in the message. Adjust clients to handle refusal or
stop sending fields they cannot write. To preserve legacy omission deliberately,
add this method to your existing `impl FieldPolicy`:

```rust,ignore
fn ignore_denied_field_write(&self, entity: &'static str, field: &'static str) -> bool {
    entity == "Record" && field == "note"
}
```

Return `true` unconditionally for a global compatibility opt-out. It applies only
to generated paths that previously dropped inputs: optional create/upsert fields
and supplied update fields of either nullability. Required create/upsert fields
still fail on denial. Policy errors and missing-provider errors still propagate;
repository field authorization remains strict. Omitted update fields remain untouched.

## 0.91.1 to 0.92.0: type-aware implicit timestamps

String (including optional String) fields named `created_at` or `updated_at` with
no explicit default now get an RFC 3339 UTC SQL default on newly created columns.
Integer fields still use Unix epoch seconds. String `#[date_field]` columns use
native timestamp expressions on PostgreSQL/MSSQL and RFC 3339 on SQLite; static
DateTime defaults convert to runtime `CurrentTimestamp`. Generated writes to a non-host-managed
physical `updated_at` column also use the field type, even when the caller omits it.
Raw SQL UPDATE does not fire a default. Host-managed timestamps retain supplied
values; explicit SQL defaults and `default = false` keep their existing meaning.

No automatic data migration is performed: existing rows are never rewritten.
Catalog equivalences are comparison-only: the shared default canonicalizer and
existing default-expression hash inputs remain unchanged.

MSSQL introspection now retains NVARCHAR lengths (including MAX), which it
previously omitted. Physical schema hashes containing NVARCHAR columns therefore
change, and any saved MSSQL migration plan using the old source hash must be
regenerated from the live catalog before use via
`db.schema().plan_migration_to_entities(...)` under `PlanOnly` or
`ExternalWritable` schema policy. Inspect `CHARACTER_MAXIMUM_LENGTH`
in `INFORMATION_SCHEMA.COLUMNS` to detect these columns. No rows or defaults are
changed by this catalog correction; integer-only schemas retain their hashes.

Reopening accepts the exact old epoch default on a text column in place of the new
implicit expression, without rebuilding the table or altering its default. Thus
omitted inserts into existing columns continue to produce digit strings until an
operator explicitly changes the stored default. This compatibility rule also
applies when those exact expressions are explicitly declared; use an explicit SQL
migration to change between them on an existing text column.

Detect affected columns by inspecting entity metadata for String fields with the
Rust names `created_at`/`updated_at`, no explicit default, and database catalog
defaults (`PRAGMA table_info` on SQLite, `information_schema.columns.column_default`
on PostgreSQL, `sys.default_constraints` on MSSQL). The old expressions are
`unixepoch()`, `EXTRACT(EPOCH FROM NOW())::bigint`, and
`DATEDIFF_BIG(second, '1970-01-01', SYSUTCDATETIME())`, respectively. Audit stored
values too: digit-only strings indicate legacy epoch seconds; RFC 3339 parsing
identifies timestamp strings. A supplied application value may use either format.

Consumers that need uniform values must explicitly migrate the default and, if
wanted, convert only validated epoch-second rows to UTC timestamps in an owned,
reviewed data migration (SQLite requires a table rebuild to change a default).
Alternatively declare `timestamp = "host"` and supply canonical strings yourself.
For example, replace the identifiers below with the inspected table/column:

```sql
-- PostgreSQL: changes future omitted inserts only.
ALTER TABLE records ALTER COLUMN created_at SET DEFAULT
  to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"');
-- MSSQL: first drop the inspected sys.default_constraints constraint, then:
ALTER TABLE records ADD DEFAULT
  (CONVERT(varchar(27), SYSUTCDATETIME(), 126) + 'Z') FOR created_at;
```

For SQLite, rebuild the table in a transaction with the same schema, indexes and
foreign keys, changing only the default to
`(strftime('%Y-%m-%dT%H:%M:%f000Z','now'))`; copy every existing column verbatim,
validate foreign keys, then swap tables. Do not convert row values implicitly.

Mixed digit/RFC 3339 text sorts by the database's text collation, not instant: under
binary ordering modern epoch strings starting with `1` precede ISO dates starting
with `2`, regardless of their actual time; different digit lengths and offsets add
further discrepancies. Keyset paging uses this same stored ordering and key tie
breakers. Normalize values before relying on chronological pages; discard old
cursors after normalization and restart paging. No migration is needed for integer
columns or applications intentionally retaining existing text representations.

## AI 0.120.2 to 0.121.0: finite provider session cleanup

Handle `AiProviderSessionState::CleanupExhausted` in exhaustive matches and apply
AI schema module `0.76.0` before restarting all workers. No row data migration is needed.
Custom Codex process adapters must implement bounded absence confirmation.
Cleanup retries grow and stop, retaining the protected cursor for investigation;
see the [AI migration guide](crates/graphql-orm-ai/MIGRATION.md#01202-to-01210-finite-provider-session-cleanup).

## 0.91.1 to 0.92.0: relation denial contract

No data migration is needed. Find queries selecting generated to-one relations
and clients inspecting `FORBIDDEN` at those relation paths: a target rejected
by `can_read_row` now returns null without errors, matching a physically absent
target. Collections still exclude rejected rows. Entity denials and relation-field
`read_policy` denials remain errors, including when the target is absent.
Declared relation-field read policies are now enforced before loading targets;
a missing provider remains a fail-closed configuration error. Audit relation
fields bearing `#[graphql_orm(read_policy = "...")]` and supply their FieldPolicy.
Generated to-one fields remain nullable; a handwritten non-null wrapper must
handle unavailability with the same error for denied and absent targets, and
GraphQL requires propagation to the nearest nullable boundary; the pinned
runtime currently omits a failed handwritten non-null field while retaining
siblings. Use the generated nullable relation rather than relying on that
non-compliant wrapper behavior. Nested relation
selections on Changed snapshots remain rejected at admission.

## 0.91.1 to 0.92.0: relation-bearing identity fields

No data migration is needed. Complex entities deriving `GraphQLRelations` can
opt into `node_id` and automatically serve a readable managed version as
`RecordVersion`, including Changed snapshots. Existing composed handwritten
version fields remain supported. Consumers can remove an equivalent handwritten
`RecordVersion` resolver; its declared version column still controls read policy
and subscription availability. Inspect the entity SDL for `NodeId`,
`RecordVersion` and `@key(fields: "NodeId")` to detect the generated contract.

## 0.91.1 to 0.92.0: keyset cursors bind entity and filter

Restart in-flight keyset pagination after upgrading: a generated keyset cursor, scan continuation or protected runtime GraphQL cursor issued by 0.91.1 or earlier may be refused once with `CURSOR_INVALID` (`invalid_cursor` at runtime). Configured-order cursors now name their entity; scan and `MutationContext` keyset reads bind the caller's filter as filtered `recordsKeyset` already does; protected runtime cursors authenticate the caller's `where` digest. Nothing else changes for correct clients, and none of it affects stored data, so no data migration is needed. A client that reused one cursor with a different filter or on another entity now receives `CURSOR_INVALID` instead of a page; detect it by that error code. Value drift while paging is unchanged and is documented in the [pagination guide](docs/reference/graphql-orm/pagination-migration.md#value-drift-is-inherent-to-keyset-paging). `RepositoryEntity` and handwritten filters, and unprotected runtime cursors, remain unbound to the filter.

## 0.91.1 to 0.92.0: authorized static collection filters

Related-row filters are read-only. Bulk updates and deletes (including bounded repository
and `MutationContext` operations) reject relation filters anywhere under `and`, `or`,
or `not` with `invalid_input` before writing. Select authorized rows through a read
first and use supported key-based mutations when needed. No data migration is needed.

No data migration is needed. Opt in with `#[relation(..., multiple, filter)]` on an unconditional public collection relation. Its generated Where field accepts a list of target Where alternatives, including nested opted-in collections. Every traversed entity must provide `Complete` SQL read visibility or `Unrestricted`; callback-only/prefilter policies are rejected. Relation field policies and spatial combinations are unsupported and fail closed. Existing declarations require no changes.

Filtered keyset cursors now bind the caller-visible typed filter input. Clients must restart filtered keyset pagination after upgrading (old cursors return `cursor_invalid`), when changing filters. Unfiltered cursors retain their identity. Private SQL visibility parameters are excluded from cursor fingerprints; ordinary per-request authorization still applies. Generated GraphQL list, keyset/scan and aggregate roots prepare relation filters under request authority; unprepared filters in context-free repository helpers are rejected. The preparation budget is eight levels and 128 filter nodes, with at most 512 binds per related predicate.

## 0.91.1 to 0.92.0: private and negated read predicates

No data migration is needed. Existing policies and working keyset roots are unchanged. Policies may opt into `ReadPredicate::column::<Backend, Entity>("column", ReadPredicateOp::Gt, SqlValue::Int(bound))` for private persisted columns and `.not()?` for SQL negation. UNKNOWN remains UNKNOWN and does not authorize a row. Policies that always return `Prefilter` or `CallbackOnly` should omit `keyset` from `query_shapes` and use bounded `scan` instead; detect these by `AUTHORIZATION_MISCONFIGURED` on every keyset request.

## 0.91.1 to 0.92.0: aggregate counts from two subgraphs, test only

No action is required, and no data migration. This item adds a test and changes no runtime behaviour. A consumer who set `aggregate = false` on an entity only to avoid the aggregate result-type collision between two subgraphs can restore `aggregate = true`: the shared result objects have been `@shareable` since 0.82.0. A generated aggregate still needs a row policy whose `read_visibility` is `Complete` or `Unrestricted`; with a callback-only policy it is refused, which is intended.

## 0.91.1 to 0.92.0: selected connection queries

No consumer action or data migration is needed. Upgrade ORM and macros together. Static top-level and relation offset connections omit SQL for unselected components; selected values and authorization are unchanged. Detect the change by observing one statement for count-only or row-only pages. Existing direct connection fetch methods still return complete connections. The additive `ConnectionSelection` and `fetch_connection_selected_with_auth` support callers that intentionally accept placeholders for unselected fields.

## 0.91.1 to 0.92.0: narrow relation pagination windows

No consumer action or data migration is needed. SQL-pushed static paginated relations on SQLite, PostgreSQL and MSSQL fetch full entities only for the requested page. GraphQL schemas, rows, totals, ordering and read policies are unchanged. Hosts can identify the optimization by the primary-key join outside the relation window in emitted SQL. Count-only GraphQL selections still load the requested page; selection-aware loading is a separate change.

## 0.91.1 to 0.92.0: dedicated schema export builds

No data migration is needed. Normal builds require no changes. Export tools may
opt into the macro crate `schema-export-only` feature only in a dedicated build.
Cargo unifies features: one dependency enabling it stubs all consumers of the same
macro package in that build graph. Inspect `cargo tree -e features -i graphql-orm-macros`
and remove it from production graphs. See [schema export](docs/reference/graphql-orm/schema-export.md).

## AI 0.120.1 to 0.120.2: Codex 0.166.0, and ORM 0.91.0 to 0.91.1

Update if you run Codex 0.166.0: earlier AI releases fail its turns. No API, schema, configuration or data change. ORM and macros 0.91.1 change no code. See the [AI migration note](crates/graphql-orm-ai/MIGRATION.md#01201-to-01202-codex-01660-lifecycle-timing).

## 0.90.1 to 0.91.0: isolated runtime search ranking and fenced backfill

- **SQLite scores change.** Runtime search on SQLite now scores each row from its own document (`1.0·nA + 0.7·nB + 0.4·nC + 0.1·nD`, weighted matched-phrase counts) instead of `bm25`. Scores no longer depend on rows the host's grant hides. Their scale differs from `bm25`, so review any SQLite `minScore` thresholds; one match in a title (A) scores 1.0. PostgreSQL scores are unchanged.
- **Relevance cursors restart.** A relevance-ordered search cursor issued before 0.91.0 is refused with `cursor_invalid`, on both backends. Clients restart from the first page. Other cursors are unaffected.
- **Backfill with the current schema.** `backfill_runtime_search` now refuses a schema whose search declaration differs from the stored index, with `RuntimeMigrationDiagnosticCode::SearchConfigurationMismatch` diagnostics and no writes. Pass the schema the index was last migrated to. A host job that may outlive a migration should treat this diagnostic as "reload the schema, then retry".
- **Exhaustive matches.** Add an arm for `RuntimeMigrationDiagnosticCode::SearchConfigurationMismatch`.
- **Optional.** Read `RuntimeReadCheck::search` instead of inferring search from `"search"` filter operations, and deny modes you do not offer. Declarations may now combine `RuntimeSearchTokenizer::Porter` with `remove_diacritics: true`.
- No data migration, search rebuild or schema change is needed. Existing search storage, metadata and readiness are reused as they are.

## Dependency advisory remediation

Refresh downstream lockfiles and rebuild to adopt the corrected Tokio, ctutils,
zstd-family and S3 SigV4a dependency versions. Package APIs, entity declarations
and persistent schema generation are unchanged; no data migration or AI schema
module version change is needed. RUSTSEC-2026-0387 remains explicitly accepted
for crypto-bigint 0.5.5 through the verification-only JWT paths under the
[scoped disposition](docs/reference/dependency-security-disposition.md#owner-accepted-crypto-bigint-055-disposition).
This acceptance does not cover a host using Auth's private EC signing API.

## Router binary notice refresh

The workspace release can attach router 0.8.1 built for `x86_64-unknown-linux-gnu` with `auth-agql`, together with its SBOM, notices, exact source archives, checksums and attestations. The notice-review refresh changes no runtime, configuration or stored data. For consumers replacing the older 0.6.3 archive, follow the [router migration guide](crates/graphql-orm-router/MIGRATION.md), including canonical Auth 0.24 types for Rust hosts and the repaired certificate-distrust trust roots. Binary publication remains conditional on the complete release gates and protected owner approval; this preparation does not assert that an archive has been published.

## 0.90.0 to 0.90.1: composite subscription authorization

Composite-key and external-read-only Changed roots now accept `operation_authorization(categories = ["subscription"], ...)`, with the same scope enforcement and catalogue/router declarations as single-key roots. Declare the intended subscription scopes explicitly; upgrading does not infer them from read-operation scopes or replace entity/row/field policies. Generated descriptions no longer contain literal interpolation markers. No data migration is needed and the AI schema module version is unchanged.

### Existing database migration versions

The 0.90 series changes no schema generation, indexes, constraints, search storage, migration planner or migration-history semantics relative to 0.89.0 when entity declarations and backend configuration are unchanged. Operation authorization and resolver descriptions affect API metadata, not the persistent schema. This does not assert that an upgrade from 0.55 to 0.89 has an empty migration plan.

If an older upgrade plans work under an already-recorded version, retain the existing history and keep the refusal. Inspect the complete schema/RLS plan, assess backfills and destructive steps, then apply the reviewed target under a **fresh, never-recorded forward migration version** (and fresh module version for a changed managed module). Advance the host's startup target to that new version and validate/replan before reopening traffic. Do not delete migration history, reuse a recorded version, or mark unapplied work as applied. Take and verify the deployment's backup before applying a reviewed forward plan. Unrelated pre-existing drift can still yield pending work and must be reviewed separately.

## 0.89.0 to 0.90.0: restrictive empty filters and complete change provenance

- **Breaking filter semantics:** an explicit empty `in_list` or `or` now matches nothing, including GraphQL empty lists and partially populated multi-field authorization filters. Omit the operator to express no restriction. The same OR semantics apply to manually constructed `FilterExpression::Or` values. Empty `not_in` remains a no-op. An empty OR branch is an unrestricted filter and makes that OR true; do not use empty branches as placeholders for restrictions. Empty AND and NOT SQL behavior is preserved.
- **Catalogue/router:** regenerate generated Changed descriptors and their fingerprints. They now include trailing optional configured-case `keys: [<key type>!]`, matching the existing SDL. Remove downstream adapters that append `keys` before adopting this version. Single keys retain their scalar input type; composite keys use the entity key input object.
- **Subscriptions:** distinct authorized propagation paths can produce multiple events for the same target and origin. Treat these as invalidation notifications or deduplicate after receipt if appropriate. Every path still rechecks current source, relation and target authorization.
- No data migration is needed. No AI entities, indexes, constraints or persistent module semantics change, so `AI_SCHEMA_MODULE_VERSION` remains unchanged.

## 0.88.0 to 0.89.0: full-text search on runtime collections

- Add `search: None` to `RuntimeCollection` struct literals, and `score: None` to hand-built `RuntimeEdge` values. Existing runtime schemas keep their bytes, fingerprints, SDL and plans.
- Matches on `RuntimeSchemaDiagnosticCode`, `RuntimeMigrationDiagnosticCode` or `RuntimeQueryErrorCode` gain new variants.
- `RuntimeSchema::from_static_entities` now converts static entities with search instead of refusing them.
- To use runtime search, declare `RuntimeCollection::search`, plan the migration, and apply it with `apply_runtime_migration`. That backfills existing rows, unless you defer the backfill to a `backfill_runtime_search` job. Allow the `"search"` filter operation in your `RuntimeReadAuthority` for every searchable field the caller may read.

## 0.87.0 to 0.88.0: Changed stream continuity

- **Clients.** A generated `Changed` subscription can now end with one error, whose `extensions.code` is `SUBSCRIPTION_CONTINUITY_LOST` (the subscriber fell behind) or `SUBSCRIPTION_SOURCE_CLOSED` (the channel closed). Handle either by subscribing again, then refetching the state you show. Clients that treated the stream as endless see it complete after the error.
- **Rust code that calls a generated subscription resolver method directly.** The stream item is now `async_graphql::Result<ChangedPayload<_>>`; match on `Ok` for events. Schemas built with `schema_builder` need no change.
- **Capacity.** To change how far a subscriber may fall behind, call `Database::set_event_channel_capacity` before the first subscription or event. The default remains 256.

## 0.86.0 to 0.87.0: RecordVersion and catalogue record versions

- **SDL.** Entities with `#[graphql_orm(version = "managed")]` gain the read-only `RecordVersion: Int!` field. Clients that generate code from the SDL see one new field per managed-version type.
- **Name collision.** An entity that already exposes a field named `RecordVersion` next to a managed version no longer compiles. Rename that field.
- **Legacy `#[graphql(complex)]` entities.** They keep their own `SimpleObject` and do not gain the field. Add `RecordVersion` in their `ComplexObject` if clients need it.
- **graphql-orm-operation-catalog 0.7.0.** Code that builds `GraphqlEntitySemanticMetadata` with a struct literal must add `record_version: None`, or the version metadata. Wire payloads without the member are unchanged.

## 0.85.0 to 0.86.0: global NodeId and router node lookup

No change is required. To give an entity a global identity, add `node_id` to its
`#[graphql_entity(...)]`. Its primary-key fields must be non-null, readable String, UUID, integer
or boolean fields without a field-level read policy, and the entity must use the generated GraphQL
object (not `#[graphql(complex)]`). Enable the lookup in graphql-orm-router 0.8.0 with
`RouterConfig::with_node_lookup(NodeLookupConfig::new())`. Do not hand-write `NodeId` fields,
`interface Node` or `node` resolvers in services.

## 0.84.0 to 0.85.0: keyed Changed subscriptions

No change is required. Generated `<Entity>Changed` subscriptions gain an optional `Keys`
argument. To keep a set of on-screen records live, pass their keys in one subscription per type
instead of one subscription per record, staying within `Database::subscription_key_limit()`
(default 500). Clients that generate code from the SDL see one new optional argument.

## 0.82.0 to 0.84.0: managed record versions

No change is required. `#[graphql_orm(version)]` keeps its compare-and-swap-only behaviour.

To have every generated write advance a version, declare it `#[graphql_orm(version = "managed")]`.
Switching an existing `version` field to `managed` changes no column or default, so no schema
migration is planned. From then on, ordinary updates also advance it, so code that compared it
across ordinary writes should expect new values.

## 0.81.0 to 0.82.0: shareable aggregate result objects

The 0.82.0 candidate includes the fix originally prepared in the 0.81.2 source
checkpoint. Generated federation SDL marks `GraphqlAggregateResultRow` and
`GraphqlAggregateResultValue` `@shareable`, like `PageInfo`, so two subgraphs
with aggregate-enabled entities can compose. No stored-data migration is needed.
Subgraphs that disabled aggregates solely because those shared wrapper fields
collided may restore their entity-level aggregate opt-in after adopting the
qualified release. Entity read/aggregate policies and other authorization checks
remain required; sharing the wrappers grants no data access. Current runtime and
macros are paired at 0.82.0, not the historical source checkpoint's version.

## Published agql-auth 0.24.0 selection

The workspace selects published Auth `v0.24.0` instead of the full revision
selector. Its annotated tag `f2bbce2f1ddc7f33deafa0370073b9a7e91be8d7` peels to
the same reviewed commit `1f4b4bfb6d052d04e6c80b80cb7aa3d0c2ebaacd`; Auth source
bytes, version and behavior are unchanged. All direct hosts must select:

```toml
agql-auth = { git = "https://github.com/Dastari/agql-auth.git", tag = "v0.24.0", version = "0.24.0" }
```

Cargo treats revision and tag selectors as different sources even at the same
commit. Align the host, ORM, AI and router selectors, refresh their locks, and
verify exactly one Auth source locked to the full commit above. No data/schema
migration or new authorization grant is implied.

The [official release](https://github.com/Dastari/agql-auth/releases/tag/v0.24.0)
was published on 2026-10-28. Its `v0.24.0.json` records version `0.24.0`, the
commit above and Auth Cargo.lock SHA-256
`49af97991af195aeaaf9ea36c185a2981f509f877f23d83a69e8fadee10be13b`.
The JSON SHA-256 is
`0e803ce2ce4eaeba274e3bddc40a6415926538fdddbb0a67c11cf4505ffaed7c`, matching
the release's `SHA256SUMS`. Retain the full locked revision and tag together in
the eventual ORM release manifest. Auth publication does not publish this ORM
candidate or authorize downstream adoption.

## 0.81.0 to 0.82.0: exact static signed64 filters

Use `#[filterable(type = "int64")]` on `i64` or `Option<i64>` fields and
`Int64Filter` with native `i64` comparison/list operands. Existing `number` and
`IntFilter` retain their 32-bit input contract. Upgrade ORM and macros together.
No table or stored-value migration is required.

The `Signed64` scalar accepts exact integer literals and canonical decimal
strings in the inclusive signed64 range; output is a decimal string. SDKs must
map it to bigint or decimal strings, never floating point. Fractions, exponents
in strings, leading zeroes and overflow refuse. GraphQL JSON numeric variables
must reach the parser exactly; use decimal strings in JavaScript clients.
This is the filter operand scalar, independent of runtime `RuntimeInt64`.

All nine operators are supported. Empty in/notIn lists add no constraint (the
existing static SQL convention); comparisons and nonempty lists yield SQL UNKNOWN for NULL, including under
NOT/OR/AND, and only the final match boundary excludes UNKNOWN.
`isNull` composes with other operators using AND. Each list has a 256-member
bound, checked on borrowed raw objects at actual configured operator names
before cloning/decoding list elements, and recursively for native Rust callers.
GraphQL singleton-list coercion remains supported. Existing query-level
policy, depth, work and database bind budgets remain required. Generated
metadata advertises `Signed64` operands rather than GraphQL `Int`.

Generated list, keyset and authorized-scan GraphQL resolvers now check read
policies for every field referenced by a static filter, including nested
NOT/OR/AND, before list/count/scan SQL. This applies to all static filter
families. A predicate cannot bypass a field policy by selecting only another
field in the response. Providers receive the original public field identity
and policy key with no row (`record = None`), and must authorize that field's
use in a predicate; row and selected-field authorization remain independent.
Previously accepted filtered reads may now return forbidden or a missing-policy
error. No additional client scope or read authority is implied.

## 0.81.0 to 0.82.0: generated cross-crate upward Changed hooks

Public generated entities can now be the target of `propagate_change = "up"`
across Rust crate boundaries. Upgrade ORM and macros together. Generated
`__gom_propagation_key`, queue and propagation-driver hooks share the visibility
of the existing complete subscription key hook. They are hidden implementation
interfaces for trusted generated host code; callers must not construct events
from client input. No GraphQL operation, write permission or subscriber authority
is introduced. Repository-only entity hooks remain private, so they cannot be
cross-crate subscription targets. Public read-only entities retain their existing
read-only mutation and Changed restrictions.

The bridge retains transaction-bound target lookup, complete keys, provenance,
visited identities, hop/fanout limits and commit-before-emission. Propagated
GraphQL delivery additionally enforces each source/hop's own generated Changed
authentication mode, operation scopes and assurance coordinate, independently
of the root subscriber's requirements. Entity/row/selected-field/tuple authority
continues to be checked. Operation authority is rechecked after awaited row
checks and in the final proof after payload serialization. Existing subscriptions
whose principals lack a source/hop requirement now suppress those invalidations.

`SubscriptionEventSource::new` and `new_relation` now require a generated
source-operation authorization callback. This trusted-host constructor change
is deliberate: a row-policy callback cannot stand in for operation authority.
`assurance::enforce_operation_assurance(ctx, kind, field_name)` supports explicit
coordinates; `enforce_resolver_assurance` delegates to it for the current field.
No subscriber policy is evaluated inside transaction target materialization. Raw observer events do not enter that
trusted delivery channel. Existing overflow behavior is unchanged; this change
does not implement coalescing, durable replay or continuity signals.
Generated updates still propagate from the post-update row only. This release
does not establish invalidation of both former and new parents after a relation
moves; stale provenance is still suppressed rather than authorized by an old edge.

## 0.81.0 to 0.81.1: post-commit record release

No change is required. `RuntimeReadAuthority` gains `release_mutation_result`, whose default
calls `authorize_mutation_result` exactly as before. Override it to return
`RuntimeMutationRelease::Withhold` when a caller may write a row it may not view.

## 0.80.0 to 0.81.0: runtime actor stamps

Upgrade runtime/macros together. Opt-in; nothing changes for schemas that do not declare the new member. Breaking only at Rust compile time and for older readers of new documents:

- **Rust:** add `auto_actor: None` to `RuntimeField` struct literals (or use `..base` update syntax), and an arm for `RuntimeSchemaDiagnosticCode::InvalidAutoActor` in exhaustive matches.
- **Serialized IR:** a document that declares `auto_actor` cannot be read by graphql-orm older than 0.81.0. Upgrade every reader of a catalog before writing the member. Documents without it read, validate and fingerprint exactly as before.
- **Hosts that build inputs from the IR:** treat `RuntimeField::is_client_writable()` (or `RuntimeFieldHandle::auto_actor()`) like `generated` unless your write authority permits actor assignment. Generated runtime GraphQL omits actor stamps from create and update inputs unless `RuntimeGraphqlMutationOptions::actor_inputs` is set.

To adopt actor stamps:

- declare `auto_actor: Some(RuntimeAutoActor::OnCreate)` on a nullable, non-primary-key `Uuid` or `String` field that is not generated, with `default: None` and no `auto_timestamp`;
- plan and apply the owned migration, then rebuild the mutation environment. A new column is plain nullable: existing rows stay NULL (backfill them explicitly if needed). Switching the flag on an existing column plans no DDL;
- in `RuntimeWriteAuthority::authorize_intent`, return `RuntimeWriteGrant::new(..)?.with_actor(actor)` with the acting principal as a `RuntimeValue` of the stamp's kind; creates write it into every stamp they do not supply. Add `.with_actor_assignment()` only for principals allowed to set or change stamps explicitly, and check the supplied value in the intent;
- updates never restamp, and backup/restore keeps stored values.

## 0.78.0 to 0.80.0: canonical typed filter contracts

For hosts already on 0.79.0, the same typed-contract migration applies from
0.79.0 to 0.80.0. The 0.79.0 feature/Auth release and this source-breaking
contract release use distinct package versions; no data migration is added.

Upgrade ORM and macros together, with operation catalog 0.6.0, profiles 0.19.0,
AI 0.118.0 and optional backup 0.12.0 from one reviewed workspace revision.
Storage identity is unchanged. Router 0.7.0 carries the explicit GraphQL feature
and Auth source changes described below.

`GraphqlSemanticFieldMetadata` struct literals must supply `filter_input`:
`None` for unfilterable fields, otherwise an explicit
`GraphqlSemanticFilterInputMetadata`. Its operator descriptors bind canonical
semantic meanings to exact wire names and operand TypeRefs; its finite auxiliary
objects describe only operator-owned structures. Static filter implementations
expose `graphql_semantic_filter_input()` for generated metadata; runtime
producers declare their actual operators, including `notIn`. Custom producers
must declare truthful contracts; finished SDL verifies conformance and cannot
supply missing authority. `NotIn`, `Similar` and distinct spatial meanings are
new semantic operator variants.

The semantic catalogue wire version is 3. Version 2 payloads and missing,
noncanonical, stale or forged contracts fail validation. Regenerate catalogues,
capabilities, provider definitions and fingerprint-bound plans from current
producer metadata and the complete finished SDL. Do not repair a deserialized
fingerprint or retain an old binding. The tool-manifest wire version is unchanged.

This release also preserves public `CustomerId` filters beside a private
`Customer` relation, exact input ownership, keyset primary-key ordering and
validated runtime order inputs. Private/nonfilterable fields and unknown or
conflicting custom/helper roles remain closed. See the
[profiles migration](crates/graphql-orm-ai-tool-profiles/MIGRATION.md).

No database or data migration is required. GraphQL filter SDL, resolver policies,
AI schema-module version and backup formats remain unchanged. Structural spatial
contract parity does not establish geometry planning support: profiles currently
encode unknown scalar inputs as strings, while static spatial predicates accept
JSON geometry. The JSON/spatial end-to-end codec gate remains outstanding;
operator metadata does not resolve it or authorize provider execution.

`graphql-orm` is distributed from GitHub only. Select one published immutable
workspace release tag for every chosen workspace package and record its full
commit from the release manifest. Neither the runtime nor macros crate is
published to crates.io.

## 0.78.0 to 0.79.0: explicit GraphQL features

Upgrade ORM/macros together to 0.79.0, AI to 0.117.0, profiles to 0.18.0 and
router to 0.7.0 when selected. This is an intentional pre-1.0 feature/default
and public reexport compatibility break. ORM contributes only async-graphql
`dataloader`, `uuid`, `decimal`; runtime GraphQL still needs `runtime-graphql`.
AI contributes only `uuid`; profiles contributes no named GraphQL features.

The `graphql_orm::async_graphql` reexport remains public but no longer supplies
incidental email validation or GraphiQL/playground UI symbols. Without
`tempfile`, `UploadValue.content` is `bytes::Bytes`, not `std::fs::File`.
Code that constructs, reads or patterns on that public field must use bytes or
opt into `tempfile`. AI's attachment transports do not require this flag.

Hosts intentionally using optional upstream APIs add a direct dependency on
the same async-graphql major. Cargo feature unification is additive:

```toml
[dependencies]
async-graphql = { version = "7", default-features = false, features = ["graphiql", "playground", "tempfile"] }
```

Select only the capabilities used. For email validators, explicitly add
`email-validator` to that feature list. This intentionally introduces
`fast_chemail`/`ascii_utils` (MPL-2.0); review those licenses for your host.
There is no default-on compatibility umbrella and no guarantee that every
former incidental reexport usage remains source-compatible. Base `Json`,
errors/parser, UUID/Decimal scalars, loaders and promised static/dynamic
schema behavior remain available under their documented flags. See the
[feature contract and independent host checks](docs/reference/graphql-features.md).

All direct Auth consumers must also replace the old `v0.23.0` selector with:

```toml
agql-auth = { git = "https://github.com/Dastari/agql-auth.git", tag = "v0.24.0", version = "0.24.0" }
```

Use this exact selector across ORM, AI, router and your host. Mixing a tag,
revision or path source creates incompatible Auth type universes even when
names match. Refresh all consumer lockfiles and inspect `cargo tree -d` and
`cargo metadata --locked` for exactly one Auth source. The tag peels to reviewed
commit `1f4b4bfb6d052d04e6c80b80cb7aa3d0c2ebaacd`; see the
[published selection](#published-agql-auth-0240-selection). Old clients passing
Auth 0.23 types to ORM/AI/router need to rebuild against this identity.

No data migration is required. The explicit GraphQL feature change itself
preserves generated operation behavior, SDL/scalars, module/schema versions,
stored data and authorization/provider behavior. Typed semantic public APIs
and fingerprints change as described in the wire-3 migration above. Native
SemVer version-policy permission is not compatibility proof.

## 0.77.0 to 0.78.0: to-many relations in mutation payloads

Upgrade runtime/macros together. No action is required and nothing breaks: the SDL is unchanged, and a mutation payload selection of a to-many or many-to-many relation that failed with `unsupported_capability` now returns the relation's page. Read authorities see one more relation layer per selected page (before the write, like query layers), and the record layer's projection also contains that relation's source key fields. Clients may drop a follow-up read of the links and select the page in the mutation.

## 0.76.0 to 0.77.0: date-time backups and self-reference cycles

Upgrade runtime/macros together. Breaking only at Rust compile time and for GraphQL schemas that
expose `BackupValueKind`:

- **Rust:** `BackupValueKind` is `#[non_exhaustive]` and gains `DateTime`. Add a wildcard arm to
  matches on it outside graphql-orm. Struct literals and constructors are unchanged.
- **GraphQL:** a schema that exposes `BackupValueKind` gains `DATE_TIME`. Regenerate SDL and
  clients.

Nothing changes for existing descriptors, schema hashes or snapshots: static derived date fields
keep `BackupValueKind::String`. To back up runtime `DateTime` columns, describe them with
`BackupValueKind::DateTime`. That changes the schema hash of descriptors that previously could not
include those columns. Export and restore (including `DryRun`) refuse UTC instants outside
0001–9999 on both backends, including when offset normalization or microsecond rounding crosses
the boundary, and leap-second text (`SS = 60`). PostgreSQL normalizes a stored leap-second
literal to a real instant; export preserves that stored instant, while snapshot input containing
`SS = 60` is refused. Existing `String` descriptors keep their previous behavior.

Restore preflights row shapes and value kinds for every table before importing any table, so a
late invalid snapshot row shape or value leaves all target tables untouched in applying restore and `DryRun`.
Runtime database failures still have per-table rollback, not cross-table transactionality.

Restores of self-referencing rows that form cycles now succeed instead of failing. A non-null
`UNIQUE` self-reference cycle, or a cycle in an append-only table, is refused with
`BackupSelfReferenceCycle`, and that table's import transaction rolls back. Read it with
`BackupSelfReferenceCycle::from_error`; its enclosing error's standard source chain retains the
original SQLx/database cause. Only constraint violations and explicit trigger refusals are
classified this way. Operational failures such as PostgreSQL `57014` (cancellation) and `40P01`
(deadlock) retain their original SQLx error and SQLSTATE.

## 0.75.0 to 0.76.0: delimited reserved-word identifiers

Upgrade runtime/macros together. No action is needed for schemas whose table, column, index and constraint names are plain identifiers that are not reserved words: their statements, plan hashes, migration history and schema hashes are byte-identical.

- Reserved-word or irregular names (for example a column named `join`, `order` or `select`) now work in generated DDL and DML on every backend. Hosts that renamed such a column only to avoid the failure may keep or revert the rename; reverting is an ordinary rename migration.
- **Plan text for seven SQLite words:** `cast`, `constraint`, `current_date`, `current_time`, `current_timestamp`, `if` and `raise` were accepted bare in some positions (a column definition, for example) and are now delimited everywhere. Identities are unchanged, but a plan that names such an object has a different statement text and plan hash. Re-review and re-pin any stored plan hash for such a schema.
- MSSQL: derive-generated select, update and delete statements now bracket the table name.
- Hosts that compose SQL fragments (`FilterExpression::trusted_fragment`, custom predicates) can use `DatabaseBackend::render_identifier` or `render_identifier_path` to apply the same rule.
- Already quoted path segments retain embedded dots and escaped closing delimiters. Reserved physical primary-key names work in repository and GraphQL CRUD, including preimage reads; their metadata identities remain raw.

## 0.74.0 to 0.75.0: automatic runtime timestamps

Upgrade runtime/macros together. Opt-in; nothing changes for schemas that do not declare the new member. Breaking only at Rust compile time and for older readers of new documents:

- **Rust:** add `auto_timestamp: None` to `RuntimeField` struct literals (or use `..base` update syntax), and an arm for `RuntimeSchemaDiagnosticCode::InvalidAutoTimestamp` in exhaustive matches.
- **Serialized IR:** a document that declares `auto_timestamp` cannot be read by graphql-orm older than 0.75.0. Upgrade every reader of a catalog before writing the member. Documents without it read, validate and fingerprint exactly as before.
- **Hosts that build inputs from the IR:** treat `RuntimeField::is_client_writable()` (or `RuntimeFieldHandle::auto_timestamp()`) like `generated`. Supplying an auto field is refused with `field_denied`. Generated runtime GraphQL already omits it from create and update inputs, so refresh SDL and generated clients when you adopt it.

To adopt automatic timestamps:

- declare `auto_timestamp: Some(RuntimeAutoTimestamp::OnCreate)` or `Some(RuntimeAutoTimestamp::OnCreateAndUpdate)` on a non-key `DateTime` field that is not generated, with `default: None` (or `Some(RuntimeDefault::CurrentTimestamp)`);
- plan and apply the owned migration, then rebuild the mutation environment. A new column backfills existing rows through its `CURRENT_TIMESTAMP` default. Flipping the flag on an existing column is catalog-only when the column already has a `CurrentTimestamp` default; otherwise the plan changes the column default, and existing values are kept;
- PostgreSQL stores the transaction start time, so every write in one transaction gets the same value; SQLite reads the clock per statement with millisecond resolution;
- a standalone link mutation does not refresh `OnCreateAndUpdate`; a dependent `SetNull` update does;
- do not use `updatedAt` as a sync cursor: on PostgreSQL it is the transaction start time, which is not monotonic in commit order;
- a backfilled `createdAt` is the migration time, and switching the flag on does not fill existing NULLs.

Runtime GraphQL now builds collections without client-writable fields (input-less `create<Object>`, no `update<Object>`) instead of failing with `unsupported_capability`. Regenerate SDL and clients for such modules.

## 0.73.0 to 0.74.0: bounded PostgreSQL identifiers

Upgrade runtime/macros together. Two breaking changes, both limited to names
longer than PostgreSQL's 63-byte identifier limit:

- **Generated names change.** A derived index name (`idx_{table}_{columns}`,
  `idx_{table}_{column}_spatial`, `idx_gom_search_{table}_vector`) longer than
  63 bytes becomes its first 46 bytes, `_`, and a 16-digit FNV-1a hash of the
  complete name. Shorter names are unchanged. On PostgreSQL the next plan
  replaces the truncated index once and later plans are empty, which removes the
  permanent drift those entities had. On SQLite and MSSQL, where the long name
  was stored intact, the next plan drops the old index and creates the bounded
  one; index rebuilds do not touch row data. Hosts that pin exact plans or
  index names for affected entities must refresh them.
- **PostgreSQL refuses declared long names.** A PostgreSQL plan that would create
  an explicitly named index, search index, foreign key or check constraint longer
  than 63 bytes now fails with a diagnostic naming it (owned plans:
  `RuntimeMigrationDiagnosticCode::InvalidPhysicalContract`, `subject` = the
  name). Declare a name of at most 63 bytes. SQLite and MSSQL keep accepting long
  declared names.

No public Rust API or GraphQL SDL changes. No row-data migration is required.

## 0.72.0 to 0.73.0: atomic link changes in writes

Upgrade runtime/macros together. No schema, SDL or persistence change unless opted in.

- **Breaking (Rust):** `RuntimeWriteIntent::links()` now returns an iterator over `(relation, change)` pairs instead of an `Option`. Replace `if let Some((relation, change)) = intent.links()` with a loop. A host that gates link changes in `authorize_intent` sees a create or update's attached changes on its outer intent, as well as the one change of each link mutation.

- Rust hosts can attach link changes to a create or update with `RuntimeMutationRequest::with_link_change(relation, change, max_link_keys)`, one per join relation of the request's collection. A second change for the same relation, a relation of another collection, or a change on a delete request is refused when the request is built.
- Each attached change then runs as a complete link mutation of the written row, the same as `runtime_link_request`: `authorize_intent` and `authorize_preimage` for a field-less `Update` of the row (a source hidden from that grant is `not_found`), `link_target_visibility`, uniform `denied`, `authorize_links` and `authorize_result`. Any refusal rolls back the row write. Review your `RuntimeWriteAuthority` for link mutations inside a create: the source row is the just-written row. `link_parent()` on the intent, `RuntimeLinkCheck` and `RuntimeLinkVisibilityCheck` is `Some(Create)` or `Some(Update)` for these, and `None` for a standalone link mutation.
- Journal hooks receive every applied change in `RuntimeMutationEffect::links()`. **Behaviour:** this effect can now be a `Create` or an `Update` with fields. Hooks that read links only from field-less `Update` and `Delete` effects must read them from every effect.
- Runtime GraphQL reserves one more write of the statement budget for each attached change, so a request near `max_statements` can now fail with `cost_exceeded`.
- Runtime GraphQL exposes `links: <Object>LinksInput` on `create<Object>` and `update<Object>` only when `RuntimeGraphqlMutationOptions::links_in_writes` is set and updates are enabled. Clients that enable it can replace a field write followed by `update<Object><Relation>Links` with one mutation.

## 0.70.1 to 0.71.0: composite-key backups and link tables

Upgrade runtime/macros together.

- **Rust:** add `primary_key_columns: Vec::new()` to `EntityBackupDescriptor` struct literals, or list the whole key: at least two distinct primary-key columns, starting with `primary_key_column`. Export refuses an inconsistent composite key, and a null part of a composite key.
- **Link tables:** hosts that back up runtime many-to-many relations call `ValidatedRuntimeSchema::join_table_backup_descriptors(order_of)` and add the result to their entity set. `order_of` returns the export/restore order of each endpoint collection's own descriptor. Link tables restore after both endpoints.
- **Older backups of composite-key schemas:** a schema with a static composite-key entity gets a new schema hash, and restore requires an exact hash. Restore such a backup with 0.70, upgrade to 0.71, then take a new full backup. Schemas with only single-column keys keep their hashes, manifests and row identities.
- **Change journal:** while the journal is enabled, a mutation event a host emits for a composite-key entity fails its transaction (the ORM generates no write path for these entities), and `compact_chain` refuses incremental changes to composite-key tables. Use full snapshots for those tables.
- **Restore errors:** handle `BackupOrphanReference::from_error` for a backup whose reference names a row the backup does not contain. Such a backup, or a non-empty target, is refused before any table is written.

## 0.70.0 to 0.70.1: foreign-key replacement order

Upgrade runtime/macros together. No API, schema, SDL or persistence change. Owned and legacy migration plans that replace a foreign key now list its `DropForeignKey` before its `AddForeignKey`. A delete-policy change that previously failed on PostgreSQL with "constraint already exists" now applies. Plan hashes of such plans change; plans without a foreign-key replacement are unchanged.

## 0.69.0 to 0.70.0: uniform refusal of hidden and missing link targets

Upgrade runtime/macros together. No Rust API, schema, SDL or persistence change. Breaking only in behaviour, for runtime link mutations (`runtime_link_request`, GraphQL `update<Object><Relation>Links`):

- Every requested target must exist and satisfy `link_target_visibility`, otherwise the mutation fails with `denied` before `authorize_links` is called. Clients and hosts that treated `constraint_violation` as "target not found" should treat `denied` the same way. It is deliberately indistinguishable from a hidden target.
- `remove` of a missing or hidden target, and `add` of an already-linked hidden target, are refused instead of being no-ops. Send only targets the caller can see.
- `authorize_links` now only receives existing, visible requested targets. Host checks that refused hidden targets themselves stay correct but are no longer the only guard.

## agql-auth 0.23.0 selection

The workspace selects agql-auth 0.23.0 by its published release tag
`v0.23.0` (commit `158c79e27117adc5a95d01d58c39c39fd44e6a1a`) instead of tag
`v0.22.1`. Consumers that already selected the reviewed revision
`158c79e2…` must switch to `tag = "v0.23.0"`: Cargo treats a tag and a revision
as different sources even for the same commit, and two sources compile two
copies of Auth. No
graphql-orm, graphql-orm-ai or graphql-orm-router source or behaviour changes.
Breaking for consumers that use Auth types directly:

- Select the same Auth source and refresh `Cargo.lock` so it holds exactly one
  `agql-auth` package. Two copies compile but break principal lookup by type
  (`principal_from_ctx` fails closed).
- `auth-agql` APIs now take and return 0.23.0 types. Auth's own breaking changes
  apply: new fields on `OidcProviderConfig`, `OAuthLoginState` and
  `ValidatedOidcClaims`, new `AuthError` variants, `OAuthLoginState::response_mode`
  persistence, and `client_secret` no longer serialized. See agql-auth's
  MIGRATION.md (0.22.1 to 0.23.0).

No schema, SDL, persistence or generated-code migration is required.

## 0.68.0 to 0.69.0: many-to-many runtime relations

Upgrade runtime/macros together. These are breaking only at Rust compile time: add `join: None` to `RuntimeRelation` literals, and an arm for `RuntimeSchemaDiagnosticCode::InvalidJoinTable` in exhaustive matches. Serialized IR without `join` reads unchanged and keeps its fingerprints. Nothing changes for schemas without join relations.

To adopt many-to-many relations:

- declare `join: Some(RuntimeJoinTable { physical_table, source, target })` on a `Many` relation with no key pairs, and optionally the exact inverse on the target;
- build `ManagedTableSet` from `ValidatedRuntimeSchema::owned_table_names()` so link tables are owned. Adding a join relation is an additive plan; removing it drops the link table (destructive);
- implement `RuntimeWriteAuthority::link_target_visibility`, a target-collection row predicate or `None`, and `RuntimeWriteAuthority::authorize_links`. Both deny by default, so link mutations, and deletes of rows that have links, fail with `denied` until the host opts in. Decide on `RuntimeLinkCheck::requested_add`/`requested_remove`, not only the effective delta, so responses never reveal hidden links;
- bound requests with `max_link_keys` and deletes with `RuntimeMutationRequest::with_max_delete_links` (GraphQL: `RuntimeGraphqlMutationOptions::{max_link_keys, max_delete_links}`);
- journal `RuntimeMutationEffect::links()` in hooks;
- refresh GraphQL SDL and generated clients for the new `update<Object><Relation>Links` roots.

`RuntimeRelationHandle::key_pairs()` is empty for join relations. Use `source_key_fields()` and `join()`.

## 0.67.0 to 0.68.0: runtime collection label fields

Upgrade runtime/macros, the operation catalog (0.5.0), AI tool profiles (0.17.0) and AI (0.110.0) from the same workspace release. Breaking changes:

- Rust: `RuntimeCollection` gains the public field `label_fields: Vec<FieldId>`, and `GraphqlEntitySemanticMetadata` gains `label_fields: Vec<String>`. Struct literals must add `label_fields: Vec::new()` (or the label).
- Rust: `RuntimeSchemaDiagnosticCode` gains `InvalidLabelField` (`invalid_label_field`). Exhaustive matches need an arm.
- Wire: serialized IR without the key still deserializes, and an empty list is omitted, so the bytes and fingerprints of schemas and catalogues without labels are unchanged. Format versions stay 1 (IR) and 2 (catalogue), as for earlier optional members. Readers older than this release reject a document or catalogue that declares a label with an unknown-field error (`deny_unknown_fields`); that includes routers and AI hosts parsing a subgraph catalogue. Deploy upgraded readers first.
- A decoded catalogue whose label names an unknown, non-selectable, list, object, relationship, secret or non-exportable field, repeats one, or lists more than four now fails validation.

To declare a label, set `label_fields` to up to four distinct exportable, non-secret, non-JSON, non-bytes fields of the same collection, in display order. A label-only revision changes `fingerprint()` but not `structural_fingerprint()`, `format_fingerprint()` or the physical target, so hosts can save it without DDL. Removing a labelled field fails validation (`unknown_field_reference`) until the label is changed. Runtime GraphQL omits a label from the catalogue when any member is projector-served. No data or schema migration is required.

## 0.66.0 to 0.67.0: runtime relation filters and payload relations

Upgrade runtime/macros together. Breaking only for code that constructs `RuntimeReadCheck` (typically host unit tests). It is now `#[non_exhaustive]`, so test authorities through a composed schema instead. Matches on `RuntimeRelationQuantifier` or `RuntimeReadPurpose` need a wildcard arm. Read authorities need no change while relation filters stay disabled. They receive `purpose: Select` and empty `relation_filters`.

To adopt relation filters, enable `RuntimeGraphqlOptions::with_relation_filters()` or, per relation, `with_relation_filters_for([...])`. Optionally set `with_relation_filter_limits(max_filters, max_depth)` (defaults 16 and 3). That adds relation entries and `…ToOneFilter`/`…ToManyFilter` inputs to the SDL, so refresh SDL snapshots and generated clients. Extend the read authority:

- authorize each `(relation, quantifier)` in `RuntimeReadCheck::relation_filters` for the source layer. The relation's source key fields also appear in `filter_operations` with the operation `relation`, so existing field rules over `filter_operations` cover them;
- authorize checks with `purpose: RuntimeReadPurpose::RelationFilter(_)` as target layers. They have an empty projection; check the `filter_operations` and return the target's row predicate. Return `RuntimeGraphqlError::denied()` to make the relation non-matching.

Mutation payloads that select a to-one relation now succeed instead of failing with `unsupported_capability`. The payload's read and output checks additionally see the primary key and the relation's source key fields. Selecting a to-many relation in a payload remains unsupported. Hosts using `RuntimeFilterIntentVisitor` directly may implement the new `relation` method, which by default ignores the occurrence. Offline `prepare_match` rejects relation predicates. No data or schema migration is required.

## 0.65.0 to 0.66.0: opt-in runtime cascade and set-null deletes

Upgrade runtime/macros together. Additive and opt-in; existing code compiles and behaves as before. A runtime delete whose table has incoming `Cascade` or `SetNull` foreign keys still refuses with `unsupported_cascade` unless the request calls `with_dependent_changes(RuntimeDependentLimits::new(max_rows, max_depth))` (defaults 256 rows, depth 8), or the GraphQL module sets `RuntimeGraphqlMutationOptions::dependent_changes = Some(...)`. `RuntimeDependentLimits::new` returns `limit_exceeded` above 65 536 rows or depth 64; read them back with `max_rows()`/`max_depth()`.

When opting in, review your `RuntimeWriteAuthority`. It now receives intent, preimage and result checks for rows of other collections, or other rows of the same collection, with `RuntimeWriteIntent::cause()` set to the relation, policy, referenced key and depth. Deny them to refuse the whole delete. Journal hooks should iterate `RuntimeMutationEffect::dependents()`, which holds SetNull updates and cascaded deletes in execution order. A `Restrict` reference to any row that would be deleted refuses with `constraint_violation`, including a restricting row that would itself be cascaded. Data cycles and modifying foreign keys from non-runtime tables refuse with `unsupported_cascade`. On PostgreSQL, treat `retryable_transaction` from a concurrent referencing insert as retryable. In the runtime GraphQL adapter, dependent intents are not narrowed by the root collection's read visibility. No SDL, schema or data migration is required.

## 0.64.1 to 0.65.0: scalar policies with generated relations

Upgrade runtime/macros together. On an entity using `GraphQLEntity`,
`GraphQLRelations`, `SimpleObject` and `#[graphql(complex)]`, add the upstream
attribute **before the derives**:

```rust,ignore
#[graphql_orm::graphql_policy_object]
#[derive(GraphQLEntity, GraphQLRelations, GraphQLOperations, SimpleObject, Clone)]
#[graphql(complex)]
#[graphql_entity(backend = "sqlite", table = "records", plural = "Records")]
struct Record {
    #[primary_key]
    id: String,
    #[graphql_orm(read_policy = "records.admin")]
    secret: Option<String>,
    // Existing generated relation declarations remain unchanged.
}
```

`SimpleObject` owns these scalar getters, so `read_policy` metadata alone did
not previously invoke the ORM field callback on this composition path. The
attribute installs `EntityFieldPolicyGuard` for the entity's explicit backend.
It checks the actual selected API field and concrete row with current ORM
entity, row and field providers on each scalar read, including subscription
snapshot serialization. Missing providers for declared policies fail closed
under strict/declared-policy authorization modes. Existing async-graphql guards
remain additional restrictions, with their existing object/field precedence.
Private, input-only and `read = false` scalars are omitted from `SimpleObject`.
Unknown scalar metadata is denied; place computed fields in the complex impl.

Generated relation resolvers, filters, ordering and Changed preflight keep their
existing policy checks. This API does not grant scopes or principal authority,
make a read-only source writable, or authorize external observation. When using
`backend_selected_graphql_entity`, put that selector before
`graphql_policy_object` so the selected backend is available. No physical schema
or data migration is needed. Review the scalar SDL if legacy declarations had
exposed unreadable/private fields.

## 0.64.0 to 0.64.1: SQLite RESTRICT refusal classification

Upgrade runtime/macros together. On SQLite, a delete or key update refused by an `ON DELETE/UPDATE RESTRICT` foreign key now returns `CONSTRAINT_VIOLATION` (and runtime mutation code `constraint_violation`) instead of `INTERNAL_ERROR` (`database_failed`), the same category PostgreSQL already returned. Behaviour change: a host that matched the SQLite internal/database-failed category for this case, or carried its own mapping for it, should rely on the constraint category on both backends and may remove that mapping. Classification requires extended code `SQLITE_CONSTRAINT_TRIGGER` (1811) together with SQLite's exact `FOREIGN KEY constraint failed` message, so other trigger `RAISE(ABORT, ...)` failures remain internal errors; an application trigger that raises that identical message is indistinguishable and is classified as a constraint violation. No API, SDL, schema or data migration is required.

## 0.63.0 to 0.64.0: composite and read-only Changed

A successful selected snapshot is released only after a second current source,
target, key and field authorization check. Hosts whose serialization hooks await
or revoke authority do not release the prepared value under stale permissions.

Changed snapshot and scalar nullability are preserved. Generated delivery
prepares the selected snapshot before yielding a stream item. A late scalar
refusal or policy error discards the whole event and its private diagnostics,
including nullable failures, without emitting an error frame. Subsequent allowed
events remain clean. Internal observer DTOs are unchanged.

Upgrade runtime and macros together. Composite-primary-key entities now expose
real generated `…Changed` subscriptions with an optional complete `EntityKeyInput`.
Their event includes a stable opaque `id` and typed `key`. All primary-key fields
must be authorized before either identity is released. Composite repository
mutations queue typed trusted witnesses and propagation only after commit;
rollback never delivers these notifications. Existing raw composite observers
receive added change-kind and provenance fields and must update exhaustive
struct patterns for this pre-1.0 capability change.

Read-only public entities accept the same generated trusted propagation channel.
Entities whose `GraphQLOperations` derive now generates Changed events need
`serde::Serialize` and `serde::Deserialize` for the observer payload. This includes
read-only projections and composite entities with repository mutations, matching
the existing writable scalar-key Changed contract. Add both derives to affected
fixtures and consumers when upgrading.
No insert/update/delete capability or schema management is added. Under a read-only
`schema_roots!` policy the mutation root stays empty while generated subscriptions
and their operation-catalogue entries remain present. Arbitrary extra subscriptions
retain their read-only-schema rejection. Raw or deserialized observer events do not
enter generated delivery.

The full target key, current source/target rows, selected scalar fields, key fields,
relation tuples and per-hop provenance are checked for each release. Omitted keys
retain entity-wide authorized delivery. This implements the public composite/read-only
slice of issue #191. Private repository source fields remain non-subscribable;
private-source projection authorization and the complete dependent AI notification
graph remain unfinished, so draft #189 and issue #184 are not completed by this change.
No data/schema migration is required.

## 0.62.0 to 0.63.0: propagation relation tuples

Upgrade runtime/macros together. `propagate_change = "up"` now resolves the
complete declared `from`/`to` arrays, including scalar-primary-key entities
related by a multi-column natural key. It no longer substitutes the child primary
key or assumes the target relation column is its primary key. Scalar relations
use the same mapped path. Every target must fit the remaining bounded fanout;
a larger fanout fails the mutation so it cannot silently notify a partial set.

A generated witness retains only typed source keys, target identity and the
complete relation mapping. At each subscriber release, current source authority,
source key and relation-field authority, every tuple component and the target
are revalidated. A relation changed since commit suppresses stale delivery.
Post-commit, rollback, provenance-hop and event budgets remain enforced. The
legacy hidden scalar witness constructor remains compatible with existing hosts.

This is a focused part of issue #191. Composite-primary-key Changed generation
and read-only trusted projection subscriptions remain separate unfinished work;
this change does not complete #191, #184 or draft #189. No data/schema migration
or downstream pin change is included.

## 0.61.0 to 0.62.0: runtime keyset ordering

Upgrade runtime and macros together. A generated `…Keyset` query now accepts `orderBy: [EntityKeysetOrderByInput!]`. Each entry selects exactly one readable, persisted sortable scalar, for example `[{title: ASC}, {rank: DESC}]`. Primary-key fields are accepted. Computed, relation, spatial and decimal orders are absent from this input; ordinary list ordering retains its separate input type. A complete readable scalar primary key is required. Entities with private or unsupported primary keys retain their configured keyset surface without registering an unusable runtime order input.

Each dynamic order appends missing primary-key columns in ascending order. NULL values sort last in either direction; backward windows reverse comparison and null placement internally, then return canonical order. Duplicate fields, empty entries and empty lists fail before SELECT. Every order field, including an implicit key component, requires current field policy even when omitted from the payload.

Dynamic cursors bind the entity, exact ordered columns, directions and null placement. A cursor for a different order or the configured default is rejected. Omit `orderBy` to retain the configured order and existing cursor bytes. Repository callers may use `keyset_page_ordered` or `keyset_connection_page_ordered`; existing methods stay unchanged. Every composite primary-key component participates in configured and runtime validation. No schema or data migration is required.

## 0.60.0 to 0.61.0: subscription primary-key selection

Upgrade runtime/macros together. Generated single-key subscriptions gain an optional `key` argument, using the entity primary key scalar and configured argument casing. Existing operations remain valid. For example, `recordChanged(key: "…", filter: {actions: [UPDATED]})` watches one row. Key selection narrows notifications only: it never grants row, field, scope, assurance, deleted-preimage or propagated-source authority. Refresh schema/catalogue snapshots. Composite-key subscriptions remain unsupported by this change. No data or schema migration is required.

## 0.59.0 to 0.60.0: generated query-shape selection

Upgrade runtime/macros together. `#[graphql_entity(query_shapes = "list,keyset,scan")]` exposes only those generated query shapes. Supported selectors are `single`, `list`, `keyset`, `scan`, `search` and `aggregate`. The list must be nonempty and contain no duplicates; selected optional capabilities must already be configured. An omitted selector retains all existing generated queries. Disabled shapes are absent from both SDL and operation/semantic metadata; repository methods and entity relations remain available. Mutation and subscription exposure stay independent. This permits a recorded legacy root to coexist while its generated same-name query is deliberately omitted; it grants no authorization and does not make the legacy root an accepted permanent exception. No data or schema migration is required.

## 0.58.0 to 0.59.0: composite-primary-key keysets

Explicit `read = true` or `order = true` never overrides a private configured
GraphQL cursor field. Keyset and scan queries reject it before the first read;
trusted repository pagination retains its independent field policy.

Configured cursors carry raw ordering values, so their fields now require current
read authority even when clients select only `cursor`. GraphQL rejects private,
skipped and transformed cursor fields. Repository policies remain independent.
Manual `AuthorizedKeysetEntity` implementations must supply `KEYSET_CURSOR_FIELDS`;
missing field metadata fails closed. Generated derives populate it automatically.
Ordering, fingerprints and cursor bytes remain unchanged for authorized reads.

Upgrade runtime/macros together. Composite-key entities may now declare `keyset = "rank desc, partition_key asc, item_no asc"` when `(partition_key, item_no)` is the primary key in declaration order. Every primary-key member must appear as the final unique tiebreaker tuple; order fields may not repeat. The generated keyset and scan read surfaces use the existing bounded, authorized cursor implementation. Existing valid single-key orders/cursors are unchanged. No generated GraphQL writes or subscriptions are enabled for composite-key entities by this change. No data or schema migration is required, and an externally managed source stays externally managed.

## 0.57.0 to 0.58.0: public host-owned timestamps

Upgrade runtime/macros together. Public GraphQLEntity and RepositoryEntity timestamp fields may explicitly use `#[graphql_orm(timestamp = "host")]` on ordinary `i64`, `String`, or optional forms whose Rust or physical name is `created_at` or `updated_at`. For an external source timestamp mapped to physical `updated_at`, opt in on the mapped field to prevent automatic epoch assignment. Values are bound unchanged; String content is caller-owned and is not parsed or normalized as a date. Existing automatic behavior remains unchanged without the annotation. The annotation does not change stored type/default metadata; conventional Rust names still need `default = false` to suppress their implicit default when appropriate. Schema-only, generated/version/key/relation fields and date/JSON/boolean adapters remain rejected. No data or schema migration is required merely to opt in; preserve field/row authorization and distinguish source observation time from collection and mutation clocks.

## Generated result disclosure patch: operation catalog 0.4.2 / profiles 0.16.2

Select one qualified published workspace tag containing both patches. Keep
secret classifications, field export bans, generated operator roots and the
full canonical semantic catalogue. Do not filter generated metadata locally.
Generated root results now inherit their entity's classification and structural
export boundary; secret and entirely nonexportable results do not become AI
capabilities. Public results omit provider relationship selections that cannot
reach exportable fields within the configured depth and cycle limits.

Regenerate derived capability manifests and semantic/router descriptors from
the actual finished SDL and semantic catalogue because fingerprints change.
Existing resolver, field, row and provider-egress authorization remains
independent. GraphQL SDL, stored data and schema ownership are unchanged; no
DDL or data migration is needed. This companion patch does not itself change runtime/macros; use their paired versions from the selected workspace tag.

## 0.56.0 to 0.57.0: exact SQL Server MONEY reads

Upgrade `graphql-orm` and `graphql-orm-macros` together to 0.57.0 using one
published workspace release tag and refresh the lockfile. Router advances to
0.6.4 for the TLS patch lock refresh below. Other companion package versions
and durable wire/schema contracts are unchanged. For an existing SQL Server `MONEY` column mapped to `rust_decimal::Decimal`, use
`#[graphql_orm(mssql_money)]` instead of a portable `decimal(...)` declaration.
The generated SELECT projects `CAST([column] AS DECIMAL(19,4)) AS [column]` so
the driver receives an exact Numeric value. The annotation rejects non-SQL
Server backends and values outside the native MONEY range; it cannot be mixed
with portable decimal metadata. Existing portable Decimal fields, GraphQL SDL,
source tables and stored data are unchanged. No data or schema migration is
needed; in particular this feature performs no DDL against external tables.

Runtime decimals (0.56.0) stay portable at precision 1..=18. A static MONEY
column is not converted by `RuntimeSchema::from_static_entities`; it is
reported as `UnsupportedCapability`. Runtime schemas and JSON runtime values
cannot declare the MONEY definition.

The coordinated workspace also selects `rustls-webpki` 0.103.16 and
`webpki-roots` / `webpki-root-certs` 1.0.10 for the published certificate-distrust
fixes. Refresh downstream locks and rebuild consuming binaries. No stored-data
migration is required. See the [router migration](crates/graphql-orm-router/MIGRATION.md#063-to-064-tls-certificate-distrust-patches)
for the affected trust paths and source-versus-binary release boundary.

## 0.55.1 to 0.56.0: runtime descriptions and exact decimals

Upgrade ORM/macros together with `graphql-orm-operation-catalog` 0.4.1 and refresh the
lockfile. Static derives, generated code, static SDL, stored data and existing serialized
runtime schemas are unchanged; no automatic database migration is needed.

Source changes for direct IR/runtime users:

- `RuntimeCollection` gains `description` and `classification`; `RuntimeField` and
  `RuntimeRelation` gain `description`, `classification` and `export`, all `Option`. Struct
  literals add `None` for each (or use `..existing`). Absent members are omitted from
  serialization, so stored documents and every identity of an unchanged schema stay
  byte-identical. Readers older than 0.56.0 reject documents that use the new members or the
  decimal kind.
- `RuntimeValueKind` gains `Decimal(DecimalDef)` and `RuntimeValue` gains
  `Decimal(DecimalValue)`; exhaustive matches need new arms. `RuntimeValueKind` stays `Copy`
  and `Ord`; `DecimalDef` now derives `PartialOrd`/`Ord`. Canonical identity spells a decimal
  kind with `RuntimeValueKind::canonical_name()` (`decimal(12,2)`).
- `RuntimeSchemaDiagnosticCode` gains `InvalidDescription` and `InvalidClassification`.
  Decimal primary keys, relation keys and generated decimals are `UnsupportedCapability`.
- `RuntimeHostField` arguments are now attached when the field is added to a root; the
  public builder API is unchanged.

Behaviour changes:

- Runtime GraphQL SDL and introspection now carry descriptions for every generated type,
  field, relation, enum value, input member and root. Only descriptions are added: names,
  types, arguments and defaults are identical (the 0.50.2 SDL goldens still match once
  descriptions are removed). Refresh any committed SDL snapshots.
- `RuntimeSchema::from_static_entities` now converts a static decimal column to
  `RuntimeValueKind::Decimal(def)` instead of `String`, and its default to the canonical
  decimal literal. This changes `structural_fingerprint()` only for converted static schemas
  containing decimal columns; compare against catalog schemas that declare the same decimal
  kind.
- Owned/runtime planning refuses an in-place change of a decimal field's precision or scale
  and any change to or from a decimal column type (`InvalidPhysicalContract`): a SQLite rebuild
  would copy scaled mantissas unchanged and PostgreSQL rounds when the scale narrows. Add a new
  field and copy values explicitly. On PostgreSQL, `numeric(p,s)` constant defaults compare by
  value, which only removes spurious default-only differences.
- Adding, editing or removing a description, classification or export changes
  `fingerprint()` and requires a new runtime mutation environment and fresh client
  `expectedSchema`, but no DDL.

Adopting the semantic catalogue:

- Call `RuntimeGraphqlComposer::finish_with_semantic_catalog()` instead of `finish()` to obtain
  the `GraphqlSemanticCatalog`. Every host query/mutation root then needs
  `RuntimeHostField::semantic(descriptor)`, a host subscription root needs
  `subscription_semantic`, and host result objects can be added with `semantic_entity`;
  otherwise it returns `semantic_descriptor_missing`. Plain `finish()` is unchanged.
- To-many relations (connections) and projector-served fields are not advertised in the
  catalogue. Generated runtime mutations are `AiMutationExecutionPolicy::Prohibited`.

See the [runtime schema IR](docs/reference/graphql-orm/runtime-schema-ir.md#descriptions-classification-and-export),
[runtime decimals](docs/reference/graphql-orm/runtime-schema-ir.md#exact-decimals) and
[runtime GraphQL](docs/reference/graphql-orm/runtime-graphql.md#descriptions-and-the-semantic-catalogue)
references.

## 0.55.0 to 0.55.1: fixture lock refresh

Upgrade ORM/macros together and refresh the lockfile. Only a test-fixture lock
changed (`graphql-orm-ai` 0.109.0); there is no source, API, SDL, data or schema
change.

## 0.54.0 to 0.55.0: typed literal defaults and semantic field formats

Upgrade ORM/macros together. Generated code, SDL of existing schemas, stored data and
existing serialized runtime schemas are unchanged; no automatic database migration is needed.

Source changes for direct IR/runtime users:

- `RuntimeField` has a new public field `format: Option<RuntimeFieldFormat>`. Struct literals
  must add `format: None` (or use `..existing`). Serialized schemas without `format` load
  unchanged, and `format` is omitted when absent, so stored documents and every identity stay
  byte-identical.
- `RuntimeSchemaDiagnostic` has a new public field `detail: Option<RuntimeSchemaDiagnosticDetail>`
  and `RuntimeSchemaDiagnosticCode` a new variant `InvalidFormat`. Exhaustive matches need a new
  arm; code that constructs diagnostics needs `detail: None`. Invalid-default messages no longer
  include the submitted literal; match on `code`/`detail`, not message text.
- Runtime GraphQL: `RuntimeReadCheck` and `RuntimeMutationOutputCheck` gain `projections`,
  `RuntimeGraphqlLimits` gains `projection: RuntimeProjectionLimits` and `RuntimeGraphqlCost`
  gains `projection_calls`. Use `..Default::default()` in limit/cost literals. A schema that
  carries a format now needs `scalar_format` or `project_field` at compilation
  (`missing_projection` otherwise); schemas without formats compile as before.

Behaviour changes:

- JSON, bytes and date-time literal defaults are now accepted in their canonical forms; build
  them with `RuntimeDefault::{json,bytes,datetime}`. Every previously accepted literal keeps
  its exact text, rendering and hashes. Legacy non-canonical UUID literals still render as
  stored; new hosts should use `RuntimeDefault::uuid`.
- Owned/runtime planning on PostgreSQL compares recognized constant defaults by value. Schemas
  whose UUID, negative or large integer or negative float defaults previously produced a
  perpetual default-only `AlterColumn` and `BaselineMismatch` now replan as no-ops and certify.
  Plans for any other input are byte-identical; recorded history is untouched. Static planning
  and the 8e1 replay recipes are unchanged.
- Adding, editing or removing a format descriptor changes `fingerprint()` and requires a new
  runtime mutation environment and fresh client `expectedSchema`, but no DDL.

See the [runtime schema IR](docs/reference/graphql-orm/runtime-schema-ir.md#typed-literal-defaults),
[runtime migrations](docs/reference/graphql-orm/runtime-migrations.md#typed-literal-defaults-0550)
and [runtime GraphQL](docs/reference/graphql-orm/runtime-graphql.md#formatted-fields-and-host-projections)
references.

### Upgrading directly from 0.50.2 to 0.55.0

Consumers of `graphql-orm` 0.50.2 (`8e1e5698437d9ea5c0d6ff2c0f29cf7af58d45a0`) apply the
0.55.0 notes above plus the following accumulated 0.51–0.54 changes. None requires a database or
stored-data migration, and macro output is unchanged (`graphql-orm-macros/src` is identical).

- Pin one workspace release tag for every workspace package and refresh the lockfile.
  ORM/macros 0.54.1 only selected Auth v0.22.1; it adds no ORM API change.
  `graphql-orm` and `graphql-orm-macros` move together (0.55.0 pins macros 0.55.0 exactly).
  `graphql-orm-operation-catalog` remains 0.4.0 with no source change. `graphql-orm-storage`
  moves 0.7.4 → 0.7.5 with no source, provider, `[features]` or dependency change; `s3`,
  `local` and the other provider features behave as before.
- `auth-agql` users: the public API now uses Auth v0.22.1 types. Select tag `v0.22.1`
  (`86fabec09eea1eec0f675bc150e90e3809734567`) for every direct `agql-auth` dependency so only
  one Auth source is resolved. Since v0.21.3, Auth adds
  `ResolvedPrincipal::from_current_session` (v0.22.0) and the finite signed role-catalogue
  correction (v0.22.1); see [the signed role-catalogue note](#signed-role-catalogue-transport-bound).
- `auth-agql` behaviour (0.53.0): sensitive checks re-read original token status and current
  authority after binding and successful business-policy awaits, so resolver/status checkers
  are called up to two or three times per invocation and an earlier expiry still bounds it.
  Adjust mocks that count calls or checkers with call quotas.
- New opt-in APIs that need no action: the default-off `owned-planning-replay` feature and its
  `SchemaManager::plan_owned_migration_with_replay_witness*` methods (0.51/0.52), the
  always-compiled `graphql_orm::cache_sync` module (0.54), and `AgqlOperationTarget`,
  `AgqlOwnedOperation` and `AgqlOwnedOperationAuthorizer` (0.53, also exported through the
  `auth-agql` prelude; glob imports with the same names become ambiguous).
- Every build now runs the crate build script (check-cfg registration; `rustc -vV` only with
  `owned-planning-replay`). Ordinary plan hashes are unchanged.

## Signed role-catalogue transport bound

ORM/macros 0.54.1, AI 0.107.4 and router 0.6.3 select published Auth `v0.22.1`
at `86fabec09eea1eec0f675bc150e90e3809734567`. Use this exact tag for direct
Auth dependencies and refresh all host/fixture locks to one source. A different
selector for the same commit still creates a second Rust Auth type universe.

Router 0.6.3 accepts complete signed role catalogues up to the finite default
2 MiB HTTP limit. Explicit lower bounds remain in force. Adopt the coordinated
Auth signature-envelope correction too; transport capacity does not bypass
structural, cryptographic, issuer/audience or exact-content checks. No generated
schema, data migration or host policy change is added.

## 0.53.0 to 0.54.0: service-owned cache synchronization

Upgrade ORM/macros together. Existing generated schemas and stored data are
unchanged; no automatic data migration is needed. New adopters register a
service-owned status entity and implement `CacheSyncStore` with transaction-bound
generated repositories. Use `CacheSync::{claim,promote,fail}` for fenced refresh
and atomic generation promotion; pass a live clock such as
`cache_sync::unix_time_seconds` so lease checks remain current across awaits.
Use the status entity's generated `…Changed`
subscription for authorized post-commit status invalidation. For an explicit
initial registration barrier and lag recovery, expose `CacheSync::changes` in a
native subscription with a current-authority callback, or use
`changes_with_agql` with the existing owned Auth bridge. `CacheSyncChange` uses
lossless decimal generation strings and explicit `RefetchRequired` signals.
Existing generated streams remain
best-effort: clients must reconcile the initial subscription/query race and
refetch unconditionally after reconnect or gaps. See the
[cache coordination reference](docs/reference/graphql-orm/cache-sync.md).

## 0.52.0 to 0.53.0: post-await and owned release checks

Upgrade ORM/macros together. Successful sensitive checks now re-read original
status/current authority after binding and business-policy awaits. Callbacks run
once per invocation and must perform only admission work: protected effects
belong after final success. Business denial stays denied. An earlier, shorter
current expiry still bounds the invocation even if a later read extends it.
Parallel fields keep immutable accepted identity; narrowing denies rather than
rewriting their shared context. These are read-observation checks, not atomic
fences against remote revocation after the final read.

Custom streams returning owned futures can capture `AgqlOwnedOperation<T>` from
a real context and check every release with mandatory owned binding/business
policy, including after queue/owner awaits. There is no fabricated Context or
reusable allow permit. Preserve host ownership/filter/row/field/deleted-preimage
and commit/revision fences. See [the bridge guide](docs/reference/graphql-orm/agql-auth-bridge.md#owned-custom-release-checks).
No SDL, wire, database or stored-record migration is required. Select published
Auth `v0.22.0` for every direct Auth dependency and refresh the lockfile to
`997707e060bcf5fabf879a5f98146dc2732b1c99`, retaining one tag source across
ORM, AI, router and direct consumers. For an authoritative ordinary-session
projection with distinct access-token jti/correlation/expiry metadata, use
`ResolvedPrincipal::from_current_session(original_reference, current_session, now)`.
It validates identity, kind, session/family/tenant/bindings, security version and
both deadlines. Preserve the original accepted principal and independently
check its original token status; never copy original metadata onto the current
session or replace the accepted carrier. Current grants only narrow the original
ceilings, and a longer current lifetime cannot extend the accepted credential.
The legacy `ResolvedPrincipal::new` sensitive path remains strict. Host binding,
owner/current-row checks and transaction/revision fences remain mandatory.

## 0.51.0 to 0.52.0: explicit native Rust 1.98.1 replay recipe

Source releases may explicitly select the reviewed scoped positive release
profile; inspect the attached verification evidence and runtime-unverified gaps.
The full release profile remains the default. No package version or database
migration is added by the release-policy change. See the
[release runbook](docs/operations/release/process.md#replay-scoped-positive-v1).

Upgrade ORM/macros together. Existing historical capture/decode entry points keep
all signatures/defaults and remain on exact Rust 1.97.1. They do not automatically
select a new recipe when the compiler changes. Existing witness bytes, producer
identities, format 1 mapping and historical provenance are unchanged.

For new evidence on exact qualified Rust 1.98.1, explicitly select
`OwnedPlanningReplayRecipe::Rust1981V1` in
`plan_owned_migration_with_replay_witness_for_recipe` and
`OwnedPlanningReplayWitness::from_json_for_recipe`. The chosen recipe must equal
the encoded recipe; each pair is library-admitted only on its own exact stock
compiler commit, GNU x86_64 host/target and absence of compiler wrappers.
`to_json`/`verify` use the privately retained recipe; no relabel or fallback exists.

Rust 1.98.1 can produce different native Debug-based plan hashes for valid Unicode
metadata. This release labels those native facts with a separate recipe; it does
not change ordinary planning or apply hashes. Bind complete canonical witnesses,
format/recipe and authenticated producer artifact identity with external
cryptographic custody; matching `planHash` alone does not establish equivalence.
No baseline can be reconstructed, old receipt adopted/upgraded or approval
reissued by selecting the new recipe. Separate historical verifier integrations,
release publication and consumer/pin adoption require review.

The feature remains default-off and explicit per call. No database migration,
dependency change or change to existing callers is required. See the
[recipe/compatibility reference](docs/reference/graphql-orm/owned-planning-replay.md)
and [per-recipe accounting](docs/reference/graphql-orm/owned-planning-replay-accounting.md).

## 0.50.2 to 0.51.0: optional owned planning replay

Upgrade ORM/macros together. Existing callers need no code, configuration,
serialized-format or database migration. Enable `owned-planning-replay` explicitly
alongside `sqlite` or `postgres`, then call
`plan_owned_migration_with_replay_witness` with a checked limits profile and
`OwnedPlanningReplayCaptureConsent::accept_sensitive_schema_metadata_and_private_custody()`.
The separate witness retains sensitive complete schema metadata; the caller must
keep it private and bind external cryptographic custody and producer identity.
`verify()` returns passive facts and does not replace any live apply check.

The new format is v1 and the supported recipe is
`graphql-orm-owned-planning-8e1-v1`, qualified to Rust 1.97.1. Authentic fixtures
prove the listed historical cases, not arbitrary historical receipt adoption or
all toolchains. Capture/codec/replay now enforce that exact compiler commit with
stock `x86_64-unknown-linux-gnu` host/target and no compiler wrappers at build time;
unqualified builds return `LimitExceeded` before those operations start. Ordinary
planning is unaffected. Nested structs remain JSON objects and enum values remain
strings, including buffered step payloads with `kind` last. The increased prepaid
decoder allowance can refuse additional near-ceiling witnesses. No missing
historical baseline can be recovered. Unsupported
recipes are rejected; old plans are never silently resealed. MSSQL capture is
unsupported before connection acquisition; ordinary MSSQL builds remain available.
See [the replay reference](docs/reference/graphql-orm/owned-planning-replay.md)
for limits, exact mapping, compatibility and remaining inspection-only obligations.
Release/pin adoption remains a separate review; this branch does not publish.

## 0.50.1 to 0.50.2: published Auth source alignment

Upgrade ORM/macros together. The workspace now selects the published
`agql-auth` `v0.21.3` tag, which peels to the same reviewed commit
`59c0a38f82e8c75459474238799a81f29d4ffa58` used by 0.50.1. No authentication
behavior, Rust API, token wire, stored-data or database-schema change is added.

Update every direct Auth dependency to the same selector:

```toml
agql-auth = { git = "https://github.com/Dastari/agql-auth.git", tag = "v0.21.3", version = "0.21.3" }
```

Refresh the application's lockfile deliberately and inspect its selected
dependency graph. It must contain one `agql-auth` package source,
`git+https://github.com/Dastari/agql-auth.git?tag=v0.21.3`, locked to the commit
above. A `rev` selector is a different Cargo source even at the same commit;
mixing the two can produce incompatible principal/validator types. Update the
workspace release selector and direct Auth selector together, then recompile
the host's bridge, AI and router integrations. Do not move existing release tags.
Consumers upgrading from Auth 0.19.1 still need its refresh-provenance and atomic
challenge-store migrations; this patch does not remove those requirements.

## 0.50.0 to 0.50.1: rendered read bind budgets

Upgrade ORM/macros together. No stored-data/schema migration is required.
Ordinary runtime row and optional count queries now reject actual emitted bind
slots above `RuntimeQueryLimits::max_bind_parameters` before database I/O, using
existing `resource_limit`. SQLite suffix comparisons consume two slots; cursor
lexicographic branches may repeat earlier values on either backend. Requests
previously admitted by logical operand counts may now reject. Size the configured
cap for the rendered query within the backend's supported limits, or simplify the
filter/order. SQL, cursor wire forms, authorization and RLS semantics are unchanged.
The 0.50.0 canonical logical-construction compatibility below remains; execution
now independently applies the corrected emitted-slot check.

## 0.49.0 to 0.50.0: checked filter intent and offline matching

Upgrade ORM/macros together. This additive API requires no stored-data/schema
migration; existing predicates, key reads, record codecs and wire forms remain
compatible. Use the core `runtime_filter_builder` to construct private checked
nodes and `finish` them, or opt into `runtime-graphql` for
`prepare_runtime_filter(schema, collection, &Value, limits)`.

A Value map cannot recover duplicate wire keys. The caller must validate GraphQL
coercion and duplicate input keys **before** conversion to Value/Variables. The
current upstream parser and JSON Value decoder erase duplicate object keys
before runtime validation; this change does not repair or certify that wire
boundary. It preserves every occurrence present in the supplied structural Value,
including repeated Boolean children and null/empty entries. No raw JSON entry is
added. Construct trusted Values or supply a separately validated transport seam.

Authorize the complete `visit_intent` tree before protected SQL or matching:
`referenced_fields` alone still omits constant-lowered intent. Implicit object
conjunctions emit `ImplicitAnd`, distinct from explicit logical operators. Existing
flat RuntimeReadCheck authorization ignores implicit conjunction permissions and
retains its prior public behavior. Public checked null operators validate
filterability and operator/kind admission; existing canonical null skips remain
private compatibility behavior. Existing configured GraphQL scalar limits and
legacy logical bind admission remain unchanged; the new public checked artifact
reserves worst-case emitted binds, including SQLite suffix duplication. Existing
canonical execution is not upgraded to a new actual-bind policy by this change. The core builder has
fixed text/binary literal caps of 64 KiB/32 KiB and counts SQLite suffix binds twice;
imported/reused nodes revalidate full bounds on each composition/finalization.

`prepare_match` validates the full original operator profile; `matches` validates
all original loaded dependencies before evaluation. Missing is an error, never
NULL; SQL UNKNOWN remains UNKNOWN under NOT, and only TRUE selects. JSON
comparisons remain unsupported. Even JSON IS NULL, which can be a valid checked
SQL filter, is outside the first conservative offline profiles. MSSQL returns
`UnsupportedSemantics` before matching. Safe errors/Debug include no literals or
record values.

Profile selection is a trusted physical-storage assertion, not inferred from a
backend or decoded record. SQLite requires String TEXT/BINARY UTF-8, booleans
INTEGER 0/1, exact i64 INTEGER, finite REAL, bytes BLOB, lowercase canonical UUID
TEXT and microsecond UTC timestamp TEXT. PostgreSQL requires UTF-8/C String TEXT
(or proven equivalent VARCHAR, never fixed CHAR/bpchar), native typed values and
finite floats. Date-times are restricted to canonical years 0001–9999 without
leap seconds; control/NUL strings are rejected. Foreign storage spelling/classes
can be normalized by row decoding, so the matcher cannot detect prior violations
(e.g. SQLite integer 7 decoded as true or uppercase UUID text). Unsupported
profiles must fail closed; do not guess Rust comparison equivalence.

An authoritative immutable image remains a host premise. Matching supplies no
principal/tenant/field policy, snapshot authenticity, current authority or native
RLS proof. In particular it cannot establish a deleted row's current SELECT
visibility or bypass default-deny deleted-preimage release. See the canonical
[runtime query reference](docs/reference/graphql-orm/runtime-queries.md#checked-original-intent-and-offline-matching)
and host-neutral `examples/runtime_filter_match.rs`.

## 0.48.x to 0.49.0: checked owned complete-key reads

Upgrade ORM/macros together. The additive `runtime_key_read_request` and
`execute_runtime_key_read` API reuses `RuntimeKey`, checked projections and
ordinary predicates. Existing reads, mutations, static subscriptions, GraphQL
names and record/schema formats are unchanged. Adopting this read API requires
no data/schema migration. The separate default-change and guarded-repair
obligations in the corrective migration sections below still apply.

Authenticate and reauthorize current host authority, requested fields and
key-read intent before constructing a request. Supply a mandatory row predicate
and coherent `DbAuthContext`; an explicitly true predicate is a trusted host
choice, not authorization evidence. Do not infer complete filter intent from
`referenced_fields`: constant folding may erase dependencies. No new filter
matching/lowering capability is included.

Requests own the checked schema/key/projection/predicates and may be retained,
but the executor cannot discover a later host catalog revision. Rebuild and
authorize against the current trusted schema before each sensitive call.
Node/depth/list/projection/bind budgets are rechecked under the request limits;
hosts retain responsibility for inbound byte budgets. Missing and policy-hidden
rows return the same `None`. Unexpected physical multiplicity fails without a
record; a fixed two-row lookahead is retained even with a page-size limit of one.
Cancellation follows existing backend cleanup without automatic retry or a
cross-call snapshot guarantee. MSSQL runtime decoding remains unsupported.

See [runtime query trust and point reads](docs/reference/graphql-orm/runtime-queries.md)
and the [host boundary example](crates/graphql-orm/examples/runtime_key_read.rs).

## 0.48.2 to 0.48.3: unsupported PostgreSQL alterations fail closed

Upgrade ORM/macros together. Existing fallible managed planning and application
now reject unsupported changes to per-column primary-key or constraint-backed
unique flags, and spatial metadata changes with the same SQL type expression.
Owned paths return `InvalidPhysicalContract`; static managers return a fixed
`Protocol` error. Direct/owned rejection occurs before runtime/history
preparation. Legacy staged/ABI planning may initialize an empty validated history
table, but rejects the complete stage sequence before target DDL or history
rows. `allow_destructive` cannot bypass capability admission. No new constraint DDL, public API signature or automatic postapply contract is added.

PostgreSQL introspection obtains column uniqueness from unique constraints,
not standalone unique indexes. An explicit standalone unique index with unchanged
column flags remains supported; it does not repair an unsupported flag change.
Same-type means the existing case-insensitive expression comparison or exact
`TIMESTAMPTZ`/`timestamp with time zone` aliases. Changed SQL type expressions
retain the existing renderer path; this does not prove semantic type difference
or correspondence between `sql_type` and spatial metadata. Whitespace, other
aliases and incoherent host metadata remain outside this bounded guard. Trusted
direct `SchemaModel`/`OwnedSchemaModel` hosts own that coherence; the runtime IR
rejects all spatial metadata. The geometry positive test proves planning/rendering,
not a live conversion or target certification. Real owned primary-key vector
transitions were already rejected. SQLite/MSSQL behavior is unchanged.

Low-level infallible diff/render/build functions remain structural previews,
not certification that every requested step can execute. Do not bypass the
managed preflight by converting an unsupported preview to trusted raw SQL.
Review already recorded ineffective alterations against actual physical state;
remaining-work version reuse fails closed. Use a fresh reviewed supported repair
version or host-managed DDL, without rewriting historical records.

## 0.48.1 to 0.48.2: PostgreSQL default alterations

Upgrade ORM/macros together. PostgreSQL plans now execute real default changes
on existing columns rather than recording their target while leaving the old
physical default. The change affects future inserts that omit the column; it
never backfills or rewrites existing values. Static and owned targets share the
renderer. SQLite and MSSQL behavior, public API signatures and physical/hash
formats are unchanged. No automatic data migration is introduced.

Review pending plans before applying them: SET/replace/DROP DEFAULT is now
effective. Actual type changes remove an attached old default before conversion
and restore the target expression afterward; unsupported data conversions still
fail and roll back atomically. Existing guards, ownership/RLS boundaries and
explicit migration policy remain required.

If an older version recorded a default-only migration without reaching its
physical target, introspect and review the actual default. A fresh replan under
the same recorded version fails closed when work remains; it is not treated as
already applied. Do not edit/delete history or silently reuse that version.
Create a fresh unique migration version for the reviewed guarded repair, apply
it and confirm introspected default, omitted-value insert behavior, empty replan
and owned mutation certification. Retain the original history as evidence.

## 0.48.0 to 0.48.1: PostgreSQL string default round trips

Upgrade ORM/macros together. PostgreSQL TEXT literal defaults now compare equal
to the same complete literal with PostgreSQL's deparsed `::text` cast. This fixes
unchanged owned-migration replans and runtime mutation certification after a
successful apply. Different literal values and unsupported SQL/casts remain
distinct; this does not interpret arbitrary default expressions.

No stored-data, SQL schema, GraphQL SDL or migration-history rewrite is required.
Default SQL and physical/plan hash representations remain unchanged. Existing
guarded baselines still detect physical drift; regenerate plans only when the
actual live baseline changes. Runtime string rendering continues to use standard
SQL string semantics (`standard_conforming_strings=on` on PostgreSQL).
Legacy epoch-second DateTime rejection and host-managed Integer timestamps are
unchanged. The macros patch version keeps the paired packages aligned.
SQLite CHECK introspection also handles preceding Unicode defaults without a
UTF-8 boundary panic and retains the original constraint semantics.

## 0.47.0 to 0.48.0: SQL Server platform TLS

Upgrade ORM/macros together. The `mssql` feature now selects Tiberius native TLS
instead of its legacy Rustls 0.21 transport. The reviewed driver revision and
query-notification API stay the same. No SQL schema, GraphQL SDL or stored-data
migration is required. SQLite and PostgreSQL transport selection is unchanged.

For MSSQL deployments, install platform TLS dependencies in both build and
runtime images. Linux builds require OpenSSL development headers and `pkg-config`
(for example `libssl-dev` and `pkg-config` on Debian/Ubuntu); runtime images require
the matching OpenSSL shared libraries and CA certificates. Cross-compilation and
static/musl images must explicitly supply their target OpenSSL toolchain. Windows
uses Schannel and macOS uses Security Framework. Validate your deployment target
and do not assume a prior pure-Rust MSSQL image remains sufficient.

During TLS negotiation, the default trust configuration verifies the certificate
chain and hostname using platform roots. Set `Encrypt=true` to require TLS for
the full session. Omitting `Encrypt` from an ADO connection string allows
login-only encryption when the server does not require encrypted sessions.
For private PKI, provision the platform trust store or set
`TrustServerCertificateCA=/absolute/path/ca.pem` (PEM/CRT/DER supported); the private
CA augments the platform roots and hostname verification still applies. Test with
the actual server hostname and a certificate containing the matching SAN. Do not
set `TrustServerCertificate=true` for sensitive deployments.
That explicit escape hatch still disables chain and hostname validation and is
only used by isolated fixtures. TLS errors should be fixed through trust and
hostname configuration rather than by disabling verification.

## 0.46.0 to 0.47.0: current authority and coherent accepted requests

Upgrade ORM/macros together. `Database` now defaults to
`DeclaredPoliciesRequired`. Install the required entity, field and row providers
for declared policy keys before deployment. Missing providers now return
`AUTHORIZATION_MISCONFIGURED`; an explicit `LegacyPermissive` opt-in retains the
compatibility behavior. This default protects marked policy requirements only;
it does not authorize unmarked operations or create tenant isolation. Sensitive
applications should use `ExplicitPolicyForAllExposedOperations` with host policies.

Federation subgraphs with a declared entity `read_policy` must also register a
`RowPolicy`: generated entity-key resolvers check each fetched row with that
key after entity access succeeds. Authorize the typed row from current request
authority; an entity provider alone does not satisfy this route's row check.
Collection/relation paths retaining unrestricted entity-only visibility have a
separate contract. See the [strict authorization guide](docs/reference/graphql-orm/strict-authorization.md).

For immediate revocation with `auth-agql`, replace independently injected
`AuthSubject`/`DbAuthContext` values with
`AgqlAcceptedRequest::new(authenticated_principal).inject(request)?`. Authenticate
first using the trusted host transport. The fallible injector rejects existing
conflicting copies before mutation; checks also reject missing, mixed actor-kind,
shadowed conflicting or schema-only identities. The complete principal retains
bindings omitted from safe database projections. Never put per-user identity on
shared schema configuration or client-controlled claims into transport evidence.

Wrap the business entity policy in `AgqlCurrentAuthorityPolicy`, providing a
mandatory current resolver, token-status checker, trusted clock and binding
authorizer through `AgqlCurrentAuthorityEnforcement`. Revalidate each selected
sensitive entity operation, including nested relations and Federation lookups.
The binding callback must authorize every applicable restriction or deny. A
narrowed current grant requires fresh authentication/refresh, rather than mutation
of shared GraphQL context. Context-free repository convenience calls deny; custom
resolvers/raw pools/direct loaders must enforce current authority and business
policy explicitly. The custom guard performs immediate checks, not business policy.

The decision observes authoritative status at evaluation. For atomic fencing of a
write racing revocation, use a host transaction/session-version boundary. Read the
[bridge guide](docs/reference/graphql-orm/agql-auth-bridge.md) for transport evidence,
parent expiry, asynchronous expiry checks and unsupported resource restrictions.
No physical database schema or GraphQL SDL migration is required.

## 0.45.0 to 0.46.0: bounded protected offset and search reads

Upgrade runtime/macros together. Generated ordinary and append-only offset lists
with callback-only/prefilter visibility no longer fetch every candidate in one
unbounded allocation. Install the existing host-owned scan configuration before
exposing those operations:

```rust,ignore
let database = database.with_authorized_scan_config(AuthorizedScanConfig::new(
    host_scan_cursor_key, // Secret, randomly generated [u8; 32] from host configuration.
    64,                  // Maximum candidates fetched per SQL batch.
    4096,                // Maximum candidates examined per operation.
));
```

The same configuration controls existing bounded relation and cursor-scan paths;
there is no implicit unlimited fallback or legacy unbounded opt-in. Keep the key
stable across instances sharing encrypted scan cursors and rotate it deliberately.
Missing/zero bounds or exhaustion return `AUTHORIZATION_MISCONFIGURED` before
releasing nodes or misleading partial totals. Configure a finite page limit and
allow room to prove exhaustion: if the final batch exactly fills the remaining
budget, the operation fails closed rather than guessing there are no more rows.
Visible offsets and exact totals are retained only when scanning completes within
the host budget. Empty denied batches do not establish end-of-data. Filters that
require whole-result in-memory matching are rejected on these bounded paths;
move filtering into supported SQL predicates.

Generated search also uses bounded work. Native SQLite/PostgreSQL
ranking is retained and scanned in stable SQL batches when callbacks remain.
Fallback scoring (including MSSQL) scans bounded raw candidates and retains
only the requested highest-score window; its budget includes nonmatching and
unauthorized raw candidates. A complete SQL visibility predicate bypasses row
callbacks as specified by that contract. Complete native search continues using
SQL count/page queries under Complete/Unrestricted visibility. Native PostgreSQL relevance is explicitly widened from SQL real to double precision to match the public f64 score decoder; ordering is unchanged. Generated fallback always requires a scan budget, including when no `RowPolicy` is registered: database RLS is not discoverable through that registry. The
bounds constrain rows fetched/decoded and policy calls, not database planner or
COUNT work; host statement deadlines and indexes remain separate controls.

GraphQL shapes and successful exact count semantics are unchanged. AI/tool
consumers must handle the safe budget error as a failed operation; do not turn it
into an empty page, partial success or an unbounded retry. For large protected
sets use the existing explicit `...Scan` cursor contract where available, which
reports incomplete progress without inventing an exact total, or provide a
reviewed complete SQL visibility predicate. No database/schema migration is
required. Handwritten low-level `fetch_all` APIs remain host-owned full-fetch
boundaries; this change covers generated GraphQL protected offset/search operations.
`RepositorySearchQuery::fetch_all` retains its separate repository policy-record
contract and can materialize fallback candidates; a return-value limit is not
an authorization-work budget for that explicit Rust full-fetch API.

## 0.44.1 to 0.45.0: subscriptions authorize each release

Upgrade runtime/macros together. Existing subscription SDL and public changed
structs are preserved, but delivery is narrower. Every generated ordinary and
append-only event rechecks request auth, subscription scopes/assurance, current
entity policy and current read visibility using the original request Context.
Host revocation policies must consult current authority on each invocation.
Unauthorized events and policy/query failures are silently dropped before any
identifier, provenance or selected payload is released. Selected protected fields
(including aliases/fragments) and event identifiers require field authority;
outer event identifiers also require a subscribable primary key; arbitrary PK
guards are rejected at admission even through aliases/fragments. Requesting a
forbidden dynamic field-policy decision drops the whole event rather than
releasing outer metadata alongside a GraphQL field error.

Selected entity payloads support persisted scalars only. Subscriptions requesting
nested relations, object-valued persisted JSON/custom columns, computed/custom
resolver fields, or fields with arbitrary
GraphQL `guard`/dynamic `visible` behavior are rejected at admission
with `INVALID_INPUT`: their late resolver decisions cannot prove release of outer metadata. Subscribe to
invalidation metadata and refresh separately authorized queries for richer data.

Live payloads now contain the freshly loaded authorized current row. The
GraphQL witness channel retains metadata/typed keys for live and propagated
events; live delivery does not clone historical snapshots for rejected subscribers. Only explicit deleted
preimages retain a snapshot for the default-deny authorization hook. Events are
invalidation notifications, not an immutable change journal: queued historical
payloads, including a previous owner's data after ownership transfer, are not
released. Direct generated deletes suppress their trusted final preimages by default.
To opt in, implement `RowPolicy::can_read_deleted_preimage` with full current
request authorization for the prior-owner snapshot, in addition to ordinary
entity/row/selected-field policies. The new method defaults to deny; no RowPolicy
provider or a permissive `can_read_row` alone never authorizes a deleted snapshot.
`Unrestricted` means no ORM SQL predicate, not visibility under database RLS.
The opt-in callback must independently enforce every tenant/owner and database-
session condition that RLS or another SQL-only policy would have enforced.
Complete/prefilter SQL visibility still suppresses deleted preimages because its
predicate cannot be evaluated against a missing row. Use a separate explicitly
authorized audit/history service if the host cannot prove snapshot access.

Propagated events require current authorization of the target and every source
hop, including source primary keys, foreign keys and relation field. Missing,
deleted, denied or unresolvable sources suppress the event. Propagation stops at
16 relationship hops or 256 examined targets per original change; consumers must
refresh their own authorized queries instead of assuming complete graph history.
Repository-only entities have no public subscription field authority: a propagation chain containing such a source is suppressed in GraphQL, including when its target is public. Target-owned generated emission preserves repository event payload/identity redaction and never creates a repository GraphQL witness. Trusted Rust observers retain their existing event channel.
Only typed keys are retained for source proofs; no recursive sensitive source
snapshots are queued. Public raw/deserialized `ChangedEvent` values sent through
`Database::emit_event` remain available to Rust event observers but no longer
enter generated GraphQL subscriptions. Use generated writes for GraphQL
notifications; a host-owned emitter must implement its own reviewed authorization
boundary rather than injecting raw events. The internal generated witness types
are trusted server mechanisms, not cryptographic authority for untrusted inputs.

`filter.actions` is now honored, including an empty list matching no actions.
Remove `filter.dummy`: supplying it is rejected as `INVALID_INPUT`. No schema or
data migration is needed. AI consumers of generated operations inherit the same
current authorization; this change does not add subscriptions to AI tool APIs.

## Test runner migration: owned database fixtures

For repository contributors, unset `DATABASE_URL`, `TEST_DATABASE_URL`, and
`MSSQL_TEST_DATABASE_URL`; legacy tests no longer connect to supplied endpoints.
Install local Docker and run `scripts/run-owned-database-lanes.sh postgres-legacy`
or `mssql` to explicitly execute container-backed cases. Ordinary unit runs
report those cases as ignored rather than silently passing. Application data,
public library APIs, and persisted formats are unaffected.

## 0.44.0 to 0.44.1: generated resolver public errors

The workspace also raises its compatible `rust_decimal` minimum to 1.43.0,
which removes the upstream optional rkyv 0.7 bridge. ORM SQL/JSON decimal values
and public ORM signatures are unchanged. Applications separately enabling that
Decimal archival feature must migrate their archive integration using the
[upstream 1.43 migration notes](https://github.com/paupino/rust-decimal/releases/tag/1.43.0); do not assume persisted rkyv bytes can be read using another format
version. The ORM does not persist Decimal through rkyv. TLS/QUIC and yanked
dependency patch refreshes require no ORM data migration.

Upgrade runtime/macros together. Generated SQL and Federation failures now use
stable safe GraphQL messages and `extensions.code` instead of backend diagnostic
text. Match public codes such as `INTERNAL_ERROR`, `SERVICE_UNAVAILABLE` and
`CONSTRAINT_VIOLATION`; stop matching SQL text, table names or driver strings.
Existing legacy mutation result objects retain their `success`/`error` shape,
with a safe message in `error` rather than raw backend details. They do not gain
an error-code field in this patch. Typed SQLx constraint categories are retained;
SQL Server errors currently represented as SQLx Protocol retain the sanitizer's
safe `INTERNAL_ERROR` classification.

No data/schema/SDL migration is required. Internal details continue through the
existing opt-in `GRAPHQL_ORM_LOG_INTERNAL_ERRORS` server diagnostic path and are
excluded from client extensions. Host-defined errors and deliberately mapped
extensions remain host-owned. Low-level repository errors remain internal values. Loader String failures now
carry only a public category; handwritten loader consumers should use
`graphql_error_from_loader`. Applications exposing repository errors through
handwritten resolvers must use the public mapping instead of forwarding Display
text. Unknown host loader failures are sanitized as `INTERNAL_ERROR`.

## 0.43.1 to 0.44.0: authorization and relation partition identities

Upgrade `graphql-orm` and `graphql-orm-macros` together. No database schema or
GraphQL SDL migration is required. `AuthSubject::canonical_key()` and
`DbAuthContext::canonical_key()` now return `auth-v2:` plus a SHA-256 digest of
unambiguous, versioned structural fields. Invalidate stored authorization cache
keys and any host cursors derived from the old format; never compare old and new
keys. Hashes are opaque identifiers, not encryption or an authentication proof.

Use the new `partition_key()` value for in-memory authorization partitions.
Equality/hash include complete claims rather than a short fingerprint and
preserve absent versus present-empty metadata. Roles/scopes are treated as sets,
normalizing order and duplicates. JSON object property order is immaterial.
Structural keys retain claim bodies in memory and redact Debug output; external
canonical keys expose only the digest. Continue to exclude tokens/secrets from
claims and protect authorization metadata in host logs and caches.

`RelationKey::from_sql_values()` now preserves SQL type and lossless binary
identity. `RelationKey::new()`/`single()` construct text-only keys. Hosts manually
constructing numeric/UUID/composite loader keys should use `from_sql_values()`
for bind values, or `from_projected_parts(parts, kinds)` for non-null SQL text
projections with exactly one declared type per part. `parts()` remains a text
view, not a complete identity; binary entries now use lossless `bin:` hexadecimal.
Do not rebuild typed identities using `new(key.parts().to_vec())`. Recreate
application-owned loader caches during upgrade. Generated keys and SQL row
projections use matching declared types on SQLite/PostgreSQL/MSSQL. This fix does
not add binary/JSON/decimal source support to the relationship derive; those
values have lossless identity in the general SQL-value key constructor only.

## 0.43.0 to 0.43.1: host-supplied integer primary-key binding

No data migration, public signature, feature or GraphQL SDL change. Fields declared
`#[primary_key] #[graphql_orm(auto_generated = false)]` continue to require the
caller key in the generated create input. Integer keys now compile and bind as
integers in generated insert/readback and related single-key write paths, using
the existing typed key binder. No replacement key is generated, and event/display
IDs retain their existing wire format. String, UUID and binary keys retain their
native binds; composite writes continue to use the complete declared key.

MSSQL `external_writable` still requires a physically writable connection and
never synchronizes or migrates source schemas. SQLite/PostgreSQL managed schema
behavior is unchanged. Supported Rust key types and integer storage domains are
unchanged; the existing signed-i64 SQL-value domain is not widened by this fix.
For narrow PostgreSQL keys use matching externally provisioned `SMALLINT`/`INT`
columns for `i16`/`i32`. Existing static integer-to-`BIGINT` schema defaults and
strict PostgreSQL row decoding are unchanged; this fix does not revise them.
The external consumer `host_integer_key` example uses only a transaction-bound
repository insert; hosts retain allocation, policies and source-schema ownership.

## 0.42.0 to 0.43.0: opt-in runtime GraphQL mutations

The combined 0.43.0 candidate contains the reviewed independent string-binding
fix and runtime slices A–D. Intermediate unreleased version entries below record
reviewed branch contracts; they are not immutable published release identities.
Owner review/merge and an exact-source workspace release remain adoption gates.

No data migration or static API/SDL change. Mutation registration requires an
explicit options builder, checked mutation root, certified environment and host
write authority. Existing read authorities remain source-compatible; releasing
mutation records now requires an explicit post-commit callback override. Default
denial leaves committed writes/journals intact and reports a committed outcome.
Repeated mutation fields with the same validated response key now execute once
with a merged projection, including fragment repeats. Distinct aliases retain
separate transactions in document order. Repeated occurrences reuse terminal
payloads/errors and never restart canceled work. A host extension continuing
execution after resolver cancellation receives nonretryable committed or unknown
outcome errors according to commit confirmation; whole-request cancellation can
still prevent delivery.
See [runtime GraphQL](docs/reference/graphql-orm/runtime-graphql.md) for callback,
null/default/key behavior, cancellation uncertainty and compiled examples.

## 0.41.0 to 0.42.0: opt-in runtime GraphQL reads

Enable `runtime-graphql` alongside an explicit SQLite or PostgreSQL feature. No
stored-data migration or static SDL change is required. Hosts supply request
read authority and AEAD cursor protection before installing a protected module.
The dynamic scalar wire forms are new and do not replace static scalar mappings.
See [runtime GraphQL](docs/reference/graphql-orm/runtime-graphql.md) for composition,
limits, cursor rotation, SDK mappings and pending release/contract gates.

## 0.40.0 to 0.41.0: transactional runtime mutations

Adopt aligned ORM/macros 0.41.0. This is an additive, unpublished successor to A;
no stored-data migration, macro syntax or static GraphQL SDL change is required.
Use `TransactionMode::StateMachine`, a verified runtime mutation environment and
explicit host authority. The host pins its complete policy revision and external
DDL fence. Runtime mutation errors/cancellation now poison only transactions that
perform runtime work; static-only timeout behavior is unchanged. Use the guarded
before-commit hook for atomic host journal writes. Effects remain pending until
the runner commits. See [runtime mutations](docs/reference/graphql-orm/runtime-mutations.md)
for unsupported capabilities, exact omission/null semantics and ambiguous commits.

## 0.39.0 to 0.40.0: owned runtime migration targets

Adopt runtime and macros 0.40.0 together. This unpublished identity retains the released
0.39.0 static capabilities without changing the approved migration contract. Existing static enums, variant imports,
constructors, exhaustive matches, struct literals and function pointers remain
source-compatible; no call-site or stored-data migration is required.

Runtime hosts may opt into `ValidatedRuntimeSchema::physical_schema`, compose
static metadata, explicitly declare owned physical tables, preview a plan, then
apply its immutable artifact with ordinary `ApplyOptions`. Retain intentionally
removed tables in the ownership set to review drops. Baseline validation is always
required for owned plans; `require_clean_schema = false` does not disable their
immutable baseline binding. Replan after drift and after successful application.
Owned application does not reconcile PostgreSQL RLS. Unsupported backends fail
before connection acquisition; unsupported live preservation cases return structured
rejections. See [owned runtime migrations](docs/reference/graphql-orm/runtime-migrations.md).

Owned runtime operations reject unsupported live FK semantics with a scoped
`UnsupportedForeignKey` diagnostic. Use explicit delete `RESTRICT`, `CASCADE` or
`SET NULL`, default update `NO ACTION` and non-deferrable constraints in the initial
profile. Delete `SET DEFAULT`/`NO ACTION`, nondefault update actions and deferral
cannot be faithfully represented by the legacy model. Relevant system/unowned
incoming constraints are checked, including on the pinned apply transaction;
unrelated tables are left intact. Static migration APIs/storage behavior are
unchanged. See the reference for additional PostgreSQL scope/match limitations.

PostgreSQL planning recognizes the unmodified built-in `TIMESTAMPTZ` /
`timestamp with time zone` alias without rewriting metadata, defaults or hashes.
This prevents false alterations and certification failures after applying runtime
DateTime targets. It requires no data migration. Timestamp without time zone,
precision modifiers, arrays and qualified/quoted type names remain distinct;
this is not general SQL type-name normalization. SQLite comparison is unchanged.

The physical dependency environment is not a record-write API or an authorization
certificate. Hosts must fence external DDL and validate their complete public/policy
revision before future mutations; ORM fingerprints exclude host policy revisions.

Static-to-runtime conversion now rejects an epoch-second default on a DateTime
field with a scoped `UnsupportedDefault` diagnostic. Existing static defaults and
storage remain unchanged; Integer epoch-second defaults remain supported. Canonical
runtime datetime defaults retain RFC3339/native timestamp semantics. No implicit
legacy datetime storage conversion or data migration is performed.

## Runtime string predicates and PostgreSQL binding (0.39.1)

Adopt aligned ORM/macros 0.39.1. No data migration, declaration change, GraphQL
SDL change, or cursor-format change is required. SQLite runtime empty suffixes
now match every non-null string, as empty prefixes already do. SQL NULL remains
unknown under comparisons and NOT; use an explicit null predicate to include it.

`PostgresBackend::normalize_sql` is a complete-statement binding boundary:
SQL using only native `$n` parameters retains each index and repeated identity.
A positive rebasing start adds `start_index - 1` to each native index. Previously,
repeated references were incorrectly allocated separate slots; out-of-order
indices were also renumbered. Callers must supply values for the actual native
slots, rather than relying on occurrence order. Ordinary generated static queries
already compose contiguous native indices and require no call-site edits.

Anonymous or mixed placeholder forms retain legacy occurrence-based rebasing;
mixed forms do not express shared native identity. `SqlDialect::normalize_sql`
retains static-fragment occurrence rebasing, including generated fragments with
arbitrary or restarted native labels. Do not use fragment rebasing on a complete
native statement whose repeated parameters share a bound value.

See [runtime string semantics, executable consumer and backend checks](docs/reference/graphql-orm/runtime-queries.md).
Runtime MSSQL remains unsupported before I/O. This independent query fix does
not implement the proposed runtime migration/mutation/dynamic GraphQL contracts.

## Repository host timestamps (0.39.0)

Adopt aligned ORM/macros 0.39.0. Existing declarations require no edits and keep
legacy seconds-based timestamp writes and GraphQL SDL. Add per-field
`#[graphql_orm(timestamp = "host")]` only to `RepositoryEntity` Integer timestamp
fields whose Rust/physical name is `created_at` or `updated_at`. Writable non-null
create inputs now require that annotated field; update inputs use ordinary
omission/null semantics. Explicit UUID keys and `auto_generated = false` remain
unchanged. Host-managed creation timestamps are writable, including on upsert
conflict: enforce immutability through existing restrictions/policies when needed.

PostgreSQL's parentheses/capitalization when deparsing the known ORM epoch-second
default now compare equivalent, avoiding false column alterations. The expression,
storage units and runtime DateTime rules remain unchanged. Regenerate unapplied
migration plans with this revision so their guarded hashes use the same default
comparison.

The annotation alone changes no physical metadata/default or stored value and
replans to no-op. Database defaults remain available to other writers. Removing
defaults is a separate migration. Runtime Integer/DateTime distinctions are not
changed. Propagate transaction/hook/journal errors or cancel the whole transaction;
catching an inner timeout then returning `Ok` does not guarantee rollback.

See [repository timestamp behavior, examples and backend tests](docs/reference/graphql-orm/repository-only-entities.md#host-managed-integer-timestamps).
This repository capability is independent of the runtime migration/mutation and
dynamic GraphQL contracts; it does not implement those proposed APIs.

## Portable group pages and SQL-visible aggregates (0.38.0)

Adopt aligned ORM/macros 0.38.0. No physical schema, data, GraphQL SDL, existing
SQLite cursor wire format or call-site change is required. `fetch_group_page`
remains supported. PostgreSQL now supports single TEXT/VARCHAR group pages:
`Binary` uses bytewise `C` comparison; the retained `SqliteNoCase` variant uses
explicit ASCII A–Z folding then bytewise original-value tie-breaking. PostgreSQL
page grouping uses exact original text equality, independently of source collation;
ordinary aggregates and SQLite page native equality remain unchanged.

An installed row policy no longer automatically blocks ordinary `fetch`: current
`Unrestricted` or `Complete` visibility is required, with policy and caller filters
intersected before aggregation. Residual/callback-only policies still fail closed.
Generated aggregate-field enums supply an entity TypeId through a provided hook;
handwritten enums remain compatible, but must implement `entity_type_id` correctly
to use complete SQL visibility. Unrestricted visibility needs no token.

Keep trusted authorization/public-revision context in page requests, protect
host cursor envelopes as appropriate, and recheck current policy on every call.
Page cursors do not pin a database snapshot. Concurrent insertion/deletion/renaming
can change a multi-page enumeration; refresh from None when refreshing the dropdown.
MSSQL pages and other scalar/multiple grouping keys reject before I/O. Existing
MSSQL ordinary aggregate/provider/schema gates are unchanged.

See [provider, authorization, wire and consistency contract](docs/reference/graphql-orm/typed-aggregates.md)
and its executable standalone example and owned PostgreSQL test. This capability
is independent of runtime contracts A–D and host-managed repository timestamps.

## Policy-aware transaction counts (0.35.2)

Adopt aligned runtime/macros 0.35.2. No schema, stored-data, public API or
GraphQL SDL migration is required. Transaction-bound repository `count` and
`exists` now accept current explicit `Unrestricted` visibility or a complete
SQL predicate from the installed row policy. Complete predicates are combined
with caller filters before counting on the existing pinned transaction.

Entity authorization remains required. Callback-only/prefilter visibility and
residual query filters under an installed policy remain rejected; no full-row
scan replaces SQL authorization. Re-evaluate verified identity and ownership
for every call and never declare a partial predicate complete. Existing
no-policy behavior is retained. See [repository helpers](docs/reference/graphql-orm/runtime-and-writes.md#repository-helpers).

## Policy-aware typed projections (0.35.1)

Adopt aligned ORM/macros 0.35.1. No schema or GraphQL SDL migration is required.
A global `RowPolicy` no longer automatically rejects every projection: return
`ReadVisibility::Unrestricted` deliberately for an unrestricted model or
`Complete(ReadPredicate::from_filter(...))` for visibility fully expressed in SQL.
This is the same contract supported by complete SQLite group pages. The default
`CallbackOnly` and `Prefilter` continue to reject these reads before query I/O;
there is no full-entity fallback. Entity and selected-field policies remain active.

Re-evaluate visibility for every call using verified identity/current ownership.
A complete predicate replaces the residual callback on these supported paths;
do not label a partial predicate complete. Generated projections carry their
associated entity identity. Existing handwritten `ReadProjection` implementations
remain source compatible and support unrestricted visibility; complete predicates
require the provided `entity_type_id` hook to return that associated entity's
`TypeId`. No public GraphQL roots or private model fields are added.

See [typed projections](docs/reference/graphql-orm/read-projections.md) for a
compiled SQL-free private repository example and exact backend/authorization rules.

## Complete text-group pages (0.35.0)

Adopt aligned ORM/macros 0.35.0 after owner review/publication. This is an additive
static aggregate API with no stored-data, existing aggregate SDL or cursor-format
migration. Loop over `fetch_group_page` with a bounded `group_limit`, one text
grouping field and trusted host context. Existing bounded `fetch` remains unchanged;
use pages when the complete distinct set exceeds the group cap.

The initial page profile is SQLite only, with native group equality and explicit
BINARY/NOCASE ordering. Complete SQL row policies are reapplied before grouping;
residual callbacks cannot authorize groups after aggregation. Include verified
identity/public revision in host context and protect the bounded cursor JSON in
an application-owned envelope when required. This fingerprint is not authority.
See [typed aggregates](docs/reference/graphql-orm/typed-aggregates.md) and its
compiled private consumer example for exact null, collation and continuation rules.

Other backends/scalar/multi-key groups fail before query I/O for this new method.
Existing PostgreSQL/MSSQL aggregate behavior remains unchanged. Computed summaries,
joined/computed source reads and private generated GraphQL views remain independent
work; no runtime-schema/dynamic GraphQL adoption is required for this API.

## 0.33.4 to 0.33.5: authoritative generated relationship access

Adopt runtime and macros 0.33.5 together. Generated relationship resolvers no
longer trust preloaded objects as authoritative targets. Install `Database` in
request/schema data; target tables must remain available for current resolution.
Declare complete tenant/identity bindings. Existing public declarations, SDL and
cursor formats are unchanged; snapshots and cached objects grant no authority.

Entity, current row and selected field policies are enforced at traversal.
A denied nullable target is null with a safe child-path error; missing or moved
ownership targets ordinarily return null without errors. Field policy callbacks
may run during traversal preflight as well as ordinary field resolution; both
receive the actual child field context, including its arguments and alias/path.

For bounded batched pages/counts prefer a `ReadVisibility::Complete` SQL predicate.
Callback-only/prefilter policies on to-many links now require the existing
`AuthorizedScanConfig` on `Database`. The resolver scans bounded candidate batches,
counts authorized rows across the complete result and retains only the requested
visible window. Missing configuration or insufficient budget returns a safe error
instead of a partial count/exhaustion claim. This corrective behavior replaces
previously unchecked relation row policies. Concurrent external DML is not a
snapshot-isolation guarantee across separate read statements.

See [the authoritative relationship example](crates/graphql-orm-macros/fixtures/cross-crate-relations/source-models/examples/authorized_links.rs)
and [the relation contract](docs/reference/graphql-orm/entities-and-relations.md).

## 0.33.3 to 0.33.4: generated cross-crate relationships

Adopt runtime and macros 0.33.4 together from the same reviewed published tag.
Generated relationships no longer call the target entity's private placeholder
helper. Existing declarations compile across crate boundaries without application
calls to ORM implementation helpers, duplicate table entities or dynamic schemas.
No call-site, SDL, cursor or stored-data migration is required. Bind every tenant
and target identity member in `from`/`to`; a link grants no target authority.
See [the runnable external fixture](crates/graphql-orm-macros/fixtures/cross-crate-relations/source-models/examples/cross_crate_links.rs).
This focused fix does not add repository-backed GraphQL adapters or establish the
complete cached/preloaded row and field authorization contract.

## 0.33.2 to 0.33.3: repository aggregate enum compatibility

Pin runtime and macros 0.33.3 to the same reviewed full workspace revision.
`RepositoryEntity` aggregate-field enums now remain plain Rust enums, matching
its documented repository-only surface. No direct `async-graphql` dependency
is needed. Existing Rust aggregate calls, field traits, SQL and authorization
remain unchanged; ordinary GraphQL aggregate SDL is preserved. No stored-data
migration or runtime-schema API adoption is required.

Consumers that deliberately exposed a repository enum through GraphQL should
own a GraphQL wrapper or use `GraphQLEntity`; repository enums do not implement
GraphQL input/output traits. See the compiled
[external consumer fixture](crates/graphql-orm/tests/fixtures/repository-aggregate-consumer/src/lib.rs).

## 0.33.1 to 0.33.2: migration compatibility fixture release identity

Adopt runtime and macros 0.33.2 together from the same published workspace tag.
The patch records the merged external migration compatibility fixture under a
new immutable package source identity. No application call-site, generated-code,
GraphQL SDL, configuration or stored-data changes are required.

## 0.33.0 to 0.33.1: Federation fixture release identity

Adopt runtime and macros 0.33.1 together from the same published workspace tag.
This patch records the Federation fixture's router/Hive dependency update;
no application call-site, generated-code, GraphQL SDL, configuration, or
stored-data changes are required. No data migration is needed.

## 0.32.0 to 0.33.0: authorization-aware pagination

Existing `RowPolicy` implementations keep compiling; generated callback-based
list offsets and totals retain their exact behavior. Implement the optional
`read_visibility` method to opt into complete SQL authorization or partial
prefiltering. Complete decisions must be sufficient without a row callback.

Enable `AuthorizedScanConfig` for bounded callback scans on keyset-enabled
entities, and teach clients to resume `continuation` after empty budget-limited
pages. Scan status deliberately differs from connection `hasNextPage`. Exact
callback totals remain on the legacy path. Store a random cursor encryption
key securely and share it across accepting server instances.

Standalone repository keyset helpers now use the authorized executor. Partial
or callback-only policies use `authorized_scan` to advance through denials.
Legacy repository keyset reads remain fail-closed; callback checks now cover
lookahead/probes as well as returned rows. Transaction keyset helpers retain
their existing behavior and do not yet consume the new predicates.

Regenerate SDL/operation catalogues for the additive `*Scan` fields on
keyset-enabled entities. Those fields inherit `keyset_list` scopes and
assurance, and fail closed until enabled. No database migration is required.
See the [canonical pagination guide](docs/reference/graphql-orm/pagination-migration.md)
for examples, supported relation predicates, backend limits, and consistency.

## 0.31.1 to 0.32.0: Federation entity keys and a shareable `PageInfo`

Adopt runtime and macros 0.32.0 together from one reviewed workspace release.
No Rust call site, persisted schema, or database migration changes.

Two exported-SDL changes affect every consumer, including those that do not use
Federation:

1. `PageInfo` now carries `@shareable`. A host that post-processes, snapshots,
   or fingerprints the SDL text must expect `type PageInfo @shareable {` in
   place of `type PageInfo {`. This directive is what allows two `graphql-orm`
   subgraphs to compose into one supergraph; without it, Federation v2
   composition rejects the duplicate non-entity object field.
2. The first entity that declares `federation_key` enables federation on that
   schema, adding `_entities(representations: [_Any!]!): [_Entity]!` and
   `_service: _Service!` to the *introspected* schema. The federation SDL export
   continues to omit them. Update any fixed introspection snapshot, schema
   fingerprint, or root-field count assertion accordingly. Schemas that declare
   no key are unaffected.

To opt an entity into the supergraph, add `federation_key` to its
`#[graphql_entity(...)]` attribute. The entity must also derive
`GraphQLOperations`; it now fails to compile otherwise rather than silently
exporting no key. Consumers with hand-written resolver types for an entity
should note that the generated `@key` is built from the generated resolver's
argument names, so a hand-written `{Entity}Queries` replacement will not export
a key.

Declare reference fields that point at a foreign entity as **nullable**. A
failed entity fetch produces `null` for the reference, and GraphQL null
propagation decides the rest: a nullable reference degrades to `null` and the
referencing subgraph's own fields still reach the caller, while a non-null
reference hung off a generated connection has no nullable ancestor before
`data` and costs the caller the whole response.

Before adding a key, confirm the entity's rows are safe to expose to every
subgraph that joins it. The router's authorization contract covers root fields
only and deliberately skips `_entities`, so a joined field is authorized solely
by the owning subgraph's entity policy, row policy, scope requirement, or
`auth = "required"`.

## 0.31.0 to 0.31.1: patched SQL Server XML dependency

Adopt runtime and macros 0.31.1 together from one reviewed workspace release.
The MSSQL notification parser now uses quick-xml 0.41. Existing input-size,
notification-shape and separately authorized Broker-connection requirements
remain in place. No Rust call-site, GraphQL SDL, persisted-schema or database
migration is required. This dependency update does not grant queue consumption,
DML or schema-management authority to an existing read-only connection.

## 0.30.0 to 0.31.0: native SQL Server query notifications

Adopt the runtime and macros 0.31.0 together from one reviewed full Git revision.
The optional MSSQL notification API uses a separately authorized connection;
existing read-only pools do not acquire queue-consumption or write capability.
External database owners must provision Broker and its dedicated queue/service.
See [SQL Server notification setup](docs/reference/graphql-orm/mssql.md#query-notifications).
No managed schema migration is required or performed. Notifications are one-shot
invalidation hints, not durable row-change events; applications own re-registration,
catch-up, permissions, and reconnect/resynchronization behavior.

## 0.29.0 to 0.30.0: checked calendar-date filters

Adopt `graphql-orm` and `graphql-orm-macros` 0.30.0 together from one reviewed
full Git revision. Backend-neutral semantic consumers must adopt
`graphql-orm-operation-catalog` 0.4.0 from that revision. The AI tool-profile
package remains 0.10.2; rebuild its generated capabilities against the new
semantic catalogue.

Generated calendar predicates now use half-open ranges over the persisted
column: today is `[today, tomorrow)`, future begins at tomorrow, the past ends
at today, `RecentDays(N)` includes exactly today plus `N - 1` preceding dates,
and `WithinDays(N)` includes exactly `N` dates beginning today. `LteRelative`
is inclusive through its selected calendar date by rendering an exclusive
next-date upper bound. Ordinary `Eq`, `Ne`, `Lt`, `Lte`, `Gt`, and `Gte`
continue binding the supplied value without normalization.

`DateRangeInput.start` and `DateRangeInput.end` are now required `String`
fields. Update Rust struct literals that supplied `Option<String>`. Both bounds
must be parseable date/timestamp values and start must not follow end.
`RecentDays` and `WithinDays` accept 1 through 36,600; signed relative offsets
accept -36,600 through 36,600. Generated query execution validates recursively
and returns `INVALID_INPUT` before database work. Handwritten `DatabaseFilter`
implementations remain source compatible because `validate` has a permissive
default; implement it when a custom filter has structured invariants.

The meaning of today remains backend-owned and is now internally consistent:
PostgreSQL uses session `CURRENT_DATE`, SQL Server uses the server-local date
from `GETDATE()`, and SQLite uses UTC `date('now')`. SQLite's in-memory spatial
fallback captures one UTC date per filtering pass and does not push
clock-dependent predicates into its SQL prefilter. This release does not add a
cross-backend application-timezone setting or normalize exact input strings.
A future typed date/time input and context-bound calendar-clock design requires
separate compatibility review.

Date semantic metadata and catalogue fingerprints change. Rebuild reviewed
catalogues, automatic query capabilities, and retained bindings. There is no
database schema, stored-data, backup, or migration-history change.

## 0.27.0 to 0.29.0: computed/relation ordering and complex relation composition

Computed fields can join generated ordering without a handwritten query:

```rust
#[graphql_orm(order_expression(
    name = "Duration",
    expression = "COALESCE(finished_at, :as_of) - started_at",
    parameters = "duration_order_parameters"
))]
```

The expression is trusted, backend-specific server configuration. Requests
continue to supply only `ASC` or `DESC`. For `:named` binds, the configured
synchronous function receives `&async_graphql::Context` and returns
`async_graphql::Result<OrderExpressionParameters>`; use `SqlValue` variants for
the values. Raw `?`, `$n`, and `@Pn` placeholders are rejected. Programmatic
queries using a contextual expression call `EntityQuery::order_by_with_context`.
Generated pagination now adds missing primary-key columns as ascending
tie-breakers. Review the resulting query plan and add an expression/index
strategy where the selected backend supports one.

`SortExpression` now carries bound `values` so query rendering can number
order-expression placeholders after filter placeholders on every backend.
Handwritten parameter-free sort construction should use
`SortExpression::unbound("column ASC")`; handwritten struct literals must add
`values: Vec::new()`.

A readable relation can expose a server-generated count order without a
projection:

```rust
#[relation(
    target = "StaffAssignment",
    from = "id",
    to = "policy_id",
    multiple,
    order_aggregate(name = "AssignedStaffCount", aggregate = "count")
)]
```

Requests again supply only `ASC` or `DESC`. The macro obtains the target table
from its entity type and generates the correlated count from the declared key
mapping. The initial contract supports `count` on unconditional, readable
relations; conditional relations fail compilation when combined with
`order_aggregate`.

For a relation entity that already has a handwritten `#[ComplexObject]` impl,
add `#[graphql_orm(compose_complex_object)]` to the entity and replace that
impl attribute with `#[graphql_complex_object]`. Handwritten methods remain
unchanged; generated relations retain their batching and arguments. Do not
leave both complex-object attributes on the impl.

There is no table, column, constraint, or stored-data migration. Regenerate
and review GraphQL SDL and semantic/capability fingerprints when adding a new
ordering field. Review the query plan for correlated relation counts and add
indexes on the target key columns used by frequently sorted relations.

## 0.26.0 to 0.27.0: conditional polymorphic relationships

Adopt `graphql-orm` and `graphql-orm-macros` 0.27.0 together from one reviewed
full Git revision. Existing relation declarations need no change.

Externally managed tables that reuse one reference column for multiple target
types can declare a fixed source discriminator:

```rust
#[relation(
    target = "Document",
    from = "reference_id",
    to = "id",
    source_condition(field = "reference_kind", equals = 1),
    emit_fk = false
)]
pub document: Option<Document>,
```

The inverse collection can constrain the target rows:

```rust
#[relation(
    target = "Activity",
    from = "id",
    to = "reference_id",
    target_condition(column = "reference_kind", equals = 1),
    multiple,
    emit_fk = false
)]
pub activity: Vec<Activity>,
```

Condition values accept string, integer, float, and boolean literals. A source
condition must name a persisted scalar Rust field with a matching type; target
conditions name a physical target column and use the same trusted, bound-value
SQL path as generated filters. Conditional relationships always require
`emit_fk = false` because the discriminator makes the join conditional rather
than a physical foreign-key contract.

No database, table, column, constraint, or stored-data migration is required.
After adding conditional relationships, regenerate the semantic catalogue and
any derived capability fingerprints so the new selectable graph is reviewed
and deployed atomically.

## 0.25.1 to 0.26.0: agql-auth 0.18.0 alignment

Git consumers using `auth-agql` must align direct `agql-auth` dependencies to
0.18.0 at merged revision `527d15d28e3c295a6f6b5e6d74559a7aecdc1322`.
Adopt aligned `graphql-orm` and `graphql-orm-macros` 0.26.0 from the same
reviewed monorepo revision. The bridge remains projection-only. Hosts adopting
typed authorization-role grants follow the upstream issuer/resource-server
rollout; no ORM schema, migration, generated-code, database-policy, or
stored-data change is required.

## 0.25.0 to 0.25.1: agql-auth 0.17.1 alignment

Git consumers using `auth-agql` must align direct `agql-auth` dependencies to
0.17.1 at merged revision `b792241b7d9bb46bad81dde4534ae5b39857f614`.
Adopt aligned `graphql-orm` and `graphql-orm-macros` 0.25.1 from the same
reviewed monorepo revision. The upstream patch makes default session-context
serialization compact; no API, schema, migration, generated-code,
database-policy, or stored-data change is required in this workspace.

## 0.24.0 to 0.25.0: agql-auth 0.17 alignment

Git consumers using `auth-agql` must align direct `agql-auth` dependencies to
0.17.0 at merged revision `82650a447f3b6875160254fa1293b3a0e305c224`.
The role-scope expansion contract is additive and opt-in; the ORM bridge does
not fetch catalogues or change authorization decisions. No schema, migration,
generated code, or database-policy change is required. Adopt aligned
`graphql-orm` and `graphql-orm-macros` 0.25.0 from the same reviewed revision.

## 0.23.0 to 0.24.0: agql-auth 0.16 alignment

Hosts enabling `auth-agql` or depending directly on `agql-auth` must align to
version 0.16.0 at merged revision
`3bc38cd94794f1e868a9cc3a5551047b95a32105`. Adopt `graphql-orm` and the
aligned `graphql-orm-macros` 0.24.0 from the same reviewed monorepo revision.
This retains one public auth type universe. Version 0.16 adds
consumer-supplied exact-only hierarchical matcher policy; the ORM bridge
remains projection-only and does not select or install that policy. No
database, schema, GraphQL SDL, generated-code, token, backup, or stored-data
migration is required.

## 0.22.1 to 0.23.0: explicit collection-bound semantics

Update `graphql-orm`, `graphql-orm-macros`, and
`graphql-orm-operation-catalog` together to 0.23.0 / 0.3.0 at one reviewed
full Git revision. No database, table, column, constraint, or AI
schema-module migration is required.

Regenerate semantic catalogues and automatic query capabilities. Many
relationships now require `collection_bound`. Old catalogue version `1`
payloads are rejected. Server-fixed object lists no longer accept a
model-selected `maximumItems` and use the declared semantic ceiling in
disclosure.

## 0.22.0 to 0.22.1: relationship semantic argument correction

Update `graphql-orm` and `graphql-orm-macros` together to 0.22.1 at one
reviewed full Git revision. No resolver SDL, database schema, table, column,
constraint, data, or AI schema-module migration is required.

The canonical semantic catalogue now describes a generated to-many
relationship's nullable ordering argument as `ChildOrderByInput`, matching the
resolver SDL. Root list queries continue to describe and accept
`[ChildOrderByInput!]` as before. Regenerate semantic catalogues and automatic
query capability fingerprints after adoption; do not preserve fingerprints
derived from the incorrect relationship argument shape.

`AiGraphqlQueryCapabilityCatalog::compile` remains strict. Any future
catalogue/SDL type, nullability, list-item, name, or argument-set mismatch
continues to fail readiness.

## 0.22.0 canonical GraphQL semantic catalogue

Update `graphql-orm` and `graphql-orm-macros` together to 0.22.0 at one
reviewed full Git revision. Backend-neutral consumers use
`graphql-orm-operation-catalog` 0.2.0.

Existing entity and operation declarations continue to compile. The former
minimal borrowed `GraphqlEntitySemanticMetadata` values are now owned,
serializable catalogue values with typed field capabilities. Code constructing
those structs directly must migrate to the expanded fields or, preferably,
consume `Entity::graphql_semantic_metadata()` and
`graphql_orm_semantic_catalog()`.

Descriptions resolve from an explicit semantic `description`, then Rust doc
comments, then a stable humanized public-name fallback. Use the same doc text
when an entity also derives `async_graphql::SimpleObject`; that external derive
owns its SDL field documentation. Sensitive fields are now structurally
`Secret` and `NeverExport`, while `private` and `read = false` fields remain
absent.

Handwritten resolver roots can publish canonical metadata beside their
`async-graphql` impl:

```rust,ignore
#[derive(Default)]
struct HealthQueries;

#[graphql_orm_custom_operations(kind = "query", authorization = true)]
#[async_graphql::Object]
impl HealthQueries {
    /// Returns current service health.
    #[graphql_orm(
        result_classification = "public",
        result_export = "exportable"
    )]
    async fn health(&self) -> String {
        "ok".to_owned()
    }
}

schema_roots! {
    entities: [Account],
    described_query_types: [HealthQueries],
}
```

The `described_query_types`, `described_mutation_types`, and
`described_subscription_types` lists replace the need to repeat one root in
both an `extra_*` list and `semantic_custom_operations`; direct
`GraphQLSemanticObject` results are collected as well. Legacy lists remain
supported, but the same root cannot use both forms.

Unclassified custom scalar/enum leaves now fail safe as
`Secret`/`NeverExport` and therefore do not become automatic AI capabilities.
Declare `result_classification` and `result_export` together only for a
reviewed exportable root. An exportable scalar/enum list additionally requires
positive `result_maximum_items`; custom enum/scalar wrappers may need the
explicit `result_type_kind`. Object results continue deriving authority-neutral
disclosure from selected fields, and a root declaration can only tighten it.

Generated aggregate operation fingerprints now include their owning public
entity identity. Compiled aggregate plan, projection, and disclosure
fingerprints also bind exact selected grouping fields and metric
field/operator pairs. Refresh any stored host allowlists; a response with
unselected or drifted aggregate identities is rejected before provider egress.

The catalogue and per-operation semantic fingerprints intentionally change
when public descriptions, fields, relationships, capabilities, classifications
or exposure change. They are drift evidence, never authority. There is no
database, stored-data, backup, migration-history, or AI schema-module migration.
Generated broadcast subscriptions are now described as best-effort and are not
eligible for a durable wait. A custom subscription may declare bounded
`replay_then_live` semantics only beside its resolver; downstream runtimes must
still register and verify the matching authoritative cursor/watermark source.

Public mutations now carry a closed AI execution classification in semantic
catalogue v1. Existing declarations remain `Prohibited` and therefore acquire
no AI capability. Opt in generated categories with `ai_mutations(...)`, or add
`ai_execution = "automatic" | "approval_required" | "prohibited"` to an
existing mutation `graphql_orm_custom_operations` declaration. This changes
semantic fingerprints only. It does not change SDL, resolver behavior,
database schema, stored rows, or authorization.

Typed grouped aggregates are additive. Every `GraphQLEntity` now emits a
closed aggregate-field enum for repository use, while no GraphQL root is added
unless the entity declares `aggregate = true`. That opt-in changes the schema
and operation catalogue by adding the bounded aggregate query. Decimal fields
must declare `#[graphql_orm(decimal(precision = P, scale = S))]`; SQLite stores
their exact scaled integer representation while PostgreSQL and SQL Server use
native fixed-precision types. Adding a new Decimal column is an ordinary
application schema migration, but adopting this release without declaring one
requires no database or stored-data migration. Logical backups containing a
Decimal field use the new exact Decimal value kind and include precision/scale
in the schema hash. Produce and restore those backups with 0.22.0 or later;
string-typed Decimal backup values are rejected instead of being coerced.

SQL Server compatibility constructors remain physically read-only, so existing
MSSQL applications acquire no write authority after upgrading. To adopt DML
against an externally managed schema, change both boundaries explicitly:

```rust,ignore
#[repository_entity(
    backend = "mssql",
    table = "dbo.WorkItems",
    schema_policy = "external_writable"
)]
struct WorkItem { /* externally reviewed columns */ }

let database = Database::<MssqlBackend>
    ::connect_ado_external_writable(connection_string)
    .await?;
```

Review the database principal, table contract, entity/field/row policies,
upsert key uniqueness, and transaction behavior before adopting this mode.
`ExternalWritable` permits generated row DML only. It does not enable SQL
Server migration planning/application, managed RLS/search structures,
runtime-schema writes, or backup/restore. No ORM schema or stored-data
migration is performed by this release.

Generated writes in 0.22.0 also tighten the row-authorization boundary without changing public
top-level method signatures. Update/delete/bulk helpers now evaluate the locked preimage and perform
exact-key DML on one pinned transaction. Generated upsert helpers select state-machine isolation.
If application code calls `MutationContext::upsert` inside an explicit
`Database::transaction(TransactionMode::Default, ...)`, change that transaction to
`TransactionMode::StateMachine` and retry the complete callback when a serialization conflict is
classified retryable. Default-mode upserts now fail closed instead of accepting an unfenced
absent-key decision. No table, column, stored-data, migration-history, backup, GraphQL SDL, or AI
schema-module migration is required.

## 0.21.1 agql-auth 0.15 session-bound delegation alignment

Update `graphql-orm` and `graphql-orm-macros` together to 0.21.1 at one
reviewed full Git revision. Applications that directly use `agql-auth` must
align that dependency to the same exact source:

```toml
agql-auth = { git = "https://github.com/Dastari/agql-auth.git", rev = "e841ffd382082ad7419be259fe957f949b956ff7", version = "0.15.0" }
```

The optional `auth-agql` bridge remains a one-way principal projection and
requires no source changes. Version 0.15 adds upstream session-bound,
access-token-only delegation types; it does not make the ORM an issuer or
session authority. Hosts using those APIs must install an authoritative
`VerifiedActiveUserSessionResolver`, narrow current authority, and retain the
exact actor, resource, correlation, and registered-operation bindings.

There is no ORM schema, GraphQL SDL, migration-history, backup, stored-data, or
agql-auth database migration. Remove older direct pins rather than resolving
two auth package/type universes.

## 0.21.0 Backend-neutral operation catalog and companion derives

Update `graphql-orm` and `graphql-orm-macros` together to 0.21.0 at one
reviewed full Git revision. Existing imports of resolver-operation metadata
through `graphql_orm::graphql::orm` remain source compatible; the canonical
types now live in `graphql-orm-operation-catalog` 0.1.0 so database-neutral
manifest producers do not have to select an ORM backend.

Reusable companion packages exposing mutually exclusive `sqlite`, `postgres`,
and `mssql` features may replace `#[graphql_entity(...)]` with
`#[backend_selected_graphql_entity(...)]`. The latter accepts the same entity
arguments except `backend` and supplies the backend from the companion crate's
own selected feature. Application entities with a fixed backend should keep
the ordinary explicit `backend = "..."` declaration.

No database, SDL, migration-history, backup, operation fingerprint, or stored
data migration is required.

## 0.20.0 Semantic entity descriptions

Update `graphql-orm` and `graphql-orm-macros` together to 0.20.0 at one
reviewed full Git revision. Existing derives and handwritten `Entity`
implementations require no source changes.

Hosts may add a public entity description and public field descriptions:

```rust
#[graphql_entity(
    table = "records",
    plural = "Records",
    description = "Records visible in reviewed application workflows"
)]
struct Record {
    #[primary_key]
    #[graphql_orm(description = "Stable public record identity")]
    id: String,
}
```

Read the resulting `GraphqlEntitySemanticMetadata` through
`Entity::graphql_semantic_metadata`. The derive omits private/non-readable
fields and never includes physical column identities or policy keys. This is
descriptive metadata only; consumers must still explicitly select fields,
assign disclosure classification, and perform ordinary authorization.

There is no database, SDL, backup, or stored-data migration. The optional
`router-protocol` feature now resolves protocol crate 0.2.0, whose wire payload
remains protocol major 1.

## 0.19.0 Compound foreign keys and directional indexes

Update `graphql-orm` and `graphql-orm-macros` together to 0.19.0 at one
reviewed full Git revision. Existing entity declarations using the original
`index = "a,b"` and single-column relation forms remain source compatible.

Compound managed relations now produce one physical constraint. Declare the
ordered Rust source fields and ordered target database columns together:

```rust
#[relation(
    target = "SnapshotRecord",
    from = ["provider", "tenant_key", "generation"],
    to = ["provider", "tenant_key", "generation"],
    on_delete = "cascade"
)]
snapshot: Option<SnapshotRecord>,
```

Every target member must be present in the same managed schema model and the
ordered tuple must be an exact primary key, composite unique declaration, or
unconditional unique index. Source members are translated through
`#[graphql_orm(db_column = "...")]`; target members remain database-column
names. A migration that previously passed only the referencing entity may need
to include the referenced repository/schema entity so uniqueness and type
compatibility can be proven.

Named directional ordinary indexes use the nested form:

```rust
#[graphql_entity(index(
    name = "idx_snapshot_latest",
    columns = ["provider", "tenant_key", "generation"],
    directions = ["asc", "asc", "desc"]
))]
```

Omitting `directions` keeps every column ascending. If supplied, its arity must
match `columns`. Existing string index declarations keep generated names.

Use `#[graphql_orm(min_exclusive = 0)]` or
`#[graphql_orm(max_exclusive = 100)]` when an existing check uses strict
comparison. Use `#[graphql_orm(default = false)]` only to suppress the
conventional implicit default inferred for a `created_at` or `updated_at`
field; SQL-expression defaults remain string literals.

### Public model migration

`ForeignKeyModel` now owns `column_pairs: Vec<ForeignKeyColumnPairModel>` and
an optional observed `constraint_name` instead of scalar source/target column
fields. Replace single-column struct literals with
`ForeignKeyModel::single(...)`; compound callers construct the ordered pair
list. `IndexDef` adds `column_directions`; constructor-based callers need no
change, while direct struct literals must supply `&[]` for compatibility or an
exact direction slice. These changes are why the aligned packages advance as
a pre-1.0 minor version.

### Existing database adoption

There is no adoption flag or unchecked migration-history bypass. Plan against
the live database normally. When introspected primary keys, unique keys,
foreign-key members/order/target/delete action, ordinary index name/order, and
supported check expressions are semantically equal, the plan is empty and
ordinary `apply_migration` records the version without DDL. This preserves all
rows and constraints.

The check comparator intentionally accepts only a closed grammar of simple
identifiers, literals, comparison operators, parentheses, and commas. It
normalizes physical names, whitespace, keyword case, redundant balanced outer
parentheses, and quoting of ordinary lowercase portable identifiers;
case-sensitive quoted identifiers remain distinct. It does not infer
mathematical or type-affinity equivalence. Unsupported, weakened, partial,
reordered, or ambiguous contracts remain explicit drift and must not be
force-adopted.

Schema hashes now bind ordered compound-FK members and effective index
directions while treating physical check/FK names as non-semantic. Refresh any
reviewed hash expectations and run an empty replan plus backend integrity
checks before removing a legacy migration path. No application row or GraphQL
schema migration is otherwise required.

## 0.18.0 Router metadata and `agql-auth` 0.14 scopes

Update `graphql-orm` and `graphql-orm-macros` together to 0.18.0 at one
reviewed full Git revision. Generated operation authorization declarations,
the optional `router-protocol` export, and standard Federation authorization
metadata are additive source and schema capabilities, but generated operation
authorization fingerprints advance to version 2. Rebuild generated code and
review any consumer that persists or compares those fingerprints.

Existing databases, schema modules, RLS policy, and stored application data do
not require migration. Router adoption is separately opt-in and requires each
host to expose its finished SDL and matching protocol descriptor.

The workspace now pins `agql-auth` 0.14.0 at exact revision
`413fda3435f060604cd653c11e2cc18a668aace1`:

```toml
agql-auth = { git = "https://github.com/Dastari/agql-auth.git", rev = "413fda3435f060604cd653c11e2cc18a668aace1", version = "0.14.0" }
```

Update any direct host dependency at the same time so Cargo resolves one
package and type universe. The `auth-agql` bridge continues consuming the
normalized `AuthPrincipal::scopes()` vector, so it has no Rust API, GraphQL,
database, RLS, or stored-data migration.

The upstream access-token wire default is breaking: newly issued access JWTs
use the OAuth space-delimited `scope` string instead of the pre-0.14 `scopes`
array. Upstream validators accept both by default for a bounded transition;
direct JWT decoders must add standard-claim support before issuer cutover.
Purpose tokens retain their separate `scopes` array. Follow the upstream
0.13-to-0.14 staged migration and wait for the maximum old access-token TTL
plus validation leeway before rejecting legacy claims.

## 0.17.0 Provider-Neutral Operation Assurance

Update `graphql-orm` and `graphql-orm-macros` together to 0.17.0 at the final
reviewed full revision. If `auth-agql` is enabled, match its exact upstream
dependency:

```toml
agql-auth = { git = "https://github.com/Dastari/agql-auth.git", rev = "413fda3435f060604cd653c11e2cc18a668aace1", version = "0.14.0" }
```

This release is additive and opt-in. Existing schemas install no assurance
enforcement, apply no interactive-mutation default, and retain their current
query, mutation, subscription, authorization, RLS, SDL, and database behavior.

### Before

```rust
let schema = schema_builder(database).finish();
```

### After: staged adoption

First build a compatibility registry and audit the current mutation surface:

```rust
let registry = OperationAssuranceRegistry::builder(
    graphql_orm_operation_catalog(),
    AssuranceSchemaConfig::legacy(),
).build()?;
let audit = registry.audit();
```

Then register custom resolver fields, assign machine/service/safety-teardown
actor classes, and give every exposed mutation either `require(...)` or
`exempt(...)`. Custom fields use `DeclaredAssuranceGuard`; generated fields
already call the runtime hook.

Next configure an interactive default while strict mode remains off:

```rust
let config = AssuranceSchemaConfig::legacy()
    .with_default_interactive_mutation_policy("interactive.recent-auth")?;
```

Install `AssuranceEnforcement` only after the upstream policy set, injected
clock, accepted request principal, error handling, and step-up UX are ready.
With `auth-agql`, use `AgqlAssuranceEvaluator`. Server denials expose lowercase
extension key `code` with `STEP_UP_REQUIRED`, `UNAUTHENTICATED`, or
`FORBIDDEN`.

Finally enable `with_strict_mutation_classification(true)` and make
`ensure_complete()` or `audit().assert_complete()` a CI gate. Export
`manifest()` for client codegen and `schema_metadata()` for directive-aware
schema tooling. Both are descriptive/advisory; keep server enforcement enabled
for every protected operation.

### Compatibility and rollback

No database, stored-data, GraphQL-data, session, or token migration is needed.
Queries and subscriptions never inherit the mutation default. Ordinary
resolver auth and authorization continue independently; an assurance exemption
does not grant authority. Machine/API-token principals cannot satisfy a user
session requirement through the upstream evaluator and must be explicitly
classified according to server policy.

To roll back, remove `AssuranceEnforcement` from schema data and restore
`AssuranceSchemaConfig::legacy()` (or stop building the registry), then return
both ORM crates to the prior reviewed exact revision. Remove the client
manifest expectation at the same time. Existing database rows and
authentication sessions require no rewrite.

See [Operation assurance](docs/architecture/operation-assurance.md) for the complete API and
trust boundaries.

## 0.16.0 Generated Resolver Operation Metadata

Update both Git-only graphql-orm crates to 0.16.0 at the reviewed final full
revision. Existing entity declarations and `schema_roots!` blocks require no
source changes. `GraphQLOperations` now also implements
`GraphqlOperationMetadata`; `schema_roots!` adds the
`graphql_orm_operation_catalog()` helper in the same module as its existing
schema helpers.

Hosts that previously reconstructed resolver names from entity/plural names
should instead select the exact generated root coordinate from the catalog:

```rust
let operation = graphql_orm_operation_catalog()
    .resolve(GraphqlOperationKind::Query, "users")
    .expect("reviewed generated operation remains exposed");
let generated_fingerprint = operation.fingerprint();
```

Do not substitute the catalog fingerprint for a complete finished-schema
registry fingerprint when a host composes custom roots. Do not treat metadata
discovery as registration, enablement, authorization, or disclosure approval.
Document operation names, server-authored document hashes, selected result
fields, model-facing argument schemas, static disclosure contracts, and
current resolver/RLS authorization remain separate host/downstream bindings.

Generated mutation none/allowlist/denylist policy now appears as
`is_exposed() == false` on the corresponding resolved descriptors; repository
writes and generated subscription behavior are unchanged. A root-level
`external_read_only` policy also reports derive-generated mutation and
subscription descriptors as unexposed because that root composes neither
operation type. Private typed read projections remain repository-only and do
not add descriptors or change generated GraphQL operation fingerprints. List
categories describe connection shape rather than a fixed runtime bound; retain
explicit host/tool output limits because `PaginationConfig` remains
configurable.

This is an additive pre-1.0 public API/generated-code release. Existing
GraphQL SDL, resolver execution, database schema, stored data, migrations,
backups, authorization, and RLS behavior do not change. No database or data
migration is required. Refresh lockfiles, update both aligned versions, and
rerun backend, naming, schema exposure, and consumer fingerprint gates.

## 0.15.0 Exact Bounded-Mutation Sentinels

Update both Git-only graphql-orm crates to 0.15.0 at the final reviewed full
revision. The release corrects generated single/composite bounded update and
delete plus retention purge when `MutationLimit` is 100 or greater. Hosts do
not need to change existing calls: the generated implementation now obtains
the exact `maximum + 1` sentinel without applying the public 100-row page cap.

Public GraphQL, connection, repository, runtime-query, and `PageInput` limits
are unchanged. No uncapped public read surface is introduced. Residual or
in-memory filters on bounded mutations now return stable `INVALID_INPUT`
before mutation; replace such filters with a completely database-rendered
predicate. Database-renderable filters preserve exact all-or-nothing results,
and any selected-versus-affected cardinality change fails the transaction.

No database schema, stored data, GraphQL SDL, entity declaration, or backend
migration is required. Refresh lockfiles and rerun high-ceiling overflow,
authorization/RLS, event, rollback, and restart checks. The optional agql-auth
bridge remains released 0.12.0 at exact revision
`3f3b0c5365adfbe436514a681d977b600991b797`; matching direct host dependencies
must keep that exact version and full revision so one type universe resolves.

## 0.14.0 agql-auth 0.12 Bridge Alignment

Update both Git-only graphql-orm crates to 0.14.0 at the final reviewed full
revision. When the host also depends on agql-auth, its dependency must match the
bridge exactly:

```toml
agql-auth = { git = "https://github.com/Dastari/agql-auth.git", rev = "3f3b0c5365adfbe436514a681d977b600991b797", version = "0.12.0" }
```

This yields one agql-auth package/type universe. Do not use a branch, local path
override, abbreviated revision, or different version requirement.

The public converter functions and exact identity/authorization-context
mappings remain available. The bridge now omits malformed or structurally
inconsistent session assurance, and it copies only the documented string
`policy_version` from `AccessTokenMetadata.additional`. Hosts that read other
custom values from `AuthSubject.claims.additional` must move those values into
an explicit application-owned request context. This observable narrowing makes
the release 0.14.0; macro syntax/output is unchanged, but the companion version
advances under the aligned release policy.

Direct agql-auth users must separately follow its 0.10→0.12 migration. The 0.11
`AuthRateLimitStore` contract is atomic and versioned; graphql-orm supplies no
implementation and requires no ORM schema migration. The 0.12 typed
`EssentialAcrs` request and `matched_acrs` outcome remain provider evidence.
They do not enter the bridge or imply local MFA. Only a host-constructed,
session-bound, structurally consistent `SessionAssurance` can populate
`AuthAssurance`/`DbAuthContext.assurance`; the exact `MfaAcceptance` decision is
retained. A mapped `microsoft-entra/acrs/c1` context remains distinct from
standard scalar `acr`, AMR, roles, scopes, tenant, and `policy_version`.

No database schema, stored data, GraphQL SDL, generated code, resolver naming,
or backend migration is required. Refresh lockfiles and inspect `cargo tree` for
one agql-auth revision before running the host's authorization and live restart
gates; compilation alone is not endpoint approval.

## 0.13.0 Runtime Relation Batching and PostgreSQL Constraint Introspection

This Git-only 0.13.0 release contains two coordinated prompts: validated
runtime relation batching and PostgreSQL constraint-index upgrade idempotency.
Update both aligned crates to the final reviewed full revision.

Existing static entities, GraphQL SDL, generated repositories/relations,
transactions, authorization/RLS, top-level `gormrq1` and legacy cursors,
`RuntimeRecord`, serialized `RuntimeSchema`, third-party backend traits, and
stored rows require no source or data migration. The new `gormrr1` relation
cursor is accepted only by `RuntimeRelationBatchRequest` and must not be
translated to or from another cursor family. Hosts opting into runtime
relations replace host SQL/N+1 loaders with an anchored parent read followed by
explicit bounded relation layers. Request next-layer relation keys with
`runtime_relation_batch_request_with_relation_keys`, then pass the opaque
anchors returned by `RuntimeRelationBatch::relation_parents` into the next
batch request; see
[Validated runtime relation batching](docs/reference/graphql-orm/runtime-relations.md).

PostgreSQL operators should replan a complete generated target before rollout.
Constraint-owned PRIMARY KEY/UNIQUE backing indexes are now classified as
constraints, not secondary indexes, so an unchanged schema or table-additive
upgrade produces no `DropIndex` for them. Composite UNIQUE metadata now renders
as `UNIQUE (a, b)` during new table creation and introspects in key order. No
existing constraint or index is rewritten merely by upgrading the library. If
an older managed table was created without a declared composite UNIQUE because
of the former CREATE TABLE omission, the live/target mismatch is real and
requires an explicit reviewed migration; do not mark an old module version as
newly applied.

MSSQL static reads remain compatible and runtime relation execution returns
`unsupported_backend` before I/O. No macros or entity declarations changed;
the macros version advances only under the repository's aligned Git-only
release policy.

## 0.12.0 Runtime Query Execution

Update both Git-only crates to 0.12.0 at the reviewed full Git revision. This
is an additive pre-1.0 public runtime API release; macro declaration/generated
behavior is unchanged, but the aligned companion version advances under the
repository release policy.

Existing static entities, repository/GraphQL reads, mutations, transactions,
authorization, RLS, keyset cursors, third-party `OrmBackend` implementations,
database schemas, and serialized `RuntimeSchema` documents need no source,
cursor, schema, or data migration. The new `gormrq1` cursor is used only by
`RuntimeReadRequest` and is intentionally distinct from static/legacy cursors.
Do not translate or accept offset cursors on this boundary.

Runtime-schema hosts may replace their own SQL/filter/order/row-decoding layer
with the validated constructors on `ValidatedRuntimeSchema` and
`Database::execute_runtime_read`. Re-resolve handles after schema activation;
old fingerprints fail closed. Hosts must compile authorization constraints to
a second `RuntimePredicate` and structurally combine it with the application
predicate. See [Runtime queries](docs/reference/graphql-orm/runtime-queries.md).

No migration is required. MSSQL continues to compile and retain static reads,
but returns the stable unsupported capability for runtime execution.

## 0.11.0 Repository-Only Entities

Update both Git-only crates to 0.11.0 at the final reviewed full Git revision.
This is an additive pre-1.0 minor release: it introduces the public
`RepositoryEntity` derive, `#[repository_entity(...)]` declaration attribute,
`RepositoryQuery`, repository field-policy callbacks, and generated ordinary
Rust DTO/input types. Existing `GraphQLEntity`, `GraphQLSchemaEntity`,
`GraphQLOperations`, schema roots, SDL, and stored schemas remain compatible.

To move a persisted entity out of GraphQL entirely, replace its GraphQL derives
and `#[graphql_entity(...)]` with:

```rust
#[derive(RepositoryEntity, Clone, serde::Serialize, serde::Deserialize)]
#[repository_entity(
    backend = "sqlite",
    table = "credentials",
    plural = "Credentials",
    default_sort = "username ASC"
)]
struct Credential { /* unchanged persisted fields */ }
```

Remove it from `schema_roots!`; attempting to register it is now an intentional
compile error. Replace the legacy pool-bound list builder with
`Credential::query(&database)`. Primary/unique lookups, writes, projections,
and `MutationContext` calls retain their generated names. Repository-only
create/update types include writable private fields, so host duplicate DTOs are
not needed.

Existing `FieldPolicy` implementations compile unchanged. Fields with no
declared key keep the existing repository decision; a field carrying
`read_policy`/`write_policy` is denied by the new default repository callbacks
until the provider implements `can_read_repository_field` and/or
`can_write_repository_field`. This deliberate fail-closed behavior prevents a
missing GraphQL `Context` from becoming authority.

Changing only the generation surface does not alter `SchemaModel`, migration
plans, schema/module fingerprints, backup descriptors, tables, indexes,
constraints, RLS, or data. No data or schema migration is required. Sensitive
repository mutation-hook snapshots/events are more restrictive by design: hook
state is redacted and cannot be downcast to the original entity, and change
events omit the entity payload when the declaration has a sensitive field.
Before-write input hooks remain typed and can deliberately transform the value.
See [Repository-only entities](docs/reference/graphql-orm/repository-only-entities.md).

## 0.10.0 Runtime Record Read Foundation

Update both Git-only crates to 0.10.0 at the reviewed full Git revision.
Repository release policy keeps companion versions aligned for a public
runtime API release; declaration syntax and generated code are unchanged.

This is an additive pre-1.0 runtime API release. Existing derived entities,
repositories, GraphQL SDL, database schemas, migration history, backups,
authorization, and static backend behavior require no source or data
migration. Existing `OrmBackend` implementations remain source-compatible;
the new `RuntimeRowDecoder` capability is separate and defaults to a
fail-closed unsupported result.

Runtime-schema hosts may replace host-owned value/row-decoding models with
`RuntimeValue`, `RuntimeRecord`, and handles resolved from their existing
`ValidatedRuntimeSchema`. Resolve fresh handles after catalog/schema
activation: owned handles and records are bound to the creating schema
fingerprint, and mixing generations returns `schema_mismatch`. SQLite UUID,
JSON, and datetime fields must use the documented text representation;
PostgreSQL uses native UUID/JSON(B)/TIMESTAMPTZ types. Datetimes canonicalize to
UTC at PostgreSQL-compatible rounded microsecond precision.

No database migration is required. MSSQL runtime-row decoding is deliberately
unsupported in this slice; its static generated reads are unchanged. See
[Runtime values, records, handles, and row decoding](docs/reference/graphql-orm/runtime-records.md).

## 0.9.0 Bounded Append-Only Retention Purge

This release adds public runtime and generated surfaces and extends public
schema/backup descriptors, so it is a pre-1.0 minor release rather than a
patch. Update both crates to 0.9.0 at the final reviewed release revision.

Derive-generated entities need no source change unless they opt in. Code that
constructs public descriptors manually must add disabled retention state:

- `RuntimeCollection { retention_purge: false, .. }`;
- `TableModel { retention_purge: false, .. }`;
- `EntityBackupDescriptor { retention_purge: false, .. }` (older serialized
  descriptors default this field to `false`);
- `EntityMetadata` literals add `retention_policy: None`. Existing
  `EntityMetadata::from_schema` calls remain source-compatible; only code that
  deliberately supplies a retention key uses `from_schema_with_retention`; and
- exhaustive matches on `EntityAccessSurface`, `RuntimeSchemaDiagnosticCode`,
  or `MigrationStep::SetAppendOnly` must handle the new retention variant/field.

Low-level backend capability traits gained safe default methods that reject
retention maintenance, so out-of-tree implementations remain source-compatible
unless they deliberately opt into this contract. SQLite and PostgreSQL provide
the supported implementations. Existing format-v1 owned runtime-schema JSON
without `retention_purge` continues to deserialize with the capability
disabled.

Existing append-only entities and fingerprints remain unchanged. To opt in,
add a dedicated policy key such as
`retention_purge = "audit.retention.purge"`, register an `EntityPolicy` that
allows only `EntityAccessSurface::RetentionMaintenance`, and replace raw purge
SQL with `Database::retention_transaction[_with_auth]` plus
`RetentionContext::purge`. Keep ordinary write policy keys separate.

Enabling or disabling retention changes managed enforcement and requires a new
host/module migration version. SQLite adds the reserved, structurally validated
`__graphql_orm_retention_context` table and replaces the DELETE trigger.
PostgreSQL replaces the append-only function contract and, when managed RLS is
enabled, adds the transaction-local retention DELETE policy. There is no row
data rewrite. Validate foreign-key behavior and the intended cutoff before
enabling physical deletion. See
[Bounded append-only retention maintenance](docs/operations/runbooks/retention-maintenance.md).

## 0.8.0 Owned Runtime Schema IR

Update both `graphql-orm` and `graphql-orm-macros` to 0.8.0 at the same reviewed
Git revision. This is a **breaking** pre-1.0 release, not an additive one, in
two respects:

**1. Public metadata struct fields.** `ColumnDef` and `FieldMetadata` gained
`api_name: &'static str`, `is_sortable: bool`, and `is_date_time: bool`. Code
built through the derives or the `ColumnDef` const builders needs no changes.
Code constructing either struct as a literal must add the new fields
(`api_name` defaults to the column name through `ColumnDef::new`; both flags
default to `false`), or switch to the builders: `.api_name(...)`,
`.sortable()`, `.date_time()`.

**2. Nullable-byte logical identity.** `Option<Vec<u8>>` fields previously
reported logical type `Json` while storing BYTEA/BLOB; they now correctly
report `Bytes`. Column DDL, stored data, row decoding, and generated GraphQL
are unchanged. For entities **with** nullable byte columns:

- `stable_schema_hash` and schema-module fingerprints that include such an
  entity change. Bump the semantic version of any `OrmSchemaModule` whose
  fingerprint covers one, and regenerate recorded fingerprints.
- Backups taken before 0.8.0 that contain such an entity will fail 0.8.0
  hash-compatibility verification. Take fresh backups after upgrading. Keep
  the old archives: they remain readable by pre-0.8.0 binaries, and their
  bytes are not corrupted — only the recorded schema identity differs. Do not
  overwrite or prune them until a post-upgrade backup has been verified.
- Logical backups written by 0.8.0 record byte columns as `Bytes` (their
  values were already binary).

Entities without nullable byte columns keep their existing hashes,
fingerprints, and backup compatibility; no database or data migration is
required for anyone.

The new `runtime_schema` module is additive API surface. Runtime query
execution, migration planning from the IR, and dynamic GraphQL registration
are not part of this release.

## 0.7.1 Backend Dependency Isolation

Update `graphql-orm` to 0.7.1 at the reviewed full Git revision. The companion
`graphql-orm-macros` crate remains 0.7.0. Existing feature declarations do not
change:

```toml
graphql-orm = { git = "https://github.com/Dastari/graphql-orm.git", rev = "<reviewed-full-40-character-commit-sha>", version = "0.7.1", default-features = false, features = ["sqlite"] }
```

Cargo now resolves only the selected backend driver. There is no Rust API,
generated-code, GraphQL SDL, schema, configuration, or database migration.
Remove any downstream workaround that patched SQLx features, refresh the lock
file, and confirm the selected graph with the commands in
[Testing and verification](docs/development/testing.md).

## 0.7.0 Schema Modules, Fenced Leases, and Bidirectional Keysets

Update both `graphql-orm` and `graphql-orm-macros` to 0.7.0 at the same reviewed
Git revision. If `auth-agql` is enabled or the host directly uses `agql-auth`,
align it to version 0.10.0 at revision
`c92dcb441237bbe308499b26525945f60ffa394a` so Cargo resolves one public type
universe.

Existing entities, generated GraphQL SDL, mutations, offset connections, and
stored cursors remain valid. No automatic database or data migration is
required.

The ORM bridge API and mapped principal/session-assurance data are unchanged.
Hosts that directly use `agql-auth` OIDC state and opt into 0.10 bound
reauthentication must follow its 0.10 migration guide: persisted
`OAuthLoginState` records gain an optional authorization-policy value, and a
decomposed relational store needs a nullable column before enabling the new
writer. Hosts that only consume the ORM principal bridge need no data
migration.

Dependency crates that own private tables may implement `OrmSchemaModule` and
compose a `SchemaModuleCatalog`. Applying the resulting schema target remains a
host-controlled migration operation and must use a fresh host migration/module
version whenever an owned entity, index, constraint, or persistent semantic
changes. Backup and restore code should persist `SchemaModulesSnapshot` and run
the declared restore phases through the owning dependency.

`FencedLeaseState` is a backend-neutral transition contract, not a replacement
for an atomic database predicate. Claims, heartbeats, child writes, and release
must compare resource, owner, attempt, fencing token, unexpired deadline, and
CAS row version in the same persistence operation.

Entities with configured keyset ordering gain the additive repository method
`keyset_connection_page`. Use `first` with optional `after` for forward reads,
or `last` with optional `before` for backward/tail reads. Limits remain bounded
by the database pagination configuration. Existing generated GraphQL keyset and
offset fields are unchanged.

## 0.6.3 Federation Operation Roots

Update the runtime to 0.6.3 and the companion macros crate to 0.6.1 at the same reviewed Git
revision. No Rust call-site or database migration is required: `QueryRoot`, `MutationRoot`, and
`SubscriptionRoot` remain the generated Rust names.

The generated GraphQL object names change to `Query`, `Mutation`, and `Subscription`. This makes
federation SDL valid when the exporter relies on GraphQL's conventional implicit operation roots.
If schema tooling explicitly matched the old GraphQL type names, update those matches. Empty
mutation and subscription roots remain absent rather than becoming fieldless objects.

Regenerate provider SDL, parse or validate it, and run the federation composition check described
in [Federation operation roots](docs/reference/graphql-orm/federation.md) before promotion.

## 0.6.2 agql-auth Bridge Alignment

Update `graphql-orm` to the reviewed `v0.6.2` commit and align any direct `agql-auth` dependency to
version 0.8.1 at exact revision `f1fb5fe8c42d29806821d5f1a9032b007dee63e4`. This ensures Cargo
resolves one `agql-auth` package and one set of public types. No bridge API, authorization behavior,
database migration, or generated-code change is required. The companion macros crate remains
0.6.0.

## 0.6.0 Auth Assurance and Typed Composite Mutations

Pin both crates to the reviewed `v0.6.0` commit. This release keeps existing single-key and 0.5
projection APIs, but adding assurance/organization/correlation fields to the public `AuthSubject`
and `DbAuthContext` structs is a source change for direct struct literals. Prefer
`AuthSubject::builder` and `DbAuthContext { ..Default::default() }`.

The optional `auth-agql` bridge now requires Git-only `agql-auth` 0.8.0 revision
`be4e0a213ce9c9b9fbe9fe985602743a584e019b`. It retains session assurance and safe policy/audit
metadata. Remove any direct 0.7 pin so Cargo resolves exactly one `agql-auth` version.

Natural composite-key writes are opt-in:

```rust
#[graphql_entity(
    repository_mutations = true,
    upsert = "tenant_id,natural_id",
    unique_composite = "tenant_id,natural_id"
)]
```

Mark every key field `#[primary_key]` and host-assigned with
`#[graphql_orm(auto_generated = false)]`. Use the generated `EntityKey`, `CreateEntityInput`, and
`UpdateEntityInput` with `find_by_key`, `insert`, `insert_if_absent`, `upsert`, `update_by_key`,
`delete_by_key`, `update_if`, and bounded typed filter mutations. These APIs add no GraphQL mutation
fields. See [Typed Composite-Key and Bounded Mutations](docs/reference/graphql-orm/composite-mutations.md).

`MutationLimit::new` is required by bounded operations; an overflow returns `LimitExceeded` without
changing rows. Legacy `update_where`/`delete_where` remain available for source compatibility and
should be migrated when the caller needs a reviewable hard ceiling.

## 0.5.0 Typed Read Projections

This additive release is source-compatible with 0.4.3. Pin both crates to the reviewed `v0.5.0`
commit. Projection declarations change generated Rust APIs only and require no database migration.

Add `#[graphql_orm(projection(name = "...", fields = [id, field_name], private = true))]` to a
`GraphQLEntity`, then replace least-privilege full-entity reads with the generated projection's
repository or transaction methods. Mark secrets `#[graphql_orm(private, sensitive)]`; existing
`#[backup(redact)]` also drives projection `Debug` redaction.

If the database registers an application `RowPolicy`, projection reads now return a fail-closed
error rather than fetching a full entity to evaluate it. Move projection-compatible tenant or
soft-delete enforcement to generated typed filters or PostgreSQL RLS before migrating that caller.
No GraphQL query or DTO is added. See [Typed Read Projections](docs/reference/graphql-orm/read-projections.md).

## 0.4.3 Structural Introspection Hardening

This compatible patch needs no application API change. Pin both crates to the reviewed `v0.4.3`
commit and run managed validation with a new migration version.

Conditional indexes created by graphql-orm remain restart-idempotent. A same-name live index is now
accepted only when the entire stored predicate parses as the supported `field IN (closed set)` form
or PostgreSQL's equivalent `field = ANY (ARRAY[...])` representation. Extra boolean expressions,
comments that SQLite persists, functions, and unsupported casts are drift. PostgreSQL discards SQL
comments when storing index expressions, so comment-only spelling has no persistent structural
meaning on that backend.

Append-only validation now checks complete SQLite trigger definitions and PostgreSQL trigger and
function catalog contracts, including unconditional enforcement and privilege/search-path posture.
If an older deployment contains a recognizable managed name with hand-edited SQL, planning will
produce repair work. Reusing an already recorded migration version then fails closed; review and
apply that work under a fresh version with the schema-owner migration role.

## 0.4.2 Legacy Migration-History Adoption

This compatible patch needs no application API change. Move both crates to the reviewed `v0.4.2`
commit before adopting a database created by an older migration helper.

At managed-schema preparation, a history table containing exactly `version` as a non-null textual
sole primary key and a non-null textual/timestamp `applied_at` is upgraded in one transaction.
Every existing version and timestamp is preserved. Missing descriptions are set to
`Legacy migration <version>`, and missing current metadata columns are added as nullable text. No
historical migration is re-executed. Repeated preparation is idempotent.

SQLite rebuilds the recognized legacy table to install the complete current schema while preserving
rows verbatim. PostgreSQL requires `applied_at TIMESTAMPTZ NOT NULL`; arbitrary legacy text is not
converted because doing so could change timestamp meaning. PostgreSQL restores the
`CURRENT_TIMESTAMP` default for future rows without changing existing values. Unknown columns,
incorrect types or nullability, an empty version, or any other primary-key identity are rejected.
Recorded-version reuse and remaining-plan drift checks still run after adoption and still fail
closed.

Back up the database before first preparation. If a legacy table is rejected, inspect and migrate it
explicitly rather than renaming columns until it happens to pass validation.

## 0.4.1 Binary Keys and Conditional Indexes

This is a compatible Git-pin update. Move both crates to the reviewed `v0.4.1` commit.

- Binary `Vec<u8>` keys require no host encoding. Mark host-assigned keys
  `#[graphql_orm(auto_generated = false)]`; use `private`, `skip_input`, or `#[graphql(skip)]` when
  they must not appear in public GraphQL inputs. Add `min_length` and `max_length` before migration
  when fixed digest width is an invariant.
- Existing repository upsert entities with hidden conflict targets now compile. Their repository and
  transaction helpers remain available, while the unsafe GraphQL upsert field is absent.
- Before adding a unique conditional index, validate that rows inside the selected predicate set
  contain no duplicate indexed keys. Apply the generated create-index plan under a new migration
  version.
- Adding `gt_field`, `gte_field`, `lte_field`, or `lt_field` creates managed checks. SQL check
  predicates evaluate to UNKNOWN when either nullable operand is NULL, so NULL rows pass unless a
  separate non-null constraint applies.

## 0.4.0 Portable Persistence

This is an additive migration for existing entities. Upgrade both crates together to `0.4.0`.

1. Replace host-owned pool transactions with `Database::transaction`; use `StateMachine` for
   security-sensitive read/decide/write flows and retry the whole callback when classified
   retryable.
2. Add `#[graphql_orm(version, default = "0")]` to an `i64` field, apply the planned column
   migration, then move guarded updates to `compare_and_swap`.
3. Add `append_only = true` only after removing update/delete/upsert callers. Review and apply the
   trigger plan with the schema-owner migration role; remove UPDATE/DELETE grants from ordinary
   PostgreSQL roles as defense in depth.
4. Add portable constraint attributes, validate existing data, and apply the planned SQLite table
   rebuild or PostgreSQL named checks. New checks may reject historical invalid rows during rebuild.
5. Add a deterministic `keyset = "..., id asc"` order and migrate clients to the generated keyset
   field. Discard legacy numeric cursors; they intentionally fail strict keyset decoding.

Managed startup should validate after every step. Missing append-only triggers or named checks are
schema drift and must not be ignored or repaired with a reused migration version.

## 0.3.0 Security Hardening

### SemVer Recommendation

Release as **0.3.0** (minor with documented breaking security defaults for pagination
and public error messages). A future major can flip `AuthorizationMode` default to
`DeclaredPoliciesRequired`.

### Authorization Mode

```rust
// Before (implicit fail-open when no policy provider)
let database = Database::new(pool);

// After (recommended production setting)
let database = Database::new(pool)
    .with_authorization_mode(AuthorizationMode::DeclaredPoliciesRequired);
database.set_entity_policy(MyEntityPolicy);
```

| Mode | Current default | Secure recommended | Future default |
| --- | --- | --- | --- |
| `LegacyPermissive` | yes | no | removed as default |
| `DeclaredPoliciesRequired` | no | yes | planned default |
| `ExplicitPolicyForAllExposedOperations` | no | for high-assurance APIs | optional |

### AuthSubject Expansion

```rust
// Before
AuthSubject::from_parts(id, roles, scopes, tenant_id)

// After (compatible) — same helper still works
// Prefer builder for new fields:
AuthSubject::builder(id)
    .user_id(user_id)
    .roles(roles)
    .scopes(scopes)
    .tenant_id(tenant)
    .token_id(jti)
    .session_id(session)
    .actor_id(actor)
    .build()
```

`Debug` no longer prints claim JSON bodies.

### Public Errors

```rust
// Before
Err(async_graphql::Error::new(error.to_string()))

// After
Err(OrmPublicError::from_sqlx(&error).into_graphql_error())
```

Missing auth messages changed from `"missing auth"` to `"unauthenticated"` with
`extensions.code = "UNAUTHENTICATED"`.

### Pagination Defaults

```rust
// Restore 0.2.x limits
Database::new(pool).with_pagination_config(PaginationConfig::legacy())
```

Default limit: `1000` → `50`. Max limit: `1000` → `100`.

### agql-auth Bridge

```toml
graphql-orm = { git = "https://github.com/Dastari/graphql-orm.git", rev = "<reviewed-full-40-character-commit-sha>", version = "0.6.0", features = ["sqlite", "auth-agql"] }
```

The optional feature depends on upstream `agql-auth` 0.8.0 via git revision
`be4e0a213ce9c9b9fbe9fe985602743a584e019b` (tag `v0.8.0`). It does not use a
local path, sibling checkout, or Cargo `[patch]`.

```rust
use graphql_orm::graphql::auth_agql::auth_bundle_from_principal;
let (subject, db_auth) = auth_bundle_from_principal(&principal);
```

### Structural Tenant Helpers

```rust
let resolution = resolve_structural_auth(
    StructuralAuthMetadata::new(Some("tenant_id"), None, StructuralAuthorization::Required),
    &StructuralAuthValues::from_subject(&subject),
);
```

Macro-generated wiring of structural predicates on every operation path remains a
follow-up; helpers are available for host and incremental macro integration.

### Trusted SQL Fragments

Prefer `FilterExpression::trusted_fragment(clause, values)` for host-authored
predicates. `FilterExpression::Raw` remains for generated compatibility and is
documented as a trusted surface.

### SQLite Default Expression Idempotency

No application migration is required. After upgrading, reopening a file-backed
SQLite database and replanning the same managed schema should produce an empty
plan even when live `PRAGMA table_info` returns `unixepoch()` while generated
metadata previously declared `(unixepoch())`.

`ApplyOptions::additive_only` behavior is unchanged for real non-additive steps
such as altering a default from `unixepoch()` to `date('now')`.

### Empty Migration History Idempotency

`SchemaManager::apply_migration` is idempotent **only** when:

1. the version is already present in `__graphql_orm_migrations`; and
2. the plan has no remaining steps or statements.

Restart code that re-plans and re-applies the same version when the schema is
already current receives
`AppliedMigrationReport { already_applied: true, statements_applied: 0, .. }`.

If the version is recorded but the plan still has work, apply fails with an
explicit protocol error. That is intentional: it surfaces schema drift or
unsafe reuse of a migration version rather than silently treating the plan as
done.

For `apply_schema_target`, “remaining work” includes nested migration
steps/statements, RLS statements, and the combined executable `plan.statements`.
An empty nested table migration with remaining RLS work is **not** a no-op.

Callers that pattern-match `AppliedMigrationReport` must accept the new
`already_applied` field.

## 0.2.21 Auth Bridge

### Structural Changes

`AuthExt::auth_user()` is deprecated but still available. Migrate call sites based on what they need:

```rust
// Before
let user_id = ctx.auth_user()?;

// After: id only
let user_id = ctx.auth_user_id()?;

// After: id, roles, scopes, tenant id
let subject = ctx.auth_subject()?;
```

Applications can keep injecting the legacy `String` user id while migrating. `graphql-orm` upgrades it
to `AuthSubject { id, roles: [], scopes: [], tenant_id: None, ... }`. New code should inject
`AuthSubject` directly.

If a downstream crate implemented `AuthExt` itself, add implementations for `auth_user_id`,
`auth_subject`, and `auth_subject_opt`. Most applications only use the built-in implementation for
`async_graphql::Context<'_>` and do not need to change anything beyond call-site names.

```rust
let request = request.data(AuthSubject {
    id: user.id.to_string(),
    user_id: None,
    roles: user.roles.clone(),
    scopes: user.scopes.clone(),
    tenant_id: user.tenant_id.clone(),
    claims: None,
    token_id: None,
    session_id: None,
    actor_id: None,
});
```

`DbAuthContext::from_subject(&subject)` can mirror the same principal into PostgreSQL RLS settings:

```rust
let request = request
    .data(subject.clone())
    .data(DbAuthContext::from_subject(&subject));
```

### Generated Resolver Auth Modes

Generated resolvers keep the previous fail-closed default: if no `auth` setting is present, they
require an auth subject before database access. This preserves the old generated `ctx.auth_user()?`
gate.

Use `auth = "none"` for public generated resolvers:

```rust
#[graphql_entity(table = "pages", plural = "Pages", auth = "none")]
pub struct Page {
    // fields...
}
```

Use `auth = "optional"` when a schema should read a subject if present but leave allow/deny decisions
to `EntityPolicy`, `RowPolicy`, or `FieldPolicy`:

```rust
schema_roots! {
    auth: "optional",
    query_custom_ops: [],
    entities: [Record],
}
```

Use `auth = "required"` explicitly for new private schemas or entities:

```rust
schema_roots! {
    auth: "required",
    query_custom_ops: [],
    entities: [Ticket, Session],
}
```

Entity-level `auth` overrides the schema-root mode.

### ScopeEntityPolicy

`ScopeEntityPolicy` is exact-match only:

```rust
let mut database = Database::new(pool);
database.set_entity_policy(ScopeEntityPolicy::new(
    &["tickets.read"],
    &["tickets.write"],
));
```

`require_auth: true` returns an unauthenticated GraphQL error when no subject exists. A subject that
lacks the required exact scope returns `Ok(false)` from the policy and is denied by the generated
access path.

### Behavioral Notes

- No JWT, OIDC, cookie, wildcard, or application-specific scope logic was added to `graphql-orm`.
- PostgreSQL RLS helper functions still use exact scope matching.
- The current `auth-agql` feature targets `agql-auth` 0.16.0 at revision
  `3bc38cd94794f1e868a9cc3a5551047b95a32105`; earlier release sections above
  retain their historical pins.

## graphql-orm 0.144.0

Test infrastructure only: no API or data migration required. Owned PostgreSQL tests pull digest-pinned images.

## graphql-orm-macros 0.144.0

Test infrastructure only: no API or data migration required. Owned PostgreSQL tests pull digest-pinned images.
