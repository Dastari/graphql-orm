---
title: "Federation entities, keys, and operation roots"
kind: reference
status: active
owner: graphql-orm-maintainers
last_reviewed: 2026-12-12
review_by: 2027-03-01
supersedes: []
---

# Federation entities, keys, and operation roots

This is the canonical reference for taking a `graphql-orm` schema into an
Apollo Federation v2 supergraph. It covers declaring resolvable entity keys,
referencing entities owned by another subgraph, what the generated entity
resolver does and does not authorize, and the operation-root conventions the
exporter relies on.

## Declaring a resolvable entity key

`#[graphql_entity(federation_key)]` opts an entity into being a resolvable
Federation entity. The bare form keys on the entity's primary key, in
declaration order:

```rust
#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
#[graphql_entity(table = "zones", plural = "Zones", federation_key)]
pub struct Zone {
    #[primary_key]
    pub id: String,

    #[filterable(type = "string")]
    #[sortable]
    pub name: String,
}
```

```graphql
type Zone @key(fields: "id") { id: String! name: String! }
```

`fields = [...]` selects an explicit key by **exported GraphQL field name**,
and the attribute repeats for several keys:

```rust
#[graphql_entity(
    table = "assets",
    plural = "Assets",
    federation_key,                       // @key(fields: "id")
    federation_key(fields = ["serial"]),  // @key(fields: "serial")
)]
```

A composite key lists several fields and exports them space-separated:

```rust
#[graphql_entity(
    table = "asset_placements",
    plural = "AssetPlacements",
    federation_key,   // @key(fields: "zoneId slot") for a composite primary key
)]
```

### Accepted key fields

Every field named by a key is validated when the macro runs:

| Requirement | Why |
| --- | --- |
| The GraphQL field exists on the entity | the `@key` string is a contract other subgraphs join on |
| The field is exported and readable | a key naming a private, `input_only`, or non-read field would name an absent field |
| The field carries no field-level read policy | a key value is disclosed to every subgraph that joins the entity, so it cannot also be policy-gated |
| The field is non-null | every row must have exactly one representation |
| The field is a persisted scalar column | relations and `skip_db` fields have no column to match |
| The column set is the primary key or a declared unique constraint | a `@key` must identify at most one row |

The last rule accepts a `#[unique]` field, a `unique_index(...)`, or a
`unique_composite = "..."` declaration. For an externally managed schema whose
unique index the ORM does not declare, state the assumption explicitly:

```rust
#[graphql_entity(
    backend = "mssql",
    table = "dbo.Zones",
    schema_policy = "external_read_only",
    plural = "Zones",
    federation_key(fields = ["externalRef"], assume_unique = true),
)]
```

`assume_unique = true` is rejected when the column set *is* already declared
unique, so it never silently hides a constraint the ORM does know about.

`federation_key` is rejected on `#[repository_entity(...)]` and on
`GraphQLSchemaEntity`, because neither produces a GraphQL object to resolve.
An entity that declares a key without `GraphQLOperations` in its derive list is
a compile error rather than a schema that silently exports no key.

## How a resolver becomes a `@key`

async-graphql 7 produces `@key(... resolvable: true)` from exactly one
construct: an `#[graphql(entity)]` method inside an `#[Object] impl`. The key
string is that method's **argument** names joined by spaces. `GraphQLOperations`
therefore generates one such resolver per declared key on `{Entity}Queries`,
and renames each argument to the entity's exported field name.

That rename is load-bearing. The ORM configures argument case
(`GRAPHQL_ORM_ARGUMENT_CASE`) independently of field case
(`GRAPHQL_ORM_FIELD_CASE`). Under `PascalCase` fields with `snake_case`
arguments the generated single read takes
`zone_id` while the entity exports `ZoneId`; a resolver that accepted the
default argument name would export `@key(fields: "zone_id slot")`, naming
fields that do not exist.

Entity resolvers are not schema fields. `MergedObject` forwards `find_entity`
to each member and `schema_roots!` composes `QueryRoot` from the per-entity
`{Entity}Queries` objects, so the resolver participates in `_entities` without
appearing anywhere a client can select it. Consequently the **operation
catalogue and the router-protocol descriptor are byte-identical with and
without a key** — declaring one changes no root field, argument, or
authorization requirement.

A consumer that needs to see entity lookups reads them from
`graphql_orm_resolver_catalog()` instead: it lists every entity with a
resolvable key, its `@key` field sets, and a reference to the single-read root
whose static requirement the resolver enforces. See
[relation and entity resolvers](resolver-operation-metadata.md#relation-and-entity-resolvers).

Note that the exported SDL reads `@key(fields: "id")`, not
`@key(fields: "id", resolvable: true)`: `resolvable` defaults to true, and
async-graphql only writes it when a stub sets it to false.

## Batching

`_entities` resolves every representation in one fetch concurrently. Each
generated resolver enqueues its representation on a per-entity `DataLoader`
that `schema_roots!` registers for every entity, so **N representations of one
entity type in one `_entities` fetch issue one statement**: a single select
with `column IN (...)` for a single-column key, or an OR-of-ANDs predicate for
a composite key. The rendering is dialect-neutral; it is executed and counted
on SQLite and on a disposable PostgreSQL, and compiled and SDL-verified on SQL
Server, whose execution lane is environment-gated like the rest of the SQL
Server suite.

Representations that match no row cost nothing extra; they are simply absent
from the one result set.

The loader is shared by every request on the schema. Keys are grouped by
declared key and database auth context, each group is one statement, and a
statement that fails gives its error only to the representations it carried.

Batching happens within the `DataLoader`'s dispatch window. A host that
installs an entity policy performing slow, variable-duration I/O before the
database read can push some representations outside that window and observe
more than one statement. This is the same window the generated relation
resolvers already use.

## Authorization

The generated entity resolver runs the generated single-row read chain
unchanged, on the same `GraphqlQuery` surface, with the same `DbAuthContext`
propagation:

1. `enforce_resolver_auth` for the entity's `auth` mode;
2. the entity's declared `single_read` scope enforcement;
3. `enforce_operation_assurance` for `GraphqlOperationKind::Query` with the
   entity's get-by-id root, such as `zone`, then any classification registered
   for `Query._entities`. The resolver runs below `_entities`, so the context
   field alone would miss the get-by-id root's classification;
4. `ensure_entity_access(..., EntityAccessKind::Read, EntityAccessSurface::GraphqlQuery)`;
5. the batched fetch, carrying the caller's `DbAuthContext`;
6. the request's `RowPolicy::read_visibility`, as for generated list reads:
   a SQL predicate re-reads the key under it, and `can_read_row` runs on the
   row when the decision is `CallbackOnly` or `Prefilter`.

Field-level policies then run in the entity's own field resolvers, exactly as
they do for a direct read.

### Null versus error

`_entities` runs `find_entity` for every representation under `try_join_all`,
so **any error fails the whole fetch**, not just the one representation.

| Outcome | Result |
| --- | --- |
| No row matches the representation | `null` for that representation |
| The row is outside the read-visibility predicate, or `can_read_row` denies it | `null` for that representation — indistinguishable from a miss |
| A key argument is missing or unparseable in the representation | `null` for that representation |
| `enforce_resolver_auth` denies (entity requires auth, caller anonymous) | error; the whole `_entities` fetch fails |
| Scope enforcement denies | error; the whole `_entities` fetch fails |
| Assurance denies | error; the whole `_entities` fetch fails |
| `ensure_entity_access` denies | error; the whole `_entities` fetch fails |
| A field-level read policy denies a selected field | error from that field resolver |
| The database read fails | error; the whole `_entities` fetch fails |

The null cases are deliberate: a row the caller may not see must be
indistinguishable from a row that does not exist, or the key itself becomes an
existence oracle.

### What a denial looks like through the router

When the owning subgraph refuses an entity fetch, the router produces one error
and a `null` for the reference. What the caller keeps from the rest of the
response is then decided by ordinary GraphQL null propagation — that is, by
**the referencing subgraph's choice of nullability**, not by the router.

Declare a reference field nullable. The end-to-end fixture pins both shapes:

```rust
// Preferred: a refused join costs only the join.
async fn zone(&self) -> Option<ZoneReference> { Some(ZoneReference { id: self.zone_id.clone() }) }
```

```json
{ "data": { "readings": { "edges": [
      { "node": { "label": "inlet", "zone": null } },
      { "node": { "label": "outlet", "zone": null } } ] } },
  "errors": [ { "message": "Unexpected error",
      "extensions": { "code": "DOWNSTREAM_SERVICE_ERROR", "service": "zones",
                      "affectedPath": "readings.edges.@.node.zone" } } ] }
```

A non-null reference (`zone: Zone!`) cannot hold that null, so it propagates to
the nearest nullable ancestor. Every ancestor of a generated connection field —
the connection, its `edges` list, its elements, and `node` — is non-null, so for
a reference hung off an ORM-generated list **the nearest nullable ancestor is
`data` itself** and the caller loses the referencing subgraph's own fields too:

```json
{ "data": null, "errors": [ { "message": "Unexpected error",
      "extensions": { "code": "DOWNSTREAM_SERVICE_ERROR", "service": "zones",
                      "affectedPath": "readings.edges.@.node.zone" } } ] }
```

This is the GraphQL specification's behaviour, not a router quirk, and it
applies to any resolver failure — a policy denial, an unreachable subgraph, or
a database error alike. A non-null reference asserts that the join can always
be resolved, which a cross-subgraph join crossing an authorization boundary
cannot guarantee.

Two further details hold in both shapes:

- the error carries `extensions.code = "DOWNSTREAM_SERVICE_ERROR"`,
  `extensions.service = "<owning subgraph>"`, and an `extensions.affectedPath`
  naming the reference field. It has no `path`, because the client never asked
  for the router's `_entities` fetch. Before router 0.38.0 the path began with
  `_entities`;
- the subgraph's own error **message is replaced** with a generic one. A client
  cannot read the owning subgraph's wording through the router, so operational
  detail must come from the subgraph's own logs.

### What the router authorizes on a joined field

<a id="the-router-does-not-authorize-a-joined-field"></a>

`graphql-orm-router` applies two checks before any downstream request. Its
protocol descriptor contract covers **root fields only**; Federation's
planner-owned `_entities` and `_service` are outside it. Since router 0.16.0
it also evaluates the composed `@authenticated` and `@requiresScopes`
directives on **every selected field**, including a field reached by following
a `@key` into another subgraph, fragments, aliases, interfaces and unions. A
selection those directives refuse refuses the whole operation; see the
[router configuration reference](../../../crates/graphql-orm-router/docs/configuration.md#nested-directive-authorization).

Neither check grants anything. A joined field is still authorized by the
subgraph that owns the entity, and most ORM policies (row policies, entity
policies, argument-templated scopes, custom guards) have no SDL directive the
router could evaluate. Any entity whose rows are not universally readable must
declare its own entity policy, row policy, scope requirement, or
`auth = "required"`; a router-level rule on the parent query grants nothing on
the far side of the join. The router decision is recorded in
[ADR-0015](../../decisions/ADR-0015-router-enforces-composed-authorization-directives.md).

## Referencing an entity owned by another subgraph

A subgraph that only *refers* to a foreign entity declares a plain
async-graphql stub through the re-exported `async_graphql`. There is no ORM
table behind it, so there is nothing for the ORM to generate or validate, and
no macro is provided:

```rust
use graphql_orm::prelude::*;

/// A reference to an entity owned by another subgraph.
#[derive(graphql_orm::async_graphql::SimpleObject, Clone, Debug)]
#[graphql(name = "Zone", unresolvable = "id")]
pub struct ZoneReference {
    pub id: String,
}
```

The Rust type name may differ from the GraphQL type name; `name = "Zone"` is
what makes composition treat it as the same entity. The stub's fields must be
exactly the key fields — it is a reference, not a partial copy.

Return the stub from a **nullable** field built out of a local column. The
option expresses that the *join* may fail, not that the column may be absent:

```rust
#[async_graphql::ComplexObject]
impl Reading {
    async fn zone(&self) -> Option<ZoneReference> {
        Some(ZoneReference {
            id: self.zone_id.clone(),
        })
    }
}
```

The planner resolves the rest of the type through the owning subgraph's
`_entities`. See
[what a denial looks like](#what-a-denial-looks-like-through-the-router) for
what a non-null reference costs the caller when that fetch fails.

### Stub-only subgraphs must enable federation

async-graphql enables federation as soon as **any resolvable key** exists. A
subgraph that owns no entity and only declares `unresolvable` stubs has no such
key, so it would serve no `_service` field and export no federation SDL. Opt in
on the schema root:

```rust
schema_roots! {
    backend: "sqlite",
    federation: true,
    query_custom_ops: [],
    entities: [Reading],
}
```

The flag is unnecessary — and harmless — once the subgraph owns a key.

## `PageInfo` is shareable

Every ORM subgraph exports an identical `PageInfo` object for its generated
connections. Federation v2 composition rejects a supergraph in which two
subgraphs define the same non-entity object field unless the type is
`@shareable`, so two ORM subgraphs could not previously compose together.
`PageInfo` now carries the directive:

```graphql
type PageInfo @shareable { ... }
```

This changes the exported SDL of **every** subgraph, whether or not it uses
Federation. A host that post-processes or snapshots the SDL text must expect
`type PageInfo @shareable` in place of `type PageInfo`.

## Introspection gains `_entities` and `_service`

Declaring any resolvable key enables federation on the schema, which adds
`_entities(representations: [_Any!]!): [_Entity]!` and `_service: _Service!` to
the introspected schema. The federation SDL export
(`SDLExportOptions::new().federation()`) continues to omit them, along with the
`_Entity` union and the `_Any` scalar, because the composer supplies its own.

A host with a fixed introspection snapshot, a schema fingerprint, or a
field-count assertion will see this change on the first entity it keys.

## Operation roots

`schema_roots!` keeps its public Rust API:

```rust
type ProviderSchema = async_graphql::Schema<QueryRoot, MutationRoot, SubscriptionRoot>;
```

The corresponding nonempty GraphQL object names are `Query`, `Mutation`, and
`Subscription`. Async-graphql's federation exporter omits an explicit
`schema { ... }` definition, so these conventional names provide the
standards-defined implicit operation mapping. Generated fields are therefore
direct fields of the query operation root rather than fields on an unreachable
`QueryRoot` child type.

Export federation SDL normally:

```rust
let sdl = schema.sdl_with_options(
    async_graphql::SDLExportOptions::new().federation(),
);
```

Async-graphql excludes subscriptions from federation SDL by default. When a
federation deployment intentionally exposes subscriptions, opt in while
building the schema:

```rust
let schema = schema_builder(database)
    .enable_subscription_in_federation()
    .finish();
```

`EmptyMutation` and `EmptySubscription` remain absent from the exported SDL.
They never create a dangling operation mapping or a fieldless placeholder
object.

## Global `NodeId`

`#[graphql_entity(node_id)]` gives an entity one identity across the whole
federated graph, plus a refetch by that identity through
`graphql-orm-router`'s `node(NodeId)` and `nodes(NodeIds)`:

```rust
#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
#[graphql_entity(table = "zones", plural = "Zones", federation_key, node_id)]
pub struct Zone {
    #[primary_key]
    pub id: String,
    pub name: String,
}
```

The entity gains a read-only `NodeId: ID!` field, which has no column and no
input, and a resolvable `@key(fields: "NodeId")` next to any `federation_key`.
Complex `SimpleObject` entities deriving `GraphQLRelations` also receive these
fields, including the `compose_complex_object` layout, which also serves an
entity with typed computed fields and no relations. A plain `#[ComplexObject]`
cannot carry the generated field, so `node_id` there is a compile error. The
`SimpleObject` scalar fields of these entities, the encoded key fields included,
need `graphql_policy_object` for their column read policies. Generated `Changed`
snapshots may select `NodeId`; admission and release check every encoded
primary-key field rather than treating the identity as authority.

The subgraph SDL never declares `interface Node` or `implements Node`. The
router discovers the implementing types from these keys and owns the
interface; with `graphql-composition` 0.12.2, a subgraph-local `interface Node`
fails composition.

### Encoding

A `NodeId` is base64url, without padding, of the UTF-8 bytes of the compact
JSON array `[typename, ...keyParts]`:

- `typename` is the entity's GraphQL type name;
- key parts are the primary-key values in primary-key order, each as its JSON
  wire value (string, number or boolean; a UUID is its hyphenated string);
- non-ASCII characters are not escaped, exactly as `JSON.stringify` and
  `serde_json` write them.

graphql-orm-client computes the same identities, so the encoding is a wire
contract. `graphql_orm::graphql::federation::encode_node_id` and
`decode_node_id` implement it; these vectors are pinned by the ORM's and the
router's tests:

| JSON | NodeId |
| --- | --- |
| `["FameDevice","9b2c0f2e-1d1a-4f6e-9c1e-0a1b2c3d4e5f"]` | `WyJGYW1lRGV2aWNlIiwiOWIyYzBmMmUtMWQxYS00ZjZlLTljMWUtMGExYjJjM2Q0ZTVmIl0` |
| `["FameEnrollmentTenantRecord","acme:sub.team_1"]` | `WyJGYW1lRW5yb2xsbWVudFRlbmFudFJlY29yZCIsImFjbWU6c3ViLnRlYW1fMSJd` |
| `["ManagedSlot","north","a"]` | `WyJNYW5hZ2VkU2xvdCIsIm5vcnRoIiwiYSJd` |
| `["Ticket",42]` | `WyJUaWNrZXQiLDQyXQ` |
| `["Note","ünïcødé ✓"]` | `WyJOb3RlIiwiw7xuw69jw7hkw6kg4pyTIl0` |
| `["Quote","say \"hi\"\\n"]` | `WyJRdW90ZSIsInNheSBcImhpXCJcXG4iXQ` |

Float primary keys are refused at compile time, because `serde_json` and
`JSON.stringify` spell some floats differently. Integer keys beyond ±2⁵³ encode
exactly on the server, but a JavaScript client cannot represent them
losslessly.

### Resolution

The `NodeId` entity resolver first decodes the identity and requires its
canonical encoding of this entity's typename and complete key. Anything else,
including padding, whitespace, escaped non-ASCII, a different number spelling,
a wrong part count or type, or another entity's typename, resolves to `null`
before any read. A decoded key then follows the primary-key resolver's chain
exactly: resolver auth, `single_read` scope templates, assurance, entity
access, one batched authorized fetch per `_entities` request, and a row-policy
check that yields `null`. A denied row is therefore indistinguishable from a
missing one.

## Composition acceptance

The repository tests parse the actual macro-generated federation SDL and
resolve explicit or conventional operation roots independently of
async-graphql. They assert that every declared root exists, that generated
provider fields are direct members of `Query`, and that each `@key` appears
exactly once with its exact field list.

An end-to-end fixture workspace serves two real ORM subgraphs over loopback —
one owning a keyed entity, one holding only an `unresolvable` stub — composes
them through `graphql-orm-router`, and proves that composition succeeds, that
the joined field resolves through an `_entities` fetch, that three
representations cost the owning subgraph one statement, that an unscoped caller
is refused by the owning subgraph while the router grants nothing, and that a
nullable reference degrades to `null` while a non-null one propagates to the
root.

The same fixture runs the global node lookup with both subgraphs on SQLite,
test-owned PostgreSQL, or test-owned SQL Server (`--features postgres` or
`mssql` on the fixture workspace). It proves that the router composes and
serves its Node subgraph in-process. It also proves that `node` and `nodes`
return each type, including a composite key and two types whose `Id`s
collide, from its owning subgraph. Three NodeIds of one type cost one
statement. Denied, missing, mismatched, unknown and malformed identities are
plain `null`, and the router enforces its `nodes` bound.

For a connected external graph, validate regenerated provider SDL without
publishing it, and review the resulting query root nodes before promotion. Do
not post-process the generated SDL to rename or reattach operation types.
