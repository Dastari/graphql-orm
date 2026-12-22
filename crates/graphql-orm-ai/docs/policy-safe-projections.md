---
title: "Policy-safe AI projections"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-22
review_by: 2027-06-16
supersedes: []
---

# Policy-safe AI projections

Hosts can list these five read-only entities in `schema_roots!` alongside
application entities. Approval summaries are available since 0.427.0.

| Entity | Table | Relations |
| --- | --- | --- |
| `AiSessionSummary` | `graphql_orm_ai_sessions` | `runs`, `messages`, `attachments`, `approvals` |
| `AiRunSummary` | `graphql_orm_ai_runs` | `session`, `messages` |
| `AiMessageSummary` | `graphql_orm_ai_messages` | `session`, `run`, `attachments` |
| `AiAttachmentSummary` | `graphql_orm_ai_attachments` | `session`, `message` |
| `AiApprovalSummary` | `graphql_orm_ai_approvals` | `session` |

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
- Approval fields are `id`, `sessionId`, `toolCallId`, `state`, `createdAt`,
  `expiresAt`, `decidedAt`, `consumedAt` and `payloadPurgedAt`. Filter by
  `id`, `sessionId` or `state` and sort by `createdAt` (ascending by default).
  `toolCallId` is a scalar only.

Owner and tenant columns and deletion timestamps are mapped as `private`
fields. The row policy compares them in SQL. They are absent from output,
`where`, `orderBy`, aggregates and client-facing operation descriptors.
The Rust diagnostic `generated().schema_signature()` can include private
column names for fingerprinting. It contains no row values. Protected
content and previews, content and upload-token hashes, storage and quarantine
references, principal snapshots and references, client idempotency keys,
provider identities, and claim, lease, fencing, checkpoint, recovery and
execution-selection state are not mapped at all, so they are never selected.
Message content stays behind the content-protection service and the existing
`aiMessages` / `aiMessageBlocks` roots.

Every projection declares `mutations = false`, `subscriptions = true`,
`backup = false` and `schema_policy = "external_read_only"`. There are no
generated writes, so nothing bypasses the command and custody invariants of
the AI services. [Changed subscriptions](#changed-subscriptions) require
separate opt-in at runtime.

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
let config = AiProjectionPolicyConfig::new(access).with_approvals(approvals);
AiProjectionPolicy::install_with(&mut database, config, HostEntityPolicy, HostRowPolicy)?;

graphql_orm::schema_roots! {
    backend: "sqlite",
    schema_policy: "managed",
    entities: [
        Record,
        AiSessionSummary,
        AiRunSummary,
        AiMessageSummary,
        AiAttachmentSummary,
        AiApprovalSummary,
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

Each installer fills both policy slots and returns
`AiProjectionPolicyError::LegacyPermissive`, leaving the handle unchanged,
when the handle uses `AuthorizationMode::LegacyPermissive`. Call it after
any other change to the entity or row policy, because a later
`set_entity_policy` or `set_row_policy` replaces the wrapper.
`AiProjectionPolicy::new` remains for hosts that compose their own policy
stack; each half must then still be installed in its own slot.

The wrapper decides the five projections itself and forwards every other
decision, with its `PolicyAuthority`, to the wrapped host policy unchanged.
That includes `RowPolicy::relation_read_predicate` and
`RowPolicy::can_read_relation_transition` for host entities (since 0.424.1);
a relation-read predicate scope naming a projection verifies wiring and
returns `Ok(None)` without invoking the host policy, and a relation transition
naming a projection is denied.
For the projections it enforces:

1. **Entity:** only reads by an authenticated, non-delegated `AuthPrincipal`
   in the request data, on a generated query root, relation field or configured
   subscription. Writes, repository reads (including under `SystemAccess`) and calls
   without a request are refused with `FORBIDDEN`. Session-bound delegations,
   sessionless grants and credentials narrowed to an actor or an exact
   operation are refused like on every other AI root. An API token and a user
   with the same subject are different owners.
2. **Rows in SQL** (`ReadVisibility::Prefilter`): a session must be owned by
   the caller's principal class and subject, not deleted, and `active` or
   `archived`. Runs, messages and approvals must belong to such a session.
   Attachments must also be owned by the caller and have no deletion timestamp.
   If the caller has a tenant claim, the session must also name
   [exactly that tenant](#tenant-isolation).
   The predicate applies before paging and counts on roots and relations.
   A database collation that ignores case or trailing spaces may let variants
   of an owner or tenant enter the scan. The exact per-row check excludes them
   from results and counts.
3. **Rows per row** (`can_read_row`): the same ownership and tenant match again,
   then the host `AiAccessPolicy` must allow `AiSessionAction::Read` on both the
   session and its stored scope (kind, ID and tenant), for the current request
   principal. The host is not asked about a session the first checks refuse.

A denied row is absent, exactly like a missing one: point reads return `null`
and lists omit it. Relation traversal checks the target's own row policy, so a
readable message never reveals the run or session of a hidden one. A host
`FieldPolicy` still applies to projection fields like to any other entity.

### Tenant isolation

Since 0.434.0 one rule covers all five summaries. Before that it covered
approvals only, and the host's `AiAccessPolicy` alone separated tenants for the
others.

| Caller | Sessions, and their runs, messages, attachments and approvals |
| --- | --- |
| Has a tenant claim (`AuthPrincipal::tenant_id`) | Only own sessions whose stored tenant equals the claim exactly. Another tenant, no tenant, and a different case or spacing are all absent. |
| Has no tenant claim, including every API token | Own sessions in any tenant or none. **The crate adds no tenant restriction**, so the host's `can_access_scope` must decide on `AiScope::tenant_id`. |

The rule runs in SQL and again on every row, before the host policy. It
applies to point reads, lists, filters, ordering, pages, counts, relations in
both directions and `Changed` events. An own message, for example, does not
reveal a linked run whose session belongs to another tenant. A permissive host
policy cannot widen it. The host policy and ownership still apply on top.

A caller without a claim is not treated as limited to sessions without a
tenant. Hosts that serve several tenants should put the claim on every user
token, and have `can_access_scope` refuse a scope with a tenant for callers
that have none.

For a subscription, `agql_auth::ResolvedPrincipal::new` refuses a principal
whose tenant differs from the one in the subscriber's reference. After a tenant
claim is changed, removed or added, the stream therefore delivers nothing more,
including events already queued, and the next periodic authority check ends it.
Subscribe again with a new token.

The older session services and detail roots, such as `aiSessions` and
`aiSession`, do not have this rule. They still rely on `AiAccessPolicy`.

No index or schema change is needed. The tenant is one more filter on the
session lookup and does not change how sessions are found. On PostgreSQL that
lookup uses the index on the session owner. SQL Server scans the sessions table,
with or without a tenant claim. Fewer rows then reach the per-row decision.

### Approval authority

Version 0.427.0 adds `AiSessionSummary.approvals` to the SDL. Initialize
`approvals: Vec::new()` in Rust literals for `AiSessionSummary`. No data
migration is needed.

The existing `install` and `new` entry points keep the four original projections
working. Once the resolver finds the approval database, the policy refuses
approval reads, including count-only requests, with `AUTHORIZATION_MISCONFIGURED`
until the host supplies an `AiApprovalAccessPolicy` through `install_with`.
A single `schema_roots!` set with just the four original projections and
`AiProjectionPolicy::install` gets this error on `AiSessionSummary.approvals`.
[Composed schemas](#composed-schemas) sharing a backend need an explicit
database binding for the relation.

Approval summaries are owner-only and follow the shared
[tenant rule](#tenant-isolation). The policy reloads that session, checks
ownership, lifecycle, tenant and both host read decisions, then requires
`can_access_approval` with `AiApprovalAction::Read` on its stored scope and ID. Connection counts use the same decisions.

Enable this projection only if that gate suffices for lifecycle metadata.
The policy never opens protected previews or resource bindings and never calls
`can_access_bound_approval`. Hosts requiring bound-resource checks for these
reads should leave approval summaries disabled. Use `aiApprovals` for those
checks and for non-owner approvers. Approval decisions and revocations stay
on their separate commands.

Compare `expiresAt` (Unix seconds) with the current time. The stored `state`
can remain `pending`, `approved` or `resume_claimed` after expiry, even when
`AiApprovalView` reports `expired`. The stored recent-MFA flag is omitted
because the service also considers high-impact evidence when deriving the
effective requirement. A summary cannot establish permission to execute.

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

The per-row decision for a run, message, attachment or approval reads its parent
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
- Keep `AiAccessPolicy` cheap. For finite queries, limit any memoization to
  one request and principal. A subscription can outlive a grant. Recheck
  access on each decision, including repeated checks within one frame.

For queries, rehydrate the principal from the authentication layer before
execution. The policy re-evaluates `AiAccessPolicy` on every request, so a
revoked session or scope hides the rows on the next request.

## Schema ownership

`AiSchemaModule` remains the only owner of these tables. The projections are not
part of the module, so `AI_SCHEMA_MODULE_VERSION` stays `"0.95.0"` and the
module fingerprint and backup identity are unchanged. Build migration and backup
targets from the host's own entities plus `AiSchemaModule`, never from a schema
target that lists the projections. The projections declare `backup = false`,
so `graphql_orm_backup_entities()` of a schema that lists them describes no
projection.

## Composed schemas

**Action needed for 0.427.0** if your `compose_schema_roots!` schema lists
the four original projections. Add `AiApprovalSummary` to the `ai` root set
even if you keep `AiProjectionPolicy::install`. This binds the new
`AiSessionSummary.approvals` SDL field to the AI database and adds the
approval query roots. Without approval authority, `AiProjectionPolicy`
refuses both the roots and the relation with `AUTHORIZATION_MISCONFIGURED`.

If the host and AI sets share a backend and you omit `AiApprovalSummary`,
the schema still builds, the new field appears in the SDL and existing
queries keep working. Traversing `approvals` fails with `INTERNAL_ERROR`
and returns no approval data. The resolver requires an `EntityDatabase`
binding for the target before it checks policy and cannot substitute
another source's handle.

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
                    AiApprovalSummary,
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
let config = AiProjectionPolicyConfig::new(access).with_approvals(approvals);
AiProjectionPolicy::install_with(&mut ai, config, HostEntityPolicy, HostRowPolicy)?;

let schema = schema::try_schema_builder(schema::RootSetDatabases { host, ai })?.finish();
```

Install the wrapper on the `ai` handle: generated projection resolvers,
relations and the parent-session lookups use that handle and its policies. The
`host` handle keeps the host's own policies. Relations between a projection
and a host entity are cross-set relations, which `compose_schema_roots!`
rejects. Migration targets come from `AiSchemaModule` and the host set, never
from the `ai` set's `graphql_orm_schema_target()`.

On SQL Server, a single `schema_roots!` set with an `external_writable`
service handle can read these entities. The projections still generate no
writes. A composed `external_read_only` set also verifies the SQL Server
pool's access mode. Build its handle from a read-only pool such as
`MssqlPool::connect_ado`. Changing only the schema policy on a writable pool
fails composition with `DatabaseAccessModeMismatch`.

## Changed subscriptions

Since 0.428.0 a single root set exposes `aiSessionSummaryChanged`,
`aiRunSummaryChanged`, `aiMessageSummaryChanged`, `aiAttachmentSummaryChanged`
and `aiApprovalSummaryChanged` for the listed summaries. The configuration
above keeps composed subscriptions off. To opt in, change the `ai` set to
`generated_subscriptions: "all"` and use this policy setup before serving.

```rust,ignore
let config = AiProjectionPolicyConfig::new(access)
    .with_approvals(approvals)
    .with_changed_subscriptions(resolver);
AiProjectionPolicy::install_with(&mut ai, config, HostEntityPolicy, HostRowPolicy)?;
```

Derive the host, custody writer and composed `ai` handles by cloning one
`Database::connect` result. This shares the process-local `EventSenders`.
Connecting twice to the same tables creates independent event buses.
For SQL Server use a single `external_writable` set for delivery. The
separate read-only pool required by a composed set cannot receive the
writer's witnesses.

The resolver implements `agql_auth::CurrentPrincipalResolver`. Without it
admission fails with `AUTHORIZATION_MISCONFIGURED`. Omitting `with_approvals`
disables approval reads on that handle. Another clone can enable approval
witnesses for the lifetime of the shared bus. An authorized session subscriber
can then receive an anonymous parent invalidation on hard deletion. On an
unconfigured bus writes skip projection construction and propagation reads.
A run update limited to lease heartbeat and expiry also skips them.

When several sets share a backend, identified propagation requires the source
and target projections to be bound to the same handle. For example, omitting
`AiApprovalSummary` from the set suppresses identified approval updates on
`aiSessionSummaryChanged` even with approval authority configured.

Admission, periodic authority checks, SQL visibility and individual row
checks each resolve the request reference anew. A delegated credential,
identity mismatch, revocation or transient resolver outage suppresses
delivery or ends the stream immediately, with no grace period. The current
principal must pass the same ownership, scope, session and applicable
approval checks as a query. Select scalar fields only. For example,

```graphql
subscription {
  aiSessionSummaryChanged {
    action changeKind id sourceEntity sourceId path
    aiSessionSummary { id title state }
  }
}
```

- Committed generated writes enqueue a key-only witness. Delivery reads the
  current summary and checks selected fields. Rollbacks, failed commits,
  raw observer events and writes outside the process produce no frames.
- Runs, messages, attachments and approvals invalidate their session with
  `UPDATED`. Messages can also invalidate an existing linked run. Attachments
  do not invalidate messages. Propagation reads happen inside the write
  transaction and an error can abort it. A propagated event identifies the
  source summary and path only after both source and target pass current
  policy. A hard-deleted child can invalidate a surviving readable parent
  with null source identity. There is no child delete frame.
- Treat events as refetch hints. One transaction can cause multiple events
  and bulk changes can produce bursts. Lag ends the stream with
  `SUBSCRIPTION_CONTINUITY_LOST`. Refetch and resubscribe. Losing visibility
  silently hides a row without a removal event, so refresh cached lists on
  authority changes. Use `aiSessionEvents` and the inbox for durable history.

## Not included
- **Tool policies.** The crate has no reader or writer for
  `graphql_orm_ai_tool_policies` (`AiToolPolicyRecord`). The host's
  `AiToolAuthorizationPolicy` and `AiToolPolicySet` supply live authority.
  Projecting a stored enabled flag would falsely imply authorization.
  Storage stays intact, with no projection or scope relation. See the
  [durable tool-enablement lifecycle](control-plane-production.md#durable-tool-enablement-lifecycle).
- **Tool calls.** A tool-call summary is deferred until a consumer identifies a
  lifecycle read that the existing summaries cannot answer. The
  [completed plan](../../../docs/plans/completed/ai-read-projections/README.md#other-reads)
  records the limits for one. A tool-call ID on an approval grants no access to
  the call.
- **Remaining capacity and plan quota.** Read these with the existing queries
  `aiBudgetScopeCapacity`, `aiHarnessQuota`, `aiHarnessQuotas` and
  `aiHarnessPooledQuota`. A budget ceiling does not say how much is left.
- **Keyset roots and aggregates.** Per-row decisions are incompatible with
  them; the policy declares `ReadVisibilityCapability::ResidualOnly`.

## Tests

`tests/policy_safe_projections.rs` composes the projections with a host entity
in `schema_roots!` on SQLite and checks the SDL allowlist, the operation
catalogue and backup descriptors, owner, principal-class and tenant isolation,
refusal of delegated credentials, relation traversal, host access-policy
revocation and field policies, that the SQL predicate keeps other callers'
rows out of the scan budget, refusal of direct repository reads, forwarding of
host decisions, fail-closed behaviour without authentication, with partial or
`LegacyPermissive` wiring or without a scan configuration. One table per
entity lists the exact columns of the session, run, message, attachment and
approval summaries. The test compares it with the output type, the filter and
order inputs, the `Changed` payload, the operation and semantic catalogues and
the entity metadata, and checks that no aggregate, group or write surface
exists. Adding a column to any of them fails until the table is reviewed. It also checks
same-backend `compose_schema_roots!` reads and approval count errors with
and without `AiApprovalSummary` in the `external_read_only` set beside a
`managed` host set. It runs in the `PascalCase` naming lane too.

`tests/policy_safe_projections_parity.rs` runs the shared lifecycle, relation,
count, tenant, revocation and scan-budget checks on disposable PostgreSQL and
SQL Server databases through a composed `external_read_only` handle labelled
`ai`. Case-distinct owners remain isolated even under case-insensitive SQL
Server collation. These tests use the same bound fixtures as SQLite.

`tests/support/projection_tenants.rs` runs on all three backends with a host
policy that allows everything. One owner has sessions in the claimed tenant, in
another, in none, and in variants of the claim that differ by case or a trailing
space. It covers every read path, links that cross tenants, foreign rows that
would exhaust the scan budget, and streams whose caller changes tenant.

All three backends exercise service writes, propagation, denial and rollback.
SQLite also checks rehydration, failed commits, hard deletion, heartbeat
suppression and propagation read counts.

The administrative lists run on all three backends as well. Usage cases include
a caller without a tenant reading facts stored without one, refusal of facts
from any tenant for that caller, and a host field policy that denies columns.

## Administrative lists

Hosts can enable budget and provider lists since 0.430.0 and
[settled usage](#settled-usage) since 0.431.0. Each field returns a list
of summaries and is absent by default. All three names are reserved AI
control-plane fields. Tool documents cannot select them, even through
aliases or fragments.

| Root type | GraphQL field | Required host grant |
| --- | --- | --- |
| `AiBudgetPolicySummaryQueryRoot` | `aiBudgetPolicySummaries` | `ReadBudgetPolicies` |
| `AiProviderProfileSummaryQueryRoot` | `aiProviderProfileSummaries` | `ReadProviderProfiles` |
| `AiUsageSummaryQueryRoot` | `aiUsageSummaries` | `OwnPrincipal` or `WholeScope` from the usage policy |

Add the chosen types to `extra_query_types` in the AI root set, or use them
as ordinary async-graphql query objects. Install both projection policy halves
once on the AI database. Use the returned handle as **schema data**. It
retains the installed authorities and has no administrative reads enabled
until the corresponding builder method is called.

```rust,ignore
let admin = AiAdminProjection::install(
    &mut ai,
    AiProjectionPolicyConfig::new(access),
    host_entity_policy,
    host_row_policy,
)?
.for_root_set::<composed::ai::RootSet>()
.with_budget_policies(budget_policy)
.with_provider_profiles(profile_policy)
.with_usage_summaries(usage_policy);

let schema = composed::try_schema_builder(composed::RootSetDatabases { host, ai })?
    .data(admin.clone())
    .finish();

// In the authenticated request handler, after the host verifies this scope.
let binding = admin.bind(&current_principal, verified_scope)?;
let response = schema.execute(request.data(current_principal).data(binding)).await;
```

For a single database registered by `schema_roots!`, omit `for_root_set`.
Omit unused root types and their builder calls. To keep existing
approval or subscription options, pass the same `AiProjectionPolicyConfig`
you would use with `AiProjectionPolicy::install_with`. Replacing either
installed policy requires reinstalling and rebuilding the schema.

Authenticate each request and supply a current, non-delegated principal.
Create the scope binding for that principal on the server. Never derive it
from GraphQL arguments or reuse it across requests. A tenant claim requires
an identical non-null tenant. A principal without a tenant still needs an
explicit grant for the exact scope, including for null tenants. The resolver
checks `AiSessionAction::Read` on the scope and the list-specific grant
before lookup and again before returning data.

### Budget ceilings and provider availability

The budget and provider lists require separate configuration actions.
Session membership and ownership confer neither permission.

```graphql
query {
  aiBudgetPolicySummaries(enabled: true) {
    id intervalKind enabled updatedAt maximumInputTokens maximumOutputTokens
    maximumToolUnits maximumImageUnits maximumCostMicrounits maximumRuns
  }
  aiProviderProfileSummaries(first: 10) {
    id providerKind enabled updatedAt
  }
}
```

Only `id` and `enabled` equality filters and an optional `first` from 1
through 100 are accepted. An omitted `first` uses the host's default page
size (50 by default, 100 when unset), capped at 100. The host's page maximum
and oversized-limit refusal still apply to client requests. IDs sort in
ascending UUID order.

Each list uses the configuration service's bounded transaction on the
installed AI handle. Host repository entity and row policies apply to
`AiBudgetPolicyRecord` and `AiProviderProfileRecord`. A denied entity
refuses the list. Hidden rows stay hidden even on an exact ID lookup.
The service's internal field policy keeps custody fields private and
leaves the host's GraphQL field policy unchanged.

The read requests up to 101 service-visible records for the scope.
The list fails if the scope has more than 100 visible records, even with
a narrow filter or a small page.
Every candidate must match the stored scope key, kind, ID and tenant.
A malformed provider data policy refuses the entire list, even when the
client selects only a valid ID. Legacy compatible profiles with an empty
policy remain visible. Only the summary fields above leave configuration.

Personal budgets and incomplete principal pairs count toward the bound and
never appear. A null tenant is a separate scope even when enforcement uses
a budget as a wildcard. Ceiling values say nothing about remaining capacity.
Provider availability reports the configured enabled flag only.

Keep the composed AI root set `external_read_only`. These handwritten
queries add no entity mapping, detail, count, page metadata, aggregate,
relation, write or subscription fields. They do not change AI schema
ownership or expose the wider configuration service views.

### Settled usage

Pass an `Arc<dyn AiUsageAccessPolicy>` to `with_usage_summaries`. The host
decides the audience for each request and exact scope. Neither a configuration
permission nor mounting the detailed usage service enables this list.

- `Denied` refuses the query.
- `OwnPrincipal` restricts the database query to the current principal's
  kind and subject. Both values are checked again on each returned fact.
- `WholeScope` is a separate host grant to include other principals' counts
  in this exact scope. Grant it only to authorized readers. It confers no
  access to the sessions themselves.

For either audience, each fact must match the current scope kind, ID and
tenant. Its linked session must match those same values, belong to the
principal recorded on the fact, be active or archived and pass the host's
current `can_access_session` check for `AiSessionAction::Read`. Missing,
unlinked, deleted and inaccessible sessions contribute no rows. Repository
entity and row restrictions apply to both reads. A change of audience
during the request refuses the entire result.

```graphql
query {
  aiUsageSummaries(first: 10) {
    createdAt inputTokens cachedInputTokens outputTokens toolUnits imageUnits
  }
}
```

The only argument is `first` with the limits and defaults above. The query
examines the newest 100 matching settled internal facts in descending
creation time and ID order. It applies the session checks before taking
the requested number of results. A short or empty list says nothing about
older facts. The timestamp is in Unix seconds. No identifiers, provider
metadata, billing amounts, cursors or totals are exposed. External usage,
rollups and quota observations stay on their existing services.
