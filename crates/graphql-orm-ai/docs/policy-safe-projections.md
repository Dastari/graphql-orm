---
title: "Policy-safe AI projections"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-16
review_by: 2027-06-16
supersedes: []
---

# Policy-safe AI projections

Since 0.424.0 the crate exports four read-only generated entities that a host
can list in its own `schema_roots!` beside its application entities:

| Entity | Table | Relations |
| --- | --- | --- |
| `AiSessionSummary` | `graphql_orm_ai_sessions` | `runs`, `messages`, `attachments` |
| `AiRunSummary` | `graphql_orm_ai_runs` | `session`, `messages` |
| `AiMessageSummary` | `graphql_orm_ai_messages` | `session`, `run`, `attachments` |
| `AiAttachmentSummary` | `graphql_orm_ai_attachments` | `session`, `message` |

They are projections, not the persistence records. The persistence records
stay crate-private custody records; these entities map an explicit allowlist of
safe columns over the same AI-owned tables and nothing else.

## What they expose

- **Sessions:** `id`, `scopeKind`, `scopeId`, `title`, `state`,
  `lastActivityAt`, `archivedAt`.
- **Runs:** `id`, `sessionId`, `inputMessageId`, `state`,
  `cancellationRequestedAt`, `createdAt`.
- **Messages:** `id`, `sessionId`, `sequence`, `messageRole`, `runId`,
  `blockCount`, `completionState`, `createdAt`, `finalizedAt`,
  `contentPurgedAt`.
- **Attachments:** `id`, `sessionId`, `messageId`, `safeFilename`,
  `declaredMime`, `detectedMime`, `expectedByteCount`, `byteCount`,
  `quarantineState`, `scanState`, `rejectionCode`, `createdAt`, `finalizedAt`.

Owner and tenant columns and deletion timestamps are mapped as `private`
fields: the row policy compares them in SQL, and they never appear in output,
`where`, `orderBy`, aggregates, catalogues or client metadata. Protected
content and previews, content and upload-token hashes, storage and quarantine
references, principal snapshots and references, client idempotency keys,
provider identities, and claim, lease, fencing, checkpoint, recovery and
execution-selection state are not mapped at all, so they are never selected.
Message content stays behind the content-protection service and the existing
`aiMessages` / `aiMessageBlocks` roots.

Every projection declares `mutations = false`, `subscriptions = false`,
`backup = false` and `schema_policy = "external_read_only"`. There are no
generated writes, so nothing bypasses the command and custody invariants of
the AI services, and no generated `Changed` subscription (see
[Not included](#not-included)).

## Authorization

Every projection declares the entity read policy key
`graphql_orm_ai.projection.read` (`AI_PROJECTION_READ_POLICY`). Install
`AiProjectionPolicy` as both the entity policy and the row policy, each
wrapped around the host's own policy of that kind, with one call:

```rust,ignore
let access: Arc<dyn AiAccessPolicy> = Arc::new(HostAccessPolicy::new());
let mut database = database.with_authorized_scan_config(
    AuthorizedScanConfig::new(scan_key, 64, 2_048),
);
AiProjectionPolicy::install(&mut database, access, HostEntityPolicy, HostRowPolicy)?;

graphql_orm::schema_roots! {
    backend: "sqlite",
    schema_policy: "managed",
    entities: [
        Record,
        AiSessionSummary,
        AiRunSummary,
        AiMessageSummary,
        AiAttachmentSummary,
    ],
}
```

> **Never plan migrations or backups from this schema.** A single
> `schema_roots!` with `schema_policy: "managed"` puts the projections in
> `graphql_orm_schema_target()`, `graphql_orm_entity_metadata()` and the
> schema snapshot, each with only its allowlisted columns. Planning a migration
> from that target would plan changes to the AI-owned tables, including
> dropping every unmapped column. Build migration and backup targets from the
> host's own entities plus `AiSchemaModule` (see
> [Schema ownership](#schema-ownership)), or compose the projections as their
> own `external_read_only` root set (see
> [Composed schemas](#composed-schemas)).

`install` sets both slots of the handle and returns
`AiProjectionPolicyError::LegacyPermissive`, leaving the handle unchanged,
when the handle uses `AuthorizationMode::LegacyPermissive`. Call it after
any other change to the entity or row policy, because a later
`set_entity_policy` or `set_row_policy` replaces the wrapper.
`AiProjectionPolicy::new` remains for hosts that compose their own policy
stack; each half must then still be installed in its own slot.

The wrapper decides the four projections itself and forwards every other
decision, with its `PolicyAuthority`, to the wrapped host policy unchanged.
That includes `RowPolicy::relation_read_predicate` and
`RowPolicy::can_read_relation_transition` for host entities (since 0.424.1);
a relation-read predicate scope naming a projection verifies wiring and
returns `Ok(None)` without invoking the host policy, and a relation transition
naming a projection is denied.
For the projections it enforces:

1. **Entity:** only reads by an authenticated, non-delegated `AuthPrincipal`
   in the request data, on a generated query root or relation field. Writes,
   subscriptions, repository reads (including under `SystemAccess`) and calls
   without a request are refused with `FORBIDDEN`. Session-bound delegations,
   sessionless grants and credentials narrowed to an actor or an exact
   operation are refused like on every other AI root. An API token and a user
   with the same subject are different owners.
2. **Rows in SQL** (`ReadVisibility::Prefilter`): a session must be owned by
   the caller's principal class and subject, not deleted, and `active` or
   `archived`. Runs and messages must belong to such a session. Attachments
   must be owned by the caller, not deleted, and belong to such a session. The
   predicate applies before paging and counts on roots and relations alike, so
   other callers' rows never reach the scan.
3. **Rows per row** (`can_read_row`): the same ownership again, then the host
   `AiAccessPolicy` must allow `AiSessionAction::Read` on both the session and
   its stored scope (kind, ID and tenant), for the current request principal.

A denied row is absent, exactly like a missing one: point reads return `null`
and lists omit it. Relation traversal checks the target's own row policy, so a
readable message never reveals the run or session of a hidden one. A host
`FieldPolicy` still applies to projection fields like to any other entity.

### Fail-closed wiring

Every projection decision fails closed with `AUTHORIZATION_MISCONFIGURED`,
and releases no row, when:

- the handle uses `AuthorizationMode::LegacyPermissive`, under which the ORM
  requires no provider for a declared policy key;
- only the entity half is installed: no row policy, or a host row policy that
  was not wrapped (it would otherwise decide projection rows by itself, for
  example as `Unrestricted`);
- only the row half is installed, without an entity policy;
- neither half is installed, under the default `DeclaredPoliciesRequired`
  mode (the ORM refuses the declared key);
- a generated list root or to-many relation runs without the host's
  `AuthorizedScanConfig`, which per-row decisions need.

Under `LegacyPermissive` with neither half installed, no code of this crate
runs for the projections, so never list them in a schema whose handle uses
that mode.

### Parent-session lookups and scan budgets

The per-row decision for a run, message or attachment reads its parent
session through the host database handle, like the AI services do, and asks
`AiAccessPolicy` about it. The host's own entity and row policies must
therefore admit the crate's internal records, as they already must for every
AI service.

That lookup runs once per candidate row, inside the request, with no cache:
listing 500 messages of one session reads that session 500 times and calls
`AiAccessPolicy` twice per message. No decision is reused across rows,
requests or principals, so a revocation takes effect on the next row
decided. To keep this bounded:

- Filter child list roots by session, for example
  `aiMessageSummaries(where: { sessionId: { eq: $id } }, page: { limit: 20 })`,
  or traverse from `aiSessionSummary(id:)`, instead of listing every child the
  caller owns. The SQL prefilter already removes other callers' rows, but an
  unfiltered child root still decides every row of every session the caller
  owns.
- Size `AuthorizedScanConfig` for the largest page of children the caller is
  expected to own. A scan that reaches `max_scanned_rows` fails closed with
  `AUTHORIZATION_MISCONFIGURED` after deciding that many rows, rather than
  returning a partial page or count.
- Keep `AiAccessPolicy` cheap, or memoize inside the host's own policy per
  request only; never across requests or principals.

The principal in the request is the authority: rehydrate it from the
authentication layer before execution, as for every other AI root. The policy
re-evaluates `AiAccessPolicy` on every request, so a revoked session or scope
hides the rows on the next request.

## Schema ownership

`AiSchemaModule` remains the only owner of these tables. The projections are not
part of the module, so `AI_SCHEMA_MODULE_VERSION` stays `"0.95.0"` and the
module fingerprint and backup identity are unchanged. Build migration and backup
targets from the host's own entities plus `AiSchemaModule`, never from a schema
target that lists the projections. The projections declare `backup = false`,
so `graphql_orm_backup_entities()` of a schema that lists them describes no
projection.

## Composed schemas

The projections declare `schema_policy = "external_read_only"`, so in
`compose_schema_roots!` they form their own `external_read_only` root set.
Since graphql-orm 0.335.0 that set may share a backend with the host's
`managed` set when each declares a distinct `source_label`:

```rust,ignore
pub mod schema {
    use super::*;

    graphql_orm::compose_schema_roots! {
        root_sets: {
            host: {
                backend: "sqlite",
                source_label: "host",
                schema_policy: "managed",
                generated_mutations: "all",
                generated_subscriptions: "all",
                entities: [Record],
            },
            ai: {
                backend: "sqlite",
                source_label: "ai",
                schema_policy: "external_read_only",
                generated_mutations: "none",
                generated_subscriptions: "none",
                entities: [
                    AiSessionSummary,
                    AiRunSummary,
                    AiMessageSummary,
                    AiAttachmentSummary,
                ],
            },
        },
    }
}

// Two handles over the same pool: one per root set.
let host = database.clone().with_source_label("host");
let mut ai = database
    .with_schema_policy(SchemaPolicy::ExternalReadOnly)
    .with_source_label("ai")
    .with_authorized_scan_config(AuthorizedScanConfig::new(scan_key, 64, 2_048));
AiProjectionPolicy::install(&mut ai, access, HostEntityPolicy, HostRowPolicy)?;

let schema = schema::try_schema_builder(schema::RootSetDatabases { host, ai })?.finish();
```

Install the wrapper on the `ai` handle: generated projection resolvers,
relations and the parent-session lookups use that handle and its policies. The
`host` handle keeps the host's own policies. Relations between a projection
and a host entity are cross-set relations, which `compose_schema_roots!`
rejects. Migration targets come from `AiSchemaModule` and the host set, never
from the `ai` set's `graphql_orm_schema_target()`.

## Not included

- **`Changed` subscriptions.** The AI services write through their own
  persistence records, so a generated projection subscription would never be
  notified, and child-to-parent propagation with denied-source suppression
  needs its own design. Use the existing durable `aiSessionEvents` and inbox
  streams for live updates.
- **Tool policies, approvals and other records.** Only sessions, runs,
  messages and attachments have projections.
- **Keyset roots and aggregates.** Per-row decisions are incompatible with
  them; the policy declares `ReadVisibilityCapability::ResidualOnly`.
- **PostgreSQL and SQL Server runtime coverage.** The projections compile for
  every backend; runtime tests use SQLite.

## Tests

`tests/policy_safe_projections.rs` composes the projections with a host entity
in `schema_roots!` on SQLite and checks the SDL allowlist, the operation
catalogue and backup descriptors, owner, principal-class and tenant isolation,
refusal of delegated credentials, relation traversal, host access-policy
revocation and field policies, that the SQL predicate keeps other callers'
rows out of the scan budget, refusal of direct repository reads, forwarding of
host decisions, fail-closed behaviour without authentication, with partial or
`LegacyPermissive` wiring or without a scan configuration, and a same-backend
`compose_schema_roots!` schema with a `managed` host set beside an
`external_read_only` projection set. It runs in the `PascalCase` naming lane
too.
