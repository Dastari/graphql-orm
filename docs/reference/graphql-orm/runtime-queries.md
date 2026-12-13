---
title: "Runtime select, filter, order, and keyset reads"
kind: reference
status: active
owner: graphql-orm-maintainers
last_reviewed: 2026-12-12
review_by: 2027-02-01
supersedes: []
---

# Runtime select, filter, order, and keyset reads

Version 0.12 adds a bounded read executor for collections that exist only in a
validated `RuntimeSchema`. It builds on the runtime record boundary and does
not require a compiled entity, SQL, column-name strings, driver rows, or a
backend pool in host query code.

## Trust boundary

Only `ValidatedRuntimeSchema` constructs executable predicates, orders, and
requests. Every component carries the schema fingerprint and stable collection
and field IDs. Construction rejects stale or cross-collection handles,
non-filterable/non-sortable fields, wrong value kinds, duplicate order terms,
empty or oversized projections, and resource-limit breaches. Physical
identifiers come only from validated handle state and are quoted by the backend
dialect. Runtime values are always bound parameters.

Hosts must authorize projected, filterable, and sortable fields. graphql-orm
provides structural predicate composition but does not invent product policy.
Compile application and authorization filters separately, combine them with
`runtime_and`, and then execute. `DbAuthContext` may additionally be passed to
`Database::execute_runtime_read` for PostgreSQL transaction-local RLS context;
it does not replace a required structural policy.

## Example

```rust,no_run
# use graphql_orm::graphql::orm::*;
# async fn example<B>(database: &graphql_orm::db::Database<B>, schema: &ValidatedRuntimeSchema) -> Result<(), RuntimeQueryError>
# where B: OrmBackend + RuntimeRowDecoder {
let limits = RuntimeQueryLimits::default();
let customers = schema.resolve_collection(&CollectionId::new("customers").unwrap())?;
let id = schema.resolve_field(&customers, &FieldId::new("customer_id").unwrap())?;
let status = schema.resolve_field(&customers, &FieldId::new("status").unwrap())?;
let projection = schema.resolve_projection(&customers, &[id.clone(), status.clone()])?;

let application_filter = schema.runtime_compare(
    &customers,
    &status,
    RuntimeScalarOperator::Eq,
    RuntimeValue::String("active".to_string()),
    limits,
)?;
let predicate = schema.runtime_and(&customers, vec![application_filter], limits)?;
let order = schema.runtime_order(
    &customers,
    Some(vec![RuntimeOrderInput {
        field: status,
        direction: RuntimeOrderDirection::Asc,
        nulls: RuntimeNullPlacement::Last,
    }]),
    limits,
)?;
let request = schema.runtime_read_request(
    &customers,
    &projection,
    Some(predicate),
    order,
    RuntimePageRequest::first(25, None),
    true,
    limits,
)?;
let connection = database.execute_runtime_read(&request, None).await?;
let next = connection.page_info.end_cursor.clone();
let total = connection.total_count;
# let _ = (next, total); Ok(()) }
```

Only a `nullable` field is ordered with explicit null placement, so an index can
supply an order of non-nullable fields. The live columns must enforce the
constraint; see
[Indexes for keyset orders](pagination-migration.md#indexes-for-keyset-orders).

The same calls work with SQLite and PostgreSQL. MSSQL returns
`unsupported_backend` before I/O because its exact runtime row decoder remains
unsupported; static MSSQL reads are unchanged.

## Checked complete-key reads

Version 0.49 adds `ValidatedRuntimeSchema::runtime_key_read_request` and
`Database::execute_runtime_key_read` for an owned schema with complete identity.
Select `sqlite` or `postgres`; `runtime-graphql` and a direct async-graphql
consumer dependency are not required. Construct `RuntimeKey` using `runtime_key`,
resolve an exact nonempty projection, and supply an explicit required
`RuntimePredicate`. An optional additional filter intersects the key and required
restriction in SQL. Keys may be nonfilterable and nonsortable; identity does not
grant public Filter permission. Required/optional predicates keep ordinary
filterability checks.

The constructor checks complete non-null typed keys, declared member ordering,
schema/collection coherence, projection handles and the supplied query budgets.
Predicates built under looser limits are rechecked, including list size. Node,
depth and bind bounds include internal identity/conjunctions. Hosts retain
input byte-budget responsibility; `RuntimeQueryLimits` adds no byte-limit field.
Projection is exact: key/tenant columns are not silently returned. One SELECT
combines every key member and restriction, fetching at most two rows; duplicate
physical identities return `unexpected_multiplicity` before any record release.
Paging/cursor knobs are unused and cannot reduce detection to one row. Missing
and policy-hidden records both return `Ok(None)`.

The immutable Send+Sync request owns checked values and its key's retained schema
reference, with no principal or GraphQL-context borrow. Fingerprints reject
mixed/stale handles at construction. They cannot reveal the host's later active
catalog revision: before each sensitive call, reauthorize and rebuild against
the current trusted schema. The executor uses existing backend auth-context/native
RLS and row decoding. SQLite/PostgreSQL are supported; MSSQL returns
`unsupported_backend` before I/O. No write, journal, retry or stronger transactional
snapshot is added. Cancellation inherits existing read/connection cleanup.

The new nonexhaustive `RuntimeKeyReadErrorCode` has `invalid_handle`, `invalid_key`,
`invalid_predicate`, `invalid_projection`, `limit_exceeded`, `unsupported_backend`,
`unexpected_multiplicity` and `backend_failure`. Public Debug/Display redact SQL,
values and backend detail; standard error sources are for trusted logs only.
Existing error enums and record codecs are unchanged.

This is a low-level structural read, not a static entity/field/row-policy wrapper.
Authenticate and validate current authority, exact projected fields and key-read
intent first, then supply a required row restriction and coherent database auth.
Do not authorize a filter solely from `referenced_fields`: folded predicates do
not retain complete original intent. The [host-neutral example](../../../crates/graphql-orm/examples/runtime_key_read.rs)
accepts no optional caller filter and denies absent authority before protected
I/O. Hosts adding filters must authorize original intent before constructing
predicates. For reusable caller filters, follow the separately checked
[original intent and offline matching contract](#checked-original-intent-and-offline-matching).

### Transactional locked point reads

Use `MutationContext::execute_runtime_key_read_locked(&request, mode)` in a
`RuntimeWriteAuthority` callback to inspect a referenced row. The read uses the
pinned write transaction, sees its uncommitted writes and keeps its
database-visible authorization context, including PostgreSQL RLS. The host
authorizes collection access, the exact projection and original filter intent
for the current caller, then supplies the caller's required row predicate.
These are the same authorization inputs as pool-level runtime point reads.
The optional filter further restricts the rows the required predicate admits.

`MutationContext::execute_runtime_key_exists_locked(&request, mode)` uses the same
checked request and reports whether it matched one visible row. Both methods
detect duplicate matches. The existence check selects a constant and skips
field decoding. Both support checked relation predicates and their target
grants within the request's predicate budgets.

| Mode | PostgreSQL | SQL Server | SQLite |
| --- | --- | --- | --- |
| `None` | Transaction isolation | Transaction isolation | Transaction isolation |
| `ForKeyShare` | `FOR KEY SHARE` | `HOLDLOCK, ROWLOCK` | Immediate write transaction |
| `ForShare` | `FOR SHARE` | `HOLDLOCK, ROWLOCK` | Immediate write transaction |
| `ForUpdate` | `FOR UPDATE` | `UPDLOCK, HOLDLOCK, ROWLOCK` | Immediate write transaction |

SQLite requires `TransactionMode::StateMachine` for the three locking modes.
Its immediate transaction excludes other writers at the database level. SQL
Server uses held shared locks for both share modes and can take key-range locks.
PostgreSQL requires `UPDATE` privilege on at least one column for a locking
`SELECT`, and when row-level security (RLS) is enabled PostgreSQL enforces the
`USING` clause of the table's `UPDATE` policy in addition to its `SELECT`
policies. A reader allowed to select a row but denied by the `UPDATE` policy
receives `None` (or `false` for existence checks), failing closed. Use
`ForShare` if a concurrent update to a non-key column could invalidate the
decision. Locks apply to the point-read row until commit or rollback. When a
decision depends on several rows, issue a locked read for each one. Relation
predicates filter eligibility. A missing row on PostgreSQL has no row lock.
Hosts making decisions based on absence need the transaction's state-machine
isolation and retry contract.

SQL Server support here is scoped to transactional point reads. String
equality (`eq`, `ne`, `in`, `not_in`), relation correlation, and pattern
predicates (`contains`, `starts_with`, `ends_with`) collate both sides
explicitly as `Latin1_General_100_BIN2` with Unicode byte length to distinguish
case and space-padding ties regardless of the database's default collation
(including `_SC` and `_UTF8` collations). Relation correlation also compares
the source and target key columns directly so SQL Server can seek the target
index; if those two columns use different collations, SQL Server cannot compare
them and the read fails closed with `RuntimeKeyReadErrorCode::BackendFailure`,
so keep correlated key columns on one collation (an enforced foreign key
already requires this). String range comparisons (`lt`,
`lte`, `gt`, `gte`, `between`, including inside negations and relation
predicates) are refused on SQL Server with
`RuntimeKeyReadErrorCode::InvalidPredicate` before I/O because SQL Server
`BIN2` orders `nvarchar` by UTF-16 code unit rather than Unicode code point
(supplementary characters would sort differently from Rust, PostgreSQL `C`, and
SQLite `BINARY`). Pattern operands accept up to 8,000 UTF-16 code units and
exclude U+0000. SQL Server applies a ceiling of 2,000 bound parameters or the
request's lower limit.

## Operator and logical semantics

| Operator | Kinds |
| --- | --- |
| `runtime_is_null` | every kind |
| `eq`, `ne` | boolean, integer, finite float, string, UUID, bytes, datetime, decimal |
| `in`, `not_in` | the same eight scalar kinds |
| `lt`, `lte`, `gt`, `gte`, `between` | integer, finite float, datetime, string, decimal |
| `contains`, `starts_with`, `ends_with` | string, case-sensitive |
| JSON | `is_null` only |

Decimal operands must carry the field's exact `DecimalDef`; GraphQL input is
parsed for the field and rejected, never rounded, outside it. Operator names are enums, never host strings. Null literals are rejected by
value operators; use `runtime_is_null`. Lists cannot contain null and are
bounded. JSON equality is deferred because SQLite JSON text and PostgreSQL
JSONB do not share one proven numeric and object-key equality contract.

Empty `and` is true, empty `or` is false, `not` negates one child, empty `in`
is false, and empty `not_in` is true. A null SQL row does not satisfy scalar or
membership comparison; combine an explicit null predicate when it belongs in
the result.

String equality, range comparison, matching, and ordering are case-sensitive.
Order and range comparisons use SQLite `BINARY` and PostgreSQL `C` collation.
Pattern operators use backend functions and bind the whole literal, so `%`,
`_`, quotes, comments, placeholder-shaped text, control characters, and
Unicode remain data. Empty prefixes, suffixes and containment operands match
all non-null strings, including the empty string. A longer operand cannot match
a shorter value. SQL NULL remains unknown under NOT as well as direct comparison.
Embedded U+0000 is outside the portable text contract: PostgreSQL TEXT rejects
it and SQLite string-function length behavior differs. Locale case folding and Unicode normalization are not
claimed.

## Relation predicates

`runtime_relation_filter(collection, relation, quantifier, filter, target_grant, limits)`
builds a predicate on a relation's source collection that tests related rows of
its target collection through a correlated subquery. `RuntimeRelationQuantifier`
selects the form: `Is`/`IsNot` for to-one relations and `Some`/`None`/`Every` for
to-many relations. Any other combination is rejected with `unsupported_operator`.

| Quantifier | SQL |
| --- | --- |
| `Is`, `Some` | `EXISTS (… WHERE keys AND grant AND filter)` |
| `IsNot`, `None` | `NOT EXISTS (… WHERE keys AND grant AND filter)` |
| `Every` | `NOT EXISTS (… WHERE keys AND grant AND NOT ((filter) IS TRUE))` |

`filter` and `target_grant` are predicates of the target collection. The grant is
the target layer's host read restriction. It is always applied inside the
subquery, so a related row the grant hides never matches and behaves as absent:
`Is`/`Some` are false for it, `IsNot`/`None` true and `Every` vacuous. Under `Every`,
a related row whose filter is SQL NULL (unknown) counts as not matching. `None`
means every target row is visible. The node counts toward the shared node,
depth and bind budgets, including nested relation predicates. `referenced_fields()`
reports only the source correlation keys, and `has_relation_filters()` identifies
such predicates. `RuntimeFilterBuilder::relation` records the occurrence as
original intent (`RuntimeFilterIntentVisitor::relation`, default no-op). The
target filter's own intent belongs to the target layer's authorization. Offline
record matching (`prepare_match`) rejects relation predicates with
`unsupported_semantics`. SQLite and PostgreSQL render the same correlated
subquery, with aliased target tables and outer references qualified by table name.

## Ordering and cursors

Without explicit terms, the validated collection default order is used.
Missing primary-key fields are appended in declared order. Duplicate terms,
JSON order, unsortable keys, or an order that cannot become unique fail before
I/O. Null placement is explicit and reverses with direction for backward reads.

`RuntimePageRequest::first(size, after)` and `last(size, before)` share one
logical order. Sizes are positive and capped. Row queries fetch at most
`size + 1`; offset cursors are not accepted. Versioned `gormrq1` cursors bind
the schema fingerprint, collection stable ID, complete stable-field order
signature, directions, null placement, and typed values. Strict size, arity,
kind, and checksum checks reject malformed or corrupted cursors. The checksum
uses no secret: a caller of this host API can rewrite a cursor and recompute
it, which only moves the resume position. Cursors are integrity envelopes, not
authorization tokens or cryptographic secrets. Runtime GraphQL seals them with
the host's authenticated encryption by default.

A cursor carries the order values of its row. When they do not fit
`max_cursor_bytes` (16 KiB by default), usually because of one long stored
string sort key, runtime GraphQL refuses the page with `cursor_key_too_large`.
Host query and relation errors use the `CursorKeyTooLarge` enum variant,
and also expose `detail() == Some("cursor_key_too_large")`. Every row on the
page gets a cursor, so one
such row refuses each page that contains it in that order. Order by a bounded
field, or raise the limit.

Order fields absent from the output projection are selected only for cursor
construction. Returned `RuntimeRecord` nodes are narrowed back to the caller
projection, so hidden order fields remain `RuntimeFieldState::Unloaded`.

## Limits, count, and consistency

`RuntimeQueryLimits` bounds predicate depth/nodes, list values, total bind
parameters, order terms, projection fields, page size, cursor bytes, and cursor
value count. Hosts may choose smaller limits. `default_page_size` is a host
recommendation; request construction still requires an explicit positive size.

`total_count` is absent unless requested. Its query uses exactly the structural
filter and no page/order. PostgreSQL's authenticated row/count pair uses the
same backend transaction. Calls without an encompassing snapshot must not be
described as a durable count/page snapshot under concurrent writes.

## Backend mapping and compatibility

SQLite binds boolean, i64, finite f64, text, UUID canonical text, bytes, and UTC
microsecond datetime text. PostgreSQL binds native boolean, i64, f64, UUID, and
BYTEA; canonical datetime strings are explicitly cast to `TIMESTAMPTZ` at the
placeholder. Rows use the existing exact `RuntimeRowDecoder`.

No `OrmBackend`, `SqlValue`, `SelectQuery`, legacy/static cursor, generated
entity, or serialized runtime-schema API changed. Third-party backends remain
source-compatible and explicitly unsupported for runtime execution until they
provide exact runtime decoding on a supported dialect. Validated one-layer
relation batching is described in [Runtime relations](runtime-relations.md).
Relation predicates on parent collections, dynamic-schema aggregates beyond
exact count, dynamic GraphQL, runtime writes, and runtime migrations remain
deferred. Static generated entities use the separate
[typed grouped aggregate](typed-aggregates.md) API.

## PostgreSQL parameter identity and verification

At the complete-statement binding boundary, `PostgresBackend::normalize_sql`
preserves native `$n` identity (including repeats and out-of-order references).
Starting at 1 is idempotent; a positive start N shifts each native index by N−1.
Native scanning skips ordinary/escaped strings, quoted identifiers, PostgreSQL
dollar strings, line comments and nested block comments. Caller operands always
remain bound data; neither normalization nor runtime rendering inserts them into
SQL or safe diagnostics.

Anonymous placeholders rebase by occurrence. Mixed anonymous/native/foreign
forms retain their legacy occurrence rebasing and do not promise shared identity.
`SqlDialect::normalize_sql` intentionally retains occurrence rebasing for static
fragments, whose generated native labels can be arbitrary or restart inside
nested filters. Those fragments are composed before driver binding. No public
signature or static generated SDL/cursor format changes in 0.39.1.

The standalone [runtime string consumer](../../../crates/graphql-orm/tests/fixtures/repository-aggregate-consumer/examples/runtime_strings.rs)
uses schema-bound predicates, an independently bound visibility predicate,
private projection and bounded pages with total counts. It has no direct
async-graphql dependency or handwritten query SQL. Run it on owned SQLite:

```sh
CARGO_BUILD_JOBS=2 cargo run --manifest-path crates/graphql-orm/tests/fixtures/repository-aggregate-consumer/Cargo.toml --locked --no-default-features --features sqlite --example runtime_strings
CARGO_BUILD_JOBS=2 cargo test -p graphql-orm --locked --no-default-features --features sqlite --lib --test runtime_strings --test sqlite_runtime_queries --test runtime_record_contracts -- --skip runtime_records::
CARGO_BUILD_JOBS=2 cargo test -p graphql-orm --locked --no-default-features --features postgres --lib --test runtime_strings --test runtime_record_contracts -- --skip runtime_records:: --include-ignored --test-threads=1
CARGO_BUILD_JOBS=2 cargo test --manifest-path crates/graphql-orm/tests/fixtures/repository-aggregate-consumer/Cargo.toml --locked --no-default-features --features postgres --test runtime_strings -- --ignored --test-threads=1
```

PostgreSQL execution tests own a loopback Docker PostgreSQL 17 container and
verify its immutable container identity/ownership label before cleanup. SQLite
uses an exclusively owned in-memory pool and verifies it has no on-disk path
before closing it. Ambient application database URLs are refused. PostgreSQL
coverage includes a verified nonowner/NOBYPASSRLS role, current `DbAuthContext`,
authenticated pages/counts and absence of transaction-local identity leakage.
MSSQL evidence is compilation/rendering/capability rejection, not live execution.
Separate page requests still do not pin a snapshot under concurrent writes;
this correction changes no existing pagination or authorization guarantee.

## Checked original intent and offline matching

Version 0.50 adds `CheckedRuntimeFilter`, owned `RuntimeFilterBuilder`/private nodes,
value-free `RuntimeFilterIntentVisitor` and explicit-profile `RuntimeRecordMatcher`.
Core construction needs no GraphQL feature. `graphql::runtime::prepare_runtime_filter`
requires `runtime-graphql` and reuses canonical lowering rather than another parser.
All original Boolean grouping (including implicit object AND), field/operator
occurrences and null/empty entries remain available before optimized SQL folding.
The artifact does not authorize its own intent. Always visit and authorize the
entire tree before protected I/O or record disclosure; dependency lists alone
remain insufficient. See the [migration contract](../../../MIGRATION.md#0490-to-0500-checked-filter-intent-and-offline-matching)
for exact methods, limits, host prerequisites and compatibility.

The Value entry assumes prior coercion and duplicate-key validation. Existing
GraphQL parsing and JSON Variables maps can erase wire duplicates before schema
validation. No argument type or checked artifact proves that upstream validation
occurred, and no raw parser was added. Repeated occurrences in separate Boolean
children remain distinct and supported. Tests explicitly separate these cases.

Matching is SQL selection over a host-attested immutable RuntimeRecord, with
TRUE/FALSE/UNKNOWN and only TRUE selected. It validates every original dependency,
including fields folded out of empty membership, before any evaluation. Missing
fields, schema/collection mismatch, invalid kinds and unsupported semantics fail
safely. Neither short-circuit branches nor constant predicates skip preflight.

The conservative storage profiles are explicit host assertions. SQLite requires
String TEXT with BINARY UTF-8 comparisons; canonical booleans 0/1, exact i64 INTEGER,
finite REAL, bytes BLOB, lowercase UUID TEXT and canonical microsecond UTC TEXT.
PostgreSQL requires UTF-8/C String TEXT or proven VARCHAR, excluding CHAR/bpchar,
and native typed values. Date-time years 0001–9999 only, no leap seconds; control/NUL
strings and JSON offline operations are unsupported. MSSQL is unsupported. Row
decoding may normalize foreign physical storage, so logical kinds alone cannot
prove these premises. Literal string functions are exact and do not interpret
percent/underscore as wildcards; owned SQLite/PG conformance compares actual SQL
selected IDs with matches across empty/long/Unicode operands, NULL logic and
canonical scalar storage.

Offline matching proves no provenance, current principal/tenant policy or native
RLS. It cannot establish current SELECT visibility for a deleted image. Existing
deleted-preimage policy remains default-deny. The host-neutral example explicitly
authorizes all intent and requires host snapshot/profile premises.

## Emitted bind budgets

Since 0.50.1, ordinary row reads and optional total counts independently enforce
`RuntimeQueryLimits::max_bind_parameters` against emitted slots before database
I/O. Logical constructor bounds remain an early check. SQLite suffix comparisons
emit two slots; lexicographic cursor branches repeat prior equality values on
SQLite and PostgreSQL. Exceeding the cap returns existing `resource_limit` before
either query is submitted. SQL and cursor wire forms are unchanged.
