---
title: "Migration Guide"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-22
review_by: 2027-06-17
supersedes: []
---

# Migration Guide

## 0.434.0 to 0.435.0 Refused resumes that keep the session (#1707)

**No action** or data migration is needed. The API change is additive and the
AI schema module stays at `0.95.0`.

Claude Code, Codex app-server and Grok ACP now
[keep a retained session](docs/local-harness.md#refusals-that-keep-a-retained-session)
when they refuse its resume before starting a process. Four things look
different to a host:

- The binding returns to `active` with an
  `ai.provider_session.claim_released` audit event. It no longer moves to
  `cleanup_required`, and no `provider_session_reset` follows.
- Codex app-server and Grok ACP report the refusal as
  `RejectedBeforeDispatch`. Its reservation is released at once and is no longer
  left for reconciliation as uncertain.
- A run whose resume Codex app-server or Grok ACP refused this way no longer ends
  as `recovery_required`. The read-only coordinator tries it again, within its
  retry limit. The supervised coordinator closes it as `failed` with
  `provider_pre_transport_failed`. Monitoring that counts run states shows this.
- Direct callers of these providers receive
  `ProviderError::RetainedSessionUnused` in place of `RateLimited` for a refused
  resume. Its failure category is still `RateLimit`. Refused session creation
  still returns `RateLimited`.

Your own `AiProvider` keeps its behavior until it returns the new error. Return
it only when the resume started no process, sent nothing and changed nothing in
the stored session. An `AiProviderSessionService` of your own keeps cleaning up
until it implements `release_unused_claim` with every check its documentation
lists.

## 0.433.0 to 0.434.0 tenant isolation in every summary (#184)

**Action needed** if you list `AiSessionSummary`, `AiRunSummary`,
`AiMessageSummary` or `AiAttachmentSummary` in your schema and your users have
a tenant claim.

A caller signed in to one tenant no longer sees their own sessions from another
tenant, or from no tenant, in these summaries. The runs, messages and
attachments of those sessions disappear with them, from lists, detail reads,
relations, counts and `Changed` events. They look exactly like rows that do not
exist. Before, they were visible if your `AiAccessPolicy` allowed them. Approval
summaries already worked this way.

Existing rows are unchanged and no data migration is needed. The AI schema
module stays at `0.95.0`, and no index is needed. GraphQL SDL and Rust APIs are
unchanged. The older session services and roots, such as `aiSessions`, behave as
before.

Check before you upgrade:

1. **Which tenants your sessions name.** This read-only query shows them:

   ```sql
   SELECT tenant_id, COUNT(*) FROM graphql_orm_ai_sessions
   WHERE deleted_at IS NULL AND state IN ('active', 'archived')
   GROUP BY tenant_id;
   ```

   On SQL Server, that query can merge tenants that differ only in case or
   trailing spaces. Use this one instead:

   ```sql
   SELECT tenant_id COLLATE Latin1_General_100_BIN2 AS tenant_id,
          DATALENGTH(tenant_id) AS bytes, COUNT(*) AS sessions
   FROM graphql_orm_ai_sessions
   WHERE deleted_at IS NULL AND state IN ('active', 'archived')
   GROUP BY tenant_id COLLATE Latin1_General_100_BIN2, DATALENGTH(tenant_id);
   ```

   Sessions with `NULL` are hidden from every caller that has a tenant claim.
   Do not edit `tenant_id` in place to bring them back: the tenant is also part
   of the session's scope key, its policy rows and the scope given to your
   content protector. See
   [recovery and restore](docs/recovery-and-restore.md#sessions-whose-owner-differs-from-a-run).
2. **That stored tenants and claims match character for character.** Case and
   spaces count, even if your database treats them as equal. Compare
   `AiScope::tenant_id`, as used when your host creates sessions, with the tenant
   claim in your tokens.
3. **That new sessions name the tenant.** Creating a session takes the tenant
   from the client's input and does not compare it with the claim. If a client
   leaves it out, the session is created, but these summaries never show it to
   callers with a tenant claim. Make clients send the tenant, or refuse the
   create in `AiAccessPolicy::can_access_scope`.
4. **Whether a view must span tenants.** Users who work in several tenants now
   need a token for each one. For now, the older session services can still list
   across tenants, if your `AiAccessPolicy` allows it.
5. **That your policy handles callers without a tenant claim**, including every
   API token. The crate adds no tenant restriction for them, as before.

If none of your users have a tenant claim, nothing changes. An empty string
counts as a claim. See
[tenant isolation](docs/policy-safe-projections.md#tenant-isolation).

## 0.432.0 to 0.433.0 Settings reports from ACP harnesses (#1240, #1708, #1709)

**No action** or data migration is needed. Public APIs, configuration and AI
schema module `0.95.0` are unchanged.

**Grok.** During a prompt, a report of the session's settings continues the turn
only when it exactly repeats the registered model and reasoning effort. A report
with any other option or field, or of a mode change, now ends the turn with
`ProtocolViolation`. The accepted shapes are the ones the
[audited Grok source](docs/local-harness.md#grok-acp-adapter-and-admission-boundary)
sends. If a turn ends this way, check whether the isolated Grok process is the
audited version and whether something changed its settings.

**Antigravity.** Production launches remain disabled
(`REVIEWED_OFFICIAL_RELEASES` is still empty), so no deployed host is affected.

- A configuration update may only repeat the pinned model. Any other field ends
  the turn.
- The adapter's own check for runtime approval and pause replies now works. The
  runtime already refused these replies, so none reached a model.
- The OS-user lease unlocks its file when it ends. A child process that another
  thread is starting can no longer hold it for a moment longer.

The release also adds tests for the
[policy-safe projections](docs/policy-safe-projections.md#tests) (#184, #1657).
Their columns and access rules are unchanged.

## 0.431.1 to 0.432.0 Claude Code retained sessions (#1239)

**No action** or data migration is needed. Retained sessions are off by
default, and run-scoped registrations keep their identity, launch arguments and
behavior. Existing `AiClaudeCodeProcessFactory` and `AiClaudeCodeRunProcess`
implementations compile unchanged; the new trait methods have refusing
defaults. The AI schema module stays at `0.95.0`: retained sessions use the
existing provider-session records.

To opt in, follow the [storage and factory requirements](docs/local-harness.md#claude-code-retained-sessions),
register the deletion service with `AiProviderSessionDeletionRouter`, and pass
`excluded_session_ids()` to every local transcript scan of the same config root.
Use a separate profile to keep offering run-scoped turns. Turning the option on
for an existing profile changes its registration identity.

The factory must set the [launch variables](docs/local-harness.md#factory) and
declare it with `applies_session_environment`. They replace `HOME`, so the
login must live in the config root.

A resume that is refused before dispatch
[ends the conversation](docs/local-harness.md#resume-checks). From 0.435.0,
[refusals such as full process capacity](#04340-to-04350-refused-resumes-that-keep-the-session-1707)
do not.

Retained sessions can also [wait for an approval](docs/local-harness.md#approvals).
Run-scoped registrations still refuse approval continuations.

Claude Code then keeps prompts, answers and resolved entity references on disk
until the session is deleted. Review the [unverified behavior](docs/local-harness.md#what-was-checked-and-what-was-not)
before enabling this in production.

## 0.431.0 to 0.431.1 Antigravity verified descriptor launch (#1240)

**No action** and no data migration needed. `AntigravityProductionLauncher`
now wires verified descriptor-based execution (Linux `/proc/self/fd/<fd>`
requiring kernel `procfs` with `PROC_SUPER_MAGIC` verification; macOS
read-only `ST_RDONLY` mount check is source-reviewed only and not yet
compiled/tested on macOS), spawn cancellation fencing, and `ChildGuard` stdio
handoff with the provider's `turn_timeout` frame deadline. Production launches
remain disabled (`REVIEWED_OFFICIAL_RELEASES` is still empty). Public APIs,
configuration, and AI schema module `0.95.0` are unchanged.

## 0.430.3 to 0.431.0 Settled usage summaries (#1657)

**No action** or data migration is needed. The AI schema module stays at
`0.95.0`. Existing detailed usage queries and their grants are unchanged.

To opt in, mount `AiUsageSummaryQueryRoot` and call
`AiAdminProjection::with_usage_summaries` with a dedicated host policy.
Grant `OwnPrincipal` for personal counts. Grant `WholeScope` only where
the host permits reading other principals' counts. Both require a verified
request binding and current scope and session access. Review the
[visible fields and read window](docs/policy-safe-projections.md#settled-usage).
AI tools cannot select the new root, even if a host uses the same field name.

## 0.430.2 to 0.430.3 Claude Code streaming tests (#1239)

**No action** or data migration is needed. The new scripted transcripts
exercise the existing adapter. Runtime behavior, public APIs and AI schema
module `0.95.0` are unchanged.

## 0.430.1 to 0.430.2 Antigravity child ownership (#1240)

**No action** and no data migration needed. Only synthetic launchers use the
[private child guard](docs/local-harness.md#antigravity-acp-adapter-and-strict-tos-boundary).
Production launches remain disabled. Public APIs, configuration and AI schema
module `0.95.0` are unchanged.

## 0.430.0 to 0.430.1 Quota query tests (#1686)

**No action** or data migration is needed. Only the tests and CI coverage
changed. The AI schema module remains at `0.95.0`.

## 0.429.3 to 0.430.0 Administrative lists (#1657)

**No action** and no data migration needed. The AI schema module remains at
`0.95.0`. Existing schemas, grants and service reads are unchanged.

To opt in, follow the [host wiring](docs/policy-safe-projections.md#administrative-lists).
Mount only the required query roots, use `AiAdminProjection::install` in
place of `AiProjectionPolicy::install_with`, and register each list's
configuration policy separately. Pass a fresh binding for the authenticated
principal and host-verified scope on every request. Composed schemas must
select the AI root set. Host repository policies must permit the relevant
configuration records. Both lists preserve the service's row restrictions.
A malformed policy on any visible provider profile refuses the whole list,
including filtered requests. No usage, quota or subscription access is implied.
The control-plane inventory reserves `aiBudgetPolicySummaries` and
`aiProviderProfileSummaries` for AI, so tool documents cannot select them
even when the host omits the roots.

## 0.429.2 to 0.429.3 Antigravity stdio (#1240)

**No action** and no data migration needed. The [private stdio transport](docs/local-harness.md#antigravity-acp-adapter-and-strict-tos-boundary)
accepts already-owned child pipes. Production launches remain disabled.
Public APIs, configuration and AI schema module `0.95.0` are unchanged.

## 0.429.1 to 0.429.2 Antigravity launch verification (#1240)

**No action** and no data migration needed. The private verifier now bounds
the stdout drain even after the probe exits. Production admission remains
closed. Before any future enablement, review the
[exclusive child reaping requirement](docs/local-harness.md#antigravity-acp-adapter-and-strict-tos-boundary).
The public API, configuration and AI schema module `0.95.0` are unchanged.

## 0.429.0 to 0.429.1 Regression coverage

**No action**. This patch changes tests only. No host changes or data migration
are needed. The AI schema module remains at `0.95.0`.

## 0.428.0 to 0.429.0 Claude Code quota observations (#1239)

**No action** and no data migration needed. The AI schema module stays at
`0.95.0`. Existing factories continue to validate and discard quota events.

To opt in under `provider-claude-code`, set the registration's
`with_provider_instance_id` and use `AiClaudeCodeWireProcess::with_quota_observer`
in the trusted factory. Follow the [host consent, identity and freshness rules](docs/local-harness.md#claude-code-quota-observations)
before merging an observation.

## 0.427.0 to 0.428.0 Projection subscriptions (#184)

**No data migration is needed.** The AI schema module remains at `0.95.0`
with identical table metadata and fingerprint.

**Action needed** for Rust `AiProjectionPolicyConfig` struct literals.
Replace literals with `AiProjectionPolicyConfig::new(access)` for query-only
behaviour. If the literal supplied an approval policy, chain
`.with_approvals(approvals)`. The subscription resolver is private so the
policy can guard it at configuration time.

Review and regenerate pinned SDL and operation
catalogues for the additive `ai*SummaryChanged` roots in single sets.
`install` and an unmodified `new` keep delivery disabled, with
`AUTHORIZATION_MISCONFIGURED` at subscription admission.

To opt in, use `install_with` and `with_changed_subscriptions(resolver)`.
Composed hosts must also select `generated_subscriptions: "all"` on the
`ai` set and share the writer's event bus. Approval delivery additionally
requires `with_approvals`. When sets share a backend, mount each source
projection alongside its parent to receive identified child updates. See [wiring and delivery](docs/policy-safe-projections.md#changed-subscriptions)
for the SQL Server pool constraint and authority requirements.

Child changes increase parent event volume. Refetch after lag or disconnect.
Visibility loss is silent and there are no direct delete frames. Keep
`aiSessionEvents` for durable history.

## 0.426.0 to 0.427.0 Approval summaries (#184)

**No data migration is needed.** `AI_SCHEMA_MODULE_VERSION` stays `"0.95.0"`.
The SDL gains `AiSessionSummary.approvals` even in schemas that list only
the four original projections.

**Action needed** for composed hosts and Rust struct literals.

- In `compose_schema_roots!`, add `AiApprovalSummary` to the four original
  projections in the `ai` root set even if you keep `AiProjectionPolicy::install`.
  This adds the approval query roots and lets the relation reach
  `AiProjectionPolicy`. Without approval authority, both return
  `AUTHORIZATION_MISCONFIGURED` and no approval data.
- Initialize `approvals: Vec::new()` in `AiSessionSummary` struct literals.
  Previously serialized summaries deserialize with an empty list.

If you omit `AiApprovalSummary`, existing queries keep working. When multiple
root sets share a backend, the missing `EntityDatabase` binding causes
`AiSessionSummary.approvals` to fail with `INTERNAL_ERROR` before the policy
runs. A single `schema_roots!` set with the four original projections and
`AiProjectionPolicy::install` still returns `AUTHORIZATION_MISCONFIGURED` on
that field. Neither error exposes approval data.

To enable reads, list `AiApprovalSummary` alongside the session projection and use
`AiProjectionPolicy::install_with` with
`AiProjectionPolicyConfig::new(access).with_approvals(approvals)`.
Read the [authority and expiry rules](docs/policy-safe-projections.md#approval-authority)
before enabling this owner-only metadata view. Keep using `aiApprovals` for
non-owner approvers or bound-resource decisions.

## 0.425.0 to 0.426.0: Antigravity ACP provider Slice A and control-plane restrictions (#1240)

**Action needed** only if your host calls `pool_harness_quotas`,
`apply_quota_update`, `resolve_quota_after_probe`, or the GraphQL quota queries
(`aiHarnessPooledQuota`, `aiHarnessQuotas`, `aiHarnessQuota`) for
`AiHarnessDriverKind::ANTIGRAVITY`. **No data migration is needed**
(`AI_SCHEMA_MODULE_VERSION` remains `"0.95.0"`), and there is no GraphQL SDL
change.

- **Always-on Antigravity quota and pooling blocks (even with feature OFF):**
  - `pool_harness_quotas(AiHarnessDriverKind::antigravity(), ...)` now returns
    `Err(AiError::InvalidInput)` for all inputs (including empty and
    single-element slices).
  - GraphQL `aiHarnessPooledQuota` and `aiHarnessQuotas(driverKind: "antigravity")`
    fail closed immediately after authorization and before `AiHarnessQuotaService`
    lookup; mixed `aiHarnessQuotas` lists exclude `antigravity` while keeping
    Codex, Claude Code, and Grok ACP intact.
  - `apply_quota_update` and `resolve_quota_after_probe` reject `antigravity`,
    and `AiHarnessQuotaSnapshot::validate` rejects forged `antigravity` windows,
    reset credits, spend caps, credential fingerprints, or `ProbeFailed` states.
- **Opt-in `provider-antigravity-acp` feature (off by default):**
  - Exposes `AiAntigravityAcpProvider` bound to `local_harness:acp:antigravity`
    with a narrow constructor requiring validated `AiAntigravityAcpRegistration`
    (exact 3 canonical Fixed Broker tools, `BrokerOnly`, mandatory trusted
    non-world-writable `os_lock_dir` for cross-process `O_NOFOLLOW` `flock`
    leasing — **deployment prerequisite:** all host processes for an isolated
    OS user must share the same canonical `os_lock_dir` and inode namespace
    for cross-process exclusion) and a trusted host
    `AiAntigravityInteractiveAuthorizer` (with public pre-issuance via
    non-`Clone` one-shot `AiAntigravityInteractiveGrant::new` /
    `for_run_lease` bound to a `UserSession` principal, `AiScope`, and
    borrowed host `&AiAntigravityUiSessionHandle`).
  - Hosts retain ownership of the non-`Clone` `AiAntigravityUiSessionHandle`
    for the foreground human UI connection; calling `disconnect()` or dropping
    the host handle immediately revokes pending grants and synchronously
    terminates any bound active process, while grants and active turns hold
    only read-only `AiAntigravityUiSessionObserver` handles. All
    `AiAntigravityAcpProvider` and `AiAntigravityInteractiveGrantService`
    instances share a process-wide ledger. A failure before invoking the
    launcher releases the reservation and allows a retry with a fresh grant.
    Invoking the launcher consumes the binding even if startup fails or the
    future is dropped before a prompt is sent. This holds across stream
    EOF, drop, and provider replacement. The ledger rejects new bindings
    with `ProviderError::Rejected` at `4,096` reserved or consumed bindings.
    Consumed keys never expire or get evicted in-process. Across full OS
    process restarts, durable run-claim ownership and monotonic lease-generation
    advancement in `OrmAiRunService` prevent reusing an old claim.
  - Production official binary admission remains **closed** in Slice A (empty
    reviewed allowlist -> `AiProviderLaunchRefusal::VersionUnsupported`) until
    an audited official `antigravity-acp` release proves binary digest, fixed
    argv, native isolation, personal OAuth, and authoritative usage, and the
    Slice B pre-enablement launch gates are closed.
  - Rate limits, auth loss, crashes, and unknown outcomes stop for manual
    review; never configure automatic retries, failover, or account rotation.
- **Grok ACP write-fence hardening (No action):**
  - `provider-grok-acp` shares the internal `providers/acp::FencedTransport`,
    which now also poisons the write fence when a normal (non-resolved) frame
    write errors or is dropped after polling so no subsequent frame can trail
    partial bytes. Existing Grok public APIs and normal turn behavior are
    unchanged.

## 0.424.1 to 0.425.0: Claude Code local harness provider Slice A (#1239)

**No action.** No data migration is needed (`AI_SCHEMA_MODULE_VERSION` remains
`"0.95.0"`), and there is no breaking Rust API, GraphQL SDL, feature/default,
or persistence change.

- The new `provider-claude-code` Cargo feature is opt-in and disabled by
  default. Enabling it adds zero new third-party crate dependencies and does
  not enable `tokio/process` or depend on `graphql-orm-ai-harnesses`.
- Hosts adopting `AiClaudeCodeProvider` in Slice A supply a trusted
  `AiClaudeCodeProcessFactory` and bounded `AiClaudeCodeWireTransport` running
  the attested resolved regular `claude` executable with
  `registration.launch_arguments()` verbatim, `Command::env_clear()`,
  `AiClaudeCodeLaunchProfile::hardening_environment()`, an isolated
  service-account `CLAUDE_CONFIG_DIR` signed in via `claude auth login` (never
  `--bare`), no managed-policy settings or managed hooks, and whole-tree kill.
- Slice A runs in run-scoped `BrokerOnly` mode (`--no-session-persistence`) and
  declares `provider_retained_continuation = false`, so supervised approval
  park/resume is refused cleanly at plan time until Slice B adds retained
  sessions and deletion.
- `AiClaudeCodeProvider` records `cache_write_input_tokens`,
  `harness_kind = "claude_code"`, and optional `provider_instance_id` through
  the existing `AiBudgetService::reconcile_with_usage_details` hook while
  keeping `ProviderEvent::Usage` unchanged.

## 0.424.0 to 0.424.1: principal outage handling and forwarded row-policy hooks (#1640, #248, #255)

**No action.** There is no breaking Rust API, GraphQL SDL, feature/default, or
persistence change (`AI_SCHEMA_MODULE_VERSION` stays `"0.95.0"`), and no data
migration is needed. Update `graphql-orm` and `graphql-orm-macros` to 0.337.0
with this release.

- When a host's `CurrentPrincipalResolver` returns an explicit transient
  dependency outage (`AuthError::AuthServiceUnavailable`, `AuthError::Store`)
  or timed rate-limit/abuse-control backoff (`AuthError::AuthThrottled`,
  `AuthError::AuthLocked`) during tool execution, preauthorization
  (`AiRuntime::preauthorize_tool`, `AiRuntime::preauthorize_prepared_mutation`,
  `AiRuntime::preauthorize_query_capability`), or approved execution
  (`AiRuntime::execute_approved_tool`,
  `AiRuntime::execute_approved_prepared_mutation`), `AuthenticatedToolBridge`
  now preserves it as `ToolExecutionError::AuthorityUnavailable` rather than
  collapsing it into `ToolExecutionError::Reauthorization`.
- Without durable provenance, runtime callers receive
  `AiError::ToolAuthorityUnavailable` (`AI_TOOL_AUTHORITY_UNAVAILABLE`) without
  needing a substitute principal, and the model receives the retryable
  `temporarily_unavailable` failure envelope. With durable provenance, the
  bridge attests `ToolPreExecutionRejectionReason::TemporarilyUnavailable`
  (`not_started_temporarily_unavailable`) with zero host context-factory or
  executor calls and without replaying consumed one-shot approvals.
- Genuine refusals, expired `PrincipalReference` deadlines (checked before
  invoking the host resolver and again on error), expired `ResolvedPrincipal`
  values (checked against the resolver's injected clock as well as
  `resolved_at`), delegated or narrowed stored references, and changed bindings
  remain denials (`ReauthorizationFailed` / `AuthenticationRequired` /
  `Forbidden`), never `ToolAuthorityUnavailable`. Pre-resolver/on-error
  reference expiry enforcement and injected-clock principal expiry checks in
  `AiCurrentPrincipalResolver` also apply to durable callers.
- `AiRuntime::preauthorize_prepared_mutation` now maps bridge errors through
  `AiRuntime::map_tool_execution_error`, matching `preauthorize_tool`:
  identity-service outages and timed backoffs return
  `AiError::ToolAuthorityUnavailable`, reauthorization failures return
  `AiError::ReauthorizationFailed`, stale contract or invalid target errors
  return `AiError::ToolExecutionFailed`, and policy denials continue to return
  `AiError::Forbidden` (instead of flattening all non-policy bridge errors to
  `Forbidden`).
- `AiProjectionPolicy` now forwards `RowPolicy::relation_read_predicate` for
  host entities to the wrapped host row policy, so hosts using opt-in
  relation-scoped `ReadPredicate` narrowing (graphql-orm #248) keep that
  behavior with `AiProjectionPolicy` installed. When either `parent_entity` or
  `target_entity` is one of the four AI projections, `AiProjectionPolicy`
  checks wiring and returns `Ok(None)` without invoking the wrapped host
  policy, keeping the projection's own `read_visibility` and `can_read_row`
  authoritative.
- `AiProjectionPolicy` now forwards `RowPolicy::can_read_relation_transition`
  for host entities to the wrapped host row policy. A host that overrides it to
  let generated `Changed` subscriptions invalidate a former parent gets that
  behavior with the wrapper installed; before, the wrapper fell back to the
  trait's default denial. A host that does not override it keeps the default
  denial, and a relation transition naming one of the AI projections is always
  denied.

## 0.423.1 to 0.424.0: retryable authority outages and policy-safe read-only projections (#1631, #184)

**No action.** There is no breaking Rust API, existing GraphQL SDL, feature/default,
or persistence change (`AI_SCHEMA_MODULE_VERSION` stays `"0.95.0"`), and no data
migration is needed. Update `graphql-orm-ai-tool-profiles` to 0.54.0 with this
release.

### 0.423.1 to 0.424.0: retryable authority outages (#1631)

- An `AiRemoteGraphqlAuthorityIssuer` or `GraphqlRequestContextFactory` may
  return `ToolExecutionError::AuthorityUnavailable` when its authority service
  gives no answer (unreachable, timeout, 5xx). Keep
  `ToolExecutionError::Authorization` for a completed refusal. Hosts that
  returned `RequestContext` as a workaround may switch.
- Direct runtime callers receive `AiError::ToolAuthorityUnavailable`
  (`AI_TOOL_AUTHORITY_UNAVAILABLE`) and may retry later with fresh authority.
  The model receives `{"code": "temporarily_unavailable", "retryable": true}`.
  A registered tool invocation with durable provenance records
  `not_started_temporarily_unavailable`. A generated automatic mutation has no
  such provenance, so an outage there still ends recovery-required, as other
  unattested pre-executor failures already do.
- An executor or transport that returns `AuthorityUnavailable` for a mutation
  (or any other operation that is not a query)
  after it was invoked is treated as an uncertain `Execution` failure; return
  the outage before transport instead.

### 0.423.1 to 0.424.0: policy-safe read-only projections (#184)

The projection change is additive: new public Rust items and GraphQL types that
appear only in a schema that lists them. There is no persistence change
(`AI_SCHEMA_MODULE_VERSION` stays `"0.95.0"`, the module fingerprint and backup
identity are unchanged), no change to existing roots, and no data migration.

To expose AI sessions, runs, messages and attachments through generated host
roots and relations, opt in:

1. List `AiSessionSummary`, `AiRunSummary`, `AiMessageSummary` and
   `AiAttachmentSummary` in the host's `schema_roots!`, or in their own
   `external_read_only` root set of `compose_schema_roots!`. With graphql-orm
   0.335.0 or later that set may share the host's backend: give both sets a
   distinct `source_label`, open a second handle on the same pool with
   `with_schema_policy(SchemaPolicy::ExternalReadOnly)` and
   `with_source_label(...)`, and install the policy on it:

   ```rust,ignore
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
               entities: [AiSessionSummary, AiRunSummary, AiMessageSummary, AiAttachmentSummary],
           },
       },
   }
   ```

2. Install the policy on the handle that serves the projections with
   `AiProjectionPolicy::install(&mut database, access_policy, host_entity_policy, host_row_policy)`,
   which wraps the host's own entity and row policies in one call, and
   configure an `AuthorizedScanConfig`. Installing only one half, or using
   `AuthorizationMode::LegacyPermissive`, fails every projection read closed
   with `AUTHORIZATION_MISCONFIGURED`.
3. Keep building migration and backup targets from the host's own entities
   plus `AiSchemaModule`, never from a target that lists the projections: a
   single `managed` `schema_roots!` that lists them includes them in its
   `graphql_orm_schema_target()`.
4. Filter child list roots by `sessionId`, and size `AuthorizedScanConfig` for
   them: each run, message or attachment row reads its parent session and asks
   `AiAccessPolicy` again, per row and per request.

See [policy-safe AI projections](docs/policy-safe-projections.md).

## 0.423.0 to 0.423.1: harness tolerance and retained-turn adapter-lookup follow-ups (#1615)

**No action.** There is no Rust API, GraphQL SDL, feature/default, or
persistence change (`AI_SCHEMA_MODULE_VERSION` stays `"0.95.0"`), and no data
migration is needed.

- Known JSON Lines events now refuse any `"id"` key (including `"id": null`),
  matching unknown JSON Lines events, Codex, and Grok.
- Harness tolerance discriminator checks now catch
  `finishReason: "content_filter"`, `status: "rate_limited"`,
  `status: "ratelimited"`, `severity: "fatal"`, `filters`, and versioned
  discriminator keys such as `statusV2: "failed"` while keeping benign fields
  such as `finishReason: "length"`, `mimeType: "text/plain"`, and
  `status: "thinking"` accepted. Unknown field or notification names containing
  `filter`, `filters`, `limited`, or `fatal` (such as `filterName`,
  `activeFilter`, `isLimited`, `rateLimited`, `fatal`, or `ui/filter`) are now
  refused by the heuristic whereas `0.423.0` accepted them.
- Retained-session turns for an unregistered provider kind/profile now record
  `ProviderError::UnknownAdapter` and return
  `AiError::PreTransportProviderFailed` before session creation or binding
  (matching stateless turns), so coordinators classify the failure as
  not-started/retryable rather than uncertain (`RecoveryRequired`).

## 0.421.0 to 0.423.0: provider adapters by identity and neutral provider errors (#1036)

From 0.419.0, first follow
[0.419.0 to 0.420.0](#04190-to-04200-retry-evidence-and-parked-ordinary-approvals-1586-1600-1601)
and [0.420.0 to 0.421.0](#04200-to-04210-answers-recorded-on-the-run-row-1606),
which include AI schema module `0.95.0`.

**Action needed** if your code does one of these:

- implements `AiProvider`;
- calls a provider method of `AiRuntime` with a `ProviderKind`;
- matches on `ProviderError::CodexVersionRefused`, `NewlyBoundTurnRejected` or
  `RetainedTurnRejected`, or stores or alerts on their diagnostic codes;
- registers a Codex or Grok adapter (check the profile IDs, step 2);
- drives `AiCodexAppServerProtocolActor` from its own process adapter (step 5).

Nothing changes in the database beyond 0.421.0. `AI_SCHEMA_MODULE_VERSION` stays
`"0.95.0"`, existing rows and protected payloads keep their meaning, and backups
restore as before. The GraphQL schema is the same. You can go back to 0.421.0 at any
time, as long as the runtime holds at most one local harness again.

### 1. Adapter identity

`AiProvider::adapter_id` replaces `provider_kind`. Return
`ProviderAdapterId::for_kind` when your adapter is the only one of its kind. That is
the previous behaviour.

```rust
// Before
fn provider_kind(&self) -> ProviderKind {
    ProviderKind::OpenAiCompatible
}

// After
fn adapter_id(&self) -> ProviderAdapterId {
    ProviderAdapterId::for_kind(ProviderKind::OpenAiCompatible)
}
```

An adapter that wraps another one returns the inner `adapter_id()`. An adapter that
serves one profile, next to others of the same kind, stores
`ProviderAdapterId::for_profile(kind, profile_id)?` and returns a clone.

These `AiRuntime` methods take `&ProviderAdapterId` in place of `&ProviderKind`:
`provider_capabilities`, `stream_provider`, `dispatch_provider`,
`stream_provider_with_dynamic_tools`, `dispatch_provider_with_dynamic_tools`,
`interrupt_provider_run`, `close_provider_run`, `submit_provider_background` and
`retrieve_provider_background`. Resolve the identity from the values that the call
already has, and refuse when there is none:

```rust
// Before
runtime.interrupt_provider_run(&ProviderKind::LocalHarness, &binding).await?;

// After
let adapter = runtime
    .provider_adapter(&ProviderKind::LocalHarness, descriptor.provider_profile_id())
    .ok_or(ProviderError::UnknownAdapter)?;
runtime.interrupt_provider_run(adapter, &binding).await?;
```

Hosts that run turns only through `AiProviderCallExecutor`, the coordinators or the
background services have no call to change.

### 2. Profile IDs of Codex and Grok

`AiCodexAppServerProvider` and `AiGrokAcpProvider` are now registered under the
`provider_profile_id` of their registration. The `provider_profile_id` in the egress
manifest and in the session descriptor must be the same string. These adapters
already refused a manifest with another profile; the refusal now comes before the
budget reservation, as `AiError::PreTransportProviderFailed`.

`provider_with_compaction_admission` refuses a profile that differs from the one the
adapter is bound to.

### 3. Optional: several harnesses in one runtime

```rust
// Before: the second registration failed with AiError::AlreadyExists,
// so each harness needed its own runtime.
let runtime = builder.provider(Arc::new(codex))?.build()?;

// After
let runtime = builder
    .provider(Arc::new(codex))? // registration profile "codex-local"
    .provider(Arc::new(grok))?  // registration profile "grok-local"
    .build()?;
```

When you add a second harness, also check the following:

- **Routing names.** If the `profile_id` of your `AiSessionExecutionSelection` values
  is not itself the provider profile, add
  `.execution_route("fast", ProviderAdapterId::for_profile(ProviderKind::LocalHarness, "grok-local")?)?`.
  Without a route, turns and tool calls of such a session are refused once two
  harnesses are registered.
- **Run selection reader.** With two adapters of one kind, every turn of that kind
  is checked against the adapter that the run's selection routes to, before a
  budget is reserved and before a retained session is created or bound. Install
  the reader on the executor; without it those turns are refused as not started,
  with `AiError::PreTransportProviderFailed`:

  ```rust
  let executor = AiProviderCallExecutor::new(/* as before */)
      .with_context_compaction_selection_reader(Arc::new(
          OrmAiRunExecutionSelectionReader::new(/* as for compaction */),
      ));
  ```

  A run without a selection is not compared. Context compaction does not use
  execution routes: a routed selection whose name is not a provider profile cannot
  compact and fails closed.
- **Session cleanup.** Give the cleanup worker one router in place of one deletion
  service. With a single harness, the single service still works:

  ```rust
  let deletion = AiProviderSessionDeletionRouter::new()
      .with_service(codex_id, Arc::new(codex_deletion))?
      .with_service(grok_id, Arc::new(grok_deletion))?;
  ```
- **JSON Lines harnesses.** `AiLocalHarnessProvider` serves every profile by default
  and then refuses company. Bind it with `.with_provider_profile("my-harness")?`.
- **Prices and budgets** are kept per provider kind and model, as before. Use
  different logical model names or pricing policy versions if two harnesses must not
  share them.
- **Never reuse a profile ID** for another harness, account or state directory.

### 4. Provider errors

| Before | After |
| --- | --- |
| `AiCodexBoundTurnRejection` | `AiProviderBoundTurnRejection`, same variants |
| `AiCodexRetainedTurnRejection` | `AiProviderRetainedTurnRejection`, same variants |
| `ProviderError::CodexVersionRefused(readiness)` | `ProviderError::LaunchRefused(refusal)` with `AiProviderLaunchRefusal` |
| `ProviderError::Unsupported` for an unregistered kind | `ProviderError::UnknownAdapter` |

```rust
// Before
Err(ProviderError::CodexVersionRefused(readiness)) => alert(readiness.reason_code()),

// After
Err(ProviderError::LaunchRefused(refusal)) => alert(refusal.as_str()),
```

These diagnostic codes changed. They appear in the text of the error and in what an
`AiProviderFailureDiagnosticSink` receives. They are in no row that this crate
writes and not on GraphQL, so only your own alerts or stored diagnostics can depend
on them:

| Before | After |
| --- | --- |
| `codex_bound_turn_*` (12 codes) | `provider_bound_turn_*`, same endings |
| `codex_retained_turn_request_validation`, `_process_admission`, `_resume_lifecycle`, `_preparation` | `provider_retained_turn_*`, same endings |
| `codex_version_unsupported` in a launch refusal | `provider_launch_version_unsupported` |
| `codex_version_missing` in a launch refusal | `provider_launch_evidence_missing` |
| `codex_version_unparseable` in a launch refusal | `provider_launch_version_unreadable` |
| `codex_version_probe_failed` in a launch refusal | `provider_launch_probe_failed` |
| `codex_version_identity_mismatch` in a launch refusal | `provider_launch_identity_mismatch` |

`AiCodexAppServerVersionReadiness::reason_code()` keeps the `codex_version_*` codes
for readiness checks; its new `launch_refusal()` gives the neutral value. All
`AiProviderFailureCategory` codes, which are stored as the safe error code of a run
and shown to clients, are unchanged.

### 5. Unknown protocol content of a harness

The Codex, Grok and JSON Lines adapters now drop unknown fields and notifications
that are informational by name, where they ended the turn before. Names are compared
token by token, so `createdAt` or `contextWindow` is dropped. Everything whose name
could report an effect, model output, an outcome, accounting or a reference to
another object is still refused, as is an outcome such as `timeout` under a
discriminator key, an unknown token counter, and a JSON Lines event whose type is a
known type in another spelling. Unknown fields of known JSON Lines events now follow
the rule too; before, they were ignored without a check. Read
[the rule](docs/local-harness.md#unknown-protocol-content).

The rule is a heuristic on names and discriminator values, not a proof. Keep
admitting only reviewed harness versions: that remains the primary guard.

If you drive `AiCodexAppServerProtocolActor` yourself, it can now return
`AiCodexAppServerInbound::IgnoredNotification` without
`with_ignored_read_state_notifications()`. Handle it as documented there: produce no
event, do not reset a liveness timer, do not extend a deadline, and read the next
frame. The usage notification that the actor returns now contains only the known
counters.

## 0.420.0 to 0.421.0: answers recorded on the run row (#1606)

**Action needed.** Apply AI schema module `0.95.0` (from `0.94.0`) before you
start the new version. It adds one nullable column,
`assistant_output_generation`, to `graphql_orm_ai_runs`. There is no data
migration, index, Rust API change or GraphQL change.

1. **Take a full backup** with the version you run now.
2. **Stop the AI workers and every host that uses the AI tables.** The new
   version reads the column, so it fails on a `0.94.0` table.
3. **Plan and apply the managed migration** with the 0.421.0 entities:

   ```rust
   use graphql_orm::graphql::orm::{ApplyOptions, OrmSchemaModule};

   let module = graphql_orm_ai::AiSchemaModule;
   let schema = database.schema();
   let plan = schema
       .plan_migration_to_entities("ai-0.95.0", "AI schema 0.95.0", module.entities())
       .await?;
   // SQLite and PostgreSQL. On SQL Server, run `plan.statements` with your
   // own DDL process, as before.
   schema.apply_migration(&plan, ApplyOptions::default()).await?;
   ```

   From `0.94.0` the plan has exactly one additive step, `AddColumn`: a nullable
   64-bit integer without a default. Stop and review it if it contains anything
   else. No row is rewritten, and existing rows read `NULL`; PostgreSQL and SQL
   Server take a short exclusive lock on the table.
4. **Start 0.421.0** and take a new full backup.

**What changes.** The transaction that stores the assistant answer of a run now
also writes the lease generation of that attempt to
`assistant_output_generation` on the run row. A run can store its answer and
then stop before it completes (a crash or a lost lease), and end as failed or be
cancelled. `retryAiRun` used to find the answer only through the message and
checkpoint rows. A handle that hides those rows (an ORM row policy, active
PostgreSQL row-level security) admitted the retry, and the new run asked the
provider again and stored a second answer. With the column set:

- `retryAiRun` refuses such a run as already answered
  (`retryRefusal: "already_answered"`) through every handle. The terminal event
  says `"admission": "refused_already_answered"`: `run_failed` or
  `run_cancelled`, and also `run_recovery_required` when expired-lease recovery
  or the closure after a restore closes an answered run that way.
- Owner cancellation of such a run is refused with `Conflict`, through every
  handle, as it already was when the answer could be read. The run completes.

No tool call was repeated before this change either; only the answer and its
provider cost were.

**Existing rows.** There is no backfill: an answer cannot be told from a hidden
message. A run whose answer was stored before the upgrade, or by an earlier
worker, has `NULL` and keeps the earlier rule: it is refused when the reader can
see the answer. Every run that stores its answer after the upgrade is covered.

**Backups.** The module version and fingerprint change. A 0.421.0 backup is
refused by `AiBackupRestorePreflight` on older builds. A backup from an older
module is reported as `OlderModule`, and its run rows do not have the new column,
so the ORM refuses to import them into `0.95.0` tables. Restore such a backup
with the release that made it, into that release's schema, and then follow the
steps above. The column is part of the ORM backup, and a restore keeps it.

**Going back to 0.420.0.** It ignores the column, so leave the column in place
and do not apply a plan that removes it. A value it left stays correct: it is
written only with an answer. Answers that 0.420.0 stores leave `NULL`, which
keeps the earlier rule after you upgrade again.

## 0.419.0 to 0.420.0: retry evidence and parked ordinary approvals (#1586, #1600, #1601)

**Action needed if** a host serves `retryAiRun` or runs AI workers through a
handle with an ORM row policy, under active PostgreSQL row-level security, or on
SQL Server; if you call `classify_run_retry` yourself; or if workers of several
versions run side by side. There is no schema, GraphQL or breaking Rust change,
and `AI_SCHEMA_MODULE_VERSION` remains `"0.94.0"`.

**`recovery_required` runs (#1600).** `retryAiRun` now also refuses such a run
when a consequential (non-read-only) tool call of it may have run, and
`classify_run_retry` refuses `RecoveryRequired` whenever
`consequential_tool_dispatch_possible` is `true`. Budget reservations prove that
no provider was asked only when no row can be hidden from the reader. Through a
handle with a row policy, under active row-level security, or on SQL Server, a
started run now counts as having asked a provider, so these retries are refused:

- every started `recovery_required` run;
- failed runs closed with `provider_budget_denied`,
  `provider_pre_transport_failed`, or an initial-plan code
  (`supervised_initial_plan_*`, `initial_plan_*`).

The `admission` of new terminal events follows the same rule. Failed runs with
other retryable codes are unchanged. Owners can still acknowledge these runs and
send the message again. To keep the earlier answer for runs on PostgreSQL or
SQLite, serve `retryAiRun` through a handle without a row policy and a role that
row-level security does not filter.

**Cancelled runs (#1586).** A cancelled run whose `effect_free_generation`
equals its `lease_generation` is retried without a consequential call and refused
after one, on every database and for every handle. Its cancellation records
`owner_cancelled`, no longer `owner_cancelled_effect_uncertain`, also when a call
row was missing or rows could be hidden. Runs that an earlier version cancelled
keep the code they have. A run without current evidence (written by an earlier
version) keeps the previous rule. A cancellation and the start of a call update
the run row under its row version, so a call that starts after the cancellation
read the run cannot start; actions that a native provider only prepared are
settled as before.

**Parked ordinary approvals (#1601).** `adopt_supervised_provider_turn` (and so
`execute_approved_claim`) now accepts a claim of an ordinary turn whose provider
session was parked for the approval, and `execute_approved` runs the approved
call with the committed budget reservation of the attempt that parked the turn
after checking the parked checkpoint, its source turn, that attempt's outcome for
the same provider response, the parked provider session, and that the
reservation is committed and settled; anything else is refused with `Conflict`. The batch saved after the action keeps the
budget reservation of the attempt that parked the turn, and
`adopt_supervised_tool_batch` and `recover_expired_leases` accept that.

**Several versions side by side.** A `0.419.0` or earlier worker refuses to
resume such a claim, as before, and its `recover_expired_leases` quarantines a
run with such a saved batch instead of continuing it. Nothing runs twice. Upgrade
all workers together.

**Waits parked before the upgrade.** Parking writes the same rows as before:
the parked checkpoint, its source turn and the parking attempt's outcome all
carry the turn's provider response, which every parked turn has (a retained turn
with tool calls cannot complete without one, and a provider session is parked
only for such a turn). A wait that `0.419.0` or earlier parked and that is still
open at the upgrade is therefore resumed by a `0.420.0` worker once approved.
Each claim that an earlier worker refused used one of the run's
`maximum_run_retries`; a run that already used them all closed as `failed` with
`approval_claim_retry_exhausted` and stays closed, and its owner can send the
message again.

## 0.418.0 to 0.419.0: active-session message retention under row filtering (#1593)

**Action needed if** the retention worker's database handle has an ORM row
policy, or its PostgreSQL role is subject to row-level security on an AI table,
and `message_retention_seconds` is enabled. Otherwise **No action**. There is
no schema migration, GraphQL SDL change, or breaking Rust API change, and
`AI_SCHEMA_MODULE_VERSION` remains `"0.94.0"`. Workers on `0.418.0` and
`0.419.0` can run side by side, though a `0.418.0` retention worker running on
a filtered handle can still purge active-session messages around hidden context
checkpoints or provider-session bindings; switch the retention worker to a
dedicated unfiltered handle and upgrade retention workers together.

### What changed

- **Active, archived, and pre-cutoff deleting message purging waits under row
  filtering:** whenever `OrmAiSessionRetentionService` cannot exclude row
  filtering (`recovery_filtering_excluded` is false)—even if the active ORM row
  policy or PostgreSQL RLS policy hides nothing—age-based message retention
  leaves every message, block, context checkpoint, and provider-session binding
  intact, increments `AiSessionRetentionReport::messages_blocked` only for
  eligible expired or unfinalized messages (zero for sessions with no messages
  or only fresh messages), and emits the pass-level `WARN` naming
  `orm_row_policy` or `database_row_security`. Give the retention worker a
  dedicated database handle with no ORM row policy registered and a PostgreSQL
  role for which row-level security is inactive on every AI table (see
  [bounded session retention](docs/session-retention.md#scheduling)).
- **Automatic repair of leftover context checkpoints on an unfiltered handle:**
  once retention runs on an unfiltered handle, active, archived, and pre-cutoff
  deleting sessions automatically find the earliest already-purged message
  (`content_purged_at IS NOT NULL`) and inspect context checkpoints in
  descending `through_sequence` order (`through_sequence DESC`, unique per session),
  stopping after one bounded read when every checkpoint sits strictly below
  `earliest_purged.sequence`. When covering checkpoints exist, each pass
  physically deletes up to `maximum_context_checkpoints_per_session` rows with
  `through_sequence >= earliest_purged.sequence` in constant-size pages
  (children before parents, draining across repeated passes if more covering
  checkpoints remain), counting the removed rows in
  `context_checkpoints_invalidated` without incrementing `messages_blocked`.
  This runs even if `message_retention_seconds` was later disabled, and keeps
  checkpoints strictly before the earliest purged message intact. Historical
  provider-session bindings left `active` by an earlier filtered pass are not
  retired retrospectively because a newly bound or rebound thread created after
  an earlier purge also advances `through_message_sequence` past that message.
  Because every turn renews `idle_expires_at`, an in-use session keeps reusing
  that leftover provider thread until `absolute_expires_at` (or
  `provider_expires_at`, when set, if earlier), unless
  `message_retention_seconds` is enabled and a later unfiltered purge of an
  unpurged message at or below `through_message_sequence` retires the binding.
  To clear a leftover thread sooner, archive the session (stopping further
  turns so `idle_expires_at` lapses) or delete the session (which moves the
  binding to `cleanup_required` directly); otherwise wait for
  `absolute_expires_at`.

## 0.417.0 to 0.418.0: automatic changes and claimed approvals are continued (#1591, #1592)

**Action needed if** you match on the closing codes of runs, if you implement
`AiAgentSupervisedCheckpointControl` yourself, or if workers of several versions
run side by side. There is no schema, GraphQL or breaking Rust change, and
`AI_SCHEMA_MODULE_VERSION` remains `"0.94.0"`.

**Automatic mutations.** A run that makes an automatic mutation with the ORM
checkpoint service now goes on to the next provider turn. Before, it always ended
as `recovery_required` with `automatic_mutation_checkpoint_uncertain`. Expect more
provider turns, and their cost, for such runs. The code is still written when the
checkpoint really cannot be saved. Runs that an earlier version closed stay
closed.

**Claimed approvals.** `recover_expired_leases` returns a run to
`waiting_approval`, and its approval to `approved`, when the worker that claimed
it stopped, or failed, before it used the approval.

- `AiRunRecoveryReport::requeued` counts these runs too.
- `claim_next_approved` offers the same approval again. The returned lease has a
  higher generation when the provider session of the wait was parked.
- `execute_approved_claim` may return an error before the approval is used, as
  before. Do not close the run then: let the lease run out. Keep calling
  `recover_expired_leases`.
- Each return uses one of the run's retries. After the last one the run closes as
  `failed` with the new code `approval_claim_retry_exhausted`, and its approval
  expires. `retryAiRun` allows a retry if the run had changed nothing before.
- To stop the action in the meantime, cancel the run, as before. An approval
  that a worker holds cannot be revoked; it can be once the claim is returned.

**Own checkpoint implementations.** The coordinator now reads `PersistenceFailed`
and `RuntimeNotReady` from `adopt_automatic` after the save, and from
`consume_automatic`, as temporary, like those of the other methods.

**Several versions side by side.** Nothing runs twice. But a worker of an earlier
version closes the work that this version keeps: its `recover_expired_leases`
closes a run with a stored automatic result or an unused claim as
`recovery_required`, and its `claim_next_approved` expires a parked approval that
was returned once (`approval_handoff_invalid`). Upgrade all workers together, or
accept that.

## 0.416.0 to 0.417.0: temporary failures do not close waiting work (#1527)

**Action needed if** your worker closes a run or wait itself after an error, if
you match on the closing codes of runs and waits, or if you implement a
coordinator checkpoint trait yourself. A change to your
`CurrentPrincipalResolver` is optional: it is needed only to let work survive an
outage of the identity service. There is no schema, GraphQL or breaking Rust
change, and `AI_SCHEMA_MODULE_VERSION` remains `"0.94.0"`.

Versions 0.416.0 and 0.417.0 can run side by side, and no call runs twice. But a
0.416.0 worker that runs `recover_expired_leases` still closes a run that lost
its lease while it resumed from a subscription wait, as
`lease_recovery_state_invalid`. It also closes waits on an outage, as before.
Upgrade all workers to get the new behavior for all work.

**Principal resolver.** An outage must be told from a refusal. These values of
`agql_auth::AuthError` say that the identity service cannot answer now:
`AuthServiceUnavailable`, `Store`, `AuthThrottled` and `AuthLocked` (the login
rate limit). Every other value refuses the principal and closes the work at
once, as before. So a resolver that returns, for example, `Forbidden` when its
own store is down compiles and is as safe as before, but still closes waiting
work. Return `AuthServiceUnavailable` there to keep the work. Never return one of the four
for a revoked or disabled account: the work would not run, but it would stay
open until the limits below.

**What stays open now, and for how long.**

| Work | Failure | Next try | End |
|---|---|---|---|
| Run with a completed tool batch, approved action or subscription outcome to adopt | Database, identity service or runtime gate cannot answer; a linked row cannot be read | After the lease and the recovery grace | After `maximum_run_retries`: `recovery_required`, `checkpoint_adoption_retry_exhausted` |
| The same run, while lease recovery cannot read a linked row | That row may be hidden | The next recovery pass. A pass counts as a retry at most once in 15 minutes | The same limit and code |
| Claimed subscription wait | The same, or the event source cannot answer | After the claim lapses | One hour after the wait's own timeout: `recovery_required`, `subscription_wait_overdue` |

In that time nothing is sent to the provider, no tool runs and no event is
delivered. Each try checks the principal, the policies and the rules again. A
completed change is not repeated: only its stored result is read.

**What a worker sees.**

- `execute_claimed` of both coordinators, and `execute_approved_claim`, return
  `PersistenceFailed` or `RuntimeNotReady` without closing the run. If your worker
  closes a run after an error, leave it open after these two. Run
  `recover_expired_leases` regularly, as before; it queues the run again.
- `OrmAiSubscriptionWaitService::process_next` returns the same two errors and
  leaves the wait open. Wait before the next call, as after any error.
- `subscription_claim_deadline_exceeded` is not written any more: a worker whose
  checks after an event take too long releases the wait, and the event is
  replayed. `subscription_event_validation_failed` is written only for an event
  that is really invalid.
- Stored content that is malformed or fails its protection check, and a
  protection policy for another scope, are refusals. The wait closes at once as
  `subscription_wait_graph_invalid` (damaged content) or
  `subscription_authority_revoked` (policy scope), a run with the codes of its
  coordinator. A content protector must therefore return `ValidationFailed` only
  for content that no later attempt can open, and `KeyUnavailable` for a key that
  it cannot get now.
- `retryAiRun` refuses a run that closed as `checkpoint_adoption_retry_exhausted`
  (`retryRefusal: "uncertain"`).
- The title-work and background-response services return `PersistenceFailed`
  instead of `ReauthorizationFailed` during an identity outage. They close
  nothing; schedule a retry.
- New audit actions: `ai.subscription_wait.overdue_closed`,
  `ai.subscription_wait.overdue_step_missing` and `ai.run.recovery_step_missing`,
  the last two when a step could not be read.

**Own checkpoint implementations.** If you implement `AiAgentCheckpointAdopter`
or `AiAgentSupervisedCheckpointControl`, the coordinator now reads
`PersistenceFailed` and `RuntimeNotReady` from the adopt and consume methods as
temporary, except from `consume_automatic`. Return another error, for
example `Conflict` or `ReauthorizationFailed`, when the checkpoint must not be
tried again.

**Work that an earlier version closed** stays closed.

## 0.415.0 to 0.416.0: session retention under row filtering and constant-size paging (#1568, #1577)

**Action needed if** the retention worker's database handle has an ORM row
policy, or its PostgreSQL role is subject to row-level security on an AI table.
Otherwise **No action** beyond updating `graphql-orm` to `0.333.6`.
`AI_SCHEMA_MODULE_VERSION` remains `"0.94.0"` with no schema migration, GraphQL
SDL change, or Rust API change. Once schema module `0.94.0` is applied, workers
on `0.415.0` and `0.416.0` can run together (do not mix `0.414.0` with
`0.415.0` or `0.416.0`; see the `0.414.0` to `0.415.0` section below).

### What operators newly see

- **Dedicated unfiltered handle required for `OrmAiSessionRetentionService`:**
  give the retention worker a dedicated database handle with **no ORM row
  policy registered** and a database role for which PostgreSQL row-level
  security is **inactive on every AI table** (`recovery_filtering_excluded` is
  true). Under earlier versions, a handle with PostgreSQL row-level security or
  an ORM row policy could purge a proposal while its item was hidden, delete an
  attachment while its artifact was hidden, delete a waiter while its adoption
  was hidden, or finalize a deleting session around hidden rows.
- **Blocked phases and pass-level warning on filtered handles:** while row
  filtering cannot be excluded—even when the active policy hides nothing—a
  deleting session skips proposal payload purges
  (`proposal_payload_purges_blocked`), attachment and artifact cleanup
  (`attachment_cleanups_blocked`), terminal subscription waiter deletion
  (`tool_payload_purges_blocked`), checkpoint-pointer clearing, append-only
  checkpoint deletion (`run_checkpoint_purges_blocked`), and finalization to
  `deleted`. Active and archived sessions skip expired run-checkpoint purges
  and increment `raw_checkpoint_purges_blocked` only when candidates actually
  exist to purge. Note that hidden rows in other tables (such as
  `AiMessageBlockRecord` or `AiRunRecord`) can still increment
  `sessions_failed`, a hidden `AiRetentionPolicyRecord` increments
  `sessions_not_ready`, and an ORM row policy hiding an `AiSessionRecord` fails
  the pass with `Forbidden`. Every pass where filtering cannot be excluded
  emits one pass-level `WARN` naming `orm_row_policy` or
  `database_row_security` so operators know which handle or database role to
  change.
- **Automatic repair on an unfiltered handle (still-`deleting` sessions only):**
  once retention moves to an unfiltered handle, sessions that are still in
  `deleting` automatically repair proposals marked `payload_purged_at` that
  still have unpurged `AiProposalItemRecord` rows and settle/remove orphaned
  `AiSubscriptionWaitAdoptionRecord` rows whose waiter was already deleted.
  Sessions that were already finalized to `deleted` by an earlier version are
  **not** visited or repaired automatically by the retention scan.
- **Auditing already-`deleted` sessions and orphaned attachment artifacts from
  earlier versions:** if retention previously ran on a filtered handle, run all
  18 read-only SQL queries in
  [bounded session retention](docs/session-retention.md#auditing-leftovers-of-sessions-already-finalized-to-deleted)
  on an unfiltered handle to detect leftovers on already-`deleted` sessions
  (proposals and items with content, unpurged tool calls, approvals, native
  approval candidates, subscription wait adoptions, attachments and artifacts,
  run and context checkpoints, messages with unpurged content, message blocks,
  session events, inbox events with unpurged payloads, subscription waiters,
  provider-session bindings, and unreleased stored provider responses) as well
  as orphaned `graphql_orm_ai_attachment_artifacts` rows whose parent
  `AiAttachmentRecord` was already deleted. Follow the documented guidance on
  treating Queries 7–9 as sensitive, keeping provider-session binding and
  stored-response rows until external deletion is confirmed, and avoiding
  ad-hoc manual SQL writes on rows that cannot safely be edited by hand (such
  as append-only `graphql_orm_ai_run_checkpoints` or re-entering `'deleting'`).
- **Higher retention limits without SQLite parameter-limit errors (#1577):**
  bounded whole-session retention scans now page by primary key inside the
  transaction and chunk parent-ID lookups in fixed batches of 200, so limits
  above 1,000 up to their documented maxima load or block cleanly on SQLite and
  PostgreSQL instead of failing with `sessions_failed`.

## 0.414.0 to 0.415.0: retries of failed runs that changed something (#1576)

**Action needed.** Apply AI schema module `0.94.0` (from `0.93.0`) before you
start the new version. It adds one nullable column, `effect_free_generation`, to
`graphql_orm_ai_runs`. There is no data migration, index, Rust change or GraphQL
change.

1. **Take a full backup** with the version you run now.
2. **Stop the AI workers and every host that uses the AI tables.** The new
   version reads the column, so it fails on a `0.93.0` table. The old version
   does not record what it starts, so do not run both at the same time.
3. **Plan and apply the managed migration** with the 0.415.0 entities:

   ```rust
   use graphql_orm::graphql::orm::{ApplyOptions, OrmSchemaModule};

   let module = graphql_orm_ai::AiSchemaModule;
   let schema = database.schema();
   let plan = schema
       .plan_migration_to_entities("ai-0.94.0", "AI schema 0.94.0", module.entities())
       .await?;
   // SQLite and PostgreSQL. On SQL Server, run `plan.statements` with your
   // own DDL process, as before.
   schema.apply_migration(&plan, ApplyOptions::default()).await?;
   ```

   From `0.93.0` the plan has exactly one additive step, `AddColumn`: a nullable
   64-bit integer without a default. Stop and review it if it contains anything
   else. No row is rewritten; PostgreSQL and SQL Server take a short exclusive
   lock on the table.
4. **Start 0.415.0** and take a new full backup.

**Backups.** The module version and fingerprint change. A 0.415.0 backup is
refused by `AiBackupRestorePreflight` on older builds. A backup from an older
module is reported as `OlderModule`, and its run rows do not have the new column,
so the ORM refuses to import them into `0.94.0` tables. Restore such a backup
with the release that made it, into that release's schema, and then follow the
steps above.

**Going back to 0.414.0.** It ignores the column, so leave the column in place
and do not apply a plan that removes it. Before you upgrade again, stop the
workers and hosts and clear what 0.414.0 did not keep up to date. A `0` stays: it
records a call that may have changed something.

```sql
UPDATE graphql_orm_ai_runs SET effect_free_generation = NULL WHERE effect_free_generation > 0;
```

**What owners will newly see refused.** `retryAiRun` on a failed run is now
refused when a tool call of the run may have changed something, whatever the
failure code is. Before, for example, a run that had sent a message and then hit
the provider's rate limit could be retried, and the new run could send the
message again. This covers every call that is not read-only (the risks `proposal`,
low-risk write, non-idempotent write, high impact and secret):

- automatic mutations, also those a native provider or the capability broker
  requested, from the moment the call is started;
- approved actions, from the moment the approval is used. An action that was only
  proposed, or whose approval was never used, does not count.

It makes no difference whether the call completed, failed or was interrupted, or
in which attempt of the run it happened.

The refusal is the existing one: `AI_CONFLICT` with `retryRefusal: "uncertain"`.
The `run_failed` event says the same with `"retryable": false` and
`"admission": "refused_uncertain"`, so a client that reads these fields offers no
retry. `run_failed` events from before the upgrade may still say `"allowed"`; the
answer of `retryAiRun` is decided again and takes precedence.

**What a host can tell the owner.** For example: "This request failed after it
may already have changed something. Check the result first. Then send a new
message that asks only for what is missing." Acknowledging the failure
(`acknowledgeAiRunFailure`) works as before. Do not send the original message
again automatically.

**What stays possible.** A failed run that started no call, or only read-only
ones, can be retried as before, with the same codes and on every database. This
does not depend on the visibility of its tool calls.

**Runs from before the upgrade.** They have no record, so their tool calls decide:

| Failed run that was first claimed before the upgrade | Retry |
|---|---|
| SQLite or PostgreSQL, all rows visible, no call or only read-only calls | As before |
| SQLite or PostgreSQL, with another call that may have run | Refused |
| A row policy or active row-level security may hide rows | Refused |
| SQL Server | Refused: it cannot report that no row is hidden |

This also applies to a run that was waiting or running at the upgrade and fails
later. On SQL Server the owner of such a run sends the message again, after
checking its effect. A run that no worker had claimed yet at the upgrade has a
complete record.

## 0.413.0 to 0.414.0: work that a closed or retried run left open (#1559)

**No action**, unless an entity or row policy limits the retention worker (see
below). There is no schema, data, GraphQL or Rust API change, and the schema
module stays at `0.93.0`. Workers on 0.413.0 and 0.414.0 can run together.

**Retries.** `OrmAiRunService::schedule_retry` now closes, in its own
transaction, what only the given-up attempt could still use:

| Open record | Becomes |
|---|---|
| Tool call (`executing`, `source_retained`, `waiting_approval`, `waiting_subscription`) and its step | `recovery_required`, with the retry's error code |
| Unused approval | `expired` |
| Action that a native provider only prepared | `abandoned`; its call and step `cancelled` |
| Parked provider session | `cleanup_required` |
| Subscription wait whose outcome was not consumed, and that outcome | `recovery_required` |

`recovery_required` means that the outcome is unknown. A retry starts a new
provider turn, which may request the same tool again. Hosts that call
`schedule_retry` themselves should finish the run as `RecoveryRequired` instead
when an open call may have changed something. A step that cannot be
read does not prevent the retry. It is recorded as an
`ai.run.retry.tool_step_missing` audit event, and session retention closes it
once it can be read.

**Owner retries (`retryAiRun`) of a cancelled run.** If an earlier attempt closed
a call whose approval was not used, that call no longer prevents the owner's
retry, because it cannot have run. A started run is still refused when a row can
be hidden at the cancellation or at the retry, and always on SQL Server (see
0.412.0).

**Sessions that are stuck today.** The settlement that 0.412.0 added to session
retention covered runs that did not complete. It now covers every closed run
without a lease. Deleted sessions that stayed in `deleting` with
`tool_payload_purges_blocked`, because a retry left a call open and a later
attempt succeeded, finish in the next passes. So do sessions with a subscription
wait whose outcome was never used because the owner cancelled the run, a restore
closed it, or it failed. No manual repair is needed.

In active sessions the open calls of closed runs are closed too, including
actions that were only prepared. Their payload then expires
`raw_payload_retention_seconds` after that. Closed rows are recorded as
`ai.session_retention.leftover_row_closed` audit events. The owner can no longer
retry a run after its prepared action was closed this way. That was already so
when the run itself abandoned the action.

**Hosts with an entity or row policy on the retention worker.** Besides the rows
that 0.412.0 settles, the worker now updates open `AiToolCallRecord`,
`AiRunStepRecord`, `AiApprovalRecord` and `AiNativeApprovalCandidateRecord` rows
of active sessions, and the open rows of completed runs.

If the policy or row-level security hides the step, approval or prepared action
of such a call, or of a call whose payload has expired, the worker changes
nothing and counts the session in `raw_payload_purges_blocked`. Other sessions
go on. The session continues with the next pass after the rows are visible.

Check also that the policy shows the worker either all `AiToolCallRecord` rows of
a provider turn or none of them. This is not new in 0.414.0. Policies by tenant,
scope or owner do this. A policy by tool, risk or result classification may not:
a checkpoint does not store how many calls its turn requested, so the worker
cannot notice that only some are hidden. In an active session it can then purge
the raw checkpoint of a closed run while a hidden call is still open. Runs that
are live or can still resume are not affected.

**Expired raw checkpoints in active sessions.** On PostgreSQL the phase accepts a
checkpoint time one second after the end of its attempt, which is what rounding
the stored default can add. A closed run that points at its
`approval_wait_parked` checkpoint no longer holds back other runs. Expect a
one-time rise of `expired_run_checkpoints_deleted`.

## 0.412.0 to 0.413.0: run checkpoints of earlier attempts (#1556)

**No action** for most deployments. If a row policy or PostgreSQL row-level
security applies to the retention worker, see the last paragraph. There is no
schema, data, GraphQL or Rust API change, and the schema module stays at
`0.93.0`. Workers on 0.412.0 and 0.413.0 can run together.

**Deleted sessions.** Session retention now checks each run checkpoint against
the attempt that wrote it instead of the run's last lease generation. Sessions
that stayed in `deleting` because a run was retried after a checkpoint, restored
while it waited, or resumed by another worker after an approval are purged by
the next passes. No manual repair is needed.

**Active sessions.** The raw-payload phase (`raw_payload_retention_seconds`) had
the same limit: such a run could block it for its whole session. Expect a
one-time rise of `expired_run_checkpoints_deleted` after the upgrade, as closed
runs lose the raw checkpoints that were already past the cutoff. The current
checkpoint of every run, and every checkpoint of a run that is not closed, are
kept.

**Hosts with a row policy or PostgreSQL row-level security.** No session that
0.412.0 could purge is refused because of a hidden row. To get the fix for
retried, restored and resumed runs, let the retention worker read
`AiRunAttemptRecord` rows. It cannot tell a hidden attempt from a missing one, so
it otherwise keeps the checkpoints of earlier attempts, counts the session in
`sessions_failed`, and tries again in the next pass. In active sessions, a turn
that was given up for a retry stays and blocks the phase
(`raw_checkpoint_purges_blocked`) while a row policy or row-level security can
hide rows from the worker, because its missing tool call may only be hidden. It
is purged when its session is deleted.

## 0.411.2 to 0.412.0: deleted-session purge and run closure (#1529, #1530, #1531, #1532)

**No action.** There is no schema, data, GraphQL or Rust API change, and the
schema module stays at `0.93.0`. Workers on 0.411.2 and 0.412.0 can run together.

**Tool calls interrupted when a run closes (#1529).** Whenever a run moves to a
non-completed closed state (`cancelled`, `failed`, or `recovery_required`), any
still-open tool call (`executing`, `source_retained`, `waiting_approval`, or
`waiting_subscription`) and its matching step now close as `recovery_required`
in the same transaction. The call is recorded as unknown — never as completed or
not executed — while keeping its approval, provenance, and retained output
intact for operator review. Deleted sessions whose runs crashed during a tool
call or closed as `approval_wait_linkage_invalid` can now be purged by
retention. If a row policy or PostgreSQL row-level security may hide the step
row, lease recovery skips the run and moves it behind healthy ones instead of
closing the call without its step; restore closure (`reconcile_restore`) and
active worker completion (`OrmAiRunService::finish`) still close the run and
its open tool calls while auditing the skipped step. Other damaged runs still
stop `reconcile_restore` as a whole: a missing step or call on a prepared native
approval (`approval_prepared`), an unreadable `principal_reference` on an active
or archived session, a session whose owner or tenant disagrees with a run, or a
missing session row.

**Owner cancellation with missing linked rows (#1530).**
`OrmAiRunCancellationService::request_cancellation` now closes the run and every
linked row it can read even when an approval, step, tool call, prepared native
approval candidate, latest checkpoint, or attempt row is missing or hidden
(budget reservations are not read by cancellation and are settled by existing
budget settlement). Each missing row is recorded durably as an
`ai.run.cancel.linked_row_missing` audit event (with outcome `skipped` and a
static reason code) and logged at `WARN` after commit without content or
principal data. When a tool call is missing or when row filtering cannot be
excluded for a started run (including when a policy hides both the call and its
step, or on SQL Server), cancellation records `error_code =
"owner_cancelled_effect_uncertain"` on the run so retry refuses fail-closed
without scanning the audit table. As a result, started runs that the owner
cancels can no longer be retried on SQL Server; unstarted queued runs remain
retryable on all backends, and missing tool calls with a visible
`application_tool` step also keep retry refused. If a hidden row later becomes
visible, the closed run still refuses any decision, handoff claim, or approval
consumption; session retention closes leftover open calls, steps, prepared
native approval candidates, and approvals of closed non-completed runs once
visible (and handles proven-missing or reappearing steps and leftover prepared
candidates during active raw-payload retention) while continuing to refuse
without mutating rows while any linked row remains hidden.

**Unreadable principal references on deleting sessions (#1531).** Approval-wait
reconciliation, expired OpenAI background closure, subscription-wait closure,
and terminal run events now close a run of a `deleting` session even when its
stored `principal_reference` cannot be decoded. Nothing is granted, consumed,
executed, resumed, or sent to a provider. Active and archived sessions keep
their existing behavior and stay open.

**Session/run owner mismatch (#1532).** Automatic reconciliation and retention
continue to refuse when a session's owner or tenant disagrees with a readable
run owner or inbox event. Session retention now logs a `WARN` event naming the
affected `session_id` (without content, principal data, or tokens) and continues
with the rest of the page. See
[Sessions whose owner differs from a run](docs/recovery-and-restore.md#sessions-whose-owner-differs-from-a-run)
for the detection query and operator settlement steps.

**Optional: active/archived sessions (or SQL Server) already stuck with open or mismatched tool rows on closed runs (#1529, #1530).**
Earlier versions could close a run (for example after a worker crash during a
tool call, `approval_wait_linkage_invalid`, or a row hidden during cancellation)
while leaving a tool call, step, or approval open or mismatched. **Deleted
sessions on SQLite and PostgreSQL no longer need this SQL**: 0.412.0 session
retention closes those leftover rows automatically once all linked rows are
visible (or proven absent). Only operators who want to settle pre-existing open
or mismatched tool rows on **active or archived sessions** (so raw-payload
retention can purge expired payloads) or on **SQL Server** (which has no session
retention) still need this repair. This query finds affected rows on SQLite,
PostgreSQL, and SQL Server:

```sql
SELECT c.id, c.run_id, r.session_id, sess.state AS session_state, c.state, r.state AS run_state, r.error_code
FROM graphql_orm_ai_tool_calls c
JOIN graphql_orm_ai_runs r ON r.id = c.run_id
JOIN graphql_orm_ai_sessions sess ON sess.id = r.session_id
LEFT JOIN graphql_orm_ai_run_steps s ON s.id = c.id
LEFT JOIN graphql_orm_ai_approvals a ON a.tool_call_id = c.id
LEFT JOIN graphql_orm_ai_native_approval_candidates n ON n.id = c.id
WHERE r.state IN ('cancelled', 'failed', 'recovery_required')
  AND (
    (c.state IN ('approval_prepared', 'executing', 'source_retained', 'waiting_approval', 'waiting_subscription')
      AND c.completed_at IS NULL)
    OR (s.id IS NOT NULL AND (s.finished_at IS NULL OR s.state <> c.state))
    OR (a.id IS NOT NULL
      AND a.state IN ('pending', 'approved', 'resume_claimed')
      AND a.consumed_uses = 0
      AND a.consumed_at IS NULL)
    OR (n.id IS NOT NULL
      AND n.state = 'prepared'
      AND n.final_approval_id IS NULL)
  );
```

If it returns rows on active or archived sessions (or on SQL Server) and you
want to settle them while preserving all approvals, provenance, and audit rows,
take a full backup and run these idempotent statements in one transaction
(supported on SQLite, PostgreSQL, and SQL Server). Because the original close
timestamp was not stored on the tool call, the run's `created_at` stands in for
it, so raw tool payloads on affected active sessions may become eligible for
raw-payload retention earlier than the configured period intends:

```sql
UPDATE graphql_orm_ai_run_steps
SET state = 'recovery_required',
    error_code = COALESCE(
      (SELECT r.error_code FROM graphql_orm_ai_runs r
       WHERE r.id = graphql_orm_ai_run_steps.run_id),
      'run_closed_recovery_required'
    ),
    finished_at = COALESCE(
      finished_at,
      (SELECT r.created_at FROM graphql_orm_ai_runs r
       WHERE r.id = graphql_orm_ai_run_steps.run_id)
    ),
    row_version = row_version + 1
WHERE (finished_at IS NULL OR state = 'cancelled')
  AND id IN (
    SELECT c.id
    FROM graphql_orm_ai_tool_calls c
    JOIN graphql_orm_ai_runs r ON r.id = c.run_id
    WHERE c.state IN ('executing', 'source_retained', 'waiting_approval', 'waiting_subscription')
      AND c.completed_at IS NULL
      AND r.state IN ('cancelled', 'failed', 'recovery_required')
  );

UPDATE graphql_orm_ai_run_steps
SET state = (SELECT c.state FROM graphql_orm_ai_tool_calls c
             WHERE c.id = graphql_orm_ai_run_steps.id),
    error_code = COALESCE(
      (SELECT c.authorization_code FROM graphql_orm_ai_tool_calls c
       WHERE c.id = graphql_orm_ai_run_steps.id),
      (SELECT r.error_code FROM graphql_orm_ai_runs r
       WHERE r.id = graphql_orm_ai_run_steps.run_id),
      'run_closed_recovery_required'
    ),
    finished_at = COALESCE(
      (SELECT c.completed_at FROM graphql_orm_ai_tool_calls c
       WHERE c.id = graphql_orm_ai_run_steps.id),
      (SELECT r.created_at FROM graphql_orm_ai_runs r
       WHERE r.id = graphql_orm_ai_run_steps.run_id)
    ),
    row_version = row_version + 1
WHERE finished_at IS NULL
  AND id IN (
    SELECT c.id
    FROM graphql_orm_ai_tool_calls c
    JOIN graphql_orm_ai_runs r ON r.id = c.run_id
    WHERE c.state IN ('cancelled', 'recovery_required')
      AND c.completed_at IS NOT NULL
      AND r.state IN ('cancelled', 'failed', 'recovery_required')
  );

UPDATE graphql_orm_ai_run_steps
SET state = 'recovery_required',
    row_version = row_version + 1
WHERE state = 'cancelled'
  AND finished_at IS NOT NULL
  AND id IN (
    SELECT c.id
    FROM graphql_orm_ai_tool_calls c
    JOIN graphql_orm_ai_runs r ON r.id = c.run_id
    WHERE c.state = 'recovery_required'
      AND c.completed_at IS NOT NULL
      AND r.state IN ('cancelled', 'failed', 'recovery_required')
  );

UPDATE graphql_orm_ai_tool_calls
SET state = 'recovery_required',
    authorization_code = COALESCE(
      (SELECT r.error_code FROM graphql_orm_ai_runs r
       WHERE r.id = graphql_orm_ai_tool_calls.run_id),
      'run_closed_recovery_required'
    ),
    completed_at = (SELECT r.created_at FROM graphql_orm_ai_runs r
                    WHERE r.id = graphql_orm_ai_tool_calls.run_id),
    row_version = row_version + 1
WHERE state IN ('executing', 'source_retained', 'waiting_approval', 'waiting_subscription')
  AND completed_at IS NULL
  AND run_id IN (
    SELECT r.id FROM graphql_orm_ai_runs r
    WHERE r.state IN ('cancelled', 'failed', 'recovery_required')
  );

UPDATE graphql_orm_ai_native_approval_candidates
SET state = 'abandoned',
    row_version = row_version + 1
WHERE state = 'prepared'
  AND final_approval_id IS NULL
  AND id IN (
    SELECT c.id
    FROM graphql_orm_ai_tool_calls c
    JOIN graphql_orm_ai_runs r ON r.id = c.run_id
    WHERE c.state IN ('approval_prepared', 'cancelled')
      AND c.approval_id IS NULL
      AND r.state IN ('cancelled', 'failed', 'recovery_required')
  );

UPDATE graphql_orm_ai_run_steps
SET state = 'cancelled',
    error_code = 'native_approval_abandoned',
    finished_at = COALESCE(
      finished_at,
      (SELECT r.created_at FROM graphql_orm_ai_runs r
       WHERE r.id = graphql_orm_ai_run_steps.run_id)
    ),
    row_version = row_version + 1
WHERE state = 'approval_prepared'
  AND finished_at IS NULL
  AND id IN (
    SELECT c.id
    FROM graphql_orm_ai_tool_calls c
    JOIN graphql_orm_ai_runs r ON r.id = c.run_id
    WHERE c.state = 'approval_prepared'
      AND c.completed_at IS NULL
      AND c.approval_id IS NULL
      AND r.state IN ('cancelled', 'failed', 'recovery_required')
      AND NOT EXISTS (
        SELECT 1 FROM graphql_orm_ai_native_approval_candidates n
        WHERE n.id = c.id AND n.state <> 'abandoned'
      )
  );

UPDATE graphql_orm_ai_tool_calls
SET state = 'cancelled',
    authorization_code = 'native_approval_abandoned',
    completed_at = (SELECT r.created_at FROM graphql_orm_ai_runs r
                    WHERE r.id = graphql_orm_ai_tool_calls.run_id),
    row_version = row_version + 1
WHERE state = 'approval_prepared'
  AND completed_at IS NULL
  AND approval_id IS NULL
  AND run_id IN (
    SELECT r.id FROM graphql_orm_ai_runs r
    WHERE r.state IN ('cancelled', 'failed', 'recovery_required')
  )
  AND NOT EXISTS (
    SELECT 1 FROM graphql_orm_ai_native_approval_candidates n
    WHERE n.id = graphql_orm_ai_tool_calls.id AND n.state <> 'abandoned'
  );

UPDATE graphql_orm_ai_approvals
SET state = 'expired',
    row_version = row_version + 1
WHERE state IN ('pending', 'approved', 'resume_claimed')
  AND consumed_uses = 0
  AND consumed_at IS NULL
  AND tool_call_id IN (
    SELECT c.id
    FROM graphql_orm_ai_tool_calls c
    JOIN graphql_orm_ai_runs r ON r.id = c.run_id
    WHERE r.state IN ('cancelled', 'failed', 'recovery_required')
  );
```

## 0.411.1 to 0.411.2: inherit workspace dependencies (#1539)

**No action.** Moves repeated inline manifest dependencies to
`{ workspace = true }` with identical resolved dependencies, features, and
packaged manifest requirements. No schema, data, GraphQL or Rust API change,
and `AI_SCHEMA_MODULE_VERSION` remains `"0.93.0"`.

## 0.411.0 to 0.411.1: replace fixed waits and tight timeouts in AI tests (#1542)

**No action.** Only test code changes: no schema, data, GraphQL or Rust API
change, and `AI_SCHEMA_MODULE_VERSION` remains `"0.93.0"`. Workers on 0.411.0
and 0.411.1 can run together.

## 0.410.0 to 0.411.0: opt-in hybrid post-quantum TLS for PostgreSQL (#1467)

**No action.** The schema module stays at `0.93.0`, and existing features keep
their dependencies and behavior. To opt in, replace `postgres` with
`postgres-hybrid-tls` on every `graphql-orm*` package in the build, and follow the
[workspace migration guide](../../MIGRATION.md#03300-opt-in-hybrid-post-quantum-tls-for-postgresql-1467).

## 0.408.0 to 0.410.0: SQL Server and PostgreSQL schema module test coverage (#1535)

**No action.** There is no library, schema, data, GraphQL or Rust API change,
and `AI_SCHEMA_MODULE_VERSION` stays at `0.93.0`. Migration SQL for all
backends is unchanged.

This version fixes packaged test assumptions in `tests/schema_module.rs` so the
schema-module contract suite passes on SQL Server (normalizing bracket-quoted
table and primary-key identifiers and asserting SQL Server's `NVARCHAR(MAX)`
and queue-index rules directly) and runs `--test schema_module` in both the
`ai-postgres` and `ai-mssql` owned-database lanes in CI and release validation.

## 0.407.0 to 0.408.0: waits of deleted sessions and unreadable linked rows (#1523, #1524)

**No action.** There is no schema, data, GraphQL or Rust API change, and the
schema module stays at `0.93.0`. Workers on 0.407.0 and 0.408.0 can run together.

**Deleted sessions.** The first reconciliation pass after the upgrade closes
approval waits that a deleted session left behind because its owner no longer
resolves: the run becomes `cancelled` with `approval_wait_session_unavailable`,
and the approval `expired`. Retention then purges the session as usual. Waits of
active and archived sessions still stay open while the owner cannot be resolved.

**Rows that a policy hides.** If your AI workers use a database handle with a row
policy, or a PostgreSQL role with row-level security active on an AI table, a
linked row they cannot see no longer closes anything. Expect errors or skipped
counts instead, until the row is readable:

| Call | Before | Now |
|---|---|---|
| Subscription-wait `claim_next`, `process_next` | Wait and run closed | `PersistenceFailed` if nothing else was claimed; one `ai.subscription_wait.claim_candidate_failed` audit per episode when the claim failed |
| `claim_next_approved` | Approval expired as `approval_handoff_invalid` | `PersistenceFailed` if nothing else was claimed; the approval stays approved until its own expiry |
| `reconcile_waits` | Run closed, counted in `recovery_required` | Counted in `skipped` |
| Provider-session `claim_cleanup` | Parked session claimed for deletion | Not claimed until its wait or binding expires |

SQL Server does not report its row security, so this applies there to every
linked row that is not found. The
[recovery guide](docs/recovery-and-restore.md#linked-rows-a-worker-cannot-read)
has the complete rules (owner cancellation closes missing linked rows as of
0.412.0 above, #1530). These workers need to read all AI tables.

**Approvals and parked sessions that cannot be read no longer block others.**
`claim_next_approved` and `claim_cleanup` also look behind them, over several
calls if there are many. The position is kept in memory by `OrmAiRunService`,
shared with its clones, and by `OrmAiProviderSessionService`, which is shared
through an `Arc`. If your worker builds a new service for every call, keep one of
each per process instead.

**Optional: sessions that are already stuck.** When earlier versions closed a
subscription wait at claim time, they could leave part of it open. Such a session
cannot be purged after it is deleted, and no worker looks at what was left again,
because the waiter is closed. There are two cases.

*Only the tool call was left open.* Its run is closed. This finds the calls:

```sql
SELECT c.id, c.run_id, r.session_id
FROM graphql_orm_ai_tool_calls c
JOIN graphql_orm_ai_runs r ON r.id = c.run_id
WHERE c.state = 'waiting_subscription' AND c.completed_at IS NULL
  AND r.state = 'recovery_required'
  AND r.error_code = 'subscription_wait_graph_invalid';
```

*The run was left open too.* It still says `waiting_subscription`, but its waiter
is closed, so it never continues. This finds the runs and the state of their
sessions:

```sql
SELECT r.id, r.session_id, s.state AS session_state
FROM graphql_orm_ai_runs r
JOIN graphql_orm_ai_subscription_waiters w ON w.run_id = r.id
JOIN graphql_orm_ai_sessions s ON s.id = r.session_id
WHERE r.state = 'waiting_subscription' AND w.state = 'recovery_required';
```

If `session_state` is `active` or `archived`, let the owner cancel the run. That
closes the run, its call and its step. A deleted session refuses cancellation, so
its runs need the repair below.

If either query still returns rows and you want retention to purge those
sessions, take a full backup and run these three statements in this order, in one
transaction. They write what 0.408.0 writes when it closes such a wait, with the
time at which its waiter was closed. They change no run of a session that is not
being deleted, and running them again changes nothing.

```sql
UPDATE graphql_orm_ai_runs
SET state = 'recovery_required',
    error_code = 'subscription_wait_graph_invalid',
    next_attempt_at = NULL,
    row_version = row_version + 1
WHERE state = 'waiting_subscription'
  AND id IN (SELECT run_id FROM graphql_orm_ai_subscription_waiters
             WHERE state = 'recovery_required')
  AND session_id IN (SELECT id FROM graphql_orm_ai_sessions
                     WHERE state = 'deleting');

UPDATE graphql_orm_ai_run_steps
SET state = 'recovery_required',
    error_code = 'subscription_wait_graph_invalid',
    finished_at = (SELECT w.updated_at FROM graphql_orm_ai_subscription_waiters w
                   WHERE w.run_id = graphql_orm_ai_run_steps.run_id),
    row_version = row_version + 1
WHERE state = 'waiting_subscription' AND finished_at IS NULL
  AND run_id IN (SELECT r.id FROM graphql_orm_ai_runs r
                 JOIN graphql_orm_ai_subscription_waiters w ON w.run_id = r.id
                 WHERE r.state = 'recovery_required'
                   AND r.error_code = 'subscription_wait_graph_invalid');

UPDATE graphql_orm_ai_tool_calls
SET state = 'recovery_required',
    authorization_code = 'subscription_wait_graph_invalid',
    completed_at = (SELECT w.updated_at FROM graphql_orm_ai_subscription_waiters w
                    WHERE w.run_id = graphql_orm_ai_tool_calls.run_id),
    row_version = row_version + 1
WHERE state = 'waiting_subscription' AND completed_at IS NULL
  AND run_id IN (SELECT r.id FROM graphql_orm_ai_runs r
                 JOIN graphql_orm_ai_subscription_waiters w ON w.run_id = r.id
                 WHERE r.state = 'recovery_required'
                   AND r.error_code = 'subscription_wait_graph_invalid');
```

## 0.405.0 to 0.407.0: subscription waits, usage index and background reconciliation (#1127, #1128, #1514, #1518)

**Action needed.** Apply AI schema module `0.93.0` (from `0.92.0`) before you
start the new version. 0.406.0 and 0.407.0 ship in the same release, so follow
this section once; it covers both. The upgrade adds three columns and five
indexes to these tables. No data migration, Rust change or GraphQL change is
needed.

- `graphql_orm_ai_subscription_waiters`
- `graphql_orm_ai_provider_background_submissions`
- `graphql_orm_ai_usage_entries` (SQLite and PostgreSQL only)

**PostgreSQL only: check for oversized usage scopes first.** An index row cannot
exceed 2,704 bytes. Current scopes are far below that, but usage written before
AI 0.84.0 could hold a longer scope, and one such row makes the index build fail
and the migration roll back. This finds them:

```sql
SELECT id, octet_length(scope_kind) AS kind_bytes, octet_length(scope_id) AS id_bytes
FROM graphql_orm_ai_usage_entries
WHERE octet_length(scope_kind) + octet_length(scope_id) > 2600;
```

If it returns no rows, continue. Otherwise stay on 0.405.0 until you have decided
what to do with those rows. No usage read can return them, because their scope
fails validation, but the table is append-only, so moving or removing them needs
your own reviewed maintenance.

1. **Take a full backup** with the version you run now, as for every module
   upgrade. See "Backups" below.
2. **Stop the AI workers and the hosts that register subscription waits or start
   OpenAI background runs.** The new version reads the new columns, so it fails
   on a `0.92.0` table. A host that only settles or reclaims budgets can keep
   running 0.405.0, but it also writes usage rows. On PostgreSQL its writes wait
   while the usage index builds, so stop it too, or build that index ahead.
3. **Plan and apply the managed migration** with the 0.407.0 entities:

   ```rust
   use graphql_orm::graphql::orm::{ApplyOptions, OrmSchemaModule};

   let module = graphql_orm_ai::AiSchemaModule;
   let schema = database.schema();
   let plan = schema
       .plan_migration_to_entities("ai-0.93.0", "AI schema 0.93.0", module.entities())
       .await?;
   // SQLite and PostgreSQL. On SQL Server, run `plan.statements` with your
   // own DDL process, as before.
   schema.apply_migration(&plan, ApplyOptions::default()).await?;
   ```

   From `0.92.0` the plan has exactly these additive steps. Stop and review it
   if it contains anything else.

   - `AddColumn`, each a 64-bit integer, `NOT NULL DEFAULT 0`:
     - `claim_failure_kinds` on the waiter table;
     - `reconciliation_examine_after` and `reconciliation_failure_kinds` on the
       submission table.
   - `CreateIndex`:
     - `idx_graphql_orm_ai_subscription_waiters_overdue`;
     - `idx_graphql_orm_ai_provider_background_submissions_claim`;
     - `idx_graphql_orm_ai_provider_background_submissions_expiry`;
     - `idx_graphql_orm_ai_provider_background_submiss_0586a31d24b4c53c`, the
       generated index on `reconciliation_examine_after`;
     - on SQL Server, `idx_graphql_orm_ai_provider_background_submiss_f7daba86b0168cb8`,
       the generated index on `reconciled_at`;
     - on SQLite and PostgreSQL, `idx_graphql_orm_ai_usage_entries_scope_created`.
4. **Start 0.407.0** and take a new full backup.

**Large tables.** The waiter table holds one row for each registered wait, until
retention removes it. The submission table holds one row for each background run
and the usage table one for each settled provider call, and both are never pruned.
For most deployments the usage table is by far the largest, so its index can take
much longer than the others. Work on the tables waits while the indexes build:

| Backend | New columns | Waiter and submission indexes | Usage index |
|---|---|---|---|
| SQLite | No row is rewritten. | Hold the database write lock until the migration commits. | The same. |
| PostgreSQL | No row is rewritten, but `ALTER TABLE` takes an `ACCESS EXCLUSIVE` lock. | Run in the same transaction, so **reads and writes** of both tables wait until the migration commits. | Takes a `SHARE` lock: **writes** of the usage table wait until the migration commits, reads continue. |
| SQL Server | Take a schema lock. Enterprise edition and Azure SQL Database change only metadata; other editions update every row. | An offline build blocks writes, not reads. | Not created: the scope columns are `NVARCHAR(MAX)`, which cannot be an index key. |

To keep that time short on a large PostgreSQL or SQL Server table, build the
indexes yourself before step 2, while 0.405.0 still runs. You can do this for one
table and leave the others to step 3. The submission indexes need one of the new
columns first. 0.405.0 ignores that column, and adding it takes the short lock
shown above. The plan in step 3 then omits everything you already created.

```sql
-- PostgreSQL, outside a transaction
CREATE INDEX CONCURRENTLY idx_graphql_orm_ai_subscription_waiters_overdue
    ON graphql_orm_ai_subscription_waiters (state, claim_expires_at, expires_at, id);

CREATE INDEX CONCURRENTLY idx_graphql_orm_ai_usage_entries_scope_created
    ON graphql_orm_ai_usage_entries (scope_kind, scope_id, created_at DESC, id DESC);

ALTER TABLE graphql_orm_ai_provider_background_submissions
    ADD COLUMN reconciliation_examine_after BIGINT NOT NULL DEFAULT 0;
CREATE INDEX CONCURRENTLY idx_graphql_orm_ai_provider_background_submiss_0586a31d24b4c53c
    ON graphql_orm_ai_provider_background_submissions (reconciliation_examine_after);
CREATE INDEX CONCURRENTLY idx_graphql_orm_ai_provider_background_submissions_claim
    ON graphql_orm_ai_provider_background_submissions
    (state, reconciliation_examine_after, reconciliation_next_attempt_at, created_at, id,
     reconciliation_deadline);
CREATE INDEX CONCURRENTLY idx_graphql_orm_ai_provider_background_submissions_expiry
    ON graphql_orm_ai_provider_background_submissions
    (state, reconciliation_examine_after, reconciliation_deadline, created_at, id);
```

```sql
-- SQL Server editions with online index operations
CREATE INDEX idx_graphql_orm_ai_subscription_waiters_overdue
    ON dbo.graphql_orm_ai_subscription_waiters (state, claim_expires_at, expires_at, id)
    WITH (ONLINE = ON);

ALTER TABLE dbo.graphql_orm_ai_provider_background_submissions
    ADD reconciliation_examine_after BIGINT NOT NULL DEFAULT 0;
GO
CREATE INDEX idx_graphql_orm_ai_provider_background_submiss_0586a31d24b4c53c
    ON dbo.graphql_orm_ai_provider_background_submissions (reconciliation_examine_after)
    WITH (ONLINE = ON);
CREATE INDEX idx_graphql_orm_ai_provider_background_submiss_f7daba86b0168cb8
    ON dbo.graphql_orm_ai_provider_background_submissions (reconciled_at)
    WITH (ONLINE = ON);
CREATE INDEX idx_graphql_orm_ai_provider_background_submissions_claim
    ON dbo.graphql_orm_ai_provider_background_submissions
    (reconciled_at, reconciliation_examine_after, reconciliation_next_attempt_at,
     created_at, id, reconciliation_deadline)
    WITH (ONLINE = ON);
CREATE INDEX idx_graphql_orm_ai_provider_background_submissions_expiry
    ON dbo.graphql_orm_ai_provider_background_submissions
    (reconciled_at, reconciliation_examine_after, reconciliation_deadline, created_at,
     id, reconciliation_next_attempt_at)
    WHERE reconciliation_next_attempt_at IS NOT NULL
    WITH (ONLINE = ON);
```

SQL Server builds the filtered expiry index only with `QUOTED_IDENTIFIER` on; for
`sqlcmd` that is the `-I` option.

Use these exact names, columns and directions. If a concurrent PostgreSQL build
fails, it leaves an invalid index behind: drop it and build it again before
step 3. If a 0.405.0 host plans and applies its own schema at startup, do not
restart it after you build these indexes: its plan removes everything that
0.405.0 does not know. Switch that off first, or build the indexes after you stop
the hosts in step 2.

**Backups.** The module version and fingerprint change. A 0.407.0 backup is
refused by `AiBackupRestorePreflight` on older builds, with no rows written. A
backup from an older module is reported as `OlderModule`, and its waiter and
submission rows do not have the new columns, so the ORM refuses to import them
into `0.93.0` tables. Restore such a backup with the release that made it, into
that release's schema, and then follow the steps above. The
[recovery guide](docs/recovery-and-restore.md) describes the reviewed-mismatch
path.

**What changes for subscription waits and usage:**

- A waiter whose claims fail writes at most one
  `ai.subscription_wait.claim_candidate_failed` and one
  `ai.subscription_wait.claim_quarantine_failed` audit row per failure episode,
  across all workers and restarts. An episode ends when the waiter is claimed
  again or closed. If you alert on these actions, a change of failure kind that
  another worker sees is now reported, and restarts no longer repeat old ones.
- A waiter that is already in a failure episode during the upgrade starts with
  no recorded kinds, so it can write one more row of each kind.
- On SQLite and PostgreSQL, usage rollups and usage details with
  `created_from`/`created_to` read only that range of the requested scope. Keep
  sending both: without them, a page still reads and sorts every matching row of
  the scope (#1517), and on SQL Server it may scan the whole table.
- Claim passes read candidates in index order. Eligibility, lease fencing, the
  scan window and the order in which a pass tries the candidates it loaded are
  unchanged. When more waiters qualify than the window holds, timed-out waiters
  are now loaded by earliest expiry, and failing ones by oldest failure.
- Expiry filters for subscription waits, title work, background reconciliation
  and stranded-budget settlement are 64-bit and keep working after 2038-01-19.

**What changes for OpenAI background reconciliation:**

- `claim_next` takes the submission that has been due longest, and
  `close_expired` closes the oldest deadlines first (#1514).
- **One defective submission no longer blocks the others (#1518).** A submission
  that fails validation, or whose run, session, attempt, budget, egress decision
  or receipt does not match, is still never claimed or closed. Both methods now
  leave it alone for `maximum_retry_delay` (5 minutes by default) and go on with
  the next one. Then they check it again in full, so once you fix the cause, for
  example a `maximum_retries` that was set too low, it continues without a
  manual repair.
- **New audit action.** The first failed claim and the first failed close of a
  submission each write one audit row and one warning. The action is
  `postpone_provider_background_reconciliation`, the outcome `failed`, and the
  reason `background_submission_claim_invalid` or
  `background_submission_expiry_invalid`. Later failures write nothing more,
  across all workers and restarts, until the submission has been claimed. Alert
  on this action with one of these two reasons: it needs an operator. Do not
  alert on its third reason, `background_submission_session_ended` (see below).
- **After its deadline, a defective submission stays open.** It keeps its state,
  its run stays `waiting_provider`, and its budget stays uncertain. Fix the cause
  and the next check closes it, or cancel the run. The owner can cancel only
  until they delete the session; after that, fixing the cause is the only way,
  and the open run keeps retention from purging the session.
- **Archived and deleted sessions.** A background run whose session was archived
  or deleted is still never claimed, but `close_expired` now closes it after its
  deadline. Retention can then purge the deleted session. Runs that were stuck
  this way close in the first passes after the upgrade, so expect more closed
  runs, terminal events and purged sessions than usual. The first claim that
  passes such a submission audits it once with the reason
  `background_submission_session_ended`. That follows from an ordinary action of
  the owner: it is not a warning or an error, and nobody needs to act.
- **A refusal is not a defect.** If a statement fails, a policy refuses a write or
  a row policy or row security may hide a bound row, the submission is not
  postponed or audited. It moves behind the others, and the next pass after you
  correct the cause handles it. On SQL Server this applies to every missing bound
  row, because the database does not report its row security. The background guide
  has a [query that finds them](docs/openai-background.md#missing-bound-rows).
- **Three refusals in a row end a pass**, unless a bound row was only missing. A
  lasting failure, for example of one table, then costs each pass three
  submissions instead of the whole window. The refused ones moved behind the
  others, so the next passes reach every submission.
- **One warning for each pass that refused something.** Its code is
  `background_submission_refused`. `error_code` holds the first error code, for
  example `INTERNAL_ERROR` or `FORBIDDEN`, or `BOUND_ROW_NOT_READ` if bound rows
  were only missing, and `refusals` the number of submissions.
- **Return values.** `claim_next` returns an error only if it claimed nothing in
  that pass. `close_expired` returns an error for a defective submission only if
  it closed nothing, and for a refused close always. Between two checks of a
  defective submission both return `Ok`. A runtime epoch that is not live,
  lasting contention and a lost database still end the pass.
- **Configure all workers alike.** A lower `maximum_retries` on one worker makes
  it postpone submissions that the others could still claim.
- **`close_expired` closes each submission in its own transaction.** It used one
  transaction for the batch. If a pass fails halfway, the submissions it already
  closed stay closed.
- **`close_expired` now needs a live runtime epoch**, as `claim_next` already
  did, and otherwise returns `RuntimeNotReady`. A host that expires submissions
  before it has opened its epoch must open it first.
- Each pass examines up to `maximum_candidate_scan` submissions without an earlier
  failure and up to the same number that failed a check before.
- Cancelling a run now clears its submission's next-attempt time.

The [background guide](docs/openai-background.md#defective-submissions) has the
details, including what can still stop a pass and what SQL Server does not
report.

**What changes for restores.** `reconcile_restore` now also closes every open
background submission, as `recovery_required` with one audit row each, and
refuses with `InvalidConfiguration` if more than `maximum_runs` are open. A
worker that stopped between preparing and sending a request left its submission
`prepared` for good, and these count too. If there are too many, raise the limit
(10,000 by default, at most 1,000,000) with
`OrmAiRuntimeRecoveryService::with_limits`. The count of closed submissions is in
`AiRuntimeClosureCounts::background_submissions_closed` and in the ledger row of
the closure. If you restored a store with an earlier release, submissions of that
time may still be open: see
[Reopening after a restore](docs/recovery-and-restore.md#reopening-after-a-restore).

**Run-checkpoint retention (#1514).** Both scans now go oldest first. Expired
checkpoints are no longer left in place behind a recent one with a lower ID, so
the first passes after the upgrade can delete more than usual.

**Rollback.** To go back to 0.405.0, stop the new workers and start the old
version. It ignores the additional columns and indexes, so leave them in place
and do not apply a schema migration planned by the old version, which would drop
them. 0.405.0 again lets one defective submission block the background queue. It
also does not maintain the new columns: a waiter or submission that was failing
at the moment of the rollback can keep an old value, and after you upgrade again,
one later failure of that kind may go without an audit row.

## 0.404.0 to 0.405.0: internal module decomposition (#506)

**No action.** Public Rust APIs, GraphQL SDL, serde representations, feature
gates, runtime behavior, and persistence schemas are unchanged
(`AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`). No schema, data, or API
migration is needed.

- Four modules are now thin Rust 2018+ module roots with explicit
  visibility-preserving re-exports and private submodules (no glob re-exports,
  no `mod.rs`, no effective visibility widened):
  - `src/providers/codex_app_server.rs` (19,235 -> 102 lines): 23 private production submodules (`constants`, `dynamic_tool_counter`, `launch_profile`, `process`, `protocol_accept`, `protocol_actor`, `protocol_envelopes`, `protocol_items`, `protocol_notifications`, `protocol_threads`, `protocol_turns`, `protocol_types`, `protocol_writer`, `provider`, `registration`, `run_limits`, `run_pool`, `run_pool_threads`, `run_pool_turns`, `schema_projection`, `turn_input`, `validation`, `web_search`) and 18 `#[cfg(test)]` modules (`tests`, `tests_cleanup`, `tests_item_timing`, `tests_live`, `tests_native_controls`, `tests_protocol_dynamic_tools`, `tests_protocol_lifecycle`, `tests_protocol_notifications`, `tests_protocol_threads`, `tests_protocol_writer`, `tests_provider`, `tests_read_state`, `tests_registration`, `tests_run_pool`, `tests_run_pool_lifecycle`, `tests_schema_projection`, `tests_version_readiness`, `tests_web_search`) under `src/providers/codex_app_server/`.
  - `src/provider_calls.rs` (20,326 -> 40 lines): 11 new private production submodules (most with nested submodules) under `src/provider_calls/` (`dispatch/{live,retention,turn}`, `dynamic_tools/{delivery,execution,respond,responder}`, `egress`, `executor`, `limits`, `plan/{accessors,construction,predicates,types}`, `plan_tools/{capability_surface,classified_plans,read_plans,rule_usage,supervised_plans}`, `result/{checkpoint,continuation,provider_session,types}`, `retained_turn/{active,finish,lifecycle,prepare}`, `usage`, `withheld_replay`); the existing `static_offering`, `tool_media` and `tool_source_delivery` submodules keep their bodies and only replace `use super::*` with explicit imports. The inline tests move to `tests.rs`, 20 new files under `tests/`, `plan/frozen_tool_surface_budget_tests` and the `plan` and `result` `test_support` files; the existing test files are unchanged.
  - `src/orm_subscription_waits.rs` (8,881 -> 31 lines): private production submodules `adapters`, `admission`, `adoption/{adopt,claim,consume,egress_denied}`, `auth`, `capability`, `claiming/{attempt,candidates,claim_next,failure_episodes,failure_rotation,quarantine}`, `conditions`, `outcomes/{close,persist,queue,release}`, `processing/{open_claim,process}`, `protected`, `registration/{persist,register}`, `service`, `support` and `types` under `src/orm_subscription_waits/`; the inline tests move to `tests` (shared fixtures, no tests) and `tests/{claim_rotation,conditions,lifecycle,quarantine}`, and `tests/brokered` and `tests/brokered_support` are unchanged.
  - `src/capability_delivery.rs` (13,113 -> 102 lines): 30 private production submodules (`active_targets`, `admission`, `arguments`, `authority`, `broker`, `broker_loading`, `broker_search`, `candidates`, `constants`, `continuation`, `definitions`, `description`, `description_examples`, `dispatch_browse`, `dispatch_continuation`, `dispatch_describe`, `dispatch_discover`, `dispatch_execute`, `execution`, `fingerprints`, `limits`, `loaded_binding`, `operation`, `refusals`, `response_bounds`, `session`, `session_binding`, `surface`, `turn`, `type_request`) and 12 `#[cfg(test)]` modules (`tests`, `tests_browse`, `tests_continuation`, `tests_delivery_surface`, `tests_describe`, `tests_discovery`, `tests_discovery_cache`, `tests_entity_roots`, `tests_mutations`, `tests_static_tools`, `tests_subscriptions`, `tests_visible_state`) under `src/capability_delivery/`; the existing `tests/pinned_resolver_catalog.rs` is unchanged.
  Edits beyond pure moves (no function was split, merged or rewritten, and no
  helper was extracted, in any of the four modules; compile, Clippy and tests
  are covered by CI, not by the reviews):
  - `pub(super)` (scoped to the module's own tree) on items, methods, fields
    and test helpers that sibling submodules now share, in all four modules
    (`pub(in crate::provider_calls)` and
    `pub(in crate::orm_subscription_waits)` where the item is shared from a
    deeper submodule). The `pub` and `pub(crate)` counts of
    `providers/codex_app_server`, `orm_subscription_waits` and
    `capability_delivery` are unchanged, and nothing is visible more widely
    than before.
  - Import paths: each new file imports what it needs. The glob imports of
    `provider_calls` and `orm_subscription_waits` (including
    `use crate::persistence::*`) become explicit imports (the new
    `orm_subscription_waits` test files keep `use super::*`, as
    `tests/brokered.rs` already does); the existing `provider_calls`
    `static_offering`, `tool_media` and `tool_source_delivery` replace
    `use super::*` with explicit imports (bodies unchanged); the
    `capability_delivery` root's test glob is replaced by explicit imports in
    each test module; and the `codex_app_server` root keeps four
    `cfg(all(test, feature = "tool-media-image"))` imports so
    `codex_tool_media.rs` stays unchanged and imports the `cfg(test)` hook
    `BEFORE_CODEX_TURN_WRITE` behind `#[cfg(test)]` in `protocol_turns`.
  - Doc-link targets: seven rustdoc links in `codex_app_server`, three in
    `provider_calls` (two on `admitted_on_frozen_tool_surface_share`, one on
    `withhold_subscription_results`), one in `orm_subscription_waits`
    (`AiSubscriptionWaitRegistrationContext::with_capability_delivery`) and 28
    items in `capability_delivery` (including a few private ones) now give an
    explicit target path, because the names are no longer in scope.
  - Re-exports: `provider_calls::withheld_subscription_output` keeps its
    `pub(crate)` marker but the root re-exports it only for
    `cfg(all(test, feature = "sqlite"))` (only tests use it outside
    `withheld_replay`, and an unused re-export fails warnings-denied Clippy);
    `capability_delivery::brokered_mutation_binding` stays `pub(crate)` but the
    root no longer re-exports it (nothing outside the module uses it).
  - Inherent `impl` blocks that span files are now several blocks:
    `AiCodexAppServerProtocolActor` (6 blocks) and `AiCodexAppServerRunPool`
    (3 blocks), `OrmAiSubscriptionWaitService` (one block per file) and
    `AiCapabilityDiscoveryBroker` (two blocks became eight).
  - Formatting and test layout: rustfmt removed the braces around one
    single-expression closure in the `provider_calls` test
    `background_submission_binds_one_call_and_parks_run_without_a_lease` and a
    trailing generic comma in the `orm_subscription_waits` test fixture
    `TestReplaySource`; the `provider_calls` `tests.rs` drops two `#[path]`
    attributes that only named the default path; and the two opt-in live
    Codex checks now run from `tests_live`, so the `--exact` test paths in the
    provider-session guide
    (`docs/provider-sessions-and-hosted-activity.md`) are updated.
  Log targets: `tracing` events and spans without an explicit `target:` report
  the module path of the file that holds them, so after this change they name
  the new submodule instead of the module root. Two of the four modules
  contain such events:
  - `codex_app_server`: the ignored-notification warning
    (`ignored Codex notification`, `method = "thread/readState/changed"`)
    now reports
    `graphql_orm_ai::providers::codex_app_server::protocol_notifications`
    instead of `graphql_orm_ai::providers::codex_app_server`.
  - `orm_subscription_waits`: the four `claim_next` events (three `warn!`, one
    `debug!`) now report
    `graphql_orm_ai::orm_subscription_waits::claiming::claim_next` instead of
    `graphql_orm_ai::orm_subscription_waits`.
  `provider_calls` and `capability_delivery` emit no `tracing` events or
  spans, so their targets are unchanged. Filters that match by crate or module
  prefix (for example `graphql_orm_ai::orm_subscription_waits=warn`) still
  match; only a filter on an exact module path needs updating. This stays
  **No action** for hosts that filter by crate or module prefix.
  No effective visibility widened, and no public Rust API, SemVer, GraphQL SDL,
  serde, feature-gate, process launch, sandbox, protocol, disclosure, budget,
  tool-dispatch, capability visibility, authorization, leasing, fencing,
  persistence, or behavioral changes. These are internal refactors; hosts
  using the public `graphql-orm-ai` API need no change.

## 0.403.0 to 0.404.0: internal module decomposition (#506)

**No action.** Public Rust APIs, GraphQL SDL, serde representations, feature
gates, runtime behavior, and persistence schemas are unchanged
(`AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`). No schema, data, or API
migration is needed.

- Five modules are now thin Rust 2018+ module roots with explicit
  visibility-preserving re-exports and private submodules (no glob re-exports,
  no `mod.rs`, no effective visibility widened):
  - `src/orm_coordinator.rs` (6,420 -> 32 lines): 10 private production submodules (`admission`, `boundaries`, `checkpoints`, `coordinator`, `dynamic_tools`, `execution`, `heartbeat`, `lifecycle`, `plan`, `types`) and an SQLite-gated `tests` submodule with 4 support (`fixtures`, `planners`, `providers`, `services`) and 5 test (`adoption`, `chat`, `dynamic_tools`, `retained_sessions`, `tool_loop`) submodules under `src/orm_coordinator/`; the existing `src/orm_coordinator_heartbeat_tests.rs` is untouched.
  - `src/providers/openai.rs` (5,894 -> 38 lines): 8 private production submodules (`background`, `config`, `deletion`, `dispatch`, `normalizer`, `provider`, `request`, `transport`) and 8 `#[cfg(all(test, feature = "provider-openai-core"))]` test submodules (`tests_background`, `tests_deletion`, `tests_dns`, `tests_entity_references`, `tests_normalizer`, `tests_request`, `tests_streaming`, `tests_support`) under `src/providers/openai/`.
  - `src/orm_tools.rs` (5,929 -> 187 lines): 16 private production submodules (`application_service`, `approval_request`, `approved_execution`, `approved_prepare`, `broker_disclosure`, `broker_failure` with its `broker_correction_tests`, `broker_metadata`, `call_context`, `call_outcomes`, `call_validation`, `capability_broker`, `consequential_service`, `native_approval`, `read_only`, `unapproved_execution`, `unapproved_request`) under `src/orm_tools/` beside the unchanged `brokered`, `media`, `native_preflight` and `task_context`; the root keeps the two service structs and the private phase-data structs.
  - `src/orm_runs.rs` (12,382 -> 65 lines): 11 private production submodules, eight of which have nested submodules (30 in total), under `src/orm_runs/` (`approval_handoff/{claim,reconcile}`, `approvals/{consume,request}`, `checkpoints/{adoption,context,coordinator,provider_output}`, `dependents/{approvals,candidates,close,dispatch,quarantine}`, `events/{metadata,proposal,stream_events,terminal,ui_intent}`, `fencing`, `lifecycle/{claim,completion,lease,service}`, `prepared`, `recovery/{budget_settlement,classification,filtering,lease_recovery,progress}`, `tool_calls/{finish,native_approvals,start}`, `types`) and `#[cfg(test)]` test submodules (`checkpoint_parity`, `tests_support`, `tests_completion`, `tests_lifecycle`, `tests_native_approvals`, `tests_native_checkpoints`, `tests_recovery`, `tests_recovery_policy`); the existing `native_checkpoints` and `tool_media` submodules keep their bodies and only replace `use super::*` with explicit imports.
  - `src/orm_approvals.rs` (6,139 -> 29 lines): 11 private production submodules (`binding`, `consume`, `context`, `decisions`, `limits`, `outcomes`, `request`, `service`, `wait_policy`, `wait_reconciliation`, `wait_snapshot`) and a `#[cfg(all(test, feature = "sqlite"))]` `unit_tests` submodule with 8 test files (`access`, `lifecycle`, `listing`, `principals`, `restore`, `support`, `wait_closure`, `wait_reconciliation`) under `src/orm_approvals/`.
  Edits beyond pure moves (no function was split, merged or rewritten, and no
  helper was extracted, in any of the five modules):
  - Import paths: each new file imports what it needs (the `orm_tools`
    submodules and the `orm_coordinator` test modules use `use super::*;`, like
    the existing `orm_tools` submodules), `orm_coordinator` imports the
    private `AiReadOnlyAgentRunOutcome` variants explicitly, and the existing
    `orm_runs::native_checkpoints` and `orm_runs::tool_media` replace
    `use super::*` with explicit imports (their bodies are unchanged).
  - `pub(super)` (scoped to the module's own tree) on items, methods, fields
    and test helpers that sibling submodules now share, in all five modules
    (`pub(in crate::orm_runs)` where a deeper submodule shares an item);
    old `pub(super)` items in `providers/openai` are now
    `pub(in crate::providers)`, which is the same scope. `map_protection` in
    `orm_approvals` is `pub(crate)` in `binding.rs` and re-exported
    `pub(super)` from the root, so its effective visibility is unchanged.
  - Doc-link targets: one rustdoc link in `OpenAiFileDeletionService::new`
    gained an explicit `super::OpenAiProvider` target, three private `orm_runs`
    doc links (`classify_expired_lease`, `close_run_dependents` and
    `expire_open_approvals_of_run`) now name the target's path, and two
    `#[cfg(doc)] use` lines in `orm_approvals` keep existing intra-doc links
    resolving.
  - `orm_runs`: `PROVIDER_SESSION_EVENT_METADATA_FORMAT` keeps its
    `pub(crate)` marker but is no longer re-exported from the module root
    inside the crate (nothing outside `events/metadata.rs` uses it, and an
    unused re-export fails warnings-denied Clippy).
  - Paths that changed with the move: the `orm_coordinator` heartbeat
    `include!` path gained `../`, `providers/openai` uses `super::super::http::`
    and `super::super::endpoint::` (rustfmt then braced four
    `echoed_model_matches` closure bodies), and the test-only
    `serialize_fixture_request` fixture now sits in an `impl` block in
    `tests_support` and calls `context(..)` instead of `tests::context(..)`.
  - Test layout: `orm_coordinator` test items lost one indentation level, and
    `broker_correction_tests` now lives at
    `orm_tools::broker_failure::broker_correction_tests`; the `orm_tools` test
    filter still selects all four tests.
  - `OpenAiProvider`'s inherent `impl` is two production blocks (`provider`,
    `request`) and `AiReadOnlyAgentCoordinator`'s is four, because each
    spans several files.
  The stale `operation_signature` comment in
  `examples/capability_context_benchmark.rs` now names
  `orm_tools/broker_metadata.rs`.
  No effective visibility widened, and no public Rust API, SemVer, GraphQL SDL,
  serde, feature-gate, authorization, credential, egress, TLS/SSRF, streaming,
  approval-decision, lease or heartbeat ordering, persistence, or behavioral
  changes.
  Log targets: `tracing` events and spans without an explicit `target:` report
  the module path of the file that holds them, so after this change they name
  the new submodule instead of the module root. Three modules contain such
  events: `orm_runs` (the two `claim_next` `tracing::warn!` events) now report
  `graphql_orm_ai::orm_runs::lifecycle::claim` instead of
  `graphql_orm_ai::orm_runs`; `orm_coordinator` (the `initial_plan_phase_invalid`
  warning) reports `graphql_orm_ai::orm_coordinator::execution` instead of
  `graphql_orm_ai::orm_coordinator`; and `orm_supervised_coordinator` (the
  `supervised_initial_plan_phase_invalid` warning, from Merge Train 46's
  decomposition in 0.403.0) reports
  `graphql_orm_ai::orm_supervised_coordinator::lifecycle` instead of
  `graphql_orm_ai::orm_supervised_coordinator`. Filters that match by crate or
  module prefix (for example `graphql_orm_ai::orm_runs=warn`) still match;
  only a filter on an exact module path needs updating. None of
  `providers/openai`, `orm_tools`, `orm_approvals`, or the other nine modules
  decomposed in 0.403.0 emits `tracing` events or spans, so their targets are
  unchanged. This stays **No action** for hosts that filter by crate or module
  prefix.
  These are internal refactors; hosts using the public `graphql-orm-ai` API
  need no change.

## 0.402.0 to 0.403.0: internal module decomposition (#506)

**No action.** Public Rust APIs, GraphQL SDL, serde representations, feature
gates, runtime behavior, and persistence schemas are unchanged
(`AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`). No schema, data, or API
migration is needed.

- Ten modules are now thin Rust 2018+ module roots with explicit
  visibility-preserving re-exports and private submodules (no glob re-exports,
  no `mod.rs`, no effective visibility widened):
  - `src/providers/anthropic.rs` (2,758 -> 25 lines): 7 private submodules (`config`, `dispatch`, `normalizer` with a nested `content_blocks`, `provider`, `request`, `sse`, `wire`) and 6 `#[cfg(test)]` test submodules (`tests_dns`, `tests_entity_references`, `tests_normalizer`, `tests_provider`, `tests_request`, `tests_support`) under `src/providers/anthropic/`.
  - `src/remote_execution.rs` (2,443 -> 25 lines): 6 private submodules (`adapter`, `authority`, `capability`, `delegation`, `policy`, `validation`) and 4 `#[cfg(test)]` test submodules (`tests_authority`, `tests_delegation`, `tests_mutations`, `tests_support`) under `src/remote_execution/`.
  - `src/runtime.rs` (2,738 -> 28 lines): 12 private submodules (`accessors`, `builder` with a nested `build`, `compaction`, `egress`, `mutation_capabilities`, `provider_dispatch`, `provider_lifecycle`, `query_capabilities`, `readiness`, `subscriptions`, `tool_execution`, `types`) and 2 test submodules (`dependent_effect_guard_tests`, `mutation_binding_tests`) under `src/runtime/`.
  - `src/orm_checkpoints.rs` (2,917 -> 51 lines): 11 new private submodules (`adoption`, `payloads`, `persist`, `service`, `stateless_replay`, `supervised_adopt`, `supervised_persist`, `supervised_turn`, `tool_batch_adopt`, `types`, `validation`) beside the unchanged `native` and `tool_media` under `src/orm_checkpoints/`.
  - `src/orm_sessions.rs` (2,906 -> 23 lines): 12 private production submodules (`access`, `bootstrap`, `entity_references`, `execution_selection`, `lifecycle`, `limits`, `message_reads`, `rename`, `send_message`, `service`, `session_reads`, `support`) and 2 test submodules (`bootstrap_snapshot_tests`, `bootstrap_window_tests`) under `src/orm_sessions/`.
  - `src/orm_budget.rs` (2,909 -> 23 lines): 12 private production submodules (`amounts`, `counters`, `periods`, `policy`, `reconcile`, `records`, `reserve`, `service`, `settlement`, `types`, `usage`, `validation`) and a `#[cfg(all(test, feature = "sqlite"))]` `tests` submodule under `src/orm_budget/`.
  - `src/orm_configuration.rs` (3,313 -> 31 lines): 12 private production submodules (`audit`, `budget_capacity`, `budget_policies`, `budget_reclamation`, `content_protection`, `credentials`, `provider_profile_policy`, `provider_profiles`, `retention`, `secret_cleanup`, `service`, `types`) and a `#[cfg(test)]` `tests` submodule under `src/orm_configuration/`; the existing `orm_configuration_provider_profile_tests.rs` is unchanged.
  - `src/orm_restore.rs` (3,905 -> 18 lines): 7 private production submodules (`attachment_audit`, `attachment_validation`, `collector`, `facts`, `limits`, `paging`, `policy_audit`) and a `#[cfg(all(test, feature = "sqlite"))]` `tests` submodule under `src/orm_restore/`.
  - `src/orm_supervised_coordinator.rs` (5,480 -> 46 lines): 10 new private production submodules (`boundaries`, `completion`, `coordinator`, `execution`, `heartbeat`, `lifecycle`, `mutations`, `plan`, `replan`, `types`) beside the unchanged `native`, and 4 `#[cfg(test)]` test submodules (`tests_guards_and_refusals`, `tests_heartbeats_and_planning`, `tests_lifecycle`, `tests_support`) under `src/orm_supervised_coordinator/`.
  - `src/orm_runtime_recovery.rs` (3,168 -> 41 lines): 8 private production submodules (`acknowledge`, `anchor`, `closure`, `fence`, `ledger`, `reconcile`, `service`, `types`) and 5 test submodules (`test_epochs`, `tests_anchor`, `tests_epochs_and_upgrade`, `tests_restore_and_fencing`, `tests_support`) under `src/orm_runtime_recovery/`.
  Not pure moves (each reviewed as behavior-equivalent; compile, Clippy and
  tests are covered by CI, not by the reviews):
  - `orm_checkpoints`: the stateless-replay evidence validation block inside
    `OrmAiCoordinatorCheckpointService::adopt` is extracted into the private
    helper `verify_stateless_replay_evidence` (`stateless_replay.rs`). The
    `historical_turn_budgets` bookkeeping moves with it, the shared
    `durable_ids` and `provider_call_ids` dedup state is passed as `&mut`, and
    the call stays at the same point, before the current-policy and
    reauthorization checks.
  - `orm_supervised_coordinator`: the roughly 1,265-line `execute_turn_step` is
    restructured, not only moved. A runner (`execution/runner.rs`) drives three
    heap-boxed phases: preflight (`prepare_turn_preflight` and
    `revalidate_rules_after_consume`), provider (`execute_provider_phase`) and
    observation (`observe_and_finish_turn` and `complete_provider_turn`), plus
    the mutation helpers `handle_tool_call_turn`,
    `finalize_native_pending_approval`, `execute_automatic_mutation_turn` and
    `stage_supervised_approval_turn` (`mutations/`). New private carrier types
    (`PreparedTurn`, `PreflightOutcome`, `ExecutedProviderTurn`,
    `ProviderPhaseOutcome` and the `ReclaimedSession` alias) pass state between
    phases, and the three identical post-consume revalidation blocks
    (supervised, automatic, subscription) now share one helper that takes the
    same changed and denied codes. Error and recovery codes, their order,
    cancellation checks, retained-response recording, session cleanup and the
    explicit drops before the replan callback are preserved. Some locals now
    drop at the end of the provider phase instead of the end of the turn; none
    has a `Drop` implementation.
  - `orm_sessions`: `send_message` is split into `prepare_message_submission`
    and `persist_message_submission` linked by a private
    `PreparedMessageSubmission` struct, and each `AiSessionService` method
    forwards to a `<name>_impl` function. Three side-effect-free local
    assignments moved relative to `now_unix_seconds()`.
  - `orm_configuration`: the twelve `AiConfigurationService` method bodies
    became `pub(super)` free functions taking `&OrmAiConfigurationService`,
    and the trait implementation forwards to them.
  - `orm_restore` and `remote_execution`: reads of private limit and request
    fields across the new module boundary now use the existing `const fn`
    accessors (for example `limits.maximum_runs()`), which return the same
    fields unchanged.
  - `providers/anthropic`: `dispatch_body` (which never used `self`) became a
    free `pub(super)` function, and `visible_text_bytes` has separate
    `#[cfg(test)]` and non-test field declarations.
  - Test-only and doc-only: explicit imports replace `use super::*` in
    several test modules, a few intra-doc links gained a `crate::` or `super::`
    path, `orm_runtime_recovery` test helpers carry their `cfg` on the `mod`
    declaration, and `GENERATED_QUERY_SDL` in the `remote_execution` tests
    lost four columns of indentation.
  These are internal refactors; hosts using the public `graphql-orm-ai` API
  need no change.

## 0.401.0 to 0.402.0: internal module decomposition (#506)

**No action.** Public Rust APIs, GraphQL SDL, serde representations, feature
gates, runtime behavior, and persistence schemas are unchanged
(`AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`). No schema, data, or API
migration is needed.

- Six modules are now thin Rust 2018+ module roots with explicit
  visibility-preserving re-exports and private submodules (no glob re-exports,
  no `mod.rs`, no effective visibility widened):
  - `src/orm_proposals.rs` (1,510 -> 16 lines): 6 private production submodules (`outcome`, `review`, `service`, `staging`, `types`, `validation`) and 2 `#[cfg(all(test, feature = "sqlite"))]` test submodules (`tests`, `tests_support`) under `src/orm_proposals/`.
  - `src/providers/ollama.rs` (1,885 -> 10 lines): 3 private submodules (`provider`, `request`, `stream`) and a `#[cfg(test)]` `tests` submodule (`tests/{fixtures,provider,stream}.rs`) under `src/providers/ollama/`.
  - `src/entity_references.rs` (1,787 -> 67 lines): 5 private production submodules (`delivery`, `dispatch`, `envelopes`, `registry`, `types`) and a `#[cfg(test)]` `tests` submodule under `src/entity_references/`.
  - `src/tools.rs` (2,163 -> 19 lines): 6 private submodules (`authorization`, `capabilities`, `catalog`, `registration`, `target_policy`, `validation`) and a `#[cfg(test)]` `tests` submodule under `src/tools/`.
  - `src/providers/chat_completions.rs` (2,251 -> 18 lines): 4 private submodules (`config`, `normalizer`, `provider`, `request`) and `#[cfg(test)]` test submodules (`tests/{delivery,normalizer,policy,streaming,support}.rs`) under `src/providers/chat_completions/`.
  - `src/orm_context_compaction.rs` (2,065 -> 20 lines): 5 private production submodules (`prepare`, `service`, `storage`, `types`, `validation`) and `#[cfg(test)]` submodules (`test_support`, `tests`) under `src/orm_context_compaction/`.

## 0.400.0 to 0.401.0: internal module decomposition (#506)

**No action.** Public Rust APIs, GraphQL SDL, serde representations, feature
gates, runtime behavior, and persistence schemas are unchanged
(`AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`). No schema, data, or API
migration is needed.

- Six modules are now thin Rust 2018+ module roots with explicit
  visibility-preserving re-exports and private submodules (no glob re-exports,
  no `mod.rs`, no effective visibility widened):
  - `src/providers/grok_acp_provider/registration.rs` (403 -> 8 lines): 4 private submodules (`accessors`, `builders`, `types`, `validation`) under `src/providers/grok_acp_provider/registration/`.
  - `src/orm_provider_session/validation.rs` (399 -> 16 lines): 4 private submodules (`claims`, `projections`, `query`, `record`) under `src/orm_provider_session/validation/`.
  - `src/harness_control_plane/catalog.rs` (417 -> 13 lines): 4 private submodules (`entry`, `option_descriptor`, `option_types`, `service`) under `src/harness_control_plane/catalog/`.
  - `src/harness_control_plane/maintenance.rs` (440 -> 17 lines): 6 private submodules (`advisory`, `executable_policy`, `origin`, `outcome`, `plan`, `service`) under `src/harness_control_plane/maintenance/`.
  - `src/orm_provider_session/service.rs` (384 -> 7 lines): 3 private submodules (`access`, `provider_session_service`, `types`) under `src/orm_provider_session/service/`.
  - `src/telemetry/lifecycle.rs` (377 -> 3 lines): 3 private submodules (`restore`, `retention`, `runs`) under `src/telemetry/lifecycle/`.

## 0.399.0 to 0.400.0: adopt `agql-auth` `v0.29.0` (#1462)

**Action needed** in `graphql-orm-ai` `0.400.0` for hosts with direct
`agql-auth` dependencies. No database, GraphQL SDL, or AI schema-module
migration is needed (`AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`).

- Align direct `agql-auth` dependencies on `tag = "v0.29.0", version = "0.29.0"`
  (commit `b2083ad02642e9b338e85f71cb56ae620e4d716d`, `pqc` off by default)
  alongside `graphql-orm` `0.325.0`, and refresh all lockfiles.
- Update any host callsites affected by `agql-auth`'s `0.28.x -> 0.29.0`
  public-API cleanup (`jsonwebtoken` types removed in favor of
  `agql_auth::JwsAlgorithm` / `VerificationKey` / `ResolvedKey::new`,
  `#[non_exhaustive]` `JwtSigningConfig`,
  `JwtVerificationKey::public_key_pem() -> Option<&str>`).

[Workspace migration guide](../../MIGRATION.md#03250-adopt-agql-auth-v0290-and-opt-in-router-pqc-ml-dsa-1462)

## 0.398.1 to 0.399.0: prefer hybrid post-quantum `X25519MLKEM768` TLS key exchange (#1463)

**No action.** No public Rust API, GraphQL SDL, or persistence changes; no
schema or data migration is needed (`AI_SCHEMA_MODULE_VERSION` remains
`"0.92.0"`).

- `provider-tls-aws-lc` (and every `provider-*` feature that enables it) now
  enables `rustls/prefer-post-quantum` so outbound provider HTTPS clients offer
  hybrid post-quantum `X25519MLKEM768` key exchange first and fall back to
  classical `X25519` against servers that do not support it.
- `provider-tls-ring` continues to build without `aws-lc-rs` or `aws-lc-sys`,
  and `provider-tls-native` continues to build without `rustls`. Because `ring`
  has no ML-KEM implementation, `provider-tls-ring` **cannot negotiate
  post-quantum key exchange (`X25519MLKEM768`)**; hosts that want hybrid
  post-quantum TLS key exchange should select `provider-tls-aws-lc` (or the
  default `provider-*` features).

## 0.398.0 to 0.398.1: single-provider Clippy `dead_code` fix

**No action needed.** `AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`, and no
public Rust API, GraphQL SDL, persistence schema, or runtime behavior changes.
This patch adds `#[cfg_attr(not(feature = "provider-openai"), allow(dead_code))]`
to deprecated `OpenAiProvider::with_entity_reference_delivery_age` so
single-provider builds (`provider-xai` or `provider-openai-compatible` without
`provider-openai`) compile cleanly under `-D warnings`.

## 0.398.0: promote `next/breaking` with `agql-auth` `v0.28.1` and schema module `0.92.0` (#1119)

**Action needed** when upgrading from `graphql-orm-ai` `0.397.0`
(`workspace-2026.12.10.4`).

- **Auth alignment (#1119):** Align direct `agql-auth` dependencies on
  `tag = "v0.28.1", version = "0.28.1"` (commit
  `1ea36861b9d0e553524dbfde36fb170d181d4045`, `jsonwebtoken 12`) and follow all
  breaking sections below (`tool-media-image`, `#1063`, `#1097`, `#1130`,
  `#551`, `#828`).
- **Schema migration required (`0.91.0` -> `0.92.0`):** `AI_SCHEMA_MODULE_VERSION`
  advances from `"0.91.0"` (already released on `main` in `0.278.0`) to
  **`"0.92.0"`** to add two nullable columns (`provider_tool_id` and
  `provider_tool_fingerprint`) to `graphql_orm_ai_tool_calls`. Plan and apply
  the managed schema migration for `AiSchemaModule` before starting workers.
- **SQL Server TLS (`#1295`):** Opt-in `mssql-rustls` from `0.278.0` is
  preserved alongside all untouched `#506` module decompositions and the
  explicit crate-root facade in `src/lib.rs`.

## 0.209.0: adopt `agql-auth` `v0.28.1` (#1119)

**Action needed** in AI 0.209.0 for hosts with direct `agql-auth` dependencies.
Align direct `agql-auth` dependencies on `tag = "v0.28.1", version = "0.28.1"`
(locked commit `1ea36861b9d0e553524dbfde36fb170d181d4045`) alongside
`graphql-orm` 0.313.0 and refresh lockfiles so host, ORM, AI, AI harnesses, and
router share one Auth type universe. Zero breaking API changes relative to
`v0.28.0`; no database or AI schema-module migration is needed
(`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`).

[Workspace migration guide](../../MIGRATION.md#adopt-agql-auth-v0281-1119)

## 0.208.0: sync main 0.204.0 into the breaking release

**No action** beyond the sections below. 0.208.0 combines the breaking release
(`0.205.0`–`0.207.0`: opt-in `tool-media-image` + startup validation,
`agql-auth` `v0.28.0`) with main's
[0.202.0 SSE decoder, retention batching, claim backoff, and batched approval listing](#02000-to-02020-sse-decoder-fixes-retention-batching-claim-backoff-and-batched-approval-listing)
and [0.204.0 set-based retention deletes and approval session guard](#02020-to-02040-set-based-retention-deletes-approval-session-guard-and-test-consolidation).
No schema or data migration is needed (`AI_SCHEMA_MODULE_VERSION` remains
`0.91.0`).

## Breaking release (unreleased)

### Adopt `agql-auth` `v0.28.0` (#1119)

**Action needed** in AI 0.207.0 for every host that passes `agql-auth`
principals, references, or resolvers into `graphql-orm-ai`. No database or AI
schema-module migration is needed (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`).

- Update direct `agql-auth` dependencies to
  `tag = "v0.28.0", version = "0.28.0"` (locked commit
  `9069f57107e24d671e163173268d8a18adc35e07`) so host, ORM, AI, and router
  resolve one `agql-auth` type universe.
- Update construction and matches for boxed `AuthPrincipal::User(Box<AuthUser>)`
  and `#[non_exhaustive]` `AuthPrincipal`, `AuthUser`, and `ApiTokenPrincipal`.
- Ensure `CurrentPrincipalResolver` implementations populate
  `token_claims.expires_at` and (when resolving a namespace-projected or
  audience-bound user reference) `token_claims.audience` on resolved user
  principals, because `agql-auth` `v0.28.0`'s `ResolvedPrincipal::new` rejects
  expiry-less/expired principals and checks `reference.audience == metadata.audience`.

[Workspace migration guide](../../MIGRATION.md#adopt-agql-auth-v0280-and-jsonwebtoken-12-1119)

### Opt-in `tool-media-image` feature for protected tool-result image decoding (#1035)

**Action needed** in AI 0.205.0 / 0.206.0 for hosts that use protected
tool-result image decoding (`AiResolvedToolImage::new`,
`AiResolvedToolImage::decode_bounded`, `AiRuntimeBuilder::tool_result_media_resolver`,
or registered tools declaring `AiToolResultMediaPolicy`). No database or AI
schema-module migration is needed (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`;
`0.204.0` is reserved for `main`).

Previously, `graphql-orm-ai` unconditionally depended on `image = "=0.25.10"`
with its JPEG and PNG codecs even for hosts that never decoded tool-result
images. In 0.205.0 / 0.206.0, `image` is optional and gated behind the explicit
opt-in `tool-media-image` feature (not in `default`):

- Default (`sqlite`), `postgres`, and `mssql` builds without `tool-media-image`
  do not compile or link `image`, `zune-jpeg`, `png`, or `fdeflate`.
- When `tool-media-image` is disabled, misconfigured hosts fail fast at startup
  in `AiRuntimeBuilder::build` with `AiError::InvalidConfiguration` naming the
  `graphql-orm-ai` `tool-media-image` feature if any registered tool declares
  `result_media` or any `tool_result_media_resolver` is configured (0.206.0).
  Legitimate non-media runtimes build normally.
- As defense-in-depth, `AiResolvedToolImage::new`,
  `AiResolvedToolImage::decode_bounded`, media-declaring tool preflight, and
  retained image reopening also fail closed with `AiError::Forbidden` without
  accepting unvalidated image bytes.

Before:

```toml
graphql-orm-ai = { version = "0.203.0", default-features = false, features = ["sqlite", "provider-codex-app-server"] }
```

After (only for hosts that decode protected tool-result images):

```toml
graphql-orm-ai = { version = "0.206.0", default-features = false, features = ["sqlite", "provider-codex-app-server", "tool-media-image"] }
```

Hosts that do not use tool-result image decoding need no feature changes beyond
updating to 0.206.0.

[Workspace migration guide](../../MIGRATION.md#opt-in-tool-media-image-feature-for-protected-tool-result-image-decoding-1035)

### Sync main AI 0.200.0 into the breaking release

**Action needed** for ORM deployments: apply AI schema module `0.91.0`.

AI 0.203.0 includes main's
[0.190.0 to 0.194.0 quarantine isolation](#01900-to-01940-subscription-wait-quarantine-isolation),
[0.194.0 to 0.195.0 usage sub-channels, IANA rollups and external ingestion](#01940-to-01950-usage-sub-channels-iana-rollups-and-external-ingestion)
and [0.196.0 to 0.200.0 scope key bounds and follow-ups](#01960-to-02000-scope-key-bounds-injectable-session-clock-and-usagewaiter-follow-ups).
Where those sections name module `0.88.0` or `0.90.0`, a host on the breaking
release applies `0.91.0`, which carries main's `0.90.0` usage columns, index and
external-usage table together with the breaking line's `0.89.0` tool-call
columns, `"failed"` adoption state and session-triage tables. The
[module upgrade, downgrade and restore rules](#clamp-broker-changed-predicate-ceiling-and-unify-registration-errors-1043)
apply to `0.91.0` unchanged. AI 0.202.0 is reserved for main.

### Per-table streaming source for `AiBackupRestorePreflight::restore_backup_rows` (#1130)

**Action needed** in AI 0.201.0 (with ORM 0.287.0) for callers invoking
`AiBackupRestorePreflight::restore_backup_rows` directly. No database or AI
schema-module migration is needed (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`).

`AiBackupRestorePreflight::restore_backup_rows` now takes
`source: &mut S where S: graphql_orm::graphql::orm::BackupTableRowSource + ?Sized`
instead of `&BTreeMap<String, Vec<BackupRow>>`, matching
`GraphqlOrmBackupRuntime::restore_backup_rows`. Metadata preflight still runs
before `source` is polled or any database transaction opens.
`BTreeMap<String, Vec<BackupRow>>` implements `BackupTableRowSource` by moving
each table's rows out on demand.

Before:

```rust
let decision = preflight
    .restore_backup_rows(
        &database,
        &authenticated_metadata,
        &backup_schema,
        &current_schema,
        &rows_by_table,
        &RestoreContext::empty_database(),
    )
    .await?;
```

After:

```rust
let mut source = rows_by_table; // or a custom `BackupTableRowSource`
let decision = preflight
    .restore_backup_rows(
        &database,
        &authenticated_metadata,
        &backup_schema,
        &current_schema,
        &mut source,
        &RestoreContext::empty_database(),
    )
    .await?;
```

[Workspace migration guide](../../MIGRATION.md#per-table-streaming-backup-exportrestore-and-fail-closed-row-less-compaction-1130)

### Private disclosure-schema fields, default-off HTTP entity references, and local harness environment allowlist (#1063)

**Action needed** in AI 0.199.0 (with tool profiles 0.49.0 and AI harnesses
0.3.0) for hosts that access `AiDisclosureSchema` fields directly, rely on HTTP
provider adapters delivering resolved entity references without opting in, or
implement/configure local harness process launchers that require specific host
environment variables. No schema or data migration is needed
(`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`).

1. **Private `AiDisclosureSchema` fields.** `AiDisclosureSchema` (re-exported
   from `graphql-orm-ai-tool-profiles` `0.49.0`) now has private `version`,
   `root`, and `fingerprint` fields. Construct instances with
   `AiDisclosureSchema::new` or `AiDisclosureSchema::from_verified_parts`, and
   read them with `version()`, `root()`, and `fingerprint()`.

   Before

   ```rust
   let schema = AiDisclosureSchema {
       version: "records-v1".to_owned(),
       root,
       fingerprint: expected_fingerprint,
   };
   let fp = schema.fingerprint.clone();
   let shape = &schema.root;
   ```

   After

   ```rust
   let schema = AiDisclosureSchema::from_verified_parts(
       "records-v1",
       root,
       &expected_fingerprint,
   )?;
   let fp = schema.fingerprint().to_owned();
   let shape = schema.root();
   ```

2. **Default-off resolved entity references for HTTP providers.**
   `OpenAiProvider` (streaming and background submission), `XAiProvider`,
   `OpenAiCompatibleProvider`, `AnthropicProvider`, `ChatCompletionsProvider`,
   and `OllamaProvider` now default to sending unavailable markers for every
   entity reference, matching the local-process adapters. Opt in explicitly per
   adapter with `with_resolved_entity_reference_delivery(maximum_age)`. Hosts
   that already call the deprecated `with_entity_reference_delivery_age(age)`
   continue to opt in with that bound without a behavior change, and should
   migrate to `with_resolved_entity_reference_delivery(age)`.

   Before

   ```rust
   // Delivered resolved entity references by default (60s bound).
   let provider = AnthropicProvider::new(config, secrets)?;
   ```

   After

   ```rust
   // Opt in explicitly per HTTP provider adapter with a freshness bound.
   let provider = AnthropicProvider::new(config, secrets)?
       .with_resolved_entity_reference_delivery(Duration::from_secs(30))?;
   ```

3. **Explicit environment-variable allowlist for local harness processes.**
   `AiLocalHarnessRegistration` now carries an empty-by-default
   `AiHarnessEnvironmentAllowlist`. Launchers implementing
   `AiLocalHarnessProcessLauncher` must clear the inherited host environment
   (`Command::env_clear()`) and forward only variables present in
   `registration.environment_allowlist()` (for example via
   `collect_process_environment()` or `filter_environment(...)`). Hosts whose
   harness executable requires specific host environment variables opt in on the
   registration with `with_environment_allowlist([...])?`. Names are matched
   case-insensitively and the following are rejected fail-closed, as are
   non-ASCII or malformed names: the prefixes `LD_*`, `DYLD_*`, `PYTHON*`
   (including `PYTHONPATH` and `PYTHONSTARTUP`), `PERL5*` (including
   `PERL5OPT`) and `GIT_CONFIG*`, plus `BASH_ENV`, `ENV`, `IFS`, `NODE_OPTIONS`,
   `NODE_PATH`, `PERLLIB`, `RUBYOPT`, `RUBYLIB`, `JAVA_TOOL_OPTIONS`,
   `JDK_JAVA_OPTIONS`, `_JAVA_OPTIONS`, `GCONV_PATH`, `ZDOTDIR`,
   `GIT_SSH_COMMAND`, `GIT_EXEC_PATH`, `LUA_INIT`, `SSLKEYLOGFILE`,
   `PROMPT_COMMAND`, `SHELLOPTS` and `BASHOPTS`. A host that previously
   forwarded one of these (for example `PYTHONPATH`) must stop; there is no
   opt-out.

   Before

   ```rust
   let registration = AiLocalHarnessRegistration::new(
       logical_model,
       executable,
       arguments,
       working_directory,
       executable_sha256,
       executable_version,
       sandbox_profile,
       limits,
       capabilities,
   )?;
   ```

   After

   ```rust
   let registration = AiLocalHarnessRegistration::new(
       logical_model,
       executable,
       arguments,
       working_directory,
       executable_sha256,
       executable_version,
       sandbox_profile,
       limits,
       capabilities,
   )?
   .with_environment_allowlist(["LANG", "TZ"])?;

   // Inside the deployment launcher:
   let allowed_env = registration.environment_allowlist().collect_process_environment()?;
   command.env_clear().envs(allowed_env);
   ```

### Backup schema module identity and pre-import newer-module refusal (#1097)

**Action needed** in AI 0.198.0 for hosts that take or restore portable AI
backups if you want newer-module backups refused automatically before any row
import. **No action** for hosts that do not use portable backups, and no schema
or data migration is needed (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`).

- **Record AI schema module identity in backup metadata:** call
  `AiBackupSchemaModuleIdentity::current_metadata_entry()` (or
  `write_current_to_metadata`) and pass the `(key, value)` entry under
  `AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY`
  (`com.dastari.graphql-orm-ai/schema-module-identity`) into backup manifest
  metadata. Prefer `graphql-orm-backup` 0.42.0's
  `BackupSnapshotConfig::with_metadata_entry` (which does not depend on adapter
  forwarding), or `OrmBackupAdapter::with_backup_metadata_entry` (custom
  `GraphqlOrmBackupAdapter` wrappers must forward `backup_metadata` and
  `validate_restore_metadata`). The entry records the module ID, canonical
  `MAJOR.MINOR.PATCH` version, and compiled fingerprint inside the sealed
  manifest.
- **Take a new full backup immediately after enabling identity recording:**
  `graphql-orm-backup` requires every incremental snapshot to carry the same
  manifest metadata as its parent. Enabling identity recording on an existing
  chain makes the next `create_incremental_backup*` fail with
  `BackupError::InvalidManifestChain` until a new full backup is taken.
- **Refuse newer-module and malformed backups before import:** construct
  `AiBackupRestorePreflight::for_current_module()` and enforce it before row
  import via `check_metadata` (prefer registering a `RestoreMetadataValidator`
  on `RestoreSnapshotConfig::with_metadata_validator` so adapter wrappers
  cannot drop it), `guard_import`, or `restore_backup_rows` (SQLite and
  PostgreSQL). When calling `check_metadata`, `guard_import`, or
  `restore_backup_rows` directly, pass only the authenticated manifest metadata
  from the same snapshot whose rows are being imported, and run (or dry-run)
  database restore before `restore_objects`.
  - **Newer module version (`NewerSchemaModule`):** refused **before** any
    import, transaction, or partial write with
    `AiBackupRestorePreflightError::NewerSchemaModule` (zero rows written).
  - **Malformed or oversized identity (`MalformedModuleIdentity`):** metadata
    is treated as untrusted input; values exceeding
    `MAX_AI_BACKUP_SCHEMA_MODULE_IDENTITY_BYTES` (512 bytes), containing
    control characters, unknown or duplicate JSON fields, unsupported format
    versions, unexpected module IDs, non-canonical versions, or invalid
    fingerprints fail closed before import.
  - **Same version, different compiled fingerprint
    (`SameVersionFingerprintMismatch`):** admitted to the existing
    reviewed-mismatch path (`reconcile_restore` reports fatal
    `AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH`, requiring explicit operator review
    and `acknowledge_reviewed_restore`) rather than hard-refusing disaster
    recovery. A pinned golden fingerprint test guards against accidental
    fingerprint drift without a module version bump.
  - **Older module version (`OlderModule`):** admitted (on a compatible
    physical schema) through the existing reviewed-mismatch path
    (`reconcile_restore` reporting `AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH` and
    `acknowledge_reviewed_restore`).
  - **Pre-identity backups and opt-in strict mode (`require_identity`):**
    backups taken before identity recording carry no entry under
    `AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY`. By default
    (`require_identity(false)`), preflight returns
    `AiBackupRestorePreflightDecision::LegacyWithoutIdentity` and restore
    continues through the existing post-restore reconciliation path. Once every
    writer records identity metadata and all pre-identity backups have aged
    out, enable `AiBackupRestorePreflight::for_current_module()?.require_identity(true)`
    to refuse backups missing an identity entry before import with
    `AiBackupRestorePreflightError::MissingModuleIdentity`.
- **Recovery and downgrade procedures:**
  - *Downgrading to an older `graphql-orm-ai` build:* never restore a backup
    taken by a newer AI schema module onto an older `graphql-orm-ai` build and
    never roll back a database in place onto an older build (older builds can
    misinterpret new persistent states or rows). Note also that older
    `graphql-orm-backup` releases (before 0.42.0) reject manifests containing
    `"metadata"` (`unknown field \`metadata\``) and cannot read snapshots
    recorded with identity metadata. Stop all workers/writers on
    the newer deployment, provision a fresh empty staging database at the older
    build's physical schema, restore a backup taken by that older (or earlier
    compatible) module version before the upgrade, and run `reconcile_restore`
    and `acknowledge_reviewed_restore` before opening the start gate and
    cutting over. If only a newer-module backup is available, upgrade the
    target deployment to a `graphql-orm-ai` build carrying at least that schema
    module version before restoring.
  - *Same-version fingerprint mismatch:* verify why the compiled fingerprint
    differs (for example an ORM descriptor hash or restore-hook change), inspect
    the `reconcile_restore` plan's `AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH`
    issue, and either restore with the exact build that produced the backup or
    explicitly confirm compatibility via `acknowledge_reviewed_restore`.
  - *Missing identity under strict mode or malformed identity:* for a legitimate
    pre-identity archive, temporarily restore with `require_identity(false)`
    and complete full reviewed reconciliation; for malformed identity metadata,
    verify manifest authenticity and obtain an untampered snapshot before
    retrying.

See [recovery and restore](docs/recovery-and-restore.md#schema-module-backup-identity-and-pre-import-refusal).

### Sync main AI 0.190.0 into the breaking release

**Action needed** for ORM deployments: apply AI schema module `0.89.0`.

AI 0.197.0 includes main's
[0.189.0 custody forwarding](#01850-to-01890-custody-field-policy-row-independence-forwarding)
and [0.190.0 session triage](#01890-to-01900-session-triage-and-visit-tracking).
Where those sections name module `0.88.0`, a host on the breaking release
applies `0.89.0`, which also carries the breaking line's tool-call columns and
`"failed"` adoption state. Follow the
[module upgrade, downgrade and restore rules](#clamp-broker-changed-predicate-ceiling-and-unify-registration-errors-1043).

### Clamp broker Changed predicate ceiling and unify registration errors (#1043)

**Action needed** in AI 0.188.0 for ORM deployments (AI schema module `0.89.0`),
custom `AiAgentCheckpointAdopter` / `AiAgentSupervisedCheckpointControl`
implementations and wrappers, and callers that match `AiError::EgressDenied` on
`OrmAiSubscriptionWaitService::register_wait` or inspect durable wait terminal
codes.

- **AI schema module `0.89.0` (upgrade path, downgrade boundary, and older
  backup restore).** This breaking release advances
  `AI_SCHEMA_MODULE_VERSION` to `0.89.0`, combining `#551`'s two additive
  nullable columns on `graphql_orm_ai_tool_calls` (`provider_tool_id` and
  `provider_tool_fingerprint`, no row backfill) and `#1043`'s new persisted
  `"failed"` adoption state on `graphql_orm_ai_subscription_wait_adoptions`
  with the session-triage tables of released module `0.88.0`
  (`graphql_orm_ai_session_triage` and `graphql_orm_ai_session_visits`, AI
  `0.190.0`). `plan_migration_to_entities` plans only what is missing: the two
  columns from released `0.88.0`; the two columns and the two tables from
  released `0.85.0` (`graphql-orm-ai-v0.181.0` to `v0.189.0`); and only the two
  tables from the unreleased `0.86.0` or `0.87.0` integration modules. Let
  in-flight runs finish before upgrading so the new live `0.89.0` successor
  epoch recorded by `readiness_proof()` does not invalidate active leases.
  - **Downgrade boundary:** Because `0.89.0` changes the module fingerprint,
    older builds (`0.85.0`, `0.88.0`, or unreleased `0.86.0`/`0.87.0`) report
    fatal `AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH` during `reconcile_restore`
    when passed the verified backup manifest fingerprint (and
    `AI_RESTORE_COORDINATOR_CHECKPOINT_INVALID` for `"failed"` adoption rows if
    the fingerprint comparison were bypassed). Because
    `acknowledge_reviewed_restore` accepts unresolved fatal issues by design,
    operators must **never** acknowledge a module fingerprint mismatch from a
    newer backup on an older build, and must **not** roll back a live `0.89.0`
    store in place (older `readiness_proof()` treats any live fingerprint change
    as a module upgrade).
  - **Restoring an older backup onto `0.89.0`:** Restore the tables from the
    older backup. The portable `graphql-orm-backup` restore requires the
    target's schema hash to equal the backup's exactly, so first restore it
    into a target that still has the schema it was taken from; a target that
    already has the `0.89.0` additions is refused with
    `BackupError::RestoreSchemaMismatch`. Then apply the `AiSchemaModule`
    `0.89.0` migration plan, run `reconcile_restore` passing the **authentic
    module fingerprint from the verified backup manifest** (never substitute
    the destination `0.89.0` fingerprint), and
    review the issues. For a backup without pending waiters (described below),
    confirm that no coordinator-checkpoint errors are reported
    (`invalid_coordinator_checkpoint_count == 0`, no
    `AI_RESTORE_COORDINATOR_CHECKPOINT_INVALID`) and that
    `AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH` is the single expected fatal issue
    (alongside any `AI_RESTORE_AUDIT_INCOMPLETE` items for unimplemented
    audits). After that review, call `acknowledge_reviewed_restore` to open a
    live `0.89.0` epoch. Previously
    valid settled states (`adopted` with `consumed` adoption, `cancelled`, and
    `recovery_required`) remain valid under `0.89.0` alongside `"failed"`.
    Pending waiters (`waiting`, `claimed`, and `adopted` without a `consumed`
    adoption) are **not** rewritten by closure: `OrmAiRestoreFactCollector`
    still counts them as `AI_RESTORE_COORDINATOR_CHECKPOINT_INVALID` while
    closure moves unfinished runs to `RecoveryRequired`. A backup that holds
    pending waiters therefore always reports that issue, together with a fatal
    `AI_RESTORE_AUDIT_INVALID` for `coordinator_checkpoints`. Both are expected
    alongside the fingerprint mismatch: before acknowledging, confirm that the
    collected `invalid_coordinator_checkpoint_count` equals the number of
    pending waiters in the backup, investigate any excess (such as an unknown
    state, an orphaned adoption or a truncated audit), and review the issues
    under your restore policy.
- **Required checkpoint-trait method for custom adapters and wrappers.**
  `AiAgentCheckpointAdopter` and `AiAgentSupervisedCheckpointControl` add a
  required `subscription_adoption_egress_denied_closed(&self, lease: &AiRunLease)
  -> Result<bool, AiError>` method with no default implementation. Adapters that
  resume no durable waits must return `Ok(false)`. Any custom wrapper that
  delegates to `AiSubscriptionCheckpointAdopter` or
  `AiSupervisedSubscriptionCheckpointControl` **must** forward
  `subscription_adoption_egress_denied_closed` to the inner adapter; failing to
  forward it causes the coordinator to attempt a `RecoveryRequired` write after
  the inner adapter already committed `Failed`, surfacing `AiError::Conflict`
  and passing `LeaseLost` to provider cleanup.
- `AiCapabilityBrokerSession::with_changed_where_ceiling` clamps `Secret` to
  `Restricted`, and the runtime clamps the session ceiling to
  `AiDeploymentEgressBoundary::maximum_classification` during broker describe,
  `describe_type`, and wait registration.
- Registering a brokered wait validates Changed predicate fields against the
  exact ceiling-projected predicate set before JSON Schema validation, so
  hidden and unknown predicate fields follow the same validation path and
  return the same `AiError::InvalidInput` schema-mismatch error before any
  subscription source opens.
- When destination egress policy denies a durable wait outcome (timeout,
  matched event, or event limit) at queueing or at adoption after recording the
  egress audit decision, the waiter, adoption (when present), tool call, run
  step, and run close atomically in state `Failed` with terminal code
  `subscription_egress_denied`, and both read-only and supervised coordinators
  return `Failed` rather than `RecoveryRequired` when using the bundled
  subscription checkpoint adapters (or a wrapper that forwards
  `subscription_adoption_egress_denied_closed`). Audit-sink or pre-decision
  errors are never mapped to `subscription_egress_denied`.

See also the
[tool-profiles migration](../graphql-orm-ai-tool-profiles/MIGRATION.md#uniform-changed-predicate-ceiling-refusal-1043).

### Align storage types used by attachment APIs

**Action needed** in AI 0.186.0 (updated to storage 0.30 in AI 0.198.0). If
your host supplies a `BlobStore` to `OrmAiAttachmentService` or uses
`StorageByteStream` in the attachment APIs, upgrade the host's direct
`graphql-orm-storage` dependency to 0.30 from the same release or workspace
revision as AI. Hosts that construct S3 configs should follow the
[storage migration](../graphql-orm-storage/MIGRATION.md#0300-zeroizing-s3-secret-access-keys).
No attachment data or schema migration is needed.

### Validate AI tools against finished SDL (#912)

**Action needed** in AI 0.184.0. Supply the owning SDL before a manifest entry
or standalone GraphQL descriptor enters the catalog, recompile persisted
capability indexes for index format version 4, and keep GraphQL tool documents
within the 128-level syntactic delimiter nesting limit. No AI schema-module or
database migration is needed.

Before

```rust
let manifest = AiGraphqlToolManifest::from_extension_payload(payload)?;
manifest.register_into(&mut tools, operation_catalog, operation_policy)?;
```

After

```rust
let manifest = AiGraphqlToolManifest::from_extension_payload(payload, finished_sdl)?;
manifest.register_into(finished_sdl, &mut tools, operation_catalog, operation_policy)?;
```

Source the exact finished SDL from the mounted owning schema, or verify its
fingerprint against an independently provisioned active owner and target pin.
Never load the SDL and manifest together from the same unverified bundle.
Matching hashes establish consistency with the supplied bytes. The deployment
establishes that those bytes describe the active schema.

`register_into_with_finished_schema` accepts the same arguments as before.
Federated hosts continue to pass active subgraph SDL to
`AiGraphqlToolManifestSet::aggregate` before registering the set.

Standalone GraphQL tools can still select interface fields and use fragments
on interfaces or unions when another operation declares transient inputs.
Registration checks the fields and fragments the tool uses. A variable that
can carry a marked input-object member is refused, including through lists and
non-null wrappers. Typed capabilities also refuse marked relationship
arguments and reachable input-object members. GraphQL tool document checks
enforce an iterative pre-parse delimiter nesting limit of
`AI_GRAPHQL_TOOL_DOCUMENT_MAXIMUM_NESTING_DEPTH` (128, counting `[`, `{`, and
`(` outside strings, block strings, and comments) before parsing, and walk
selections, named fragments, and inline input values iteratively after parsing.
The limit is sized for a thread stack of at least 1 MiB in debug builds.

Install the independently verified fingerprint in
`GraphqlExecutionTargetRegistry`. Runtime construction refuses static
GraphQL descriptors and typed query, mutation, or subscription capabilities
whose target is missing or pinned to a different SDL. Rebuild typed catalogs
and recompile persisted broker indexes against the SDL actually served by each
target: `AI_CAPABILITY_INDEX_VERSION` is now `4`, index compilation refuses a
query, mutation, or subscription catalogue whose capabilities name a different
logical target than the index, and pre-version-4 persisted indexes are refused
on load and set admission with a recompile error. Provider dispatch checks
offered definitions against the runtime catalog and active pin. The runtime
also checks each current broker index against its target pin before returning
metadata or admitting execution. Entries and grouped operations whose
capability IDs are present in the bound tool catalog must belong to the index's
logical target. This guard does not check entries absent from that catalog, and
they cannot execute. `AiRuntime::bind_capability_broker` always binds the
runtime's full catalog. Direct broker hosts can enable the same consistency
checks with `AiCapabilityDiscoveryBroker::with_active_targets`,
`AiCapabilityDiscoveryBroker::with_active_tool_catalog`, and
`GraphqlExecutionTargetRegistry::matches_schema`, and should bind their
complete catalog with `with_active_tool_catalog`. Use schema-aware
registration for any descriptor carrying a GraphQL document or contract.

For direct descriptor registration, bind the operation contract's schema
fingerprint with `finished_schema_fingerprint(finished_sdl)` and pass the
owning SDL to the catalog. Both methods refuse documents that map arguments
marked `@transientInput`.

```rust
// Before
tools.register_with_disclosure(descriptor, disclosure)?;
tools.register_generated_with_disclosure(descriptor, disclosure, operations, policy)?;

// After
tools.register_with_disclosure(finished_sdl, descriptor, disclosure)?;
tools.register_generated_with_disclosure(finished_sdl, descriptor, disclosure, operations, policy)?;
```

In custom implementations of `AiGraphqlToolManifestCatalog`, update the
three callbacks to accept the validation token instead of separate descriptor
and disclosure arguments.

```rust
// Before, callback calls used a descriptor and disclosure.
catalog.register_custom_manifest_entry(descriptor, disclosure)?;
catalog.register_generated_manifest_entry(descriptor, disclosure, operations, policy)?;
catalog.register_aggregated_manifest_entry(descriptor, disclosure)?;

// After, callbacks receive the entry supplied by the manifest or manifest set.
catalog.register_custom_manifest_entry(validated)?;
catalog.register_generated_manifest_entry(validated, operations, policy)?;
catalog.register_aggregated_manifest_entry(validated)?;
```

See the [catalog callback migration](../graphql-orm-ai-tool-profiles/MIGRATION.md#validate-ai-tools-against-finished-sdl-912).

### Refresh subscriptions with Changed filters (#1004)

**Action needed.** See the [workspace migration](../../MIGRATION.md#refresh-changed-subscription-schema-pins-1004)
for fingerprint pins and existing durable waits. To offer predicates, compile
the subscription catalogue with `compile_with_options` and
`orm_subscription_capability_options`, using the exact target database and
its generated entity metadata. Registered entity, row, or field callbacks
and declared entity read policies prevent predicate projection. Recompile
after changes to target authorization.

For inclusion filters, supply `changed_where_target_maximum_items` from
the target's effective database configuration. The fixed broker defaults
to a Public predicate ceiling. Use `with_changed_where_ceiling` on the
broker session for the turn to allow higher classifications within the destination's
current egress policy. Wait results, including timeout and event limits,
carry at least the highest classification of the selected and predicate
fields. Drain queued pre-upgrade outcomes whose classifications are below
their current plan's disclosure floor. No database schema or data
migration is needed.

### Share AI capability entry metadata (#551)

**Action needed** for hosts that construct or mutate
`AiCapabilityIndexEntry`. The `scalar_fields` and `relationships` fields
are shared slices (`Arc<[T]>`), and `aggregate_features` is an
`Arc<AiCapabilityAggregateFeatures>`. The entity entry and the exact root
entries returned by lookup and passed to policy share these summaries.

When constructing an entry, convert each existing vector and the aggregate
value with `.into()`. Iterators can also collect directly into `Arc<[T]>`.

Previously, entries owned and directly mutated their summaries.

```rust,ignore
let mut entry = AiCapabilityIndexEntry {
    scalar_fields,
    relationships,
    aggregate_features,
    ..template
};
entry.scalar_fields.push(field);
entry.relationships.retain(|relation| relation.to_many);
entry.aggregate_features.count = true;
```

Convert the fields at construction and use copy-on-write for edits.

```rust,ignore
use std::sync::Arc;

let mut entry = AiCapabilityIndexEntry {
    scalar_fields: scalar_fields.into(),
    relationships: relationships.into(),
    aggregate_features: aggregate_features.into(),
    ..template
};
let mut fields = entry.scalar_fields.to_vec();
fields.push(field);
entry.scalar_fields = fields.into();
entry.relationships = entry.relationships.iter()
    .filter(|relation| relation.to_many)
    .cloned()
    .collect();
Arc::make_mut(&mut entry.aggregate_features).count = true;
```

Borrow summary slices with `.as_ref()` and use `.iter()` in loops. Use
`Arc::make_mut(&mut entry.scalar_fields)` or the corresponding relationship
slice to edit elements without changing the slice length. Prepare changes
before publishing a new index with current fingerprints.

Serialized entries and fingerprints retain their existing representation.
No data migration or provider session rebind is needed for this change.

### Pin a reviewed AI query resolver export (#934)

**No action** for broker hosts. Discovery, browse, describe and type
expansion fit the lower of the session and application-tool output limits.
This includes client-deferred discovery and pre-dispatch failures. If a
failure envelope exceeds the cap, the durable call records the rejection
and withholds the result from the provider. Request fewer results or a
smaller page after a size correction. When the entity's operation signatures
exceed the cap, browse its operations and pass the selected operation's
`capabilityId` and `candidateReference` to describe. No data migration is
needed.

**Action needed** for hosts enabling the pinned target. Compile and register
the reviewed query catalogue and publish the matching index. Changing the
reviewed export makes held selections stale. Keep the current provider
session and discover and describe again. No data migration is needed.
[Configuration](docs/capability-discovery-and-execution.md#pin-a-reviewed-query-resolver-catalogue)


### Internal discovery batching (#551)

**No action.** Discovery uses presized buffers for the same ordered policy
batches. Each request still evaluates current policy before applying the result
limit. No data migration is needed.

### Ungrouped count examples in capability descriptions (#551)

**No action.** An ordinary describe result can include `ungroupedCount`
on its single admitted generated aggregate. Copy its execute arguments,
selections and row bound and add the description's `loadedReference`
and the operation's `operation` name. Existing signature and type-page
planning remains available. No data migration or provider session rebind
is needed.

### Scoped discovery descriptions (#551)

**No action.** To enable the additive discovery result, set
`AiCapabilityBrokerSession::with_scoped_discovery_descriptions` on a fixed
broker session. Hosts dispatching discovery directly supply their registered
catalog to `dispatch_discover_with_catalog`. Instruct callers to scope simple
ID queries to the known namespace and entity and to use ordinary describe
when discovery omits the relevant operation. No data migration or provider
session rebind is needed for this opt-in.

### Grouped-root discovery allocation reduction (#551)

**No action.** Discovery streams grouped roots into the existing policy
batches. Hosts receive the same ordered batches and continue to decide
admission before the result limit applies. No data migration is needed.

### Capability discovery ranking reuse (#551)

**No action.** Discovery reuses the initial rank of admitted entries when
every retained entity keeps all its roots. Hosts continue to decide admission
on every request. No data migration is needed.

### Ungrouped counts through the capability broker (#551)

**No action.** For an ungrouped count, send the `COUNT` metrics as dotted
argument paths and omit grouping and selections. Supply the operation's
required `maximumItems`. Hosts driving the broker can pass the authorized
plan to `AiToolCatalog::compile_query_capability`, which supplies the empty
grouping list before closed-plan validation. No data migration is needed.

### Capability acceptance benchmark (#551)

**No action.** This benchmark-only addition requires no data migration.

### Generated subscriptions through the capability broker (#551)

**Action needed** for fixed-broker hosts, and for hosts whose rules list
subscription fingerprints. This completes the #551 broker scope.

This batch also adds [typed Changed filters for eligible brokered waits](#refresh-subscriptions-with-changed-filters-1004).
Direct GraphQL clients can continue using the opt-in scalar Changed `where` filter.

1. **Rebind (same release as broker version 3).** The discover definition's
   `kind` enum adds `generated_subscription`, and the discover and execute
   definitions change (execute gains an optional `observation` argument), so
   those fingerprints change again in this release. Admit the current five
   broker fingerprints wherever you list them by value.
2. **Rule allowlists admit subscriptions by capability fingerprint.** The
   wait service used to check `allowed_tool_fingerprints` against the
   per-plan compiled descriptor fingerprint, so no allowlist could admit a
   direct subscription. It now uses the subscription's capability
   fingerprint (the fingerprint of its offered definition). Rules without an
   allowlist are unaffected. If you list subscriptions, list their
   capability fingerprints.
3. **Stale subscriptions close as `capability_stale`.** A durable wait whose
   subscription capability was removed, or replaced with a different
   fingerprint, now closes as `capability_stale` (run `Failed`) at its next
   claim or delivery, instead of `subscription_authority_revoked`, and its
   resumption is refused with `AI_CAPABILITY_STALE`. When that refusal
   happens at resumption (adoption or consumption), both coordinators now
   record `capability_stale` as the run's `RecoveryRequired` code (and error
   code) instead of `checkpoint_adoption_failed`,
   `classified_mutation_checkpoint_adoption_failed`,
   `checkpoint_consumption_failed` or
   `subscription_checkpoint_consumption_failed`. Every other adoption
   failure keeps its old code. Update alerting or reporting that matches the
   old codes for these cases.
4. **Opt in (optional).** Call
   `AiCapabilityBrokerSession::with_brokered_subscriptions` only on sessions
   whose host loop routes a brokered subscription to the wait service. Build
   the broker's index in process from the subscription catalogue compiled
   against the finished SDL; that compiler refuses `@transientInput` roots
   and a deserialized index offers no subscription. Then, for a provider
   turn whose one call is `graphql.capabilities.execute` and
   `delivery.session().holds_loaded_subscription(call.arguments())`:

   ```rust,ignore
   let context = AiSubscriptionWaitRegistrationContext::new(/* as for a direct wait */)?
       .with_capability_delivery(delivery.clone());
   waits.register_wait(&lease, &provider_result, context).await?;
   ```

   Construct the wait service with
   `OrmAiSubscriptionWaitService::with_capability_broker`, passing the
   host's `AiCapabilityDiscoveryBroker` (the one whose current index and
   host capability policy decide brokered capabilities). Every service
   instance that claims or resumes waits needs it. A broker-routed wait is
   re-admitted by that broker for its registering run at registration and
   again at every claim, delivery and resumption. Configure the broker with
   `AiCapabilityDiscoveryBroker::with_revocation_version` and implement
   `AiCapabilityRevocationVersion`. Publish a strictly larger version with
   each policy revocation and index replacement. For a multi-write update,
   report `None` until the new state and version are both visible. A broker
   lacking the version source cannot register brokered waits.

   Both coordinators call `admit_subscription_results` as their last
   asynchronous preparation step before invoking the provider executor.
   Admission reads the version, re-admits every adopted brokered wait,
   awaits fallback admission, re-checks the admitted index fingerprints,
   and compares the version again. It repeats the whole pass on drift or an
   unstable version, with at most three attempts, then fails closed. There
   is no await between the final successful comparison and return. This
   orders delivery against changes published before that comparison. The
   executor and transport run after it.

   Host implementations of both checkpoint-adapter traits must now
   implement `admit_subscription_results` explicitly. An adapter with no
   waits returns an empty result. An adapter wrapping the durable-wait
   service forwards admission. Hosts driving turns themselves must run
   final admission after other asynchronous preparation, apply it with
   `AiProviderCallPlan::withhold_subscription_results`, and update their
   loop guard with `rebind_withheld_history` if the chain changed. Refuse
   dispatch on either error, and call the executor without awaiting other
   work. Refused current results fail the turn with `capability_stale` or
   `subscription_authority_revoked`. Refused stateless history is replaced
   with a fixed marker. Replay egress manifests account for the marker and
   checkpoint adoption preserves it on restart. Egress policies that
   allowlist source kinds can admit the public, runtime-authored
   `withheld_subscription_result` source for a marker.

   A removed or replaced index entry, or one without the in-process proof,
   closes the wait
   as `capability_stale`, and a host policy denial closes it as
   `subscription_authority_revoked`, including a refusal found while a
   timeout is delivered (resumption refuses with
   `AI_CAPABILITY_STALE` or `Forbidden`). Without the broker, broker-routed
   registration is refused and an existing broker-routed wait closes at its
   next claim. Revoking broker access for a principal, run or provider
   therefore stops waits that are already parked.

   Do not dispatch that call through the coordinator or
   `execute_capability_broker_call`: their read path refuses it with the
   fixed correction `AI_CAPABILITY_SUBSCRIPTION_UNROUTED`, and nothing waits.
   Registration resolves the call through the exact offered broker
   definition, loaded binding, current index and host capability policy,
   then classifies and authorizes the resolved subscription exactly as a
   direct one, by its own fingerprint. The rules must also admit the broker
   execute definition. A broker call without the delivery, or on a session
   that did not opt in, is refused.
5. **Reading tool-call and waiter rows.** A broker-routed wait's tool-call
   row has the dual identity of AI schema module 0.89.0, exactly as a
   brokered mutation: `tool_id` and `tool_fingerprint` are the subscription,
   `provider_tool_id` and `provider_tool_fingerprint` the broker execute
   definition, and the protected arguments are the
   `graphql-orm-ai/brokered-call/v1` envelope. The waiter's protected request
   uses `formatVersion` 2 with the resolved call. The adopted result answers
   the provider's original broker call ID and tool ID.
6. **Rollback.** Earlier builds cannot read a `formatVersion` 2 wait request
   and fail closed on it. Drain or cancel brokered waits before rolling back.
7. **Model-facing: unreachable loaded references are `selection_stale`.**
   Broker session clones share loaded state. Execute of a loaded reference
   the session does not reach now returns `selection_stale`, exactly as for
   an unknown reference, instead of `Forbidden`, with or without a
   continuation. That covers:
   - a subscription or mutation family it does not broker;
   - a static tool not in its list;
   - a generated mutation its bound rules do not admit at the reviewed
     approval it was loaded with: no bound rules, rules that admit other
     fingerprints, or rules revoked since describe;
   - an entry removed from the current index, a mutation whose reviewed
     approval changed, or an index that lost its in-process proof.

   Both held and unknown references consult the same current index source,
   and an unavailable index answers `selection_stale`. The session and
   current index determine reachability before principal resolution and
   operation selection. Continuation plan fields and observation are
   validated after reachability.
   `describe_type` applies the same check and answers the same way. A
   continuation of a capability that is never continued (a mutation,
   subscription or static tool) is first checked against the current index
   and policy like an ordinary execute, so it too is `selection_stale` when
   the session no longer reaches it; only a reachable one is refused as not
   continuable. Host capability policy
   denial and identity substitution are still `Forbidden`. Tests that
   expected `Forbidden` for the cases above must expect
   `AI_CAPABILITY_SELECTION_STALE`.

Existing stateless checkpoints retain each turn's original attempt and lease
through their committed budget, tool call and step records. A replacement
worker can adopt a later checkpoint containing turns from earlier attempts,
including a withheld subscription result. No schema module change, GraphQL
SDL change or data migration is needed. A portable-restored wait is still
`RecoveryRequired`.

### Codex app-server turn dispatch (#828)

**Action needed** for hosts implementing `AiCodexAppServerRunProcess`.
Switch all six `start_*_turn` methods to take an owned
`AiCodexAppServerTurnDispatch`. If your implementation overrides
`start_dispatch_turn` from AI 0.159.0, move that routing into the corresponding
fresh, newly bound, and retained methods for tool-free and dynamic-tool
turns. Replace `dispatch.input()` with `dispatch.turn_input()` and move from
`write_dispatch_turn` to `write_turn`. The 0.159.0 type
`AiCodexAppServerDispatchTurn<'_>` is removed; use the owned
`AiCodexAppServerTurnDispatch` instead.

The fresh-turn path below uses host-provided thread setup and response-stream
methods.

**Before**

```rust,ignore
async fn start_fresh_turn(
    &self,
    input: AiCodexAppServerTurnInput,
) -> Result<ProviderEventStream, ProviderError> {
    let mut actor = self.actor.lock().await;
    let thread_id = self.start_thread(&mut actor, &input).await?;
    input.authorize_tool_source_delivery().await?;
    let frame = actor.start_turn(&thread_id, &input)?;
    self.write_frame(&frame).await?;
    self.turn_events(&mut actor).await
}
```

**After**

```rust,ignore
async fn start_fresh_turn(
    &self,
    dispatch: AiCodexAppServerTurnDispatch,
) -> Result<ProviderEventStream, ProviderError> {
    let mut actor = self.actor.lock().await;
    let thread_id = self.start_thread(&mut actor, dispatch.turn_input()).await?;
    actor.write_turn(&thread_id, dispatch, &self.writer).await?;
    self.turn_events(&mut actor).await
}
```

Wrap the exact process's outbound transport once with
`AiCodexAppServerWriter::new`. Use that writer for all frames, including
thread setup and interruption. Await `write_turn` inside the process method.
The actor revalidates protected tool sources at this boundary. It checks
the dispatch scope for both resolved and marker writes and registers the
turn after a successful write and flush. Attempted writes consume their
request ID. If a transport write fails or is cancelled after polling starts,
retire the poisoned writer. A kill requested during the write cannot retract
a frame already on the wire. The transport
must discard bytes left buffered by a cancelled or failed write. A clone
of `dispatch.turn_input()` carries markers and can still be used with
`start_turn` for host-owned readiness probes.

Read retained thread and turn snapshots as lifecycle metadata. Thread
snapshots expose the thread ID and projected turns. Turn snapshots expose
IDs, status, timing, and item identities. Thread previews, display names,
historical message content, and raw turn errors are discarded. Use the
live assistant message lifecycle and delta events for assistant text.

Tool-free turns accept entity-reference blocks. Resolved delivery requires
`AiCodexAppServerRegistration::with_resolved_entity_reference_delivery`.
Review the thread's retention before enabling it. A later revocation
prevents resending data and leaves earlier data in the provider-retained
thread until deletion. See [entity reference delivery](docs/entity-references.md#adapters-for-a-local-process)
for the deadline and frame-size fallback. No GraphQL SDL, schema-module,
or data migration is needed.

### Capability broker version 3 (#551)

**Action needed** for fixed-broker hosts.
`AI_CAPABILITY_BROKER_VERSION` is 3.

1. **Rebind once.** The fixed broker now has five definitions:
   `graphql.capabilities.browse` is added. Every broker definition
   fingerprint changes, and so does every `FixedBroker` session binding.
   A retained session bound under version 2 matches no current binding:
   the provider-session fence refuses to resume it and the session goes
   through cleanup-and-rebind once. Admit the five new broker definition
   fingerprints wherever you list them by value, for example in
   hierarchical rules. A Grok tool set that still carries the version 2
   definitions is refused. Eager, client-deferred and provider-deferred
   bindings are unchanged, and so are the generated capability, catalogue,
   index and existing plan fingerprints. The #683 operation fingerprint
   algorithm is unchanged. Approvals are unaffected.
2. **Code.** Add an `AiCapabilityBrokerOperation::Browse` arm to
   exhaustive matches. Construct `AiCapabilityBrokerAmplification` with
   `browse_calls` or `..Default::default()`. `total_calls` counts browse
   calls.
3. **Results and prompts.** Fixed-broker discover and describe results
   report `version: 3` under the new disclosure contracts
   `capability-broker-discover/v3` and `capability-broker-describe/v3`;
   client-deferred discovery keeps `version: 2` and its version 2 contract.
   Browse candidates carry an opaque `candidateReference` instead of
   `candidateFingerprint`, and browse results carry no index fingerprint.
   In this same release discover candidates do too, and describe takes
   only `candidateReference`; see
   [Run-bound discover candidate references](#run-bound-discover-candidate-references).
   A broker execute result of a generated keyset
   root now carries `continuation` beside `data` and `errorCodes`: a
   `{"handle", "expiresInSeconds"}` object while more rows exist, else
   `null`. Its disclosure-schema fingerprint is derived from the query's own
   fingerprint and the continuation contract. Describe marks such
   operations `"continuation": true`. Execute no longer requires
   `selections` in its schema: a continued page sends only
   `loadedReference`, optionally `operation`, and `continuation`. Update
   model guidance or tests that parse these results. A host that drives the
   broker itself must call `AiRuntime::execute_query_capability_page` and
   `AiCapabilityDiscoveryBroker::record_continuation` to offer continuation;
   `execute_query_capability` is unchanged.
4. **Policy.** Browse sends each listed entry and its grouped roots to
   `authorize_discovery`, like discover. At `level: namespaces` that batch
   is the whole index set. A host with an expensive policy should override
   `authorize_discovery`. Browse decides policy in batches of at most 256
   decisions (or a lower `with_maximum_discovery_authorizations`) and stops
   once the page is decided; it never returns an error for broad listings,
   and `namespaces` entries carry no count.
5. **Continuation budget and logging.** All handles of one chain share a
   budget of 256 executions, reuse included. A host that drives the broker
   itself passes `continuation_admission` as the final admission of
   `execute_query_capability_page` and answers `continuation_refused`
   executions as stale. `ToolGraphqlRequest`'s `Debug` output now lists
   variable names only, `ToolGraphqlResponse` redacts `data`, and the
   `Debug` output of the
   broker session, executions, page info and compiled pages redacts
   cursors. A host executor receives a continued page's cursor in the
   request variables: do not log or forward them.

No GraphQL SDL, AI schema-module or data migration is needed.

### SQL Server covering approval lookup index

**Action needed** if your SQL Server store has the pre-0.83
`idx_graphql_orm_ai_approvals_tool_call_id` index with `INCLUDE` columns.
The plan's source schema hash now reflects those columns. Automatic admission
declines destructive replacement of the customized index. Follow the reviewed
SQL Server upgrade path below, including duplicate-key preflight and explicit
authorization of the destructive steps before applying the plan in an external
transaction. No data backfill is required.
[Pre-0.83 approval index upgrade](#01560-to-01570)

### Generated mutations through the capability broker (#551)

**Action needed** for every host of the ORM services, and for fixed-broker
hosts.

1. **Apply AI schema module 0.89.0 (superseding unreleased 0.86.0 and
   0.87.0).** Upgrading from released module `0.85.0` or `0.88.0` adds two
   nullable columns to `graphql_orm_ai_tool_calls`: `provider_tool_id` and
   `provider_tool_fingerprint`, alongside the `#1043` persisted `"failed"`
   adoption state. The column change is two additive steps with no backfill;
   from `0.85.0` the same plan also adds the session-triage tables. Existing rows keep both columns null and stay direct calls. SQL
   Server deployments with the external schema policy apply the reviewed DDL as
   for any column addition.
2. **Reading tool-call rows.** For a call routed through the fixed broker,
   `tool_id` and `tool_fingerprint` are the resolved generated mutation, and
   `provider_tool_id` and `provider_tool_fingerprint` are the broker execute
   definition the provider called. Host queries that need the provider-facing
   tool must read `provider_tool_id` first and fall back to `tool_id`.
   A broker-routed row's protected arguments are a
   `graphql-orm-ai/brokered-call/v1` evidence envelope around the resolved
   plan; `argument_hash` is the plan's hash. Tools that decrypt protected
   arguments must expect the envelope for those rows.
3. **Rebind (same release as broker version 3).** The discover definition's
   `kind` enum adds `generated_mutation`, and the discover, browse and
   execute descriptions change, so those definition fingerprints change
   again in this release. Hosts upgrading once from the last release rebind
   once. Admit the current five broker fingerprints wherever you list them
   by value.
4. **Opt in (optional).** Call
   `AiCapabilityBrokerSession::with_brokered_mutations` on the session of a
   classified native supervised turn. Its hierarchical rules decide which
   mutations are reachable. Build the broker's index in process from the
   mutation catalogue compiled against the finished SDL. The compiler
   refuses classified mutations that accept `@transientInput`, and a
   deserialized index cannot provide that check for brokered mutations.
   A mutation's own capability fingerprint must
   pass at its reviewed classification (one-shot supervised write for
   approval-required, approval-free autonomous write for automatic), so
   rules that list only the broker fingerprints admit none. The rules bind
   only to the turn's own delivery value, never to the delivery you passed
   in or its clones. Nothing changes for sessions that do not opt in, or for
   the read-only coordinator.
   - Construct `OrmAiConsequentialToolCallService` with
     `with_rule_resolver`, passing the coordinator's rule resolver. Without
     it, every broker-routed approval is refused at finalization and at
     `execute_approved`. Direct approvals are unaffected.
   - Current rules are re-proved after broker resolution and again inside
     the execution bridge, as the last step before the executor, both for
     automatic mutations and at approved execution. A revocation committed
     before that last check refuses the mutation as a durable
     `not_started_authorization_denied` result, and the executor never runs.
   - `AiApprovalBinding` gains `broker_origin:
     Option<AiApprovalBrokerOrigin>`. Set it to `None` in struct literals.
     It is omitted from the hash input when absent, so existing direct
     approvals stay valid. For a brokered approval it binds the broker
     origin and admitting rules, so erasing them from the call refuses the
     approval.
   - With the built-in database-managed content protection, protected values
     are readable JSON and do not defend against database writers in
     general. Use an encrypting or authenticating `AiContentProtector` if
     you need that.
   - Describe does not report operation assurance; it is enforced at
     execution only.
5. **Approved generated mutations.** `AiRuntime::execute_approved_prepared_mutation`
   now checks the approval's argument hash against the hash of the provider
   plan (`AiPreparedGraphqlMutation::argument_hash`) instead of the compiled
   variables. Approvals created by `OrmAiConsequentialToolCallService`
   already bind the plan hash, so they now execute instead of converging to
   `RecoveryRequired`. A host that builds its own `AiApprovalBinding` for a
   prepared mutation must set `argument_hash` to `prepared.argument_hash()`.
6. **Restore and recovery.** No extra action. A restored broker-routed row is
   re-resolved only from its stored resolved identity and protected
   evidence; the broker's process-local state is never needed. A row whose
   clear provider columns disagree with its protected evidence (cleared,
   altered, or naming a fingerprint other than the current fixed-broker
   execute definition) is refused at finalization, approved execution and
   checkpoint adoption. A broker-routed approval still waiting across an
   upgrade that changes the broker definitions is refused for the same
   reason; the session rebinds and the model requests it again.

No GraphQL SDL change. Subscriptions keep their wait contract and do not
enter the broker in this release.

### Run-bound discover candidate references

**Action needed** for fixed-broker hosts, and for tests or model guidance that
read fixed-broker discover or describe results.

The fixed broker's discover results no longer carry `indexFingerprint` or a
`candidateFingerprint`, and describe results no longer echo
`candidateFingerprint`. Those fingerprints hash the whole index set or
entity entry, including operations host policy hides from the principal, so
a model, or anyone who can read the transcript, could tell that hidden
operations exist and when they change. The canonical fingerprints stay
server-side and still fence describe, `describe_type` and execute exactly as
before.

1. **Wire.** Every discover candidate carries an opaque `candidateReference`,
   as browse candidates already did. Describe takes `capabilityId` and
   `candidateReference`, both required; `candidateFingerprint` is gone from
   its definition. A replayed describe call that still sends
   `candidateFingerprint` is answered `selection_stale`, whatever its value
   (`null` included) and whether or not it also sends `candidateReference`,
   so the model discovers again. Discover results report disclosure
   contract `capability-broker-discover/v4` and describe results
   `capability-broker-describe/v4`; the `capability_stale` correction names
   `candidateReference` and is `capability-stale-correction/v3`. Update tests
   or parsers that read `indexFingerprint` or `candidateFingerprint` from
   these results. No model-facing staleness signal replaces
   `indexFingerprint`.
2. **Run-bound references.** A reference resolves only for the principal
   reference, AI session, run, attempt and provider session it was issued
   to, and only against the exact search snapshot it was issued with. Every
   discover issues fresh references. A reference lives as long as its issuing
   search: once the session evicts that search
   (`AiCapabilityDeliveryLimits::maximum_retained_searches`) and no
   discovery cache holds it, the reference is `selection_stale`.
3. **Discovery cache.** `with_discovery_cache` no longer lets a later run
   describe a candidate an earlier run discovered: its entries answer only
   the run whose references they hold (for example a fresh
   `AiCapabilityBrokerSession` of the same run, or a search the session
   itself has already evicted). A later run, or another attempt, discovers
   again. Hosts that enabled the cache to save a discover call per run
   should expect one discover call before the first describe of each run.
4. **Rebind.** The describe definition changes, so its fingerprint changes
   in this same release as broker version 3. `AI_CAPABILITY_BROKER_VERSION`
   stays 3. Admit the current five broker fingerprints wherever you list
   them by value.
5. **Staleness follows what the principal is shown.** Every describe,
   `describe_type`, execute and continued page loads the capability again
   from the current index under current policy and compares what this
   principal is shown with what it was shown: the capability's model-facing
   metadata and contract fingerprint and, for an entity, every admitted root
   and theirs (AI tool profiles 0.34.0 adds `contract_fingerprint`, which
   leaves out catalogue-wide fingerprints and covers the resolved output
   route, continuation and other compiled per-root inputs). A denied entry,
   entity or chosen root is `authorization_denied`; any visible change,
   including a sibling root newly denied or admitted after describe, is
   `capability_stale`, whether or not hidden state also changed. Previously
   a revoked sibling did not affect execute of another root. When only state
   the principal cannot see changed (a root it is denied, another capability
   or target, the target policy, or a host-policy fingerprint that admits the
   same view), the call proceeds and `describe_type`, execute and continued
   pages refresh the session's binding under the same `loadedReference` and
   expiry. Execution always binds the exact current capability. Tests that
   expected `capability_stale` after a policy-fingerprint-only or
   target-policy-only change now see the call succeed. Continued pages
   require the root's contract fingerprint, not its exact capability
   fingerprint, to match the first page's. A change to operation assurance
   alone does not invalidate handles: assurance is enforced at execution.
6. **Discovery ceiling.** `with_maximum_discovery_authorizations` now
   applies to the authorized view (admitted matches with their admitted
   grouped roots) instead of every match, so a restricted principal is no
   longer refused because of matches it may not see. The index limits
   (`maximum_entries`) bound how many matches a query scans and sends to
   policy; the configured ceiling bounds only the admitted view. Policy is
   decided in rank order in calls of at most that bound (and at most
   `AI_CAPABILITY_BROWSE_POLICY_BATCH`, 256); an entity with more grouped
   roots is split across calls and admitted only once every part is
   decided. A host that overrides `authorize_discovery` can therefore
   receive several calls per discover or browse. The refusal and the
   response depend only on what the principal may see; timing is not
   constant.
7. **Known limitation: brokered mutation admission.** Rules admit a brokered
   mutation by its exact capability fingerprint, which covers the whole
   catalogue's schema and semantic fingerprints. A catalogue edit, even an
   unrelated or hidden one, changes it, so pinned rules stop admitting the
   mutation until they are refreshed with the new fingerprint.

Client-deferred discovery is unchanged: it keeps `version: 2`,
`indexFingerprint` and `candidateFingerprint` under its version 2 contract.
No GraphQL SDL, AI schema-module or data migration is needed.

## 0.182.0 to 0.183.0 breaking branch test backends

**No action.** The breaking branch's test and benchmark fixtures select their
ORM backends explicitly. Continue selecting one AI persistence backend. No
schema or data migration is needed.

## 0.388.0 to 0.397.0: internal `orm_checkpoints/persist` module decomposition

**No action.** Public Rust APIs, GraphQL SDL, `AiAgentCheckpointWriter`
entrypoints, fencing, checkpoint-hash/CAS, transaction boundaries,
reauthorization, egress validation, error mappings, feature-gate invariants,
runtime behavior, and persistence schemas are unchanged
(`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`). No schema, data, or API
migration is needed.

- **Internal decomposition (#506):**
  - `src/orm_checkpoints/persist.rs` is now a 7-line Rust 2018+ module root
    with 5 cohesive private submodules (`authority`, `commit`, `evidence`,
    `validation`, and `writer`) under `src/orm_checkpoints/persist/`. No glob
    re-exports or `mod.rs` are used, and no effective visibility widened.

## 0.388.0 to 0.396.0: internal `ui_intents` module decomposition

**No action.** Public Rust APIs, GraphQL SDL, UI-intent type IDs, descriptors,
bindings, JSON Schema 2020-12 validation, canonical SHA-256 fingerprinting,
payload and metadata bounds, delivery types/traits, serde attributes, error
mappings, feature-gate invariants, runtime behavior, and persistence schemas
are unchanged (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`). No schema, data,
or API migration is needed.

- **Internal decomposition (#506):**
  - `src/ui_intents.rs` is now a 12-line Rust 2018+ module root with explicit
    visibility-preserving re-exports and 4 cohesive submodules (`catalog`,
    `delivery`, `descriptor`, and `schema`) under `src/ui_intents/`. No glob
    re-exports or `mod.rs` are used, and no effective visibility widened.

## 0.388.0 to 0.395.0: internal `orm_runs/recovery/classification` module decomposition

**No action.** Public Rust APIs, GraphQL SDL, expired-lease recovery
classification, checkpoint validation, lease/fencing checks, error mappings,
feature-gate invariants, runtime behavior, and persistence schemas are
unchanged (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`). No schema, data, or
API migration is needed.

- **Internal decomposition (#506):**
  - `src/orm_runs/recovery/classification.rs` is now a 10-line Rust 2018+
    module root with explicit visibility-preserving re-exports and 5 cohesive
    submodules (`assistant_output`, `authorization`, `entry`, `tool_batch`, and
    `transition`) under `src/orm_runs/recovery/classification/`. No glob
    re-exports or `mod.rs` are used, and no effective visibility widened.

## 0.379.0 to 0.394.0: internal `orm_supervised_coordinator/mutations` module decomposition

**No action.** Public Rust APIs, GraphQL SDL, authorization, approval staging,
native approval finalization, rule fencing, automatic mutation checkpointing,
error mappings, feature-gate invariants, runtime behavior, and persistence
schemas are unchanged (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`). No schema,
data, or API migration is needed.

- **Internal decomposition (#506):**
  - `src/orm_supervised_coordinator/mutations.rs` is now a 6-line Rust 2018+
    module root with 4 cohesive production submodules (`approval`, `automatic`,
    `dispatch`, and `native_approval`) under
    `src/orm_supervised_coordinator/mutations/`. No glob re-exports or `mod.rs`
    are used, and no effective visibility widened.

## 0.379.0 to 0.393.0: internal `providers/anthropic/provider` module decomposition

**No action.** Public Rust APIs, GraphQL SDL, header/request construction,
`Debug` redaction, endpoint-policy enforcement, secret handling, error
mappings, feature-gate invariants, runtime behavior, and persistence schemas
are unchanged (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`). No schema, data,
or API migration is needed.

- **Internal decomposition (#506):**
  - `src/providers/anthropic/provider.rs` is now a 9-line Rust 2018+ module
    root with 4 cohesive private submodules (`types`, `builder`, `options`, and
    `dispatch`) under `src/providers/anthropic/provider/`. No glob re-exports
    or `mod.rs` are used, and no effective visibility is widened.

## 0.379.0 to 0.392.0: internal `harness_control_plane` root module decomposition

**No action.** Public Rust APIs, GraphQL SDL, validation, serialization,
error mappings, feature-gate invariants, runtime behavior, and persistence
schemas are unchanged (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`). No
schema, data, or API migration is needed.

- **Internal decomposition (#506):**
  - `src/harness_control_plane/mod.rs` is migrated to a thin Rust 2018+ module
    root (`src/harness_control_plane.rs`) with 6 cohesive private submodules
    (`access_policy`, `identity`, `limits`, `locking`, `urls`, and `validation`)
    under `src/harness_control_plane/`. No glob re-exports or `mod.rs` are
    used, existing sibling modules are unchanged, and no effective visibility
    is widened.

## 0.379.0 to 0.391.0: internal `orm_session_retention/prune/tool_payloads` module decomposition

**No action.** Public Rust APIs, GraphQL SDL, retention pruning,
redaction/sentinel replacement, batching and limits, CAS and transaction
boundaries, error mappings, ordering, feature-gate invariants, runtime
behavior, and persistence schemas are unchanged (`AI_SCHEMA_MODULE_VERSION`
remains `0.91.0`). No schema, data, or API migration is needed.

- **Internal decomposition (#506):**
  - `src/orm_session_retention/prune/tool_payloads.rs` is now an 8-line Rust
    2018+ module root with 4 cohesive production submodules (`apply`,
    `collect`, `graph`, and `purge`) under
    `src/orm_session_retention/prune/tool_payloads/`. No glob re-exports or
    `mod.rs` are used, and no effective visibility widened.

## 0.379.0 to 0.390.0: internal `orm_live_delta` module decomposition

**No action.** Public Rust APIs, GraphQL SDL, live-delta persistence bounds,
principal freshness and reauthorization checks, content protection and policy
drift checks, session-binding validation, batch and provider-activity payload
shapes, error mappings, ordering, feature-gate invariants, runtime behavior,
and persistence schemas are unchanged (`AI_SCHEMA_MODULE_VERSION` remains
`0.91.0`). No schema, data, or API migration is needed.

- **Internal decomposition (#506):**
  - `src/orm_live_delta.rs` is now a 10-line Rust 2018+ module root with 5
    cohesive production submodules (`activity`, `batch`, `limits`, `service`,
    and `validation`) under `src/orm_live_delta/`. No glob re-exports or
    `mod.rs` are used, and no effective visibility widened.

## 0.379.0 to 0.389.0: internal `orm_session_triage/hooks` module decomposition

**No action.** Public Rust APIs, GraphQL SDL, triage hook
registration/firing/authorization/snooze/wakeup behavior, error mappings,
ordering, transaction boundaries, feature-gate invariants, runtime behavior,
and persistence schemas are unchanged (`AI_SCHEMA_MODULE_VERSION` remains
`0.91.0`). No schema, data, or API migration is needed.

- **Internal decomposition (#506):**
  - `src/orm_session_triage/hooks.rs` is now an 11-line Rust 2018+ module root
    with 4 cohesive production submodules (`active_runs`, `run_terminal`,
    `session_lifecycle`, and `user_attention`) under
    `src/orm_session_triage/hooks/`. No glob re-exports or `mod.rs` are used,
    and no effective visibility widened.

## 0.379.0 to 0.388.0: internal `rules/constraints` module decomposition

**No action.** Public Rust APIs, GraphQL SDL, rule constraint types, bounds,
validation, narrowing, serde and GraphQL attributes, error mappings, ordering,
feature-gate invariants, runtime behavior, and persistence schemas are
unchanged (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`). No schema, data, or
API migration is needed.

- **Internal decomposition (#506):**
  - `src/rules/constraints.rs` is now an 11-line Rust 2018+ module root with
    explicit visibility-preserving re-exports and 4 cohesive submodules
    (`budget`, `enums`, `limits`, and `set`) under `src/rules/constraints/`.
    No glob re-exports or `mod.rs` are used, and no effective visibility
    widened.

## 0.379.0 to 0.387.0: internal `orm_sessions/service` module decomposition

**No action.** Public Rust APIs, GraphQL SDL, `OrmAiSessionService` struct
fields and builders, session lifecycle/creation/rename/archive/event/message
delegations, authorization/scoping, content protection, inbox watermark reads,
error mappings, ordering, transaction boundaries, feature-gate invariants,
runtime behavior, and persistence schemas are unchanged
(`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`). No schema, data, or API
migration is needed.

- **Internal decomposition (#506):**
  - `src/orm_sessions/service.rs` is now an 11-line Rust 2018+ module root
    with 6 cohesive production submodules (`access`, `builders`, `inbox`,
    `protection`, `session_service`, and `types`) under
    `src/orm_sessions/service/`. No glob re-exports or `mod.rs` are used, and
    no effective visibility widened.

## 0.379.0 to 0.386.0: internal `providers/mock` module decomposition

**No action.** Public Rust APIs, GraphQL SDL, `MockProvider` builder, turn,
stream, background, and session behaviors, redacting `WireCapture` `Debug`
formatting, error mappings, ordering, feature gates, runtime behavior, and
persistence schemas are unchanged (`AI_SCHEMA_MODULE_VERSION` remains
`0.91.0`). No schema, data, or API migration is needed.

- **Internal decomposition (#506):**
  - `src/providers/mock.rs` is now a 10-line Rust 2018+ module root with 4
    cohesive submodules (`types`, `wire_capture`, `builders`, and `provider`)
    under `src/providers/mock/`. No glob re-exports or `mod.rs` are used, and
    no effective visibility is widened.

## 0.370.0 to 0.385.0: internal orm_tools/application module decomposition

**No action.** `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`, so the
schema-module fingerprint, generated DDL/schema, and persisted data are
unchanged. No schema, data, or API migration is needed, and no worker drain is
needed beyond the `0.283.0` notes below.

- **Internal structure (#506):**
  `src/orm_tools/application.rs` is split into a 9-line Rust 2018+ module root
  with explicit visibility-preserving re-exports (no glob re-exports, no
  `mod.rs`) and 5 cohesive submodules under `src/orm_tools/application/`
  (`access`, `classification`, `native_blocked`, `protection`, and `service`).
- No effective visibility is widened, and there are no public Rust API, SemVer,
  GraphQL SDL, tool classification, approval/policy gating, access rehydration,
  content protection, error-mapping, feature-gate, persistence, or behavioral
  changes.

## 0.370.0 to 0.384.0: internal `orm_background/receipts` module decomposition

**No action.** Public Rust APIs, GraphQL SDL, webhook receipt matching,
terminal receipt commitment, duplicate receipt closure, recovery closure,
CAS/fencing, audit event emission, error mappings, transaction boundaries,
feature-gate invariants, runtime behavior, and persistence schemas are
unchanged (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`). No schema, data, or
API migration is needed.

- **Internal decomposition (#506):**
  - `src/orm_background/receipts.rs` is now a 13-line Rust 2018+ module root
    with 5 cohesive submodules (`matching`, `query`, `recovery`, `terminal`,
    and `validation`) under `src/orm_background/receipts/`. No glob re-exports
    or `mod.rs` are used, and no effective visibility widened.

## 0.370.0 to 0.383.0: internal `orm_coordinator/boundaries` module decomposition

**No action.** Public Rust APIs, GraphQL SDL, coordinator service boundary
traits and default ORM/executor adapters, authorization, fencing, boundary
enforcement, transaction/CAS checks, error mappings, feature-gate invariants,
runtime behavior, and persistence schemas are unchanged
(`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`). No schema, data, or API
migration is needed.

- **Internal decomposition (#506):**
  - `src/orm_coordinator/boundaries.rs` is now a 13-line Rust 2018+ module root
    with explicit visibility-preserving re-exports and 5 cohesive submodules
    (`output_writer`, `provider_turn`, `rule_resolver`, `run_control`, and
    `tool_executor`) under `src/orm_coordinator/boundaries/`. No glob
    re-exports or `mod.rs` are used, and no effective visibility widened.

## 0.370.0 to 0.382.0: internal `control_plane` module decomposition

**No action.** Public Rust APIs, GraphQL SDL, control-plane root derivation,
static tool document admission, exact operation matching, feature-gate
invariants, runtime behavior, and persistence schemas are unchanged
(`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`). No schema, data, or API
migration is needed.

- **Internal decomposition (#506):**
  - `src/control_plane.rs` is now a 20-line Rust 2018+ module root with 3
    cohesive production submodules (`roots`, `derivation`, and `admission`) and
    a `tests` submodule under `src/control_plane/`. Explicit
    visibility-preserving re-exports are used (no glob re-exports, no `mod.rs`),
    and no effective visibility is widened.

## 0.370.0 to 0.381.0: internal codex app-server provider module decomposition

**No action.** `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`, so the
schema-module fingerprint, generated DDL/schema, and persisted data are
unchanged and no schema, data, or API migration or worker drain is needed.

- **Internal structure (#506):** `src/providers/codex_app_server/provider.rs` is
  now an 8-line Rust 2018+ module root with explicit visibility-preserving
  re-exports delegating to 6 cohesive submodules under
  `src/providers/codex_app_server/provider/` (`adapter`, `ai_provider`,
  `capabilities`, `deletion`, `sessions`, and `stream`). No glob re-exports or
  `mod.rs` are used, and no effective visibility is widened.
- No public Rust API, SemVer, GraphQL SDL, feature-gate, provider lifecycle,
  streaming, session deletion, persistence, or behavioral changes.

## 0.370.0 to 0.380.0: internal `provider/background` module decomposition

**No action.** Public Rust APIs, GraphQL SDL, provider background binding,
submission, status, usage, observation, retrieval binding, retrieval context,
redacting `Debug` implementations, validation, serde attributes, feature-gate
invariants, runtime behavior, and persistence schemas are unchanged
(`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`). No schema, data, or API
migration is needed.

- **Internal decomposition (#506):**
  - `src/provider/background.rs` is now an 11-line Rust 2018+ module root with
    3 cohesive production submodules (`observation`, `retrieval`, and
    `submission`) under `src/provider/background/`. No glob re-exports or
    `mod.rs` are used, and no effective visibility widened.

## 0.370.0 to 0.379.0

**No action.** `0.371.0`–`0.378.0` are folded into this release.
`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`, so the schema-module fingerprint,
generated DDL/schema, and persisted data are unchanged. No schema, data, or
API migration is needed, and no worker drain is needed beyond the `0.283.0`
notes below.

- **Internal structure (#506):** nine internal monoliths are split into thin
  Rust 2018+ module roots with cohesive submodules: `orm_subscriptions.rs`,
  `orm_tools/broker/dispatch.rs`, `orm_provider_session/static_offering.rs`,
  `skills.rs`, `capability_delivery/contracts.rs`,
  `providers/anthropic/normalizer.rs`, `orm_sessions/reads.rs`,
  `orm_budget_provisioning.rs`, and `orm_approvals/decisions.rs`. No effective
  visibility is widened, and there are no public Rust API, GraphQL SDL,
  feature-gate, persistence, or behavioral changes.

## 0.361.0 to 0.370.0

**No action.** `0.362.0`–`0.369.0` are folded into this release.
`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`, so the schema-module fingerprint,
generated DDL/schema, and persisted data are unchanged. No schema, data, or
API migration is needed, and no worker drain is needed beyond the `0.283.0`
notes below.

- **Internal structure (#506):** nine internal monoliths are split into thin
  Rust 2018+ module roots with cohesive submodules: `session_triage.rs`,
  `orm_subscription_waits/adoption.rs`, `orm_skills/mutations.rs`,
  `orm_session_retention/native_checkpoints.rs`,
  `providers/openai/deletion.rs`, `orm_approvals/request.rs`,
  `providers/codex_app_server/process.rs`, `orm_session_retention/service.rs`,
  and `orm_configuration/budget_reclamation.rs`. No effective visibility is
  widened, and there are no public Rust API, GraphQL SDL, feature-gate,
  persistence, or behavioral changes.

## 0.352.0 to 0.361.0: internal module decompositions

**No action.** `0.353.0`–`0.360.0` are folded into this release.
`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`, so the schema-module fingerprint,
generated DDL/schema, and persisted data are unchanged and no worker drain or
data migration is needed beyond the `0.283.0` notes below.

- **Internal structure (#506):** nine internal monoliths are split into thin
  Rust 2018+ module roots with cohesive submodules: `orm_runs/dependents.rs`,
  `providers/openai/background.rs`, `orm_configuration/policies.rs`,
  `proposals.rs`, `orm_tool_result_preview.rs`, `orm_coordinator/execution.rs`,
  `subscription_waits.rs`, `orm_session_retention/validation.rs`, and
  `runtime/tools.rs`. No effective visibility is widened, and there are no
  public Rust API, GraphQL SDL, feature-gate, persistence, or behavioral
  changes.

## 0.343.0 to 0.352.0: internal module decompositions

**No action.** `0.344.0`–`0.351.0` are folded into this release.
`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`, so the schema-module fingerprint,
generated DDL/schema, and persisted data are unchanged and no worker drain or
data migration is needed beyond the `0.283.0` notes below.

- **Internal structure (#506):** nine internal monoliths are split into thin
  Rust 2018+ module roots with cohesive submodules: `run_state.rs`,
  `orm_configuration/provider_profiles.rs`, `orm_tools/types.rs`,
  `orm_restore/attachment_audit.rs`, `orm_attachments/artifact_cleanup.rs`,
  `orm_checkpoints/supervised_batch.rs`, `provider/dynamic_tools.rs`,
  `providers/codex_app_server/turn_input.rs`, and `custody_field_policy.rs`.
  No effective visibility is widened, and there are no public Rust API, GraphQL
  SDL, feature-gate, persistence, or behavioral changes.

## 0.334.0 to 0.343.0: internal module decompositions

**No action.** `0.335.0`–`0.342.0` are folded into this release.
`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`, so the schema-module fingerprint,
generated DDL/schema, and persisted data are unchanged and no worker drain or
data migration is needed beyond the `0.283.0` notes below.

- **Internal structure (#506):** nine internal monoliths are split into thin
  Rust 2018+ module roots with cohesive submodules:
  `orm_attachments/upload.rs`, `providers/openai/normalizer.rs`,
  `capability_delivery/broker_dispatch.rs`, `orm_attachments/cleanup.rs`,
  `providers/codex_app_server/schema_projection.rs`,
  `orm_background/retrieval.rs`, `capability_delivery/surface.rs`,
  `orm_sessions/messages.rs`, and `orm_session_triage/reads.rs`. No
  effective visibility is widened, and there are no public Rust API, GraphQL
  SDL, feature-gate, persistence, or behavioral changes.

## 0.325.0 to 0.334.0: internal module decompositions

**No action.** `0.326.0`–`0.333.0` are folded into this release.
`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`, so the schema-module fingerprint,
generated DDL/schema, and persisted data are unchanged and no worker drain or
data migration is needed beyond the `0.283.0` notes below.

- **Internal structure (#506):** nine internal monoliths are split into thin
  Rust 2018+ module roots with explicit re-exports and cohesive submodules:
  `orm_attachments/lifecycle.rs`, `provider_calls/dynamic_tools.rs`,
  `orm_session_retention/checkpoints.rs`, `budget.rs`,
  `providers/openai_webhooks.rs`, `orm_checkpoints/supervised_turn.rs`,
  `orm_checkpoints/native/source_validation.rs`,
  `orm_session_retention/finalize.rs`, and `orm_runs/tool_calls/start.rs`. No
  effective visibility is widened, and there are no public Rust API, GraphQL
  SDL, feature-gate, persistence, or behavioral changes.

## 0.316.0 to 0.325.0: Internal Module Decompositions

**No action.** `0.317.0`–`0.324.0` are folded into this release.
`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`, so the schema-module fingerprint,
generated DDL/schema, and persisted data are unchanged and no worker drain or
data migration is needed beyond the `0.283.0` notes below.

- **Internal structure (#506):** nine internal monoliths are split into thin
  Rust 2018+ module roots with explicit re-exports and cohesive submodules:
  `providers/codex_app_server/protocol_wire.rs`, `provider_calls/plan.rs`,
  `capability_delivery/broker.rs`, `orm_tools/consequential.rs`,
  `orm_run_disposition.rs`, `provider_calls/static_offering.rs`,
  `providers/openai/provider.rs`, `providers/xai.rs`, and
  `provider_calls/retained_turn.rs`. No effective visibility is widened, and
  there are no public Rust API, GraphQL SDL, feature-gate, persistence, or
  behavioral changes.

## 0.307.0 to 0.316.0: Internal Module Decompositions

**No action.** `0.308.0`–`0.315.0` are folded into this release.
`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`, so the schema-module fingerprint,
generated DDL/schema, and persisted data are unchanged and no worker drain or
data migration is needed beyond the `0.283.0` notes below.

- **Internal structure (#506):** nine internal monoliths are split into thin
  Rust 2018+ module roots with explicit re-exports and cohesive submodules:
  `orm_supervised_coordinator/execution.rs`, `orm_provider_output.rs`,
  `orm_session_retention/stored_responses.rs`, `provider/context.rs`,
  `principal_projection.rs`, `restore.rs`, `approvals.rs`,
  `orm_background/types.rs`, and `orm_inbox.rs`.
- No effective visibility is widened, and there are no public Rust API, SemVer,
  GraphQL SDL, feature-gate, persistence, or behavioral changes.

## 0.298.0 to 0.307.0: Internal Module Decompositions

**No action.** `0.299.0`–`0.306.0` are folded into this release.
`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`, so the schema-module fingerprint,
generated DDL/schema, and persisted data are unchanged and no worker drain or
data migration is needed beyond the `0.283.0` notes below.

- **Internal structure (#506):** nine internal monoliths are split into thin
  Rust 2018+ module roots with explicit re-exports and cohesive submodules:
  `orm_tools/media.rs`, `harness_control_plane/quota.rs`, `attachments.rs`,
  `harness_control_plane/account.rs`, `orm_session_activity.rs`,
  `orm_checkpoints/adopt.rs`, `orm_subscription_waits/processing.rs`,
  `orm_native_approvals.rs`, and `orm_runs/native_checkpoints.rs`.
- No effective visibility is widened, and there are no public Rust API, SemVer,
  GraphQL SDL, feature-gate, persistence, or behavioral changes.

## 0.289.0 to 0.298.0: Internal Module Decompositions

**No action.** `0.290.0`–`0.297.0` are folded into this release.
`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`, so the schema-module fingerprint,
generated DDL/schema, and persisted data are unchanged and no worker drain or
data migration is needed beyond the `0.283.0` notes below.

- **Internal structure (#506):** nine internal monoliths are split into thin
  Rust 2018+ module roots with explicit re-exports and cohesive submodules:
  `orm_runs/lifecycle.rs`, `provider_calls/result.rs`, `dependent_effects.rs`,
  `providers/codex_app_server/registration.rs`, `orm_background/terminal.rs`,
  `harness_control_plane/graphql.rs`, `orm_subscription_waits/outcomes.rs`,
  `provider/request.rs`, and `orm_approvals/wait_reconciliation.rs`.
- No effective visibility is widened, and there are no public Rust API, SemVer,
  GraphQL SDL, feature-gate (including `provider-codex-app-server`),
  persistence, or behavioral changes.

## 0.283.0 to 0.289.0: internal module decompositions

**No action.** `0.284.0`–`0.288.0` are folded into this release.
`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`, so the schema-module fingerprint,
generated DDL/schema, and persisted data are unchanged and no worker drain or
data migration is needed beyond the `0.283.0` notes below.

- **Internal structure (#506):** six internal monoliths are split into thin
  Rust 2018+ module roots with explicit re-exports and cohesive submodules:
  `orm_provider_session/cleanup.rs`, `orm_session_retention/expired_checkpoints.rs`,
  `orm_tools/execution.rs`, `orm_tools/broker.rs`, `providers/grok_acp.rs`, and
  `orm_background/graph.rs`.
- No effective visibility is widened, and there are no public Rust API, SemVer,
  GraphQL SDL, feature-gate (including `provider-grok-acp`), persistence, or
  behavioral changes.

## 0.276.0 to 0.283.0: opt-in mssql-rustls SQL Server TLS feature and internal module decompositions

**Action needed** (operational, no DDL or data migration): on SQLite,
PostgreSQL, and SQL Server, stop or drain active AI workers before upgrading
and do not run mixed versions (for example, `0.276.x` alongside `0.283.0`)
against one store. `0.277.0`–`0.282.0` are folded into this release. Because
`AI_SCHEMA_MODULE_VERSION` advances from `0.90.0` to `0.91.0`, the compiled
schema-module fingerprint changes on every backend: the first open records a
`module_upgrade` successor epoch, leases from the previous epoch stop
validating, and running mixed versions can flip successor epochs back and
forth.

- **New opt-in feature (`#1295`):** `graphql-orm-ai` now exposes
  `mssql-rustls`, matching `graphql-orm`'s `#1037` SQL Server TLS split.
  - Keep `features = ["mssql"]` (with `default-features = false`) to stay on
    `tiberius/native-tls`.
  - Switch to `features = ["mssql-rustls"]` (with `default-features = false`)
    to build the SQL Server backend with `tiberius/rustls` and `ring` without
    `async-native-tls`, `native-tls`, `openssl-sys`, `aws-lc-rs`, or
    `aws-lc-sys`.
  - Enabling both `mssql` and `mssql-rustls` together, enabling the internal
    `_mssql` feature without one of the two public SQL Server TLS features, or
    combining either SQL Server feature with `sqlite` or `postgres` fails
    closed at compile time.
- **Schema module version (`0.90.0` -> `0.91.0`, no DDL or data migration):**
  `AI_SCHEMA_MODULE_VERSION` advances from `0.90.0` to `0.91.0` because the
  persistence entity `#[cfg_attr]` backend gates in `src/persistence.rs` and
  `src/persistence/*.rs` were broadened from `mssql` to `_mssql` (satisfying
  the crate release-policy gate). The generated SQL Server, PostgreSQL, and
  SQLite DDL, tables, columns, indexes, backup policies, and restore hooks are
  completely unchanged, so no database or data migration is needed — only the
  operational worker drain/cutover above.
- **Internal decompositions (#506, no code or data changes):** six monoliths
  are split into Rust 2018+ module roots with explicit visibility-preserving
  re-exports (no glob re-exports, no `mod.rs`) and cohesive submodules, and no
  effective visibility widened: `orm_webhooks` (#1304), `orm_runs/approvals`
  (#1309), `orm_run_cancellation` (#1310), `orm_subscription_waits/claiming`
  (#1311), `orm_subscription_waits/registration` (#1313), and
  `orm_tools/consequential_execution` (#1312). Public Rust APIs, GraphQL SDL,
  webhook intake, approval, cancellation, claiming, registration, and
  consequential-execution behavior, feature gates, and persistence schemas are
  unchanged. See the [changelog](CHANGELOG.md#unreleased---02830) for
  per-module submodule lists.

## 0.256.0 to 0.276.0: internal module decompositions

**No action.** `0.257.0`–`0.275.0` are folded into this release. Public Rust
APIs, GraphQL SDL, persistence tables, feature gates, and runtime behavior are
unchanged; `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`. Twenty monoliths are
split into Rust 2018+ module roots with explicit re-exports (no glob
re-exports, no `mod.rs`) and cohesive submodules, and no effective visibility
widened: `orm_checkpoints/native` (#1281), `orm_session_retention/prune`
(#1279), `orm_runs/approval_handoff` (#1280),
`providers/codex_app_server/protocol_inbound` (#1284),
`providers/codex_app_server/run_pool` (#1283), `orm_provider_session/lifecycle`
(#1282), `orm_runs/events` (#1287), `orm_provider_session/parked_wait`
(#1286), `provider_calls/dispatch` (#1288), `orm_background/reconciliation`
(#1289), `orm_runs/checkpoints` (#1290), `provider_calls/plan_tools` (#1291),
`orm_runs/recovery` (#1297), `orm_runs/tool_calls` (#1294),
`providers/codex_app_server/protocol_actor` (#1298), `providers/http`
(#1301), `orm_pricing` (#1299), `orm_background/submission` (#1300),
`sessions` (#1303), and `orm_ui_intents` (#1302). In `run_pool`, the
byte-identical `guard_turn_stream` helper shared by the `bound_turns` and
`turns` submodules is deduplicated into a single definition in
`stream_guard`; its body is unchanged and its effective visibility remains the
`codex_app_server` module. See the
[changelog](CHANGELOG.md#unreleased---02760) for per-module submodule lists.

## 0.255.0 to 0.256.0: persistence submodule release-policy gate hardening

**No action.** Public Rust APIs, GraphQL SDL, persistence tables, and runtime
behavior are unchanged; `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`. The
crate-local `scripts/check-release-policy.sh` check now enforces
`AI_SCHEMA_MODULE_VERSION` bumps across `src/persistence.rs` and
`src/persistence/*.rs`, reads `src/persistence/schema_module.rs` with fallback
to `src/persistence.rs` for pre-split bases, and fails closed when the version
constant cannot be read cleanly.

## 0.249.0 to 0.255.0: internal `persistence`, `local_harness`, `configuration`, `agent_loop`, `orm_rules`, and `execution` module decompositions

**No action.** `0.250.0`–`0.254.0` are folded into this release. Public Rust
APIs, GraphQL SDL, table/column/index/relation definitions, default values,
backup policies, restore hooks, local-harness registration and registry
validation, process-launcher and kill-on-drop contracts, JSON-lines v2
request/event framing, resolved entity-reference freshness enforcement,
administrative configuration access actions and policy traits, provider
endpoint and DNS-resolver contracts, redacted views and inputs, credential
secret redaction, `AiConfigurationService` defaults, composable configuration
query/mutation roots, multi-turn loop fencing, hard turn and tool-call bounds,
checkpoint snapshot validation and entity-reference redaction, stateless
conversation evidence verification, prepared task-context classification and
binding, egress manifest propagation, current-principal rule rehydration,
immutable deployment-only rule ceiling enforcement, hierarchical rule policy
storage and checksum verification, tenant/scope lineage validation, recent-MFA
management guards, logical GraphQL execution target registration and contract
validation, invocation and request/response envelopes, request-context factory
and authenticated executor traits, durable tool execution provenance,
registered tool execution bindings, trusted pre-execution rejection
attestations, principal rehydration, host tool-policy authorization,
transaction-bound dependent-delete effect guard verification, feature-gate
invariants (including `local-harness`), runtime behavior, and persistence
schemas are unchanged (`AI_SCHEMA_MODULE_VERSION` remains `0.90.0`).

- **Internal decomposition (#506):**
  - `src/persistence.rs` is now a Rust 2018+ module root with 12 cohesive
    submodules under `src/persistence/` (11 new: `audit_and_recovery`,
    `budget_and_usage`, `messages`, `policies`, `proposals_and_skills`,
    `provider_lifecycle`, `runs`, `schema_module`, `sessions`,
    `subscription_waiters`, and `tools_and_approvals`; plus existing
    `tool_media` updated to explicit imports). The root explicitly re-exports
    all 4 public schema-module items (`AI_SCHEMA_MODULE_ID`,
    `AI_SCHEMA_MODULE_VERSION`, `AI_TABLE_NAMESPACE`, and `AiSchemaModule`),
    all 52 crate-internal entity record structs plus
    `AiRunCheckpointRetentionProjection`, and every macro-generated companion
    type. `scripts/generate-release-manifest.py` now reads
    `AI_SCHEMA_MODULE_VERSION` from
    `crates/graphql-orm-ai/src/persistence/schema_module.rs`.
  - `src/local_harness.rs` is now a 20-line Rust 2018+ module root with 8
    production submodules (`limits`, `registration`, `registry`, `process`,
    `protocol`, `driver`, `provider`, and `validation`) under
    `src/local_harness/`. The root explicitly re-exports all 10 public items
    (`AiJsonLinesLocalHarnessDriver`, `AiLocalHarnessDriver`,
    `AiLocalHarnessLimits`, `AiLocalHarnessProcess`,
    `AiLocalHarnessProcessError`, `AiLocalHarnessProcessLauncher`,
    `AiLocalHarnessProcessOutput`, `AiLocalHarnessProvider`,
    `AiLocalHarnessRegistration`, and `AiLocalHarnessRegistry`).
  - `src/configuration.rs` is now a 37-line Rust 2018+ module root with 6
    production submodules (`access`, `endpoints`, `inputs`, `roots`, `service`,
    and `views`) under `src/configuration/`. The root explicitly re-exports all
    26 public items (`AiBudgetIntervalInput`, `AiBudgetPolicyCapacityView`,
    `AiBudgetPolicyView`, `AiBudgetReservationCapacityView`,
    `AiBudgetScopeCapacityView`, `AiConfigurationAccessPolicy`,
    `AiConfigurationAction`, `AiConfigurationMutationRoot`,
    `AiConfigurationQueryRoot`, `AiConfigurationService`,
    `AiContentProtectionModeInput`, `AiContentProtectionPolicyView`,
    `AiOpenAiCompatibleProfileInput`, `AiOpenAiCompatibleProfileView`,
    `AiProviderDnsResolver`, `AiProviderEndpointPolicy`, `AiProviderKindInput`,
    `AiProviderProfileView`, `AiRetentionPolicyView`,
    `ReclaimAiBudgetReservationInput`, `RemoveAiProviderCredentialInput`,
    `SetAiContentProtectionPolicyInput`, `SetAiProviderCredentialInput`,
    `SetAiRetentionPolicyInput`, `UpsertAiBudgetPolicyInput`, and
    `UpsertAiProviderProfileInput`) plus all 5 crate-private endpoint helpers
    (`ProviderEndpointError`, `ProviderEndpointPathContract`,
    `parse_provider_endpoint`, `provider_endpoint_is_loopback`, and
    `provider_endpoint_permitted`).
  - `src/agent_loop.rs` is now a 14-line Rust 2018+ module root with 5
    production submodules (`checkpoint`, `continuation`, `guard`, `stateless`,
    and `task_context`) and 1 unit-test submodule (`tests`) under
    `src/agent_loop/`. The root explicitly re-exports all 6 public items
    (`AiAgentContinuation`, `AiAgentContinuationTaskContextState`,
    `AiAgentLoopGuard`, `AiAgentLoopLimits`, `AiAgentLoopTurn`, and
    `AiPreparedTaskContinuationContext`).
  - `src/orm_rules.rs` is now a 14-line Rust 2018+ module root with 4
    production submodules (`current_resolver`, `service`, `storage`, and
    `support`) and 1 unit-test submodule (`tests`) under `src/orm_rules/`. The
    root explicitly re-exports all 4 public items
    (`AiCurrentRuleResolverLimits`, `DeploymentAiCurrentRuleResolver`,
    `OrmAiCurrentRuleResolver`, and `OrmAiRulePolicyService`).
  - `src/execution.rs` is now a 19-line Rust 2018+ module root with 6
    production submodules (`binding`, `bridge`, `executor`, `provenance`,
    `request`, and `targets`) under `src/execution/`. The root explicitly
    re-exports all 13 public items (`AiRegisteredToolExecutionBinding`,
    `AiRegisteredToolExecutionKind`, `AiToolExecutionProvenance`,
    `AuthenticatedGraphqlExecutor`, `AuthenticatedToolBridge`,
    `GraphqlExecutionTarget`, `GraphqlExecutionTargetClass`,
    `GraphqlExecutionTargetRegistry`, `GraphqlInvocationContext`,
    `GraphqlRequestContext`, `GraphqlRequestContextFactory`,
    `ToolGraphqlRequest`, and `ToolGraphqlResponse`).
  - No module root uses glob re-exports or `mod.rs`. All public types, traits,
    methods, constants, entity metadata, backup/restore contracts, error
    contracts, feature gates, and security invariants remain unchanged.

No public Rust API, GraphQL SDL, schema, or data migration is needed.

## 0.243.0 to 0.249.0: internal `orm_session_title_work`, `rules`, `orm_skills`, `orm_usage_rollup`, `usage_rollup`, and `providers/openai_compatible` module decompositions

**No action.** `0.244.0`–`0.248.0` are folded into this release. Public Rust
APIs, GraphQL SDL, durable first-message session-title work leasing,
delegated-reference fail-closed claim handling, double-checked
current-principal and scope authorization, protected first-message opening,
conditional title commit and idempotent replay, heartbeat/retry/terminal-failure
fencing, hierarchical rule narrowing, access and hierarchy-resolution
contracts, deployment limits, lineage validation, canonical rule
fingerprinting, cumulative run-usage budget enforcement, protected skill
publication and versioning, recent-MFA and CAS enforcement, schema publication
bounds, legacy schema history scanning, content-protection envelopes and
diagnostics, 5-channel disjoint token detail reporting, bounded IANA-timezone
rollup aggregation and queries, server-verified consent-gated external usage
ingestion, egress profile/destination/retention binding, endpoint
authorization, DNS pinning, redirect blocking, proxy/resolver builder
ordering, stateless tool-replay continuation, capability validation,
feature-gate invariants, runtime behavior, and persistence schemas are
unchanged (`AI_SCHEMA_MODULE_VERSION` remains `0.90.0`).

- **Internal decomposition (#506):**
  - `src/orm_session_title_work.rs` is now a 15-line Rust 2018+ module root
    with 7 production submodules (`limits`, `service`, `claim`, `open_message`,
    `complete`, `lease`, and `records`) and 1 SQLite unit-test submodule
    (`delegated_reference_tests`) under `src/orm_session_title_work/`. The root
    explicitly re-exports both public items (`AiSessionTitleWorkLimits` and
    `OrmAiSessionTitleWorkService`), with no widening of internal helpers or
    fields beyond `pub(super)`.
  - `src/rules.rs` is now a 24-line Rust 2018+ module root with 5 production
    submodules (`policy`, `constraints`, `resolution`, `usage`, and `graphql`)
    and 1 unit-test submodule (`tests`) under `src/rules/`. The root
    explicitly re-exports all 20 public items (`AiRuleAction`,
    `AiRuleAccessPolicy`, `AiRuleHierarchyResolver`,
    `AiRuleApprovalRequirement`, `AiRuleProviderCapability`,
    `AiRuleBudgetCeilings`, `AiRuleConstraints`, `AiRuleDeploymentLimits`,
    `AiAppliedRuleLayer`, `AiResolvedRuleSet`, `AiAgentRuleResolution`,
    `AiRuleRunUsage`, `AiRuleClassificationInput`, `AiRuleToolMaturityInput`,
    `AiRuleBudgetInput`, `SetAiRulePolicyInput`, `AiRulePolicyView`,
    `AiRulePolicyService`, `AiRuleQueryRoot`, and `AiRuleMutationRoot`) and
    the crate-private `validate_rule_scope` helper.
  - `src/orm_skills.rs` is now an 18-line Rust 2018+ module root with 8
    production submodules (`types`, `service`, `mutations`, `resolution`,
    `legacy_schemas`, `views`, `validation`, and `support`) and 2 unit-test
    submodules (`schema_bound_tests` and `protection_diagnostic_tests`) under
    `src/orm_skills/`. The root explicitly re-exports both public items
    (`AiLegacySkillSchema` and `OrmAiSkillCatalogService`).
  - `src/orm_usage_rollup.rs` is now a 16-line Rust 2018+ module root with 9
    production submodules (`aggregation`, `details`, `external_record`,
    `ingestion`, `limits`, `normalization`, `rollup`, `service`, and
    `validation`) under `src/orm_usage_rollup/`. The root explicitly
    re-exports all 3 public items (`AiUsageRollupLimits`,
    `OrmAiExternalUsageIngestionService`, and `OrmAiUsageRollupService`).
  - `src/usage_rollup.rs` is now a 54-line Rust 2018+ module root with 9
    production submodules (`constants`, `types`, `query`, `detail_filter`,
    `views`, `external_ingestion`, `service`, `graphql`, and `time_bucket`) and
    1 unit-test submodule (`tests`) under `src/usage_rollup/`. The root
    explicitly re-exports all 28 public items (`AiExternalUsageIngestionOutcome`,
    `AiExternalUsageIngestionRequest`, `AiExternalUsageIngestionService`,
    `AiExternalUsageRecordInput`, `AiUsageDetailConnection`,
    `AiUsageDetailEdge`, `AiUsageDetailFilter`, `AiUsageDetailFilterInput`,
    `AiUsageDetailView`, `AiUsageRecordSource`, `AiUsageRollupBucketView`,
    `AiUsageRollupDimension`, `AiUsageRollupQuery`, `AiUsageRollupQueryInput`,
    `AiUsageRollupQueryRoot`, `AiUsageRollupService`, `AiUsageRollupTotalsView`,
    `AiUsageRollupView`, `AiUsageSourceFilter`, `AiUsageTimeBucket`,
    `DEFAULT_AI_USAGE_ROLLUP_BUCKETS`, `MAX_AI_EXTERNAL_SESSION_ID_BYTES`,
    `MAX_AI_EXTERNAL_USAGE_INGEST_BATCH`, `MAX_AI_USAGE_DEDUPE_KEY_BYTES`,
    `MAX_AI_USAGE_ROLLUP_BUCKETS`, `MAX_AI_USAGE_TIMESTAMP_SECONDS`,
    `MAX_AI_USAGE_TIMEZONE_BYTES`, and
    `MAXIMUM_AI_USAGE_ROLLUP_INTERVAL_SECONDS`) plus both crate-private
    time-bucket items (`ComputedTimeBucket` and `compute_time_bucket`).
  - `src/providers/openai_compatible.rs` is now a 14-line Rust 2018+ module
    root with 2 production submodules (`config` and `provider`) and 3
    unit-test submodules (`tests_support`, `tests_profile_and_continuation`,
    and `tests_dns`) under `src/providers/openai_compatible/`. The root
    explicitly re-exports all 3 public items (`OpenAiCompatibleCapabilities`,
    `OpenAiCompatibleProvider`, and `OpenAiCompatibleProviderConfig`).
  - No module root uses glob re-exports or `mod.rs`. All public types, traits,
    methods, error contracts, feature gates, and security invariants remain
    unchanged.

No public Rust API, GraphQL SDL, schema, or data migration is needed.

## 0.237.0 to 0.243.0: internal `provider_session`, `tools`, `entity_references`, `providers/ollama`, `providers/grok_acp_provider`, and `orm_proposals` module decompositions

**No action.** `0.238.0`–`0.242.0` are folded into this release. Public Rust
APIs, GraphQL SDL, provider-session cursor, descriptor, limits, binding,
rebind, claim, wait-parking, cleanup, and service-trait contracts, tool
catalog registration, capability projection and compilation, execution and
model-definition validation, generated-target policy, scope tool policy,
current-principal authorization, entity-reference resolution, handle
persistence, redaction, egress-byte reservation, freshness-bounded delivery,
endpoint authorization, request mapping, NDJSON stream normalization,
output-limit handling, DNS pinning, error sanitization, registration and
capability-binding fencing, single-use resolved entity-reference prompt input,
process launch/slot capacity, dynamic tool rejection tracking, turn/session
lifecycle, detached deletion/absence proofs, fenced proposal staging, content
protection, provenance and expiry validation, human review transitions,
applied outcome recording, tenant and principal authorization, feature-gate
invariants, runtime behavior, and persistence schemas are unchanged
(`AI_SCHEMA_MODULE_VERSION` remains `0.90.0`).

- **Internal decomposition (#506):**
  - `src/provider_session.rs` is now a 52-line Rust 2018+ module root with 8
    production submodules (`identity`, `limits`, `binding`, `rebind`, `claim`,
    `wait`, `cleanup`, and `service`) and 1 unit-test submodule (`tests`) under
    `src/provider_session/`. The root explicitly re-exports all 22 public
    items and all 7 crate-private items
    (`MAXIMUM_PROVIDER_SESSION_REBIND_AUTHORIZATION_TTL`,
    `AiVerifiedNativeContinuation`, `AiStaticOfferingResetReceipt`,
    feature-gated `AiProviderSessionActivation`,
    `interrupted_turn_transcript_fingerprint`, `provider_kind_value`, and
    `parse_provider_kind`).
  - `src/tools.rs` is now a 21-line Rust 2018+ module root with 7 production
    submodules (`authorization`, `catalog`, `policy`, `projection`,
    `registration`, `target_policy`, and `validation`) and 1 unit-test
    submodule (`tests`) under `src/tools/`. The root explicitly re-exports all
    9 public items (`AiGeneratedGraphqlAuthorizationPolicy`,
    `AiGeneratedGraphqlTargetPolicyBinding`,
    `AiGeneratedGraphqlTargetPolicySet`, `AiToolAuthorizationDecision`,
    `AiToolAuthorizationPolicy`, `AiToolCatalog`, `AiToolPolicyBinding`,
    `AiToolPolicySet`, and `DenyAllAiToolAuthorizationPolicy`) plus the
    crate-private `canonical_json_digest` helper.
  - `src/entity_references.rs` is now a 67-line Rust 2018+ module root with 6
    production submodules (`types`, `registry`, `handles`, `envelopes`,
    `dispatch`, and `delivery`) and 1 unit-test submodule (`tests`) under
    `src/entity_references/`. The root explicitly re-exports all 18 public
    items (`AI_ENTITY_REFERENCE_BLOCK_KIND`,
    `AI_ENTITY_REFERENCE_ENVELOPE_RESERVED_BYTES`,
    `AI_ENTITY_REFERENCE_MODEL_BLOCK_TYPE`, `AI_ENTITY_REFERENCE_PROVENANCE`,
    `AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE`, `AiEntityReferenceInput`,
    `AiEntityReferenceLimits`, `AiEntityReferenceNotice`,
    `AiEntityReferenceNoticeCode`, `AiEntityReferenceRegistry`,
    `AiEntityReferenceResolver`, `AiEntityReferenceUse`,
    `AiMessageEntityReferenceInput`, `AiResolvedEntityReference`,
    `ModelDispatchReferences`, `ModelDispatchRequest`,
    `is_entity_reference_block_kind`, and
    `withhold_request_entity_references`) plus crate-private items.
  - `src/providers/ollama.rs` is now a 19-line Rust 2018+ module root with 5
    production submodules (`constants`, `config`, `provider`, `request`, and
    `normalizer`) and 4 unit-test submodules (`tests_support`,
    `tests_request_mapping`, `tests_normalizer`, and
    `tests_streaming_and_transport`) under `src/providers/ollama/`. The root
    explicitly re-exports both public items (`OllamaProvider` and
    `OllamaProviderConfig`).
  - `src/providers/grok_acp_provider.rs` is now a 17-line Rust 2018+ module
    root with 6 production submodules (`registration`, `prompt_input`,
    `process`, `provider`, `dispatch`, and `deletion`) and 1 unit-test
    submodule (`tests`) under `src/providers/grok_acp_provider/`. The root
    explicitly re-exports all 7 public items (`AiGrokAcpDeletionService`,
    `AiGrokAcpLaunchedProcess`, `AiGrokAcpProcessFactory`,
    `AiGrokAcpPromptInput`, `AiGrokAcpProvider`, `AiGrokAcpRegistration`, and
    `AiGrokAcpRunProcess`) and preserves
    `grok_acp_provider::tests::registration` under `#[cfg(test)]`.
  - `src/orm_proposals.rs` is now a 14-line Rust 2018+ module root with 6
    production submodules (`types`, `service`, `persist`, `review`, `outcome`,
    and `support`) and 1 SQLite unit-test submodule (`tests`) under
    `src/orm_proposals/`. The root explicitly re-exports all 3 public items
    (`AiPersistedProposal`, `AiProposalServiceLimits`, and
    `OrmAiProposalService`).
  - No module root uses glob re-exports or `mod.rs`. All public types, traits,
    methods, error contracts, feature gates, and security invariants remain
    unchanged.

No public Rust API, GraphQL SDL, schema, or data migration is needed.

## 0.231.0 to 0.237.0: internal `providers/anthropic`, `runtime`, `remote_execution`, `orm_session_triage`, `providers/chat_completions`, and `orm_context_compaction` module decompositions

**No action.** `0.232.0`–`0.236.0` are folded into this release. Public Rust
APIs, GraphQL SDL, egress, TLS, header, auth, streaming/SSE, tool-call and
stateless tool-replay handling, readiness/start-gate proofs, egress
authorization, tool-result media preflight, static tool and generated
query/mutation execution, approval-binding matching, dependent-effect delete
guards, compaction admission, provider dispatch and lifecycle management,
delegated-authority issuance, capability binding, operation policy, one-shot
mutation consumption, principal freshness, remote transport, endpoint
authorization, secret validation, SSE chunk normalization, per-principal
session triage, visit/unread tracking, snooze-wakeup reconciliation,
content-free inbox-event metadata, run/session transition hooks,
context-compaction preparation and persistence, checkpoint-chain loading,
entity-reference handle redaction, authorization, feature-gate invariants,
runtime behavior, and persistence schemas are unchanged
(`AI_SCHEMA_MODULE_VERSION` remains `0.90.0`).

- **Internal decomposition (#506):**
  - `src/providers/anthropic.rs` is now a 20-line Rust 2018+ module root with 6
    production submodules (`config`, `constants`, `normalizer`, `provider`,
    `request`, and `transport`) and 4 unit-test submodules (`tests_support`,
    `tests_request_and_config`, `tests_normalizer`, and `tests_transport`)
    under `src/providers/anthropic/`. The root explicitly re-exports both
    public items (`AnthropicProvider` and `AnthropicProviderConfig`).
  - `src/runtime.rs` is now a 35-line Rust 2018+ module root with 11
    production submodules (`approval_binding`, `builder`, `compaction`, `core`,
    `egress`, `mutations`, `provider_dispatch`, `provider_lifecycle`,
    `readiness`, `tools`, and `types`) and 2 unit-test submodules (extracted
    `mutation_binding_tests` and existing SQLite-gated
    `dependent_effect_guard_tests`) under `src/runtime/`. The root explicitly
    re-exports all 8 public items (`AiPreparedGraphqlMutation`, `AiRuntime`,
    `AiRuntimeBuilder`, `AiRuntimeReadinessProof`, `AiRuntimeReadinessReport`,
    `AiRuntimeStartGate`, `AiToolExecutionResult`, and
    `AiToolPreauthorization`) and all 3 crate-private items
    (`CompactionDispatchAdmission`, `ai_schema_module_fingerprint`, and
    `is_automatic_application_mutation`).
  - `src/remote_execution.rs` is now a 25-line Rust 2018+ module root with 6
    production submodules (`policy`, `capability`, `delegation`, `authority`,
    `adapter`, and `validation`) and 4 unit-test submodules (`tests_support`,
    `tests_delegation`, `tests_mutations`, and `tests_authority`) under
    `src/remote_execution/`. The root explicitly re-exports all 9 public items
    (`AiRemoteAuthenticatedGraphqlAdapter`, `AiRemoteGraphqlAuthority`,
    `AiRemoteGraphqlAuthorityIssuer`, `AiRemoteGraphqlCapabilityBinding`,
    `AiRemoteGraphqlCapabilityKind`, `AiRemoteGraphqlDelegationRequest`,
    `AiRemoteGraphqlExecutionLimits`, `AiRemoteGraphqlOperationPolicy`, and
    `AiRemoteGraphqlTransport`).
  - `src/orm_session_triage.rs` is now a 22-line Rust 2018+ module root with 9
    production submodules (`limits`, `service`, `reads`, `mutations`, `visits`,
    `snooze_wakeup`, `hooks`, `events`, and `views`) under
    `src/orm_session_triage/`. The root explicitly re-exports both public items
    (`AiSessionTriageLimits` and `OrmAiSessionTriageService`) plus all 9
    crate-private items (`SESSION_SNOOZE_WOKE_EVENT`,
    `SESSION_TRIAGE_CHANGED_EVENT`, `open_triage_inbox_event_metadata`,
    `on_pending_approval`, `on_run_terminal`, `on_session_archived`,
    `on_user_input_queued`, `triage_record_id`, and `visit_record_id`).
  - `src/providers/chat_completions.rs` is now a 25-line Rust 2018+ module root
    with 5 production submodules (`constants`, `config`, `request`,
    `normalizer`, and `provider`) and 4 unit-test submodules (`tests_support`,
    `tests_normalizer`, `tests_streaming`, and `tests_security`) under
    `src/providers/chat_completions/`. The root explicitly re-exports all 3
    public items (`ChatCompletionsCapabilities`, `ChatCompletionsProvider`, and
    `ChatCompletionsProviderConfig`).
  - `src/orm_context_compaction.rs` is now a 24-line Rust 2018+ module root
    with 8 production submodules (`types`, `payloads`, `service`, `prepare`,
    `persist`, `load`, `store`, and `validation`) and 2 unit-test submodules
    (`tests_support` and `tests`) under `src/orm_context_compaction/`. The root
    explicitly re-exports all 6 public items (`AiContextCompactionLimits`,
    `AiContextSourceMessage`, `AiLoadedContextCheckpoint`,
    `AiPersistedContextCheckpoint`, `AiPreparedContextCompaction`, and
    `OrmAiContextCompactionService`) plus the crate-private helpers
    `map_protection` and `validate_compaction_route`.
  - No module root uses glob re-exports or `mod.rs`. All public types, traits,
    methods, error contracts, feature gates, and security invariants remain
    unchanged.

No public Rust API, GraphQL SDL, schema, or data migration is needed.

## 0.228.0 to 0.231.0: internal `providers/grok_acp_wire`, `orm_checkpoints`, and `orm_attachments` module decompositions

**No action.** `0.229.0`–`0.230.0` are folded into this release. Public Rust
APIs, GraphQL SDL, wire framing, JSON-RPC session lifecycle, resolved
entity-reference write fencing, timeout/EOF handling, notification and
retry-status validation, checkpoint adoption and protection, native
checkpointing, tool-media handling, attachment upload ticket issuance,
streaming byte bounds, scan attestation, acceptance-policy enforcement,
quarantine promotion, cleanup leasing and retry, provider-file deletion,
provider attachment resolution, storage authorization, error sanitization,
feature-gate invariants, runtime behavior, and persistence schemas are
unchanged (`AI_SCHEMA_MODULE_VERSION` remains `0.90.0`).

- **Internal decomposition (#506):**
  - `src/providers/grok_acp_wire.rs` is now a 27-line Rust 2018+ module root
    with 5 production submodules (`transport`, `process`, `notifications`,
    `prompt`, and `session`) and 5 unit-test submodules (`tests_support`,
    `tests_resolved_writes`, `tests_protocol`,
    `tests_notifications_and_retries`, and Unix-gated `tests_live`) under
    `src/providers/grok_acp_wire/`. The root explicitly re-exports both public
    items (`AiGrokAcpWireProcess` and `AiGrokAcpWireTransport`); its
    `#[cfg(test)]` `tests` module re-exports `ExecutorWireFactory` and
    `ReferenceWireFactory` under `#[cfg(feature = "sqlite")]`.
  - `src/orm_checkpoints.rs` is now a 21-line Rust 2018+ module root with 8
    new production submodules (`adopt`, `payloads`, `persist`, `service`,
    `supervised_batch`, `supervised_turn`, `support`, and `types`), the 2
    existing production submodules (`native` and `tool_media`, now using
    explicit imports), and 1 unit-test submodule (`canonical_argument_tests`)
    under `src/orm_checkpoints/`. The root explicitly re-exports all 5 public
    items (`AiAdoptedSupervisedProviderTurn`, `AiAdoptedSupervisedToolBatch`,
    `AiCoordinatorCheckpointLimits`, `AiProtectedSupervisedToolBatch`, and
    `OrmAiCoordinatorCheckpointService`).
  - `src/orm_attachments.rs` is now a 16-line Rust 2018+ module root with 8
    production submodules (`limits`, `service`, `lifecycle`, `upload`,
    `cleanup`, `artifact_cleanup`, `provider_resolution`, and `support`) under
    `src/orm_attachments/`. The root explicitly re-exports all 3 public items
    (`AiAttachmentCleanupLimits`, `AiAttachmentServiceLimits`, and
    `OrmAiAttachmentService`), and re-exports the crate-private
    `map_protection` helper only under `#[cfg(test)]`.
  - No module root uses glob re-exports. All public types, traits, methods,
    error contracts, feature gates, and security invariants remain unchanged.

No public Rust API, GraphQL SDL, schema, or data migration is needed.

## 0.225.0 to 0.228.0: internal `orm_runtime_recovery`, `orm_sessions`, and `orm_budget` module decompositions

**No action.** `0.226.0`–`0.227.0` are folded into this release. Public Rust
APIs, GraphQL SDL, runtime-epoch anchor rotation, restore reconciliation and
acknowledgement, closure-count, lease fencing, session lifecycle,
tenant/principal authorization, pagination and limit bounds,
content-protection, entity-reference, budget reservation, reconciliation,
settlement, reclamation, enforcement, feature-gate, runtime behavior, and
persistence schemas are unchanged (`AI_SCHEMA_MODULE_VERSION` remains
`0.90.0`).

- **Internal decomposition (#506):**
  - `src/orm_runtime_recovery.rs` is now a 41-line Rust 2018+ module root with
    8 production submodules (`types`, `anchor`, `fencing`, `ledger`,
    `readiness`, `closure`, `restore`, and `acknowledgement`), 1 crate-internal
    test helper submodule (`test_epochs`), and 4 SQLite unit-test submodules
    (`tests_support`, `tests_upgrades`, `tests_restore_and_ledger`, and
    `tests_anchor`) under `src/orm_runtime_recovery/`. The root explicitly
    re-exports all 5 public items (`AiAppliedRestore`,
    `AiRuntimeClosureCounts`, `AiRuntimeEpochAnchor`,
    `AiRuntimeEpochAnchorStore`, and `OrmAiRuntimeRecoveryService`) plus
    crate-private items.
  - `src/orm_sessions.rs` is now a 20-line Rust 2018+ module root with 9
    production submodules (`types`, `service`, `bootstrap`, `reads`,
    `lifecycle`, `mutations`, `messages`, `entity_references`, and `support`)
    and 2 unit-test submodules (`bootstrap_snapshot_tests` and
    `bootstrap_window_tests`) under `src/orm_sessions/`. The root explicitly
    re-exports both public items (`AiSessionServiceLimits` and
    `OrmAiSessionService`) plus crate-private helpers (`map_protection`,
    `normalize_title`, `session_title_hash`, and `session_view`).
  - `src/orm_budget.rs` is now a 26-line Rust 2018+ module root with 9
    production submodules (`types`, `service`, `reserve`, `reconcile`,
    `settlement`, `validation`, `usage`, `periods`, and `records`) and 3
    SQLite unit-test submodules (`tests_support`, `tests_reservation`, and
    `tests_reconciliation`) under `src/orm_budget/`. The root explicitly
    re-exports both public items (`AiBudgetServiceLimits` and
    `OrmAiBudgetService`) plus crate-private items (`BudgetPeriod`,
    `budget_period`, `commit_stranded_reservation`, and feature-gated
    `commit_uncertain_background_budget`).
  - None of the three roots uses glob re-exports or `mod.rs`.
- All public types, traits, methods, error contracts, feature gates, and
  security invariants remain unchanged. No public Rust API, GraphQL SDL,
  schema, or data migration is needed.

## 0.222.0 to 0.225.0: internal `provider`, `orm_restore`, and `orm_configuration` module decompositions

**No action.** Public Rust APIs, GraphQL SDL, error-sanitization, egress,
budget, dynamic-tool, background, capability, restore-fact collection,
attachment-metadata audit, budget/pricing policy audit, authorization,
recent-MFA, provider-profile endpoint validation, secret-cleanup,
content-protection, retention-policy, budget-policy, budget-reclamation, and
feature-gate invariants, runtime behavior, and persistence schemas are
unchanged (`AI_SCHEMA_MODULE_VERSION` remains `0.90.0`; `0.223.0`–`0.224.0`
are folded into this release).

- **Internal decompositions (#506):**
  - `src/provider.rs` is now a 51-line Rust 2018+ module root with 9
    production submodules (`adapter`, `background`, `capabilities`, `context`,
    `dynamic_tools`, `errors`, `events`, `request`, and `tools`) and 2
    unit-test submodules (`safe_failure_tests` and SQLite-gated
    `tool_offer_tests`) under `src/provider/`. The module root explicitly
    re-exports all 42 public items (including `ProviderEventStream`) and all 4
    crate-private items (`CONTEXT_COMPACTION_PURPOSE`, `ModelToolOffer`,
    `native_approved_outcome_hash`, and `valid_web_domain`).
  - `src/orm_restore.rs` is now a 23-line Rust 2018+ module root with 6
    production submodules (`limits`, `collector`, `facts`, `attachment_audit`,
    `policy_audit`, and `support`) and 4 SQLite test submodules
    (`tests_support`, `tests_attachments`, `tests_policies`, and
    `tests_collector`) under `src/orm_restore/`. The module root explicitly
    re-exports all 4 public items (`AiRestoreCollectorLimits`,
    `AiRestorePolicyAuditLimits`, `AiRestoreAttachmentMetadataAuditLimits`,
    and `OrmAiRestoreFactCollector`) and the crate-private
    `classify_restored_run` helper.
  - `src/orm_configuration.rs` is now a 26-line Rust 2018+ module root with 9
    production submodules (`types`, `audit`, `service`, `secret_cleanup`,
    `provider_profile_policy`, `provider_profiles`, `policies`,
    `budget_policies`, and `budget_reclamation`), an extracted SQLite test
    submodule (`src/orm_configuration/tests.rs`), and explicit imports in
    `src/orm_configuration_provider_profile_tests.rs`. The module root
    explicitly re-exports all 6 public items
    (`AiBudgetPolicyManagementLimits`, `AiBudgetReclamationLimits`,
    `AiPendingSecretCleanup`, `AiPendingSecretCleanupPage`,
    `AiProviderProfileEndpointIssue`, and `OrmAiConfigurationService`) and all
    6 crate-private items (`AuditFact`, `insert_audit`, `scope_key`,
    `validate_scope`, `budget_policy_view`, and
    `normalize_and_validate_budget_policy_input`).
  - None of the three module roots uses glob re-exports.
- All public types, traits, constants, functions, methods, error contracts,
  feature gates, and security invariants remain unchanged. No public Rust API,
  GraphQL SDL, schema, or data migration is needed.

## 0.219.0 to 0.222.0: internal `providers/openai`, `orm_tools`, and `orm_supervised_coordinator` module decompositions

**No action.** Public Rust APIs, GraphQL SDL, egress, TLS, header, auth,
authorization, tenant/session scoping, tool-call, streaming,
background-response, file/stored-response deletion, consequential-tool-call,
approval-preview, egress-route, idempotency, content-protection, supervised
approval, automatic-mutation, resume, checkpoint, lease, native-control, and
unstarted-replan invariants, runtime behavior, and persistence schemas are
unchanged (`AI_SCHEMA_MODULE_VERSION` remains `0.90.0`; `0.220.0`–`0.221.0`
are folded into this release).

- **Internal decompositions (#506):**
  - `src/providers/openai.rs` is now a 34-line Rust 2018+ module root with 8
    production submodules (`constants`, `config`, `transport`, `deletion`,
    `request`, `background`, `normalizer`, and `provider`) and 6 unit-test
    submodules under `src/providers/openai/`.
  - `src/orm_tools.rs` is now a 34-line Rust 2018+ module root with 10 new
    production submodules (`types`, `support`, `application`,
    `unexecuted_failure`, `broker_support`, `broker`, `execution`,
    `consequential`, `consequential_native`, and `consequential_execution`)
    plus the 3 existing production submodules (`media`, `native_preflight`,
    and `task_context`), and 1 unit-test submodule (`broker_correction_tests`)
    under `src/orm_tools/`. The module root explicitly re-exports all 12
    public items (`AiApplicationToolCallContext`,
    `AiApplicationToolCallLimits`, `AiApplicationToolCallState`,
    `AiApplicationToolDisposition`, `AiCanonicalActionPreviewBuilder`,
    `AiConsequentialToolCallOutcome`, `AiDurableApplicationToolOutcome`,
    `AiPersistedApplicationToolCall`, `AiRequestedConsequentialToolCall`,
    `AiToolResultEgressRoute`, `OrmAiApplicationToolCallService`, and
    `OrmAiConsequentialToolCallService`) plus crate-private items.
  - `src/orm_supervised_coordinator.rs` is now a 33-line Rust 2018+ module
    root with 10 new production submodules (`types`, `plan`, `boundaries`,
    `coordinator`, `lifecycle`, `execution`, `mutations`, `replan`,
    `heartbeat`, and `completion`) plus the 1 existing production submodule
    (`native`, updated to explicit imports), and 4 unit-test submodules
    (`tests_support`, `tests_lifecycle`, `tests_guards_and_refusals`, and
    `tests_heartbeats_and_planning`) under `src/orm_supervised_coordinator/`.
    The module root explicitly re-exports all 11 public items
    (`AiAdoptedClassifiedMutationBatch`, `AiAgentAutomaticMutationExecutor`,
    `AiAgentSupervisedApprovalStager`, `AiAgentSupervisedCheckpointControl`,
    `AiAgentSupervisedResumeExecutor`, `AiSupervisedAgentCoordinator`,
    `AiSupervisedAgentCoordinatorLimits`, `AiSupervisedAgentRunOutcome`,
    `AiSupervisedAgentTurnPlan`, `AiSupervisedAgentTurnPlanner`, and
    `AiSupervisedApprovalWait`).
  - None of the three module roots uses glob re-exports or `mod.rs`.
- All public types, traits, methods, error contracts, feature gates, and
  security invariants remain unchanged. No public Rust API, GraphQL SDL,
  schema, or data migration is needed.

## 0.216.0 to 0.219.0: internal `orm_approvals`, `orm_background`, and `orm_coordinator` module decompositions

**No action.** Public Rust APIs, GraphQL SDL, authorization, tenant/session
scoping, approval-consumption, restore replay guard, wait-reconciliation,
lifetime-ceiling, egress, budget, fencing, background-submission,
reconciliation, retrieval, webhook receipt, terminal-outcome, checkpoint,
recovery, turn-planning, and provider-session deferral invariants, runtime
behavior, and persistence schemas are unchanged (`AI_SCHEMA_MODULE_VERSION`
remains `0.90.0`; `0.217.0`–`0.218.0` are folded into this release).

- **Internal decompositions (#506):**
  - `src/orm_approvals.rs` is now a 35-line Rust 2018+ module root with 9
    production submodules and 5 SQLite test submodules under
    `src/orm_approvals/`. The module root explicitly re-exports all public
    items (`AI_DEFAULT_MAXIMUM_APPROVAL_LIFETIME`,
    `AI_APPROVAL_LIFETIME_CEILING`, `AiApprovalServiceLimits`,
    `AiApprovalWaitPolicyDecision`, `AiApprovalWaitPolicyContext`,
    `AiApprovalWaitReconciliationPolicy`,
    `AiApprovalWaitReconciliationLimits`,
    `AiApprovalWaitReconciliationReport`, `AiRequestedApproval`,
    `AiConsumedApproval`, `OrmAiApprovalService`, and
    `OrmAiApprovalWaitReconciliationService`) with no glob re-exports.
  - `src/orm_background.rs` is now a 24-line Rust 2018+ module root with 8
    production submodules under `src/orm_background/` (`types`, `submission`,
    `reconciliation`, `retrieval`, `terminal`, `terminal_replay`, `receipts`,
    and `graph`), with explicit re-exports and every feature gate preserved.
  - `src/orm_coordinator.rs` is now a 38-line Rust 2018+ module root with 11
    production submodules and 4 SQLite test submodules under
    `src/orm_coordinator/`. The module root explicitly re-exports all 16
    public items and the crate-private `brokered_static_tools_follow_rules`
    helper with no glob re-exports.
  - All public types, traits, constants, methods, error contracts, feature
    gates, and security invariants remain unchanged.

No public Rust API, GraphQL SDL, schema, or data migration is needed.

## 0.214.0 to 0.216.0: internal `orm_provider_session` and `capability_delivery` module decompositions

**No action.** Public Rust APIs, GraphQL SDL, authorization, tenant,
session-binding, fingerprint, rebind, deletion, fencing, capability-filtering,
manifest-pinning, and disclosure invariants, runtime behavior, and persistence
schemas are unchanged (`AI_SCHEMA_MODULE_VERSION` remains `0.90.0`; `0.215.0`
is folded into this release).

- **Internal decompositions (#506):**
  - `src/orm_provider_session.rs` is now a 32-line Rust 2018+ module root with
    10 production submodules and 3 SQLite test submodules under
    `src/orm_provider_session/`. The module root explicitly re-exports
    `OrmAiProviderSessionService` and the macro-generated
    `AiProviderSessionBindingRecord` GraphQL companion types with no glob
    re-exports.
  - `src/capability_delivery.rs` is now a 56-line Rust 2018+ module root that
    explicitly re-exports all 40 public items and the crate-private
    `AiCapabilityOfferingPlanGuard` from 10 production submodules under
    `src/capability_delivery/`, with its unit tests split into 5 sibling test
    submodules.
  - All public types, traits, constants, methods, error contracts, and security
    invariants remain unchanged.

## 0.210.0 to 0.214.0: internal module decompositions and explicit crate-root facade

**No action.** Public Rust APIs, GraphQL SDL, authorization, tenant, egress,
budget, fencing, protocol, approval, dynamic-tool, wait-expiration, and
subscription-privacy invariants, runtime behavior, and persistence schemas are
unchanged (`AI_SCHEMA_MODULE_VERSION` remains `0.90.0`; `0.211.0`–`0.213.0` are
folded into this release).

- **Internal decompositions (#506):**
  - `src/provider_calls.rs` is now a 33-line Rust 2018+ module root with
    explicit visibility-preserving re-exports, 10 new production submodules
    under `src/provider_calls/` (alongside the existing `static_offering`,
    `tool_media`, `tool_source_delivery`, and `maintenance`), and a decomposed
    SQLite unit-test harness under `src/provider_calls/tests.rs` and
    `src/provider_calls/tests/`.
  - `src/providers/codex_app_server.rs` is now a 62-line Rust 2018+ module root
    with explicit visibility-preserving re-exports, 11 production submodules,
    and 7 test submodules under `src/providers/codex_app_server/` (alongside
    the existing `codex_tool_media.rs`).
  - `src/orm_subscription_waits.rs` is now a 28-line Rust 2018+ module root with
    explicit visibility-preserving re-exports, 10 production submodules, and 4
    test submodules under `src/orm_subscription_waits/`.
  - All public types, traits, constants, methods, error contracts, and security
    invariants remain unchanged.
- **Explicit crate-root re-export facade, slice 2 (#506):** replaced all 35
  remaining crate-root `pub use ...::*;` glob re-exports in
  `crates/graphql-orm-ai/src/lib.rs` (34 internal modules, including all
  feature-gated `providers` re-exports, plus the unconditional
  `graphql_orm_ai_tool_profiles` re-export) with explicit visibility-preserving
  `pub use <module>::{...};` lists (reducing crate-root globs from 35 to 0
  while preserving all feature gates). No public items were added, removed, or
  renamed.

No public Rust API, GraphQL SDL, schema, or data migration is needed.

## 0.209.0 to 0.210.0: explicit crate-root re-export facade (slice 1)

**No action.** Public Rust APIs, GraphQL SDL, authorization invariants, and
persistence schemas are unchanged (`AI_SCHEMA_MODULE_VERSION` remains `0.90.0`).

- **Explicit crate-root re-export facade (#506):** replaced 45 crate-root
  `pub use <module>::*;` glob re-exports in `crates/graphql-orm-ai/src/lib.rs`
  with explicit visibility-preserving `pub use <module>::{...};` lists
  (reducing crate-root globs from 80 to 35 while preserving all feature gates,
  including `local-harness` and `provider-openai-core`). No public items were
  added, removed, or renamed.

No schema or data migration is needed.

## 0.204.0 to 0.209.0: internal `orm_runs` and `orm_session_retention` module decompositions

**No action.** Public Rust APIs, GraphQL SDL, authorization, fencing and
retention invariants, runtime behavior, and persistence schemas are unchanged
(`AI_SCHEMA_MODULE_VERSION` remains `0.90.0`; `0.208.0` is folded into this
release and versions `0.205.0`–`0.207.0` are reserved on `next/breaking`).

- **Internal decompositions (#506):** `src/orm_runs.rs` is now a 58-line module
  root with 11 production and 4 test submodules under `src/orm_runs/`, and
  `src/orm_session_retention.rs` is now a 36-line module root with 10
  production and 6 test submodules under `src/orm_session_retention/`. Both
  roots re-export explicitly; all public types (`AiRunServiceLimits`,
  `AiRunLease`, `AiRunCompletion`, `AiRunRecoveryReport`,
  `AiApprovedRunClaim`, `OrmAiRunService`, `AiSessionRetentionLimits`, and
  `OrmAiSessionRetentionService`), methods, error contracts, and security
  invariants remain unchanged.

No public Rust API, GraphQL SDL, schema, or data migration is needed.

## 0.202.0 to 0.204.0: set-based retention deletes, approval session guard, and test consolidation

**No action.** Public Rust APIs, GraphQL SDL, authorization invariants, and
persistence schemas are unchanged (`AI_SCHEMA_MODULE_VERSION` remains `0.90.0`;
version `0.203.0` is reserved on `next/breaking`).

- **Set-based retention deletes (#1035):** `OrmAiSessionRetentionService` now
  executes chunked retention deletes through single-statement
  `MutationContext::delete_keys_set_bounded` (200 keys per chunk) instead of
  per-row `delete_where` statements, preserving exact deleted-row-count checks,
  CAS fences, transaction atomicity, and artifacts-before-attachments ordering.
- **Defense-in-depth approval session check (#1035):** batched approval listing
  (`OrmAiApprovalService::approvals`) now locally verifies
  `record.session_id == session_id` in addition to the page filter before
  decrypting or assembling approval evidence.
- **Documentation and test hygiene (#1035, #1127, #1137):** updated rustdoc
  references to `LocalHarnessControlPlaneHost::resolve_harnesses` (`0.4.0+`)
  and consolidated 27 unreferenced standalone integration test files into 3
  module suites without changing any CI- or script-referenced test binary names.

No schema or data migration is needed.

## 0.200.0 to 0.202.0: SSE decoder fixes, retention batching, claim backoff, and batched approval listing

**No action.** Public Rust APIs, GraphQL SDL, authorization invariants, and
persistence schemas are unchanged (`AI_SCHEMA_MODULE_VERSION` remains `0.90.0`;
version `0.201.0` is reserved on `next/breaking`).

- **SSE framing fixes (#1035):** `SseDecoder` now scans incoming chunks with a
  read cursor (removing per-frame shifting and heap copies), enforces
  `maximum_event_bytes` per individual event rather than per multi-event HTTP
  chunk (still failing closed on any oversized complete or incomplete event),
  and finds the earliest `\n\n` or `\r\n\r\n` delimiter so mixed-delimiter
  chunks never concatenate adjacent frames.
- **Retention batching (#1035):** `OrmAiSessionRetentionService` batches
  per-row deletes via chunked `delete_where` (verifying exact row counts) and
  batch-loads linked runs, steps, checkpoints, and wait adoptions inside the
  existing atomic state-machine transactions.
- **Claim contention and approval listing (#1035):**
  `OrmAiRunService::load_claim_candidates` reduces 4 sequential queries to 1 on
  SQLite/PostgreSQL (2 on MSSQL, preserving SQL Server index seeks),
  `claim_next` and `retry_transaction` use bounded jittered exponential backoff
  instead of tight `yield_now()` spins, and `OrmAiApprovalService::approvals`
  reuses the authorized session policy and batch-loads tool-call and run rows
  for each page.

No schema or data migration is needed.

## 0.196.0 to 0.200.0: scope key bounds, injectable session clock, and usage/waiter follow-ups

**Action needed** for hosts whose SQLite or PostgreSQL `AiScope` components
(`kind`, `id`, or `tenant_id`) can exceed 450 UTF-16 code units per component
or 768 combined UTF-16 code units (1,536 UTF-16 bytes). No schema migration is
needed (`AI_SCHEMA_MODULE_VERSION` remains `0.90.0`; versions
`0.197.0`–`0.199.0` are reserved on `next/breaking`), and no data migration path
is provided for over-bound scopes.

- **Cross-backend `AiScope` persistence bounds (#1124):** shared scope
  validation now enforces `AI_SCOPE_KIND_MAX_UTF8_BYTES` (`128`),
  `AI_SCOPE_COMPONENT_MAX_UTF8_BYTES` (`512`),
  `AI_SCOPE_COMPONENT_MAX_UTF16_UNITS` (`450`, matching MSSQL `NVARCHAR(450)`),
  and `AI_SCOPE_MAX_COMBINED_UTF16_BYTES` (`1_536` UTF-16 bytes / `768`
  combined UTF-16 units across `kind`, `id`, and optional `tenant_id`) so every
  accepted scope fits within SQL Server's 1,700-byte nonclustered index key
  limit on `idx_graphql_orm_ai_budget_reservations_scope_state`. Over-long
  scopes now fail closed with `AiError::InvalidInput` before any database write
  on SQLite, PostgreSQL, and MSSQL. In addition, egress (`orm_egress.rs`) and
  tool-call contexts (`orm_tools.rs`) tighten from the previous 1,024-byte
  `scope.id` cap to 450 UTF-16 units and now validate `tenant_id`. Existing
  SQLite/PostgreSQL rows previously stored with over-bound scopes remain
  readable through retention and export (`orm_session_retention.rs` retains the
  legacy 128/512/512 read bounds), but later writes, message sends, or budget
  reservations targeting those scopes fail closed with `AiError::InvalidInput`.
  Audit existing scope generators and persisted SQLite/PostgreSQL scopes before
  upgrading if any component can exceed the new bounds.
- **Injectable `Clock` on `OrmAiSessionService` (#1126):** call the additive
  `.with_clock(clock)` builder to share an injected `Arc<dyn Clock>` with
  `OrmAiRunService` and other clock-driven services; callers that omit it
  continue using `SystemClock` unchanged. `OrmAiConfigurationService` now also
  uses its injected `Clock` for secret-cleanup and content-protection
  timestamps.
- **External usage ingestion & rollup follow-ups (#1127):**
  - Batch conflicts partway through `ingest_external_usage` now roll back the
    entire transaction atomically before returning `AiError::Conflict`, leaving
    zero partial inserts committed.
  - Concurrent duplicate writes now retry on
    `OrmErrorCode::ConstraintViolation` as well as `OrmErrorCode::Conflict`.
  - `AiHarnessDiscoveryService` gains an additive default method
    `resolve_harnesses(&self, principal, scope, instance_ids)` (defaulting to
    `list_harnesses` filtered to `instance_ids`), and
    `OrmAiExternalUsageIngestionService` validates only instances referenced by
    the batch. Filtering isolates unrelated invalid or duplicate *entries*
    returned by discovery implementations, while hosts whose `list_harnesses`
    fails as a whole when an unrelated probe errors must override
    `resolve_harnesses`. Overriding `resolve_harnesses` on the bundled
    `LocalHarnessControlPlaneHost` (`graphql-orm-ai-harnesses`) is tracked as
    follow-up `#1137`.
  - `AiUsageDetailView` now implements `Default` and provides
    `AiUsageDetailView::new(id, source, created_at)` for host-built detail
    pages.
  - **Scan-limit, index, tzdb, and trust-boundary notes:**
    `AiUsageRollupLimits::max_rows_scanned` bounds **matched** rows folded by a
    rollup query rather than raw table rows scanned by the database engine.
    `idx_graphql_orm_ai_usage_entries_created_id` indexes
    `(created_at DESC, id DESC)` without a scope prefix, so callers of
    `aiUsageDetails` / `usage_details` should supply `created_from` and/or
    `created_to` to keep ORM-table scans bounded. Bundled IANA timezone rules
    in this workspace lockfile are IANA tzdb `2026f` via `jiff-tzdb 0.1.10`,
    and downstream consumers govern the tzdb release through their own
    `Cargo.lock`. `AiHarnessDiscoveryService` is a fully trusted host boundary,
    and ingestion consent verification runs once before the write transaction
    opens (pre-transaction TOCTOU window).
- **Subscription-wait claim follow-ups (#1128):**
  `OrmAiSubscriptionWaitService::claim_next` removes the 8-per-pass failure
  rotation write cap (bounding rotation writes by `maximum_candidate_scan`),
  rate-limits repeat-failure `tracing::warn!` logs to once per 60-second
  interval per waiter even under faster retry cadences, and provides
  best-effort, per-service-instance auditing when a waiter's failure kind
  changes mid-episode (tracked in an in-memory map capped at 1,024 waiters,
  writing at most one durable audit row per distinct failure kind per episode
  on a given service instance; kind transitions across separate worker
  processes, restarts, or after state eviction are not re-audited).

## 0.195.0 to 0.196.0: session triage test clock

**No action.** Only the crate's tests changed. No library behaviour, public
Rust API, GraphQL SDL, configuration or persisted data changes, and
`AI_SCHEMA_MODULE_VERSION` stays `0.90.0`.

## 0.194.0 to 0.195.0: usage sub-channels, IANA rollups, and external ingestion

**Action needed** to apply the strictly additive `AiSchemaModule` `0.90.0`
migration and (optionally) compose `AiUsageRollupQueryRoot` with
`Arc<dyn AiUsageRollupService>`.
**No action** for existing callers of `AiUsageView`, `AiUsageService`,
`AiBudgetService::reconcile`, or existing persisted rows (no data migration is
needed).

- **Additive schema module `0.90.0` (SQLite, PostgreSQL, and MSSQL):** apply
  `AiSchemaModule` `0.90.0` through
  `Database::schema().plan_migration_to_entities` with
  `AiSchemaModule.entities()`. The upgrade adds five strictly additive columns
  to `graphql_orm_ai_usage_entries` (`cache_write_input_tokens` default `0`,
  `reasoning_output_tokens` default `0`, nullable `harness_kind`,
  `provider_instance_id`, and `cache_savings_microunits`), its non-string
  composite index `idx_graphql_orm_ai_usage_entries_created_id`
  (`created_at DESC, id DESC`, preserving existing `NVARCHAR(MAX)` column types
  on SQL Server so all three backends plan zero `AlterColumn` and zero
  destructive steps), and the new append-only table
  `graphql_orm_ai_external_usage_entries`. Existing `0.88.0` rows and portable
  backups remain compatible: legacy usage rows default
  `cache_write_input_tokens = 0`, `reasoning_output_tokens = 0`, and `NULL`
  harness/savings metadata. No data backfill is required.
- **Strictly additive Rust and GraphQL surface (`#[non_exhaustive]`):**
  `AiUsageView`, `AiUsageFilterInput`, `AiUsageQueryRoot`, `AiQueryRoot`, and
  `AiBudgetReconciliation` are unchanged. All new Phase 2 enums, views, inputs,
  and request/outcome types are `#[non_exhaustive]`; construct inputs with
  their `new(...)` / `Default` constructors and `.with_*` builders. To expose
  5-channel usage detail pages (`aiUsageDetails`) and bounded IANA-timezone
  rollups (`aiUsageRollup`), compose `AiUsageRollupQueryRoot` into your GraphQL
  schema and install `Arc::new(OrmAiUsageRollupService::new(database,
  access_policy)) as Arc<dyn AiUsageRollupService>` in schema data. Both root
  fields are automatically registered in `ai_control_plane_root_fields()` and
  blocked from model-invoked tools.
- **5-channel token accounting & cache savings:** `AiUsageDetailView`,
  `AiUsageRollupBucketView`, `AiUsageRollupTotalsView`, and
  `AiExternalUsageRecordInput` expose five strictly disjoint token channels
  (`uncached_input_tokens`, `cached_input_tokens`, `cache_write_input_tokens`,
  `output_tokens`, `reasoning_output_tokens`) whose sum equals `total_tokens`
  without double-counting. On `graphql_orm_ai_usage_entries`, `input_tokens`
  and `output_tokens` retain their total-token semantics for budget ceiling
  compatibility while `OrmAiBudgetService` validates
  `cached_input_tokens + cache_write_input_tokens <= input_tokens` and
  `reasoning_output_tokens <= output_tokens`, compares non-default details on
  idempotent replay (returning `Conflict` on mismatch), and derives
  `cache_savings_microunits` automatically when a matching immutable
  `AiPricingPolicyRecord` exists (degrading to `None` on derivation error rather
  than aborting the budget commit). Built-in provider loops in `graphql-orm-ai`
  continue calling `AiBudgetService::reconcile`, recording `0` for
  `cache_write_input_tokens` and `reasoning_output_tokens` and `None` for
  harness attribution; hosts populate full 5-channel and harness metadata by
  calling `AiBudgetService::reconcile_with_usage_details` or
  `AiExternalUsageIngestionService`.
- **Authorization, timezone, cost semantics, and scan bounds:**
  `OrmAiUsageRollupService` enforces `AiUsageAccessPolicy` (`Denied`,
  `OwnPrincipal`, `WholeScope`) and exact tenant isolation. Under
  `OwnPrincipal`, `principal_kind` and `principal_subject` are always
  omitted/redacted on returned rollup buckets and cross-principal subject
  filters fail closed with `Forbidden`. Rollups require bounded intervals
  (`<= 366 days`), IANA timezone identifiers present in the bundled `jiff-tzdb`
  database (including standard IANA aliases and `Etc/GMT*`; raw numeric `±HH:MM`
  offsets are rejected), and fail closed if matched rows exceed
  `AiUsageRollupLimits::max_rows_scanned` (default `50_000`) rather than
  returning partial totals. Under `Source = All`, `totals.cost_microunits` and
  `totals.cache_savings_microunits` sum authoritatively settled ORM costs with
  host-reported external costs; filter by `OrmOnly` or `ExternalOnly` when you
  need them separated.
- **Server-verified consent-gated external usage ingestion (host-side opt-in):**
  construct `OrmAiExternalUsageIngestionService::new(database,
  harness_discovery)` with the host's `Arc<dyn AiHarnessDiscoveryService>`.
  Consent is never caller-attested on `AiExternalUsageIngestionRequest`: before
  opening a write transaction, the service resolves every distinct
  `(provider_instance_id, harness_kind)` in the batch through
  `list_harnesses(&owner_principal, scope)` and fails closed with `Forbidden`
  unless every instance exists, is `enabled`, matches `driver_kind`, and has
  live `usage_access == AiHarnessUsageAccess::Allowed`. The service also
  enforces matching owner-principal tenant boundaries, a live runtime recovery
  epoch, and per-scope `(scope_key, dedupe_key)` idempotency (retrying
  concurrent duplicate writes cleanly while refusing conflicting payloads with
  `Conflict`).
- **New direct dependency:** `graphql-orm-ai` now depends directly on `jiff`
  (`0.2`, `std`, `tz-fat`, `tzdb-bundle-always`, pulling `jiff-tzdb`) so IANA
  timezone bucketing is deterministic and self-contained without `chrono`,
  `chrono-tz`, or host OS `/usr/share/zoneinfo` files. Refresh `Cargo.lock`
  when upgrading.

## 0.190.0 to 0.194.0: subscription-wait quarantine isolation

**No action** for existing hosts. No schema or data migration is needed
(`AI_SCHEMA_MODULE_VERSION` remains `0.88.0`).

- `OrmAiSubscriptionWaitService::claim_next` now processes each candidate
  waiter in its own `TransactionMode::StateMachine` transaction instead of
  combining every scanned candidate into a single transaction.
- When quarantining or claiming one waiter fails (for example, because the
  owning session's triage or inbox stream row is corrupted during
  `on_run_terminal(..., RecoveryRequired, ..)` or a transient operational read
  failure occurs), only that waiter's transaction rolls back. On the first
  transition into the rotated failing state, the service records one redacted
  durable audit event (`ai.subscription_wait.claim_quarantine_failed` with
  reason `subscription_wait_quarantine_failed`, or
  `ai.subscription_wait.claim_candidate_failed` with reason
  `subscription_wait_claim_failed`). Repeat failures in the same episode rotate
  `row_version` without inserting additional audit rows, rate-limit
  `tracing::warn!`, and cap per-pass failure rotation writes.
- On unowned `waiting` rows (`claim_owner IS NULL`), `claim_expires_at` now
  acts as a non-drifting failure-rotation timestamp (`now`, never a live claim
  lease) and is cleared on claim, release, quarantine, adoption, or
  cancellation. All waiting and expired-claimed candidates share one unified
  `(updated_at, row_version, id)` ordering, with freshly timed-out waiting rows
  (`expires_at <= now` whose rotation stamp predates `expires_at`) prioritized
  so rotated waiters and timeouts are never starved behind busy queues.
- Successful claim-time quarantine records a durable
  `ai.subscription_wait.claim_quarantined` audit event, and waiters whose
  `claim_generation` reaches `i64::MAX` are quarantined into
  `RecoveryRequired`. Single-worker claim fencing, atomic per-waiter
  quarantine, and closed-epoch refusals are unchanged across SQLite,
  PostgreSQL, and MSSQL.

## 0.189.0 to 0.190.0: session triage and visit tracking

**Action needed** to apply the additive `AiSchemaModule` `0.88.0` migration and
(optionally) install `Arc<dyn AiSessionTriageService>` and schedule
`AiSessionSnoozeWakeupService::wake_expired_snoozes`.
**No action** for existing Rust callers of `AiSessionView`, `AiSessionService`,
or existing data rows (no data migration is needed).

- **Additive schema module `0.88.0`:** apply `AiSchemaModule` `0.88.0` through
  `Database::schema().plan_migration_to_entities` with
  `AiSchemaModule.entities()`. The upgrade adds two tables —
  `graphql_orm_ai_session_triage` and `graphql_orm_ai_session_visits` — and
  their indexes without altering `graphql_orm_ai_sessions` or any existing
  table. Pre-0.88.0 (`0.85.0`) portable backups remain compatible: existing
  sessions start with default unsettled, unpinned, unsnoozed triage state and
  unread status derived from existing session heads. No data backfill is
  required.
- **GraphQL and service wiring (additive):** `AiQueryRoot` adds
  `aiSessionTriage`, `aiSessionsTriage`, and `aiTriageSessions` (returning
  `AiSessionTriagePage` with `entries`, `hasMore`, and `scanTruncated`);
  `AiMutationRoot` adds `settleAiSession`, `unsettleAiSession`, `pinAiSession`,
  `unpinAiSession`, `snoozeAiSession`, `unsnoozeAiSession`,
  `markAiSessionVisited`, and `markAiSessionUnread`. Hosts that want to serve
  these fields install `Arc::new(OrmAiSessionTriageService::new(...)) as
  Arc<dyn AiSessionTriageService>` in the GraphQL schema context and schedule
  `OrmAiSessionTriageService::wake_expired_snoozes` on a background interval so
  elapsed snoozes emit durable `session_snooze_woke` inbox events. Re-approve
  any pinned GraphQL SDL or operation catalog snapshots.
- **Triage listing bounds, pin-key ordering, and batch omission:**
  `aiTriageSessions` drives `pinned: true`, `snoozed: true`, and `settled: true`
  queries directly from `graphql_orm_ai_session_triage` and always merges the
  caller's pinned and currently-snoozed rows into unfiltered/other queries under
  the same `AiAccessPolicy`. Queries that can match sessions without triage rows
  (such as unfiltered or `unread` lists) scan at most
  `AiSessionTriageLimits::maximum_list_scan_sessions` (default `500`) most
  recently active owned sessions in `(last_activity_at DESC, id DESC)` keyset
  order and set `scan_truncated` / `scanTruncated` whenever the recent-session
  or triage-row scan reaches that bound. Default `pin_order_key` values use a
  `~`-prefixed chronological format (`~<20-digit unix timestamp>:<session_id>`)
  so explicit ASCII alphanumeric keys (e.g., `"01"`, `"a"`, `"high"`) sort
  before default-pinned sessions. `aiSessionsTriage` omits nonexistent,
  non-owned, deleted, and policy-denied IDs identically without failing the
  batch.
- **Authorization, transaction serialization, and per-principal isolation:** all
  triage and visit queries and mutations refuse delegated credentials, enforce
  `AiAccessPolicy` plus session ownership/scope checks, and scope state strictly
  to the authenticated `AuthPrincipal` (`principal_kind`, `principal_subject`).
  Marking a session visited or unread never modifies
  `AiSessionRecord.last_activity_at`, `stream_head`, or durable event streams.
  Lifecycle triage hooks run inside the primary operation's
  `TransactionMode::StateMachine` transaction, so under `SERIALIZABLE`
  isolation (such as PostgreSQL), a concurrent `pinAiSession` or
  `settleAiSession` mutation on the same session can produce a retryable
  serialization failure on `sendAiMessage`, run completion/cancellation, retry,
  or `archiveAiSession`; any hook failure rolls back the primary transaction
  atomically without partial writes.

## 0.185.0 to 0.189.0 custody field policy row-independence forwarding

**No action** for existing hosts. `CustodyFieldPolicy` now forwards
`FieldPolicy::is_read_field_row_independent` to the host `FieldPolicy` rather
than inheriting the `false` trait default. No schema or data migration is
needed (`AI_SCHEMA_MODULE_VERSION` is unchanged).

## 0.187.0 harness configuration characters

**Action needed** if a configured executable path, working directory,
argument, or executable version contains U+2028 or U+2029. Rename affected
files or directories and update their configuration paths. Replace either
separator in configured arguments or version strings with permitted text.
This also applies to the executable path and arguments in host-provided
reviewed updater plans and to display-only manual update commands in
host-provided update advisories.

No schema or data migration is needed.

## 0.182.0 to 0.185.0 AI harness list policy filtering and secret-channel docs

**Action needed** if your host implements `AiHarnessControlPlaneAccessPolicy`
or installs `async_graphql::extensions::OpenTelemetry` on a schema composing
credential-bearing AI roots (`setAiProviderCredential`,
`submitAiHarnessAuthCallback`, or `submitAiHarnessAuthCredentials`).
**No action** for other hosts.

- **Per-instance filtering on harness list and pooled queries:**
  `aiHarnesses`, `aiHarnessQuotas`, and `aiHarnessPooledQuota` now treat
  `can_access_harness(..., None, action)` as scope-level permission to invoke
  the list/pooled query, and then call
  `can_access_harness(..., Some(&instance_id), action)` for every returned
  instance, dropping denied rows before validation or pooling. Ensure your
  policy allows `Some(&instance_id)` for each instance a principal may read (a
  policy that previously returned `true` for `None` and `false` for `Some(_)`
  will now receive empty lists and zero-instance pooled summaries).
- **`statusMessage` sign-in-material contract:** `AiHarnessAuthFlowState::validate`
  now calls `AiHarnessAuthFlowState::validate_status_message_contract()`,
  deterministically rejecting `http://`/`https://` URLs and echoes of active
  `interaction` URLs, device `user_code`s, or terminal excerpts in
  `status_message` (mapped to `AI_INVALID_CONFIGURATION` at the GraphQL
  boundary). Drivers must keep all interactive sign-in material strictly inside
  the `ManageAccountAuth`-gated `interaction` field.
- **OpenTelemetry tracing warning for secret inputs:** upstream
  `async_graphql::extensions::OpenTelemetry` records raw `graphql.variables`
  and `graphql.source` on spans at span start before `#[graphql(secret)]`
  redaction. Disable that extension on schemas composing credential-bearing
  roots, or scrub `graphql.variables` and `graphql.source` in your exporter.
  `async-graphql`'s `Logger` and `Tracing` extensions remain safe for
  `#[graphql(secret)]` inputs.

See the [AI harness control plane reference](docs/harness-control-plane.md).
No schema or data migration is needed (`AI_SCHEMA_MODULE_VERSION` remains
`0.85.0`).

## 0.184.0: Legacy approval lookup index planning

**No action** for databases with the plain legacy approval lookup index. Use
the existing live admission and apply flow to replace it with the unique
index. No data migration is needed for this release.

**Action needed** if a host has a covering index or an opaque filtered index
with the legacy lookup index name. ORM planning now reports the conflict
before live admission. Review and reconcile the host index explicitly before
continuing the schema upgrade.

## 0.182.0 to 0.183.0 HTTP provider DNS pinning and connect timeout

**No action.** All changes are additive on top of 0.182.0 unless a deployment
requires a single HTTP connect phase (DNS resolution, TCP connect, and TLS
handshake) to take longer than 60 seconds.

- **Opt-in DNS resolver and address validation (`AiProviderDnsResolver`):**
  install a host-owned resolver via `with_dns_resolver(Arc<dyn AiProviderDnsResolver>)`
  on `OpenAiCompatibleProvider`, `AnthropicProvider`, `OpenAiProvider`,
  `OpenAiFileDeletionService`, `OpenAiStoredResponseDeletionService`,
  `XAiProvider`, `ChatCompletionsProvider`, or `OllamaProvider`. When
  installed, the HTTP connector consults the resolver per new connection and
  dials only the socket addresses returned by the resolver without a second
  system DNS lookup, caps `pool_idle_timeout` at 60 seconds
  (`AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE`), routes `localhost` through
  the resolver instead of the default loopback override, and validates
  IP-literal endpoints through the resolver before every request (bounded by
  the connect timeout, before entity-reference freshness finalization, and
  mapping resolver errors without forwarding free-form text). Idle pooled
  connections may still be reused after an address is revoked until they
  close or expire; withdraw the endpoint in `AiProviderEndpointPolicy` or
  rebuild the adapter to drop pooled connections immediately. Redirects stay
  disabled and proxies stay ignored unless `with_environment_proxy` is called;
  when an environment proxy applies, the resolver checks only the proxy
  hostname (and is not consulted at all if the proxy address is an IP
  literal), while the proxy resolves the target host. Without
  `with_dns_resolver`, default DNS resolution and `localhost` loopback
  pinning are unchanged.
- **Static client-level HTTP connect timeout:** shared HTTP provider clients
  now set `connect_timeout` to
  `min(timeout, AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE)` (60 seconds ceiling)
  while preserving connection pooling.
- **Anthropic credential pre-check parity:** `AnthropicProvider::prepare_dispatch`
  (introduced in 0.181.0) is covered by live-listener regression tests proving
  an empty or whitespace credential is refused before any socket connection is
  opened.

No schema or data migration is needed.

## 0.181.0 to 0.182.0 AI harness control plane Phase 1

**No action** for existing hosts. This release is strictly additive and does
not alter existing provider traits, `ProviderCapabilities`, existing GraphQL
roots, or ORM persistence.

- **Opt-in harness control-plane contracts:** Hosts that want to surface local
  or multi-account AI harness discovery, model/option catalogs, update
  advisories/reviewed updates, redacted account/login flows, or lightweight
  quota snapshots and pooling may implement the new traits
  (`AiHarnessDiscoveryService`, `AiHarnessModelCatalogService`,
  `AiHarnessMaintenanceService`, `AiHarnessAccountService`,
  `AiHarnessQuotaService`), install `Arc<dyn AiHarnessControlPlaneAccessPolicy>`
  in GraphQL schema data, and compose `AiHarnessQueryRoot` and
  `AiHarnessMutationRoot` via `schema_roots!`.
- **Library-enforced fail-closed policy and sign-in material gating:** Every
  resolver on `AiHarnessQueryRoot` and `AiHarnessMutationRoot` enforces
  `AiHarnessControlPlaneAccessPolicy` from the GraphQL schema context before
  invoking any host service, failing closed with `AI_FORBIDDEN` when no policy
  is installed or when access is denied. Live interactive sign-in material
  (`Browser` URLs, `DeviceCode` `user_code`s, `Credentials` prompts, and
  `Terminal` excerpts) is projected from `aiHarnessAuthFlow` only to principals
  authorized for `AiHarnessControlPlaneAction::ManageAccountAuth`; callers with
  `ReadAccountStatus` alone receive status metadata with `interaction = null`.
- **Control-plane tool isolation:** All fields on `AiHarnessQueryRoot` and
  `AiHarnessMutationRoot` are automatically included in
  `ai_control_plane_root_fields()` and refused to model-invoked tools.
- **Credential custody and URL bounds:** Secret GraphQL inputs
  (`callbackPayload` and credential `value` fields) are marked
  `#[graphql(secret)]` and omit `Debug`/`Clone` so GraphQL logging extensions
  emit `<secret>`. Interactive browser URLs accept only `https://` or exact
  loopback `http://` (`127.0.0.1`, `[::1]`, `localhost`) without userinfo;
  device-code verification URLs accept `https://` only; raw credentials and
  callback codes are never stored in the ORM database. Quota
  `credential_fingerprint` values require a 64-character lowercase hex SHA-256
  digest.

No schema or data migration is needed (`AI_SCHEMA_MODULE_VERSION` remains
`0.85.0`).

## 0.180.0 to 0.181.0 disclosure, provider, and harness hardening

**Action needed** if a host supplies altered `AiDisclosureSchema` instances,
resolves empty or whitespace-only provider credentials, dispatches resolved
entity references over HTTP after more than 60 seconds, passes control or
Unicode format characters in `AiLocalHarnessRegistration` paths, fixed
arguments, or executable versions, passes non-UTF-8 harness paths, or matches
on the Anthropic dispatch outcome for invalid requests.

- **Disclosure schema validation:** `AiToolCatalog` registration and execution
  now call `AiDisclosureSchema::validate()` (recomputing the canonical SHA-256
  fingerprint and validating recursive shape invariants) in addition to matching
  fingerprint strings. Existing unmodified schemas built via
  `AiDisclosureSchema::new` continue to work with unchanged fingerprints.
- **Provider credentials:** Anthropic `x-api-key` headers are marked sensitive
  so debug/tracing formatters redact them. Anthropic, OpenAI, xAI,
  OpenAI-compatible, and Chat Completions adapters now reject empty or
  whitespace-only resolved secrets (and invalid header bytes) with
  `ProviderError::InvalidConfiguration` before HTTP dispatch (including in
  `prepare_dispatch`).
- **HTTP entity-reference freshness:** OpenAI (streaming and background),
  xAI, OpenAI-compatible, Anthropic, Chat Completions, and Ollama adapters now
  enforce `ModelDispatchReferences::write_deadline` before encoding and again
  immediately before HTTP dispatch using
  `AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE` (60 seconds) by default. Stale
  resolutions degrade to unavailable markers, matching the local-process
  adapters. Call `with_entity_reference_delivery_age(duration)` on an HTTP
  adapter to tighten the bound.
- **Local harness registration fields:** `AiLocalHarnessRegistration::new` now
  rejects any ASCII or Unicode control character (including `\r` and `\n`) and
  any Unicode format character (General Category `Cf`, including bidirectional
  controls and zero-width format characters) in `executable`,
  `working_directory`, fixed arguments, and `executable_version` with
  `ProviderError::InvalidConfiguration`. `executable` and `working_directory`
  must also be valid UTF-8.
- **Anthropic dispatch outcome:** an invalid request or credential is refused
  in `prepare_dispatch`, so `dispatch()` reports `RejectedBeforeDispatch`
  instead of `FailedAfterPossibleDispatch`, as OpenAI and Chat Completions
  already do.

No schema or data migration is needed.

## 0.179.0 to 0.180.0 Rust 1.99 Clippy and package contents

**No action.** ORM-backed operations retain their existing error types.
The Cargo package excludes repository agent tooling. No data migration is needed.

## 0.178.0 to 0.179.0 provider activity exports

**No action.** Existing provider activity imports and feature selections
continue to work. No schema or data migration is needed. To run the four
provider activity tests directly, use
`cargo test -p graphql-orm-ai --test provider_activity`.

## 0.177.0 to 0.178.0 mixed-backend test fixtures

**No action.** The test and benchmark fixtures select their ORM backends
explicitly. Continue selecting one AI persistence backend. No schema or data
migration is needed.

## 0.176.0 to 0.177.0 usage exports

**No action.** Usage imports, feature selections, access behavior, and test
selectors are unchanged. No schema or data migration is needed.

## 0.175.0 to 0.176.0 durable epoch rotation test

**No action.** Only the durable backend parity test changes. No schema or data
migration is needed.

## 0.174.0 to 0.175.0 pricing and rule principal kinds

**No action.** Pricing and rule writes use the shared principal-kind formatter
with the same stored values and authorization checks. No schema or data
migration is needed.

## 0.173.0 to 0.174.0 ORM inbox pruning

**No action.** The inbox pruning service and limits retain their existing API
and behavior. The ORM read-bounds and egress audit unit-test selectors still
work. No schema or data migration is needed.

## 0.172.0 to 0.173.0 telemetry and live delta exports

**No action.** Existing telemetry and live delta imports, feature selections,
and behavior are unchanged. No schema or data migration is needed.

## 0.172.0 owner cancellation test

**No action.** The owner-cancellation test now synchronizes with the provider
future. Host APIs and behavior stay the same. No schema or data migration is
needed.

## 0.170.0 to 0.171.0 workspace lints

**No action.** Workspace lint inheritance applies during repository builds.
No schema or data migration is needed.

## 0.169.0 to 0.170.0 live provider deltas

**No action.** The live delta coalescer and persistence sink retain their
existing API, ordering, and batching behavior. No schema or data migration
is needed.

## 0.168.0 to 0.169.0 operational telemetry

**No action.** Existing telemetry imports and sinks continue to work with the
same event schema. No schema or data migration is needed.

## 0.167.0 to 0.168.0 subscription wait allowlists

**No action** for hosts that already use registered capability fingerprints
to allow direct subscription waits, or have no fingerprint allowlist.
No schema or data migration is needed.

**Action needed** if you relied on the old refusal to block a direct
subscription. Remove its capability fingerprint from the applicable
allowlists before upgrading. If you used a compiled descriptor fingerprint
to allow a wait, review the intended access before replacing it with the
registered capability fingerprint, which applies across plans.

## 0.166.0 to 0.167.0 approved generated mutations

**No action** for hosts using `OrmAiConsequentialToolCallService`. Existing
pending and approved-but-unconsumed approvals already store the canonical
plan hash and can proceed in place if they still pass the normal expiry,
fencing, and authorization checks. No schema or data migration is needed.
Runs already in `RecoveryRequired` remain closed for operator reconciliation.
Their consumed approvals cannot be replayed.

**Action needed** for hosts that construct their own `AiApprovalBinding` for
`AiRuntime::execute_approved_prepared_mutation`. Set `argument_hash` to
`prepared.argument_hash()`. A custom approval that used a digest of the
compiled variables needs a fresh binding and approval before execution.

The argument hash is the lowercase hex SHA-256 of the entire closed provider
plan as compact `serde_json`, with object keys sorted recursively and array
order preserved. Both approval and execution use that digest. Execution
checks the protected plan digest before recompiling the GraphQL document and
variables. The one-shot approval hashes the serialized `AiApprovalBinding`
with resource preconditions sorted. That envelope includes this digest, the
generated capability fingerprint, the exact compiled operation contract, the
tool call, session, scope, principal reference fingerprint, delegated actor
and grant reference, policy version, authorization state, and preview hash.
The principal fingerprint is SHA-256 of the serialized `PrincipalReference`.

## 0.165.0 to 0.166.0

**No action** for the AI schema or stored data. The legacy approval-index
upgrade still admits the original plain index and refuses a filtered index.
If you prepared a migration plan against an existing SQLite or PostgreSQL
database, follow the [ORM migration guidance](../../MIGRATION.md#02240-to-02250-opaque-partial-index-predicates)
and replan against the live database.

## 0.164.0 to 0.165.0: authority-aware host field decisions

**No action** unless the host `FieldPolicy` overrides
`can_read_repository_field_with_authority` or
`can_write_repository_field_with_authority` (new in ORM 0.224.0). Those
overrides now also decide the host-owned fields this crate reads and writes
through its internal handle: fields of host entities, and any field that
declares a policy key. A policy that refuses calls without an authority there
must admit the access this crate presents, or keep allowing those fields.
The crate's own key-less fields are still answered by the crate.

## 0.163.0 to 0.164.0

The ORM now supplies the seek predicate for SQL Server run-state filters
(#867). The SQL text changes for all opted-in exact comparisons. Review plan
guides and Query Store forced plans for those queries. **Action needed** if a
live column has drifted. Check the live column types, especially for
`VARCHAR` columns declared as `NVARCHAR`, and review the affected read
policies. See the [ORM migration](../../MIGRATION.md#02220-to-02230-sql-server-exact-string-filter-seeks).
This update requires no additional schema or data migration. Hosts still
running a pre-0.158.0 schema should follow the upgrade below to install the
run candidate indexes.

## 0.162.0 to 0.163.0 skill schemas and provider endpoints

**Action needed** when host code matches `ProviderError::InvalidConfiguration`
from adapter construction, or when `provider_profile_endpoint_issues` lists
profiles. No schema or data migration.

- **Skill schemas (#816).** Stored published versions outside the depth or
  regular-expression bounds remain readable and usable through normal skill
  resolution. `AiResolvedSkill::has_legacy_schema` marks those versions as
  legacy. Operators with `AiSkillAction::ManageSkill` in the exact scope can
  call `OrmAiSkillCatalogService::legacy_skill_schemas` to audit each skill's
  published history, including superseded versions. It returns only version IDs and
  SHA-256 digests of the canonical stored schema envelopes. To replace a
  legacy version, publish a new version with schemas that satisfy the limits
  of 32 JSON nesting levels and 256 UTF-8 bytes per regular expression.
- **Provider endpoints (#817).** Profile creates and edits require a root
  URL for Ollama and a non-root path of at most 2,048 bytes for OpenAI-compatible
  Responses and Chat Completions. The limit applies to the normalized URL
  path. Native profile endpoints remain deployment-fixed. A deployment
  override for Anthropic uses the exact-endpoint path contract at adapter
  initialization. Existing profiles still load. Use
  `OrmAiConfigurationService::provider_profile_endpoint_issues` with
  provider-profile read authority to list profile IDs and content-free
  reasons for a scope, including missing or malformed stored endpoints.
  Listed profiles already failed adapter initialization before this release.
  Adapter path failures now return `ProviderError::InvalidEndpointPath`
  instead of `InvalidConfiguration`. Any edit to a grandfathered profile,
  including a display-name-only edit, fails until its URL is corrected.
  Profile saves that fail the path contract return
  `AiError::InvalidProviderEndpointPath` (`AI_INVALID_PROVIDER_ENDPOINT_PATH`
  in GraphQL).

## 0.161.0 to 0.162.0 capability catalogue compilation

**No action.** Capability fingerprints, provider definitions, describe output
and existing bindings stay unchanged. No AI schema module or data migration
is needed.

## 0.160.0 to 0.161.0

**No action.** AI 0.161.0 uses ORM 0.215.0. The change adapts one SQL Server
internal call to the ORM's string-filter renderer and has no AI schema, data or
public API migration. See the
[workspace migration](../../MIGRATION.md#02140-to-02150-sql-server-parameter-types-and-column-identifiers).

## 0.159.0 to 0.160.0

**Action needed.** Move direct Auth dependencies to the published `v0.27.0`
Git tag in the same upgrade and refresh the host lockfile. AI's principal and
assurance APIs use types from that source. `RecentMfaPolicy` struct literals
must now set `required_amr` and `required_context`. Auth denies accepted MFA
with no recorded method. AI continues to refuse delegated credentials for
durable work and rehydrates current authority at execution checkpoints.

AI 0.160.0 uses ORM 0.214.0. There is no AI schema or AI data migration for this
update. See the [workspace migration](../../MIGRATION.md#02130-to-02140-agql-auth-v0270)
for Auth store and token changes.

## 0.158.0 to 0.159.0

**No action.** Resolved reference delivery to Codex app-server requires a
registration opt-in and a process implementation that passes the dispatch to
the protocol actor's consuming write. Existing process implementations keep
receiving markers. The actor filters echoed `userMessage` items and sets
existing thread `preview` values to the empty string for every host,
regardless of opt-in. Hosts that display these previews will receive empty
strings. No data migration is needed. See
[per-message entity references](docs/entity-references.md#adapters-for-a-local-process).

## 0.157.0 to 0.158.0

**Action needed** on SQL Server. Generate the external schema plan for
`AiSchemaModule` 0.85.0 through `Database::schema().plan_migration_to_entities`
with `AiSchemaModule.entities()`. Review the change to
`dbo.graphql_orm_ai_runs.state` from `NVARCHAR(MAX)` to
`NVARCHAR(450) COLLATE Latin1_General_100_BIN2` and creation of the
`idx_graphql_orm_ai_runs_claim_candidates` and
`idx_graphql_orm_ai_runs_recovery_candidates` indexes.

Plan a maintenance window and quiesce writers. The `ALTER COLUMN` rewrites the
run table under an exclusive schema modification lock. User-created statistics
on `state` block the ALTER. Drop them after the preflight and before the ALTER,
inside the same transaction. A blocked ALTER rolls back the transaction,
including any drops already performed.

Replace the indicated comment with the reviewed plan statements. Run the whole
batch on one connection.

The check counts UTF-16 bytes, including trailing spaces and both code units
of a supplementary character. SQL Server can silently trim trailing spaces
when narrowing this column, even with `ANSI_WARNINGS ON`.

```sql
SET XACT_ABORT ON;
BEGIN TRANSACTION;

IF EXISTS (
    SELECT 1
    FROM [dbo].[graphql_orm_ai_runs] WITH (TABLOCKX, HOLDLOCK)
    WHERE DATALENGTH([state]) > 900
)
    THROW 50000, N'Cannot narrow graphql_orm_ai_runs.state to NVARCHAR(450): a stored value exceeds 900 bytes.', 1;

-- Insert the reviewed plan statements here, including any required DROP STATISTICS before ALTER COLUMN.
COMMIT;
```

No valid run state is that long. Repair or quarantine the corrupt rows before
retrying the upgrade. The migration keeps values within the bound exactly as
stored.

**Action needed** on SQLite, PostgreSQL, and SQL Server. Drain active workers
before opening the new schema-module epoch. Leases granted under the previous
epoch no longer authorize work after the successor epoch opens. SQLite and
PostgreSQL require no schema or data migration.

## 0.156.0 to 0.157.0

**Action needed** when upgrading a store that still has the pre-0.83
`idx_graphql_orm_ai_approvals_tool_call_id` lookup index. Quiesce writers
and other migrations. Re-plan against the live store using a schema-owner
connection with visibility of every affected row, then admit and apply the
same plan. On SQLite and PostgreSQL:

```rust,ignore
let module = AiSchemaModule;
let plan = database
    .schema()
    .plan_migration_to_entities(upgrade_version, "AI schema upgrade", module.entities())
    .await?;
let options = module
    .admit_index_replacements_with_live_schema(&database, &plan, ApplyOptions::default())
    .await?;
database.schema().apply_migration(&plan, options).await?;
```

The experimental SQL Server schema profile from before 0.83.0 generated the
same lookup index. Apply reviewed SQL Server DDL with your external
transactional migration tool. Keep writes and other schema changes quiesced
until it commits. Choose either sequence:

1. To admit the approval upgrade on its own, plan against the live store
   with only the `[graphql_orm_ai_approvals]` table as the target entity.
   Select it by `table_name` from `AiSchemaModule::entities()` and pass that
   one-element slice to `plan_migration_to_entities`. Review the plan, call
   `admit_index_replacements_with_live_schema` with default
   options, and require `options.allow_destructive` before applying that
   plan's statements in one transaction. Plan and review the remaining AI
   schema changes separately.
2. To upgrade the full module together, plan against all
   `AiSchemaModule::entities()`. Legacy SQL Server stores can also require
   destructive index replacements introduced in module 0.84.0, so the
   approval admission helper can leave `allow_destructive` unset. Review
   every destructive step, then run
   `database.schema().preflight_unique_indexes(&plan).await?` on the full
   reviewed plan. After it succeeds, explicitly authorize destructive
   application (`allow_destructive: true` for an
   `ApplyOptions`-based gate) and apply the same plan's statements in one
   external transaction.

If the check returns `UniqueIndexDuplicates`, use the table and columns in
the error to inspect the conflicting rows. Resolve them according to your
approval retention rules, then plan and check again. The upgrade preserves
existing approvals and requires no data backfill. AI schema module remains
`0.84.0`.

## 0.155.0 to 0.156.0: capability model-context benchmark

**No action.** Upgrade together with AI tool profiles 0.28.0. Broker
definitions, provider-session bindings, capability, index and index-set
fingerprints, model-facing results, GraphQL SDL and the AI schema module are
unchanged, so no retained session rebinds and no data migration is needed.
Broker calls on a host that supplies one index through
`AiCurrentCapabilityIndex` cost the same at any index size, and describe and
`describe_type` are faster for wide entities. To measure a deployment's own
shape, run the
[model-context benchmark](docs/capability-discovery-and-execution.md#model-context-benchmark).

## 0.154.0 to 0.155.0

**No action.** The exported AI roots now implement `GraphqlRootFieldNames`,
so existing `schema_roots!` declarations can compose them directly with their
configured field names. No data migration is needed.

## 0.153.0 to 0.154.0

**Action needed.** When adopting SQL Server, install the ORM restore marker with
the schema owner, then generate the external schema plan for `AiSchemaModule`
0.84.0 with `Database::schema().plan_migration_to_entities` and
`AiSchemaModule.entities()`. Review and apply the statements with your own
migration tooling. Use a verified TLS connection and an explicitly writable
runtime pool. Rehearse readiness and restore on an owned copy. If a schema-only
deployment already created the AI tables, replace the nullable provider response
UNIQUE constraint and the message client-ID index with the planned filtered
indexes. Apply the planned BIN2 collation to generated string keys, dropping
and recreating dependent indexes as needed before enabling writers. Install
the append-only triggers before enabling writers. Existing responses keep
their values. Nonempty session activity lists return a configuration error on
SQL Server. Session point reads and durable subscription replay are available.
See the
[SQL Server capability matrix](docs/backend-capability-matrix.md#sql-server-deployment).

**No action.** For SQLite and PostgreSQL, the module version advances
to 0.84.0 without a physical schema or data migration on these backends.

**Action needed.** On SQLite, PostgreSQL, and SQL Server, quiesce new claims
and drain current runs before reopening on the upgraded module. The
successor epoch invalidates leases from the previous module. Let ordinary
lease recovery classify any work that did not drain.

## 0.152.0 to 0.153.0

**Action needed** for direct checkpoint adoption callers. Start each claimed
lease before adopting a completed tool batch. Pass the latest lease proof and
handle a conflict if it expires, is cancelled, or is superseded during adoption.
Consumption also refuses a lease that expires while waiting for the transaction.

**Action needed** for hosts using context compaction. Register the adapter
with `AiRuntimeBuilder::provider_with_compaction_admission`, supplying its
exact stable profile ID and the host's execution selection resolver. Implement
its `compaction_provider` method to return the exact adapter instance from the
host's approved route registration. Install
`OrmAiRunExecutionSelectionReader` on the executor with
`with_context_compaction_selection_reader`. Use
`AiPreparedContextCompaction::provider_profile_id()` and the prepared source
list in the model-inference manifest. Use the prepared request's pinned
reasoning effort for the reservation. Re-admission must authorize that exact
provider, profile, model and effort at dispatch. The approved and registered
adapters must be the same instance. The runtime verifies the live lease again
after re-admission. Give an unrelated replacement adapter a different profile ID.

**Action needed** for legacy sessions using compaction. Pin a verified
execution selection where the retained evidence supports it. Start a new chat
when there is insufficient evidence to pin the existing session.

Restore collection checks the candidate payload size before loading each page
and charges the decoded rows to the aggregate budget. With residual row policy,
it checks all candidates through the scan ceiling and look-ahead or exhaustion. No persistent schema,
GraphQL SDL, or data migration is needed.

## 0.151.2 to 0.152.0: opt-in entity references on local-process adapters

No public signature changed, and there is no GraphQL SDL, persistent schema,
AI schema module or data migration change.

**Nothing changes on upgrade.** The local-harness, Grok ACP and Codex
app-server adapters keep sending the unavailable marker for every entity
reference, including in a deployment that already has an
`AiEntityReferenceRegistry` installed.

**Action needed to adopt:** a host that wants a local process to receive what
a reference resolved to opts in on that provider's registration:

```rust
let harness = AiLocalHarnessRegistration::new(/* ... */)?
    .with_resolved_entity_reference_delivery(Duration::from_secs(10))?;
let grok = AiGrokAcpRegistration::new(/* ... */)?
    .with_resolved_entity_reference_delivery(Duration::from_secs(20))?;
```

Decide these before opting in:

1. **What the process retains.** Data written to a local process is outside
   the crate, and revoking access later does not remove it.
   - Grok keeps the session, including reference data a prompt sent, in its
     retained session files, and later turns of that session continue from
     it. The data stays until the session is deleted
     (`AiGrokAcpDeletionService`, or session retention). Size your retention
     for that.
   - A harness process is launched per request, but anything the harness
     executable logs or writes in its sandbox holds the data until the host
     removes it. Check the harness's logging and the sandbox's lifetime.
2. **The freshness bound.** The argument is the longest time allowed from the
   start of resolution to the moment the one write that carries the data may
   begin, at most 60 seconds (`AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE`). It
   covers the host hook, launch admission, process launch, Grok session
   resume and frame encoding. Set it a little above the provider's normal
   start-up time.
   - The revocation window is therefore: up to `maximum_age` before a
     resolved write begins; a write already in progress may complete.
   - A resolution older than the bound when its write would start is sent as
     markers, so a bound that is too small shows up as markers, not as
     errors.
   - A resolved write that started and has not completed when the bound
     passes is stopped and fails the turn. The crate never writes to that
     process again and has it killed without a graceful close.
   - Hosts that implement `AiLocalHarnessProcess` or `AiGrokAcpWireTransport`
     must meet the added contract: after a write future is dropped, bytes the
     process has not yet received are discarded, never flushed later, and
     `Drop` kills without a graceful close.
3. **Egress.** Resolved reference data is one more data source of the
   request. The sealed egress estimate and budget of a plan already reserve
   the bytes a handle may resolve to; the disclosure decision for the local
   destination is the host's.

The opt-in is not part of a registration identity or session fingerprint.
Adding or removing it does not rebind sessions.

Host-written process code keeps receiving the marker, even with the opt-in,
until it takes the dispatch value:

- `AiLocalHarnessDriver` has a new defaulted method `stream_dispatch`. A
  driver that wants resolved data overrides it, serializes each JSON input
  block through `ModelDispatchReferences::wire_json` into its one write to the
  process, honours `ModelDispatchReferences::write_deadline`, and drops the
  dispatch value.
- `AiGrokAcpRunProcess` has a new defaulted method `prompt_dispatch`. A
  process that wants resolved data overrides it, calls
  `AiGrokAcpPromptInput::into_wire_text` immediately before its one
  `session/prompt` write, and abandons the write at the returned deadline.

Not available:

- The Codex app-server adapter has no opt-in and sends the marker. Resolved
  delivery there needs a breaking signature change, tracked in #828.
- The direct runtime dispatch methods (`AiRuntime::dispatch_provider`,
  `stream_provider`, their dynamic-tool variants,
  `submit_provider_background`) are unchanged and send the marker
  permanently.
## 0.151.2 skill content protection diagnostics

**No action.** Skill protection diagnostics have a stable debug event target
of `graphql_orm_ai::orm_skills` and a fixed message of
`AI skill content protection failed`. The stable `code` values are
`key_unavailable`, `validation_failed` and `unsupported`. Each event contains
only that fixed message and code. The service still returns the same public
errors. Stored skill versions continue to use the existing read validation,
including versions published before the new-schema depth and pattern bounds.
The proposal registry now reuses its validators. Malformed registered
schemas still fail when a proposal is validated. No schema or data migration
is needed.

## 0.151.0 to 0.151.1: lint and documentation lanes

AI 0.151.0 to 0.151.1. **No action.** A test-only re-export and its dead-code
allowances are compiled only with the `sqlite` feature, and one intra-doc link
that did not resolve in SQL Server builds is plain text. No Rust API, GraphQL
SDL, configuration, authorization, persistence or runtime change, and no data
migration is needed.

## 0.150.2 to 0.151.0: breaking release

AI 0.150.2 to 0.151.0. **Action needed.** This is the AI part of the single
breaking release. Upgrade it together with ORM/macros 0.187.0, operation
catalogue 0.10.0 and AI tool profiles 0.27.0; the ORM, catalogue and router
steps are in the root
[migration guide](../../MIGRATION.md#01860-to-01870-breaking-release). No GraphQL
SDL change. Do the steps in this order.

### 1. Migrate: AI schema module `0.83.0`

**Action needed.** Apply AI schema module `0.83.0` before starting workers.

- It adds three unique indexes to module `0.82.0` (AI 0.147.0, the
  `graphql_orm_ai_stored_provider_responses` table): approvals `tool_call_id`,
  run attempts `(run_id, lease_generation)` and context checkpoints
  `(session_id, through_sequence)`. From a store at `0.81.0` or earlier it
  adds the table and the indexes together. No data backfill.
- If existing rows repeat one of those keys, the apply returns
  `UniqueIndexDuplicates` before any DDL and changes nothing. Remove the
  repeated rows and apply the same plan again; see the root guide for how to
  find them.
- **Action needed** for hosts upgrading an AI store whose webhook-receipt
  table still has a legacy index: the single-column `provider_kind` index from
  before `provider_kind` joined the receipt primary key, or module 0.72.0's
  composite index under its full name or the 63-byte name PostgreSQL stored.
  The upgrade plan drops that index and creates the current composite index.
  The ORM now classifies every index drop as `Destructive`, so
  `apply_migration(&plan, ApplyOptions::default())` refuses it. Apply the plan
  with the options the module returns:

  ```rust,ignore
  let options = AiSchemaModule.admit_index_replacements(&plan, ApplyOptions::default());
  database.schema().apply_migration(&plan, options).await?;
  ```

  The returned options admit destructive steps only when every one is such a
  known index replacement and the plan creates the replacement. If your
  composed plan also contains host-owned destructive steps, the options are
  unchanged and the plan stays refused: review those steps and apply with
  `allow_destructive: true` yourself.
  `admit_index_replacements` matches a dropped index by table and name only,
  without checking that the live index is non-unique. If your host created
  its own index under one of those names, review the plan before applying it.
  Stores created on a current module see no index replacement.

### 2. Build and code

- **Naming. Action needed** only if you enabled `graphql-case-pascal`. Remove
  the feature and set `GRAPHQL_ORM_AI_CASE=PascalCase` together with
  `GRAPHQL_ORM_RESOLVER_CASE`, `GRAPHQL_ORM_ARGUMENT_CASE` and
  `GRAPHQL_ORM_FIELD_CASE` set to `PascalCase`, usually in the host
  workspace's `.cargo/config.toml` `[env]`. The names are unchanged.
- **Session binding accessors. Action needed.**
  `capability_index_fingerprint()` and `capability_index_set_fingerprint()`
  on `AiProviderCapabilitySessionBinding` return `Option<&str>` (`None` for a
  fixed broker). `capability_broker_definitions()` takes no argument and is
  infallible.
- **Broker version 2 types. Action needed.** Match
  `AiCapabilityBrokerOperation::DescribeType` and
  `AiCapabilityKind::GeneratedEntity` (and
  `AiCapabilityOperationShape::Entity`) in exhaustive matches. Struct
  literals of `AiCapabilityBrokerAmplification` need `describe_type_calls`.
  A host that renders describe itself replaces `with_plan_schema` or
  `with_shared_type_plan_schema` with `with_operation_signatures`, one
  summary per `AiCapabilityDescription::operations()` entry, and dispatches
  `describe_type` through `dispatch_describe_type` and
  `AiCapabilityTypeRequest::render`. `OrmAiApplicationToolCallService` does
  both.
- **Approval limits. Action needed** if you construct
  `AiApprovalServiceLimits` with a lifetime above 7 days
  (`AI_APPROVAL_LIFETIME_CEILING`): construction now fails with
  `AiError::InvalidConfiguration`. The default stays 24 hours.

### 3. Defaults and policy

1. **Host policy. Action needed.** `AiCapabilityAuthorityPolicy` now decides
   `AiCapabilityKind::GeneratedEntity` entries as well as each root's
   `GeneratedQuery` entry, in every mode:
   - fixed-broker discover sends each matching entity followed by its grouped
     roots in one `authorize_discovery` batch. The entity is returned only
     with the roots admitted, lists only those, and is ranked on its own
     metadata and those roots alone; with none admitted it is not listed;
   - describe asks about the entity and each root, and lists only admitted
     roots; `describe_type` and execute ask about the entity and the chosen
     root again;
   - client-deferred discovery ranks roots one by one and sends each root's
     entity before its first root; a root is returned, loaded and executed
     only while both are admitted.

   A policy that allows only listed root IDs therefore refuses everything
   until it also decides the entity entry (for example from
   `entry.operations`). A host `authorize_discovery` override must answer
   for the mixed batch, one decision per entry in order. A root the policy
   denies is never listed, never affects ranking, and cannot be described or
   executed.
2. **Delivery default. Action needed** to keep native deferred loading.
   Above the eager limits, a provider that supports both `ProviderDeferred`
   and `FixedBroker` now gets `FixedBroker`. Set
   `prefer_fixed_broker_for_large_surfaces: false` or call
   `AiCapabilityDeliveryLimits::with_provider_deferred_for_large_surfaces()`
   to keep your previous mode and binding. A stored configuration without
   the field now reads as `true`. Changing the mode rebinds retained
   sessions, so decide before the upgrade's single rebind.
3. **Approvals. Action needed.** An approval of a `HighImpact` tool call
   always requires recent MFA, including approvals already pending; make sure
   every approver can satisfy your `RecentMfaPolicy`.

**No action:** keyset windows the runtime reads for itself (message and list
windows, bootstraps, retention and cleanup scans, the stored-response cleanup
batch) are read completely, in pages within the database's maximum page
limit, now that the ORM refuses oversized host keyset pages. Runtime live key
inputs compile under the ORM's default string identities and the opt-in
legacy `Int` identities.

### 4. Rebind, re-approve and handle the new codes

| What | Effect |
| --- | --- |
| Fixed broker definitions | Four instead of three; every fingerprint changes once (broker version 2). |
| `FixedBroker` session binding | Changes once (it hashes the broker version). Nothing else is added to it: catalogue and schema changes still keep the session. |
| `EagerExact`, `ProviderDeferred`, `ClientDeferred` bindings | They hash the index-set fingerprint, which the tool-profiles index version 3 changes. This is the same single rebind the fingerprint change (#683) already causes. |
| Generated query capability fingerprints | Change once with the operation fingerprint algorithm (#683); broker version 2 does not change them again. |
| Loaded references, discovery cache | Process-local; a selection from before the upgrade is `selection_stale`. |
| Approvals | Unaffected by broker version 2: mutations do not join the broker. Approvals bound to an old generated-operation tool fingerprint are stale for #683; see step 2. |


1. **Rebind once. Action needed.** Regenerate tool manifests and capability
   indexes; every generated-operation fingerprint changed. Deploy, and let
   each retained provider session go through cleanup-and-rebind. Admit the
   four new broker definition fingerprints wherever you list them by value
   (hierarchical rule policy). A session stored under a version 1 binding
   fingerprint matches no version 2 binding, so the provider-session fence
   refuses to resume it; the Grok registration check also refuses a tool set
   that carries the three version 1 definitions. After the rebind, a
   fixed-broker session keeps its binding across schema and catalogue
   changes.
2. **Re-approve. Action needed.** Approvals bound to an old tool fingerprint
   cannot be consumed; request them again.
3. **Codes. Action needed** if you read tool failure codes. Treat
   `selection_stale` like `capability_stale` (retry after discovering and
   describing again), and expect `capability_stale` where a drifted broker
   execute used to report `authorization_denied`. Handle the new
   `invalid_arguments` corrections for an unknown operation
   (`AI_CAPABILITY_OPERATION_INVALID`) or type (`AI_CAPABILITY_TYPE_UNKNOWN`).
4. **Prompts and tests. Action needed** if model guidance names
   `planSchema`. Describe results no longer carry it unless
   `with_inline_describe_schema` is set; name signatures and `describe_type`
   instead.

## 0.150.1 to 0.150.2: install documentation

**No action.** The README now shows how to select a reviewed Git revision.
No data migration is needed.

## 0.150.0 to 0.150.1

**No action.** Test-owned PostgreSQL containers are memory-capped. The library,
durable state, schema and approvals are unchanged.

## 0.149.0 to 0.150.0

**No action**. Registered tools reuse their compiled argument validators.
Durable state values, the schema module, and existing fingerprints and
approvals are unchanged. No data migration is needed.

## 0.148.0 to 0.149.0: output-limit stops and the bootstrap tool-call window

No data migration is needed. GraphQL SDL and AI schema module `0.82.0` are
unchanged.

- **OpenAI Responses and Ollama output-limit stops. No action.** An OpenAI,
  xAI or OpenAI-compatible stream that ended with `response.incomplete` for
  `max_output_tokens` used to fail the turn with no usage after the tokens
  were spent. An Ollama `done_reason = "length"` completed silently as if the
  answer were whole. Both now complete with exact usage and a visible notice
  that the answer may be incomplete, as Anthropic and chat completions do
  since 0.147.0. A tool request in such a turn is never run. Clients that
  render assistant text show the notice as part of the answer. Tool-call
  events from these adapters now arrive when the response finishes rather
  than as they stream; only their timing changes. See
  [OpenAI output-limit stops](docs/read-only-tool-loop.md#openai-output-limit-stops)
  and [Ollama](docs/ollama.md#supported-contract).
- **Stored responses. No action.** With `store_responses = true`, the
  response of an output-limit stop is now recorded in the stored-response
  ledger and deleted with its session, like any returned turn. It is never
  used as a continuation.
- **Conversation bootstrap. No action.** The tool-call window now holds up to
  the requested `tool_call_limit` (at most 500) whatever the database's page
  maximum, read in pages no larger than that maximum. A bootstrap of a
  conversation with more tool calls than the page maximum no longer reports
  `reset_required` unless the selected runs hold more calls than requested.
  A client that reloaded on that flag reloads less often; one that asked for a
  large window receives more tool calls than before. See
  [capability discovery and execution](docs/capability-discovery-and-execution.md).

## 0.148.0

**Action needed:** build with Rust 1.97.1 or newer. No data migration is needed.

## 0.146.0 to 0.147.0: lease grace, provider stops and stored-response deletion

Apply AI schema module `0.82.0` before starting workers. It adds one table,
`graphql_orm_ai_stored_provider_responses`, and needs no data backfill.
GraphQL SDL is unchanged.

- **Lease recovery grace. Action needed** only for hosts that rely on a run
  being recovered as soon as its lease expires. `AiRunServiceLimits::new` now
  applies a clock-skew grace of a quarter of the lease TTL in whole seconds,
  at most 30 seconds, so recovery of a dead lease is delayed by that much.
  Call `with_lease_recovery_grace(Duration::ZERO)` to keep the previous
  timing, or another value up to the lease TTL. Hosts that already set a grace
  keep it. See [lease clocks](docs/worker-provider-turn.md#lease-clocks).
- **Stored responses. Action needed** for hosts with
  `OpenAiProviderConfig::store_responses = true` that want stored responses
  deleted. Bind `OpenAiStoredResponseDeletionService` to the storing profile
  with `with_provider_profile_id`, install it with
  `OrmAiSessionRetentionService::with_stored_response_deletion_service`, and
  schedule `delete_stored_provider_responses` next to the retention pass. Then
  watch `AiStoredResponseCleanupReport::unconfirmed` and the
  `cleanup_unconfirmed` ledger rows for operator follow-up. Without a
  deletion boundary nothing is deleted, as before. A deleting session is now
  finalized only after retention has released its retained responses to the
  ledger, which the same pass does. Responses stored before the upgrade are
  not in the ledger; delete them by identifier with
  `OpenAiStoredResponseDeletionService::delete_and_confirm_absent` if needed.
  See [stored provider responses](docs/session-retention.md#stored-provider-responses).
- **Custom run control. Action needed** only for hosts that implement
  `AiAgentRunControl` themselves instead of using `OrmAiRunService`. The new
  provided method `record_retained_provider_response` defaults to recording
  nothing, so stored responses of turns that fail after returning are not
  tracked; delegate it to `OrmAiRunService` to track them. Checkpoints, final
  outputs and background completions still record.
- **Provider-file 404. No action.** A 404 to an OpenAI file `DELETE` no longer
  proves absence after the recorded provider expiry. An artifact whose file
  is really gone now retries and ends `cleanup_unconfirmed` instead of being
  confirmed; follow up as for any unconfirmed artifact
  ([unconfirmed provider-file cleanup](docs/attachments.md#unconfirmed-provider-file-cleanup)).
- **Anthropic and chat-completions stops. No action.** Turns that ended at the
  output limit, a full context window or a pause (Anthropic) or with `length`
  (chat completions) used to fail after the tokens were spent. They now
  complete with exact usage and a visible notice that the answer may be
  incomplete, and a cut-off tool request is never run. Clients that render
  assistant text show the notice as part of the answer.
- **Model echo. No action.** Anthropic, OpenAI Responses (including xAI and
  OpenAI-compatible routes) and chat completions accept a response naming a
  dated snapshot of the requested model. Budgets, pricing and usage stay keyed
  by the requested identifier, so price an alias at the rate of the snapshot
  it resolves to. An `AnthropicProvider::with_model_snapshot` pin stays exact:
  with a pin, only the requested identifier or the pinned snapshot is
  accepted, as before. Pin an alias whose rate must not change silently.

## ORM/macros 0.166.0: guarded dependent deletes

**No action** for unchanged hosts. No data or schema migration is needed.
For the opt-in AI dependent-effect policy, implement the authenticated
executor's `execute_registered_with_effect_guard` method and attach its guard
to request data. Test that attachment: an executor that skips it runs an
unguarded delete that commits before the bridge refuses the missing ORM commit
receipt. The ORM checks the physical graph and locked row counts before
writes; mismatched or unknown effects refuse and excess bounds roll back.
Unsupported physical opt-out, bulk and unprovable ORM-managed paths refuse.

The opt-in epoch anchor now requires atomic `compare_exchange` and an exclusive
`lock_rotation` lease shared across processes through commit and finalization.
Existing unanchored hosts are unaffected.

## 0.145.0 to 0.146.0: capability scale

Upgrade tool profiles to 0.24.0 with this release. There is no GraphQL SDL,
persistent schema or data migration; AI schema module stays `0.81.0`.
Capability, index, broker-definition and session-binding fingerprints are
unchanged for a host that changes nothing.

- **Delivery-mode selection. No action.** Existing hosts keep native deferred
  selection and their exact retained binding. Opt in with
  `AiCapabilityDeliveryLimits::prefer_fixed_broker_for_large_surfaces` to
  prefer the fixed broker above the eager limits; opting in requires rebinding.
- **Shared type dictionary in describe. No action.** Fixed-broker `describe`
  now returns `planSchema` with repeated input types under `planSchema.types`
  and `{"$ref": "#/types/<Name>"}` at each use. Execute arguments, plan
  validation and every fingerprint are unchanged. A host that parses describe
  output itself should expand the references, or call
  `AiCapabilityBrokerSession::with_inline_describe_schema` to get the previous
  inline schema.
- **Static tools behind the broker. No action** unless you want it. To move
  reviewed static read tools off the provider surface, pass their descriptor
  fingerprints to `AiCapabilityBrokerSession::with_brokered_static_tools` and
  remove the same fingerprints from the session binding's bootstrap set and
  from the offered definitions. Removing bootstrap fingerprints changes the
  session binding, so that retained session rebinds once; later changes to the
  brokered list do not. Your `AiCapabilityAuthorityPolicy` now receives
  `ReviewedStatic` entries for the brokered tools at discover, describe and
  execute; a policy that denies that kind keeps them invisible. Hierarchical
  rules that list allowed tool fingerprints must list the brokered ones too.
  Tools that need approval, are not read-only, declare result media, are
  classified `Restricted` or higher, or whose executor requires
  `AiToolExecutionProvenance` must stay bootstrap definitions.
- **Excluded capabilities. No action**, but check
  `excluded_capabilities()` on your catalogues at startup, or watch for the
  registration warning. A target that used to fail to compile because one
  root's schema was too large now compiles without that root.
- **Epoch anchor. No action** unless you want file-level restores detected.
  Implement `AiRuntimeEpochAnchorStore` over storage outside the database and
  pass it to `OrmAiRuntimeRecoveryService::with_epoch_anchor` on every
  service that mints proofs or acknowledges restores for that store. The
  first open adopts the existing live epoch. See
  [recovery and restore](docs/recovery-and-restore.md#detecting-a-file-level-restore-with-a-host-held-anchor)
  for placement, the multi-instance rule and what is not detected.
- **Dependent-effect policy. No action** unless you want generated deletes
  held to their dependents' AI policy. Installing
  `AiRuntimeBuilder::dependent_effect_policy` refuses every generated delete
  whose root is not declared, so declare every delete root you intend to
  allow, with an empty effect set where it has no dependents. See
  [security](docs/security.md#dependent-effects-of-generated-deletes).
- **Strict query roots. No action.** The default is unchanged. See the
  [tool profiles migration guide](../graphql-orm-ai-tool-profiles/MIGRATION.md#0230-to-0240-capability-scale).

Rust API: `AiCapabilityExecution::capability_kind`,
`AiCapabilityBrokerSession::{with_brokered_static_tools,
brokered_static_tool_fingerprints, with_inline_describe_schema,
uses_inline_describe_schema}`,
`AiCapabilityDescription::with_shared_type_plan_schema`,
`AiToolCatalog::query_capability_shared_type_plan_schema`,
`AiRuntimeEpochAnchor`, `AiRuntimeEpochAnchorStore`,
`OrmAiRuntimeRecoveryService::with_epoch_anchor`, `AiDependentEffectPolicy`,
`AiDependentEffect`, `AiDependentEffectKind`, `AiDependentEffectRefusal`,
`AiRuntimeBuilder::dependent_effect_policy` and
`AiRuntime::dependent_effect_policy` are additions. Nothing was removed.

## 0.144.0 to 0.145.0: entity references

Apply AI schema module `0.81.0` before starting workers. It changes no table,
column, index or constraint and needs no data backfill. It records a new value
domain: a user message may now store `entity_reference` blocks after its text
block. Such a block holds a reference handle (kind and identifier) and never
resolved data.

### Breaking changes

- **Custom `AiProvider` implementations.** `stream`, `dispatch`,
  `stream_with_dynamic_tools`, `dispatch_with_dynamic_tools` and
  `submit_background` take `ModelDispatchRequest` in place of `ModelRequest`.
  `prepare_dispatch` and `create_empty_session` still take `&ModelRequest`.
  To migrate:

  1. Change the parameter type and split the value:
     `let (request, references) = dispatch.into_parts();`. `request` is the
     `ModelRequest` the adapter had before. It holds entity-reference handles
     only and is safe to validate, hash, clone and log.
  2. Wherever the adapter serializes a `ModelInputBlock::Json { value }`, in
     the current input and in the replayed user messages of a stateless
     continuation, send `references.wire_json(value)` in place of `value`. A
     value that is not an entity reference is returned unchanged.
  3. Do not copy what `wire_json` returns into anything stored, logged, queued
     or retried. `ModelDispatchReferences` is not `Clone` and is dropped when
     the call ends.
  4. In an override of `dispatch` or `dispatch_with_dynamic_tools`, pass
     `request.request()` to `prepare_dispatch`.

  An adapter that cannot confine resolved data to one transport write calls
  `dispatch.into_unavailable_request()` and continues with the returned
  `ModelRequest`; every reference is then sent as the unavailable marker. An
  adapter that skips step 2 sends handle blocks, which carry no data. Code
  that calls a provider directly passes `request.into()`, which resolves
  nothing.
- `SendAiMessageInput` has a new `references` field and `SendAiMessagePayload`
  a new `reference_notices` field. Add `references: Vec::new()` to struct
  literals, and return `reference_notices: Vec::new()` from a custom
  `AiSessionService::send_message`. GraphQL clients need no change: the input
  field defaults to an empty list.
- Code that reads message blocks directly must no longer assume a user message
  has exactly one block. Block 0 is always the text. Clients that render
  `AiMessageBlockView` should handle, or ignore, the `entity_reference` block
  kind, whose content is resolved for the reader on every read and is either
  resolved data or a fixed unavailable marker.
- `AiMessageBlockView` implements `Debug` by hand and prints `<redacted>` for
  `content`. Code that relied on `{:?}` to show block content must read the
  field.
- A JSON model-input block whose `type` member is `entity_reference` is
  reserved. Plan construction and the executor reduce it to a reference
  handle, discarding its other members.

### Optional adoption

- **Entity references** are off until a host installs the same
  `AiEntityReferenceRegistry` with `AiRuntimeBuilder::entity_references` and
  `OrmAiSessionService::with_entity_references`. Until then a message that
  carries a reference is rejected with `InvalidInput`, and a runtime without
  a registry sends every reference as the unavailable marker. Only reference
  handles are stored. The host hook must evaluate current row, field and
  scope policy on every call, because it is called again at every use.
- The host worker that builds provider requests calls
  `OrmAiSessionService::entity_reference_model_input` for the messages it
  includes and puts the returned handle blocks in `ModelRequest::input`.
  There is no resolution step for the host to call: `AiProviderCallExecutor`
  resolves the handles for the run's rehydrated principal at every dispatch,
  including retries, tool-result continuations and resumed or recovered runs,
  and `OrmAiOpenAiBackgroundSubmissionService` does so before submitting.
- **Sizing.** Each handle reserves
  `AiEntityReferenceLimits::maximum_resolved_bytes` plus 512 bytes in the
  sealed egress manifest and token estimate of every request that carries
  it, including each stateless replay. The default is 16 KiB a reference. Set
  the limit to what the hook actually returns, and make sure the egress
  policy, the deployment egress boundary and the budget admit the reserved
  total, or the call is refused before transport.
- **Dispatch paths that send the marker.** `AiRuntime::dispatch_provider`,
  `stream_provider`, their dynamic-tool variants and
  `submit_provider_background` called directly, and the Codex app-server,
  Grok ACP and local-harness adapters, send every reference as the marker.
- **Provider-side residual.** Data already sent to a provider cannot be
  recalled. With provider-retained continuation (`previous_response_id`,
  stored responses) or a background response the provider keeps the request
  it was sent and can draw on it after access is revoked. Use stateless
  replay where revocation must take effect inside a running tool loop. See
  [entity references](docs/entity-references.md).

## 0.143.0 to 0.144.0: AI follow-ups

No GraphQL SDL, public struct, persistent schema or data migration change.
`AI_SCHEMA_MODULE_VERSION` stays `0.80.0`.

### Breaking changes

- Publishing a skill version now rejects an input or output schema nested more
  than 32 levels deep, or with a `pattern` value or `patternProperties` key
  longer than 256 bytes. Stored versions are unaffected.

### Optional adoption

- **Anthropic model aliases:** call `AnthropicProvider::with_model_snapshot`
  for each alias a deployment requests, naming the dated snapshot it resolves
  to. Pricing stays keyed by the requested identifier. Without a mapping,
  behaviour is unchanged.
- **Stored OpenAI responses:** deployments that set `store_responses = true`
  and must remove stored responses can use
  `OpenAiStoredResponseDeletionService`. The crate still deletes none on its
  own; see [session retention](docs/session-retention.md#stored-provider-responses-are-not-deleted).
- **Lease clocks:** no behaviour changed. Review
  [lease clocks](docs/worker-provider-turn.md#lease-clocks) and set
  `AiRunServiceLimits::with_lease_recovery_grace` if worker clocks can drift.

No other configuration, authorization or data migration change.

## 0.142.0 to 0.143.0: runtime and provider bug batch

The [security model](docs/security.md#content-protection-scope) now makes the
existing protection boundary explicit: the crate ships no cipher and does not
protect attachment bytes. Hosts supply application encryption/key management
and blob-store confidentiality. This documentation correction changes no stored
data or runtime behavior (part of #469).

Native approval and retained-provider execution now split and heap-pin large
future phases. A definitely unstarted quota replacement runs as a second pass
after the first pass drops, retaining the existing single-retry limit and all
authorization/fencing checks. The quota lifecycle tests enforce 1 MiB thread
stacks. This future-layout change needs no configuration or data migration.

Upgrade with ORM/macros 0.152.0 and apply AI schema module `0.80.0` before
starting workers. It adds nullable `scope_key` to secret cleanup commands and
nullable `provider_delete_requested_at` / `provider_delete_attempts` to attachment
artifacts. Existing rows need no data backfill; legacy unscoped secret commands
require operator review and cannot be completed through the scoped host API.
Usage timestamp filters now accept 64-bit Unix seconds.

### Breaking changes

Direct static mutations with approval `None` must have `AutonomousWrite`
maturity and `LowRiskWrite` or `NonIdempotentWrite` risk. An unclassified,
read-only, proposal-only, supervised or high-impact mutation is refused with
`Forbidden` before dispatch; use the existing one-shot supervised path for
consequential writes. Classified automatic mutations still require fresh host
and resolver authorization. Static registration's document-kind checks alone
are not an execution classification (#466).

The following tightening changes affect existing hosts: exact normalized-origin
Ollama manifests; stricter `SecretRef` parsing/deserialization; inaccessible-ID
`Forbidden` errors masked as `NotFound`; a failed dispatch spending its one-shot
approval proof; and scoped cleanup of obsolete credential references. Details
follow.

A consumed approval proof may dispatch at most once across all its clones.
A failed dispatch spends the execution claim too; obtain a fresh approval rather
than retrying the proof. The proof still does not replace resolver authorization.
All guarded resolver handles check exact reference identity and current expiry,
using the service's existing clock (system time for services without one).
Privileged reclamation is refused while the recovery epoch is closed.

Approval-wait reports add `skipped`: unresolved principals, unavailable protection
and malformed candidate state do not abort other candidates. A read-only keyset
cursor rotates each service's bounded candidate scan; reuse the service (or its
clones) across passes. Valid waits and active
leases are never written, so existing consumption and heartbeat fences remain
valid. Only skipped candidates without an active lease receive durable progress
stamps; a failed stamp still fails the pass after its other work. Claim scan
history is reset on state changes, including requeue and successful claim. Skipping is operational and never grants authority or quarantines a
row merely because a host read failed. Queued claims likewise isolate each
candidate in its own transaction and rotate operational failures; a healthy
claim can still succeed behind a failed legacy closure. If no lease is returned,
any candidate failure is returned to the host, with safe tracing codes for
skipped candidates and refused progress stamps. Missing-grant credentials carrying an actor
or exact operation binding cannot issue run authority. Legacy claim refusal may
create and close an internal attempt atomically; no lease reaches a worker.

Secret references containing relative `.`/`..` segments, a leading slash,
empty path segments (including `//` or a trailing slash), or a colon before the
first slash must be replaced. This includes formerly accepted `vault:key` or
`memory:key` forms; use a valid opaque relative reference supplied by the store.
Credential rotation/removal first records a scoped cleanup command and then
deletes the old secret if no provider profile in any scope still references it.
Store-delete failures and shared references remain pending. Hosts with recent MFA
and `ManageProviderCredentials` authority can page `pending_secret_cleanups` and
retry `complete_secret_cleanup`; these APIs expose IDs/references, never secret
material, and refuse shared references or scans whose lack of row filtering cannot be
proved (including a registered host row policy or unknown/active backend RLS).
Stores must still return fresh references
from `put(None)`; newly uncommitted values retain compensating deletion.
Identifier-based skill and credential mutations mask inaccessible rows as
`NotFound`. Subscription grace above 120 seconds is clamped; zero disables it.

Ollama egress manifests must name the exact normalized origin, including its
trailing slash. Streams allow four transport chunks per configured maximum output
token plus 1,024 framing chunks, under `OllamaProviderConfig.maximum_stream_chunks`
(default 1,048,576; valid range 1..=4,194,304). Requests without a token maximum use
the ceiling. The 16 MiB total, 2 MiB line and request-duration limits still apply.

OpenAI artifact cleanup persists exact-reference deletion intent before issuing
DELETE. A 404 proves absence only at/after recorded `provider_expires_at`.
Prior intent (including restored intent records) and repeated 404s without expiry
remain unconfirmed: credentials may now address a different provider project.
Other ambiguous outcomes back off exponentially (120 seconds initially, capped
at one hour). `AiAttachmentCleanupLimits::with_maximum_provider_delete_attempts`
sets an intent bound in 1..=1024 (default 24); interrupted calls count. On exhaustion,
`cleanup_unconfirmed` releases protected derivatives and local blob references,
retains minimal audit evidence with `provider_cleanup_attempts_exhausted`, and
increments `AiAttachmentCleanupReport.artifacts_unconfirmed`, never
`artifacts_cleaned`. Provider kind, profile and file reference remain on the
live row for operator follow-up. Backups redact the file reference (kind and
profile are kept), so reconcile these rows on the live store before relying on
a backup. Metadata retention keeps these
unconfirmed rows until the provider references are explicitly reconciled; the
[attachment operator query](docs/attachments.md#unconfirmed-provider-file-cleanup)
locates them even though their local `deleted_at` is set. Local blob deletion must be confirmed before this
terminal transition, so an unavailable blob store cannot orphan local bytes.
Stored-response deletion remains a host responsibility.
Anthropic accepts `max_tokens` and `stop_sequence` only with complete, bounded
text state; model aliases and `pause_turn` remain unsupported. `ResponseCompleted`
has no finish-reason field, so distinguishing token truncation needs a separately
reviewed public response API. Lease-recovery
clock-skew grace keeps its existing zero default and must be configured by hosts.

## 0.140.0 to 0.142.0: exact tool registration and derived control-plane roots

No data migration is needed, and no GraphQL SDL or persistent schema changes.
Database-backed service references in backend-neutral Rustdoc remain readable
when the selected backend does not provide those services.

**Breaking Rust API:** `ai_control_plane_root_fields()` is added. The
re-exported `AiGraphqlQueryCapabilityOptions` carries custom disclosure and is
no longer `Copy`; clone it when reusing options. Its
`maximum_relationship_argument_depth` accessor takes `&self`.

AI 0.142.0 requires ORM/macros 0.149.0 and catalogue 0.8.0, which supply the
host-only generated input contracts. It does not support ORM/macros 0.133.0.
See the [contract migration](../../MIGRATION.md#01470-to-01490-host-only-generated-input-contracts).

Static GraphQL variable definitions and the tool argument JSON Schema are both
host-authored contracts. Registration checks the document's operation and
selection rules; it does not cross-check variable definitions against that
argument schema. Hosts keep the two declarations consistent.

- Static tool documents must contain exactly one named operation. Its name must
  equal the contract's `operation_name`, and its type must equal the
  descriptor's `operation_kind`. Anonymous documents, documents with several
  operations, and kind mismatches are refused with `InvalidConfiguration`.
  Name the operation and declare its actual kind. A mutation document is
  registered as a mutation tool and runs on the mutation path.
- Documents that do not parse are refused. So are documents that spread an
  undefined fragment or select, at any depth, an AI control-plane field name,
  an introspection field other than `__typename`, or the federation fields
  `_service` and `_entities`. Remote delegated requests apply the same check.
  Use `ai_control_plane_root_fields()` to see the derived roots, and do not
  nest an AI root under an application field.
- An internal tool registered with a non-empty document must now parse as
  GraphQL and pass the same check. Internal tools without a document are
  unchanged.
- Generated capability sets containing a control-plane root are refused as a
  whole. Do not expose AI roots through the semantic catalogue of an
  application target.
- Handwritten operation inputs now need explicit disclosure declarations. See
  the [tool-profiles 0.23.0 migration](../graphql-orm-ai-tool-profiles/MIGRATION.md#0220-to-0230-explicit-handwritten-input-disclosure).

## 0.138.0 to 0.139.0: custody of the crate's own records under a host field policy

Upgrade with ORM/macros 0.143.0. No GraphQL SDL, AI schema or data migration
change, and `AI_SCHEMA_MODULE_VERSION` is unchanged.

ORM 0.143.0 asks the host `FieldPolicy` about every field a generated
repository write touches, with the field's policy key or `None` and with no
access context (`access` is always `None` on generated repository paths).
This crate persists its records through those paths. From 0.139.0 its
services answer repository field decisions for their own records themselves:

- Nothing to do for a host without a `FieldPolicy`, or with one that allows
  key-less repository fields.
- A host whose `can_read_repository_field` or `can_write_repository_field`
  refuses entities it does not know, or refuses whenever `access` is `None`,
  no longer needs an exception for this crate's entities. Under ORM 0.143.0
  without this release, such a policy refuses the crate's own writes.
- The grant covers the repository surface only, for the entities of
  `AiSchemaModule` and fields without a policy key. GraphQL field decisions,
  host entities and any field that declares a key still go to the host policy.
- `database()` on a service returns the handle you passed in. If your own code
  writes AI records through it, your field policy decides those writes, as it
  does for your own entities. The internal handle is not exposed.

The entity policy is unchanged: the crate still needs the host entity policy
(or the documented trusted-worker fallback) to allow its repository access.

## 0.137.0 to 0.138.0

### Run and session lifecycle fixes

Apply `AiSchemaModule` version `0.78.0` with the normal module migration. It
adds two columns, `graphql_orm_ai_budget_reservations.settlement_examined_at`
and `graphql_orm_ai_runs.recovery_examined_at` (integers, not null, default
`0`). The stranded-reservation sweep and lease recovery use them to rotate rows
they leave unresolved, so no row can hold their bounded scans. Existing rows
take the default; no data migration is needed. A stamp is written as
`max(now, previous + 1)`, so repeated passes within one second still rotate.
After a clock rollback, a row stamped in the future waits until the clock
passes its stamp. The scans sort the active (expired or unresolved) set by the
stamp; no index is added for this order in this release.

Under database row security, make the recovery role exempt from it on the AI
tables (a superuser, a `BYPASSRLS` role, or the table owner without
`FORCE ROW LEVEL SECURITY`). Recovery reads PostgreSQL's `row_security_active`
for its role on every AI table once per pass. When row security is active,
or a host ORM row policy is registered, or the check fails, a row recovery
cannot read is skipped and counted in `skipped`, never quarantined, so a
defect hidden that way stays in place until the row is readable. The run
service is not built for SQL Server, so no SQL Server security policy
applies to recovery. It also changes generated filter metadata (see the
last item below).

- `AiRunRecoveryReport` has three new public fields: `quarantined`,
  `skipped` and `budget_reservations_settled`. `AiSessionRetentionReport` has
  `sessions_failed`. Code that builds these structs with a literal must set
  them (`0` or `..Default::default()`). Monitor `quarantined` and
  `sessions_failed`: they count rows that need operator attention, which used
  to fail the whole pass.
- `AiRunRetryEvidence` has a new public field,
  `consequential_tool_dispatch_possible`. Code that builds it must set it;
  `false` keeps the previous classification. `classify_run_retry` now refuses
  a `Cancelled` run when it is `true`.
- `AiRunServiceLimits::with_lease_recovery_grace` is new and optional. Set it
  to your maximum expected clock skew between workers and the process that
  runs `recover_expired_leases`; it must not exceed the lease TTL.
- Behaviour changes hosts can observe: a malformed expired or queued run is
  closed as `RecoveryRequired` (`lease_recovery_state_invalid` or
  `claim_state_invalid`) instead of failing the pass or claim; every terminal
  transition and cancellation expires the run's open approvals, and any
  decision on an approval whose run is no longer waiting returns
  `InvalidInput` with `AI_APPROVAL_RUN_NOT_WAITING` (match on that constant);
  budget reconciliation requires the live recovery epoch, also for a
  cancelled attempt; lease recovery quarantines a run only for a durable
  defect of its own stored state and otherwise leaves it unchanged and counts
  it in `skipped` (when reads can be filtered, a linked row recovery cannot
  read is never treated as absent; a progress stamp the host refuses fails
  the pass) (a host row policy whose candidate budget refuses a recovery
  scan fails the pass instead, and quarantines nothing); a run
  that closes while its provider session is parked moves that binding to
  `cleanup_required` (`provider_session_parked_wait_closed`); a provider-session binding that fails validation is
  moved to `cleanup_exhausted` (`provider_session_state_invalid`) and audited; lease recovery commits the reserved
  estimate of an expired `reserved` or `uncertain` reservation whose attempt
  is closed; retention moves an idle retained provider thread to cleanup when
  it purges content the thread holds.
- The internal provider-session binding entity's timestamp filters
  (`claimExpiresAt`, `parkedExpiresAt`, `providerExpiresAt`, `idleExpiresAt`,
  `absoluteExpiresAt`, `cleanupLeaseExpiresAt`, `cleanupNextAttemptAt`) now
  use `Int64Filter`, and the internal run entity gains `leaseExpiresAt` and
  `nextAttemptAt` filters. These entities are not part of the AI GraphQL
  surface.

## 0.135.0 to 0.136.0: ORM 0.133.0 reserved runtime table names

Upgrade with ORM/macros 0.133.0. No API, AI schema or data migration change.
The internal session-activity query admits its own `graphql_orm_ai_*` tables
by exact name, so session listing is unchanged.

## 0.134.0 to 0.135.0

No GraphQL SDL, persistent schema or data migration change, and
`AI_SCHEMA_MODULE_VERSION` is unchanged.

### Attachment upload bodies are bounded while streaming

No code change is needed. An upload body longer than its ticket's expected
byte count now fails as soon as it passes that count, instead of after it has
been stored. The partial quarantine object is deleted, `upload` returns
`InvalidInput`, and the attachment is rejected with reason code
`upload_size_exceeded`. Keep a body cap in the host upload route as well.

### Tenant predicate on approval and proposal lookups

Approval and proposal reads, decisions, reviews and outcome links now refuse a
principal whose token tenant claim does not equal the session scope's
`tenant_id`, with `NotFound`. A principal without a tenant claim, such as an
API token, gets no crate-level tenant check: the host `AiApprovalAccessPolicy`
or `AiProposalAccessPolicy` alone decides its access, as before. A host that let one tenant's users act on another
tenant's approvals through its `AiApprovalAccessPolicy` or
`AiProposalAccessPolicy` must issue those operators tokens without a tenant
claim, or for the target tenant.

### Trusted-worker entity access without a host entity policy

`OrmAiProviderWebhookReceiptService`,
`OrmAiOpenAiBackgroundReconciliationService` and
`OrmAiOpenAiBackgroundTerminalService` used to allow every entity access when
the database had no entity policy. They now refuse everything except their
repository grant for webhook receipt rows. A host with an entity policy needs
no change. A host without one either installs an entity policy that allows the
workers' repository access, or opts in explicitly:

```rust,ignore
let receipts = OrmAiProviderWebhookReceiptService::new(database.clone())
    .with_entity_fallback(AiTrustedWorkerEntityFallback::AllowRepository);
```

`AllowRepository` allows repository-surface access only; GraphQL surfaces stay
refused.

`OrmAiSessionRetentionService` keeps working without an entity policy, but its
internal handle now allows only the repository surface (plus its exact
retention-maintenance grant) instead of every surface. The worker uses no
GraphQL surface, so no code change is needed. `database()` on the receipt and reconciliation services now returns
the host handle the service was built from. Code that relied on that handle
carrying the receipt grant must use the service methods instead.

### Provider endpoints: plaintext, request-time checks and proxies

- Plain `http` endpoints are accepted only for loopback hosts. For another
  `http` host, such as a model server on a private network, implement the new
  provided method `AiProviderEndpointPolicy::authorize_plaintext_endpoint` and
  return `true` for that exact normalized endpoint. `authorize_endpoint` must
  still approve it. Existing stored profiles with such endpoints keep their
  rows, but provider construction and profile updates refuse them until the
  policy opts in.
- Configurable providers ask `authorize_endpoint` again before every request.
  A policy whose answer changes over time now affects running providers; a
  refused request fails with `EgressDenied`.
- Provider HTTP clients no longer read `HTTP_PROXY`, `HTTPS_PROXY`,
  `ALL_PROXY` or platform proxy settings. To keep using them, call
  `with_environment_proxy()` on the constructed provider, for example
  `OpenAiProvider::new(config, secrets)?.with_environment_proxy()?`. Loopback
  endpoints never use a proxy.

## 0.133.0 to 0.134.0: internal reads honour their own bounds

AI 0.134.0 adopts ORM 0.128.0, which refuses a repository limit above the
database's maximum page limit instead of reducing it. Upgrade AI, ORM and
macros together. No GraphQL SDL, persistent schema or data migration change is
needed, and `AI_SCHEMA_MODULE_VERSION` is unchanged.

The runtime's internal reads now read their own bound in full, whatever the
host configures as `PaginationConfig::max_limit`. On a default database these
reads previously stopped at 100 rows without an error. Affected work includes
lease recovery, approval-wait reconciliation, native checkpoints, session
retention, title-mutation cleanup and inbox pruning. A pass can now read and
change more rows at once, up to its configured limit. Review
`maximum_candidate_scan`, `AiInboxPruningLimits` and the session-retention
limits if a deployment set them high and relied on the 100-row cut.

Client page sizes are unchanged in effect: `inbox_event_page`,
`session_event_page`, `message_blocks` and the conversation bootstrap still
follow the host's page maximum, and report the remaining rows. A bootstrap
whose tool calls exceed its window now reports `reset_required`. Hosts need not raise
`max_page_limit` for the runtime to work.

## 0.132.0 to 0.133.0

### agql-auth 0.26.0

AI 0.133.0 depends on published Auth `v0.26.0`, locked to commit
`7d016f6a6bc3e697382e2e05865f596862189240`, and ORM 0.126.0. Replace a host's
`v0.24.0` selector with:

```toml
agql-auth = { git = "https://github.com/Dastari/agql-auth.git", tag = "v0.26.0", version = "0.26.0" }
```

Refresh the host lockfile and check that `cargo tree -i agql-auth` shows one
`0.26.0` source. Auth types from the old tag do not match the types AI accepts.
AI behavior, GraphQL SDL and persistent schema are unchanged, and no data
migration is needed. See the
[workspace migration](../../MIGRATION.md#agql-auth-0260).

### Capability discovery applies policy before its result ceiling

No data migration is needed, and no GraphQL SDL or persistent schema changes.

- `AiCapabilityDiscoveryBroker::search` (and the fixed-broker and
  client-deferred discover calls built on it) now applies
  `AiCapabilityAuthorityPolicy` to every entry that matches the query, then
  returns the highest-ranked permitted candidates up to `maximumResults`.
  Before, it truncated first, so a restricted principal could receive fewer
  candidates than it may use. Unrestricted principals see the same results as
  before.
- Policy now runs once per matching entry rather than once per returned
  candidate. A broad query can match every entry, so the worst case is the
  index set's `maximum_entries` policy calls per search (16,384 by default;
  at most 128 before).
- `AiCapabilityAuthorityPolicy` gains a provided method,
  `authorize_discovery`, which receives the complete ranked batch. By default
  it calls `authorize` per match with up to 16
  (`AI_CAPABILITY_DISCOVERY_AUTHORIZATION_CONCURRENCY`) calls in flight on the
  calling task, in rank order. No implementation has to change.
- A host whose per-entry check is expensive should override it to decide the
  batch from one current lookup. It must return one
  `AiCapabilityDiscoveryDecision` per match, in order, each naming the
  capability of the match at its position (use
  `AiCapabilityDiscoveryDecision::for_match`). It must apply the same decision
  `authorize` would and must not cache decisions across searches. A missing,
  extra, duplicated or reordered decision fails the search with `Forbidden`.
- Report a denial from `authorize` or `authorize_discovery` as `Ok` with
  `allowed: false`. Use `Err` only when policy cannot be evaluated. Any `Err`
  fails the whole search, so returning `Err(Forbidden)` for an entry the
  principal may not see would tell the model that a hidden entry matched.
- Optionally call
  `AiCapabilityDiscoveryBroker::with_maximum_discovery_authorizations(n)` to
  refuse queries that match more than `n` entries before any policy call. The
  refusal is `InvalidInput` with the stable message
  `AI_CAPABILITY_DISCOVERY_TOO_BROAD`; the model should narrow its query. It
  depends only on the total match count, permitted or not. The cap is unset by
  default.
- Load and execution still call `authorize` for the exact candidate, as before.

## 0.131.0 to 0.132.0: credential authority for provider endpoint changes

Updating a provider profile that has a credential attached now needs
`ManageProviderCredentials` as well as `ManageProviderProfiles` when the update
changes the profile's `provider_kind` or `base_url`. These two fields decide
where the stored credential is sent. The endpoint is compared after the
library's URL normalization: surrounding whitespace is trimmed, the scheme and
host are lowercased, an internationalized host is IDNA-encoded, a default port
is dropped, `.` and `..` path segments are resolved, and an empty path becomes
`/`. Any other difference counts as a
change, including a trailing slash on a non-empty path, a different path, and a
percent-encoded spelling.

- `OrmAiConfigurationService::upsert_provider_profile` (GraphQL
  `upsertAiProviderProfile`) calls the host `AiConfigurationAccessPolicy` a
  second time, with `ManageProviderCredentials` and the profile's scope, only
  for such an update. If the policy denies it, the mutation returns
  `Forbidden` (`AI_FORBIDDEN`), writes no row and appends no audit event.
- Inside the update transaction the row must still have the expected
  version, so a concurrent change, such as a credential being attached,
  returns `Conflict`. The credential condition is then checked again against
  that row.
- Converting a credentialed profile to `LocalHarness` is a provider-kind
  change. Without `ManageProviderCredentials` it now returns `Forbidden`; with
  it, the existing refusal still returns `InvalidInput` until the credential is
  removed.
- An authorized change keeps the credential and is audited as
  `ai.provider_profile.upsert` with reason code `credentialed_endpoint_changed`
  rather than `configuration_updated`.
- Other updates are unchanged: renaming, enabling or disabling, editing the
  OpenAI-compatible capability contract, and re-pointing a profile with no
  credential need only `ManageProviderProfiles`.

Host action: an operator who holds `ManageProviderProfiles` but not
`ManageProviderCredentials` can no longer move a credentialed profile. Either
grant both actions to that role, have a credential administrator make the
change, or remove the credential first (`removeAiProviderCredential`), move the
profile, and set a credential for the new endpoint. If your access policy
grants actions by matching on `AiConfigurationAction`, check that it answers
`ManageProviderCredentials` for the profile's scope as intended. Credential
administrators should check a profile's current provider kind and endpoint
before setting a credential on it, because that is where the credential is sent.

No GraphQL SDL, public Rust API, persistent schema or data migration change.
`AI_SCHEMA_MODULE_VERSION` is unchanged.

## 0.130.0 to 0.131.0: legacy delegated stored principal references

0.130.0 stopped new submissions from persisting a delegated or sessionless
credential's reference, but work queued before that upgrade kept it. 0.131.0
now enforces the 0.130.0 manual cleanup automatically. A stored reference is
refused when its `grant_kind` is `session_bound_delegation` or `sessionless`,
or when it has no `grant_kind` and an `actor_subject` or `operation`.

- Every resolution of a principal reference refuses that shape before the host
  `CurrentPrincipalResolver` is called, with the same `ReauthorizationFailed`
  an expired or revoked reference produces. Work already in flight therefore
  fails through the same path as an expired reference.
- `OrmAiRunService::claim_next` finishes a queued or retry-scheduled run with
  that shape as `Failed`, error code `principal_reference_delegated`, in the
  claim transaction. It records an attempt outcome, an
  `ai.run.principal_refused` audit event and the canonical `run_failed` event,
  and returns the next eligible run instead. No lease reaches a worker.
- `OrmAiRunService::claim_next_approved` never resumes such a run. It expires
  the approval and audits it as `ai.approval.expired` with the same reason
  code. `OrmAiApprovalWaitReconciliationService::reconcile_waits` then cancels
  the wait with `principal_reference_delegated`. It does not resolve the
  reference or call the wait-policy or content-protection hooks, so it writes
  no `approval_wait_reconciled` event, only the content-free `run_cancelled`
  event. The new `AiApprovalWaitReconciliationReport::cancelled_delegated`
  field counts these waits. Run the reconciler as before; a host that does not
  run it leaves these waits parked with an expired approval, and they never
  resume.
- `OrmAiSessionTitleWorkService::claim_next` fails queued, retry-scheduled and
  expired-lease title work with that shape, error code
  `principal_reference_delegated`, and leaves the default title in place.
- `classify_run_retry` refuses a run closed with `principal_reference_delegated`
  in any terminal state, so the terminal event reports it as not retryable
  (`refused_uncertain`). The owner can send the message again with their own
  session credential.

No host action is required. The 0.130.0 queries for finding and closing these
rows remain valid if you want to close them before upgrading workers; rows
already closed that way, for example with `principal_refused`, are not touched
again. If a host matches error codes, add `principal_reference_delegated`.

No GraphQL SDL, persistent schema or data migration change.
`AI_SCHEMA_MODULE_VERSION` is unchanged.

## 0.129.0 to 0.130.0: delegated and sessionless session credentials

Message submission now refuses a request credential whose
`AccessTokenGrantKind` is `SessionBoundDelegation` or `Sessionless`, and one
with no grant kind that carries an actor or an exact operation binding. It
returns `ReauthorizationFailed`, whose GraphQL code is
`AI_REAUTHORIZATION_FAILED`, before any policy call, encryption or write, and
stores no message, run, title work, event or inbox event. This applies whether
or not `with_run_authorization` or `with_submission_admission` is installed.

Previously, without run authorization, such a credential's reference was
persisted as the new run's principal. Submission admission accepted it, because
the host resolver returned the same reference, and workers then resolved it to
the parent user session. Session authorization, content protection and the
approval consumption that resumes the run therefore acted as the full user.

The same refusal now applies, before any read or write, to:

- every other `OrmAiSessionService` root: `aiConversationBootstrap`,
  `aiSessions`, `aiSession`, `session_for_run`, `session_stream_head`,
  `aiMessages`, `aiMessageBlocks`, `aiSessionEventPage`, `createAiSession`,
  `pinAiSessionExecutionSelection`, `renameAiSession`, `archiveAiSession`,
  `restoreAiSession` and `deleteAiSession`;
- `OrmAiInboxService::inbox_event_page` (`aiInboxEventPage`);
- `OrmAiAttachmentService` request roots: `aiAttachments`,
  `createAiAttachmentUpload`, the token-bound byte `upload`,
  `finalizeAiAttachmentUpload` and `removeAiAttachment`. These list a
  session's attachments and append events to its stream. Provider attachment
  resolution for a lease is unchanged.

0.129.0 already refused these credentials on the session-event and inbox
streams. Pages now refuse them too, so a delegated credential cannot read through
a page what it cannot stream. Receiver admission accepts only
`SessionBoundDelegation` credentials, so AI session, attachment and inbox roots
cannot be receiver-admission targets: a host that registered one, such as
`aiInboxEventPage`, now receives `AI_REAUTHORIZATION_FAILED`. A host access policy that calls
`session_for_run` with such a principal now receives `ReauthorizationFailed`
and should treat it as a denial.

There is no opt-in for delegated submission. `AiRunAuthorization` still refuses
delegated and sessionless grants at run issuance, so installing it does not
admit them. If a host sent delegated or sessionless access tokens to session
roots, for example from a coordinator service, send the user's own session-bound
access token (`AccessTokenGrantKind::UserSession` or no grant kind) instead.
Ordinary user sessions and API-token principals are unaffected.

Work queued before the upgrade keeps its persisted reference; this release does
not rewrite it. Submission wrote a delegated credential's reference to two
places: the run (`graphql_orm_ai_runs`) and, for a session's first message,
title work (`graphql_orm_ai_session_title_work`). The title worker resolves
that reference, opens the first message, sends it to the provider and renames
the session as the full user. Cancelling the run does not touch the title-work
row, so handle both.

Each stored reference keeps the credential's own `expires_at`, and workers
refuse to act once it passes. agql-auth's defaults cap a session-bound
delegation at 15 minutes and a sessionless token at 24 hours, so the exposure
ends on its own. Prioritise sessionless rows and hosts that raised those
limits; delegated rows older than their delegation lifetime are already inert.

A refused reference has a `grant_kind` of `session_bound_delegation` or
`sessionless`, or no `grant_kind` and an `actor_subject` or `operation`. On
SQLite:

```sql
-- Unfinished runs: cancel each one as its owner (`cancelAiRun`).
SELECT id, session_id, state FROM graphql_orm_ai_runs
WHERE state NOT IN ('completed', 'failed', 'cancelled')
  AND (json_extract(principal_reference, '$.grant_kind')
         IN ('session_bound_delegation', 'sessionless')
       OR (json_extract(principal_reference, '$.grant_kind') IS NULL
           AND (json_extract(principal_reference, '$.actor_subject') IS NOT NULL
                OR json_extract(principal_reference, '$.operation') IS NOT NULL)));

-- Unfinished title work: there is no request root for it, so fail it in place.
UPDATE graphql_orm_ai_session_title_work
SET state = 'failed', lease_owner = NULL, lease_expires_at = NULL,
    next_attempt_at = NULL, error_code = 'principal_refused',
    completed_at = CAST(strftime('%s', 'now') AS INTEGER),
    row_version = row_version + 1
WHERE state IN ('queued', 'retry_scheduled', 'leased')
  AND (json_extract(principal_reference, '$.grant_kind')
         IN ('session_bound_delegation', 'sessionless')
       OR (json_extract(principal_reference, '$.grant_kind') IS NULL
           AND (json_extract(principal_reference, '$.actor_subject') IS NOT NULL
                OR json_extract(principal_reference, '$.operation') IS NOT NULL)));
```

On PostgreSQL, where `principal_reference` is `jsonb`, use the same statements
with `principal_reference->>'grant_kind'`, `principal_reference ? 'actor_subject'`
and `principal_reference ? 'operation'` for the predicates, and
`EXTRACT(EPOCH FROM now())::bigint` for `completed_at`. Bumping `row_version`
makes a worker that holds the lease lose its next fenced write. A failed
title-work row leaves the default title in place; the owner can rename the
session.

No public Rust API, GraphQL SDL, persistent schema or data migration change.
`AI_SCHEMA_MODULE_VERSION` is unchanged.

## 0.128.0 to 0.129.0: delegated and sessionless request credentials

Approval, proposal and run-control roots now refuse a request credential whose
`AccessTokenGrantKind` is `SessionBoundDelegation` or `Sessionless`. They
return `ReauthorizationFailed`, whose GraphQL code is
`AI_REAUTHORIZATION_FAILED`, before reading, decrypting or writing anything.
This matches the existing `AiRunAuthorization` refusal at run issuance. A
credential with no grant kind is refused the same way when it carries an actor
or an exact operation binding; a resource binding alone, which ordinary user
sessions carry, is not refused.

Affected:

- `OrmAiApprovalService`: `aiApprovals`, `aiApproval`, `decideAiApproval` and
  `revokeAiApproval`.
- `OrmAiProposalService`: `aiProposals`, `aiProposal`, `reviewAiProposal` and
  `record_applied_outcome`.
- `OrmAiRunCancellationService`, `OrmAiRunDispositionService` (retry and
  acknowledgement) and `OrmAiToolCallResultPreviewService`.
- Opening `OrmAiSubscriptionService` session-event streams and
  `OrmAiInboxService` inbox streams.

Previously these roots resolved a delegation to its parent user session and
acted as that full user, ignoring the delegation's actor, resource and
operation binding. Reads are refused as well as decisions, so a delegated
credential cannot see approval or proposal previews.

If a host sent delegated or sessionless access tokens to these roots, for
example from a coordinator or review service, send the user's own
session-bound access token (`AccessTokenGrantKind::UserSession` or no grant
kind) instead. Ordinary user sessions and API-token principals are
unaffected; API tokens remain subject to the host access policy, and recent MFA
still requires a user session. Session submission without
`AiRunAuthorization` is unchanged.

No public Rust API, GraphQL SDL, persistent schema or data migration change.
`AI_SCHEMA_MODULE_VERSION` is unchanged.

## 0.127.0 to 0.128.0: enforced runtime closure after restore

This release changes the public Rust API, the AI schema module, and runtime
startup, worker and restore behaviour.

**Schema.** Apply the normal `AiSchemaModule` migration to version `0.77.0`
before starting any worker. It adds `epoch_sequence` (a non-null integer
column, `INTEGER` on SQLite and `BIGINT` on PostgreSQL and SQL Server, with
`DEFAULT 0` and
the separate unique index
`graphql_orm_ai_runtime_recovery_epoch_sequence`) and `recorded_locally_at`
to `graphql_orm_ai_runtime_recovery`, which earlier releases never wrote, and
the nullable `recovery_epoch_id` to `graphql_orm_ai_runs`. Every change is an
in-place column add or index create on SQLite and PostgreSQL, and a re-plan is
empty afterwards. No row data migration is needed. All workers must upgrade
together.

**Opening the runtime.** `AiRuntimeStartGate::open` now takes an
`AiRuntimeReadinessProof`. Mint it from the store this runtime's workers use:

```rust,ignore
let recovery = OrmAiRuntimeRecoveryService::new(database.clone(), clock.clone());
recovery.open_start_gate(runtime.start_gate()).await?;
// or: runtime.start_gate().open(&recovery.readiness_proof().await?)?;
```

A proof is bound to its store. Each lease records the epoch it was granted
under (`AiRunLease::recovery_epoch_id`), every fenced write requires that epoch
to be the store's current live epoch, and gate-guarded services refuse a
lease whose epoch is not `AiRuntimeStartGate::epoch_id`. A gate opened with a
proof from another store therefore cannot drive this store's workers.
`AiRuntimeReadinessReport` keeps its fields for `AiRestoreReadinessTelemetry`
but cannot open the gate.

**Workers before the first open.** An empty ledger is closed.
`OrmAiRunService::claim_next`, `claim_next_approved`,
`recover_expired_leases`, `OrmAiApprovalService::consume_approval`, every
lease-fenced write, budget reservation, the egress decision audit, and the
subscription-wait, OpenAI background and
session-title claim and completion paths return `AiError::RuntimeNotReady`
until the store has a live epoch. Treat `RuntimeNotReady` as a closed runtime:
stop and back off.

**First open.** On a new store with no runs, approvals or egress consents,
`readiness_proof` records the first live epoch. On a store that already holds
any of them and has an empty ledger, it returns `RuntimeNotReady`. An existing
deployment upgraded in place and a store restored from a backup taken before
its first epoch look identical, so the operator must say which it is:

- **After upgrading in place, call `acknowledge_in_place_upgrade` once.** It
  succeeds only while the ledger is empty, records the first live epoch with
  the operator subject and reason plus an
  `ai.runtime.in_place_upgrade_acknowledged` audit event, and leaves runs,
  approvals and egress consents as they are. It expires leases granted before
  epochs existed, so their workers re-claim through ordinary
  `recover_expired_leases`. A second call returns `AiError::Conflict`.

  ```rust,ignore
  let proof = recovery
      .acknowledge_in_place_upgrade(operator_subject, "upgraded from 0.127.0 in place")
      .await?;
  runtime.start_gate().open(&proof)?;
  ```

- **If the store was restored from a backup, use reconcile + acknowledge
  instead** (the restore steps below). That covers 0.127-era backups and
  snapshots whose ledger was stripped.

**Choosing the in-place path for a restored store re-opens consumed
approvals.** Approval consumptions, consent revocations and run progress made
after the backup are rolled back in a restored store, and only
`reconcile_restore` closes them.

Restore closure is bounded by `AiRestoreCollectorLimits` (10,000 runs,
approvals and consents by default). If a bound is reached, nothing changes and
`reconcile_restore` returns `AiError::InvalidConfiguration`; raise it:

```rust,ignore
let limits = AiRestoreCollectorLimits::new(100_000, 100_000, 100_000)?;
OrmAiRuntimeRecoveryService::new(database.clone(), clock.clone())
    .with_limits(limits)
    .reconcile_restore(&collector, snapshot_module_fingerprint, Some(operator_subject))
    .await?;
```

**In-place module upgrades.** A later release that changes the AI schema
module records a live successor epoch on the first open. Leases granted
under the previous epoch stop validating, so in-flight runs fail their next
fenced write and are reclassified by `recover_expired_leases` once their lease
expires. Stop workers before upgrading.

**Restoring.** After any restore, the runtime stays closed until an operator
has reconciled, reviewed and acknowledged it:

1. Stop every worker and writer. After a portable `graphql-orm-backup`
   restore the restored ledger has no deployment-local marker, and a
   pre-epoch backup has an empty ledger over existing state, so
   `readiness_proof` and every claim path return `RuntimeNotReady`. A
   file-level or physical database restore carries the marker with the rows
   and cannot be detected, so run the next step after it too.
2. Reconcile:

   ```rust,ignore
   let applied = recovery
       .reconcile_restore(&collector, snapshot_module_fingerprint, Some(operator_subject))
       .await?;
   ```

   One transaction expires every pending, approved and resume-claimed
   approval, revokes every unrevoked egress consent, and moves every
   non-terminal run (queued and unstarted ones included) to `RecoveryRequired`
   with its lease cleared and a new lease generation. Nothing is requeued, so
   work that ran after the backup is not repeated automatically. It records a
   `restore_closed` epoch, which is never live. A repeat call that finds
   nothing to change returns the same epoch (`AiAppliedRestore::is_repeat`).
3. Review `applied.plan()`, including fatal issues for audits this release
   does not implement, and the closed runs.
4. Acknowledge:

   ```rust,ignore
   let proof = recovery
       .acknowledge_reviewed_restore(applied.epoch_id(), operator_subject, reason)
       .await?;
   runtime.start_gate().open(&proof)?;
   ```

   It succeeds only when `applied.epoch_id()` is the store's current epoch
   and was recorded by `reconcile_restore` on this deployment; a closure row
   restored from a backup is refused with `AiError::Conflict`. It re-checks
   that no reusable approval or held lease exists, records the operator
   subject and reason in the ledger with an `ai.runtime.restore_acknowledged`
   audit event, and records a new live epoch.
5. Retry closed runs deliberately through the run-disposition service.

**Restore planning.** `AiRestoreSnapshotFacts` now rejects missing counts and
unknown fields, including `invalid_attachment_count`; serialize every count.
`AiRestoreReconciler::plan` now adds a fatal
`AI_RESTORE_AUDIT_EVIDENCE_MISSING` issue for each required audit. Use
`OrmAiRestoreFactCollector::collect` and `AiRestoreReconciler::plan_collected`
for database-derived plans. `OrmAiRestoreFactCollector::limits` is new.

**MSSQL.** MSSQL-only builds have no recovery service, so their runtime gate
cannot open. MSSQL remains an experimental compile and schema profile.

## 0.126.0 to 0.127.0: alternate-backend test hygiene

No consumer action or data migration is needed. Private helpers and tests now
match their backend/provider consumers, allowing PostgreSQL and MSSQL all-target
checks and warnings-denied Clippy. Default SQLite coverage, public APIs, runtime
behavior and `AI_SCHEMA_MODULE_VERSION` are unchanged.

## 0.124.0 to 0.126.0: alternate-backend test compilation

No consumer action or data migration is needed. SQLite-only unit fixtures now
require the `sqlite` feature, so PostgreSQL all-target checks compile without SQLite. Default SQLite test coverage, public APIs, runtime behavior and
`AI_SCHEMA_MODULE_VERSION` are unchanged.

## 0.124.0 to 0.125.0: private-key session activity

Session activity now uses ORM 0.103.0's explicit repository-only conversion for
its bounded, server-authored metadata queries. Ordinary static-to-runtime
conversion still refuses unreadable columns, and runtime GraphQL refuses
repository-only schemas before host authority can authorize a read.

No consumer action or data migration is needed. Persistent entities, indexes,
AI_SCHEMA_MODULE_VERSION, GraphQL SDL, authorization and disclosure boundaries
are unchanged.

## 0.123.0 to 0.124.0: runtime catalog contract fixtures

No data migration, public AI API or persistent AI schema change. This patch gives
changed contract fixtures a new package identity. The fixtures adopt the two
optional ORM 0.95.0 runtime collection fields and prove typed query compilation
with local NodeId/live metadata. Runtime-schema hosts follow the root ORM
migration guide; `AI_SCHEMA_MODULE_VERSION` is unchanged.

## AI 0.123.0 to 0.124.0: media fixture isolation

No consumer action or data migration is needed. Only tests change: media fixtures
share a guard around the process-wide bounded decoder pool. Real turns still
refuse a busy pool with `ToolExecutionFailed`, which can surface as a safe
provider failure; no authorization, budget, lease or effect-replay rule changes.

## AI 0.123.0 to 0.124.0: optional Codex read-marker tolerance

AI 0.124.0 adds an actor-policy opt-in for ignored read-marker notifications (issue #369).
`AiCodexAppServerProtocolActor::with_ignored_read_state_notifications()` admits only
`thread/readState/changed` with the reviewed, closed read-marker payload for the
current fully bound thread. This is a narrow compatibility exception, not tolerance
for arbitrary future methods. Unknown requests, item kinds, methods (including new
`item/*` and `turn/*`), moderation metadata, extra payload fields and malformed or
oversized frames remain refused. Deletion and absence scans remain strict.

Default admission and both initialize frames are unchanged. Process adapters may
opt in when constructing their turn actor and must discard
`AiCodexAppServerInbound::IgnoredNotification` without emitting events, resetting
peer-liveness timers, or changing deadlines, budgets, approval, retries or effect
replay. The actor exposes `ignored_notification_count()` and emits a tracing warning
with only the fixed method name, never params. Ignored frames also have an 8 KiB ceiling (including whitespace). At most 32 frames are ignored per
actor lifetime; the next rejects, so a flood cannot run indefinitely. Recreate the
actor through its normal lifecycle rather than resetting the counter.

This does not replace executable version readiness (Related to #333): undeclared
versions remain not ready and launch admission still applies. Hosts should keep
reviewed version declarations. No data migration is needed; persistent schema and
`AI_SCHEMA_MODULE_VERSION` are unchanged.

## 0.122.0 to 0.123.0: exact receiver-purpose admission (opt in)

No data migration is needed. Existing callers and signed operation formats are unchanged.
Hosts adopting admission enable ORM `receiver-admission` (which enables `auth-agql`), register exact reviewed named queries,
issue `graphql_orm_receiver_purpose` with `ReceiverPurposeV1::bind`, and call
`AgqlReceiverRegistry::admit` on bounded raw HTTP JSON before constructing request context.
Use the sealed result to obtain scopes or `into_request`. Old tokens without the claim
are refused on this new path. Supply authoritative parent-session and current scope/tenant
policy adapters. See [receiver admission reference](../../docs/reference/receiver-admission.md).

## 0.122.0 to 0.123.0: Codex executable version admission

Opt in to exact release matching; no declaration preserves existing behavior.
No data migration is needed; `AI_SCHEMA_MODULE_VERSION` is unchanged because
this is an in-memory policy.

```rust,ignore
let registration = registration.with_supported_versions(
    AiCodexAppServerSupportedVersions::exact(["0.165.0", "0.166.0"])?
);
let status = pool.check_version_readiness(&registration).await;
if !status.is_ready() {
    // Feed status.reason_code() into existing service readiness; admit no model work.
}
```

On a Codex self-update, review the new release and update both the allow-list and
the registration's executable SHA-256/version. Missing, malformed, failed, unsupported
or identity-mismatched observations fail closed when declared. Custom factories must
implement `observe_version` and attach fresh `AiCodexAppServerVersionObservation`
through `AiCodexAppServerLaunchedProcess::with_version_observation` on every launch;
the additive defaults report missing. Readiness never uses credentials or model budget.
Launch refusal is proven pre-transport; strict deletion and fresh absence confirmation
remain available without turn authority. See the [provider contract](docs/provider-sessions-and-hosted-activity.md#codex-executable-version-admission-ai-01230) for image-binding,
isolation, bounds, failure codes and migration details.

## 0.121.0 to 0.122.0: retry refusal reasons

Retry refusals retain `AI_CONFLICT` and add `extensions.retryRefusal` (`not_failed`, `uncertain`, `already_answered`, `already_disposed`). Rust callers may match `AiError::RetryRefused(AiRetryRefusalReason)`. No data migration is needed; AI schema module remains `0.76.0`.

Direct `AiProviderCallExecutor` callers now receive
`AiError::PreTransportProviderFailed` (`AI_PROVIDER_FAILED`) for closed local
preflight refusals: `InvalidConfiguration`, `InvalidInput`, `NotFound`,
`Conflict`, `Forbidden`, `EgressDenied`, `ReauthorizationFailed`,
`RuntimeNotReady`, and `PersistenceFailed`. This applies only before reservation
or after durable release, before transport; update variant-specific handling
for those paths. Budget reservation/release failures and errors after possible
dispatch retain uncertainty. Coordinators also recognize the existing
proof-bearing `PreTransportToolSourceUnavailable` as a clean current-turn failure.
At the same proven-unstarted boundary, `BudgetDenied` uses the existing
`PreTransportBudgetDenied` proof. Unknown variants remain fail-closed.

Retries of `provider_pre_transport_failed` and `provider_budget_denied` now also
require committed evidence that no turn in the whole run may have dispatched.
A clean last turn cannot authorize replay of an earlier possible effect.

## AI 0.121.0 to 0.122.0: catalogue-change regression coverage

No consumer action or data migration is needed. This patch adds regression tests
only; runtime behavior and AI schema module version remain unchanged.

## 0.120.2 to 0.121.0: finite provider session cleanup

Add an exhaustive match arm for `AiProviderSessionState::CleanupExhausted`.
For example, `AiProviderSessionRunDisposition::Unavailable(AiProviderSessionState::CleanupExhausted)`
means operator intervention is required; it never permits resume or rebind.
Pass the initial base delay to `schedule_cleanup_retry`; the ORM now applies
the exponential multiplier itself, with a one-minute minimum base and the
configured maximum retry delay as a cap.
After the configured retries, cleanup stops in persisted `cleanup_exhausted`
with its protected cursor retained and a safe audit event. Inspect unavailable
session dispositions and `ai.provider_session.cleanup_exhausted` audit events.
Do not clear the cursor or manufacture absence; investigate provider availability
before a separately reviewed maintenance intervention. Exhaustion never grants
deletion or rebind authority. This release adds no reset API for exhausted bindings.

Why bindings did not converge: real `thread/list` pages carry a `readStates` map, absent
from Codex's generated schema, and the absence scan refused any page containing it. So a
delete returning `-32600` ("no rollout found for thread id") could never settle. The scan now
admits `readStates` as an object of at most one page of objects keyed by thread ID, reads only
the IDs, and treats an entry naming the target as present. Stuck bindings settle on their next
attempt with no action, as long as their retry budget remains.

Codex cleanup now always confirms absence through a fresh bounded, content-discarding
state-index scan, including after a successful delete acknowledgement. Custom
process adapters must implement `AiCodexAppServerRunProcess::confirm_thread_absent`;
the default remains fail-closed. Both active and archived partitions must be
exhausted without the exact cursor before issuing an absence proof.

Apply the normal `AiSchemaModule` migration to version `0.76.0` before starting
workers. No row data migration is needed; existing backoff counts are honored, including
counts already at the old ceiling. This persistent lifecycle change requires all
workers to upgrade together. Codex `-32600` is still an error unless the existing
bounded state-index scan proves exact absence across active and archived threads;
the original incident payload was unavailable, so its particular provider cause
is not asserted here.

## 0.120.1 to 0.120.2: Codex 0.166.0 lifecycle timing

No Rust API, configuration, schema, authorization or data change. Update to run
Codex 0.166.0: earlier AI releases reject its lifecycle items and fail the turn with
`provider_rejection`. The closed method allow-list gains two entries in the
negotiated opt-out profile (`turn/moderationMetadata`, `thread/readState/changed`),
so a host that pins the exact `initialize` frame in its own tests updates that pin.
No data migration is needed; `AI_SCHEMA_MODULE_VERSION` remains unchanged. Runs that
closed for recovery with `supervised_provider_turn_uncertain` on 0.166.0 stay closed;
start a new run rather than expecting them to resume.

## 0.120.0 to 0.120.1: documentation package identity

No Rust API, configuration, schema, authorization or provider change is introduced. The patch records the provider-files documentation review-date update under a fresh immutable package tag. No data migration is needed; `AI_SCHEMA_MODULE_VERSION` remains unchanged. Select all workspace packages from the same published workspace release.

## 0.119.0 to 0.120.0: ORM 0.89.0

Select AI 0.120.0 with ORM 0.89.0 from one reviewed revision. Code that builds
`RuntimeCollection` with a struct literal adds `search: None`. No configuration,
schema or provider change is required.

## 0.118.0 to 0.119.0: operation catalogue 0.7.0

Select AI 0.119.0 with ORM 0.87.0, catalogue 0.7.0 and profiles 0.20.0 from
one reviewed revision. Code that builds `GraphqlEntitySemanticMetadata` with a
struct literal adds `record_version: None`. No configuration, schema or
provider change is required.

## 0.116.0 to 0.118.0: canonical filter contract type identity

Hosts already on 0.117.0 apply the same contract migration to 0.118.0;
the earlier explicit-feature/Auth contract remains in effect.

Select AI 0.118.0 with ORM 0.80.0, catalog 0.6.0 and profiles 0.19.0 from one
reviewed revision. Public APIs/reexports carry the new catalogue field types;
update literals with `filter_input`, using `None` only for unfilterable fields.
Regenerate semantic wire-3 payloads, capabilities and all fingerprint bindings.
Old wire-2 or stale/forged payloads fail readiness; SDL is not fallback authority.
See the [workspace migration](../../MIGRATION.md#0780-to-0800-canonical-typed-filter-contracts).
No data migration required. `AI_SCHEMA_MODULE_VERSION` and provider, egress,
authorization and backup behavior are unchanged. The spatial/JSON geometry
codec gate remains outstanding. The mandatory baseline SemVer audit is a later
native qualification gate, not source implementation evidence.

## 0.116.0 to 0.117.0: explicit GraphQL features

AI retains UUID and base objects, inputs, errors and Json; it does not need email, UI, tempfile or dynamic schema for attachments. Provider TLS flags, schema modules and persistence are unchanged.

This intentional pre-1.0 feature/default break removes incidental upstream
email/UI/tempfile defaults. Follow the
[workspace host opt-in examples](../../MIGRATION.md#0780-to-0790-explicit-graphql-features),
including `UploadValue.content` byte-backed versus file-backed behavior and
the canonical Auth 0.24 full revision when integrating AI. Features remain
additive; do not add a default-on legacy umbrella. No data migration is required.

`graphql-orm-ai` is Git-distributed and is not published to crates.io. This guide
is mandatory so Git consumers and disposable test deployments can track schema
and API changes without guessing.

Migration entries preserve the dependency and schema facts for the checkpoint
they describe. For the current workspace baseline and active delivery gates,
use [implementation status](docs/implementation-status.md) and the central
[AI production-readiness plan](../../docs/plans/active/ai-production-readiness/README.md).

## 0.115.0 to 0.116.0: policy-checked Anthropic endpoint

No action is required; `AnthropicProvider::new` is unchanged. To route through
an approved gateway or to test against a local server, call
`AnthropicProvider::with_endpoint`, approve the exact normalized endpoint for
`AiProviderKindInput::Anthropic` in `AiProviderEndpointPolicy`, and make every
Anthropic egress manifest for those requests name that endpoint as its
destination; a manifest for the default destination is refused. The only
visible change for `new` is that `Debug` prints `<official>` instead of the
endpoint URL. No schema-module, GraphQL SDL or data migration.

## 0.114.0 to 0.115.0: Chat Completions adapter, schema module 0.75.0

Breaking for Rust consumers that match exhaustively: `ProviderKind`,
`AiProviderKindInput` and `AiSessionProviderKind` gain `ChatCompletions` and
become `#[non_exhaustive]`. Add a wildcard arm (`_ => ...`) to every exhaustive
`match` on them; future provider kinds will not break again. GraphQL clients
see one new enum value, `CHAT_COMPLETIONS` (or `ChatCompletions` with
PascalCase naming), on the provider-kind enums.

Apply AI schema module `0.75.0`. No table, column or index changes; persisted
provider-kind validation (pricing, usage, retention, checkpoints) now accepts
`chat_completions`, so engines before 0.115.0 must not read rows written with
it. No data migration is required.

To adopt, enable `provider-chat-completions` (or
`provider-chat-completions-core` plus one `provider-tls-*` feature), allow the
exact endpoint for `AiProviderKindInput::ChatCompletions` in
`AiProviderEndpointPolicy`, save a profile with kind `ChatCompletions`, the
endpoint as `base_url` and an `openai_compatible` contract with
`provider_retained_continuation: false`, and build the adapter with
`ChatCompletionsProviderConfig::from_profile`. Endpoints must report usage
(`stream_options.include_usage`); a turn without usage fails. See
[Chat Completions endpoints](docs/chat-completions.md).

## 0.113.0 to 0.114.0: provider TLS selection, stateless Responses replay

No action is required. Existing `provider-*` features select the same
rustls/aws-lc-rs stack as before. To use another stack, replace each
`provider-X` feature with `provider-X-core` and add exactly one of
`provider-tls-ring` or `provider-tls-native` (or `provider-tls-aws-lc`). Mixing
a plain `provider-X` feature with another TLS feature is a compile error,
because `provider-X` already selects aws-lc. `provider-tls-ring` never installs
a process-wide rustls default provider. It verifies servers against the system
CA store, which a Linux runtime image must include (for example
`ca-certificates`). Run your own `cargo tree -e normal --target <target>` check
for aws-lc: another dependency enabling rustls's default `aws_lc_rs` feature
re-adds it.

To run tool calls on a Responses endpoint without provider retention, keep
`store_responses` (OpenAI) or `provider_retained_continuation` (compatible)
false, enable custom tools, and send `ModelContinuationMode::StatelessReplay`.
Egress manifests are unchanged. Reasoning models re-reason from the replayed
conversation on every turn, which costs more tokens than retained continuation.
No schema-module, GraphQL SDL or data migration.

## 0.112.0 to 0.113.0: deployment budget provisioning, schema module 0.74.0

Apply AI schema module `0.74.0` before runtime admission. It makes two
additive physical changes, the same on SQLite and PostgreSQL:

- a nullable `provisioned_by` column on `graphql_orm_ai_budget_policies`
  (`ALTER TABLE graphql_orm_ai_budget_policies ADD COLUMN provisioned_by TEXT`).
  Existing rows keep `NULL` (interactive provenance); no data migration is
  required;
- an index `idx_graphql_orm_ai_audit_events_action` on
  `graphql_orm_ai_audit_events (action)`, because the audit `action` field
  became filterable.

Hosts that declare their own module revision must include both. The policy
`id` is now supplied by the engine instead of the ORM. That changes the module
and backup metadata fingerprints but no further DDL, and the upgraded tables
re-plan empty (ordinary and strict owned).

No public Rust API or GraphQL SDL change, so no source change is required.
`AiBudgetPolicyView` does not expose provenance.

To provision a deployment default, construct `OrmAiBudgetPolicyProvisioner`
in trusted host code with an `AiDeploymentActor` and the same
`AiBudgetPolicyManagementLimits` passed to the configuration service and
`AiRestorePolicyAuditLimits`, then call `ensure_budget_policy` at startup.
Handle `Diverged` (an interactive edit or changed configuration) by reporting
it; provisioning never overwrites. Hosts that inserted policies through a typed
mirror of the private table should switch to this API: rows written that way
have random IDs, are treated as interactive, and are never addressed by
provisioning.

Restore: a policy audit now marks a provisioned row invalid unless it has a
valid actor, its derived ID and exactly one creation fact. Provisioning facts
are collected by a dedicated `ai.budget_policy.provision` query bounded by the
budget-policy limit, independent of `maximum_audit_events`; the evidence digest
now covers them. Restored audit events with actor kind `deployment` are
expected. (Pricing-policy creation facts still use the bounded global audit
scan; moving them to an action-filtered query is a follow-up.)

Adoption notes: renaming the `AiDeploymentActor` provisions a new policy and
leaves the old one in force; rows inserted by an interim host mirror stay
interactive and must be disabled or deleted deliberately. Concurrent creation
of `k` different policies for one scope can exceed the per-scope bound by up to
`k - 1`, as with the interactive upsert.

## 0.111.0 to 0.112.0: opt-in host-bound principal projection

No breaking change and no required action. Existing constructors, trait
implementors, GraphQL SDL and stored work are unchanged. The AI schema
module is unchanged and no data migration is required.

To adopt, a host whose `CurrentPrincipalResolver` requires its verified
audience builds one `Arc<AiPrincipalProjection>` (`fixed(namespace)` or `new`
with an `AiPrincipalProjector`) and installs it with `with_principal_projection`
on `OrmAiSessionService`, `OrmAiRunDispositionService`,
`OrmAiRunCancellationService`, `OrmAiToolCallResultPreviewService`,
`OrmAiInboxService`, `OrmAiProposalService` and `OrmAiApprovalService`. A
service left without it projects `principal.reference()`, which a strict
resolver refuses: that service fails closed. Optionally add
`OrmAiSessionService::with_submission_admission(resolver, clock)` so a refused
submission writes nothing.

Persistence: references written with a projection carry `audience` for user
sessions. The JSON shape is unchanged; older engines read and resolve these
records without interpreting the audience. Records written without projection
are never stamped or upgraded; under a strict resolver they fail closed at
their next resolution, and an explicit retry admits a new reference.

`AiRunAuthorizationIssuer` implementations need no change. With a projection
installed the engine persists the projected reference with the issued deadline.

Unsupported: several namespaces sharing one AI store (ownership is still kind
plus subject, and each host's workers would fail the other's runs closed).
Hosts that also use `agql-auth` sensitive revalidation with stamped ordinary
user references must resolve them through
`ResolvedPrincipal::from_current_session`. See
[host-bound principal projection](docs/host-principal-projection.md).

## 0.110.1 to 0.111.0: schema module 0.73.0 bounded index name

Adopt with ORM/macros 0.74.0 from one workspace release and apply AI schema
module `0.73.0` before runtime admission. The only persistent change is the name
of the provider webhook-receipt index on `graphql_orm_ai_provider_webhook_receipts`:
it becomes the 63-byte `idx_graphql_orm_ai_provider_webhook_receipts_p_<hash>`.
On PostgreSQL the planned migration drops the truncated 63-byte index and
creates the bounded one; on SQLite and MSSQL it drops the full-length index and
creates the bounded one. Index rebuilds keep every row; no data migration is
required. Hosts that renamed this index in their own composition can compose
`AiSchemaModule` directly again. No Rust API, GraphQL SDL, configuration or
authorization change.

## 0.110.0 to 0.110.1: ORM 0.69.0 alignment

Adopt `graphql-orm-ai` 0.110.1 with ORM/macros 0.69.0 from one workspace release. The private session-activity query schema now states `join: None` for its key relation, following the new `RuntimeRelation::join` member. No AI API, GraphQL SDL, schema module, persistence or data migration is involved.

## 0.109.1 to 0.110.0: operation catalog 0.5.0

Adopt `graphql-orm-ai` 0.110.0 with operation catalog 0.5.0, AI tool profiles
0.17.0 and ORM/macros 0.68.0 from one workspace release. Re-exported catalogue
types gain `GraphqlEntitySemanticMetadata::label_fields`; struct literals must
add it. No AI behaviour, GraphQL SDL, schema module, persistence or data
migration is involved.

## 0.109.0 to 0.109.1: ORM 0.56.0 alignment

Adopt `graphql-orm-ai` 0.109.1 with ORM/macros 0.56.0 from one workspace
release. No AI API, GraphQL SDL, schema module, persistence or data migration is
involved. Hosts composing runtime GraphQL can pass the catalogue from
`RuntimeGraphqlComposer::finish_with_semantic_catalog` to
`AiGraphqlQueryCapabilityCatalog::compile` and `AiCapabilityIndex::compile`
like a static `graphql_orm_semantic_catalog()`.

## 0.108.0 to 0.109.0: frozen retained tool surfaces in task-context budgets

This pre-1.0 minor relaxes one pre-transport budget admission and adds API. No
schema module, persistence, GraphQL SDL or data migration is involved.

- `AiProvider::freezes_session_tool_surface` is a provided method returning
  `false`; existing adapters compile unchanged. Return true only from an
  adapter whose retained-session turns never resend tool definitions and reject
  any definition differing from the registration. The bundled Codex app-server
  adapter does so for experimental dynamic-tools registrations.
- `AiProviderCallPlan::new_continuation_with_classified_capability_surface`
  previously refused every prepared task-context continuation whose
  `budget.estimate.input_tokens` was below the sealed model-inference figure,
  which counts the whole tool surface on every turn. It now admits a
  provider-retained continuation whose estimate covers the per-turn share
  (`conservative_provider_egress_tokens - conservative_provider_tool_surface_tokens`)
  and marks it (`admitted_on_frozen_tool_surface_share`). The egress manifest
  still seals and authorizes the whole figure.
- A marked plan runs only through `execute_with_provider_session` with a
  provider that freezes its surface. `execute`, `execute_with_dynamic_tools`
  and a non-freezing provider session return `PreTransportBudgetDenied` before
  any claim, thread, deletion or reservation. Hosts that previously sized
  reservations to the whole figure see no change; hosts using a frozen Codex
  catalogue can size the input reservation to the per-turn share.
- Actual provider usage is still settled from the provider's reported usage.
  A provider may present a registered tool surface to its model on every turn
  (often from a prompt cache), so keep the reservation policy's actual-usage
  bounds in place.

## 0.107.4 to 0.108.0: classified planner failures

This pre-1.0 minor changes durable failure codes and retry admission. The Rust
API change is additive (`is_initial_planning_failure_code`,
`ModelRequest::conservative_provider_tool_surface_tokens` and, through
`graphql-orm-ai-tool-profiles` 0.16.1, `AiError::classification`).

Failure codes written by the coordinators change as follows:

| Site | Planner returned `Err` | Planner returned the wrong phase |
| --- | --- | --- |
| Supervised initial | `supervised_initial_plan_failed:<class>` | `supervised_initial_plan_phase_invalid` |
| Supervised continuation | `supervised_continuation_plan_failed:<class>` | `supervised_continuation_plan_invalid` (unchanged) |
| Automatic continuation | `automatic_continuation_plan_failed:<class>` | `automatic_continuation_plan_invalid` (unchanged) |
| Subscription continuation | `subscription_continuation_plan_failed:<class>` | `subscription_continuation_plan_invalid` (unchanged) |
| Read-only initial | `initial_plan_failed:<class>` | `initial_plan_phase_invalid` (unchanged) |
| Read-only continuations | `adopted_continuation_plan_failed:<class>`, `continuation_plan_failed:<class>` | unchanged |

`<class>` is `AiError::classification()`, for example `budget_denied`,
`egress_denied`, `conflict`, `forbidden` or `invalid_configuration`. It names
the variant only and never carries the error's payload text. Previously the
supervised sites wrote `supervised_initial_plan_invalid` or
`*_continuation_plan_invalid` for both cases. Hosts that match exact codes
should match the part before `:` and treat the suffix as diagnostic detail.
Each planner error also emits a `tracing` `WARN` event with `run_id`, `code`
and `error` (the classification); route it with your existing subscriber.

A `Failed` run whose code satisfies `is_initial_planning_failure_code` is now
offered retry (`admission: "allowed"`) when committed reservations prove no
provider dispatch was possible. This also applies to existing
`supervised_initial_plan_invalid` rows, so runs that failed during initial
planning before this release become retryable once the host cause is fixed.
Continuation planning failures stay `refused_uncertain`, because an earlier
turn already crossed the provider boundary.

`conservative_provider_egress_tokens` is unchanged. It still counts every
tool definition on every turn, including a retained session's frozen tool
surface. Use `conservative_provider_tool_surface_tokens` to separate that share
when sizing or diagnosing an input reservation; the full figure remains what
the inference manifest must authorize.

No data migration, GraphQL SDL or schema-module change is required. AI schema
module remains 0.72.0.

## 0.107.3 to 0.107.4: coordinated Auth source

Select one published Auth 0.22.1 source together with the coordinated workspace
release and refresh host locks to one source. The runtime schema module remains `0.72.0`;
no database, stored-data, GraphQL SDL or provider-policy migration is needed.

## 0.107.2 to 0.107.3: maintained workspace package identity

Select the reviewed coordinated workspace revision for all companion packages,
regenerate the consuming lockfile and align direct Auth dependencies with
published `v0.22.0`. This patch gives maintained dependency guidance a new
immutable package identity; the Rust implementation and feature selection are
unchanged. Native compatibility checks remain required for the complete
consumer graph. No stored-data or schema migration is added.

## 0.107.1 to 0.107.2: published Auth selector

Select the same successor workspace release for AI, ORM and other chosen
workspace packages. Update direct `agql-auth` dependencies to
`git = "https://github.com/Dastari/agql-auth.git", tag = "v0.21.3", version = "0.21.3"`.
The tag retains reviewed commit `59c0a38f82e8c75459474238799a81f29d4ffa58`.
Refresh the lockfile and verify one Auth source across the selected graph;
mixing a revision and tag can create incompatible Rust types at the same commit.
See the [workspace source migration](../../MIGRATION.md#0501-to-0502-published-auth-source-alignment).
There is no Rust API, GraphQL SDL, token, stored-data or schema migration in
this patch. AI schema module remains 0.72.0; earlier Auth migrations still apply.

## 0.107.0 to 0.107.1

This compatible patch adds `AiAgentContinuation::task_context_state` and the
closed `AiAgentContinuationTaskContextState` enum. Match `Ordinary` to retain the
continuation without preparing native task context. For
`VerifiedNativeNeedsTaskContext`, prepare through the owning service, attach
the same opaque context and propagate every error. For
`VerifiedNativeHasTaskContext`, reuse and price the same opaque continuation;
do not prepare or attach another context. Never use `AiError::Conflict` as an
ordinary-continuation fallback.

The read-only classification validates private retained evidence and binding
consistency. It does not attest current lease, principal, grant or source
authorization. Current preparation and provider delivery checks remain required.
No data migration, GraphQL SDL, schema-module, serialized checkpoint, provider
fingerprint, authorization, budget or protected source format change is required.
AI schema module remains 0.72.0.

## 0.106.1 to 0.107.0

This is a source-breaking pre-1.0 minor release under Cargo's compatibility
rules. Recompile consumers and review these Rust API changes:

- `ProviderRequestContext` no longer implements `UnwindSafe` or
  `RefUnwindSafe`: it retains current delivery guards that can refer to mutable
  host policy. Remove assumptions that the complete context can cross a panic
  boundary. Any explicit `AssertUnwindSafe` is a caller-reviewed recovery
  decision; it does not make the SDK guards panic-safe or authorize delivery.
- Generated `CreateAiProviderSessionBindingRecordInput` and
  `UpdateAiProviderSessionBindingRecordInput` literals gain the nullable
  `installed_offering_fingerprint` field. Initialize it to `None` in old
  literals or use the existing defaults where applicable. The owning lifecycle
  service records installed definitions; caller-supplied values prove no
  installation, cursor cleanup or permission.
- `AiProviderSessionBindingRecordAggregateField` gains
  `InstalledOfferingFingerprint`. Recompile exhaustive matches. Later implicit
  discriminants change, so numeric casts from the old enum cannot identify
  fields in the new release; use the typed variants and never persist their
  integer values as field identities.

Adopt tool profiles 0.16.0 from the same published workspace release. Existing
non-media tool fingerprints remain unchanged. New media declarations require a
trusted logical resolver, explicit exact provider destination policy and a current
source-aware egress hook. The compatibility defaults deny image delivery and
Restricted-source overrides. Unsupported adapters refuse media-required effects.
The new `AiProvider::supports_tool_result_source_delivery` compatibility default
also denies declared Restricted effects and protected history until an adapter
preserves and awaits the owning guard immediately before delivery. Codex additionally
requires explicit owning-factory attestation and registration opt-in through
`with_guarded_tool_result_source_delivery`, before deriving its immutable capability
binding. Legacy disabled registration fingerprints remain unchanged; old launch
support alone cannot admit protected effects. Completed protected output is saved
under its exact live effect fence before fresh disclosure access is rechecked;
withdrawal denies all source/image delivery without discarding actual completion.

Original provider provenance getters keep their meaning. Optional effect attempt
and generation getters are minted from the actual executing SDK lease, after
human approval consumption when required. They remain separate from the current
disclosure lease. Absent fields preserve old serialization and fingerprints;
deserialized fields never prove authority. Protected result admission compares
the complete actual effect fence, without stripping it during capture/reopening.

Apply owned AI schema module 0.72.0 before runtime admission. It adds nullable
`protected_result_source` to tool calls and an internal source-address table;
provider-session bindings additionally gain nullable
`installed_offering_fingerprint`. Metadata and original output remain protected.
Existing rows need no source backfill and gain no additional disclosure
allowance. An unknown installed offering requires verified cursor cleanup
before changed definitions can be admitted. Include the new table in
owned backup/restore and retain the existing closed reconciliation gate. A small
source index is correlation only; reopening always checks protected owner bytes.

Budget planners must reserve a finite image ceiling for actual offered media
policies. Usage accounting must include the SDK-derived
`tool_result_image_units()` count. A zero image policy remains a truthful denial;
no pricing or user-grant authority is created by this API. Adapters call
`authorize_delivery` immediately before typed image transport. Reopening must
retain original action/capture deadlines and must never repeat effects.

`PreTransportToolSourceUnavailable` proves an unstarted reservation was released;
it permits a fresh sanitized conversation after cursor cleanup, never replay of
inaccessible output. See the [canonical media contract](docs/tool-result-media.md)
for original/current identity getters, bounds and history disclosure.

## 0.106.0 to 0.106.1

Provider-session bindings now admit up to 128 static bootstrap fingerprints;
the Grok SDK broker admits up to 128 exact definitions. Count the complete
projected provider surface, including fixed broker definitions, against its
own limit. This fixes admission of reviewed catalogues above the former 64-tool
ceiling without granting discovery or execution authority. Existing session
fingerprints remain byte-identical for unchanged inputs.

No data migration, DDL, GraphQL SDL, protected payload or schema-module change
is required. The widened bound affects construction only; the persisted format
and fingerprint computation are unchanged. Older readers cannot construct a
new session with more than 64 bootstrap fingerprints, so retain this release
when configuring such a catalogue. All current-principal, approval, egress,
budget, provider byte/frame and callback checks remain authoritative.

## 0.105.2 to 0.106.0

Hosts can return `AiToolAuthorizationDecision::require_authentication` for an
otherwise authorized request needing fresh authentication. Ordinary permission
denials remain `deny`. Native callbacks receive the closed, non-retryable
`preflight_authentication_required` / `preflight_authorization_denied` envelope
before executor admission; clients may offer their existing sign-in/step-up flow
for the authentication code only. Do not automatically replay an earlier command.

The schema-module version advances to `0.71.0` for the new durable receipt
semantics; no columns or public GraphQL fields change. Native completed-turn
checkpoints validate the private framework receipt alongside protected output,
current rules, egress and atomic fences. The receipt proves this callback was not
dispatched, not that an earlier application idempotency intent had no effects.
Execution ambiguity and unproved transport failures remain recovery-required.

## 0.105.1 to 0.105.2

The Codex actor now stages a bounded thread target supplied by a startup `warning`
before the first response or started notification. The sole outstanding start RPC
remains required, both lifecycle events must bind the same exact target, and
conflicting targets fail closed. Warning text is discarded and grants no thread
or tool authority. Hosts already handling `RuntimeWarning` need no changes. No
data migration, schema-module bump, public Rust API or GraphQL change is needed.

## 0.105.0 to 0.105.1

The Codex protocol actor now admits schema-defined, bounded `warning` notifications
while the sole `thread/start` RPC is pending. Before a thread ID is established only
unthreaded warnings are admitted; afterwards any supplied ID must match. Warnings
are discarded, never prove successful startup, and retain the existing count/text
limits. Hosts already handling `RuntimeWarning` need no changes. No data migration,
schema-module bump, public Rust API or GraphQL change is needed.

## 0.104.0 to 0.105.0

`AiToolAuthorizationPolicy` gains a compatible `authorize_request` default method.
Existing policies compile unchanged and keep their scope/variable decisions. A
host needing run-aware policy can override it and resolve the current session
through `AiSessionService::session_for_run`, a bounded current owner/tenant/scope
lookup returning no protected payloads. Its default returns no visible session
for unsupported backends. The bridge rehydrates the principal,
validates the operation contract, and uses the hook again after approval.
Invocation identifiers are correlation metadata, never model-created grants or
proof of session ownership; ordinary resolver authorization remains mandatory.
No data migration, schema-module bump, GraphQL change or historical rewrite is
needed. This hook does not implement or implicitly enable session-wide approval.

## 0.103.0 to 0.104.0

Adopt the AI and tool-profile packages from one reviewed workspace release.
Trusted hosts may emit `ToolExecutionError::RejectedBeforeExecution` only after
verifying no admission, dispatch, persisted work or application effect for the
exact invocation, including earlier work under its idempotency key. The
attestation has no deserialization implementation. The request hash is a
correlation check, not authentication of a remote execution owner; HTTP status,
arbitrary GraphQL extensions, resolver text and missing rows are insufficient.

Existing executors remain compatible through the default `execute_registered`
hook. Override it only to use a reviewed authoritative refusal boundary. Remote
transports can use `AiRemoteGraphqlDelegationRequest::reject_before_execution`
after separately authenticating and validating the owner's exact evidence.
The bridge independently compares the full request, descriptor and provenance.

Framework-authored refusals before executor entry require lifecycle-bound
provenance. Direct bridge calls preserve their existing admission errors because
the bridge cannot rule out earlier work under a reused invocation/idempotency key.
Explicit execution-owner attestations still require the full no-effect assertion.

The four-field v1 failure envelope remains unchanged in shape. New
`not_started_*` codes state that execution did not begin; `retryable` is false.
They require explaining the blocker or obtaining the required action, never
blindly repeating a consequential operation or substituting a fresh idempotency
key. `resolver_execution_failed` states that a safe reason was not retained,
not that arguments were wrong. Historical `resolver_validation_failed` remains
readable. Browser previews still require current authorization.

Apply `AiSchemaModule` version `0.70.0` before admitting these durable semantics.
No table/column data migration or historical payload rewrite is required.
Module/backup fingerprints change; older readers cannot adopt the new refusal
codes, so restore/rollback retains its existing fingerprint boundary and should
use forward repair after new evidence is written. Approval consumption remains
one-shot, and denial does not grant new execution authority.

## 0.102.2 to 0.103.0

### Bounded initial session activity

`AiSessionConnection` gains the public `activity_snapshot` field; custom Rust
implementations must populate `AiSessionActivitySnapshot`. Its GraphQL
`ActivitySnapshot` (camelCase with the default naming feature) contains a stable
`InboxWatermark` and one `Sessions` metadata entry per returned edge. The enum values
are `Working`, `Done`, `Prompt`, and `Error`. Null state means required durable
message/run evidence is unavailable, not successful completion. Empty sessions are
`Prompt`; approval/reauthentication waits are `Prompt`; cancellation and uncertain
recovery remain `Error`. `StartedAt` is the queued run timestamp.

Status selects the run of the highest durable session run-request sequence
(`message_queued` or `run_retry_queued`), even if an older run finishes later.
A retry resolves its immutable disposition to the newly authored run; it never
assumes the input message's original run ID is current. `InputMessageSequence`
retains the actual input-message sequence and may decrease on an explicit retry
of an older input. Inbox and message-content retention do not remove that
metadata. A newer submitted run takes precedence over older active/terminal runs.
Clients should seed initial rows from this snapshot and invalidate/refetch the
bounded list when subsequent activity events arrive; do not blindly replace it
with a late older-run event. Done acknowledgement remains a client presentation
choice. Acknowledging a failed run dismisses its detailed failure surface but
retains `Error` as historical sidebar status, preserving the existing status policy.
Keep inbox cursor advancement independent of per-page snapshot hydration.

The ORM service takes at most three stable-horizon attempts, returning `Conflict`
on continuous concurrent inbox changes. It uses the supplied current principal and
current scope-list policy, exactly like the owning session query. Callers must not
supply a cached/stale principal. Database reads are constant-count batched metadata
queries for at most 200 page rows, with per-parent one-request windows and no counts.
Session event shells survive ordinary inbox/message-content retention; deleting
sessions are excluded. No event or message protected content is opened.
The activity projection itself adds no entity, index, durable semantic, backup, or
restore change and requires no data migration. Native checkpoint compatibility
changes in the same release are described below.

### Native approval and provider lifecycle

New native no-effect control replies use closed model-visible format version 2
with an explicit finish-current-turn instruction. The server cannot publish
approval before that turn settles; the provider must not poll, sleep, retry or
continue itself. Server-driven continuation follows only an approved decision.
Apply AI schema module `0.69.0` through the normal managed schema workflow to
record the new retained receipt semantics. The checkpoint/container format is
unchanged; readers accept only the exact historical v1 or exact guided v2 model
value, retaining all
manifest/hash/identity/authorization checks. Do not rewrite old evidence. Once v2
receipts/checkpoints have been written, use forward repair: readers at 0.102.2
cannot validate them, so blindly reverting that binary is unsupported.

No table/column changes, SQL backfills or stored evidence rewrites are required.
The schema-module version participates in the module fingerprint and module-aware
backup schema hash; perform the host's normal managed-schema and readiness
preparation before starting the new writer. Snapshots from module `0.68.0` retain
their original fingerprint: the restore reconciler rejects a mismatched expected
fingerprint, so do not assume automatic cross-version restore compatibility or
relabel historical snapshots. Qualify the appropriate restore/forward-upgrade
procedure independently. Exact legacy checkpoint validation remains unchanged.

The Codex protocol actor now accepts only the installed
0.156.1 schema's correlated `sleep` display item (`id`, `type`, unsigned
`durationMs`) with exact start/completion identity and shared lifecycle/frame
bounds. It does not invoke a clock, tool, command or endpoint action. Existing
absolute provider deadlines and exact interruption remain authoritative. Approval
is still published only after provider settlement and durable checkpointing;
unknown native items and consequential execution remain independently fenced.
Supervised terminal and parked-wait exits release exact process ownership while
retaining the durable cursor for fenced resume. A new non-exhaustive `Parked`
close reason is diagnostic only. Proven empty-session owner-slot deferral stays
pre-transport; later stream failures remain uncertain. Existing recovery-required
runs must not be reopened or replayed.

## 0.102.1 to 0.102.2

No public API, runtime, configuration, schema or stored-data migration is needed.
This patch corrects test fixtures that assumed generated creation timestamps
matched explicit lease timestamps; AI schema module remains `0.68.0`.

## 0.102.0 to 0.102.1

Apply AI schema module `0.68.0` through the normal managed schema workflow. The
version records new protected checkpoint semantics; there are no table/column
changes, SQL backfills or data rewrites. Completed native callback turns now store
`native_completed_provider_turn_persisted` evidence with ordered outcomes instead
of entering the generic pending-tool checkpoint path. Reads and automatic writes
already executed during the turn contribute once to the existing usage totals.

Completed-native checkpoints are evidence only. They cannot be adopted as pending
calls or automatic/supervised continuation work. Existing recovery-required runs,
old checkpoints and uncertain effects remain unchanged; never reopen or replay them
as part of this upgrade. No public Rust API, GraphQL schema or host configuration
changes are required. Human approval and existing provider uncertainty gates remain
unchanged; provider-wire regression coverage does not establish live acceptance.

## 0.101.0 to 0.102.0

Adopt AI tool profiles `0.14.0` from the same reviewed workspace release.
Apply AI schema module `0.67.0` through the normal managed schema workflow
before enabling the new coordinator mode. It adds the hidden protected native
approval-candidate entity and nullable trusted execution provenance on tool
calls. Existing calls have no provenance; do not synthesize it from model
metadata or old rows. Existing checkpoints retain their formats and admission
rules. Backup/restore includes the new managed entity and remains closed under
the existing active-run, provider-session and reconciliation gates; this release
does not authorize replay of restored active or waiting work.

All new mutation exposure is explicit. Static automatic profiles compile to
`AutonomousWrite`/`None` and require exact catalog policy, current hierarchy,
current tool authorization and the ordinary authenticated resolver. Hosts may
return `AiToolAuthorizationDecision::require_one_shot` for selected arguments.
That tightening prevents direct automatic execution and binds a fresh canonical
preview, policy version and authorization-state digest to one approval. High
impact descriptors still use the supervised profile; registration alone grants
no authority.

Use `AiProviderCallPlan::new_with_classified_tools` and its continuation
constructor, `AiSupervisedAgentTurnPlan::new_classified_native`, and the
coordinator's explicit `with_classified_native_tools` integration for mixed
native turns. Legacy constructors do not enable native control receipts. This
mode requires a trusted retained provider session. Hosts using capability delivery
should use `new_with_classified_capability_surface` and
`new_continuation_with_classified_capability_surface`, then attach the exact
`AiCapabilityDeliveryTurn` with `AiSupervisedAgentTurnPlan::with_capability_delivery`.
The retained-session registration fingerprint must equal the delivery session
binding fingerprint. Fixed broker discovery/describe/execute remain generated-read
only; static mutation tools use the frozen bootstrap set and classified execution.
Approval reclaim changes the run fence, so previously loaded broker references do
not acquire authority in the new attempt. The host supplies a fresh broker turn
under the same retained-session definition binding; the model must rediscover
reads after reclaim. No additional data migration is required for this delivery
integration. Existing read-only constructors and coordinator remain unchanged.
This native mode keeps definitions fixed during each retained provider turn and
rejects client-deferred delivery; existing read-only deferred installation remains
available through the read-only coordinator.
Preparation holds the run
lease and creates no usable approval; authoritative provider usage settlement
and the exact ordered native source checkpoint precede finalization and lease
release. A pending or paused control response never means the action executed.
Approved resumption uses a distinct framework JSON outcome, not another tool
response for the already-consumed native call ID. Source callbacks and provider
usage are counted once, and prior effects are never replayed. Effect/result or
checkpoint uncertainty remains `RecoveryRequired`.

`AiRemoteGraphqlOperationPolicy` defaults to `QueriesOnly`. Opt into
`RegisteredQueriesAndMutations` only for reviewed registered contracts and
retain target resolver authorization. `AiRemoteGraphqlAuthorityIssuer` gains
the compatible default `issue_for_request` hook after exact factory validation;
override it when delegation must bind actual resolved operation arguments.
The issuer receives a trusted host request, not proof that a router preserves
document or variable spelling. Hosts must define and enforce any resolver-level
argument digest across routing transformations. Mutation contexts are consumed
before transport, so an ambiguous transport failure cannot be retried with the
same context.

Opaque `AiToolExecutionProvenance` carries framework-authored durable call,
provider, budget, argument and optional consumed-approval bindings. Current
policy evidence is refreshed before the bridge. It is not a bearer credential,
an authorization grant, or a replacement for application checks. The direct
bridge may have no durable provenance; hosts requiring it must reject absence.

Existing `AiApprovalAccessPolicy` implementations compile unchanged. Override
`can_access_bound_approval` to enforce current session ownership and exact
resource/action authority from verified `AiApprovalAccessEvidence`; the default
forwards to coarse access policy. Coarse access is checked before opening
protected content, and missing or inconsistent retained preview/resources fail
closed. Do not log the preview. Preview details now allow at most 2 MiB of
serialized JSON including escaping; source, argument, protection and checkpoint
bounds remain independent. The protected native preparation has a separate
4 MiB representation ceiling. These approval-access additions alone require no
data migration or GraphQL SDL changes.

Native protected-payload retention uses the original candidate/source fence
even after approved reclaim moves the pending call to a new generation.
Age-based source/outcome cleanup requires the complete terminal graph and
deletes a pair atomically. The existing per-session checkpoint row cap is not
raised implicitly: configure `maximum_run_checkpoints_per_session` to at least
two for native pair cleanup. Active, current, too-new or recovery-required
dependencies remain retained. See [session retention](docs/session-retention.md).

## 0.100.2 to 0.101.0

Provider and retained-session heartbeat maintenance now continues polling the provider's
in-flight persistence while renewal waits. A started renewal settles even if the provider
finishes first, retaining the new row-version proof. This prevents self-deadlock on a
provider-held writer without replaying provider requests or application tools. No data migration
is needed.

Run start and heartbeat now honor `AiRunServiceLimits`' transaction retry bound
for classified retryable database failures, with a short capped backoff. Each
attempt checks the current time after acquiring the transaction lock. Expired,
superseded and conflicting leases are still rejected; exhausted retries remain
persistence failures. No provider or tool request is retried, and no data migration
or change to existing run outcomes is needed.

Provider-call event-count limits now apply to the bounded retained representation:
adjacent same-kind text/visible-summary deltas and same-call argument deltas may
be combined. Consumers must not treat transport fragment boundaries as semantic
message boundaries. Other events remain ordering barriers. Individual serialized
event bounds and cumulative incoming bytes are unchanged; live persistence still
processes each incoming event. No data migration or historical run replay is needed.

The Grok wire profile explicitly excludes hosted `web_search` and `x_search`,
which the native runtime offers separately from `toolConfig`. This enforces the
existing factory contract; it does not enable or account for hosted search.
Hosts must continue to isolate native tools. No stored data migration is needed.

Broker query-plan compile rejections may now emit failure-envelope version 2 with
one additional `correction` string selected from closed runtime guidance. Consumers
must preserve it as authorized model input; it contains no input values, schema
values or internal error text. Other failure envelopes remain version 1. Validation,
execution authority and no-replay behavior are unchanged; no data migration is needed.

No data migration is needed. Schema module, GraphQL SDL and existing failed runs are
unchanged. Update custom Codex transports to handle `InvalidDynamicToolCall` through
`ProviderDynamicToolResponder::reject_invalid_arguments`, returning only its durable,
egress-approved response. Never pass rejected arguments into tool execution. The default
responder implementation denies rejection if the consumer has not implemented this path.
The built-in coordinator supports it. Grok's SDK enum adds `InvalidToolCall`; exhaustive
consumer matches must handle or reject it. Normal validated-call constructors and the
meaning of their `arguments()` accessor are preserved.

Schema-invalid requests remain subject to callback counts, current principal, cancellation,
protected persistence and egress audit. Provider event validation accepts such a completion
only after the exact rejection succeeds. No historical run or completed tool is replayed.
Failure envelopes may be followed by a newly authored corrected request with a new call ID.

Grok's internal `workflows-reload` response uses the existing bounded reload shape and
count. The [upstream watcher](https://github.com/xai-org/grok-build/blob/main/crates/codegen/xai-grok-shell/src/agent/app.rs)
injects it independently of prompts; the
[upstream handler](https://github.com/xai-org/grok-build/blob/main/crates/codegen/xai-grok-shell/src/extensions/session_admin.rs)
returns the number of sessions whose commands were re-advertised. Exact known reload
responses are status only. Unknown IDs, extra fields, excessive counts and pending or
uncertain application calls retain their existing rejection behavior.

Grok registers unknown model-authored tool names before its toolset lookup fails.
Unidentified pending/other display notices now require a matching failed update
before prompt completion; they grant no execution or disclosure authority. Any
progress/success, duplicate or unresolved lifecycle remains rejected. See the
[upstream preparation](https://github.com/xai-org/grok-build/blob/main/crates/codegen/xai-grok-shell/src/session/acp_session_impl/tool_calls.rs)
and [identity normalization](https://github.com/xai-org/grok-build/blob/main/crates/codegen/xai-grok-tools/src/normalization.rs).
Custom execution implementations can override `persist_unexecuted_dynamic_failure`
to apply current rule and per-run admission before persisting a failure; its default
forwards to the existing failure method. The built-in read-only coordinator counts
these attempts and checks cancellation without executing rejected arguments.

Discovery definitions now require only `text` and `maximumResults`; the three
optional filters may be absent or explicitly null, as already accepted by broker
deserialization. Definition fingerprints change. Rebuild exact tool registrations
and recreate retained provider bindings through their ordinary admission path.
Old failed runs remain unchanged. No database migration is required.

## 0.100.1 to 0.100.2

No data migration is required. GraphQL SDL, existing stored recovery outcomes and
schema module are unchanged. Future Grok turns ending with the exact
`end_turn` / `action_stationarity` terminal now complete with a static explanation
that the response may be incomplete and a user follow-up can continue from the
results already obtained. This admission requires correlated terminal identity,
no pending broker callbacks and complete validated usage before completion.
No new prompt or callback is issued, and already failed runs remain untouched.

The [native completion contract](https://github.com/xai-org/grok-build/blob/f0e3be1100ef5252488e3be8bb0e91cf68d8c305/crates/codegen/xai-grok-shell/src/session/commands.rs)
identifies stationarity as a silent EndTurn. The adapter supplies the explanation
rather than claiming the user's task finished. Native repetition detection and
host execution ceilings are unchanged; cancellation, unmetered/invalid usage,
pending calls and unknown terminal categories retain their prior closed outcomes.

The non-exhaustive `AiProviderFailureCategory` gains closed
protocol categories for diagnostics; consumers matching this enum must retain
an unknown-category fallback. These categories never authorize replay.

Codex initialization now opts out of the exact `account/updated` notification,
which this adapter does not use as execution or account-selection authority.
The [official app-server notification contract](https://developers.openai.com/codex/app-server#notification-opt-out)
keeps requests, responses and errors outside notification suppression.
Authentication failures still reject the correlated request or turn. An app-server
that ignores the negotiated opt-out still fails closed if it emits the unsupported
notification. No credential, account, billing or authentication flow is changed.

Grok protocol rejection diagnostics distinguish the failed contract without
retaining frame content, identifiers or unknown provider strings. They preserve
all other admission checks, limits, usage accounting and uncertain outcomes.
A historical `provider_protocol_violation` alone does not prove which check
failed, and this change does not claim to repair an unobserved protocol event.

## 0.100.0 to 0.100.1

No data migration is required. Rust APIs, GraphQL SDL, schema module and stored
failure semantics are unchanged. The Grok actor now consumes `retry_state`
status notifications during the exact active prompt, allowing the native client
to finish its bounded recovery from transient inference failures. It never
submits a second prompt or calls an application tool because of a retry status.

The actor admits at most 1,024 retry notifications per prompt, independently of
the successful model-round ceiling, within existing frame, byte, timeout,
cancellation, authorization and budget boundaries. Malformed, cross-session,
request-bearing or unknown notifications still fail closed. Exhausted retry
status maps to the existing transport/rate-limit category; terminal rejection
maps to the existing rejection category. Provider error strings are never
surfaced. Missing usage never becomes zero usage or a completed turn, and this
change does not authorize replay of any previously failed run.

## 0.99.1 to 0.100.0

Adopt AI tool profiles `0.13.0` from the same workspace release. Its additional
`AiError` limit/usage variants preserve closed reasons through the executor.
The coordinator stores `provider_turn_limit_reached_uncertain`,
`provider_usage_incomplete` or `provider_usage_invalid` in recovery outcomes.
These codes explain a failure; none proves complete usage or permits retry.

Apply AI schema module `0.66.0` before resuming workers. The new durable
`tool_call_limit_reached` failure code extends tool-result semantics; there is
no table/column change or data backfill. Readers must use this version's closed
failure-code parser. Existing run, budget and no-replay fences are unchanged.

Inline providers reserve their final admitted tool slot for a persisted safe
limit response rather than another application read. Hosts should instruct the
model to summarize available evidence on this non-retryable response. The
provider may finish inference; a further call past the ceiling still fails
closed. This does not retry interrupted inference or completed tools.

Hosts can explicitly configure up to 1,024 tool calls per provider turn and
1,024 Grok native rounds. Defaults are unchanged. Budget and wall-clock admission
remain independent. Handle the additional non-exhaustive diagnostic categories
for execution limits and incomplete/invalid usage without changing retry rules.

## 0.99.0 to 0.99.1

Egress audit recording now acquires the backend state-machine transaction before
checking existing evidence and retries only classified retryable transactions,
up to three times. Retries repeat only audit persistence, never provider requests
or application tools. Exhaustion still fails closed. Public APIs, stored record
semantics, and schema module `0.65.0` are unchanged; no data migration is needed.

## 0.98.5 to 0.99.0

Adopt AI `0.99.0` and AI tool profiles `0.12.0` from one reviewed workspace
release. Apply schema module `0.65.0` before workers resume: it adds nullable
versioned selection columns to session/run rows. Existing rows remain unbound;
there is no automatic default migration. Portable snapshots retain routing
metadata but do not bypass ordinary restore quarantine or reauthorization.

Add `execution_selection` to Rust `CreateAiSessionInput` and `AiSessionView`
literals. GraphQL creation adds optional `executionSelection`; the session view
adds the immutable value and a separate explicit legacy pin mutation. Pascal
hosts receive the corresponding PascalCase fields and enum values. Install the
host resolver and lease-fenced reader for routed execution. An older service
without a resolver retains unbound behavior but rejects explicit choices.

Owner-authorized legacy pinning is possible only with exact descriptor and
settled explicit effort proof. Otherwise report typed unbound/unavailable state
and retain readable history; do not assign a default or reroute an existing
provider thread. Title workers should inspect the new selection getter before
choosing a provider. Handle the new `ModelReasoningEffort::Ultra` enum variant
without mapping unsupported providers to another effort. See the complete
[selection contract](docs/session-execution-selection.md).

Checkpoint argument hashing also explicitly sorts object keys under
`serde_json/preserve_order`, matching existing durable tool argument hashes.
This avoids rejecting completed broker results when dependency feature
unification preserves insertion order. Array order and all checkpoint fences
remain unchanged; completed tools are not replayed.

## 0.98.5

A durably persisted dynamic-tool result with no model-visible input now advances
the responder's lease proof before rejecting disclosure. Egress denial and audit
failure remain fail-closed; the coordinator can record uncertain recovery with
the renewed fence. No public Rust API, GraphQL SDL, schema module, configuration
or data migration is required. Grok SDK tool calls also report their normalized
lifecycle to the retained executor, preserving exact registered identities and
allowing successful durable tool results to finish and settle normally.

## 0.98.4

Inline dynamic and retained providers no longer stall when a heartbeat or live
output timer encounters a tool holding the shared run lease. Tool execution and
heartbeat row-version fencing remain serialized; cancellation and uncertain
recovery retain their existing semantics. No public API, GraphQL SDL, schema
module, configuration or data migration is required.

## 0.98.3

`provider-grok-acp` is additive and disabled by default. Its provider requires
an explicitly admitting host factory with verified isolation and bounded native
rounds. Complete actual usage can exceed its reservation estimate and is settled
in full, matching the existing Codex/ORM contract. Input admission is measured in
bytes, not tokens. Do not adopt an unpublished workspace revision to enable it. Registration requires
explicit effort and exact model/usage aliases. Existing coordinator authorization,
budget proofs and retained-session services remain authoritative. No DDL, data
backfill or existing provider configuration migration is required. See the
[admission contract](docs/local-harness.md#grok-acp-adapter-and-admission-boundary).

## 0.98.2

Hosts may install one `Arc<AiRunAuthorization>` with `with_run_authorization` on
`OrmAiSessionService` and `OrmAiRunDispositionService`. Implement the issuer using
a trusted authentication boundary that verifies the live authoritative user session,
preserves every reference binding, caps the deadline by session expiry and host policy,
and never extends interactive idle time. The wrapper admits only still-live user
credentials and finite deadlines of at most 24 hours. Delegated and sessionless grants
are rejected. No bearer or permission snapshot enters run storage.

Issuance happens only for new submissions and explicit retries, never acknowledgement
or automatic recovery of an old run. Per-tool, provider, checkpoint and current-principal
checks are unchanged; logout and permission changes remain authoritative. Without an
issuer, the original credential deadline is preserved as before.

The optional discovery cache ignores only `expires_at` when matching a principal's
metadata, allowing a new work deadline to reuse discovery. All other bindings remain
in the cache key. Loaded execution references still include the exact expiry, and
current-principal checks remain mandatory even on a cache hit.

Schema module **0.64.1** records these optional persistent deadline semantics. There
is no data migration, DDL, table, column, index, constraint, GraphQL SDL or protected
payload format change. Existing rows retain their deadlines; backups and restores do
not acquire new authority. Review the host issuer separately before opting in.

## 0.98.1

Hosts may opt into `AiCapabilityDiscoveryBroker::with_discovery_cache(ttl, maximum_searches)`
to reuse discovery candidates across runs of the same principal and AI session. Keep the broker
(or its clones) for the desired cache lifetime. The TTL is one second through seven days and
capacity is one through 1,024 bounded searches, with oldest-first eviction. The default remains
disabled. Each new run still creates a fresh `AiCapabilityBrokerSession` and describes a cached
candidate before execution; old loaded references do not become reusable. Describe revalidates
current metadata and authority, and execution retains all existing fences and resolver checks.
No data migration is needed; no durable schema, GraphQL SDL, backup or restore format changes.

## 0.98.0

Conversation bootstrap now includes nullable `AiConversationRunSummary::failure_disposition`
(`FailureDisposition` with Pascal naming), using the existing `AiRunDisposition`
enum. Acknowledged or retried failures retain their source terminal row for
audit, but clients must suppress failure actions when this field is present.
Rust struct initializers must supply the new field. No data migration is required;
the projection reads existing disposition records and does not change the schema.
Replay `run_failure_acknowledged` and `run_retry_queued` by `sourceRunId` and
retain the terminal disposition across older or duplicate failure events.
The bootstrap watermark remains a resume floor: projected state may lead it.

## 0.97.2

Codex 0.154 `deprecationNotice` notifications are admitted only while the
exact retained `thread/resume` response is pending. Summary and optional
details are bounded and discarded as a content-free runtime warning, sharing
the existing warning count and byte ceilings. They never establish resume
readiness or grant capabilities. No public API or data migration is required.

## 0.97.0 to 0.97.1: preserve remote tool authorization failures

Adopt `graphql-orm-ai` 0.97.1 from one reviewed full monorepo revision. Hosts
do not need to change their trait implementations. A
`ToolExecutionError::Authorization` now becomes `AiError::Forbidden`, and
`ToolExecutionError::Reauthorization` becomes
`AiError::ReauthorizationFailed`. The existing application-tool failure
classifier therefore exposes an authorization denial as the content-free,
non-retryable `authorization_denied` envelope instead of
`resolver_validation_failed`. Reauthorization failures remain outside that
safe retry envelope.

The AI schema module remains **0.64.0**. There is no database, data, GraphQL
SDL, protected-payload, backup, restore, or data backfill migration.

## 0.96.2 to 0.97.0: recoverable application-tool result budgets

Adopt `graphql-orm-ai` 0.97.0 and `graphql-orm-ai-tool-profiles` 0.11.0 from
one reviewed full monorepo revision. Bounded host transports should return
`ToolExecutionError::ResultBudgetExceeded` when they refuse an oversized
GraphQL response. The runtime preserves that proof as
`AiError::ResultBudgetExceeded`; application-tool execution emits the
content-free, retryable `result_budget_exceeded` failure envelope so the
provider can narrow or paginate its next request.

The same typed failure is returned when a successfully decoded result exceeds
the registered descriptor's `maximum_result_bytes`. Other transport,
resolver, disclosure, and authorization failures retain their prior
classification. The AI schema module remains **0.64.0**. There is no database,
data, GraphQL SDL, protected-payload, backup, restore, or data backfill
migration.

## 0.96.1 to 0.96.2: schema-aligned fixed-broker execution wrappers

Adopt `graphql-orm-ai` 0.96.2 from one reviewed full monorepo revision. No host
API or configuration change is required. Fixed-broker providers may now omit
empty `arguments`, `relationshipArguments`, `relationshipMaximumItems` and
`maximumItems` wrapper fields. `loadedReference` and at least one exact public
selection remain required.

Providers should copy only fields admitted by the exact `planSchema` returned
by describe. Flatten supplied scalar argument leaves into the broker's
name/value entries, and supply `maximumItems` only when the loaded plan schema
exposes that property. The final schema-derived compiler and fresh resolver
authorization remain authoritative.

The AI schema module remains **0.64.0**. There is no database, data, GraphQL
SDL, protected-payload, backup, restore, or data backfill migration.

## 0.96.0 to 0.96.1: bounded assistant-item lifecycle continuation

Adopt `graphql-orm-ai` 0.96.1 from one reviewed full monorepo revision. No host
API or configuration change is required. The Codex protocol actor now admits a
later `agentMessage` start that reuses an identifier previously completed as
the same side-effect-free item type inside the correlated turn. Hosts continue
processing its ordinary bounded text deltas and completion.

The actor separately counts tracked item starts, so identifier reuse cannot
bypass the 256-item turn ceiling. Duplicate-active identifiers, type changes,
reasoning, dynamic-tool and web-search reuse, malformed frames, and mismatched
turns remain rejected.

The AI schema module remains **0.64.0**. There is no database, data, GraphQL
SDL, protected-payload, backup, restore, or data backfill migration.

## 0.95.14 to 0.96.0: retained-plan recovery and no-dispatch retry proof

Adopt `graphql-orm-ai` 0.96.0 from one reviewed full monorepo revision. Hosts
that construct `AiRunRetryEvidence` must add `provider_dispatch_possible` from
committed reservation rows. Set it to `false` only when the exact run has no
reservation or every reservation is durably `released`/`expired`; use `true`
for reserved, committed, uncertain, unrecognized, or unavailable evidence.

The ORM provider-session service now atomically moves an incompatible active
binding into cleanup during disposition. Provider execution treats unavailable
bindings as a pre-dispatch deferral, allowing the ordinary cleanup worker to
record exact absence and the retry scheduler to bind the current descriptor.
Do not bypass deletion or copy an old cursor into a new descriptor. A deleted
generation may authorize the same run only when its committed budget rows also
prove that provider dispatch was impossible.

The AI schema module remains **0.64.0**. There is no database, data, GraphQL
SDL, protected-payload, backup, restore, or data backfill migration.

## 0.95.13 to 0.95.14: retained-resume warning interleaving

Adopt `graphql-orm-ai` 0.95.14 from one reviewed full monorepo revision. A host
waiting for `retained_resume_ready` may receive
`AiCodexAppServerInbound::RuntimeWarning` while the exact `thread/resume`
handshake is pending. Treat it as a content-free diagnostic and continue
reading; it is not resume evidence and does not replace the response, matching
started notification, or reviewed usage fallback.

The actor discards warning text, applies independent count and byte ceilings
to each resume or turn window, and rejects mismatched-thread, malformed,
new-thread, deletion, state-index, and idle warnings. No host configuration or
public data model changes.

The AI schema module remains **0.64.0**. There is no database, data, GraphQL
SDL, protected-payload, backup, restore, or data backfill migration.

## 0.95.12 to 0.95.13: retained web-search adoption on a fresh process

Adopt `graphql-orm-ai` 0.95.13 from one reviewed full monorepo revision. No
host API or configuration change is required. A newly initialized process
actor now adopts the retained session's exact web-search domain policy and
call ceiling when it encodes `thread/resume`; an actor with existing retained
state still requires exact equality.

The AI schema module remains **0.64.0**. There is no database, data, GraphQL
SDL, protected-payload, backup, restore, or data backfill migration.

## 0.95.11 to 0.95.12: retained-resume readiness and pre-dispatch proof

Adopt `graphql-orm-ai` 0.95.12 and `graphql-orm-ai-tool-profiles` 0.10.3 from
one reviewed full monorepo revision. A Codex process host must keep accepting
strict actor frames after `thread/resume` until
`AiCodexAppServerProtocolActor::retained_resume_ready` returns true. A
correlated response alone is not readiness: the matching `thread/started`
notification must also arrive in either order, unless the reviewed
content-free retained-usage snapshot completes the lifecycle.

Hosts may return `ProviderError::RetainedTurnRejected` only before writing the
business `turn/start` request. The Codex adapter converts that typed proof, and
the existing typed newly-bound rejection, into `RejectedBeforeDispatch`.
Reservations are released and retained cursors are fenced for cleanup. The run
closes as retryable `Failed/provider_pre_transport_failed`. Do not wrap a
write, timeout, protocol error, or other failure during or after `turn/start`;
those outcomes remain uncertain and recovery-required.

The AI schema module remains **0.64.0**. There is no database, data, GraphQL
SDL, protected-payload, backup, restore, or data backfill migration.

## 0.95.10 to 0.95.11: absence-proven descriptor replacement

Adopt `graphql-orm-ai` 0.95.11 from one reviewed full monorepo revision. No
host API or configuration change is required. After cleanup has persisted
exact provider absence and cleared the protected cursor, a later run may
replace the deleted generation under its current server-authored provider,
registration, policy, model, protocol, and capability descriptor. The
historical descriptor does not authorize or fence the replacement generation.

Live cursor resume still requires an exact complete descriptor match. Rebind
continues to revalidate every owner, session, scope, run, attempt, lease, row,
claim, cleanup-generation, absence, transcript, and current-descriptor fence.
If concurrent replacement wins first, the losing fresh empty provider session
is discarded and the run is safely deferred before business input or a tool
request is sent.

The AI schema module remains **0.64.0**. There is no database, data, GraphQL
SDL, protected-payload, backup, restore, or data backfill migration.

## 0.95.9 to 0.95.10: stable Codex cleanup namespace

Adopt `graphql-orm-ai` 0.95.10 from one reviewed full monorepo revision. No host
API or configuration change is required when the existing provider profile ID
continues to identify the same Codex state store. Cleanup now admits an older
durable descriptor by the stable local-provider profile and versioned cursor
kind after the protected cursor has been authenticated against that complete
descriptor. Mutable model, executable, sandbox, bootstrap, tool, reasoning,
registration-fingerprint, and app-server protocol values no longer strand
provider resources after an upgrade.

Those mutable values remain exact admission fences for empty-thread creation,
resume, and every turn. Cross-provider, cross-profile, and cross-cursor-kind
cleanup remains rejected before process launch. Hosts must not reuse one
provider profile ID for different state stores; drain retained sessions before
renaming a profile or moving its state namespace.

The AI schema module remains **0.64.0**. There is no database, data, GraphQL
SDL, protected-payload, backup, restore, or data backfill migration.

## 0.95.8 to 0.95.9: provider-native retained-thread absence proof

Adopt `graphql-orm-ai` 0.95.9 from one reviewed full monorepo revision. Existing
process implementations continue to compile because the new
`AiCodexAppServerRunProcess::confirm_thread_absent` method defaults to
`Unsupported`. A host that needs cleanup to recover when `thread/delete`
returns an unstructured already-absent error must implement that method by
driving only `AiCodexAppServerProtocolActor::begin_thread_absence_confirmation`,
its content-free continuation outcomes, and
`continue_thread_absence_confirmation` to a terminal absence confirmation.

Do not classify provider error codes or messages as not-found. Do not issue a
generic JSON-RPC request or expose raw `thread/list` results. The actor fixes
state-DB-only scanning across every source kind and both active and archived
partitions, stable creation ordering, exact cursor matching, pagination and
record ceilings, and empty-turn validation. It discards every title, preview,
path, and other thread field. A target-present outcome and every malformed,
failed, timed-out, repeated, or unbounded scan remain cleanup failures.

The AI schema module remains **0.64.0**. There is no database, data, GraphQL
SDL, protected-payload, backup, restore, or data backfill migration.

## 0.95.7 to 0.95.8: detached retained-session cleanup

Adopt `graphql-orm-ai` 0.95.8 from one reviewed full monorepo revision. No host
API or configuration change is required. A cleanup service may now launch a
fresh initialized Codex app-server process and delete the exact protected
retained-thread cursor without first resuming it. A successful empty correlated
response authoritatively completes deletion so the existing durable
provider-session state machine can issue its bounded rebind authorization.

Hosts must continue passing only protected cursors obtained through the durable
session service. The protocol actor still rejects invalid cursor kinds or
references, actors bound to another thread, active or pending work, concurrent
lifecycle operations, malformed or non-empty results, response mismatches, and
repeated deletion.

The AI schema module remains **0.64.0**. There is no database, data, GraphQL
SDL, protected-payload, backup, restore, or data backfill migration.

## 0.95.6 to 0.95.7: current-principal retained-session rotation

Adopt `graphql-orm-ai` 0.95.7 from one reviewed full monorepo revision. No host
API or configuration change is required. A retained provider-session claim now
atomically replaces its stored safe principal reference with the freshly
resolved current run reference after the service proves the same durable
session owner, exact scope, current access and protection policy, and run and
binding fences. A refreshed credential or login session for the same
authorized owner can therefore continue the retained provider thread.

Hosts must continue treating principal references as safe rehydration inputs,
not authority snapshots. Different owner/scope identity, revoked authority,
stale or concurrent fences, and failed current-principal resolution still fail
closed before a claim commits. Claim proof construction and redacted rotation
audit now occur inside each mutating state-machine transaction, so failure
rolls back instead of leaving an unowned `claimed` row.

The AI schema module advances **0.63.0 to 0.64.0** for the changed persistent
binding semantics. There is no entity, table, column, index, constraint,
protected-payload, GraphQL SDL, backup, restore, or data backfill migration.

## 0.95.5 to 0.95.6: incomplete Codex web-search result metadata

Adopt `graphql-orm-ai` 0.95.6 from one reviewed full monorepo revision. Hosts
need no API or configuration change. A schema-valid completed search attempt
may now carry an opaque text-result record without domain or URL metadata when
no page was retrievable, and its provider-observed page action may use bounded
credential-free HTTP. The completed call remains observable, while incomplete
and non-HTTPS records are omitted from the existing structured result vector.
The existing host-authored call ceiling is also frozen into each retained
thread and supplied as a trusted model instruction; no new configuration is
required.

The opaque array remains count- and byte-bounded. Present action and result
URLs must use HTTP or HTTPS without credentials and satisfy normalized-host
and active domain-policy validation before completion is admitted. Only
complete HTTPS records with valid references become typed host metadata. The
actor remains authoritative over the call ceiling. The AI schema module
remains **0.63.0**; there is no database, data, GraphQL SDL, protected-payload,
backup, or restore migration.

## 0.95.4 to 0.95.5: schema-compatible Codex notification envelopes

Adopt `graphql-orm-ai` 0.95.5 from one reviewed full monorepo revision. Hosts
need no API or configuration change. The strict Codex app-server actor now
matches the generated 0.148.0 server-notification union: the outer
`emittedAtMs` field may be absent for any allowlisted notification, while a
supplied field must remain a positive signed integer.

The exact method allowlist, required method-specific fields and lifecycle
timestamps, active thread/turn/item correlation, content bounds, warning
ceilings, and native-surface restrictions remain unchanged. The AI schema
module remains **0.63.0**; there is no database, data, GraphQL SDL, protected-
payload, backup, or restore migration.

## 0.95.3 to 0.95.4: schema-compatible Codex runtime warnings

Adopt `graphql-orm-ai` 0.95.4 from one reviewed full monorepo revision. Hosts
need no API or configuration change. The strict Codex app-server actor now
admits the generated 0.148.0 `warning` notification when its optional outer
`emittedAtMs` field is absent, but continues to require a valid positive signed
integer whenever Codex supplies that field.

The exception is restricted to a warning inside the existing correlated-turn
window. The warning remains content-free outside the actor, and its exact
params, active-thread match, message validation, count and byte ceilings are
unchanged. All other notifications still require `emittedAtMs`. The AI schema
module remains **0.63.0**; there is no database, data, GraphQL SDL,
protected-payload, backup, or restore migration.

## 0.95.2 to 0.95.3: bounded relationship-argument projection

Adopt `graphql-orm-ai` 0.95.3 and `graphql-orm-ai-tool-profiles` 0.10.2 from
one reviewed full monorepo revision. Existing hosts need no code change. A host
that opts into a restricted relationship-argument depth must rebuild exact
capability and provider-session bindings because the provider schema and its
fingerprint change.

The compact execution payload remains closed: omitted relationship paths
cannot carry arguments, while deep scalar paths and collection bounds remain
available. The AI schema module remains **0.63.0**; there is no database, data,
GraphQL SDL, protected-payload, backup, or restore migration.

## 0.95.1 to 0.95.2: compact closed selection allowlists

Adopt `graphql-orm-ai` 0.95.2 and `graphql-orm-ai-tool-profiles` 0.10.1 from
one reviewed full monorepo revision. Existing compact plan payloads are
unchanged: `selections` remains an array of exact public scalar paths. Hosts
that persist provider tool-definition fingerprints must rebuild those bindings
because the equivalent closed schema is encoded as a string enum rather than
repeated `oneOf`/`const` objects.

Selection, relationship, disclosure, authority, depth, cardinality, and result
budget enforcement are unchanged. The AI schema module remains **0.63.0**;
there is no database, data, GraphQL SDL, protected-payload, backup, or restore
migration.

## 0.95.0 to 0.95.1: forward-compatible Codex web-search completion

Adopt `graphql-orm-ai` 0.95.1 from one reviewed full monorepo revision. Hosts
do not need to change their API implementation. A completed non-search action
may now expose `Some("")` through the existing optional query field. The
structured result vector contains only recognized, fully validated text-result
metadata; opaque future result types and unexposed extension fields are
bounded but do not cross that typed boundary.

Search authority, egress proof, domain policy, call ceilings, strict lifecycle
correlation, and recognized-result URL/domain validation are unchanged. The AI
schema module remains **0.63.0**; there is no database, data, GraphQL SDL,
protected-payload, backup, or restore migration.

## 0.94.0 to 0.95.0: retained dynamic tools with governed built-ins

Adopt `graphql-orm-ai` 0.95.0 from one reviewed full monorepo revision. Hosts
may now use `AiReadOnlyAgentTurnPlan::new_experimental_dynamic_tools` for an
initial provider-retained request that combines registered application tools
with provider built-ins already validated by `AiProviderCallPlan`.

No new authority is implied by coexistence. Continue supplying each built-in's
provider capability, resolved-rule permission, separate egress manifest,
bounded call ceiling, atomic budget capacity, and lifecycle usage accounting.
Existing dynamic-tool requests without built-ins are unchanged. The AI schema
module remains **0.63.0**; there is no database, data, GraphQL SDL,
protected-payload, backup, or restore migration.

## 0.93.2 to 0.94.0: shape-aware capability discovery

Adopt `graphql-orm-ai` 0.94.0 and `graphql-orm-ai-tool-profiles` 0.10.0 from one
reviewed full monorepo revision. Recompile capability indexes and refresh
retained provider-session bindings because index contract version `2` changes
entry, index, and index-set fingerprints.

Search request APIs are unchanged. Fixed-broker descriptions add bounded
`resultRecordCost` planning metadata. The AI schema module remains **0.63.0**;
there is no database, data, GraphQL SDL, protected-payload, backup, or restore
migration.

## 0.93.1 to 0.93.2: consistent current-policy browser preview gates

Adopt `graphql-orm-ai` 0.93.2 from one reviewed full monorepo revision. The AI
schema module remains **0.63.0**. There is no database, data, table, column,
index, constraint, backfill, protected-payload, GraphQL SDL, backup, or restore
migration.

Hosts do not need to change an API implementation. Failed tool-call previews
now require an exact current descriptor with `browser_result_preview` enabled
and a fresh successful host tool-policy preauthorization, matching successful
preview behavior. Egress-denied rows no longer produce a browser preview.
Existing `AiToolResultPreviewAuthorizer` implementations that do not override
`authorize_and_project_arguments` continue returning `None` for arguments.

## 0.93.0 to 0.93.1: public web-search configuration export

Adopt `graphql-orm-ai` 0.93.1 from one reviewed full monorepo revision. The AI
schema module remains **0.63.0**. There is no database, data, GraphQL SDL,
protected-payload, backup or restore migration. The only change is the missing
crate-root re-export for `AiCodexAppServerWebSearchTurnConfig`; consumers can
now name the existing public retained-process trait argument.

## 0.92.0 to 0.93.0: opt-in Codex app-server native web search

Adopt `graphql-orm-ai` 0.93.0 from one reviewed full monorepo revision. The AI
schema module remains **0.63.0**. There is no database, data, table, column,
index, constraint, backfill, GraphQL SDL, protected-payload, backup or restore
migration.

Existing registrations remain search-disabled. A reviewed host opts in with
`AiCodexAppServerLaunchProfile::with_web_search(true)`, applies that exact
profile's `codex_arguments()`, and implements
`AiCodexAppServerRunProcess::create_empty_thread_with_web_search` for retained
threads. The default trait implementation accepts only `None` and preserves
existing disabled-search implementations.

Enabled requests must include exactly one `ModelBuiltinTool::WebSearch`, an
ordinary WebSearch egress proof, and `maximum_builtin_tool_calls`. `PublicWeb`
and `AllowedDomains` are supported. `BlockedDomains` remains unsupported
because the reviewed native app-server protocol exposes no exclusion filter.
The protocol actor emits `AiCodexAppServerInbound::WebSearchLifecycle` with
typed bounded result metadata; process implementations map those events to
the provider-neutral built-in start/completion stream used for usage and
pricing.

The app-server does not accept the built-in call ceiling as a wire setting.
The actor rejects a start beyond the host ceiling, but that over-limit native
operation may already have begun before its start notification is observed.
Search result bodies also enter model context before completion metadata is
delivered. Hosts must describe those limits honestly and must not present
post-result validation as pre-context classification.

## 0.91.1 to 0.92.0: owner-authorized tool arguments and safe failures

Adopt `graphql-orm-ai` 0.92.0 from one reviewed full monorepo revision. The AI
schema module remains **0.63.0**. There is no database, data, table, column,
index, constraint, backfill, protected-payload, backup, or restore migration.

The existing `aiToolCallResultPreview` GraphQL object adds nullable
`arguments`. Successful `preview` values are unchanged. A durably failed
read-only call can now return the crate-authored public failure envelope as
`preview`, including its stable code and retryable flag, instead of returning
no object. Clients should render that envelope as a safe error and must not
infer resolver details that are absent from it.

`AiToolResultPreviewAuthorizer` implementations may override the new
`authorize_and_project_arguments` method. Its default returns `None`, so
existing implementations remain default-deny. Hosts opting in must project
only arguments safe for the rehydrated current browser principal and must
withhold secrets. Existing direct `AiToolCallResultPreviewView` struct literals
must initialize the new `arguments` field.

## 0.91.0 to 0.91.1: Codex FixedBroker projection and retained session admission

Adopt `graphql-orm-ai` 0.91.1 from one reviewed full monorepo revision. The AI
schema module remains **0.63.0**. There is no database, data, table, column,
index, constraint, backfill, GraphQL SDL, protected-payload, backup or restore
migration.

Hosts using the Codex app-server adapter should rerun readiness against their
complete capability surface. The adapter now projects the crate-authored
FixedBroker discovery, describe, and execute definitions without rewriting
their bounded nullable scalar `type` arrays. Codex 0.148.0 was measured to
accept the preserved form and deliver the offered dynamic tool directly.

No host API changes are required. Unknown, duplicate, non-nullable, structural,
or otherwise malformed type unions continue to fail closed before a provider
turn. Keep the closed launch profile, full-surface readiness guard, and
negative native-item checks unchanged.

Codex app-server hosts that persist
`AiProviderSessionDescriptor::new_with_capability_binding` descriptors must
install the same exact `AiProviderCapabilitySessionBinding` on the immutable
`AiCodexAppServerRegistration` before constructing the provider and cleanup
service. The registration rejects a binding unless its model and reasoning
effort are admitted and its embedded registration identity equals the exact
effort-bound executable, sandbox, launch-profile, bootstrap, and adapter
identity.

The admission overlay deliberately does not alter that underlying identity:
the binding already incorporates it, avoiding a circular fingerprint. Hosts
must not accept or reconstruct a bare final fingerprint. Existing raw
registration descriptors remain compatible.

## 0.90.1 to 0.91.0: agql-auth 0.18.0 type-universe alignment

Adopt `graphql-orm-ai` 0.91.0 from one reviewed full monorepo revision and
align every direct `agql-auth` dependency to version 0.18.0 at merged revision
`527d15d28e3c295a6f6b5e6d74559a7aecdc1322`. The new typed authorization-role
metadata is additive to the public principal type. The schema module remains
**0.63.0**; no database, data, provider, GraphQL SDL, protected-payload,
backup, restore, or runtime migration is required.

## 0.90.0 to 0.90.1: agql-auth 0.17.1 type-universe alignment

Adopt `graphql-orm-ai` 0.90.1 from one reviewed full monorepo revision and
align every direct `agql-auth` dependency to version 0.17.1 at merged revision
`b792241b7d9bb46bad81dde4534ae5b39857f614`. The change is dependency-only for
the AI crate. The schema module remains **0.63.0**; no database, data, provider,
GraphQL SDL, protected-payload, backup, restore, or runtime migration is
required.

## 0.89.0 to 0.90.0: agql-auth 0.17 type-universe alignment

Adopt `graphql-orm-ai` 0.90.0 from one reviewed full monorepo revision and
align every direct `agql-auth` dependency to version 0.17.0 at merged revision
`82650a447f3b6875160254fa1293b3a0e305c224`. The change is dependency-only for
the AI crate; no schema, data, provider, backup, restore, or runtime migration
is required.

## 0.88.0 to 0.89.0: agql-auth 0.16 type-universe alignment

Adopt `graphql-orm-ai` 0.89.0 from one reviewed full monorepo revision and
align every direct `agql-auth` dependency to version 0.16.0 at merged revision
`3bc38cd94794f1e868a9cc3a5551047b95a32105`. The AI prelude publicly
re-exports `CurrentPrincipalResolver`, `PrincipalReference`, and
`ResolvedPrincipal`, so resolving another source revision would create a
different public Rust type universe even though these type contracts are
otherwise unchanged.

The AI schema module remains **0.63.0**. There is no database, data, table,
column, index, constraint, backfill, GraphQL SDL, protected-payload, backup or
restore migration. AI authorization, principal rehydration, and provider
behavior are unchanged.

## 0.87.0 to 0.88.0: direct GPT-5.6 dynamic tools on Codex 0.148.0

Adopt `graphql-orm-ai` 0.88.0 from one reviewed full monorepo revision. The AI
schema module remains **0.63.0**. There is no database, data, table, column,
index, constraint, backfill, GraphQL SDL, protected-payload, backup or restore
migration.

Hosts must continue applying
`AiCodexAppServerLaunchProfile::codex_arguments()` unchanged. On Codex 0.148.0,
the profile now omits only `--disable code_mode_host`: an otherwise identical
GPT-5.6 Luna probe completed without calling its offered direct tool when that
argument was present, and emitted `dynamicToolCall` / `item/tool/call` when it
was absent. Do not infer that Code Mode or another native surface is admitted.
The actor still sends `features.code_mode_host=false`,
`features.code_mode=false`, `features.code_mode_only=false`, and every other
closed feature setting per thread; the process sandbox and protocol actor
continue to deny shell, file, MCP, browser, hosted-search, collaboration,
image, and arbitrary server-request items.

Before changing Codex versions, run a retained direct-tool readiness probe and
the negative native-item lifecycle tests. A non-dynamic route or any native
item must fail readiness rather than falling back to Code Mode or execution.

## 0.86.0 to 0.87.0: retained dynamic-tool readiness input

Adopt `graphql-orm-ai` 0.87.0 from one reviewed full monorepo revision. The AI
schema module remains **0.63.0**. There is no database, data, table, column,
index, constraint, backfill, GraphQL SDL, protected-payload, backup or restore
migration.

Hosts that readiness-test an installed Codex app-server may construct a
bootstrap-fingerprint-bound retained turn with
`AiCodexAppServerTurnInput::retained_dynamic_tool_readiness_probe`. Supply the
same complete dynamic-tool definitions and reasoning effort used to create the
empty retained thread, plus the exact tool ID that the model must select. The
constructor only validates input; it does not grant process, provider,
application-tool, egress or result authority. After the actor admits that
exact call, use `dynamic_tool_readiness_response` to return the sole fixed
`{"ready":true}` result, finish the turn and delete the thread. The actor
rejects this response on an ordinary turn or another tool, and the result
cannot contain application data. Keep the probe inside the reviewed host
sandbox.

## 0.85.0 to 0.86.0: metered stateless native-item refusal

Adopt `graphql-orm-ai` 0.86.0 and `graphql-orm-ai-tool-profiles` 0.9.0 from one
reviewed full monorepo revision. The AI schema module remains **0.63.0**. There
is no database, data, table, column, index, constraint, backfill, GraphQL SDL,
protected-payload, backup or restore migration.

An adapter may end a dispatched stream with
`ProviderError::StatelessNativeItemRejected` only after it has emitted an
authoritative `Usage` and `ResponseCompleted`, and only when its deployment
contract proves the refused provider-native item was contained. The executor
accepts that claim only for `ModelContinuationMode::StatelessReplay` with no
provider cursor, assistant text, citation, application-tool event,
provider-hosted-tool event, or unknown event. It settles the authoritative
usage, commits the reservation, and returns
`AiError::StatelessNativeItemRejected`. Do not use either variant for a parser
error, incomplete stream, retained session, unmetered response, or an operation
that might have escaped the provider sandbox.

The read-only and supervised coordinators close this proof as `Failed` with
outcome code `provider_native_item_rejected`. That code is explicitly admitted
by `classify_run_retry` when no assistant output exists, so the failure record
offers a new run over the same user message. All generic provider errors still
close for recovery because their effects remain uncertain. Clients that
previously rendered this exact adapter refusal as
`provider_turn_uncertain` should render the new bounded failure code and expose
their existing retry action.

## 0.84.0 to 0.85.0: executable federated bounded capability delivery

Adopt `graphql-orm-ai` 0.85.0 and `graphql-orm-ai-tool-profiles` 0.8.0 at one
reviewed full monorepo revision. The AI schema module remains **0.63.0**. There
is no database, data, table, column, index, constraint, backfill, GraphQL SDL,
protected-payload, backup or restore migration.

The delivery types introduced in 0.81 now have an ordinary durable execution
path. Build one complete current index per owning logical target, combine them
with `AiCapabilityIndexSet::compile`, and supply the set through
`AiCurrentCapabilityIndexSet`. Use the aggregate set fingerprint for the
delivery surface and retained session binding. Do not synthesize a combined
schema/catalogue fingerprint; global capability-ID collisions fail readiness.
Existing single-index implementations retain a compatibility adapter.
`AiCapabilityAuthorityPolicy::authorize` now also receives the exact owning
`AiCapabilityIndex`; use its logical target and fingerprints when applying
current target policy. Do not infer an owner from capability naming.

Build the exact currently eligible read definitions, then construct one
`AiCapabilityDeliveryTurn::select`. Build the provider request from
`delivery.current_surface()` using
`AiProviderCallPlan::new_with_capability_surface`, and attach a clone of the
same delivery value with `AiReadOnlyAgentTurnPlan::with_capability_delivery`.
Do not construct or edit broker definitions.

Client-deferred installation is required after every accepted discovery,
including a discovery that returns no currently permitted candidates. The
crate then clears previously installed generated definitions and retains only
the exact static bootstrap and discovery definitions.

Override
`AiReadOnlyAgentTurnPlanner::continuation_plan_with_capability_delivery` when
using capability delivery. The optional value is the crate-owned run state
that survived the preceding turn. After client-deferred discovery it already
contains the exact loaded definitions. Use its `current_surface()` with
`AiProviderCallPlan::new_continuation_with_capability_surface`, then attach a
clone of that same delivery turn. Recreating state under the same public
fingerprint, retaining an earlier surface, or returning a plan without the
delivery turn fails closed.

Hosts that constrain tools through hierarchical agent rules must admit the
exact broker-definition fingerprints present in the selected surface as
approval-free read tools. This grants no application authority: discover and
describe return bounded metadata, and execute still performs fresh principal,
policy, target/schema/catalogue/capability, resolver, disclosure, egress,
budget and fence checks.

Size loop limits for delivery amplification. A novel fixed-broker capability
uses discover, describe and execute (three application-tool calls); a
completed-turn adapter also needs a provider continuation for each result,
while an in-turn dynamic adapter can keep the same provider turn open. A
still-loaded capability reuses execute only. Client-deferred use adds discovery
and one continuation before the exact tool call. All calls count against the
existing tool-call, provider-turn, duration, budget and rule ceilings;
increasing them is a host policy decision, never an automatic library bypass.

Size `AiCapabilityDeliveryLimits::maximum_describe_bytes` together with the
ordinary application-tool result and provider-input ceilings. It bounds the
complete on-demand planning contract (512 KiB by default); a larger exact
schema is omitted with `planSchemaAvailable: false`, never truncated.

Changing delivery mode, index set, static bootstrap tools, projection, model,
reasoning effort or registration identity changes the provider capability
session binding. Retained sessions with a different binding remain
cleanup-only and must reach exact absence before rebind. Process restart loses
only the bounded non-authoritative broker cache: a later describe/execute
returns a safe stale-selection result and the model must rediscover.

## 0.83.0 to 0.84.0: budget reclamation and pre-transport denial (schema 0.62.0 to 0.63.0)

### Schema module

The AI schema module advances **0.62.0 to 0.63.0**. It adds **no entity, no
column, and no constraint**, and needs **no data migration or backfill**.
`graphql_orm_ai_budget_reservations` exposes `scope_kind`, `scope_id`,
`tenant_id`, and `expires_at` to typed internal predicates and gains the composite index
`idx_graphql_orm_ai_budget_reservations_scope_state`
(`scope_kind, scope_id, tenant_id, state, expires_at`), so the new stranded-reservation
report is a bounded indexed read rather than a table scan. Existing rows and
events remain readable at the previous module version and after the upgrade.
Apply and verify the module before serving traffic.

### Source-breaking changes

`AiConfigurationAction` gained the variant `ManageBudgetReclamation`. Any
exhaustive `match` in a host `AiConfigurationAccessPolicy` must handle it.
Authorize it only for the administrators you would trust to charge an
unprovable provider turn to a budget; a host that does not want the surface
returns `false` and it stays closed.

`AiConfigurationService` gained `budget_scope_capacity` and
`reclaim_budget_reservation`. Both have fail-closed default implementations
that return `AiError::InvalidConfiguration`, so an existing custom
implementation still compiles and does not silently gain the surface.

### New public API

- `AiBudgetScopeCapacityView`, `AiBudgetPolicyCapacityView`, and
  `AiBudgetReservationCapacityView` are the redacted capacity views. They carry
  capacity accounting, reservation state, expiry, owning-run linkage and CAS
  versions only; never a prompt, transcript, provider payload, principal
  identity, or credential. `reclaimable` identifies a deployment/time/run
  candidate only; mutation authorization, recent MFA, CAS, scope and stored
  graph integrity are rechecked separately.
- `ReclaimAiBudgetReservationInput { scope, reservation_id, expected_version }`.
- `AiBudgetReclamationLimits::new(minimum_expired_age, maximum_reservation_scan)`
  and `OrmAiConfigurationService::with_budget_reservation_reclamation`.

### New GraphQL

`AiConfigurationQueryRoot` gains `aiBudgetScopeCapacity(scope)`, authorized by
the existing `ReadBudgetPolicies` action. `AiConfigurationMutationRoot` gains
`reclaimAiBudgetReservation(input)`, authorized by `ManageBudgetReclamation`
plus recent MFA plus the deployment opt-in. No existing field changed.

To enable reclamation:

```rust,ignore
let configuration = OrmAiConfigurationService::new(/* ... */)
    .with_budget_policy_management(policy_limits)
    .with_budget_reservation_reclamation(AiBudgetReclamationLimits::new(
        time::Duration::hours(6),
        200,
    )?);
```

Without that call, `aiBudgetScopeCapacity` still works and every reservation
reports `reclaimable: false`, while `reclaimAiBudgetReservation` fails closed
as invalid configuration.

### Behavioural changes with no API change

A run returning the proof-bearing `AiError::PreTransportBudgetDenied` now
terminates `Failed` with outcome code `provider_budget_denied`. The executor
may produce that variant only when reservation failed before dispatch or when
an already-created reservation was durably released before dispatch. It
previously terminated `RecoveryRequired` with `provider_turn_uncertain`, which
told users a proven local refusal could not be confirmed and made the run
permanently unretryable. `provider_budget_denied` is on the retryable failure
allowlist, so `AiRunFailure.admission` is `AiRunRetryAdmission::Allowed` and a
client may author a new run for the same durable user message once capacity
exists. A client that keys UI text off `provider_turn_uncertain` for this case
must move it to the new code. The supervised coordinator makes the same
distinction. Generic `AiError::BudgetDenied`, including post-transport dynamic
tool-call and rule ceilings, remains uncertain and must not use this path.

A provider call whose post-reservation authorization binding fails now releases
its reservation. Nothing had been dispatched, so the release is provable.

### What deliberately did not change

Reclamation commits; it never releases. An `uncertain` or `reserved`
reservation carries no durable proof that the provider was not reached, so
releasing it would fabricate an absence proof. Committing the held estimate can
only over-count.

Reclamation therefore **does not create headroom**: the reserved column falls
by exactly the amount the committed column rises, and `reserved + committed`
against the ceiling is unchanged. A deployment whose ceiling is already
exhausted by stranded reservations raises or replaces the policy through
`upsertAiBudgetPolicy`. The value of reclamation is that held capacity becomes
accountable, reportable, and finite instead of permanently unreachable, and
that the condition is now observable before it becomes an outage.

Reclamation is not automatic. Expired-lease recovery and every other
maintenance pass are unchanged. Automating a commit would free no headroom
while adding an unattended writer of authoritative usage facts attributed to an
absent principal; the decision to charge an unprovable turn stays with an
authorized, MFA-current, audited human.

## 0.82.0 to 0.83.0: settled retained Codex interruption

Adopt `graphql-orm-ai` 0.83.0 at one reviewed full monorepo revision.

### Schema module

The AI schema module advances **0.61.0 to 0.62.0** as a persistent-semantic
version. There is no DDL, table, column, index, constraint, protected-payload,
row-rewrite, or backfill change. Apply and verify the module while AI workers
are stopped, then restart all workers on the same revision. The semantic bump
records that an existing provider-session binding can now advance its durable
watermark and transcript fingerprint after a settled interrupt.

### Provider adoption

`AiProviderRunInterruptOutcome` gains the non-exhaustive
`RequestedSettled` variant. Ordinary adapters should continue returning
`Requested`; only an adapter with exact acknowledged-interrupt, unresolved-tool
absence, and provider-thread discard proof may report the new variant.

`AiRuntime::interrupt_all_provider_runs` keeps its existing count result. The
new `interrupt_all_provider_runs_with_settlement` returns the aggregate proof
for coordinator implementations. A caller must still apply durable evidence;
provider acknowledgement alone never permits retaining a thread.

The Codex app-server proof is version-observed for `codex-cli 0.148.0` with
`gpt-5.4`, not guaranteed by the empty `turn/interrupt` response. Re-run the
documented interrupt probe before changing the Codex version or admitted model.
The adapter fails closed when a dynamic call remains in flight or starts after
interruption begins. The ORM implementation then transactionally rechecks the
cancelled run, exact claim, message watermark, and absence of an assistant
message, tool call, or checkpoint before retaining the binding. A failure uses
the existing disclosed cleanup-required path.

The interrupted user message remains in Codex and in the durable transcript,
with no assistant reply. That unanswered prompt is expected and is incorporated
into the provider-session transcript fingerprint before a later run resumes.

## 0.81.0 to 0.82.0: session reliability and failure disposition

Adopt `graphql-orm-ai` 0.82.0 at one reviewed full monorepo revision.

### Schema module

The AI schema module advances **0.60.0 to 0.61.0** and adds one entity,
`graphql_orm_ai_run_failure_dispositions`, with a unique index on
`source_run_id` and a session/decision index. Apply and verify the module
before serving traffic. There is no backfill, no column change to an existing
table, and no protected-payload migration. Existing rows and events remain
readable.

### Source-breaking changes

`AiAgentProviderTurnExecutor::interrupt_run` now returns
`AiRunInterruptSettlement` instead of `()`. Existing implementations that
interrupt without proving settlement should return
`AiRunInterruptSettlement::RequestedUnsettled`, and one that finds no live
resource should return `NotActive`. Do not return `Settled` unless the adapter
can prove the interrupted turn left the provider's retained thread consistent
with the durable transcript; `retains_thread()` is the only thing that keeps a
binding, and it fails closed.

`AiSessionEventEnvelope` gained a nullable `closed` field. Build envelopes with
`AiSessionEventEnvelope::delivered` or `AiSessionEventEnvelope::ended` instead
of struct literals.

### Behavioural changes with no API change

`conversation_bootstrap` no longer returns `Conflict` while an assistant is
streaming. Its `watermark` is now documented as a **resume floor** rather than
an equality point. Subscribe with `after_sequence = watermark`; no event at or
below it is missing, and the message window never leads it, but run and
tool-call rows may already reflect an event after it. Apply replayed events by
identifier so re-applying one the snapshot already reflects is idempotent. A
client that assumed every replayed event was unseen must be updated.

Session-event streams now tolerate a briefly unavailable authorization
dependency within a bounded per-session jittered grace window, and emit a typed
close envelope before ending. Authoritative denials are unchanged: the stream
still fails immediately, and the existing `AiError` still follows the close
envelope, so a client reading only errors keeps working.

A run whose provider-session cleanup stays pending past its retry allowance now
closes as `Failed` with `provider_session_cleanup_unavailable` instead of
expiring into `RecoveryRequired`. That code is retryable, because nothing
executed.

### New GraphQL surface

`retryAiRun` and `acknowledgeAiRunFailure` are additive; regenerate typed and
PascalCase clients. Install `Arc<dyn AiRunDispositionService>` in schema data
or both mutations return a configuration error. `OrmAiRunDispositionService`
is the generated-ORM implementation.

Four event types are additive on the existing session stream:
`run_retry_queued`, `run_failure_acknowledged`, `provider_session_reset`, and
`provider_session_rebound`. Clients that reject unknown event types must be
updated to ignore them.

The `run_failed` and `run_recovery_required` payloads advance from the tagged
`...-v1` shape to `...-v2` and carry a `failure` record. Readers accept both
shapes; a v1 payload written before this release stays readable.

## 0.80.0 to 0.81.0: capability discovery and durable provider loops

Adopt `graphql-orm-ai` 0.81.0 and
`graphql-orm-ai-tool-profiles` 0.6.0 at one reviewed full monorepo revision.
The AI schema module remains `0.60.0`: there is no database/data/table/column/
index/constraint/backfill or protected-payload migration. Do not rerun or
invent a schema module. The new `aiConversationBootstrap` field is an additive
GraphQL API change; regenerate typed clients and PascalCase clients if used.

This pre-1.0 minor is source-breaking for public struct literals. Add
`defer_loading: false` to direct `ModelToolDefinition` literals. Direct
`OpenAiProviderConfig` literals add `native_tool_search_models`; prefer
`OpenAiProviderConfig::new`. Direct `ProviderCapabilities` literals add
`capability_delivery_modes` or use `..Default::default()`. Provider trait
implementations may retain the default dispatch bridge, but production
adapters should implement `prepare_dispatch` for every validation step they
can prove occurs before transmission.

Rebuild all generated capabilities and use compact v3 plan definitions as
described in the tool-profile migration guide. Use
`select_capability_delivery_mode` and `prepare_capability_delivery_surface`;
prompt text must not select a mode. Opt native OpenAI tool search in only for
exact reviewed compatible model IDs:

```rust
let config = OpenAiProviderConfig::new(secret_ref)
    .with_native_tool_search_models(["gpt-5.4".to_owned()])?;
```

OpenAI strict projection is crate-owned. Keep the canonical JSON Schema
unchanged and pass it in `ModelToolDefinition`; the adapter projects optional
values to a reversible required/nullable form and normalizes returned
arguments before the canonical validator and ordinary tool broker.

Retained provider definitions are compatibility-sensitive. Build
`AiProviderCapabilitySessionBinding` from the selected mode, canonical index,
static bootstrap tools, projection version, exact model/effort and underlying
registration identity, then use
`AiProviderSessionDescriptor::new_with_capability_binding`. Existing 0.80
sessions lack that complete registration fingerprint and are cleanup-only:
stop assigning new turns, invoke the persisted provider-kind/registration
deletion adapter through the ordinary cleanup worker until exact absence is
recorded, then bind a new session. Never rewrite a stored cursor or fingerprint.

Before declaring workers ready after deployment or restart:

1. Apply/verify `AiSchemaModule` 0.60.0.
2. Run `OrmAiRunService::recover_expired_leases` to convergence and reconcile
   approval/subscription cancellation and terminal events.
3. Drain `AiProviderSessionService::claim_cleanup` work, selecting the deletion
   adapter from each persisted descriptor, and record exact absence or bounded
   retry backoff.
4. Compile/verify the current schema, semantic catalogue, compact index,
   target policy and provider registrations.
5. Start ordinary bounded recovery and cleanup loops before accepting run
   claims. Migration completion alone is not readiness.

Provider inference manifests must come from the final
`AiProviderCallPlan::egress_requirement`, after the opaque continuation and
exact loaded definitions are installed. A pre-dispatch rejection is retryable
and releases unused budget. A failure after possible transmission remains
uncertain and follows the retained-session recovery policy.

## 0.80.0: model reasoning effort (schema 0.59.0 to 0.60.0)

Adopt `graphql-orm-ai` 0.80.0 at one reviewed full monorepo revision and apply
`AiSchemaModule` 0.60.0. The module adds a non-null
`AiBudgetReservationRecord.reasoning_effort` column with database default
`unspecified`. Existing reservations, protected provider-result format 1, and
protected continuation formats 1/2 therefore retain the pre-0.80
provider-default behavior. New protected provider results use format 2 and new
continuations use format 3 so their selected effort participates in protected
checkpoint fingerprints. No prompt, reasoning, token, cursor, tool, or result
content is migrated.

This pre-1.0 minor is source-breaking for public struct literals. Add
`reasoning_effort: ModelReasoningEffort::Unspecified` to existing
`ModelRequest` and `AiBudgetReservationRequest` literals. Prefer
`OpenAiProviderConfig::new`; direct config literals must add
`reasoning_effort_profiles`. Direct `ProviderCapabilities` literals must add
the same field or use `..Default::default()`. Implementations of
`AiCodexAppServerRunProcess::create_empty_thread` must accept and preserve the
new typed effort argument. Calls to
`AiCodexAppServerProtocolActor::start_persistent_empty_thread` must pass the
validated selected effort.

Build exact reviewed profiles rather than assuming a universal model matrix:

```rust
use graphql_orm_ai::{
    ModelReasoningEffort as Effort, ModelReasoningEffortProfile,
};

let profile = ModelReasoningEffortProfile::new(
    "gpt-5.6-sol",
    [Effort::None, Effort::Low, Effort::Medium, Effort::High,
     Effort::XHigh, Effort::Max],
    Effort::Medium,
)?;
```

Install native profiles with
`OpenAiProviderConfig::with_reasoning_effort_profiles(vec![...])`. Install one
exact logical-model profile in each Codex registration with
`AiCodexAppServerRegistration::with_reasoning_effort_profile(profile)`. Read
the admitted UI set and default from
`AiRuntime::provider_capabilities(kind)` and
`ProviderCapabilities::reasoning_effort_profile(model)`; do not accept a
browser-authored string outside `profile.supported()`. `Unspecified` is not an
explicit supported option: it means omit the provider override and use the
registration/provider default. Explicit `None` remains a different value.

For every initial and continuation plan, set the same selected value on
`ModelRequest::reasoning_effort` and
`AiBudgetReservationRequest::reasoning_effort`. Custom budget services must
use `AiBudgetReservation::new_reserved_with_reasoning_effort` when restoring
an explicit selection, then
`authorize_provider_call_with_reasoning_effort`. The compatibility methods
authorize only `Unspecified`. The crate binds effort into request hashes,
budget proof, provider-result checkpoints, continuation checkpoints and
provider-session fencing; a planner must not rewrite it during retry or
recovery.

Codex app-server generated schema places the optional override at
`turn/start.params.effort` and describes it as applying to the current and
subsequent turns. Retained sessions are therefore effort-frozen. Construct the
descriptor with the effort-bound value:

```rust
let registration_fingerprint =
    registration.provider_session_fingerprint(selected_effort)?;
let descriptor = AiProviderSessionDescriptor::new(
    ProviderKind::LocalHarness,
    registration.provider_profile_id(),
    registration.logical_model(),
    registration_fingerprint,
    registration.protocol_version(),
    transcript_fingerprint,
)?;
```

Do not use `registration.identity()` as the descriptor fingerprint. Changing
the effort or reviewed profile must enter the existing cleanup/absence/rebind
flow and create a new empty thread; it must never resume the old cursor.
Registration identity is now v4, so every pre-0.80 Codex retained cursor is
incompatible with execution even when the new selection is `Unspecified`.
Before a rolling upgrade, stop creating Codex sessions and drain them with the
old deployment, or let 0.80's deletion service consume the legacy v3
fingerprint as cleanup-only evidence. Wait for exact absence, then issue the
ordinary rebind and create a descriptor with
`provider_session_fingerprint(selected_effort)`. Do not mix old and new
workers on one resumable cursor.

A reviewed host GPT-5.6 profile may register `gpt-5.6-sol`,
`gpt-5.6-terra`, and `gpt-5.6-luna` with the explicit set `none`, `low`,
`medium`, `high`, `xhigh`, `max` and default `medium`, as documented by the
[OpenAI GPT-5.6 guide](https://developers.openai.com/api/docs/guides/latest-model).
That is deployment registration data, not a hard-coded library catalogue.
The Codex generated schema itself accepts a non-empty string; the crate's
closed enum and exact profile provide the narrower provider-specific
projection. Keep visible summary selection independently disabled or
capability-checked.

## 0.79.0: safe tool failures and provider-session deferral (schema remains 0.59.0)

No database, data, GraphQL SDL, backup, restore or AI schema-module migration
is required. Existing provider-session cursors do not need to be drained.

Adopt `graphql-orm-ai` 0.79.0 with `graphql-orm` 0.23.0,
`graphql-orm-ai-tool-profiles` 0.5.0, and `graphql-orm-operation-catalog`
0.3.0 at one reviewed full monorepo revision. Rebuild generated query
capabilities so server-fixed object lists compile without paging arguments.

Hosts that inspect `AiError` should match `ProviderSessionDeferred` for a
later run that arrives while the previous retained cursor is cleaning up.
That run is retry-scheduled; do not treat it as `RecoveryRequired`. After
exact absence, the existing `RebindAllowed` path creates a fresh empty
thread. The host planner still supplies the next turn from the durable
transcript watermark.

Safe dynamic-tool failures return
`{ "version": 1, "ok": false, "code": "...", "retryable": ... }` to the
provider. Do not parse raw `AiError` strings for model-visible text.

## 0.78.5: typed newly-bound Codex turn rejection (schema remains 0.59.0)

No database, data, GraphQL SDL, backup, restore or AI schema-module migration
is required. Existing provider-session cursors do not need to be drained.

A retained first turn may now carry the exact registration bootstrap blocks
in `ModelRequest::instructions` or leave that field empty. Hosts that already
copy the frozen bootstrap into the planning request do not need a definition
rewrite, activation flag, raw constructor, or fresh-thread fallback. Any other
instruction text is still rejected.

Hosts that inspect `ProviderError` should match
`NewlyBoundTurnRejected(AiCodexBoundTurnRejection)` for the first turn after
`create_empty_session`. Coordinator hosts that only see `AiError::ProviderFailed`
can override
`AiProviderFailureDiagnosticSink::record_newly_bound_turn_rejection`. The
phase names are stable machine codes such as
`codex_bound_turn_frozen_definition_mismatch` and
`codex_bound_turn_bootstrap_fingerprint_mismatch`. They never include
cursors, prompts, tool names, arguments, or provider payloads.

Pin `graphql-orm-ai` `0.78.5` at the reviewed full monorepo revision.

## 0.78.4: Codex omitted-required object projection (schema remains 0.59.0)

No database, data, GraphQL SDL, backup, restore or AI schema-module migration
is required. The authoritative generated query argument schema, operation,
schema and catalogue fingerprints, target binding, principal rehydration,
delegated authority, resolver authorization, disclosure, result bounds and
execution validation are unchanged.

The Codex adapter now treats an omitted object `required` keyword as the
canonical empty set and writes `"required": []` into the projected app-server
schema. `additionalProperties` remains exactly `false`. Malformed `required`
arrays, unknown keywords and unbounded object shapes still fail closed.

Existing provider-session cursors do not need to be drained or recreated.
Previously admitted static and profile-generated definitions already emitted
an explicit `required` array, so their projection fingerprints are unchanged.
Generated query capabilities that omitted `required` never passed thread
create, so they have no retained cursor to rewrite. After upgrade, recreate
only those failed readiness probes so the same registered definition set can
be installed.

Pin `graphql-orm-ai` `0.78.4` at the reviewed full monorepo revision. Leave
`graphql-orm-ai-tool-profiles` at `0.4.1` unless a later companion change
requires a coordinated pin. Do not rewrite host-owned argument schemas or
weaken fingerprint checks.

## 0.78.3: exact remote read-capability delegation (schema remains 0.59.0)

No database, data, GraphQL SDL, backup, restore or AI schema-module migration
is required. Existing static-only, generated-only and mixed-read provider-call
constructors are source compatible. Initial, provider-retained and stateless
continuations retain the same registered tool IDs and fingerprints.

Deploy the updated remote issuer and adapter together. The serialized
`AiRemoteGraphqlDelegationRequest` now has one required
`capability_binding`, so its `stable_hash()` intentionally changes. Issuers
should inspect `request.capability_binding().kind()` and its read-only
accessors. Preserve the existing exact static allowlist for
`StaticOperation`. For `GeneratedQuery`, validate the exact capability ID and
fingerprint plus logical target, finished-schema fingerprint, semantic
catalogue/operation fingerprints and root field against deployment-owned
active metadata before minting narrowly scoped short-lived authority. Never
infer generated eligibility from `AiQuery_*` operation-name syntax.

Do not construct a binding in host code or add a continuation side channel.
The authenticated runtime supplies it only after catalogue compilation and
current generated-target admission. Direct calls to the remote adapter's raw
`GraphqlRequestContextFactory::build` hook now fail closed; execute through
`AuthenticatedToolBridge`/`AiRuntime`, which invokes the crate-authored
registered-binding hook after fresh principal and current host policy checks.
Remote mutation, subscription and internal-operation delegation remains
closed. Existing local supervised mutation execution is unchanged.

Delegated credentials are ephemeral, so there is no durable credential or
request-hash migration. Drain in-flight remote requests during a rolling
upgrade if the deployment transports the serialized request between separately
versioned processes.

## 0.78.2: mixed static and generated read plans (schema remains 0.59.0)

No database, data, GraphQL SDL, backup, restore or AI schema-module migration
is required. Existing static-only `AiProviderCallPlan::new_with_tools` and
generated-only `new_with_generated_queries` call sites remain valid.

Hosts that deliberately expose both kinds in one read-only provider turn may
replace the initial constructor with `new_with_read_capabilities`, passing the
same registered `AiToolCatalog`, exact static `AiToolPolicySet` and exact
`AiGeneratedGraphqlTargetPolicySet` already used by the runtime. Replace a
stateless or checkpoint-adopted read-tool continuation constructor with
`new_continuation_with_read_capabilities`. Provider-retained execution uses
that same continuation constructor because the crate-owned opaque
`AiAgentContinuation` selects provider-response versus bounded stateless
history; there is no host-authored retained-result route.

Do not copy generated capabilities into static descriptors or create static
policy rows for them. Catalogue registration remains discovery only, and the
ordinary fresh-principal authorization and resolver path remains unchanged.

## 0.78.1: atomic retained approval waits (schema 0.58.0 to 0.59.0)

Apply `AiSchemaModule` `0.59.0` with run, approval, provider-session,
retention, restore and cleanup workers stopped. The module advances because a
retained approval now gives existing checkpoint and attempt-outcome rows a new
authoritative persistent meaning: the approval, protected
`approval_wait_parked` checkpoint, nonterminal source-attempt outcome, latest
checkpoint pointer and ordinary lease release commit atomically.

This migration changes no table, column, index, constraint, GraphQL SDL or
public browser payload. Existing rows require no rewrite, data migration or
backfill. Historical waits are not manufactured or made resumable. After the
module is applied, newly parked retained approvals use the exact graph;
stateless approvals retain their existing in-attempt behavior.

An approved retained wait is not claimable until its provider binding confirms
the exact parked checkpoint. A crash between the atomic wait transaction and
confirmation remains repairable by the bounded provider-session maintenance
pass. `claim_next_approved` then creates a fresh attempt/generation and
refences the exact call and step; it never reopens the closed source attempt.

## 0.78.0: retention traversal under bounded ORM pagination (schema remains 0.58.0)

No schema or data migration is required. Retention continues to honor the
database's configured public pagination maximum. Internal completeness proofs
now traverse generated ORM pages up to the existing per-session retention
bound before mutating any all-or-nothing set. Terminal subscription waiter and
adoption tombstones are removed in bounded batches across retention passes,
and session finalization independently proves that no waiter, adoption, run,
or protected checkpoint remains.

Deployments may keep pagination maxima below the retention bounds; they no
longer need to align those settings to make the look-ahead row visible. The
change broadens no GraphQL operation, retention limit, raw database access, or
protected-content disclosure.

## 0.78.0: durable bounded subscription waits (schema 0.57.0 to 0.58.0)

Apply `AiSchemaModule` `0.58.0` with run, coordinator, cancellation, retention,
restore and provider workers stopped. The additive migration creates private
`graphql_orm_ai_subscription_waiters` and
`graphql_orm_ai_subscription_wait_adoptions` tables and their generated
indexes. No existing row is backfilled and existing subscriptions remain
best-effort unless their canonical semantic descriptor explicitly advertises
`ReplayThenLive` and the deployment registers the matching authenticated
source.

Wait variables, projection, completion condition, replay cursor and adopted
result are protected. Portable backups deliberately redact those columns, so
restored live waiters must converge to `RecoveryRequired`; do not manufacture
or skip a cursor. Same-database process restart can reclaim an exact valid
waiter through its short worker fence. Registration and every event/adoption
boundary rehydrate the stored credential-free `PrincipalReference`, check the
exact target policy and current rules, and preserve ordinary subscription
resolver authorization.

Construct `AiSubscriptionCheckpointAdopter` around the wait service and the
existing coordinator adopter, and run the bounded waiter worker separately
from ordinary run workers. Source registration and catalogue discovery grant
no authority. Best-effort sources are ineligible, and model-authored GraphQL,
arbitrary predicates, raw cursors and indefinite monitors remain unsupported.

## 0.78.0: parked provider sessions across durable waits (schema 0.58.0)

Apply the coordinated AI schema module `0.58.0` before enabling approval or
subscription suspension of a provider-retained turn. The migration adds
private nullable parked-wait identity, source/parked checkpoint fingerprints,
continuation fingerprint, confirmation/expiry/reclaim fields and a bounded
cleanup-scan index to `graphql_orm_ai_provider_session_bindings`. Existing
bindings remain valid with no rewrite or backfill; all new nullable fields are
empty and `park_generation` starts at zero, so no historical binding becomes
parked or reclaimable.

Ordinary hosts do not construct parking or reclaim authority. The owning
approval/subscription coordinator obtains a crate-issued opaque park request
only after `provider_turn_persisted` is durable, then uses the shared lifecycle:

```rust,ignore
let parked = provider_sessions
    .park_for_wait(&lease, opaque_park_request)
    .await?;

// The owning wait transaction persists its exact wait row and parked
// checkpoint, transitions the run to WaitingApproval/WaitingSubscription,
// records the nonterminal source-attempt outcome, and clears the ordinary run
// lease atomically.
provider_sessions.confirm_parked_wait(&parked).await?;

// After a fresh run claim adopts and consumes the exact one-shot wait result:
let claim = provider_sessions.reclaim_after_wait(&fresh_lease).await?;
```

`confirm_parked_wait` is a two-phase crash-convergence check, not authority.
It succeeds only for the exact run/wait/checkpoint graph and may be repeated
only for that same opaque proof. Cleanup scanning can idempotently confirm the
same graph after a crash between the wait transaction and explicit
confirmation. An expired unconfirmed park, terminal/cancelled run, reset,
abandoned adoption or expired confirmed wait instead enters the existing
provider-deletion lifecycle; provider absence is never inferred from expiry.

For a retained approval, `claim_next_approved` does not reuse the closed source
attempt. It first requires the exact parked provider binding to be confirmed,
then atomically creates a fresh attempt/generation and refences the pending tool
call and step. Approval that wins before confirmation remains unclaimed; the
maintenance pass can confirm the exact durable graph and a later bounded claim
can proceed. Stateless/non-retained approvals retain the historical in-attempt
handoff contract.

Only a fully completed provider-retained tool-request turn is suspendable.
Stateless continuation, an in-flight stream and a provider-native synchronous
dynamic-tool responder are rejected because they do not provide a stable
resumable checkpoint. After a successful reclaim, any failure before provider
continuation must call `require_cleanup` on the returned claim; it must not put
the cursor back into `Active` or retry with stale adoption evidence.

This changes no GraphQL SDL or public browser payload and stores no provider
cursor, prompt, output, tool argument/result or authorization secret in the
new columns. Portable backup continues to redact the protected cursor, and
the existing provider-session restore audit keeps every restored binding
closed. The package version and schema constant are intentionally updated
together as `graphql-orm-ai` 0.78.0 / schema 0.58.0.

## 0.78.0: generated GraphQL query and mutation capabilities (schema remains 0.58.0)

Subgraphs that want automatic bounded reads compile
`AiGraphqlQueryCapabilityCatalog` from their exact finished SDL and canonical
`GraphqlSemanticCatalog`, register the complete set in `AiToolCatalog`, and
retain the capability fingerprint supplied with each provider definition.
Call `AiRuntime::execute_query_capability` with that exact fingerprint and the
closed provider plan. Do not accept a GraphQL document, target or descriptor
from the provider.

The addition does not enable any root. Install a fresh descriptor-driven host
policy and preserve current-principal plus ordinary resolver authorization.
Existing explicit profiles and manifest wire version 2 remain supported.

For generated reads, install
`AiGeneratedGraphqlAuthorizationPolicy::generated_only` or wrap the existing
static policy with `AiGeneratedGraphqlAuthorizationPolicy::new`. Bind the
exact logical target, finished SDL and semantic catalogue once; do not create
one static tool-policy row per generated query.

Generated mutations are absent unless their semantic operation is explicitly
classified. `ApprovalRequired` continues through the existing durable preview,
one-shot approval and supervised resume services. `Automatic` additionally
requires target-level opt-in and an `AutonomousWrite` rule ceiling and now
uses `automatic_mutation_batch_persisted` as its protected continuation
checkpoint kind. Hosts must not construct, reopen or consume that proof.

These generated query/mutation changes require no additional AI schema,
GraphQL SDL, table, column, constraint, backup, data migration or backfill.
AI schema module `0.58.0` remains current after applying the separate durable
subscription-wait migration above.

The existing descriptor `maximum_result_records` field now enforces the total
selected GraphQL result rather than the greatest individual list. Review
explicit static profiles with sibling or nested object/list projections and
set the limit to their checked complete maximum. Corrected limits participate
in the existing descriptor fingerprint. No wire field or persistence contract
was added.

## 0.77.1: independent provider feature builds (schema remains 0.57.0)

Update the AI package to 0.77.1 at the same reviewed full Git revision as its
workspace companions. No API, provider wire, GraphQL SDL, database, table,
column, index, constraint, protected-row, backup, restore, or schema-module
migration is required.

Hosts may continue enabling one provider feature. The shared Responses adapter
now compiles OpenAI background overrides only in the OpenAI lane. xAI, Ollama,
and approved OpenAI-compatible profiles continue using the provider-neutral
fail-closed default and report background execution as unsupported. Feature
selection grants no capability or egress authority.

Run the exact local feature lane before deployment:

```sh
scripts/check-ai-provider-lanes.sh test provider-xai
scripts/check-ai-provider-lanes.sh clippy provider-xai
```

## 0.77.0: absence-proven provider-session rebind (schema 0.56.0 to 0.57.0)

Apply AI schema module `0.57.0` before starting workers from this release. The
migration records a persistent semantic version only: it produces no table,
column, index, constraint, or row rewrite. Existing active/claimed/cleanup
rows retain their prior meaning, and provider-session cleanups completed by an
older release remain ordinary `New` sessions because no binding row exists.
No historical cursor, absence proof, or tombstone is manufactured.

Provider-session cleanup now clears the protected cursor and leaves an exact
private `Deleted` tombstone after the registered deletion service proves the
provider thread absent. A later run asks
`AiProviderSessionService::disposition_for_run` for one of four closed results:

```rust
match provider_sessions
    .disposition_for_run(&lease, &turn_plan)
    .await?
{
    AiProviderSessionRunDisposition::New => { /* allow the executor to bind empty state */ }
    AiProviderSessionRunDisposition::Resume(binding) => {
        assert_eq!(binding.descriptor(), turn_plan.descriptor());
    }
    AiProviderSessionRunDisposition::RebindAllowed(_) => {
        /* allow the executor to create, atomically rebind, or discard */
    }
    AiProviderSessionRunDisposition::Unavailable(_) => {
        return Err(AiError::Conflict);
    }
}
```

Ordinary hosts should use `AiProviderCallExecutor::execute_with_provider_session`,
which owns this branch and discards a newly created empty provider session if
the bind/rebind CAS loses. Hosts that inspect readiness before constructing a
turn should consume the closed disposition rather than infer eligibility from
`AiProviderSessionState::Deleted` or treat it as row absence.

`RebindAllowed` is issued only after exact persisted provider absence and is
bound to the current principal reference, owner/session/scope, run ID, attempt
ID, lease generation, deleted binding row/generations, immutable provider
descriptor, and host-supplied canonical transcript fingerprint. The service
rehydrates and rechecks authority again during `rebind_for_run`. Cleanup
backoff, expiry alone, uncertain transport, restore quarantine, descriptor
drift, and stale/replayed authorizations remain unavailable.

Hosts may optionally install `AiProviderFailureDiagnosticSink` on the provider
executor. It receives only `AiProviderFailureCategory`; the category is
operational evidence, not retry authority, and `RecoveryRequired` remains
mandatory whenever provider execution may have occurred.

There is no GraphQL SDL, entity, table, column, index, constraint, backup,
restore-format, or data migration. The schema-module bump records the new
durable meaning of a successfully cleaned provider-session row. No backfill is
required.

## 0.76.1: agql-auth 0.15 session-bound delegation alignment (schema remains 0.56.0)

Update every monorepo dependency to one reviewed full revision and align any
direct auth dependency to:

```toml
agql-auth = { git = "https://github.com/Dastari/agql-auth.git", rev = "e841ffd382082ad7419be259fe957f949b956ff7", version = "0.15.0" }
```

This release makes the upstream `VerifiedActiveUserSessionResolver`, opaque
`VerifiedActiveUserSession`, `SessionBoundDelegationBinding`, and
`prepare_session_bound_access_token_only` /
`issue_session_bound_access_token_only` contracts available in the same type
universe as AI current-principal rehydration. `graphql-orm-ai` does not issue
tokens itself and introduces no application-specific delegation API.

Hosts adopting session-bound delegation must follow agql-auth's 0.15 migration:
install a read-only authoritative active-session resolver, narrow current
roles/scopes, and bind the actor, resource, correlation ID, and exact reviewed
operation. Delegated credentials remain non-refreshable and normal resolver
session assurance remains authoritative.

There is no GraphQL SDL, entity, table, column, index, constraint, backup,
restore, data, or AI schema-module migration. No backfill is required; AI
schema module `0.56.0` remains current.

## 0.76.0: authoritative durable run terminal events (schema 0.55.0 to 0.56.0)

Apply AI schema module `0.56.0` before starting workers from this release. The
migration records a persistent semantic version only: it produces no table,
column, index, constraint, or row rewrite.

Every successful authoritative transition to `Completed`, `Failed`,
`Cancelled`, or `RecoveryRequired` now appends exactly one owner-visible
session event and owner-inbox event in the same fenced transaction as the run
state and immutable attempt outcome. The event names are available through
the closed `AiRunTerminalEvent` API:

```rust
assert_eq!(
    AiRunTerminalEvent::RecoveryRequired.event_type(),
    "run_recovery_required",
);
```

No run-service constructor or coordinator integration changes are required.
Continue composing the existing `OrmAiSessionService`, `OrmAiInboxService`,
and subscription services. Clients should page replay to its captured
watermark before subscribing live and close local Working/Stop state when a
canonical terminal event arrives. On `ResetRequired`, discard provisional
per-run rendering and reload authoritative session/message windows before
reconnecting at the returned watermark.

Canonical terminal payloads contain only a format marker and the matching
closed run state. They deliberately use a content-free database-managed
metadata envelope because the same state already appears in the non-secret
event type and private run row. All nonterminal and content-bearing payloads
continue through the configured scope content-protection policy unchanged.

Historical runs are not backfilled. Manufacturing events for an already
terminal run would require choosing a stream position after the original
transaction and could falsely imply atomic observation. Existing durable rows
remain valid; applications may clear stale transient UI state during a reset
or one-time deployment reconciliation. No data migration, backfill, or row
rewrite is required.

## 0.75.1: complete durable event replay at the ORM page limit (schema remains 0.55.0)

No host API changes are required. `AiSessionEventPage.HasMore` and
`AiInboxEventPage.HasMore` now compare the final contiguous event sequence
with the page's captured watermark instead of requiring one row beyond the
configured ORM page limit. Hosts should remove any workaround that requests
one fewer event than their configured database maximum; the maximum value is
now a supported replay page size.

The watermark, cursor, reset-required, owner authorization, scope policy,
payload protection, retention, and replay-then-live contracts are unchanged.
There is no GraphQL SDL, database entity, table, column, index, constraint,
backup/restore, or persistent storage semantic change. No data migration,
backfill, or row rewrite is required, and AI schema module `0.55.0` remains
current.

## 0.75.0: canonical Codex tools and retained bootstrap (schema remains 0.55.0)

Construct provider definitions from the registered manifest instead of
copying descriptor fields:

```rust
let definition = tool_catalog.read_only_model_definition(
    &registered_tool_id,
    "inventory_count",
)?;
```

The alias is provider-local correlation metadata. The library copies and later
revalidates the exact stable ID, description, argument schema, and descriptor
fingerprint. Hosts must not strip `$schema`, scalar bounds, or projection
metadata. The Codex adapter now performs its own closed, fingerprint-bound
projection of canonical argument JSON Schema into the subset accepted by the
app-server.

Move retained-thread developer instructions out of
`ModelRequest::instructions` and into the immutable registration:

```rust
let bootstrap = AiCodexAppServerBootstrapInstructions::from_static(&[
    "Use a registered application tool whenever current facts are needed to answer the request.",
])?;
let registration = AiCodexAppServerRegistration::new(
    provider_profile_id,
    logical_model,
    executable_sha256,
    executable_version,
    sandbox_profile,
    AI_CODEX_APP_SERVER_PROTOCOL_V2,
)?
.with_launch_profile(launch_profile)
.with_bootstrap_instructions(bootstrap);
```

Only compile-time static deployment policy belongs in this value. Never place
user input, tenant or route context, secrets, resolver output, or model-authored
text in it. Retained requests now reject non-empty
`ModelRequest::instructions`; ordinary business text remains in bounded input
blocks. Update `AiCodexAppServerRunProcess::create_empty_thread` implementations
to accept the added `&AiCodexAppServerBootstrapInstructions` argument and pass
it unchanged to `AiCodexAppServerProtocolActor::start_persistent_empty_thread`.

Registration identity version 3 includes the bootstrap fingerprint. Drain and
delete older provider-session bindings through their exact cleanup lifecycle;
do not resume them under a replacement registration. There is no GraphQL SDL,
database entity, table, column, index, constraint, backup/restore, or persistent
storage semantic change. No data migration, backfill, or row rewrite is
required, and AI schema module `0.55.0` remains current.

The provider-neutral session value types are also available when compiling the
MSSQL feature profile so provider adapters can retain one canonical public
contract across backend lanes. This does not add an MSSQL provider-session
persistence implementation or change its experimental compile/schema-only
status.

## 0.74.0: closed Codex dynamic-tools-only launch profile (schema remains 0.55.0)

Replace the former boolean dynamic-tool registration switch with the closed
profile and make the trusted process factory attest that it applies that exact
profile:

```rust
let launch_profile = AiCodexAppServerLaunchProfile::experimental_dynamic_tools_only_v1(
    AiCodexAppServerModelToolMode::Direct,
)?;
let registration = AiCodexAppServerRegistration::new(
    provider_profile_id,
    logical_model,
    executable_sha256,
    executable_version,
    sandbox_profile,
    AI_CODEX_APP_SERVER_PROTOCOL_V2,
)?
.with_launch_profile(launch_profile);
```

`AiCodexAppServerRunProcessFactory::supports_launch_profile` defaults to true
only for the strict text-only profile. A factory enabling dynamic tools must
return true only after it launches the reviewed executable with
`registration.launch_profile().codex_arguments()` unchanged, clears inherited
environment and credentials, supplies an isolated configuration home with no
project configuration or MCP servers, uses an empty working directory, and
applies its fixed external sandbox. If this proof is absent,
`ProviderCapabilities::custom_tools` is false and dynamic calls return
`Unsupported` before process launch.

The model tool mode comes from the reviewed model catalogue bound to the exact
executable digest. Codex 0.147.0 models declared `code_mode_only` cannot use
this profile: with Code Mode disabled their direct dynamic definitions are not
model-visible. Keep their text-only provider registration or choose a reviewed
`Direct` model for the separate dynamic-tool profile. Do not relabel the
catalogue mode or enable Code Mode, shell, unified execution, filesystem, MCP,
browser, hosted web, remote control, or another native surface as a workaround.

Registration identity version 2 includes the launch profile. Existing
provider-session bindings created with the earlier dynamic registration must
be invalidated and deleted through the ordinary exact cleanup lifecycle before
replacement; they must not be resumed under the new identity.

The protocol actor now accepts unsigned server-request ID `0` for an otherwise
exact dynamic call because Codex 0.147.0 emits that valid JSON-RPC identifier.
Hosts need no special case and must continue passing complete frames unchanged
to `accept`.

This release changes only public provider API and runtime compatibility. There
is no GraphQL SDL, database entity, table, column, index, constraint,
backup/restore, or persistent storage semantic change. No data migration,
backfill, or row rewrite is required, and AI schema module `0.55.0` remains
current.

## 0.73.4: closed Codex notification profile and retained resume compatibility (schema remains 0.55.0)

Existing Codex process implementations continue calling
`AiCodexAppServerProtocolActor::initialize` or
`initialize_with_dynamic_tools`; no host-authored capability object is added.
Both methods now include the library-owned exact notification opt-out profile.
Do not add, remove, or rewrite its methods in the host, and continue passing
every received frame unchanged to `accept`. The stable path does not opt into
the experimental API; the dynamic-tool path still adds only
`experimentalApi: true`.

Hosts should treat the additive non-exhaustive inbound variants as follows:

- `ReasoningLifecycle` is content-free progress metadata. Do not invent or
  display reasoning text. The actor accepts only paired empty reasoning items
  because every turn explicitly requests `summary: "none"`.
- `RetainedResumeUsageSnapshot` is cumulative provider state replayed during
  an exact retained-thread resume and before the new active turn. Do not emit
  it as usage or charge it to the current run. It may satisfy retained-resume
  readiness after the correlated response because Codex 0.147.0 does not emit
  `thread/started` on that exact resume path. It never replaces the response
  or completes initial thread creation.

Deletion adapters should finish only after the exact correlated empty
`thread/delete` response. Stop waiting for or locally admitting a
`thread/status/changed` `notLoaded` notification. The fixed initialization
profile suppresses unused thread status, thread settings, cleared goal, MCP
startup, and account rate-limit notifications. If the server sends any of
those despite negotiation, pass the frame to the actor and fail closed.

This release changes only the provider protocol/API contract. There is no
GraphQL SDL, database entity, table, column, index, constraint,
backup/restore, or durable semantic change. No data migration, backfill, or
row rewrite is required, and AI schema module `0.55.0` remains current.

## 0.73.3: content-free Codex runtime warnings (schema remains 0.55.0)

Codex app-server process adapters should handle
`AiCodexAppServerInbound::RuntimeWarning` as a non-fatal, content-free control
event and continue waiting for authoritative turn, item, usage, and completion
events. Continue passing every complete provider frame unchanged to
`AiCodexAppServerProtocolActor::accept`; do not inspect, log, forward, or
substring-match warning messages in the host.

The actor admits a warning only after a typed `turn/start` has opened the exact
thread-bound turn and before its terminal `turn/completed`. It validates the
positive signed timestamp, exact envelope and parameter keys, optional thread
correlation, a non-empty control-free message of at most 4 KiB, at most eight
warnings, and at most 16 KiB of warning text per turn. All content is discarded
before the public inbound value is returned. Warning budgets reset only when a
new typed turn begins and after terminal completion.

This is an additive provider protocol-compatibility fix. There is no GraphQL
SDL, database entity, table, column, index, constraint, backup/restore, or
durable semantic change. No data migration or row rewrite is required, and AI
schema module `0.55.0` remains current.

## 0.73.2: newly bound provider-session activation (schema remains 0.55.0)

`AiProviderCallExecutor::execute_with_provider_session` now preserves whether
the opened cursor was created empty and durably bound by the current run or
claimed from a previously committed turn. This evidence is crate-owned and is
not a host input, GraphQL value, model value, or public reset mechanism.

Codex app-server process implementations should add the new typed
`AiCodexAppServerRunProcess::start_bound_turn` and
`start_bound_dynamic_turn` methods. These methods receive the first turn only
after cursor protection, durable binding, current-principal reauthorization,
and exact reopening have succeeded. Start `turn/start` directly on the loaded
thread and do not issue `thread/resume`. Keep existing
`start_retained_turn` and `start_retained_dynamic_turn` implementations for a
cursor claimed by a later run; those paths must still perform the full
`thread/resume` response/notification lifecycle before `turn/start`.

The new trait methods have fail-closed default implementations, so unrelated
providers remain source-compatible. A Codex host must implement them to use
new persistent sessions. Do not infer activation from request order, local
flags, cursor shape, or actor state, and do not recreate the actor or process
between empty creation and the first bound turn.

This is a provider/runtime lifecycle correction only. There is no GraphQL SDL,
database entity, table, column, index, constraint, backup/restore, or durable
semantic change. No data migration or row rewrite is required, and AI schema
module `0.55.0` remains current.

## 0.73.1: repeatable retained Codex lifecycles (schema remains 0.55.0)

`AiCodexAppServerProtocolActor` now owns a separate bounded observation phase
for every typed thread creation or resume operation. Hosts may use the same
actor for `thread/start` followed by one or more exact `thread/resume` cycles.
For each cycle, continue passing complete frames unchanged and wait for exactly
one correlated response plus one matching `thread/started` notification before
starting a turn. Either ordering remains supported.

No reset method is added. Starting the next lifecycle fails while the previous
pair, a turn, or deletion remains incomplete. Retained model and dynamic-tool
definitions are immutable across cycles and terminal turns. Existing process
adapters need no source changes; remove any host-side actor replacement or
protocol-frame workaround introduced for this bug.

This is a runtime protocol-state fix only. There is no GraphQL SDL, database,
entity, table, column, index, constraint, backup/restore, or persistent semantic
change. No data migration or row rewrite is required, and AI schema module
`0.55.0` remains current.

## Unreleased: strict Codex lifecycle envelopes (crate 0.72.0 to 0.73.0; schema remains 0.55.0)

The `provider-codex-app-server` protocol actor now requires the complete Codex
CLI 0.147.0 notification envelope for every admitted lifecycle event. The
signed `emittedAtMs` value must be present, positive, and representable as an
`i64`; it is validated and discarded rather than exposed through
`AiCodexAppServerInbound`. Missing, negative, zero, overflowing, duplicate, or
extra-field envelopes fail closed.

Thread and turn starts now track the correlated response and authoritative
notification independently, so either wire ordering is accepted while IDs,
duplicates, and late frames remain rejected. Ordinary agent-message item
start/completion pairs are also lifecycle-fenced. A generated
`thread/status/changed` notification is accepted only when it reports exactly
`notLoaded` for the same thread already under a delete request; other status
values and unsolicited status traffic remain unsupported.

Host process implementations must pass each complete app-server frame to the
actor unchanged. Continue waiting until both the `thread/start` or
`thread/resume` response and `thread/started` notification have been admitted.
Ignore `emittedAtMs` for application behavior and treat deletion-bound
`thread/status/changed` as lifecycle evidence only. No generic notification,
remote-control, command, filesystem, MCP, browser, hosted-web, or tool
authority is added.

No database or GraphQL schema migration, table/index/constraint change,
backfill, or row rewrite is required. AI schema module 0.55.0 remains current.

## Unreleased: strict Codex 0.147.0 initialization (crate 0.71.0 to 0.72.0; schema remains 0.55.0)

The `provider-codex-app-server` adapter admits Codex CLI 0.147.0's
`remoteControl/status/changed` initialization notification only when its full
bounded payload reports exactly `disabled`, contains valid server and
installation identifiers, has a null environment, and carries a valid
emission timestamp. The public non-exhaustive
`AiCodexAppServerInbound::RemoteControlDisabled` variant carries no identifiers
or payload. Process implementations should continue waiting for the correlated
initialization or thread response when they observe it. They must not turn it
into provider output or model-visible activity.

`AiCodexAppServerProvider::capabilities()` now advertises
`provider_retained_continuation: true`, matching its implemented
`AiProviderSessionTurnPlan` path. Every encoded `thread/start` and
`thread/resume` now supplies `approvalPolicy: "never"` and
`sandbox: "read-only"`. Hosts should align immutable provider-profile
capability declarations with the corrected adapter value; dynamic tools remain
separately default-off and coordinator-owned.

No database or GraphQL schema migration, table/index/constraint change,
backfill, or row rewrite is required. AI schema module 0.55.0 remains current.

## Unreleased: canonical GraphQL tool manifests (crate 0.70.0 to 0.71.0; schema remains 0.55.0)

The re-exported `graphql-orm-ai-tool-profiles` package moves from 0.2.0 to
0.3.0 and `AI_GRAPHQL_TOOL_MANIFEST_VERSION` moves from 1 to 2. Update every
owning-subgraph producer and AI consumer to the same reviewed monorepo
revision. Version 2 recursively canonicalizes JSON object keys before hashing
manifests and nested tool descriptors, so canonical router-extension transport
does not invalidate an unchanged contract.

Existing version 1 payloads remain unsupported. Exact descriptor/tool-policy
fingerprints may change when their JSON Schema object members were authored in
a noncanonical order; review and update immutable allowlists rather than
copying old fingerprints. Array order, schemas, projections, disclosures,
logical targets, documents, versions, and all validation remain authoritative.

No database or GraphQL schema migration, table/index/constraint change,
backfill, or row rewrite is required. AI schema module 0.55.0 remains current.

## Unreleased: retained Codex threads and experimental dynamic tools (crate 0.69.0 to 0.70.0; schema 0.54.0 to 0.55.0)

Apply AI schema module 0.55.0 before enabling retained provider turns. This is
a persistent-semantic migration only: it adds no table, column, index,
constraint, backfill, or row rewrite. Existing 0.54.0 provider-session rows
remain structurally compatible. The new module version records that a provider
watermark becomes reusable only after protected assistant output, its exact
checkpoint, and canonical terminal run completion are durable.

The Codex app-server adapter now implements protected empty-thread creation,
exact resume, run interruption, and exact deletion/absence. A host:

1. implements `AiCodexAppServerRunProcess` with the strict
   `AiCodexAppServerProtocolActor`, including `create_empty_thread`, retained
   turn methods, `interrupt`, and `delete_thread`;
2. registers `AiCodexAppServerProvider` and its
   `provider_session_deletion_service` under the immutable profile;
3. constructs `OrmAiProviderSessionService` and attaches it with
   `AiReadOnlyAgentCoordinator::with_provider_session_service`;
4. computes the authoritative transcript-prefix fingerprint and an
   `AiProviderSessionDescriptor` whose policy fingerprint changes with any
   retention, rule, or offered-tool policy change;
5. adds `AiProviderSessionTurnPlan` through
   `AiReadOnlyAgentTurnPlan::with_provider_session`; and
6. runs the existing cleanup worker so invalidated/expired cursors receive
   exact provider deletion and absence proof.

Experimental native dynamic tools are closed unless the immutable registration
calls `with_experimental_dynamic_tools` and the planner uses
`AiReadOnlyAgentTurnPlan::new_experimental_dynamic_tools`. The process installs
the exact reviewed dynamic definitions while creating an otherwise empty
persistent thread because app-server cannot add them through `thread/resume`.
No instruction or user content is sent before durable binding. Each exact
`item/tool/call` is answered only by the coordinator's ordinary registered
read-only GraphQL tool service; the process receives no principal credential,
delegated token, router transport, or generic callback.

Public implementors of `AiProvider::create_empty_session` must accept the new
`&ModelRequest` parameter and use it only for immutable model/tool binding.
Public implementors of `AiCodexAppServerRunProcess::create_empty_thread` must
accept the exact reviewed dynamic definitions and either install all of them
or fail closed. Existing providers/process actors that do not support retained
sessions may keep the default `Unsupported` implementation. Dynamic tools are
experimental and require a live compatibility gate against the deployed Codex
app-server version; shell, files, MCP, hosted web, browser, screenshots, raw
reasoning, and generic JSON-RPC remain unavailable.

After terminal assistant persistence the coordinator completes the run before
calling `AiProviderSessionService::commit_turn`. A commit failure now calls
`require_cleanup` but preserves the successful answer and `Completed` run;
provider retention is an optimization, not user-visible completion authority.

## Unreleased: provider sessions, hosted activity, and run-scoped app-server (crate 0.68.0 to 0.69.0; schema 0.53.0 to 0.54.0)

Apply AI schema module 0.54.0 before constructing an
`OrmAiProviderSessionService`. The additive migration creates the private
`graphql_orm_ai_provider_session_bindings` table, its unique session binding,
and bounded run-claim and cleanup indexes. There is no backfill and no existing
session, message, run, event, protected block, budget, rule, or usage row is
rewritten. Provider-session retention is disabled unless a host explicitly
constructs and uses the new service.

The durable provider-session contract is intentionally stricter than an
in-memory process cache. A host creates an empty provider thread, retains a
provider-side deletion guard, and calls `bind_for_run` before sending business
content. Resume uses `claim_for_run` with the exact immutable
`AiProviderSessionDescriptor` and canonical transcript fingerprint, then
`open_for_run` under current principal/scope/run fencing. Advance the binding
only through `commit_turn` after the assistant message and matching
`assistant_output_persisted` checkpoint are durable. Cancellation, ambiguous
transport, cursor rejection, policy/registration drift, or failed output
commit calls `require_cleanup`. A managed cleanup worker uses
`claim_cleanup`, `open_for_cleanup`, a registered
`AiProviderSessionDeletionService`, and `complete_cleanup`; retryable provider
failure uses `schedule_cleanup_retry`. Session final deletion now waits until
the binding row has been removed after exact provider-absence proof.

Portable backup/restore does not carry provider cursor material:
`protected_cursor` is backup-redacted and any provider-session binding makes
the new required `ProviderSessionBindings` restore audit fatal. Drain retained
provider sessions and prove provider absence before taking a portable backup
that must restore ready. Redaction or expiry is never treated as provider
absence, and restored provider threads are never resumed automatically.

Hosts enabling ordered progress should replace
`AiProviderCallExecutor::with_live_delta_sink` with
`with_provider_activity_sink` using the same `OrmAiLiveDeltaService`. The new
protected `provider_activity` session/inbox events include typed visible text,
provider-generated visible summary, hosted-tool start/completion, and validated
citation metadata in provider order. They contain no hosted-tool result body,
application-tool argument/result, raw provider frame, hidden reasoning, or
credential. Existing `provider_live_delta` rows remain readable and retain
their prior retention behavior.

Public Rust request/profile code requires source updates:

- add `reasoning_summary: ModelReasoningSummaryRequest::Disabled` to direct
  `ModelRequest` literals unless a selected provider advertises
  `visible_reasoning_summaries` and current rules permit
  `VisibleReasoningSummaries`;
- add `visible_reasoning_summaries` to exhaustive `ProviderCapabilities`
  literals, normally through `..ProviderCapabilities::default()`;
- replace `ModelBuiltinTool::WebSearch { allowed_domains }` with one explicit
  `ModelWebSearchDomainPolicy::PublicWeb`, `allowed_domains(...)`, or
  `blocked_domains(...)` value;
- update exhaustive `ProviderEvent::Citation` matches to use the validated
  `ProviderCitation` value; and
- add `maximum_web_search_calls` to exhaustive rule budget/input literals.
  Missing serialized budget/usage/summary fields decode to the closed default,
  but Rust struct literals remain intentionally exhaustive.

For native OpenAI Responses, a host may request a bounded automatic visible
summary and may offer hosted web search beside exact reviewed application tools
in `ProviderRetained` mode. Keep the existing `StatelessReplay` mixed-tool
prohibition; do not remove it as a migration workaround. Web search remains
absent by default, needs its own egress/rule capability, immutable per-call and
per-run ceilings, pricing/budget reservation, and provider-normalized
start/completion evidence. Assistant Markdown links are not citations.

The optional `provider-codex-app-server` feature is a separate first-phase
local adapter. Construct an immutable `AiCodexAppServerRegistration`, bounded
`AiCodexAppServerRunLimits`, trusted
`AiCodexAppServerRunProcessFactory`, `AiCodexAppServerRunPool`, and
`AiCodexAppServerProvider`. The factory is responsible for direct verified
execution, cleared environment, empty working directory, OS/container sandbox,
and an effective process-tree kill callback. This release accepts only fresh
text-only turns and does not replace the existing JSONL local harness for
stateless application-tool loops. It exposes no dynamic tools, retained Codex
thread, shell, files, web, images, MCP, collaboration, or generic JSON-RPC.

## Unreleased: protected tool lifecycle previews (crate 0.67.0 to 0.68.0; schema remains 0.53.0)

Tool-profile producers should update to `graphql-orm-ai-tool-profiles` 0.2.0.
Profiles remain non-browser-disclosable by default. To permit a lazy UI
preview, attach a validated `AiBrowserResultPreviewPolicy` to the exact
generated or custom profile with `with_browser_result_preview`. The policy is
part of the canonical descriptor and manifest fingerprint, so all owning
subgraphs and consumers must update to one reviewed monorepo revision and
republish/re-register their manifests together.

Hosts that expose previews construct `OrmAiToolCallResultPreviewService` from
the AI database, closed runtime, and a mandatory
`AiToolResultPreviewAuthorizer` that reapplies current application row/field
policy and returns a bounded subset. Compose it as
`Arc<dyn AiToolCallResultPreviewService>` beside `AiQueryRoot`; clients may
then call `AiToolCallResultPreview(Input:)` by exact session and tool-call ID.
The service never executes a resolver and returns no protected content unless
the current owner, session/scope policy, current tool policy, descriptor,
disclosure, retention, classification, protection, host projection, and all
limits still permit it.

Session and owner-inbox consumers may now observe
`application_tool_started` before the existing terminal tool event. Start is
authoritative only after the call is fenced for execution; approval staging
and pre-execution denial emit no start. Both lifecycle events contain metadata
only. Existing event replay/watermark handling needs no cursor migration.

This is an additive Rust, GraphQL, descriptor, and event-contract change.
There are no entity, column, index, constraint, backup/restore, or stored-row
changes, so AI schema module 0.53.0 remains current and no database/data
migration is required.

## Unreleased: owner-authorized run cancellation (crate 0.66.0 to 0.67.0; schema 0.52.0 to 0.53.0)

Apply AI schema module 0.53.0 before exposing `CancelAiRun` or starting a
cancellation-aware coordinator. The additive migration adds nullable
`cancellation_request_id` and `cancellation_requested_at` run columns plus the
private `graphql_orm_ai_run_cancellation_requests` idempotency table. Existing
runs remain unchanged and no protected content is rewritten.

Construct one shared `AiRunCancellationHub`; install it on
`OrmAiRunService::with_cancellation_hub` and pass it to
`OrmAiRunCancellationService`. Compose the service as
`Arc<dyn AiRunCancellationService>` beside `AiMutationRoot`. The GraphQL
`CancelAiRun(Input:)` mutation accepts only an exact session ID, run ID, and
client-generated request UUID. The owner receives an authoritative terminal
view; replay and inbox consumers observe `run_cancellation_requested` followed
by `run_cancelled`.

The database marker, not the in-process notification, is authoritative.
Provider futures are dropped when cancellation wins; local harness providers
must retain their established terminate-on-drop contract. Custom run-control
implementations remain source compatible through default cancellation methods,
but they do not become cancellation-aware until they implement the durable
observation boundary. This is an additive Rust and GraphQL API change with an
additive schema migration and no application-data migration.

## Unreleased: backend-neutral tool-profile producers (crate 0.65.0 to 0.66.0; schema remains 0.52.0)

Owning subgraphs that only publish reviewed AI GraphQL tool manifests should
depend on `graphql-orm-ai-tool-profiles` 0.1.0. The package accepts the same
profile, builder, manifest, descriptor, disclosure, execution-target, and
generated-operation policy types previously exposed by `graphql-orm-ai`, but
has no database, persistence, backup, storage, provider, or coordinator
dependency. `graphql-orm-ai` re-exports those canonical types, so wire payloads
and fingerprints are byte-identical and require no transformation.

Generated resolver catalog types are now owned by
`graphql-orm-operation-catalog` 0.1.0 and remain source-compatible re-exports
from `graphql-orm`. Mixed-backend workspaces should update `graphql-orm` and
`graphql-orm-macros` together to 0.21.0. Reusable companion crates whose own
`sqlite`, `postgres`, and `mssql` features are mutually exclusive may use
`#[backend_selected_graphql_entity(...)]` to keep derive selection local to
the consuming package despite Cargo feature unification.

`graphql-orm-ai` no longer pulls `graphql-orm-backup` transitively. Hosts using
backup/restore orchestration must declare `graphql-orm-backup` directly with
the matching backend and reviewed revision. AI schema module 0.52.0, GraphQL
SDL, stored rows, manifest wire version, and persistent semantics are
unchanged; no schema or data migration is required.

## Unreleased: durable session titles (crate 0.64.0 to 0.65.0; schema 0.51.0 to 0.52.0)

Apply AI schema module 0.52.0 before starting a 0.65.0 session or title worker.
The migration adds `title_revision` and `title_source` to the private session
record, plus private title-mutation and title-work tables and their bounded
lookup indexes. Existing rows receive revision zero and the closed `user`
source. This deliberately prevents the automatic worker from replacing a
pre-upgrade title whose original default-versus-user intent cannot be proven.
No existing session, message, event, or protected content is rewritten.

Hosts may expose the new `RenameAiSession(Input:)` mutation through the
composable AI mutation root. Clients should generate one
`ClientMutationId`, optionally send the last observed `TitleRevision`, and
replace their shell with the authoritative returned value. Retrying the same
normalized title and mutation ID is effect-idempotent. Reusing the ID for a
different session or title, or supplying a stale expected revision, fails with
a conflict.

To generate first-message titles, construct `OrmAiSessionTitleWorkService`
with the same database, access/content-protection policies, durable current-
principal resolver, trusted clock, and validated
`AiSessionTitleWorkLimits`. A managed host worker claims work, calls
`open_first_message`, invokes its fixed reviewed provider without tools, and
calls `complete`. Provider selection and output generation stay host-owned;
the library stores only scheduling/fencing facts and the accepted bounded
title. Use `schedule_retry` or `fail` with redacted stable error codes. A
manual, custom, or pre-upgrade title is never automatically replaced.

This is an additive Rust and GraphQL API change with a required additive
database migration and persistent-semantic change. The two new records remain
private and do not create generated GraphQL CRUD roots. Backup/restore includes
their ordinary ORM rows; first-message text and title event payloads retain
their existing content-protection contexts. Update all monorepo dependencies
to one reviewed revision before enabling the worker.

## Unreleased: generated GraphQL tool profiles (crate 0.63.0 to 0.64.0; schema remains 0.51.0)

Hosts may replace hand-maintained GraphQL tool documents with
`AiGraphqlToolManifestBuilder`. Construct it inside the owning subgraph from
the complete finished SDL, stable public subgraph identity, and registered
logical execution target. Add `AiGraphqlToolProfile::read_only` profiles for
queries through `add_generated_profile` or `add_custom_profile`.

Every profile must explicitly provide bounded model inputs, a closed typed
argument plan, selected output fields, list bounds, an exact disclosure
schema, and byte/record ceilings. Fixed values and semantic variable aliases
are compiled into the generated document. Unused/unknown inputs, missing
required arguments, invalid nested input fields, conflicting aliases,
unbounded lists, projection/disclosure mismatch, schema drift, and stale ORM
catalog bindings fail during construction or registration. One root may have
multiple profile IDs. Existing manually authored descriptors continue to
work.

Handwritten mutations are not accepted through the read-only constructor.
Use `AiGraphqlToolProfile::supervised_mutation`, an explicit write risk, and
the existing one-shot approval path. The compiler never discovers or enables
shells, remote control, screenshots, arbitrary GraphQL, arbitrary URLs, or
unregistered operations.

For federated transport, encode `manifest.extension_payload()` inside the
optional generic router descriptor extension named by
`AI_GRAPHQL_TOOL_MANIFEST_EXTENSION_NAME`, version 1. Consumers decode through
`AiGraphqlToolManifest::from_extension_payload`, aggregate against exact
active SDL values, and then register through
`AiGraphqlToolManifestSet::register_into`. The owning subgraph supplies its ORM
operation catalogue and application-operation policy to
`add_generated_profile`; the federated AI consumer does not import the owning
service crate. Unknown/incomplete versions and roots advertised by multiple
subgraphs fail closed.

This is an additive Rust/wire API change. AI schema module 0.51.0 and all
database entities, columns, indexes, constraints, backup/restore contracts,
and stored rows are unchanged; no data migration is required.

## Unreleased: tool-free coordinator turns (crate 0.62.1 to 0.63.0; schema remains 0.51.0)

Hosts can now wrap an ordinary initial `AiProviderCallPlan::new` result with
`AiReadOnlyAgentTurnPlan::new_chat(provider_call, rules, uses_byok)`. The new
factory accepts only an exact-scope provider call with no application tools,
provider-built-in tools, continuation, or tool-result input. It deliberately
has no `AiToolResultEgressRoute`, tool checkpoint, tool execution, or
continuation path. Existing tool-bearing planners continue to call
`AiReadOnlyAgentTurnPlan::new` unchanged.

The coordinator still freshly resolves the planned rule fingerprint before
and after provider transport, projects provider kind/capability,
classification, retention, BYOK, and estimated rule budgets, and relies on the
ordinary provider executor for current-principal, egress-manifest, provider,
and atomic-budget enforcement. Authoritative usage is accepted before the
ordinary protected final output and `Completed` transition. A provider tool
event cannot normalize without an exact offered definition and fingerprint;
even a custom executor returning a manufactured tool result reaches no tool
service, checkpoint, or continuation.

This additive pre-1.0 Rust API advances the crate to 0.63.0. It changes no
GraphQL SDL, entity, column, index, constraint, backup/restore contract, or
persistent semantic, so AI schema module 0.51.0 remains current and no data
migration is required.

## Unreleased: provider message preview compatibility (crate 0.62.0 to 0.62.1; schema remains 0.51.0)

Provider-output persistence now writes protected assistant-message previews as
the canonical top-level JSON string already written for user messages and read
by `AiMessages`. Both the synchronous and OpenAI background output paths use
that representation. Reads also accept the exact bounded `{"text":"..."}`
object form emitted for assistant messages by crate 0.62.0. Other object shapes,
additional fields, non-string values, and previews exceeding the configured
session preview byte limit fail closed with `AI_PERSISTENCE_FAILED`.

Hosts need only update every `graphql-orm` monorepo dependency to the same
reviewed 0.62.1 revision. Do not rewrite or decrypt existing preview rows: the
compatibility reader recovers valid 0.62.0 values under their original content
protection context, owner, and scope. This patch changes no Rust API, GraphQL
SDL, entity, column, index, constraint, backup/restore contract, or intended
persistent semantic. The top-level string was already the canonical contract;
the legacy object was an unreadable 0.62.0 writer defect. AI schema module
0.51.0 therefore remains current and no data migration is required.

## Unreleased: deployment-only current rules (crate 0.61.0 to 0.62.0; schema remains 0.51.0)

Deployments whose AI constraints are immutable process configuration can now
construct `DeploymentAiCurrentRuleResolver` from their durable
`CurrentPrincipalResolver`, trusted `Clock`, validated
`AiCurrentRuleResolverLimits`, and validated `AiRuleDeploymentLimits`. The
deployment ceiling becomes the exact effective constraint set for every
requested target scope; the library records an empty applied-layer lineage and
computes the canonical rule fingerprint internally.

Use this resolver instead of provisioning artificial `AiScopePolicyRecord`
rows when no operator-editable rule hierarchy exists. Deployments that manage
hierarchical rows continue to use `OrmAiRulePolicyService` with
`OrmAiCurrentRuleResolver` and require no source changes. Both paths share the
same exact-reference, freshness, expiry, trusted-clock, scope-validation, and
canonical-fingerprint implementation.

The new resolver returns narrowing evidence only. Hosts must still provide all
ordinary provider routing, tool registration and authorization, GraphQL
resolver authorization, egress, atomic budget, approval, credential, and
resource-access proofs. This additive pre-1.0 Rust API advances the crate to
0.62.0. It changes no GraphQL SDL, entity, column, index, constraint,
backup/restore contract, or persistent semantic, so AI schema module 0.51.0
remains current and no data migration is required.

## Unreleased: attachment restore metadata audit (crate 0.60.0 to 0.61.0; schema remains 0.51.0)

The aggregate `AiRestoreAuditKind::Attachments` category has been replaced by
two exact required categories: `AttachmentMetadataGraph` and
`AttachmentObjectBytes`. This is a pre-1.0 public Rust and serialized audit-name
break. Update downstream matches and issue-reference handling to use the two
new variants. `AiRestoreSnapshotFacts::invalid_attachment_count` is replaced by
`invalid_attachment_metadata_count` and `invalid_attachment_object_count`;
deserialization accepts the old field as a metadata-count alias for legacy
dry-run simulations, but new Rust construction must name both fields.

Hosts can now construct `AiRestoreAttachmentMetadataAuditLimits` from their
host-attested `AiAttachmentServiceLimits` and independent attachment/artifact
row bounds, then pass it to
`OrmAiRestoreFactCollector::with_attachment_metadata_audit`. The collector
reads attachment and artifact rows through generated ORM queries in the same
quiescent transaction as the other database facts. It performs bounded exact
session/message parent lookups, checks owner and message-session linkage,
validates the current attachment/artifact lifecycle and cleanup tuples,
rechecks MIME, size, checksum, safe reference and protection-envelope shape,
and rejects duplicate ownership of one local object or provider reference.
Backup-redacted quarantine/upload/provider references cannot be inferred; a
transient row that needs them remains invalid until a later repair contract
handles it explicitly. Reaching either row bound yields `LimitExceeded` with
no partial attachment evidence.

`AttachmentMetadataGraph::Complete` proves only the accepted database graph.
The collector hashes the complete rows, parent evidence, host-attested limits,
and expected local-object facts into its opaque digest, but deliberately does
no BlobStore/provider/application I/O. `AttachmentObjectBytes` remains fatal
`NotImplemented`. A later restore auditor must bind a verified backup snapshot
and manifest, stream every object from the restored target BlobStore, and
recheck its exact key, byte count, and SHA-256; optional object metadata or a
successful restore sink call is insufficient.

This breaking pre-1.0 API advances the crate to 0.61.0. It changes no entity,
column, index, constraint, backup policy, or GraphQL SDL, so AI schema module
0.51.0 remains current and no data migration is required. The encryption-key,
attachment-object, usage/counter, rule, skill, checkpoint, provider, UI-intent,
retention, and stream audits plus the repair/validation/recovery-epoch/startup
proof remain closed.

## Unreleased: policy restore auditors (crate 0.59.0 to 0.60.0; schema remains 0.51.0)

Restored deployments may now construct `AiRestorePolicyAuditLimits` from
host-attested `AiBudgetPolicyManagementLimits` and
`AiPricingCatalogManagementLimits`, plus explicit
budget-policy, pricing-policy, and audit-event row bounds. Pass that value to
`OrmAiRestoreFactCollector::with_policy_audits` before `collect`. Omitting it
leaves `BudgetPolicies` and `PricingPolicies` as fatal `NotImplemented` audits;
the collector never invents deployment ceilings.

The budget-policy audit rederives exact scope identity, validates optional
principal pairing and syntax, checks interval and CAS shape, requires at least
one nonnegative ceiling, enforces every supplied deployment maximum, and
rechecks the per-scope policy cardinality. The pricing audit validates the
deterministic `pricing:<uuid>` identity, scope and route, provider/model shape,
all token/fixed/built-in rate ceilings, cached-input ordering, creator fields,
and per-route version cardinality. Every immutable pricing version must have
exactly one matching `ai.pricing_policy.create` audit with the same creator and
the canonical allowed outcome. Orphan, malformed, missing, or duplicate
pricing creation audits are fatal.

Because audit-event fields are intentionally not exposed as generated ORM
filters, the pricing proof performs a bounded scan of audit-event rows and
then selects the relevant immutable creation facts in memory. Size
`maximum_audit_events` for the complete restored audit history. Reaching any
policy or audit bound returns `LimitExceeded` and contributes no partial policy
evidence. The host-attested deployment limits and complete accepted row-set
digests are bound into `AiCollectedRestoreFacts` and its dry-run plan digest.

Supplying these values does not prove that they match the live budget/pricing
services. Before policy audit completion can contribute to runtime readiness,
the future applied validator must bind the exact live configuration epoch to
the recovery epoch. This checkpoint remains dry-run only.

This additive pre-1.0 API advances the crate to 0.60.0. It changes no entity,
column, index, constraint, backup policy, or GraphQL SDL, so AI schema module
0.51.0 remains current and no data migration is required. Encryption-key,
attachment/object, usage/counter, rule, skill, checkpoint, provider,
UI-intent, retention, and stream audits remain fatal until implemented.
Applied repair, validation, recovery epochs, and runtime reopening remain
closed.

## Unreleased: bounded restore fact collection (crate 0.58.0 to 0.59.0; schema remains 0.51.0)

Hosts beginning an empty-target restore may now construct
`OrmAiRestoreFactCollector` from the restored ORM database and pass the
verified backup manifest's AI module fingerprint to `collect`. Configure hard
bounds through `AiRestoreCollectorLimits`. Reaching a bound returns an opaque
fact set whose affected audit is `LimitExceeded`; it is not a successful
partial collection.

Use `AiRestoreReconciler::plan_collected` for new restore work. It accepts only
crate-created `AiCollectedRestoreFacts`, emits a fatal issue for every
`NotImplemented`, `LimitExceeded`, or `Invalid` audit, and returns exact fact
and plan digests for the future recovery epoch. The initial collector completes
only conservative run classification plus approval and non-revoked egress-
consent revalidation counts. Encryption-key, attachment, usage, budget,
pricing, skill, rule, checkpoint, provider-background/webhook, UI-intent,
retention, and stream audits deliberately remain `NotImplemented` and
therefore fatal.

Existing serialized `AiRestoreSnapshotFacts` and `AiRestoreReconciler::plan`
remain available for compatibility and pure simulations, but caller-populated
zero counts are not database audit evidence and must not be used as production
readiness authority. `AiCollectedRestoreFacts` does not expose the raw fact
structure publicly, and `AiCollectedRestorePlan` cannot be consumed into an
unbound plan. Use its read-only plan and digest accessors for inspection.

`AiRestorePlan::readiness_report_after_apply` has been removed. There is no
applied-restore replacement in this checkpoint because a pure plan cannot
prove mutations or post-apply validation. Existing normal-start integrations
may still supply the host-attested `AiRuntimeReadinessReport` accepted by
`AiRuntimeStartGate::open`, but that compatibility seam is not restore
authority and must remain closed after database/object import.

This pre-1.0 breaking minor advances the crate to 0.59.0 because it removes the
misleading readiness helper. It changes no
entity, column, index, constraint, backup policy, or GraphQL SDL, so AI schema
module 0.51.0 remains current and no data migration is required. Applied
restore and runtime reopening remain closed until the remaining audits,
bounded repair applier, post-apply validator, exact recovery epoch, and
non-forgeable readiness path are implemented.

## Unreleased: repository consolidation (crate 0.57.0 to 0.58.0; schema remains 0.51.0)

The source repository is now
`https://github.com/Dastari/graphql-orm.git`. Git consumers should use that URL
for AI, backup, storage, and ORM packages and pin every selected package to the
same reviewed full monorepo revision.

The consolidated workspace resolves `graphql-orm` 0.16.0,
`graphql-orm-backup` 0.7.0, and `graphql-orm-storage` 0.6.0 through workspace
paths. `agql-auth` 0.12.0 remains an exact external dependency. Remove old
internal Git URLs and local patches, regenerate `Cargo.lock`, verify one source
for every internal package, and rerun the complete backend/provider matrix.

The crate advances to 0.58.0 because the backup/storage dependency identity is
a pre-1.0 compatibility boundary. The alignment does not otherwise change AI
Rust APIs, GraphQL SDL, persistent entities, backup policy, or restore
readiness. AI schema module 0.51.0 remains current and no data migration is
required.

## Unreleased: backup 0.6 compatibility checkpoint (crate 0.56.0 to 0.57.0; schema 0.50.0 to 0.51.0)

Update `graphql-orm-backup` to the exact reviewed 0.6.0 merge at
`6a9ccedd76fd140c351c8861de72c4cb7c99feea`. It resolves the already reviewed
`graphql-orm` 0.16.0 revision
`dd68a001f47f04178bf3389dd47ee952faa6ecf0` and
`graphql-orm-storage` 0.5.0 revision
`f1a1f06483d5fd3a0b8fd17f013b3ad4dd9849c5`. Remove local path, patch, or
branch overrides and regenerate `Cargo.lock`; there must be one ORM and storage
source/type universe.

Apply AI schema module 0.51.0 before creating the next backup. There is no DDL
or row rewrite: the version bump records a persistent backup-policy semantic.
Finalized local attachment and derived-artifact `blob_reference` columns now
use `Include`, because the opaque local key is required to reconnect a restored
row to its separately restored object bytes. Treat the backup repository as
confidential and access-controlled. Quarantine keys, upload-token hashes,
provider references, credentials, and secrets remain redacted.

Existing snapshots exported under schema 0.50.0 contain a redaction sentinel
instead of the local object key and cannot prove a complete local-object
restore. Do not use them to open runtime readiness; create and verify a new
full snapshot after applying 0.51.0. Incremental ORM backup remains unavailable
until a reliable upstream change journal exists.

This checkpoint does not expose a production restore API and does not open the
runtime after database/object import. The remaining downstream work is still
to collect facts from restored rows, apply generated-ORM repairs, revalidate
all invariants, record the exact recovery epoch, and open readiness only for a
zero-fatal applied epoch. The repository consolidation section above supersedes
this checkpoint's standalone-repository source pins.

## Unreleased: generated resolver-operation bindings (crate 0.55.0 to 0.56.0; schema remains 0.50.0)

Update the exact `graphql-orm` and `graphql-orm-macros` dependency to 0.16.0 at
`dd68a001f47f04178bf3389dd47ee952faa6ecf0`. Keep `agql-auth` 0.12.0 at
`3f3b0c5365adfbe436514a681d977b600991b797`. Remove path/patch/branch
overrides and regenerate `Cargo.lock` so the runtime and derive macro resolve
one reviewed source/type universe.

Hosts registering derive-generated application operations may now build a
`GraphqlOperationContract` with `with_generated_operation` and register the
descriptor through `AiToolCatalog::register_generated_with_disclosure`.
Supply an explicit `AiGeneratedGraphqlOperationPolicy` that admits only
reviewed application entities/modules; the provided
`DenyAllAiGeneratedGraphqlOperationPolicy` is the fail-closed default.
Registration rejects hidden or ambiguous operations, catalog/operation
fingerprint drift, kind mismatches, subscriptions, and documents that do not
contain exactly one named operation selecting exactly one unaliased generated
root. Ordinary tool enablement, principal-aware host policy, resolver
authorization, finished-schema validation, projection, and disclosure remain
separate required checks.

`GraphqlOperationContract` adds the public optional `generated_operation`
field. This is a pre-1.0 public Rust struct-literal change; prefer
`GraphqlOperationContract::new` rather than struct literals. The serialized
field defaults to absent and is omitted when absent, so existing custom-root
serialized contracts continue to decode and encode as before. A generated
binding is included automatically in descriptor and approval fingerprints,
and malformed deserialized bindings fail approval/catalog validation.
Custom roots continue to use `register_with_disclosure`; that method now
rejects generated-bound contracts so catalog revalidation cannot be skipped.

This change adds no entity, column, index, constraint, public GraphQL SDL,
backup descriptor, or persistent semantic. AI schema module `0.50.0` remains
unchanged and no data migration is needed. Revalidate the complete composed
host SDL and server-authored documents during deployment. Applied restore
remains closed. The later 0.57.0 section records the reviewed backup 0.6.0
alignment and the remaining downstream collector/applier work.

## Unreleased: close raw provider file-search authority (crate 0.54.0 to 0.55.0; schema remains 0.50.0)

`ModelRequest::validate` now rejects
`ModelBuiltinTool::FileSearch { store_ids, maximum_results }`. The public enum
variant remains source-compatible as a reserved shape, but valid raw
provider vector-store IDs no longer pass provider-neutral request validation.
This is a deliberate pre-1.0 behavioral breaking change: a caller-supplied ID
cannot prove the provider object's exact creation, owner/scope/session,
attachment hash, logical profile, retention, byte-time cost, or
dependency-ordered deletion.

Hosts must remove any construction of this variant; there is no replacement
search API in this checkpoint. Continue using released attachment references
with the separately authorized ephemeral inline provider-input path where its
MIME/size policy permits. The exact profile-bound provider-file deletion seam
also remains available for already durable cleanup artifacts.

The complete future upload/index/logical-use/deletion contract is documented in
`docs/provider-files.md`. Do not work around the closed boundary by injecting a
provider ID through a custom tool, application GraphQL field, egress manifest,
or locally authored artifact row. Provider upload/search may reopen only after
all creation ambiguity, storage-time pricing, quotas, retention, cleanup, and
restore gates pass.

This change adds no entity, column, index, constraint, GraphQL SDL, backup
descriptor, or persistent semantic. AI schema module `0.50.0` is therefore
unchanged and no data migration is needed.

At that checkpoint the accompanying Slice 3-7 audit documents did not open
another public Rust, GraphQL, provider, backend, or persistence capability.
Durable tool-policy management, generated resolver-operation metadata, applied
backup/restore, provider-persistent upload/search, and MSSQL production writes
were unavailable. The later 0.56.0 section above records the generated
resolver-metadata integration; the other gates remain closed. Ignored
`.handoffs/` prompts are coordination state, not dependencies or packaged
migration artifacts.

## Unreleased: complete OpenAI background terminal reconciliation (crate 0.53.0 to 0.54.0; schema 0.49.0 to 0.50.0)

Apply AI schema module `0.50.0` while provider workers, webhook intake,
backup/restore, and runtime start are closed. The generated migration adds a
non-unique composite index over
`graphql_orm_ai_provider_webhook_receipts(provider_kind,
provider_profile_id, provider_response_id, state)`. It does not add, remove, or
rewrite columns. Existing receipt and submission rows require no data rewrite;
the index is the only structural data-store change.

The module identity also activates the previously reserved reconciliation,
terminal-message, receipt linkage/state, budget, usage, checkpoint, session
event, and inbox event facts as one terminal lifecycle contract. A restored
adapter must validate each terminal or recovery-required background submission
against its exact run, original attempt/fence, immutable outcome, uncertain or
committed reservation, usage row, optional protected output/checkpoint/events,
and processed/duplicate/recovery receipt states. Report any invalid graph
through `invalid_provider_background_submission_count` or
`invalid_provider_webhook_receipt_count`; a nonzero count keeps runtime
readiness closed. No restore path performs provider I/O.

Hosts can use the new lifecycle-aware APIs:

- `retrieve_classified` returns `Observed`, a private retryable failure proof,
  or a private recovery-required failure proof after the exact retrieval egress
  marker has been durably bound. Existing `retrieve` remains available and maps
  either classified transport failure to `AiError::ProviderFailed`.
- `handle_retrieval_failure` consumes that exact proof. Timeout, rate limiting,
  and temporary unavailability release under bounded exponential backoff;
  credential/configuration/validation/rejection failures close for recovery.
- `release_nonterminal` releases exact `queued` or `in_progress` observations.
  `close_expired` closes a bounded batch past its immutable response deadline.
- `OrmAiOpenAiBackgroundTerminalService::commit` consumes a terminal
  observation and atomically commits authoritative usage, budget/counters,
  optional protected completed output, checkpoint/session/inbox events,
  receipt states, immutable outcome, audit, submission, and run. Failed,
  incomplete, and cancelled responses never create assistant output.

The terminal service must use the deployment's immutable
`AiProviderUsageAccounting`, current `AiRuntime`, content-protection policy,
trusted clock, output bounds, principal-freshness bound, and transaction retry
bound. Do not clear an uncertain reservation, synthesize a receipt, or complete
a parked run manually. Exact replay returns `AlreadyReconciled` only after
validating the already-durable graph; conflicting evidence becomes
`RecoveryRequired`.

This is an additive public Rust API and private persistence/behavioral contract
change. It changes no public GraphQL SDL and requires no application-domain
data migration. Regenerate `Cargo.lock`, rehearse the generated prior-to-current
migration in test-owned stores, and rerun the backend-specific release matrix.

## Unreleased: exact OpenAI background retrieval boundary (crate 0.52.0 to 0.53.0; schema 0.48.0 to 0.49.0)

Apply AI schema module `0.49.0` while provider workers, webhook intake,
backup/restore, and runtime start are closed. This increment does not add or
remove a column: it activates the previously reserved nullable
`retrieval_egress_decision_id` as the durable marker that a specific
reconciliation generation was authorized to cross the provider retrieval
boundary. That persistent lifecycle meaning changes the module identity and
fingerprint even though the generated database target has no new structural
DDL.

Existing supported `0.48.0` rows require no data rewrite and have a null
retrieval-egress marker. A non-null marker created outside the `0.53.0`
generated-ORM service is not trusted migration input; keep that submission and
its run closed for reviewed recovery rather than clearing or synthesizing an
egress event manually. No application-domain data migration is required.

Hosts may construct `OrmAiOpenAiBackgroundRetrievalService` with:

- the same generated-ORM database used by the authoritative
  `OrmAiEgressDecisionAudit`;
- the ready `AiRuntime`;
- a credential-free `AiOpenAiBackgroundRetrievalRoute` fixing the original
  logical profile/destination and current policy, residency, and optional
  consent references; and
- bounded `AiOpenAiBackgroundRetrievalLimits` for the full response, visible
  content, item counts, request timeout, and principal freshness.

`retrieve` reloads the complete claim graph, rehydrates the current principal,
checks current scope/session write access and content-protection readiness,
audits a new exact `provider_response` egress decision, and atomically binds
that allow ID before transport. The registered native OpenAI provider then
performs only `GET /v1/responses/<bound resp_ ID>` at its compiled official
endpoint, with redirects disabled, just-in-time credential resolution, and a
timeout strictly shorter than the claim. Provider/profile/response swaps,
unsupported output items, malformed usage, body/visible/item overflow, and
security-relevant metadata drift fail closed.

The returned `AiOpenAiBackgroundRetrievalObservation` is bounded in-memory
provider truth only. This increment does not select or mutate webhook receipts,
release a nonterminal observation with policy backoff, settle uncertain
budget, protect/persist assistant output, append an attempt outcome, close
deadline/retry exhaustion, or terminally mutate the submission/run. If no
later terminal service consumes a retrieval result, the claim expires; a
higher-generation reclaim validates the prior egress event and clears its
stale marker before another attempt. Do not treat retrieval success as run
completion.

This is an additive public Rust API and private persistence/behavioral
contract change. It changes no public GraphQL SDL. Exact receipt selection,
nonterminal retry classification, terminal budget/output transactions,
deadline/exhaustion closure, and terminal restore validation remain closed.

## Unreleased: OpenAI background reconciliation claim schema (crate 0.51.0 to 0.52.0; schema 0.47.0 to 0.48.0)

Apply AI schema module `0.48.0` while provider workers, webhook intake,
backup/restore, and runtime start are closed. The generated migration keeps 40
private entities and adds nullable reconciliation owner, lease-expiry,
next-attempt, deadline, reconciliation-time, retrieval-egress-decision, and
terminal-message columns to
`graphql_orm_ai_provider_background_submissions`. It also adds generation and
retry counters with zero defaults and indexes the lease,
next-attempt, and deadline fields used by bounded workers. The module
fingerprint and backup descriptor change.

The migration itself does not rewrite existing submission rows. A row created
under schema `0.47.0` therefore has no reconciliation deadline or next-attempt
time and remains ineligible for future automated reconciliation. Keep such a
row parked and resolve it through the deployment's reviewed recovery process;
do not infer a historical provider-retention promise or backfill it through
application-authored SQL. No stored content or application data migration is
required. An empty background-submission table needs no operational data
handling.

Newly accepted submissions initialize generation and retry count to zero,
schedule the first attempt at local acceptance time, and capture an immutable
response-availability deadline. The deadline uses the earlier of the provider
creation timestamp or local acceptance time plus the window selected by the
acknowledged `store` value, so timestamp skew and later configuration changes
cannot extend it.

Hosts may supply public
`AiOpenAiBackgroundReconciliationWindows` through
`OrmAiOpenAiBackgroundSubmissionService::with_reconciliation_windows`.
Both values must be at least one second. Temporary `store: false` responses
default to five minutes and cannot exceed ten minutes; stored responses
default to 29 days and cannot exceed 30 days. Narrow these values when the
reviewed logical provider profile promises a shorter availability period.

Hosts may now construct
`OrmAiOpenAiBackgroundReconciliationService` with
`AiOpenAiBackgroundReconciliationLimits`. The service can claim or reclaim
only a complete accepted submission graph, heartbeat an exact owner/
generation/row-version fence, and voluntarily release that fence only before
provider retrieval. Lease lifetimes are limited to five minutes, retry delays
to one hour, candidate scans to 256 rows, nonterminal releases to 100, and
serialization retries to 16. Defaults are one minute, five minutes, 64 rows,
16 releases, and eight transaction retries. The submission ID is now an
available stable tiebreaker in the private generated ordering contract.

The returned `AiOpenAiBackgroundReconciliationClaim` is opaque. It does not
authorize credential resolution, provider retrieval, current egress, output
normalization, budget settlement, receipt mutation, or run mutation. A
deployment should not treat successful claiming as progress toward a terminal
result. Exact-response retrieval, current-authority revalidation, receipt
matching, terminal normalization, atomic terminal persistence, and deadline/
retry exhaustion closure were deliberately unavailable in that increment.

This is an additive public Rust API and private persistence/behavioral contract
change. It changes no public GraphQL SDL and requires no additional data
migration beyond schema `0.48.0`. At that checkpoint, exact-response retrieval,
receipt matching, budget settlement, protected output persistence, terminal run
mutation, and terminal restore validation remained closed.

## Unreleased: upstream dependency alignment to graphql-orm 0.15.0 and agql-auth 0.12.0

Update the exact Git dependency universe to:

- `graphql-orm` 0.15.0 at
  `6beef53633befd90a4d4810887a3e4640dc4ad91`; and
- `agql-auth` 0.12.0 at the peeled `v0.12.0` target
  `3f3b0c5365adfbe436514a681d977b600991b797`.

Remove host patches, path overrides, or direct dependencies that resolve an
older source identity. Hosts enabling the ORM's optional `auth-agql` bridge
must use the same exact auth version and revision so one public type universe
resolves.

The ORM update includes the reviewed PostgreSQL constraint-index
introspection fix from 0.13.0. Constraint-owned PRIMARY KEY and UNIQUE backing
indexes are no longer planned as ordinary `DROP INDEX` operations, and
composite UNIQUE constraints are rendered and introspected in key order.
Operators must replan the complete generated target and run an owned
prior-to-current migration rehearsal before rollout. Do not mark an older
module version as newly applied to conceal a real historical schema mismatch.

The 0.15.0 ORM also corrects bounded generated updates, deletes, and retention
purges whose `MutationLimit + 1` sentinel exceeds the public 100-row read cap.
Public GraphQL and repository read limits are unchanged. Residual or in-memory
bounded-mutation predicates now fail before selection or writes; callers must
use fully database-renderable predicates.

Direct `agql-auth` consumers must also follow its 0.10.0-to-0.12.0 migration.
Version 0.11.0 replaces split durable rate-limit load/save behavior with
revision-bound compare-and-swap; custom durable stores need an atomic revision
column or equivalent and must backfill existing rows. Version 0.12.0 adds the
typed list-valued OIDC `EssentialAcrs` request and `matched_acrs` outcome,
advances stored OIDC policies containing that requirement to representation
version 2, and requires updates to exhaustive matches and public struct
literals. This crate does not implement an auth rate-limit store or infer local
MFA from provider ACR/ACRS evidence.

This dependency alignment advances the unreleased crate from 0.50.0 to 0.51.0
and does not change the AI schema module from 0.47.0. It changes no AI entity,
GraphQL SDL, persisted AI data, backup descriptor, or application
authorization policy, so no AI data migration is required. Regenerate
`Cargo.lock`, verify one source/type universe, and rerun the full SQLite,
PostgreSQL, MSSQL, Rustdoc, Clippy, naming, SemVer, and release-policy matrix.

## Unreleased: exact OpenAI background submission binding (crate 0.49.0 to 0.50.0; schema 0.46.0 to 0.47.0)

Apply AI schema module `0.47.0` while provider workers, webhook intake,
backup/restore, and runtime start are closed. The generated migration adds the
fortieth private entity,
`graphql_orm_ai_provider_background_submissions`, with unique deterministic
submission, attempt, budget-reservation, and optional provider-response
bindings plus the exact requested output ceiling and acknowledged provider
storage choice. Existing 0.46 rows and tables need no rewrite, so no data
migration is required. The module fingerprint and backup descriptor change.

With `provider-openai` plus SQLite/PostgreSQL, hosts may construct
`OrmAiOpenAiBackgroundSubmissionService` from the existing fenced run service,
runtime, atomic budget service, egress audit, and trusted clock. Its `submit`
method accepts an active `Running` lease and an `AiProviderCallPlan` only when:

- the provider is exactly native `OpenAi`;
- the request is an initial provider-retained turn with no continuation,
  application tools, built-in tools, or attachments and with a nonzero
  provider-enforced maximum-output-token ceiling;
- exactly one model-inference manifest binds the same scope, session, run,
  profile, model, and `provider_response` retention; and
- current principal, scope/session write access, budget, egress, runtime
  readiness, and provider background capability all pass.

The service freshly rehydrates current authority, prepares a content-free
deterministic binding, and renews the exact fence in one transaction. It then
marks the reservation `uncertain`, periodically heartbeats the same fence
while awaiting the acknowledgement, and performs one provider create call. It
never retries that external boundary. Failures known to precede preparation or
transport release unused reserved capacity. The native OpenAI adapter forces
`background: true` and `stream: false`, retains the configured `store`
setting, embeds only the opaque submission UUID and collision-check key in
response metadata, bounds the JSON acknowledgement to 1 MiB, and validates its
response ID, status, timestamp, background flag, object kind, model, output
ceiling, configured storage choice, and exact echoed metadata.

A valid acknowledgement binds the response atomically and changes the run to
the new lease-free `AiRunState::WaitingProvider`. Any transport or malformed/
unpersisted acknowledgement ambiguity conservatively changes both the binding
and run to `RecoveryRequired`, retains the uncertain budget, and records only
a safe error code plus the exact immutable attempt outcome. Callers must update
exhaustive `AiRunState` matches for `WaitingProvider`; ordinary workers cannot
transition out of that state.

This slice does not retrieve provider output, match webhook receipts to a
submission, settle usage, persist assistant output, or complete/requeue a run.
Do not invoke background submission in a deployment that lacks an independently
reviewed operational process for parked or recovery-required work. The next
reconciler must freshly prove current authority, budget, egress, retention,
exact submission/receipt/response binding, and bounded provider output before
any run mutation.

Trusted third-party adapters implementing the additive default-deny
`AiProvider::submit_background` method can construct the content-free
`ProviderBackgroundSubmission` only after validating and supplying the exact
response ID/status/timestamp/model/output ceiling/storage choice;
`ProviderBackgroundBinding` remains runtime-authored and redacted.
`AiRuntime::submit_provider_background` checks runtime readiness, exact
provider registration, request proofs, and the declared background capability.
None of these values grants retrieval, reconciliation, or run-mutation
authority.

Restore fact collectors must populate the serde-defaulted but Rust-source-
breaking
`AiRestoreSnapshotFacts::invalid_provider_background_submission_count` after
checking deterministic identity, exact run/attempt/fence/profile/request/
budget/egress/response facts, output ceiling, acknowledged storage choice,
lifecycle state, and preparation/acceptance audit links. Any nonzero count is
fatal. Restored `WaitingProvider` runs always plan
`RecoveryRequired`; they are never replayed. Legacy serialized fact payloads
decode the new count as zero, but the old module fingerprint still fails until
current facts are collected and validated.

This is an additive public Rust API, new public enum variant, private schema,
backup/restore, retention-authorization, provider, budget, and run-lifecycle
contract change. It adds no public GraphQL SDL, credential persistence,
provider-file lifecycle, generic CRUD root, or application data migration.

## Unreleased: verified OpenAI webhook receipt intake (crate 0.48.0 to 0.49.0; schema 0.45.0 to 0.46.0)

Apply AI schema module `0.46.0` while provider routes/workers, backup/restore,
and runtime start are closed. The generated migration keeps 39 private entities
and extends the existing webhook-receipt placeholder with `receipt_key`,
`provider_profile_id`, `provider_event_kind`, and `provider_created_at`. Its
private primary-key metadata becomes the deterministic receipt UUID plus the
existing provider-family column so generated `insert_if_absent` works
atomically on SQLite and PostgreSQL. The full SHA-256 receipt key remains a
separate exact collision check. No generic GraphQL CRUD root is added.

No supported 0.48 deployment can contain a webhook receipt because the crate
previously exposed no writer. Therefore no data migration is needed for a
supported deployment, and the private receipt table must be empty before this
migration. A nonempty table is unsupported state: stop, keep the runtime
closed, and investigate through reviewed backup/restore or migration tooling.
Do not infer profile/event bindings or use application-authored SQL to make the
migration pass.

With `provider-openai`, construct `OpenAiWebhookHeaders` from the exact
`webhook-id`, `webhook-timestamp`, and `webhook-signature` values and pass those
with the unparsed request bytes to an exact-profile `OpenAiWebhookVerifier`.
The verifier now adds `hmac` to that feature's dependency graph. Its
`SecretRef` must resolve the profile's OpenAI webhook signing secret, not grant
provider request authority. `OpenAiWebhookVerifierLimits` can narrow the body
and replay-window bounds. Verification failures remain redacted and produce no
receipt.

On SQLite/PostgreSQL, pass only `OpenAiVerifiedWebhookEvent` to
`OrmAiProviderWebhookReceiptService::record`. Return route success only after
`Recorded` or `AlreadyRecorded`; later exact deliveries preserve the first
receipt. A same-profile/provider-event collision with changed immutable facts
returns `AiError::Conflict`. Validly signed unsupported events are recorded as
ignored. Hosts must not persist or log the raw body, signature, signing secret,
or `Debug`-redacted identifiers around this boundary.

Restore fact collectors must populate
`AiRestoreSnapshotFacts::invalid_provider_webhook_receipt_count` after checking
each receipt's deterministic identity, exact provider/profile/event/response
binding, verified-signature fact, lifecycle state, and redacted creation-audit
link. Any nonzero count is fatal to readiness. Legacy serialized fact payloads
default the new count to zero for decoding compatibility, but their old module
fingerprint still fails against schema `0.46.0` until a trusted adapter has
collected and validated current facts.

This is an additive public Rust API, feature dependency, private schema,
backup/restore metadata, and operational route contract change. It adds no
public GraphQL SDL, entity, credential persistence, background response
submission/retrieval, run binding/mutation, usage settlement, or reconciliation
worker. Supported receipts intentionally remain `pending_reconciliation` until
a future worker can re-prove the original run, attempt, fence, provider,
profile, response, budget, egress, retention, and current-authority bindings.

## Unreleased: native OpenAI exact-reference deletion (crate 0.47.0 to 0.48.0; schema 0.44.0 to 0.45.0)

Apply AI schema module `0.45.0` while attachment, retention, backup/restore,
and runtime workers are closed. The generated migration keeps 39 private
entities and adds nullable `provider_kind` and `provider_profile_id` columns to
private attachment artifacts. It adds no table, index, or constraint. Rows
without a provider reference need no data rewrite.

Every artifact carrying `provider_reference` must now carry its exact supported
provider family and logical provider profile. Legacy provider-reference rows
without either binding deliberately fail validation and cleanup. Reconcile
those rows only while the runtime is closed through a reviewed trusted
migration or restore process that can prove the original owner; do not infer a
provider/profile, issue application-authored SQL, or clear the reference to
make validation pass. Successful fenced cleanup clears the reference and both
ownership bindings atomically before retention may delete artifact metadata.

`AiProviderFileDeletionRequest` adds `provider_kind()` and
`provider_profile_id()` getters. Host implementations of
`AiProviderFileDeletionService` should route and authorize from those exact
values and continue to treat the opaque reference as sensitive.

With `provider-openai`, hosts may construct `OpenAiFileDeletionService::new`
with the exact logical profile ID, `OpenAiProviderConfig`, and `AiSecretStore`,
then install it through
`OrmAiAttachmentService::with_provider_file_deletion_service`. The adapter is
fixed to OpenAI's official Files endpoint, cannot list/upload/search/read file
content, validates the exact deletion acknowledgement, and confirms absence by
retrieving the same file and requiring not found. It rejects another provider
family, logical profile, artifact kind, or malformed OpenAI file ID before
transport. A configured profile must continue to resolve the same OpenAI
project/organization ownership domain used when the artifact was created.

This is an additive public Rust API plus private schema and retention-contract
change. It adds no provider upload/search lifecycle, GraphQL SDL, egress or
budget authority, credential persistence, entity, or application data rewrite
for ordinary rows.

## Unreleased: authoritative provider built-in unit pricing (crate 0.46.0 to 0.47.0; schema 0.43.0 to 0.44.0)

Apply AI schema module `0.44.0` while provider workers, pricing administration,
budget reconciliation, backup/restore, and runtime start are closed. The
generated migration keeps 39 private entities and adds two nonnegative,
defaulted columns to each append-only private pricing version:
`web_search_microunits_per_call` and `file_search_microunits_per_call`.
Existing versions receive zero for both dimensions; no application-authored
SQL, row copy, or content rewrite is required. Create a new immutable pricing
version before enabling either built-in rather than changing an old row.

`CreateAiPricingPolicyInput` and `AiPricingPolicyView` add both rate fields.
They are deployment-supplied exact integer rates: the crate does not embed,
discover, or refresh provider prices. Nonzero administration remains denied
until the host explicitly configures
`AiPricingCatalogManagementLimits::with_maximum_builtin_tool_microunits_per_call`.
Restore collectors must validate both new rates, the exact scope/provider/model
binding, unique version reference, and creation-audit linkage before reporting
zero `invalid_pricing_policy_count`.

Preflight callers must populate `AiPricingQuoteRequest::builtin_tools` with the
distinct enabled `AiPricedBuiltinToolKind` values and copy the exact shared
`ModelRequest::maximum_builtin_tool_calls` value into
`maximum_builtin_tool_calls`. With no supported built-ins, pass an empty vector
and zero. A supported quote reserves the shared maximum as `tool_units` and
prices every possible call at the greatest enabled per-call rate, so a mixed
web/file-search request remains conservative.

Every `ModelRequest` literal must initialize `maximum_builtin_tool_calls`. Use `None`
when no provider built-in is exposed. A built-in request requires `Some(1..=64)`;
the native OpenAI adapter sends that value as `max_tool_calls` and the executor
rejects a request ceiling above its deployment-owned stream limit.
Configure that independent local limit with
`AiProviderCallLimits::with_maximum_builtin_tool_calls`; the existing
`with_maximum_tool_calls` continues to bound custom application-tool calls.
`AiBudgetReservation::authorize_provider_call` adds
`requested_maximum_tool_units`; pass zero for requests without built-ins.
The resulting opaque proof and `ProviderRequestContext` recheck both output and
tool ceilings immediately before transport.

`AiProviderUsageObservation::builtin_tools` is replaced by
`builtin_usage`, returning `AiProviderBuiltinUsage`. Accounting now sees only
exact normalized completed counts, never the requested tool configuration.
Unknown, duplicate, unmatched, over-limit, or incomplete start/completion pairs
fail after the transport boundary and leave the reservation uncertain.
Requested-but-unused built-ins contribute zero units. `OrmAiPricingService`
settles exact web/file-search counts; completed code-interpreter or
image-generation calls remain fail-closed because their authoritative billing
dimensions are not yet modeled.

This is an intentional pre-1.0 breaking Rust API, GraphQL input/output SDL,
private schema, budget-proof, provider-transport, accounting, backup, and
restore-validation change. It adds no entity, index, constraint, credential,
provider-persistent file, background response, or webhook lifecycle. Existing
pricing rows need no data rewrite beyond the generated defaulted-column
migration.

## Unreleased: content-free operational telemetry (crate 0.45.0 to 0.46.0; schema remains 0.43.0)

No database migration, private entity change, GraphQL SDL change, persistent
semantic change, backup change, or restore-fact format change is required. The
AI schema module remains `0.43.0` with 39 private entities.

Hosts may install an exporter-neutral `AiOperationalTelemetrySink` behind the
cloneable `AiOperationalTelemetry` emitter. Emitters pass an owned typed event
to a synchronous, infallible method; sinks should enqueue and return promptly,
may drop events under bounded backpressure, and must not make telemetry
availability affect provider, tool, recovery, retention, or restore outcomes.
There is intentionally no built-in OpenTelemetry dependency or network
exporter.

Use one fresh `AiTelemetryOperationId` to correlate a start/finish pair. It is
random telemetry-only state, not derived from a session, run, attempt,
principal, tool, or provider reference. Do not use it as a metric attribute.
Provider observations expose `gen_ai.operation.name = chat`, authoritative
token counts after success, and well-known native provider values only. Model
and profile names remain excluded because their registry/cardinality and
classification are deployment-owned.

The typed vocabulary cannot carry prompts, model output, tool arguments or
results, GraphQL documents, principal/durable resource IDs, provider response
IDs, endpoint URLs, secret references, arbitrary errors, restore fingerprints,
restore issue/resource text, or retention cursors. `AiRetentionTelemetry`,
`AiRestorePlanTelemetry`, and `AiRestoreReadinessTelemetry` project existing
reports into content-free aggregates; the projections are operational signals,
not audit, erasure, recovery, or runtime-readiness proofs. Existing integrations
need no code change unless they choose to install a sink. This is an additive
public Rust API change with no data migration.

## Unreleased: deleting-session lifecycle closure (crate 0.44.0 to 0.45.0; schema 0.42.0 to 0.43.0)

Apply AI schema module `0.43.0` while session, inbox, retention, attachment,
backup/restore, and runtime workers are closed. Do not run 0.45.0 code against
a module still registered as 0.42.0. The generated migration keeps 39 private
entities, makes the private inbox protected-payload column nullable, and adds a
nullable payload-purge timestamp plus a defaulted CAS row version. It adds no
table, index, constraint, or entity. Existing inbox rows remain in the retained
payload state; no application-authored SQL, data copy, or content rewrite is
required. Private session-state and inbox-session filters also become explicit,
and `deleted` becomes a durable terminal session state.

Deleting-session retention now queries protected principal-inbox events by
their exact session binding and CAS-clears one bounded page of payloads after
the current `deleted_content_purge_seconds` cutoff. Each row receives a trusted
purge timestamp while its principal sequence is retained, so this worker does
not punch a hole in the shared cross-session stream. Inbox readers encountering
a tombstone require an explicit cursor reset; ordinary prefix pruning may later
delete the row contiguously. Message content cannot be scrubbed in the same pass
that finds an unpurged inbox page, so a duplicated notification payload cannot
outlive its source message. Use
`AiSessionRetentionLimits::with_inbox_event_limit` when inbox and session-event
cardinality need different hard bounds.

Once every ordered phase is exhausted, the worker re-proves the current policy
and cutoff, zero remaining session/context/attachment protected rows, a
complete database-side proof that no exact-session inbox row lacks its payload-
purge timestamp, complete retained message tombstones, a bounded entirely
terminal run set, zero current checkpoint pointers, and zero immutable
coordinator checkpoints.
The immediately preceding append-only purge transaction has independently
re-proved proposal/item and tool/approval tombstones plus exact external-object
absence. Only then does one state-machine transaction replace the user-authored
title with an empty tombstone, transition `deleting` to `deleted`, and append a
redacted `finalize_session_deletion` audit. Audit, usage, egress, attempt,
message/run tombstone, ownership/scope, and other required non-content security
facts remain.

Session list queries now constrain state before pagination so deleting/deleted
shells cannot consume visible windows. Direct lookup also hides any session
with `deleted_at`, and repeated delete requests return success for either
`deleting` or `deleted`. No public GraphQL SDL changes. The public Rust report
adds `deleting_session_inbox_payloads_purged` and
`deleting_sessions_finalized`; exhaustive literals must initialize them or use
`..Default::default()`. Restore collectors must extend their existing
`invalid_session_retention_count` validation to reject a `deleted` shell with a
nonempty title, a malformed inbox payload tombstone, any remaining
protected/external session dependency, a nonterminal run, current or retained
checkpoint, missing message tombstone, or an invalid deletion audit transition.

There is no application-authored data migration. Existing `deleting` sessions
continue through bounded scheduled passes and finalize only after all current
proofs succeed. Existing serialized restore facts are unchanged. This is an
intentional pre-1.0 public Rust API, private persistent-semantics, retention,
restore-validation, session-query, and audit behavior change.

## Unreleased: protected context compaction (crate 0.43.0 to 0.44.0; schema 0.41.0 to 0.42.0)

Apply AI schema module `0.42.0` while session, run, provider, compaction,
retention, backup/restore, and runtime workers are closed. Do not run 0.44.0
code against a module still registered as 0.41.0. The generated migration
keeps 39 private entities and adds no table, column, index, constraint, or row
rewrite. It changes private generated insert metadata so the trusted context-
checkpoint writer supplies the primary key before protecting its payload, and
advances the module because exact checkpoint coverage and ordinary-retention
invalidation are new persistent semantics. No consumer schema, application
SQL, protected-value copy, or data migration is required.

The new `OrmAiContextCompactionService::prepare` operation requires a current
running `AiRunLease`, rehydrates its principal, rechecks owner/session/scope
write access, resolves current content protection, and renews the fence. The
requested boundary must advance the latest valid checkpoint, cover a complete
contiguous message range within hard message/block/byte bounds, and leave at
least `minimum_recent_messages` verbatim. A subsequent checkpoint may use the
latest protected summary as its parent and adds only the next exact contiguous
message segment. The prepared provider request contains sensitive opened
content and must remain inside the trusted backend.

Hosts construct the ordinary `AiProviderCallPlan` from
`AiPreparedContextCompaction::model_request`. Its single model-inference
manifest must use purpose `context_compaction`, the exact
`egress_sources`, the returned session/run/scope/provider/model, and byte/token
estimates no smaller than the prepared values. All message blocks and parent
summaries are conservatively classified `Restricted`; user messages retain
`UserProvided` trust and assistant/summary sources remain
`ExternalUntrusted`. The ordinary provider executor still supplies fresh
principal authorization, exact egress decision/audit, atomic budget
reservation, transport uncertainty, and authoritative usage settlement.

Pass only that executor's `AiProviderCallResult` to `persist`. Persistence
rejects a swapped fence/request/provider/model/manifest, custom or built-in
tools, non-visible event kinds, empty/oversized summary text, nonpositive
committed output usage, stale parent lineage, changed message/block rows, and
checkpoint lookahead overflow. The final state-machine transaction re-proves
every source and the current running lease before inserting a protected
payload containing the chained source hash, direct message/block provenance,
parent reference, and run/attempt/budget evidence. Carry the returned renewed
lease into the next run operation. `load_latest` likewise renews and
reauthorizes before opening the latest valid summary; loaded summary text is
untrusted model output and never grants tool, resolver, egress, or replay
authority.

Ordinary message retention now invalidates coverage by physically deleting
every checkpoint whose `through_sequence` could include an eligible expiring
message before scrubbing the message in the same transaction. The checkpoint
query uses one-row lookahead; an over-bound set blocks the message without any
partial deletion. Deleting-session retention keeps its stronger existing
context-before-content page ordering. `AiSessionRetentionReport` adds
`context_checkpoints_invalidated`; downstream exhaustive literals must
initialize it or use `..Default::default()`.

`AiRestoreSnapshotFacts` adds the serde-defaulted but Rust-source-breaking
`invalid_context_checkpoint_count`. Restore collectors must validate exact
prefix and parent lineage, 64-character lowercase source hashes, protected
payload associated identity, direct provenance ordering, positive token
observation, provider/model metadata, run/attempt/generation and committed
budget evidence, plus retention-invalidated rows. Any invalid row increments
that count and keeps readiness closed. Existing serialized restore facts
default the new count to zero, but trusted collectors must populate it after
upgrading.

Existing private checkpoint rows were never produced by a supported service.
The new reader refuses legacy or malformed payloads; deployments that contain
such rows must classify them through restore preflight and remove/rebuild them
under their reviewed maintenance process before opening the runtime. This is a
pre-1.0 public Rust API, private schema-metadata, restore, provider-orchestration,
and retention-behavior change. It changes no public GraphQL SDL, Cargo feature
or default, table/entity count, append-only policy, or dependency revision.

## Unreleased: attachment-artifact retention (crate 0.42.0 to 0.43.0; schema 0.40.0 to 0.41.0)

Apply AI schema module `0.41.0` while session-retention, attachment-cleanup,
provider-file, backup/restore, and runtime workers are closed. Do not run
0.43.0 code against a module still registered as 0.40.0. The generated
migration keeps the existing 39 private entities and adds five nullable
cleanup columns to `graphql_orm_ai_attachment_artifacts`: state, generation,
lease expiry, retry count, and next-attempt time. It also adds stable
created-time/ID keyset metadata and redacts provider references from generated
backup descriptors. Existing artifact rows retain null cleanup state and no row
data is rewritten. No consumer table, protected value, local object key, or
provider reference needs an application-authored migration or copy.

After the deleting-session cutoff, retention now loads the complete artifact
set under `maximum_attachment_artifacts_per_session` with one-row lookahead.
It first CAS-moves each valid artifact into private cleanup state. The separate
attachment worker re-proves the exact parent attachment, deleting session,
current scope policy, and cutoff before rotating a generation and lease. Local
blob deletion must be followed by exact absence confirmation. A provider
reference additionally requires `provider_file_delete_required = true` and an
installed `AiProviderFileDeletionService`; its `Ok(())` contract must mean the
exact provider object is authoritatively absent. Provider expiry, an
unconfigured boundary, or an ambiguous response is not deletion proof.

Only after every external object is confirmed absent does one CAS clear the
artifact blob/provider references and protected derivative, write a tombstone,
and append redacted audit. A later retention pass physically deletes that
artifact metadata, then requests cleanup of the parent attachment. Parent
metadata and linked message content cannot be removed earlier. Retry backoff,
expired leases, concurrent workers, and over-bound sets retain the unsafe
dependency.

Public Rust additions are `AiProviderFileDeletionRequest`,
`AiProviderFileDeletionService`,
`OrmAiAttachmentService::with_provider_file_deletion_service`,
`AiSessionRetentionLimits::with_attachment_artifact_limit`, and its getter.
`AiAttachmentCleanupReport` adds four artifact counters;
`AiSessionRetentionReport` adds artifact cleanup-request and metadata-delete
counters. Downstream exhaustive struct literals must initialize the new fields
or use `..Default::default()`. The cleanup report's original four counters
continue to describe parent attachment rows only.

This is a pre-1.0 public Rust API, private persistent-shape,
backup/schema-fingerprint, keyset-metadata, and retention-behavior change. It
changes no public GraphQL SDL, Cargo feature/default, table/entity count,
append-only policy, or consumer schema. Restore fact collectors must count an
invalid artifact cleanup state, broken parent link, or unconfirmed object
reference in `invalid_attachment_count`; nonzero restore facts keep readiness
closed. Run complete repeated retention and cleanup cycles after migration;
one report is not an erasure certificate.

## Unreleased: orphaned protected-checkpoint retention (crate 0.41.0 to 0.42.0; schema 0.39.0 to 0.40.0)

Apply AI schema module `0.40.0` while session, run, coordinator, retention, and
restore workers are closed. Do not run 0.42.0 code against a module still
registered as 0.39.0. The generated migration adds no table, column, index,
constraint, entity, or retention opt-in and rewrites no row data. The module
version advances because `raw_payload_retention_seconds` now also governs
physical deletion of narrowly selected protected coordinator checkpoints. No
application SQL, consumer-table change, protected-value rewrite, or
application-authored data copy is required.

The age-based checkpoint phase considers only the protected
`provider_turn_persisted`, `tool_batch_persisted`, and
`supervised_tool_batch_persisted` kinds on terminal runs. A candidate must be
at or before the checked current cutoff and absent from every current run
pointer. Inside the database-enforced append-only retention transaction, the
worker re-proves the exact current scope policy, bounded run history, closed
attempt outcome, committed/reconciled budget reservation, and checkpoint
metadata without reading `protected_state`. A provider-turn checkpoint also
requires either its exact terminal tombstoned tool set or the later current
final-output checkpoint plus durable assistant message. Tool-batch checkpoints
require their exact terminal tombstoned calls and approvals. Every selected row
validates before a deterministic exact-cardinality purge and redacted audit.

Current checkpoints, nonterminal or recovery-required runs, missing/ambiguous
attempt outcomes, untombstoned tool authority, incomplete final-output proof,
lookahead overflow, and malformed correlation remain intact. Post-deletion-
cutoff sessions continue through the stronger whole-session deletion workflow
instead. Audit, attempt/outcome, budget/usage, egress, tool/approval metadata,
and session/run shells remain.

`AiSessionRetentionReport` adds `expired_run_checkpoints_deleted` and
`raw_checkpoint_purges_blocked`. Downstream exhaustive struct literals must
initialize them or use `..Default::default()`. This is a pre-1.0 public Rust
API, schema-module semantic, and retention-behavior change. It changes no
public GraphQL SDL, Cargo feature/default, private entity shape/count,
append-only opt-in, or consumer schema. Run complete bounded scan cycles after
migration; one report is not an erasure certificate.

## Unreleased: age-based terminal tool payload retention (crate 0.40.0 to 0.41.0; schema 0.38.0 to 0.39.0)

Apply AI schema module `0.39.0` while session, run, tool, approval,
coordinator, retention, and restore workers are closed. Do not run 0.41.0 code
against a module still registered as 0.38.0. The generated migration adds no
table, column, index, constraint, or entity and rewrites no row data. The module
version advances because `raw_payload_retention_seconds` now has an operational
persistent meaning for the tool/approval tombstones introduced in 0.40.0. No
application SQL, consumer-table change, protected-value rewrite, or
application-authored data copy is required.

For active, archived, and pre-deletion-cutoff sessions, a bounded retention
pass now computes the exact current policy cutoff and considers only tool calls
whose trusted `completed_at` is at or before it. The owning run and exact
application-tool step must be terminal, and any referenced one-shot approval
must be exact, terminal, and state-compatible. Eligible approval resource
bindings/action previews are cleared before the matching tool arguments/result,
and both rows receive `payload_purged_at`. Newer calls and nonterminal runs or
pending/approved/resume-claimed approvals remain intact and do not block an
independent eligible terminal subset. A malformed eligible graph, missing
completion time, lookahead overflow, or CAS race fails closed without partial
scrubbing.

The same redacted IDs, hashes, states, authorization and egress evidence,
approval decision/use metadata, application audit references, timestamps, and
CAS versions documented for 0.40.0 remain. Provider adapters do not persist raw
HTTP response envelopes; they normalize bounded results. Protected provider
state inside coordinator checkpoints has a separate dependency lifecycle and
is not removed by this age-based tool phase.

`AiSessionRetentionReport` adds `expired_tool_payloads_purged`,
`expired_approval_payloads_purged`, and `raw_payload_purges_blocked`.
Downstream exhaustive struct literals must initialize the new fields or use
`..Default::default()`. This is a pre-1.0 public Rust API, schema-module
semantic, and retention-behavior change. It changes no public GraphQL SDL,
Cargo feature/default, private entity shape/count, append-only policy, or
consumer schema. Run complete bounded scan cycles after migration; one report
is not an erasure certificate.

## Unreleased: deleting-session tool and approval tombstones (crate 0.39.0 to 0.40.0; schema 0.37.0 to 0.38.0)

Apply AI schema module `0.38.0` while session, run, tool, approval, proposal,
attachment, coordinator, retention, and restore workers are closed. Do not run
0.40.0 code against a module still registered as 0.37.0. The generated
migration keeps the existing 39 private entities, adds nullable
`payload_purged_at` columns to the tool-call and approval tables, makes tool
`protected_arguments` nullable, and makes approval
`protected_resource_bindings`/`protected_action_preview` nullable. Tool
`protected_result` was already nullable. Use only the generated `graphql-orm`
migration; no application SQL, consumer-table change, blob-key rewrite, or
application-authored data copy is required. Existing protected values remain
unchanged until retention proves them eligible.

At and after the exact current deleting-session cutoff, repeated bounded scan
cycles now order protected content as context summaries, proposal payloads,
tool/approval payloads, attachment cleanup, message bodies, and terminal
coordinator checkpoints. A tool pass first proves the complete session run,
tool-call, and approval sets under lookahead bounds. Every run must be terminal;
each call must have a matching finished application-tool step and one of the
closed terminal outcomes; and each referenced approval must be exact,
one-shot, terminal, and state-compatible with that call. Pending, approved,
resume-claimed, nonterminal, recovery-required, over-bound, malformed, or
inconsistently tombstoned state retains every tool/approval payload and blocks
later content cleanup.

For an eligible whole-session set, one transaction clears approval resource
bindings and canonical previews before clearing tool arguments/results, writes
both tombstone timestamps, and appends redacted audit. IDs, provider/tool
references, canonical hashes, risk, authorization and egress decisions,
application audit references, approval decision/use state, timestamps, and CAS
versions remain. A later checkpoint-purge transaction independently re-proves
the bounded terminal graph and complete tombstone shape before deleting any
append-only checkpoint. Ordinary approval, checkpoint, and consequential-tool
paths treat missing protected payload as unusable and fail closed.

The existing `AiSessionRetentionLimits` constructors remain source-compatible
and derive tool/approval defaults from the message limit. Call
`with_tool_payload_limits` for independent `1..=5_000` tool-call and approval
bounds; new getters return both. `AiSessionRetentionReport` adds
`deleting_session_tool_payloads_purged`,
`deleting_session_approval_payloads_purged`, and
`tool_payload_purges_blocked`. Downstream exhaustive struct literals must
initialize the new fields or use `..Default::default()`.

This is a pre-1.0 public Rust API, private persistent-shape,
backup/schema-fingerprint, and retention-behavior change. It changes no public
GraphQL SDL, Cargo feature/default, table/entity count, append-only policy, or
consumer schema. Deploy the generated schema migration, then run retention in
complete repeated cycles. One pass is not an erasure certificate; tool and
approval metadata, provider raw payloads, proposal metadata, attachment
artifacts, session shells, and immutable audit/usage/history facts remain.

## Unreleased: deleting-session proposal tombstones (crate 0.38.0 to 0.39.0; schema 0.36.0 to 0.37.0)

Apply AI schema module `0.37.0` while session, proposal, retention, attachment,
coordinator, and restore workers are closed. Do not run 0.39.0 code against a
module still registered as 0.36.0. The generated migration keeps the existing
39 private entities, adds nullable `payload_purged_at` to the proposal table,
and makes proposal `protected_payload`/`source_references` plus proposal-item
`protected_suggested_value`/`source_references` nullable. Use only the generated
`graphql-orm` migration; no application SQL, consumer-table change, blob-key
rewrite, or application-authored data copy is required. Existing non-null
payloads and sources remain unchanged until retention proves them eligible.

At and after the exact current deleting-session cutoff, repeated bounded scan
cycles now order protected content as context summaries, proposal payloads,
attachment cleanup, message bodies, and terminal coordinator checkpoints. A
proposal pass first proves the complete session proposal/item set is within its
lookahead bounds. It retains every accepted or accepted-edited proposal because
the ordinary application mutation or authoritative outcome recorder may still
be pending. It may tombstone only rejected, applied, expired, or expired
pending-review proposals whose owning run is terminal. The same transaction
clears all protected item values/rationales/sources/review values, clears the
parent protected payload/sources, writes `payload_purged_at`, changes an expired
pending review to `expired`, and appends redacted audit. Identity, schema,
logical item count, review decisions, creator/reviewer, applied resource and
application-audit references, timestamps, state, and CAS versions remain.

The existing `AiSessionRetentionLimits` constructors remain source-compatible
and derive proposal/item defaults from message/block limits. Call
`with_proposal_limits` for independent `1..=5_000` proposal and `1..=20_000`
item bounds; new getters return both. `AiSessionRetentionReport` adds
`deleting_session_proposal_payloads_purged` and
`proposal_payload_purges_blocked`. Downstream exhaustive struct literals must
initialize the new fields or use `..Default::default()`.

This is a pre-1.0 public Rust API, private persistent-shape,
backup/schema-fingerprint, and retention-behavior change. It changes no public
GraphQL SDL, Cargo feature/default, table/entity count, append-only policy, or
consumer schema. Deploy the generated schema migration, then run retention in
complete repeated cycles. One pass is not an erasure certificate; tool calls,
approvals, provider raw payloads, proposal metadata, attachment artifacts,
session shells, and immutable audit/usage/history facts remain.

## Unreleased: verified deleting-session attachment cleanup (crate 0.37.0 to 0.38.0; schema 0.35.0 to 0.36.0)

Apply AI schema module `0.36.0` while session writers, attachment upload and
cleanup workers, retention workers, provider attachment reopeners, and restore
callbacks are closed. Do not run 0.38.0 code against a module still registered
as 0.35.0. The generated migration adds no table, column, index, constraint,
or entity and rewrites no row data. It advances the module because existing
attachment `quarantine_state`/`processing_state` values now include a private
`deleting`/`retention_cleanup_required` transition whose meaning is bound to
the exact current session-deletion cutoff. No consumer table, protected-payload
rewrite, blob-key rewrite, or application SQL is required.

Hosts must schedule both maintenance services. After
`deleted_at + deleted_content_purge_seconds`,
`OrmAiSessionRetentionService` proves the current exact scope policy and a
whole-session attachment lookahead bound. Artifact-free rows that still own or
may own storage enter the retention cleanup state by CAS; no reference is
cleared at this step. `OrmAiAttachmentService::cleanup_once` then reloads the
session and policy in its claim transaction, re-proves the cutoff, claims one
generation, deletes only the stored opaque final/quarantine references, and
verifies absence. Storage errors or ambiguous absence checks preserve the
references in bounded backoff. A later retention pass may physically delete an
ordinary attachment row only when it has no artifacts, both blob references
and its upload capability hash are absent, its cleanup is complete, and its
deleted timestamp plus a positive cleanup generation are present. Linked
message scrubbing can proceed only after that metadata deletion.

Attachment artifacts—including provider-file references, derivative blobs,
or protected artifact content—remain blockers. This release does not infer
provider deletion, clear an artifact, or weaken any append-only fact. Runs,
attempt history, non-checkpoint immutable facts, tool/proposal payloads, and
session shells remain. One report is not an erasure certificate.

The existing `AiSessionRetentionLimits` constructors remain source-compatible
and use their message bound as the default attachment bound. Call
`with_attachment_limit` to set an independent `1..=5_000` whole-session proof
bound; `maximum_attachments_per_session` returns it.
`AiSessionRetentionReport` adds
`deleting_session_attachment_cleanups_requested`,
`deleting_session_attachments_deleted`, and `attachment_cleanups_blocked`.
Downstream exhaustive struct literals must initialize the new public fields or
use `..Default::default()`.

This is a pre-1.0 public Rust API and persistent lifecycle-behavior change. It
changes no GraphQL SDL, Cargo feature/default, entity shape, append-only policy,
or protected row representation. No row-data migration is needed, but hosts
must deploy the new module version and run cleanup plus retention repeatedly;
running retention without cleanup intentionally leaves attachments blocked.

## Unreleased: terminal run-checkpoint purge (crate 0.36.0 to 0.37.0; schema 0.34.0 to 0.35.0)

Update the exact `graphql-orm` pin from 0.7.0 to 0.9.0 at
`f996cdbe2ef1867dea029ec3ff16e051dbe7566e`, refresh one dependency lockfile,
and apply AI schema module `0.35.0` while session writers, coordinator workers,
retention workers, and restore callbacks are closed. Do not run 0.37.0 code
against a module still registered as 0.34.0. The generated migration adds no
table, column, index, constraint, or entity and rewrites no row data. It does
change managed append-only enforcement for
`graphql_orm_ai_run_checkpoints`: SQLite and PostgreSQL gain the reviewed
transaction-scoped retention-delete path while ordinary update/delete remains
prohibited. Checkpoint IDs also become privately sortable so bounded retention
pages use stable `created_at ASC, id ASC` ordering. PostgreSQL enforcement
objects and managed row-security integration are regenerated by `graphql-orm`;
hosts must not reproduce them with application SQL.

At and after the existing deleting-session cutoff, repeat bounded complete
scan cycles. The worker still removes protected events and context summaries
before eligible message content. Only after those sources are exhausted and
the configured run page proves every run terminal does an ordinary
state-machine transaction validate each current checkpoint and clear
`latest_checkpoint_id`. A separate retention transaction then reloads the
session and policy, repeats the empty-source and terminal-run proofs, requires
all pointers to be absent, purges one exact bounded checkpoint ID set, and
appends a redacted audit in the same commit. A crash between transactions
leaves an orphan checkpoint for a later pass rather than a dangling pointer.

CAS conflicts during ordinary pruning now roll back the entire per-session
transaction before incrementing `sessions_conflicted`. Hosts may safely retry a
later scan cycle; no earlier deletion or pointer change from the conflicted
transaction is committed without its audit.

Only run checkpoints opt in. Immutable run attempts/outcomes, pricing and
skill versions, usage, egress, and audit facts remain non-purgeable. Runs,
messages, session shells, attachments/external objects, tool/proposal payloads,
and unsafe dependencies also remain. MSSQL remains schema-only/read-only and
does not opt the entity into retention purge. One report is not an erasure
certificate.

The existing `AiSessionRetentionLimits` constructors remain source-compatible.
They derive run and checkpoint bounds from their existing message/context
bounds; call `with_run_checkpoint_limits` to set independent values. New public
getters expose those values. `AiSessionRetentionReport` adds
`deleting_session_run_checkpoint_references_cleared`,
`deleting_session_run_checkpoints_deleted`, and
`run_checkpoint_purges_blocked`; exhaustive downstream struct literals must
initialize them or use `..Default::default()`.

Constructing `OrmAiSessionRetentionService` installs the exact
`graphql_orm_ai.run_checkpoint.retention_purge` entity-policy grant on the
service's cloned database handle while delegating every other access surface
to the handle's existing policy. This construction is the host's explicit
enablement of trusted maintenance; it grants no GraphQL or arbitrary purge
surface. Existing row policy may still deny a selected checkpoint.

This is a pre-1.0 public Rust, dependency, database-enforcement, authorization,
backup/schema-fingerprint, and runtime-behavior change. It changes no GraphQL
SDL, Cargo feature/default, entity shape, or protected row representation. No
AI row-data migration, consumer-table migration, or protected-payload rewrite
is required.

## Unreleased: context-first deleting-session retention (crate 0.35.0 to 0.36.0; schema 0.33.0 to 0.34.0)

Apply AI schema module `0.34.0` while session writers, context workers,
retention workers, subscriptions, and restore callbacks are closed. Do not run
0.36.0 code against a module still registered as 0.33.0. The generated
migration adds no table, column, index, constraint, or entity and still owns 39
private records. It advances the module because existing session,
context-checkpoint, message/block, retention-policy, and audit records now have
a context-before-content deletion meaning. No data copy, protected-payload
rewrite, consumer table, or application SQL is required.

After the existing deleting-session cutoff, each
`OrmAiSessionRetentionService` transaction now loads at most the configured
context-checkpoint bound. A nonempty page is validated and deleted atomically,
and all message scrubbing is deferred for that session until a later pass.
Hosts must repeat complete bounded scan cycles until all protected context
summaries are gone; only then can eligible terminal unattached message content
be scrubbed. Protected event deletion may progress in the same earlier passes.
This order prevents a retained summary from outliving message content it may
cover.

The existing four-argument `AiSessionRetentionLimits::new` remains compatible
and uses `maximum_messages_per_session` as the context-checkpoint bound. Hosts
that need an independent limit should migrate to
`new_with_context_checkpoints`. `AiSessionRetentionReport` adds the public
`deleting_session_context_checkpoints_deleted` field; downstream exhaustive
struct literals must initialize it or use `..Default::default()`.

This slice deletes only deleting-session context-summary rows. Ordinary
message-retention invalidation, context-summary production/selection, run and
coordinator checkpoints, tool/proposal payloads, attachment/external content,
append-only facts, and final session-shell deletion remain closed. The context
producer must stay disabled until exact source coverage and ordinary-retention
invalidation are implemented. This is a pre-1.0 public Rust API and persistent
behavior change with no GraphQL SDL or data migration.

## Unreleased: deleting-session content cutoff (crate 0.34.0 to 0.35.0; schema 0.32.0 to 0.33.0)

Apply AI schema module `0.33.0` while session writers, retention workers,
subscriptions, and restore callbacks are closed. Do not run 0.35.0 code
against a module still registered as 0.32.0. The generated migration adds no
table, column, index, constraint, or entity and still owns 39 private records.
It advances the module because existing session, protected event,
message/block, run, attachment, retention-policy, and audit records now have a
deleting-session content-cutoff meaning. No data copy, protected-payload
rewrite, consumer table, or application SQL is required.

Hosts should continue scheduling `OrmAiSessionRetentionService` as bounded
keyset scan cycles. For an exact `deleting` session with a valid `deleted_at`,
the worker now compares that timestamp plus the current scope policy's
`deleted_content_purge_seconds` to its trusted clock. Before the cutoff, the
existing ordinary live-delta/message-retention rules apply. At and after the
cutoff, each bounded session transaction may delete every protected session
event kind and scrub eligible terminal unattached message previews and blocks
even when `message_retention_seconds` is absent. Repeat complete scan cycles
until operational telemetry shows no further eligible rows; one report is not
an erasure certificate.

The worker preserves session/message metadata, unsafe message content linked
to nonterminal runs or attachments, attachments/blobs, provider-persistent
files, raw provider/tool payloads outside these rows, checkpoints, proposals,
approvals, usage, egress decisions, audit facts, fencing, and restore evidence.
It appends a redacted `session_deletion_retention_expired` audit in the same
transaction as each changed session. Those retained dependencies require
separately ordered workers; this slice begins but does not complete the
`deleting` lifecycle. Append-only retention remains closed until the reusable
generated-ORM deletion primitive is reviewed upstream.

`AiSessionRetentionReport` adds the public
`deleting_session_events_deleted` field. Downstream exhaustive struct literals
must initialize it or use `..Default::default()`. This is a pre-1.0 public Rust
API and persistent-behavior change with no GraphQL SDL or data migration.

## Unreleased: live approval-wait reconciliation (crate 0.33.0 to 0.34.0; schema 0.31.0 to 0.32.0)

Apply AI schema module `0.32.0` while run claimers, approval workers, generic
expired-lease recovery, and restore callbacks are closed. Do not run 0.34.0
code against a module still registered as 0.31.0. The generated migration adds
no table, column, index, constraint, or entity and still owns 39 private
records. It advances the module because existing approval, tool-call, run-step,
provider-turn checkpoint, run, event, audit, and attempt-outcome records now
have a live approval-wait reconciliation meaning. No data copy, protected
payload rewrite, consumer table, or application SQL is required.

Hosts should construct `OrmAiApprovalWaitReconciliationService` with the same
generated ORM database, run service, current-principal resolver, content
protection boundaries, clock, and a current
`AiApprovalWaitReconciliationPolicy`. Configure positive principal/wait
durations and a bounded `1..=256` candidate scan through
`AiApprovalWaitReconciliationLimits`. The policy's decision may only leave an
exact pending/approved wait parked or cancel it; it is not approval, resolver,
provider, egress, or replay authority.

Run `reconcile_waits` before `OrmAiRunService::recover_expired_leases` in each
live worker cycle. The reconciler does not heartbeat or poll a human wait.
Generic expired-lease recovery no longer selects `WaitingApproval`; the
dedicated worker owns its decision, policy, expiry, and deployment-cutoff
transition. `WaitingTool` and other externally ambiguous expired states remain
conservative recovery cases.
Denied, revoked, expired, deployment-cutoff, deleted-session, and current-policy
cancellations atomically close the run/call/step fence and append protected,
redacted, and immutable outcome facts. Valid pending/approved waits remain
unchanged. Exact CAS races are reported and can be reconsidered by the next
bounded cycle. Malformed or unprovable checkpoint/budget/call/step/approval
linkage moves the run to `RecoveryRequired` without changing the linked
approval or call.

Approved work still uses only `claim_next_approved`, fresh preview/policy/rule
validation, one-shot consumption, and the ordinary authenticated GraphQL
resolver path. The reconciler never claims or resumes it. During snapshot
restore, keep all workers closed: restored `WaitingApproval` and `WaitingTool`
states continue to become `RecoveryRequired` through restore reconciliation
and are deliberately not eligible for this live worker. This is a behavioral
and public Rust API change with no GraphQL SDL or data migration.

## Unreleased: bounded sequential supervised coordinator (crate 0.32.0 to 0.33.0; schema 0.30.0 to 0.31.0)

Apply AI schema module `0.31.0` while workers, provider calls, approval waits,
and restore callbacks are closed. Do not run 0.33.0 code against a module still
registered as 0.30.0. The generated migration adds no table, column, index,
constraint, or entity and still owns 39 private records. It advances the module
because the existing provider-turn, approval-wait, supervised-result
checkpoint, and run states now have a top-level sequential orchestration
meaning. No data copy, consumer table, application SQL, or protected-payload
rewrite is required.

Hosts may now construct `AiSupervisedAgentCoordinator` from their existing
fenced run control, provider executor, protected output/checkpoint services,
consequential approval service, supervised resume service, current-rule
resolver, trusted clock, and a new `AiSupervisedAgentTurnPlanner`. Route normal
queue claims to `execute_claimed`; route one-owner
`OrmAiRunService::claim_next_approved` results to `execute_approved_claim`.
Never call both entry points concurrently for one run fence.

Every `AiSupervisedAgentTurnPlan` must contain only exact registered
`SupervisedWrite`/`OneShot` definitions, use provider-retained continuation,
match the resolved-rule scope/fingerprint, and carry a current server-selected
result-egress route. Initial plans have no continuation. Continuation plans
must use `AiProviderCallPlan::new_supervised_continuation_with_tools` with the
opaque result supplied by the coordinator; do not reconstruct call IDs,
provider response IDs, or model-visible result blocks.

The coordinator checkpoints each accepted provider result before staging one
canonical-preview approval and then returns `WaitingApproval` without
heartbeating through the human wait. After approval, the existing resume
service reopens the exact provider checkpoint, consumes the approval once,
executes the ordinary authenticated GraphQL resolver, and protects its result.
The coordinator re-adopts and consumes that result checkpoint immediately
before a freshly planned provider turn. A later turn may request another
single mutation, producing a new independent approval. Parallel/mixed tool
batches, stateless supervised continuation, autonomous writes, model-authored
GraphQL, and mutation replay remain rejected.

`AiSupervisedResumeOutcome::RecoveryRequired` now includes `provider_turns`
and `total_tool_calls`, exposes matching getters, and the enum is
`#[non_exhaustive]`. Downstream matches must use `..`; downstream code must not
construct this outcome as authority. This is a pre-1.0 source-breaking API
change. The new top-level outcome and planner/stager/checkpoint/resume traits
are re-exported from the crate prelude.

Read-only and supervised coordinators now check remaining provider-turn
capacity before consuming an exact continuation checkpoint. The supervised
coordinator also refuses to stage an approval on the final allowed provider
turn, because no permitted turn would remain to disclose the mutation result.
This is a fail-closed behavior change and needs no data migration.

Denied, revoked, never-approved, and expired human decisions still require the
host's bounded waiting-run reconciliation worker; `execute_approved_claim`
accepts only an exact approved claim. Do not poll or heartbeat a pending human
wait through this coordinator. Multi-call and stateless supervised resumption
(including Ollama/local-harness mutation waits) remain closed.

## Unreleased: cross-generation supervised checkpoint adoption (crate 0.31.0 to 0.32.0; schema 0.29.0 to 0.30.0)

Apply AI schema module `0.30.0` while workers, provider calls, restore
callbacks, and approval execution are closed. Do not run 0.32.0 code against a
module still registered as 0.29.0. The generated migration adds no table,
column, index, constraint, or entity and still owns 39 private records. It
advances the module because the existing protected supervised-checkpoint kind
gains a stricter approval-binding payload and becomes eligible for
cross-generation adoption. No data migration, consumer table, application
SQL, or payload rewrite is required.

After an exact `supervised_tool_batch_persisted` checkpoint loses its worker
lease, expired-lease recovery may now requeue it under a new attempt and lease
generation. The recovery transaction requires one completed write-risk tool,
its exact consumed one-use approval, complete step/result/egress state, a
committed reconciled provider budget, and the checkpoint hash. It never
executes or retries the consequential resolver.

`OrmAiCoordinatorCheckpointService::adopt_supervised_tool_batch` then reopens
the old generation's protected checkpoint and every protected argument,
result, approval-resource, and canonical-preview envelope. It verifies the
exact provider response/budget/tool/approval/egress rows, approval binding,
preview hash, policy/auth-state evidence, current principal/scope/protection
policy, and current hierarchical rules before returning the opaque
`AiAdoptedSupervisedToolBatch`. The provider-retained continuation remains
private. `consume_supervised_before_provider` accepts that proof and clears the
exact latest-checkpoint link through the current row-version fence; it must run
before the next provider transport and succeeds only once.

Trusted backup/restore fact producers must populate the new
`AiRestoredRun::coordinator_checkpoint` field using
`AiRestoredCoordinatorCheckpoint`. A confirmed external effect is eligible for
`RequeueWithNewAttempt` only when the snapshot state is `Running`, the linked
checkpoint was fully validated as `SupervisedToolBatch`, and a provider
continuation exists. `WaitingApproval`, `WaitingTool`, uncertain effects,
uncheckpointed confirmed mutations, invalid coordinator counts, and malformed
adoption evidence remain `RecoveryRequired` or fatal. This new required field
is a public Rust construction API change; update snapshot adapters before
upgrading. Legacy serialized facts without the field deserialize as `None` and
therefore fail closed rather than acquiring adoption eligibility.

The supported supervised checkpoint is still exactly one mutation with a
provider-retained response ID. Multi-call, partial-batch, and stateless
supervised adoption (including Ollama/local-harness approval waits) remain
closed. The top-level supervised provider coordinator is a later gate. Existing
read-only checkpoint adoption remains strictly read-only.

## Unreleased: protected supervised continuation handoff (crate 0.30.0 to 0.31.0; schema 0.28.0 to 0.29.0)

Apply AI schema module `0.29.0` while workers, provider calls, human approval
waits, and restore callbacks are closed. Do not run 0.31.0 code against a
module still registered as 0.28.0. The generated migration adds no table,
column, index, constraint, or entity and still owns 39 private records. It
advances the module because existing private checkpoint records gain a new
authorization-sensitive kind and stricter interpretation. No consumer table,
application SQL, or data copy is introduced.

`OrmAiSupervisedResumeService::execute_claimed` accepts the exact
`AiApprovedRunClaim`. It reopens the linked `provider_turn_persisted`
checkpoint, committed provider budget, single staged tool, and
`resume_claimed` approval under current principal, scope/session, protection,
and hierarchical-rule authority. It then uses the normal consequential tool
service to rebuild the canonical preview, consume approval once, and execute
the ordinary authenticated GraphQL mutation. It never calls the provider.

An unambiguous model-visible result is protected as
`supervised_tool_batch_persisted`, with the exact consumed approval, result
egress manifest, provider-retained response continuation, rule fingerprint,
and cumulative provider/tool usage. `AiSupervisedResumeOutcome` returns either
that opaque checkpoint or a durable recovery-required tool ID. If resolver or
post-mutation persistence is ambiguous, no approval or mutation is replayed.

This first resume contract accepts exactly one supervised mutation and a
provider-retained response ID. Multi-call batches and stateless continuation
(including Ollama and local-harness turns) remain closed at this handoff until
their complete ordering/history evidence is implemented. Existing provider
and local-harness support is unchanged outside approved-wait resumption.

Trusted supervised planners should call the new public
`AiProviderCallPlan::project_supervised_rule_usage` with the exact freshly
resolved hierarchy before provider execution. Plans now retain private
plan-time fingerprint/maturity/approval bindings: safe reads must remain
approval-free, and supervised mutations must remain one-shot. The method also
checks provider capabilities, classification, retention/BYOK, and estimated
usage, but does not replace atomic budget reservation, egress, tool policy, or
resolver authorization.

Read-only `tool_batch_persisted` append and adoption now reject every tool row
whose risk is not `read_only` or whose approval ID is present, including all
stateless history. The new supervised kind requires one allowed write-risk row
and its exact consumed, one-use approval. Finish or reconcile active 0.30.0
coordinator checkpoints before upgrading; legacy ambiguous/misclassified
records are not adopted. No data migration is required.

Live expired-lease and snapshot restore do not yet adopt a supervised
continuation across a new attempt/generation. A process loss before or after
the supervised checkpoint therefore remains `RecoveryRequired`; do not relink
or replay it manually. Cross-generation adoption and the top-level supervised
provider loop are later gates.

## Unreleased: fenced approved-wait handoff (crate 0.29.0 to 0.30.0; schema 0.27.0 to 0.28.0)

Apply AI schema module `0.28.0` while workers, approval decisions, backups,
and restore callbacks are closed. Do not run 0.30.0 code against a module
still registered as 0.27.0. The generated migration adds no table, column,
index, constraint, or entity and still owns 39 private records. It advances
the module because existing approval/run records gain strict durable handoff
semantics. No consumer table, application SQL, or data copy is introduced.

Workers that resume human-approved actions should call
`OrmAiRunService::claim_next_approved`. The returned `AiApprovedRunClaim`
contains private, non-forgeable approval/tool IDs and the sole current lease.
The transaction preserves the existing attempt and lease generation so the
staged approval, provider usage, and tool call retain their exact bindings,
but rotates owner, expiry, heartbeat, and row version. It also changes the
approval from `approved` to `resume_claimed`, moves the run from
`WaitingApproval` to `WaitingTool`, and appends a redacted audit fact. Exactly
one concurrent worker succeeds; the old waiting lease becomes stale.
Expired `approved` rows encountered in a bounded claim scan are changed to
`expired` with a redacted audit fact before the scan continues, preventing an
old block of approvals from permanently starving newer eligible work.

`AiApprovalState` adds the pre-1.0 `ResumeClaimed` variant. Approval views may
return `resume_claimed`. Consumption accepts either the original direct
`approved` path or the claimed path, always rehydrates and rebuilds the exact
binding, then atomically clears the internal run marker while moving to
`Running`. Revocation accepts both unconsumed states. A claim remains neither
approval consumption nor resolver/rule/egress authority.

This is the durable queue-handoff foundation, not yet the complete top-level
supervised coordinator. Consumers must not reconstruct provider continuations
or replay a mutation after a resumed worker crash. Full protected provider-turn
adoption will build on this proof. Existing 0.29.0 approvals require no data
migration; finish or reconcile active waits before upgrading so their state is
not interpreted across versions.

Restore snapshot producers must include pending, approved, and
`resume_claimed` unconsumed rows in `pending_approval_count`. The pure restore
planner now classifies both `WaitingApproval` and `WaitingTool` as
`RecoveryRequired` regardless of the coarse external-effect flag; a restored
snapshot cannot use the live same-attempt handoff or infer replay authority.

## Unreleased: rule-bound coordinator checkpoints (crate 0.28.0 to 0.29.0; schema 0.26.0 to 0.27.0)

Apply AI schema module `0.27.0` while workers, provider calls, backups, and
restore callbacks are closed. Do not run 0.29.0 code against a module still
registered as 0.26.0. The generated migration adds no table, column, index,
constraint, or entity and still owns 39 private records. It advances the
module because existing protected run-checkpoint fields now require strict v2
rule fingerprint and cumulative usage semantics. No consumer table or raw SQL
is introduced.

Every `AiReadOnlyAgentTurnPlan::new` call now supplies an exact
`AiResolvedRuleSet` and a trusted planner-derived `uses_byok` flag. Construct
`OrmAiCurrentRuleResolver` from the durable current-principal resolver, the
same `Arc<dyn AiRulePolicyService>` used for GraphQL rule management, a trusted
clock, and bounded principal freshness. Install it as the new
`AiAgentRuleResolver` argument on both `AiReadOnlyAgentCoordinator` and
`OrmAiCoordinatorCheckpointService`; normally one shared instance is used at
both boundaries.

Checkpoint-writer implementations receive the exact rules and
`AiRuleRunUsage`. Protected format v2 binds the target/fingerprint and
cumulative provider calls, provider/application-tool steps, trusted start
time, output tokens, cost, tool units, and image units. The coordinator checks
estimated capacity before provider egress and replaces it with authoritative
committed usage after return. It re-resolves the current hierarchy before
transport, after transport, before each resolver tool, around checkpoint
protection, and during adoption. A pre-egress mismatch fails safely; a
post-egress mismatch or actual-usage overrun becomes `RecoveryRequired` rather
than replaying or exposing the result.

The new checks only narrow. They do not replace atomic budget reservations,
authoritative pricing, egress manifests, provider-profile authorization,
current tool policy, ordinary GraphQL resolver authorization, or approval.
`uses_byok` is a server-owned planning assertion checked against the rule set,
not proof that a credential exists or is usable. A turn exposing any custom
application tool also requires both the `CustomTools` and
`ParallelToolCalls` rule capabilities: even one advertised tool definition can
be selected more than once in a provider turn.

Legacy protected coordinator checkpoint v1 does not contain enough evidence
for safe adoption and is deliberately rejected by 0.29.0. Before upgrade,
finish or reconcile active 0.28.0 runs. If an old checkpoint remains after a
crash/restore, keep the runtime closed and classify the run for privileged
manual recovery; do not rewrite protected checkpoint JSON or counters with
application SQL.

Restore snapshot producers must populate the new
`AiRestoreSnapshotFacts::invalid_coordinator_checkpoint_count`. Count legacy
format, malformed protected state, rule fingerprint/current-lineage mismatch,
invalid cumulative usage, or fence/scope mismatch. Any nonzero value emits
fatal `AI_RESTORE_COORDINATOR_CHECKPOINT_INVALID` evidence. This field and the
additional constructor/trait arguments are pre-1.0 source-breaking changes.
No consumer-data migration is required.

## Unreleased: hierarchical rule narrowing (crate 0.27.0 to 0.28.0; schema 0.25.0 to 0.26.0)

Apply AI schema module `0.26.0` while workers, rule/configuration mutations,
backups, and restore callbacks are closed. Do not run 0.28.0 code against a
module still registered as 0.25.0. The generated migration adds no table,
column, index, constraint, or entity and still owns 39 private records. It
advances the module because the existing private scope-policy record now has a
strict deterministic ID, deny-unknown-fields v1 hierarchical-rule payload,
scope-bound checksum, and restore meaning. No application raw SQL or
consumer-owned data access is introduced.

New public Rust APIs include `AiRuleConstraints`, budget/provider/approval
constraint types, `AiRuleDeploymentLimits`, `AiResolvedRuleSet`, access and
hierarchy traits, `AiRulePolicyService`, the redacted GraphQL input/view and
roots, and `OrmAiRulePolicyService`. Compose the rule roots separately and
install one `Arc<dyn AiRulePolicyService>`. Writes require a current principal,
exact `Manage` authorization, recent MFA, immutable deployment-limit
validation, and CAS. Reads and run resolution have independent authorization
actions.

Implement `AiRuleHierarchyResolver` from authoritative application state and
the current principal. It must return the complete broadest-to-target lineage.
Every participating layer must have an explicit policy; a missing, duplicate,
over-depth, wrong-target, cross-tenant, unauthorized, corrupt, or deployment-
widening layer fails closed. GraphQL scope kinds remain opaque strings and do
not add any product entity or tenant hierarchy to this crate.

Resolve the hierarchy before trusted run planning and carry its canonical
fingerprint and exact row versions into host orchestration. Apply the effective
tool approval floor and budget ceilings at their real execution boundaries.
`AiResolvedRuleSet` is only negative constraint evidence: a positive helper
result is not tool enablement, resolver authorization, disclosure approval,
provider routing, egress authorization, spend reservation, BYOK permission, or
one-shot approval consumption.

The GraphQL SDL adds `aiRulePolicy`/`AiRulePolicy` and
`setAiRulePolicy`/`SetAiRulePolicy`, plus their inputs and enums, following the
selected camelCase/PascalCase feature without aliases. Secret classification
and autonomous-write maturity are absent. An absent allowlist/budget value
inherits the effective broader constraint; an empty allowlist or zero budget
explicitly denies that dimension.

Restore snapshot producers must populate the new
`AiRestoreSnapshotFacts::invalid_rule_policy_count`. Any nonzero value emits
fatal `AI_RESTORE_RULE_POLICY_INVALID` evidence and keeps the runtime closed.
This added public struct field is a pre-1.0 source-breaking change for
struct-literal producers.

The public service did not exist in 0.27.0, so a normal deployment has no
service-created policy rows and needs no row rewrite or consumer-data
migration. If a private integration pre-seeded `AiScopePolicyRecord`, treat
those rows as unsupported legacy data: keep the runtime closed and replace
them through the authenticated `setAiRulePolicy` mutation as part of a
controlled migration. Do not expose generic CRUD roots or repair private JSON
with application SQL.

## Unreleased: durable validated UI-intent suggestions (crate 0.26.0 to 0.27.0; schema 0.24.0 to 0.25.0)

Apply AI schema module `0.25.0` while AI workers, subscriptions, backups, and
restore callbacks are closed. Do not run 0.27.0 code against a module still
registered as 0.24.0. The generated migration adds no table, column, index,
constraint, or entity and still owns 39 private records. It advances the
module because existing session/inbox event rows now have a strict protected
`ui_intent_suggested` semantic bound to an exact provider result, descriptor,
committed budget reservation, owner/scope, audit fact, and run fence. No raw
SQL or consumer-owned data access is introduced.

New public Rust APIs are `AiPersistedUiIntent`,
`AiUiIntentDeliveryService`, `AiUiIntentDeliveryLimits`, and
`OrmAiUiIntentDeliveryService`. Construct the ORM service with the same fenced
run service, current-principal resolver, session/scope access policy,
content-protection policy/protector, trusted clock, and immutable UI-intent
catalog used by the worker. Delivery consumes an exact
`AiUiIntentTypeBinding`; catalog registration alone is not enablement or
authorization.

For a provider turn that returns a UI-intent envelope, persist the ordinary
protected assistant output first, pass its renewed lease to UI-intent delivery,
then pass the delivery result's renewed lease to the next fenced write or run
completion. The provider-visible text must be exactly one camelCase object:
`{"formatVersion":1,"intentType":"…","payload":{…}}`. The normalized
event stream must contain one ordered start, usage, and completion; hidden
reasoning, tool calls, built-ins, citations, unknown events, extra envelope
fields, stale fingerprints, schema-invalid payloads, mismatched response/usage
evidence, or absent committed budget proof fail closed. Exact retries return
the existing event without advancing either stream or fence twice.

Restore snapshot producers must populate the new
`AiRestoreSnapshotFacts::invalid_ui_intent_event_count`. Validate protected
session/inbox event pairs, deterministic source and descriptor evidence,
owner/scope linkage, the matching committed budget fact, and redacted audit.
Any nonzero value emits fatal `AI_RESTORE_UI_INTENT_EVENT_INVALID` evidence and
keeps the runtime closed. This additional public struct field is a pre-1.0
source-breaking change for struct-literal producers.

Existing 0.26.0 deployments have no crate-created UI-intent events because the
delivery service did not exist. They need no row rewrite or consumer-data
migration. If a private integration previously reused the
`ui_intent_suggested` event name, treat those rows as unsupported legacy data
and keep the runtime closed until its controlled restore/migration process has
removed or replaced them; do not repair protected event payloads with
application raw SQL. GraphQL SDL is unchanged.

## Unreleased: protected skills and typed UI intents (crate 0.25.0 to 0.26.0; schema 0.23.0 to 0.24.0)

Apply AI schema module `0.24.0` while AI workers, backups, and restore callbacks
are closed. Do not run 0.26.0 code against a module still registered as
0.23.0. The generated migration adds no table, column, index, constraint, or
entity and still owns 39 private records. It advances the module because the
existing skill/version fields now have strict v1 protected-instruction,
policy, checksum, provenance, and restore semantics. Skill scope fields also
participate in generated exact-scope filters, and skill-version IDs are
assigned by the catalog before protection so their row identity can be bound
into the protected envelope. Neither change introduces application-written
SQL.

The new separately composable GraphQL SDL exports `AiSkillQueryRoot` and
`AiSkillMutationRoot` with bounded redacted list, safe metadata upsert,
immutable version publication, and enable/disable operations. Names follow the
selected camelCase or PascalCase feature with no aliases. Install exactly one
`Arc<dyn AiSkillCatalogService>` in schema data. The concrete ORM service also
requires an `AiSkillAccessPolicy`, current `AuthPrincipal`, ready exact-scope
content-protection resolver/protector, recent-MFA policy, and trusted clock.

The service was not publicly available before 0.26.0 and private generated
skill CRUD roots have never been exported, so a normal 0.25.0 deployment has no
catalog-created skill rows and needs no row rewrite. If an early deployment
privately pre-seeded these tables, treat those rows as unsupported legacy data:
keep the runtime closed, inventory them through the deployment's controlled
backup/migration process, and publish a replacement current version through
the authenticated skill GraphQL mutation using the known skill ID and CAS
version. Do not repair policy JSON with application raw SQL. Unknown fields,
legacy empty objects, malformed protected content, or a legacy current version
fail closed until replaced. Consumer-owned data is unaffected.

New public Rust APIs include the skill inputs/views/service/access policy and
ORM service, plus `AiUiIntentTypeId`, `AiUiIntentTypeDescriptor`, exact
bindings, draft/validated values, and `AiUiIntentCatalog`. UI-intent schemas
must explicitly declare JSON Schema 2020-12. A skill stores the descriptor
fingerprint, not only its logical name. Consumers must re-register the exact
descriptor on startup and validate model drafts with `validate_bound` before
delivery. A validated intent remains a suggestion: the consumer must recheck
current resource authorization and map the logical type to frontend behavior.
No route or navigation is performed by this crate.

Restore snapshot producers must populate the new
`AiRestoreSnapshotFacts::invalid_skill_catalog_count`. Count any malformed
skill/current-version relationship, protected envelope, strict policy object,
provenance, or checksum. Any nonzero value produces fatal
`AI_RESTORE_SKILL_CATALOG_INVALID` evidence and must keep the runtime closed.

This is a pre-1.0 additive Rust API and GraphQL SDL change plus a persistent
semantic, authorization, content-protection, audit, backup, and restore
contract change. No database DDL or consumer-data migration is required for
deployments that did not privately pre-seed skill rows.

## Unreleased: owned PostgreSQL parity harness (crate 0.25.0; schema 0.23.0)

CI now runs the PostgreSQL parity test through a container created by the test
itself on the local Docker socket. The harness generates its own user,
password, database, container identity, ownership label, and Docker-assigned
IPv4 loopback port. It never reads or accepts a database URL and verifies its
ownership label before removing the container. Local runs skip only when the
local Docker socket is unavailable; CI fails closed instead. The 0.26.0
harness additionally exercises protected skill publication/resolution through
generated ORM operations.

This changes test and release-gate behavior only. It adds no public Rust API,
GraphQL SDL, entity, index, constraint, persistent semantic, authorization,
backup, or restore change. `AI_SCHEMA_MODULE_VERSION` remains `0.23.0`; no
database or consumer-data migration is required.

## Unreleased: profiled OpenAI-compatible adapter (crate 0.24.0 to 0.25.0; schema 0.22.0 to 0.23.0)

Apply AI schema module `0.23.0` while configuration/provider workers, backups,
and restore callbacks are closed. Do not run 0.25.0 code against a module still
registered as 0.22.0. The generated migration adds no table, column, index,
constraint, or entity and still owns 39 private records. The module advances
because `AiProviderProfileRecord.data_policy` now stores a strict version-1
OpenAI-compatible capability and retention contract.

The GraphQL `UpsertAiProviderProfileInput` SDL adds nullable
`openaiCompatible`/`OpenaiCompatible` input according to the selected naming
feature, and `AiProviderProfileView` adds the corresponding redacted view.
Creating or updating an `OpenAiCompatible` profile requires this nested value;
all other provider kinds reject it. The retention label is bounded and the
parallel-tool flag requires custom tools. Updating a profile remains
recent-MFA-, host-policy-, endpoint-policy-, CAS-, and audit-gated.

Existing compatible profiles whose `data_policy` is the legacy empty object
remain readable with no compatible contract, but they cannot construct the new
adapter. Re-save each intended profile through the authenticated GraphQL
mutation with an explicitly reviewed endpoint, retention label, and minimal
capability set before enabling routing. Unexpected or malformed nonempty
policy data fails closed. Existing native-provider profiles need no rewrite.
No consumer-owned or chat data is migrated.

Enable `provider-openai-compatible` to export
`OpenAiCompatibleProviderConfig`, `OpenAiCompatibleCapabilities`, and
`OpenAiCompatibleProvider`. The adapter expects a Responses-compatible SSE
endpoint—not the older Chat Completions surface—and never discovers
capabilities. Build from the redacted profile plus its separately loaded
`SecretRef`, then pass the same deployment endpoint policy and secret store to
the provider constructor. Every call needs exact egress and atomic budget
proofs matching the profile ID, normalized destination, provider/model, and
retention declaration.

This is a pre-1.0 additive Rust API/Cargo-feature change and an additive
GraphQL SDL plus persistent semantic change. It changes provider routing,
configuration, egress, retention, and restore validation contracts. No
database-row or consumer-data rewrite is required beyond the administrator
re-save needed to activate a legacy compatible profile.

## Unreleased: native xAI adapter (crate 0.23.0 to 0.24.0)

Enable `provider-xai` to activate the native xAI Responses/SSE adapter and its
optional HTTP dependencies. The feature now exports `XAiProviderConfig` and
`XAiProvider`. Construct configuration from a secret-store `SecretRef`, then
supply an `Arc<dyn AiSecretStore>` to `XAiProvider::new`. The production URL is
fixed to xAI's official Responses endpoint; GraphQL, provider profiles, and
model input cannot select a URL, header, or plaintext credential.

`require_zero_data_retention` defaults to true and requires the exact xAI
response attestation before any streamed output is accepted. Hosts without
xAI enterprise ZDR must explicitly set it false and separately ensure the
egress policy describes and permits xAI's documented ordinary retention.
`store_responses` remains false by default. It cannot be combined with required
ZDR verification and still needs an exact provider-response retention proof on
every call when enabled. Existing OpenAI provider configuration is unchanged.

The initial adapter supports bounded text/JSON, JSON-schema structured output,
and strict custom/parallel application tools. Every request requires an output
token ceiling. Attachments, xAI server tools, stateless/encrypted-reasoning
continuation, and arbitrary endpoints fail closed. The shared Responses
normalizer now rejects a non-SSE response and any built-in event whose exact
kind was not in the server-authored request. It also requires exact model,
response ID, completed status, usage, bounded event/text/tool-call state, and
an unambiguous terminal event. This tightens malformed, truncated, swapped, or
unsolicited OpenAI responses as well.

This is a pre-1.0 additive Rust API, feature, dependency, provider transport,
retention, egress, and behavioral contract change. It adds no GraphQL SDL,
persistent entity, index, constraint, backup/restore behavior, or data semantic
change. `AI_SCHEMA_MODULE_VERSION` remains `0.22.0`; no database or consumer
data migration is required.

## Unreleased: native Anthropic adapter (crate 0.22.0 to 0.23.0)

Enable `provider-anthropic` to activate the native Anthropic Messages/SSE
adapter and its optional `reqwest` dependency. The feature now exports
`AnthropicProviderConfig` and `AnthropicProvider`; code that treated the
previous empty feature as a marker should update its feature expectations.
Construct configuration with a secret-store `SecretRef`, optionally narrow
the bounded timeout, then supply an `Arc<dyn AiSecretStore>` to
`AnthropicProvider::new`. The endpoint and `anthropic-version` header are
adapter-owned and cannot be selected through GraphQL or model input.

Requests require an explicit `maximum_output_tokens`, exact Anthropic egress
proof, and atomic provider-call budget proof. Supported inputs are bounded
text/JSON, strict application tools with protected stateless continuation,
and JSON-schema structured output. Attachments, provider built-ins,
provider-retained continuation, extended thinking, and prompt-cache creation
are rejected. Cache-read usage is reported as a subset of checked total input;
nonzero cache creation fails closed because the generic authoritative pricing
catalog does not yet represent Anthropic's separate cache-write price class.

This is a pre-1.0 additive Rust API, feature, dependency, provider transport,
egress, and accounting behavior change. It adds no GraphQL field or SDL
change, persistent entity, index, constraint, backup/restore behavior, or data
semantic change. `AI_SCHEMA_MODULE_VERSION` therefore remains `0.22.0`; no
database or consumer-data migration is required.

## Unreleased: stateless checkpoint adoption (crate/schema 0.21.0 to 0.22.0)

Apply AI schema module `0.22.0` while provider/coordinator workers, backups,
and restore callbacks are closed. Do not run 0.22.0 code against a module
registered as 0.21.0. The generated migration has no table, column, index, or
consumer-data rewrite and the module still owns 39 private entities. The
module version advances because the protected checkpoint and restore semantic
contract now permits a fully proven stateless tool history to cross a lease
generation.

Expired-run recovery may now requeue an exact completed stateless
`tool_batch_persisted` checkpoint instead of classifying lease loss as
`RecoveryRequired`. The replacement worker must use
`AiAgentCheckpointAdopter`; it cannot read or reconstruct checkpoint JSON
itself. Adoption rehydrates current authority, opens the protected payload,
and validates every historical and current tool against its original
attempt/generation, committed budget reservation, finished run step,
canonical arguments, protected result, disclosure classification, immutable
allow audit, and unique tool-result manifest. It then rechecks authority and
the protection policy. No application resolver or previous provider turn is
rerun. The linked checkpoint is still atomically consumed through the new
fence before the next provider transport.

Existing 0.21.0 stateless version-2 checkpoints need no rewrite or backfill.
They become eligible only when all durable evidence satisfies the stricter
adopter; missing provider-name metadata, stale policy, malformed history,
tampering, duplicate identities, incomplete work, or denied egress fails
closed. Existing provider-retained checkpoint behavior is unchanged. No
consumer-owned application/domain data is read or changed by migration.

There is no new public Rust item, feature/default change, or GraphQL SDL
change. This is a pre-1.0 persistence-semantic, restore, and behavioral
contract change. Hosts that intentionally treated every stateless lease loss
as permanently non-resumable should update operator runbooks: exact completed
batches can now be safely requeued, while provider-turn, partial-batch,
consequential, and otherwise ambiguous checkpoints remain
`RecoveryRequired`.

## Unreleased: stateless local tool continuation (crate/schema 0.20.0 to 0.21.0)

Apply AI schema module `0.21.0` while provider workers, coordinator workers,
backups, and restore callbacks are closed. Do not run 0.21.0 code against a
module registered as 0.20.0. The module still owns 39 private entities and the
generated migration has no table, column, index, or consumer-data rewrite.
The module version advances because the protected coordinator-checkpoint
semantic contract now accepts version-2 stateless conversation payloads.
Existing version-1 provider-retained checkpoints remain readable.

Public Rust API changes are pre-1.0 breaking for exhaustive matches and struct
literals:

- `ModelRequest` adds required `continuation_mode`; use
  `ProviderRetained` for the existing OpenAI response-ID path and
  `StatelessReplay` only for an adapter that advertises it.
- `ModelContinuation` adds `StatelessConversation`, and the new
  `ModelConversationMessage`/`ModelConversationToolCall` types retain exact
  bounded visible history. Update exhaustive matches.
- `ProviderCapabilities` adds `provider_retained_continuation` and
  `stateless_continuation`. Providers and registries must state these
  independently; neither is inferred from `custom_tools`.
- Provider plans now reject duplicate manifest hashes and permit at most 288
  transfers so a bounded stateless replay can carry one distinct proof for
  each of up to 256 tool results. Every `ToolResult` manifest must contain one
  `application_tool_result` source and may cover exactly one replayed result.

The native Ollama adapter now accepts only server-authored custom-tool plans in
`StatelessReplay` mode. It maps the full protected text/JSON, assistant-call,
and tool-result history into `/api/chat`, rejects hidden thinking and
provider-retained continuation, and normalizes only offered function names
back to local tool IDs. Existing text/image/structured requests in
`ProviderRetained` mode continue unchanged.

The installed-harness framing contract changes from
`graphql-orm-ai/local-harness-jsonl/v1` to `/v2`. Update reviewed harnesses to
accept `continuation_mode`, `continuation`, and `tools` in the single request
frame. A tool-capable registration must set `custom_tools = true` and
`stateless_continuation = true` together; `parallel_tool_calls` is optional.
The driver accepts only exact offered tool IDs in bounded
start/delta/complete order. Text-only harnesses may keep both capabilities
false but must still implement v2 framing.

Stateless tool batches are protected and checkpointed through generated
`graphql-orm` repositories and transactions; no raw SQL is introduced. The
same fenced generation consumes the checkpoint before its next provider call.
If that lease expires, restore validates the durable budget/tool/step/hash
evidence but moves the run to `RecoveryRequired`; it does not replay a local
model or application resolver. Cross-generation adoption remains limited to
provider-retained response-ID checkpoints. No existing data backfill is
needed, and no consumer-owned application/domain data is changed.

This is a pre-1.0 Rust API, provider capability, local-harness protocol,
persistence-semantic, restore, and behavioral contract change. It adds no
GraphQL field or root and therefore does not change the public GraphQL SDL.

## Unreleased: bounded session content retention (crate/schema 0.19.0 to 0.20.0)

Apply AI schema module `0.20.0` while session/provider workers, subscriptions,
backups, and restore callbacks are closed. Do not run 0.20.0 code against
module 0.19.0. The module still owns 39 private entities and changes only
AI-owned storage:

- make `graphql_orm_ai_messages.protected_preview` nullable;
- add nullable `content_purged_at` and required CAS `row_version` to messages;
  and
- add a non-unique lookup index on
  `graphql_orm_ai_attachments.message_id`.

For every existing message, preserve its protected preview, set
`content_purged_at` to null, and initialize `row_version` to zero using the
dependency-generated migration/default. Do not synthesize a tombstone or
delete a block during migration. Validate that each unpurged complete message
still has a protected preview and exactly `block_count` ordered block rows.
There is no consumer-owned application/domain data migration.

After migration, schedule `OrmAiSessionRetentionService` as a trusted host
worker. Begin each scan cycle with no cursor, pass each returned opaque
`next_session_cursor` into the next call, and begin a later cycle only after it
returns absent. Deployment limits bound every scan, event query, message query,
and block deletion. The worker uses generated ORM repositories and
state-machine transactions only; do not replace it with application SQL or
expose it as a user GraphQL operation.

The current exact scope retention policy is reloaded and validated inside each
session transaction. Missing/legacy policy, corrupt rows, CAS conflicts,
nonterminal runs, linked attachments, and block-count mismatch retain content
and fail closed or are reported. A successful pass may:

- delete expired provisional `provider_live_delta` session-event rows;
- clear the protected preview and delete blocks for an expired, finalized,
  terminal-run message with no attachment;
- retain the message shell with `content_purged_at`, `block_count = 0`, and a
  fixed server-authored tombstone in authenticated reads; and
- append one redacted audit fact in the same transaction.

This is not complete erasure. It never deletes a session, message metadata,
attachments or blob objects, runs, tool/proposal/approval payloads, raw
provider payloads, provider-persistent files, usage, egress, audit, fence, or
restore evidence. Continue to treat those retention fields and deleting-
session workflows as separate obligations.

`AiMessageView` gains required GraphQL/Rust field `content_purged` (or
`ContentPurged` under the PascalCase feature). A purged authorized message has
the fixed preview `Content removed by retention policy`, reports zero blocks,
and returns an empty authorized block window. Clients must not infer that the
message metadata or linked external artifacts were erased.

Selective live-delta deletion can leave durable sequence gaps without reusing
or rewinding sequence values. `AiSessionService::session_event_page` now
returns an empty page with `reset_required = true` when the requested replay
window crosses such a gap. Subscription and virtualized clients must discard
provisional state and reload bounded authoritative message/session windows.

Restore fact collectors must populate
`AiRestoreSnapshotFacts::invalid_session_retention_count`. Report nonzero for
inconsistent purged/unpurged message shapes, retained blocks behind a
tombstone, or an event gap that cannot be classified as expected retention.
Any nonzero value adds fatal `AI_RESTORE_SESSION_RETENTION_INVALID` and keeps
runtime readiness closed. Expected, validated retention gaps remain represented
through reset semantics; duplicate sequence values remain independently fatal.

This is a pre-1.0 public Rust API, GraphQL SDL, persistence, migration,
backup/restore, and behavioral contract change.

## Unreleased: immutable pricing catalog (crate/schema 0.18.0 to 0.19.0)

Apply AI schema module `0.19.0` while configuration writes, provider workers,
budget reservations, backups, and restore callbacks are closed. Do not run
0.19.0 code against module 0.18.0. The module adds its 39th private entity,
append-only `graphql_orm_ai_pricing_policies`, with a required globally unique
`version_reference`, exact deterministic scope key and scope fields, exact
provider/model, integer-only fixed/input/cached-input/output rates, creator
principal identity, and creation time. No consumer-owned application/domain
data migration is needed.

Pricing versions are immutable and immediately eligible for explicit
selection. There is no update, delete, activation, or implicit “latest” API.
Create a new version to change a rate, then bind its exact returned reference
into new budget reservations. Existing reservations and uncertain calls retain
their original reference and must never be repriced under a newer version.

Hosts composing `AiConfigurationQueryRoot`/`AiConfigurationMutationRoot` gain
`aiPricingPolicies` and `createAiPricingPolicy` (or coherent PascalCase names).
Install a separate `Arc<dyn AiPricingCatalogService>` in GraphQL context;
existing `AiConfigurationService` implementations do not gain methods. Add
the new exhaustive `AiConfigurationAction::ReadPricingCatalog` and
`ManagePricingCatalog` cases to every host policy. Reads are exact-route and
bounded to 100 versions. Creation requires a user principal with recent MFA,
the exact host write decision, deployment `AiPricingCatalogManagementLimits`,
per-route capacity, and an atomic redacted audit append.

`OrmAiPricingService` also implements `AiPricingQuoteService` and
`AiProviderUsageAccounting`. Quotes bind exact scope, provider, model, and
version and conservatively price all estimated input at the non-cached rate.
Settlement prices authoritative total/cached input and output under the same
version. `AiProviderUsageObservation::scope` exposes the exact application
scope copied from the bound budget plan so custom accountants can enforce the
same cross-scope rejection. Rates and totals use checked integer microunit arithmetic with
per-dimension ceiling division; cached rate cannot exceed ordinary input rate.
Version/provider/model swaps, corrupt rows, negative rates, and overflow fail
closed. The initial concrete accountant rejects provider built-ins because a
requested tool is not authoritative provider-billed usage; deployments using
built-ins must retain a custom complete accounting implementation until exact
billable-unit catalogs land.

Restore fact collectors must populate the new
`AiRestoreSnapshotFacts::invalid_pricing_policy_count`. Validate unique
references, deterministic scope-key equality, exact supported provider/model,
non-negative rates, cached rate no greater than input, creator identity, and
the corresponding creation audit before reporting zero. Any nonzero value adds
fatal `AI_RESTORE_PRICING_POLICY_INVALID` and keeps runtime readiness closed.

This is a pre-1.0 public Rust API, GraphQL SDL, authorization, configuration,
persistence, migration, backup/restore, and behavioral contract change.

## Unreleased: authenticated budget-policy management (crate/schema 0.17.0 to 0.18.0)

Apply AI schema module `0.18.0` while provider workers, configuration writes,
budget reservations, backups, and restore callbacks are closed. Do not run
0.18.0 code against module 0.17.0. The managed schema adds required indexed
`scope_key` to `graphql_orm_ai_budget_policies`; the module still owns 38
private entities.

Backfill every existing budget policy with `ai_scope_key` computed from its
stored `scope_kind`, `scope_id`, and optional `tenant_id`. This is a
deterministic non-secret lookup identity, not authorization. Reject or repair
rows with invalid scopes, unpaired principal kind/subject, unknown intervals,
negative/no ceilings, duplicate/corrupt IDs, or a key that does not exactly
match those stored scope fields. Do not infer a tenant or principal. No
consumer-owned application/domain data migration is needed.
The helper is now exported for every backend, including schema-only MSSQL
builds; its availability does not imply MSSQL write-service parity.

`AiConfigurationAction` gains `ReadBudgetPolicies` and
`ManageBudgetPolicies`. `AiConfigurationService` gains `budget_policies` and
`upsert_budget_policy`; every custom implementation must add both methods.
Composed configuration GraphQL schemas gain `aiBudgetPolicies` and
`upsertAiBudgetPolicy` (or coherent PascalCase names), the
`AiBudgetIntervalInput` enum, input, and redacted view.

The ORM configuration service leaves mutations closed until the host calls
`with_budget_policy_management(AiBudgetPolicyManagementLimits)`. These
deployment bounds cap every GraphQL-configurable token/tool/image/cost/run
ceiling and allow at most 100 policies per exact scope. They do not grant
configuration authority and do not replace the independent per-call
`AiBudgetServiceLimits`. Choose the per-scope management bound together with
the budget service's maximum-applicable-policy bound so exact plus
tenant-wildcard policy sets remain executable.

Reads require the host's exact-scope `ReadBudgetPolicies` decision and return
at most 100 records. Mutations require a user principal with recent MFA, the
host's `ManageBudgetPolicies` decision, validated deployment ceilings, a
create/update identity pairing, and exact CAS. Create accepts an optional exact
principal kind/subject pair. On update the scope, tenant, principal pair, and
interval are immutable; create a replacement and disable the old policy to
change those bindings. There is no delete operation. Each successful mutation
appends a redacted audit event in the same state-machine transaction.

The reservation service now selects policies by the exact deterministic scope
key plus the matching tenant-wildcard key, then verifies the stored key and
scope fields before applying principal filters. Missing, excessive, corrupt,
or ceiling-free effective policies remain fail-closed. Existing counters keep
their committed/reserved values across ceiling changes; new reservations use
the current policy row version and a disabled policy no longer participates in
new reservations.

Restore fact collectors must populate the new
`AiRestoreSnapshotFacts::invalid_budget_policy_count`. Any nonzero value adds
fatal `AI_RESTORE_BUDGET_POLICY_INVALID` and keeps readiness closed. Validate
scope-key integrity, principal pairing, interval, non-negative bounded
ceilings, and policy/counter version relationships before reporting zero.

This is a pre-1.0 public Rust API, GraphQL SDL, authorization, configuration,
persistence, migration, backup/restore, and behavioral contract change.

The crate root no longer glob-reexports macro-generated types from the private
persistence module. These types were an accidental compile-visible leak and
were never a supported application CRUD surface. Replace any use with
`AiSchemaModule` for migrations and the authenticated configuration, budget,
usage, session, run, proposal, approval, attachment, or worker service traits.
`AiSchemaModule`, `AI_SCHEMA_MODULE_ID`, `AI_SCHEMA_MODULE_VERSION`, and
`AI_TABLE_NAMESPACE` remain public.

## Unreleased: authoritative usage ledger and reporting (crate/schema 0.16.0 to 0.17.0)

Apply AI schema module `0.17.0` while provider workers, budget reconciliation,
usage readers, backups, and restore callbacks are closed. Do not run 0.17.0
code against module 0.16.0. The managed migration:

- adds nullable `actual_cached_input_tokens` to
  `graphql_orm_ai_budget_reservations`;
- adds required, unique `budget_reservation_id` and required
  `principal_kind` to append-only `graphql_orm_ai_usage_entries`;
- adds generated query indexes for exact scope kind/ID/tenant, principal
  kind/subject, provider kind/model, run, creation time, and reservation; and
- advances `AI_SCHEMA_MODULE_VERSION` from `0.16.0` to `0.17.0` without adding
  an entity (the module still owns 38 private records).

The 0.16.0 usage entity was reserved private storage with no supported writer
or reader and should be empty. If a deployment wrote private usage rows, do not
invent a reservation, principal kind, tenant, or authority. While the runtime
is closed, a dependency-owned migration must prove each row's exact committed
budget reservation and matching run/session/scope/principal/provider/model,
reject duplicates, validate cached input is no greater than total input, and
then backfill it; otherwise remove those unsupported rows. Never expose an
unproven legacy row through the new service.

Existing committed reservations are not silently converted into historical
usage facts. If historical reporting is required, backfill only from complete
authoritative provider and committed-reservation evidence with a unique
one-to-one reservation binding. An absence remains an explicit historical gap;
estimated values must never be relabeled as actual usage. No consumer-owned
application/domain data migration is needed.

`AiBudgetReconciliation` gains `cached_input_tokens`. A committed result must
supply `Some(value)` and prove it is no greater than total `actual.input_tokens`;
an unused release must supply `None`; an uncertain result may carry an
observation but creates no usage fact. `AiBudgetAmounts::input_tokens` and
`AiProviderUsageObservation::input_tokens()` now explicitly mean total input,
with cached input recorded as a subset rather than added to the total. Update
every struct initializer and pricing implementation accordingly.

On authoritative commit, the ORM budget service now appends exactly one usage
fact in the counter/reservation transaction. Its unique reservation ID is the
idempotency boundary. A replay must match the original actual and cached usage
and returns the prior reconciliation; it never appends another fact. Release
and uncertain outcomes append none.

Hosts composing `AiQueryRoot` gain `aiUsage` (or `AiUsage` under
`graphql-case-pascal`). Install `Arc<dyn AiUsageService>` in GraphQL context.
`OrmAiUsageService` additionally requires an `AiUsageAccessPolicy`; return
`OwnPrincipal` for personal reporting, `WholeScope` only for independently
authorized scope administrators, and `Denied` otherwise. The policy result is
read authority only and grants no provider, budget-management, transcript, or
tool authority. Default pages contain at most 50 rows and the hard maximum is
200. Time filtering requires both bounds, is limited to a 366-day interval,
and uses the current generated GraphQL integer range.

Backups and restores must preserve the usage table as immutable facts and
validate: one usage fact per reservation; referenced reservations are
committed; exact scope/principal/provider/model fields agree; numeric usage is
non-negative; cached input does not exceed total input; and no report opens
until restore reconciliation succeeds. Retention or correction of usage facts
is not introduced by this release. Restore fact collectors must populate the
new `AiRestoreSnapshotFacts::invalid_usage_fact_count`; any nonzero value adds
the fatal `AI_RESTORE_USAGE_FACT_INVALID` issue and keeps readiness closed.

This is a pre-1.0 public Rust API, GraphQL SDL, persistence, migration,
backup/restore, reporting, budget-reconciliation, and behavioral contract
change.

Host egress planners should call the new public
`ModelRequest::conservative_egress_bytes()` when constructing the inference
manifest. It exposes the exact conservative calculation enforced by the
provider context; callers must not reproduce the older input-only estimate.

## Unreleased: bounded complete provider request metadata (crate 0.15.0 to 0.16.0)

`ModelRequest::validate` now rejects oversized instructions, text/JSON blocks,
output schemas, custom-tool schemas/fingerprints, zero or excessively large
output-token ceilings, more than 16 provider built-ins, duplicate built-in
kinds, duplicate/invalid web domains or file-store IDs, and invalid built-in
result limits. Serialized non-attachment request metadata has a 64-MiB hard
aggregate ceiling. Web-domain filters accept normalized DNS names and an optional
leading `*.` only; schemes, paths, whitespace, empty labels, and invalid label
characters are rejected.

Provider egress validation now estimates the complete serialized
`ModelRequest`, including model, instructions, tool definitions, schemas,
built-in configuration, continuation and tool-result metadata, then adds the
exact Base64 expansion of attachment bytes. Existing egress planners must use
the request's current conservative estimate rather than reproducing the older
input-only calculation. A previously accepted manifest whose
`estimated_bytes` omitted tool/schema/built-in metadata now correctly fails
before transport and must be reauthorized with the complete ceiling.

This is a pre-1.0 provider validation, egress, and behavioral contract change.
It adds no Rust type, GraphQL SDL, Cargo feature/default, entity, field, index,
constraint, persistent semantic, or backup/restore change.
`AI_SCHEMA_MODULE_VERSION` remains `0.16.0`; no AI-owned or
application-domain data migration is needed.

## Unreleased: installed local-harness foundation (crate 0.14.0 to 0.15.0)

`ProviderKind` and GraphQL `AiProviderKindInput` now include `LocalHarness`
with stable persistence/configuration value `local_harness`. Exhaustive Rust
matches must add that variant. Composed configuration GraphQL schemas gain the
corresponding enum value (`LOCAL_HARNESS` by default or `LocalHarness` with
`graphql-case-pascal`). A local-harness provider profile accepts no `base_url`:
GraphQL may enable, disable, scope, and route a logical profile, but cannot
create or alter executable, arguments, digest, working directory, sandbox,
environment, network, or resource authority.
Credential set/rotation is rejected for these profiles, and a credentialed
profile cannot be changed to `LocalHarness` until its provider credential is
removed through the ordinary audited mutation.

The opt-in `local-harness` feature exports `AiLocalHarnessRegistration`, its
immutable registry and limits, `AiLocalHarnessProvider`, the bounded
`AiJsonLinesLocalHarnessDriver`, and trusted process launcher/session traits.
Registrations require a normalized absolute executable and working directory,
fixed arguments, lowercase executable SHA-256, reviewed version, sandbox
profile, identical narrow capabilities, and hard protocol/process ceilings.
The initial registration has no environment, credential, mount, network, file,
image, built-in, tool, continuation, reasoning, background, embedding, or code
authority.

The crate does not include a generic unsandboxed child-process launcher. A host
implementation of `AiLocalHarnessProcessLauncher` must atomically verify and
execute the registered image without a shell, clear the complete inherited
environment, enforce the reviewed OS/container profile and denied network,
contain descendants, apply memory/CPU/wall/output limits, and synchronously
initiate process-tree termination on drop. Construction of the registration is
syntactic validation, not proof that those deployment controls were applied.

Every installed harness turn still enters through `AiProviderCallExecutor` as
`ProviderKind::LocalHarness`, with current-principal reauthorization, exact
egress audit, atomic budget reservation, fencing, bounded normalized output,
usage reconciliation, and protected persistence. A logical local destination
does not bypass disclosure or spend policy. The JSON-lines v1 protocol accepts
only response-started, visible-text, bounded-usage, and response-completed
events without response IDs; unsupported process events terminate the session
and fail closed.

This is a pre-1.0 public Rust API, Cargo feature, GraphQL SDL, configuration,
provider, security, and operational contract change. Default features do not
change. It adds no entity, field, index, constraint, persistent semantic, or
backup/restore change. `AI_SCHEMA_MODULE_VERSION` remains `0.16.0`; no
AI-owned or application-domain data migration is needed.

## Unreleased: native Ollama adapter (crate 0.13.0 to 0.14.0)

Enabling `provider-ollama` now compiles the native HTTP adapter and its optional
Base64/Reqwest dependencies. Construct `OllamaProvider` with
`OllamaProviderConfig` and a deployment-owned `AiProviderEndpointPolicy`. The
configured value must be a root `http` or `https` origin without URL
credentials, query, fragment, or path. Redirects are disabled. Endpoint policy
is still responsible for exact host/port allowlisting, DNS rebinding defenses,
and network-zone isolation; the configuration value is not an SSRF proof.

The adapter supports bounded native `/api/chat` NDJSON text streaming,
ephemeral inline PNG/JPEG/WebP inputs, JSON-schema structured output, and
reported prompt/evaluation token usage. Every call still requires a matching
model-inference egress proof and atomic budget proof. Each image additionally
requires its exact image-analysis transfer and freshly reopened attachment
bytes. A local destination does not imply disclosure authorization.

Custom tools, provider built-ins, non-image files, provider-response
continuation, and model thinking output are not supported by this adapter.
They fail closed rather than silently losing conversation state or persisting
hidden reasoning. Native Ollama tool calling remains gated until the runtime
can durably checkpoint and reconstruct a provider-independent stateless
conversation. No API key is required by this adapter; if a deployment places
authentication in front of Ollama, it must use a separately reviewed fixed
transport boundary rather than URL credentials.

This is an additive pre-1.0 public Rust API, feature, dependency, and provider
behavior change. Default features and GraphQL SDL do not change. It adds no
entity, field, index, constraint, persistent semantic, or backup/restore
change. `AI_SCHEMA_MODULE_VERSION` remains `0.16.0`; no AI-owned or
application-domain data migration is needed.

## Unreleased: schema module 0.15.0 to 0.16.0 and principal inbox (crate 0.12.0 to 0.13.0)

Apply AI schema module `0.16.0` while session writes, provider-output commits,
subscriptions, pruning workers, and restore callbacks are closed. Do not start
0.13.0 code against the 0.15.0 module: session creation, message queueing,
archive/restore/delete, and final assistant-output persistence now append a
principal-inbox event in the same state-machine transaction.

The managed schema changes are:

- add private `graphql_orm_ai_inbox_streams`, with deterministic ID, exact
  principal kind/subject, never-rewound `stream_head`,
  `minimum_retained_sequence`, last-event time, row-version fence, and a unique
  principal kind/subject index;
- add a unique principal kind/subject/sequence constraint to
  `graphql_orm_ai_inbox_events`;
- add required captured `scope_key`, `scope_kind`, `scope_id`, and optional
  `tenant_id` to new inbox events; and
- add nullable `scope_key`, `inbox_event_retention_seconds`, and
  `inbox_minimum_events` to retention policies, plus a unique index on
  non-null scope keys.

The inbox-event entity existed as reserved private schema, but 0.12.0 exposed
no writer, query, or subscription for it. A normal deployment should therefore
find it empty. If an early consumer wrote private rows anyway, do not infer
authority or silently assign scopes. A dependency-owned migration must either
prove each row's exact owner/session/scope, backfill captured scope fields,
validate unique contiguous per-principal sequences, and construct the matching
stream head, or remove the unsupported rows while the runtime is closed. No
client cursor existed in the public 0.12.0 GraphQL contract.

Legacy retention rows remain stored but are not effective for inbox pruning
until all three nullable migration fields are populated and valid. Supported
write-backend migration diagnostics may use `ai_scope_key` to reproduce the
stable non-secret scope identity; that value is not authorization. Prefer the
new recent-MFA-protected `setAiRetentionPolicy` mutation to create the current
scope policy. Resolve duplicate logical legacy policies explicitly before
adding/currently relying on the unique keyed policy. Never invent a retention
period or treat absence as permission to delete.

Host `AiConfigurationService` implementations must add `retention_policy` and
`set_retention_policy`. Host `AiConfigurationAccessPolicy` implementations
must handle `ReadRetention` and `ManageRetention`. Compose the corresponding
configuration query/mutation fields if GraphQL management is enabled. The
mutation is CAS-bound, requires current recent MFA in the ORM service, and
audits in the same transaction.

Hosts composing `AiQueryRoot`/`AiSubscriptionRoot` gain
`aiInboxEventPage`/`aiInboxEvents` (or coherent PascalCase names). Install an
explicit `Arc<dyn AiInboxService>`; missing registration fails closed. Schedule
`OrmAiInboxPruningService` only as a trusted host worker after all required
scope policies are current. It deletes only a bounded expired prefix, keeps the
configured recent-event floor, and atomically advances the retained cursor.
Do not expose pruning as an ordinary user mutation or manually renumber rows.

This is a pre-1.0 Rust API, GraphQL SDL, persistence, index/constraint,
authorization, backup/restore, and behavioral contract change. Cargo features
and defaults do not change. Backups must include the new stream entity and
captured inbox scope fields. Restore reconciliation must validate stream
bounds and retained-prefix continuity before reopening. No application-domain
table or data migration is required.

## Unreleased: exact provider attachment reopening (crate 0.11.0 to 0.12.0)

Provider turns containing `ModelInputBlock::Attachment` now require exact
freshly reopened bytes in addition to the attachment egress proof introduced
in 0.10.0. Configure `AiProviderCallExecutor::with_attachment_resolver` with a
trusted `AiProviderAttachmentResolver` and validated
`AiProviderAttachmentResolutionLimits`. SQLite/PostgreSQL hosts can use the
same `OrmAiAttachmentService` that owns intake. A missing resolver fails before
provider transport; do not replace it with a signed URL, raw storage key, or
model-selected object lookup.

The new public `AiProviderAttachmentRequest` and
`AiResolvedProviderAttachment` values bind opaque ID, scanner-detected MIME,
raw byte count, lowercase SHA-256, sanitized filename, and content. The
resolved type validates length/hash but is not authorization proof. Resolver
implementations must use the supplied fresh `ResolvedPrincipal`, recheck the
current session/scope/owner and released/clean/message-linked state, read only
the exact durable object, and fail if either object facts or the row changes.
`ProviderRequestContext::with_resolved_attachments` requires one-to-one exact
coverage; provider adapters retrieve content with `resolved_attachment`.

`ModelRequest::validate` now rejects duplicate attachment IDs. Its estimated
payload includes conservative Base64 expansion, so existing inference and
image/file manifests may need larger `estimated_bytes` values. The exact
capability manifest is still separate and must carry the canonical attachment
source. Deployment limits may only narrow the model/request hard limits.

With `provider-openai`, supported PNG/JPEG/WEBP/GIF inputs are sent as
ephemeral Responses `input_image` data URLs. Host scanning/acceptance must
reject animated GIFs because OpenAI accepts only non-animated GIF input. Other
host-accepted files are sent as inline `input_file` data under the adapter's
less-than-50-MiB
per-file and 50-MiB combined raw-file bounds. This path creates no provider
file ID and therefore no provider-file deletion lifecycle. Hosts remain
responsible for MIME acceptance and must separately authorize `ImageAnalysis`
or `ProviderFile`; provider rejection remains a normal uncertain transport
failure. The feature now enables an optional Base64 dependency; default
features are unchanged.

This pre-1.0 release adds public Rust APIs and changes provider behavior and
payload estimates. It adds no GraphQL SDL, entity, field, index, constraint,
backup/restore, or persistent semantic change. `AI_SCHEMA_MODULE_VERSION`
remains `0.15.0`; no AI-owned or application-domain data migration is needed.

## Unreleased: schema module 0.14.0 to 0.15.0 and attachment cleanup (crate 0.10.0 to 0.11.0)

Apply AI schema module `0.15.0` before starting the new worker. The existing
`graphql_orm_ai_attachments` table gains nullable `processing_expires_at`,
`cleanup_generation`, `cleanup_lease_expires_at`, `cleanup_retry_count`, and
`cleanup_next_attempt_at` columns. Lifecycle state fields become private
maintenance filters. No entity is added or removed; blob references retain
their backup-redaction contract.

Hosts should schedule `AiAttachmentCleanupService::cleanup_once` through a
trusted singleton or distributed worker scheduler. The service itself permits
safe concurrency: every row gets a monotonic generation, expiring CAS claim,
and redacted audit outcome. Do not expose it through GraphQL, delete storage
prefixes, or clear blob references manually. Configure upload-processing time
longer than maximum upload plus full-object scanner latency. Storage ambiguity
enters capped retry backoff rather than being reported as deletion.

`AiAttachmentServiceLimits::new` remains source-compatible and defaults the new
processing lifetime to one hour; `with_upload_processing_ttl` can narrow or
widen it within the documented hard bound. `OrmAiAttachmentService` adds
`with_cleanup_limits`. Public `AiAttachmentCleanupLimits`,
`AiAttachmentCleanupReport`, and `AiAttachmentCleanupService` are new additive
Rust APIs. GraphQL SDL, Cargo features/defaults, and application authorization
contracts do not change.

Existing pending tickets need no rewrite. Legacy interrupted `uploading` rows
with no processing deadline fall back to their ticket expiry; legacy
`deleting` rows with no deadline are reclaimable. After restore, keep the
runtime start gate closed until the module migration and normal restore
reconciliation have completed, then run cleanup. This is an AI-owned metadata
migration only; there is no application-domain data migration.

## Unreleased: exact attachment egress binding (crate 0.9.0 to 0.10.0)

Every `ModelInputBlock::Attachment` constructor must now supply the exact
verified `byte_count` and lowercase `sha256` from the released attachment. Its
separate `ImageAnalysis` or `ProviderFile` egress manifest must include a
source with `kind: "attachment"`, `trust: UserProvided`, and canonical
`reference` returned by `ModelInputBlock::attachment_egress_reference`. The
versioned value binds ID, byte count, detected MIME, and SHA-256. The manifest
byte/count limits must cover the full request including attachment bytes.
Changed content or metadata requires a new manifest decision and audit; never
copy a proof between attachments.

This is a pre-1.0 breaking Rust API and provider behavior change. It adds no
GraphQL SDL, Cargo feature/default, entity, field, index, constraint,
backup/restore, or data semantic change. `AI_SCHEMA_MODULE_VERSION` remains
`0.14.0`; no AI or application-domain data migration is required.

## Unreleased: schema module 0.13.0 to 0.14.0 and attachment intake (crate 0.8.0 to 0.9.0)

This pre-1.0 release adds the owner-isolated attachment service and composable
attachment GraphQL roots. Add the exact pinned `graphql-orm-storage` 0.5.0
dependency universe from this manifest. Construct `OrmAiAttachmentService`
with the ordinary session/scope access policy, content-protection boundaries,
a provider-neutral `BlobStore`, a complete-object `AiAttachmentScanner`, a
separate fail-closed `AiAttachmentAcceptancePolicy`, and a trusted clock.

The GraphQL `createAiAttachmentUpload` mutation returns a one-time token. A
host-owned authenticated streaming endpoint passes that token as
`SecretString` plus `StorageByteStream` to `AiAttachmentUploadService::upload`;
do not put it in a URL, log, database, or GraphQL file body. The current owner
must still authenticate. After clean scanning and policy acceptance, call
`finalizeAiAttachmentUpload`; only released/clean attachment IDs can enter the
ordinary `sendAiMessage` mutation. Existing applications must compose the new
roots explicitly; no fields are silently added.

Apply `AiSchemaModule` `0.14.0` while provider starts, uploads, subscriptions,
and restore callbacks are closed. `graphql_orm_ai_attachments` changes as
follows:

- `blob_reference`, `detected_mime`, `byte_count`, and `sha256` become nullable
  so a durable pending ticket never invents final-object facts;
- nullable `quarantine_blob_reference` keeps cleanup work addressable without
  exposing or overloading the final object reference;
- nullable `expected_byte_count`, `upload_token_hash`, and
  `upload_expires_at` bind new uploads without making legacy finalized rows
  invalid; and
- nullable scanner version, acceptance-policy version, and redacted rejection
  code record lifecycle evidence.

For existing finalized rows, no content rewrite is required. Optionally
backfill `expected_byte_count` from `byte_count`; leave upload token/expiry null.
Do not fabricate a token or move a legacy final object into quarantine. Any
legacy row whose object, checksum, owner, session, clean scan, or release state
cannot be verified must remain unavailable and be reported by restore
reconciliation. The managed migration must change column nullability/add the
new columns and record module `0.14.0`; never relabel an applied `0.13.0`
module.

This changes public Rust APIs and GraphQL SDL, but no Cargo feature/default.
Provider adapter file/image resolution, provider-side file retention/deletion,
derivative artifacts, expired-ticket/orphan pruning, scope quota configuration,
and bulk session purge remain explicit gates. No application-domain data
migration is required.

## Unreleased: schema module 0.12.0 to 0.13.0 and protected live output (crate 0.7.0 to 0.8.0)

This pre-1.0 release adds an optional durable provisional-output boundary to
`AiProviderCallExecutor`. Existing construction is unchanged and emits no
provisional events. To enable it, construct `OrmAiLiveDeltaService` with the
same run service, runtime, trusted clock, and validated protection/freshness
limits, then pass it to `with_live_delta_sink` together with validated
coalescing limits.

The new public `AiLiveDeltaSink` receives only bounded visible text or visible
reasoning-summary batches plus an immutable private-field context. A conforming
sink must rehydrate current authority, protect content, and validate the exact
session/run/attempt/generation/provider/model/budget binding. The built-in sink
does this for every batch, rechecks policy after protection, and commits a
protected `provider_live_delta` session event before the ordinary commit-only
subscription wakeup. Sink failure occurs after provider transport and therefore
leaves usage uncertain; do not automatically replay the provider call.

Clients must treat these events as provisional progress. The authoritative
`assistant_message_completed` event and windowed message blocks remain the
final transcript. A provisional event from an attempt later classified
`RecoveryRequired` remains partial history and must not be presented as a
completed assistant answer. Event payload format version 1 binds the run,
attempt, generation, provider/model/optional response, budget reservation,
batch sequence, visible kind, text, and byte count.

Advance `AiSchemaModule` to `0.13.0` through the managed `graphql-orm` schema
manager while provider starts and subscriptions remain closed. No entity,
field, index, constraint, public GraphQL root, client SDL, Cargo feature, or
default changes. No existing AI row or application-domain data rewrite is
required. The managed migration may be structurally empty, but the module bump
is mandatory because `graphql_orm_ai_session_events` gains the persistent
semantic contract for `provider_live_delta`; never relabel an applied `0.12.0`
module. Restore reconciliation must validate module `0.13.0` before reopening.

This slice does not add delta retention/purge. Existing retention policy fields
remain configuration only until the bounded pruning worker lands; do not delete
event rows manually or break session cursor monotonicity.

## Unreleased: schema module 0.11.0 to 0.12.0 and exact tool-batch adoption (crate 0.6.0 to 0.7.0)

This pre-1.0 release makes the read-only coordinator constructor deliberately
breaking: `AiReadOnlyAgentCoordinator::new` now requires an
`AiAgentCheckpointAdopter` in addition to `AiAgentCheckpointWriter`. Use the
same `OrmAiCoordinatorCheckpointService` value for both boundaries unless a
conforming wrapper preserves its current-principal, protection, durable-record,
and one-shot consumption checks.

Expired `Running` attempts are now requeued only when their linked checkpoint
is an exact `tool_batch_persisted` record with a valid protected-envelope hash,
committed/reconciled provider budget, and complete fenced tool/step rows. The
replacement claim retains that one checkpoint ID. Before planning or transport,
the adopter:

- rehydrates the current principal and rechecks session/scope access;
- reopens the protected checkpoint, tool arguments, and tool results under an
  unchanged ready protection policy;
- validates the original attempt/generation, provider response, budget,
  ordered call IDs, descriptor fingerprints, canonical arguments, disclosure
  outputs, egress manifests and immutable allow audits;
- reconstructs the loop counters and exact opaque continuation under the new
  fence; and
- atomically clears the linked checkpoint before the next provider call.

If a worker dies before consumption, the exact checkpoint can be considered by
bounded recovery again. If it dies after consumption or while the next provider
call may have started, ordinary conservative recovery applies. Provider-turn
checkpoints, partial tool batches, supervised mutations, exhausted adoption
retries, and malformed or missing records are never adopted automatically.
`AiRunRecoveryReport` adds the public `checkpoint_requeued` counter; update
exhaustive struct construction and report handling.

Advance `AiSchemaModule` to `0.12.0` through the managed `graphql-orm` schema
manager while workers and provider starts remain closed. There is no physical
entity, field, index, or constraint change, but the module version must record
the new persistent meaning of `latest_checkpoint_id`, the
`checkpoint_adoption_ready` retry marker, and one-shot checkpoint consumption.
The managed migration may therefore be structurally empty; do not skip its
module-version/readiness record or relabel an applied `0.11.0` module.

This adds no GraphQL root/SDL or Cargo feature/default. Existing completed
history needs no rewrite, and existing active provider-turn/partial/malformed
checkpoints remain closed. No AI row rewrite or application-domain data
migration is required. Restore reconciliation must validate module `0.12.0`
before reopening workers.

## Unreleased: schema module 0.10.0 to 0.11.0

Apply `AiSchemaModule` through the managed `graphql-orm` schema manager with
workers, provider starts, subscriptions, and restore callbacks closed. This
revision adds nullable private `protected_state` to append-only
`graphql_orm_ai_run_checkpoints`. It stores exact protected normalized provider
turns and completed model-visible read-only tool batches. Final assistant-output
checkpoints continue to prove their content through message/block rows and keep
this field null.

The coordinator now requires an `AiAgentCheckpointWriter`. Install
`OrmAiCoordinatorCheckpointService` with the same run service, current-principal
resolver, access policy, content-protection resolver/protector, trusted clock,
and deployment byte/freshness limits. Provider turns are checkpointed only
after authoritative budget reconciliation; tool-batch checkpoints additionally
verify every protected result, egress decision/manifest hash, run step, provider
response, and fence in the same transaction. A checkpoint failure after
external execution becomes `RecoveryRequired`.

This schema revision alone does not permit cross-generation adoption. Adoption
is supplied by the later `0.7.0` runtime contract above and is restricted to
exact complete read-only tool batches. Existing active pre-`0.11.0` runs and
malformed/absent checkpoints must continue through privileged recovery; never
infer provider output or tool results, replay a provider call, or backfill
protected state manually. Historical completed runs and final-output
checkpoints need no rewrite. No application-domain data migration is required.

This adds no public GraphQL root or client-visible SDL and changes no Cargo
feature/default. The AI schema migration is nullable/additive, but the runtime
gate must remain closed until managed validation and restore reconciliation
report module `0.11.0` ready. The new public service/trait and constructor
change advance the pre-1.0 crate from `0.5.0` to `0.6.0`; update the reviewed
Git revision and package expectation together.

## Unreleased: remote authenticated GraphQL execution (0.4.0 to 0.5.0)

This pre-1.0 Rust API boundary adds the project-agnostic private remote
execution adapter and deliberately changes
`GraphqlRequestContextFactory::build` to receive `&ToolGraphqlRequest` instead
of `&GraphqlInvocationContext`. Update every factory implementation to accept
the complete request. Local factories may continue to construct the same
ordinary application context; remote factories should use the additional
operation and variable bindings rather than discard them.

For private routed or direct targets, construct
`AiRemoteAuthenticatedGraphqlAdapter` and use the same cloned adapter value as
both `GraphqlRequestContextFactory` and `AuthenticatedGraphqlExecutor`. Supply:

- an `AiRemoteGraphqlAuthorityIssuer` that mints one audience/resource/
  operation-bound, short-lived credential while preserving the human actor;
- an `AiRemoteGraphqlTransport` that maps only deployment-registered logical
  target IDs to fixed private allowlisted destinations and propagates the
  correlation/causation audit chain; and
- validated authority-lifetime and freshly resolved principal-age limits.

Do not pass or persist the user's bearer token. Do not serialize, log, retain,
or reuse `AiRemoteGraphqlAuthority`. A direct-service transport must never
grant more authority than the equivalent routed request. The issuer and
transport remain trusted deployment boundaries: the crate binds and verifies
the redacted request but cannot inspect proprietary delegated-token claims or
prove private network configuration.

This change adds no GraphQL root or client-visible SDL, changes no Cargo
feature/default, and changes no persistent entity, index, constraint, backup,
restore, or authorization-policy data. `AI_SCHEMA_MODULE_VERSION` remains
`0.10.0`; no AI or application data migration is required. Update the package
expectation and reviewed Git revision together.

## Unreleased: schema module 0.9.0 to 0.10.0

Apply `AiSchemaModule` through the managed `graphql-orm` schema manager while
provider starts, workers, subscriptions, and approval callbacks remain closed.
This revision adds nullable restart/audit bindings to
`graphql_orm_ai_tool_calls`:

- `provider_kind`, `provider_model`, and `provider_response_id`;
- `budget_reservation_id`;
- `correlation_id` and `causation_id`; and
- `delegation_reference`.

New tool calls always populate the applicable fields. Supervised execution
requires provider/model, budget, correlation, and causation bindings and proves
that the referenced budget reservation is committed, reconciled, and matches
the exact session/run/attempt/fencing generation/provider/model before
consuming approval. Historical completed rows need no rewrite. A pending or
approved consequential row created before module `0.10.0` lacks authoritative
restart bindings and must fail closed for privileged reconciliation; do not
invent values or update private tables manually.

No application-domain data migration is required. The AI schema migration is
nullable/additive, but the runtime start gate must remain closed until managed
schema validation and restore reconciliation report module `0.10.0` ready.

### Rust API and behavior changes

- Use `AiProviderCallPlan::new_with_supervised_tools` and
  `new_supervised_continuation_with_tools` only when the deployment/scope
  policy explicitly enables exact supervised descriptors. The read-only plan
  constructors remain restricted to read-only queries.
- Implement `AiCanonicalActionPreviewBuilder` with trusted current application
  state. Returned resource versions and preview content are approval authority;
  model-written prose must never be used.
- Construct `OrmAiConsequentialToolCallService`, call `request_approval`, let a
  human decide through the existing approval GraphQL lifecycle, then call
  `execute_approved` with the exact waiting lease and current result-egress
  route. Replace the lease only when the returned persisted outcome contains a
  renewed one.
- `AiRuntime::execute_tool` now rejects descriptors whose approval rule is not
  `None`. Direct callers that previously passed a one-shot descriptor must use
  the supervised lifecycle; there is no compatibility bypass.
- `AiToolPreauthorization` proves only a fresh host tool-policy decision.
  `execute_approved_tool` recomputes and compares that policy version/state
  before resolver invocation; ordinary resolver authorization remains final.
- A post-consumption resolver or handoff ambiguity returns
  `AiConsequentialToolCallOutcome::RecoveryRequired` and terminally closes the
  run. Never retry that mutation or reuse its consumed approval.

This adds no public GraphQL field or root and changes no client SDL. Approval
query/mutation roots are unchanged. The new public APIs and deliberately
stricter runtime behavior advance the pre-1.0 crate from `0.3.0` to `0.4.0`;
consumers must update the package expectation and reviewed Git revision
together.

## Unreleased: schema module 0.8.0 to 0.9.0

This public/security/persistence slice advances the pre-1.0 crate version from
`0.2.0` to `0.3.0`. Update the Git revision and package expectation together;
the intentional initial-turn constructor restriction and new recovery-report
field are a pre-1.0 breaking API/behavior boundary.

Apply `AiSchemaModule` through the managed `graphql-orm` schema manager while
provider starts, workers, subscriptions, and callbacks remain closed. This
revision adds:

- nullable `graphql_orm_ai_runs.latest_checkpoint_id`; and
- append-only `graphql_orm_ai_run_checkpoints`, bound to the exact run,
  attempt, fencing generation, provider response reference, settled budget
  reservation, final assistant message, and a stable redacted checkpoint hash.

The protected assistant message/blocks, session event, renewed run fence, and
`assistant_output_persisted` checkpoint now commit in one state-machine
transaction. If the worker dies after that transaction but before terminal run
finalization, expired-lease reconciliation verifies the complete checkpoint,
hash, attempt/generation, and finalized assistant message before committing
`Completed`. Missing, swapped, malformed, or any other active checkpoint still
fails closed or becomes `RecoveryRequired`; it is never replay authority.

The module version is `0.9.0`; never apply these semantics under an earlier
version. Existing completed/history rows require no rewrite and may keep a null
checkpoint reference. Reconcile any existing active pre-release run through
the prior owning service before reopening workers. Do not invent checkpoint
rows or update the private tables with manual SQL. No application-domain data
migration is required. Keep the runtime start gate closed until managed schema
validation and restore reconciliation report module `0.9.0` ready.

### Rust API and behavior changes

- `AiReadOnlyAgentCoordinator` now owns the bounded top-level read-only loop.
  Hosts implement `AiReadOnlyAgentTurnPlanner` and supply proof-preserving run,
  provider-turn, tool, and output services. Replace the lease after every
  fenced operation and configure a heartbeat interval comfortably shorter than
  the run-service lease TTL.
- Provider/tool/output ambiguity is durably classified as
  `AiReadOnlyAgentRunOutcome::RecoveryRequired` when the current fence can
  commit it. A lost heartbeat fence returns an error without attempting a
  terminal write.
- `AiProviderCallPlan::new_with_tools` is now for initial turns only. Code that
  previously supplied `ModelContinuation` or `ModelInputBlock::ToolResult`
  directly must retain the exact `AiAgentContinuation` and call
  `new_continuation_with_tools`.
- `AiRunRecoveryReport` has a new public `completed` counter.
- In that release, `AiLiveDeltaCoalescer` and related public types provided
  synchronous bounded batching only. A raw batch remains neither authorization
  nor a durability proof. The later crate `0.8.0` contract at the top of this
  guide supplies the optional protected ORM sink.

This adds no public GraphQL root or client-visible SDL. The new generated ORM
records remain private implementation entities.

## Unreleased: multi-repository ownership workflow

Development now assigns one owning agent and isolated branch/worktree to each
repository. The `graphql-orm-ai` agent may inspect `agql-auth` and
`graphql-orm` read-only but sends requested changes to their owners instead of
mutating sibling worktrees. Upstream crates merge first and report final commit
SHAs; this crate then repins and verifies the reviewed dependency universe.

This is a contributor workflow change only. It changes no consumer Rust API,
GraphQL SDL, feature/default, configuration, authorization behavior, schema
module, backup/restore contract, or persisted data. No consumer or data
migration is required.

## Unreleased: documentation and release enforcement

CI and the documented release gate now deny missing public Rust documentation
in addition to ordinary Rustdoc warnings. The release-policy check also
requires `README.md`, `CHANGELOG.md`, and `MIGRATION.md` to move together with
public Rust/runtime changes. Contributors must add useful Rustdoc for every new
public item, including `# Errors` sections for fallible APIs and explicit proof
boundaries for security-sensitive types. This changes no consumer Rust API,
GraphQL SDL, feature/default, runtime behavior, schema module, or persisted
data; no consumer or data migration is required.

## Unreleased: upstream dependency alignment

The public manifest now resolves one exact Git dependency universe:

- `graphql-orm` 0.9.0 at
  `f996cdbe2ef1867dea029ec3ff16e051dbe7566e`; and
- `agql-auth` 0.10.0 at the peeled `v0.10.0` target
  `c92dcb441237bbe308499b26525945f60ffa394a`.

Remove host patches or path overrides to older sibling versions. Hosts that
also depend directly on either crate must use these exact revisions so Cargo
resolves one source/type universe. This changes no `graphql-orm-ai` GraphQL
SDL, AI schema-module version, persisted AI data, or application authorization
policy; no AI data migration is required.

`agql-auth` 0.10.0 separately adds a nullable `authorization_policy` field to
OAuth state storage. Hosts using its OIDC authorization-state persistence must
apply the auth crate's 0.10.0 migration: legacy absence remains an ordinary
login, while a flow requiring a bound policy fails closed when that binding is
absent. Hosts that do not use that OIDC storage need no auth data migration.
`graphql-orm` 0.9.0 adds retention metadata to its public schema, backup,
runtime, and migration models. Hosts constructing those ORM metadata types
manually must follow the upstream 0.9.0 migration notes. This AI crate uses the
derive-generated metadata and opts only run checkpoints into purge.

## Unreleased: schema module 0.7.0 to 0.8.0

Apply `AiSchemaModule` with provider starts and workers closed. This revision
adds the persistent semantics required by authenticated proposal and approval
lifecycles:

- `graphql_orm_ai_proposals.item_count` stores the schema-validated logical
  review-item count;
- proposal, proposal-item, and approval IDs are assigned by the owning service
  before content protection so envelope associated data binds the real row ID;
- proposal and approval tables expose stable dependency-owned keyset metadata;
  and
- approval `session_id` is an internal filterable field for bounded,
  scope-authorized repository windows (it is not exposed as generic CRUD).

The module version is `0.8.0`; do not apply these semantics under an earlier
module version. Existing pre-release proposal rows have no authoritative item
count, and existing protected proposal/approval envelopes may not have been
bound to a service-assigned row ID. Reconcile and remove unfinished rows through
their owning pre-release service, or recreate a disposable environment. Never
invent item counts, decrypt/rewrite envelopes with manual SQL, or treat a prior
pending/approved row as consumable. Completed chat history and provider usage
need no data rewrite.

Keep the runtime gate closed until managed migration validation and restore
reconciliation report module `0.8.0` ready.

### Rust, GraphQL, and behavior changes

- `OrmAiProposalService::persist_validated` stages a catalog-validated proposal
  through the current `AiRunLease` and returns a renewed lease. The previous
  lease is stale.
- `AiProposalService` provides bounded reads and CAS review. `AcceptEdited`
  requires a replacement payload and item count and revalidates both against
  the current exact registered schema version.
- `AiProposalOutcomeRecorder::record_applied_outcome` now takes an
  `&AuthPrincipal`. Call it only after the ordinary application mutation has
  committed; the service rehydrates/authorizes and links the authoritative
  application audit reference without performing the mutation.
- `OrmAiApprovalService::request_approval` requires a server-generated
  canonical preview and complete binding, then atomically parks the exact run
  and tool call in `WaitingApproval`. Its constructor now also requires the
  current `AiToolCatalog`; request and consumption reject catalog/descriptor/
  GraphQL-contract drift.
- `decide_approval` and `revoke_approval` are CAS-bound authenticated GraphQL
  operations. Recent MFA is enforced when the durable request requires it.
- `consume_approval` requires the current waiting lease plus a freshly rebuilt
  binding/preview, rehydrates the original actor, atomically consumes exactly
  once, and returns a renewed `Running` lease and `ConsumedAiApproval`. That
  proof does not replace the fresh resolver authorization/resource-version
  check that must immediately follow.
- Hosts may compose `AiProposalQueryRoot`, `AiProposalMutationRoot`,
  `AiApprovalQueryRoot`, and `AiApprovalMutationRoot`. This adds public GraphQL
  SDL when those roots are composed; regenerate affected client documents.
  Default names are camelCase and the `graphql-case-pascal` feature changes the
  entire new contract coherently without aliases.
- `AiProposalCatalog::descriptor` is new, and registration now rejects zero or
  excessive payload/source/item limits.

No application-domain data migration is required. No proposal review or
approval decision grants domain write authority by itself.

## Unreleased: schema module 0.6.0 to 0.7.0

Apply `AiSchemaModule` through the managed `graphql-orm` schema manager with
workers and provider starts closed. This revision extends
`graphql_orm_ai_tool_calls` with:

- a unique run/provider-call key plus the opaque provider call ID;
- provider-turn and within-turn ordering;
- current authorization policy and authorization-state bindings;
- static disclosure fingerprint and result classification;
- exact result-egress decision ID and manifest hash; and
- the ordinary application audit reference.

The module version is `0.7.0`; never apply these persistent semantics under a
previous module version. Existing pre-release active tool-call rows cannot
safely infer provider call identity, current authorization, disclosure, or
egress proofs. Stop/reconcile them through their owning pre-release service and
classify ambiguity as recovery-required. Recreate a disposable environment if
that service path is unavailable. Do not backfill invented values or use manual
SQL. Conversational messages and completed provider usage need no data rewrite.

Keep the runtime gate closed until managed schema validation and restore
reconciliation report module `0.7.0` ready. This change adds no public GraphQL
root or SDL field, so GraphQL clients need no document regeneration.

### Rust API and behavior changes

- `ModelRequest` requires a `continuation: Option<ModelContinuation>` field.
  Existing request literals should set it to `None`.
- `ModelInputBlock` adds `ToolResult`. A request containing tool results must
  carry an exact previous-response continuation, and a continuation without a
  tool result is rejected by this initial contract.
- `AiProviderCallLimits::with_maximum_tool_calls` sets a per-turn hard limit.
- `AiProviderCallPlan::new` still rejects custom tools. Use `new_with_tools`
  only with an exact current `AiToolPolicySet`; it accepts registered,
  fingerprint-matching, explicitly enabled, idempotent read-only application
  queries with no approval requirement. Use `new_continuation_with_tools` for
  subsequent turns so result blocks and exact manifests cannot be swapped.
- `AiProviderCallResult::tool_calls` exposes normalized unforgeable call
  requests, and `continuation` returns the exact prior-response identity.
- `OrmAiApplicationToolCallService` and `AiApplicationToolCallLimits` own
  protected/fenced read-only resolver execution and result egress. Replace the
  lease after every returned outcome.
- `AiAgentLoopGuard` enforces provider-turn/tool-call bounds and exact call/
  result/continuation ordering. Reconstructing a guard is not a recovery
  mechanism; uncertain work remains closed for restore/operator review.
- `OrmAiProviderOutputService::persist` now rejects results with pending custom
  tool calls.
- OpenAI stateful continuation requires `store_responses = true` and every
  exact transfer manifest must use
  `AI_EGRESS_RETENTION_PROVIDER_RESPONSE` (`provider_response`). The default
  remains false. No provider retention is silently enabled by migration.

The public API additions and `ModelRequest` field are deliberate pre-1.0
changes within the unreleased `0.2.0` line. This `0.7.0` slice did not change
approval semantics; the later `0.8.0` section defines canonical-preview and
one-shot approval persistence. Consequential execution remains unavailable
until the separately gated executor performs fresh resolver authorization.

## Unreleased: schema module 0.5.0 to 0.6.0

The crate version moves from `0.1.0` to `0.2.0` because this revision changes
public pre-1.0 Rust contracts as well as persistence.

Apply `AiSchemaModule` through the managed `graphql-orm` schema manager. This
revision changes budget persistence and must not reuse a previously applied
`0.5.0` module version.

Budget policy rows gain optional principal-kind matching and tool/image unit
ceilings. Budget counter rows gain:

- a stable `period_key` and unique `(budget_policy_id, period_key)` boundary;
- reserved and committed tool/image units; and
- an upsert identity for safe concurrent counter creation.

Budget reservation rows gain principal-kind binding, unique
`(principal_kind, principal_subject, idempotency_key)` enforcement, and an
`actual_runs` field so every reserved dimension reconciles completely.

Run-attempt completion/retry/recovery is now stored in the new append-only
`graphql_orm_ai_run_attempt_outcomes` table, uniquely keyed by `attempt_id`.
The existing append-only claim row remains immutable. Egress event IDs are now
caller-supplied exact `AiEgressDecisionId` values rather than unrelated
generated UUIDs.

The legacy optional completion columns on the pre-release attempt-claim table
remain physically present for non-destructive migration compatibility, but new
workers leave them null. The separate outcome table is the source of truth;
do not disable append-only enforcement to populate the legacy columns.

The `0.5.0` pre-release counter and reservation shapes cannot safely infer
principal kind or a stable interval key. Before applying this migration in an
early test deployment, stop workers and provider starts, classify every
in-flight call, preserve required audit/usage facts, and remove the old active
counter/reservation rows through the owning pre-release service. Do not invent
bindings or run manual SQL. Recreate disposable environments when that safe
service path is unavailable. Keep the runtime start gate closed until schema
validation and reconciliation report module `0.6.0` ready.

### Rust API and behavior changes

- `AiBudgetService::reconcile` returns `AiBudgetReconciliationResult` with
  committed, released, and still-held amounts.
- `AiError::BudgetDenied` reports missing/exhausted applicable capacity.
- `AiBudgetReservation` and `AiBudgetReconciliationResult` are no longer Serde
  deserializable. Obtain reservations from `AiBudgetService`; do not reconstruct
  proof-bearing values from persisted or client-controlled JSON.
- `OrmAiBudgetService` requires validated deployment-owned
  `AiBudgetServiceLimits` and a trusted `agql-auth::Clock`.
- A request now requires exactly one run unit, a fresh `ResolvedPrincipal`, a
  current running lease/attempt/fencing generation, an active persisted
  session with matching owner/tenant/exact scope, an expiry no later than the
  lease, and at least one applicable policy.
- Ordinary reconciliation may move an uncertain reservation to committed when
  authoritative actual usage arrives, but cannot optimistically release it.
- Orchestration must persist `MarkUncertain` immediately before handing the
  authorized reservation proof to provider transport. `ReleaseUnused` is only
  available while the durable reservation is still `Reserved`.
- `OrmAiRunService` and `AiRunServiceLimits` now own queue claims, heartbeats,
  retries, completion, and expired-lease recovery. Callers must replace the
  lease value after every successful fenced write; an older row-version proof
  is deliberately rejected.
- `AiProviderCallExecutor` requires a durable `AiEgressDecisionAudit`, budget
  service, `AiProviderUsageAccounting`, trusted clock, and bounded
  `AiProviderCallLimits`. Accounting implementations must resolve the exact
  `pricing_policy_version`, return provider-observed input/output tokens and
  one run exactly, and authoritatively compute cost/tool/image units. It
  supports one security-ordered provider turn. Tool-free construction remains
  the default; the later `0.7.0` section documents the separately gated
  read-only application-tool path.
- A successful provider result must be passed to
  `OrmAiProviderOutputService::persist` before terminal completion. Use the
  renewed lease returned by that service for `OrmAiRunService::finish`.
- `AiProviderCallResult` is bound to session/run/attempt/generation/provider/
  model and is not a transferable authorization proof.

This release adds no GraphQL budget configuration fields yet. Existing host
GraphQL SDL is unchanged, so no client document regeneration is needed for
this worker/provider slice. Hosts that previously implemented the budget trait
must update the reconciliation return type and preserve the same atomic,
fenced, idempotent semantics. Existing pre-release run claims have no outcome
fact to backfill unless an authoritative final state is known; never infer a
provider outcome. Keep ambiguous active work closed for recovery review.

## Unreleased: schema module 0.4.0 to 0.5.0

Apply the dependency-owned `AiSchemaModule` through the normal
`graphql-orm` schema manager using a new managed migration version. Do not copy
SQL or create AI tables manually.

The additive schema change creates:

- `graphql_orm_ai_budget_counters`
- `graphql_orm_ai_budget_reservations`

It also adds exact target/schema/document/projection/disclosure, principal/
delegation, resource precondition, policy/auth-state, canonical preview, and
one-shot consumption columns to `graphql_orm_ai_approvals`.

No existing conversational content needs rewriting. Existing pre-release
approval rows cannot safely manufacture the new bindings: expire/revoke them
during restore/startup reconciliation and require a fresh approval. Existing
unaccounted provider work must complete or be classified as uncertain before
enabling hard budgets.

Back up a disposable environment before rehearsing the migration. Runtime
workers, subscriptions, webhooks, and schedules remain closed until managed
schema validation and restore reconciliation report module `0.5.0` ready.

### Rust API changes

- `ProviderRequestContext::new` requires an `AuthorizedBudgetReservation`.
- `AiRuntimeBuilder` requires `graphql_targets(...)`.
- `GraphqlRequestContextFactory::build` receives the validated
  `GraphqlExecutionTarget`.
- `ToolGraphqlRequest` carries an exact `GraphqlOperationContract`.
- `GraphqlInvocationContext` carries explicit causation and optional safe
  delegation references plus the exact application scope.
- Application GraphQL tools use
  `AiToolCatalog::register_with_disclosure`; `register` is reserved for
  internal proposal-staging tools.
- `AiRuntimeBuilder` requires `tool_authorization_policy(...)` so current
  principal/scope/descriptor/arguments are authorized on every call.
- `AiRuntime::execute_tool` requires the registered `AiToolId` and returns an
  `AiToolExecutionResult` after argument, output-limit, and disclosure checks.
- Tool argument schemas must explicitly declare JSON Schema 2020-12.

These are deliberate pre-1.0 breaking changes. Update host construction and
mock fixtures together; do not create permissive placeholder targets,
disclosure schemas, or budget grants.

### Provider error classification

The OpenAI adapter now maps HTTP 401 to `ProviderError::CredentialUnavailable`
instead of `ProviderError::Rejected`. Hosts matching public error categories
should handle the credential category as a redacted configuration/rotation
failure. No data migration is required.

### GraphQL naming

The default SDL remains async-graphql camelCase. Hosts requiring PascalCase
enable:

```toml
graphql-orm-ai = {
  version = "0.1.0",
  features = ["sqlite", "graphql-case-pascal"]
}
```

This changes resolver, argument, input, output, subscription, and generated ORM
field names as one compile-time schema contract. There are no lowercase aliases.
Regenerate client documents and compare SDL before rollout. No database
migration is caused solely by the naming feature.

## Initial adoption

New deployments compose `AiSchemaModule`, apply its managed schema, configure
content protection and immutable deployment boundaries, and keep the runtime
start gate closed until readiness succeeds. PostgreSQL/MSSQL rehearsal must use
a disposable Docker-owned database; never point migration commands at a live
machine database.

### Retained native static offering changes

Hosts that change an originally bound static subset between native turns must
use the same `AiCapabilityDeliveryTurn`, prepare and price the owning original
task context, and register the exact provider-session deletion adapter with
`with_static_offering_reset_deletion_service`. Installed Codex 0.159.1 requires
confirmed cleanup and a fresh thread to advertise the changed definitions.
Existing fixed offerings retain their prior path. The optional
`replan_unstarted_static_offering` callback defaults to no retry and cannot
change the original provider/model/selection, scope, rules or source proof.
Retain every non-image field from `original_budget_request()` when building its
strictly smaller image quote, and reuse `continuation()` with its already
attached prepared context. The SDK verifies the exact confirmed unstarted
cleanup again before this callback; an error category alone is insufficient.
A host may offer ordinary semantic tools at zero image quota; no retained
screenshot or completed native effect is replayed to manufacture capacity.

## graphql-orm-ai 0.140.0

Test infrastructure only: no API or data migration required. Owned PostgreSQL tests pull digest-pinned images.
