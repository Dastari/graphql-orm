---
title: "Entities And Relations"
kind: reference
status: active
owner: graphql-orm-maintainers
last_reviewed: 2026-12-19
review_by: 2027-02-01
supersedes: []
---

# Entities And Relations

Entities are Rust structs annotated with `GraphQLEntity`. The derive macro turns the struct into a
GraphQL object plus the runtime metadata needed for queries, filters, ordering, schema models, and
migrations.

## Basic Entity

```rust
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(table = "users", plural = "Users", default_sort = "name ASC")]
pub struct User {
    #[primary_key]
    pub id: String,

    #[filterable(type = "string")]
    #[sortable]
    pub name: String,

    #[filterable(type = "boolean")]
    pub active: bool,
}
```

## Entity Auth Mode

`#[graphql_entity(auth = "...")]` overrides the generated resolver auth mode for one entity:

```rust
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(table = "public_pages", plural = "PublicPages", auth = "none")]
pub struct PublicPage {
    #[primary_key]
    pub id: String,
}
```

Supported modes are `required`, `optional`, and `none`. Entity-level auth overrides the
`schema_roots! { auth: "..." }` default. See
[Auth Integration](../../architecture/authentication-and-authorization.md) for the request data and
policy contract.

## Persisted Column Names

Use `#[graphql_orm(db_column = "...")]` when a legacy column name differs from the Rust field name:

```rust
#[graphql(name = "CardNo")]
#[graphql_orm(db_column = "CardNo", write = false)]
#[filterable(type = "number")]
#[sortable]
pub card_no: i32,
```

`#[graphql(name = "...")]` controls the GraphQL field name. `db_column` controls SQL rendering.

## Primary Keys

Single primary-key entities keep the existing API:

- `PRIMARY_KEY`
- `find_by_id`
- `get`
- one GraphQL lookup argument

Composite primary keys are declared by marking more than one field:

```rust
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug)]
#[graphql_entity(table = "LegacyLabour", plural = "LegacyLabourEntries")]
pub struct LegacyLabourEntry {
    #[primary_key]
    #[graphql(name = "LegacyObjectType")]
    #[graphql_orm(db_column = "LegacyObjectType", write = false)]
    pub legacy_object_type: i32,

    #[primary_key]
    #[graphql(name = "RefNo")]
    #[graphql_orm(db_column = "RefNo", write = false)]
    pub ref_no: i32,

    #[primary_key]
    #[graphql(name = "LineNum")]
    #[graphql_orm(db_column = "LineNum", write = false)]
    pub line_num: i16,
}
```

Composite-key lookups use one argument per key field:

```graphql
query {
  legacyLabourEntry(legacyObjectType: 1, refNo: 12345, lineNum: 2) {
    legacyObjectType
    refNo
    lineNum
  }
}
```

Runtime metadata exposes all keys through `PRIMARY_KEYS` and `Entity::metadata().primary_keys`.
`PRIMARY_KEY` remains the first key for compatibility.

Composite-key writes are opt-in through `repository_mutations = true`; see
[Composite-key repository mutations](composite-mutations.md). SQLite and PostgreSQL support the
managed write contract. MSSQL supports the same applicable repository DML only for an explicitly
external-writable entity and pool.

## Full-Text Search

Mark text fields as searchable with `#[graphql_orm(searchable(...))]`. Add an entity-level
`search(...)` attribute when you need non-default language/tokenizer options:

```rust
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(table = "articles", plural = "Articles", backend = "postgres")]
#[graphql_orm(search(index = true, language = "english"))]
pub struct Article {
    #[primary_key]
    pub id: uuid::Uuid,

    #[graphql_orm(searchable(weight = "A"))]
    #[filterable(type = "string")]
    #[sortable]
    pub title: String,

    #[graphql_orm(searchable(weight = "B"))]
    pub body: Option<String>,
}
```

Searchable fields must be `String` or `Option<String>`. Private fields are rejected. Fields with a
read policy require an explicit search policy:

```rust
#[graphql_orm(read_policy = "article.body.read")]
#[graphql_orm(searchable(weight = "B", policy = "article.body.search"))]
pub body: Option<String>,
```

Every search source is authorized before any search SQL, on the generated `…Search` root and on
`Entity::search_db(&database, …)`, which every searchable entity provides and which also applies
entity access and row and field policies to each hit. A local field or JSON path needs its field read policy and, when
declared, its search policy key; both are checked through the field policy provider
(`FieldPolicy::can_read_field` for GraphQL, `can_read_repository_field` for repository search) with
the search key as `policy_key`. A `search_relation` source needs the relation field's read policy,
its declared search policy, read access to the target entity and the read policy of every copied
target field. On the GraphQL search root it also needs the target's relation traversal requirement
(its `auth` mode, operation scopes, and assurance). The search document combines
all sources, so a denial refuses the whole search with its public error code. The pool-bound
`Entity::search(pool, …)` builder has no request and no policy provider: it is a trusted, unchecked
host API that applies none of these checks. See
[Field authority for read arguments](#field-authority-for-read-arguments).

Search source checks run before any row is read, so the field policy receives no record (`record`
is `None`). A matching hit reveals that the row's protected text contains the query, so a policy
that grants a field only for particular rows must deny the record-less case. Allowing `None` there
allows searching that field's text in every visible row.

`search_relation(fields = [...])` requires the relation field itself to be
statically exposed in GraphQL output and names persisted Rust fields of the
target. On the source entity, the derive rejects relations on plain
`GraphQLEntity` structs (which emit no relation resolvers), relations marked
`private`, `read = false`, or `input_only`, relations or structs restricted by
`#[graphql(visible = ...)]`, custom `#[graphql(guard = "...")]`,
`#[graphql(inaccessible)]`, or `#[graphql(flatten)]` (bare
`#[graphql_policy_object]` guards remain allowed because search enforces
`FieldPolicy` at runtime), and externally owned relations with
`#[graphql(skip)]` or `#[graphql(skip_output)]` unless `GraphQLRelations`
(and bare `#[graphql_complex_object]` when using `compose_complex_object`)
exposes the relation field at compile time. On the target entity, the derive
rejects unknown, non-persisted, or statically unreadable fields (`private`,
`read = false`, `input_only`, and—on externally owned targets such as
`#[graphql(complex)]`, `schema_only = true`, or `RepositoryEntity`—fields
restricted by `#[graphql(skip)]`, `skip_output`, `visible`, `guard`,
`inaccessible`, `flatten`, or struct-level `visible` / custom `guard`). A host
can explicitly mark a persisted target field
`#[graphql_orm(allow_search_document)]` to allow its text in generated relation
search documents. A permitted search can expose the existence of matches on that
text. The annotation requires a persisted field, leaves the target's ordinary
read exposure and search source policy checks as declared, and disqualifies the
column from serving as a `server_only_key` or `internal_key`.

Persisted JSON fields can contribute selected string paths to the same search document with
`search_json(...)`. Extraction happens in Rust from the entity value, so Postgres and SQLite keep the
same public API and continue to use their existing managed search storage:

```rust
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(table = "records", plural = "Records", backend = "sqlite")]
#[graphql_orm(search(index = true))]
pub struct Record {
    #[primary_key]
    pub id: String,

    #[graphql_orm(searchable(weight = "A"))]
    pub display_title: String,

    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    #[graphql_orm(search_json(path = "$.description.summary", weight = "C"))]
    #[graphql_orm(search_json(path = "$.historical.summary", weight = "C"))]
    #[graphql_orm(search_json(path = "$.classification.primary.label", weight = "B"))]
    #[graphql_orm(search_json(path = "$.classification.keywords[*].label", weight = "C"))]
    pub content: Content,

    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    #[graphql_orm(search_json(path = "$[*].value", weight = "C"))]
    pub tags: Vec<Tag>,
}
```

Supported JSON search paths are intentionally portable: `$.field`, `$.nested.field`,
`$.array[*].field`, and `$[*].field`. Multiple string matches are joined with spaces. Missing paths,
nulls, non-string scalars, empty arrays, and serialization failures contribute empty text. The
`weight` option uses the same `A`/`B`/`C`/`D` values as `searchable(...)` and defaults to `D`.

`search_json(...)` is only accepted on persisted JSON fields. Private fields are rejected. JSON
fields with a read policy require an explicit search policy:

```rust
#[graphql_orm(read_policy = "record.content.read")]
#[graphql_orm(json)]
#[graphql_orm(search_json(
    path = "$.description.summary",
    weight = "C",
    policy = "record.content.search"
))]
pub content: Content,
```

Generated GraphQL adds a per-entity search resolver:

```graphql
query {
  articlesSearch(
    search: { query: "melbourne park", mode: WEB }
    where: { published: { eq: true } }
    page: { limit: 20 }
  ) {
    edges {
      score
      node { id title }
    }
    pageInfo { totalCount }
  }
}
```

Generated Rust helpers use the same backend-neutral input:

```rust
let hits = Article::search_db(&database, SearchInput {
    query: "melbourne park".to_string(),
    mode: Some(SearchMode::Web),
    min_score: None,
})
.filter(ArticleWhereInput::default())
.limit(20)
.fetch_all()
.await?;
```

Search modes are `Plain`, `Phrase`, `Web`, and `Prefix`. Results order by relevance descending, then
the entity default sort where native SQL can apply it.

Postgres and SQLite FTS5 search push the match expression, score, count, limit, and offset into SQL
when the native structures exist. Authenticated PostgreSQL requests that include `DbAuthContext`
still use native search inside the same transaction-local auth context used by normal resolvers, so
database RLS policies and indexed search compose. SQLite can fall back to the deterministic Rust
search scorer when FTS structures are unavailable and fallback is enabled.

## Relations

Relation fields should generally be skipped from `SimpleObject` and exposed by `GraphQLRelations`:

```rust
#[derive(GraphQLEntity, GraphQLRelations, GraphQLOperations, SimpleObject, Clone, Debug)]
#[graphql(complex)]
pub struct Post {
    #[primary_key]
    pub id: String,

    pub author_id: String,

    #[graphql(skip)]
    #[relation(target = "User", from = "author_id", to = "id")]
    pub author: Option<User>,
}
```

`GraphQLRelations` needs `SimpleObject` and `#[graphql(complex)]` whenever the entity
derives `GraphQLEntity`, which generates the GraphQL object itself. Omitting `complex` is a
compile error that names the declaration, not conflicting `OutputType` implementations. `node_id`
and a managed version work on such an entity: the relation derive adds `NodeId` and
`RecordVersion` to the complex object. The complete declaration, with a `multiple` relation,
`node_id`, a managed version and `schema_roots!`, is in
[macros and attributes](macros-and-attributes.md#relations-and-foreign-keys) and is compiled by
`tests/node_id_version_relations.rs`.

If the entity also defines handwritten `ComplexObject` fields, add
`#[graphql_orm(compose_complex_object)]` to the entity and replace the
handwritten impl's `#[ComplexObject]` attribute with
`#[graphql_complex_object]`. The wrapper flattens the generated relation object
into the same complex field surface, preserving generated batching and
filter/order/page arguments without a second conflicting trait impl. An entity
with handwritten computed fields and no relations uses the same two attributes
without `GraphQLRelations` to receive `NodeId` and `RecordVersion`.

An entity whose object `GraphQLEntity` generates adds handwritten fields
without changing to `SimpleObject`: declare `#[graphql_orm(object_fields)]` and
put `#[graphql_object_fields]` on the impl. See
[handwritten fields on a generated object](macros-and-attributes.md#handwritten-fields-on-a-generated-object).

Single-column relation syntax remains:

```rust
#[graphql(skip)]
#[relation(target = "Post", from = "id", to = "author_id", multiple)]
pub posts: Vec<Post>,
```

To make a related-row count server-sortable without adding a projection,
declare an optional count order on a readable relation:

```rust
#[graphql(skip)]
#[relation(
    target = "StaffAssignment",
    from = "id",
    to = "policy_id",
    multiple,
    order_aggregate(name = "AssignedStaffCount", aggregate = "count")
)]
pub staff_assignments: Vec<StaffAssignment>,
```

This adds `AssignedStaffCount: OrderDirection` to the parent order input. The
generated SQL is a correlated `COUNT(*)` using the relation key mapping and
the target entity's table; neither SQL nor identifiers are accepted from the
request. Index the target key columns used by frequently sorted relations.
Only `count` is currently accepted, and conditional relations or relations
with a `read_policy` cannot opt in.

The count covers only target rows the request may read. Generated resolvers
check the target's read access and AND its SQL row visibility into the count,
as for `relation(filter)`. Callback-only or residual target policies fail
closed with `AUTHORIZATION_MISCONFIGURED`; programmatic query builders refuse
count terms that a generated resolver has not authorized. See
[macros and attributes](macros-and-attributes.md) for details.

Related fields can be copied into the parent search document:

```rust
#[graphql(skip)]
#[relation(target = "City", from = "city_id", to = "id")]
#[graphql_orm(search_relation(fields = ["name", "country"], weight = "C"))]
pub city: Option<Box<City>>;
```

The first implementation records relation search metadata and keeps local searchable fields current
through generated writes. For relation-heavy documents, run an explicit search rebuild after large
related-data changes until deeper propagation is enabled.

## Field authority for read arguments

A `where` predicate, an `orderBy` term and a full-text search source reveal a
field's value even when the response never selects that field: a count, a
page boundary or a bulk-write `affectedCount` is enough. Generated resolvers
therefore authorize every field a read argument names with the same field read
policy as a selected field, before any SQL runs:

- root list, keyset, scan, aggregate and search `where` filters, including the
  fields inside related-row filter alternatives;
- `orderBy` on root lists and to-many relation fields (keyset orders were
  already authorized);
- to-many relation `where` arguments;
- `updateMany` and `deleteMany` filters, which report the refusal in the
  mutation payload and write nothing;
- every search source, as described under [Full-Text Search](#full-text-search).

A denied field returns `FORBIDDEN`. A field missing from the entity's policy
metadata is refused the same way. Every field a filter names counts, directly and
inside `and`, `or` and `not` at any depth.

A bulk write checks its filter after the entity write decision and before it
selects, locks or asks about any target row. A denial is reported in the
payload with `success: false`, a zero count, and the list query's public
message in `error` and code in `errorCode`, so neither the count nor a later
row refusal depends on a field the caller cannot read. Related-row filters
are refused for bulk writes with `INVALID_INPUT` whatever the caller may
read. The repository helpers (`update_where`, `delete_where`, their bounded
and `MutationContext` forms) run host-built filters and do not ask field read
policies; a host resolver that passes a client-supplied filter to one should
call `authorize_read_fields` first, as described below. `order_expression` terms are trusted SQL
declared by the entity author and are not checked field by field; do not
declare one over a field that callers may be denied.

The shared runtime helper is the public
`graphql_orm::graphql::orm::authorize_read_fields`. Generated code calls it,
and host resolvers that accept generated filter or order inputs should call it
with `DatabaseFilter::referenced_fields` and `DatabaseOrderBy::referenced_fields`
before running any SQL. It checks each field with the field's read policy and
no record, refuses with `FORBIDDEN` on any denial or unknown field, and
sanitizes callback failures. As with selected-field checks before rows are
read, a policy that grants a field only for particular records must decide the
record-less case.

Host callback failures on these paths, and on generated federation `_entities`,
list visibility and scalar field reads, pass through the same sanitizer as the
rest of the generated surface: an authored refusal keeps its public code, and
any other failure is reported as `INTERNAL_ERROR` without its text.

## Input object values

async-graphql 7.2.1 accepts any value where an input object is expected while
it validates a request, and leaves an omitted variable's default unchecked until
execution. It also never applies the rule that a variable's declared type must
fit the position the variable is used in (its validator does not pass argument
values on to that rule, in either `ValidationMode`). Such a value used to fail
later, while its field resolved, with an uncoded coercion
message, after earlier fields of the same operation, including mutations, had
already run.

Generated `schema_builder` helpers install
`graphql_orm::graphql::input_validation::GeneratedInputValidation`. After
async-graphql's validation it checks every argument of the selected operation
with the values execution resolves: each variable's value, or its default when
the request omits it, once against the variable's declared type, then each
argument, in fragments too. Each variable reference must stand where the
GraphQL rule "All Variable Usages Are Allowed" admits its declared type: a
nullable variable stands where a value is required only with a non-null
default behind it (its own or the position's), and list wrapping must match,
except that a variable that is not a list may stand where the list's item type
admits it, since execution coerces it to a one-element list. In a oneof input
object a variable standing for the member must be declared non-null and
resolve to a value. Under async-graphql's default `ValidationMode::Strict`,
async-graphql's own argument validation refuses a member variable whose
supplied value is `null` first, with its own `Invalid value for argument`
message and no `invalid_graphql_input` code; under `ValidationMode::Fast` this
check refuses it. A
scalar, list or enum sent for an input object at any depth, or a variable whose
type does not fit its position, refuses the whole request before any resolver,
policy callback or SQL runs. The error is the one runtime GraphQL schemas
return: message and `extensions.code` both `invalid_graphql_input`, without a
position or the offending value. `null` for an optional input object is still
accepted, and async-graphql still refuses `null` for a required one. The
check's work bound is sized from the parsed document, so a request supplied
already parsed (`Request::set_parsed_query`) is checked the same way. The
check covers field arguments; directive arguments (`@include`, `@skip` and
custom directives) are left to async-graphql. Runtime GraphQL schemas use the
same checker.

A schema built by hand from generated roots must install the extension:
`Schema::build(..).extension(graphql_orm::graphql::input_validation::GeneratedInputValidation)`.
The extension sets a private request mark, and every generated resolver that
takes an input object (lists, keyset and scan pages, search, aggregates,
`Changed` subscriptions, create, upsert, update, bulk update and delete, and
to-many relation fields) refuses with `INPUT_VALIDATION_REQUIRED` before
authorization or any database work when the mark is missing, the way
[`GeneratedSubscriptionAdmission`](#subscription-release-authorization) fails closed.
Resolvers with only scalar arguments, such as single reads and delete by id,
do not need it (#753).

## Relation target auth mode and operation scopes

Traversing a relation applies the target entity's own `auth` mode and its
fixed `operation_authorization` scopes, as its root read would. A to-many
relation field, a related-row filter and an `order_aggregate` count use the
target's `list` category; a to-one relation field uses its `single_read`
category. The source entity's mode still applies to the relation field itself.

When the mapped category is not declared but the target declares any other
read category (`list`, `single_read`, `keyset_list`, `search` or
`subscription`), traversal fails closed: it requires every declared read
category's requirement together. For example, a target that declares only
`single_read` and `keyset_list` scopes needs both of those for a to-many
traversal, even though it has no `list` category. Declare the mapped category
explicitly to require exactly its scopes. A target that declares no read
category requires no operation scopes.
A category declared with scope templates (`all_scope_templates` or
`any_scope_templates`) refuses traversal with `FORBIDDEN`, because a
traversal has no root arguments to bind. `GraphQLEntity` and
`RepositoryEntity` emit this requirement for every entity, so an entity without
generated operations still applies its `auth` mode to traversal.

After auth and scopes, generated traversal enforces every required assurance
policy registered on the target's generated list, get-by-id, keyset, scan,
search, and aggregate query coordinates. Registering any one of these is
enough to protect every generated relation path into that target. A refusal
returns the evaluator's public error, such as `STEP_UP_REQUIRED`, before
reading target rows, checking existence, or counting rows. See
[operation assurance](../../architecture/operation-assurance.md#generated-relation-traversal).

## Denied and absent relation targets

Generated to-one fields are nullable, independent of the source foreign key's
nullability. A callback row denial and a target excluded by SQL read visibility
resolve to null without errors, exactly like a physically absent target. Collection
relations omit denied targets and count only visible targets. Callback policy
errors still fail closed; they are never converted to null or empty collections.

Target entity read denials and relation-field denials are explicit
`FORBIDDEN` errors. The relation field's read decision is asked on the source
record before looking up targets, including absent ones, with the relation's
`read_policy` key or `None` when it declares none; see
[field read decisions](strict-authorization.md#field-read-decisions). Missing
policy providers retain `AUTHORIZATION_MISCONFIGURED`, a policy that answers
`UNAUTHENTICATED` keeps that code, an error the policy authored itself is a
`FORBIDDEN` refusal, and an error it propagated from something else is
`INTERNAL_ERROR` or `SERVICE_UNAVAILABLE` (see
[policy callback errors](strict-authorization.md#policy-callback-errors)). These
operation/field denials are independent of row existence. Public errors are
sanitized at the relation boundary: no callback text crosses it.

A handwritten non-null relation cannot promise availability under visibility
filtering. Prefer the generated nullable field. If a host exposes a non-null
wrapper, report identical unavailability for denied and absent targets and let
GraphQL propagate errors to the nearest nullable boundary. The pinned runtime
currently omits failed fields while retaining siblings in the handwritten wrapper
fixture, even for a non-null field; this is not compliant null propagation.
Generated relations therefore make no non-null availability promise. Hosts should
use the nullable generated field instead of relying on that wrapper behavior.
Never substitute a
hidden target to satisfy a non-null schema promise. Changed snapshots reject
nested relation selections at admission, as described below.

The regression matrix is in `tests/denied_relations.rs`: single, list and
connection parents, nullable to-one, a handwritten non-null wrapper, collections,
and Changed admission. Tests compare complete serialized denied/absent responses
and the instrumented query counter; this does not claim constant wall-clock time.

## Subscription release authorization

Generated ordinary, append-only, keyed, unkeyed and propagated subscriptions
reauthorize every event before release. Live payloads are fresh authorized rows,
not historical snapshots. Key, keys and action filters run first, without any
authority calls for unlisted/action-filtered events. Every per-event denial or
host failure suppresses the whole event, including its identifier and provenance;
no event causes a forbidden frame. Diagnostics added by host authorization
callbacks while preparing a dropped event are discarded with that event, so
they cannot attach to a later visible event or terminal continuity frame.

Separately, a timer rechecks only the subscriber's own resolver authentication,
scopes, assurance and entity access. It never loads a row or checks a key, field
or provenance policy. A definite denial (`Ok(false)`, an authorization refusal,
or a source-free authored refusal) produces one sanitized `FORBIDDEN` error,
then ends. Typed host/DB errors and infrastructure categories instead produce
`SUBSCRIPTION_CONTINUITY_LOST`. Preserve error sources or infrastructure codes
when reporting host failures; do not author a source-free refusal for an outage.
Over the router both are `next` frames with `errors`, then `complete`.
Reauthenticate before reopening a forbidden stream; after continuity loss,
resubscribe and refetch once the host recovers.

The Database getter, setter, `with_subscription_authority_recheck_interval`
and Database builder `subscription_authority_recheck_interval` configure the
base period for new streams. The default is 30 seconds; values clamp to 1–300
seconds. Every period adds independently sampled 0–10% positive jitter, so the
default scheduled delay is 30–33 seconds. Configure before schema construction.
Events never trigger or reset this deadline, including zero matches and empty
key lists. Timers require stream polling; host policy latency, scheduler load
and transport backpressure can delay detection/delivery. This is not a hard
wall-clock guarantee or a claim of constant-time execution. Source closure
ends the stream at once with `SUBSCRIPTION_SOURCE_CLOSED`.

Lag is detected before event filtering, so writes hidden from a subscriber can
cause it. Since 0.164.0 lag no longer ends the stream when it is detected. The
stream stops delivering and waits for its next authority tick. At the tick, a
subscriber whose authority is gone ends with `FORBIDDEN`, and any other ends
with `SUBSCRIPTION_CONTINUITY_LOST`, which still carries no key, payload or
skipped-event count. A revoked subscriber therefore never receives a
continuity-loss frame, and hidden writes cannot choose when a stream ends: the
end comes up to one recheck period (plus jitter) after the lag. An authorized
subscriber can still tell that lag happened, and events between the lag and
the tick are not delivered; as before, resubscribe and refetch. See
[#387](https://github.com/Dastari/graphql-orm/issues/387). CacheSync also uses the
independent authority timer; its own lag handling, an authorized refetch
signal, is unchanged. See [cache invalidations](cache-sync.md).

Operations selecting a generated Changed root must have exactly one root-field
occurrence, counting aliases, fragments and skipped/included fields. Otherwise
`subscription_root_limit_exceeded` is returned before any source opens or record
is read. Split roots into separate subscriptions. Generated schema builders
install `GeneratedSubscriptionAdmission` automatically. Hand-built schemas must
install it with every actual generated Changed field name. Its private request
mark is required by the resolver; absence or a missing field name fails closed
with `SUBSCRIPTION_ADMISSION_REQUIRED` before authority calls or receiver creation.

The `scripts/run-owned-database-lanes.sh changed-subscriptions` lane checks
admission, direct and propagated revocation, and silent event filtering on
SQLite and disposable PostgreSQL and SQL Server databases. It also verifies
that a hidden-source delete still authorizes the original child during replay
after another row takes the same primary key.

Propagated events
also require current authorization of each source primary key, foreign key,
condition column (when the relation declares `source_condition` or
`target_condition`) and
relationship for creates and updates, and re-prove declared `source_condition`
and `target_condition` predicates against the current committed rows before
release. Ordinary deletes capture the parent tuple from the
child preimage inside the transaction after verifying `source_condition` and
`target_condition`, and require the first parent's current row, `target_condition`
predicate and field policy, source discriminator field policy (when
`source_condition` is declared),
operation and key authority instead of child row authority. `sourceEntity` and
`sourceId` are null: even the deleted entity type is withheld, along with all child
keys and values. Event `id`/`key` and payload describe only the authorized parent.
Later hops require current intermediate rows and authorized relationships; missing
parents suppress delivery. Rollbacks publish nothing. Bulk writes emit one event
per affected row and path, without coalescing, for both updates and deletes.
Source proofs are limited to 16 hops. Ordinary propagation retains no
source snapshot. [Hidden source propagation](#hidden-source-propagation)
has a private exception for deleted rows. Propagation
examines at most 256
targets per originating change. Consumers should refresh authorized queries.

Selected entity payloads support persisted scalars, and handwritten fields of a
generated object that declare `#[graphql_orm(subscribe)]`. Subscriptions requesting
nested relations, other computed/custom resolver fields, or fields with arbitrary
GraphQL `guard`/dynamic `visible` behavior are rejected at admission
with `INVALID_INPUT`: their
late resolver decisions cannot prove release of outer metadata. Subscribe to
invalidation metadata and refresh separately authorized queries for richer data.

Repository-only entities cannot authorize GraphQL subscription provenance for creates or updates, so such a source suppresses those events even for a public target. Delete invalidations instead start authority at the current parent. Target-owned propagation emission preserves the target repository event redaction and creates no repository GraphQL witness; trusted Rust observers retain their original event channel.

`#[graphql_entity(key_only_deletes)]` adds a key-only delete signal. When a
generated delete releases no row to a subscriber (the row policy grants no
deleted preimage, or SQL visibility cannot authorize a missing row), a
subscriber whose `Key` or `Keys` argument names the deleted row's complete key
receives `DELETED` with `id` (and `key` for a composite key) and a null entity.
Unkeyed subscribers, and subscribers of other keys, receive nothing, as
without the attribute. The subscriber's resolver authentication, scopes,
assurance and entity access, and its read access to every key field, are
checked before and after the payload is prepared. A key field must be
exposed on change events and pass the host field policy, which is asked with
no record. Row policy is not checked, because there is no row: a subscriber
with entity and key-field access who names a key learns that a row with that
key was deleted, whether or not it could read that row. Use the attribute
only where that is acceptable. It is a compile error when a primary-key field
declares a `read_policy`, sets `subscribe = false`, is `graphql(skip)` or is
not GraphQL-readable, and it applies to direct deletes only, not to
propagated events.

Direct generated deleted preimages default to suppression. They require an
explicit `RowPolicy::can_read_deleted_preimage` opt-in under callback-only or
unrestricted ORM visibility, plus current entity/row/selected-field policies.
The callback must independently enforce tenant/owner and database-session rules;
ordinary read permission, no RowPolicy, or `Unrestricted` cannot prove deleted
snapshot visibility under RLS. Complete/prefilter SQL visibility drops deletes
regardless because its predicate cannot authorize a missing row. Emitting a raw `<Entity>ChangedEvent` reaches Rust observers only.
Generated delivery uses a separate, trusted `SubscriptionEvent` channel. Action filters are enforced; the
unsupported `dummy` filter is rejected. See the
[0.45 migration](../../../MIGRATION.md#0441-to-0450-subscriptions-authorize-each-release)
for host policy and prior-owner snapshot responsibilities.

#### Same-table companion witnesses

A writable entity can name read-only projections in `changed_companions`.
Each projection declares `changed_source = "companion"` and implements
`ChangedCompanion<Source, Backend>`. The derive checks the table and the
ordered primary-key names and Rust component types. The projector must copy
only mapped fields and preserve key values. A mismatch fails the write in
every build. See the [setup steps](../../../MIGRATION.md#same-table-companion-changed-witnesses-184).

Once enabled on the shared database bus, a projection receives key-only
create and update witnesses from generated writes. Filtering considers all
assigned SQL columns, including automatic version increments and timestamp
expressions. A known disjoint update skips projection and parent queries.
An unknown assignment set stays eligible. A child hard delete skips direct
delivery and can invalidate a surviving parent without exposing child IDs.
Propagation reads use the write transaction, so a read error can fail the
originating write.

All companion witnesses wait for successful commit, including across
`emit_queued_events()`. Rollback and failed commit discard them. Companion
hops suppress raw observer snapshots even on unmarked ancestors. Ordinary
writable-source observer events are unchanged. Rust host code that constructs
and emits a `SubscriptionEvent` can trigger a policy-checked re-read. Treat
access to that channel as trusted. The witness itself grants no GraphQL read
authority.

The committed transition rules below apply to the projection's own relations.
The ORM tracks projected tuples before `After` hooks and passes projection
rows to the former-parent policy.

#### Committed relation transitions

An update that changes a source row's complete tuple for a propagated relation
(`propagate_change = "up"`), from a former parent to another parent or to
`NULL`, invalidates both parents. Every generated update path does this: GraphQL
`update`, `updateMany` and composite-key updates, repository `update_by_id`,
`update_where` and composite updates, `compare_and_swap`, an upsert that updates
an existing row, and updates inside `Database::transaction`.

- The update's transaction issues an opaque `RelationTransition` carrying the
  complete source key, the relation's former and new tuples and the former and
  new parents' complete keys. Only that transaction can issue it, and its commit
  receipt is sealed only after a successful `COMMIT`. Before commit, on
  rollback and on a refused or failed `COMMIT`, neither parent is invalidated;
  once a transaction has issued a transition, `emit_queued_events` releases
  nothing early.
- The new parent's invalidation is the ordinary propagated event, released under
  the current-edge rules above. An unchanged tuple emits exactly one such event.
- The former parent's invalidation keeps the source as `sourceEntity`/`sourceId`
  and path. Its release requires, at release time and again after the payload is
  prepared: the commit receipt; the current source row, readable through entity
  access, read visibility (SQL predicates and RLS) and the row policy, with its
  key fields, mapped relation fields and relation field passing the field
  policy; the former parent, readable the same way and still holding the former
  tuple, with its key and mapped fields; the source's and the parent's `Changed`
  operation scopes and assurance (parent scope alone never authorizes the
  source); and `RowPolicy::can_read_relation_transition`, which denies by
  default. Without that opt-in, no historical edge is disclosed.
- Each parent is decided independently: a denied or missing new parent does not
  block an authorized former parent, and the reverse. A deleted current source or
  former parent suppresses that leg.
- Within one transaction only the net transition is released: from the tuple
  the transaction first found to the tuple it committed. Writes record their
  tuples before their `After` hooks run, so moves made by hooks count, and each
  later write of the same source row's relation supersedes the transition
  queued before it. A superseded transition is never committed, never reaches
  `can_read_relation_transition`, and its queued events, including those on the
  host's unauthorized event channel, are dropped. Moving `A -> B -> C` reports
  `A` and `C` once each; `A -> B -> A` reports no transition (only `A`'s
  ordinary current-edge event); a row created or deleted in the same
  transaction has no former parent.
- The former parent's own ancestors are invalidated through the ordinary
  current-edge hops, within the 16-hop and 256-target bounds.
- On conditional upward relations (`source_condition` and/or `target_condition`),
  the relation tuple is active only while `source_condition` matches, so
  changing a discriminator out of a match invalidates the former parent while
  updating a non-matching row never issues a transition. Candidate lookup and
  release verification also enforce `target_condition` and condition-column
  `FieldPolicy`.

Implement the opt-in only where learning that a row used to reference the
former parent is acceptable for the subscriber; the current rows alone do not
establish that (a moved tenant or owner, field policies over record values, or
RLS can make the historical association private).

### Filtering Changed subscriptions

Mark a persisted field with `#[subscription_filterable]` alongside its
existing `#[filterable]` declaration to add the optional
`where: ChangedWhereInput` argument to that entity's Changed subscription.
Eligible fields are readable and subscribable strings, UUIDs, booleans,
integers or decimals with the corresponding ordinary filter enabled.
The argument description lists the allowed field names. This example uses
`#[filterable(type = "uuid")]` and `#[subscription_filterable]` on `parent_id`.

```graphql
subscription ($parent: ChangedWhereInput) {
  childChanged(filter: { actions: [CREATED, UPDATED] }, where: $parent) {
    action
    id
  }
}
```

Pass `{"parent":{"parentId":{"eq":"afbf4a1a-0418-454e-b9dc-a601d00a0a5e"}}}`
as variables. The same object shape can appear inline. Use `in` with a list
to match any of its values. Multiple fields and operators combine with AND.
An empty list matches nothing. Each list is bounded by
`Database::subscription_key_limit` (500 by default). Operands are non-null,
and a null stored value never matches. Strings compare exactly, independent
of database collation. `int64` fields also accept the canonical decimal strings
used by `Signed64`.

Decimal operands accept integer literals and integer JSON numbers within the
signed or unsigned 64-bit range, as well as exact decimal strings such as
`"9007199254740993.00"`. Use strings for fractional values. A decimal string
uses an optional minus sign, an integer part without extra leading zeroes, and
an optional decimal point followed by digits. Numeric fractions and exponents,
exponents in strings, and values that cannot be represented exactly at the
field's declared precision and scale return `INVALID_INPUT`. Use strings for
integers outside the exact integer range of your client.

The argument follows the configured argument naming mode, field names use
their generated GraphQL names, and operators follow the configured field
naming mode. In PascalCase use `Where: { ParentId: { Eq: "…" } }` or `In`.
Unknown fields, unsupported operators and invalid operands return
`INVALID_INPUT` at admission. The subscriber needs field read permission at
admission, even when the response omits the field. Admission reads no rows.

Events match the currently authorized row, including on replay and after any
work to prepare the payload. Each delivery also checks access to the
predicate fields on that row. A direct delete can match using its authorized
preimage under the ordinary delete release rules. A stream with `where`
requires a row to match and receives no key-only deletes. To resume a replay
cursor, supply the same predicate fields and literal operands. The cursor
binding ignores field and operator order, as well as order and duplicates
within `in`. Action, key and scalar filters can be combined.

### Computed-field invalidations

A trusted writer can signal that related state changed a computed value by
calling `tx.invalidate_computed_field::<Topic>(&target_key)` inside the ORM
write transaction. The target key is the type generated by `GraphQLOperations`,
including the complete key struct for a composite primary key. A successful
commit publishes one in-process notification per topic type and set of typed
key values, regardless of how often the writer enqueues that pair. Full
transaction rollback and failed commit discard queued invalidations.
Invalidation does not update the target row or its
managed revision. Ordinary direct and propagated Changed events keep their
existing source and authorization rules.

Raw SQL savepoints affect database state only. A `ROLLBACK TO SAVEPOINT`
leaves queued invalidations and their deduplication state in the enclosing ORM
transaction, just as it leaves other queued events. If the outer transaction
commits, it can still publish an invalidation for work undone by a savepoint.
Enqueue after the savepoint work succeeds when the signal should reflect only
work retained by the outer transaction.

Implement `ComputedFieldTopic<Backend>` on a distinct Rust type per topic.
Its associated `Target` identifies a generated entity, `Key` names its
generated key type, and `TOPIC` is a stable public label such as `quantity`.
Implement `can_disclose(ctx, db, target)`
to decide whether that subscriber may learn that the computed value could have
changed. The topic policy receives the current target and the subscriber's
context. It must consider the timing disclosure even when the computed value
happens to stay the same. It has no source event or writer identity.

Add a subscription resolver to the schema. On a hand-built schema, use
`MergedSubscription` to combine it with generated subscription roots and
keep `GeneratedInputValidation` for the generated resolvers. Include the
invalidation resolver's actual GraphQL field name alongside the generated
Changed names in `GeneratedSubscriptionAdmission`. This SQLite resolver uses
a declared `QuantityTopic`.

```rust,ignore
#[async_graphql::Subscription]
impl InvalidationSubscriptions {
    async fn quantity_invalidated<'a>(
        &self,
        ctx: &async_graphql::Context<'a>,
    ) -> async_graphql::Result<ComputedFieldInvalidationStream<'a>> {
        subscribe_computed_field::<QuantityTopic, SqliteBackend>(ctx).await
    }
}
```

Import `ComputedFieldInvalidationStream`, `ComputedFieldTopic` and
`subscribe_computed_field` from `graphql_orm::graphql::subscriptions`.
Register the same database runtime in schema data that the writer uses. This
works with generated entities on SQLite, PostgreSQL and SQL Server.

Delivery requires the target's current generated subscription authentication,
scopes and assurance, the invalidation resolver's assurance, target entity and
row read access on the subscription surface, key-field access and the topic
policy. An absent row, refusal or policy error suppresses the event. The stream
rechecks operation and entity authority on the usual independent subscription
timer. The payload has exactly `id: ID!` and `topic: String!`. Its ID uses the
current target key's text for a single key and the Changed ID encoding for a
composite key. The payload carries no source entity, source key, relationship
path, target snapshot or revision. Clients refetch through the normal read
operation, which still authorizes the computed field.

Every subscriber to a topic processes each published invalidation for that
topic. The stream applies the subscriber's authorization before delivery.
Delivery is live and process-local, with no replay after a disconnect or
process restart. Use the same reconnect and refetch approach as for Changed
streams after continuity loss.

## Composite Relation Keys

Composite relation keys use array syntax. The `from` entries are Rust fields on the source entity;
the `to` entries are target database columns:

```rust
#[graphql(skip, name = "Details")]
#[relation(
    target = "LegacyCardFileDetail",
    from = ["card_no", "cont_no"],
    to = ["CardNo", "ContNo"],
    multiple,
    emit_fk = false
)]
pub details: Vec<LegacyCardFileDetail>,
```

The macro validates:

- `from` and `to` have the same arity
- every source field exists on the source entity
- arity 1 keeps the existing single-column behavior

Target columns are metadata literals used for generated SQL. Invalid target names are caught by the
database when the generated query runs.

### Server-only partition keys

A readable relation normally needs every key column to be GraphQL-readable on
both entities (see [field authority for read arguments](#field-authority-for-read-arguments)):
the related row would otherwise reveal a hidden value. A partition key that must
never reach GraphQL can still narrow a composite join when each such pair is
declared explicitly:

```rust,ignore
#[derive(GraphQLEntity, GraphQLRelations, GraphQLOperations, SimpleObject, Clone, Debug)]
#[graphql(complex)]
#[graphql_entity(table = "records", plural = "Records")]
pub struct Record {
    #[primary_key]
    pub id: String,
    pub subject_id: Option<String>,
    pub group_id: String,
    #[graphql(skip)]
    #[graphql_orm(private)]
    pub partition_id: String,

    #[graphql(skip)]
    #[relation(
        target = "Subject",
        from = ["subject_id", "partition_id", "group_id"],
        to = ["id", "partition_id", "group_id"],
        server_only_key(from = "partition_id", to = "partition_id"),
        emit_fk = false
    )]
    pub subject: Option<Subject>,
}
```

Each `server_only_key` names one `from`/`to` pair of the relation, in the same
position. Every other pair keeps the ordinary readability checks, and at least
one pair must stay public. The macro also requires:

- **No emitted foreign key.** Set `emit_fk = false` explicitly on to-one joins,
  and do not set `emit_fk = true` on `multiple` joins. A foreign-key check
  involving the server-only key can reveal whether a target row exists through
  the result of a write. Because no physical foreign key is emitted, the
  database does not enforce referential integrity or apply `on_delete` on that
  tuple (`cascade` and `set_null` leave dependent rows untouched, and `restrict`
  allows deleting a referenced target). `StaticDependentDeletes` only walks
  single-column physical foreign keys (and `dependent_deletes` rejects composite
  relations), and when `DependentDeleteGuard` is active it refuses target
  deletes if a registered entity declares a non-FK to-one relation targeting
  the deleted entity (or a reachable cascade target) with `on_delete = "cascade"`
  or `"set_null"`. Enforce dependent deletes, reassignment, or restrictions in
  application code instead (for example through `MutationContext` in a `Before`
  hook) and omit non-default `on_delete` policies on `emit_fk = false`
  relations.
- **An exact key.** Every member of such a relation is an integer, string or
  UUID. Floating-point and boolean members are refused. Equality is the
  database's own comparison of the complete tuple. SQLite applies column
  affinity. SQL Server's default collation ignores case, so `Tenant` and
  `TENANT` are one partition there; a binary collation distinguishes case.
  SQL Server's `=` ignores trailing spaces under every collation, binary ones
  included, so `Tenant` and `Tenant  ` are always one partition. Use partition
  values that differ by more than case or trailing spaces where that matters.
- **The stored source value.** The pair's source member is exempt from the
  readability rule. It must be a persisted scalar field read as stored, with
  no `skip_db`, `#[transform(read = ...)]`, `json`, `date_field`,
  `boolean_field`, decimal or spatial mapping, so the join binds the value the
  row stores. Members are compared by their decoded value and bound in
  canonical form: on SQLite a UUID is bound as lower-case hyphenated text.
  A source UUID stored in another spelling therefore still matches its target
  by value. A target UUID stored in another spelling matches no source, so the
  relation is `null`, never another row. Store server-only key members in
  canonical form on both sides.
- **A server-only target column.** Eligibility belongs to the physical column,
  not to one Rust field. Names resolve as the generated SQL resolves them:
  explicit identifier delimiters are honoured, and bare PostgreSQL
  names are case-folded. SQL Server and SQLite names compare without ASCII
  case. A target certifies no column at all when its table name or any of
  its column names is non-ASCII, longer than 63 bytes (PostgreSQL truncates
  longer identifiers) or starts with the reserved `__gom_` prefix, because
  those names cannot be told apart reliably or could meet the loader's own
  aliases. Every field that maps the column, including a
  `db_column` alias spelled any of those ways, must be declared
  `#[graphql_orm(private)]` and must not be reopened for reads, filters,
  ordering, subscriptions or inputs. The column
  cannot be a member of the effective primary key, including an implicit `id`.
  Where the target derive does not generate the GraphQL object itself
  (`GraphQLSchemaEntity`, `schema_only`, or a `SimpleObject` with
  `#[graphql(complex)]`), each mapping also needs `#[graphql(skip)]`. The
  target's generated `GeneratedRelationReadability::SERVER_ONLY_COLUMNS` proves
  this at compile time, across crates too. A hand-written target that does not
  list the column is refused.

Generated traversal always binds the complete tuple on the server: to-one,
nullable and to-many fields, relation `where`/`orderBy`/`page` arguments, page
windows and counts, both the batched `RelationLoader` path and the direct
query used without a registered loader. For such a relation the loader
associates rows by database match identity. Each batched statement joins its
parent tuples as a derived table with one ordinal per parent, and rows,
counts and page windows are grouped by that ordinal. Key text is never
compared again in Rust, so the loader returns what the direct query returns
for every type, affinity and collation. A row that matches several parents is
returned to each of them. A target in another partition is absent. A to-one field is `null` and a to-many field is empty, with no error.
That response, `data` and `errors` alike, is identical to a missing target
and to a target hidden by row visibility. Source and target entity access,
auth modes, operation scopes and assurance, row visibility and field policies
apply exactly as for any other relation. An entity-level target denial is
still the `FORBIDDEN` refusal described under
[denied and absent relation targets](#denied-and-absent-relation-targets), and
no message names the key.

The relation reveals what any join reveals: a target the caller may read is
returned only when its partition equals the source's. Selecting only
`__typename` already tells a same-partition target from a mismatch, so a field
policy cannot hide that match. A selected-field denial on a matched target is
the ordinary `FORBIDDEN` relation refusal, and row visibility is what hides a
target. Declare a server-only pair only where that equality, for rows the
caller may already read, is acceptable.

The private column appears in no generated SDL type, `WhereInput`,
`OrderByInput`, create or update input, `Changed` payload or filter, semantic
or resolver catalogue entry, or client metadata. The relation's client key
mapping is `no_exposed_key`. Neither the source nor the target gains a filter,
ordering or subscription capability. The macro refuses the declaration
together with `filter` (related-row filters), `order_aggregate`,
`search_relation` or `propagate_change = "up"`, because each would evaluate
the join outside the relation field or needs public subscribable keys.

Converting such an entity into a runtime GraphQL schema reports the private
column as unsupported, as for any statically unreadable column. The ORM cannot
see surfaces the host writes itself. Handwritten resolvers and object fields,
custom roots, trusted `order_expression` SQL, repository helpers, handwritten
search documents and host-owned `SimpleObject` getters on metadata-only
entities can still read, order by or publish the column, and keeping them
private is the host's responsibility. Generated relation search documents
refuse server-only keys at compile time.

`tests/server_only_relation_keys.rs` runs the matrix on SQLite and test-owned
PostgreSQL and SQL Server in every `AuthorizationMode`, over the loader and
the direct path. The matrix includes a caller admitted to both rows of a
cross-partition pair. `tests/ui/server_only_keys/` holds the compile-time
refusals. The cross-crate fixture proves that a public alias in the target
crate withdraws the column's certification.

### Hidden source propagation

Use this when an upward `Changed` notification must match a hidden source
column to a readable parent column. A subscriber who knows the parent's
partition can infer the child's partition from the association. Enable this
only if that inference is authorized.

```rust,ignore
#[graphql(skip)]
#[graphql_orm(read = false, subscribe = false, filter = "repository")]
#[filterable(type = "string")]
partition: String,

#[graphql(skip)]
#[graphql_orm(read = false)]
#[relation(
    target = "Parent", from = ["parent_id", "partition"], to = ["id", "tenant"],
    propagate_change = "up", emit_fk = false,
    hidden_source_key(from = "partition", to = "tenant")
)]
parent: Option<Parent>,
```

Mark every hidden pair explicitly, in the declared position. Use distinct
persisted columns with matching integer, string or UUID representations and
canonical stored values. Equality follows the database collation. Both
entities need unique, readable and subscribable primary key columns with
exact stored representations, including implicit `id` and every composite
component outside the join. Read transforms are refused on those keys and
on the source discriminator. No read transform, public input, filter,
ordering, search, subscription field or primary key may expose the hidden
source. Trusted repository predicates and
writes remain available. The relation has no resolver, filter, aggregate
order, nested create or search traversal. Repository-only, schema-only and
companion sources cannot declare this opt-in. Both existing internal key
options continue to refuse upward propagation.

Install entity, row and field policies. The pinned write checks read access
using the GraphQL mutation request or repository authority. Each live or
replayed release checks both subscription operations, both rows, their keys,
every join and condition field, and the relation under the subscriber's
authority. Field policies receive real records even for internal uses.
The observer snapshot, when present, and the next hop use the same parent
row that passed the pinned checks. When the final hop uses a hidden key,
live delivery and replay use the parent admitted under both global and
relation visibility for selected fields, `where` and the payload. The
separate primary-key read checks global visibility and uniqueness. The
subscriber checks run again after payload preparation.
Nulls, mismatches, ambiguous lookups, missing authority and policy errors
suppress the hop. Companion-origin paths and nested repository writes with
an inherited hook request lack a complete field authority and stop at this
edge. A move invalidates only the matching current parent.
The edge never records a historical relation transition.

The marker also opts in to a private typed copy of a deleted child, used
only for authorization. The proof is limited to 64 KiB including inline
storage and owned allocations. Scalar fields must implement
`graphql_orm::graphql::subscriptions::ChangedReplaySize` and account for
all owned capacity. Unmeasurable or oversized rows and populated relation
slots suppress the delete. The proof is shared across subsequent hops and
charged to each retaining replay ring. It lives with queued, in-flight
and replay witnesses, including any held by trusted host code.

Keyed and dependent deletes use the final locked child after all `Before`
hooks. Set deletes check the final selection. Before deletion the ORM checks
that the decoded child keys, join columns and source discriminators compare
as stored. If any of these checks fails, the child supplies no private
delete image for its hidden edges. The write and ordinary sibling events
can still proceed. For SQLite, store booleans as 0 or 1, UUIDs as lowercase
hyphenated text, and `f32` values at their actual Rust precision. A stored
2 decoded as true, a differently spelled UUID or a REAL rounded to a
matching `f32` cannot establish a delete match.
A retention purge with an installed mutation hook suppresses the hidden
hop because the hook can change the rows that match the purge filter.
Ordinary sibling relations keep their existing propagation behavior.

Both checks require callback-only or unrestricted child visibility and
explicit `RowPolicy::can_read_deleted_preimage` approval, including any RLS
requirements. The current parent must match its witnessed key and the
entire original tuple. No child lookup by a reused key, historical fallback
or parent-only permission is used. Even with an action override, delete
source identity stays null. The opted-in source's direct and incoming
observer events omit the entity. Direct deletes have no public snapshot.
Existing exact-key delete signals remain subject to their separate opt-in.

### Asymmetric internal relation keys

`server_only_key` requires the target column to have zero generated GraphQL
surface. Some relations instead need one side of a join pair to stay internal
(off public GraphQL projections and client relation coordinates) while the
other side—or the target's repository write API or non-read surfaces—keeps its
existing admitted surface:

- A private source binding alongside a public record identifier joining to a
  target that retains its existing typed filter or input.
- A private source fingerprint (single-key or composite) joining to public,
  already authorized target columns.
- The inverse: a readable source key joining to an unreadable target binding
  that stays off target public projections while target repository writes (or
  admitted non-read surfaces such as `#[input_only]` or typed filters) still
  set or query it.

Opt each such pair in explicitly with
`internal_key(from = "...", to = "...", side = "source" | "target" | "both")`:

```rust,ignore
#[derive(GraphQLEntity, GraphQLRelations, GraphQLOperations, SimpleObject, Clone, Debug)]
#[graphql(complex)]
#[graphql_entity(table = "observations", plural = "Observations")]
pub struct Observation {
    #[primary_key]
    pub id: String,
    pub record_id: Option<String>,
    #[graphql(skip)]
    #[graphql_orm(private)]
    pub binding: String,

    #[graphql(skip)]
    #[relation(
        target = "Record",
        from = ["record_id", "binding"],
        to = ["id", "binding"],
        internal_key(from = "binding", to = "binding", side = "source"),
        emit_fk = false
    )]
    pub record: Option<Record>,
}
```

Ordinary disclosure checks remain the default unless `internal_key` or
`server_only_key` is declared. Each `internal_key` names one `from`/`to` pair
at the same position and explicitly chooses which side stays off public
projections:

- **`side = "source"`:** every field on the source entity mapping the pair's
  normalized physical column must be statically unreadable
  (`#[graphql_orm(private)]`, `#[graphql_orm(read = false)]` or
  `#[input_only]`, plus `#[graphql(skip)]` when the derive does not generate
  its object), not a primary-key, version or searchable column. The target
  column retains its existing admitted surface (readable, filterable,
  orderable, input, primary key or unreadable) and must be certified as a
  declared persisted column via
  `GeneratedRelationReadability::INTERNAL_JOIN_COLUMNS`.
- **`side = "target"`:** the source field remains GraphQL-readable. Every field
  on the target entity mapping the pair's normalized physical column (aliases
  included) must be statically unreadable (plus `#[graphql(skip)]` when the
  derive does not generate its object), not a primary-key, version or
  searchable column, certified via
  `GeneratedRelationReadability::INTERNAL_UNREADABLE_COLUMNS`. Target
  repository writes (`CreateInput` / `UpdateInput`) and any admitted non-read
  surfaces remain available.
- **`side = "both"`:** both sides must satisfy the static unreadability rules
  above, while the target keeps repository writes or admitted non-read
  surfaces (such as typed filters or inputs) that `server_only_key` refuses.

Unlike `server_only_key`, an `internal_key` relation may consist solely of
internal pairs (including single-key joins such as a private source fingerprint
to a public target column). All other safety invariants match or tighten
`server_only_key`:

- **An exact key, stored in canonical form.** Every key member of the relation
  must be an exact type (integer, string or UUID; floating-point and boolean
  members are refused). Equality is the database's own comparison of the
  complete tuple. SQLite applies column affinity. On SQL Server, tuple matching
  follows the column collation, so the default case-insensitive collation folds
  case (`Tenant` and `TENANT` match as one partition; a binary collation
  distinguishes case), and `=` ignores trailing spaces under every collation,
  binary ones included (`Tenant` and `Tenant  ` always match). Use values that
  differ by more than case or trailing spaces where partition separation
  matters. Members are compared by decoded value and bound in canonical form
  (on SQLite a UUID is bound as lower-case hyphenated text), so a target UUID
  stored in another spelling matches nothing. Store internal key members in
  canonical form on both sides.
- Every `internal_key` source member must be a persisted scalar field read as
  stored (no `skip_db`, read transform, `json`, `date_field`, `boolean_field`,
  decimal or spatial mapping).
- Entities with non-ASCII, over-63-byte or `__gom_`-prefixed table or column
  names certify no columns, and hand-written targets fail closed unless they
  explicitly implement the corresponding `GeneratedRelationReadability`
  constants.
- The macro refuses `filter` (related-row filters), `order_aggregate`,
  `search_relation`, `propagate_change = "up"`, `nested_create` and `emit_fk`
  (including the default to-one foreign key; declare `emit_fk = false`) on any
  `internal_key` relation. A database foreign key over an internal key lets
  write success or failure reveal whether matching rows exist.
- Traversal always binds the complete tuple on both the batched
  `RelationLoader` path (via database match identity) and the direct query
  path, reapplies source and target authorization (entity, row and field
  policies), keeps the internal member off public projections and emits
  `no_exposed_key` in client metadata relation coordinates, and returns the
  same absence (`null` or empty connection, no error) for missing,
  mismatched/cross-partition and row-hidden targets.

#### What the relation reveals

Keeping an internal member off public projections and client relation
coordinates does not prevent the opposite side's admitted surfaces from
revealing the matched value. Declare `internal_key` only where the disclosure
of the chosen `side` is acceptable for rows the caller may already read:

- **`side = "source"`:** if the target column is readable, traversing the
  relation returns the source's private value verbatim—not merely the fact of a
  match. If the target column is filterable or orderable, target queries can
  also recover the matched value.
- **`side = "both"`:** any retained filter on the target column (such as
  `startsWith` or range predicates) lets a caller recover the source's private
  value character by character: traverse the relation to learn the matched
  target row's public identifier, then query the target root with its retained
  filter on that identifier and column.
- **`side = "target"`:** when the readable source key is writable through the
  source's generated create or update input, any caller who may create or
  update a source row gains a chosen-value equality test against the target's
  unreadable column across every target row the caller may read (especially on
  single-key or all-internal relations with no public anchor key).

Converting such an entity into a runtime GraphQL schema reports the unreadable
column as unsupported, as for any statically unreadable column. As with
`server_only_key`, the ORM cannot see surfaces the host writes itself:
handwritten resolvers and object fields, custom roots, trusted
`order_expression` SQL, repository helpers, search documents and
`search_relation(fields = [...])` on another relation copying an internal
column can still expose or reveal it, and keeping them private remains the
host's responsibility.

`tests/internal_relation_keys.rs` exercises all variants (including a caller
authorized for both target partitions with a cross-partition target excluded by
the exact tuple, and batched vs. direct parity) on SQLite and test-owned
PostgreSQL and SQL Server. `tests/ui/internal_keys/` holds the compile-time
refusals, and the cross-crate fixture verifies that a public alias in the
target crate withdraws `INTERNAL_UNREADABLE_COLUMNS` certification.

## Conditional Polymorphic Relations

Some externally managed schemas reuse one reference column for several target
types and store a discriminator beside it. Declare that shape without inventing
an unconditional foreign key by adding a compile-time source condition:

```rust
#[graphql(skip)]
#[relation(
    target = "Document",
    from = "reference_id",
    to = "id",
    source_condition(field = "reference_kind", equals = 1),
    emit_fk = false
)]
pub document: Option<Document>,
```

When `reference_kind` does not equal the declared value, the generated resolver
returns `None` (or an empty connection) without loading the target. The same
condition is honored by nested bulk preloading.

Declare the reverse collection with a target condition:

```rust
#[graphql(skip)]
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

Target conditions are macro-owned SQL predicates with bound values. They are
combined with caller-supplied relationship filters and applied consistently to
single loads, pageable loads, DataLoader batches, and nested bulk-preload
queries. Supported literal types are string, integer, float, and boolean. A
source condition names a persisted Rust field and is compile-time type checked;
a target condition names a physical target column, like `to`.

Conditional relationships must use `emit_fk = false`. They describe a logical
join whose validity depends on a discriminator and therefore cannot represent
an unconditional database foreign key.

When a conditional relation declares `propagate_change = "up"`, generated upward
`Changed` propagation preserves both `source_condition` and `target_condition`
in compact descriptors passed to shared runtime helpers and server-only
provenance witnesses. Before queueing a hop, the runtime checks
`source_condition` on the source row and filters targets by `target_condition`;
before releasing an event, it re-proves both predicates against the current
committed rows and enforces `RowPolicy` and `FieldPolicy` on the join and
condition columns. A false, null, or changed discriminator suppresses delivery
even when distinct parent entities share identical keys. Condition columns on
propagated relations must be statically GraphQL-readable and subscribable;
`server_only_key` and `internal_key` relations remain ineligible for
`propagate_change = "up"`. `tests/conditional_changed_propagation.rs` and
`tests/ui/conditional_propagation/` cover these contracts.

### One link table with typed optional targets

A link entity that stores `target_kind` and `target_id` can expose one typed optional
relation per kind. Each relation selects its kind with a string `source_condition`:

```rust
#[graphql(skip)]
#[relation(
    target = "Person",
    from = "target_id",
    to = "id",
    source_condition(field = "target_kind", equals = "person"),
    emit_fk = false
)]
pub target_person: Option<Person>,
#[graphql(skip)]
#[relation(
    target = "Device",
    from = "target_id",
    to = "id",
    source_condition(field = "target_kind", equals = "device"),
    emit_fk = false
)]
pub target_device: Option<Device>,
```

`TargetPerson` resolves only on rows whose kind is `person`, even when a device has the same key.
A target hidden by its own row policy or absent from its table resolves to `null`, like any
generated to-one relation, and each relation is one batched read per page. A host row policy on a
relation target also requires `Database::with_authorized_scan_config`. The declaration and these
results are compiled and run by `tests/link_relation_patterns.rs`; `tests/conditional_relations.rs`
adds the integer, boolean and floating discriminators.

## Nested Relation Batching

Selected relation fields are loaded in batches by relation layer. A query shaped like
`LegacyCardFiles -> Contacts -> Details` performs:

1. one parent query for card files
2. one relation query for all selected contacts
3. one relation query for all selected details

This applies to single-key and composite-key relations. Relation-level `where`, `orderBy`, and
`page` arguments use the DataLoader batching path for supported scalar key parts.

Generated GraphQL relation resolvers are not one query per parent row. For each relation field,
the macro registers an async-graphql `DataLoader<RelationLoader<T, B>>` in `schema_builder`. Each
parent resolver submits a `CompositeRelationQueryKey`; async-graphql coalesces keys observed during
the same resolution wave, and the runtime groups compatible keys by relation, foreign-key columns,
filter signature, sort signature, page signature, and auth context. Belongs-to relations use the
same grouped loader with a single-row result per parent key.

A relation selected without `orderBy` returns each parent's rows in the target entity's
`default_sort`, with the primary key as the final tie-break. Batched and direct reads agree, and an
explicit `orderBy` replaces the default. A relation target needs no loader trait of its own: any
generated entity is a `RelationTarget`.

Each group runs as its own statement, and a statement that fails gives its error to the keys it
carried and to no other. The registered loaders are shared by every request on the schema, so one
request's failing group does not fail the relation fields of another request, or other groups of
the same request, that were batched in the same dispatch window. Generated resolvers load
`IsolatedLoad(key)` for this; the plain key types keep one result for the whole call.

Paged relation connections are pushed into SQL with `ROW_NUMBER() OVER (PARTITION BY ...)` and a
grouped count on SQLite, Postgres, and MSSQL-capable relation reads. The window projects only the
complete primary key and parent identity; the bounded keys join back to the entity table for full
page rows. Non-ordering payload columns stay out of the partition window. With an index covering
the parent, sort and key columns, ranking can use a covering scan and fetch wide rows by primary
key only for the page. Ranking and exact totals still inspect matching keys; arbitrary filters or
sorts on wide columns can still require reading those columns. Read predicates, auth context,
primary-key tie breakers and batched multi-parent behavior are preserved. Count-only GraphQL
selections still execute the page query. When a
relation has no page argument, the loader keeps the simpler batched query and groups the returned
rows in memory.

Nullable key semantics are explicit: if any source key part is `NULL`, that parent relation is not
loaded and resolves to `None` or an empty connection. SQL `NULL = NULL` matching is not inferred.

## Physical Foreign Keys

Relation metadata and physical foreign-key emission are separate. By default, relations emit
migration metadata for physical foreign keys where migrations are supported. Physical cascade and
set-null actions bypass dependent hooks, Changed subscribers, search maintenance, managed versions
and propagation. Use [ORM-driven dependent deletes](#orm-driven-dependent-deletes) when those effects
are needed on a supported generated GraphQL delete. Disable physical FK
emission for external schemas:

```rust
#[graphql(skip)]
#[relation(target = "Customer", from = "customer_id", to = "CustomerId", emit_fk = false)]
pub customer: Option<Customer>,
```

For managed SQLite and PostgreSQL schemas, a composite relation emits one
ordered compound foreign key rather than independent scalar references:

```rust
#[graphql(skip)]
#[relation(
    target = "SnapshotRecord",
    from = ["provider", "tenant_key", "generation"],
    to = ["provider", "tenant_key", "generation"],
    on_delete = "cascade"
)]
pub snapshot: Option<SnapshotRecord>,
```

The target entity must participate in the same schema model, and the ordered
target columns must exactly match a primary key, composite unique declaration,
or unconditional unique index. Source entries name Rust fields and therefore
honor `db_column`; target entries name physical database columns. The planner
rejects missing, duplicate, type-incompatible, non-unique, or nullable
`SET NULL` contracts before rendering DDL.

SQLite introspection groups foreign-key members by `id` and `seq`; PostgreSQL
uses catalog ordinality. Constraint names are physical backend details and do
not make otherwise identical foreign keys semantically different, although an
observed PostgreSQL name is retained for a later exact drop.

## Recursive Relations

For self-referential entities, use boxed singular links and keep relation fields skipped:

```rust
#[derive(GraphQLEntity, GraphQLRelations, GraphQLOperations, SimpleObject, Clone, Debug)]
#[graphql(complex)]
pub struct Place {
    #[primary_key]
    pub id: String,

    pub parent_id: Option<String>,

    #[graphql(skip)]
    #[relation(target = "Place", from = "parent_id", to = "id")]
    pub parent_place: Option<Box<Place>>,
}
```

## JSON And UUID Fields

UUID fields are supported across generated filters, metadata, CRUD, and migrations:

```rust
#[filterable(type = "uuid")]
pub stored_file_id: Option<graphql_orm::uuid::Uuid>,
```

Typed structured fields can be persisted as JSON with `#[graphql_orm(json)]`:

```rust
#[graphql_orm(json)]
#[filterable(type = "json")]
pub metadata: serde_json::Value,
```

## Spatial Fields

Spatial fields require enabling the opt-in `spatial` feature on `graphql-orm`
(`features = ["spatial"]`). Spatial fields are exposed through Rust and GraphQL
as GeoJSON geometry objects. Postgres stores them as native PostGIS
`geometry(<type>, <srid>)` columns. SQLite stores the same GeoJSON in `TEXT`
columns and evaluates spatial predicates in Rust.

```rust
#[graphql_orm(spatial(kind = "geometry", geometry_type = "Point", srid = 4326, index = true))]
#[filterable(type = "spatial")]
pub location: serde_json::Value,
```

Supported geometry types are `Geometry`, `Point`, `LineString`, `Polygon`, `MultiPoint`,
`MultiLineString`, `MultiPolygon`, and `GeometryCollection`. The only supported spatial kind is
`geometry`; the default SRID is `4326`. Spatial Rust fields must be `serde_json::Value` or
`Option<serde_json::Value>`.

On Postgres, generated queries project spatial columns as GeoJSON using `ST_AsGeoJSON`. Generated
writes bind the GeoJSON value and wrap it with `ST_SetSRID(ST_GeomFromGeoJSON(...), srid)`. Invalid
GeoJSON or invalid geometry is reported by PostGIS.

On SQLite, generated migrations use `TEXT`, writes validate and store canonical GeoJSON, and spatial
predicates run in memory after rows are loaded. SQL-safe predicates in the same `where` input are
still pushed into SQL before the exact spatial check runs. This gives projects a portable spatial
field API without requiring a SQLite extension, but it is not spatial-indexed and should not be
treated as an efficient large-table geospatial query engine.

Spatial filters use `SpatialFilter`:

```graphql
places(where: {
  location: {
    contains: { type: "Point", coordinates: [144.96, -37.81] }
  }
})
```

The supported predicates are `equals`, `disjoint`, `intersects`, `touches`, `crosses`, `within`,
`contains`, and `overlaps`. Multiple predicates on one field are combined with `AND`. `isNull` emits
`IS NULL` or `IS NOT NULL` without binding a geometry. On Postgres, `disjoint` renders as
`NOT ST_Intersects(...)` so the planner can still use spatial-index-friendly planning. SQLite uses
the same predicate names with planar GeoJSON topology checks in Rust.

When `index = true` on Postgres, migrations create a GiST spatial index:

```sql
CREATE INDEX idx_places_location_spatial ON places USING GIST (location)
```

Managed migrations enable PostGIS with `CREATE EXTENSION IF NOT EXISTS postgis` when any entity uses a
spatial column. Managed migrations do not use `CREATE INDEX CONCURRENTLY`; plan a separate operational
migration if a production table needs a concurrent index build.

On SQLite, `index = true` is accepted for cross-backend schema portability but no spatial index is
created. Future SQLite indexing options are documented in [Backend Features](backends.md).

## Entities across Rust crate boundaries

Generated relationships can reference a real target entity imported from another
crate. Import the target type into the source declaration's scope; relationship
loaders need nothing more from it. Generated placeholder rendering uses `OrmBackend::placeholder`; consumers
never call the target's crate-private `__gom_*` helpers. Existing generated SQL,
static SDL and helper visibility are unchanged.

Bind complete ownership keys, for example:

```rust,ignore
#[graphql(skip)]
#[relation(target = "Endpoint", from = ["endpoint_id", "tenant_id"],
           to = ["id", "tenant_id"], emit_fk = false)]
endpoint: Option<Endpoint>,
```

An optional source key member or missing/mismatched target resolves to null. A
current endpoint in another tenant cannot match an old session/history binding.
Keep historical display snapshots as source fields. To omit target storage fields
from an automatically generated GraphQL object while retaining repository writes,
use `#[graphql_orm(read = false, filter = false, order = false, subscribe = false)]`.
The example exposes target identity/name and registers no target CRUD roots.

The standalone [two-crate fixture](../../../crates/graphql-orm-macros/fixtures/cross-crate-relations/source-models/src/lib.rs)
uses independently compiled target/source packages, composite bindings, actual
nullable child selections and SQLite native statement traces. Multiple parents
execute two target SELECTs, one dispatch for each source relationship. Current
target entity denial leaves the authorized parent present, returns a null child
and attaches a sanitized error to that child path. Missing targets cause no error.
The original compilation-only fix did not establish the complete row/field/cache/preload authorization
contract; the independent authority fix and its executable checks are described below.

```sh
cargo run --manifest-path crates/graphql-orm-macros/fixtures/cross-crate-relations/Cargo.toml \
  --locked -p cross-crate-source-models --no-default-features --features sqlite \
  --example cross_crate_links
cargo test --manifest-path crates/graphql-orm-macros/fixtures/cross-crate-relations/Cargo.toml \
  --locked -p cross-crate-source-models --no-default-features --features sqlite
```

The runnable example owns an in-memory SQLite database. Schema setup, insert and
relationship reads use supported ORM APIs; no application query SQL is needed.
PostgreSQL and MSSQL fixture lanes compile the same generated declarations with
`--no-default-features --features postgres` or `mssql`. This focused compatibility
fix has SQLite execution evidence; these other lanes are compile-only, with no live
SQL Server execution claimed. Private repository-backed generated view adapters
and computed queries are independent capabilities, not added by this fix.


## Current authority for generated relationship targets

Preloaded relationship fields are snapshots. Generated resolvers resolve the
current target from the database using every declared `from`/`to` member;
manually populated or cached objects cannot supply target authority or bypass
ownership reassignment. No additional public CRUD roots are required. Keep
immutable historical fields separate from current links.

Every traversal checks target entity access and current request row visibility.
Callback row denial and selected-field denial return a safe error on the
relationship path. For nullable links the parent remains present and the child
is null. A missing target or mismatched ownership tuple ordinarily returns null
without error. SQL-complete visibility hides nonmatching targets as absent;
resolvers never probe around the predicate to distinguish hidden from missing.
Selected target fields are preflighted before returning the target; ordinary
field resolvers retain their checks. Preflight supplies the actual target field context, including arguments and
alias/path; providers may be evaluated again during ordinary field resolution. Aliases, fragments,
and execution-pruned skip/include selections retain their field identities.

The generated batch hook uses `DataLoader<RelationLoader<T, B>>` with its default
`NoCache` storage. The loader and its keys are generated-resolver plumbing:
its key constructors are generated-only, hidden and outside semver, and apply
no policy if called by hand. A handwritten schema registers the loader
with `graphql::loaders::relation_data_loader::<T, B>(db)`. It batches concurrent loads without reusing results across
requests; other cache types are not accepted as authoritative targets and the
resolver falls back to a fresh typed query. Current visibility predicates and
structural `DbAuthContext::partition_key()` values participate in SQL batch grouping. A cursor, snapshot,
source record or cached row never grants target access.

To-many SQL-complete visibility is applied before page windows and counts.
Callback-only/prefilter visibility uses the existing host-owned
`AuthorizedScanConfig`; bounded batches are examined to exhaustion, only the
requested visible page is retained, and counts include every authorized row.
Absent configuration or budget exhaustion fails closed with
`AUTHORIZATION_MISCONFIGURED`, without a partial count or false end-of-data.
These residual scans run per parent; SQL-complete batches remain shared across
parents. Generated parent operations no longer issue pool-only eager target preloads: a
nullable target denial is handled by its resolver rather than failing its parent
before traversal. Existing explicit bulk preload APIs remain source compatible but their snapshots
are not reused for GraphQL authority, so callers may avoid redundant preloads.
No cross-statement snapshot isolation under concurrent external DML is promised.

Run the SQL-free standalone example:

```sh
cargo run --manifest-path crates/graphql-orm-macros/fixtures/cross-crate-relations/Cargo.toml --locked -p cross-crate-source-models --no-default-features --features sqlite --example authorized_links
```

The [two-crate executable fixture](../../../crates/graphql-orm-macros/fixtures/cross-crate-relations/source-models/src/lib.rs)
checks current entity/row/field policies, preloaded forgeries, moved ownership,
reused schema/loader requests, two identities, expired/source-denied identities,
nullable error paths, alias/fragment selection and bounded page/count semantics
on SQLite and test-owned disposable PostgreSQL. SQLite tracing also measures
real multi-parent target dispatches. MSSQL coverage is compilation only.

## Authorized collection filters

Use `#[relation(target = "Link", from = "id", to = "parent_id", multiple, filter)]`
to expose the relation name in the source's generated `WhereInput`. For example,
`where: {links: [{targetId: {inList: ["x", "y"]}}]}` matches parents with any authorized
matching link. The member is the relation field's GraphQL name, so a relation called `linked_to`
is `LinkedTo` under `GRAPHQL_ORM_FIELD_CASE=PascalCase` or `rename_fields = "PascalCase"`. The filter members of
one alternative apply to one link row: `{TargetKind: {eq: "person"}, TargetId: {inList: ["a"]}}`
matches a parent with a person link `a`, not a parent with a person link and a device `a`.
Omitting the member applies no filter. An empty list matches no parents. Each alternative is a typed target
Where input; `and`, `or`, `not`, complete composite relation keys, and nested opted-in
collections compose normally. Values are SQL binds, never interpolated SQL.

Generated list, keyset/scan and aggregate roots resolve target entity and referenced
field authority and intersect target read visibility inside a correlated `EXISTS`.
This happens before paging and counts. For many-to-many data, declare a collection
of link entities and an opted-in collection from each link to its target; both link
and target row policies then apply inside their respective `EXISTS`. A denied target
has the same membership effect as an absent target, including under negation.

This static API does not reuse runtime schema handles or runtime `RelationFilter`
grants. It requires `ReadVisibility::Complete` or `Unrestricted` for every traversed
entity; residual row authorization, conditional relations, relation field policies,
and spatial filter combinations are refused. Filters are limited to eight levels,
128 nodes and 512 binds per related predicate. Context-free repository helpers
reject unprepared relation predicates. Nested relation resolvers do not prepare
these predicates; the supported entry points are generated roots. Semantic field
metadata continues to describe the selectable relationship; it does not advertise
these predicates as scalar filter operators.

Filtered keyset cursors bind caller-visible typed filter input, excluding private
SQL visibility parameters. Authorization is still evaluated on each request. Restart
pagination when filters change or when upgrading from a version that issued unbound
filtered cursors. No data migration is needed.

Related-row filters are read-only. Bulk updates and deletes (including bounded repository
and `MutationContext` operations) reject relation filters anywhere under `and`, `or`,
or `not` with `invalid_input` before writing. Select authorized rows through a read
first and use supported key-based mutations when needed. No data migration is needed.

## ORM-driven dependent deletes

Available since ORM/macros 0.97.0.

A declared `on_delete = "cascade"` or `"set_null"` normally executes inside the
database: dependent mutation hooks, Changed subscribers, search maintenance,
managed versions and change propagation do not run. Prefer a declared delete
policy with the following opt-in when those effects matter.

Declare `#[graphql_entity(dependent_deletes, ...)]` on each participating entity
and supply schema/request data:

```rust,ignore
let dependents = StaticDependentDeletes::<SqliteBackend>::new(
    RuntimeDependentLimits::new(256, 8)?,
).register::<Parent>()?.register::<Child>()?;
let schema = schema_builder(database).data(dependents).finish();
```

**Every declared deleting ancestor must opt in.** For an opted-in entity's
declared `cascade` or `set_null` relation, the generated compile-time assertion
requires the parent to implement `StaticDeleteEntity` for the same backend when
the relation is non-`multiple`, or is `multiple` with `emit_fk = true`.
Non-`multiple` relations require it even with `emit_fk = false`. This works
across crate boundaries. Enable `dependent_deletes` and
writable generated operations on the parent; `restrict` relations need no such
assertion.

**Foreign keys that exist only in the database cannot be checked at compile
time.** An opted-out parent deletes or set-nulls those children physically,
with no dependent hooks or Changed events, even when the child is opted in and
registered. Opt the parent in too; an unknown/unmodeled dependency then refuses
planning. Audit other GraphQL write aliases and trusted repository/raw-SQL
surfaces, which the incremental registry cannot intercept.

Refusal versus success inherently reveals whether the requested root has
dependents the caller cannot write. Refusals disclose neither identities nor
counts, but the required atomic refusal cannot conceal that binary outcome.

The registry is mandatory for opted-in single-row GraphQL deletes. The exact
Rust root entity must be registered; a different entity/view on the same physical
table cannot supply its policies, hooks, assurance or event type. A registry
supports one writer type per physical table; multiple opted-in write aliases for
one table cannot share a registry. Bulk GraphQL
delete is omitted from those entities and their operation catalog so it cannot
bypass dependent authorization or limits. Explicit `delete_many` shape/policy
declarations must be removed before opting in. Repository deletes retain their
existing physical-FK behavior as a separate trusted Rust surface. Every dependent runs its direct generated GraphQL write
checks (scopes, assurance, entity/row/field policies), input hooks and mutation
hooks on the same transaction. Any denial refuses the entire delete with a
sanitized error. Assurance uses each dependent's own generated mutation name and
kind, including strict classification, rather than the initiating root field.
Root entity/row admission precedes graph locks; its direct not-found result and
version-conflict errors keep the direct mutation shape. Only dependent failures
are sanitized as `Dependent delete refused`. Limits count dependent rows, excluding the requested parent,
and relation hops. Planning locks precede all writes; cycles and unknown external
dependents refuse. Set-nulls run first and deletes run leaf-first; Changed events
are emitted only after commit. Physical FK actions remain as a backstop.

This release supports SQLite/PostgreSQL, single-column primary keys and FKs
referencing those primary keys. Composite-key and MSSQL opt-ins fail compilation. Both direct `delete` and
`update` mutation shapes must be enabled; read-only and append-only entities
cannot opt in.
Non-primary-key references refuse at planning. Existing `notify_with` callbacks run after commit with their GraphQL context. PostgreSQL row security is set
locally to fail rather than silently hide dependent rows; roles affected by RLS
therefore refuse, and no bypass authority is granted. No DDL/data migration is
needed and opt-out SQL is unchanged.

PostgreSQL fences the registered tables with `SHARE ROW EXCLUSIVE` locks before
catalog discovery and transaction-local auth settings, preventing concurrent FK
DDL from introducing unplanned physical actions. This follows [PostgreSQL’s lock-before-query guidance](https://www.postgresql.org/docs/17/sql-lock.html).
Register only the participating graph to limit contention. SQLite uses its immediate write transaction. Registry
tables must exist in the introspected schema with portable managed identifiers;
temporary-table shadowing and PostgreSQL search-path fallbacks refuse. Authority
is checked again immediately before SQL after earlier hooks, without repeating
input transforms or mutation hooks.

FK comparisons must agree with physical FK enforcement. SQLite requires matching
parent/child affinities and implicit BINARY collation. `pragma_table_xinfo` omits
collations, so any `COLLATE` token anywhere in registered table SQL conservatively
refuses, including explicit BINARY and tokens in comments or quoted identifiers.
PostgreSQL requires identical declared types/type modifiers and the same
deterministic collation on both columns when collatable. Nondeterministic ICU
collations refuse. Extension/domain key types (including citext) and blank-padded
character keys also refuse: equality against a bound value can differ from the
FK's equality even when both columns have identical declared types.
Planning and every full catalogue revalidation verify these comparison semantics
under the schema/write fences. No schema is rewritten automatically.

**Inside dependent checks, `ctx.field()` still describes the initiating root,
not the dependent operation.** Library auth,
scope templates and native auth use request data and explicit generated
entity/argument identities; dependent assurance uses an explicit coordinate.
Policy callbacks receive the dependent entity/row/field, input hooks receive
`WriteInputContext::entity_name`, and mutation hooks receive `MutationEvent`
metadata/action. Hook and policy authors must use the explicit identity supplied
by their callback API (entity/row/field, input-context entity, mutation-event
entity/action, or assurance policy/coordinate) to identify and authorize the
write. Do not use `ctx.field()` as the dependent operation identity; it is only
initiating-selection provenance. Notifications retain
the initiating context after commit.

Unmodeled database triggers on registered tables refuse planning, including
SQLite temporary triggers. A trigger can insert a new referencer inside a delete
statement, leaving a physical cascade to change a row the ORM never authorized
or counted. Use explicitly authorized ORM mutation hooks for such behavior;
referencers covered by the original FK plan are checked before each delete.
PostgreSQL's native
FK/unique/exclusion constraint triggers remain supported.

PostgreSQL only supports ordinary standalone heap tables: inheritance,
partitions, rewrite rules, views and foreign tables refuse. Before every prepared
write (delete or set-null), after all preparation hooks, and again before commit,
the same pinned transaction reruns **all** planning catalogue checks. This includes
triggers, physical FK validity, hidden incoming FKs, RLS visibility, search-path/
temporary shadowing, relation kinds and FK comparison semantics. Existing
PostgreSQL relation locks and SQLite `BEGIN IMMEDIATE` remain held.

The comparison contract is conservative: retain the planning-time
`OwnedSchemaModel` and require structural equality (`PartialEq`) with a freshly
introspected model. No lossy hash is used. This includes all introspected tables
(including internal tables), columns, keys, indexes, checks, FK constraint names,
ordered column pairs and delete policies, search metadata and extensions.
It excludes rows, catalogue OIDs and unmodeled DDL such as function bodies.
Introspection order is retained; even a harmless change in that order can refuse.
Validation is mandatory in addition to snapshot equality: triggers, hidden
FKs, inheritance/rules, shadowing and comparison semantics are not all represented
by that model. Even an unrelated modeled schema change conservatively refuses;
no changed graph is replanned or authorized implicitly. Row-referencer checks
continue using the verified original FK plan before every delete.

**Keep DDL outside dependent-delete hooks.** Hook DDL is not a supported migration
mechanism. Invalidating changes now return only `Dependent delete refused` and
roll back the transaction, including rows, transactional DDL and queued events.
Revalidation before each write catches After-hook changes between writes; the
final check also catches the last write's After hook. Native PostgreSQL
FK/unique/exclusion constraint triggers remain supported. Row/depth limits,
direct dependent authorization and after-commit events are unchanged.

The root's Before hook runs before dependents are authorized, so a refused
cascade may already have produced external hook side effects, as with a direct
delete whose SQL later fails; defer external work until after commit.
