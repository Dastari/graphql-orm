---
title: Owned runtime migration targets
kind: reference
status: active
owner: graphql-orm-maintainers
last_reviewed: 2026-10-31
review_by: 2027-02-01
supersedes: []
---

# Owned runtime migration targets

ORM/macros 0.40.0 (unreleased) adds migration targets from the existing validated runtime
schema on SQLite and PostgreSQL. These APIs are separate from schema activation,
catalog persistence, public revision selection, authorization policy and transport,
which remain host responsibilities. Dynamic GraphQL and runtime record mutations
are later capabilities. No feature beyond the selected database backend is required.

The optional default-off [owned planning replay](owned-planning-replay.md)
capability can separately retain complete sensitive planning evidence and verify
it offline. Ordinary planning requires no replay feature or consent token.

Collections with search get managed search storage, readiness and a resumable backfill through
`apply_runtime_migration` and `backfill_runtime_search`; see [runtime search](runtime-search.md).

## Public host flow

```rust,ignore
use graphql_orm::graphql::orm::*;

let schema = std::sync::Arc::new(catalog_definition.validate()?);
let target = schema.physical_schema::<SqliteBackend>(RuntimeMigrationLimits::default())?
    .with_static_entities(&[HostJournal::metadata()])?;
let ownership = ManagedTableSet::new([
    "notes".to_owned(), "host_journal".to_owned(),
])?;
let manager = database.schema();
let plan = manager.plan_owned_migration(
    "schema-42", "reviewed notes target", &target, &ownership, PlanOptions::strict(),
).await?;
for step in plan.steps() {
    inspect(step.table_name(), step.risk(), step.reason());
}
inspect_sql(plan.statements());
// Separate explicit host decision; ordinary destructive/additive guards still apply.
let report = manager.apply_owned_migration(&plan, ApplyOptions {
    additive_only: true,
    expected_current_schema_hash: Some(plan.source_schema_hash().to_owned()),
    ..Default::default()
}).await?;
assert!(!report.dry_run);
```

The compiled [disposable host example](../../../crates/graphql-orm/examples/runtime_owned_migration.rs)
uses an application-generated UUID key, previews by default and applies only when
invoked with `--apply`:

```sh
cargo run -p graphql-orm --no-default-features --features sqlite \
  --example runtime_owned_migration
cargo run -p graphql-orm --no-default-features --features sqlite \
  --example runtime_owned_migration -- --apply
```

Both commands use an in-memory database owned by that process. PostgreSQL host
code selects `PostgresBackend` and a PostgreSQL `Database`; regression tests use
labelled disposable containers, never an ambient application connection.

## One canonical physical contract

`OwnedSchemaModel`, `OwnedTableModel`, and `IndexModel` own the same canonical
physical definitions as `SchemaModel`, `TableModel`, and `IndexDef`. Private
borrowed views adapt storage into one validation/hash/diff/classification/render
engine. Runtime conversion and owned live introspection never leak strings or
index arrays. Static compatibility adapters retain their existing static index
storage convention.

The legacy public `MigrationStep` remains an actual enum. Variant and glob imports,
qualified constructors, exhaustive matches, inferred values, existing struct
literals and function pointers remain valid. The external
[migration compatibility fixture](../../../crates/graphql-orm/tests/fixtures/migration-api-compatibility/src/lib.rs)
compiles these call sites without depending on implementation internals. Legacy
physical and plan hash formats are retained. Owned plan integrity additionally
binds version, description, complete live physical source hash, target hash and
explicit ownership. Hashes are drift detectors, not signatures or authorization.

Public collection/field names are diagnostic/query identities. Physical table and
column names determine DDL. Changing public names alone never plans physical
renames or record deletion. Equivalent representable static/owned targets use the same SQL/risk
semantics and replan to an empty step/statement list after application in either
origin direction. SQLite introspection respects primary-key member ordinals,
including a composite key whose order differs from column declaration order.

PostgreSQL introspection reports `TIMESTAMPTZ` as `timestamp with time zone`.
The shared static/owned planner treats these unmodified built-in spellings as
equivalent, including required/nullable fields with no default or
`CurrentTimestamp`. The stored metadata and hash algorithm retain their original
spellings. Timezone-free timestamps and precision changes remain distinct.
This comparison does not reinterpret storage or relax legacy DateTime default
conversion checks.

## PostgreSQL default alteration boundary

In 0.48.2, shared static/owned PostgreSQL plans execute supported real default
changes on existing columns: SET, replacement and DROP DEFAULT. A default-only
change does not reissue unchanged TYPE or nullability DDL. Actual type conversion
first detaches an attached old default and restores the desired expression
afterward. Equivalent built-in type aliases and reviewed TEXT literal deparse
spellings do not trigger default rewrites during a nullability-only alteration.
Existing rendering/quoting and physical/hash formats remain unchanged.

This changes future omitted-value inserts, not existing row values. Failed DDL
rolls back with history; successful supported changes should produce empty fresh
replans and permit explicit owned mutation certification. This is not a new
generic automatic postapply certification contract or support for every metadata
transition. Constraint-backed uniqueness/primary-key flags and spatial-only
metadata require separately supported operations; do not infer they are repaired
by default rendering.

Previously recorded ineffective default changes are not silently repaired or
history-rewritten. A recorded version with remaining planned work fails closed.
Use a fresh reviewed repair version, retain history and confirm physical default,
omitted-value behavior and replan. See [the migration guide](../../../MIGRATION.md#0481-to-0482-postgresql-default-alterations).

## Unsupported PostgreSQL column alterations

In 0.48.3, existing fallible managed planning/application rejects unsupported
changes to per-column primary-key or constraint-backed unique flags, and spatial
metadata changes with the same SQL type expression. Same-type uses the existing
case-insensitive comparison or exact `TIMESTAMPTZ`/`timestamp with time zone`
aliases. Direct/owned rejection precedes managed runtime/history preparation;
`allow_destructive` cannot bypass capability admission. Owned paths use
`InvalidPhysicalContract`; static managers use a fixed `Protocol` error. Legacy
staged/ABI planning may initialize an empty validated bookkeeping table while
reading versions, but admits the complete stage sequence before target DDL or
migration history rows.

Changed SQL type expressions retain the existing renderer path. This comparison
does not prove semantic type difference or `sql_type`/spatial metadata coherence:
whitespace, other aliases and incoherent host declarations remain outside this
bounded guard. Trusted direct `SchemaModel`/`OwnedSchemaModel` hosts own that
coherence; the runtime IR rejects all spatial metadata. The geometry positive
regression proves planning/rendering, not live conversion or target certification.
This adds no new DDL or automatic postapply contract.

PostgreSQL column uniqueness is introspected from unique constraints, not
standalone unique indexes. Explicit standalone unique index operations with
unchanged column flags remain supported and do not repair a flag alteration.
Low-level infallible diff/render/build functions remain structural previews, not
executable capability certificates. Trusted raw SQL does not gain this managed
preflight. For existing recorded ineffective work, retain history and use a fresh
reviewed supported repair; see [the migration guide](../../../MIGRATION.md#0482-to-0483-unsupported-postgresql-alterations-fail-closed).

## Ownership, composition and dependencies

`ManagedTableSet` is trusted host state. Its portable table identifiers are unique,
case-sensitive and exclude ORM-reserved infrastructure. Every target table must
belong to it. Keep deliberately removed tables in the set until their drop is
reviewed; dropping them is destructive. Removing a name from the set relinquishes
ownership and cannot authorize a drop. `PlanOptions::strict` includes all owned
live tables. `managed_tables_only` retains the legacy option's narrower behavior:
it ignores owned live tables absent from the target. Neither option includes
unowned live tables as drop candidates.

`with_static_entities` composes host system metadata, resolves relation target
labels against the complete physical target and rejects duplicate names or invalid
keys/FKs. Hosts can bind static relation metadata to stable physical table names
when the runtime's public type name may change. Ordinary static policy metadata
stays on the host entity declaration; this method does not create or relax policies.

Live introspection reads the full database schema used by the canonical backend
contract. Unowned incoming FKs are checked before permitting changes to referenced
owned definitions. Initial preservation checks are conservative: changes to a
referenced definition with an unowned incoming FK are rejected; an unchanged
definition can gain indexes. Compose host-owned system tables explicitly to plan
changes to the owned dependency graph together. No `CASCADE` DDL bypass is added.

Owned runtime validation supplements the legacy FK model with live capability
checks. `UnsupportedForeignKey` identifies the physical source table and SQLite
source column or PostgreSQL constraint in `subject`; `collection` is absent for
catalog sources that need not belong to the runtime schema. A modifying
`ON DELETE SET DEFAULT` is never classified as `Restrict` for a runtime dependency
certificate. Initial owned support accepts explicit delete `RESTRICT`, `CASCADE`
and `SET NULL`, default update `NO ACTION`, and non-deferrable constraints.
Delete `NO ACTION` is rejected because its constraint-check timing differs from
`RESTRICT`; nondefault update actions and any deferrable FK are also rejected.
The static physical model and static migration behavior remain unchanged.

Checks include relevant incoming sources from unowned/system/ORM tables. Unrelated
unsupported FKs outside the owned dependency graph do not block planning or change
those tables. SQLite reads action metadata from its FK PRAGMA and scans unquoted,
non-comment DDL words for deferral; if a relevant source table contains a deferrable
FK, it conservatively rejects that table. PostgreSQL reads `pg_constraint`, including
cross-schema incoming sources, and rejects cross-schema bindings, non-simple match
rules, unvalidated constraints and partial-column delete actions that the canonical
model cannot represent. SQLite physical names with case variants of owned names are
also rejected rather than losing dependency identity.

These checks run during read-only validation/planning and mutation-environment
certification, and again on the pinned apply transaction before target DDL/history
success. The legacy source hash omits reserved infrastructure tables and omitted FK
attributes, so that hash alone is insufficient for these checks. Unsupported FK
adapters or extended canonical FK semantics remain separate follow-ups; hosts may
surface this diagnostic in capability/admin previews.

After applying and replanning to no-op, hosts can obtain a
`RuntimeMutationEnvironment` through `runtime_mutation_environment(Arc<ValidatedRuntimeSchema>,
&target, &ownership)`. It verifies that the schema matches the live composed
physical target and records incoming ordered FK bindings/actions from all physical
sources, including system and ORM infrastructure tables absent from the runtime
IR. This immutable environment is a physical dependency certificate for later
runtime writes, not another schema IR or an authorization grant. Hosts must fence
external DDL and revalidate after drift. The host's complete public/policy revision
remains distinct from structural ORM fingerprints; validate policy-only revision
changes before future mutations.

## Read-only planning and guarded application

`validate_owned_schema` and `plan_owned_migration` only read catalog state. They do
not create migration history, clean SQLite rewrite tables, apply SQL or reconcile
RLS. Capability, target bounds, ownership, policy and unsupported preservation
checks produce structured diagnostics where applicable.

`apply_owned_migration` accepts an immutable plan under `SchemaPolicy::Managed`.
It enforces backend/integrity/ownership binding, `expected_current_schema_hash`,
`additive_only`, and explicit `allow_destructive`. `dry_run` performs no I/O.
Owned plans always require their pinned baseline: `require_clean_schema = false`
does not weaken this binding. A changed live physical source requires a new plan.

Application rechecks the baseline on the pinned transaction before DDL. SQLite
uses `BEGIN IMMEDIATE`; controlled rebuilds check FKs before commit and restore
connection state. However the migration ends, also when it is cancelled or times out
waiting for another writer, FK enforcement is restored before the connection returns to
the pool, which retains a one-connection in-memory database. A connection that cannot be
restored is closed. PostgreSQL uses a cooperative
migration advisory lock plus locks on existing owned tables. Hosts must coordinate
DDL issued outside ORM migration execution. DDL and the successful history row
commit together. A recorded version is an already-applied success only after a
fresh no-op replan; nonempty reuse is rejected. Database commit errors remain
errors; do not blindly retry an ambiguous outcome.

An owned SQLite plan whose only step drops one column uses native `DROP COLUMN`.
Planning checks for dependencies against an empty copy of the live catalog and
reports a detected dependency as `InvalidPhysicalContract`. Apply repeats the
check under `BEGIN IMMEDIATE` and verifies the retained catalog after the drop.
Unrelated indexes and incoming foreign keys can remain in place. Plans with
additional steps retain the rebuild restrictions. Since SQLite exposes only
the current connection's TEMP schema, run migrations with no TEMP objects on
other connections or use a dedicated migration connection with other connections closed.

Owned apply never invokes RLS reconciliation with an empty target. PostgreSQL RLS
flags, policies, table ownership/grants, host helper functions and unrelated tables
remain intact. Removal/type changes on existing RLS-protected definitions are
rejected when preservation cannot be established. SQLite controlled rebuilds
reject host triggers, view preservation cases and reserved temporary-name collisions
instead of running the legacy global stale-table cleanup. Managed expression,
non-default-collation and unsupported partial indexes are rejected instead of
losing semantics through catalog interpretation. PostgreSQL index INCLUDE members,
non-default operator classes/null ordering/storage options and unsupported methods
are also rejected. SQLite plans that would drop an existing shared retention
context are rejected to preserve infrastructure serving other tables. A new
`retention_purge` collection shares the ORM's own context, and is rejected with
`OwnershipMismatch` if any other object has that name. New append-only collections
[only create objects](schema-management.md#new-append-only-tables-on-sqlite), so a
taken trigger name fails the apply. SQLite maintenance checks trigger ownership
inside the transaction. A new PostgreSQL collection reserves its append-only
function with `CREATE FUNCTION`, so a collision rolls back the migration.

## Scalar/default and capability limits

Mapping preserves boolean, signed 64-bit integer, finite float, string, UUID, JSON,
bytes and UTC datetime logical storage, ordered keys, unique/index definitions,
relations/delete actions, append-only and retention semantics. An application-
generated UUID has no database identity/default expression. Generated non-UUID
fields need a supported default; otherwise `UnsupportedGeneration` identifies the
collection/member. Literal defaults must retain their validated type semantics.
Integer `CurrentTimestamp` uses backend epoch seconds. SQLite datetime defaults
emit UTC RFC 3339 with six fractional digits (`strftime` has millisecond resolution,
so the final three are zero); PostgreSQL uses its native timestamp default. SQL
NULL and JSON null semantics remain those of the runtime record API.

PostgreSQL TEXT string defaults compare complete quoted literals with the same
literal deparsed with `::text`, including doubled quotes, Unicode and the
deparser's E-string backslash/quote escaping. Cast-looking text inside a literal
is data. This comparison does not rewrite the target, introspected expression,
physical/plan hashes or history; genuinely different literals and unsupported
casts/expressions remain distinct. Runtime literal SQL assumes PostgreSQL's
standard string mode (`standard_conforming_strings=on`); nonstandard session
escape modes are not newly supported. SQLite default behavior is unchanged.

### Typed literal defaults (0.55.0)

The physical target renders [typed literal defaults](runtime-schema-ir.md#typed-literal-defaults)
as constants:

| Kind | SQLite | PostgreSQL |
| --- | --- | --- |
| boolean, integer, float | bare literal, unchanged | bare literal, unchanged |
| string, uuid | quoted, unchanged | quoted, unchanged |
| json | `'<canonical text>'` | `'<canonical text>'::jsonb` |
| bytes | `X'<HEX>'` | `'\x<hex>'::bytea` |
| datetime | `'<canonical UTC text>'`, the same text runtime writes store | `'<canonical UTC text>'::timestamptz` |

PostgreSQL deparses many constants differently from the target text: `'…'::uuid`,
`'-1'::integer`, `'2147483648'::bigint`, `'-9223372036854775808'::numeric`, `'-1.5'::numeric`,
normalized `jsonb` text, `'\x…'::bytea` and `timestamptz` text in the session time zone. The
owned/runtime planner therefore compares defaults with the **typed-literal profile**: for the
target column type it accepts exactly one bare numeric/boolean token or one complete quoted
literal with at most one allowed cast, and compares the two constants by value — `i64` for
integer types, finite `f64` (negative zero equal to zero) for floating types, UUID value, JSON
structure, decoded bytes and timestamptz instant, including offsets with seconds such as
historical LMT zones. Anything else, including session-dependent output (`DateStyle` other than
ISO, `bytea_output=escape`, `standard_conforming_strings=off`), is not equivalent and fails
closed as a planned `AlterColumn` or a certification `BaselineMismatch`. ORM sessions use the
driver's UTC/ISO session settings, so a database-level time zone does not affect certification.

The profile changes only whether a column differs. Target rendering, introspected text,
physical/plan hashes and statement rendering are unchanged. It applies to
`plan_owned_migration`, `validate_owned_schema`, `runtime_mutation_environment` and owned apply
rechecks. Static `SchemaManager` planning and the `graphql-orm-owned-planning-8e1-*` replay
recipes keep the pinned 0.50.2 comparator byte-for-byte; plans captured with a replay witness
recheck with that pinned profile at apply time. A plan that previously contained a perpetual
default-only `AlterColumn` for an equivalent constant now plans nothing; such a plan could never
certify, and recorded history is not rewritten.

For schemas whose defaults use only earlier kinds and values (string, boolean, small positive
integer, float, `CurrentTimestamp`), the release keeps golden tests captured at 0.50.2 on both
backends: serialized schemas, canonical bytes, fingerprints, physical hashes, plans, plan hashes,
live replans after apply, certified baselines and SDL are byte-identical.

Static-to-runtime conversion rejects legacy epoch-second defaults on fields
marked DateTime with a scoped `RuntimeSchemaDiagnosticCode::UnsupportedDefault`.
The diagnostic identifies the collection and field and explains the incompatible
storage semantic. In particular, SQLite `#[date_field] created_at: String` keeps
its existing static `unixepoch()` default; it is never reinterpreted as RFC3339.
Supported Integer timestamp fields keep epoch-second defaults. For representable
static datetime declarations, use an explicitly compatible default or suppress
the legacy implicit default with `#[graphql_orm(default = false)]`. Suppression
changes that declaration's target and is not an automatic existing-data migration.
A legacy datetime adapter remains a separate follow-up.

`RuntimeMigrationLimits` bounds collections, per-table fields/indexes/relations,
key arity, default bytes, total target bytes and rendered plan steps/statements/bytes.
Custom limits remain attached to the owned target through composition and planning.
Default bounds are 512 tables, 256 fields, 128 indexes/relations, 32 key members,
64 KiB per default, 8 MiB per target/plan, 16,384 steps and 32,768 statements.

MSSQL and unknown backend capabilities reject runtime migration conversion,
planning and apply before connection acquisition. Existing static APIs and MSSQL
read/write/schema-policy contracts remain unchanged. Unsupported runtime IR
semantics continue to be rejected by its existing validator/conversion; do not
substitute arbitrary SQL fragments. The dependency environment does not implement
record writes, cascade mutations, catalog activation or durable event replay.

### Exact decimals (0.56.0)

[Decimal fields](runtime-schema-ir.md#exact-decimals) target `INTEGER_DECIMAL(p,s)` on
SQLite (INTEGER affinity, scaled `i64` mantissa) and `NUMERIC(p,s)` on PostgreSQL. Literal
defaults render as the scaled mantissa (`DEFAULT 1250`) and the canonical literal
(`DEFAULT 12.50`). PostgreSQL deparses `numeric` constants as `12.50` or `'-12.50'::numeric`;
owned planning compares them by value, so `AddColumn` with a decimal default applies,
replans as a no-op and certifies.

Because the definition is part of the declared type, a precision or scale change is a
detectable column-type change. Owned planning refuses it, and any change to or from a decimal
type, with `InvalidPhysicalContract` before any statement: a SQLite rebuild would copy scaled
mantissas unchanged (`12.50` would read as `1.250` at scale 3), and a PostgreSQL type change
rounds when the scale narrows. Certification of a changed definition fails. Add a new field and
copy values explicitly.

### Automatic timestamps (0.75.0)

An [automatic timestamp](runtime-schema-ir.md#automatic-timestamps) column targets the
same declared type and default as a `CurrentTimestamp` datetime field: `TEXT` with
`strftime('%Y-%m-%dT%H:%M:%f000Z', 'now')` on SQLite, `TIMESTAMPTZ` with
`CURRENT_TIMESTAMP` on PostgreSQL. The default is present even when the field's `default`
is `None`.

- **Adding the column to a table with rows** backfills every existing row with the clock
  value at apply time, also when it is `NOT NULL`. A backfilled `createdAt` is therefore the
  migration time, not the row's real creation time; copy a known value explicitly if it
  matters. PostgreSQL evaluates the default in
  `ADD COLUMN`. SQLite refuses `ADD COLUMN` with a non-constant default, so owned SQLite
  plans now apply such an `AddColumn` as the controlled table rebuild that column
  alterations already use. The copy omits the new column, so its default fills it. This
  rebuild runs with foreign keys suspended outside the migration transaction and checks
  them afterwards (`PRAGMA foreign_key_check`), so rows that reference the rebuilt table are
  kept and are not cascaded or nulled. This also fixes adding a plain `CurrentTimestamp`
  datetime column, or any other non-constant default, to an existing SQLite table, which failed before with "Cannot add a
  column with non-constant default". Constant defaults still use `ADD COLUMN`. A fresh
  replan is a no-op and `runtime_mutation_environment` certifies the result on both
  backends. The public single-step renderer `render_migration_step` cannot rebuild a table,
  so for such a step on SQLite it emits a `-- sqlite requires table rebuild …` marker (as it
  already does for column drops and alterations) instead of DDL SQLite would refuse.
- **Switching the flag on an existing column** is a catalog-only identity change when the
  column already has a `CurrentTimestamp` default (and the same type and nullability): the
  plan is empty. Otherwise the plan contains the default change, an `AlterColumn` (`SET
  DEFAULT` on PostgreSQL, a table rebuild on SQLite). Existing values are kept: switching the
  flag on never backfills, so a nullable column keeps its old NULLs (an `OnCreate` column
  keeps them for good; an `OnCreateAndUpdate` column until the row is next updated).
  Backfill them explicitly if readers expect a value. Turning the flag
  off removes the effective default unless `default: CurrentTimestamp` stays declared.

### Actor stamps (0.81.0)

An [actor stamp](runtime-schema-ir.md#actor-stamps) column is the plain nullable `uuid` or
`string` column of the same field without the flag: same type, nullable, no default. The
flag never changes the physical target.

- **Adding the column to a table with rows** is an ordinary nullable `AddColumn` (`ALTER
  TABLE … ADD COLUMN` on both backends). Existing rows keep SQL NULL; nothing is backfilled,
  because the ORM cannot know who created them. Fill them explicitly if readers expect a
  value. Later runtime creates write the grant's actor.
- **Switching the flag on or off on an existing column** is a catalog-only identity change:
  the plan is empty and existing values are kept. Only the fingerprint and the write rules
  change.
- **Backup and restore** copy stored column values; a restore never restamps them.

## Released repository capability compatibility

Owned migration targets retain the released repository host-managed timestamp
annotation as an ordinary Integer field. Per-field host management changes no
physical default, column name or unit. Static-to-runtime conversion retains
explicit Integer defaults and supported epoch-second Integer defaults; it does
not infer millisecond DateTime storage. No-op replanning on SQLite/PostgreSQL
covers conversion of these released declarations. Legacy epoch-second DateTime
default rejection remains unchanged.

The independent runtime string predicate/binding fix is reviewed separately;
this migration slice does not implement runtime record writes or dynamic GraphQL.
The current static transaction cancellation limitation is unchanged. B remains
gated on a committed, reviewed A predecessor and supplies its stronger runtime
operation/hook poisoning guarantee separately.

Local owned backend lanes include the runtime migration, incoming-FK, baseline,
DDL/history rollback and static compatibility suites. Run them sequentially with
bounded Cargo jobs; they refuse ambient application database URLs:

```sh
CARGO_BUILD_JOBS=2 scripts/run-owned-database-lanes.sh sqlite
CARGO_BUILD_JOBS=2 scripts/run-owned-database-lanes.sh postgres
```

The existing CI/release workflow definitions also select PostgreSQL migration
execution, legacy external imports and MSSQL pre-I/O rejection for future owner
runs. Their configuration does not authorize a workflow dispatch or release.
