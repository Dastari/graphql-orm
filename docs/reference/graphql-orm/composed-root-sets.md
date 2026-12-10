---
title: Composed multi-backend root sets
kind: reference
status: active
owner: graphql-orm-maintainers
last_reviewed: 2026-12-07
review_by: 2027-06-07
supersedes: []
---

# Composed multi-backend root sets

`compose_schema_roots!` declares a single GraphQL schema composed from two or
more independently owned backend/policy root sets—for example, an externally
managed read-only SQL Server root set paired with a service-owned SQLite
projection cache that exposes generated reads, same-backend relations, and
allowlisted `Changed` subscriptions while keeping public mutations empty.

Single-backend services continue to use `schema_roots!` unchanged;
`compose_schema_roots!` is purely additive.

## Grammar

Every per-set policy key is mandatory so composition fails closed rather than
inheriting implicit defaults across ownership boundaries:

```rust,ignore
pub mod schema {
    use super::*;

    graphql_orm::compose_schema_roots! {
        // Schema-wide options (same meaning as `schema_roots!`)
        auth: "required",          // optional: "required" | "optional" | "none"
        require_policies: true,    // optional: applies to every entity in every set
        max_page_limit: 200,       // optional: single schema-wide maximum (default 100)
        client_metadata: true,     // optional
        federation: true,          // optional
        semantic_types: [],        // optional (schema-wide, backend-free)
        root_sets: {
            erp: {
                backend: "mssql",
                schema_policy: "external_read_only",
                generated_mutations: "none",
                generated_subscriptions: "none",
                entities: [Customer, Order],
            },
            projection: {
                backend: "sqlite",
                schema_policy: "managed",
                generated_mutations: "none",
                generated_subscriptions: "allowlist",
                generated_subscription_allowlist: [ProjectionFreshness],
                entities: [OptionGroup, OptionValue, ProjectionFreshness],
            },
        },
    }
}
```

Per-set blocks also accept the same custom root options as `schema_roots!`:
`query_custom_ops`, `extra_query_types`, `described_query_types`,
`extra_mutation_types`, `described_mutation_types`, `extra_subscription_types`,
`described_subscription_types`, `semantic_custom_operations`,
`generated_mutation_allowlist`, `generated_mutation_denylist`,
`generated_subscription_allowlist`, and `generated_subscription_denylist`.

## Generated items

### Top-level items

- `QueryRoot`, `MutationRoot`, `SubscriptionRoot`, and `AppSchema`: chunked
  entity-level merged roots across the union of exposed entity operations and
  custom roots. When no set exposes generated or custom mutations,
  `MutationRoot` is `async_graphql::EmptyMutation` and SDL omits `type Mutation`.
- `GRAPHQL_ORM_MAX_PAGE_LIMIT`: single schema-wide maximum page limit.
- `GRAPHQL_ORM_ROOT_SETS: &[GraphqlRootSetDescriptor]`: descriptive metadata for
  each root set (label, backend name, `SchemaPolicy`, and per-entity exposure).
  Descriptors never enter any catalogue or fingerprint.
- `RootSetDatabases`: generated struct with one required field
  `pub <label>: Database<<label>::Backend>` per root set. Omitting a handle or
  supplying the wrong backend type is a compile error.
- `try_schema_builder(databases)`, `try_schema_builder_with_limits(databases, limits)`,
  `schema_builder(databases)`, and `schema_builder_with_limits(databases, limits)`:
  validate and assemble the composed schema, registering each `Database<B>` and
  each entity's `RelationLoader<E, B>` and `FederationKeyLoader<E, B>` against
  its own set's backend handle. The `try_*` builders return
  `Result<_, RootSetCompositionError>` without panicking on build-time
  validation errors.
- `graphql_orm_operation_catalog()`, `graphql_orm_semantic_catalog()`,
  `graphql_orm_resolver_catalog()`,
  `graphql_orm_resolver_catalog_with_registrations(..)`,
  `graphql_orm_client_metadata()` (when `client_metadata: true`), and
  `graphql_orm_interpretation_fingerprint(salt)`.

Single-dialect / single-owner helpers (`GRAPHQL_ORM_SCHEMA_POLICY`,
`graphql_orm_entity_metadata`, `graphql_orm_schema_snapshot`,
`graphql_orm_schema_target`, and `graphql_orm_backup_entities`) are deliberately
**not** emitted at the top level so a host cannot accidentally run migrations or
backup/restore across mixed ownership boundaries.

### Per-set submodules (`pub mod <label>`)

Each root set emits a child module named after its `snake_case` label:

- `pub type Backend = ...`: resolved backend marker (`SqliteBackend`,
  `PostgresBackend`, or `MssqlBackend`).
- `pub struct RootSet`: implements `GraphqlRootSet` with `Backend`, `LABEL`,
  `SCHEMA_POLICY`, and `DESCRIPTOR`.
- `graphql_orm_entity_metadata()` and `graphql_orm_schema_snapshot(version)`:
  available for validation and drift detection on every set.
- `graphql_orm_schema_target()` and `graphql_orm_backup_entities()`: emitted
  **only** for owned non-MSSQL root sets (`managed`, `plan_only`, and
  `validate_only`). Externally owned sets (`external_read_only` and
  `external_writable`) and all SQL Server sets omit both functions at compile
  time.

## Ownership, backend, and security invariants

### Compile-time guards

`compose_schema_roots!` rejects all of the following at compile time:

- fewer than two root sets (directing single-set schemas to `schema_roots!`),
  duplicate labels, non-`snake_case` labels, or reserved generated item names;
- two root sets sharing the same backend (generated resolvers locate
  `Database<B>` by backend `TypeId`, so same-backend multi-source composition
  is rejected to prevent source substitution);
- missing `backend`, `schema_policy`, `generated_mutations`,
  `generated_subscriptions`, or an empty `entities` list;
- a read-only root set (`external_read_only`, or MSSQL without
  `external_writable`) setting `generated_mutations` or
  `generated_subscriptions` to anything other than `"none"`, or declaring
  mutation/subscription custom root types (observed external `Changed` for
  read-only sets is tracked separately in #208);
- an entity or custom root listed in more than one set (or repeated in one set);
- an entity whose derived `backend` or `schema_policy` disagrees with its root
  set (entities without an explicit `schema_policy` are admitted only into a
  non-MSSQL `managed` set; MSSQL sets require every entity to declare
  `schema_policy` explicitly);
- allowlist/denylist entries absent from that set's `entities`, or allowlisted
  subscriptions on an entity declaring `subscriptions = false`;
- cross-set relations (both via `RelationTarget<B>` backend bounds and via
  compile-time relation-target set-membership checks);
- generated or handwritten `Query`, `Mutation`, or `Subscription` root field
  name collisions across the union of all root sets;
- an empty `Query` root or missing entity policy decisions when
  `require_policies: true`.

### Build-time guards (`RootSetCompositionError`)

Before returning a `SchemaBuilder`, `try_schema_builder` and
`try_schema_builder_with_limits` verify:

- operation and semantic catalogue composition (`OperationCatalog`,
  `SemanticCatalog`);
- uniqueness of public GraphQL type names across all entities and custom
  semantic types (`DuplicateGraphqlTypeName`, protecting `NodeId` tags and
  Federation `_entities` dispatch);
- every relation targets an entity within the same root set
  (`CrossRootSetRelation`);
- every handwritten custom root declares all fields it exposes
  (`UndeclaredHandwrittenRootFields`);
- distinct backend `TypeId`s across all registered handles (`DuplicateBackend`);
- each database handle's runtime `SchemaPolicy` matches its root set's declared
  policy via `admit_root_set_database` (`DatabasePolicyMismatch`);
- each database handle's configured maximum page limit matches
  `GRAPHQL_ORM_MAX_PAGE_LIMIT` (`PageMaximumMismatch`);
- each database handle's row policy admits its exposed Keyset roots
  (`KeysetReadPolicy`);
- all database handles agree on `exposes_uncoded_callback_messages()`
  (`UncodedCallbackPolicyMismatch`).

## Catalogues, fingerprints, and router export

All generated catalogues are composed directly from the union of per-set raw
sources using each set's own exposure flags—no catalogue-of-catalogues or manual
reconstruction is needed:

- Operation, authorization, router-export, semantic, resolver, and client
  metadata fingerprints are deterministic and **independent of root-set
  declaration order and root-set labels**.
- `graphql_orm_interpretation_fingerprint(salt)` calls
  `interpretation_fingerprint_for_root_sets`, tagging each entity record with
  its backend dialect and sorting canonically while excluding root-set labels.
  Its algorithm (`graphql-orm-composed-interpretation-sha256-v1`) intentionally
  differs from single-set `schema_roots!` (`interpretation_fingerprint`): moving
  an entity between a single-set schema and a composed schema changes the cursor
  interpretation boundary.
- Router `SubgraphDescriptorBuilder` consumes the finished composed SDL and the
  composed catalogues through the same host path used by `schema_roots!`.

## Examples

- Single-file runnable example:
  `crates/graphql-orm/examples/composed_root_sets.rs`
  (`cargo run -p graphql-orm --no-default-features --features sqlite,mssql --example composed_root_sets`).
- External-consumer workspace crate:
  `crates/graphql-orm/tests/fixtures/backend-coexistence/composed-service/` for a
  complete SQL Server (`external_read_only`) + SQLite (`managed` with
  allowlisted `Changed` and `generated_mutations: "none"`) workspace member.
- Live container-backed acceptance suite:
  `crates/graphql-orm/tests/composed_root_sets_mssql_sqlite.rs`.
