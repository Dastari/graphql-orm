---
title: "Security Model"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-04
review_by: 2027-06-04
supersedes: []
---

# Security Model

The runtime treats model output, resolver output, files, web results, provider
built-ins, and remote MCP data as untrusted input.

## Authority

- Resolver discovery is descriptive; tool registration and policy enablement
  are separate default-deny steps.
- After principal rehydration, a required host tool policy evaluates the exact
  scope, descriptor fingerprint, and schema-validated arguments on every call.
  A catalog entry or stale decision object is not execution authority.
- Every application operation uses a freshly rehydrated user or bounded
  delegation through the host's ordinary GraphQL authorization path.
- AI execution preserves the human actor and records the run/tool as mechanism.
- Approval is intent confirmation, not authorization. Resolver, row, field,
  rate-limit, assurance, and resource-version checks run again after approval.
- Provider configuration separates routing from secrets.
  `ManageProviderProfiles` edits profile metadata, and
  `ManageProviderCredentials` stores, rotates, or removes credentials. Changing
  a credentialed profile's provider kind or normalized endpoint, which decides
  where its credential is sent, requires both actions and fails with
  `Forbidden` otherwise. Credential administrators should check a profile's
  current endpoint before attaching a credential to it. Although
  `setAiProviderCredential` (and the harness control-plane auth mutations) mark
  secret inputs with `#[graphql(secret)]` so `async-graphql`'s `Logger` and
  `Tracing` extensions redact them, upstream
  `async_graphql::extensions::OpenTelemetry` records raw `graphql.variables`
  and `graphql.source` in spans at span start, so secret-marked variables reach
  traces; hosts must not enable that extension on these schemas or must scrub
  those span attributes before export.
- Approval and proposal lookups, and the session, run, message, attachment and
  approval [summaries](policy-safe-projections.md#tenant-isolation), apply a
  crate-level tenant predicate before the host access policy. When the
  principal's token carries a tenant claim, an approval or proposal is visible,
  decidable or reviewable, and a summary row is visible, only when its session
  scope names that exact tenant; anything else is `NotFound` or absent. A
  principal without a tenant claim, such as an API token, gets no crate-level
  tenant check: the host access policy alone decides its access. Pricing and
  usage reads already applied the same rule.
- Provider endpoints are checked where requests are made. A configurable
  provider keeps its `AiProviderEndpointPolicy` and asks it again before every
  request, so withdrawing an endpoint takes effect without rebuilding the
  provider; a refused request fails with `EgressDenied` before credentials are
  sent. Plain `http` is accepted only for loopback hosts (`127.0.0.0/8`,
  `::1`, and `localhost`, which provider clients pin to loopback) unless the
  policy opts in through `authorize_plaintext_endpoint`. Provider HTTP clients
  ignore the proxy environment (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`)
  unless the host calls the provider's `with_environment_proxy`, and a
  loopback endpoint never uses a proxy. Shared HTTP provider clients apply a
  static `connect_timeout` bounded by
  `min(timeout, AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE)` while preserving
  connection pooling. String policy still cannot stop DNS rebinding for other
  hosts; hosts can install an `AiProviderDnsResolver` via `with_dns_resolver`
  so the HTTP connector dials only host-validated socket addresses, and
  enforce outbound network policy as well. For hostname endpoints, the
  resolver is consulted per **new** connection (not per request), and idle
  pooled connections are capped at 60 seconds (`pool_idle_timeout`) when a
  resolver is installed; an idle or active pooled connection may still be
  reused after an address is revoked, so hosts that must drop pooled
  connections immediately should withdraw the endpoint in
  `AiProviderEndpointPolicy` or rebuild the adapter. IP-literal endpoints are
  re-validated through the resolver before every request, bounded by the
  connect timeout. When `with_environment_proxy` is enabled and a proxy
  applies to the endpoint, `AiProviderDnsResolver` checks only the proxy
  hostname (and is not consulted at all if the proxy address is an IP
  literal), while target-host resolution moves to the proxy.
- Trusted provider-reconciliation workers (webhook receipts, OpenAI
  background reconciliation and terminal commit) grant themselves only
  repository access to webhook receipt rows. Everything else uses the host
  entity policy; without one, access is refused unless the host opts in with
  `with_entity_fallback(AiTrustedWorkerEntityFallback::AllowRepository)`. Their
  `database()` accessors return the host handle, not the worker handle. The
  session retention worker, whose handle is never exposed, allows only the
  repository surface (and its exact retention-maintenance grant) when the host
  has no entity policy.

Hierarchical rules are negative constraints, never cached authority. The host
derives the complete application-defined lineage from the current principal;
the runtime intersects immutable deployment bounds with every exact persisted
layer and fails closed for missing, cross-tenant, stale, corrupt, or widening
policy. A positive rule evaluation still requires ordinary tool enablement,
resolver authorization, disclosure, egress, atomic budget, provider, and
approval proofs at their actual side-effect boundaries.

The read-only coordinator binds the exact rule fingerprint and cumulative
provider/step/time/token/cost/tool/web-search/image usage into protected checkpoint v2.
It re-resolves current rules before provider egress, after transport, before
every application resolver, around checkpoint protection, and at adoption.
Changed rules fail before an external effect where possible; after transport,
stale rule or actual-usage evidence requires recovery and cannot be replayed.
Legacy/unbound checkpoints are not adoption authority.

## Dependent effects of generated deletes

A generated delete root carries its own AI execution policy. Deleting a row
can also delete or rewrite rows of other entities, through declared dependent
deletes or physical foreign-key actions, and the root's policy says nothing
about those entities.

`AiRuntimeBuilder::dependent_effect_policy` installs an
`AiDependentEffectPolicy` that decides those effects before execution. It is
opt-in: without it a generated delete is decided by its own classification,
as before. With it, every generated `Delete` or `DeleteMany` capability is
checked when it is prepared (before any approval is requested) and again
immediately before it executes:

- The host declares, per logical target and root entity, the complete set of
  dependent effects the delete can cause: a cascade delete of a dependent
  entity, or a set-null of a named field of a dependent entity. An empty set
  declares that the delete touches nothing else.
- A root with no declaration is unproven and is refused.
- A cascade needs the dependent entity's own generated `Delete` capability,
  and a set-null its own generated `Update` capability, registered and
  admitted by the generated target policy. The dependent's execution policy
  must be no stricter than the root's: an automatic root needs automatic
  dependents, and an approval-required root accepts automatic or
  approval-required dependents. A dependent entity whose own operation is
  prohibited or absent refuses the root. Nothing is inherited from the root.
- `with_maximum_dependent_rows` additionally refuses an effect that declares
  no row bound or one above the ceiling.

```rust,ignore
let policy = AiDependentEffectPolicy::new()
    .declare_delete(target.clone(), "Folder", [
        AiDependentEffect::delete("Document")?.with_maximum_rows(500),
        AiDependentEffect::set_null("Bookmark", "folderId")?.with_maximum_rows(500),
    ])?
    .declare_delete(target, "Document", [])?
    .with_maximum_dependent_rows(1_000);
```

The declaration is checked against ORM 0.166.0's introspected physical graph
and locked dependent row plan before any write. Every transitive cascade and
set-null must match, including effects with zero current rows. Row bounds are
execution limits: exceeding one aborts the transaction and rolls everything back.
Restrict edges with matching rows refuse through the ORM planner.

The authenticated executor must implement
`execute_registered_with_effect_guard`, attach the supplied guard clone to
GraphQL request data, and preserve the ordinary binding and authorization.
Unsupported executors refuse by default, before anything runs. After the
executor returns, the bridge checks the ORM commit receipt
(`DependentDeleteGuard::was_committed`) and refuses the result with
`Authorization` when it is missing.

That receipt check is detection, not prevention. A host executor that
implements the guarded method but skips attaching the guard breaches the host
contract: the ORM then runs an ordinary unguarded delete, which commits, and
the missing receipt is detected only after that write. The refusal keeps the
result from the model and the run, but it cannot undo the delete. Test the host
executor's guard attachment before enabling generated deletes. Use `StaticDependentDeletes` with all participating entities registered.
Unknown physical dependents, unmanaged relation semantics and ORM-managed
relations that this planner cannot prove refuse. Physical opt-out and bulk
deletes also refuse when guarded; they cannot silently bypass the policy.
This is option B where planning is supported, with option A as the fallback.

AI admission is independent of GraphQL entity, row and field authorization.
The ORM still authorizes every write. Reviewed static mutation tools remain
host-authored operations outside this generated-delete policy.

## Content protection scope

Content protection is a seam, not an encryption feature. The crate ships no
encryption and holds no keys.

- `DatabaseManagedContentProtector` is the only protector the crate provides
  (see [`DatabaseManagedContentProtector`](../src/content_protection.rs)). It
  stores the canonical JSON value unchanged in a `DatabaseManaged` envelope
  and its `protect` method refuses an `ApplicationEncrypted` policy with
  `Unsupported`; `open` refuses an application-encrypted envelope with
  `ValidationFailed`. Confidentiality in this mode is whatever the deployment's
  database or storage layer provides at rest.
- The `ApplicationEncrypted` envelope and the `AiContentProtector` trait are
  extension points. Encryption, key management, and key rotation are
  host-owned and must be implemented and reviewed by the host; the crate
  provides no cipher.
- Attachment bytes are never passed through the protector. They are streamed
  to the host's `BlobStore` (`put_blob_if_not_exists` in
  [`orm_attachments.rs`](../src/orm_attachments.rs)), so any encryption of
  attachment bytes is the blob store's or the deployment's responsibility.
  The protector covers only the attachment session event payload
  (`protected_payload` of `graphql_orm_ai_session_events`). Filename and MIME
  metadata can also be sensitive; see [attachments](attachments.md).

## Disclosure

Read permission does not imply permission to disclose data externally. Every
provider, built-in, attachment, web, image, code, MCP, and remote model transfer
requires an exact egress manifest and decision.

The manifest byte ceiling covers the complete serialized provider-neutral
request: model/instructions, structured input, tool definitions and schemas,
built-in configuration, continuation/tool-result metadata, output schema, and
attachment transfer encoding. Provider built-in kinds and domain/store values
are bounded and unique. A small text prompt cannot therefore smuggle an
unbounded tool/schema payload under an input-only estimate.

Application tool output must conform to a server-owned static disclosure
schema. Unknown fields and `NeverExport` nodes fail closed. Runtime
classification may only raise classification or remove/redact fields. Secret
material is never model-facing, even when a deployment classification ceiling
is configured broadly. Serialized byte and registered list/record limits are
checked before a resolver result is returned to orchestration.

## External execution and spend

Provider calls require both an exact egress proof and an atomic budget
reservation proof. Reservations bind the run, attempt, fencing generation,
provider, model, output ceiling, pricing version, and expiry. Uncertain external
calls retain capacity until reconciliation.

Provider token observations are not silently treated as complete cost facts.
A deployment-owned `AiProviderUsageAccounting` implementation must resolve the
exact pricing-policy version and authoritatively settle cost/tool/image units.
Unknown pricing or arithmetic failure occurs after transport and therefore
leaves the reservation uncertain.

The built-in ORM pricing service resolves only a globally unique immutable
version that exactly matches the configured provider/model. Preflight quotes
also bind the exact application scope and conservatively treat input as
non-cached. Rates are bounded non-negative integers; cached input cannot exceed
ordinary input pricing; every dimension rounds up with checked arithmetic.
Catalog reads and appends require separate current host decisions, appends
require recent MFA and atomic redacted audit, and no mutation can alter or
delete an existing version. Web/file-search quotes reserve the exact shared
host ceiling conservatively and settlement accepts only normalized completed
start/completion pairs. Code-interpreter and image-generation billing remains
closed because their authoritative dimensions are not modeled.

Hosted web search is a provider capability, not arbitrary URL fetching. The
host selects disabled, explicit public web, or a canonical allow/block domain
policy and a hard call ceiling. Search requires its own rule capability,
egress decision, pricing quote, atomic budget, normalized lifecycle, and
cumulative per-run search ceiling. Search content cannot add an application
tool, change its target/document, create a credential/header/cookie, enable a
shell/browser/file capability, or bypass the resolver's fresh authorization.
Only provider annotation metadata that passes the exact HTTPS/output-span
validator becomes an authoritative citation; Markdown links do not.

The concrete ORM budget service checks every applicable policy before writing
any counter, serializes competing starts, and accepts a reservation only while
the resolved principal and run lease remain current. Actual usage may exceed an
estimate and is still committed truthfully; this can exhaust a policy but must
not be hidden. Only proven unused capacity is released. Ordinary workers cannot
release a reservation already classified as uncertain.

Budget-policy GraphQL management is a separate administrative capability.
Reads and writes have distinct host decisions; writes additionally require a
current user with recent MFA, deployment hard ceilings, immutable
scope/principal/interval bindings, exact CAS, and a same-transaction redacted
audit. No delete exists. The persisted non-secret scope key is validated before
use and is never authorization. Runtime lookup deliberately includes only the
exact scope and its explicit tenant-wildcard counterpart, then rechecks every
stored field before applying a policy.

An authoritative commit appends one immutable usage fact in the same
transaction and binds it uniquely to the reservation. Idempotent replay cannot
duplicate spend. Usage reporting is not inferred from tool or session access:
the host must independently return current-principal-only, exact-scope, or
denied authority for each requested scope. The query exposes only redacted
accounting dimensions and bounded keyset windows; it never exposes provider
payloads, transcripts, tool arguments/results, pricing rules, or budget-counter
internals. Cached input is validated as a subset of total input.

Both allowed and denied provider transfers are appended to the immutable ORM
egress audit using the exact decision ID and manifest hash. The transport proof
is not used when that write fails. If no transport occurred, capacity may be
released while the reservation remains `Reserved`; after it is durably marked
`Uncertain`, stream/provider failures retain capacity for authoritative
reconciliation.

Logical remote GraphQL targets are deployment-registered. Models cannot choose
URLs, audiences, resources, direct-service routes, or credentials. Recursive
AI control-plane and introspection tools are rejected. The control-plane root
set is derived from the crate's own composable GraphQL roots, and it applies to
static tools, generated capability sets and remote delegated requests alike.
Static tool documents must parse to exactly one operation of the declared kind
and contract name.

Installed local harnesses are not shell tools. A model selects only a logical
name already frozen in `AiLocalHarnessRegistry`; the registration fixes an
absolute executable, argument vector, executable digest/version, isolated
working directory, sandbox profile, and resource ceilings. The initial type
has no environment, credential, mount, network, file, image, tool, built-in,
background, or continuation authority. The JSON-lines driver passes only the
bounded model request and accepts only visible text plus bounded usage and
terminal events. Stderr is counted and discarded. Protocol errors explicitly
terminate the process, and stream cancellation relies on the launcher's
mandatory process-tree kill-on-drop contract. A registration proves syntax,
not sandbox enforcement: the trusted deployment launcher must atomically
verify/execute the digest, avoid a shell, clear ambient environment, deny
network, enforce OS/container and memory/CPU/wall ceilings, and contain every
descendant. See the [local harness guide](local-harness.md).

The remote adapter accepts only private routed/direct registrations and the
complete server-authored request. It rejects stale or expired principals before
issuance, bounds delegated expiry by both configured lifetime and principal
freshness/expiry, and binds the target, audience/resource, actor, scope, operation,
canonical variables, projection/disclosure fingerprints, run/tool IDs, audit
chain, delegation reference, and hashed idempotency key. The opaque credential
is non-serializable, non-cloneable, redacted from `Debug`, and rejected after
expiry or if the request/context changes. The deployment issuer must make its
real claims no broader than the redacted request, and the private transport
must enforce destination allowlisting and routed/direct authorization parity;
these external properties cannot be proven by the crate's Rust type alone.

The cross-session inbox is not an authorization cache. Rows are partitioned by
exact principal kind and subject, payloads remain protected, and delivery
rechecks the referenced session owner plus current session/scope read policy.
Long subscriptions periodically rehydrate the principal; wakeups never carry
client data. Retention is recent-MFA/CAS/audit managed and deletes only a
contiguous prefix under current scope policies. A missing policy, cursor gap,
or concurrent stream change fails closed instead of guessing.

A UI intent is a protected logical suggestion, never frontend authority. The
durable delivery service accepts only an exact registered descriptor binding
and one strict visible provider JSON envelope after the ordinary assistant
output checkpoint has committed. It rehydrates current write authority before
and after protection, proves the exact committed budget usage and checkpoint
hash, then advances session/inbox streams and the worker fence atomically.
Hidden reasoning, tools, built-ins, citations, unknown or misordered events,
stale schemas, and response/usage mismatches are rejected. The frontend must
still reauthorize referenced resources and map logical types through its own
code; no event grants navigation or application mutation authority.

Session retention is not a user capability and does not execute application
resolvers. The trusted worker uses only generated ORM repositories, validates
deployment hard bounds, and reloads the exact current GraphQL-managed scope
policy in the same transaction as deletion. It never decrypts the preview,
block, or event payload it removes. A message is eligible only after
finalization, terminal run state, an exact block-count check, and proof that no
attachment references it. Corruption, missing policy, nonterminal work,
attachments, or a CAS race retains content. The resulting tombstone proves
only that this worker removed the protected preview and block rows; it does not
prove deletion of metadata, external objects, provider files, tools,
proposals, usage, audit, or domain data.

## Database trust boundary

The AI tables are a trusted store. The runtime protects content with the
configured content protector and binds rows to each other with hashes, but it
does not defend against a party that can write to those tables directly.

- **Integrity hashes are unkeyed.** `coordinator_checkpoint_hash`,
  `binding_hash`, `source_hash` and the other stored digests are plain SHA-256
  over canonical values. They detect accidental divergence, a wrong row or a
  stale binding. They are not MACs: a writer who can change a row can also
  recompute its hash.
- **Lifecycle columns are not authenticated.** State columns (run, approval,
  tool-call and wait states), lease owners, generations, expiries and counters
  are plain values checked by compare-and-swap. A direct write that sets an
  approval to `approved`, or rewinds a lease generation, is indistinguishable
  from a runtime transition.
- **Uniqueness is enforced by the database** where the runtime relies on it:
  one approval per tool call, one attempt per run fencing generation, one
  context checkpoint per session position, one tool call per provider call
  key, and the keys listed in the schema module. These constraints stop
  duplicate rows from concurrent or faulty writers; they do not authenticate
  the rows.

Deployment requirements that follow:

1. Grant write access to the `graphql_orm_ai_*` tables only to the AI runtime's
   database role. Do not share that role with other services or operators.
2. Treat database administrators, backups and replicas as inside the trust
   boundary. Protect backups as you protect the database; a restored snapshot
   stays closed until recovery reconciles it (see
   [recovery and restore](recovery-and-restore.md)).
3. Approval never substitutes for resolver authorization. A forged approval row
   still meets current resolver authorization, current host tool policy and the
   exact binding check before any mutation runs, so the application's own
   authorization remains the last line of defence.
4. Use database audit logging if you need evidence of direct writes; the
   runtime cannot produce it.

Keyed integrity (an HMAC over lifecycle tuples with a protector-held key) is
deliberately not implemented.

## Operational safety

Runs use monotonically increasing fencing generations. Stale workers and late
provider callbacks cannot persist results. Restore closes the runtime until
uncertain work and security state are reconciled. All content and credentials
use the configured protection/secret boundaries; logs and auth audits remain
redacted.

The concrete worker also binds attempt ID, owner, expiry, state, and row version
on every child or terminal write. Lease expiry before `Running` is safe to
requeue. After start, an exact linked final-output checkpoint may be finalized,
and an exact completed provider-retained or bounded stateless read-only tool
batch may be requeued for one current-authority adoption. Recovery verifies
hashes, original attempt/generation, settled budget, and the corresponding
complete durable rows. Successful model output, bounded blocks, event,
checkpoint, and renewed run fence commit atomically.

The read-only coordinator heartbeats the current fence while provider
transport is pending and stops immediately when that proof is lost. Provider,
resolver, or output ambiguity is classified for recovery rather than replayed.
After a provider result is accepted, its settled budget, normalized content,
tool calls, scope/route, and loop state are protected and checkpointed before
tool/output consumption. A complete tool batch is checkpointed only after one
transaction verifies every protected result and exact egress audit. These
checkpoints remain bound to the original attempt/generation. A replacement
worker can adopt only a complete provider-retained or bounded stateless tool
batch after reopening every protected value and validating the original
durable evidence under current access. Stateless history additionally proves
each original budget reservation, finished step, disclosure classification,
and immutable egress allow record without rerunning a resolver. The worker
must atomically consume that link before provider transport. Unprovable
history, provider-turn, and partial-batch work still becomes
`RecoveryRequired`.
Live-delta batches contain sensitive plaintext inside the trusted process;
coalescing supplies only UTF-8/time/byte bounds and never authorizes delivery.
The optional ORM sink rehydrates authority, resolves and rechecks protection
policy, and commits a protected cursor event only after validating the exact
active fence and uncertain budget. Tool arguments, raw frames, structured
events, and hidden reasoning never enter this path. Sink failure after
transport remains uncertain and cannot trigger replay. A committed delta is
provisional history, not proof of a completed assistant message; see the
[live-streaming guide](live-streaming.md).

Durable provider-session cursors are protected state, never authority. A row
binds an exact stable owner/scope and the latest freshly authorized run
principal reference, plus provider profile/model/protocol/
registration/policy identity, transcript watermark, and run claim generation.
After current-principal resolution and owner/scope/access proofs, a new run may
atomically rotate only that safe principal reference; credential refresh is
not authority transfer. A different owner or scope and every stale fence fail
before a claim commits, and claim-proof construction is part of the same
transaction so an error cannot strand an unowned claimed row.
An ambiguous or cancelled turn is invalidated for cleanup rather than resumed.
Successful cleanup clears the cursor into an exact absence-proven `Deleted`
tombstone. A later current-authority run may replace only that exact
row/generation through a crate-issued short-lived rebind authorization; the
service rechecks the current owner, scope, principal reference, run fence,
provider descriptor, cleanup proof, and canonical durable transcript. Expiry,
local process loss, cleanup backoff, and restore quarantine cannot authorize
replacement. Session deletion waits for exact provider absence, portable
backup redacts the cursor, and restore remains unready while any binding
exists. Warm process memory is separate and carries no durable cursor proof.

Attachment upload requires both the current authenticated owner and an
expiring one-use high-entropy token stored only as a hash. Filenames never form
storage paths. Exact size/hash, complete-object scanner attestation, a separate
host acceptance policy, quarantine promotion, and explicit release all precede
message linkage. Scanner/policy/storage ambiguity remains closed; a released
attachment still has no provider-egress authority. Provider input additionally
requires a canonical user-provided source proof bound to the exact attachment
ID, MIME type, byte count, SHA-256 checksum, provider, model, and capability;
swapping any of those values invalidates the egress decision. Exact bytes are
reopened only after budget and audited egress authorization under a freshly
resolved principal. The ORM resolver checks current owner/session/scope and
released/clean/linked state, validates the object, and detects row changes
around storage I/O. The executor rehydrates and reauthorizes once more before
transport. Resolved bytes are redacted from `Debug`, are not persisted or
cached by the runtime, and require complete exact coverage in the provider
context. See the [attachment guide](attachments.md).

Attachment maintenance is a host-only delete capability over exact opaque
references already selected by durable lifecycle state. Each row is freshly
CAS-claimed with a generation and expiring lease. Storage absence must be
confirmed before references are cleared; ambiguity is audited and backed off,
and a reclaimed generation fences every stale finalizer. Cleanup never lists
storage prefixes, reads content, or bypasses owner-facing resolver policy.

The read-only coordinator accepts only exact enabled idempotent queries with no
approval requirement. The separate supervised service accepts only exact
enabled application mutations at `SupervisedWrite` maturity with one-shot
approval and an allowed non-secret consequential risk. Arguments are protected
before approval; provider/model/budget/audit bindings are durable; canonical
resource versions are rebuilt before consumption; and current tool policy is
recomputed and compared again before ordinary resolver execution. Statically
disclosed results still require exact egress audit before continuation.
Unoffered, malformed, autonomous, secret, AI-control-plane, introspection, and
wrong-maturity calls remain fail-closed.

Proposals never carry application write authority. Review mutates only
protected AI-owned staging state, and applied-outcome linkage happens only
after an ordinary domain mutation commits. The linkage requires a freshly
resolved principal and authoritative application audit reference.

Approval previews are server-generated and protected; model prose is never an
approval description. Human decisions are CAS-bound, optionally recent-MFA-
gated, and separately authorized. Consumption rehydrates the original actor,
revalidates the entire operation/policy/resource/preview envelope, changes the
grant to `Consumed` atomically, and advances the exact run fence. The resulting
proof grants no resolver authority, cannot be reused, and does not hide a
failed application mutation. Fresh ordinary resolver and resource-version
authorization must immediately follow.

`AiRuntime::execute_tool` structurally rejects approval-required descriptors.
Only `execute_approved_tool` accepts a consumed exact proof, and it checks the
new current policy version/state before constructing resolver context. After
consumption, timeouts and any uncertain resolver or post-side-effect handoff
terminally classify the run `RecoveryRequired`; workers must never replay the
mutation or reuse the approval.
