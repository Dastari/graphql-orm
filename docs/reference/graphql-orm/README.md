---
title: GraphQL ORM runtime reference index
kind: reference
status: active
owner: graphql-orm-maintainers
last_reviewed: 2026-11-17
review_by: 2027-02-01
supersedes: []
---

# `graphql-orm` runtime reference

Use the [workspace documentation index](../../README.md) to choose between
architecture, operations, development, and these mechanics. This directory
contains current backend, entity, schema, query, mutation, and runtime API
guidance for the core ORM package.

## Foundations

- [Backends and multi-backend workspaces](backends.md)
- [Composed multi-backend root sets](composed-root-sets.md) — `compose_schema_roots!`, typed per-set database handles, ownership guards, and unified catalogues
- [Macro and attribute reference](macros-and-attributes.md) — canonical derive syntax, feature flags, defaults, and constraints
- [Entities and relations](entities-and-relations.md)
- [Schema management](schema-management.md)
- [PostgreSQL](postgres.md)
- [Microsoft SQL Server](mssql.md)
- [Federation entities, keys, and operation roots](federation.md)
- [`agql-auth` bridge](agql-auth-bridge.md)
- [Strict authorization](strict-authorization.md)
- [Stable error codes](error-codes.md)

## Generated and repository operations

- [Durable cache generations and refresh coordination](cache-sync.md)
- [Runtime writes, hooks, subscriptions, and policies](runtime-and-writes.md)
- [Schema-bound transactional runtime mutations](runtime-mutations.md)
- [Composite mutations](composite-mutations.md)
- [Repository-only entities](repository-only-entities.md)
- [Read projections](read-projections.md)
- [Binary keys and indexes](binary-keys-and-indexes.md)
- [Canonical cross-backend sort keys](canonical-sort-keys.md) — `SortNormalizer`, `IpAddrSortNormalizer`, hidden binary shadow columns, and `rebuild_sort_keys` / `verify_sort_keys`
- [Resolver operation metadata](resolver-operation-metadata.md)
- [Client-facing schema metadata](client-metadata.md) — client metadata export, started signal, aggregate source entity and interpretation fingerprint
- [Pagination migration](pagination-migration.md)
- [Typed grouped aggregates](typed-aggregates.md)

## Choose a path

- Start a managed application with [SQLite](backends.md#features) or
  [PostgreSQL](postgres.md), then define entities and roots with the
  [macro reference](macros-and-attributes.md).
- Integrate an externally owned SQL Server schema through the
  [MSSQL guide](mssql.md); compatibility constructors stay physically
  read-only, while deliberate `ExternalWritable` DML never grants managed
  schema changes.
- Use [repository-only entities](repository-only-entities.md) when typed Rust
  data access is required without a GraphQL object or generated resolver.
- Add relations, generated CRUD, hooks, and subscriptions using
  [runtime writes and policies](runtime-and-writes.md), then review
  [strict authorization](strict-authorization.md) before exposing the schema.
- Choose between generated operations, hooks and custom resolvers with the
  [`graphql-orm-usage` skill](../../../skills/graphql-orm-usage/SKILL.md).

## Runtime schema APIs

- [Runtime schema IR](runtime-schema-ir.md)
- [Owned runtime migration targets](runtime-migrations.md)
- [Owned planning replay](owned-planning-replay.md)
- [Runtime records](runtime-records.md)
- [Runtime queries](runtime-queries.md)
- [Runtime relations](runtime-relations.md)
- [Cross-backend tenant module](cross-backend-tenant.md)
- [Backup runtime boundary](backup-runtime.md)

- [Runtime GraphQL reads and checked composition](runtime-graphql.md)
- [Runtime identities and authorized live subscriptions](runtime-subscriptions.md)
- [Full-text search on runtime collections](runtime-search.md)

- [Dedicated schema export builds](schema-export.md)
