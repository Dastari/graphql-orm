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
wrapped around the host's own policy of that kind:

```rust,ignore
let access: Arc<dyn AiAccessPolicy> = Arc::new(HostAccessPolicy::new());
let mut database = database.with_authorized_scan_config(
    AuthorizedScanConfig::new(scan_key, 64, 2_048),
);
database.set_entity_policy(AiProjectionPolicy::new(access.clone(), HostEntityPolicy));
database.set_row_policy(AiProjectionPolicy::new(access, HostRowPolicy));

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

The wrapper decides the four projections itself and forwards every other
decision, with its `PolicyAuthority`, to the wrapped host policy unchanged.
For the projections it enforces:

1. **Entity:** only reads by an authenticated, non-delegated `AuthPrincipal`
   in the request data, on a generated query root or relation field. Writes,
   subscriptions, repository reads and calls without a request are refused
   with `FORBIDDEN`.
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
readable message never reveals the run or session of a hidden one.

Because rows are decided per row, generated list roots and to-many relations
need the host's `AuthorizedScanConfig`; without it they fail closed with
`AUTHORIZATION_MISCONFIGURED`. Without the entity or row provider, every read
fails closed with `AUTHORIZATION_MISCONFIGURED` under the default
`DeclaredPoliciesRequired` mode. Do not expose the projections under
`AuthorizationMode::LegacyPermissive`, which disables declared-policy
enforcement for every entity.

The wrapper reads the parent session of a run, message or attachment through
the host database handle, like the AI services do. The host's own entity and
row policies must therefore admit the crate's internal records, as they already
must for every AI service.

The principal in the request is the authority: rehydrate it from the
authentication layer before execution, as for every other AI root. The policy
re-evaluates `AiAccessPolicy` on every request, so a revoked session or scope
hides the rows on the next request.

## Schema ownership

`AiSchemaModule` remains the only owner of these tables. The projections are not
part of the module, so `AI_SCHEMA_MODULE_VERSION` stays `"0.95.0"` and the
module fingerprint and backup identity are unchanged. Build migration and backup
targets from the host's own entities plus `AiSchemaModule`, never from a schema
target that lists the projections. In `compose_schema_roots!`, the projections
belong to a root set declared `schema_policy: "external_read_only"`, because
their entity declarations say so.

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
- **SQL Server runtime coverage.** The projections compile for every backend;
  runtime tests use SQLite.

## Tests

`tests/policy_safe_projections.rs` composes the projections with a host entity
in `schema_roots!` on SQLite and checks the SDL allowlist, owner and tenant
isolation, relation traversal, host access-policy revocation, that the SQL
predicate keeps other callers' rows out of the scan budget, and fail-closed
behaviour without authentication, policy providers or a scan configuration.
