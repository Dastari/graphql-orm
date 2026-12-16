---
title: "Typed Composite-Key and Bounded Mutations"
kind: reference
status: active
owner: graphql-orm-maintainers
last_reviewed: 2026-12-16
review_by: 2027-02-01
supersedes: []
---

# Typed Composite-Key and Bounded Mutations

`graphql-orm` 0.6 adds an opt-in repository-only write surface for entities whose identity is a
natural composite primary key. The API uses generated Rust values and filter inputs throughout;
applications do not supply SQL, column names, pools, executors, or backend transaction types.

## Declaration

```rust
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize)]
#[graphql_entity(
    table = "oauth_states",
    plural = "OauthStates",
    repository_mutations = true,
    default_sort = "provider_name ASC, state_hash ASC",
    upsert = "provider_name,state_hash",
    unique_composite = "provider_name,state_hash",
    write_policy = "oauth_states.write"
)]
struct OauthState {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    #[sortable]
    provider_name: String,

    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "bytes")]
    #[sortable]
    state_hash: Vec<u8>,

    #[filterable(type = "number")]
    consumed_at: Option<i64>,
}
```

The opt-in requires at least two explicitly declared, persisted, non-null, host-supplied primary
key fields. Key order is declaration order. Nullable, generated, skipped, relation, and read-only
key configurations fail during macro expansion. Existing composite read-only entities do not
change unless `repository_mutations = true` is added.

The macro generates `OauthStateKey`, `CreateOauthStateInput`, and `UpdateOauthStateInput`. With
`repository_mutations = true` alone, these types and their methods are repository-only and no
GraphQL create/update/delete/upsert field is added. To add GraphQL mutations, see
[GraphQL create, update and delete](#graphql-create-update-and-delete).

## Complete-key operations

```rust
let key = OauthStateKey {
    provider_name: "oidc".to_string(),
    state_hash: digest_bytes,
};

let row = OauthState::find_by_key(&database, &key).await?;
let updated = OauthState::update_by_key(&database, &key, update).await?;
let deleted = OauthState::delete_by_key(&database, &key).await?;
```

The same operations are available as `MutationContext::find_by_key`, `update_by_key`, and
`delete_by_key`. Complete-key updates/deletes validate that at most one row was affected and fail
closed otherwise. Identifiers are dialect-quoted and values are always bound parameters.

## Insert-if-absent and upsert

`insert_if_absent` uses the configured `upsert` conflict target, or the complete primary key when
no separate target is configured:

```rust
match OauthState::insert_if_absent(&database, input).await? {
    InsertIfAbsentOutcome::Inserted(row) => { /* this call inserted it */ }
    InsertIfAbsentOutcome::AlreadyPresent(row) => { /* target already existed */ }
}
```

The database performs `INSERT ... ON CONFLICT ... DO NOTHING`; there is no read-then-insert race.
An existing row must be visible and writable under row policy/RLS before it is returned. Generated
`upsert` and `MutationContext::upsert` use the same private Rust create input even when conflict
fields are absent from public GraphQL inputs.

Repository `upsert` starts a state-machine transaction automatically. A caller-owned transaction
must use `TransactionMode::StateMachine`; `MutationContext::upsert` fails closed in `Default` mode.
Complete-key update/delete decisions use a backend write lock and keep row-policy evaluation, input
transformation, hooks, and exact-key DML on the same pinned transaction. Every inserted, updated or
upserted row must also satisfy `can_write_row` as written, before the `After` hook; see
[row policy on generated writes](strict-authorization.md#row-policy-on-generated-writes).

Input transforms run before conflict evaluation. A before-create mutation hook can run on the
losing side of a concurrent insert race, but no after hook, change event, search update, or deferred
post-commit action is queued for `AlreadyPresent`.

## Atomic predicate update

`update_if` combines the complete key and a non-empty generated `WhereInput` in one `UPDATE`
statement. This supports one-time nullable-state transitions without host SQL:

```rust
let outcome = OauthState::update_if(
    &database,
    &key,
    OauthStateWhereInput {
        consumed_at: Some(IntFilter {
            is_null: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    },
    UpdateOauthStateInput {
        consumed_at: Some(Some(now)),
    },
).await?;

match outcome {
    PredicateUpdateOutcome::NotFound => {}
    PredicateUpdateOutcome::PredicateConflict => {}
    PredicateUpdateOutcome::Updated(row) => {}
}
```

Predicates requiring residual in-memory evaluation are rejected. Zero affected rows are classified
with a key lookup after the atomic statement; more than one affected row is an internal invariant
failure.

## Bounded bulk replacement

Single-key and opted-in composite-key entities generate bounded variants alongside the legacy
bulk helpers:

```rust
let maximum = MutationLimit::new(32)?;
let outcome = UserRole::delete_where_bounded(&database, filter, maximum).await?;
```

`BoundedMutationOutcome::LimitExceeded` performs no mutation. `Applied { affected }` reports the
exact number changed. Empty filters and zero limits are rejected. Inside a state-machine
transaction, bounded deletes followed by inserts provide atomic grant-set replacement.

The generated implementation performs a deterministic complete-primary-key
selection of exactly `MutationLimit + 1` rows. This narrow mutation sentinel is
not resolved through `PageInput` or public pagination configuration, so limits
of 100 and above remain exact. It does not add an uncapped repository or
GraphQL read API: ordinary page, connection, repository, and runtime-query
limits remain unchanged. A predicate requiring residual/in-memory evaluation
is rejected before selection, hooks, events, notifications, or writes. After
selection, the mutation must affect the same cardinality or the complete
transaction fails closed.

## GraphQL create, update and delete

Since 0.335.0, a composite-key entity can generate GraphQL mutations by naming them in
[`mutation_shapes`](macros-and-attributes.md#generated-mutation-shapes):

```rust
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize)]
#[graphql_entity(
    table = "batch_lines",
    plural = "BatchLines",
    default_sort = "batch_no ASC, line_no ASC",
    mutation_shapes = "create,update,delete"
)]
struct BatchLine {
    #[primary_key]
    #[sortable]
    batch_no: String,

    #[primary_key]
    #[sortable]
    line_no: i32,

    note: String,

    #[graphql_orm(version = "managed", default = "0")]
    version: i64,
}
```

```graphql
createBatchLine(input: CreateBatchLineInput!): BatchLineResult!
updateBatchLine(key: BatchLineKeyInput!, input: UpdateBatchLineInput!, expectedVersion: Int): BatchLineResult!
deleteBatchLine(key: BatchLineKeyInput!, expectedVersion: Int): BatchLineResult!
```

- **Opt-in only.** A composite entity without `mutation_shapes` keeps the read-only GraphQL
  surface and its exact SDL, whether or not it sets `repository_mutations = true`. Any subset of
  `create`, `update` and `delete` may be selected. `upsert`, `update_many` and `delete_many` are
  compile errors on a composite key.
- **Key rules.** The key needs the same fields as `repository_mutations = true`: at least two
  persisted, non-null, client-supplied primary-key fields, without `auto_generated = false`
  having to be stated. The opt-in also generates the repository writes described above.
  `Create<Entity>Input` carries every key field, `Update<Entity>Input` carries none, and update
  and delete take the complete key as `key: <Entity>KeyInput!`. `expectedVersion` is added when
  the entity has a managed version, as for single-key entities.
- **Pipeline.** Each mutation runs the generated write pipeline that single-key mutations use.
  Update and delete lock the row with that exact key and check the row policy on it. They then
  run `WriteInputTransform`, the field write policies and the `MutationHook` `Before` call, the
  exact-key `UPDATE` or `DELETE` (which must affect one row), the check of the written row
  (`can_write_row`), the `After` hook and the queued `Changed` event, all in one transaction. A
  row that is missing, filtered out or not visible to the caller is reported as not found. Hook
  events carry the complete key in the `composite_key_id` form.
- **Fail closed.** The mutations require a registered `EntityPolicy` provider. A database without
  one refuses them with `AUTHORIZATION_MISCONFIGURED`, as the composite repository writes do.
- **Backends.** SQLite and PostgreSQL support the mutations. On SQL Server, the entity must be
  `external_writable` on an explicitly writable pool. `external_read_only` entities refuse the
  opt-in.
- **Not supported.** `nested_create`, `dependent_deletes` and `update_many` stay unavailable for
  composite keys. A `transient_input` may apply to `create`, `update` and `delete`, but must not
  be named `key`.

## Authorization and transactions

All new writes run through entity and row authorization, `WriteInputTransform`, mutation hooks, search
maintenance, queued change events, and ORM commit handling. `DeclaredPoliciesRequired` remains
fail-closed. Opted-in composite repository mutations additionally require a registered
`EntityPolicy` provider even under the legacy authorization mode, so the new surface is never
default-allow. PostgreSQL `transaction_with_auth` installs the normal transaction-local RLS settings.
Callback error, cancellation, panic, constraint failure, and commit failure use the existing ORM
transaction rollback behavior; queued events/actions are released only after a successful commit.

SQLite and PostgreSQL are managed write backends. MSSQL supports this composite-key DML surface only
for an `external_writable` entity and explicitly writable Tiberius pool; SQL Server schema ownership
and migration application remain external.
