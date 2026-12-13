---
title: "PostgreSQL RLS"
kind: reference
status: active
owner: graphql-orm-maintainers
last_reviewed: 2026-12-13
review_by: 2027-02-01
supersedes: []
---

# PostgreSQL RLS

PostgreSQL support includes optional row-level security metadata for generated entities. RLS is a
database-level defense in depth. It does not replace GraphQL authorization: generated resolvers still
enforce their selected generated auth mode and still evaluate configured entity, row, and field
policies.

PostgreSQL client connections use SQLx's rustls stack. The `postgres` feature selects the `ring`
provider, which negotiates classical TLS key exchange only. The opt-in `postgres-hybrid-tls` feature
selects `aws-lc-rs` instead and offers hybrid post-quantum `X25519MLKEM768` first. It needs a matching
`ssl_groups` setting on PostgreSQL 18 or later. See
[Database client TLS and post-quantum key exchange](backends.md#database-client-tls-and-post-quantum-key-exchange).
If your application builds its own pool with `sslmode=verify-ca`, install a rustls provider at startup:
see [two rustls providers](backends.md#sslmodeverify-ca-with-two-rustls-providers).

## Entity Attribute

Enable RLS with one entity-level `#[graphql_rls(...)]` attribute:

```rust
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(backend = "postgres", table = "users", plural = "Users")]
#[graphql_rls(
    force = true,
    select(scope = "users.read", tenant = "tenant_id"),
    insert(scope = "users.write", tenant = "tenant_id", owner = "created_by"),
    update(scope = "users.write", tenant = "tenant_id", owner = "owner_id"),
    delete(predicate = "graphql_orm.has_scope('users.delete') AND owner_id = graphql_orm.current_user_id()")
)]
pub struct User {
    #[primary_key]
    pub id: String,
    pub tenant_id: String,
    pub owner_id: String,
}
```

Attribute presence enables table RLS. `force = true` is the default. `force = false` enables RLS
without `FORCE ROW LEVEL SECURITY`.

Supported operations are `select`, `insert`, `update`, and `delete`. If an operation has
`predicate`, that predicate is used exactly. Otherwise the generated predicate combines configured
conditions in deterministic order, each in parentheses, with `AND`:

- scope: `(graphql_orm.has_scope('<scope>'))`
- tenant: `(<tenant_column> = graphql_orm.current_tenant_id())`
- owner: `(<owner_column> = graphql_orm.current_user_id())`

`tenant` and `owner` must name a stored column of the entity exactly as declared (its field name,
or its `db_column`, quotes included); anything else is a compile error. The column is written as
the ORM's DDL writes it: a plain name bare, so PostgreSQL folds it to the same column, and exactly
one well-formed quoted identifier unchanged. Any other value is quoted in full as one identifier.

Entity, search document and trigger SQL render table paths as the ORM's own DDL and writes do:
plain non-reserved names stay unquoted and fold, so `table = "Docs"` secures `docs` and
`__graphql_orm_search_docs`, the tables the ORM writes.

If an operation has no predicate, scope, tenant, or owner, no policy is generated for that
operation, and the plan drops the policy graphql-orm generated for it earlier. Removing an
operation from `#[graphql_rls]` therefore removes its policy when the target is re-applied.
Empty `#[graphql_rls]` is valid: it enables and optionally forces RLS but creates no permissive
operation policies, so PostgreSQL denies rows by default. Mixing `predicate` with generated fields
on the same operation is a compile error.

Tenant and owner values are database column names. For non-text columns or advanced semantics, use a
custom predicate with explicit casts.

The helpers return `NULL` when the request carries no value, so a generated comparison is `NULL`
and the row is hidden. Custom predicates must keep that property. A shape that turns a missing
value into `true` opens the table to a request without a tenant or user, for example
`COALESCE(tenant_id = graphql_orm.current_tenant_id(), true)`,
`graphql_orm.current_tenant_id() IS NULL OR ...`, or a negative test such as
`owner_id IS DISTINCT FROM graphql_orm.current_user_id()`, which is true for every row when no user
is set. Compare with `=` and let `NULL` deny. Scope checks are exact string matches unless a custom predicate
implements different behavior. `graphql-orm` does not add a hardcoded admin or global bypass; model
that with custom predicates or broad application scopes.

PostgreSQL RLS helpers intentionally do not implement wildcard or hierarchical scope logic. Keep
hierarchical matching in the GraphQL/application policy layer and pass only exact scopes into RLS.

`#[graphql_rls]` is PostgreSQL-only. SQLite and MSSQL builds fail clearly when an entity opts into
RLS. In multi-backend builds, RLS entities must declare `backend = "postgres"`.

## Schema Management

`schema_roots!` emits:

```rust
graphql_orm_schema_target() -> SchemaTarget
```

Use this target for RLS-aware planning, validation, and application:

```rust
let target = graphql_orm_schema_target();

let report = database.schema().validate_target(&target).await?;
let plan = database
    .schema()
    .plan_schema_target("2026-06-29-rls", "enable RLS", &target)
    .await?;
database
    .schema()
    .apply_schema_target(&plan, ApplyOptions::default())
    .await?;
```

Policy behavior:

- `Managed`: create helper functions, enable/force RLS, and create deterministic named policies,
  including on the ORM-managed tables listed under [ORM-managed tables](#orm-managed-tables).
- `ValidateOnly`: validate table schema plus enabled/forced RLS flags and expected policies where feasible.
- `PlanOnly`: preview table and RLS SQL, but reject application.
- `ExternalReadOnly` and `ExternalWritable`: do not create, plan, or validate RLS policies.

The table-only APIs, including `SchemaModel`, `TableModel`, `plan_migration_to_entities`, and
`apply_migration`, remain unchanged. `build_rls_policy_plan` still renders entity tables only;
`plan_schema_target` uses `build_schema_target_rls_plan`, which also covers ORM-managed tables.

## Enforcement Validation

PostgreSQL skips every policy for a superuser or a `BYPASSRLS` role, and for the owner of a table
without `FORCE ROW LEVEL SECURITY` (`force = false`). For a target with RLS entities,
`validate_target` therefore reports `Error` diagnostics when the database handle's connection role
would not be subject to RLS: one diagnostic for a superuser or `BYPASSRLS` role, otherwise one per
RLS entity table, search document table or change journal where `row_security_active(table)` is
false. Run it, or the narrower startup check, with the runtime pool and refuse to serve on errors:

```rust
let diagnostics = database.schema().validate_rls_enforcement(&target).await?;
if diagnostics
    .iter()
    .any(|diagnostic| diagnostic.severity == SchemaDiagnosticSeverity::Error)
{
    return Err("runtime database role bypasses row-level security".into());
}
```

`validate_rls_enforcement` applies under every schema policy, including the external ones, and
returns nothing for targets without RLS entities. Validating with a superuser migration pool now
reports these errors; validate the schema owner's work with the runtime role instead.

## Drift Validation

For each RLS entity table and search document table, `validate_target` reads the table the plan's
SQL resolves its path to, so `audit.logs` and `public.audit_logs` are separate tables, and reports
an `Error` for:

- a table that does not resolve, RLS not enabled, or `FORCE` missing when the entity forces RLS;
- a declared policy that is missing, has another command (including `FOR ALL`), is
  `RESTRICTIVE`, or applies to roles other than `PUBLIC`;
- a `USING` or `WITH CHECK` expression that differs from the declared predicate;
- any other policy on the table, of any command. PostgreSQL ORs permissive policies together, so an
  extra one widens access. A graphql-orm policy for an operation that is no longer declared is
  dropped by re-applying the target;
- a missing RLS helper function in `graphql_orm`, or one whose body, result type, language,
  volatility, `SECURITY DEFINER`, `STRICT` or `SET` options differ from what the plan installs.

PostgreSQL stores policy expressions in its own form: it drops identifier quotes and adds casts and
parentheses, so `"tenant_id" = graphql_orm.current_tenant_id()` reads back as
`(tenant_id = graphql_orm.current_tenant_id())` and `status IN ('a', 'b')` as
`(status = ANY (ARRAY['a'::text, 'b'::text]))`. Validation therefore never compares the declared
text with `pg_policies`. It resolves each table by the path the plan's SQL uses, under the
validating session's `search_path`, as the runtime's own reads and writes resolve it. It then pins
`search_path` to `pg_catalog, pg_temp` for the rest of the transaction, has PostgreSQL parse both
the declared predicate and the live expression against the table as the `WHERE` clause of a
temporary view, and compares the two view definitions PostgreSQL renders. With only the catalog on
the path, every table, function, operator and type outside `pg_catalog` renders schema-qualified,
so the renderings agree only when both name the same objects and have the same structure as far as
PostgreSQL's deparser shows it. Neither the session's `search_path` nor a lookalike function or
operator in a writable schema can make them agree. Any other change, including regrouped `AND`
and `OR`, another literal or another cast, is reported. The views are created inside a
transaction that is always rolled back, and creating them executes nothing. They are still DDL:
DDL event triggers fire, and `log_statement = 'ddl'` logs them, during validation.

Custom predicates must therefore schema-qualify every function, operator, table and type outside
`pg_catalog`, for example `app.is_member(tenant_id)`, not `is_member(tenant_id)`. An unqualified
one cannot be parsed under the pinned path, and validation reports its policy as "could not be
compared". The generated predicates and helpers already qualify `graphql_orm.*`.

Tenant and owner columns of a type outside `pg_catalog` validate as PostgreSQL bound the generated
`column = graphql_orm.current_tenant_id()` when the plan created the policy. For a `citext` column,
from an extension in any schema, and for a domain over `text`, PostgreSQL binds the catalog's `text`
equality: the policy reads back as `((tenant_id)::text = graphql_orm.current_tenant_id())`,
validates clean whatever the session's `search_path`, and compares case-sensitively. When the
column's equality with `text` resolves to an operator outside `pg_catalog` (a type with an
implicit cast from `text` and its own `=`), the declared predicate cannot be parsed under the
pinned path, and validation reports the policy as "could not be compared" rather than accepting
it. Declare such a column with a custom predicate that names the operator and the type with their
schema, for example
`predicate = "tenant_id OPERATOR(ext.=) graphql_orm.current_tenant_id()::ext.tenant_code"`.

Every other RLS validation catalog read follows the same rule. Validation first resolves the
declared table paths, the change journal and the change journal registry's declared tables under
the session's `search_path`, using only schema-qualified functions and no operators, then pins
`search_path` to `pg_catalog, pg_temp` and reads everything else by OID from schema-qualified
catalog relations and functions.

The other catalog reads name every catalog relation, function, type and operator with its schema
(`OPERATOR(pg_catalog.=)` and so on) and change no session or transaction state. These are schema
introspection, the dependent-delete gate, the runtime migration's catalog checks, the change-journal
recorder check, and the migration-history and search-language checks. They are safe on a connection
that holds the caller's transaction, including when their future is dropped. Column types and
defaults render with the session's path, as the session wrote them.

A partial index counts as a closed-set predicate only when all of the following hold:

- every operator class it uses (`pg_index.indclass`) is the default class for its type, and both
  the class and its operator family belong to `pg_catalog`;
- every operator, function, type and collation that `pg_catalog.pg_depend` records for the index
  belongs to `pg_catalog` (PostgreSQL does not record its own pinned built-in objects, so a
  catalog-only index usually has no such rows);
- its predicate renders in the closed-set form, including PostgreSQL's canonical
  single-value equality against a `text` literal.

Introspection retains any other partial-index predicate as opaque, and runtime migrations refuse
to recreate it. A session whose `search_path` lists another schema ahead of `pg_catalog` with an
operator of the same signature, or with a type named `text`, sees the catalog's operator or type
rendered schema-qualified, so such a predicate is opaque in that session too.

The plan's own `DO` blocks name catalog objects and operators with their schema too. These are the
change journal's RLS statement, privilege revocation, the trigger installers, stray-trigger
cleanup, unique-constraint removal and append-only function ownership. Only the declared table
names in them resolve through the applying session's path.

Every catalog read therefore uses catalog-defined objects regardless of the session's
`search_path`.

Rendering needs the `TEMP` privilege on the database, which PostgreSQL grants to `PUBLIC` by
default, and a primary rather than a read-only standby. When PostgreSQL cannot render an expression,
validation reports the policy as an `Error` ("could not be compared") instead of treating it as
matching.

A generated `WITH CHECK` refusal (SQLSTATE `42501`) reaches GraphQL clients as `FORBIDDEN`, not
`INTERNAL_ERROR`. A missing table privilege has the same SQLSTATE and is reported the same way.

## ORM-Managed Tables

`build_schema_target_rls_plan` (used by `plan_schema_target`) secures the tables the ORM writes on
behalf of RLS entities, and `validate_target` reports drift on them:

- **Search documents.** For each RLS entity with a PostgreSQL search index, the
  `__graphql_orm_search_<table>` table gets `ENABLE` and, when the entity forces RLS, `FORCE ROW
  LEVEL SECURITY`, plus `SELECT`, `INSERT`, `UPDATE` and `DELETE` policies that expose a document
  only while its base row is visible:
  `EXISTS (SELECT 1 FROM <base> b WHERE b.<pk> = (<search>.entity_pk)::<pk type>)`. Binary
  (`Vec<u8>`) keys compare against the ORM's `bin:<hex>` document key, and the search query joins
  documents to their rows with the same encoding. A
  `graphql_orm_search_delete` `BEFORE DELETE` trigger on the base table removes the document while
  the base row is still visible, including for bulk, cascaded and raw SQL deletes. The plan
  resolves the search table when it creates the trigger and records its schema and name in the
  trigger arguments. `graphql_orm.delete_search_document()` runs as the invoker with
  `search_path = pg_catalog, pg_temp` and schema-qualified types, so neither the deleting session's
  `search_path` nor a `pg_temp` table or type of the same name can redirect it, and it raises instead of deleting the base row when the search
  table is missing. Dropping or rebuilding the search index drops the trigger; re-applying the
  schema target recreates it. The runtime role needs DML on the search table, as before.
- **Change journal.** `__graphql_orm_change_log` gets RLS enabled (not forced) with no policies,
  and every table or column privilege other than `SELECT` held by any role other than its owner,
  `PUBLIC` included, is revoked. If one cannot be revoked, the statement raises and the plan rolls
  back. A role subject to RLS can neither read nor write entries. The plan drops the `INSERT ... WITH CHECK
  (true)` policy that 0.120.0 to 0.124.x created, and `ensure_change_journal_table` drops it when
  the caller owns the journal. Create the journal with the schema owner, not the runtime role, or
  the runtime role owns it and validation reports it as not enforced. `SELECT` grants survive
  re-application: they cannot write or add triggers, and with no policies they read nothing unless
  the role also has `BYPASSRLS`, as a dedicated backup export role does. Validation checks the
  journal the connection's `search_path` resolves `__graphql_orm_change_log` to, in whichever
  schema that is. See [Change journal recorder](#change-journal-recorder).

Validation reports a missing or altered policy, compared as described under
[Drift Validation](#drift-validation), any additional policy on these tables (an extra
permissive policy would widen access), any policy at all on the change journal, and a trigger that
is missing from the table the base path resolves to, does not fire in ordinary sessions (for
example `ENABLE REPLICA`), has the wrong type or arguments, targets another table, or calls a
modified `graphql_orm.delete_search_document()`. Only a trigger on the table the base path
resolves to counts.
Dependent deletes accept only a trigger that passes the same checks.

### Change journal recorder

With the `change-journal` feature, the database, not the runtime role, records journal entries.
`plan_schema_target` under `Managed` (and `PlanOnly` for preview), or
`Database::ensure_change_journal_recorder(&entities)`, creates:

- the journal, if it is missing, secured as above;
- the registry `graphql_orm.change_journal_tables`, which binds each journal schema and declared
  table to an entity name, a key column and a table identity (`regclass`). Every privilege other
  than `SELECT` held by any role other than its owner is revoked, and `SELECT` is granted to
  `PUBLIC`: the ORM check and validation read it as the runtime role, and it holds nothing that
  `pg_trigger.tgargs` does not already show. Bindings whose table no longer exists are removed;
- `graphql_orm.record_change_journal_entry()`, a `SECURITY DEFINER` trigger function with
  `search_path = pg_catalog, pg_temp` and schema-qualified names and types. `EXECUTE` is revoked
  from `PUBLIC` and from every other role except its owner;
- an `AFTER INSERT OR UPDATE OR DELETE ... FOR EACH ROW` trigger named
  `graphql_orm_change_journal` on every single-key table in the target. Its arguments record the
  journal's schema and the table's own schema and name, all resolved when the trigger is created
  (never a `pg_temp` schema), plus the entity name, the declared table name, the key column and the
  key encoding (`bin:<hex>` for `bytea` keys, otherwise the key's text form).

The plan also drops any trigger that calls the recorder under a name other than
`graphql_orm_change_journal` on a table the applying role has the owner's privileges on;
graphql-orm never installs one, and validation reports any it cannot drop. Partition clones go with their parent,
which relies on `pg_trigger.tgparentid`: the journal requires PostgreSQL 13 or later.

Nothing drops a correctly named recorder trigger on a table outside the target. Another schema
target in the same database may manage that table, so validation reports it as a `Warning`, not
an `Error`. Because the recorder only records through a registry binding to the table it fires on,
such a trigger can only record that table's own changes. If no schema target manages the
table, the trigger is unexpected: an operator has to drop it.

The declared table is the entity's table path as written, such as `users`, `Users`, `App.users`,
`"Users"`, `app."Orders"` or `app."a.b"`. When a binding is written, the path is rendered exactly
as the ORM's own SQL renders it and resolved with `to_regclass`, so it names the table the ORM
writes. Plain non-reserved identifiers stay unquoted and PostgreSQL folds them (`Users` is
`users`, `App.users` is `app.users`); quoted parts keep their case; reserved words are quoted. A
bare name must resolve to a table in the journal's schema, which is where the ORM's unqualified
names and the journal itself resolve; qualify entity tables that live elsewhere. Installation fails
otherwise. Re-apply the target after renaming or moving an entity table.

The recorder runs as its owner, which is also the journal owner. It records only while the
transaction-local setting `graphql_orm.change_journal` is `on`. ORM write transactions on a
journal-enabled `Database` set it, and restore imports set it `off`, even when a role or database
default turns it on. The setting only selects transactions: the entry's key comes from the changed
row and its action from `TG_OP`, so a session that sets it can at most journal its own real
changes. The recorder raises instead of recording unless all of these hold:

- it fires as an `AFTER` row trigger named `graphql_orm_change_journal`;
- the table it fires on is the schema and name baked into its arguments, is not temporary, and is
  owned by the recorder's owner;
- the key column is the table's sole primary-key column;
- the registry is owned by the recorder's owner, grants nothing beyond `SELECT` to other roles,
  and has a row for the trigger's journal schema and declared table, with its entity name and key
  column, whose table identity is the table the trigger fires on;
- the journal exists in the recorded schema as an ordinary table, is owned by the recorder's
  owner, carries no non-internal trigger or rule, and grants `TRIGGER` to no other role.

The recorder locks the journal before checking for triggers, so no trigger can be added after the
check until the transaction ends. Under `REPEATABLE READ` or `SERIALIZABLE`, the trigger lookup
reads the transaction's snapshot, so it can miss a trigger committed after that snapshot was taken
and before the lock. The `TRIGGER` refusal narrows this to triggers added by a role that held
`TRIGGER` at that moment and no longer does, or by the owner.

Because the registry fixes the entity name, key column and table for each declared table, a
trigger that carries any other combination raises instead of recording.

A trigger on the journal would run as the journal owner whenever the recorder appends, which is
why the journal must carry none and why no other role may hold `TRIGGER` on it. A role with
`EXECUTE` on the recorder and `TRIGGER` on a table could attach the recorder to its own trigger.
The recorder refuses such triggers, and the ORM check and validation also report the grant. Keep
`EXECUTE` on the recorder, and every journal privilege beyond `SELECT`, away from other roles.
That covers table and column grants, and roles reachable through `NOINHERIT` membership.
Composite-key tables get no trigger; the ORM refuses to journal them.

Partitioned tables are not supported for the journal. A partitioned journal, or a recorder trigger
on a partitioned entity table (whose partitions fire it under their own names), makes journaled
writes fail closed.

Before relying on the recorder, each ORM write transaction checks once per table that:

- the setting is `on` and `session_replication_role` is not `replica`;
- the table carries an enabled, unconditional trigger of the exact type that calls the unmodified
  recorder owned by the table owner, and is the table's only trigger calling it;
- the trigger's arguments name the table, the write's entity and key, and a journal owned by that
  owner with no trigger or rule;
- the registry binds the write's journal schema and declared table, entity and key to the table
  the ORM's writes resolve the declared path to, and no role other than its owner can write it;
- the current role, unless it acts as the journal owner, holds no table or column privilege on the
  journal beyond `SELECT` and no `EXECUTE` on the recorder. This covers grants to `PUBLIC` and to
  any role it is a member of, including `NOINHERIT` memberships.

A role that acts as the journal owner, by owning it, being a member of its owner or being a
superuser, passes the privilege part of the check, because it can already do anything those
privileges would allow. Otherwise the write fails and rolls back, with an error naming the reason.
`MutationContext::check_change_journal_recorder` runs the same check for one entity.

`validate_target` reports the same conditions, plus:

- a missing journal, or a missing or modified recorder function;
- a missing registry, one not owned by the recorder's owner, or any role other than its owner
  holding a privilege on it beyond `SELECT`;
- for each single-key table of the target, a missing registry binding, one whose table no longer
  exists, one bound to a different table than the ORM's writes resolve the declared path to, or one
  with another entity or key;
- a recorder trigger whose journal schema is not the journal the connection resolves;
- a current role that acts as the journal owner, whether or not the target has RLS entities;
- any role other than the owner holding a table or column privilege on the journal beyond
  `SELECT`, or `EXECUTE` on the recorder;
- any trigger or rule on the journal;
- as an `Error`, any trigger that calls the recorder under another name; as a `Warning`, any
  correctly named recorder trigger on a table that is not a single-key table of the target.

Validation identifies tables by quoted schema and name, so `evil.users` and `public.evil_users`
are reported separately.

Run it with the runtime pool. With the owner pool it always reports that the role acts as the
journal owner.

Static dependent deletes exempt the recorder trigger from their trigger refusal when it:

- is named `graphql_orm_change_journal`, fires in ordinary sessions, and is an unconditional
  `AFTER INSERT OR UPDATE OR DELETE` row trigger with seven arguments;
- calls `graphql_orm.record_change_journal_entry()` with the exact body and `search_path`, as
  `SECURITY DEFINER`, owned by the table owner.

They do not inspect its arguments, the journal or privileges. The recorder only appends to the
journal, which holds no foreign keys or entity rows. On a journal-enabled `Database` each journaled
dependent row still goes through the ORM check above, and the recorder's own checks run on every
row.

Apply the plan as the role that owns the entity tables and the journal. The runtime role needs no
privilege on the journal and no `EXECUTE` on the recorder. It does need `USAGE` on schema
`graphql_orm`, to read the registry during the pre-write check, and the plan grants that to
`PUBLIC`. This holds even when no entity uses `#[graphql_rls]`. If you revoke the grant from
`PUBLIC`, grant `USAGE` to each runtime role instead. Without it, or before the plan creates the
registry, journaled writes fail with an error that says so.

### JSON numbers of 2^64 or more lose precision

JSON columns are decoded with `serde_json`, which keeps an integer token
exactly only when it fits `i64` or `u64`, and reads every other number as an
`f64`. PostgreSQL `jsonb` stores numbers as `numeric` and prints them in full
digits, without an exponent. A number of 2^64 or more, or one with more than
about 17 significant digits, therefore comes back as the nearest value
`serde_json` produces, which can differ in the last place: `1e42` is returned
by `jsonb` as 43 digits and read back as `9.999999999999999e41`. Nothing
reports the change. This applies to static `serde_json::Value` fields and to
runtime `Json` fields; runtime GraphQL input validation is described under
[scalars](runtime-graphql.md).

`serde_json`'s `float_roundtrip` feature is deliberately not enabled. Cargo
unifies features across the build, so it would change number parsing for every
crate in the host's dependency graph, and `serde_json` documents it as roughly
doubling the cost of parsing floats. Store values that must be exact beyond
`u64` or 15 significant digits as strings or in a `Decimal` column.

### Search performance

For generated `#[graphql_rls]` entities with an unqualified, column-based
default sort, native search projects the document key from visible base rows
after applying caller filters. PostgreSQL can use the resulting text equality
to probe the document primary-key B-tree or join the documents in bulk. The
planner can still choose per-row probes at broad partial visibility, even
when a bulk join would execute faster. Both plans enforce the base and
document RLS policies. Default sort expressions that need the original table scope
keep the direct join.

The document-vector GIN index does not serve RLS searches. PostgreSQL keeps
the non-leakproof full-text operator `@@` behind the document policy. With
broad visibility, searches can still scan the document table even when the
term matches few rows. Tables without document RLS can still use GIN.

The ORM does not work around this limit. Two approaches are common:

- **Marking `ts_match_vq` as `LEAKPROOF`** lets PostgreSQL push `@@` below
  the policy and use GIN again. It needs a superuser and changes the
  function for every role in the database. PostgreSQL's leakproof rules
  don't qualify full-text operators, so the ORM never does this and
  doesn't recommend it.
- **A host-owned `SECURITY DEFINER` search function** runs the GIN match
  and the visibility check together and returns only keys and scores. A
  host that needs index-bounded selective search on large RLS tables can
  build one outside the ORM. It needs a non-superuser owner, forced RLS
  on the base table, a pinned `search_path`, and policies that resolve
  the caller correctly inside the function. It is security-sensitive, so
  review it like any other privileged code.

In an owned PostgreSQL 17 benchmark with 200,000 documents across ten
tenants, both RLS policies were active. These are median execution times for
four runs per query, with a 20-row page and a separate total-count query.

| Visibility | Term | Page, legacy → new | Count, legacy → new |
| --- | --- | ---: | ---: |
| 10% | Selective | 318.0 → 86.5 ms | 276.1 → 79.4 ms |
| 10% | Common | 394.9 → 228.6 ms | 195.5 → 79.9 ms |
| Full | Selective | 232.9 → 256.2 ms | 205.6 → 222.9 ms |
| Full | Common | 370.0 → 352.7 ms | 251.8 → 238.0 ms |

The selective tenant query used a document primary-key index condition.
The full-visibility queries in this benchmark used a hash join and scanned
documents.

A separate 200,000-row benchmark measured broad partial visibility. The
table reports the best of three runs per query. In that benchmark PostgreSQL
favored per-row probes until about 90–95% estimated visibility, while a hash
join was faster from about 50%. The cutoff depends on the planner's estimates.

| Visibility | Term | Page, legacy → new | Count, legacy → new |
| --- | --- | ---: | ---: |
| 50% | Selective | 291 → 387 ms | 281 → 333 ms |
| 50% | Common | 280 → 418 ms | 253 → 374 ms |
| 90% | Selective | 366 → 580 ms | 342 → 536 ms |
| 90% | Common | 422 → 628 ms | 300 → 546 ms |

Use a separate runtime database role without superuser, `BYPASSRLS`, or inherited
table-owner privileges. The schema owner applies the plan; the runtime role needs
only its intended table privileges, `USAGE` on the table and `graphql_orm` schemas,
and `EXECUTE` on the helper functions used by its policies. It needs no privilege
on `__graphql_orm_change_log` or `graphql_orm.record_change_journal_entry()`. If default function
execution grants have been revoked, grant those functions explicitly. A new helper
schema does not automatically grant `USAGE` to another role. Do not solve missing
privileges by giving the runtime role ownership or RLS bypass.

For a scope-and-tenant read policy, an administrator can provision a dedicated
role with grants such as:

```sql
GRANT USAGE ON SCHEMA public, graphql_orm TO application_reader;
GRANT SELECT ON public.users TO application_reader;
GRANT EXECUTE ON FUNCTION graphql_orm.has_scope(text),
    graphql_orm.current_scopes(), graphql_orm.current_tenant_id()
    TO application_reader;
```

Adjust the role, tables and helpers to the application's actual policy. Verify
visible and hidden rows using that restricted role, including relationship
queries; tests run as a superuser cannot establish RLS enforcement.

## Generated SQL

Managed plans create helper functions under the `graphql_orm` schema:

- `graphql_orm.current_user_id()`
- `graphql_orm.current_subject()`
- `graphql_orm.current_tenant_id()`
- `graphql_orm.current_roles()`
- `graphql_orm.current_scopes()`
- `graphql_orm.claims()`
- `graphql_orm.has_scope(scope text)`

Request settings use these keys:

- `app.user_id`
- `app.subject`
- `app.tenant_id`
- `app.roles`
- `app.scopes`
- `app.claims`

Policy names are deterministic and quoted. Schema-qualified table paths are quoted in generated
entity metadata and used as the `ON <table>` target. Each of the four generated policy names is
rendered as `DROP POLICY IF EXISTS ... ON ...`, followed by `CREATE POLICY ...` when the operation
is declared, for create-or-replace behavior.

Operation SQL:

- `select`: `FOR SELECT USING (<predicate>)`
- `insert`: `FOR INSERT WITH CHECK (<predicate>)`
- `update`: `FOR UPDATE USING (<predicate>) WITH CHECK (<predicate>)`
- `delete`: `FOR DELETE USING (<predicate>)`

## Request Auth Context

Attach `DbAuthContext` to each async-graphql request when database RLS should apply:

```rust
let subject = AuthSubject::from_parts(
    identity.user_id.to_string(),
    identity.roles.clone(),
    identity.scopes.clone(),
    identity.tenant_id.clone(),
);
let request = request
    .data(subject.clone())
    .data(DbAuthContext::from_subject(&subject));
```

Generated resolvers look for this context. If it is present and the backend is PostgreSQL, list
queries, single lookups, mutations, and relation preload queries run with transaction-local auth
settings.

If it is absent, a generated resolver that reaches an entity with `#[graphql_rls]` fails closed
with `AUTHORIZATION_MISCONFIGURED` before any database work, under the default
`AuthorizationMode::DeclaredPoliciesRequired` and the stricter
`ExplicitPolicyForAllExposedOperations`. The check covers every RLS entity a generated request
reaches:

- the root entity of queries, search, aggregates, mutations, subscriptions, and federation entity
  and node lookups;
- relation fields whose target is an RLS entity;
- relation filters (`where: { children: [...] }`), including nested ones, and relation count
  ordering (`order_aggregate`) whose target is an RLS entity, even from a non-RLS root;
- every entity a static dependent delete reads or writes.

Entities without `#[graphql_rls]` are unaffected.

Runtime GraphQL applies the same rule from the database itself. A runtime query, `node` lookup,
mutation or live subscription registration is refused with the lowercase runtime code
`authorization_misconfigured`, before any host authority call or database work, when its module
includes a table with row-level security enabled (`pg_class.relrowsecurity`, read live for every
such request) and the request carries no `DbAuthContext`. The module's tables are its collection
tables, link tables, search document tables and, for mutations, the source tables of verified
incoming dependencies. The check is per module, so a module that mixes RLS and non-RLS tables
needs a `DbAuthContext` for all of its roots. A live subscription registered
without context is checked again at the two points where RLS state matters for
an event. Each of the event's read transactions first locks the tables it reads
`IN ACCESS SHARE MODE` (in name order, waiting at most two seconds), which
conflicts with the lock `ALTER TABLE ... ENABLE ROW LEVEL SECURITY` needs, so
their RLS state cannot change until the read commits; it then checks that none
of them has row-level security, and only then reads. After release
authorization, admission is checked again immediately before the payload is
handed to the subscriber, with no host code awaited in between. If either check
finds RLS enabled or cannot run, including a lock timeout, the subscription
ends with `authorization_misconfigured` and that event delivers nothing. This
costs one lock statement and one catalog query per read transaction, and one
catalog query per 256 module tables per delivered event, for subscriptions
without a `DbAuthContext` on PostgreSQL only; subscriptions with a context or
`SystemAccess`, `LegacyPermissive`, and other backends skip it. Without the refusal, a role subject to RLS would
return silently filtered (empty) results and a role that bypasses RLS, such as the table owner,
would return every row. Host-owned `RuntimeHostField` resolvers are unaffected.

Two explicit exceptions remain, for generated and runtime GraphQL alike:

- `SystemAccess::new("<name>")` in the request data is the named trusted bypass for an internal
  schema that deliberately runs without a principal. It only skips this ORM-side check. Under a
  correctly validated runtime role the database still applies RLS, and the generated predicates,
  which see no tenant or user, hide the rows. Use it with a pool whose role is meant to see them.
- `AuthorizationMode::LegacyPermissive` keeps the earlier behaviour of running without settings.
  For runtime GraphQL it is read from the composer's `Database`.

### Dependent deletes

Static dependent deletes issue `SET LOCAL row_security = off`, so that PostgreSQL refuses rather
than silently hides dependents. On a role subject to RLS, a dependent delete of an RLS entity
therefore fails, and it succeeds only for a role that bypasses RLS. Such a role is exactly what
[Enforcement Validation](#enforcement-validation) reports as an `Error`. Run dependent deletes
through a separate `Database` whose pool connects as a dedicated `BYPASSRLS` role, used only by a
host-controlled delete schema. On that path:

- tenant isolation comes only from the ORM: authorize the root row with entity and row policies,
  because the bypass role reads every tenant's rows;
- attach `DbAuthContext` (or `SystemAccess`) to the request so the fail-closed check passes;
- run `validate_rls_enforcement` against the runtime pool, not the delete pool, whose `BYPASSRLS`
  error is expected.

Repository and lower-level APIs (`find_by_key`, `fetch_rows_with_auth(..., None)`,
`MutationContext::begin`) are trusted host paths and still run without settings. Without settings
the generated predicates see no tenant or user and match no rows, which fails closed only when the
pool's role is subject to RLS. See [Enforcement Validation](#enforcement-validation).

Connection pooling safety depends on transaction-local `set_config(..., true)`: settings are visible
inside the query or mutation transaction and are cleared on commit or rollback. Relation loaders add a
canonical auth-context key to batching keys so concurrent requests with different auth contexts do not
share a batch.
