---
title: "Changelog"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-22
review_by: 2027-06-17
supersedes: []
---

# Changelog

## Unreleased - 0.435.0

- **Fixed (#1707)** a refused resume no longer ends a retained conversation when
  the provider never used the session. Claude Code, Codex app-server and Grok
  ACP [keep the session](docs/local-harness.md#refusals-that-keep-a-retained-session)
  when no process slot is free, when the owner already has its processes, or
  when another turn holds the Claude Code session. Every other refusal and
  failure still requires cleanup.
- **Fixed (#1707)** such a refusal by Codex app-server or Grok ACP now releases
  its budget reservation. It was held as uncertain, although nothing had started.
- **Added (#1707)** `ProviderError::RetainedSessionUnused` with
  `AiProviderUnusedSessionReason`, by which a provider states this, and the
  default-deny `AiProviderSessionService::release_unused_claim`. Existing
  providers and session services keep their behavior.

## Unreleased - 0.434.0

- **Changed, Security (#184)** the session, run, message and attachment
  summaries now apply the tenant rule approval summaries already had. A caller
  with a tenant claim sees only rows whose session names exactly that tenant,
  on every generated read path and in `Changed` events, whatever the host's
  `AiAccessPolicy` allows. Rows of another tenant or without a tenant are
  absent. Callers without a tenant claim are unaffected. See
  [tenant isolation](docs/policy-safe-projections.md#tenant-isolation) and the
  [migration guide](MIGRATION.md#04330-to-04340-tenant-isolation-in-every-summary-184).

## Unreleased - 0.433.0

- **Fixed (#1240)** the Antigravity adapter's own check for approval and pause
  replies. It looked for a status the runtime never sends, so it never matched.
  No such reply reached a model: the runtime already refused each one, because
  this adapter retains no provider session. The adapter now recognizes these
  replies by their shared kind, whatever their status, and ends the turn itself.
  Application results that contain similar text are delivered.
- **Changed (#1240)** Antigravity configuration updates during a turn. An update
  that names the pinned model and has any other field, known or not, now ends
  the turn. Before, a field such as `isolation` was ignored.
- **Changed (#1708)** Grok reports of the session's settings during a prompt.
  Only an exact repeat of the registered model and reasoning effort continues
  the turn. Any other option or field and every mode change end it. Before,
  only the model and effort were checked.
- **Fixed (#1709)** the release of the Antigravity OS-user lease. The lock file
  was only closed, so a child process that another thread was starting could
  keep it locked for a moment. The next turn for that user could then fail with
  `RateLimited`. The lease now unlocks the file when it ends, still after the
  child has been stopped and reaped.
- **Tests (#1240)** cover Antigravity refusal of sampling, permission, file and
  terminal requests, background work, compaction, and session, model and
  configuration mismatches. Production admission remains closed
  (`REVIEWED_OFFICIAL_RELEASES` is empty).
- **Tests (#184)** assert the exact columns of the session, run, message,
  attachment and approval summaries on every generated surface.
- **Tests (#1657)** cover usage summaries for a caller without a tenant and for a
  host policy that denies fields. The projection plan is complete. A tool-call
  summary is deferred until a consumer identifies a lifecycle read the existing
  summaries cannot answer.

## Unreleased - 0.432.0

- **Added (#1239)** opt-in [retained Claude Code sessions](docs/local-harness.md#claude-code-retained-sessions).
  `with_retained_sessions` creates a session with `--session-id` and continues
  it with `--resume`, each in its own working directory. A resume is refused on
  any mismatch of registration, storage, account, principal or run. Run-scoped
  registrations keep their identity, arguments and behavior.
- **Added (#1239)** approval park and resume for retained Claude Code sessions
  through `OrmAiApprovalService`. The resumed process receives only the approved
  outcome, and no tool call is repeated.
- **Added (#1239)** `AiClaudeCodeDeletionService`, which deletes the files of
  one retained session and proves their absence without starting `claude`. Its
  cost grows with the number of names in the storage, but there is no limit.
- **Added (#1239)** `AiClaudeCodeSessionLaunch::environment` and the factory
  declaration `applies_session_environment`. Retained launches keep their home,
  cache and temporary files where deletion covers them, and stay disabled until
  the factory declares that it sets these variables.
- **Added (#1239)** `AiClaudeCodeProvider::excluded_session_ids`, so a local
  transcript scan does not count this provider's turns twice.

## Unreleased - 0.431.1

- **Added (#1240)** verified descriptor-based launch and spawn cancellation
  fencing for Antigravity ACP. Executable verification now retains an
  `O_NOFOLLOW | O_CLOEXEC` descriptor (`fd >= 3`) with inode metadata checks
  (`dev`, `ino`, length, mode, owner, `ctime`, `mtime`), runs both `--version`
  probing and ACP child launch from `/proc/self/fd/<fd>` after checking
  `PROC_SUPER_MAGIC` on Linux (requiring mounted `procfs`; macOS `ST_RDONLY`
  mount check is source-reviewed only and not yet compiled/tested on macOS),
  fences queued/in-flight/post-transfer spawn cancellation under the OS-user
  lease, and transfers the child into `ChildGuard` with the provider's
  `turn_timeout` frame deadline. Production admission remains closed
  (`REVIEWED_OFFICIAL_RELEASES` is empty).

## Unreleased - 0.431.0

- **Added (#1657)** an optional list of settled usage timestamps and counts.
  Hosts can authorize personal or whole-scope reads. Both require current
  access to the bound scope and each included session.

## Unreleased - 0.430.3

- **Tests (#1239)** cover Claude Code assistant frames arriving between
  streamed text blocks. The tests check that the adapter emits text once,
  counts one usage total per message and refuses incomplete or inconsistent
  results.

## Unreleased - 0.430.2

- **Added (#1240)** a private guard for transferring an Antigravity child
  and its three pipes to the stdio transport. Setup failure, cancellation
  and disconnect trigger synchronous cleanup under the OS-user lease.
  Production admission remains closed.

## Unreleased - 0.430.1

- **Tests (#1686)** run harness quota queries under both camelCase and
  PascalCase. The Antigravity test checks the resolver error codes and the
  Codex results returned by mixed and pooled queries.

## Unreleased - 0.430.0

- **Added (#1657)** independent opt-ins for scope-wide budget ceilings and
  provider availability. The [administrative lists](docs/policy-safe-projections.md#administrative-lists)
  require an exact host-bound scope and separate read permissions. Both
  honor host restrictions on the underlying configuration records. Provider
  policy validation covers the full bounded list before client filtering.

## Unreleased - 0.429.3

- **Added (#1240)** a private Antigravity transport that bounds each line
  before growing its buffer and preserves partial input across cancellation.
  Interrupted writes, malformed framing and stderr floods stop the child.
  Production admission remains closed.

## Unreleased - 0.429.2

- **Fixed (#1240)** the private Antigravity launch verifier. Both image hashes
  and the version check run off the async executor. One five-second deadline
  covers observed process exit and stdout EOF, including inherited pipes.
  Cancellation prevents queued probes from starting. Cleanup checks child
  ownership before signalling and requires exclusive reaping by the launcher.
  The reviewed release allowlist remains empty.

## Unreleased - 0.429.1

- **Tests (#1239)** cover reconciliation of streamed Claude Code broker tool
  blocks with final assistant messages, including mismatched or missing blocks.
- **Tests (#184)** check direct and propagated approval events in a composed
  schema when access is revoked between commit and delivery.

## Unreleased - 0.429.0

- **Added (#1239)** an opt-in, instance-bound quota observer on
  `AiClaudeCodeWireProcess`. A full or closed channel drops the observation
  without changing provider events, usage accounting, or turn completion.
  See the [migration guide](MIGRATION.md#04280-to-04290-claude-code-quota-observations-1239).

## Unreleased - 0.428.0

- **Added (#184)** opt-in `Changed` subscriptions for all five read-only
  summaries. Committed AI writes notify the matching projection and selected
  parents. Use `AiProjectionPolicyConfig::new` to construct the policy.
  The subscription builder stores the resolver in a private guarded handle.
  Delivery rechecks the current principal and visibility of both
  source and target. Where sets share a backend, identified propagation
  requires both projections on the same handle. [Review the policy and SDL changes](MIGRATION.md#04270-to-04280-projection-subscriptions-184).
  The AI schema module remains at `0.95.0`.

## Unreleased - 0.427.0

- **Added (#184)** owner-only `AiApprovalSummary` lifecycle reads and the
  `AiSessionSummary.approvals` relation. Configure both read authorities with
  `AiProjectionPolicy::install_with` and `AiProjectionPolicyConfig`.
  The existing installer keeps approval reads closed.
- The [projection tests](docs/policy-safe-projections.md#tests) now cover
  SQLite, PostgreSQL and SQL Server. The schema module stays at `0.95.0`.
  See the [migration guide](MIGRATION.md#04260-to-04270-approval-summaries-184).

## Unreleased - 0.426.0

**Action needed** only for callers invoking harness quota pooling, quota
updates, or GraphQL quota queries against `AiHarnessDriverKind::ANTIGRAVITY`
(now hard-refused even when `provider-antigravity-acp` is disabled). Strictly
additive persistence (`AI_SCHEMA_MODULE_VERSION` remains `"0.95.0"`, no data
migration); adds direct Unix `libc` and `rustix` (`process`) dependencies
(already present in the transitive workspace graph) for atomic
`O_NOFOLLOW | O_NONBLOCK` lock-file opens and effective-UID (`geteuid`)
verification across Linux and macOS. See the
[migration guide](MIGRATION.md#04250-to-04260-antigravity-acp-provider-slice-a-and-control-plane-restrictions-1240).

- **Added (#1240, Slice A): opt-in `provider-antigravity-acp` interactive ACP provider.**
  Adds `AiAntigravityAcpProvider`, `AiAntigravityAcpRegistration` (with
  mandatory `os_lock_dir` and deterministic user-derived `os_lock_path` included
  in the registration fingerprint), `AiAntigravityAcpExecutionMode` (`BrokerOnly`),
  `AiAntigravityAcpPlatform`, `AiAntigravityAcpReleaseManifestEntry`,
  `AiAntigravityAcpUsage`, `AiAntigravityInteractiveAuthorizer`,
  `AiAntigravityInteractiveGrant` (non-`Clone` one-shot grant publicly
  pre-issuable via `new` and `for_run_lease` from `UserSession` principal,
  `AiScope`, session/run/attempt, adapter, canonical input digest, and borrowed
  live `&AiAntigravityUiSessionHandle`),
  `AiAntigravityInteractiveGrantRequest`, `AiAntigravityInteractiveGrantService`,
  `AiAntigravityUiSessionHandle` (non-`Clone` host handle whose `Drop`
  automatically revokes grants and synchronously terminates bound processes),
  `AiAntigravityUiSessionObserver` (read-only internal/observer handle), and
  `AI_ANTIGRAVITY_ACP_PROFILE_ID` (`"acp:antigravity"`). Registers
  profile-bound at `local_harness:acp:antigravity` alongside Codex, Grok ACP,
  and Claude Code.
- **Refactored & Hardened (#1240): shared internal `providers/acp` primitives.**
  Extracts `FencedTransport`, `PoisonUnlessComplete`, bounded wire framing,
  literal non-command prompt encoding, strict duplicate-key rejecting JSON
  parsing, and sealed `AcpHarnessProfile` under private `providers/acp`
  (compiled under `any(feature = "provider-grok-acp", feature = "provider-antigravity-acp")`)
  while preserving `AiGrokAcpWireTransport` and all existing Grok ACP public
  APIs. Hardening note: Grok's `FencedTransport::write_frame` now also poisons
  the write fence if a normal (non-resolved) frame write errors or is dropped
  after polling, preventing any subsequent frame (including `session/cancel`)
  from trailing a partial write (no host action required).
- **Security (#1240): closed Slice A production allowlist, interactive-only
  grants, mandatory cross-process OS-user leasing, `BrokerOnly` isolation, and
  always-on Antigravity quota blocks.**
  Keeps `REVIEWED_OFFICIAL_RELEASES` empty in Slice A (production launch fails
  closed with `AiProviderLaunchRefusal::VersionUnsupported`), enforces closed
  request validation (`ModelRequest::validate`, `conservative_egress_bytes()`,
  no `instructions`/`output_schema`/`StatelessReplay`/`reasoning_summary`),
  hash-before-probe official binary validation with effective-UID (`geteuid`)
  owner checks on Linux and macOS, `env_clear()` minimal environment,
  `oauth-personal` only, exact 3-tool canonical Fixed Broker surface with
  exact closed-field `tool_call`/`tool_call_update` allowlists at all three
  JSON levels (outer notification envelope, `params`, and nested `update`),
  unambiguous broker JSON-RPC ID correlation (rejecting cross-type numeric vs
  string ID collisions before responder invocation and recording only valid
  executed calls), and non-`Clone` atomic one-shot human interactive
  authorization grants bound to `UserSession` principal and `AiScope`.
  All `AiAntigravityAcpProvider` and `AiAntigravityInteractiveGrantService`
  instances share a process-wide ledger. Invoking the launcher consumes
  the binding even if startup fails before a prompt is sent. At `4,096`
  reserved or consumed bindings, the ledger rejects new bindings without
  expiring or evicting consumed keys. `OrmAiRunService` lease advancement
  prevents reuse of old claims across process restarts. The provider also enforces
  race-free UI disconnect and host-handle-drop revocation/termination,
  mandatory cross-process `O_NOFOLLOW` exclusive OS-user `flock` leasing under
  non-world-writable parents (requiring all host processes for an isolated OS
  user to share the same canonical `os_lock_dir` and inode namespace),
  synchronous process termination before lease release (even without a Tokio
  runtime), pre-prompt admission recheck, strict duplicate-key JSON parsing,
  3-tier tolerance, and checked once-only usage attribution. Always-on
  control-plane code now hard-refuses `antigravity` in `pool_harness_quotas`
  (including empty and 1-element inputs), `apply_quota_update`,
  `resolve_quota_after_probe`, `AiHarnessQuotaSnapshot::validate` (forged
  windows/fingerprints/ProbeFailed), and GraphQL `aiHarnessPooledQuota` /
  `aiHarnessQuotas` / `aiHarnessQuota` before service lookup while preserving
  other drivers.
- **CI (#1240):** Extends `scripts/check-ai-provider-lanes.sh` and
  `.github/workflows/ci.yml` with standalone `provider-antigravity-acp` and a
  4-harness coexistence sub-lane
  (`sqlite,provider-codex-app-server,provider-grok-acp,provider-claude-code,provider-antigravity-acp`).

## Unreleased - 0.425.0

**No action.** Strictly additive opt-in provider feature (`provider-claude-code`);
no breaking Rust API, GraphQL SDL, or persistence change
(`AI_SCHEMA_MODULE_VERSION` remains `"0.95.0"`), and no new third-party
dependencies. See the
[migration guide](MIGRATION.md#04241-to-04250-claude-code-local-harness-provider-slice-a-1239).

- **Added (#1239, Slice A): opt-in `provider-claude-code` local harness adapter.**
  Adds `AiClaudeCodeProvider`, `AiClaudeCodeRegistration`,
  `AiClaudeCodeLaunchProfile`, `AiClaudeCodeSupportedVersions`,
  `AiClaudeCodeVersionReadiness`, `AiClaudeCodeVersionObservation`,
  `AiClaudeCodeProcessFactory`, `AiClaudeCodeRunProcess`,
  `AiClaudeCodeLaunchedProcess`, `AiClaudeCodePromptInput`,
  `AiClaudeCodeWireProcess`, `AiClaudeCodeWireTransport`,
  `AiClaudeCodeSdkBroker`, `AiClaudeCodeSdkInbound`, and `AiClaudeCodeUsage`.
  Registers profile-bound under `ProviderKind::LocalHarness` so it coexists
  side-by-side with `AiCodexAppServerProvider` and `AiGrokAcpProvider` in one
  `AiRuntime`.
- **Security (#1239): external credential custody, hardened argv/env denylists,
  init attestation, 3-tier tolerance, and write-fence poisoning.**
  `AiClaudeCodeLaunchProfile` owns the canonical `BrokerOnly` run-scoped argv
  (`--no-session-persistence`, verified against `claude --help` on
  `2.1.351 (Claude Code)`) and refuses `--bare`, permission bypasses, plugins,
  hooks, fallback models, worktrees, IDE/Chrome, remote/cloud flags, and
  billing/endpoint environment variables (`ANTHROPIC_API_KEY`,
  `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`,
  `CLAUDE_CODE_USE_{BEDROCK,VERTEX,FOUNDRY}`, `CLAUDE_CODE_OAUTH_TOKEN`,
  `CLAUDE_CODE_SIMPLE`, and `*_PROXY` unless explicitly opted in). The crate
  never reads or copies credentials in `CLAUDE_CONFIG_DIR`, redacts sensitive
  registration/launch/version fields in `Debug`, attests `system/init` and
  `initialize`, enforces 3-tier tolerance and hard refusals (`can_use_tool`,
  `hook_callback`, non-broker `tool_use`, `compact_boundary`, unknown
  subtypes/counters, and foreign `result.modelUsage` models), drops raw
  thinking, and poisons `FencedTransport` (refusing even `interrupt`) after a
  dropped or expired resolved entity-reference write.
- **Added (#1239, D3(a)): additive per-dispatch usage-details channel.**
  Records `cache_write_input_tokens`, `harness_kind = "claude_code"`, and
  optional `provider_instance_id` atomically via
  `AiBudgetService::reconcile_with_usage_details` without changing
  `ProviderEvent::Usage` or `AI_SCHEMA_MODULE_VERSION`.
- **CI (#1239):** Adds `provider-claude-code` and the multi-harness coexistence
  sub-lane (`sqlite,provider-codex-app-server,provider-grok-acp,provider-claude-code`,
  filtered to `adapter_identity`) to `scripts/check-ai-provider-lanes.sh`.

## Unreleased - 0.424.1

**No action.** Behavioral and policy-forwarding fixes only; no public Rust API
break, schema, stored-data, or GraphQL SDL change (`AI_SCHEMA_MODULE_VERSION`
remains `"0.95.0"`). Requires `graphql-orm` 0.337.0. See the
[migration guide](MIGRATION.md#04240-to-04241-principal-outage-handling-and-forwarded-row-policy-hooks-1640-248-255).

- **Fixed (#1640): preserve current-principal outages through tool admission.**
  `AuthenticatedToolBridge` now maps explicit transient identity-service
  dependency outages (`AuthServiceUnavailable`, `Store`) and timed
  rate-limit/abuse-control backoffs (`AuthThrottled`, `AuthLocked`) from
  `CurrentPrincipalResolver` to `ToolExecutionError::AuthorityUnavailable`
  instead of `ToolExecutionError::Reauthorization` across tool execution,
  preauthorization (`preauthorize_tool`, `preauthorize_prepared_mutation`,
  `preauthorize_query_capability`), and approved execution
  (`execute_approved_tool`, `execute_approved_prepared_mutation`). Without
  durable provenance, callers receive `AiError::ToolAuthorityUnavailable`
  (`AI_TOOL_AUTHORITY_UNAVAILABLE`) and the retryable `temporarily_unavailable`
  failure code; with durable provenance, the exact attempt is attested as
  `ToolPreExecutionRejectionReason::TemporarilyUnavailable`
  (`not_started_temporarily_unavailable`) with zero policy, context-factory, or
  executor calls and no mutation replay.
- **Security (#1640): preserve denials for refusals, expiry, and changed
  bindings.** Genuine refusals (`Forbidden`, `Unauthenticated`, `TokenRevoked`,
  `ApiTokenRevoked`, `UserDisabled`, `InvalidAccessToken`), expired references
  (checked before calling the host resolver as well as on completion), stale
  resolved principals, delegated/narrowed stored references, and changed
  bindings remain denials (`ToolExecutionError::Reauthorization` /
  `AiError::ReauthorizationFailed` or `AuthenticationRequired` with provenance,
  and `AiError::Forbidden` for mismatched approval bindings), even during an
  identity-service outage. The pre-resolver and on-error reference expiry
  enforcement and injected-clock principal expiry checks in
  `AiCurrentPrincipalResolver` also apply to durable callers.
- **Fixed (graphql-orm #248): `AiProjectionPolicy` forwards
  `RowPolicy::relation_read_predicate`.** For relations between host entities
  the hook is forwarded unchanged to the wrapped host row policy so a host's
  relation-scoped `ReadPredicate` narrowing works with `AiProjectionPolicy`
  installed. Any relation scope whose parent or target is one of the four AI
  projections verifies policy wiring and returns `Ok(None)` without invoking
  the wrapped host policy, keeping the projection's own `read_visibility` and
  `can_read_row` authoritative.
- **Fixed (graphql-orm #255): `AiProjectionPolicy` forwards
  `RowPolicy::can_read_relation_transition`.** For host entities the decision
  is now forwarded unchanged to the wrapped host row policy, so a host's
  opt-in to former-parent invalidations is no longer shadowed by the trait's
  default denial. A transition whose source or target is one of the four AI
  projections is denied; the projections generate no `Changed` subscription.

## Unreleased - 0.424.0

**No action.** Additive public Rust API and opt-in GraphQL types only; no
schema, stored-data, or existing GraphQL SDL change
(`AI_SCHEMA_MODULE_VERSION` remains `"0.95.0"`). Requires
`graphql-orm-ai-tool-profiles` 0.54.0. See the migration guide for
[retryable authority outages (#1631)](MIGRATION.md#04231-to-04240-retryable-authority-outages-1631)
and
[policy-safe read-only projections (#184)](MIGRATION.md#04231-to-04240-policy-safe-read-only-projections-184).

- **Added (#1631): retryable authority outages.**
  `ToolExecutionError::AuthorityUnavailable` from request-context construction
  or `AiRemoteGraphqlAuthorityIssuer` now maps to
  `AiError::ToolAuthorityUnavailable` (`AI_TOOL_AUTHORITY_UNAVAILABLE`) and the
  retryable `temporarily_unavailable` application-tool failure, never to
  `AiError::Forbidden`, `authorization_denied`, or the generic
  `AiError::ToolExecutionFailed`. With durable provenance, the exact attempt is
  attested as `not_started_temporarily_unavailable`, as before for other
  pre-executor outages; a generated automatic mutation, which has no such
  provenance, still ends recovery-required.
- **Security (#1631): no replay after transport.** The authenticated bridge
  treats `AuthorityUnavailable` returned by an executor or transport for a
  mutation as an ordinary uncertain `ToolExecutionError::Execution`, so
  mutation recovery fences and the one-shot transport claim are unchanged.
  Durable automatic and approved mutations still close as recovery-required.
- **Documented (#1631):** `AiRemoteGraphqlAuthorityIssuer` returns
  `AuthorityUnavailable` for no answer and `Authorization` only for a
  completed refusal.
- **Added (#184): policy-safe read-only projections for host schemas.**
  `AiSessionSummary`, `AiRunSummary`, `AiMessageSummary` and
  `AiAttachmentSummary` are generated entities over the existing AI session,
  run, message and attachment tables that a host can list in its own
  `schema_roots!`. Each maps only an explicit allowlist of safe columns, with
  owner, tenant and deletion columns as `private` row-policy inputs, and
  generates no mutations, no `Changed` subscription and no backup descriptor.
  Relations: session to runs, messages and attachments; run to session and
  messages; message to session, run and attachments; attachment to session and
  message. The persistence records stay crate-private and are not part of the
  change; the projections are not part of `AiSchemaModule`.
- **Added (#184): `AiProjectionPolicy`.** A wrapper installed as both the
  entity and the row policy around the host's own. For the projections it
  admits only reads by an authenticated, non-delegated principal on generated
  query roots and relations, returns an SQL ownership prefilter (sessions
  owned by the caller, live and visible; children of such sessions), and per
  row re-checks ownership and the host `AiAccessPolicy` for the session and its
  scope. Every other decision is forwarded to the host policy with its
  authority. `AiProjectionPolicy::install` fills both slots in one call.
  Missing providers, either half installed alone,
  `AuthorizationMode::LegacyPermissive` or a missing `AuthorizedScanConfig`
  fail closed with `AUTHORIZATION_MISCONFIGURED`. The projections can also
  form their own `external_read_only` root set beside a `managed` host set on
  the same backend in `compose_schema_roots!` (graphql-orm 0.335.0). See
  [policy-safe AI projections](docs/policy-safe-projections.md).

## Unreleased - 0.423.1

**No action.** No schema, stored-data, GraphQL, or Rust API change
(`AI_SCHEMA_MODULE_VERSION` remains `"0.95.0"`). See the
[migration guide](MIGRATION.md#04230-to-04231-harness-tolerance-and-retained-turn-adapter-lookup-follow-ups-1615).

- **Fixed (#1615): known JSON Lines events refuse any `"id"` key uniformly.**
  `known_event` now rejects any `"id"` field (including `"id": null`) on known
  JSON Lines events, matching `drop_unknown_event`, Codex (`_id: Absent`), and
  Grok (`value.get("id").is_some()`).
- **Fixed (#1615): harness tolerance catches additional discriminator outcomes
  and versioned discriminator keys.** `harness_tolerance` now refuses
  `finishReason: "content_filter"`, `status: "rate_limited"`,
  `status: "ratelimited"`, `severity: "fatal"`, `filters`, and versioned
  discriminator keys such as `statusV2: "failed"` (stripping trailing
  version/digit tokens consistently with binding keys), while keeping benign
  fields such as `finishReason: "length"`, `mimeType: "text/plain"`, and
  `status: "thinking"` accepted. Unknown field or notification names containing
  `filter`, `filters`, `limited`, or `fatal` (such as `filterName`,
  `activeFilter`, `isLimited`, `rateLimited`, `fatal`, or `ui/filter`) are now
  refused by the heuristic whereas `0.423.0` accepted them.
- **Fixed (#1615): retained-session turns fail pre-transport for unregistered
  adapters.** `prepare_retained_provider_turn` now records
  `ProviderError::UnknownAdapter` and returns
  `AiError::PreTransportProviderFailed` before session creation or binding when
  no adapter is registered for the turn's kind and profile (matching stateless
  turns), so coordinators classify the failure as not-started/retryable instead
  of uncertain (`RecoveryRequired`).

## Unreleased - 0.423.0 (breaking release)

**Action needed** for hosts with their own `AiProvider`, with direct calls to the
provider methods of `AiRuntime`, or with a `match` on the Codex-named variants of
`ProviderError`. This release adds no schema, stored-data or GraphQL change to
0.421.0; a host coming from 0.419.0 also follows 0.420.0 and 0.421.0 below, which
include AI schema module `0.95.0`. See the
[migration guide](MIGRATION.md#04210-to-04230-provider-adapters-by-identity-and-neutral-provider-errors-1036).

- **Breaking (Rust, #1036): provider adapters have an identity.** A runtime kept
  one adapter per `ProviderKind`, so it could hold only one local harness. It now
  keeps them by `ProviderAdapterId`: the kind and, for an adapter that serves one
  provider profile, the ID of that profile. Codex, Grok and other harnesses can be
  registered together. `AiProvider::adapter_id` replaces `provider_kind`, and the
  provider methods of `AiRuntime` take the identity.
- **Added (#1036): exact routing.** A call goes to the one adapter that serves the
  provider kind and profile ID of its egress manifest, and a retained session to
  the one of its descriptor. An unknown profile is refused with
  `ProviderError::UnknownAdapter` before anything is reserved or sent. Ambiguous
  registrations are refused. There is no fallback to another adapter.
  `AiRuntimeBuilder::execution_route` maps a session routing name to an adapter;
  `AiRuntime::{provider_adapters, provider_adapter,
  provider_adapter_for_selection}` show the result. With several adapters of one
  kind, a turn must go to the adapter that its run selected: the executor reads
  the selection with `with_context_compaction_selection_reader` and refuses a
  mismatch, or a missing reader, as not started, before a budget is reserved or
  a retained session is created.
- **Added (#1036):** `AiProviderSessionDeletionRouter` sends each session deletion
  to the adapter that owns the session.
  `AiLocalHarnessProvider::with_provider_profile` binds a JSON Lines harness to one
  profile, and `MockProvider::with_adapter_id` does so for tests.
- **Breaking (Rust, #1036): provider errors are provider-neutral.**
  `AiCodexBoundTurnRejection` is `AiProviderBoundTurnRejection`,
  `AiCodexRetainedTurnRejection` is `AiProviderRetainedTurnRejection`, and
  `ProviderError::CodexVersionRefused` is `ProviderError::LaunchRefused` with the
  new `AiProviderLaunchRefusal`, which exists without the Codex feature too. Their
  diagnostic codes changed their prefix. Codes in stored rows and over GraphQL are
  unchanged.
- **Changed (#1036): harness updates end fewer turns.** The Codex, Grok and JSON
  Lines adapters drop unknown fields and notifications that are informational by
  name. Unknown requests, and everything that could report an effect, a permission
  or approval, a tool, model output, another destination or model, accounting, an
  outcome, or a reference to another session, conversation or object, are refused
  as before. Names are compared token by token, values only under discriminator
  keys. Unknown token counters are refused, and unknown fields of known JSON Lines
  events now follow the rule. Grok refuses an unknown notification that names a
  session during a call that has no session to compare it with. Dropped content is in no event, error, log or row. See
  [the rule](docs/local-harness.md#unknown-protocol-content).

## Unreleased - 0.421.0

**Action needed:** apply AI schema module `0.95.0`, which adds one nullable
column to `graphql_orm_ai_runs`. No GraphQL or Rust API change. See the
[migration guide](MIGRATION.md#04200-to-04210-answers-recorded-on-the-run-row-1606).

- **Fixed (#1606): `retryAiRun` no longer repeats an answer that a handle
  cannot see.** A run that stored its assistant answer and then stopped before
  it completed could be retried through a handle that hides message and
  checkpoint rows (an ORM row policy, active PostgreSQL row-level security), and
  the new run asked the provider again and stored a second answer. The
  transaction that stores the answer now records it on the run row
  (`assistant_output_generation`), and the retry decision, the `admission` of
  terminal events (`run_failed`, `run_cancelled` and `run_recovery_required`),
  and owner cancellation read it there: such a run is refused
  as already answered, and cannot be cancelled, through every handle. Runs
  without the record (answered before the upgrade) keep the earlier rule.

## Unreleased - 0.420.0

No schema, GraphQL or breaking Rust API change. See the
[migration guide](MIGRATION.md#04190-to-04200-retry-evidence-and-parked-ordinary-approvals-1586-1600-1601).

- **Fixed (#1600): `retryAiRun` refuses a `recovery_required` run that may have
  changed something.** Such a run was retried when its budget reservations
  showed no provider call, even after a consequential tool call had run, and
  also when the handle's row policy hid the reservations. A `recovery_required`
  run is now retried only when its tool calls also prove that no consequential
  call ran. Budget reservations prove that no provider was asked only to a
  reader that no row can be hidden from; with a row policy, active PostgreSQL
  row-level security, or on SQL Server, a started run counts as having asked a
  provider. This also applies to the failure codes `provider_budget_denied`,
  `provider_pre_transport_failed` and the initial-plan codes, which need that
  proof.
- **Fixed (#1601): an approval of an ordinary provider turn that parked its
  provider session is used.** The worker that claimed the approved wait refused
  to reopen the turn, so the run used up its retries, closed as `failed` with
  `approval_claim_retry_exhausted`, and the approval expired unused. The claiming
  worker now reopens the turn through the parked checkpoint, uses the approval
  once, and continues on the same provider session. Lease recovery hands the
  saved result of the action to the next attempt as for other approved actions.
- **Changed (#1586): owners can retry a cancelled run that provably changed
  nothing, on every database and with filtered handles.** A cancelled run whose
  `effect_free_generation` covers its current lease generation is decided from
  that evidence, as failed runs are: retried without a consequential call,
  refused after one. The cancellation no longer records
  `owner_cancelled_effect_uncertain` for such a run. A run without current
  evidence keeps the previous rule.

## Unreleased - 0.419.0

**Action needed if** the retention worker's database handle has an ORM row
policy, or its PostgreSQL role is subject to row-level security on an AI table,
and `message_retention_seconds` is enabled. No schema, GraphQL, or breaking
Rust API change (`AI_SCHEMA_MODULE_VERSION` remains `"0.94.0"`). See the
[migration guide](MIGRATION.md#04180-to-04190-active-session-message-retention-under-row-filtering-1593).

- **Fixed (#1593): active-session message retention waits while row filtering
  cannot be excluded.** When `OrmAiSessionRetentionService` runs on a database
  handle with an ORM row policy or a PostgreSQL role subject to active
  row-level security on any AI table (`recovery_filtering_excluded` is false)—
  even when the policy hides nothing—active, archived, and pre-cutoff deleting
  sessions no longer purge expired messages without settling covering
  context-checkpoint summaries, provider-session bindings, and linked
  attachments. Eligible expired or unfinalized messages are counted in
  `messages_blocked`, every message, block, context checkpoint, and provider
  binding stays untouched, sessions with no messages or only fresh messages are
  not counted as blocked, and the pass emits the same pass-level `WARN` naming
  `orm_row_policy` or `database_row_security`.
- **Fixed (#1593): unfiltered passes repair leftover context checkpoints over
  already-purged messages.** On a dedicated unfiltered handle, active,
  archived, and pre-cutoff deleting sessions find the earliest already-purged
  message (`content_purged_at IS NOT NULL`), inspect checkpoints in descending
  `through_sequence` order (stopping after one bounded read when none cover
  the purged message), and delete up to `maximum_context_checkpoints_per_session`
  covering `AiContextCheckpointRecord` rows per pass in constant-size pages,
  reporting the deleted rows in `context_checkpoints_invalidated` (even when
  `message_retention_seconds` is later disabled) without incrementing
  `messages_blocked`, while keeping checkpoints strictly before the earliest
  purged message intact.

## Unreleased - 0.418.0

No schema, GraphQL or breaking Rust API change. See the
[migration guide](MIGRATION.md#04170-to-04180-automatic-changes-and-claimed-approvals-are-continued-1591-1592).

- **Fixed (#1591): a run continues after an automatic mutation.** With the ORM
  checkpoint service, the checkpoint that holds the result of the mutation was
  refused when it was saved. The mutation ran, and the run closed as
  `recovery_required` with `automatic_mutation_checkpoint_uncertain`. The
  checkpoint is now saved, adopted and consumed, also for a mutation with the risk
  `low_risk_write`. If the worker stops in between, another attempt continues from
  the stored result, up to the run's retry limit. The mutation never runs again.
  Session retention purges these checkpoints like the ones of approved mutations.
- **Fixed (#1592): an approval survives a worker that claimed it and did not use
  it.** When the lease of such a claim ran out, lease recovery closed the run as
  `recovery_required`, although nothing had run, and the approval was lost. The
  run now waits for a claim again, at most `maximum_run_retries` times. Then it
  closes as `failed` with `approval_claim_retry_exhausted`. The approval is still
  used at most once, each claim checks the principal and the policies again, and
  the former worker cannot use it any more. New audit action:
  `ai.run.approval_claim_released`.

## Unreleased - 0.417.0

No schema, GraphQL or breaking Rust API change. See the
[migration guide](MIGRATION.md#04160-to-04170-temporary-failures-do-not-close-waiting-work-1527).

- **Fixed (#1527): an attempt that cannot adopt its checkpoint now leaves the run
  to the next one.** Both coordinators closed a run as `recovery_required` when a
  step before the provider call failed, also when only the database or the
  identity service could not answer, or when a linked row could not be read. The
  attempt now stops without reaching the provider or a tool, and expired-lease
  recovery queues the run again, at most `maximum_run_retries` times. Then it
  closes as `checkpoint_adoption_retry_exhausted`. A refusal (a policy, a revoked
  principal, a mismatch) closes the run at once, with the same codes as before.
  Damaged stored content and a protection policy for another scope are refusals
  too; a key that is not available is not.
  The result of an automatic mutation batch is never taken over by another
  attempt: such a run still ends as `recovery_required`.
- **Fixed (#1527): a run whose linked rows stay hidden ends.** Lease recovery
  skipped such a run in every pass, forever. It now counts a pass as a retry, at
  most once in 15 minutes, and closes the run as
  `checkpoint_adoption_retry_exhausted` after the last one. Such a run cannot be
  retried by its owner. On SQL Server this includes a row that is really gone. A
  run whose session is the hidden row still cannot close; each counted pass logs
  a warning.
- **Fixed (#1527): an identity outage no longer closes a subscription wait as
  `subscription_authority_revoked`.** The principal resolver already reports an
  outage with its own `agql_auth::AuthError` values. With those, and with an
  unavailable event source, database or row, the claim lapses and the wait stays
  open. Every other resolver error still closes the wait at once. An event that
  arrived during the outage is replayed by the next claim.
- **Fixed (#1527): a subscription wait that cannot reach its own timeout ends.**
  A wait that still fails one hour after its timeout closes with its run, call
  and step as `recovery_required`. The code is `subscription_wait_overdue` and
  the audit action `ai.subscription_wait.overdue_closed`; neither says what
  failed. Before, a permanently hidden row kept such a wait open forever. A wait
  whose run or session is the hidden row still cannot close.
- **Fixed (#1527): the outcome of a subscription wait survives a lost attempt.**
  When the attempt that resumed a run stopped before it used the outcome, lease
  recovery closed the run as `lease_recovery_state_invalid`. The run is now
  queued again, and the next attempt takes the outcome over. It is still used
  only once.

## Unreleased - 0.416.0

**Action needed if** the retention worker's database handle has an ORM row
policy, or its PostgreSQL role is subject to row-level security on an AI table.
`AI_SCHEMA_MODULE_VERSION` remains `"0.94.0"` with no schema, GraphQL, or Rust
API change (requires `graphql-orm` `0.333.6`). See the
[migration guide](MIGRATION.md#04150-to-04160-session-retention-under-row-filtering-and-constant-size-paging-1568-1577).

- **Fixed (#1568): session retention never deletes, marks purged, or finalizes
  while row filtering cannot be excluded.** When `OrmAiSessionRetentionService`
  runs on a database handle with an ORM row policy or a PostgreSQL role subject
  to active row-level security on any AI table (`recovery_filtering_excluded`
  is false)—even when the policy hides nothing—deleting sessions skip proposal
  payload purges (`proposal_payload_purges_blocked`), attachment and artifact
  cleanup (`attachment_cleanups_blocked`), terminal subscription waiter
  deletion (`tool_payload_purges_blocked`), checkpoint-pointer clearing,
  append-only checkpoint deletion (`run_checkpoint_purges_blocked`), and
  finalization to `deleted`. Active sessions skip expired run-checkpoint purges
  and increment `raw_checkpoint_purges_blocked` only when candidates actually
  exist to purge. Every pass where filtering cannot be excluded emits one
  pass-level `WARN` naming `orm_row_policy` or `database_row_security`
  (including when hidden rows fail a session, report `sessions_not_ready`, or
  fail the pass with `Forbidden`).
- **Fixed (#1568): unfiltered passes repair damaged proposals and orphaned
  subscription wait adoptions for sessions still in `deleting`.** On a dedicated
  unfiltered handle, retention automatically scrubs unpurged
  `AiProposalItemRecord` rows left on a proposal already marked
  `payload_purged_at`, and settles and removes orphaned
  `AiSubscriptionWaitAdoptionRecord` rows whose parent waiter was already
  deleted by an earlier pass, only for sessions still in `deleting`.
  `docs/session-retention.md` documents 18 read-only SQL audit queries and
  follow-up guidance for leftovers on already-`deleted` sessions and any
  orphaned `graphql_orm_ai_attachment_artifacts` rows left by earlier versions.
- **Fixed (#1568): active-session and tool-graph row-filtering refinements.**
  In active sessions under row filtering, a `native_approval_candidate_missing`
  or `native_approval_abandoned` call with an unreadable candidate is skipped
  individually (still reporting `raw_payload_purges_blocked`) so unrelated
  expired tool payloads in the same session still purge; prepared native
  approval candidates are never marked `abandoned` while any linked step or
  approval of an eligible call is hidden; and leftover reconciliation never
  expires an unconsumed approval beside an inconsistent `completed`, `failed`,
  or `approval_denied` call or beside a `cancelled`/`recovery_required` call
  that does not name that approval.
- **Fixed (#1577): constant-size primary-key paging for bounded retention
  scans.** Bounded whole-session retention loops now page by primary key via
  `MutationQuery::after_primary_key` inside the transaction and chunk parent-ID
  lookups into fixed batches of 200 instead of growing `not_in` lists, so every
  configured limit up to its documented maximum loads or blocks cleanly on
  SQLite and PostgreSQL without hitting SQLite's parameter limit.

## Unreleased - 0.415.0

**Action needed:** apply AI schema module `0.94.0`, one nullable column. There is
no GraphQL or Rust API change. See the
[migration guide](MIGRATION.md#04140-to-04150-retries-of-failed-runs-that-changed-something-1576).

- **Fixed (#1576): a failed run is not retried after a call that may have changed
  something.** The owner's retry (`retryAiRun`) of a failed run looked only at
  the failure code, which describes the last turn. When an earlier turn had
  completed a mutation, or had started one whose outcome is unknown, the new run
  could apply it again. Such a retry is now refused with `retryRefusal:
  "uncertain"`, whatever the code is. The same answer is in the `run_failed`
  event. Runs that started no call, or only read-only ones, can be retried as
  before, also after a rate limit and also on SQL Server.
- **Action needed: schema migration `0.93.0` -> `0.94.0` (#1576).**
  `graphql_orm_ai_runs` gains the nullable `effect_free_generation`. The run
  records there, in the transaction that starts the call, that a call that is not
  read-only was started. Runs that started before the upgrade have no such record
  and are decided by their tool calls. On SQL Server, or when rows may be hidden,
  those calls prove nothing, so the retry of such a failed run is refused.

## Unreleased - 0.414.0

No schema, GraphQL or Rust API change. Sessions that are stuck today are settled
and purged by the next retention passes without a repair. See the
[migration guide](MIGRATION.md#04130-to-04140-work-that-a-closed-or-retried-run-left-open-1559).

- **Fixed (#1559): a retry closes what only its attempt could still use.**
  `OrmAiRunService::schedule_retry` gave up the lease but left an open tool call
  and its step open. When a later attempt succeeded, nothing closed them, and the
  deleted session was never purged. The call and step now become
  `recovery_required` in the same transaction: the outcome is unknown, so it is
  recorded neither as a success nor as certainly not run. An unused approval
  expires, an action that a native provider only prepared is abandoned, a parked
  provider session goes to cleanup, and a subscription wait whose outcome was not
  consumed closes. A prepared action left by a retry also refused every later
  write and the success of the run. A step that cannot be read does not prevent
  the retry: it is audited (`ai.run.retry.tool_step_missing`) and left to
  retention.
- **Fixed (#1559): retention settles what closed runs left open, also after a
  success.** The settlement of 0.412.0 covered deleted sessions and runs that did
  not complete. It now covers every closed run that no worker holds, which frees
  the sessions that are stuck today. It also closes the open calls of closed runs
  in active sessions, so that their payload expires. A run that is not closed
  keeps everything.
- **Fixed (#1559): active sessions settle hidden rows as deleted sessions do.**
  An approval that was hidden when its call was closed, and became visible later,
  blocked the expiry of raw payloads until the session was deleted. It now
  expires. While a step, approval or prepared action may be hidden, retention
  changes nothing and reports `raw_payload_purges_blocked`. It no longer fails
  the session when the hidden step belongs to a call that completed normally.
- **Fixed (#1559): an unused subscription wait no longer keeps its deleted
  session.** When the owner cancelled a run, a restore closed it, or it failed
  after the event of its wait had arrived but before the outcome was consumed,
  retention waited for a use that could not happen any more. The same happened to
  a wait that was still waiting when a restore closed its run. Such waits are now
  deleted with the session. A wait that a worker still holds is kept until its
  claim expires.
- **Fixed (#1559): PostgreSQL's rounding no longer blocks the purge of expired
  raw checkpoints.** PostgreSQL rounds the default `created_at` to the nearest
  second while service times are cut off, so a checkpoint could be stored one
  second after the end of its attempt. Exactly that second is now accepted on
  PostgreSQL. Later times still block the phase, and SQLite is unchanged.
- **Fixed (#1559): a parked approval wait no longer holds back the checkpoints of
  other runs.** A closed run that still points at its `approval_wait_parked`
  checkpoint keeps its own checkpoints in an active session, as intended. It also
  blocked the whole phase, and so did a run that was still waiting. Now the other
  runs of the session are purged first. `raw_checkpoint_purges_blocked` still
  reports the closed run once nothing else is left to purge.
- **Changed (#1559): a call that was closed while its approval was unused counts
  as never started.** The approval is used and the call is started in one
  transaction, so an unused approval proves that the call did not run. A cancelled
  run can therefore be retried although an earlier attempt gave up such a call.
  The rules of 0.412.0 still come first: if a row can be hidden when the owner
  cancels or retries a started run, the retry is refused
  (`owner_cancelled_effect_uncertain`). On SQL Server that is always so.

## Unreleased - 0.413.0

No schema, GraphQL or Rust API change. Sessions that are stuck today are purged
by the next retention passes without a repair. See the
[migration guide](MIGRATION.md#04120-to-04130-run-checkpoints-of-earlier-attempts-1556).

- **Fixed (#1556): run checkpoints of an earlier attempt no longer block session
  retention.** Every claim of a run and every restore raises the run's lease
  generation, while a checkpoint keeps the generation it was written under.
  Retention required both to be equal. A deleted session therefore stayed in
  `deleting` when a run had been retried after a checkpoint, restored while it
  waited, or resumed by another worker after an approval. Each checkpoint is now
  checked against the attempt that wrote it. A generation above the run's and a
  checkpoint that fits no attempt of its run are still refused: the session
  counts in `sessions_failed`, keeps its checkpoints and does not hold up other
  sessions. The same holds for an earlier attempt whose row cannot be read. In
  the run's last generation a checkpoint needs no readable attempt row, as
  before.
- **Fixed (#1556): active sessions purge the expired raw checkpoints of such
  runs.** One retried, restored or resumed run could block this phase
  (`raw_checkpoint_purges_blocked`) or fail the whole session in every pass. A
  closed run that still points at its `approval_wait_parked` checkpoint blocks
  the phase in an active session as before. If the database time of a checkpoint
  and the service times of its attempt are not in order, the phase is now blocked
  instead of counting the session in `sessions_failed`.
  A turn that was given up for a retry is purged only when it is certain that it
  requested no tool call: where a row policy or row-level security can hide a
  call, the phase stays blocked. The checkpoints of a subscription wait are purged
  only together with proof that their one tool call is closed and purged.
  Runs that are not closed, and the current checkpoint of every run, keep their
  checkpoints as before.

## Unreleased - 0.412.0

No schema, GraphQL or Rust API change. Deleted sessions with stuck tool rows
from earlier versions are now repaired automatically by session retention on
SQLite and PostgreSQL; the
[migration guide](MIGRATION.md#04112-to-04120-deleted-session-purge-and-run-closure-1529-1530-1531-1532)
includes an optional idempotent repair for pre-existing stuck rows on active or
archived sessions and on SQL Server.

- **Fixed (#1529): closed runs no longer leave tool calls open, unblocking
  deleted-session purge after crashes and invalid approval waits.** Lease
  recovery (`lease_expired_after_start`, `lease_recovery_state_invalid`),
  approval-wait reconciliation (`approval_wait_linkage_invalid`), unclaimable-run
  quarantine, non-completed run completion (`OrmAiRunService::finish`), and
  restore closure (`reconcile_restore`) now close any still-open tool call
  (`executing`, `source_retained`, `waiting_approval`, `waiting_subscription`)
  and its matching step as `recovery_required` in the same transaction.
  Interrupted calls are recorded as unknown — never as completed or not executed
  — while preserving their approval, provenance, and retained output for
  operator review. When row filtering cannot be excluded, lease recovery skips a
  run whose step row is missing and stamps its progress so healthy runs behind
  it are not starved; restore closure and active worker completion still close
  the run and call while auditing the skipped step (`ai.runtime_recovery.restore_tool_step_missing`,
  `ai.run.finish.tool_step_missing`; other damaged-run cases that still stop a
  restore are listed in the migration and recovery guides). Session retention
  now accepts `recovery_required`, `cancelled`, and `failed` calls (including
  deleting sessions with a `failed` subscription wait) with retained output or
  terminal approvals, skips proven-absent steps, approvals, or checkpoints when
  purging a deleting session, and handles proven-absent or reappearing steps
  and leftover `prepared` native approval candidates during active raw-payload
  retention.
- **Fixed (#1530): owner run cancellation closes a run and every readable
  linked row even when a linked row is missing or hidden.**
  `OrmAiRunCancellationService::request_cancellation` no longer fails when an
  approval, step, tool call, prepared native approval candidate, latest
  checkpoint, or attempt row cannot be read (budget reservations are not read by
  cancellation and remain handled by existing budget settlement). It still
  closes every linked row it can read (including steps, approvals, and
  `approval_prepared` calls whose linked row is missing, while still refusing to
  cancel a run that already produced assistant output), durably audits each
  missing row as `ai.run.cancel.linked_row_missing`, and logs a redacted `WARN`
  after commit. When a tool call is missing or when row filtering cannot be
  excluded for a started run (including when a policy hides both the call and
  its step, or on SQL Server), cancellation records
  `error_code = "owner_cancelled_effect_uncertain"` on the run so retry refuses
  fail-closed without querying the audit table (started runs cancelled by the
  owner can no longer be retried on SQL Server; unstarted queued runs remain
  retryable and visible `application_tool` steps without a call also keep retry
  refused). If a hidden row later becomes visible, the closed run still refuses
  approval decisions, approved-handoff claims, and approval consumption, and
  session retention closes leftover open calls, steps, prepared native approval
  candidates, and approvals of closed non-completed runs once visible while
  continuing to refuse without mutating rows while any linked row remains
  hidden.
- **Fixed (#1531): waits of a deleting session close even when
  `run.principal_reference` cannot be decoded.** Approval-wait reconciliation,
  expired OpenAI background closure, subscription-wait closure, and terminal
  run events now close a run whose session is `deleting` (`deleted_at` set)
  without decoding `principal_reference` or resolving a principal, while
  granting, consuming, executing, and sending nothing. Active and archived
  sessions keep their existing behavior and stay open.
- **Fixed (#1532): owner-mismatched sessions remain refused automatically,
  name the affected `session_id` in retention warnings, and document operator
  detection and settlement.** Retention refuses to prune runs whose readable
  `principal_reference` disagrees with the session owner or tenant, logs a
  `WARN` event with `session_id` (without content, principal data, or tokens),
  and continues with healthy sessions on the page. Added `EXISTS`-based SQLite
  and PostgreSQL detection queries (including tenant mismatches) and an
  idempotent settlement procedure for drifted session rows to the
  [recovery guide](docs/recovery-and-restore.md#sessions-whose-owner-differs-from-a-run).

## Unreleased - 0.411.2

No schema, GraphQL or Rust API change (`AI_SCHEMA_MODULE_VERSION` remains
`"0.93.0"`). See the
[migration guide](MIGRATION.md#04111-to-04112-inherit-workspace-dependencies-1539).

- **No action (#1539):** Moves repeated inline manifest dependencies in
  `graphql-orm-ai` to `{ workspace = true }` with identical resolved
  dependencies, features, and packaged manifest requirements.

## Unreleased - 0.411.1

No schema, GraphQL or Rust API change (`AI_SCHEMA_MODULE_VERSION` remains
`"0.93.0"`). See the
[migration guide](MIGRATION.md#04110-to-04111-replace-fixed-waits-and-tight-timeouts-in-ai-tests-1542).

- **No action (refs #1542):** Replaces fixed sleeps, tight wall-clock bounds,
  and short deadlines in `graphql-orm-ai` tests with explicit signals, durable
  state polling, and generous bounds so tests stay deterministic on busy
  runners. Test changes only; no runtime or schema change.

## Unreleased - 0.411.0

- **No action (refs #1467):** Adds the opt-in `postgres-hybrid-tls` feature, which
  forwards `graphql-orm/postgres-hybrid-tls`. Select it instead of `postgres` for
  hybrid post-quantum TLS key exchange with PostgreSQL. No schema, GraphQL or Rust
  API change; existing features keep their dependencies.
  [Migration](MIGRATION.md#04100-to-04110-opt-in-hybrid-post-quantum-tls-for-postgresql-1467)

## Unreleased - 0.410.0

No library, schema, GraphQL or Rust API change. The
[migration guide](MIGRATION.md#04080-to-04100-sql-server-and-postgresql-schema-module-test-coverage-1535)
records the test and lane update.

- **Fixed (#1535): AI schema module tests pass on SQL Server and run in the
  SQL Server and PostgreSQL parity lanes.**
  `tests/schema_module.rs` now compares normalized table and primary-key
  identifiers instead of assuming unquoted SQLite/PostgreSQL spelling, and
  asserts the SQL Server `NVARCHAR(MAX)` and queue-index contracts explicitly
  instead of expecting SQLite/PostgreSQL-only indexes.
  `scripts/run-owned-database-lanes.sh` now runs `--test schema_module` in
  `run_ai_parity` for both `ai-postgres` and `ai-mssql` (covering CI and full
  release validation), pinned by `scripts/check-workflow-supply-chain.py`.

## Unreleased - 0.408.0

No schema, GraphQL or Rust API change. The
[migration guide](MIGRATION.md#04070-to-04080-waits-of-deleted-sessions-and-unreadable-linked-rows-1523-1524)
describes the changed outcomes.

- **Fixed (#1523): a deleted session can be purged when the owner of its waiting
  run no longer resolves.** Approval-wait reconciliation resolved the principal
  before it looked at the session, so a disabled or removed account left the run
  in `waiting_approval` for good, and retention could not purge the session. A
  wait of a deleting session now closes without the principal or the
  content-protection policy, if the session is still being deleted when the
  closure is committed. The approval expires unused; no approval is granted
  or consumed, and no tool or provider is called. The run keeps its terminal
  event, audit and budget settlement; only the protected
  `approval_wait_reconciled` event is left out. For every other session, a
  failed resolution still leaves the wait open.
- **Fixed (#1523): a deleted session can be purged when its run waited on a
  subscription.** Closing such a waiter at claim time closed the run but left its
  tool call and step in `waiting_subscription`, which retention does not purge.
  Both now close as `recovery_required`, whatever the reason for the closure.
  A waiter with invalid counters, or whose run or session is gone, closes
  together with whatever is left of its run, call and step. The
  migration guide has queries and a repair for waits that earlier versions left
  partly open.
- **Fixed (#1524): a linked row that a worker cannot see no longer closes a
  healthy wait.** A row policy on the database handle or PostgreSQL row-level
  security can hide a run, session, tool call, step, checkpoint or reservation.
  Workers took that for a missing row. It is now a defect only when filtering is
  ruled out, as in lease recovery; on SQL Server it never is. Otherwise nothing
  changes, the other candidates are still handled, and work continues once the
  row is readable. This affects:
  - `OrmAiSubscriptionWaitService::claim_next`, which closed the waiter and its
    run, and processing of a claimed wait, which closed it as failed;
  - `OrmAiRunService::claim_next_approved`, which expired a granted approval;
  - `OrmAiApprovalWaitReconciliationService::reconcile_waits`, which closed the
    run as `approval_wait_linkage_invalid`;
  - provider-session cleanup, which deleted the parked provider session.
- **Fixed (#1524): work that cannot be read does not hold up the work behind it.**
  `claim_next_approved` examines the oldest approvals in every call and then up
  to three more windows behind them, going on where the last call stopped.
  Provider-session cleanup goes on behind parked sessions it cannot read in the
  same way. The position is kept in memory by the `OrmAiRunService` and its clones,
  and by the shared `OrmAiProviderSessionService`, so keep one of each per worker
  process.
- **Fixed (#1524): an approved wait whose tool step is missing or does not match
  no longer fails the whole approved-run claim.** The step is now checked with
  the other rows of that wait, so only its own approval expires.

## Unreleased - 0.407.0

- **Action needed: schema migration `0.92.0` -> `0.93.0` (#1518).** The same
  unreleased module version as 0.406.0 below: migrate once.
  `graphql_orm_ai_provider_background_submissions` gains two defaulted columns,
  `reconciliation_examine_after` and `reconciliation_failure_kinds`, the
  generated index on the first, and two queue indexes,
  `idx_graphql_orm_ai_provider_background_submissions_claim` and
  `idx_graphql_orm_ai_provider_background_submissions_expiry`. SQL Server also
  gets the generated index on `reconciled_at`. All steps are additive. The
  [migration guide](MIGRATION.md#04050-to-04070-subscription-waits-usage-index-and-background-reconciliation-1127-1128-1514-1518)
  covers both versions.
- **Fixed (#1518): one defective background submission no longer blocks the
  others.** A submission that failed validation, or whose bound rows did not
  match, made every `claim_next` and `close_expired` pass that reached it fail.
  Both now postpone it by `maximum_retry_delay` and go on. It is never claimed
  or closed while the defect exists, and is checked in full again after the
  delay, so a corrected configuration is enough to continue. Postponed
  submissions have their own scan window and cannot crowd out others.
  - The first failed claim and the first failed close write one
    `postpone_provider_background_reconciliation` audit row and one warning
    each. The audited kinds are stored on the submission, so this bound holds
    across passes, workers and restarts until the submission is claimed.
  - A refusal is not a defect: a failed statement, a refused write, or a bound
    row that a row policy or backend row security may hide. The submission is
    not postponed or audited and moves behind the others, and the pass goes on.
    Once the cause is corrected, the next pass handles it. SQL Server does not
    report its row security, so a missing bound row is always a refusal there.
  - Three refusals in a row end the pass, unless a bound row was only missing, so
    a lasting failure does not rewrite every due submission. The next passes go on
    behind them. Each pass that refused something logs one
    `background_submission_refused` warning with the first error code.
  - A closed runtime epoch, lasting contention and a lost database still end the
    pass and change nothing.
  - A defective submission stays open after its deadline, with its budget
    uncertain, until the cause is fixed or the run is cancelled. The owner
    cannot cancel it after deleting the session.
- **Fixed (#1518): a run whose session was archived or deleted while the provider
  worked closes after its deadline.** `close_expired` refused it, so the run
  stayed `waiting_provider` for good, and retention could not purge the title and
  messages of the deleted session. Such a submission is still never claimed. It is
  audited once with the reason `background_submission_session_ended`, so the
  reasons that end in `_invalid` always mean a defect.
- **Fixed (#1518): a restore closes open background submissions with their
  runs.** `reconcile_restore` moves them to `recovery_required` and audits each
  as `ai.provider_background_submission.recovery_required`. It left them open
  before, with no way to claim or expire them. New:
  `AiRuntimeClosureCounts::background_submissions_closed`.
- **Changed (#1518): `close_expired` closes each submission in its own
  transaction and requires a live runtime epoch.** Submissions closed before a
  failure stay closed. Without a live epoch it returns `RuntimeNotReady`, as
  `claim_next` does.
- **Performance (#1518): background reconciliation reads its queue in index
  order** instead of sorting every eligible submission, or on SQL Server the
  whole table. SQL Server cannot have the state in an index, so its scans find
  open submissions by `reconciled_at` and the next-attempt time, and never read
  finished ones. Cancelling a run now clears the submission's next-attempt time.
- **Fixed (#1514): queries with several sort keys use the intended precedence.**
  One generated `OrderByInput` value with several fields sorts in the entity's
  field declaration order, so five internal queries sorted by the wrong key
  first. The sort fix changes no public API, GraphQL, schema, eligibility, lease
  or fencing.
  - A background reconciliation claim now takes the submission that has been due
    longest (next-attempt time, creation time, ID). It took the lowest eligible
    ID, so a submission with a high ID could wait until its deadline under
    sustained load.
  - `close_expired` now closes the oldest deadlines first.
  - A claim that finds several unmatched receipts for one response now matches
    the earliest received one.
  - Expired run-checkpoint retention now scans oldest first. It stopped at the
    first recent row in ID order, which could leave expired checkpoints in place
    behind it.
  - Deleting-session checkpoint purge now removes the oldest checkpoints first.

## Unreleased - 0.406.0

- **Action needed: schema migration `0.92.0` -> `0.93.0` (#1127, #1128).**
  `graphql_orm_ai_subscription_waiters` gains one defaulted column,
  `claim_failure_kinds`, and one index,
  `idx_graphql_orm_ai_subscription_waiters_overdue`
  (`state, claim_expires_at, expires_at, id`), on all three backends.
  `graphql_orm_ai_usage_entries` gains one index on SQLite and PostgreSQL,
  `idx_graphql_orm_ai_usage_entries_scope_created`
  (`scope_kind, scope_id, created_at DESC, id DESC`). All steps are additive. The
  [migration guide](MIGRATION.md#04050-to-04070-subscription-waits-usage-index-and-background-reconciliation-1127-1128-1514-1518)
  has the steps and the locking to expect.
- **Fixed (#1128): failed subscription-wait claims are audited at most once per
  failure kind and episode.** 0.405.0 kept the audited kinds in the memory of
  one service instance. A waiter that alternated between its two failure kinds
  could therefore write another audit row after every worker restart, and a
  change of kind first seen by a different worker was never audited. The kinds
  are now stored on the waiter row and updated together with it, so each episode
  writes at most one `ai.subscription_wait.claim_candidate_failed` and one
  `ai.subscription_wait.claim_quarantine_failed` row, whatever workers see the
  failures. A successful claim resets them. The warning limit (one per waiter,
  minute and service instance) is unchanged.
- **Performance (#1128): claim candidates are read in index order.** Claim
  passes no longer sort every failing, overdue or, on PostgreSQL, healthy waiter
  to pick one scan window, and a timed-out waiter is found without reading past
  overdue waiters whose claims keep failing. PostgreSQL may still sort claims
  whose lease has lapsed, which are few. Which waiters are eligible, and
  how a pass orders the candidates it loaded, are unchanged.
- **Performance (#1127): usage reads with a time range read only their scope.**
  On SQLite and PostgreSQL, rollups and usage details with
  `created_from`/`created_to` find that range of the requested scope in the new
  index instead of reading the range across all scopes, or the whole scope. Scope
  and tenant filters are unchanged. SQL Server has no such index, because its
  scope columns are `NVARCHAR(MAX)` and cannot be index keys. Details without a
  time range still read and sort every matching row of the scope (#1517).
- **Fixed (#1128): expiry filters work after 2038.** Subscription waits, title
  work, background reconciliation and stranded-budget settlement compare expiry
  times as 64-bit integers. After 2038-01-19, title work and background
  reconciliation would have returned `PersistenceFailed`, and the other two
  would have scanned rows that were not due. No GraphQL type changes.
- **Documentation (#1128):** `claim_expires_at` is documented as a lease expiry
  on claimed waiters and as the time of the last failed claim on waiting ones.
- **Tests (#1127):** concurrent duplicate usage ingestion now also runs on
  separate connections to one SQLite file, like the existing PostgreSQL and SQL
  Server race. Ingestion behaviour is unchanged.

## Unreleased - 0.405.0

- **No action (#506, `AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`):** Internal
  structure only. Decomposes four more oversized modules into thin Rust 2018+
  module roots with explicit visibility-preserving re-exports (no glob
  re-exports, no `mod.rs`) and cohesive private submodules:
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
  [Migration](MIGRATION.md#04040-to-04050-internal-module-decomposition-506)

## Unreleased - 0.404.0

- **No action (#506, `AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`):** Internal
  structure only. Decomposes five more oversized modules into thin Rust 2018+
  module roots with explicit visibility-preserving re-exports (no glob
  re-exports, no `mod.rs`) and cohesive private submodules:
  - `src/orm_coordinator.rs` (6,420 -> 32 lines): 10 private production submodules (`admission`, `boundaries`, `checkpoints`, `coordinator`, `dynamic_tools`, `execution`, `heartbeat`, `lifecycle`, `plan`, `types`) and an SQLite-gated `tests` submodule with 4 support (`fixtures`, `planners`, `providers`, `services`) and 5 test (`adoption`, `chat`, `dynamic_tools`, `retained_sessions`, `tool_loop`) submodules under `src/orm_coordinator/`; the existing `src/orm_coordinator_heartbeat_tests.rs` is untouched.
  - `src/providers/openai.rs` (5,894 -> 38 lines): 8 private production submodules (`background`, `config`, `deletion`, `dispatch`, `normalizer`, `provider`, `request`, `transport`) and 8 `#[cfg(all(test, feature = "provider-openai-core"))]` test submodules (`tests_background`, `tests_deletion`, `tests_dns`, `tests_entity_references`, `tests_normalizer`, `tests_request`, `tests_streaming`, `tests_support`) under `src/providers/openai/`.
  - `src/orm_tools.rs` (5,929 -> 187 lines): 16 private production submodules (`application_service`, `approval_request`, `approved_execution`, `approved_prepare`, `broker_disclosure`, `broker_failure` with its `broker_correction_tests`, `broker_metadata`, `call_context`, `call_outcomes`, `call_validation`, `capability_broker`, `consequential_service`, `native_approval`, `read_only`, `unapproved_execution`, `unapproved_request`) under `src/orm_tools/` beside the unchanged `brokered`, `media`, `native_preflight` and `task_context`; the root keeps the two service structs and the private phase-data structs.
  - `src/orm_runs.rs` (12,382 -> 65 lines): 11 private production submodules, eight of which have nested submodules (30 in total), under `src/orm_runs/` (`approval_handoff/{claim,reconcile}`, `approvals/{consume,request}`, `checkpoints/{adoption,context,coordinator,provider_output}`, `dependents/{approvals,candidates,close,dispatch,quarantine}`, `events/{metadata,proposal,stream_events,terminal,ui_intent}`, `fencing`, `lifecycle/{claim,completion,lease,service}`, `prepared`, `recovery/{budget_settlement,classification,filtering,lease_recovery,progress}`, `tool_calls/{finish,native_approvals,start}`, `types`) and `#[cfg(test)]` test submodules (`checkpoint_parity`, `tests_support`, `tests_completion`, `tests_lifecycle`, `tests_native_approvals`, `tests_native_checkpoints`, `tests_recovery`, `tests_recovery_policy`); the existing `native_checkpoints` and `tool_media` submodules keep their bodies and only replace `use super::*` with explicit imports.
  - `src/orm_approvals.rs` (6,139 -> 29 lines): 11 private production submodules (`binding`, `consume`, `context`, `decisions`, `limits`, `outcomes`, `request`, `service`, `wait_policy`, `wait_reconciliation`, `wait_snapshot`) and a `#[cfg(all(test, feature = "sqlite"))]` `unit_tests` submodule with 8 test files (`access`, `lifecycle`, `listing`, `principals`, `restore`, `support`, `wait_closure`, `wait_reconciliation`) under `src/orm_approvals/`.
  Edits beyond pure moves (no function was split, merged or rewritten, and no
  helper was extracted, in any of the five modules; compile, Clippy and tests
  are covered by CI, not by the reviews):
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
  No effective visibility widened, and no public Rust API, SemVer, GraphQL SDL,
  serde, feature-gate, authorization, credential, egress, TLS/SSRF, streaming,
  approval-decision, lease or heartbeat ordering, persistence, or behavioral
  changes.
  [Migration](MIGRATION.md#04030-to-04040-internal-module-decomposition-506)

## Unreleased - 0.403.0

- **No action (#506, `AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`):** Internal
  structure only. Decomposes ten oversized modules into thin Rust 2018+ module
  roots with explicit visibility-preserving re-exports (no glob re-exports, no
  `mod.rs`) and cohesive private submodules:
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
  No effective visibility widened, and no public Rust API, SemVer, GraphQL SDL,
  serde, feature-gate, authorization, TLS/SSRF, streaming, persistence, or
  intended behavioral changes. Supersedes the separate decomposition PRs #1481,
  #1482, #1483, #1485, #1486, #1487, #1488, #1489, #1490 and #1491.
  [Migration](MIGRATION.md#04020-to-04030-internal-module-decomposition-506)

## Unreleased - 0.402.0

- **No action (#506, `AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`):** Internal
  structure only. Decomposes six oversized modules into thin Rust 2018+ module
  roots with explicit visibility-preserving re-exports (no glob re-exports, no
  `mod.rs`) and cohesive private submodules:
  - `src/orm_proposals.rs` (1,510 -> 16 lines): 6 private production submodules (`outcome`, `review`, `service`, `staging`, `types`, `validation`) and 2 `#[cfg(all(test, feature = "sqlite"))]` test submodules (`tests`, `tests_support`) under `src/orm_proposals/`.
  - `src/providers/ollama.rs` (1,885 -> 10 lines): 3 private submodules (`provider`, `request`, `stream`) and a `#[cfg(test)]` `tests` submodule (`tests/{fixtures,provider,stream}.rs`) under `src/providers/ollama/`.
  - `src/entity_references.rs` (1,787 -> 67 lines): 5 private production submodules (`delivery`, `dispatch`, `envelopes`, `registry`, `types`) and a `#[cfg(test)]` `tests` submodule under `src/entity_references/`.
  - `src/tools.rs` (2,163 -> 19 lines): 6 private submodules (`authorization`, `capabilities`, `catalog`, `registration`, `target_policy`, `validation`) and a `#[cfg(test)]` `tests` submodule under `src/tools/`.
  - `src/providers/chat_completions.rs` (2,251 -> 18 lines): 4 private submodules (`config`, `normalizer`, `provider`, `request`) and `#[cfg(test)]` test submodules (`tests/{delivery,normalizer,policy,streaming,support}.rs`) under `src/providers/chat_completions/`.
  - `src/orm_context_compaction.rs` (2,065 -> 20 lines): 5 private production submodules (`prepare`, `service`, `storage`, `types`, `validation`) and `#[cfg(test)]` submodules (`test_support`, `tests`) under `src/orm_context_compaction/`.
  No effective visibility widened, and no public Rust API, SemVer, GraphQL SDL,
  serde, feature-gate, authorization, TLS/SSRF, streaming, persistence, or
  behavioral changes. Supersedes the separate decomposition PRs #1474, #1475,
  #1476, #1477, #1478 and #1479.
  [Migration](MIGRATION.md#04010-to-04020-internal-module-decomposition-506)

## Unreleased - 0.401.0

- **No action (#506, `AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`):** Internal
  structure only. Decomposes six oversized modules into thin Rust 2018+ module
  roots with explicit visibility-preserving re-exports (no glob re-exports, no
  `mod.rs`) and cohesive private submodules:
  - `src/providers/grok_acp_provider/registration.rs` (403 -> 8 lines): 4 private submodules (`accessors`, `builders`, `types`, `validation`) under `src/providers/grok_acp_provider/registration/`.
  - `src/orm_provider_session/validation.rs` (399 -> 16 lines): 4 private submodules (`claims`, `projections`, `query`, `record`) under `src/orm_provider_session/validation/`.
  - `src/harness_control_plane/catalog.rs` (417 -> 13 lines): 4 private submodules (`entry`, `option_descriptor`, `option_types`, `service`) under `src/harness_control_plane/catalog/`.
  - `src/harness_control_plane/maintenance.rs` (440 -> 17 lines): 6 private submodules (`advisory`, `executable_policy`, `origin`, `outcome`, `plan`, `service`) under `src/harness_control_plane/maintenance/`.
  - `src/orm_provider_session/service.rs` (384 -> 7 lines): 3 private submodules (`access`, `provider_session_service`, `types`) under `src/orm_provider_session/service/`.
  - `src/telemetry/lifecycle.rs` (377 -> 3 lines): 3 private submodules (`restore`, `retention`, `runs`) under `src/telemetry/lifecycle/`.
  No effective visibility widened, and no public Rust API, SemVer, GraphQL SDL,
  serde, feature-gate, persistence, or behavioral changes. Supersedes the
  separate decomposition PRs #1445, #1448, #1451, #1452, #1455 and #1457.
  [Migration](MIGRATION.md#04000-to-04010-internal-module-decomposition-506)

## Unreleased - 0.400.0 (breaking release)

- **Action needed for direct `agql-auth` consumers (#1462):** Adopts published
  `agql-auth` `v0.29.0` (commit `b2083ad02642e9b338e85f71cb56ae620e4d716d`,
  with `pqc` off by default) alongside `graphql-orm` `0.325.0`. No schema or
  data migration is needed (`AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`).
  [Migration](MIGRATION.md#03990-to-04000-adopt-agql-auth-v0290-1462)

## Unreleased - 0.399.0

- **No action (#1463):** Enables `rustls/prefer-post-quantum` under
  `provider-tls-aws-lc` (and every default `provider-*` feature that activates
  it) so outbound provider TLS clients offer hybrid post-quantum
  `X25519MLKEM768` key exchange first while retaining classical `X25519`
  fallback. Keeps `provider-tls-ring` free of `aws-lc-rs` / `aws-lc-sys` and
  `provider-tls-native` free of `rustls`, documents that `provider-tls-ring`
  cannot negotiate post-quantum key exchange (`ring` has no ML-KEM
  implementation; `provider-tls-aws-lc` is recommended), and adds in-process
  loopback TLS regression tests for `X25519MLKEM768` preference and `X25519`
  fallback. No schema or data migration is needed (`AI_SCHEMA_MODULE_VERSION`
  remains `"0.92.0"`).
  [Migration](MIGRATION.md#03981-to-03990-prefer-hybrid-post-quantum-x25519mlkem768-tls-key-exchange-1463)

## Unreleased - 0.398.1

- **No action (`AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`):** Suppresses
  `-D dead_code` on deprecated
  `OpenAiProvider::with_entity_reference_delivery_age` when building
  `provider-xai` or `provider-openai-compatible` without `provider-openai`
  enabled.
  [Migration](MIGRATION.md#03980-to-03981-single-provider-clippy-dead_code-fix)

## Unreleased - 0.398.0 (breaking release promotion)

- **Breaking (Action needed, #1119):** Promotes `next/breaking` into `main` on
  top of `0.397.0` (`workspace-2026.12.10.4`), adopting `agql-auth` `v0.28.1`
  (`1ea36861b9d0e553524dbfde36fb170d181d4045`), opt-in `tool-media-image` with
  startup fail-fast validation (`#1035`), `#1063` private disclosure schemas /
  default-off HTTP entity references / local harness environment allowlist,
  backup schema-module identity preflight and per-table streaming restore
  (`#1097`, `#1130`), capability broker v3 (`#551`), and Codex consuming turn
  dispatch (`#828`), while preserving `main` `0.209.0`–`0.397.0` including
  opt-in `mssql-rustls` (`#1295`), explicit crate-root facade (`#506`), and
  persistence/provider/session-retention/provider-session decompositions.
- **Persistence (`AI_SCHEMA_MODULE_VERSION` `"0.92.0"`):** Advances
  `AI_SCHEMA_MODULE_VERSION` from `main` `"0.91.0"` to **`"0.92.0"`** because
  `AiToolCallRecord` (`graphql_orm_ai_tool_calls`) adds two additive nullable
  columns (`provider_tool_id` and `provider_tool_fingerprint`) for capability
  broker v3 provider-facing tool identity (`main` already released `"0.91.0"`
  in `0.278.0` without those columns).
  [Migration](MIGRATION.md#03980-promote-nextbreaking-with-agql-auth-v0281-and-schema-module-0920-1119)
- **Internal layout (`#506`):** 44 high-conflict `next/breaking` modules remain
  in their audited pre-split layout to preserve breaking behavior verbatim
  without public API changes (`#506` remains open for follow-up decomposition).

## Unreleased - 0.209.0 (breaking release)

- **Action needed for direct `agql-auth` consumers (#1119):** Updated
  `agql-auth` from `v0.28.0` to published `v0.28.1` (commit
  `1ea36861b9d0e553524dbfde36fb170d181d4045`) alongside `graphql-orm` `0.313.0`.
  Zero breaking API changes vs `v0.28.0`; no schema or data migration is needed
  (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`).
  [Migration](MIGRATION.md#02090-adopt-agql-auth-v0281-1119)

## Unreleased - 0.208.0 (breaking release)

- **No action beyond 0.207.0.** Syncs main's `0.202.0` (`SseDecoder` framing
  fixes, retention batching, claim backoff, batched approval listing) and
  `0.204.0` (set-based retention deletes via `delete_keys_set_bounded`,
  defense-in-depth approval `session_id` check, test consolidation, `#1137`
  rustdoc refresh) into the breaking release while preserving `0.205.0`–`0.207.0`
  (`tool-media-image` feature gating + startup validation, `agql-auth` `v0.28.0`).
  No schema or data migration is needed (`AI_SCHEMA_MODULE_VERSION` remains
  `0.91.0`).
  [Migration](MIGRATION.md#02080-sync-main-02040-into-the-breaking-release)

## Unreleased - 0.207.0 (breaking release)

- **Breaking (Action needed, #1119):** Adopted published `agql-auth` `v0.28.0`
  (commit `9069f57107e24d671e163173268d8a18adc35e07`) alongside `graphql-orm`
  `0.304.0`. Updated principal-kind classification for `#[non_exhaustive]`
  `AuthPrincipal` and aligned test/example fixtures with boxed
  `AuthPrincipal::User`, builder constructors, and `ResolvedPrincipal::new`
  expiry validation. No schema or data migration is needed
  (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`).
  [Migration](MIGRATION.md#adopt-agql-auth-v0280-1119)

## Unreleased - 0.206.0 (breaking release)

- **Breaking (Action needed, #1035):** `AiRuntimeBuilder::build` now fails fast
  at startup with `AiError::InvalidConfiguration` naming the `graphql-orm-ai`
  `tool-media-image` feature when `tool-media-image` is disabled and either any
  registered tool declares `result_media` or any `tool_result_media_resolver`
  is configured. Legitimate non-media runtimes continue to build normally, and
  existing runtime `AiError::Forbidden` guards (`AiResolvedToolImage::new`,
  `AiResolvedToolImage::decode_bounded`, `preflight_tool_result_media`, and
  `reopen_tool_images`) remain in place as defense-in-depth. Added
  disabled-feature regression tests covering startup validation, preflight, and
  retained-image reopening (including empty image lists), and aligned
  `scripts/check-ai-provider-lanes.sh` to prune the second test executable when
  `GRAPHQL_ORM_AI_PRUNE_TEST_EXECUTABLES=1`. No schema or data migration is
  needed (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`).
  [Migration](MIGRATION.md#opt-in-tool-media-image-feature-for-protected-tool-result-image-decoding-1035)

## Unreleased - 0.205.0 (breaking release)

- **Breaking (Action needed, #1035):** Made the `image` (`=0.25.10`, JPEG/PNG
  codecs) dependency optional and gated protected tool-result image decoding
  behind the new opt-in `tool-media-image` Cargo feature (not enabled in
  `default`). Hosts that do not decode protected tool-result images no longer
  compile `image`, `zune-jpeg`, `png`, or `fdeflate`. When `tool-media-image`
  is disabled, `AiResolvedToolImage::new`, `AiResolvedToolImage::decode_bounded`,
  media-declaring tool preflight, and retained image reopening fail closed with
  `AiError::Forbidden` rather than accepting unvalidated bytes. No schema or
  data migration is needed (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`;
  `0.204.0` stays reserved for `main`).
  [Migration](MIGRATION.md#opt-in-tool-media-image-feature-for-protected-tool-result-image-decoding-1035)

## Unreleased - 0.203.0 (breaking release)

- **Action needed — Sync main AI 0.200.0 into the breaking release.** Merges
  main's AI 0.194.0 to 0.200.0 changes (subscription-wait quarantine isolation,
  usage sub-channels, IANA rollups and external usage ingestion, scope key
  bounds, injectable session clock, and the `claim_next` failure-rotation
  bounds) into the breaking line; 0.202.0 stays reserved for main.
  `AI_SCHEMA_MODULE_VERSION` advances to `0.91.0`, combining the breaking line's
  `0.89.0` additions with main's `0.90.0` additions; the module fingerprint
  pinned by the backup identity tests is updated for SQLite, PostgreSQL and SQL
  Server. Hosts apply `0.91.0` once; downgrade and older-backup restore follow
  the existing module rules.
  [Migration](MIGRATION.md#sync-main-ai-02000-into-the-breaking-release)

## Unreleased - 0.201.0 (breaking release)

- **Breaking (Action needed, #1130):** Updated
  `AiBackupRestorePreflight::restore_backup_rows` to take a per-table streaming
  `source: &mut S where S: graphql_orm::graphql::orm::BackupTableRowSource + ?Sized`
  instead of `&BTreeMap<String, Vec<BackupRow>>`, aligning with `graphql-orm`
  0.287.0. Preflight metadata validation still runs before `source` is polled or
  any write transaction begins. No schema or data migration is needed
  (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`).
  [Migration](MIGRATION.md#per-table-streaming-source-for-aibackuprestorepreflightrestore_backup_rows-1130)

## Unreleased - 0.199.0 (breaking release)

- **Breaking (#1063).** Hardens disclosure schemas, HTTP entity-reference
  delivery defaults, and local harness subprocess environments:
  - **Private `AiDisclosureSchema` fields:** re-exports
    `graphql-orm-ai-tool-profiles` `0.49.0`, whose `AiDisclosureSchema` fields
    (`version`, `root`, `fingerprint`) are now private with validated
    constructors (`new`, `from_verified_parts`) and immutable accessors
    (`version()`, `root()`, `fingerprint()`).
  - **Default-off resolved entity references for HTTP providers:** all six
    built-in HTTP provider adapters (`OpenAiProvider` streaming and background
    submission, `XAiProvider`, `OpenAiCompatibleProvider`, `AnthropicProvider`,
    `ChatCompletionsProvider`, and `OllamaProvider`) now withhold resolved
    entity references and send unavailable markers by default, matching the
    local-process adapters. Hosts opt in per adapter with
    `with_resolved_entity_reference_delivery(maximum_age)` and inspect the bound
    with `resolved_entity_reference_delivery()`. The existing
    `with_entity_reference_delivery_age(maximum_age)` builder is retained as a
    `#[deprecated]` alias that continues to opt in with the requested freshness
    bound so hosts that already configured it see no behavior change.
  - **Explicit environment-variable allowlist for local harness processes:**
    added `AiHarnessEnvironmentAllowlist` (empty/deny-all by default),
    `validate_harness_environment_variable_name`, and
    `validate_harness_environment_entry` (enforcing `[A-Za-z_][A-Za-z0-9_]*`
    names, byte/entry ceilings, and refusing `LD_*`, `DYLD_*`, and
    shell/interpreter injection variables). Added
    `AiLocalHarnessRegistration::with_environment_allowlist` and
    `environment_allowlist()` so launchers clear the inherited host environment
    and forward only explicitly named variables.
  [Migration](MIGRATION.md#private-disclosure-schema-fields-default-off-http-entity-references-and-local-harness-environment-allowlist-1063)

## Unreleased - 0.198.0 (breaking release)

- **Added (#1097):** AI schema module backup identity and pre-import
  compatibility gate so an older `graphql-orm-ai` build refuses a backup taken
  by a newer schema module before any import, transaction, or partial write:
  - `AiBackupSchemaModuleIdentity` (`#[non_exhaustive]`),
    `AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY`,
    `AI_BACKUP_SCHEMA_MODULE_IDENTITY_FORMAT_VERSION`, and
    `MAX_AI_BACKUP_SCHEMA_MODULE_IDENTITY_BYTES` to record and boundedly parse
    the AI schema module ID, canonical `MAJOR.MINOR.PATCH` version, and
    compiled fingerprint in neutral backup metadata.
  - `AiBackupRestorePreflight` (including opt-in `require_identity(bool)`
    strict mode), `AiBackupRestorePreflightDecision` (`ExactMatch`,
    `SameVersionFingerprintMismatch`, `OlderModule`, `LegacyWithoutIdentity`),
    `AiBackupRestorePreflightError` (`NewerSchemaModule`,
    `MissingModuleIdentity`, `MalformedModuleIdentity`),
    `AiGuardedRestoreError`, and (on SQLite/PostgreSQL)
    `AiBackupRestoreError` + `AiBackupRestorePreflight::restore_backup_rows`.
  - Older-module backups (`OlderModule`) and same-version fingerprint
    mismatches (`SameVersionFingerprintMismatch`) route through the existing
    reviewed-mismatch path (`reconcile_restore` /
    `acknowledge_reviewed_restore`), while backups taken before identity
    recording (`LegacyWithoutIdentity`) continue through the existing path by
    default and are refused before import when `require_identity(true)` is set.
  - Pinned golden fingerprint test guarding `AI_SCHEMA_MODULE_VERSION`
    (`0.89.0`) against unbumped fingerprint drift.
  - No schema or data migration is needed (`AI_SCHEMA_MODULE_VERSION` remains
    `0.89.0`).
  - [Migration](MIGRATION.md#backup-schema-module-identity-and-pre-import-newer-module-refusal-1097)
- **Breaking (Action needed):** Attachment APIs that expose `BlobStore` or
  `StorageByteStream` align with `graphql-orm-storage` 0.30.0.
  [Migration](MIGRATION.md#align-storage-types-used-by-attachment-apis)

## Unreleased - 0.197.0 (breaking release)

- Merge main's AI 0.189.0 and 0.190.0 changes (custody field-policy
  row-independence forwarding and per-principal session triage) into the
  breaking line. `AI_SCHEMA_MODULE_VERSION` is `0.89.0`, combining main's
  `0.88.0` triage tables with the breaking line's `0.87.0` additions.
  [Migration](MIGRATION.md#sync-main-ai-01900-into-the-breaking-release)

## Unreleased - 0.188.0 (breaking release)

- **Breaking (#1043).** Clamp the fixed broker's Changed predicate ceiling to
  the runtime's `AiDeploymentEgressBoundary::maximum_classification` (and never
  above `Restricted`) during broker describe, `describe_type`, and wait
  registration. When destination egress policy denies any durable wait outcome
  (timeout, matched event, or event limit) at queueing or at adoption after
  auditing the decision, the wait worker or checkpoint adopter atomically closes
  the wait, adoption (when present), tool call, step, and run as `Failed` with
  terminal code `subscription_egress_denied` (and both read-only and supervised
  coordinators report `Failed` instead of entering `RecoveryRequired`), while
  audit-sink or pre-decision failures never close as
  `subscription_egress_denied`. Advances `AI_SCHEMA_MODULE_VERSION` to `0.89.0`
  (combining `#551`'s two additive nullable tool-call columns, with no row
  backfill, and `#1043`'s new persisted `"failed"` adoption state with the
  session-triage tables of module `0.88.0`; restoring an older backup onto
  `0.89.0` restores into the schema it was taken from, applies the `0.89.0`
  plan, passes the verified backup manifest's authentic module fingerprint to
  `reconcile_restore`, reviews the expected
  `AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH` fatal issue with clean checkpoint
  audits, and opens a live `0.89.0` epoch via `acknowledge_reviewed_restore`;
  older builds report fatal issues at reconcile and acknowledgement accepts
  them by design, so operators must never acknowledge a newer-backup mismatch
  or roll back in place). Removes the default implementation of
  `subscription_adoption_egress_denied_closed` on `AiAgentCheckpointAdopter`
  and `AiAgentSupervisedCheckpointControl` so custom wrappers must forward it
  explicitly. Broker wait registration compiles through one shared
  ceiling-checked path against the exact projected predicate set so hidden and
  unknown predicate fields follow the same path and return the same
  `AiError::InvalidInput` schema-mismatch error.
  [Migration](MIGRATION.md#clamp-broker-changed-predicate-ceiling-and-unify-registration-errors-1043)

## Unreleased - 0.186.0 (breaking release)

- **Breaking (Action needed):** Attachment APIs that expose `BlobStore` or
  `StorageByteStream` now use `graphql-orm-storage` 0.26.
  [Migration](MIGRATION.md#align-storage-types-used-by-attachment-apis)

## Unreleased - 0.185.0 (breaking release)

- **Breaking (#912).** Static GraphQL tool registration requires the exact
  finished SDL and refuses mapped transient inputs before catalog admission.
  Document admission, control-plane checks, and remote-execution document
  checks enforce the pre-parse syntactic delimiter nesting limit
  (`AI_GRAPHQL_TOOL_DOCUMENT_MAXIMUM_NESTING_DEPTH = 128`, sized for a thread
  stack of at least 1 MiB in debug builds). Internal
  descriptors reject GraphQL documents and contracts. Runtime construction
  checks static and typed registrations against the active target schema pin.
  `AI_CAPABILITY_INDEX_VERSION` is bumped to `4`, refusing pre-version-4
  persisted indexes until recompiled. Provider offers, broker metadata, and
  broker execution enforce the active target schema pin. Index entries whose
  capability IDs are present in the bound tool catalog must belong to the
  index's target. This guard does not check entries absent from that catalog,
  and they cannot execute. `AiRuntime::bind_capability_broker` always binds
  the runtime's full catalog. Direct broker hosts can opt into the same guard
  via `AiCapabilityDiscoveryBroker::with_active_targets`,
  `AiCapabilityDiscoveryBroker::with_active_tool_catalog`, and
  `GraphqlExecutionTargetRegistry::matches_schema`, and should bind their
  complete catalog with `with_active_tool_catalog`.
  [Migration](MIGRATION.md#validate-ai-tools-against-finished-sdl-912)

## Unreleased - 0.183.0

- Carry main's explicit test and benchmark backend selection into the
  breaking branch, including mixed SQLite AI persistence and SQL Server
  ORM builds (#545).
  [Migration](MIGRATION.md#01820-to-01830-breaking-branch-test-backends)

## Unreleased - 0.182.0 (breaking release)

- **Breaking (#1004).** The fixed broker describes and executes typed Changed
  filters from annotated subgraph SDL with unguarded target authorization.
  The broker applies the provider's predicate ceiling, and wait outcomes
  carry the classification of selected and predicate fields. Refresh schema
  pins and drain affected durable waits. [Migration](MIGRATION.md#refresh-subscriptions-with-changed-filters-1004)

- **Breaking (#551).** Capability entries expose shared scalar and
  relationship slices and shared aggregate features. Grouped roots reuse
  the entity's summaries in the eager lookup cache and during policy
  evaluation. [Migration](MIGRATION.md#share-ai-capability-entry-metadata-551)

## Unreleased - 0.181.0 (breaking release)

- Broker metadata uses the lower of the session and application-tool byte
  limits before retaining references. An operations browse page supplies a
  reference for describing one authorized root when the entity's operation
  signatures exceed the limit. The cap also applies to metadata failures
  rejected before broker dispatch (#934).

- Generated read targets can opt in to a separately pinned v1 resolver
  catalogue. Discovery exposes only eligible relationships and expands
  their target types in bounded pages (#934).
  [Migration](MIGRATION.md#pin-a-reviewed-ai-query-resolver-export-934)

## Unreleased - 0.179.0 (breaking release)

- Eligible brokered Changed roots support the opt-in scalar `where` filter via the #1004 projection in this batch.

- Discovery presizes policy batches and processes contiguous ranked slices,
  reducing temporary allocations before applying the result limit (#551).

- Ordinary fixed-broker descriptions can include a bounded, compiler-checked
  `ungroupedCount` example for one admitted generated aggregate (#551).

- Fixed-broker hosts can opt in to an inline description for one explicitly
  scoped entity with a simple list or keyset ID read. It uses the ordinary
  describe admission and result bounds, then checks current authority again
  at execute (#551).

- Discovery streams grouped roots into authorization batches and tracks
  each candidate's roots as a contiguous range, reducing allocations
  during fresh policy admission (#551).

- Capability discovery reuses the initial ranking after fresh policy
  admission when every retained entity keeps all its grouped roots (#551).

- Fixed broker execution of ungrouped counts on generated aggregate roots
  (#551). The catalog supplies the empty grouping list before compiling the
  fixed-result plan.

- The capability context benchmark now measures deterministic
  question-to-execute outcomes at 400 and 40,000 index entries (#551).

- **Breaking (#551).** Generated subscriptions can join the fixed capability
  broker as durable waits. This completes the #551 broker scope: generated
  queries, reviewed static reads, generated mutations and generated
  subscriptions are all reachable through the five fixed broker
  definitions. A session opts in with
  `AiCapabilityBrokerSession::with_brokered_subscriptions`. Without it, nothing
  changes: no subscription is discovered, browsed, described or executed.
  With it, a subscription of an index compiled in process from a typed
  subscription catalogue (which refuses `@transientInput` roots) is
  discoverable (`kind: "generated_subscription"`), browsable and describable
  (`effect: "wait"`, a compact signature and an `observation` summary of its
  bounds and completion conditions). Execute takes a new `observation`
  argument (`timeoutSeconds`, `maximumEvents`, optional `condition`) and
  only resolves the subscription
  (`AiCapabilityExecution::is_subscription_wait`); it is never continued.
  The host routes such a call (`AiCapabilityBrokerSession::holds_loaded_subscription`)
  to `OrmAiSubscriptionWaitService::register_wait` with the delivery attached
  (`AiSubscriptionWaitRegistrationContext::with_capability_delivery`). Both
  coordinators' read paths refuse it with the fixed correction
  `AI_CAPABILITY_SUBSCRIPTION_UNROUTED`, so nothing waits or runs there.
  Registration classifies the **resolved** subscription by its own
  capability fingerprint and also requires the rules to admit the broker
  execute definition the provider called. The wait's tool-call row reuses
  the AI schema module 0.89.0 dual identity: `tool_id` and
  `tool_fingerprint` are the subscription, `provider_tool_id` and
  `provider_tool_fingerprint` the broker execute definition, and the
  protected arguments are the `graphql-orm-ai/brokered-call/v1` evidence
  envelope. The protected wait request records the resolved call
  (`formatVersion` 2). Results and wait completions answer the provider's
  original broker call ID and tool ID. The wait service re-admits a
  broker-routed wait through the host's broker
  (`OrmAiSubscriptionWaitService::with_capability_broker`) at registration
  and at every claim, delivery and resumption: an entry removed from the
  broker's current index or replaced closes it as `capability_stale`, and a
  host capability policy denial as `subscription_authority_revoked`, so
  revoking broker access stops waits already parked. Delivery re-admits again
  before its durable write and consumption before it commits, but the
  authoritative check is the coordinators': before every provider turn,
  after cancellation, rule resolution and session reclaim and with no await
  before the provider executor is called, they call the new
  `admit_subscription_results` checkpoint-adapter method. A refused result
  the turn would deliver fails the run with `capability_stale` or
  `subscription_authority_revoked`; one in stateless replay history is
  replaced with a fixed marker, gets updated egress manifests, and remains
  withheld after checkpoint adoption. Stateless adoption verifies each tool
  turn against its original attempt and lease across worker recovery.
  Brokered waits require
  `AiCapabilityRevocationVersion`. Final admission reads the version,
  checks all adopted waits, awaits fallback admission, rechecks index
  fingerprints, and compares the version again. On drift or an unstable
  version it retries the whole pass up to three attempts and fails closed.
  Nothing is awaited after the successful comparison. The executor and
  transport run after this boundary. A late refusal while a timeout is delivered
  closes the wait with its code instead of leaving the claim held. Per-turn, per-run and
  rule-usage limits are those of a direct wait. No schema module change. The discover
  and execute broker definitions change in the same release as broker
  version 3. [Migration](MIGRATION.md#generated-subscriptions-through-the-capability-broker-551)
- **Breaking (#551).** Every claim, delivery and resumption of a durable wait,
  direct or brokered, re-proves that its subscription capability is still
  registered with the exact fingerprint it was registered against. A removed
  or replaced subscription closes the wait as `capability_stale` (run
  `Failed`, tool call and step `capability_stale`) before anything is
  observed or delivered, instead of `subscription_authority_revoked`, and
  resumption refuses it with `AI_CAPABILITY_STALE`. Both coordinators record
  that refusal at adoption or consumption as `capability_stale`, not as a
  generic checkpoint-adoption or consumption code, so alerts keyed on it
  fire.
- **Breaking (#551).** Broker execute of a loaded reference the session does
  not reach returns `selection_stale`, the same as an unknown reference,
  instead of `Forbidden`, with or without a continuation. That covers a
  subscription or mutation family it does not broker, a static tool outside
  its list, a generated mutation its bound rules do not admit (decided from
  the loaded binding's reviewed approval), and an
  entry removed from or made unreachable by the current index. A clone sharing
  loaded state, or a run whose rules refuse the mutation, therefore cannot tell a
  hidden capability from an unknown one. `describe_type` answers the same
  way. Held and unknown references consult the same index source, and
  source failure is `selection_stale`. Reachability is decided before the
  principal is resolved, and call shape (continuation plan fields, observation,
  operation name) is validated only after reachability, so neither a
  principal-resolution outcome nor a shape error distinguishes a held
  reference from an unknown one. A continuation of a capability that is
  never continued is checked against the current index first. Host policy denial and substitution stay
  `Forbidden`.
- **Fixed (#551).** The wait service checked hierarchical rules against the
  per-plan compiled descriptor fingerprint instead of the subscription's
  capability fingerprint, so a rule allowlist could never admit a direct
  subscription (it failed closed). Rules now admit a subscription by its
  capability fingerprint, the fingerprint of its offered definition, for
  direct and brokered waits alike.
- New API: `AiCapabilityBrokerSession::with_brokered_subscriptions`,
  `AiAgentCheckpointAdopter::admit_subscription_results` and
  `AiAgentSupervisedCheckpointControl::admit_subscription_results` (both
  required), `OrmAiSubscriptionWaitService::admit_subscription_results`,
  `AiCapabilityRevocationVersion`, `AiCapabilityDiscoveryBroker::with_revocation_version`,
  `AiProviderCallPlan::withhold_subscription_results`,
  `AiWithheldSubscriptionResult`, `AiSubscriptionResultRefusal`,
  `brokers_subscriptions` and `holds_loaded_subscription`,
  `AiCapabilityExecution::is_subscription_wait`,
  `AI_CAPABILITY_SUBSCRIPTION_UNROUTED`,
  `AiSubscriptionWaitRegistrationContext::with_capability_delivery`,
  `OrmAiSubscriptionWaitService::with_capability_broker`,
  `AiToolCatalog::subscription_capability` and
  `subscription_capability_signature`.

## Unreleased - 0.170.0 (breaking release)

- The fixed broker admits generated mutations from indexes built in process
  from a mutation catalogue checked against the finished SDL. A mutation
  declaring `@transientInput` cannot be offered through the broker.

- **Breaking.** Fixed-broker discover and describe results no longer carry
  the index-set or entry fingerprint, which covered operations host policy
  hides from the principal. Every discover candidate carries an opaque,
  run-bound `candidateReference`, as browse candidates do, and describe takes
  only `candidateReference`; a replayed `candidateFingerprint` is
  `selection_stale`. Disclosure contracts are now
  `capability-broker-discover/v4`, `capability-broker-describe/v4` and
  `capability-stale-correction/v3`, and the describe definition fingerprint
  changes. The discovery cache answers only the run its references were
  issued to. Each reference resolves only against the exact search snapshot
  it was issued with, while that search is retained. `capability_stale`
  reports only a change to what the principal was shown of the capability
  (its visible fingerprint, built from AI tool profiles 0.34.0 contract
  fingerprints); a change only to hidden state refreshes the loaded binding
  under the same reference, and continued pages match on the root's contract
  fingerprint. The admitted view, sibling roots included, is compared on
  every call, so a revoked sibling is stale whether or not hidden state also
  changed. `with_maximum_discovery_authorizations` caps the authorized
  view instead of every match, and policy is decided in calls of at most
  that bound (and 256), splitting a larger entity. A legacy
  `candidateFingerprint`, `null` included, is `selection_stale`.
  Client-deferred discovery is unchanged.
- **Breaking (#551).** Generated mutations can join the fixed capability
  broker. A session opts in with
  `AiCapabilityBrokerSession::with_brokered_mutations`; the classified native
  supervised coordinator binds its rules to the session, and a mutation is
  discoverable (`kind: "generated_mutation"`), browsable, describable (with
  its `effect`) and executable only while those rules admit its exact
  fingerprint at its reviewed classification. Execute only resolves the
  mutation (`AiCapabilityExecution::is_consequential`); the coordinator
  classifies and rule-checks the resolved mutation, not the broker
  definition, and then runs or approves it exactly as the direct definition.
  The read-only coordinator never discovers or executes one and refuses a
  consequential resolution with `AI_CAPABILITY_CONSEQUENTIAL_UNROUTED`.
  Tool-call rows keep both identities: AI schema module 0.89.0 adds nullable
  `provider_tool_id` and `provider_tool_fingerprint`. Tool results and
  provider continuation use the provider-facing identity; preparation,
  approval binding, rules and execution use the resolved one. A brokered
  row's protected arguments are an evidence envelope that binds its broker
  origin, the exact offered broker fingerprint, the provider's original
  argument hash and the admitting rule fingerprint, so it cannot be
  downgraded to a direct row. Current rules are re-proved after broker
  resolution and immediately before dispatch; approved execution of a
  brokered mutation needs `OrmAiConsequentialToolCallService::with_rule_resolver`
  and re-proves them before consumption and before dispatch. The rule
  binding is per turn: a delivery clone never inherits it. The discover,
  browse and execute broker definitions change, in the same release as
  broker version 3. The final rule check runs inside the execution bridge,
  immediately before the executor. `AiApprovalBinding` gains
  `broker_origin`, which binds a brokered approval to its broker origin and
  admitting rules; direct bindings hash unchanged. New API:
  `AiToolCatalog::mutation_capability_signature`,
  `OrmAiConsequentialToolCallService::with_rule_resolver`,
  `AiApprovalBrokerOrigin`.
  Subscriptions stay outside the broker.
  [Migration](MIGRATION.md#generated-mutations-through-the-capability-broker-551)
- **Fixed.** An approved generated mutation now executes. The approval
  binding of a generated mutation hashes the provider plan, and
  `AiRuntime::execute_approved_prepared_mutation` compared it with a hash of
  the compiled variables, so every such approved execution converged to
  `RecoveryRequired` without running. It now checks the plan hash
  (`AiPreparedGraphqlMutation::argument_hash`).

- **Breaking (#551).** Capability broker version 3. The fixed broker adds a
  fifth frozen definition, `graphql.capabilities.browse`, which lists the
  current capabilities by namespace, capability and operation after host
  policy, with the same `authorize_discovery` batch, authorization bound and
  candidate retention as discover. Execute returns a `continuation` handle
  for generated keyset roots while more rows exist and takes it back to read
  the next page; the cursor stays server-side, and each page repeats the
  loaded-binding, index and host-policy checks and runs through ordinary
  resolver authorization. Handles are bound to their loaded reference and
  broker session, expire with it, and are bounded in count, chain length and
  cursor size. Every broker definition fingerprint and every fixed-broker
  session binding changes once; capability, index and plan fingerprints of
  existing plans are unchanged. New API: `AI_CAPABILITY_BROWSE_TOOL_ID`,
  `AiCapabilityBrokerOperation::Browse`,
  `AiCapabilityDiscoveryBroker::dispatch_browse` and `record_continuation`,
  `AiCapabilityContinuation`, `AiCapabilityExecution::continuation_cursor`,
  `page_number` and `operation_name`,
  `AiCapabilityBrokerAmplification::browse_calls`,
  `AiCapabilityBrokerSession::continuation_count`,
  `AiRuntime::execute_query_capability_page`,
  `AiToolCatalog::query_capability_supports_continuation` and
  `compile_query_capability_page`. Browse decides policy in bounded batches
  until the page is decided, so its response is the admitted prefix whatever
  hidden entries match; a denied and an unknown filter give the same empty
  page. It carries run-fenced opaque `candidateReference`s (accepted by
  describe) instead of fingerprints, and never lists more than `limit`
  items. All handles issued from one first page share one 256-execution
  budget, reserved before and returned on refusal, and a continued page is
  admitted again immediately before the executor
  (`continuation_admission`). Cursors are redacted from the `Debug` output
  of the broker session, executions, page info, compiled pages,
  `ToolGraphqlRequest` (variable names only) and `ToolGraphqlResponse`. Fixed-broker discover and
  describe results use version 3 disclosure contracts; client-deferred
  discovery is unchanged. The model-context benchmark reports browse result
  sizes. [Migration](MIGRATION.md#capability-broker-version-3-551)

- **Action needed (#880).** SQL Server migration plans account for `INCLUDE`
  columns on the legacy approval lookup index. A covering variant requires
  explicit review and destructive authorization before replacement.
- **Breaking (#828).** All six Codex app-server process turn methods take
  `AiCodexAppServerTurnDispatch` by value. Hosts use the protocol actor and
  `AiCodexAppServerWriter` to deliver it. The cloneable turn input contains
  unavailable markers for entity references.
- **Breaking (#828).** Replaces 0.159.0's additive Codex dispatch hook
  (#875). `AiCodexAppServerDispatchTurn<'_>`, the `start_dispatch_turn`
  override and `write_dispatch_turn` are removed. The resolved `turn/start`
  write (off by default, freshness bound of up to 60 seconds) now goes
  through the consuming dispatch: stale or oversized resolutions fall back
  to markers, an incomplete resolved write poisons the process writer and
  triggers a forced tree kill, and attempted writes retire their request IDs.
  The protocol actor still allowlists lifecycle metadata in thread and turn
  snapshots and user-message echoes. No data migration is needed.

## Unreleased - 0.397.0

- **Internal structure (#506):**
  - Decomposed the 408-line `src/orm_checkpoints/persist.rs` monolith into a
    7-line Rust 2018+ module root (no glob re-exports, no `mod.rs`) and 5
    cohesive private submodules under `src/orm_checkpoints/persist/`
    (`authority`, `commit`, `evidence`, `validation`, and `writer`).
  - No effective visibility widened: all internal checkpoint persistence types
    and helpers remain scoped `pub(super)` within `orm_checkpoints::persist`
    (with `rules_reject_completed_class` private to `authority`), and only the
    existing `AiAgentCheckpointWriter` trait implementation on
    `OrmAiCoordinatorCheckpointService` is exposed externally.
  - No public Rust API, SemVer, GraphQL SDL, fencing, checkpoint-hash/CAS,
    transaction-boundary, reauthorization, egress validation, error-mapping,
    feature-gate, persistence, or behavioral changes.
    `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`.

## Unreleased - 0.396.0

- **Internal structure (#506):**
  - Decomposed the 411-line `src/ui_intents.rs` monolith into a 12-line Rust
    2018+ module root with explicit visibility-preserving re-exports (no glob
    re-exports, no `mod.rs`) and 4 cohesive submodules under
    `src/ui_intents/` (`catalog`, `delivery`, `descriptor`, and `schema`).
  - No effective visibility widened: all 8 public types/traits and their public
    methods remain `pub`, `AiPersistedUiIntent::new` remains `pub(crate)`,
    `AiUiIntentTypeDescriptor::validate_integrity` and shared schema/fingerprint
    helpers stay scoped `pub(super)` within `ui_intents`, and
    `AiUiIntentTypeDescriptor::refresh_fingerprint`, `JSON_SCHEMA_2020_12`,
    `MAXIMUM_INTENT_SCHEMA_BYTES`, and `canonical_json` remain private.
  - No public Rust API, SemVer, GraphQL SDL, UI-intent descriptor/schema
    validation, canonical SHA-256 fingerprinting, payload bounds, serde
    serialization, error-mapping, feature-gate, persistence, or behavioral
    changes. `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`.

## Unreleased - 0.395.0

- **Internal structure (#506):**
  - Decomposed the 416-line `src/orm_runs/recovery/classification.rs` monolith
    into a 10-line Rust 2018+ module root with explicit visibility-preserving
    re-exports (no glob re-exports, no `mod.rs`) and 5 cohesive submodules
    under `src/orm_runs/recovery/classification/` (`assistant_output`,
    `authorization`, `entry`, `tool_batch`, and `transition`).
  - No effective visibility widened: `ExpiredLeaseTransition` (with all fields)
    and `classify_expired_lease` remain scoped to `crate::orm_runs::recovery`,
    and all decomposition helpers stay `pub(super)` within
    `orm_runs::recovery::classification`.
  - No public Rust API, SemVer, GraphQL SDL, recovery classification,
    lease/fencing, checkpoint validation, error mapping, feature-gate,
    persistence, or behavioral changes. `AI_SCHEMA_MODULE_VERSION` remains
    `0.91.0`.

## Unreleased - 0.394.0

- **Internal structure (#506):**
  - Decomposed the 424-line `src/orm_supervised_coordinator/mutations.rs`
    monolith into a 6-line Rust 2018+ module root (no glob re-exports, no
    `mod.rs`) and 4 cohesive production submodules under
    `src/orm_supervised_coordinator/mutations/` (`approval`, `automatic`,
    `dispatch`, and `native_approval`).
  - No effective visibility widened; `finalize_native_pending_approval` and
    `handle_tool_call_turn` remain `pub(in crate::orm_supervised_coordinator)`
    and internal dispatch helpers stay `pub(super)` within `mutations`. No
    public Rust API, SemVer, GraphQL SDL, authorization, approval-staging,
    fencing, error-mapping, feature-gate, persistence, or behavioral changes.
    `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`.

## Unreleased - 0.393.0

- **Internal structure (#506):**
  - Decomposed the 424-line `src/providers/anthropic/provider.rs` monolith into
    a 9-line Rust 2018+ module root (no glob re-exports, no `mod.rs`) and 4
    cohesive private submodules under `src/providers/anthropic/provider/`
    (`types`, `builder`, `options`, and `dispatch`).
  - No effective visibility widened; no public Rust API, SemVer, GraphQL SDL,
    header/request-building, `Debug` redaction, endpoint-policy,
    secret-handling, error-mapping, feature-gate, persistence, or behavioral
    changes. `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`.

## Unreleased - 0.392.0

- **Internal structure (#506):**
  - Migrated the 728-line `src/harness_control_plane/mod.rs` monolith to a thin
    124-line Rust 2018+ module root (`src/harness_control_plane.rs`, no glob
    re-exports, no `mod.rs`) and extracted 6 cohesive private submodules under
    `src/harness_control_plane/` (`access_policy`, `identity`, `limits`,
    `locking`, `urls`, and `validation`), leaving existing sibling modules
    (`account`, `catalog`, `discovery`, `graphql`, `maintenance`, and `quota`)
    untouched.
  - No effective visibility widened; no public Rust API, SemVer, GraphQL SDL,
    validation, serialization, error-mapping, doc-comment, feature-gate,
    persistence, or behavioral changes. `AI_SCHEMA_MODULE_VERSION` remains
    `0.91.0`.

## Unreleased - 0.391.0

- **Internal structure (#506):**
  - Decomposed the 441-line `src/orm_session_retention/prune/tool_payloads.rs`
    monolith into an 8-line Rust 2018+ module root (no glob re-exports, no
    `mod.rs`) and 4 cohesive production submodules under
    `src/orm_session_retention/prune/tool_payloads/` (`apply`, `collect`,
    `graph`, and `purge`).
  - No effective visibility widened; no public Rust API, SemVer, GraphQL SDL,
    retention pruning, redaction/sentinel replacement, batching/limits,
    CAS/transaction boundaries, error mapping, ordering, feature-gate,
    persistence, or behavioral changes. `AI_SCHEMA_MODULE_VERSION` remains
    `0.91.0`.

## Unreleased - 0.390.0

- **Internal structure (#506):**
  - Decomposed the 444-line `src/orm_live_delta.rs` monolith into a 10-line
    Rust 2018+ module root (no glob re-exports, no `mod.rs`) and 5 cohesive
    production submodules under `src/orm_live_delta/` (`activity`, `batch`,
    `limits`, `service`, and `validation`).
  - No effective visibility widened; no public Rust API, SemVer, GraphQL SDL,
    live-delta persistence limits, principal reauthorization, content
    protection, session-binding validation, activity/batch payload formatting,
    error mapping, ordering, feature-gate, persistence, or behavioral changes.
    `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`.

## Unreleased - 0.389.0

- **Internal structure (#506):**
  - Decomposed the 445-line `src/orm_session_triage/hooks.rs` monolith into an
    11-line Rust 2018+ module root (no glob re-exports, no `mod.rs`) and 4
    cohesive production submodules under `src/orm_session_triage/hooks/`
    (`active_runs`, `run_terminal`, `session_lifecycle`, and `user_attention`).
  - No effective visibility widened (`SessionActiveRunStatus` and
    `session_active_run_status` stay scoped to `crate::orm_session_triage`, and
    the four hook functions remain `pub(crate)`); no public Rust API, SemVer,
    GraphQL SDL, triage hook registration/firing/authorization/snooze/wakeup
    logic, error mapping, ordering, transaction-boundary, feature-gate,
    persistence, or behavioral changes. `AI_SCHEMA_MODULE_VERSION` remains
    `0.91.0`.

## Unreleased - 0.388.0

- **Internal structure (#506):**
  - Decomposed the 447-line `src/rules/constraints.rs` monolith into an
    11-line Rust 2018+ module root with explicit visibility-preserving
    re-exports (no glob re-exports, no `mod.rs`) and 4 cohesive submodules
    under `src/rules/constraints/` (`budget`, `enums`, `limits`, and `set`).
  - No effective visibility widened: all 5 public types and their public
    methods remain `pub`, `AiRuleBudgetCeilings::validate`,
    `AiRuleBudgetCeilings::narrow`, and `budget_is_no_broader` stay scoped
    `pub(super)` within `rules::constraints`, and `minimum_optional`,
    `intersect_optional_sets`, and `optional_set_is_subset` remain private.
  - No public Rust API, SemVer, GraphQL SDL, rule constraint validation,
    narrowing, bounds, serde/GraphQL attribute, error mapping, ordering,
    feature-gate, persistence, or behavioral changes.
    `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`.

## Unreleased - 0.387.0

- **Internal structure (#506):**
  - Decomposed the 448-line `src/orm_sessions/service.rs` monolith into an
    11-line Rust 2018+ module root (no glob re-exports, no `mod.rs`) and 6
    cohesive production submodules under `src/orm_sessions/service/`
    (`access`, `builders`, `inbox`, `protection`, `session_service`, and
    `types`).
  - No effective visibility widened; `OrmAiSessionService` struct fields and
    builders, session lifecycle/creation/rename/archive/event/message trait
    delegations, authorization/scoping, content protection, inbox watermark
    reads, error mappings, ordering, transaction boundaries, GraphQL SDL,
    feature gates, persistence, and runtime behavior are unchanged.
    `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`.

## Unreleased - 0.386.0

- **Internal structure (#506):**
  - Decomposed the 514-line `src/providers/mock.rs` monolith into a 10-line
    Rust 2018+ module root (no glob re-exports, no `mod.rs`) and 4 cohesive
    submodules under `src/providers/mock/` (`types`, `wire_capture`,
    `builders`, and `provider`).
  - No effective visibility widened; no public Rust API, SemVer, GraphQL SDL,
    `MockProvider` builder/turn/stream/background/session behavior, redacting
    `WireCapture` `Debug` output, feature-gate, error-mapping, ordering,
    persistence, or behavioral changes. `AI_SCHEMA_MODULE_VERSION` remains
    `0.91.0`.

## Unreleased - 0.385.0

- **Internal structure (#506):**
  - Decomposed the 449-line `src/orm_tools/application.rs` monolith into a
    9-line Rust 2018+ module root with explicit visibility-preserving
    re-exports (no glob re-exports, no `mod.rs`) and 5 cohesive submodules under
    `src/orm_tools/application/` (`access`, `classification`, `native_blocked`,
    `protection`, and `service`).
  - Preserved exact effective visibility (`OrmAiApplicationToolCallService`,
    `new`, and `classify_tool_call` remain `pub`; previously `pub(super)` fields
    and methods remain scoped to `crate::orm_tools`; `pub(crate)` methods remain
    `pub(crate)`). No public Rust API, SemVer, GraphQL SDL, tool
    classification, approval/policy gating, access rehydration, content
    protection, error-mapping, persistence, or behavioral changes.
    `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`.

## Unreleased - 0.384.0

- **Internal structure (#506):**
  - Decomposed the 453-line `src/orm_background/receipts.rs` monolith into a
    13-line Rust 2018+ module root (no glob re-exports, no `mod.rs`) and 5
    cohesive submodules under `src/orm_background/receipts/` (`matching`,
    `query`, `recovery`, `terminal`, and `validation`).
  - No effective visibility widened; no public Rust API, SemVer, GraphQL SDL,
    webhook receipt matching, terminal commitment, duplicate closure, recovery
    closure, CAS/fencing, audit emission, error mapping, transaction-boundary,
    feature-gate, persistence, or behavioral changes.
    `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`.

## Unreleased - 0.383.0

- **Internal structure (#506):**
  - Decomposed the 456-line `src/orm_coordinator/boundaries.rs` monolith into a
    13-line Rust 2018+ module root with explicit visibility-preserving
    re-exports (no glob re-exports, no `mod.rs`) and 5 cohesive submodules under
    `src/orm_coordinator/boundaries/` (`output_writer`, `provider_turn`,
    `rule_resolver`, `run_control`, and `tool_executor`).
  - No effective visibility widened; no public Rust API, SemVer, GraphQL SDL,
    authorization, fencing, boundary enforcement, transaction/CAS check, error
    mapping, feature-gate, persistence, or behavioral changes.
    `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`.

## Unreleased - 0.382.0

- **Internal structure (#506):**
  - Decomposed the 457-line `src/control_plane.rs` monolith into a 20-line Rust
    2018+ module root with explicit visibility-preserving re-exports (no glob
    re-exports, no `mod.rs`), 3 cohesive production submodules under
    `src/control_plane/` (`roots`, `derivation`, and `admission`), and a
    `tests` submodule (`src/control_plane/tests.rs`).
  - No effective visibility widened; `ai_control_plane_root_fields` remains
    `pub`, crate-internal control-plane helpers and `AI_CONTROL_PLANE_ROOT_TYPES`
    keep `pub(crate)` visibility, and SDL root-field derivation helpers stay
    scoped to `control_plane` via `pub(super)`.
  - No public Rust API, SemVer, GraphQL SDL (camelCase or PascalCase),
    control-plane root derivation, tool-document admission, exact operation
    matching, feature-gate, persistence, or behavioral changes.
    `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`.

## Unreleased - 0.381.0

- **Internal structure (#506):**
  - Decomposed the 458-line `src/providers/codex_app_server/provider.rs`
    monolith into an 8-line Rust 2018+ module root (no glob re-exports, no
    `mod.rs`) with explicit visibility-preserving re-exports delegating to 6
    cohesive submodules under `src/providers/codex_app_server/provider/`
    (`adapter`, `ai_provider`, `capabilities`, `deletion`, `sessions`, and
    `stream`).
  - Preserved `AiCodexAppServerProvider`,
    `AiCodexAppServerProviderSessionDeletionService`, the redacting `Debug`
    implementation, `AiProvider` and `AiProviderSessionDeletionService`
    implementations, capability and tool-result image/source checks, turn and
    dynamic-tool streaming dispatch, empty provider-session creation and
    discarding, `provider-codex-app-server` feature gating, and exact effective
    visibility (nothing widened; `pool` remains scoped to
    `providers::codex_app_server`). No public Rust API, SemVer, GraphQL SDL,
    feature-gate, persistence, or behavioral changes.
    `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`.

## Unreleased - 0.380.0

- **Internal structure (#506):**
  - Decomposed the 525-line `src/provider/background.rs` monolith into an
    11-line Rust 2018+ module root (no glob re-exports, no `mod.rs`) and 3
    cohesive production submodules under `src/provider/background/`
    (`observation`, `retrieval`, and `submission`).
  - No effective visibility widened; no public Rust API, SemVer, GraphQL SDL,
    background binding/submission/observation/retrieval validation, redacting
    `Debug` implementations, serde attributes, feature-gate, persistence, or
    behavioral changes. `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`.

## Unreleased - 0.379.0

`0.371.0`–`0.378.0` are folded into this release. `AI_SCHEMA_MODULE_VERSION`
remains `0.91.0`.

- **Internal structure (#506):** nine more internal monoliths are decomposed
  into thin Rust 2018+ module roots (no glob re-exports, no `mod.rs`) and
  cohesive submodules, with no effective visibility widened.
  - `src/orm_subscriptions.rs` (447 lines, #1417): 11-line root, 4 production
    submodules under `orm_subscriptions/` (`reauthorization`, `replay`,
    `service`, and `stream`), and a SQLite unit-test submodule (`tests`).
    Subscription bounds validation, principal admission, catch-up-to-watermark
    replay, fallback head-check, wakeup handling, periodic reauthorization,
    and grace-window jittered backoff are preserved.
  - `src/orm_tools/broker/dispatch.rs` (425 lines, #1415): 8-line root and 6
    submodules under `dispatch/` (`admission`, `start`, `outcome`, `egress`,
    `finish`, and `entry`). `execute_capability_broker_call` remains `pub` on
    `OrmAiApplicationToolCallService`, `dispatch_capability_broker` remains
    private to `entry`, and the lifecycle stage helpers and transfer structs
    stay `pub(super)` within `orm_tools::broker::dispatch`.
  - `src/orm_provider_session/static_offering.rs` (416 lines, #1414): 7-line
    root and 3 submodules under `static_offering/` (`validation`, `prepare`,
    and `rebind`). `validate_static_reset_graph` is explicitly re-exported as
    `pub(super)`, and the other helpers and `OrmAiProviderSessionService`
    methods stay scoped to `crate::orm_provider_session`.
  - `src/skills.rs` (496 lines, #1420): 21-line root with explicit
    visibility-preserving re-exports and 5 submodules under `skills/`
    (`graphql`, `inputs`, `schema_bounds`, `service`, and `views`). The public
    types, GraphQL and serde attributes, and schema publication bounds are
    preserved; `MAXIMUM_PUBLISHED_SCHEMA_DEPTH`,
    `MAXIMUM_PUBLISHED_SCHEMA_PATTERN_BYTES`, and
    `schema_exceeds_publication_bounds` remain `pub(crate)`.
  - `src/capability_delivery/contracts.rs` (476 lines, #1418): 11-line root
    and 4 submodules under `contracts/` (`builders`, `description`,
    `execution`, and `type_request`). All public contract types and methods
    remain `pub`, their struct fields plus `candidate_value` and
    `planning_contract` stay scoped to `crate::capability_delivery`, and
    `DESCRIBE_USAGE` stays private to `builders`.
  - `src/providers/anthropic/normalizer.rs` (473 lines, #1419): 10-line root
    and 5 submodules under `normalizer/` (`types`, `dispatch`, `blocks`,
    `lifecycle`, and `helpers`). `AnthropicEventNormalizer` and its methods
    stay scoped to `crate::providers::anthropic`, and the `provider-anthropic`
    and `provider-anthropic-core` feature gates are unchanged.
  - `src/orm_sessions/reads.rs` (466 lines, #1421): 6-line root and 4
    submodules under `reads/` (`sessions`, `messages`, `message_blocks`, and
    `events`). `OrmAiSessionService::session_stream_head` remains `pub`, and
    the read implementations stay `pub(in crate::orm_sessions)`. Owner and
    principal scoping, pagination bounds, retention-purged message checks, and
    event sequence watermark/gap detection are preserved.
  - `src/orm_budget_provisioning.rs` (420 lines, #1423): 23-line root with
    explicit visibility-preserving re-exports, 4 production submodules under
    `orm_budget_provisioning/` (`actor`, `ensure`, `identity`, and `types`),
    and a unit-test submodule (`tests`). The public types and constants remain
    `pub`, `DEPLOYMENT_BUDGET_POLICY_REASON`, `valid_deployment_actor`, and
    `deployment_budget_policy_id` remain `pub(crate)`, and the
    `OrmAiBudgetPolicyProvisioner` fields are scoped to `pub(super)` within
    `orm_budget_provisioning`, preserving the same module boundary.
  - `src/orm_approvals/decisions.rs` (420 lines, #1422): 6-line root and 4
    submodules under `decisions/` (`commit`, `prepare`, `queries`, and
    `service`). Approval decision authorization, MFA/fencing/CAS/expiration
    checks, and parked-wait and session-wakeup queueing are preserved.

## Unreleased - 0.370.0

`0.362.0`–`0.369.0` are folded into this release. `AI_SCHEMA_MODULE_VERSION`
remains `0.91.0`.

- **Internal structure (#506):** nine more internal monoliths are decomposed
  into thin Rust 2018+ module roots (no glob re-exports, no `mod.rs`) and
  cohesive submodules, with no effective visibility widened.
  - `src/session_triage.rs` (465 lines, #1406): 24-line root and 4 submodules
    under `session_triage/` (`inputs`, `service`, `views`, and `wakeup`).
    `AiSessionTriageService`, `AiSessionSnoozeWakeupService`, the
    `graphql_case_pascal` attributes, and the GraphQL SDL are preserved.
  - `src/orm_subscription_waits/adoption.rs` (460 lines, #1405): 7-line root
    and 4 submodules under `adoption/` (`adopt`, `validate`, `claim`, and
    `consume`). `adopt_wait` and `consume_wait_adoption` stay visible only
    within `orm_subscription_waits`.
  - `src/orm_skills/mutations.rs` (455 lines, #1404): 7-line root and 5
    submodules under `mutations/` (`helpers`, `prepare`, `publish`,
    `set_enabled`, and `upsert`).
  - `src/orm_session_retention/native_checkpoints.rs` (500 lines, #1409):
    11-line root with explicit visibility-preserving re-exports and 6
    submodules under `native_checkpoints/` (`group`, `records`, `lifecycle`,
    `cohort`, `binding`, and `validate`).
  - `src/providers/openai/deletion.rs` (488 lines, #1410): 11-line root and 4
    submodules under `deletion/` (`files_config`, `files_ops`,
    `stored_responses_config`, and `stored_responses_ops`). The redacting
    `Debug` implementations, SSRF/DNS/proxy/TLS configuration, and loopback
    test constructors are preserved, and the `provider-openai-core` feature
    gate is unchanged.
  - `src/orm_approvals/request.rs` (479 lines, #1408): 7-line root and 5
    submodules under `request/` (`binding`, `entry`, `parked_wait`, `prepare`,
    and `submit`). `request_approval` remains `pub`, and the existing
    `pub(crate)` entry points keep their visibility. `prepare_approval_request`
    is introduced as a private (`pub(super)` within `request`) helper and is
    not exposed outside `request`.
  - `src/providers/codex_app_server/process.rs` (470 lines, #1412): 9-line root
    with explicit visibility-preserving re-exports and 3 submodules under
    `process/` (`run_process`, `launched`, and `factory`). The public
    `AiCodexAppServerRunProcess`, `AiCodexAppServerLaunchedProcess`, and
    `AiCodexAppServerRunProcessFactory` types, the redacting `Debug`
    implementation, and both force-kill `Drop` implementations are preserved.
  - `src/orm_session_retention/service.rs` (448 lines, #1413): 10-line root
    with explicit visibility-preserving re-exports and 6 submodules under
    `service/` (`candidates`, `entity_policy`, `prune`, `prune_session`,
    `report`, and `types`). `OrmAiSessionRetentionService` remains `pub`.
  - `src/orm_configuration/budget_reclamation.rs` (435 lines, #1411): 5-line
    root and 3 production submodules under `budget_reclamation/` (`capacity`,
    `reclaim`, and `views`).
- No public Rust API, SemVer, GraphQL SDL (camelCase or PascalCase),
  feature-gate (including `provider-openai-core`, `provider-openai`, and
  `provider-codex-app-server`), persistence, session-triage and snooze wake-up,
  subscription-wait adoption fencing and reauthorization, skill mutation
  publication, native-checkpoint retention grouping and hash validation,
  OpenAI file and stored-response deletion, approval request binding and
  parked-provider-wait preparation, Codex app-server process launch and
  teardown, retention entity-policy authorization and pruning stages, budget
  reservation reclamation, authorization, transaction-boundary, error-mapping,
  or behavioral changes.

## Unreleased - 0.361.0

`0.353.0`–`0.360.0` are folded into this release. `AI_SCHEMA_MODULE_VERSION`
remains `0.91.0`.

- **Internal structure (#506):** nine more internal monoliths are decomposed
  into thin Rust 2018+ module roots (no glob re-exports, no `mod.rs`) and
  cohesive submodules, with no effective visibility widened.
  - `src/orm_runs/dependents.rs` (543 lines, #1395): 17-line root and 5
    submodules under `dependents/` (`approvals`, `candidates`, `close`,
    `dispatch`, and `quarantine`).
  - `src/providers/openai/background.rs` (532 lines, #1396): 9-line root with
    explicit visibility-preserving re-exports and 4 submodules under
    `background/` (`submit`, `retrieve`, `normalize`, and `output`).
  - `src/orm_configuration/policies.rs` (469 lines, #1394): 6-line root and 4
    submodules under `policies/` (`content`, `resolver`, `retention`, and
    `support`).
  - `src/proposals.rs` (607 lines, #1400): 24-line root, 5 submodules under
    `proposals/` (`catalog`, `descriptor`, `graphql`, `service`, and `types`)
    plus `tests.rs`.
  - `src/orm_tool_result_preview.rs` (543 lines, #1399): 11-line root, 4
    production submodules (`admission`, `helpers`, `preview`, and `service`)
    and a `tests` submodule under `orm_tool_result_preview/`.
  - `src/orm_coordinator/execution.rs` (468 lines, #1398): 7-line root and 5
    submodules under `execution/` (`handoff`, `observe`, `prepare`,
    `provider_turn`, and `run_loop`).
  - `src/subscription_waits.rs` (567 lines, #1403): 23-line root with explicit
    visibility-preserving re-exports, 5 submodules under `subscription_waits/`
    (`descriptor`, `event`, `registry`, `source`, and `validation`) plus a
    `tests` submodule. `registry.rs` uses the existing public descriptor
    accessors rather than widening any field visibility, and
    `AiResolvedReplaySource` remains `pub(crate)`.
  - `src/orm_session_retention/validation.rs` (532 lines, #1402): 26-line root
    with explicit visibility-preserving re-exports and 5 submodules under
    `validation/` (`attachment_artifacts`, `attachments`, `execution`,
    `policy`, and `session`).
  - `src/runtime/tools.rs` (479 lines, #1401): 7-line root and 5 submodules
    under `tools/` (`registered`, `approved`, `query_capability`,
    `subscription`, and `finalization`).
- No public Rust API, SemVer, GraphQL SDL (camelCase or PascalCase), JSON
  Schema 2020-12 validation, feature-gate (including `provider-openai` and
  `provider-openai-core`), persistence, run-dependent closure, approval
  expiration, quarantine, OpenAI background submission/retrieval, policy
  read/write, proposal catalog, tool-result preview, size-cap, coordinator
  turn, subscription replay fingerprint, retention validation, tool execution,
  approval binding, authorization, transaction-boundary, fencing, error-mapping,
  or behavioral changes.

## Unreleased - 0.352.0

`0.344.0`–`0.351.0` are folded into this release. `AI_SCHEMA_MODULE_VERSION`
remains `0.91.0`.

- **Internal structure (#506):** nine more internal monoliths are decomposed
  into thin Rust 2018+ module roots (no glob re-exports, no `mod.rs`) and
  cohesive submodules, with no effective visibility widened.
  - `src/run_state.rs` (578 lines, #1384): 14-line root and 4 submodules under
    `run_state/` (`failure`, `lease`, `retry`, and `state`).
  - `src/orm_configuration/provider_profiles.rs` (509 lines, #1386): 6-line
    root and 4 submodules under `provider_profiles/` (`read`, `upsert`,
    `set_credential`, and `remove_credential`).
  - `src/orm_tools/types.rs` (613 lines, #1385): 23-line root and 5 submodules
    under `types/` (`consequential`, `context`, `egress_route`, `internal`, and
    `outcomes`).
  - `src/orm_restore/attachment_audit.rs` (525 lines, #1389): 10-line root and
    5 submodules under `attachment_audit/` (`types`, `audit`,
    `attachment_validation`, `artifact_validation`, and `helpers`).
  - `src/orm_attachments/artifact_cleanup.rs` (480 lines, #1388): 9-line root
    and 5 submodules under `artifact_cleanup/` (`candidates`, `claim`,
    `eligibility`, `external`, and `finish`).
  - `src/orm_checkpoints/supervised_batch.rs` (476 lines, #1390): 8-line root
    and 6 submodules under `supervised_batch/` (`entry`, `envelope`,
    `continuation`, `records`, `evidence`, and `authority`).
  - `src/provider/dynamic_tools.rs` (567 lines, #1391): 17-line root and 5
    submodules under `dynamic_tools/` (`call`, `failure`, `invalid_call`,
    `responder`, and `result`).
  - `src/providers/codex_app_server/turn_input.rs` (554 lines, #1393): 13-line
    root with explicit visibility-preserving re-exports and 5 submodules under
    `turn_input/` (`conversion`, `dispatch`, `reference_delivery`, `types`, and
    `validation`).
  - `src/custody_field_policy.rs` (549 lines, #1392): 22-line root, a
    production submodule (`policy`), and split SQLite unit-test submodules
    (`tests` and `tests_support`) under `custody_field_policy/`.
- No public Rust API, SemVer, GraphQL SDL, feature-gate (including
  `provider-codex-app-server`), persistence, run-state transition, lease and
  fencing, retry admission, provider-profile authorization, recent-MFA,
  credential-secret cleanup, ORM tool outcome, restore attachment audit,
  artifact cleanup, supervised batch adoption, dynamic-tool redaction, turn
  input validation, custody field-policy decision, transaction-boundary,
  error-mapping, or behavioral changes.

## Unreleased - 0.343.0

`0.335.0`–`0.342.0` are folded into this release. `AI_SCHEMA_MODULE_VERSION`
remains `0.91.0`.

- **Internal structure (#506):** nine more internal monoliths are decomposed
  into thin Rust 2018+ module roots (no glob re-exports, no `mod.rs`) and
  cohesive submodules, with no effective visibility widened.
  - `src/orm_attachments/upload.rs` (564 lines, #1374): 7-line root and 5
    submodules under `upload/` (`body`, `claim`, `outcomes`, `quarantine`, and
    `service`).
  - `src/providers/openai/normalizer.rs` (592 lines, #1375): 16-line root and
    5 submodules under `normalizer/` (`dispatch`, `helpers`, `items`,
    `lifecycle`, and `types`).
  - `src/capability_delivery/broker_dispatch.rs` (520 lines, #1373): 6-line
    root and 4 submodules under `broker_dispatch/` (`describe`,
    `describe_type`, `discover`, and `execute`).
  - `src/orm_attachments/cleanup.rs` (500 lines, #1378): 9-line root and 5
    submodules under `cleanup/` (`candidates`, `claim`, `eligibility`,
    `finish`, and `service`).
  - `src/providers/codex_app_server/schema_projection.rs` (625 lines, #1380):
    13-line root and 6 submodules under `schema_projection/` (`constraints`,
    `fingerprint`, `node`, `nullable_union`, `object`, and `tools`).
  - `src/orm_background/retrieval.rs` (540 lines, #1379): 9-line root and 5
    submodules under `retrieval/` (`authority`, `binding`, `classification`,
    `egress`, and `service`).
  - `src/capability_delivery/surface.rs` (537 lines, #1381): 14-line root and
    4 submodules under `surface/` (`definitions`, `planning`, `prepare`, and
    `types`).
  - `src/orm_sessions/messages.rs` (510 lines, #1383): 7-line root and 5
    submodules under `messages/` (`admission`, `content`, `prepare`,
    `records`, and `submit`).
  - `src/orm_session_triage/reads.rs` (563 lines, #1382): 10-line root and 5
    submodules under `reads/` (`batch`, `list`, `scans`, `single`, and
    `triage_maps`).
- No public Rust API, SemVer, GraphQL SDL, feature-gate, persistence,
  attachment upload/cleanup, OpenAI normalization, broker dispatch, Codex
  schema projection, background retrieval, capability surface, session
  message, session triage read, transaction-boundary, fencing, authorization,
  error-mapping, or behavioral changes.

## Unreleased - 0.334.0

`0.326.0`–`0.333.0` are folded into this release. `AI_SCHEMA_MODULE_VERSION`
remains `0.91.0`.

- **Internal structure (#506):** nine more internal monoliths are decomposed
  into thin Rust 2018+ module roots (no glob re-exports, no `mod.rs`) and
  cohesive submodules, with no effective visibility widened.
  - `src/orm_attachments/lifecycle.rs` (582 lines, #1363): 7-line root and 5
    submodules under `lifecycle/` (`service`, `list`, `create_upload`,
    `finalize_upload`, and `remove`), using `pub(super)` helpers scoped to
    `orm_attachments::lifecycle`.
  - `src/provider_calls/dynamic_tools.rs` (584 lines, #1365): 9-line root with
    explicit visibility-preserving re-exports and 4 submodules under
    `dynamic_tools/` (`delivery`, `execution`, `respond`, and `responder`).
  - `src/orm_session_retention/checkpoints.rs` (499 lines, #1364): 8-line root
    with an explicit visibility-preserving re-export and 4 submodules under
    `checkpoints/` (`context`, `prerequisites`, `purge`, and `run_graph`).
  - `src/budget.rs` (661 lines, #1367): 17-line root with explicit
    visibility-preserving re-exports, 4 production submodules under `budget/`
    (`reconciliation`, `reservation`, `service`, and `types`), and 1 unit-test
    submodule (`tests`).
  - `src/providers/openai_webhooks.rs` (656 lines, #1369): 17-line root with
    explicit visibility-preserving re-exports, 6 production submodules under
    `openai_webhooks/` (`event`, `headers`, `limits`, `payload`, `signature`,
    and `verifier`), and 1 unit-test submodule (`tests`).
  - `src/orm_checkpoints/supervised_turn.rs` (516 lines, #1368): 6-line root
    and 4 submodules under `supervised_turn/` (`adopt`, `envelope`, `persist`,
    and `validation`).
  - `src/orm_checkpoints/native/source_validation.rs` (488 lines, #1371):
    7-line root and 5 submodules under `source_validation/` (`entrypoint`,
    `envelope`, `candidate`, `outcomes`, and `control_receipt`).
  - `src/orm_session_retention/finalize.rs` (481 lines, #1370): 7-line root and
    5 submodules under `finalize/` (`cleanup`, `context`, `dependencies`,
    `records`, and `session`).
  - `src/orm_runs/tool_calls/start.rs` (402 lines, #1372): 9-line root and 5
    submodules under `start/` (`events`, `records`, `service`, `types`, and
    `validation`).
- No public Rust API, SemVer, GraphQL SDL, feature-gate
  (`provider-openai-core` / `provider-openai`), persistence, attachment
  lifecycle, dynamic-tool authorization, checkpoint retention/finalization,
  budget accounting, webhook signature verification, supervised-turn adoption,
  native-checkpoint source validation, tool-call start, transaction-boundary,
  fencing, authorization, error-mapping, or behavioral changes.

## Unreleased - 0.325.0

`0.317.0`–`0.324.0` are folded into this release. `AI_SCHEMA_MODULE_VERSION`
remains `0.91.0`.

- **Internal structure (#506):** nine more internal monoliths are decomposed
  into thin Rust 2018+ module roots (no glob re-exports, no `mod.rs`) and
  cohesive submodules, with no effective visibility widened.
  - `src/providers/codex_app_server/protocol_wire.rs` (722 lines, #1355):
    29-line root and 6 submodules under `protocol_wire/` (`envelopes`,
    `inbound`, `lifecycle`, `outbound`, `projection`, and `validation`).
  - `src/provider_calls/plan.rs` (681 lines, #1354): 14-line root and 6
    submodules under `plan/` (`accessors`, `construction`,
    `frozen_tool_surface_budget_tests`, `predicates`, `test_support`, and
    `types`).
  - `src/capability_delivery/broker.rs` (623 lines, #1353): 9-line root and 5
    submodules under `broker/` (`cache`, `discovery`, `execution`, `loading`,
    and `service`).
  - `src/orm_tools/consequential.rs` (627 lines, #1357): 8-line root and 4
    submodules under `consequential/` (`prepare`, `recovery`, `service`, and
    `staging`).
  - `src/orm_run_disposition.rs` (609 lines, #1358): 10-line root and 5
    submodules under `orm_run_disposition/` (`limits`, `mapping`, `retry`,
    `service`, and `transaction`).
  - `src/provider_calls/static_offering.rs` (599 lines, #1359): 8-line root
    and 4 submodules under `static_offering/` (`cleanup`, `replan`, `reset`,
    and `withheld_context`).
  - `src/providers/openai/provider.rs` (634 lines, #1362): 9-line root and 5
    submodules under `provider/` (`types`, `builder`, `options`, `dispatch`,
    and `streaming`).
  - `src/providers/xai.rs` (608 lines, #1361): 12-line root, 2 production
    submodules under `xai/` (`config` and `provider`), and 2 unit-test
    submodules (`tests` and `tests_support`).
  - `src/provider_calls/retained_turn.rs` (587 lines, #1360): 7-line root and
    5 submodules under `retained_turn/` (`active`, `disposition`, `finish`,
    `lifecycle`, and `prepare`).
- No public Rust API, SemVer, GraphQL SDL, feature-gate, persistence,
  wire-protocol, plan-binding, authorization, approval, run-disposition,
  static-offering fingerprint, provider-transport, egress/retention/redaction,
  retained-turn, error-mapping, or behavioral changes.

## Unreleased - 0.316.0

`0.308.0`–`0.315.0` are folded into this release. `AI_SCHEMA_MODULE_VERSION`
remains `0.91.0`.

- **Internal structure (#506):** nine internal monoliths are decomposed into
  thin Rust 2018+ module roots (no glob re-exports, no `mod.rs`) and cohesive
  submodules, with no effective visibility widened.
  - `src/orm_supervised_coordinator/execution.rs` (749 lines, #1345): 6-line
    root and 4 submodules under `execution/` (`runner`, `preflight`,
    `provider`, and `observation`). The turn-step lifecycle is extracted into
    staged `pub(super)` helpers and a shared post-consume rule-fencing helper
    while preserving `pub(in crate::orm_supervised_coordinator)` visibility on
    `AiSupervisedAgentCoordinator::execute_turn` and exact `heap_future`
    framing, lease/budget/approval fencing, and drop ordering before unstarted
    replanning.
  - `src/orm_provider_output.rs` (865 lines, #1346): 18-line root, 5
    production submodules under `orm_provider_output/` (`types`, `blocks`,
    `protection`, `background`, and `service`), and an extracted `tests`
    submodule. `OrmAiProviderOutputService::protect` delegates to the shared
    `protect_value`. All `provider-openai-core` feature gates,
    content-protection checks, session-binding validation, and error contracts
    are preserved verbatim.
  - `src/orm_session_retention/stored_responses.rs` (679 lines, #1343): 22-line
    root and 6 submodules under `stored_responses/` (`claim`, `cleanup`,
    `ledger`, `release`, `settle`, and `state`).
  - `src/provider/context.rs` (713 lines, #1348): 10-line root and 5 submodules
    under `context/` (`bindings`, `dispatch`, `permissions`, `types`, and
    `validation`).
  - `src/principal_projection.rs` (702 lines, #1349): 28-line root and 4
    submodules under `principal_projection/` (`projection`, `resolution`,
    `admission`, and `#[cfg(test)] tests`). The `project_boundaries`
    architectural guard test in
    `tests/ai_contracts_and_graphql/project_boundaries.rs` is narrowed so raw
    `CurrentPrincipalResolver` ownership is allowed only in
    `src/principal_projection/resolution.rs`.
  - `src/restore.rs` (695 lines, #1347): 19-line root and 4 submodules under
    `restore/` (`audits`, `facts`, `plan`, and `reconciler`).
  - `src/approvals.rs` (750 lines, #1351): 25-line root, 6 production
    submodules under `approvals/` (`access`, `binding`, `grant`, `roots`,
    `service`, and `types`), and 1 unit-test submodule (`preview_bound_tests`).
  - `src/orm_background/types.rs` (746 lines, #1352): 26-line root and 5
    submodules under `types/` (`claim`, `limits`, `outcomes`,
    `retrieval_route`, and `submission`).
  - `src/orm_inbox.rs` (697 lines, #1350): 12-line root and 5 new submodules
    under `orm_inbox/` (`append`, `page`, `pruning_service`, `service`, and
    `stream`) alongside the existing `pruning` submodule.
- No public Rust API, SemVer, GraphQL SDL, feature-gate, persistence, turn
  execution, provider-output, session-retention, provider-context, principal
  projection, restore, approval, background, inbox, authorization, or
  behavioral changes.

## Unreleased - 0.307.0

`0.299.0`–`0.306.0` are folded into this release. `AI_SCHEMA_MODULE_VERSION`
remains `0.91.0`.

- **Internal structure (#506):** nine internal monoliths are decomposed into
  thin Rust 2018+ module roots (no glob re-exports, no `mod.rs`) and cohesive
  submodules, with no effective visibility widened.
  - `src/orm_tools/media.rs` (759 lines, #1333): 9-line root and 5 submodules
    under `media/` (`images`, `references`, `reopen`, `retention`, and
    `session_sources`).
  - `src/harness_control_plane/quota.rs` (780 lines, #1335): 22-line root and 4
    submodules under `quota/` (`pooling`, `service`, `snapshot`, and
    `update`).
  - `src/attachments.rs` (905 lines, #1334): 29-line root and 7 submodules
    under `attachments/` (`cleanup`, `provider`, `roots`, `scanning`,
    `service`, `types`, and `validation`).
  - `src/harness_control_plane/account.rs` (769 lines, #1339): 20-line root and
    5 submodules under `account/` (`flow_state`, `interaction`, `service`,
    `status`, and `submissions`).
  - `src/orm_session_activity.rs` (803 lines, #1338): 12-line root and 5
    submodules under `orm_session_activity/` (`metadata`, `query`, `schema`,
    `state`, and `tests`).
  - `src/orm_checkpoints/adopt.rs` (659 lines, #1337): 6-line root and 4
    submodules under `adopt/` (`current_tools`, `entrypoints`, `envelope`, and
    `historical_replay`).
  - `src/orm_subscription_waits/processing.rs` (695 lines, #1341): 10-line root
    and 5 submodules under `processing/` (`entry`, `event`, `open_claim`,
    `stream`, and `types`).
  - `src/orm_native_approvals.rs` (735 lines, #1340): 16-line root and 6
    submodules under `orm_native_approvals/` (`continuation`, `pause`,
    `preparation`, `preparation_limit_tests`, `prepare_receipt`, and `types`).
  - `src/orm_runs/native_checkpoints.rs` (736 lines, #1342): 16-line root and 6
    submodules under `native_checkpoints/` (`approved_budget`, `cohort`,
    `outcome`, `source`, `types`, and `waiting`).
- No public Rust API, SemVer, GraphQL SDL, feature-gate, persistence, run
  lifecycle, provider-call, tool-media, harness control plane, attachment,
  session-activity, checkpoint, subscription-wait, native-approval, or
  behavioral changes.

## Unreleased - 0.298.0

`0.290.0`–`0.297.0` are folded into this release. `AI_SCHEMA_MODULE_VERSION`
remains `0.91.0`.

- **Internal structure (#506):** nine internal monoliths are decomposed into
  thin Rust 2018+ module roots (no glob re-exports, no `mod.rs`) and cohesive
  submodules, with no effective visibility widened.
  - `src/orm_runs/lifecycle.rs` (856 lines, #1323): 9-line root and 7
    submodules under `lifecycle/` (`cancellation`, `candidates`, `claim`,
    `claim_attempt`, `completion`, `lease`, and `service`).
  - `src/provider_calls/result.rs` (842 lines, #1324): 10-line root and 5
    submodules under `result/` (`checkpoint`, `continuation`,
    `provider_session`, `test_support`, and `types`).
  - `src/dependent_effects.rs` (876 lines, #1325): 26-line root and 3
    production submodules under `dependent_effects/` (`evaluation`, `policy`,
    and `types`), plus a `tests` submodule with a `registered_capabilities`
    child.
  - `src/providers/codex_app_server/registration.rs` (845 lines, #1327):
    10-line root and 5 submodules under `registration/` (`bootstrap`,
    `definition`, `identity`, `launch_profile`, and `run_limits`).
  - `src/orm_background/terminal.rs` (792 lines, #1328): 12-line root and 4
    submodules under `terminal/` (`commit`, `output`, `service`, and
    `validation`).
  - `src/harness_control_plane/graphql.rs` (875 lines, #1329): 21-line root
    and 5 submodules under `graphql/` (`context`, `inputs`, `mutation_root`,
    `query_root`, and `quota_validation`).
  - `src/orm_subscription_waits/outcomes.rs` (711 lines, #1331): 7-line root
    and 4 submodules under `outcomes/` (`close`, `persist`, `queue`, and
    `release`).
  - `src/provider/request.rs` (789 lines, #1330): 14-line root and 4
    submodules under `request/` (`egress`, `stateless`, `types`, and
    `validation`).
  - `src/orm_approvals/wait_reconciliation.rs` (671 lines, #1332): 8-line root
    and 4 submodules under `wait_reconciliation/` (`protection`, `reconcile`,
    `service`, and `snapshot`).
- No public Rust API, SemVer, GraphQL SDL, feature-gate (including
  `provider-codex-app-server`), persistence, run lifecycle, provider-call
  result, dependent-effect, background terminal, harness control plane,
  subscription-wait outcome, provider request, approval wait-reconciliation,
  or behavioral changes.

## Unreleased - 0.289.0

`0.284.0`–`0.288.0` are folded into this release. `AI_SCHEMA_MODULE_VERSION`
remains `0.91.0`.

- **Internal structure (#506):** six internal monoliths are decomposed into
  thin Rust 2018+ module roots (no glob re-exports, no `mod.rs`) and cohesive
  submodules, with no effective visibility widened.
  - `src/orm_provider_session/cleanup.rs` (755 lines, #1315): 9-line root and 5
    submodules under `cleanup/` (`require`, `claim`, `quarantine`, `complete`,
    and `retry`).
  - `src/orm_session_retention/expired_checkpoints.rs` (695 lines, #1316):
    8-line root and 6 submodules under `expired_checkpoints/` (`context`,
    `final_output`, `purge`, `selection`, `tool_graph`, and `validation`).
  - `src/orm_tools/execution.rs` (845 lines, #1317): 7-line root and 5
    submodules under `execution/` (`entry`, `prepare`, `start`, `dispatch`, and
    `finalization`).
  - `src/orm_tools/broker.rs` (800 lines, #1318): 6-line root and 4 submodules
    under `broker/` (`dispatch`, `operations`, `projection`, and
    `static_tool`).
  - `src/providers/grok_acp.rs` (914 lines, #1319): 19-line root, 3 production
    submodules under `grok_acp/` (`protocol`, `sdk_broker`, and `usage`), and 2
    unit-test submodules (`tests_sdk_broker` and `tests_usage`).
  - `src/orm_background/graph.rs` (848 lines, #1321): 21-line root and 4
    submodules under `graph/` (`claim_graph`, `identity`, `recovery`, and
    `validation`).
- No public Rust API, SemVer, GraphQL SDL, feature-gate, persistence, retention,
  provider-session cleanup, tool broker or execution, `provider-grok-acp`
  protocol, background claim-graph, or behavioral changes.

## Unreleased - 0.283.0

- **SQL Server TLS selection (#1295):** `0.277.0`–`0.282.0` are folded into
  this release.
  - Added the opt-in `mssql-rustls` feature mirroring `graphql-orm`'s `#1037`
    split (`mssql = ["_mssql", "graphql-orm/mssql"]`,
    `mssql-rustls = ["_mssql", "graphql-orm/mssql-rustls"]`, and internal
    `_mssql = []`). SQL Server consumers can now select `mssql-rustls` to use
    `tiberius/rustls` with `ring` without pulling `async-native-tls`,
    `native-tls`, `openssl-sys`, `aws-lc-rs`, or `aws-lc-sys`, while existing
    `mssql` builds continue using `native-tls`.
  - Added fail-closed compile-time guards in `src/lib.rs` rejecting `_mssql`
    without either `mssql` or `mssql-rustls`, rejecting `mssql` and
    `mssql-rustls` enabled together, and preserving single-backend mutual
    exclusion between `_mssql` and `sqlite` or `postgres`.
  - Broadened internal SQL Server backend gates across `src/` and `tests/`
    (including persistence entity backend `#[cfg_attr]` gates) from `mssql` to
    `_mssql`.
  - Bumped `AI_SCHEMA_MODULE_VERSION` from `0.90.0` to `0.91.0` to satisfy the
    persistence release-policy gate; the generated SQL Server, PostgreSQL, and
    SQLite DDL/schema, tables, columns, indexes, backup policies, and restore
    hooks are unchanged (no DDL or data migration needed). Because
    `AI_SCHEMA_MODULE_VERSION` is included in the schema-module fingerprint,
    the first open records a `module_upgrade` successor epoch that invalidates
    previous-epoch leases — stop or drain AI workers before upgrading and do
    not run mixed versions against one store.
  - Extended `scripts/check-dependency-stacks.py` and CI `alternate-features`
    coverage for `graphql-orm-ai --no-default-features --features mssql-rustls`.
- **Internal structure (#506):** decomposed six monoliths into Rust 2018+
  module roots with explicit visibility-preserving re-exports (no glob
  re-exports, no `mod.rs`) and cohesive submodules; no effective visibility
  widened:
  - `src/orm_webhooks.rs` (901 lines; #1304) into an 18-line root, 3
    production submodules (`policy`, `service`, and `types`), and 3 SQLite
    unit-test submodules (`tests_intake`, `tests_policy_and_schema`, and
    `tests_support`).
  - `src/orm_runs/approvals.rs` (743 lines; #1309) into a 6-line root and 4
    production submodules (`request`, `request_validation`, `request_commit`,
    and `consume`).
  - `src/orm_run_cancellation.rs` (882 lines; #1310) into a 9-line root and 4
    production submodules (`dependents`, `limits`, `service`, and
    `transaction`).
  - `src/orm_subscription_waits/claiming.rs` (895 lines; #1311) into an
    11-line root and 6 production submodules (`attempt`, `candidates`,
    `claim_next`, `failure_episodes`, `failure_rotation`, and `quarantine`),
    preserving exact `pub(in crate::orm_subscription_waits)` visibility for
    failure-episode tracking helpers and `WaiterFailureState`.
  - `src/orm_subscription_waits/registration.rs` (784 lines; #1313) into a
    7-line root and 5 production submodules (`persist`, `preauthorize`,
    `prepare`, `register`, and `types`).
  - `src/orm_tools/consequential_execution.rs` (903 lines; #1312) into a
    7-line root and 5 production submodules (`dispatch`, `egress`, `execute`,
    `finish`, and `prepare`).
  - No public Rust API, SemVer, GraphQL SDL, webhook intake idempotency,
    approval policy, cancellation state transitions, claim fencing,
    subscription registration, consequential-execution approval consumption,
    policy or authorization fencing, feature-gate, persistence, or behavioral
    changes from these decompositions.

## Unreleased - 0.276.0

- **Internal structure (#506):** `0.257.0`–`0.275.0` are folded into this
  release.
  - Decomposed 20 monoliths into Rust 2018+ module roots with explicit
    re-exports (no glob re-exports, no `mod.rs`) and cohesive submodules; no
    effective visibility widened:
    - `src/orm_checkpoints/native.rs` (1,707 lines; #1281) into a 16-line root,
      9 production submodules (`types`, `completed_turn`, `source_persist`,
      `source_validation`, `adopt_turn`, `outcome_persist`,
      `outcome_validation`, `adopt_outcome`, and `support`), and 1 unit-test
      submodule (`tests`).
    - `src/orm_session_retention/prune.rs` (1,644 lines; #1279) into a 10-line
      root and 8 production submodules (`context`, `session`, `messages`,
      `events`, `attachments`, `proposals`, `run_checkpoints`, and
      `tool_payloads`).
    - `src/orm_runs/approval_handoff.rs` (1,146 lines; #1280) into a 9-line
      root and 7 production submodules (`claim`, `claim_validation`,
      `claim_commit`, `cancellation`, `cancellation_validation`, `reconcile`,
      and `support`).
    - `src/providers/codex_app_server/protocol_inbound.rs` (1,260 lines; #1284)
      into an 8-line root and 6 production submodules (`dispatch`, `binding`,
      `responses`, `dynamic_tools`, `item_lifecycle`, and
      `control_notifications`).
    - `src/providers/codex_app_server/run_pool.rs` (1,356 lines; #1283) into a
      15-line root and 7 production submodules (`pool`,
      `dynamic_tool_counter`, `stream_guard`, `lifecycle`, `threads`,
      `bound_turns`, and `turns`). The byte-identical `guard_turn_stream`
      helper shared by `bound_turns` and `turns` is deduplicated into a single
      definition in `stream_guard` rather than copied into each submodule; its
      body is unchanged and its effective visibility remains the
      `codex_app_server` module (`pub(super)` before, `pub(in super::super)`
      after), so no effective visibility widened.
    - `src/orm_provider_session/lifecycle.rs` (962 lines; #1282) into a 6-line
      root and 4 production submodules (`claim`, `bind`, `rebind`, and
      `disposition`), preserving exact `pub(in crate::orm_provider_session)`
      method visibility.
    - `src/orm_runs/events.rs` (1,079 lines; #1287) into a 16-line root and 5
      production submodules (`metadata`, `stream_events`, `proposal`,
      `ui_intent`, and `terminal`).
    - `src/orm_provider_session/parked_wait.rs` (1,102 lines; #1286) into a
      9-line root and 5 production submodules (`park`, `confirm`, `reclaim`,
      `cleanup`, and `validation`).
    - `src/provider_calls/dispatch.rs` (1,166 lines; #1288) into a 15-line root
      and 7 production submodules (`preflight`, `turn`, `transport`, `live`,
      `stream`, `settlement`, and `retention`).
    - `src/orm_background/reconciliation.rs` (984 lines; #1289) into a 10-line
      root and 6 production submodules (`service`, `claim`, `heartbeat`,
      `release`, `expiry`, and `retrieval_failure`).
    - `src/orm_runs/checkpoints.rs` (973 lines; #1290) into an 8-line root and
      6 production submodules (`context`, `coordinator`,
      `coordinator_validation`, `adoption`, `provider_output`, and
      `retained_response`).
    - `src/provider_calls/plan_tools.rs` (1,145 lines; #1291) into a 10-line
      root and 5 production submodules (`read_plans`, `classified_plans`,
      `supervised_plans`, `capability_surface`, and `rule_usage`).
    - `src/orm_runs/recovery.rs` (1,179 lines; #1297) into a 14-line root and 5
      production submodules (`budget_settlement`, `classification`,
      `filtering`, `lease_recovery`, and `progress`).
    - `src/orm_runs/tool_calls.rs` (868 lines; #1294) into a 7-line root and 3
      production submodules (`start`, `native_approvals`, and `finish`).
    - `src/providers/codex_app_server/protocol_actor.rs` (1,010 lines; #1298)
      into a 10-line root and 6 production submodules (`absence_scan`,
      `dynamic_tools`, `initialization`, `state`, `thread_lifecycle`, and
      `turn_dispatch`).
    - `src/providers/http.rs` (1,156 lines; #1301) into an 80-line root, 6
      production submodules (`body`, `client`, `dns`, `headers`, `model_echo`,
      and `tls`), and 4 unit-test submodules (`connect_timeout_tests`,
      `model_echo_tests`, `proxy_environment_tests`, and `tests`).
    - `src/orm_pricing.rs` (1,097 lines; #1299) into a 14-line root, 4
      production submodules (`accounting`, `limits`, `service`, and
      `validation`), and 1 SQLite unit-test submodule (`tests`).
    - `src/orm_background/submission.rs` (980 lines; #1300) into a 9-line root
      and 5 production submodules (`accept`, `ambiguity`, `prepare`,
      `service`, and `validation`).
    - `src/sessions.rs` (1,143 lines; #1303) into a 26-line root and 7
      production submodules (`bootstrap`, `context`, `inputs`,
      `mutation_root`, `query_root`, `service`, and `views`).
    - `src/orm_ui_intents.rs` (1,026 lines; #1302) into a 12-line root, 4
      production submodules (`envelope`, `limits`, `service`, and `support`),
      and 1 unit-test submodule (`tests`).
  - No public Rust API, SemVer, GraphQL SDL, feature-gate, persistence, or
    behavioral changes. `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`.

## Unreleased - 0.256.0

- **Release policy (#506):**
  - Hardened `scripts/check-release-policy.sh` so the `AI_SCHEMA_MODULE_VERSION`
    gate matches `src/persistence.rs` and all `src/persistence/*.rs`
    submodules, reads `AI_SCHEMA_MODULE_VERSION` from
    `src/persistence/schema_module.rs` with fallback to `src/persistence.rs`
    for pre-split baselines, requires an exact single un-commented
    `pub const AI_SCHEMA_MODULE_VERSION: &str = "...";` match, and fails closed
    when either version is unreadable.
  - Added `scripts/test-ai-release-policy.py` regression coverage wired into CI
    `workspace-integrity`.
  - No public Rust API, GraphQL SDL, persistence, or behavioral changes;
    `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`.

## Unreleased - 0.255.0

- **Internal structure (#506):** `0.250.0`–`0.254.0` are folded into this
  release.
  - Decomposed the 2,887-line `src/persistence.rs` monolith into a Rust 2018+
    module root (`src/persistence.rs`, 481 lines of module declarations and
    explicit visibility-preserving re-exports with zero glob re-exports and no
    `mod.rs`) and 12 cohesive submodules under `src/persistence/` (11 new:
    `audit_and_recovery`, `budget_and_usage`, `messages`, `policies`,
    `proposals_and_skills`, `provider_lifecycle`, `runs`, `schema_module`,
    `sessions`, `subscription_waiters`, and `tools_and_approvals`; plus the
    existing `tool_media` submodule updated to explicit imports).
    `scripts/generate-release-manifest.py` now reads
    `AI_SCHEMA_MODULE_VERSION` from `src/persistence/schema_module.rs`.
  - Decomposed the 1,253-line `src/local_harness.rs` monolith into a 20-line
    Rust 2018+ module root with explicit visibility-preserving re-exports and 8
    production submodules under `src/local_harness/` (`limits`,
    `registration`, `registry`, `process`, `protocol`, `driver`, `provider`,
    and `validation`).
  - Decomposed the 1,216-line `src/configuration.rs` monolith into a 37-line
    Rust 2018+ module root with explicit visibility-preserving re-exports and 6
    production submodules under `src/configuration/` (`access`, `endpoints`,
    `inputs`, `roots`, `service`, and `views`).
  - Decomposed the 1,153-line `src/agent_loop.rs` monolith into a 14-line
    Rust 2018+ module root with explicit visibility-preserving re-exports, 5
    production submodules under `src/agent_loop/` (`checkpoint`,
    `continuation`, `guard`, `stateless`, and `task_context`), and 1 unit-test
    submodule (`tests`).
  - Decomposed the 1,164-line `src/orm_rules.rs` monolith into a 14-line
    Rust 2018+ module root with explicit visibility-preserving re-exports, 4
    production submodules under `src/orm_rules/` (`current_resolver`,
    `service`, `storage`, and `support`), and 1 unit-test submodule (`tests`).
  - Decomposed the 1,139-line `src/execution.rs` monolith into a 19-line
    Rust 2018+ module root with explicit visibility-preserving re-exports and 6
    production submodules under `src/execution/` (`binding`, `bridge`,
    `executor`, `provenance`, `request`, and `targets`).
  - No public Rust API, SemVer, GraphQL SDL, table, column, index, relation,
    default value, backup-policy, local-harness registration, launcher/process
    contract, JSON-lines v2 framing, endpoint-validation, DNS-resolver,
    secret-redaction, budget-policy, pricing-catalog, loop fencing, turn/tool
    limit, checkpoint serialization/validation, stateless conversation
    evidence, prepared task-context binding, egress manifest propagation,
    current-principal rule rehydration, deployment-only rule ceiling
    enforcement, rule integrity checksum, tenant/scope lineage validation,
    target registration/validation, execution provenance, registered tool
    binding, pre-execution rejection attestation, host policy authorization,
    effect-guard verification, authorization, feature-gate, persistence, or
    behavioral changes. `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`.

## Unreleased - 0.249.0

- **Internal structure (#506):** `0.244.0`–`0.248.0` are folded into this
  release.
  - Decomposed the 1,420-line `src/orm_session_title_work.rs` monolith into a
    15-line Rust 2018+ module root with explicit visibility-preserving
    re-exports (no glob re-exports, no `mod.rs`), 7 production submodules under
    `src/orm_session_title_work/` (`limits`, `service`, `claim`,
    `open_message`, `complete`, `lease`, and `records`), and 1 SQLite unit-test
    submodule (`delegated_reference_tests`).
  - Decomposed the 1,558-line `src/rules.rs` monolith into a 24-line Rust 2018+
    module root with explicit visibility-preserving re-exports, 5 production
    submodules under `src/rules/` (`policy`, `constraints`, `resolution`,
    `usage`, and `graphql`), and 1 unit-test submodule (`tests`).
  - Decomposed the 1,511-line `src/orm_skills.rs` monolith into an 18-line
    Rust 2018+ module root with explicit visibility-preserving re-exports, 8
    production submodules under `src/orm_skills/` (`types`, `service`,
    `mutations`, `resolution`, `legacy_schemas`, `views`, `validation`, and
    `support`), and 2 unit-test submodules (`schema_bound_tests` and
    `protection_diagnostic_tests`).
  - Decomposed the 1,387-line `src/orm_usage_rollup.rs` monolith into a
    16-line Rust 2018+ module root with explicit visibility-preserving
    re-exports and 9 production submodules under `src/orm_usage_rollup/`
    (`aggregation`, `details`, `external_record`, `ingestion`, `limits`,
    `normalization`, `rollup`, `service`, and `validation`).
  - Decomposed the 1,491-line `src/usage_rollup.rs` monolith into a 54-line
    Rust 2018+ module root with explicit visibility-preserving re-exports, 9
    production submodules under `src/usage_rollup/` (`constants`, `types`,
    `query`, `detail_filter`, `views`, `external_ingestion`, `service`,
    `graphql`, and `time_bucket`), and 1 unit-test submodule (`tests`).
  - Decomposed the 1,303-line `src/providers/openai_compatible.rs` monolith
    into a 14-line Rust 2018+ module root with explicit visibility-preserving
    re-exports, 2 production submodules under
    `src/providers/openai_compatible/` (`config` and `provider`), and 3
    unit-test submodules (`tests_support`, `tests_profile_and_continuation`,
    and `tests_dns`).
  - No public Rust API, SemVer, GraphQL SDL, title-work leasing, first-message
    opening, principal reauthorization, hierarchical rule narrowing, lineage
    validation, rule fingerprinting, cumulative run-usage enforcement, skill
    publication/versioning, schema bound validation, legacy schema scan,
    content protection, 5-channel usage detail reporting, IANA-timezone rollup
    aggregation, external usage consent verification or ingestion, egress,
    TLS, header, auth, streaming/SSE, tool-call/stateless-replay,
    endpoint-authorization, DNS pinning, proxy-ordering, secret-validation,
    authorization, feature-gate, persistence, or behavioral changes.
    `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`.

## Unreleased - 0.243.0

- **Internal structure (#506):** `0.238.0`–`0.242.0` are folded into this
  release.
  - Decomposed the 1,957-line `src/provider_session.rs` monolith into a
    52-line Rust 2018+ module root with explicit visibility-preserving
    re-exports (no glob re-exports, no `mod.rs`), 8 production submodules under
    `src/provider_session/` (`identity`, `limits`, `binding`, `rebind`,
    `claim`, `wait`, `cleanup`, and `service`), and 1 unit-test submodule
    (`tests`).
  - Decomposed the 1,823-line `src/tools.rs` monolith into a 21-line Rust
    2018+ module root with explicit visibility-preserving re-exports, 7
    production submodules under `src/tools/` (`authorization`, `catalog`,
    `policy`, `projection`, `registration`, `target_policy`, and
    `validation`), and 1 unit-test submodule (`tests`).
  - Decomposed the 1,779-line `src/entity_references.rs` monolith into a
    67-line Rust 2018+ module root with explicit visibility-preserving
    re-exports, 6 production submodules under `src/entity_references/`
    (`types`, `registry`, `handles`, `envelopes`, `dispatch`, and `delivery`),
    and 1 unit-test submodule (`tests`).
  - Decomposed the 1,771-line `src/providers/ollama.rs` monolith into a 19-line
    Rust 2018+ module root with explicit visibility-preserving re-exports, 5
    production submodules under `src/providers/ollama/` (`constants`,
    `config`, `provider`, `request`, and `normalizer`), and 4 unit-test
    submodules (`tests_support`, `tests_request_mapping`, `tests_normalizer`,
    and `tests_streaming_and_transport`).
  - Decomposed the 1,674-line `src/providers/grok_acp_provider.rs` monolith
    into a 17-line Rust 2018+ module root with explicit visibility-preserving
    re-exports, 6 production submodules under
    `src/providers/grok_acp_provider/` (`registration`, `prompt_input`,
    `process`, `provider`, `dispatch`, and `deletion`), and 1 unit-test
    submodule (`tests`), preserving `grok_acp_provider::tests::registration`
    and all unit tests verbatim.
  - Decomposed the 1,510-line `src/orm_proposals.rs` monolith into a 14-line
    Rust 2018+ module root with explicit visibility-preserving re-exports, 6
    production submodules under `src/orm_proposals/` (`types`, `service`,
    `persist`, `review`, `outcome`, and `support`), and 1 SQLite unit-test
    submodule (`tests`).
  - No public Rust API, SemVer, GraphQL SDL, provider-session binding,
    wait-parking, static-offering reset, cleanup, tool registration,
    projection, validation, target policy, entity-reference resolution,
    redaction, egress-reservation, freshness-deadline delivery, endpoint
    authorization, request mapping, NDJSON stream normalization, output-limit
    handling, DNS pinning, registration/capability-binding fencing, single-use
    prompt-input handling, process-slot capacity, cancellation/deletion
    lifecycle, proposal staging/fencing, content protection, provenance/expiry
    validation, human review, applied outcome recording, tenant/principal
    authorization, feature-gate, persistence, or behavioral changes.
    `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`.

## Unreleased - 0.237.0

- **Internal structure (#506):** `0.232.0`–`0.236.0` are folded into this
  release.
  - Decomposed the 2,630-line `src/providers/anthropic.rs` monolith into a
    20-line Rust 2018+ module root with explicit visibility-preserving
    re-exports (no glob re-exports, no `mod.rs`), 6 production submodules under
    `src/providers/anthropic/` (`config`, `constants`, `normalizer`,
    `provider`, `request`, and `transport`), and 4 unit-test submodules
    (`tests_support`, `tests_request_and_config`, `tests_normalizer`, and
    `tests_transport`).
  - Decomposed the 2,523-line `src/runtime.rs` monolith into a 35-line Rust
    2018+ module root with explicit visibility-preserving re-exports, 11
    production submodules under `src/runtime/` (`approval_binding`, `builder`,
    `compaction`, `core`, `egress`, `mutations`, `provider_dispatch`,
    `provider_lifecycle`, `readiness`, `tools`, and `types`), and 2 unit-test
    submodules (extracted `mutation_binding_tests` and existing SQLite-gated
    `dependent_effect_guard_tests`).
  - Decomposed the 2,436-line `src/remote_execution.rs` monolith into a
    25-line Rust 2018+ module root with explicit visibility-preserving
    re-exports, 6 production submodules under `src/remote_execution/`
    (`policy`, `capability`, `delegation`, `authority`, `adapter`, and
    `validation`), and 4 unit-test submodules (`tests_support`,
    `tests_delegation`, `tests_mutations`, and `tests_authority`).
  - Decomposed the 2,251-line `src/orm_session_triage.rs` monolith into a
    22-line Rust 2018+ module root with explicit visibility-preserving
    re-exports and 9 production submodules under `src/orm_session_triage/`
    (`limits`, `service`, `reads`, `mutations`, `visits`, `snooze_wakeup`,
    `hooks`, `events`, and `views`).
  - Decomposed the 2,140-line `src/providers/chat_completions.rs` monolith into
    a 25-line Rust 2018+ module root with explicit visibility-preserving
    re-exports, 5 production submodules under
    `src/providers/chat_completions/` (`constants`, `config`, `request`,
    `normalizer`, and `provider`), and 4 unit-test submodules (`tests_support`,
    `tests_normalizer`, `tests_streaming`, and `tests_security`).
  - Decomposed the 2,063-line `src/orm_context_compaction.rs` monolith into a
    24-line Rust 2018+ module root with explicit visibility-preserving
    re-exports, 8 production submodules under `src/orm_context_compaction/`
    (`types`, `payloads`, `service`, `prepare`, `persist`, `load`, `store`, and
    `validation`), and 2 unit-test submodules (`tests_support` and `tests`).
  - No public Rust API, SemVer, GraphQL SDL, egress, TLS, header, auth,
    streaming/SSE, tool-call/tool-replay, readiness/start-gate,
    approval-binding, dependent-effect guard, provider dispatch/lifecycle,
    delegated-authority issuance, capability-binding, mutation-policy,
    endpoint-authorization, secret-validation, session triage, visit/unread
    tracking, snooze-wakeup, inbox-event metadata, context-compaction,
    checkpoint-chain loading, entity-reference handle redaction,
    authorization, feature-gate, persistence, or behavioral changes.
    `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`.

## Unreleased - 0.231.0

- **Internal structure (#506):** `0.229.0`–`0.230.0` are folded into this
  release.
  - Decomposed the 2,807-line `src/providers/grok_acp_wire.rs` monolith into a
    27-line Rust 2018+ module root with explicit visibility-preserving
    re-exports (no glob re-exports, no `mod.rs`), 5 production submodules under
    `src/providers/grok_acp_wire/` (`transport`, `process`, `notifications`,
    `prompt`, and `session`), and 5 unit-test submodules (`tests_support`,
    `tests_resolved_writes`, `tests_protocol`,
    `tests_notifications_and_retries`, and Unix-gated `tests_live`). The
    `#[cfg(test)]` `grok_acp_wire::tests` module keeps re-exporting
    `ExecutorWireFactory` and `ReferenceWireFactory` under
    `#[cfg(feature = "sqlite")]`.
  - Decomposed the 2,670-line `src/orm_checkpoints.rs` monolith into a 21-line
    Rust 2018+ module root with explicit visibility-preserving re-exports, 8
    new production submodules under `src/orm_checkpoints/` (`types`,
    `payloads`, `service`, `support`, `supervised_turn`, `supervised_batch`,
    `persist`, and `adopt`) alongside the 2 existing production submodules
    (`native` and `tool_media`, now using explicit imports instead of
    `use super::*;`), and 1 unit-test submodule (`canonical_argument_tests`).
  - Decomposed the 2,598-line `src/orm_attachments.rs` monolith into a 16-line
    Rust 2018+ module root with explicit visibility-preserving re-exports and 8
    production submodules under `src/orm_attachments/` (`limits`, `service`,
    `lifecycle`, `upload`, `cleanup`, `artifact_cleanup`,
    `provider_resolution`, and `support`). The crate-private `map_protection`
    helper is re-exported from the root only under `#[cfg(test)]`.
  - No public Rust API, SemVer, GraphQL SDL, wire framing, process lifecycle,
    resolved-write fence, timeout/EOF, notification/retry, checkpoint
    adoption/protection, native checkpointing, tool-media handling, attachment
    upload/validation/scan, quarantine promotion, cleanup, provider-file
    deletion, provider attachment resolution, storage authorization,
    feature-gate, persistence, or behavioral changes.
    `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`.

## Unreleased - 0.228.0

- **Internal structure (#506):** `0.226.0`–`0.227.0` are folded into this
  release.
  - Decomposed the 3,166-line `src/orm_runtime_recovery.rs` monolith into a
    41-line Rust 2018+ module root with explicit visibility-preserving
    re-exports (no glob re-exports, no `mod.rs`), 8 production submodules under
    `src/orm_runtime_recovery/` (`types`, `anchor`, `fencing`, `ledger`,
    `readiness`, `closure`, `restore`, and `acknowledgement`), 1 crate-internal
    test helper submodule (`test_epochs`), and 4 SQLite unit-test submodules
    (`tests_support`, `tests_upgrades`, `tests_restore_and_ledger`, and
    `tests_anchor`).
  - Decomposed the 2,904-line `src/orm_sessions.rs` monolith into a 20-line
    Rust 2018+ module root with explicit visibility-preserving re-exports, 9
    production submodules under `src/orm_sessions/` (`types`, `service`,
    `bootstrap`, `reads`, `lifecycle`, `mutations`, `messages`,
    `entity_references`, and `support`), and 2 unit-test submodules
    (`bootstrap_snapshot_tests` and `bootstrap_window_tests`).
  - Decomposed the 2,909-line `src/orm_budget.rs` monolith into a 26-line Rust
    2018+ module root with explicit visibility-preserving re-exports, 9
    production submodules under `src/orm_budget/` (`types`, `service`,
    `reserve`, `reconcile`, `settlement`, `validation`, `usage`, `periods`, and
    `records`), and 3 SQLite unit-test submodules (`tests_support`,
    `tests_reservation`, and `tests_reconciliation`).
  - No public Rust API, SemVer, GraphQL SDL, runtime-epoch anchor,
    restore-application, closure-count, session lifecycle, budget reservation,
    settlement, reclamation, authorization, feature-gate, persistence, or
    behavioral changes. `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`.

## Unreleased - 0.225.0

- **Internal structure (#506):** `0.223.0`–`0.224.0` are folded into this
  release.
  - Decomposed the 4,300-line `src/provider.rs` monolith into a 51-line Rust
    2018+ module root with explicit visibility-preserving re-exports (no glob
    re-exports, no `mod.rs`), 9 production submodules under `src/provider/`
    (`adapter`, `background`, `capabilities`, `context`, `dynamic_tools`,
    `errors`, `events`, `request`, and `tools`), and 2 unit-test submodules
    (`safe_failure_tests` and SQLite-gated `tool_offer_tests`).
  - Decomposed the 3,588-line `src/orm_restore.rs` monolith into a 23-line
    Rust 2018+ module root with explicit visibility-preserving re-exports, 6
    production submodules under `src/orm_restore/` (`limits`, `collector`,
    `facts`, `attachment_audit`, `policy_audit`, and `support`), and 4 SQLite
    test submodules (`tests_support`, `tests_attachments`, `tests_policies`,
    and `tests_collector`).
  - Decomposed the 3,311-line `src/orm_configuration.rs` monolith into a
    26-line Rust 2018+ module root with explicit visibility-preserving
    re-exports, 9 production submodules under `src/orm_configuration/`
    (`types`, `audit`, `service`, `secret_cleanup`, `provider_profile_policy`,
    `provider_profiles`, `policies`, `budget_policies`, and
    `budget_reclamation`), and an extracted SQLite unit-test submodule
    (`src/orm_configuration/tests.rs`) alongside
    `src/orm_configuration_provider_profile_tests.rs` (updated to explicit
    imports).
  - No public Rust API, SemVer, GraphQL SDL, error-sanitization,
    restore-fact collection, attachment-metadata audit, policy-audit,
    authorization, recent-MFA, provider-profile endpoint validation,
    secret-cleanup, budget-policy, budget-reclamation, feature-gate,
    persistence, or behavioral changes. `AI_SCHEMA_MODULE_VERSION` remains
    `0.90.0`.

## Unreleased - 0.222.0

- **Internal structure (#506):** `0.220.0`–`0.221.0` are folded into this
  release.
  - Decomposed the 5,682-line `src/providers/openai.rs` monolith into a 34-line
    Rust 2018+ module root with explicit visibility-preserving re-exports (no
    glob re-exports, no `mod.rs`), 8 production submodules under
    `src/providers/openai/` (`constants`, `config`, `transport`, `deletion`,
    `request`, `background`, `normalizer`, and `provider`), and 6 unit-test
    submodules (`tests_support`, `tests_background`, `tests_deletion`,
    `tests_normalizer`, `tests_request_mapping`, and
    `tests_streaming_and_transport`).
  - Decomposed the 5,163-line `src/orm_tools.rs` monolith into a 34-line Rust
    2018+ module root with explicit visibility-preserving re-exports, 10 new
    production submodules under `src/orm_tools/` (`types`, `support`,
    `application`, `unexecuted_failure`, `broker_support`, `broker`,
    `execution`, `consequential`, `consequential_native`, and
    `consequential_execution`) alongside the 3 existing production submodules
    (`media`, `native_preflight`, and `task_context`), and 1 unit-test
    submodule (`broker_correction_tests`).
  - Decomposed the 5,010-line `src/orm_supervised_coordinator.rs` monolith into
    a 33-line Rust 2018+ module root with explicit visibility-preserving
    re-exports, 10 new production submodules under
    `src/orm_supervised_coordinator/` (`types`, `plan`, `boundaries`,
    `coordinator`, `lifecycle`, `execution`, `mutations`, `replan`,
    `heartbeat`, and `completion`) alongside the 1 existing production
    submodule (`native`, updated to explicit imports), and 4 unit-test
    submodules (`tests_support`, `tests_lifecycle`,
    `tests_guards_and_refusals`, and `tests_heartbeats_and_planning`).
  - No public Rust API, SemVer, GraphQL SDL, egress, TLS, header, auth,
    authorization, tenant/session scoping, tool-call, streaming,
    background-response, deletion, consequential-tool-call, approval-preview,
    idempotency, supervised approval, automatic-mutation, resume, checkpoint,
    lease, native-control, unstarted-replan, persistence, or behavioral
    changes. `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`.

## Unreleased - 0.219.0

- **Internal structure (#506):** `0.217.0`–`0.218.0` are folded into this
  release.
  - Decomposed the 6,122-line `src/orm_approvals.rs` monolith into a 35-line
    Rust 2018+ module root with explicit visibility-preserving re-exports (no
    glob re-exports, no `mod.rs`), 9 production submodules under
    `src/orm_approvals/` (`types`, `service`, `request`, `consume`, `views`,
    `decisions`, `wait_reconciliation`, `wait_linkage`, and `support`), and 5
    SQLite test submodules (`tests_support`, `tests_access`,
    `tests_lifecycle`, `tests_restore`, and `tests_wait_reconciliation`).
  - Decomposed the 5,452-line `src/orm_background.rs` monolith into a 24-line
    Rust 2018+ module root with explicit visibility-preserving re-exports (no
    glob re-exports, no `mod.rs`) and 8 production submodules under
    `src/orm_background/` (`types`, `submission`, `reconciliation`,
    `retrieval`, `terminal`, `terminal_replay`, `receipts`, and `graph`),
    preserving every `#[cfg(...)]` gate.
  - Decomposed the 5,920-line `src/orm_coordinator.rs` monolith into a 38-line
    Rust 2018+ module root with explicit visibility-preserving re-exports (no
    glob re-exports, no `mod.rs`), 11 production submodules under
    `src/orm_coordinator/` (`types`, `plan`, `boundaries`, `checkpoints`,
    `dynamic_tools`, `coordinator`, `adoption`, `execution`, `tool_batch`,
    `heartbeat`, and `completion`), and 4 SQLite test submodules
    (`tests_support`, `tests_chat_and_refusals`, `tests_retained_sessions`,
    and `tests_tools_and_checkpoints`). The coordinator turn loop now calls
    two extracted private helpers, `prepare_initial_turn` and
    `execute_tool_batch`, with identical behavior.
  - No public Rust API, SemVer, GraphQL SDL, authorization, tenant/session
    scoping, approval-consumption, restore replay guard, wait-reconciliation,
    lifetime-ceiling, background-submission, fencing, reconciliation,
    retrieval, webhook receipt, terminal-outcome, checkpoint, recovery,
    turn-planning, provider-session deferral, persistence, or behavioral
    changes. `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`.

## Unreleased - 0.216.0

- **Internal structure (#506):** `0.215.0` is folded into this release.
  - Decomposed the 6,039-line `src/orm_provider_session.rs` monolith into a
    32-line Rust 2018+ module root with explicit visibility-preserving
    re-exports (no glob re-exports, no `mod.rs`), 10 production submodules
    under `src/orm_provider_session/` (`record`, `service`, `cursor`,
    `lifecycle`, `turns`, `parked_wait`, `cleanup`, `static_offering`,
    `validation`, and `audit`), and 3 SQLite test submodules
    (`tests_support`, `tests_parked_wait`, and `tests_cleanup_and_binding`).
  - Decomposed the 7,355-line `src/capability_delivery.rs` monolith into a
    56-line Rust 2018+ module root with explicit visibility-preserving
    re-exports (no glob re-exports, no `mod.rs`), 10 production submodules
    under `src/capability_delivery/` (`arguments`, `authority`, `binding`,
    `broker`, `broker_dispatch`, `contracts`, `limits`, `session`, `surface`,
    and `turn`), and 5 unit-test submodules (`tests_support`,
    `tests_delivery_surface`, `tests_discovery_authority`,
    `tests_cache_and_drift`, and `tests_broker_v2_and_static`).
  - No public Rust API, SemVer, GraphQL SDL, authorization, tenant,
    session-binding, fingerprint, rebind, deletion, capability-filtering,
    manifest-pinning, disclosure, persistence, or behavioral changes.
    `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`.

## Unreleased - 0.214.0

- **Internal structure and facade hygiene (#506):** `0.211.0`–`0.213.0` are
  folded into this release.
  - Decomposed the 18,694-line `src/provider_calls.rs` monolith into a 33-line
    Rust 2018+ module root with explicit visibility-preserving re-exports (no
    glob re-exports, no `mod.rs`), 10 new production submodules under
    `src/provider_calls/` (`limits`, `plan`, `plan_tools`, `usage`, `result`,
    `dynamic_tools`, `executor`, `retained_turn`, `dispatch`, `egress`,
    alongside the existing `static_offering`, `tool_media`,
    `tool_source_delivery`, and `maintenance`), and a 77-line SQLite test
    harness root (`src/provider_calls/tests.rs`) with 12 new cohesive test
    submodules under `src/provider_calls/tests/` (`mocks`, `fixtures`,
    `classified_mutations_tests`, `background_reconciliation_tests`,
    `background_submission_tests`, `read_capabilities_tests`,
    `execution_lifecycle_tests`, `broker_tests`, `native_approval_tests`,
    `dynamic_tool_wire_tests`, `continuation_tests`,
    `supervised_mutation_tests`).
  - Decomposed the 18,624-line `src/providers/codex_app_server.rs` monolith
    into a 62-line Rust 2018+ module root with explicit visibility-preserving
    re-exports, 11 production submodules under
    `src/providers/codex_app_server/` (`constants`, `registration`,
    `turn_input`, `provider`, `process`, `run_pool`, `web_search`,
    `protocol_wire`, `protocol_actor`, `protocol_inbound`,
    `schema_projection`), and 7 test submodules (`tests`, `tests_support`,
    `tests_version_readiness`, `tests_registration_and_projection`,
    `tests_lifecycle_and_pool`, `tests_protocol_web_search_and_timing`,
    `tests_protocol_actor`, alongside the existing `codex_tool_media.rs`),
    preserving documented live-CLI `--exact` test paths.
  - Decomposed the 7,477-line `src/orm_subscription_waits.rs` monolith into a
    28-line Rust 2018+ module root with explicit visibility-preserving
    re-exports, 10 production submodules under `src/orm_subscription_waits/`
    (`types`, `service`, `adapters`, `auth`, `support`, `registration`,
    `claiming`, `processing`, `outcomes`, `adoption`), and 4 test submodules
    (`tests_support`, `tests_lifecycle`, `tests_conditions`,
    `tests_claim_quarantine`).
  - Replaced all 35 remaining crate-root `pub use ...::*;` glob re-exports in
    `crates/graphql-orm-ai/src/lib.rs` (34 internal modules, including all
    provider-feature-gated `providers` re-exports, plus the unconditional
    `graphql_orm_ai_tool_profiles` workspace crate re-export) with explicit
    visibility-preserving `pub use <module>::{...};` lists, reducing crate-root
    globs from 35 to 0 while preserving every `#[cfg(...)]` gate.
  - No public Rust API, SemVer, GraphQL SDL, authorization, tenant, egress,
    budget, fencing, protocol, persistence, or behavioral changes.
- **No schema changes:** `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`.

## Unreleased - 0.210.0

- **Internal facade hygiene (explicit crate-root re-exports, #506):**
  - Replaced 45 crate-root `pub use <module>::*;` glob re-exports in
    `crates/graphql-orm-ai/src/lib.rs` (32 `orm_*` modules including
    `provider-openai-core`-gated `orm_background` and `orm_webhooks`, plus 13
    non-ORM modules including `local-harness`-gated `local_harness`) with
    explicit visibility-preserving `pub use <module>::{...};` lists, reducing
    crate-root globs from 80 to 35 while preserving every `#[cfg(...)]` gate.
  - Zero public Rust API, GraphQL SDL, authorization, or persistence changes
    (`AI_SCHEMA_MODULE_VERSION` remains `0.90.0`).

## Unreleased - 0.209.0

- **Internal structure (`orm_runs` and `orm_session_retention` module
  decompositions, #506):** `0.208.0` is folded into this release; versions
  `0.205.0`–`0.207.0` are reserved on `next/breaking`.
  - Decomposed the 12,344-line `src/orm_runs.rs` monolith into a 58-line module
    root with explicit visibility-preserving re-exports (no glob re-exports),
    11 production submodules under `src/orm_runs/` (`types`, `prepared`,
    `lifecycle`, `checkpoints`, `events`, `tool_calls`, `approvals`,
    `approval_handoff`, `recovery`, `dependents`, `fencing`, alongside the
    existing `native_checkpoints` and `tool_media`), and 4 test submodules
    (`checkpoint_parity`, `tests`, `tests_recovery_policy`,
    `tests_native_approvals`).
  - Decomposed the 10,766-line `src/orm_session_retention.rs` monolith into a
    36-line module root with explicit visibility-preserving re-exports, 10
    production submodules under `src/orm_session_retention/` (`support`,
    `limits`, `service`, `prune`, `tool_cleanup`, `provider_session`,
    `finalize`, `checkpoints`, `expired_checkpoints`, `validation`, alongside
    the existing `native_checkpoints` and `stored_responses`), and 6 SQLite test
    submodules (`tests_support`, `tests_session_pruning`, `tests_attachments`,
    `tests_native_checkpoints`, `tests_stored_responses`,
    `tests_tool_and_raw`).
  - No public Rust API, SemVer, GraphQL SDL, authorization, fencing,
    retention, persistence, or behavioral changes.
- **No schema changes:** `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`.

## Unreleased - 0.204.0

- **Performance (set-based retention deletes, #1035):**
  - Switched `OrmAiSessionRetentionService` chunked key deletes
    (`delete_ids_exact` and `AiSessionTitleMutationRecord` cleanup) from
    per-row `delete_where` loops to single-statement bounded set deletes
    (`MutationContext::delete_keys_set_bounded` in `RETENTION_BATCH_SIZE = 200`
    chunks) across the 10 internal retention tables, preserving exact
    deleted-row-count verification, CAS version fences, `StateMachine`
    transaction atomicity, and artifacts-before-attachments ordering across
    SQLite, PostgreSQL, and MSSQL.
- **Hardening and test coverage (#1035):**
  - Added an explicit defense-in-depth `record.session_id == session_id` check
    in `OrmAiApprovalService::approvals` and `view_in_authorized_session`
    before preview decryption or evidence assembly.
  - Expanded `OrmAiRunService::load_claim_candidates` tests to pin exclusion of
    non-claimable `running` runs with null and due `next_attempt_at` values.
  - Consolidated 27 unreferenced standalone integration test files under
    `crates/graphql-orm-ai/tests/` into 3 module suites
    (`ai_contracts_and_graphql`, `ai_sqlite_capabilities`, and
    `ai_sqlite_orm_services`), reducing integration test binaries from 44 to 20
    while keeping all workflow-, owned-database-, supply-chain-, and
    docs-referenced test binaries untouched.
- **Docs (#1127, #1137):**
  - Updated stale rustdoc notes on `AiHarnessDiscoveryService::resolve_harnesses`
    and `OrmAiExternalUsageIngestionService` now that
    `LocalHarnessControlPlaneHost` in `graphql-orm-ai-harnesses` `0.4.0+`
    implements selective `resolve_harnesses`.
- **No schema changes:** `AI_SCHEMA_MODULE_VERSION` remains `0.90.0` (version
  `0.203.0` is reserved on `next/breaking`).

## Unreleased - 0.202.0

- **Fixed (SSE stream framing and buffer shifting, #1035):**
  - Replaced quadratic `Vec::drain` buffer shifting and per-frame heap `Vec`
    allocations in `SseDecoder::push_frames` with bounded partial-frame
    completion plus zero-copy cursor scanning over incoming chunks.
  - Enforced `maximum_event_bytes` per individual SSE event rather than against
    the total multi-event HTTP/2 chunk length, so valid multi-event chunks
    exceeding the per-event ceiling succeed while any single complete or
    incomplete event above the bound is still rejected fail-closed.
  - Fixed `find_sse_delimiter` to return the earliest `\n\n` or `\r\n\r\n`
    delimiter in a single pass instead of scanning the entire buffer for `\n\n`
    before checking `\r\n\r\n`, preventing mixed-delimiter frames in the same
    chunk from being concatenated.
- **Performance (retention batching, run claim contention, and approval listing, #1035):**
  - Batched sequential per-row deletes (`delete_where` chunked at 200 IDs with
    exact deleted-row-count verification) and N+1 lookups across
    `OrmAiSessionRetentionService` (`prune_session`, `finalize_deleted_session`,
    and `purge_terminal_subscription_waits`), preserving transaction atomicity,
    CAS fences, and SQLite/PostgreSQL/MSSQL compatibility.
  - Combined `load_claim_candidates` in `OrmAiRunService` from 4 sequential
    queries into 1 query on SQLite/PostgreSQL (and 2 state-indexed queries on
    MSSQL to preserve SQL Server index-seek shapes) and replaced bare
    `tokio::task::yield_now()` retry spins in `claim_next` and
    `retry_transaction` with bounded jittered exponential backoff (1–32 ms).
  - Eliminated N+1 session, policy, tool-call, and run lookups in
    `OrmAiApprovalService::approvals` (and duplicate tool-call lookup in
    `view`) by resolving the session protection policy once per page and
    batch-loading referenced tool calls and runs while keeping per-approval
    preview verification and bound-approval access checks intact.
- **No schema changes:** `AI_SCHEMA_MODULE_VERSION` remains `0.90.0` (version
  `0.201.0` is reserved on `next/breaking`).

## Unreleased - 0.200.0

- **Changed (scope persistence bounds across backends, #1124):** tightened
  shared `AiScope` validation across budget, usage, usage-rollup,
  configuration, pricing, sessions, skills, rules, egress, and tool-context
  services with exported constants `AI_SCOPE_KIND_MAX_UTF8_BYTES` (`128`),
  `AI_SCOPE_COMPONENT_MAX_UTF8_BYTES` (`512`),
  `AI_SCOPE_COMPONENT_MAX_UTF16_UNITS` (`450`, matching MSSQL
  `NVARCHAR(450)`), and `AI_SCOPE_MAX_COMBINED_UTF16_BYTES` (`1_536` UTF-16
  bytes / `768` combined UTF-16 units across `kind`, `id`, and optional
  `tenant_id`). Over-long scopes now fail closed with typed
  `AiError::InvalidInput` before any database write on SQLite, PostgreSQL, and
  MSSQL instead of exceeding SQL Server's 1,700-byte nonclustered index key
  limit on `idx_graphql_orm_ai_budget_reservations_scope_state`. Egress
  (`orm_egress.rs`) and tool-call contexts (`orm_tools.rs`) tighten from the
  previous 1,024-byte `scope.id` cap to 450 UTF-16 units and now validate
  `tenant_id`. Existing SQLite/PostgreSQL rows stored with over-bound scopes
  remain readable through retention/export (`orm_session_retention.rs` keeps the
  legacy 128/512/512 read bounds) but fail later writes, sends, or budget
  reservations with `AiError::InvalidInput`.
- **Added (injectable session clock, #1126):** added additive builder
  `OrmAiSessionService::with_clock(Arc<dyn Clock>)` (defaulting to
  `SystemClock`) so hosts and tests can share one clock across session and run
  services without wall-clock skew; also aligned remaining secret-cleanup and
  content-protection timestamps in `OrmAiConfigurationService` with its
  injected `Clock`.
- **Fixed / Added (usage rollups & external ingestion follow-ups, #1127):**
  - Made `OrmAiExternalUsageIngestionService::ingest_external_usage` atomic on
    payload conflict partway through a batch (rolling back earlier inserts in
    the same transaction before returning `AiError::Conflict`).
  - Matched `OrmErrorCode::ConstraintViolation` (in addition to
    `OrmErrorCode::Conflict`) in the concurrent-duplicate ingestion retry loop,
    verified with real concurrent duplicate-ingest tests on owned PostgreSQL
    and MSSQL lanes.
  - Added additive default trait method
    `AiHarnessDiscoveryService::resolve_harnesses(&self, principal, scope, instance_ids)`
    (defaulting to `list_harnesses` filtered to `instance_ids`) and updated
    `OrmAiExternalUsageIngestionService` to resolve and validate only harness
    instances referenced by the batch. Filtering isolates unrelated invalid or
    duplicate *entries* returned by discovery implementations (while still
    rejecting invalid, duplicate, disabled, mismatched, unknown, or unconsented
    referenced instances), whereas hosts whose `list_harnesses` fails as a
    whole when an unrelated probe errors must override `resolve_harnesses`
    (overriding `resolve_harnesses` on the bundled
    `LocalHarnessControlPlaneHost` in `graphql-orm-ai-harnesses` is tracked as
    follow-up `#1137`).
  - Added `Default` and `AiUsageDetailView::new(...)` for host construction of
    detail pages.
  - Clarified rustdoc and docs for `max_rows_scanned` (bounds matched rows, not
    raw database rows scanned), `idx_graphql_orm_ai_usage_entries_created_id`
    (`(created_at DESC, id DESC)`, recommending `created_from`/`created_to` on
    `aiUsageDetails`), bundled IANA tzdb version (`2026f` via
    `jiff-tzdb 0.1.10`, governed by consumer `Cargo.lock`), pre-transaction
    consent-check TOCTOU semantics, and `AiHarnessDiscoveryService` as a
    trusted host boundary.
- **Fixed (subscription-wait claim follow-ups, #1128):**
  - Removed the artificial 8-per-pass cap on failure-rotation writes in
    `OrmAiSubscriptionWaitService::claim_next`; rotation writes are now bounded
    directly by `AiSubscriptionWaitLimits::maximum_candidate_scan()`.
  - Changed repeat-failure warning cooldown to a true per-waiter 60-second rate
    limit rather than suppressing warnings permanently when retried faster than
    the cooldown interval.
  - Added best-effort, per-service-instance auditing for mid-episode
    failure-kind transitions (for example
    `ai.subscription_wait.claim_candidate_failed` transitioning to
    `ai.subscription_wait.claim_quarantine_failed`) using an in-memory map
    capped at 1,024 waiters (writing at most one durable audit row per distinct
    failure kind per episode on a given service instance so oscillating failure
    kinds cannot cause unbounded audit growth; transitions across separate
    worker processes, restarts, or after state eviction are not re-audited).
- **No schema changes:** `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`.

## Unreleased - 0.196.0

- **Fixed (tests only):** the session triage integration tests no longer fail
  intermittently when a wall-clock second boundary passes between fixture
  setup and a sent message. The fixture clock is moved up to the wall clock
  after the session service stamps rows that clock-driven services compare. No
  library behaviour, API, SDL or schema changes.

## Unreleased - 0.195.0

- **Added:** AI harness control plane Phase 2 usage token sub-channels, bounded
  IANA-timezone rollup queries, 5-channel detail views, and consent-gated
  external usage ingestion (#1055, ADR-0016), bumping
  `AI_SCHEMA_MODULE_VERSION` from `0.88.0` to `0.90.0` with strictly additive
  schema changes across SQLite, PostgreSQL, and MSSQL while leaving
  `AiUsageView` and `AiUsageService` unchanged:
  - **Persistence (`0.90.0`, strictly additive on SQLite, PostgreSQL, and MSSQL):**
    added defaulted `cache_write_input_tokens` (`default = 0`) and
    `reasoning_output_tokens` (`default = 0`), nullable `harness_kind`,
    `provider_instance_id`, and `cache_savings_microunits`, and non-string
    composite index `idx_graphql_orm_ai_usage_entries_created_id`
    (`created_at DESC, id DESC`, leaving existing `scope_kind`/`scope_id`/
    `tenant_id` column types unaltered so SQL Server upgrades emit zero
    `AlterColumn` or destructive steps) to `graphql_orm_ai_usage_entries`; added
    append-only table `graphql_orm_ai_external_usage_entries` with
    scope-isolated unique `(scope_key, dedupe_key)` and composite index
    `idx_graphql_orm_ai_external_usage_scope_recorded`.
  - **5-channel budget reconciliation & pricing breakdown:** added
    `#[non_exhaustive]` `AiUsageRecordingDetails` (with `new()` and `.with_*`
    builders) and default trait method
    `AiBudgetService::reconcile_with_usage_details` (implemented on
    `OrmAiBudgetService` with sub-channel validation, conflict checking on
    non-default replays, and automatic integer `cache_savings_microunits`
    derivation from the bound immutable `AiPricingPolicyRecord` that degrades to
    `None` on derivation error rather than aborting the budget commit); added
    `#[non_exhaustive]` `AiPricingCostBreakdown`,
    `AiPricingPolicyView::estimate_cache_savings_microunits`, and
    `AiPricingPolicyView::estimate_cost_breakdown`. Built-in provider loops in
    `graphql-orm-ai` continue calling `reconcile` (recording `0` for
    cache-write/reasoning and `None` for harness attribution while still
    deriving `cache_savings_microunits`); hosts call
    `reconcile_with_usage_details` or `AiExternalUsageIngestionService` for full
    5-channel and harness attribution.
  - **Bounded IANA-timezone rollups & 5-channel details:** added
    `AiUsageRollupService`, `OrmAiUsageRollupService`, `AiUsageRollupLimits`,
    composable `AiUsageRollupQueryRoot` (`aiUsageRollup`, `aiUsageDetails`,
    registered as AI control-plane roots), and `#[non_exhaustive]` query,
    filter, enum, and view types (`AiUsageRollupQueryInput` /
    `AiUsageRollupQuery`, `AiUsageDetailFilterInput` / `AiUsageDetailFilter`,
    `AiUsageRollupView`, `AiUsageRollupBucketView`, `AiUsageRollupTotalsView`,
    `AiUsageDetailView` / `AiUsageDetailEdge` / `AiUsageDetailConnection`).
    Supports `<= 366 days` intervals, bundled IANA timezone `Hour`/`Day`
    bucketing via `jiff` + `jiff-tzdb` (handling 23h/25h DST days, repeated
    fall-back hours, and half-hour/mid-hour transitions; accepts IANA tzdb
    identifiers including aliases and `Etc/GMT*`, rejecting raw `±HH:MM`
    offsets), grouping by `Source`, `ProviderKind`, `HarnessKind`,
    `ProviderInstanceId`, `ProviderModel`, and `PrincipalSubject`
    (redacted/omitted under `OwnPrincipal`), exact top-level
    `distinct_session_count`, and fail-closed `AiUsageAccessPolicy` and
    scan-row ceiling enforcement. Under `Source = All`, `cost_microunits`
    combines authoritatively settled ORM costs with host-reported external
    costs.
  - **Server-verified consent-gated external usage ingestion:** added
    `AiExternalUsageIngestionService`, `OrmAiExternalUsageIngestionService`
    (constructed with `Arc<dyn AiHarnessDiscoveryService>`), and
    `#[non_exhaustive]` `AiExternalUsageIngestionRequest`,
    `AiExternalUsageRecordInput`, and `AiExternalUsageIngestionOutcome`.
    Verifies every distinct `(provider_instance_id, harness_kind)` server-side
    via `AiHarnessDiscoveryService::list_harnesses` (requiring an enabled
    instance with matching `driver_kind` and live
    `usage_access == AiHarnessUsageAccess::Allowed` before writing), enforces
    owner-principal tenant isolation and live runtime recovery epochs, and
    deduplicates idempotently per `(scope_key, dedupe_key)` with bounded retries
    on concurrent duplicate writes (refusing conflicting payloads with
    `Conflict`).
  - **Dependencies:** added direct dependency `jiff` (`0.2`, `std`, `tz-fat`,
    `tzdb-bundle-always`, pulling `jiff-tzdb`) to `graphql-orm-ai` for
    self-contained IANA timezone bucketing without `chrono` or `chrono-tz`.
  [Migration](MIGRATION.md#01940-to-01950-usage-sub-channels-iana-rollups-and-external-ingestion)

## Unreleased - 0.194.0

- **Fixed:** `OrmAiSubscriptionWaitService::claim_next` now validates,
  quarantines, or claims each subscription-wait candidate in its own
  `TransactionMode::StateMachine` transaction (#1108). When quarantining or
  claiming one waiter fails (for example, because the owning session's triage
  or inbox row fails inside `on_run_terminal(..., RecoveryRequired, ..)` or a
  transient operational refusal occurs), only that candidate's transaction
  rolls back atomically:
  - A durable audit event is recorded once on the waiter's transition into the
    rotated failing state (`ai.subscription_wait.claim_quarantine_failed` with
    reason `subscription_wait_quarantine_failed` for quarantine failures, or
    `ai.subscription_wait.claim_candidate_failed` with reason
    `subscription_wait_claim_failed` for non-quarantine claim failures), using
    only safe identifiers. Repeat failures in the same episode rotate
    `row_version` without inserting additional audit rows, rate-limit
    `tracing::warn!`, and cap per-pass failure rotation writes.
  - All waiting and expired-claimed candidates share one unified ordering by
    `(updated_at, row_version, id)` (with freshly timed-out waiting rows
    prioritized once `expires_at` elapses) so rotated waiters cannot be starved
    behind busy healthy queues and timeouts remain bounded across SQLite,
    PostgreSQL, and MSSQL. On unowned `waiting` rows, `claim_expires_at` stores
    the non-drifting rotation timestamp (`now`, never a lease) and is cleared
    on claim, release, quarantine, adoption, or cancellation.
  - Successful claim-time quarantine records a durable
    `ai.subscription_wait.claim_quarantined` audit event, and a waiter whose
    `claim_generation` has reached `i64::MAX` is now quarantined into
    `RecoveryRequired` instead of failing every pass with an internal error.
  [Migration](MIGRATION.md#01900-to-01940-subscription-wait-quarantine-isolation)

## Unreleased - 0.190.0

- **Added:** per-principal session triage and lightweight visit/unread tracking
  (#1057), bumping `AI_SCHEMA_MODULE_VERSION` from `0.85.0` to `0.88.0` with
  two additive tables (`graphql_orm_ai_session_triage` and
  `graphql_orm_ai_session_visits`) and no column changes to existing tables:
  - Added `AiSessionTriageService`, `AiSessionSnoozeWakeupService`,
    `OrmAiSessionTriageService`, `AiSessionTriageLimits`,
    `AiSessionSnoozeWakeupReport`, `AiSessionSettledOverride`,
    `AiSessionTriageView`, `AiSessionVisitView`, `AiSessionTriageEntry`,
    `AiSessionTriagePage`, `AiSessionTriageFilterInput`, and typed triage/visit
    inputs.
  - Added composable GraphQL fields on `AiQueryRoot` (`aiSessionTriage`,
    `aiSessionsTriage`, `aiTriageSessions` returning `AiSessionTriagePage` with
    `entries`, `hasMore`, and `scanTruncated`) and `AiMutationRoot`
    (`settleAiSession`, `unsettleAiSession`, `pinAiSession`, `unpinAiSession`,
    `snoozeAiSession`, `unsnoozeAiSession`, `markAiSessionVisited`,
    `markAiSessionUnread`), automatically registered as AI control-plane roots
    and respecting camelCase/PascalCase build conventions.
  - **Triage listing & batch reads:** `aiTriageSessions` drives `pinned: true`,
    `snoozed: true`, and `settled: true` queries directly from the caller's
    triage rows under the same `AiAccessPolicy` and always merges the caller's
    pinned and currently-snoozed rows into unfiltered/other queries so old
    pinned or snoozed sessions outside the recent-activity scan window
    (`maximum_list_scan_sessions`, default `500`, paged via `(last_activity_at
    DESC, id DESC)` keyset cursors) are never dropped. Bounded scans report
    `scan_truncated` / `scanTruncated` when the configured scan window is
    reached. `aiSessionsTriage` identically omits nonexistent, non-owned,
    deleted, and policy-denied IDs without failing the batch (no existence
    oracle).
  - **Settle / Unsettle:** settling an idle active session applies immediately
    without overloading `archived`; settling during an active run records
    `PendingTurnEnd` and applies cleanly when the turn completes with no
    remaining active/waiting runs; failed, cancelled, and recovery-required
    runs (including claim-quarantine and subscription-wait quarantine paths),
    pending approvals, and newly queued user messages or retries automatically
    unsettle the session back to active; archiving clears active snoozes and
    pending turn-end markers.
  - **Pin & Snooze:** pinning supports explicit UTF-8 lexicographic
    `pin_order_key` sorting or deterministic `~`-prefixed chronological default
    keys (`~<20-digit unix timestamp>:<session_id>`) so explicit ASCII
    alphanumeric keys sort before default-pinned sessions; snoozing accepts
    bounded future timestamps and wakes sessions back to active with durable
    `session_snooze_woke` inbox events when `snoozed_until` elapses
    (`wake_expired_snoozes`) or when new user input or a retry arrives.
  - **Lightweight per-principal visit / unread tracking:** `markAiSessionVisited`
    and `markAiSessionUnread` update `graphql_orm_ai_session_visits` strictly
    for the authenticated `AuthPrincipal` without mutating `AiSessionRecord`
    timestamps, `stream_head`, `row_version`, or session/inbox event streams.
  - **Security & Retention:** all triage and visit APIs refuse delegated
    credentials, enforce `AiAccessPolicy` and ownership/scope boundaries, and
    isolate rows strictly by `(session_id, principal_kind, principal_subject)`;
    session deletion retention (`OrmAiSessionRetentionService`) purges triage
    and visit rows in dedicated bounded passes in the same transaction that
    finalizes deleted sessions.
  [Migration](MIGRATION.md#01890-to-01900-session-triage-and-visit-tracking)

## Unreleased - 0.189.0

- **Fixed:** Forward `FieldPolicy::is_read_field_row_independent` through
  `CustodyFieldPolicy` to the host `FieldPolicy` so row-independence opt-ins
  configured on the host policy are preserved on the custody database handle.
  [Migration](MIGRATION.md#01850-to-01890-custody-field-policy-row-independence-forwarding)

## Unreleased - 0.187.0

- **Changed:** Local harness registration and reviewed updater plans reject
  Unicode line and paragraph separators in executable paths and arguments.
  The same validation applies to the local harness working directory and
  executable version. Configuration errors identify the field and omit its
  value (#1064).
  [Migration](MIGRATION.md#01870-harness-configuration-characters)
- **Changed:** Harness update advisories reject U+2028 and U+2029 in
  display-only manual update commands.

## Unreleased - 0.185.0

- **Security / Changed:** `aiHarnesses`, `aiHarnessQuotas`, and
  `aiHarnessPooledQuota` on `AiHarnessQueryRoot` now enforce two-stage
  authorization through `AiHarnessControlPlaneAccessPolicy`: after checking
  scope-level list permission (`instance_id == None`), each resolver calls
  `can_access_harness` again with `Some(&instance_id)` for every returned
  instance and drops denied rows before validation or quota pooling, so
  `aiHarnessPooledQuota` aggregates strictly over permitted instances.
  Documented exact `None` vs. `Some(&instance_id)` semantics on
  `AiHarnessControlPlaneAccessPolicy`.
- **Hardening:** added deterministic `AiHarnessAuthFlowState::validate_status_message_contract`
  (invoked automatically by `AiHarnessAuthFlowState::validate` and callable
  directly in driver contract tests) rejecting `http://`/`https://` URLs and
  echoes of active `interaction` sign-in material (browser/device URLs, device
  `user_code`, or terminal excerpts) in `status_message`, and documented on
  `statusMessage` (Rustdoc and GraphQL SDL), `AiHarnessAccountService`, and
  `docs/harness-control-plane.md` that drivers must never put URLs, device
  codes, prompts, or terminal output in `statusMessage`.
- **Documentation:** documented in `docs/harness-control-plane.md`,
  `docs/security.md`, `docs/operational-telemetry.md`, and the secret-input
  Rustdoc/GraphQL descriptions (`SetAiProviderCredentialInput`,
  `SubmitAiHarnessAuthCallbackInput`, `SubmitAiHarnessAuthCredentialsInput`)
  that upstream `async_graphql::extensions::OpenTelemetry` records raw
  `graphql.variables` and `graphql.source` in spans at span start so hosts must
  not enable it on credential-bearing schemas or must scrub those attributes
  before export. Recorded ADR-0016 Phase 3 security preconditions in
  `docs/plans/active/ai-harness-control-plane/README.md`.
  [Migration](MIGRATION.md#01820-to-01850-ai-harness-list-policy-filtering-and-secret-channel-docs)

## Unreleased - 0.184.0

- Verify legacy approval lookup upgrades with the ORM's opaque-index refusal.
  The plain legacy lookup index still upgrades through live admission. A
  same-name filtered or covering index is refused during migration planning.
  [Migration](MIGRATION.md#01840-legacy-approval-lookup-index-planning)

## Unreleased - 0.183.0

- **Added:** `AiProviderDnsResolver` trait and `with_dns_resolver` builder
  method on `OpenAiCompatibleProvider`, `AnthropicProvider`, `OpenAiProvider`,
  `OpenAiFileDeletionService`, `OpenAiStoredResponseDeletionService`,
  `XAiProvider`, `ChatCompletionsProvider`, and `OllamaProvider` so hosts can
  validate and pin outbound socket addresses per new connection without a
  second system DNS lookup, with a 60-second `pool_idle_timeout` cap when a
  resolver is installed and connect-timeout-bounded, non-leaking IP-literal
  validation before entity-reference freshness finalization (#1072). Default
  DNS resolution and `localhost` loopback pinning are unchanged unless a
  resolver is installed.
- **Hardening:** set a static client-level `connect_timeout` of
  `min(timeout, AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE)` (60 seconds ceiling)
  on shared HTTP provider clients to bound DNS resolution, TCP connect, and TLS
  handshake without disabling connection pooling (Refs #1064).
- **Verified:** add live-listener regression coverage proving empty or
  whitespace Anthropic credentials are refused in `prepare_dispatch` and
  `dispatch` before any socket connection is opened (Refs #1064).
  [Migration](MIGRATION.md#01820-to-01830-http-provider-dns-pinning-and-connect-timeout)

## Unreleased - 0.182.0

- **Added:** Phase 1 of the provider-neutral AI harness control plane
  (ADR-0016, #1054) with no persistence or `AI_SCHEMA_MODULE_VERSION` changes:
  - Validated `AiHarnessDriverKind` and `AiHarnessInstanceId` identities,
    per-instance fail-closed `AiHarnessUsageAccess` consent state,
    `AiHarnessControlPlaneAction`/`AiHarnessControlPlaneAccessPolicy`, and
    per-instance single-flight `AiHarnessInstanceLockRegistry`.
  - Informational discovery (`AiHarnessDiscoveryService`,
    `AiInstalledHarnessView`, `AiHarnessReadiness`,
    `AiHarnessCapabilitiesView`).
  - Typed model/option catalogs (`AiHarnessModelCatalogService`,
    `AiHarnessModelCatalogEntry`, `AiProviderOptionDescriptor` with
    `from_reasoning_effort_profile` projection).
  - Maintenance advisories and reviewed updates (`AiHarnessMaintenanceService`,
    `AiHarnessInstallOrigin`, `AiHarnessUpdateArgvPlan`,
    `AiHarnessUpdateAdvisory`, `AiHarnessUpdateOutcome` requiring verified
    post-update version and binary SHA-256).
  - Redacted account status and interactive login flows
    (`AiHarnessAccountService`, `AiHarnessAccountStatusView`,
    `AiHarnessAuthFlowState`, `AiHarnessAuthInteraction`, `AiHarnessAuthUrl`
    allowing `https://` and exact loopback `http://`, `AiHarnessHttpsUrl`
    allowing `https://` only, and `SecretString`-wrapped write-only callback
    and credential submissions with strictly external credential custody).
  - Lightweight quota/plan-limit snapshots (`AiHarnessQuotaService`,
    `AiHarnessQuotaSnapshot`, `AiQuotaWindow`), deterministic sparse updates
    (`apply_quota_update`), transient-failure preservation with
    credential-fingerprint invalidation (`resolve_quota_after_probe`), and
    multi-instance pooling (`pool_harness_quotas`).
  - Composable GraphQL roots `AiHarnessQueryRoot` and `AiHarnessMutationRoot`,
    enforcing `Arc<dyn AiHarnessControlPlaneAccessPolicy>` from GraphQL schema
    context (failing closed when absent or denied), redacting secret mutation
    inputs with `#[graphql(secret)]`, gating live `aiHarnessAuthFlow`
    `interaction` sign-in material behind `ManageAccountAuth`, and
    automatically registering every root field in
    `ai_control_plane_root_fields()` so tools cannot invoke them, supporting
    both camelCase and PascalCase builds.
  [Migration](MIGRATION.md#01810-to-01820-ai-harness-control-plane-phase-1)

## Unreleased - 0.181.0

- **Hardening:** validate `AiDisclosureSchema` shape invariants and canonical
  SHA-256 fingerprint binding during `AiToolCatalog` registration and execution
  request validation (`graphql-orm-ai-tool-profiles` 0.34.0).
- **Hardening:** mark the Anthropic `x-api-key` HTTP header sensitive so
  `Debug` formatting never reveals it, and reject empty or whitespace-only
  provider credentials with `ProviderError::InvalidConfiguration` across
  Anthropic, OpenAI, xAI, OpenAI-compatible, and Chat Completions adapters.
- **Hardening:** enforce the entity-reference freshness deadline
  (`AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE`, 60 seconds by default) across
  all built-in HTTP provider paths (OpenAI streaming and background submission,
  xAI, OpenAI-compatible, Anthropic, Chat Completions, and Ollama), degrading
  stale resolutions to unavailable markers immediately before dispatch, and add
  `with_entity_reference_delivery_age` to tighten the bound per adapter.
- **Hardening:** reject ASCII and Unicode control characters (including CR and
  LF) and Unicode format characters (General Category `Cf`, including
  bidirectional controls and zero-width format characters) in
  `AiLocalHarnessRegistration` executable paths, working directories, fixed
  arguments, and executable versions at configuration time, and refuse
  executable paths and working directories that are not valid UTF-8.
- **Changed:** Anthropic `dispatch()` reports a request refused by
  `prepare_dispatch` validation as `RejectedBeforeDispatch` rather than
  `FailedAfterPossibleDispatch`, matching OpenAI and Chat Completions.
  [Migration](MIGRATION.md#01800-to-01810-disclosure-provider-and-harness-hardening)

## Unreleased - 0.180.0

- Preserve the error types used by ORM-backed operations under Rust 1.99
  Clippy (#980).
- Exclude repository-only `.agents` files from the Cargo package (#545).
  [Migration](MIGRATION.md#01790-to-01800-rust-199-clippy-and-package-contents)

## Unreleased - 0.179.0

- List provider activity reexports explicitly at the crate root and move four
  public API tests to the provider activity integration target (#506).
  [Migration](MIGRATION.md#01780-to-01790-provider-activity-exports)

## Unreleased - 0.178.0

- Select explicit ORM backends for test and benchmark fixtures so all AI
  targets compile with SQLite AI persistence and SQL Server ORM support (#545).
  [Migration](MIGRATION.md#01770-to-01780-mixed-backend-test-fixtures)

## Unreleased - 0.177.0

- List usage and ORM usage reexports explicitly at the crate root and move
  four SQLite usage tests to `tests/orm_usage/unit.rs` (#506).
  [Migration](MIGRATION.md#01760-to-01770-usage-exports)

## Unreleased - 0.176.0

- Synchronize the durable epoch-rotation parity test with a notification when
  the competing rotation requests the lease (#545).
  [Migration](MIGRATION.md#01750-to-01760-durable-epoch-rotation-test)

## Unreleased - 0.175.0

- Share principal-kind formatting across ORM pricing and rules, preserving
  the values written to pricing records and audit events (#506).
  [Migration](MIGRATION.md#01740-to-01750-pricing-and-rule-principal-kinds)

## Unreleased - 0.174.0

- Move ORM inbox pruning into a private module and move the ORM read-bounds
  and egress audit unit tests into dedicated files (#506).
  [Migration](MIGRATION.md#01730-to-01740-orm-inbox-pruning)

## Unreleased - 0.173.0

- List operational telemetry and live provider delta reexports explicitly at
  the crate root. Existing imports and behavior are unchanged (#506).
  [Migration](MIGRATION.md#01720-to-01730-telemetry-and-live-delta-exports)

## Unreleased - 0.172.0

- Wait for provider entry before requesting owner cancellation in the
  coordinator test, then verify that cancellation drops the active provider
  future (#545). [Migration](MIGRATION.md#01720-owner-cancellation-test)

## Unreleased - 0.171.0

- Inherit the workspace Rust and Clippy lints across all AI targets and remove
  redundant argument-count suppressions (#510).

## Unreleased - 0.170.0

- Separate live provider delta batching from the types and persistence
  contracts in `live_delta`. Move the five batching tests out of production
  source files (#506).
  [Migration](MIGRATION.md#01690-to-01700-live-provider-deltas)

## Unreleased - 0.169.0

- Split operational telemetry into modules for provider and tool calls and
  runtime lifecycle observations. Move its three unit tests out of production
  source files. Export paths, event names, and payloads stay the same (#506).
  [Migration](MIGRATION.md#01680-to-01690-operational-telemetry)

## Unreleased - 0.168.0

- **Fixed (#937).** Direct subscription waits check
  `allowed_tool_fingerprints` against the registered subscription capability
  at registration, event processing and adoption.
  [Migration](MIGRATION.md#01670-to-01680-subscription-wait-allowlists)

## Unreleased - 0.167.0

- **Fixed.** Approval-required generated mutations now execute after approval.
  The runtime verifies the canonical provider plan hash already stored in the
  approval. **No action** for hosts using the built-in approval service; **Action needed** for hosts that construct their own `AiApprovalBinding` (use `prepared.argument_hash()`).
  [Migration](MIGRATION.md#01660-to-01670-approved-generated-mutations)

## Unreleased - 0.166.0

- Updated the legacy approval-index upgrade tests for ORM 0.225.0. On SQLite
  and PostgreSQL, a filter on that index changes the source schema hash and
  prevents automatic admission of the replacement. [Migration](MIGRATION.md#01650-to-01660)

## Unreleased - 0.165.0

Requires ORM 0.224.0. No public API, GraphQL SDL, persistent schema, broker
definition or fingerprint change. See the
[migration guide](MIGRATION.md#01640-to-01650-authority-aware-host-field-decisions).

- **Fixed (#291):** the crate's internal database handle forwards
  repository field decisions for fields the host owns to the host policy's
  `can_read_repository_field_with_authority` and
  `can_write_repository_field_with_authority`. A host refusal written in
  those methods is no longer skipped on that handle. Decisions for the
  crate's own key-less fields are unchanged.

## Unreleased - 0.164.0

- SQL Server run candidate reads use the ORM's generated exact string filters
  to seek on the run-state indexes (#867). SQL text changes for all opted-in
  exact string comparisons. See the [migration guidance](MIGRATION.md#01630-to-01640)
  for plan guides, Query Store forced plans, and live column drift.

## Unreleased - 0.163.0

- **No action (#816).** Existing skill versions that exceed the schema depth
  or regex length bounds remain usable. The resolved skill and a scoped
  operator report identify them as legacy. New publications and republications
  must satisfy the bounds.
- **Action needed** when host code matches `ProviderError::InvalidConfiguration`
  from adapter construction, or when `provider_profile_endpoint_issues` lists
  profiles. No schema or data migration. Listed profiles already failed adapter
  initialization before this release. Adapter path failures now return
  `ProviderError::InvalidEndpointPath` instead of `InvalidConfiguration`. Any
  edit to a grandfathered profile, including a display-name-only edit, fails
  until its URL is corrected.
  [Migration for #817](MIGRATION.md#01620-to-01630-skill-schemas-and-provider-endpoints)

## Unreleased - 0.162.0

- Use tool profiles 0.30.0 for faster capability catalogue compilation (#865).
  The release benchmark can measure startup separately and export a byte
  snapshot of the catalogue and model-facing output.
  [Measurements](docs/capability-discovery-and-execution.md#catalogue-compilation-benchmark)

## Unreleased - 0.161.0

- **Changed (#522).** The SQL Server expired-lease prefilter passes an empty
  declared type to ORM 0.215.0's string-filter renderer. Behaviour is
  unchanged.
  [Migration](MIGRATION.md#01600-to-01610)

## Unreleased - 0.160.0

- **Action needed (#857).** Match the published `agql-auth` `v0.27.0` tag
  when constructing principals, principal references and assurance policies for AI.
  [Migration](MIGRATION.md#01590-to-01600)

## Unreleased - 0.159.0

- Codex app-server registrations can opt into resolved entity-reference
  delivery when the host process overrides `start_dispatch_turn`. The host
  process implementation and its writer are inside the trust boundary. The
  freshness bound and kill on an abandoned resolved write apply to the writer
  passed to the protocol actor. Pass the child's stdin directly. A queueing
  writer can acknowledge the frame before the actual pipe write.
- For all Codex hosts, the protocol actor filters known user-message echoes
  and empties thread previews as a best-effort defence-in-depth measure.
  Tool-free Codex turns also accept entity references. Direct runtime calls
  permanently send markers (#721).

## Unreleased - 0.158.0

- **Action needed.** Apply the checked SQL Server schema upgrade so claim and
  expired-lease recovery candidate reads can seek on run state (#848).
- **Action needed.** Drain workers on all backends before opening the successor
  epoch under AI schema module 0.85.0.

## Unreleased - 0.157.0

- **Fixed (#878).** Hosts upgrading from AI schema module 0.82.0 or earlier
  can admit replacement of the legacy approval lookup index with the unique
  `tool_call_id` index. The live index must match the legacy definition, and
  duplicate approval keys stop the upgrade before any DDL.
  [Migration](MIGRATION.md#01560-to-01570)

## Unreleased - 0.156.0

Model-context measurement for the fixed capability broker (#551). Requires AI
tool profiles 0.28.0. No public API, GraphQL SDL, persistent schema, broker
definition or fingerprint change, and no AI schema module change. See the
[migration guide](MIGRATION.md#01550-to-01560-capability-model-context-benchmark).

- **Added:** the `capability_context_benchmark` example (requires the
  `sqlite` feature) stamps a realistic generated entity family across 1, 10
  and 100 independent targets and drives the version 2 broker as the
  coordinator does, including the coordinator's describe steps (the exact
  model definition and its fingerprint, the signature, and the describe byte
  bounds). It reports first-turn definition bytes, discover,
  describe and `describe_type` result bytes, discover latency, a restricted
  caller's candidates, whether an unrelated target's schema change rotates a
  retained binding, startup time and peak memory, and the bytes eager
  delivery of the same roots would cost. Results and the measured curve are
  in [capability discovery and execution](docs/capability-discovery-and-execution.md#model-context-benchmark).
- **Performance:** with AI tool profiles 0.28.0, a host that supplies one
  index through `AiCurrentCapabilityIndex` no longer pays a cost that grows
  with the index on every broker call. Describe and `describe_type` no longer
  regenerate a capability's compact schema on every call.

## Unreleased - 0.155.0

- Exported AI query, mutation, and subscription roots declare their GraphQL
  fields for composition through `schema_roots!`. The declarations follow
  the resolver naming rules for camelCase and PascalCase (#858).

## Unreleased - 0.154.0

- **Action needed.** To adopt SQL Server, enable durable AI ORM services
  on externally provisioned SQL Server schemas. The owned parity lane
  exercises session and run persistence, lease fencing and retries, durable
  replay, checkpoints, context compaction, and bounded restore reconciliation.
- **Action needed.** Drain active workers on SQLite, PostgreSQL, and SQL Server
  before switching to AI schema module 0.84.0. The change rotates the runtime
  epoch and invalidates earlier leases on every backend.
- **No action.** SQLite and PostgreSQL keep their existing physical schema.
  AI schema module 0.84.0 declares binary SQL Server string keys and filtered unique indexes for
  provider responses and client message IDs. The SQL Server session-content
  retention worker refuses changes because checkpoint purge is unavailable.

## Unreleased - 0.153.0

- Emit fixed, content-free debug codes for the approval, attachment, and
  context-compaction content-protection mappings (#818).
- Reuse argument validators bound to the exact provider offer or native
  tool admission, including cached refusals for malformed schemas (#819).
- Re-admit context compaction against the session's pinned provider profile,
  model, and reasoning effort. Bind admission to the approved adapter instance
  and verify the live run fence at dispatch. Classify validated handle-only
  sources as `Confidential` and keep unlabelled blocks and inherited
  summaries `Restricted` (#532).
- Require a running lease and a positive checkpoint generation no newer
  than the lease when adopting completed tool batches. Recheck the live fence
  after reading and reauthorizing the checkpoint. Consumption checks expiry
  inside each transaction attempt (#532).
- Check payload lengths before materializing restore pages or batched
  attachment parent rows in the same transaction. Preflight residual pages
  before any per-row checks (#532).

## Unreleased - 0.152.0

Opt-in entity references on the local-harness and Grok ACP adapters (#721).
No GraphQL SDL, persistent schema or data migration change, and no AI schema
module change. See the [migration guide](MIGRATION.md#01512-to-01520-opt-in-entity-references-on-local-process-adapters)
and [entity references](docs/entity-references.md#adapters-for-a-local-process).

- **Added (off by default):** `AiLocalHarnessRegistration::with_resolved_entity_reference_delivery` and `AiGrokAcpRegistration::with_resolved_entity_reference_delivery` opt one local provider registration in to receiving what an entity reference resolved to. Without the call nothing changes: the adapter sends the unavailable marker for every reference, including in a deployment that already has an `AiEntityReferenceRegistry`. The executor already resolved on these paths for the run's rehydrated principal at every dispatch; the adapter discarded the result, and still does unless opted in.
- **Security:** with the opt-in, resolved data is written in exactly one place: the harness stdin frame or the Grok `session/prompt` frame. Nothing that is cloned, compared, queued, logged or persisted on these paths holds it. The harness driver receives the non-`Clone` `ModelDispatchRequest`; the Grok process receives the new `AiGrokAcpPromptInput`, which is neither `Clone` nor `Serialize`, prints only a block count, and yields its resolved text only by being consumed. A retry, a later turn, a resumed Grok session and a stateless continuation are new dispatches and resolve again, so revoked access yields the marker from the next dispatch on.
- **Security (freshness bound):** the opt-in takes the longest time allowed from the start of resolution to the moment that one write may begin, at most `AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE` (60 seconds). It covers the host hook, launch admission, process launch, Grok session resume and frame encoding. The bound is checked after encoding and immediately before the write starts; a stale resolution is sent as markers and the turn continues. A write that has started may complete. One still in progress when the bound passes is stopped and fails the turn, and nothing is written to that process again: the Grok writer is disabled (`session/cancel`, deletion and every other write refuse) and the process tree is killed, and the harness process is dropped (its forced kill) without `close_stdin` or `terminate`. The `AiLocalHarnessProcess` and `AiGrokAcpWireTransport` contracts now state that a dropped write must not be flushed later. `ModelDispatchReferences::write_deadline` exposes the bound to custom adapters.
- **Added:** `AiLocalHarnessDriver::stream_dispatch` and `AiGrokAcpRunProcess::prompt_dispatch`, both with defaults that discard resolved data and call the existing `stream` and `prompt` with markers, and `AiGrokAcpPromptInput` (`into_wire_text`, `unavailable_text`, `into_unavailable_text`). Host-written drivers and processes keep receiving the marker until they override the new method, even with the opt-in.
- **Behaviour:** a request is admitted on its all-marker form. If the resolved form would exceed a bound the adapter enforces (harness `maximum_request_bytes` and frame limit; Grok `maximum_input_bytes`, or 16 MiB for the complete escaped JSON-RPC frame), every reference of that request is sent as the marker, and the request is refused only if the all-marker form does not fit. `AiJsonLinesLocalHarnessDriver::stream`, called directly with a plain request, writes an entity-reference handle block as the marker.
- **Unchanged:** the Codex app-server adapter sends the marker for every reference and has no opt-in. Its turn input is `Clone` and its protocol actor returns encoded frames to the host, so resolved delivery needs a consuming dispatch signature, a breaking change tracked in #828.
- **Decision:** `AiRuntime::dispatch_provider`, `stream_provider`, their dynamic-tool variants and `submit_provider_background` keep their signatures and keep sending the marker, permanently. They take no principal, and references are resolved only for a principal the executor or the background-submission service has just rehydrated for the run.
## Unreleased - 0.151.2

- The skill service emits fixed debug codes for unavailable keys, failed
  envelope validation and unsupported protection. Legacy stored skill schemas
  retain their existing read validation (#543).
- The proposal registry reuses one validator per registered proposal schema
  across repeated validations and catalog clones (#543).

## Unreleased - 0.151.1

- **Fixed (lint and documentation lanes, #814):** warnings-denied Clippy with `--no-default-features --features postgres,provider-openai` no longer fails on an unused test-only `MockBackgroundRetrievalFailure` re-export, which is now compiled only where its SQLite-only consumer exists, and Rustdoc with `--no-default-features --features mssql` no longer fails on an intra-doc link to `AiProviderCallExecutor`, which the SQL Server build does not provide. No runtime, API or persistence change.

## Unreleased - 0.151.0 (breaking release)

The AI part of the single breaking release, with ORM/macros 0.187.0, operation
catalogue 0.10.0 and AI tool profiles 0.27.0. Host steps are in the root
[migration guide](../../MIGRATION.md#01860-to-01870-breaking-release) and the
[AI migration guide](MIGRATION.md#01502-to-01510-breaking-release). The entries
below were written on the integration branch as separate steps; they ship
together, and the release has one AI schema module version, `0.83.0`.

### Naming by environment variable (#508)

- **Breaking (build configuration):** the `graphql-case-pascal` feature is removed. The new build script gives the AI types the coherent PascalCase contract when `GRAPHQL_ORM_AI_CASE=PascalCase`, and refuses the build unless `GRAPHQL_ORM_RESOLVER_CASE`, `GRAPHQL_ORM_ARGUMENT_CASE` and `GRAPHQL_ORM_FIELD_CASE` are `PascalCase` too, which the feature used to force. Unset or `camelCase` keeps camelCase AI names, as before without the feature. No GraphQL SDL, persistent schema or data migration change.

### Schema module `0.83.0` and stored-response cleanup paging

- **Persistence (#532):** apply AI schema module `0.83.0`. It adds unique indexes on approvals `tool_call_id`, run attempts `(run_id, lease_generation)` and context checkpoints `(session_id, through_sequence)` to module `0.82.0` (AI 0.147.0, the `graphql_orm_ai_stored_provider_responses` table). A store at `0.81.0` or earlier takes both changes in one step. The ORM refuses the migration with `UniqueIndexDuplicates` before any DDL if existing rows repeat one of these keys; duplicates are not merged for you. Tool-call `idempotency_key` gets no separate index: every non-null value is derived from the already-unique `provider_call_key`.
- **Fixed (read bounds):** the stored-response cleanup pass reads its candidate batch (`AiStoredResponseCleanupLimits::maximum_batch_size`, up to 200) completely through `keyset_window`, in canonical `created_at, id` pages no larger than the database's maximum page limit. It used to read the batch in one query that raised the read maximum for itself. Release and the session-shell check already read within the maximum.
- **Docs:** `AiSchemaModule::admit_index_replacements` states that it matches a dropped index by table and name only. Earlier module versions created those names as non-unique indexes, but the check does not verify that the live index with that name is non-unique, so a host that created its own index under one of the names must review the plan itself.

### Capability broker version 2 (#551)

Compact signatures, entity capabilities, the inverted discovery index and the fixed-broker default. No GraphQL SDL, persistent schema or data migration change of its own.

- **Breaking (broker protocol, sessions):** `AI_CAPABILITY_BROKER_VERSION` is `2`. The fixed broker offers four definitions: discover, describe, the new `graphql.capabilities.describe_type` (`AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID`) and execute. Every broker definition fingerprint and every `FixedBroker` session binding fingerprint changes once, so each retained fixed-broker session rebinds once at the upgrade. No other binding input changed.
- **Breaking (describe, 2B):** describe returns one compact typed signature per operation (for example `Records(where?: RecordWhereInput|null, page?: PageInput) -> select`), the top level of the selection tree, the root result bound and the input types it names, instead of the plan schema. `describe_type` expands one input type, `select` or `select.<path>`, in pages of up to 128 fields or values. Plans are still validated against the unchanged closed schema. `AiCapabilityDescription::with_operation_signatures` attaches the signatures; `AiCapabilityBrokerSession::with_inline_describe_schema` now adds each operation's inline `planSchema` beside its signature when it fits the describe bound.
- **Breaking (entity capabilities, 5B):** discovery returns one `generated_entity` candidate per entity, listing its operations. Describe authorizes the entity and then each root separately, and lists only the roots host policy admits. `describe_type` and execute take `operation`; it may be omitted when one operation was admitted. Execute authorizes the entity and the chosen root again and runs the root's own capability, fingerprint and plan compiler. Client-deferred discovery ranks roots, so it still installs one exact definition per root.
- **Breaking (host policy):** `AiCapabilityAuthorityPolicy` decides `AiCapabilityKind::GeneratedEntity` entries and each grouped root's `GeneratedQuery` entry in every mode. Fixed-broker discover sends each matching entity followed by its roots in one `authorize_discovery` batch, lists only admitted roots, ranks the entity on its own metadata and admitted roots alone, and drops an entity with none. Describe's entity-level result description and record cost count only admitted roots. Client-deferred discovery, load and execute also require a grouped root's entity to be admitted. A policy that allows only listed root IDs must also allow the entity entry, or nothing is discovered; an `authorize_discovery` override must answer the mixed batch in order.
- **Breaking (API):** `AiCapabilityBrokerOperation::DescribeType`; `AiCapabilityBrokerAmplification::describe_type_calls`; `AiCapabilityDiscoveryBroker::dispatch_describe_type`, `AiCapabilityTypeRequest`, `AiCapabilityDescribedOperation` and `AiCapabilityDescription::operations`; `AiLoadedCapabilityBinding::operation_names`. New safe errors `AI_CAPABILITY_OPERATION_INVALID` and `AI_CAPABILITY_TYPE_UNKNOWN` (model-facing `invalid_arguments`, each with a fixed correction). The describe and discover result contracts are version 2, and the broker result disclosure fingerprints change with them.
- **Breaking (defaults, 1A):** `AiCapabilityDeliveryLimits::prefer_fixed_broker_for_large_surfaces` defaults to `true`: above the eager limits a provider that supports both `ProviderDeferred` and `FixedBroker` gets the fixed broker. A stored configuration without the field reads as `true`. Opt out with `prefer_fixed_broker_for_large_surfaces: false` or `with_provider_deferred_for_large_surfaces()`, which keeps the previous mode and binding.
- **Performance (3B, in tool profiles):** discovery scores only the posting lists of the query's terms. Scores remain fixed per-entry field weights, with no catalogue-wide statistic.
- **Changed:** query-plan correction texts refer to signatures and expanded types instead of `planSchema`; their disclosure contracts are versioned up.

### Runtime live keys and complete keyset windows

- **Fixed:** with tool profiles 0.27.0, runtime-composed collections with live subscriptions, a node identity and a UUID or integer key compile as query, mutation and subscription capability catalogues under the ORM's default `RuntimeInt64` identities and under `with_legacy_int_identities()`. A regression test covers each key shape in both modes.
- **Fixed:** every keyset window the runtime reads for itself is read completely, in pages no larger than the database's maximum page limit. In this release a host keyset page above that maximum is refused instead of being shortened, so any window larger than a host's maximum failed: conversation bootstraps and message windows (up to 200 messages against the default maximum of 100), session, attachment, approval, proposal and usage lists, the session-retention candidate scan (`maximum_sessions`), attachment and artifact cleanup batches, and pending secret cleanups. Each now returns exactly the window it asked for, with the same cursors and has-page flags; before this release these windows were shortened to the maximum without notice.

### Webhook-receipt index replacement admission

- **Added:** `AiSchemaModule::admit_index_replacements(&plan, options)` admits an upgrade that only replaces an AI-owned webhook-receipt index. This release of the ORM classifies every index drop as `Destructive`, so `ApplyOptions::default()` now refuses the upgrade from a store created before `provider_kind` joined the receipt primary key, or before module 0.72.0's composite index was renamed (including the 63-byte name PostgreSQL stored). The method sets `allow_destructive` only when every destructive step in the plan drops one of those known, non-unique legacy index names and the same plan creates the current composite index; any other destructive step leaves the options unchanged, and the gate refuses the plan.

### Fixed-broker sessions, stale codes, fingerprints and approvals (#551, #683, #465, #532)

- **Breaking (sessions, #551):** a `FixedBroker` `AiProviderCapabilitySessionBinding` no longer includes the capability index fingerprint, and the fixed broker definitions no longer hash it. They depend on `AI_CAPABILITY_BROKER_VERSION`, the static bootstrap tools, the delivery mode and the provider identity. A schema or catalogue change therefore keeps retained fixed-broker sessions. Each such session rebinds once at this upgrade. `EagerExact`, `ProviderDeferred` and `ClientDeferred` bindings are unchanged and still rotate with the catalogue.
- **Breaking (API):** `AiProviderCapabilitySessionBinding::capability_index_fingerprint` and `capability_index_set_fingerprint` return `Option<&str>` (`None` for a fixed broker). `capability_broker_definitions()` takes no argument and returns `Vec<ModelToolDefinition>`.
- **Breaking (model-facing codes, #551):** broker describe and execute report catalogue drift as `capability_stale` (`AI_CAPABILITY_STALE`). Execute used to report drift as `authorization_denied`, which is not retryable. A selection the run does not hold (never returned by discovery, or an unknown or expired `loadedReference`) now reports the new `selection_stale` (`AiApplicationToolFailureCode::SelectionStale`, `AI_CAPABILITY_SELECTION_STALE`); it used to share `capability_stale`. Both are retryable and carry a fixed `correction` (envelope version 2). `AiCapabilityDiscoveryBroker::authorize_execution` returns `AiError::InvalidInput(AI_CAPABILITY_STALE)` for drift and still returns `Forbidden` for denial, expiry and substitution.
- **Breaking (fingerprints, #683):** generated-operation and catalogue fingerprints change once because operation catalogue 0.10.0 drops the Rust module path. Tool, capability and index fingerprints derived from them change with them.
- **Security (approvals, #465):** an approval of a `HighImpact` tool call always requires recent MFA; the `recent_mfa_required` argument can no longer waive it. Pending `HighImpact` approvals staged without the flag are gated at every decision, and `AiApprovalView.recent_mfa_required` reports the requirement that will be enforced.
- **Breaking (approvals, #465):** `AiApprovalServiceLimits::new` refuses a `maximum_approval_lifetime` above `AI_APPROVAL_LIFETIME_CEILING` (7 days). The default is the new constant `AI_DEFAULT_MAXIMUM_APPROVAL_LIFETIME` (24 hours, unchanged). `AiApprovalServiceLimits::maximum_approval_lifetime()` reads the configured cap.
- **Documentation (#532):** the [security guide](docs/security.md#database-trust-boundary) states the database trust boundary: integrity hashes are unkeyed and lifecycle columns are not authenticated, so the AI tables must be a trusted store.

## Unreleased - 0.150.2

- Install from a reviewed Git revision using the package inventory and release manifest. Direct Auth dependency guidance follows the selected revision's workspace manifest.

## Unreleased - 0.150.1

Test-owned PostgreSQL containers are memory-capped; no runtime change.

- The PostgreSQL parity test starts its disposable container with a hard
  `--memory 4g --memory-swap 4g` limit. Library code, API, approval digests,
  stored state and the schema are unchanged.

## Unreleased - 0.150.0

- Reuse compiled registered-tool argument validators and share ORM conversion
  helpers, lifecycle state handling and SSE framing. Approval digests, stored
  state strings, API errors and the database schema are unchanged.
- Emit a content-free ORM error code at debug level when a shared mapper returns
  a persistence failure.

## Unreleased - 0.149.0

- **Providers (OpenAI Responses, also xAI and OpenAI-compatible routes):** a streamed `response.incomplete` with `incomplete_details.reason = "max_output_tokens"` completes the turn with exact usage and a visible notice that the response may be incomplete, instead of ending the stream with no usage after the tokens were spent. Function-call events are held until the response finishes; a request in a turn cut off this way is dropped and never dispatched, including one whose arguments had finished, and the notice says no tool was run. The notice counts against the visible-text bound. Other incomplete reasons, and a provider-run built-in call that did not finish, stay refused. Fixes #749.
- **Providers (Ollama):** a final chunk with `done_reason = "length"` completes the turn with the same notice instead of silently as if the answer were whole. Tool requests are held until the final chunk and dropped by a `length` stop. Visible text, including the notice, is bounded by the 16 MiB stream bound (#749).
- **Stored responses:** an output-limit stop now returns a result, so a response stored with `store: true` is recorded in the stored-response ledger and deleted with its session; before, the failed stream left it unrecorded. Such a response may hold a cut-off function call. No later turn continues from it: the turn has no tool calls, so no `AiAgentContinuation` can follow it, and stateless replay never persists the call. See [OpenAI output-limit stops](docs/read-only-tool-loop.md#openai-output-limit-stops) (#749).
- **Fixed (conversation bootstrap):** the tool-call window is read whole, up to the requested `tool_call_limit` (at most 500), in pages no larger than the database's maximum page limit. It used to be clamped to that maximum (100 by default), so a conversation with more tool calls than the maximum always returned `reset_required = true`. `reset_required` from tool calls now means only that the selected runs hold more calls than the requested window. Fixes #754.

No GraphQL SDL, persistent schema or data migration change; `AI_SCHEMA_MODULE_VERSION` stays `0.82.0`. See the [migration guide](MIGRATION.md#01480-to-01490-output-limit-stops-and-the-bootstrap-tool-call-window).

## Unreleased - 0.148.0

Declare Rust 1.97.1 as the minimum supported compiler; verify explicit feature graphs in CI.

## Unreleased - 0.147.0

- **Changed (leases):** `AiRunServiceLimits::new` now sets a lease-recovery clock-skew grace of a quarter of the lease TTL in whole seconds, at most 30 seconds (15 seconds for a one-minute lease). `recover_expired_leases` waits that long past a lease's stamped expiry, so a recovering process whose clock runs ahead of the lease holder's by less than the grace can no longer close a live lease. Recovery of a dead lease is delayed by the same amount; `with_lease_recovery_grace(Duration::ZERO)` restores the previous timing. The approval half of #536 (approvals closed with their run, decisions refused once the run leaves `WaitingApproval`, the lease renewed during tool execution) shipped in 0.138.0. Fixes #536.
- **Providers (Anthropic):** `max_tokens`, `model_context_window_exceeded` and `pause_turn` stops complete the turn with exact usage instead of being refused after the tokens were spent. The adapter appends a visible notice that the response may be incomplete. Tool requests are held until the stop reason arrives; one cut off by such a stop is dropped and never dispatched, and the notice says no tool was run. A response naming a dated snapshot of the requested model (`-YYYYMMDD` or `-YYYY-MM-DD`, or the base of a `-latest` alias followed by a date) is accepted when no pin is declared. A pin declared with `with_model_snapshot` stays exact: only the requested identifier or the pinned one is accepted. Fixes #470.
- **Providers (same shape elsewhere):** the OpenAI Responses adapter (also used for xAI and OpenAI-compatible routes), its background acknowledgement and retrieval, and the chat-completions adapter accept the same dated-snapshot model echo. A chat-completions `length` stop completes with the same notice and drops a cut-off tool request; `content_filter` and other finish reasons stay refused (#470).
- **Fixed (provider files):** a 404 to an OpenAI file `DELETE` is never proof of absence, also at or after the artifact's recorded provider expiry: a credential that now addresses another project gets the same answer while the file still exists. Such cleanup now retries and ends `cleanup_unconfirmed` like any other unconfirmed outcome. `AiProviderFileDeletionRequest::provider_expired` is audit context only (#468).
- **Added (stored responses):** OpenAI responses sent with `store: true` (`store_responses = true`) are recorded in a stored-response ledger and deleted after their session is deleted. A response is recorded as soon as its turn returns to an agent coordinator, through the new provided `AiAgentRunControl::record_retained_provider_response` (the default records nothing), and again, idempotently, with each checkpoint, final output and terminal stored background response. The coordinator record refuses a result whose run or session differs from the lease's with `InvalidInput`, and a response recorded after its session was finalized is due for deletion at once. A turn whose stream fails before a result is returned is not recorded; [session retention](docs/session-retention.md#stored-provider-responses) lists every case. Session retention releases a deleting session's rows once its purge cutoff passes and finalizes the shell only afterwards. `OrmAiSessionRetentionService::delete_stored_provider_responses` deletes released responses through the new `AiStoredProviderResponseDeletionService` boundary, installed with `with_stored_response_deletion_service` and bounded by `AiStoredResponseCleanupLimits`; it reports an `AiStoredResponseCleanupReport`. Intent and attempt count commit before each request, only an acknowledged delete followed by a not-found retrieval removes a row, and after the bounded attempts (24 by default) a row ends `cleanup_unconfirmed` with its identifier kept. `OpenAiStoredResponseDeletionService::with_provider_profile_id` binds the OpenAI adapter to one profile and implements the boundary. A boundary that does not own a row's profile returns `InvalidConfiguration`; the row spends no attempt and is counted in `AiStoredResponseCleanupReport::unrouted`. Fixes #468.
- **Persistence:** apply AI schema module `0.82.0`. It adds the table `graphql_orm_ai_stored_provider_responses`. No data backfill: responses stored before the upgrade are not in the ledger.

No GraphQL SDL change. See the [migration guide](MIGRATION.md#01460-to-01470-lease-grace-provider-stops-and-stored-response-deletion).

## Unreleased - 0.146.0

- Keep 1A delivery selection opt-in; unchanged retained bindings stay stable.
- Verify dependent-delete declarations and row bounds with the ORM transaction planner; unsupported executors and plans refuse.
- With a dependent-effect policy installed, a generated delete whose capability or declaration cannot be looked up when its guard is built refuses with `Forbidden`. A host executor that runs the delete without attaching the guard is detected only after the write commits, by the missing ORM commit receipt.
- Serialize host-anchor rotations and finalize with compare-and-swap.

Capability scale (part of #551), with tool profiles 0.24.0. No GraphQL SDL, persistent schema or data migration change; `AI_SCHEMA_MODULE_VERSION` stays `0.81.0`. Capability, index, broker-definition and session-binding fingerprints are unchanged for a host that changes nothing. See the [migration guide](MIGRATION.md#01450-to-01460-capability-scale).

- **Added:** reviewed static read tools can be reached through the fixed broker instead of being offered as bootstrap definitions (#551, ask 5C). `AiCapabilityBrokerSession::with_brokered_static_tools` lists them by exact descriptor fingerprint. A brokered tool is not a provider definition, so it does not count against the 128 static bootstrap fingerprints of a retained session, and the list never changes the session binding or the three broker definitions. Discover returns it, describe returns its review metadata and reviewed argument schema, and execute runs it through registered-schema validation, current tool authorization, the ordinary resolver path and its own static disclosure schema. The fingerprint must match the indexed entry and the registered descriptor at every step. The coordinator refuses a turn whose hierarchical rules do not admit every brokered fingerprint. Only an approval-free, read-only, idempotent application query below `Restricted` without result media can be brokered; a brokered call carries no `AiToolExecutionProvenance`. `AiCapabilityExecution::capability_kind` and `AI_CAPABILITY_MAXIMUM_BROKERED_STATIC_TOOLS` are new.
- **Changed:** fixed-broker `describe` defines each repeated input type once under `planSchema.types` and references it by name (#551, ask 2A). The contract is the same, in fewer bytes; expanding the references gives back the compact schema exactly, and execute arguments and server-side validation are unchanged. `planSchemaTypeReferences` states the convention. `AiCapabilityBrokerSession::with_inline_describe_schema` restores the inline schema. New: `AiCapabilityDescription::with_shared_type_plan_schema` and `AiToolCatalog::query_capability_shared_type_plan_schema`.
- **Behaviour:** 1A prefers `FixedBroker` above the eager limits only with `AiCapabilityDeliveryLimits::prefer_fixed_broker_for_large_surfaces`. Unchanged hosts keep their native deferred mode and binding; opting in requires a retained-session rebind.
- **Performance:** capability search tokenises only the query; entry terms are computed when the index is compiled (#551, ask 3A, in tool profiles). Ranking and scores are unchanged.
- **Reliability:** a generated root whose compact schema exceeds the provider contract is excluded with a diagnostic instead of failing its whole target (#551, ask 4A, in tool profiles). `AiToolCatalog` logs one warning per excluded root when a catalogue is registered.
- **Added:** `OrmAiRuntimeRecoveryService::with_epoch_anchor` takes a host-held `AiRuntimeEpochAnchorStore`, so a file-level or physical database restore starts closed (#572). Each successful `readiness_proof` rotates a random generation in the live epoch and in the anchor; a restored image carries an older generation and is refused with `RuntimeNotReady` until an operator reconciles and acknowledges. An ordinary restart keeps its epoch. Opt-in; no schema change.
- **Added (security, opt-in):** `AiRuntimeBuilder::dependent_effect_policy` installs an `AiDependentEffectPolicy` for generated delete roots (#389). The host declares each root's cascade and set-null effects; a generated `Delete` or `DeleteMany` is refused before preparation and again before execution unless its root is declared and every dependent entity's own AI policy allows the effect. An undeclared root is refused. Without an installed policy behaviour is unchanged.
- **Added (opt-in):** strict query roots for generated query capabilities (#463, in tool profiles): `AiGraphqlQueryCapabilityOptions::with_strict_query_roots` compiles only the listed roots. The default stays open.
- **Internal:** `AiGeneratedGraphqlTargetPolicySet::allows_mutation_capability` is compiled on every backend.

## Unreleased - 0.145.0

- **Added:** per-message structured entity references (#397). `SendAiMessageInput.references` takes a bounded list of `{kind, id}` pairs. A host `AiEntityReferenceRegistry` declares the accepted kinds and the `AiEntityReferenceResolver` hook; install it with `AiRuntimeBuilder::entity_references` and `OrmAiSessionService::with_entity_references`. Only the handle is stored. The hook is called again, with the principal acting at that moment, when a client reads the transcript and at every provider dispatch. A reference never grants access, an unknown kind is rejected, and a missing, denied, revoked, failed, oversized or over-cap reference becomes one fixed unavailable marker, so a reference is not an existence oracle. Resolved data reaches the model as a provenance-tagged envelope marked as data, not instructions. See [entity references](docs/entity-references.md).
- **Security:** resolved reference data exists only in `ModelDispatchRequest`, which is neither `Clone` nor `Serialize` and has a redacting `Debug`. `AiProviderCallExecutor` builds it immediately before every provider request (first call, retry, tool-result continuation, resumed or recovered run, streaming, dynamic tools, provider sessions) from the principal it rehydrated for that call, and `OrmAiOpenAiBackgroundSubmissionService` does the same before submitting. `ModelRequest`, `AiProviderCallPlan`, `AiAgentContinuation`, checkpoints and `AiProviderCallResult` hold handles only, so a cloned or stored plan retried after revocation sends the marker.
- **Breaking:** `AiProvider::stream`, `dispatch`, `stream_with_dynamic_tools`, `dispatch_with_dynamic_tools` and `submit_background` take `ModelDispatchRequest` in place of `ModelRequest`. Custom providers must be updated; see the migration guide. `AiRuntime::dispatch_provider` and the other direct runtime dispatch methods keep their signatures and resolve nothing: each reference is sent as the marker.
- **Breaking:** `SendAiMessageInput.references` and `SendAiMessagePayload.reference_notices` are new public fields; update exhaustive struct literals and `AiSessionService` implementations. A user message may now hold more than one block: block 0 is the text and later blocks are `entity_reference` handle blocks. The GraphQL schema gains `SendAiMessageInput.references`, `SendAiMessagePayload.referenceNotices`, `AiEntityReferenceInput`, `AiEntityReferenceNotice` and `AiEntityReferenceNoticeCode`.
- **Behaviour:** `ModelRequest::conservative_egress_bytes` and the token figure derived from it reserve, for every entity-reference handle in the input or replayed history, the handle's `reserved_bytes` plus `AI_ENTITY_REFERENCE_ENVELOPE_RESERVED_BYTES`. Sealed egress manifests and budget estimates therefore already cover what a handle may resolve to; a resolution larger than its reservation is sent as the marker. Requests without references are sized exactly as before. A JSON input block whose `type` is `entity_reference` is reserved and is always reduced to its handle.
- **Behaviour:** the Codex app-server, Grok ACP and local-harness adapters send every entity reference as the unavailable marker; they hand a request to a local process as a cloneable turn. OpenAI, xAI, OpenAI-compatible, chat-completions, Anthropic and Ollama send resolved data.
- **Changed:** `AiMessageBlockView` no longer derives `Debug`; its manual implementation prints `<redacted>` for the content.
- **Persistence:** apply AI schema module `0.81.0`. It adds no table, column, index or constraint; it records that `graphql_orm_ai_message_blocks.block_kind` may now hold `entity_reference` on user messages, whose content is a reference handle only. No data backfill.

## Unreleased - 0.144.0

- **Breaking (hardening):** publishing a skill version rejects an input or output schema nested more than 32 levels deep or carrying a `pattern` or `patternProperties` key longer than 256 bytes. Stored versions still load (part of #543).
- **Providers:** `AnthropicProvider::with_model_snapshot` declares the one pinned snapshot a requested model identifier may resolve to, so a deployment can request a model alias. Without a mapping the response model must still equal the request exactly, and any other returned model is refused. `pause_turn` stays refused: it only occurs with server tools, which the adapter never offers (part of #470).
- **Providers:** `OpenAiStoredResponseDeletionService` deletes one stored response by exact identifier and confirms it with a follow-up retrieval; a not-found answer to the delete is reported as `NotFoundUnconfirmed`, never as deleted. The crate still does not delete stored responses on its own; the documentation now says so and describes the host-owned cleanup (part of #468).
- **Fix:** `OrmAiRunService::wait_for_cancellation` subscribes to the cancellation hub before its durable check. A cancellation recorded between the check and the wait used to be missed until the wait timed out (part of #543).
- **Internal:** approval argument digests use the operation catalogue's `canonical_json_hash` directly, so the two can no longer diverge; a test pins the equality (part of #543).
- **Documentation:** the lease clock contract (per-process wall clocks, what skew can and cannot do, and the zero default of `with_lease_recovery_grace`) is stated in [worker and provider turn](docs/worker-provider-turn.md#lease-clocks) (part of #536). `AiContentProtector`, `DatabaseManagedContentProtector` and `AiContentProtectionMode::ApplicationEncrypted` now say in their API documentation that the crate ships no encryption and that attachment bytes bypass the protector; tests pin both facts (#469). The [provider-persistent file contract](docs/provider-files.md) was reviewed against the code and now states what provider-file deletion proves today: intent before `DELETE`, 404 as proof only at or after recorded expiry, bounded retry, and the terminal `cleanup_unconfirmed` outcome.

No GraphQL SDL, persistent schema or data migration change; `AI_SCHEMA_MODULE_VERSION` stays `0.80.0`. See the migration guide.

## Unreleased - 0.143.0

- **Breaking:** `AiAttachmentCleanupReport.artifacts_unconfirmed` and `OllamaProviderConfig.maximum_stream_chunks` are new public fields; update exhaustive struct literals. Ollama transfer manifests must name the exact normalized origin, including its trailing slash. `SecretRef` parsing and deserialization reject relative `.`/`..` segments, absolute paths, empty path segments and colon prefixes before the first slash. Inaccessible skill/profile credential identifiers return `NotFound` instead of `Forbidden`. Failed dispatch spends the consumed approval's one-shot proof. Credential rotation/removal deletes unshared obsolete secrets after recording a cleanup command; shared references and failed deletes remain pending, with scoped host-only listing/completion APIs (#467, #471, #573).
- **Security:** direct static mutation dispatch refuses incoherent maturity/risk descriptors even when approval is `None`; classified automatic writes retain their current authorization path (#466).
- **Security:** prepared mutations bind arguments, tool call, scope, delegation, actor and exact principal fingerprint to the consumed approval. Privileged budget reclamation requires a live recovery epoch in its settlement transaction. Principal resolution validates reference equality and expiry; dispatch additionally checks wall-clock expiry (#573, #675, #464).
- **Reliability:** valid approval waits and active leases are never progress-stamped. Read-only keyset paging isolates unresolved waits without changing live lease fences. Failed expired/unowned candidates retain durable progress evidence; state changes reset claim scan history to prevent backlog starvation (#607, #608).
- **Providers:** Ollama streams retain 16 MiB total, 2 MiB line, duration and 64-call limits; the chunk bound scales with output tokens under a deployment ceiling. OpenAI file cleanup records deletion intent before dispatch; only a 404 at or after recorded expiry proves absence. Prior intent, repeated 404s and restored intent records never prove absence. Otherwise backoff ends after 24 attempts by default (configurable) in terminal `cleanup_unconfirmed`, releasing protected derivatives while retaining provider kind, profile and file reference for host/operator follow-up, without claiming provider deletion (part of #468). Anthropic accepts bounded `max_tokens` and `stop_sequence` text stops; incomplete calls, `pause_turn` and model mismatches still fail closed (part of #470). Optional Codex/Grok fixtures use their SQLite consumers' gates (#432).
- **Persistence:** apply AI schema module `0.80.0` for nullable cleanup scope, provider-delete intent and attempt-count columns. Legacy unscoped secret commands require operator review. Usage time filters use 64-bit bounds and subscription reauthorization grace is capped at 120 seconds (#471).
- **Performance:** recovery uses ORM 0.152.0's single-query row-security probe, with catalog-qualified functions and operators; unknown or incomplete results remain conservative (#687).
- **Reliability:** native approval/provider phases heap-pin large futures; the single unstarted quota replacement uses an iterative pass. Quota lifecycle regressions enforce explicit 1 MiB threads (#696).
- **Regression:** leased runs with a null expiry are scanned and quarantined without stopping recovery; already fixed by #660 (#584).
- **Documentation:** the supplied content protector stores JSON unchanged; attachment bytes go directly to the host blob store. Encryption and key management remain host/deployment responsibilities (part of #469).

## Unreleased - 0.142.0

- **Breaking:** require ORM/macros 0.149.0 and catalogue 0.8.0 for generated input contracts. Re-exported query options are non-`Copy`, and their relationship-depth accessor takes `&self`. Hosts can inspect capability-specific omission diagnostics without disclosing producer-hidden members.

- **Documentation:** backend-neutral API descriptions name optional database-backed services without unconditional links.

- **Changed (security):** the AI control-plane root set is now derived from this crate's own composable GraphQL roots: sessions, messages, approvals, proposals, skills, rules, budgets, configuration, attachments, usage and subscriptions. It is exposed as `ai_control_plane_root_fields()` and matched ignoring case and underscores. A test fails if a new GraphQL object type is added without being classified as a control-plane root or a non-root output.
- **Changed (security):** `register_query_capability_catalog`, `register_mutation_capability_catalog` and `register_subscription_capability_catalog` now refuse a whole capability set that contains a control-plane root.
- **Changed (security):** static tool registration now parses the document. It refuses a document that does not parse, spreads an undefined fragment, or selects, at any depth, an AI control-plane field name, an introspection field other than `__typename`, or the federation fields `_service` and `_entities`. Registration now also requires exactly one operation, named as the contract names it, whose type equals the declared `operation_kind`. Remote delegated requests apply the same document check.
- Adopt tool profiles 0.23.0: handwritten input objects disclose only host-declared fields, and aggregate plans use exact field names. See the tool-profiles migration guide.

No GraphQL SDL, persistent schema or data migration change; `AI_SCHEMA_MODULE_VERSION` is unchanged. See the migration guide.

## Unreleased - 0.139.0

- **Fix:** the crate's own persistence no longer depends on what the host `FieldPolicy` answers for repository field decisions. ORM 0.143.0 asks `can_write_repository_field` about every field a generated repository write touches (it already asked `can_read_repository_field` on reads), with no access context, so a host policy that refuses unknown entities or every call without an access context would have refused the crate's inserts, updates and compare-and-swap writes of its own records with `FORBIDDEN`. Every service now works on an internal handle whose field policy answers repository-surface decisions for the crate's own entities (the entities of `AiSchemaModule`, for fields without a policy key) and delegates every other entity, every declared key and both GraphQL surfaces to the host policy unchanged. A database without a field policy is used as it is.
- **Changed:** `database()` on every service returns the handle the host supplied, never the internal one. Host code that writes AI records or its own entities through that handle keeps following the host's own field policy. For the webhook receipt and background reconciliation services this was already the case for the entity policy.
- Adopt ORM 0.143.0.

## Unreleased - 0.138.0

- **Fixed (run recovery):** `OrmAiRunService::recover_expired_leases` no longer aborts for every run when one row is bad. A run requeued for checkpoint adoption whose adopting attempt also lost its lease before consuming the checkpoint returned `InternalError` on every pass, because the checkpoint belonged to the earlier attempt; no expired lease anywhere was recovered again. Such a checkpoint is now validated against the attempt and generation that wrote it and the run is requeued for adoption again, bounded by the run retry ceiling. Each candidate is reconciled in its own serialization-retried transaction. A row with malformed lease or checkpoint state is closed as `RecoveryRequired` with `lease_recovery_state_invalid` and audited (`ai.run.lease_recovery_quarantined`); a row whose transaction still fails is left for the next pass. Fixes #529.
- **Fixed (scans):** the expired-lease scan selects only expired rows in SQL, and the claim scan only eligible rows, so live or not-yet-due rows can no longer hide an expired or eligible one behind random primary-key order. No row can hold the head of a maintenance scan across passes and restarts. Lease recovery quarantines a run only for an explicitly identified durable defect of its own stored state (malformed lease, checkpoint, reservation, call, step or approval linkage, or a missing or inconsistent session or principal reference). Any other failure (a host policy refusal, a read refused by a row-policy scan budget, a database error after the bounded serialization retries) leaves the run exactly as it was, counts it in `skipped`, and records a `recovery_examined_at` stamp, so the scan, which orders by that stamp, moves past it. The budget settlement scan orders by a `settlement_examined_at` stamp set on reservations it leaves unresolved. Both stamps require the live recovery epoch and the row version and state the scan observed, and write `max(now, previous + 1)`, so passes within one second still rotate. A stamp refused for any reason other than a concurrent change to the row fails the pass after the rest of its work. Each pass decides once whether any read can have been filtered: by a registered ORM row policy, or by PostgreSQL row-level security active for the recovery role on any AI table (read through the ORM's row-security introspection; a failed introspection counts as possible filtering). If it can, a linked row recovery cannot read and any check that needs a complete set of rows (counts, index sequences, membership, positions) is an operational skip, because a hidden row cannot be told from an absent one. Otherwise such a defect still quarantines. Field-to-field contradictions between rows that were read, including native checkpoint graph checks, quarantine either way. Native graph checks keep their previous outward errors (`Conflict`, `NotFound`) for every other caller, so `claim_next_approved` still expires an approval it cannot hand off and continues. A malformed queued row is closed as `RecoveryRequired` with `claim_state_invalid` instead of failing every `claim_next`. An approved approval that can never be handed off (its run has closed, or its wait graph is malformed) is expired and audited instead of failing every `claim_next_approved`.
- **Breaking (report fields):** `AiRunRecoveryReport` gains `quarantined`, `skipped` and `budget_reservations_settled`, and `AiSessionRetentionReport` gains `sessions_failed`. Struct literals must add them. `AiRunRecoveryTelemetry` gains matching accessors and `AiRetentionTelemetry` gains `failed`.
- **Fixed (retention):** a deleting session whose provider binding was parked on an approval or subscription wait aborted every retention pass. The parked binding now moves to cleanup like an active or claimed one, recording its run as the binding's last run, and an unknown binding state blocks only that session. Any session whose pruning fails is counted in `sessions_failed` and the rest of the page is still pruned. Fixes #530.
- **Fixed (provider sessions):** retention that purges message content at or below a retained provider thread's watermark now moves an idle binding to cleanup (`provider_session_content_purged`), and leaves that content in place while the binding is claimed or parked. `claim_cleanup` scans each readiness bucket with its predicate in SQL, including parked waits whose unconfirmed claim, wait, absolute or provider expiry has passed. A run that closes while its provider session is parked on its wait moves that binding to `cleanup_required` (`provider_session_parked_wait_closed`) in the same transaction, so readiness never depends on reading each parked binding's run. A binding that fails validation is moved to `cleanup_exhausted` with `provider_session_state_invalid` and audited (`ai.provider_session.cleanup_quarantined`), so operators see it with other bindings that need manual cleanup and it never occupies the window again. Taking over an expired claim or park keeps that run as the binding's last run, so the same run is not offered a fresh rebind. A parked wait is cleaned up, and cannot be reclaimed, once the binding's absolute or provider expiry passes. Binding cleanup timestamps use 64-bit filters, so the scan no longer fails after 2038. Fixes #531. Parks closed before this rule are still found by a per-row fallback page whose resume offset lives in process memory; after a restart such a park is guaranteed to be cleaned up at the latest when its wait, claim or binding expiry passes.
- **Security (retry):** retrying a cancelled run is refused (`refused_uncertain`) when a non-read-only tool call may have reached its resolver. Mutations carry no idempotency key, so the retry could apply the effect twice. `AiRunRetryEvidence` gains `consequential_tool_dispatch_possible`; a call still awaiting preparation or approval, or cancelled with an approval that was never consumed, is the only absence proof. An approved tool also re-checks cancellation after consuming its approval and before calling the resolver. Fixes #533.
- **Fixed (budgets):** a worker whose run was cancelled may still reconcile its own reservation with actual usage, under the same attempt and generation fence. Every reconciliation now also requires the live recovery epoch and a run leased under it, so a cancelled worker that returns after a restore closed the runtime cannot change counters or usage. Lease recovery settles expired `reserved` or `uncertain` reservations whose attempt no longer holds a live lease by committing the reserved estimate (the same conservative settlement as the privileged reclaim) and auditing `ai.budget.reservation_settled`. Reservations owned by a background submission are left to their reconciliation. Before, these kept the full estimate reserved for the rest of the period. Fixes #534.
- **Fixed (serialization retries):** run transitions (finish, retry scheduling, provider output, checkpoints, live, activity and UI events, tool start and finish, proposals, approval request and consumption), cancellation, disposition, approval decisions, inbox pruning and subscription-wait transitions now retry a transaction the database reports as retryable (SQLite busy, PostgreSQL serialization failure) up to the service's transaction retry limit, instead of failing with `PersistenceFailed`. A committed tool effect no longer ends in `RecoveryRequired` because of a routine conflict on a hot row. Fixes #535.
- **Fixed (approvals and leases):** every terminal run transition (finish, lease recovery, approval-wait reconciliation, background and subscription-wait closure, restore reconciliation) and owner cancellation now expires all of the run's unconsumed approvals (`pending`, `approved` and `resume_claimed`) in the same transaction, including approvals the wait reconciler could not identify; the recovery quarantines do the same. Any decision (approve, deny or revoke) on an approval whose run is no longer `WaitingApproval` is refused with `InvalidInput` carrying the new stable `AI_APPROVAL_RUN_NOT_WAITING` message, after the tenant and visibility checks and before the approval's version check, so a decision that loses to the run's closure gets this refusal rather than `Conflict`. The run lease is renewed while an application tool executes, so a tool limit longer than the lease TTL no longer lets recovery close a live attempt. `AiRunServiceLimits::with_lease_recovery_grace` adds an optional clock-skew grace before recovery treats a lease as expired; it defaults to zero, so recovery still compares per-process clocks by default. Part of #536.

`AI_SCHEMA_MODULE_VERSION` is `0.78.0`. The budget reservation table gains `settlement_examined_at` and the run table `recovery_examined_at` (integers, default `0`); the run entity gains lease-expiry and next-attempt filters, and the provider-session binding's timestamp filters become 64-bit. The module migration adds the columns; no data migration is needed. See the migration guide.

## Unreleased - 0.136.0

- **Changed:** the session-activity query declares the reserved tables it uses. ORM 0.133.0 reserves `graphql_orm_` table names in runtime schemas, and the query's schema describes this crate's own session, event, message, run and failure-disposition tables, so it admits exactly those five names through `RuntimeSchema::validate_with_reserved_tables`. Session listing is unchanged.
- Adopt ORM 0.133.0.

## Unreleased - 0.135.0

- **Security:** attachment uploads are bounded while they stream. `AiAttachmentUploadService::upload` checked only the optional size hint before storage and compared the stored size afterwards, so a body without a hint was stored in full whatever its ticket said. The body is now counted as storage reads it, and the chunk that would pass the ticket's expected byte count is never handed to storage. The write fails, any partial quarantine object is deleted, the call returns `InvalidInput`, and the attachment is rejected with reason code `upload_size_exceeded`.
- **Breaking (security):** approval and proposal lookups apply a crate-level tenant predicate. When the principal's token carries a tenant claim, `approvals`, `approval`, `decideApproval`, `revokeApproval`, `proposals`, `proposal`, `reviewProposal` and `record_applied_outcome` refuse records whose session scope names another tenant, or none, with `NotFound`, whatever the host access policy decides. A principal without a tenant claim, such as an API token, gets no crate-level tenant check and is decided by the host access policy alone. This matches the existing pricing and usage rule.
- **Breaking (security):** the trusted provider-reconciliation workers (`OrmAiProviderWebhookReceiptService`, `OrmAiOpenAiBackgroundReconciliationService`, `OrmAiOpenAiBackgroundTerminalService`) no longer allow every entity access when the host database has no entity policy. They keep their repository grant for webhook receipt rows; everything else is refused unless the host opts in with the new `with_entity_fallback(AiTrustedWorkerEntityFallback::AllowRepository)`, which allows repository-surface access only. With a host entity policy installed, behaviour is unchanged.
- **Security:** when the host database has no entity policy, the session retention worker's internal handle now allows only the repository surface, plus its exact retention-maintenance grant, instead of every surface. GraphQL query, mutation, subscription and relation access through it is refused. The worker itself uses only the repository surface, so hosts need no change.
- **Breaking (security):** `database()` on the webhook receipt and background reconciliation services now returns the host database handle the service was built from, not the internal handle carrying the worker grant.
- **Breaking (security):** provider endpoints accept plain `http` only for loopback hosts (`127.0.0.0/8`, `::1`, `localhost`) unless the new provided method `AiProviderEndpointPolicy::authorize_plaintext_endpoint` returns `true`. This applies to GraphQL provider-profile configuration and to the Ollama, OpenAI-compatible, Chat Completions and custom-endpoint Anthropic adapters. Provider clients pin `localhost` to the loopback addresses.
- **Security:** configurable providers keep their endpoint policy and ask it again immediately before every request. A request to an endpoint the policy no longer approves fails with `EgressDenied` before any credential is sent.
- **Breaking (security):** provider HTTP clients ignore the process proxy environment (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`) and platform proxy settings. Hosts that route provider traffic through such a proxy call the new `with_environment_proxy` on `OpenAiProvider`, `XAiProvider`, `AnthropicProvider`, `OllamaProvider`, `OpenAiCompatibleProvider`, `ChatCompletionsProvider` or `OpenAiFileDeletionService`. A loopback endpoint never uses a proxy.
- **Changed:** the configuration service and the provider adapters share one endpoint-shape check instead of three separate normalizers. Path rules stay per adapter.

## Unreleased - 0.134.0

- **Fixed (data safety):** the runtime's internal ORM reads honour their own bounds instead of the host's GraphQL page maximum. ORM 0.128.0 refuses a repository limit above `PaginationConfig::max_limit` (default `100`) where 0.127.0 silently reduced it. Every internal read here carries its own bound: a constant, a `bound + 1` look-ahead, or a validated deployment limit. Each read now raises the maximum for itself only, through the ORM's per-read `with_max_limit`. The host's database-wide maximum is unchanged.
- **Fixed:** on a default database these reads were previously cut to 100 rows with no error, so their overflow checks could not fire:
  - lease recovery, coordinator checkpoints and approval-wait reconciliation (`4_097`-row tool-call look-aheads);
  - native checkpoint graphs, and approval snapshots;
  - session-retention native checkpoint pairs (`8_193`) and title-mutation deletes (`5_000` per pass);
  - inbox pruning (`maximum_events_per_stream`, default `500`);
  - the active-run guard in conversation bootstrap (`101`);
  - every scan sized by a deployment limit above 100, such as `maximum_candidate_scan` and the retention checkpoint and message limits.

  They now read their full bound or fail closed as designed.
- **Behaviour change:** client-supplied page sizes still follow the host's page maximum, and the page reports the remaining rows. This covers `inbox_event_page`, `session_event_page` and `message_blocks` (`first`), and the conversation-bootstrap terminal-run and tool-call windows. The bootstrap tool-call look-ahead row is now added after that cap, so a bootstrap whose tool calls exceed the window reports `reset_required`. It previously missed this when the look-ahead was clamped away.
- Adopt ORM 0.128.0.

No GraphQL SDL, persistent schema or data migration change; `AI_SCHEMA_MODULE_VERSION` is unchanged. See the migration guide.

## Unreleased - 0.133.0

- **Breaking (public Auth dependency types):** select published Auth `v0.26.0`
  (commit `7d016f6a6bc3e697382e2e05865f596862189240`) instead of `v0.24.0`, and
  ORM 0.126.0. Hosts that pass Auth types, principals or services into AI must
  select the same tag. AI does not use Auth 0.25's fixed-audience delegation or
  0.26's refresh-reuse grace window, and no other locked dependency changes.
- **Fixed:** capability discovery now applies current host policy before the result ceiling. `AiCapabilityDiscoveryBroker::search`, and so the fixed broker's `graphql.capabilities.discover` and client-deferred discovery, took the top `maximumResults` candidates of the authority-neutral ranking and only then dropped the ones the principal may not use. A restricted principal could get few or no candidates while permitted matches existed further down. Search now ranks every match, applies policy to all of them, and returns the highest-ranked permitted candidates up to the ceiling, in the same order. Refs #551.
- **Security:** when every policy call succeeds, the amount of policy work in one search depends only on the query and the catalogue, not on which candidates the principal may use, so discovery latency does not reveal how many unpermitted entries rank above permitted ones. A policy `Err` still fails the whole search, so a host must report a denial as `Ok` with `allowed: false` and keep `Err` for infrastructure failure. The response still carries no score, count or continuation.
- **Added:** `AiCapabilityAuthorityPolicy::authorize_discovery`, a provided method that receives every ranked match of one search and returns one `AiCapabilityDiscoveryDecision` per match. Each decision names the capability it decides, and decision `i` must name ranked match `i`; build it with `AiCapabilityDiscoveryDecision::for_match`. The broker refuses a missing, extra, duplicated or reordered decision with `Forbidden` and returns no candidates. The default runs `authorize` per match with up to `AI_CAPABILITY_DISCOVERY_AUTHORIZATION_CONCURRENCY` (16) calls in flight on the calling task, keeping rank order. Hosts with a costly per-entry check can override it to decide the batch from one current lookup.
- **Added:** `AiCapabilityDiscoveryBroker::with_maximum_discovery_authorizations`, an optional cap, unset by default, on how many matches one query may send to policy. A query that matches more is refused before any policy call with `InvalidInput` carrying the stable `AI_CAPABILITY_DISCOVERY_TOO_BROAD` message, so the model narrows the query. The refusal depends only on the total match count, permitted or not.
- **Behaviour change:** a search now evaluates host policy once per matching entry instead of once per returned candidate. In the worst case a broad query matches every entry, so one search can make up to the index set's `maximum_entries` policy calls (16,384 by default, against at most 128 before). Hosts whose `authorize` is expensive should override `authorize_discovery`, configure the cap, or both.
- Adopt tool profiles 0.22.0.

No GraphQL SDL, persistent schema or data migration change; `AI_SCHEMA_MODULE_VERSION` is unchanged. See the migration guide.

## Unreleased - 0.132.0

- **Breaking (security):** changing where a provider profile's credential is sent now requires credential authority. `OrmAiConfigurationService::upsert_provider_profile` (the `upsertAiProviderProfile` mutation) kept the stored credential reference when an update changed the profile's `provider_kind` or `base_url`, so `ManageProviderProfiles` alone could point a credentialed profile at a different endpoint. When a credential is attached and the update changes either field, the host `AiConfigurationAccessPolicy` is now also asked for `ManageProviderCredentials` on the profile's scope. Without it the update returns `Forbidden` (`AI_FORBIDDEN`) and changes nothing. The endpoint is compared after URL normalization (whitespace, scheme and host case, IDNA, default port, dot segments, empty path); any other difference, such as a trailing slash or a percent-encoded spelling, counts as a change. Inside the update transaction a version mismatch returns `Conflict`, and the credential condition is checked again against the row.
- Converting a credentialed profile to `LocalHarness` now returns `Forbidden` without `ManageProviderCredentials`; with it, the existing refusal still returns `InvalidInput`.
- Updates that keep the provider kind and normalized endpoint (display name, `enabled`, the OpenAI-compatible capability contract) still need only `ManageProviderProfiles`, and profiles without a credential can still be re-pointed with it. An authorized endpoint change keeps the credential and is audited with reason code `credentialed_endpoint_changed`.

No GraphQL SDL, public Rust API, persistent schema or data migration change; `AI_SCHEMA_MODULE_VERSION` is unchanged. See the migration guide.

## Unreleased - 0.131.0

- **Security:** fail closed on work queued before 0.130.0 with a delegated or sessionless stored principal reference. Such a reference has a grant kind of `SessionBoundDelegation` or `Sessionless`, or no grant kind and an actor subject or exact operation binding. Workers resolved it to the parent user session and acted with the full user's authority until the reference expired. Every resolution of a principal reference now goes through one shared check that refuses this shape before the host `CurrentPrincipalResolver` is called, with the same `ReauthorizationFailed` an expired or revoked reference produces. This covers run execution, provider egress, tools, rules, checkpoints, context compaction, provider output and sessions, UI intents, proposals, approvals, capability delivery, OpenAI background reconciliation, subscription waits and title work.
- **Security:** the claim paths close these legacy rows before any lease reaches a worker, with the safe reason code `principal_reference_delegated`. Nothing is resolved, decrypted, protected or sent to a provider, and no tool runs or approval is consumed.
  - `OrmAiRunService::claim_next` finishes a queued or retry-scheduled run as `Failed` in its claim transaction, with an attempt outcome, an `ai.run.principal_refused` audit event and the canonical metadata-only `run_failed` event, and claims the next eligible run instead.
  - `OrmAiRunService::claim_next_approved` never resumes such a run. It expires the approval, audited as `ai.approval.expired` with the same reason code.
  - `OrmAiApprovalWaitReconciliationService::reconcile_waits` cancels a pending or approved wait without resolving the reference or calling the wait or content-protection policy, expires a live approval, and reports it in the new `AiApprovalWaitReconciliationReport::cancelled_delegated` count. Only the canonical `run_cancelled` event is written. A malformed wait still closes as `RecoveryRequired`, with the same code.
  - `OrmAiSessionTitleWorkService::claim_next` fails queued, retry-scheduled or expired-lease title work in place and claims the next eligible job.
- **Behaviour change:** `classify_run_retry` refuses a run closed with `principal_reference_delegated` in any terminal state, so these runs are not retryable. The owner can send the message again with their own session credential.

No current path can create such a row, so only legacy rows are affected. The 0.130.0 manual cleanup steps remain valid and are now enforced automatically. No GraphQL SDL, persistent schema or data migration change; `AI_SCHEMA_MODULE_VERSION` is unchanged. See the migration guide.

## Unreleased - 0.130.0

- **Breaking:** refuse delegated and sessionless principals on session submission. `OrmAiSessionService::send_message` persisted the request credential's admission reference as the new run's principal. Unless the host installed `with_run_authorization`, a `SessionBoundDelegation` or `Sessionless` credential could therefore queue a run: `with_submission_admission` accepted it because the host resolver returned the same reference. Workers then resolved that reference to the parent user session, so session authorization, content protection and the approval consumption that resumes the run acted as the full user. Submission now returns `ReauthorizationFailed` (`AI_REAUTHORIZATION_FAILED`) for such a credential, and for one with no grant kind that carries an actor or an exact operation binding, before any policy call, encryption or write, whether or not run authorization or submission admission is configured. No message, run, title work, event or inbox event is stored.
- **Breaking:** the same refusal applies to every other `OrmAiSessionService` root, before any read: `conversation_bootstrap`, `sessions`, `session`, `session_for_run`, `session_stream_head`, `messages`, `message_blocks`, `session_event_page`, `create_session`, `pin_execution_selection`, `rename_session`, `archive_session`, `restore_session` and `delete_session`. `OrmAiInboxService::inbox_event_page` and the `OrmAiAttachmentService` request roots (list, upload ticket, byte upload, finalize and remove) refuse too. Pages now match the session-event and inbox streams, which 0.129.0 already refused, so a delegated credential cannot read through a page what it cannot stream.
- Receiver admission accepts only session-bound delegations, so AI session, attachment and inbox roots cannot be receiver-admission targets.
- `AiRunAuthorization` still refuses delegated and sessionless grants, so there is no opt-in for delegated submission. Ordinary user-session and API-token credentials are unaffected.

See the migration guide. No public Rust API, GraphQL SDL, persistent schema or data migration change; `AI_SCHEMA_MODULE_VERSION` is unchanged.

## Unreleased - 0.129.0

- **Breaking:** refuse delegated and sessionless principals on approval and proposal decisions. `OrmAiApprovalService` (list, read, decide, revoke) and `OrmAiProposalService` (list, read, review, `record_applied_outcome`) now return `ReauthorizationFailed` (`AI_REAUTHORIZATION_FAILED`) for a request credential whose grant kind is `SessionBoundDelegation` or `Sessionless`, before any read, decryption or write. Current-principal resolution maps a session-bound delegation to its parent user session, so these roots previously evaluated access, ownership and recent MFA against the full user rather than the delegation's actor, resource and operation narrowing. Reads refuse too, so a delegated credential sees no approval or proposal preview. The run-issuance refusal in `AiRunAuthorization` is unchanged and uses the same code.
- **Breaking:** the same refusal applies to the sibling request roots that rehydrate their caller: `OrmAiRunCancellationService`, `OrmAiRunDispositionService` (retry and acknowledgement), `OrmAiToolCallResultPreviewService`, and opening `OrmAiSubscriptionService` session-event and `OrmAiInboxService` inbox streams. A credential with no grant kind that carries an actor or an exact operation binding is refused the same way, before it reaches the host resolver; a resource binding alone is not refused. Ordinary user-session and API-token credentials are unaffected.

See the migration guide. No public Rust API, GraphQL SDL, persistent schema or data migration change; `AI_SCHEMA_MODULE_VERSION` is unchanged.

## Unreleased - 0.128.0

- **Breaking:** enforce AI runtime closure after a snapshot restore. A crate-owned recovery epoch ledger (`graphql_orm_ai_runtime_recovery`, AI schema module `0.77.0`) now decides whether a store may open the runtime, grant or use run leases, or consume approvals. Its deployment-local marker is excluded from portable backups, so a store restored from a portable backup starts closed. An empty ledger is also closed until the first epoch is recorded.
- **Breaking:** `AiRuntimeStartGate::open` takes an `AiRuntimeReadinessProof`, which only `OrmAiRuntimeRecoveryService::readiness_proof` mints from a live epoch; `open_start_gate` does both. A host-built `AiRuntimeReadinessReport` no longer opens the gate and remains for telemetry only. Proofs are bound to their store: leases record the epoch they were granted under (`AiRunLease::recovery_epoch_id`, run column `recovery_epoch_id`), every fenced write requires that epoch to be the store's current live epoch, and gate-guarded tool, provider and OpenAI background paths refuse a lease or claim whose epoch is not the gate's.
- **Breaking:** run claims, approved-wait claims, approval consumption, expired-lease recovery, every lease-fenced write (including live-delta, provider-activity and UI-intent events), budget reservation, the egress decision audit, and the subscription-wait, OpenAI background and session-title claim and completion paths check the epoch inside their transactions and return `RuntimeNotReady` while it is not live.
- **Added:** `OrmAiRuntimeRecoveryService::reconcile_restore` applies runtime closure to a restored store in one generated-ORM transaction. It expires every pending, approved and resume-claimed approval, revokes unrevoked egress consents, and moves every non-terminal run, queued and unstarted ones included, to `RecoveryRequired` with its lease cleared and its lease generation incremented, so nothing runs a second time automatically. It verifies the result and records a `restore_closed` epoch, which is never live. A repeat call that changes nothing returns the same epoch. `AiAppliedRestore` and `AiRuntimeClosureCounts` report the outcome.
- **Added:** `OrmAiRuntimeRecoveryService::acknowledge_reviewed_restore` records an operator's acknowledgement of a reviewed restore, with subject and reason in the ledger and an `ai.runtime.restore_acknowledged` audit event, and records a new live epoch. It accepts only the store's current restore closure recorded on this deployment.
- **Behaviour change:** an empty ledger opens on the first proof only for a new store with no runs, approvals or egress consents. A store with an empty ledger over existing state stays closed until the operator says what it is: `OrmAiRuntimeRecoveryService::acknowledge_in_place_upgrade` for a deployment upgraded in place, or reconcile and acknowledge for a restored pre-epoch backup. Later restarts reopen the live epoch without changes; an in-place module upgrade records a live successor epoch and leases from the previous epoch stop validating. A closure pass that reaches its bound changes nothing and returns `InvalidConfiguration`; raise it with `with_limits`.
- **Added:** `OrmAiRuntimeRecoveryService::acknowledge_in_place_upgrade` records the first live epoch for an existing store upgraded in place, with operator subject and reason in the ledger and an `ai.runtime.in_place_upgrade_acknowledged` audit event. It succeeds only while the ledger is empty, leaves runs, approvals and consents unchanged, and expires leases granted before epochs existed. Using it for a restored store re-opens consumed approvals.
- **Breaking:** `AiRestoreSnapshotFacts` decodes strictly. Every count is required and unknown fields, including the legacy `invalid_attachment_count` alias, are rejected. `AiRestoreReconciler::plan` adds a fatal `AI_RESTORE_AUDIT_EVIDENCE_MISSING` issue for every required audit, so caller-supplied facts never report readiness; use `OrmAiRestoreFactCollector` with `plan_collected`.
- **Behaviour change:** the runtime gate cannot open on MSSQL-only builds, which have no generated-ORM recovery service. MSSQL remains an experimental compile and schema profile.

See the migration guide for the upgrade, restore and worker changes.

## Unreleased - 0.127.0

- **Tests:** align private helper and test feature gates with their backend/provider consumers; compile and lint every AI target on PostgreSQL and MSSQL in CI. Default SQLite coverage is unchanged. Fixes #420 and #421. No public API, runtime, schema, or data migration change.

## Unreleased - 0.126.0

- **Tests:** gate SQLite-only unit fixtures on `sqlite` and compile all AI targets in the PostgreSQL CI lane. Default SQLite coverage is unchanged. Fixes #413. No runtime, schema, or data migration change.

## Unreleased - 0.125.0

- **Fixed:** bounded session activity uses the explicitly repository-only static conversion, retaining private durable keys for server-authored queries after ORM 0.103.0 made ordinary conversion fail closed. Repository-only schemas cannot compile into runtime GraphQL. No public AI API, persistent schema or data migration change. Related to #390.

## Unreleased - 0.124.0

- **Added:** optional, typed and bounded Codex read-marker tolerance; default wire bytes and strict admission are unchanged. Unknown effect-capable methods remain refused. See the migration guide for opt-in, method-only tracing and counters, and version readiness (related to #333). No data migration. Fixes #369.
- **Tests:** adopt ORM 0.95.0 runtime collection declarations in fixtures and verify NodeId/live catalogs in the AI compiler. No AI runtime or persistent schema change.
- **Tests:** isolate media fixtures sharing the bounded decoder pool so CPU contention does not turn unrelated tests into overload tests. Production busy-pool refusal, authorization, budgets and effect replay rules are unchanged. No data migration. Fixes #367.

## Unreleased - 0.123.0

Use shared catalogue canonical JSON hashes for remote authority, tool arguments and checkpoints. Signed formats and persistent state are unchanged; no schema module bump or data migration is needed. Fixes #352.

## Unreleased - 0.122.0
AI 0.123.0 adds opt-in authoritative Codex exact-version readiness and fresh launch admission, preserving strict cleanup during refusal. Related to #333. No data migration or persistent schema change.

Fixes #327: report closed local validation, authorization, attachment, and audit refusals as clean provider failures only before reservation or after durable release, before transport. Recognize the existing protected-source pre-transport proof. Expose content-free GraphQL retry refusal reasons; possible provider effects remain uncertain.

Retries of `provider_pre_transport_failed` and `provider_budget_denied` now also
require committed evidence that no turn in the whole run may have dispatched.
A clean last turn cannot authorize replay of an earlier possible effect.

## Unreleased

- graphql-orm-ai 0.140.0: pin test-owned PostgreSQL images by digest. No runtime API or data migration.

- AI 0.122.0: retain ORM-backed regression coverage for added tools, removed tools, changes to tool schemas, and changes to unused tools across retained session cleanup/rebind. The reported stranded-conversation defect did not reproduce; no runtime or persistence change.

- AI 0.121.0: **provider session cleanup now converges.** Real Codex `thread/list` pages carry `readStates`, which its generated schema omits, so the strict absence scan refused every real page on 0.165.0 and 0.166.0. A delete that returned `-32600` ("no rollout found for thread id") could therefore never settle, and retried about once a minute forever. The scan now admits `readStates` as a bounded, discarded map; arbitrary `-32600` is still not success. Backoff also grows, and a retry budget ends in visible `cleanup_exhausted` (fixes #309). Codex cleanup now requires a fresh bounded, content-discarding absence scan even after a successful deletion acknowledgement.

## 0.120.2

- **Fix (urgent):** Codex 0.166.0 turns no longer fail closed at the first
  lifecycle item. 0.166.0 adds nested `item.startedAtMs` and `item.completedAtMs`
  to every thread item, although its generated schema still omits them. The
  `reasoning`, `dynamicToolCall`, `webSearch` and `sleep` allow-lists rejected the
  new keys, so any turn reaching one of those items ended in `provider_rejection`
  and `supervised_provider_turn_uncertain`. All four now admit the two keys as
  optional, typed and bounded metadata: absent on older peers; on start a positive
  integer and null; on completion two positive integers, in order, with the start
  time matching the one observed. Everything else stays strict. See
  [provider sessions](docs/provider-sessions-and-hosted-activity.md).
- **Fix:** opt out of `turn/moderationMetadata` and `thread/readState/changed`, both
  emitted on 0.165.0 and 0.166.0 on the tested account and both fatal to the turn
  under the closed method allow-list. Neither carries settlement or execution
  authority. A peer that ignores the opt-out is still rejected. Older peers ignore
  unknown opt-out methods.
- Add the ignored `live_codex_turn_reaches_authoritative_completion_through_strict_actor`
  test, which runs a real read-only turn through the strict actor on any installed
  Codex version.
- No public API, schema-module or persistence change. No data migration is needed.

## Unreleased - 0.120.1

- Allocate a new immutable package identity for the provider-files documentation review-date update made after `graphql-orm-ai-v0.120.0`. Rust code, AI capabilities, schema module, persistence, authorization and provider behavior are unchanged. No data migration is needed.

## 0.120.0

- Adopt ORM 0.89.0, whose `RuntimeCollection` gains the optional `search`
  member. AI capabilities, persistence and provider behaviour are unchanged.

## 0.119.0 (unreleased)

- Adopt operation catalogue 0.7.0, profiles 0.20.0 and ORM 0.87.0. The
  catalogue's new optional `GraphqlEntitySemanticMetadata::record_version`
  member is the only change; AI capabilities, persistence and provider behaviour
  are unchanged.

## 0.118.0 (unreleased)

- Adopt the breaking public type closure as AI 0.118.0 with profiles 0.19.0,
  catalog 0.6.0 and ORM 0.80.0. Require typed filter contracts/wire 3 and rebuild
  capability bindings. No persistent schema or provider behavior changes;
  spatial/JSON geometry planning remains an outstanding codec gate.

## 0.117.0 (unreleased)

- **Breaking (Cargo feature/default contribution):** disable async-graphql
  defaults. AI retains UUID and base objects, inputs, errors and Json; it does not need email, UI, tempfile or dynamic schema for attachments. Provider TLS flags, schema modules and persistence are unchanged.
- Hosts that relied on incidental email/UI symbols or file-backed
  `UploadValue.content` through ORM's public async_graphql reexport must
  explicitly select the matching upstream flags; see the
  [workspace migration](../../MIGRATION.md#0780-to-0790-explicit-graphql-features)
  for host opt-in examples and byte-backed upload migration. No data migration
  is required.
- **Breaking (Auth types):** adopt reviewed merged Auth 0.24.0 full revision
  `1f4b4bfb6d052d04e6c80b80cb7aa3d0c2ebaacd`; direct hosts must use the same
  selector. This is not a published Auth release claim.

All notable user-visible changes are recorded here. The crate follows
Semantic Versioning and keeps migration instructions in [MIGRATION.md](MIGRATION.md).

Historical development entries below retain their original dependency and
checkpoint facts. For the current workspace baseline and active gates, use the
[implementation status](docs/implementation-status.md) and the central
[AI production-readiness plan](../../docs/plans/active/ai-production-readiness/README.md).

## Unreleased - 0.116.0

- Add `AnthropicProvider::with_endpoint(config, endpoint_policy, secrets,
  endpoint)` for an exact deployment-approved Messages endpoint (gateway,
  regional endpoint or local fake). The endpoint is normalized like the
  OpenAI-compatible adapter and approved by `AiProviderEndpointPolicy` for
  `AiProviderKindInput::Anthropic`. Every egress manifest must name it as the
  destination. Redirects stay disabled; the request shape and version header
  are unchanged; `Debug` redacts the endpoint (`<official>` for `new`).
- `AnthropicProvider::new` and its fixed official endpoint are unchanged.
  Removed the test-only `for_loopback_test` constructor; tests use
  `with_endpoint` with a loopback policy.
- No breaking change; no schema-module change.

## Unreleased - 0.115.0

- Add a Chat Completions-compatible adapter (`provider-chat-completions`, or
  `provider-chat-completions-core` with one `provider-tls-*` feature):
  `ChatCompletionsProvider`, `ChatCompletionsProviderConfig` and
  `ChatCompletionsCapabilities`. It speaks `POST /v1/chat/completions` with
  streamed `chat.completion.chunk` events for Ollama, LM Studio, vLLM,
  llama.cpp server, LocalAI and gateways. It binds an exact
  deployment-authorized endpoint, takes an optional credential, uses declared
  capabilities only (strict function tools, parallel calls, JSON-schema
  output), replays every turn statelessly, assembles fragmented tool calls by
  index, and requires reported usage: a stream without usage fails the turn
  instead of being estimated.
- New provider kind `chat_completions`: `ProviderKind::ChatCompletions`,
  `AiProviderKindInput::ChatCompletions` (GraphQL enum value) and
  `AiSessionProviderKind::ChatCompletions`. Profiles reuse the
  OpenAI-compatible reviewed contract with retained continuation refused.
- AI schema module 0.75.0: persisted provider-kind validation accepts
  `chat_completions`.
- **Breaking (Rust):** `ProviderKind`, `AiProviderKindInput` and
  `AiSessionProviderKind` gain a variant and are now `#[non_exhaustive]`, so
  downstream exhaustive `match`es need a wildcard arm. This is intended as the
  last break of this kind; later provider kinds are additive.
- `SseDecoder` and endpoint normalization are shared internal helpers; the
  OpenAI-compatible adapter's behaviour is unchanged.

## Unreleased - 0.114.0

- Hosts can choose the provider TLS stack. New adapter-only features
  `provider-openai-core`, `provider-anthropic-core`, `provider-xai-core`,
  `provider-ollama-core` and `provider-openai-compatible-core` combine with
  exactly one of `provider-tls-aws-lc`, `provider-tls-ring` or
  `provider-tls-native`. Each existing `provider-*` feature is its `-core`
  feature plus `provider-tls-aws-lc`, so current consumers keep the same stack
  and dependency graph. `provider-tls-ring` builds every provider client from an
  explicit `ring` crypto provider and the platform verifier, without reading or
  installing the process-wide default rustls provider, and pulls in no
  `aws-lc-rs`, `aws-lc-sys` or `quinn`. Zero or several TLS features with an
  adapter fail at compile time. New `scripts/check-ai-provider-tls.sh` and CI
  job `ai-provider-tls` verify all of this, including `jni`, for the Linux,
  Windows and macOS targets. The ring stack needs the system CA store (on
  Linux, for example `ca-certificates`); another dependency enabling rustls's
  default `aws_lc_rs` feature still brings aws-lc into a host's build.
- Responses tool calls without provider retention. The OpenAI adapter (when
  `store_responses` is false) and OpenAI-compatible profiles with custom tools
  and no provider-retained continuation now report `stateless_continuation` and
  accept `ModelContinuationMode::StatelessReplay`. Such turns are sent with
  `store: false` and no `previous_response_id`, replay the bounded conversation
  as Responses input items, and surface no provider response ID. Reasoning is
  not replayed, so reasoning models re-reason on each turn. Retained mode and
  xAI are unchanged; stateless requests to a retaining configuration are
  refused.
- No breaking change: additive features and behaviour only; no public type,
  GraphQL SDL or persistence change. Schema module unchanged.

## Unreleased - 0.113.0

- Add `OrmAiBudgetPolicyProvisioner`, a trusted host-only (Rust, not GraphQL)
  provisioner of deployment-owned budget policies, with `AiDeploymentActor`,
  `AiDeploymentBudgetPolicy` and the `#[non_exhaustive]`
  `AiDeploymentBudgetPolicyOutcome` (`Created`/`Unchanged`/`Diverged`).
  `ensure_budget_policy` validates like `upsertAiBudgetPolicy`, creates a
  missing policy with a redacted `ai.budget_policy.provision` audit fact
  (actor kind `deployment`), and never updates, widens or re-enables an existing
  policy. Interactive MFA edits remain authoritative. `RecentMfaPolicy`, the
  configuration service and `reserve` are unchanged.
- AI schema module 0.74.0: `graphql_orm_ai_budget_policies` gains nullable
  `provisioned_by`, and its `id` is supplied by the engine (random v4 for
  interactive policies, derived v8 for provisioned ones) instead of being
  generated by the ORM. The audit `action` field becomes filterable, which adds
  the index `idx_graphql_orm_ai_audit_events_action` on
  `graphql_orm_ai_audit_events (action)`.
- Restore policy audits validate provisioned rows: a valid deployment actor,
  the derived ID and exactly one matching creation audit fact, collected by an
  action-filtered query bounded by the budget-policy limit.
- No public Rust API break: all additions. `AiBudgetPolicyView` and GraphQL SDL
  are unchanged.

## Unreleased - 0.112.0

- Add opt-in host-bound principal projection. `AiPrincipalProjector` names the
  namespace (for example a verified token audience) a host authenticated a
  principal against; `AiPrincipalProjection::project` stamps it as the
  reference audience and changes nothing else. Install it with
  `with_principal_projection` on the session, disposition, cancellation,
  result-preview, inbox, proposal and approval services; session-event
  subscriptions inherit the session service's projection. New runs, first
  title work and explicit retries persist the projected reference, and every
  admission resolves it, so hosts can keep a strict resolver that requires the
  audience.
- Add `OrmAiSessionService::with_submission_admission`, which strictly resolves
  each submission's final reference before any write.
- With a projection installed, session-event and inbox streams resolve the
  projected reference before their first page, refusing an expired reference.
- Hardening: periodic session-event and inbox reauthorization now closes the
  stream unless the resolution is for exactly the stream's reference and
  principal kind and subject. A conforming resolver already satisfies this.
- All services must share one projection; a service with another projection
  fails closed under a strict resolver (documented; not enforceable across
  independently composed services).
- `AiRunAuthorization` composes with projection: the issuer may return the
  projected or unprojected identity and the projected reference is stored with
  the issued deadline. Without a projection, issuance is unchanged.
- No breaking change: all additions are new types and builder methods, trait
  signatures and GraphQL SDL are unchanged, and services without a projection
  behave exactly as before. No schema-module change.

## Unreleased - 0.111.0

- AI schema module 0.73.0. With ORM/macros 0.74.0 the provider webhook-receipt
  index (`provider_kind, provider_profile_id, provider_response_id, state`) is
  named `idx_graphql_orm_ai_provider_webhook_receipts_p_<hash>` (63 bytes)
  instead of a 105-byte name PostgreSQL truncated. A strict owned plan on
  PostgreSQL proposed recreating it on every run, so hosts that certify a
  composed profile containing the AI module received `BaselineMismatch`. A test
  now holds every AI table, column, index and constraint name to 63 bytes.
  Persistent index change only; no Rust API, GraphQL SDL or data change.

## Unreleased - 0.110.1

- Align with ORM/macros 0.69.0. The private session-activity query schema sets the new `RuntimeRelation::join` member to `None`. No provider, AI runtime, public API or schema change; AI schema module unchanged.

## Unreleased - 0.110.0

- Adopt operation catalog 0.5.0 and AI tool profiles 0.17.0. The crate re-exports
  the profiles' public API, including catalogue types, so this is a breaking
  minor. No provider, AI runtime or schema change; AI schema module unchanged.

## Unreleased - 0.109.1

- Align with ORM/macros 0.56.0 and operation catalogue 0.4.1. A new test proves
  a runtime-composed GraphQL collection reaches `AiGraphqlQueryCapabilityCatalog`
  and `AiCapabilityIndex` through the runtime semantic catalogue with its
  description, classification and export. No provider, AI runtime, public API or
  schema change; AI schema module unchanged.

## Unreleased - 0.109.0

### Changed

- A prepared task-context continuation
  (`AiProviderCallPlan::new_continuation_with_classified_capability_surface`)
  whose budget input-token estimate is below the sealed model-inference figure
  is now admitted when the estimate covers the per-turn share: the figure minus
  `ModelRequest::conservative_provider_tool_surface_tokens`. This applies only
  to a provider-retained continuation; otherwise, or when the per-turn content
  alone exceeds the estimate, it still returns `PreTransportBudgetDenied`. The
  sealed manifest still authorizes the whole figure, including the surface.
- Such a plan executes only through `execute_with_provider_session` with a
  provider whose `AiProvider::freezes_session_tool_surface` is true, including
  through a static-offering reset of a fresh thread. Every other path, and a
  non-freezing provider, returns `PreTransportBudgetDenied` before any session
  claim, thread creation, deletion or budget reservation.

### Added

- `AiProvider::freezes_session_tool_surface` (default `false`). The Codex
  app-server adapter returns true for an experimental dynamic-tools
  registration, whose `thread/start` installs the surface once and whose bound
  turns reject any differing definition (`FrozenDefinitionMismatch`).
- `AiProviderCallPlan::admitted_on_frozen_tool_surface_share` reports whether a
  plan was admitted on the per-turn share.

## Unreleased - 0.108.0

### Changed

- Supervised and read-only coordinators no longer collapse a planner error
  into one opaque code. A planner `Err` now finishes the run as
  `<site>_plan_failed:<classification>`, where the suffix is
  `AiError::classification()` (for example
  `supervised_initial_plan_failed:budget_denied`). It lands on the run row,
  the immutable attempt outcome and the terminal-event failure record, and the
  coordinator emits a `tracing` warning with the run ID and classification.
  Payload text from the error is never recorded.
- A supervised initial plan that is unexpectedly a continuation now fails as
  `supervised_initial_plan_phase_invalid`, matching the read-only
  `initial_plan_phase_invalid`. The former `supervised_initial_plan_invalid`
  is no longer written. Supervised, automatic and subscription continuation
  planner errors use `*_continuation_plan_failed:<classification>`; a
  mismatched continuation plan keeps `*_continuation_plan_invalid`.
- Retry admission for a `Failed` run whose code records an initial planning
  failure (`is_initial_planning_failure_code`), including legacy
  `supervised_initial_plan_invalid` rows, is `allowed` when committed
  reservations prove no provider dispatch was possible, instead of
  `refused_uncertain`. Any possible dispatch still refuses. Continuation
  planning failures remain refused.

### Added

- `is_initial_planning_failure_code` names the pre-dispatch planning codes.
- `ModelRequest::conservative_provider_tool_surface_tokens` reports the share
  of the conservative egress token ceiling taken by tool definitions. The
  `conservative_provider_egress_tokens` documentation now states that the
  ceiling counts a frozen retained tool surface on every turn.

## Unreleased - 0.107.4

- Align with published Auth 0.22.1 and ORM/macros 0.54.1 for finite signed
  role-catalogue capacity. No provider, AI runtime, public API or schema change.


## 0.107.3 - 2026-10-18

- Allocate a new immutable package identity for maintained README guidance
  selecting the coordinated workspace and published Auth 0.22.0 revision.
- Rust implementation and feature selection are unchanged. Consumer API
  compatibility still requires native checks against its chosen baseline;
  no stored-data or schema migration is added.

## [0.107.2] - 2026-10-16

### Changed

- Select published `agql-auth` `v0.21.3` through the workspace dependency and
  ORM 0.50.2. Auth remains locked to the same reviewed 59c0a38f82e8c75459474238799a81f29d4ffa58
  commit. Direct host Auth dependencies must use the same tag selector to share
  principal types. No runtime, GraphQL or persistence behavior changes;
  AI schema module remains 0.72.0.

## [0.107.1] - 2026-10-14

### Fixed

- Read-only `AiAgentContinuation::task_context_state` distinguishes ordinary
  broker continuations from verified native checkpoints needing or retaining
  their exact prepared task context. Hosts can preserve ordinary continuation
  behavior without treating native attachment conflicts as a fallback. Invalid
  private evidence or context bindings remain conflicts; classification grants
  no current authorization, execution, reset or disclosure authority.

## [0.107.0] - 2026-10-13

### Changed

- This pre-1.0 minor is source-breaking: `ProviderRequestContext` loses
  `UnwindSafe`/`RefUnwindSafe`, generated provider-session input literals gain
  `installed_offering_fingerprint`, and the generated aggregate-field enum
  gains a variant while later implicit discriminants shift. Recompile consumers
  and follow the explicit migration instructions; current delivery guards and
  owned schema module 0.72.0 remain required.

### Added

- Keep original static capability subsets in the same broker state, and require
  confirmed exact old-thread deletion before a same-run native continuation
  installs changed definitions on a fresh thread. The opaque original-task
  context is priced and freshly checked; image quota replanning defaults off
  and admits at most one proven unstarted reduction without effect replay.


- Fingerprint-bound protected tool-result JPEG/PNG media, trusted owner resolvers,
  derived original/current disclosure contexts and current source-aware policy.
- Exact tool/profile/destination disclosure boundaries preserve the general
  boundary for ordinary/unknown sources and deny Secret.
- Durable protected source retention and bounded native-history admission;
  unavailable history can be withheld in a fresh ordinary turn without effects.
- SDK-derived image accounting uses the existing atomic turn reservation;
  ambiguous delivery remains uncertain. Codex tool output uses genuine image
  provider parts and source capture labels, with final delivery reauthorization.
- Schema module 0.72.0 adds protected source metadata and a private source index.
- Read-only SDK-minted actual effect attempt/generation remain separate from
  original provider provenance and current disclosure fencing, including after
  approved resume. Missing or changed retained effect evidence is refused.
- Native approved-result wrappers reauthorize their exact protected original source
  instead of falling back to the general boundary for Restricted output.
- Retained unapproved source provenance preserves the exact executor authorization
  policy/digest alongside its effect fence; current source authorization stays separate.
- Complete inference proofs count retained protected pixels together with ordinary
  attachments and their encoded bytes; callback capacity shares the same finite turn.
- Codex protected delivery requires an explicit factory capability and immutable
  guarded-delivery registration marker; legacy dynamic launch support cannot opt in.
- Mid-effect scope/session withdrawal preserves the actual bounded protected output
  under the live effect fence while refusing source admission and disclosure.
- Unsupported adapters default-deny protected source delivery before Restricted
  or media effects. Native no-effect control receipts retain their owning
  admission while releasing unused image capacity.

## [0.106.1] - 2026-10-01

### Fixed

- Raise the finite provider-session static bootstrap and Grok SDK definition
  bounds from 64 to 128. Larger reviewed catalogues can start native sessions
  without omitting tools; exact fingerprints, duplicate/schema rejection,
  provider frame/byte limits and callback bounds remain mandatory.

## [Unreleased]

### Added

- `AiToolAuthorizationDecision::require_authentication` distinguishes current
  authentication renewal from permission denial without granting execution.
  Native classification returns protected, audited non-retryable
  `preflight_authentication_required` or `preflight_authorization_denied` results.
  The model can continue permitted diagnostics and finish with a useful answer.
  Native finalization requires the exact crate-owned undispatched callback receipt,
  protected arguments/result, current rules, egress proof and transaction fences.
  This receipt does not attest absence of earlier idempotent application work;
  ambiguous dispatch and execution failures retain existing recovery behavior.

- Compatible `AiToolAuthorizationPolicy::authorize_request` hook supplies exact
  server-authored invocation metadata to current host policy, both before normal
  execution and during approved reauthorization. Existing implementations retain
  their scope/variable decisions through the default hook. Hosts resolve session
  ownership and grants through public runtime services; metadata alone grants no
  authority. `AiSessionService::session_for_run` supplies a bounded, current
  owner/tenant/scope-authorized shell without exposing runtime tables or payloads.
  No persistence or GraphQL contract changes.

### Fixed

- Thread-targeted Codex startup warnings can precede the first thread response.
  Their bounded target is staged without binding an active thread; both the
  response and started notification must subsequently agree with that exact
  target. Conflicting warnings or lifecycle IDs remain rejected, and warnings
  never complete startup, authorize tools, or expose their text.

- Bounded Codex runtime warnings emitted during the sole outstanding `thread/start`
  RPC no longer abort startup. Unthreaded warnings before the first thread binding
  and exact matching warnings during either response/notification ordering are
  discarded without completing startup, granting tools, or exposing text. Unknown
  thread IDs, idle/late warnings, malformed content and warning floods remain denied.

- Proved pre-execution application refusals close the exact automatic or approved
  tool call and return a protected, egress-authorized `not_started_*` result to
  the model. Native completed-turn checkpoints admit those exact failure
  envelopes, allowing subsequent reads and a final answer. Foreign bindings,
  raw GraphQL codes, timeouts and possible effects remain recovery-required.
- Preserve list and total-record disclosure limits as `result_budget_exceeded`.
  Generic execution failures now use `resolver_execution_failed` without
  claiming invalid arguments or permitting an identical blind retry.
- Advance schema module to `0.70.0` for new durable refusal and failure-code
  semantics, without table or column changes or historical evidence rewrites.

### Added

- Compatible `AuthenticatedGraphqlExecutor::execute_registered` hook and exact
  registered/remote refusal helpers for trusted execution-owner integrations.


### Added

- Add authoritative, owner/policy-scoped activity snapshots to bounded session lists.
  At most five batched ORM metadata reads select the newest durable run request
  per visible session, including explicit retry lineage; no N+1 bootstrap, full history, or protected payload reads.
  A stable inbox horizon prevents old replay from replacing initial state. Inbox
  retention and late completion of older runs do not change selected-run status.

### Fixed

- Native no-effect control replies explicitly tell providers to finish the turn
  before human approval can be published, without polling, sleeping or retrying.
  New guided v2 receipts retain no-effect/retry-false authority; exact historical
  v1 checkpoint values remain readable. Older readers cannot adopt v2 evidence.
  Advance AI schema module to `0.69.0` for these persistent semantics, without
  table/column changes or evidence rewrites. The module and backup fingerprints
  change; older snapshots retain their original restore compatibility boundary.

- Release exact supervised run process ownership after terminal outcomes and
  parked waits, retaining durable provider cursors for fenced resume. Empty-thread
  owner-slot admission deferral remains distinct from uncertain provider dispatch;
  later provider errors cannot be reclassified as safe pre-transport retries.
- Admit Codex 0.156.1's strictly typed, turn-correlated `sleep` display lifecycle
  after native approval control replies. Duration metadata cannot execute an
  application action, extend the absolute turn deadline, or publish approval;
  malformed, duplicate, cross-turn and unmatched lifecycle evidence stays closed.

## [0.102.2] - 2026-09-28

### Fixed

- Made restore-ordering regression fixtures independent of wall-clock creation
  timestamps, retaining timestamp-first ordering, deterministic ID ties and
  repeated evidence-digest checks. Runtime and schema behavior are unchanged.

## [0.102.1] - 2026-09-28

### Fixed

- Native turns containing only completed callbacks now count prior executions once
  and persist final output, including automatic mutations, failed reads and fixed
  broker calls. A distinct protected completion checkpoint binds ordered durable
  results, current rules and egress with atomic row-version and cohort validation;
  it cannot be adopted as pending execution. Existing uncertain runs are not
  reopened or replayed. AI schema module advances to `0.68.0` for the new persistent
  checkpoint semantics; no table or column changes are required.
- Added wire-only regressions for native pending/paused approval replies on Codex
  and Grok, including authoritative usage and rejection of unknown activity. These
  checks do not expand provider compatibility or establish live approval acceptance.

## [0.102.0] - 2026-09-26

### Added

- Classified capability-surface constructors and native turn delivery binding
  preserve the crate-owned read-only discovery/describe/execute broker alongside
  exact static mutation bootstrap tools. Native broker reads use the existing
  durable service, including after an approval becomes pending. Retained-session
  fingerprints bind the delivery configuration across approved resumption.

- Exact registered remote mutation binding behind the opt-in
  `RegisteredQueriesAndMutations` adapter policy; query-only remains the
  default. Mutation transport contexts are single-use, including ambiguous
  failures. Issuers can inspect actual validated variables through the
  compatible `issue_for_request` hook and opaque runtime-authored execution
  provenance, including exact consumed approval and current policy bindings.
- Explicit classified plans and native coordination for sequential reads,
  policy-authorized automatic mutations, and policy-tightened one-shot
  approvals. A prepared native approval is non-executable while the provider
  turn runs; separately authorized control receipts distinguish pending
  approval and paused later mutations from application results.
- Distinct protected native source and approved-outcome checkpoints preserve
  ordered callbacks, prior completed effects and original usage accounting.
  Resumption executes only the pending approved action and delivers a fresh
  framework outcome to the retained provider without reusing its consumed
  native callback response. Uncertain effects remain recovery-required.
- `AiApprovalAccessPolicy::can_access_bound_approval` and opaque verified
  `AiApprovalAccessEvidence` for current resource-specific authorization across
  request, read, decide, revoke and consume. Existing policies inherit the
  coarse access hook; denied list entries are omitted. Canonical preview
  details now have a bounded 2 MiB serialized JSON ceiling.
- AI schema module `0.67.0` adds protected native approval candidates and
  optional trusted tool-call provenance, plus native checkpoint, retention and
  cancellation semantics. Ordinary read-only and single supervised paths keep
  their existing admission and recovery contracts.

### Fixed

Provider and retained-session heartbeat maintenance now continues polling the provider's
in-flight persistence while renewal waits. A started renewal settles even if the provider
finishes first, retaining the new row-version proof. This prevents self-deadlock on a
provider-held writer without replaying provider requests or application tools. No data migration
is needed.

## [0.101.0] - 2026-09-25

### Added

- Separate `ProviderInvalidDynamicToolCall` and default-denying
  `ProviderDynamicToolResponder::reject_invalid_arguments` contracts for offered,
  correlated requests that violate their argument schema. Codex and Grok route these
  to the coordinator's durable failure service without executing the tool. The model
  receives the existing `invalid_arguments` correction envelope and can issue a new
  corrected call within the same turn. Validated dynamic-call construction is unchanged.

### Fixed

- Retry classified retryable run-start/heartbeat database transactions within
  the configured transaction bound. A competing SQLite writer no longer turns
  the first transient renewal error into immediate lease loss. Expiry is checked
  after write-lock admission on every attempt; stale/conflicted fences and
  non-retryable failures still stop. Provider and tool effects never repeat.

- Compact adjacent streamed text, visible-summary and same-call argument
  fragments into bounded retained events. A valid long response no longer
  exhausts the event-count limit solely because the provider sends tiny deltas.
  Individual and cumulative incoming byte limits, lifecycle ordering, current
  authorization, metering and live persistence remain enforced.

- Explicitly exclude Grok hosted `web_search` and `x_search` in the frozen ACP
  profile. Hosted tools are separate from `toolConfig`; omitting native tools
  alone did not enforce the adapter's existing no-hosted-search contract.
  Unsupported native activity remains rejected, with no prompt or tool replay.

- Return a durable, bounded v2 correction for locally rejected broker query plans.
  Unsupported relationship bounds/arguments receive exact repair guidance without
  echoing model values, private schema details or internal errors. Rejected plans
  execute nothing; fresh corrected calls retain current authorization, budgets,
  checkpointing and egress-audit requirements.

- Make discovery's namespace, kind and entity/class filters optional in its model
  schema, matching the broker's existing deserialization and search behavior.
  Omitting unused filters no longer rejects otherwise valid searches. Explicit
  null remains supported; required search text/count, bounds and unknown-field
  rejection are unchanged.
- Permit Grok's unidentified pending display notification only when followed by
  its failed-before-execution update. Unknown names can be corrected by the model;
  progress, success, duplicate lifecycle and unresolved prompt completion remain
  rejected. Application tools still require the correlated authorized SDK callback.
- Count unexecuted schema rejections against the same per-run tool/rule budget,
  recheck cancellation, and preserve Codex callback accounting through the rejection
  responder decorator.
- Preserve completed schema-rejection lifecycles through provider and coordinator
  normalization only when the exact callback and arguments match a successfully
  persisted, disclosure-approved rejection. Audit failures keep the renewed run fence
  and fail closed; duplicate callbacks cannot execute or repeat persistence.
- Normalize the exact bounded Grok `workflows-reload` response alongside
  `skills-reload`. These internal directory-watcher notices do not complete prompts,
  execute tools, alter authorization or trigger retries.

## [0.100.2] - 2026-09-24

### Fixed

- Treat Grok's fully metered `end_turn` / `action_stationarity` outcome as a
  completed provider turn with an explicit partial-work explanation. The native
  repeated-activity guard can stop a legitimate read-only loop without a model
  answer; the adapter no longer misreports that terminal as an uncertain
  protocol violation. Completed tool results and usage settle once, and an
  ordinary user follow-up can continue. No automatic prompt or tool replay is
  introduced; missing/invalid usage, pending callbacks, cancellation and other
  terminal categories still fail closed.

- Suppress Codex `account/updated` status broadcasts through the exact documented
  initialization opt-out. A startup account-status update no longer aborts
  `thread/start`. Authentication errors and failed turns remain authoritative;
  no login, logout, token refresh or account mutation is introduced.
- Preserve closed Grok protocol rejection categories for session/model binding,
  broker and tool lifecycle, unsupported native tools or notifications, side
  inference/background activity, response completion and wire/reload limits.
  Diagnostics contain no provider strings and do not change recovery or replay
  eligibility. The historical production frame
  remains unavailable; the stationarity failure is proven in a fresh synthetic
  installed-provider fixture, not reconstructed from protected production data.

## [0.100.1] - 2026-09-24

### Fixed

- Admit bounded, session-bound native Grok retry-status notifications during an
  existing prompt. A transient provider failure can recover without the host
  resubmitting the prompt or replaying completed application tools. Exhausted
  retries and terminal provider failures remain uncertain; provider error text
  is discarded and successful completion still requires complete usage.

## [0.100.0] - 2026-09-24

### Added

- Reserve the final inline tool slot for a durable, non-retryable
  `tool_call_limit_reached` result. The provider can summarize already-authorized
  evidence instead of abruptly losing its response. No application tool runs in
  that slot, and attempts beyond the hard ceiling still fail closed.
- Host-selectable application-tool ceilings up to 1,024 per provider call and
  Grok model-round ceilings up to 1,024, with unchanged defaults and accounting.
- Closed diagnostics distinguish native execution limits, incomplete usage and
  invalid usage from generic provider rejection; none contains provider content.
  These reasons survive the executor into durable recovery outcomes, without
  changing uncertain accounting or admitting replay.


### Fixed

- Safe read-failure responses now retain a terminal `egress_audit_failed` row
  and renewed lease when their disclosure audit fails, matching successful
  result handling instead of stranding the row as `executing`.

- Egress audit check-and-insert now uses a state-machine transaction, avoiding
  SQLite deferred read-to-write races between concurrent disclosures. Retryable
  transaction conflicts receive at most three retries; exact decision replays
  remain idempotent and changed evidence still fails closed.

### Added

- Immutable owner-admitted provider/profile/model/effort selections on sessions
  and atomic queued-run snapshots; retries retain their source selection.
- A lease-fenced current-owner routing reader and a shared generic/host creation
  admission resolver. Explicit legacy pinning requires exact idle retained
  descriptor and historical effort evidence; ambiguous history stays readable.
- Title workers receive the session choice for host account/billing isolation.
- Explicit `Ultra` reasoning effort through reviewed model profiles, with no
  fallback mapping. AI schema module advances to `0.65.0`.

### Fixed

- Checkpoint argument hashing explicitly sorts nested object keys to match
  durable tool hashing when another package enables `serde_json/preserve_order`.
  Combined AI/tool-profile tests now exercise that feature-unification path.

## [0.98.5] - 2026-09-23

### Fixed

Dynamic provider responders retain the renewed run lease when a tool result was
durably persisted but denied model disclosure. The provider still receives a
rejection, while terminal recovery can use the current fence instead of failing
with a stale-row conflict. Completed tool execution is not replayed.

Grok SDK callbacks now emit validated normalized tool start/completion events.
The retained executor can match durable results to those calls and settle a
successful turn instead of rejecting it as an incomplete tool lifecycle.

## [0.98.4] - 2026-09-23

### Fixed

Keep inline provider tool futures polled while run heartbeats, retained-session
heartbeats and live-output flush timers wait for their shared lease. This avoids
self-deadlock and lease expiry without releasing the tool execution fence.

## [0.98.3] - 2026-09-22

### Added

Opt-in `provider-grok-acp` provides a bounded ACP provider, frozen registration,
SDK reverse-MCP broker, retained resume/deletion and uncertain cancellation using
existing coordinator contracts. Fixed-title empty-session preflight suppresses
native title inference; exact protocol generations and internal acknowledgments
are handled without widening the tool surface. Factories own isolated process
launch and must explicitly admit the reviewed profile. Budgets retain the existing
estimate/reserve/actual semantics, including complete actual usage above estimates;
no native hard token ceiling is claimed. Pending-launch and abandoned-session
futures terminate safely. Literal JSON-string input envelopes prevent native
slash-command dispatch and implicit file expansion before tool admission. No
schema or data migration is introduced.

## [0.98.2] - 2026-09-15

### Added

Optional `AiRunAuthorization` and `AiRunAuthorizationIssuer` let a trusted host admit
a new message or explicit retry with a bounded active-session deadline independent
of the submitting access credential. Session and disposition services remain opt-in;
all current-authority checks remain mandatory. Existing runs are never extended.
The persistent semantic module advances to **0.64.1**, without DDL or data backfill.

### Fixed

Discovery-cache identity excludes the work deadline while preserving all other principal
bindings. Freshly admitted runs can reuse metadata; loaded execution handles still bind
the complete reference, and describe continues to check current expiry and authority.

## [0.98.1] - 2026-09-15

### Added

Optional `AiCapabilityDiscoveryBroker::with_discovery_cache` retains bounded
principal/session-specific discovery metadata across fenced runs for up to seven days.
A cached candidate can be described without repeating discovery. Current index fingerprints,
principal rehydration and host policy are checked before a fresh run-bound execution handle
is issued. Cache expiry, eviction or process restart requires discovery again. No data migration
or GraphQL contract change is required; the cache is disabled by default.

## [0.98.0] - 2026-09-15

### Fixed

Conversation bootstrap now includes nullable `AiConversationRunSummary::failure_disposition`
(`FailureDisposition` with Pascal naming), using the existing `AiRunDisposition`
enum. Acknowledged or retried failures retain their source terminal row for
audit, but clients must suppress failure actions when this field is present.
Rust struct initializers must supply the new field. No data migration is required;
the projection reads existing disposition records and does not change the schema.
Replay `run_failure_acknowledged` and `run_retry_queued` by `sourceRunId` and
retain the terminal disposition across older or duplicate failure events.
The bootstrap watermark remains a resume floor: projected state may lead it.

## [0.97.2] - 2026-09-10

### Fixed

Codex 0.154 `deprecationNotice` notifications are admitted only while the
exact retained `thread/resume` response is pending. Summary and optional
details are bounded and discarded as a content-free runtime warning, sharing
the existing warning count and byte ceilings. They never establish resume
readiness or grant capabilities. No public API or data migration is required.

## [0.97.1] - 2026-09-04

Persistent schema module: **0.64.0** (unchanged from 0.97.0).

### Fixed

- Remote GraphQL tool authorization failures now remain `Forbidden`, allowing
  the existing safe application-tool boundary to report the non-retryable
  `authorization_denied` result instead of mislabelling the failure as resolver
  validation.
- Principal reauthorization failures now remain `ReauthorizationFailed`
  rather than being collapsed into a resolver failure.

There is no database, data, table, column, index, constraint, backfill,
protected-payload, GraphQL SDL, backup, or restore migration.

## [0.97.0] - 2026-09-03

Persistent schema module: **0.64.0** (unchanged from 0.96.2).

### Fixed

- A host transport's typed oversized-response refusal and the runtime's own
  descriptor byte-bound rejection now remain a distinct
  `result_budget_exceeded` application-tool failure instead of being reported
  as resolver validation failure.

### Security

- Oversized response bodies remain undisclosed. The typed result is
  content-free and retryable, allowing a provider to narrow or paginate the
  request without treating the resolver contract as invalid.

There is no database, data, table, column, index, constraint, backfill,
protected-payload, GraphQL SDL, backup, or restore migration.

## [0.96.2] - 2026-09-02

Persistent schema module: **0.64.0** (unchanged from 0.96.1).

### Fixed

- The fixed capability broker now makes its empty argument, relationship and
  root-bound wrapper fields genuinely optional. Its execute definition tells
  providers to copy only paths admitted by the loaded `planSchema`, flatten
  scalar argument leaves, and omit `maximumItems` unless that exact schema
  exposes a root result bound.
- A scalar or custom object result no longer fails solely because a provider
  was forced to invent an inapplicable root bound or send empty placeholder
  collections around an otherwise valid closed query plan.

### Security

- The authoritative schema-derived compiler, exact loaded reference,
  capability fingerprint, public selection allow-list, argument validation,
  resolver authorization and result budgets remain unchanged. Optional broker
  transport fields grant no additional query field or argument.

There is no database, data, table, column, index, constraint, backfill,
protected-payload, GraphQL SDL, backup, or restore migration.

## [0.96.1] - 2026-09-02

Persistent schema module: **0.64.0** (unchanged from 0.96.0).

### Fixed

- A correlated Codex turn may now continue streaming when a later assistant
  segment reopens an already completed `agentMessage` identifier. Multi-step
  tool turns no longer require provider-session recovery solely because this
  side-effect-free lifecycle identifier was reused.

### Security

- Reopening is restricted to a completed identifier whose stored type and new
  type are both exactly `agentMessage`. Duplicate-active identifiers, type
  changes, reasoning, tool and web-search reuse, malformed correlation, and
  more than 256 tracked item starts in one turn remain fail-closed.

There is no database, data, table, column, index, constraint, backfill,
protected-payload, GraphQL SDL, backup, or restore migration.

## [0.96.0] - 2026-09-02

Persistent schema module: **0.64.0** (unchanged from 0.95.14).

### Fixed

- An active retained provider-session binding whose exact server-authored
  descriptor, transcript fingerprint, watermark, or lifetime no longer
  matches the current turn is now atomically fenced into cleanup. The run
  defers before provider dispatch, exact absence is recorded, and a compatible
  generation may rebind instead of leaving the application session stranded.
- A `RecoveryRequired` run may now be retried when committed rows prove both
  that no assistant output exists and that no provider dispatch was possible.
  Missing reservations and exclusively released/expired reservations are the
  only no-dispatch proofs.

### Security

- Reserved, committed, uncertain, and unknown reservation states continue to
  refuse replay. Same-run replacement after cleanup is authorized only when
  exact provider absence and committed no-dispatch evidence both exist; an
  incompatible live cursor is never resumed or silently replaced.

`AiRunRetryEvidence` adds the required `provider_dispatch_possible` field.
There is no database, data, table, column, index, constraint, backfill,
protected-payload, GraphQL SDL, backup, or restore migration.

## [0.95.14] - 2026-09-01

Persistent schema module: **0.64.0** (unchanged from 0.95.13).

### Fixed

- The strict Codex actor now admits the documented generic `warning`
  notification during an exact retained `thread/resume` handshake as well as
  during a correlated turn. Warning content is discarded, count and bytes are
  bounded independently for each resume or turn window, an optional thread ID
  must match, and the notification never advances resume readiness.

### Security

- Warnings remain rejected during new-thread creation, deletion, state-index
  scans, and idle periods. A retained turn still requires the correlated
  resume response plus matching started notification, or the reviewed
  content-free usage fallback.

There is no database, data, table, column, index, constraint, backfill,
protected-payload, GraphQL SDL, backup, or restore migration.

## [0.95.13] - 2026-09-01

Persistent schema module: **0.64.0** (unchanged from 0.95.12).

### Fixed

- A freshly initialized Codex process actor can now adopt the exact frozen
  web-search policy carried by a retained session while encoding
  `thread/resume`. An actor that already owns retained state continues to
  reject any domain-policy or call-ceiling change.

There is no database, data, table, column, index, constraint, backfill,
protected-payload, GraphQL SDL, backup, or restore migration.

## [0.95.12] - 2026-09-01

Persistent schema module: **0.64.0** (unchanged from 0.95.11).

### Fixed

- The strict Codex actor now exposes an exact retained-resume readiness proof.
  A host can wait for both the correlated `thread/resume` response and matching
  `thread/started` notification, in either order, before preparing a turn. The
  existing content-free retained-usage snapshot remains the only reviewed
  fallback.
- Typed Codex failures proven to occur before `turn/start` are now classified
  before dispatch. Their budget reservation is released, a retained cursor is
  fenced for cleanup, and the run closes as retryable `Failed` instead of
  incorrectly requiring uncertain-effect recovery.

### Security

- Only the typed newly-bound and retained pre-turn rejection variants can cross
  the proof-bearing pre-dispatch path. Ordinary adapter failures and every
  failure during or after `turn/start` remain possibly dispatched and continue
  to require recovery.

There is no database, data, table, column, index, constraint, backfill,
protected-payload, GraphQL SDL, backup, or restore migration.

## [0.95.11] - 2026-09-01

Persistent schema module: **0.64.0** (unchanged from 0.95.10).

### Fixed

- An absence-proven deleted provider-session generation can now rebind under
  the current server-authored provider, registration, policy, model, protocol,
  and capability descriptor. A reviewed runtime change no longer strands the
  durable application session behind its historical descriptor.
- Losing the replacement compare-and-swap discards the fresh empty provider
  session and safely defers the run instead of reporting an uncertain provider
  turn. A residual deleted tombstone is likewise treated as a safe deferral.

### Security

- Live cursor resume still requires the complete descriptor to match exactly.
  Replacement remains available only after exact provider absence is persisted
  and the protected cursor is cleared. Rebind atomically revalidates the owner,
  session, scope, run, attempt, lease, row, claim, cleanup generation, absence
  evidence, canonical transcript, and current descriptor before any business
  input or tool request crosses the provider boundary.

There is no database, data, table, column, index, constraint, backfill,
protected-payload, GraphQL SDL, backup, or restore migration.

## [0.95.10] - 2026-08-28

Persistent schema module: **0.64.0** (unchanged from 0.95.9).

### Fixed

- Retained Codex cleanup now uses the stable provider profile and versioned
  cursor kind as its provider-state namespace. Older protected threads can be
  deleted after model, executable, sandbox, bootstrap, tool, reasoning,
  registration-fingerprint, or wire-profile changes instead of remaining in
  cleanup backoff.

### Security

- Mutable registration fields remain mandatory for create, resume, and every
  turn. Cleanup requests still originate only after the protected cursor's
  authenticated binding to the complete durable descriptor and cursor
  fingerprint is verified. The deletion adapter rejects a different provider
  family, provider profile, or cursor kind before launching a process, and the
  exact deletion/absence actor remains unchanged and fail-closed.

There is no database, data, table, column, index, constraint, backfill,
protected-payload, GraphQL SDL, backup, or restore migration.

## [0.95.9] - 2026-08-28

Persistent schema module: **0.64.0** (unchanged from 0.95.8).

### Fixed

- Retained Codex cleanup no longer depends on interpreting an unstructured
  `thread/delete` error when the provider thread is already absent. After an
  ambiguous deletion failure, a second fresh initialized process can now
  exhaust the provider's bounded active and archived state index and issue an
  authoritative content-free absence outcome.

### Security

- The fallback fixes state-DB-only reads, all source kinds, the active and
  archived partitions, stable creation ordering, exact opaque-cursor matching,
  page and total-record ceilings, pagination progress, empty thread turns, and
  strict response correlation. Raw thread titles, previews, paths, and metadata
  are discarded inside the protocol actor and never enter the absence proof or
  logs. Any target match, malformed or content-bearing turn payload, provider
  error, timeout, repeated cursor, or exhausted bound fails closed.

There is no database, data, table, column, index, constraint, backfill,
protected-payload, GraphQL SDL, backup, or restore migration.

## [0.95.8] - 2026-08-28

Persistent schema module: **0.64.0** (unchanged from 0.95.7).

### Fixed

- Codex app-server cleanup can now delete one exact protected retained-thread
  cursor from a fresh initialized process. Cleanup no longer requires that
  process to have created or resumed the thread first, so a failed or uncertain
  provider turn can reach authoritative deletion and safe rebind instead of
  remaining in cleanup backoff indefinitely.

### Security

- Detached deletion remains a closed typed operation. It requires the exact
  cursor kind and bounded reference, an initialized idle actor, one correlated
  `thread/delete` request, and an empty success result. An actor bound to a
  different thread, an active or pending turn, concurrent lifecycle work,
  malformed or non-empty results, mismatched responses, and repeated deletion
  are rejected.

There is no database, data, table, column, index, constraint, backfill,
protected-payload, GraphQL SDL, backup, or restore migration.

## [0.95.7] - 2026-08-27

Persistent schema module: **0.64.0** (advanced from 0.63.0).

### Fixed

- A later retained provider turn now atomically adopts the freshly authorized
  run principal reference after proving the same durable session owner and
  scope. Credential or login-session rotation for that owner no longer turns
  a valid conversation binding into an unrecoverable claimed row.
- Bind, rebind, ordinary claim, claim heartbeat, and wait reclaim now
  materialize their exact private claim proof inside the state-machine
  transaction. Any claim-construction or audit failure rolls back the state
  mutation instead of stranding a row behind a proof the caller never
  received.

### Security

- Principal rotation is not identity or authority transfer. Every run still
  resolves the current credential, proves the durable owner and exact scope,
  applies current access and content-protection policy, and wins the exact
  run and binding fences before the stored safe reference changes. Different
  owners, scopes, stale fences, revoked authority, malformed records, and
  concurrent claim attempts remain rejected.
- The rotation audit contains only stable binding/run identifiers and a closed
  reason code; it records no token, cursor, prompt, result, role, or scope
  content.

The schema module advances because the durable principal-reference semantics
change. There is no entity, table, column, index, constraint, protected-
payload, GraphQL SDL, backup, restore, or data backfill migration.

## [0.95.6] - 2026-08-27

Persistent schema module: **0.63.0** (unchanged from 0.95.5).

### Fixed

- The Codex app-server actor now admits schema-valid completed web-search
  attempts whose opaque text-result record omits success-only domain or URL
  metadata. It also admits bounded credential-free HTTP page actions reported
  by the provider. Incomplete and non-HTTPS result records remain available to
  the provider model but do not cross the typed host-metadata boundary. The
  host-authored call ceiling is now frozen into the retained-thread contract
  and supplied as a trusted model instruction as well as being enforced by
  the actor.

### Security

- The complete opaque result array remains count- and byte-bounded. Any
  bounded action or result URL must use HTTP or HTTPS without credentials and
  satisfy normalized-host and active domain-policy rules. Only complete HTTPS
  result records with a valid reference are exposed as typed host metadata.
  Strict frame correlation and lifecycle pairing are unchanged. The model-
  facing ceiling is defense in depth; the actor remains authoritative and
  rejects any excess lifecycle.

There is no database, data, table, column, index, constraint, backfill,
protected-payload, GraphQL SDL, backup, or restore migration.

## [0.95.5] - 2026-08-26

Persistent schema module: **0.63.0** (unchanged from 0.95.4).

### Fixed

- The Codex app-server actor now follows the generated 0.148.0 notification
  envelope contract by accepting an omitted outer `emittedAtMs` field for
  every allowlisted notification. A supplied timestamp remains strictly
  validated as a positive signed integer.

### Security

- This compatibility changes only optional outer metadata. The exact method
  allowlist, required method-specific fields and lifecycle timestamps,
  thread/turn/item correlation, content bounds, warning ceilings, and native-
  surface restrictions remain enforced. Explicit `null`, non-integer,
  non-positive, duplicate, malformed, unknown, mismatched, late, and flooding
  frames remain rejected.

There is no database, data, table, column, index, constraint, backfill,
protected-payload, GraphQL SDL, backup, or restore migration.

## [0.95.4] - 2026-08-26

Persistent schema module: **0.63.0** (unchanged from 0.95.3).

### Fixed

- The Codex app-server actor now follows the generated 0.148.0 generic-warning
  contract by accepting a missing outer `emittedAtMs` field during an exactly
  correlated turn. A timestamp supplied by Codex remains strictly validated.

### Security

- This compatibility applies only to the content-free `warning` event. Its
  exact params, lifecycle and thread correlation, control-character checks,
  per-message size, per-turn count and aggregate byte ceilings remain
  enforced. `null`, non-integer, non-positive, duplicate, malformed,
  mismatched, late, and flooding warnings remain rejected. Every other server
  notification still requires a positive signed `emittedAtMs`.

There is no database, data, table, column, index, constraint, backfill,
protected-payload, GraphQL SDL, backup, or restore migration.

## [0.95.3] - 2026-08-26

Persistent schema module: **0.63.0** (unchanged from 0.95.2).

### Added

- Hosts may use the dependency-owned bounded relationship-argument projection
  policy when compiling generated query catalogues. Deep selections and
  collection bounds remain available when a deployment omits provider-authored
  relationship filters from wide schemas.

### Security

- Default compilation is unchanged. A restricted projection only removes
  provider input; the canonical compiler, current target and principal policy,
  disclosure enforcement, and resolver authorization remain mandatory.

There is no database, data, table, column, index, constraint, backfill,
protected-payload, GraphQL SDL, backup, or restore migration.

## [0.95.2] - 2026-08-26

Persistent schema module: **0.63.0** (unchanged from 0.95.1).

### Changed

- Fixed-broker generated-query definitions now expose exact public scalar
  selection paths as one closed string enum. This preserves the existing
  compact-plan JSON while keeping wide relationship graphs within provider
  schema-size limits.

### Security

- The compiler-owned selection allowlist remains exact and closed. Unknown,
  hidden, secret, non-exportable, cyclic, over-depth, over-cardinality, stale,
  and over-budget plans remain rejected.

There is no database, data, table, column, index, constraint, backfill,
protected-payload, GraphQL SDL, backup, or restore migration.

## [0.95.1] - 2026-08-25

Persistent schema module: **0.63.0** (unchanged from 0.95.0).

### Fixed

- The Codex app-server web-search lifecycle now follows the generated 0.148.0
  action contract: non-search completions may carry an empty query, bounded
  extension fields no longer reject recognized text results, and opaque future
  result types are accepted without being exposed as structured host metadata.

### Security

- The complete opaque result array remains count- and byte-bounded. Recognized
  text results still require bounded fields, a valid reference, an HTTPS URL,
  matching normalized host, and the active domain policy before exposure.
  Strict frame correlation, lifecycle pairing, and per-turn call ceilings are
  unchanged.

There is no database, data, table, column, index, constraint, backfill,
protected-payload, GraphQL SDL, backup, or restore migration.

## [0.95.0] - 2026-08-25

Persistent schema module: **0.63.0** (unchanged from 0.94.0).

### Fixed

- Initial provider-retained dynamic application-tool plans now admit
  independently governed provider built-ins, including hosted search, instead
  of rejecting the combined plan before provider transport.

### Security

- Coexistence does not grant a built-in capability. The provider call still
  requires a structurally valid built-in request, an exact provider capability,
  resolved-rule permission, separately authorized egress, bounded call and
  budget capacity, and authoritative lifecycle usage accounting. Attachments,
  tool-result input, reasoning summaries, output schemas, and continuations
  remain prohibited by the initial dynamic-tool constructor.

There is no database, data, table, column, index, constraint, backfill,
protected-payload, GraphQL SDL, backup, or restore migration.

## [0.94.0] - 2026-08-23

Persistent schema module: **0.63.0** (unchanged from 0.93.2).

### Added

- Fixed-broker `describe` results now include conservative compiler-owned root
  and total result-record costs and disclose whether a root bound is required.

### Changed

- Capability discovery adopts tool-profile index contract version `2` and
  ranks mechanical operation shape before entity, execution target, namespace,
  and lexical relevance.

There is no database, data, table, column, index, constraint, backfill,
protected-payload, GraphQL SDL, backup, or restore migration.

## [0.93.2] - 2026-08-23

Persistent schema module: **0.63.0** (unchanged from 0.93.1).

### Fixed

- Failed application-tool previews now require the descriptor's explicit
  browser-preview opt-in and the same fresh current host tool-policy
  preauthorization as successful previews.
- Egress-denied rows are never browser-previewable, even if their persisted
  authorization code resembles a public failure envelope.
- The safe failure-code browser mapping now has an exhaustive enum guard, so
  adding a failure variant requires an explicit visibility decision.

### Security

- Failure previews remain current-owner, current-session/scope-authority,
  exact-descriptor, public-classification, exact-envelope, and host-projection
  gated. Revoked tool policy or missing browser opt-in now fails closed before
  protected arguments or results can cross the browser boundary.

There is no database, data, table, column, index, constraint, backfill,
protected-payload, GraphQL SDL, backup, or restore migration.

## [0.93.1] - 2026-08-23

Persistent schema module: **0.63.0** (unchanged from 0.93.0).

### Fixed

- Re-export `AiCodexAppServerWebSearchTurnConfig` from the crate root so
  downstream implementations of the public retained-process trait can name
  its web-search configuration argument.

There is no schema, data, protected-payload, GraphQL SDL, backup or restore
migration in this release.

## [0.93.0] - 2026-08-23

Persistent schema module: **0.63.0** (unchanged from 0.92.0).

### Added

- The Codex app-server launch profile now has a generic, default-disabled
  `with_web_search(bool)` setting. An enabled profile removes only the
  `standalone_web_search` process disable, advertises the reviewed web-search
  capability, and projects request-authorized `PublicWeb` or allowed-domain
  policy into the closed thread configuration.
- The strict protocol actor now admits correlated native `webSearch` item
  start/completion lifecycles and exposes bounded typed actions, queries, call
  identifiers, and structured result metadata. Consumers can count exact
  lifecycles, settle completed-call pricing, and audit returned domains.

### Security

- Search remains off for every existing registration. Shell, Code Mode, MCP,
  browser/computer control, files, plugins, collaboration, and other native
  surfaces remain disabled when search is enabled.
- Allowed-domain results are independently checked for HTTPS URLs, matching
  normalized hosts, subdomain scope, field/result byte ceilings, exact
  lifecycle correlation, and the request's maximum call count. Native Codex
  has no block-domain control, so `BlockedDomains` requests fail as
  unsupported rather than silently broadening access.
- Search results enter provider model context before the completion lifecycle
  reaches the consumer. Exposed result metadata supports downstream audit and
  classification, but does not represent pre-context mediation or source
  trust.

There is no schema, data, protected-payload, GraphQL SDL, backup or restore
migration in this release.

## [0.92.0] - 2026-08-23

Persistent schema module: **0.63.0** (unchanged from 0.91.1).

### Added

- `AiToolCallResultPreviewView` now includes an optional host-projected
  `arguments` value. `AiToolResultPreviewAuthorizer` has a default-deny
  `authorize_and_project_arguments` seam so existing hosts disclose nothing
  until they opt in.
- Owner-authorized previews now return the existing versioned, content-free
  `AiApplicationToolFailureEnvelope` for a durably failed read tool when its
  state, public classification, stored authorization code, and protected
  envelope agree exactly.

### Security

- The preview service still rehydrates the current principal and checks exact
  session ownership plus current session/scope read authority. Successful
  results retain descriptor fingerprint, current tool policy, disclosure
  schema, classification, depth, record, and byte validation.
- Argument projection is independently default-deny, host-authored, and
  capped at 64 KiB. A missing/stale descriptor can return only the public safe
  failure envelope, never stored arguments. Secret-classified results remain
  unavailable to the browser.

There is no database, data, table, column, index, constraint, backfill,
protected-payload, backup, or restore migration. The GraphQL SDL adds the
nullable `Arguments` field to the existing tool-call preview object.

## [0.91.1] - 2026-08-23

Persistent schema module: **0.63.0** (unchanged from 0.91.0).

### Fixed

- The Codex app-server schema projector now preserves bounded nullable scalar
  `type` arrays used by the crate-authored FixedBroker definitions. Codex
  0.148.0 accepts these schemas directly; previously the adapter rejected the
  discovery and execute definitions before starting a readiness turn.
- Codex app-server registrations can now admit an exact capability-delivery
  session binding after validating its model, reasoning effort, and embedded
  executable/sandbox registration identity. Retained thread creation, resume,
  failed-bind cleanup, and detached cleanup all recognize that complete
  binding instead of rejecting it as though it were a raw registration
  fingerprint.

### Security

- Type-array projection is limited to unique combinations of `string`,
  `integer`, `number`, `boolean`, and `null`, requires `null` plus at least one
  non-null scalar, validates compatible enums and constraints, and still
  rejects object, array, unbounded, malformed, or unknown union shapes.
- Capability-session admission accepts the validated binding object, never an
  arbitrary fingerprint. The admitted fingerprint remains bound to the exact
  delivery mode, capability-index set, static bootstrap tools, provider
  projection, model, reasoning effort, and immutable Codex registration.

There is no schema, data, protected-payload, GraphQL SDL, backup or restore
migration in this release.

## [0.91.0] - 2026-08-22

Persistent schema module: **0.63.0** (unchanged from 0.90.1).

### Changed

- Aligned the public `agql-auth` type universe to 0.18.0 at merged revision
  `527d15d28e3c295a6f6b5e6d74559a7aecdc1322`. Consumers using re-exported
  principal types must resolve the same full revision.
- The additive typed authorization-role metadata is available through the
  shared principal type. AI authorization, principal rehydration, providers,
  persistence, GraphQL SDL, backup, and restore behavior are unchanged.

## [0.90.1] - 2026-08-22

Persistent schema module: **0.63.0** (unchanged from 0.90.0).

### Changed

- Aligned the public `agql-auth` type universe to 0.17.1 at merged revision
  `b792241b7d9bb46bad81dde4534ae5b39857f614`. Consumers using the AI prelude's
  re-exported principal types must resolve the same full revision.
- The upstream patch makes default session-context serialization compact. AI
  authorization, principal rehydration, providers, persistence, GraphQL SDL,
  backup, restore, and schema-module behavior are unchanged.

## [0.90.0] - 2026-08-22

Persistent schema module: **0.63.0** (unchanged from 0.89.0).

### Changed

- Aligned the public `agql-auth` type universe to 0.17.0 at merged revision
  `82650a447f3b6875160254fa1293b3a0e305c224`. Consumers using the AI prelude's
  re-exported principal types must resolve the same full revision.
- AI authorization, principal rehydration, providers, persistence, GraphQL SDL,
  backup, and restore behavior are unchanged.

## [0.89.0] - 2026-08-22

Persistent schema module: **0.63.0** (unchanged from 0.88.0).

### Changed

- Aligned the public `agql-auth` type universe to 0.16.0 at merged revision
  `3bc38cd94794f1e868a9cc3a5551047b95a32105`. This matters to consumers because
  the AI prelude publicly re-exports `CurrentPrincipalResolver`,
  `PrincipalReference`, and `ResolvedPrincipal`.
- Hosts that depend directly on `agql-auth` must use that same full revision.
  AI authorization, principal rehydration, provider, and persistence behavior
  are unchanged.

There is no schema, data, protected-payload, GraphQL SDL, backup or restore
migration in this release.

## [0.88.0] - 2026-08-22

Persistent schema module: **0.63.0** (unchanged from 0.87.0).

### Changed

- The closed Codex dynamic-tool launch profile omits only the process-level
  `--disable code_mode_host` argument, which Codex 0.148.0 was measured to
  require for direct `dynamicToolCall` delivery to GPT-5.6 Luna.

### Security

- Code Mode, Code Mode-only routing, shell, files, MCP, browser, hosted web
  search, and every other native surface remain disabled. The per-thread
  configuration still sets `features.code_mode_host=false`, and the protocol
  actor rejects command, file, MCP, collaboration, search, and image items at
  both lifecycle boundaries.

There is no schema, data, protected-payload, GraphQL SDL, backup or restore
migration in this release.

## [0.87.0] - 2026-08-22

Persistent schema module: **0.63.0** (unchanged from 0.86.0).

### Added

- `AiCodexAppServerTurnInput::retained_dynamic_tool_readiness_probe` lets a
  reviewed host issue one startup probe against the exact bootstrap-bound,
  complete retained dynamic-tool surface before advertising readiness.
- `AiCodexAppServerProtocolActor::dynamic_tool_readiness_response` can settle
  only the probe's exact expected tool call with the fixed content-free result
  `{"ready":true}`, allowing the host to finish and delete the test thread.

### Security

- The constructor only prepares validated input. It grants no provider,
  process, tool-execution, egress or application authority, requires a
  nonempty exact tool set and binds the retained bootstrap fingerprint. The
  actor cannot use the fixed readiness response for an ordinary or different
  tool call, and it cannot carry application content.

There is no schema, data, protected-payload, GraphQL SDL, backup or restore
migration in this release.

## [0.86.0] - 2026-08-22

Persistent schema module: **0.63.0** (unchanged from 0.85.0).

### Added

- `ProviderError::StatelessNativeItemRejected` is the adapter-to-executor
  terminal signal for a completed provider-native item that a stateless local
  deployment proves was contained outside the admitted host tool surface.
- `AiError::StatelessNativeItemRejected`, supplied by
  `graphql-orm-ai-tool-profiles` 0.9.0, carries the executor's stronger proof
  into the read-only and supervised coordinators.

### Changed

- A proven stateless native-item refusal now terminates `Failed` with outcome
  code `provider_native_item_rejected` and admits retry instead of becoming
  `RecoveryRequired/provider_turn_uncertain`.
- The provider-call executor drains and validates authoritative completion and
  usage before accepting this proof, settles actual tokens/cost, and commits
  the budget reservation even though no provider result is returned.

### Security

- The certain path is limited to `StatelessReplay` with no response cursor,
  answer, citation, application-tool event, hosted-tool event, or unknown
  provider event. An incomplete stream, retained turn, answer delta, or any
  unproven native effect remains ordinary provider uncertainty.

There is no schema, data, protected-payload, GraphQL SDL, backup or restore
migration in this release.

## [0.85.0] - 2026-08-21

Persistent schema module: **0.63.0** (unchanged from 0.84.0).

### Added

- The coordinator now dispatches the closed
  `graphql.capabilities.discover`, `graphql.capabilities.describe`, and
  `graphql.capabilities.execute` surfaces through
  `OrmAiApplicationToolCallService`, so fixed-broker and client-deferred
  delivery use the same durable started/completed rows, protected output,
  egress evidence, checkpoints, cancellation and safe-failure envelopes as
  ordinary read tools.
- `AiCapabilityDeliveryTurn` owns the selected delivery mode, exact mutable
  client-deferred surface and bounded per-run broker state. Its current surface
  can be supplied to initial and continuation provider plans without a host
  recreating definitions.
- `AiReadOnlyAgentTurnPlanner::continuation_plan_with_capability_delivery`
  receives the surviving crate-owned delivery state after a broker result is
  committed. Existing planners retain a fail-closed default bridge.
- `AiCapabilityIndexSet` and `AiCurrentCapabilityIndexSet` make one broker
  span independently owned federated targets without a synthetic combined
  schema or a consumer-authored aggregate fingerprint.

### Changed

- Client-deferred discovery loads only the exact bounded generated-query
  candidates returned under fresh current authority, then installs only those
  definitions on the next continuation. An empty current-authority result
  clears earlier deferred definitions instead of retaining a stale provider
  surface. Fixed-broker execution accepts closed dot-path input construction,
  explicit selection paths, relationship arguments/cardinality and total
  result bounds; the canonical compact-plan compiler remains final authority.
- A loaded capability remains valid across monotonic lease renewals in the
  same session/run/attempt/provider binding. Cross-run, stale-generation,
  principal, provider-session, catalogue, schema, policy and capability
  substitution still fail closed.
- Cross-target capability IDs must be globally unique. Search binds the
  canonical aggregate set while load and execution bind and revalidate the
  selected capability's exact owning index.
- Fixed-broker describe returns an exact compact plan schema only when the
  complete planning contract fits the crate-owned describe bound (512 KiB by
  default); it reports an unavailable schema instead of truncating one.
- Broker result overflow is persisted as one deterministic safe failure on
  the already-started durable tool row rather than escaping into a duplicate
  execution attempt.

### Security

- Discovery and describe remain authority-neutral metadata operations.
  Execute rehydrates the current principal, reapplies current target/tool
  policy, authorizes the exact short-lived loaded binding, and invokes only a
  generated read through ordinary GraphQL resolver and disclosure checks.
  Static tools, mutations, subscriptions, arbitrary GraphQL, URLs, SQL and
  callbacks cannot enter the fixed broker.

There is no schema, data, protected-payload, GraphQL SDL, backup or restore
migration in this release.

## [0.84.0] - 2026-08-21

Persistent schema module: **0.63.0**.

### Added

- `aiBudgetScopeCapacity` reports, for one exact scope, each budget policy's
  current-period reserved and committed amounts beside its ceilings, counts of
  unresolved reservations, and a bounded oldest-first list of them with expiry,
  owning-run terminality, CAS version, and reclaimability. Reserved capacity
  counts against a ceiling exactly like committed usage, so a host can now
  alarm on stranded reservations instead of discovering them as a total refusal
  to serve. Authorized by the existing `ReadBudgetPolicies` action.
- `reclaimAiBudgetReservation` resolves one stranded budget reservation whose
  capacity could previously never leave the reserved column. It requires the
  new `AiConfigurationAction::ManageBudgetReclamation`, recent MFA, an exact
  CAS version, an expiry already past the deployment's `minimum_expired_age`,
  and an owning run in a durable terminal state holding no lease. It commits
  the reservation's own reserved amounts as authoritative usage and appends one
  usage fact and one redacted audit fact in the same transaction. It never
  releases capacity: an `uncertain` or `reserved` reservation carries no proof
  that the provider was not reached, so the only safe resolution is the
  conservative one, which can over-count and never under-counts.
- `AiBudgetReclamationLimits` and
  `OrmAiConfigurationService::with_budget_reservation_reclamation` are the
  deployment opt-in for the reclamation surface. Without them, capacity
  reporting still works and every reservation reports `reclaimable: false`.

### Changed

- **A proven pre-transport budget denial is no longer reported as provider
  uncertainty.** `AiError::PreTransportBudgetDenied` is produced only when the
  atomic reservation was refused before dispatch, or an already-created
  reservation was durably released before dispatch. Such a run now terminates
  `Failed` with outcome code `provider_budget_denied` instead of
  `RecoveryRequired` with `provider_turn_uncertain`, and
  `provider_budget_denied` joins the retryable failure allowlist so the
  terminal-event failure record reports `AiRunRetryAdmission::Allowed`. The
  supervised coordinator makes the same distinction. Generic
  `AiError::BudgetDenied`, including a limit reached inside a dynamic tool
  loop, remains uncertain and can never claim transport absence.
- A provider call whose post-reservation authorization binding fails now
  releases its reservation instead of leaving capacity held until the policy
  period rolled. Nothing had been dispatched, so the release is provable.

### Breaking

- `AiConfigurationAction` gained `ManageBudgetReclamation`. Exhaustive matches
  in host access policies must handle it; a host that does not recognize it
  must deny.
- `AiError` gained the proof-bearing `PreTransportBudgetDenied` variant through
  `graphql-orm-ai-tool-profiles` 0.7.0. It shares the existing public code with
  `BudgetDenied`, but exhaustive internal matches must preserve their distinct
  transport semantics.
- The persistent schema module advances to 0.63.0. It adds no entity, column,
  or constraint. It makes `scope_kind`, `scope_id`, `tenant_id`, and
  `expires_at` available to typed internal predicates and adds one composite
  scope/tenant/state/expiry index, so stranded-reservation reporting is a
  bounded indexed read.

## [0.83.0] - 2026-08-21

Persistent schema module: **0.62.0**.

### Added

- Codex app-server interrupts can now report a proven settled turn for the
  reviewed `codex-cli 0.148.0` / `gpt-5.4` deployment when the exact interrupt
  is acknowledged and no dynamic tool call remains unresolved. The guarantee
  is explicitly version-observed and must be reverified before a Codex upgrade.
- `AiProviderRunInterruptOutcome::RequestedSettled` and
  `AiRuntime::interrupt_all_provider_runs_with_settlement` carry the
  provider-side proof without changing the existing interruption-count API.
- `AiProviderSessionService::settle_interrupted_turn` and
  `require_cleanup_for_run` let a durable store either advance the transcript
  watermark across the retained unanswered user prompt or invalidate the
  binding under the exact run fence. Alternate stores deny both by default.

### Changed

- A cancelled retained Codex turn keeps its provider thread only after three
  independent proofs: exact provider acknowledgement, no unresolved dynamic
  call plus version-observed partial-output discard, and a transactional ORM
  check that the run persisted no assistant message, tool call, or checkpoint.
  Every uncertain or refused case continues through the disclosed
  cleanup-required path.
- The persistent schema module advances semantically to 0.62.0 because an
  existing provider-session binding may now advance its watermark and
  transcript fingerprint after a settled interrupt. No table, column, index,
  row rewrite, or backfill is required.

## [0.82.0] - 2026-08-20

Persistent schema module: **0.61.0**.

### Added

- `retryAiRun` and `acknowledgeAiRunFailure` dispose of a failed or
  recovery-required run. Retry authors a *new* run over the same durable user
  message under current policy and is idempotent under a client request id;
  acknowledge durably dismisses the failure. Neither mutates or deletes the
  source run, so its state, immutable attempt outcomes, and session and inbox
  events survive. At most one disposition wins per run.
- `run_failed` and `run_recovery_required` events carry a bounded failure
  record with a stable code, a retryable flag, and the admission reason.
  Retry admission is computed from committed rows only: `RecoveryRequired` is
  never retryable, an absent or unrecognized failure code is never retryable,
  and a run that already produced a durable assistant message is refused.
- `provider_session_reset` and `provider_session_rebound` events disclose that
  a retained provider thread stopped being usable, carrying only the
  server-owned reason class. Previously the durable transcript read as
  continuous while the model had silently lost all prior context.
- `AiSessionEventEnvelope.closed` carries a typed
  [`AiSessionStreamClose`] on the final envelope of any server-ended session
  stream, so a client can distinguish "stream over, resubscribe" from network
  silence.
- `AiRunInterruptSettlement` reports what an interrupt proved about the turn it
  stopped. It fails closed: only proven settlement retains a thread, and no
  adapter currently reports it.
- `OrmAiSessionService::session_stream_head` performs one bounded authorized
  head-sequence read, used as a durable fallback delivery path.

### Changed

- **Conversation bootstrap no longer fails while an assistant is streaming.**
  The snapshot retry predicate compared `row_version` and `stream_head`, which
  every coalesced live delta advances at roughly the coalescer rate, so the
  bounded snapshot returned `Conflict` for exactly the sessions a user is most
  likely to open. The predicate now covers only fields the bootstrap returns.
  The watermark is a resume floor: nothing at or below it is missing, run and
  tool-call rows may already reflect a later event, and the message window
  never leads it.
- Session-event subscriptions survive a brief authorization-service restart
  within a bounded, per-session jittered grace window instead of failing on the
  first `resolve` error. An authoritative denial, or any class this crate does
  not recognize, still denies immediately.
- Session-event subscriptions run a periodic bounded durable head check, so
  single-replica delivery no longer depends solely on the process-local wakeup
  channel and a missed hint is no longer unrecoverable.
- A message accepted while provider-session cleanup is pending now converges
  without an operator. Exhausting the bounded retry allowance closes the run as
  a clean visible failure instead of leaving it to expire into
  `RecoveryRequired`, which was misclassified because nothing had executed.
- `AiRunCompletion::outcome_code` is now readable.

### Breaking

- `AiAgentProviderTurnExecutor::interrupt_run` returns
  `AiRunInterruptSettlement` instead of `()`.
- `AiSessionEventEnvelope` gained a `closed` field. Construct it through
  `AiSessionEventEnvelope::delivered` or `AiSessionEventEnvelope::ended`.
- The persistent schema module advances to 0.61.0 for the new run-failure
  disposition entity.

## [0.81.0] - 2026-08-16

### Added

- Provider-neutral capability delivery selects `EagerExact`,
  `ClientDeferred`, `ProviderDeferred`, or `FixedBroker` from declared adapter
  support and exact count/byte bounds. Search/load bindings rehydrate the
  current principal, reapply host policy and fence session/run/attempt/lease,
  target/schema/catalogue/capability and provider-session fingerprints.
- Native OpenAI can opt exact reviewed models into deferred `tool_search`.
  Strict function schemas are projected reversibly from the unchanged
  canonical schema and arguments are normalized and validated against both
  contracts.
- Provider calls expose a typed local-preparation/dispatch lifecycle and a
  content-free final egress requirement sized after opaque continuation and
  provider projection. Definitely unstarted failures release reservations;
  possible transmission remains uncertain.
- `AiConversationBootstrap` and `aiConversationBootstrap` provide one bounded
  owner-authorized newest-message window, durable watermark, active/recent run
  outcomes, tool calls, provider activity and reset-required state.

### Changed

- Ordinary, dynamic, stateless and retained read loops share the durable
  application-tool outcome and safe-failure classifier. Correctable read
  failures are protected, fenced and persisted once for continuation instead
  of unconditionally transitioning the run to recovery required.
- Generated provider definitions use compact v3 query plans. Public
  `ModelToolDefinition` literals add `defer_loading`; use `false` outside a
  coordinator-selected native deferred surface.
- Retained sessions exposing capabilities must construct
  `AiProviderSessionDescriptor::new_with_capability_binding`; its existing
  persisted registration fingerprint then invalidates every execution-relevant
  delivery change.

### Schema

- AI schema module remains `0.60.0`. No table, column, index, constraint,
  backfill, protected payload, token, prompt, result or authority migration is
  required.

### Security

- Discovery, loading, registration and provider-native search grant no
  execution authority. Current principal, host policy and ordinary resolver
  authorization are reapplied before execution; mutations/subscriptions remain
  separately classified and default closed.
- Model/browser outcomes contain only bounded safe codes and public state;
  resolver/provider bodies, prompts, results, credentials and authorization
  internals are excluded.

## [0.80.0] - 2026-08-15

### Added

- `ModelReasoningEffort` is a provider-neutral closed selection with distinct
  `Unspecified`, `None`, `Low`, `Medium`, `High`, `XHigh`, and `Max` values.
  `ModelRequest` and atomic budget requests carry the exact selection through
  initial turns, continuations, background calls, checkpoints, recovery, and
  audit-safe provider-result metadata.
- `ModelReasoningEffortProfile` and
  `ProviderCapabilities::reasoning_effort_profiles` declare exact reviewed
  model-specific supported sets and defaults. Native OpenAI maps admitted
  values to `reasoning.effort` and omits the wire field for `Unspecified`.
- Codex registrations accept one exact-model reasoning-effort profile and
  expose `provider_session_fingerprint(effort)`. The strict actor authors only
  typed `turn/start.params.effort`; generated Codex 0.147.0 schema and ignored
  live-harness gates cover that location.

### Changed

- Retained Codex effort is registration/session frozen because app-server
  defines the override for the current and subsequent turns. Registration
  identity advances to v4, and provider-session descriptors use the exact
  effort-bound fingerprint rather than the base registration identity.
- Custom budget services selecting an explicit effort use
  `new_reserved_with_reasoning_effort` and
  `authorize_provider_call_with_reasoning_effort`. The older constructors
  remain the `Unspecified` compatibility path.

### Security

- Unknown serialized effort values, missing profiles, unsupported model/effort
  pairs, budget swaps, continuation swaps, and retained-cursor effort swaps
  fail before provider execution. Effort changes grant no tool, egress,
  filesystem, shell, browser, MCP, approval, mutation, remote-control, or
  reasoning-disclosure capability. Visible reasoning summaries remain a
  separate request and capability.
- Legacy Codex v3 registration fingerprints are cleanup-only: the deletion
  service can drain the old thread, but provider execution and resume never
  admit it.

### Schema

- AI schema module `0.60.0` adds the non-null
  `AiBudgetReservationRecord.reasoning_effort` column with an
  `unspecified` default for pre-existing reservations.

## [0.79.0] - 2026-08-14

### Added

- Dynamic-tool execution can return a content-free
  `AiApplicationToolFailureEnvelope` (`invalid_arguments`,
  `authorization_denied`, `temporarily_unavailable`, `tool_unavailable`)
  when the failure is known safe. The provider turn can complete instead of
  becoming `RecoveryRequired`.
- A retained provider session that is still cleaning up defers the later run
  with `AiError::ProviderSessionDeferred` and
  `AiReadOnlyAgentRunOutcome::Deferred` instead of terminally failing the
  application session.

### Security

- Cancellation, fence loss, persistence uncertainty, and consequential
  mutation ambiguity still become `RecoveryRequired`. Failure envelopes never
  include arguments, results, policy, or resolver text.

## [0.78.5] - 2026-08-14

### Fixed

- A retained Codex first turn whose `ModelRequest::instructions` are exactly
  the frozen registration bootstrap is now accepted as the empty request-local
  set. On 0.78.4 that exact copy was rejected before
  `AiCodexAppServerRunProcess::start_bound_dynamic_turn`, so a mixed
  static/generated NewlyBoundEmpty turn never left `begin_bound_turn`.
  Request-local replacements remain rejected, and the bootstrap fingerprint is
  unchanged.
- Newly bound empty-thread activation now reports a content-free
  `AiCodexBoundTurnRejection` phase instead of a generic rejection. Coordinator
  hosts can also distinguish the closed phase through
  `AiProviderFailureDiagnosticSink::record_newly_bound_turn_rejection` without
  exposing cursors, prompts, tools, or provider payloads.

### Security

- `begin_bound_turn` still requires NewlyBoundEmpty activation, exact run
  binding, registration identity, cursor fingerprint, bootstrap fingerprint,
  and frozen dynamic-tool definitions. The first turn still starts on the
  creating process and does not fall back to a fresh thread.

### Schema

- AI schema module remains `0.59.0`. This release changes no persistence
  entity, stored semantic meaning, table, column, index or constraint.

## [0.78.4] - 2026-08-14

### Fixed

- Codex app-server projection now admits an omitted object `required` keyword
  as the JSON Schema empty set and emits `"required": []` for otherwise closed
  objects. Canonical generated query relationship-selection and empty scalar
  field/relationship objects therefore survive `start_persistent_empty_thread`
  without changing the registered argument schema or its validation.

### Security

- Projection still rejects non-array, duplicate, or unknown `required` names,
  unknown keywords, unbounded `additionalProperties`, recursive/generic schema
  passthrough, mutations, and subscriptions. The projected representation is
  bound into the existing Codex schema-projection fingerprint. Previously
  admitted static definitions keep the same projected wire shape.

### Schema

- AI schema module remains `0.59.0`. This release changes no persistence
  entity, stored semantic meaning, table, column, index or constraint.

## [0.78.3] - 2026-08-14

### Added

- Remote GraphQL authority issuance now receives a crate-authored
  `AiRemoteGraphqlCapabilityBinding`. Static reads carry their exact registered
  descriptor identity; generated queries additionally carry the active target,
  finished-schema, semantic-catalogue/root and offered capability identities.
  The binding is read-only to hosts and participates in delegation request
  serialization, equality, stable hashing and transport matching.

### Security

- Dynamic `AiQuery_*` operation names grant nothing. Generated-query bindings
  arise only after exact capability compilation and generated-target policy,
  while static reads retain ordinary static policy. Kind substitution, stale
  capability data, changed request bindings, mutations and subscriptions fail
  before private authority issuance. Fresh principal, current host policy,
  ordinary resolver authorization and short-lived exact authority remain
  mandatory.

### Schema

- AI schema module remains `0.59.0`. This release changes no persistence
  entity, stored semantic meaning, table, column, index or constraint.

## [0.78.2] - 2026-08-13

### Added

- `AiProviderCallPlan::new_with_read_capabilities` and
  `new_continuation_with_read_capabilities` admit one provider-visible set of
  exact static read descriptors and automatic generated query capabilities.
  The registered `AiToolCatalog` alone classifies each stable ID; static and
  generated entries retain their independent exact policy validation.

### Security

- Mixed admission rejects unknown or colliding IDs, mutations,
  subscriptions, stale definitions and stale target/schema/semantic-catalogue
  bindings. A denial in one catalogue kind cannot fall through to the other.
  Execution still uses fresh principal, host policy, resolver authorization,
  disclosure, egress, budget and durable coordinator fences.

### Schema

- AI schema module remains `0.59.0`. This release changes no persistence
  entity, table, column, index, constraint or stored semantic meaning.

## [0.78.1] - 2026-08-13

### Fixed

- Retained approval waits now atomically persist the exact protected
  `approval_wait_parked` checkpoint, close the source attempt as nonterminal,
  and release its ordinary run lease in the same transaction as the one-shot
  approval. Confirmation can be repaired only from that exact graph; an
  approved wait receives a fresh fenced attempt only after confirmation.

### Schema

- AI schema module `0.59.0` records the new retained-approval checkpoint and
  nonterminal attempt semantics. It changes no table, column, index, or
  constraint and requires no row rewrite or backfill.

## [0.78.0] - 2026-08-13

### Added

- Durable bounded subscription waits now bind canonical `ReplayThenLive`
  capabilities to authenticated source registrations, protected replay
  cursors, exact current-principal/rule/target checks, separately authorized
  provider egress, and the existing coordinator queue. One source item is
  examined per short-lived fenced claim; event, timeout and event-limit
  adoption commits cursor progress and the queued continuation atomically.
- `AiSubscriptionCheckpointAdopter` composes wait adoption with the existing
  checkpoint adopter so resumption rechecks the source event and disclosure
  before consuming the one-shot continuation.
- `AiProviderSessionState::ParkedWait` and the default-deny
  `AiProviderSessionService::{park_for_wait,confirm_parked_wait,reclaim_after_wait}`
  contract let approval and bounded subscription coordinators suspend an
  exact completed provider-retained continuation without holding a provider
  process or ordinary run lease. The park request is crate-issued from the
  exact provider claim, durable provider-turn checkpoint and complete
  continuation fingerprint; the later reclaim authority is derived only from
  the matching one-shot durable adoption graph.
- `AiToolCatalog::register_query_capability_catalog`, provider-definition
  projection and `AiRuntime::execute_query_capability` connect the canonical
  finished-schema semantic graph to closed automatic GraphQL read plans.
  Nested relationships and opt-in aggregate roots compile into exact
  server-authored documents, variables, disclosure contracts and drift
  fingerprints without model-authored GraphQL or static per-query profiles.
- `AiGeneratedGraphqlTargetPolicySet` and
  `AiGeneratedGraphqlAuthorizationPolicy` admit generated queries by one exact
  logical target plus active finished-SDL/semantic-catalogue binding. Ordinary
  generated reads no longer require a per-capability `AiToolPolicySet` entry.
- Classified generated mutations now compile as `Automatic`,
  `ApprovalRequired`, or `Prohibited`. Prohibited mutations are not offered;
  approval-required mutations reuse the existing exact one-shot approval
  lifecycle; automatic mutations use a distinct protected post-effect
  checkpoint and one-shot continuation proof.

### Security

- Parking rejects stateless replay, unfinished streams and provider-native
  dynamic-tool turns with synchronous responders. Confirmation requires a
  cleared run lease, the exact `WaitingApproval`/`WaitingSubscription` state,
  matching wait row and parked checkpoint. A stale, expired, restored,
  cancelled, terminal, swapped or already-reclaimed binding cannot resume;
  unconfirmed crash gaps and abandoned waits converge through the existing
  exact provider-deletion lifecycle.
- Automatic capability registration is discovery only. Execution still
  requires readiness, a freshly rehydrated principal, current host target/tool
  policy, ordinary resolver authorization, exact offered capability and plan
  fingerprints, bounded output and selected-field disclosure validation.
  Secret and `NeverExport` fields are absent from provider schemas.
- Static and automatic GraphQL disclosure contracts prove their checked
  worst-case total record count against the descriptor ceiling. Runtime
  evaluation independently counts the actual composite result, including
  sibling and nested list expansions, and fails closed above that total.
- Automatic writes require independent target policy, hierarchical
  `AutonomousWrite` policy, fresh principal/tool policy and ordinary resolver
  authorization. Once their pre-effect fence is durable, ambiguity converges
  to `RecoveryRequired`; a result checkpoint can continue but can never replay
  the non-idempotent resolver or be adopted as a read-only/approved result.

### Fixed

- Session-retention completeness proofs now traverse generated ORM pages up
  to the configured retention bound even when the database pagination maximum
  is smaller than that bound. Protected content and session shells are never
  deleted from a clamped partial proof set, while terminal subscription
  waiter/adoption tombstones drain in bounded mutation-safe batches.

### Schema

- AI schema module `0.58.0` adds private subscription waiter and one-shot
  adoption tables. Protected plans, cursors and outcomes are backup-redacted;
  portable restore therefore treats live waits as recovery-required, while an
  unchanged database may reclaim an exact cursor after restart.
- The provider-session binding gains private nullable parked-wait linkage,
  checkpoint/fingerprint, confirmation/expiry/reclaim columns plus one cleanup
  scan index in the same AI schema module `0.58.0`. Existing bindings require
  no data backfill and cannot be interpreted as parked.

## [0.77.1] - 2026-08-13

### Fixed

- Restored independent `provider-xai`, `provider-ollama`, and
  `provider-openai-compatible` builds by gating the OpenAI-only background
  overrides and helpers. Other adapters retain the provider-neutral
  fail-closed default, and runtime background capability remains unavailable
  unless the exact provider profile advertises it.

### Verification

- Added a local provider runner that builds and tests every provider feature
  separately with one explicit persistence backend, including the Codex app
  server and local harness lanes.

## [0.77.0] - 2026-08-13

### Added

- `AiProviderSessionRunDisposition` gives hosts and the provider executor one
  authoritative distinction between a new session, an exact resumable
  binding, an unavailable lifecycle state, and a deleted generation that may
  be rebound after exact provider-absence proof.
- `AiProviderSessionRebindAuthorization` and
  `AiProviderSessionService::rebind_for_run` provide a crate-issued,
  short-lived, run-fenced replacement contract. Consumers cannot construct or
  alter the authorization.
- `AiProviderFailureCategory` and the optional
  `AiProviderFailureDiagnosticSink` expose bounded content-free operational
  diagnosis without changing conservative run outcomes. Bounded Codex
  app-server startup, turn, delete, interrupt, and shutdown timeouts now report
  the closed timeout category instead of looking like owner cancellation.

### Changed

- Successful provider-session cleanup now retains a private `Deleted`
  tombstone containing the exact cleared generation and absence observation.
  A later current-authority run may atomically replace that same row with a
  freshly protected cursor and host-supplied canonical transcript fingerprint.
- `AiProviderCallExecutor` owns fresh-session versus resume versus rebind
  selection. If empty-thread creation succeeds but binding or rebinding loses
  its fence, it invokes the existing exact provider discard boundary.
- Final deleting-session retention removes an absence-proven tombstone only as
  part of the existing session-deletion dependency order.

### Security

- Rebind eligibility is denied for active, claimed, cleanup-required,
  cleanup-in-progress, cleanup-backoff, and restore-quarantined rows. Expiry,
  process loss, transport ambiguity, or cursor redaction is never provider
  absence proof.
- Rebind rehydrates current principal/session authority and atomically binds
  the exact owner, scope, run, attempt, lease generation, deleted row version,
  cleanup generation, provider descriptor, and canonical transcript prefix.
  Old cursor material is cleared and cannot be reopened.
- Failure diagnostics contain only a closed machine category. They cannot
  carry prompts, output, tool data, provider bodies, credentials, cursors, or
  authorization details and cannot authorize retry.

### Schema

- AI schema module `0.57.0` records the durable provider-session tombstone and
  rebind semantics. No entity, table, column, index, constraint, or stored-row
  representation changes; existing rows require no rewrite or backfill.

## [0.76.1] - 2026-08-13

### Changed

- Aligned the complete workspace auth type universe to `agql-auth` 0.15.0 at
  exact revision `e841ffd382082ad7419be259fe957f949b956ff7`.
- Added consumer-level compatibility coverage for
  `VerifiedActiveUserSessionResolver`, `VerifiedActiveUserSession`,
  `SessionBoundDelegationBinding`, and the prepare/issue session-bound
  access-token-only methods. The issued credential retains its exact active
  user session and creates no refresh-store mutation.

### Security

- Existing principal rehydration, scope matching, actor/resource/correlation
  bindings, and resolver authorization remain unchanged. Session-bound
  delegation authority is owned by agql-auth and does not give the AI runtime
  a synthetic session, refresh credential, or generic token-issuance path.

### Schema

- AI schema module remains `0.56.0`. No entity, table, column, index,
  constraint, backup, restore, or stored-row semantics change.

## [0.76.0] - 2026-08-12

### Added

- `AiRunTerminalEvent` provides the closed mapping from authoritative durable
  run states to `run_completed`, `run_failed`, `run_cancelled`, and
  `run_recovery_required` event names.

### Changed

- Every successful fenced terminal/recovery run transition now atomically
  advances the session and owner-inbox watermarks and appends one canonical
  metadata-only terminal event beside the immutable attempt outcome. This
  includes ordinary and supervised coordinators, expired-lease recovery,
  approval-wait reconciliation, and background-provider reconciliation.
- The existing owner-cancellation transaction remains authoritative for
  `run_cancelled`; generalized completion loses its fence after cancellation
  and cannot append a duplicate event.

### Security

- Terminal payloads use an exact server-authored, content-free metadata
  envelope containing only its format and closed run state. Prompts, output,
  tool data, provider references, authorization detail, and error text never
  enter these events. Session and inbox reads retain current owner, scope,
  content-policy, retention, and replay authorization.
- Run transition, attempt outcome, session event, session watermark, inbox
  event, inbox watermark, and commit-only wakeups now succeed or roll back as
  one ORM state-machine transaction. A stale fence, duplicate finish, or event
  persistence failure cannot publish a partial terminal projection.

### Schema

- AI schema module `0.56.0` records the new authoritative durable terminal
  event semantics. No entity, table, column, index, constraint, or stored-row
  representation changes.

## [0.75.1] - 2026-08-12

### Fixed

- Durable session and owner-inbox event pages now derive `HasMore` from the
  last contiguous sequence and the page's captured watermark. Requests at the
  configured ORM maximum therefore drain every replay page instead of losing
  the look-ahead row to database pagination clamping.

### Security

- Session and inbox replay continue to fail closed on missing, noncontiguous,
  wrong-owner, wrong-session, purged, or out-of-watermark rows. The correction
  changes no principal, scope, content-protection, disclosure, or retention
  authorization boundary.

## [0.75.0] - 2026-08-12

### Added

- `AiToolCatalog::read_only_model_definition` constructs the provider-facing
  definition directly from one registered read-only descriptor. Hosts choose
  only a provider-safe alias; stable ID, description, canonical argument
  schema, strictness, and fingerprint cannot drift into a second declaration.
- `AiCodexAppServerBootstrapInstructions` carries bounded compile-time static
  deployment instructions for retained threads. Its protected content
  fingerprint participates in registration identity and is rechecked through
  creation, first activation, and resume.

### Changed

- `AiCodexAppServerRunProcess::create_empty_thread` now receives the typed
  static bootstrap beside the model and exact dynamic definitions. Retained
  `ModelRequest::instructions` must be empty; request-local text cannot enter
  the developer-instruction channel.
- Registration identity version 3 binds the bootstrap fingerprint. Existing
  retained cursors from older registration identities become cleanup-only.
- Provider-neutral session cursor, descriptor, activation, and deletion
  contracts now remain available in the MSSQL compile/schema profile. The ORM
  provider-session runtime remains intentionally limited to SQLite and
  PostgreSQL.

### Fixed

- Canonical GraphQL tool-profile argument schemas are projected through a
  closed Codex-specific JSON Schema subset. Unsupported scalar bound keywords
  are represented in provider-visible property descriptions, while the exact
  canonical schema remains authoritative for every returned dynamic call.
- The retained first turn now receives the same immutable trusted instructions
  that created its empty thread. Tool behavior no longer depends on a
  request-local instruction that cannot be transmitted after durable binding.

### Security

- Generated-profile, tool-bound plan, coordinator, newly-bound, retained
  resume, exact responder, cancellation, process-fence, schema substitution,
  descriptor substitution, instruction substitution, and cursor substitution
  tests share one canonical generated read-only profile with a bounded integer
  input and explicit result projection. The ignored Codex 0.147.0 acceptance
  uses that same profile rather than a hand-authored model definition.

## [0.74.0] - 2026-08-12

### Added

- `AiCodexAppServerLaunchProfile` now supplies a closed, fingerprinted
  experimental dynamic-tools-only process and thread profile. It exposes the
  exact reviewed Codex CLI arguments, requires an isolated configuration home,
  disables native execution, browser, hosted-search, connector, image,
  collaboration, plugin, and interactive surfaces, and makes every dynamic
  thread and turn environment-free.
- `AiCodexAppServerModelToolMode` records the reviewed executable/model
  catalogue mode. The dynamic-tools-only profile accepts only `Direct` models;
  Code Mode and Code Mode-only models fail configuration rather than silently
  advertising unusable custom tools.
- `AiCodexAppServerRunProcessFactory::supports_launch_profile` makes runtime
  readiness explicit. Existing factories default to text-only support, and
  `ProviderCapabilities::custom_tools` remains false until the factory attests
  the exact dynamic-only profile.

### Changed

- Dynamic Codex registrations now use `with_launch_profile` instead of the
  former boolean `with_experimental_dynamic_tools` switch. Registration
  identity version 2 includes the closed launch profile, so stale retained
  cursors are cleanup-only after adoption.

### Fixed

- The strict protocol actor now accepts JSON-RPC server-request identifier
  zero for an otherwise exact, lifecycle-correlated `item/tool/call`. Codex
  0.147.0 uses this valid identifier for its first dynamic request; duplicate,
  malformed, uncorrelated, unknown, or schema-invalid requests still fail
  closed.

### Security

- The live Codex 0.147.0 acceptance now proves one exact dynamic tool call on
  both a newly bound thread and a later retained resume while native shell,
  unified execution, Code Mode, filesystem environments, MCP, browser,
  hosted web, images, plugins, collaboration, and generic JSON-RPC remain
  unavailable. It also proves provider-owned interruption and terminal close
  for an active dynamic turn.

## [0.73.4] - 2026-08-12

### Fixed

- Both strict Codex app-server initialization paths now send one
  library-owned `optOutNotificationMethods` profile for unused thread status,
  thread settings, cleared goals, MCP startup status, and account rate-limit
  notifications. Authoritative thread starts, turns, item lifecycles,
  assistant deltas, dynamic-tool requests, in-turn usage, and completion are
  never suppressed. A server that emits any opted-out method still fails
  closed at the actor.
- Retained-thread deletion now uses only the exact empty successful
  `thread/delete` response as provider-absence evidence. The actor no longer
  admits a deletion-bound `thread/status/changed` exception.
- Codex 0.147.0 empty reasoning item pairs are admitted only through the new
  content-free `AiCodexAppServerInbound::ReasoningLifecycle` value while every
  `turn/start` explicitly sets `summary: "none"`. Non-empty content or summary,
  malformed pairs, and raw reasoning deltas remain rejected and never cross
  the provider boundary.
- A cumulative `thread/tokenUsage/updated` value replayed while loading a
  retained thread is validated against the complete nonnegative generated
  shape and exposed only as content-free
  `AiCodexAppServerInbound::RetainedResumeUsageSnapshot`. It is never charged
  to the next run. On Codex 0.147.0, the exact snapshot can complete only a
  typed resume after its correlated response is observed when that version
  omits `thread/started`; it cannot complete new thread creation.

### Security

- The live Codex 0.147.0 gate now covers a persistent empty thread, an initial
  direct dynamic-tool turn, process restart, retained resume, a second
  dynamic-tool turn, and response-authoritative deletion while shell, files,
  MCP, browser, hosted web, remote control, and generic JSON-RPC stay closed.

## [0.73.3] - 2026-08-12

### Fixed

- The strict Codex app-server actor now admits the documented generic
  `warning` notification only during an exact correlated turn. Its positive
  timestamp, closed parameter shape, optional thread binding, bounded
  control-free message, per-turn count, and cumulative bytes are validated;
  the message, timestamp, and thread reference are then discarded behind the
  content-free `AiCodexAppServerInbound::RuntimeWarning` variant.
- Warnings before `turn/start`, after terminal completion, for another thread,
  or with malformed, extra, oversized, control-bearing, or flooding payloads
  remain rejected. No generic notification, remote-control, shell, file, MCP,
  browser, hosted-web, or JSON-RPC capability is added.

## [0.73.2] - 2026-08-12

### Fixed

- Durable provider-session activation now distinguishes a newly created empty
  thread from a previously committed retained thread. The first turn consumes
  a crate-owned, run-fenced activation and starts directly on the exact
  process and cursor that created the empty thread; later runs continue to use
  the strict `thread/resume` lifecycle.
- The Codex app-server run pool freezes the empty thread's cursor and reviewed
  dynamic-tool definitions, rejects process, run, cursor, registration,
  model, or tool swaps, and consumes initial activation once. Bind/open
  failure, cancellation, lease loss, and abandoned streams retain exact
  deletion and process-tree cleanup behavior.

### Added

- `AiCodexAppServerRunProcess` has typed `start_bound_turn` and
  `start_bound_dynamic_turn` operations for the post-bind first turn. They do
  not expose activation state or a reset flag and must not issue
  `thread/resume`.

## [0.73.1] - 2026-08-12

### Fixed

- The strict Codex app-server actor now begins a new internal lifecycle
  observation phase for each typed `thread/start` or `thread/resume` request.
  One actor can create an empty retained thread, accept its response and
  `thread/started` notification, resume the same protected cursor, accept the
  new pair in either order, and start a turn. Incomplete, duplicate,
  mismatched, late, or concurrently active lifecycle cycles remain rejected.
- Retained model and experimental dynamic-tool definitions remain frozen
  across terminal turns and repeated resume cycles. A later resume or
  `turn/start` cannot replace the tool set, while ephemeral thread definitions
  are still cleared after their terminal turn.

## [0.73.0] - 2026-08-11

This development line advances the pre-1.0 crate version to `0.73.0` and AI
schema module `0.55.0`. It begins the applied-restore implementation with
bounded database-derived facts, aligns the reviewed dependency universe,
integrates generated resolver-operation metadata, completes the durable OpenAI
background terminal-reconciliation runtime, and closes raw provider
file-search IDs behind the reviewed persistent-file design.

### Fixed

- Codex app-server lifecycle notifications now use one strict generated-wire
  envelope requiring a positive signed `emittedAtMs`. The actor validates and
  discards that timestamp, rejects duplicate, missing, malformed, overflowing,
  extra-field, mismatched, duplicate-lifecycle, and late frames, and preserves
  response/notification ordering for thread and turn starts.
- The exact `thread/status/changed` transition to `notLoaded` is admitted only
  for the same thread already under a correlated delete request. This permits
  a complete Codex CLI 0.147.0 persistent create/delete handshake without
  admitting general status traffic or any new provider capability.
- The strict Codex app-server actor now admits only the complete bounded
  `remoteControl/status/changed` notification whose status is exactly
  `disabled`, without exposing any remote-control method or identity. Codex
  CLI 0.147.0 readiness no longer fails on that content-free initialization
  signal; connecting, connected, errored, malformed, repeated, late, and
  unknown remote-control traffic remains rejected.
- Codex app-server capabilities now truthfully advertise implemented protected
  provider-session continuation. Every new and resumed thread explicitly fixes
  approval policy to `never` and sandbox mode to `read-only` rather than
  inheriting operator configuration.
- Re-exported GraphQL tool manifest version 2 recursively canonicalizes JSON
  object keys for manifest and nested descriptor fingerprints. Router
  `DescriptorExtension` normalization now round-trips unchanged complex
  projections, disclosure maps, and JSON Schemas without weakening any stale,
  schema, descriptor, or fingerprint validation.
- Provider-session cleanup canonicalizes trusted absence-observation times to
  the durable second-resolution clock before freshness comparison, so a valid
  same-instant proof with subsecond precision is not rejected as future-dated.
- Streaming and background OpenAI citation normalization now share one strict
  HTTPS, bounded-title, exact output-item/content-index/span contract. Unsafe,
  wildcard, user-info-bearing, control-bearing, malformed, oversized, or
  provenance-free citation metadata fails closed; assistant Markdown links
  never become authoritative source records.
- Synchronous and background provider-output persistence now protect assistant
  message previews using the same bounded top-level JSON string already used
  by user messages and required by `AiMessages`. The reader remains compatible
  with the exact `{"text":"..."}` form written by 0.62.0, while rejecting
  malformed, ambiguous, or oversized legacy values. Existing protection
  context, ownership, scope, retention, and content bounds remain enforced.

### Changed

- Durable provider-session watermarks now become reusable only after protected
  assistant output, its `assistant_output_persisted` checkpoint, and canonical
  terminal run completion are durable. If the retention-only commit then
  fails, the already-completed answer remains successful and the opaque cursor
  is quarantined for exact deletion.
- The provider empty-session hook now receives the exact validated
  `ModelRequest` as a read-only binding input. Adapters may use only immutable
  model and reviewed tool definitions required by their thread protocol and
  must not transmit request instructions or user input before the cursor is
  durably protected.

- `ModelRequest` now carries an explicit host-selected visible-reasoning
  summary request, and web search uses an explicit `PublicWeb`, allowed-domain,
  or blocked-domain policy instead of an ambiguous empty filter. Provider
  capabilities and hierarchical rules independently advertise/permit visible
  summaries. These public request, capability, event, and rule-enum changes are
  intentional pre-1.0 source breaks; missing serialized summary fields remain
  backward compatible through a disabled default.
- Final protected provider blocks preserve normalized provider order rather
  than grouping all text, summaries, and structured metadata by kind. The
  optional `AiProviderActivitySink` supersedes the text-only live sink when
  enabled and persists one protected, cursor-addressable order for visible
  text, visible reasoning summaries, hosted-tool lifecycle, and citations.
- Hierarchical rule budgets now include a separately cumulative
  `maximum_web_search_calls` ceiling. Requested maxima are checked before each
  turn and exact normalized completed searches are carried through provider
  results and coordinator checkpoints so a continuation cannot reset the
  per-run limit.
- The canonical GraphQL tool-profile/compiler/manifest surface now lives in
  the database-neutral `graphql-orm-ai-tool-profiles` package and is re-exported
  unchanged by `graphql-orm-ai`. Owning subgraphs can compile reviewed
  generated and custom profiles without selecting or compiling an AI
  persistence backend. Generated resolver metadata similarly lives in the
  backend-neutral `graphql-orm-operation-catalog` package and remains
  re-exported by `graphql-orm`.
- AI persistence no longer acquires `graphql-orm-backup` transitively. Hosts
  that use the independent backup companion declare it directly at the same
  reviewed monorepo revision. This removes an unused backend-unification edge;
  AI schema metadata and restore contracts are unchanged.
- Companion crates with a mutually exclusive host backend can use
  `#[backend_selected_graphql_entity(...)]` so their entity derives bind their
  own `sqlite`, `postgres`, or `mssql` feature even when another workspace root
  unifies additional `graphql-orm` backend features.

- Removed `AiRestorePlan::readiness_report_after_apply`. A pure dry-run plan
  cannot truthfully manufacture evidence that database repairs were applied
  and post-apply validation succeeded. The existing
  `AiRuntimeStartGate::open` report remains a host-attested compatibility seam,
  not applied-restore authority; restored deployments must keep it closed.

### Added

- The strict Codex app-server adapter now supports exact protected persistent
  thread create/resume/interrupt/delete. `AiProviderSessionTurnPlan` couples a
  provider call to the existing owner/scope/profile/model/executable/protocol/
  policy/transcript/run-fenced binding while warm processes remain a separate
  bounded in-memory concern.
- Codex native dynamic tools are available as an explicit experimental,
  default-off registration capability. The protocol actor admits only exact
  reviewed `item/tool/call` requests and returns them through a typed responder
  to the ordinary read-only coordinator. Current cancellation, rules, tool
  registration, GraphQL resolver authorization, disclosure, egress, durable
  tool lifecycle, and budgets remain authoritative; the adapter receives no
  application credential or generic callback.
- AI schema module 0.55.0 records the stricter terminal-before-provider-
  watermark semantic. It adds no table, column, index, or row rewrite; existing
  0.54.0 provider-session rows remain valid and the next migration plan records
  only the new module version.

- The `provider-codex-app-server` feature adds a strict project-neutral Codex
  app-server foundation, initially for fresh text-only turns. It keeps at most one process per
  exact run/attempt/lease generation, freezes executable/profile/model/sandbox/
  protocol identity, applies global and per-owner admission, reuses the process
  across bounded turns, and exposes exact interrupt/close lifecycle hooks.
  The protocol actor has no generic send method and rejects unenabled dynamic tools,
  shell/command/file/MCP/web/image/collaboration traffic, unknown server
  requests, and raw reasoning. A crate-owned launched-process wrapper always
  invokes the deployment's synchronous process-tree kill callback on final
  drop. The 0.70.0 additions above layer exact protected thread retention and
  default-off coordinator-owned experimental dynamic tools onto this closed
  foundation.
- `AiProviderSessionService` and `OrmAiProviderSessionService` add a protected,
  provider-neutral durable opaque-cursor lifecycle. Bind, claim, open,
  heartbeat, commit, invalidate, cleanup, retry, and exact absence proof are
  fenced to session owner/scope, principal reference, run attempt/generation,
  provider profile/model/protocol/registration/policy identity, and canonical
  transcript watermark. Cursor material is private, content-protected,
  backup-redacted, never exposed through GraphQL, and distinct from any
  in-memory warm process. Session deletion waits for authoritative provider
  absence; portable restore remains readiness-blocked while any binding exists.
- `ModelReasoningSummaryRequest`, `ProviderCitation`, explicit web-search
  domain policies, per-kind `AiProviderBuiltinUsage`, and the typed
  `AiProviderActivity` stream provide reusable contracts for visible provider
  summaries, hosted search, source attribution, ordered replay, and exact
  accounting without exposing hidden chain-of-thought or raw hosted-tool
  result bodies. Native OpenAI Responses maps `reasoning.summary=auto`, mixes
  reviewed application tools with hosted search only in provider-retained
  mode, and keeps the existing stateless mixed-tool prohibition closed.
- AI schema module 0.54.0 adds only the private
  `graphql_orm_ai_provider_session_bindings` table and its bounded claim/
  cleanup indexes. Existing rows require no rewrite or backfill. The required
  restore-audit set now includes provider-session bindings and fails closed
  until retained provider state is drained and absence is proven.
- Application tool descriptors and generated/custom profiles can now opt into
  a separately bounded, fingerprinted `AiBrowserResultPreviewPolicy`. The new
  owner-authorized `AiToolCallResultPreview` query rehydrates current
  authority, proves the exact session/run/call and descriptor/disclosure
  bindings, reruns current tool policy, opens protected content only for the
  response, and requires a host `AiToolResultPreviewAuthorizer` to apply
  current row/field policy and return a least-disclosure projection. Missing
  policy, denial, purge, retention expiry, classification excess, malformed
  storage, or bound/schema failure discloses no result content.
- Fenced application-tool execution now appends protected
  `application_tool_started` and `application_tool_completed` events to both
  the session stream and owner inbox. Start is committed only after read-only
  preauthorization or approved consequential-call consumption, never while a
  call is merely proposed, staged, or denied. Lifecycle events contain only
  bounded identifiers and terminal state; arguments, results, errors,
  provider details, and authorization internals remain protected elsewhere.

- `CancelAiRun` and `AiRunCancellationService` add an owner-authorized,
  idempotent cancellation request for one exact session/run pair. The ORM
  service rehydrates current authority, atomically wins the durable run fence,
  closes active tool/approval/background state, records immutable request and
  attempt evidence, and appends protected request/final session and owner-inbox
  events. `AiRunCancellationHub` accelerates worker wakeups without replacing
  authoritative database polling. The read-only coordinator drops an active
  provider future and checks the durable cancellation fence before tools,
  checkpoints, output persistence, continuations, and terminal completion.
- AI schema module 0.53.0 adds nullable cancellation evidence to private run
  rows and the private idempotency record. No generated CRUD root is exposed.

- `RenameAiSession` and `AiSessionService::rename_session` now provide an
  owner-authorized, bounded, revision-fenced, idempotent session-title update.
  The ORM service atomically advances the session stream, appends one protected
  `session_title_changed` event, and appends the corresponding protected owner
  inbox event. `AiSessionView.title_revision` exposes the authoritative CAS
  revision; browser input cannot select the closed persisted actor source.
- `AiSessionTitleWorkService` and `OrmAiSessionTitleWorkService` add one
  provider-neutral durable title job for the first successfully persisted user
  message. Bounded claims, expiring leases, generation/row-version fences,
  current-principal rehydration, owner/scope reauthorization, protected
  first-message opening, retry/failure states, and an idempotent conditional
  completion let a host use a separately reviewed tool-free provider. A manual
  rename, custom or pre-upgrade title, or deletion state wins
  without being overwritten. The contract grants no provider, tool, URL,
  shell, file, screenshot, remote-control, or GraphQL authority.
- AI schema module 0.52.0 adds private title-mutation and title-work records,
  claim/session indexes, and session title revision/source columns. Existing
  rows receive the closed `user` source so migration cannot mistake an unknown
  pre-upgrade custom title for an untouched default title.

- `AiGraphqlToolManifestBuilder` now compiles reviewed generated-resolver and
  handwritten-root profiles against the owning subgraph's finished SDL. A
  profile supplies a closed typed argument adapter, fixed arguments, semantic
  aliases, explicit bounded projection, disclosure schema, and output limits;
  the library generates the GraphQL document, JSON Schema, public-coordinate
  tool identity, exact contracts, and a versioned fingerprinted manifest.
  Multiple least-disclosure profiles may bind one root. Relationships remain
  absent unless explicitly selected with bounded depth and list cardinality.
  Query profiles are read-only; mutations require the separate supervised
  constructor and one-shot approval semantics.
- `AiGraphqlToolManifestSet` rejects active-schema drift, unsupported manifest
  versions, duplicate tool IDs, and a root advertised by multiple subgraphs.
  The optional `graphql-orm-ai.tool-manifest` router-extension payload is
  project-neutral and remains discovery only. Owning subgraphs validate ORM
  generated-operation fingerprints and host classification during manifest
  compilation; schema-validated federated consumers can register the active
  set without importing service crates. Custom roots retain their
  authoritative resolver policies.
- Tool descriptor setters now safely refresh classification, idempotency, and
  complete descriptor fingerprints. Catalog registration rejects a stale
  descriptor fingerprint.

- `AiReadOnlyAgentTurnPlan::new_chat` now binds an initial provider call with
  no application or provider-built-in tools, tool-result input, continuation,
  or tool-result egress route to one exact current rule set. The read-only
  coordinator preserves its ordinary current-principal, rule, provider,
  classification, BYOK, egress, atomic-budget, output-protection, and terminal
  checks while completing this single tool-free turn without a tool checkpoint
  or continuation. Unoffered application-tool events remain rejected by the
  provider normalizer and fail closed before any tool service if a custom
  executor violates that boundary.

- `DeploymentAiCurrentRuleResolver` supplies library-owned, immutable,
  deployment-only rule evidence without artificial ORM policy rows. It
  rehydrates the exact lease principal twice through the same freshness,
  expiry, and reference boundary as `OrmAiCurrentRuleResolver`, binds the
  validated `AiRuleDeploymentLimits` ceiling to the exact requested scope,
  records an empty applied-layer lineage, and computes the canonical
  fingerprint internally. It remains narrowing evidence only and grants no
  provider, tool, resolver, egress, budget, approval, credential, or resource
  authority. The proof constructor remains crate-private.

- `AiRestoreAuditKind::Attachments` is replaced by the non-overlapping
  `AttachmentMetadataGraph` and `AttachmentObjectBytes` restore audits.
  `AiRestoreAttachmentMetadataAuditLimits` and
  `OrmAiRestoreFactCollector::with_attachment_metadata_audit` now perform one
  bounded generated-ORM audit of attachment/artifact lifecycle, ownership,
  session/message parents, provider-reference tuples, and unique local object
  ownership. Complete canonical row and expected-object digests bind that
  database proof to the collected facts. Missing parents, backup-redacted
  transient/provider references, malformed state, duplicate object ownership,
  or a reached row bound remain fatal. The database audit performs no blob I/O;
  `AttachmentObjectBytes` remains explicitly incomplete until a verified
  manifest and the restored target bytes are streamed and rehashed.
- `AiRestorePolicyAuditLimits` and
  `OrmAiRestoreFactCollector::with_policy_audits` now bind host-attested
  deployment ceilings and independent row bounds into database-derived restore
  facts.
  The collector can completely audit budget-policy identity, scope,
  principal, interval, and ceiling integrity plus immutable pricing identity,
  route cardinality, rates, creator linkage, and exact creation-audit facts.
  Omitted deployment ceilings, reached bounds, malformed rows, missing or
  duplicate creation audits, and orphan pricing audits all remain fatal. These
  dry-run inputs do not prove equivalence to live service configuration; the
  future applied validator must bind that exact configuration epoch.
- `OrmAiRestoreFactCollector` now reads runs, approvals, and egress consents
  through generated ORM queries in one bounded transaction. It conservatively
  classifies interrupted effects, validates core durable shapes, reports a
  reached bound as fatal incompleteness, and produces an opaque deterministic
  fact digest without provider, tool, application, or blob I/O.
- `AiRestoreAuditKind`, `AiRestoreAuditStatus`,
  `AiCollectedRestoreFacts`, and `AiCollectedRestorePlan` make audit coverage
  explicit. `AiRestoreReconciler::plan_collected` emits a fatal issue for
  every unimplemented, truncated, or invalid audit and binds the dry-run plan
  to exact fact and plan digests. These types do not prove repairs or open
  readiness; the applier, post-apply validator, recovery epoch, and opaque
  runtime-start proof remain closed.

- SQLite and PostgreSQL builds now resolve the exact reviewed
  `graphql-orm-backup` 0.7.0 package alongside `graphql-orm` 0.16.0 and
  `graphql-orm-storage` 0.6.0 in one workspace source/type universe. This is a
  dependency and backup-schema compatibility checkpoint; the AI-specific
  empty-target restore collector, repair applier, validation, recovery epoch,
  and readiness gate remain deliberately closed.
- Schema module 0.51.0 includes finalized local attachment and derived-artifact
  `blob_reference` values in confidential database backups so restored rows can
  reconnect to the separately restored object bytes. Quarantine references,
  upload-token hashes, provider-file references, credentials, and secrets
  remain redacted. Snapshots made with the prior redacted linkage are not
  eligible for a complete local-object restore and must be replaced with a new
  full snapshot.
- `GraphqlOperationContract::with_generated_operation`,
  `GraphqlGeneratedOperationBinding`, and
  `AiToolCatalog::register_generated_with_disclosure` bind one
  server-authored GraphQL document to one currently exposed derive-generated
  resolver and the exact immutable `graphql-orm` operation catalog. Admission
  rechecks catalog/operation fingerprints, operation kind, exact unaliased
  single-root selection, ordinary disclosure bounds, and an explicit
  host-supplied `AiGeneratedGraphqlOperationPolicy`. The default policy denies
  all generated operations. Metadata remains discovery/drift evidence, not
  enablement, application-domain classification, authorization, finished host
  SDL validation, projection, disclosure, or runtime limits. Custom roots
  retain the explicit reviewed contract/scanner path.
- `docs/provider-files.md` now defines the complete default-deny capability,
  durable identity, state-machine, quota, pricing, egress, cleanup, retention,
  restore, and conformance contract for future provider-persistent upload and
  search. The design records why current provider-assigned create identities
  and storage-time billing prevent a safe partial implementation; no upstream
  ORM or auth change is required at this checkpoint.
- `docs/ordering-history.md` fixes canonical effect coordinates and phase
  order, capacity checks before approval/checkpoint consumption, the
  cross-generation adoption matrix, provider-family stateless transcript
  rules, crash-window outcomes, and negative-test obligations. It confirms the
  existing complete read-only and single supervised retained-result adoption
  paths while keeping partial, mixed, stateless supervised, and parallel
  execution closed; generic parallel consequential execution is explicitly
  unsupported.
- `docs/recovery-and-restore.md` classifies current recovery, retention,
  append-only, backup, and restore states and fixes the evidence contract for a
  future privileged uncertain-effect service. The follow-up
  `graphql-orm-backup` 0.6.0 merge aligns that hardening with this crate's
  reviewed ORM 0.16.0 universe. No incompatible pin, duplicate dependency
  universe, or downstream workaround is accepted.
- `docs/coordination-gates.md` applies the ordering proof to every Slice 5
  shape. Existing complete read-only adoption and sequential single-mutation
  provider-retained turns are confirmed; provider-turn-only, partial, mixed,
  parallel, and stateless supervised paths remain closed. Per-item proposal
  review remains gated behind applied restore, and generic parallel
  consequential execution is permanently unsupported.
- `docs/control-plane-production.md` records the Slice 6 production-boundary
  audit. The explicit catalog/disclosure, secret-store, delegated-authority,
  and private-transport seams remain supported, while durable tool-policy
  management stays closed until its stored constraints are enforced and
  applied restore passes. Reviewed `graphql-orm` generated resolver metadata is
  now integrated for exact schema-aware generated-root drift checks; custom
  roots remain explicit and scanner-checked.
- `docs/backend-capability-matrix.md` records the Slice 7 evidence boundary:
  SQLite and PostgreSQL are classified separately from host/consumer proof,
  applied restore remains closed, and MSSQL remains an experimental
  compile/schema profile rather than a production claim. A separate
  copy-ready upstream prompt requests the missing reusable MSSQL write,
  transaction, migration, restore, and concurrency runtime.
- With `provider-openai` plus SQLite/PostgreSQL, exact accepted background
  submissions now reach a complete local terminal graph. Claiming
  deterministically matches at most one signature-verified receipt by native
  provider, logical profile, response ID, and pending state; webhook delivery
  remains optional and never supplies response content or execution authority.
  A new composite receipt index keeps that lookup bounded. Reclaim retains the
  exact match, while later agreeing terminal receipts become
  `duplicate_terminal` and disagreements become `recovery_required`.
- `OrmAiOpenAiBackgroundRetrievalService::retrieve_classified` distinguishes
  bounded retryable timeout/rate-limit/unavailability proofs from
  credential/configuration/rejection recovery proofs without retaining provider
  diagnostics. `handle_retrieval_failure`, `release_nonterminal`, and
  `close_expired` consume exact private generation-bound proofs, apply bounded
  exponential backoff, and atomically close retry/deadline exhaustion or
  non-retryable failures while leaving uncertain budget reserved.
- `OrmAiOpenAiBackgroundTerminalService` rehydrates current principal, access,
  protection, and egress policy, prices authoritative usage, protects reviewed
  completed output, then rechecks authority immediately before one generated-
  ORM state-machine transaction. That transaction settles budget/counters and
  one usage row exactly once, commits the optional assistant message/blocks,
  checkpoint, session and inbox events, closes receipts, appends the immutable
  attempt outcome and audit, and transitions the submission and parked run.
  Failed, incomplete, and cancelled observations settle usage without assistant
  output. Conflicting terminal evidence closes for recovery without releasing
  uncertain capacity. Exact replay validates the durable graph and returns
  `AlreadyReconciled`.
- The reviewed dependency audit now pins
  `graphql-orm`/`graphql-orm-macros` `0.16.0`
  (`dd68a001f47f04178bf3389dd47ee952faa6ecf0`) and keeps `agql-auth`
  `0.12.0` (`3f3b0c5365adfbe436514a681d977b600991b797`).
  They resolve as one package/type universe. The ORM change is additive
  upstream but enables the new downstream generated-operation binding API.
- With `provider-openai` plus SQLite/PostgreSQL,
  `OrmAiOpenAiBackgroundRetrievalService` now revalidates an exact active
  reconciliation claim, freshly rehydrates principal authority, proves
  current scope/session write access and a ready content-protection policy,
  audits a new profile/destination/model/classification-bound egress decision,
  and CAS-binds the allow ID before provider I/O. Public fixed logical route
  and response/normalization/timeout limits contain no URL or credential.
  The native OpenAI adapter accepts only an opaque crate-authored binding and
  issues one exact fixed-endpoint Responses GET with redirects disabled and
  just-in-time credentials. It bounds the full JSON and visible output,
  revalidates every durable response/metadata fact, accepts only reviewed
  statuses and message/reasoning/refusal/citation shapes, rejects tool or
  built-in output, and validates terminal token usage against the submitted
  ceiling. The result remains in-memory and grants no receipt, budget,
  persistence, or run-mutation authority. An expired transport-marked claim
  can be reclaimed only under a higher generation, which clears the stale
  retrieval marker before another attempt.
- Schema module `0.48.0` adds content-free reconciliation owner/generation/
  lease, next-attempt/retry, fixed deadline, current retrieval-egress,
  reconciled-time, and terminal-message fields to OpenAI background
  submissions. Newly accepted rows initialize the bounded scheduling facts and
  capture a deadline that cannot exceed either the provider-creation or local-
  acceptance time plus the deployment-reviewed response window.
- Public `AiOpenAiBackgroundReconciliationWindows` and
  `OrmAiOpenAiBackgroundSubmissionService::with_reconciliation_windows`
  configure those acceptance-time bounds. Defaults are five minutes for
  temporary `store: false` responses and 29 days for stored responses;
  compiled ceilings are ten minutes and 30 days.
- Public `AiOpenAiBackgroundReconciliationLimits`,
  `AiOpenAiBackgroundReconciliationClaim`, and
  `OrmAiOpenAiBackgroundReconciliationService` add a bounded generated-ORM
  claim queue over accepted submissions. Claim and expired-claim reclaim
  validate the complete deterministic submission, lease-free waiting run,
  active session, original attempt without an outcome, uncertain budget, and
  original egress allow before CAS-incrementing a separate reconciliation
  generation. Heartbeat rotates the exact row-version proof without extending
  the immutable response deadline; voluntary release is allowed only before
  provider retrieval and atomically clears ownership, increments the retry
  count, and schedules a bounded later attempt. Racing workers receive at most
  one claim, stale generations fail closed, and migrated rows without a
  deadline remain ineligible. Claims grant no credential, current-authority,
  provider-retrieval, egress, output, budget-settlement, or run-mutation
  authority; the separate retrieval service requires the claim plus fresh
  access/protection/egress proofs, and the terminal service requires a bounded
  exact observation plus a second current-authority check.
- With `provider-openai` plus SQLite/PostgreSQL,
  `OrmAiOpenAiBackgroundSubmissionService` now prepares one exact
  run/attempt/fence/profile/model/request/budget/egress binding, rehydrates
  current scope/session authority, marks the reservation uncertain immediately
  before transport, periodically renews the same fence while awaiting the
  create acknowledgement, and issues exactly one initial tool-free,
  attachment-free OpenAI background Responses request with an explicit
  provider-enforced output-token ceiling. Any failure known to precede
  preparation/transport releases unused reserved capacity. The native adapter
  forces non-streaming background mode, embeds only opaque deterministic
  binding metadata, and accepts only a bounded content-free acknowledgement
  echoing the exact model, output ceiling, storage choice, and opaque binding.
- Accepted submissions atomically bind the provider response and park the run
  in the new lease-free `AiRunState::WaitingProvider`. Transport or
  acknowledgement ambiguity closes the binding and run as
  `RecoveryRequired`; the crate never retries the create request. Public
  `ProviderBackgroundBinding`, `ProviderBackgroundSubmission`,
  `AiOpenAiBackgroundSubmission`, and the default-deny
  `AiProvider::submit_background` adapter seam expose no response content or
  retrieval/run-mutation authority. Recovery closure also appends the exact
  immutable attempt outcome in the same transaction.
- Restore preflight adds the serde-defaulted
  `invalid_provider_background_submission_count`; invalid deterministic
  identities, original fences, provider/profile/request/budget/egress/response
  bindings, output ceilings, storage/retention facts, states, or audit links
  keep runtime readiness closed. Restored `WaitingProvider` runs always require
  recovery review.

- Feature-gated `OpenAiWebhookVerifier` verifies bounded exact raw bodies using
  the profile's just-in-time webhook signing secret, OpenAI's three exact
  delivery headers, HMAC-SHA256, and a bounded replay window before minimally
  parsing JSON. It recognizes only terminal response events, redacts provider/
  profile/response identities from `Debug`, and grants no retrieval, run,
  fence, budget, egress, or completion authority.
- On SQLite/PostgreSQL, `OrmAiProviderWebhookReceiptService` atomically inserts
  one content-free private receipt and one redacted audit through generated ORM
  operations. Concurrent and later exact redeliveries are idempotent; changed
  immutable facts under the same profile/event identity conflict; unsupported
  signed events are durably ignored. Bounded whole-transaction retries absorb
  PostgreSQL serialization races without duplicating the audit. No raw body,
  signature, signing secret, prompt, output, or provider error is persisted.

- Feature-gated `OpenAiFileDeletionService` implements only exact OpenAI Files
  deletion for artifacts selected by the existing fenced attachment cleanup
  worker. It uses the fixed official endpoint with redirects disabled, resolves
  credentials just in time, validates the exact deletion acknowledgement, and
  then requires retrieval of the same file to report not found. An initial
  exact delete not-found is idempotent success; all ambiguous responses retain
  the durable reference for bounded retry.
- `AiProviderFileDeletionRequest` now exposes the validated provider family and
  exact logical provider profile owning the opaque file reference. Both the
  profile and reference remain redacted from `Debug`; the native OpenAI service
  rejects another family, profile, artifact kind, or malformed file ID before
  transport.

- Immutable pricing versions now carry deployment-supplied web-search and
  file-search microunits per completed call. `AiPricingQuoteRequest` binds a
  distinct supported built-in set and one shared provider-enforced call
  ceiling; conservative quotes reserve that many tool units at the greatest
  enabled rate. The crate embeds no provider price and performs no network
  price lookup.
- `AiProviderBuiltinUsage` exposes only authoritative counts derived from exact
  normalized start/completion pairs. Requested-but-unused built-ins cost zero;
  unknown, duplicate, unmatched, over-limit, or incomplete pairs fail closed.
  Concrete settlement charges exact completed web/file-search counts while
  code-interpreter and image-generation units remain unsupported.
- `ModelRequest::maximum_builtin_tool_calls` is required when provider
  built-ins are enabled. The native OpenAI adapter sends it as
  `max_tool_calls`, the executor enforces an independent deployment-owned
  built-in bound, and the opaque budget proof now binds the reserved tool-unit
  ceiling before transport.

- `AiOperationalTelemetrySink`, `AiOperationalTelemetry`, and typed provider,
  durable run, application/internal tool, expired-run recovery, retention, and
  restore observations. The public vocabulary contains only reviewed enums,
  counts, durations, booleans, provider family, and a fresh telemetry-only
  operation ID; it cannot carry prompts, output, tool arguments/results,
  GraphQL documents, principal/durable resource IDs, model/profile names,
  provider response IDs, endpoints, credentials, or arbitrary error text.
- Provider observations expose the stable OpenTelemetry `chat` operation and
  only well-known native provider values. Profiled compatible endpoints,
  Ollama, and local harnesses require an independently reviewed host mapping.
  Retention and restore projections deliberately discard opaque cursors,
  fingerprints, issue/resource text, and durable IDs. The synchronous,
  infallible sink contract makes exporter outage/backpressure nonauthoritative;
  implementations must enqueue promptly and may drop under bounded pressure.

- Deleting-session retention now CAS-tombstones bounded protected principal-
  inbox payloads before message content while retaining their monotonic stream
  rows and reports the exact count. After session events, inbox payloads,
  context summaries, proposal/tool/approval payloads,
  attachment objects/metadata, message content, and immutable coordinator
  checkpoints are independently proved exhausted, a final state-machine
  transaction rechecks the current retention cutoff, complete bounded terminal
  run set, zero current checkpoint pointers, exact retained message tombstones,
  and absence of protected/external rows before redacting the session title and
  transitioning the shell from `deleting` to `deleted` with a redacted audit.
- `AiSessionRetentionLimits::with_inbox_event_limit` supplies an independent
  per-session bound. `AiSessionRetentionReport` adds
  `deleting_session_inbox_payloads_purged` and
  `deleting_sessions_finalized`; neither is a whole-database erasure claim.

- `OrmAiContextCompactionService` prepares only a contiguous, bounded prefix
  segment under a renewed running lease and fresh owner/scope authority. The
  sensitive request binds an optional prior protected summary, exact message
  and block identities, opened content, a domain-separated SHA-256 source
  hash, fixed `Restricted` provenance, and a configured recent-message tail.
  `AiPreparedContextCompaction` exposes the exact redacted source set and size
  estimates needed by the ordinary provider-call plan; it grants no egress or
  budget authority.
- Context persistence accepts only the private `AiProviderCallResult` produced
  by the exact prepared request, provider/model, run fence, committed budget,
  and `context_compaction` model-inference manifest. It rejects tools,
  built-ins, reasoning, citations, unknown events, empty/oversized summaries,
  source drift, parent races, and checkpoint lookahead overflow. The final
  state-machine transaction re-proves every parent/message/block before
  protecting and inserting the summary, its direct provenance, and provider
  evidence.
- `load_latest` rehydrates authority, renews the fence, opens only the latest
  valid checkpoint, and validates its exact prefix/parent/provenance envelope.
  Prepared and loaded values redact source/summary content from `Debug`.
- Restore preflight adds `invalid_context_checkpoint_count`; nonzero invalid
  coverage, protection, lineage, provider/budget, or retention state keeps the
  runtime start gate closed.

- Deleting-session retention now proves the complete attachment-artifact set
  under an independent lookahead bound, requests artifact cleanup before its
  parent attachment, and physically removes only fully tombstoned artifact
  metadata. Artifact blobs, protected derivatives, and provider references
  stay intact while cleanup is pending or ambiguous; parent attachment cleanup
  and linked message scrubbing cannot start early.
- `AiProviderFileDeletionService` receives only an exact provider reference
  selected by a current-policy, cutoff-checked, generation-fenced artifact
  claim. `Ok(())` must mean authoritative absence; expiry, an unconfigured
  service, or an ambiguous provider result enters capped retry backoff without
  clearing metadata. `AiProviderFileDeletionRequest` redacts that reference
  from `Debug`.
- `AiAttachmentCleanupReport` now distinguishes artifact candidates, cleaned
  tombstones, races, and failed absence proofs. `AiSessionRetentionLimits` adds
  an independent attachment-artifact bound, while `AiSessionRetentionReport`
  counts artifact cleanup requests and metadata deletion. Cleanup processes
  artifacts before parent attachments and appends only redacted audit facts.

### Changed

- Consolidated into the `graphql-orm` workspace, replaced internal Git pins
  with workspace path dependencies, and aligned storage with
  `graphql-orm-storage` 0.6.0. The crate advances to 0.58.0 for the pre-1.0
  dependency identity boundary; schema 0.51.0 remains unchanged.
- `ModelRequest::validate` now rejects the reserved
  `ModelBuiltinTool::FileSearch` raw `store_ids` shape. A syntactically valid
  provider vector-store ID is not durable creation, ownership, scope,
  retention, cost, or deletion authority. Existing inline attachment input,
  exact provider-file deletion, rule vocabulary, and immutable per-search-call
  pricing remain available independently.
- The dependency universe now resolves internal packages through workspace
  paths and pins external `agql-auth` 0.12.0 at the peeled `v0.12.0` target
  `3f3b0c5365adfbe436514a681d977b600991b797`. ORM 0.16.0 adds the reviewed
  generated resolver-operation descriptor/catalog API while retaining the
  earlier PostgreSQL introspection and bounded-mutation fixes. No AI entity,
  GraphQL SDL, or stored-data migration changes.
- Ordinary CI jobs now resolve the exact upstream revisions from the public
  manifest instead of checking out unused sibling worktrees. The SemVer job
  now resolves the reviewed exact Git dependencies recorded independently by
  the current and baseline manifests; it no longer rewrites a historical
  baseline to hard-coded local path dependencies.
- Repository ownership is now explicit and unconditional: every upstream
  implementation request must be staged as a copy-ready `.handoffs/` prompt
  for a separate owning agent. Agents working in this repository may inspect
  upstream state and consume reviewed final SHAs but never mutate an upstream
  worktree or branch.

- Schema module `0.46.0` adds deterministic receipt/profile/event-kind/time
  bindings to the existing private webhook receipt placeholder and combines
  its deterministic UUID with the existing provider family as private key
  metadata for atomic insert-if-absent. Supported events
  remain `pending_reconciliation`: this release does not submit background
  responses, retrieve provider output, bind receipts to runs, settle usage, or
  mutate run state.
- Restore snapshot facts add `invalid_provider_webhook_receipt_count`; any
  malformed deterministic identity, exact provider/profile/event/response
  binding, signature fact, lifecycle state, or creation-audit linkage is fatal
  to restored-runtime readiness. The field defaults only when decoding legacy
  serialized facts; the changed module fingerprint remains independently
  fail-closed.

- Schema module `0.45.0` adds nullable provider-family and logical-profile
  bindings to private attachment artifacts. A provider reference is valid only
  when both bindings are present, and successful cleanup atomically clears all
  three before metadata can be deleted. Existing artifacts without provider
  references need no row rewrite; legacy provider references without exact
  ownership bindings remain fail-closed until trusted closed-runtime
  reconciliation.

- Schema module `0.44.0` adds defaulted nonnegative web/file-search rate
  columns to the append-only private pricing catalog. Built-in rate management
  is independently disabled until the host calls
  `AiPricingCatalogManagementLimits::with_maximum_builtin_tool_microunits_per_call`.
  Restore validation must treat invalid rates or route/audit bindings as fatal.

- Session queries now filter lifecycle state at the generated ORM boundary so
  `deleting` and finalized `deleted` shells do not consume visible pagination
  windows. Repeated delete requests remain idempotent after finalization.
- Private session-state and inbox-session filters are explicit generated ORM
  metadata. Schema module `0.43.0` makes the private inbox protected payload
  nullable and adds its nullable purge timestamp plus a defaulted CAS version;
  it adds no table, index, constraint, or entity. Existing payloads remain
  retained without an application-authored row rewrite. Eligible payload/title
  redaction and the new terminal `deleted` state occur only through retention.

- Ordinary message retention now physically deletes every context checkpoint
  whose prefix could cover an eligible message before scrubbing that message
  in the same transaction. A one-row lookahead proves the complete checkpoint
  set; over-bound sets block the message without partial invalidation.
  `AiSessionRetentionReport::context_checkpoints_invalidated` reports the exact
  rows removed.
- The private context-checkpoint primary key is now explicitly supplied by the
  trusted writer so its content-protection associated identity is fixed before
  persistence. This changes generated private metadata but adds no table,
  column, index, constraint, or public GraphQL operation.

- `AiAttachmentArtifactRecord` adds nullable cleanup state, generation, lease,
  retry, and backoff fields plus stable created-time/ID keyset ordering. The
  provider reference is now redacted from generated backup descriptors.

- The generated-ORM retention worker now physically deletes bounded,
  age-expired `provider_turn_persisted`, `tool_batch_persisted`, and
  `supervised_tool_batch_persisted` checkpoints only when their run is
  terminal and no current run pointer references them. The database-enforced
  append-only purge transaction re-proves the current scope policy, exact
  attempt/outcome fence, committed budget, and either a durable final assistant
  output or every correlated terminal tombstoned tool/approval dependency.
  Current checkpoints, live/nonterminal runs, missing history, untombstoned
  tool authority, lookahead overflow, and malformed correlations remain closed.
- `AiSessionRetentionReport` now counts expired protected checkpoints and raw
  checkpoint proofs that remained blocked. Deletion is deterministic,
  cardinality-exact, atomically redacted-audited, and never opens protected
  checkpoint state.

- `raw_payload_retention_seconds` now drives age-based tool/approval payload
  tombstones for active, archived, or pre-cutoff deleting sessions. The worker
  selects only calls whose completion time has expired and whose owning run,
  exact application-tool step, and optional one-shot approval are terminal and
  state-compatible. Newer or live runs/calls/approvals remain untouched and do
  not prevent an independent expired terminal subset from being scrubbed.
- `AiSessionRetentionReport` now counts expired tool and approval payloads plus
  sessions whose complete raw-payload lookahead proof exceeded a deployment
  bound or was malformed. Provider adapters continue to normalize responses
  without persisting raw HTTP envelopes. Protected coordinator state remains a
  separate retention dependency and is not claimed by this slice.

- Deleting-session retention now tombstones protected tool arguments/results
  and approval resource bindings/action previews after proposal content and
  before attachment or message cleanup. It first proves the complete bounded
  run/call/approval set, terminal runs and tool states, exact call/step and
  one-shot approval linkage, compatible terminal approval state, and intact
  pre-purge payload shape. Active or uncertain authority remains blocked.
- `AiSessionRetentionLimits::with_tool_payload_limits` and its call/approval
  getters configure independent whole-session proof bounds. The report now
  counts tool and approval payload tombstones plus sessions blocked by bounds,
  nonterminal work, or inconsistent authority. Tool/approval IDs, hashes,
  state, authorization/egress evidence, audit references, use counts,
  timestamps, and row versions remain as non-content metadata. Coordinator
  checkpoint maintenance independently re-proves these tombstones before
  physically purging an append-only checkpoint page.

- Deleting-session retention now tombstones protected proposal and optional
  proposal-item content only after context summaries are exhausted, the whole
  proposal/item set fits configured lookahead bounds, every owning run is
  terminal, and every proposal is rejected, applied, expired, or an expired
  pending review. Expired pending reviews become durably `expired`; accepted or
  accepted-edited proposals remain blocked until a trusted application outcome
  is recorded. Attachment cleanup and message scrubbing wait for a later pass.
- `AiSessionRetentionLimits::with_proposal_limits` and proposal/item getters
  configure independent whole-session proof bounds. The report now counts exact
  proposal payload tombstones and deleting sessions blocked by bounds,
  nonterminal runs, or an unresolved accepted outcome. Proposal identity,
  schema, review decision, creator/reviewer, application outcome/audit links,
  timestamps, and row versions remain as non-content metadata.

- Deleting-session retention now moves bounded, artifact-free attachment rows
  into a dedicated cleanup state only after reloading the exact current scope
  policy and proving `deleted_at + deleted_content_purge_seconds`. The existing
  attachment cleanup worker re-proves that authority in its claim transaction,
  deletes only exact opaque blob references, verifies absence, and retains
  ambiguous operations for bounded retry. A later retention pass physically
  deletes only fully cleaned ordinary metadata before linked message content
  can be scrubbed.
- `AiSessionRetentionLimits::with_attachment_limit` and
  `maximum_attachments_per_session` configure the independent whole-session
  attachment proof bound. `AiSessionRetentionReport` now distinguishes cleanup
  requests, physically deleted metadata, and sessions still blocked on bounds,
  storage ambiguity, in-flight cleanup, or artifact/provider-file lifecycle.
  Any attachment artifact keeps both its parent attachment and linked message
  closed until the separate artifact/provider-file retention contract exists.

- Deleting-session retention now physically purges bounded pages of immutable
  coordinator checkpoints after protected events, context summaries, and
  eligible message content are exhausted and every bounded run is terminal.
  The ordinary state-machine transaction first validates each current
  checkpoint and clears terminal run pointers; a separate generated-ORM
  retention transaction then re-proves the cutoff and dependencies, deletes an
  exact typed ID set, and appends a redacted audit atomically. Checkpoint pages
  use stable created-time/primary-key ordering and a least-privilege projection
  that excludes protected state.
- `AiSessionRetentionLimits::with_run_checkpoint_limits` and its two getters
  configure independent run-proof and checkpoint-page bounds. Existing
  constructors remain source-compatible and conservatively reuse their
  existing message/context limits.
- `AiSessionRetentionReport` reports cleared checkpoint references, physically
  deleted checkpoints, and sessions whose checkpoint purge remains blocked by
  a nonterminal or over-bound run set.

- Deleting-session retention now removes protected context-summary checkpoints
  in independently bounded pages before it can scrub any message content.
  `AiSessionRetentionLimits::new_with_context_checkpoints` configures that
  independent hard bound, while the existing constructor safely reuses its
  message-row bound.
- `AiSessionRetentionReport::deleting_session_context_checkpoints_deleted`
  reports exact summary rows removed by one pass. The cutoff test proves
  context-first ordering across multiple one-row transactions, no early
  message scrub, same-transaction audit, and final replay idempotency.

- `OrmAiSessionRetentionService` now applies the current
  `deleted_content_purge_seconds` policy to exact `deleting` sessions. After
  the cutoff, bounded passes remove every protected session-event kind and
  scrub eligible terminal unattached message previews/blocks even when
  ordinary message retention is disabled. Session/message metadata,
  attachments, external content, and append-only audit/usage/fence facts stay
  durable; the service does not claim complete erasure.
- `AiSessionRetentionReport::deleting_session_events_deleted` distinguishes
  deletion-cutoff event removal from ordinary expired live-delta pruning.
  Focused tests cover the pre-cutoff boundary, repeated bounded scheduling,
  message-retention opt-out, atomic audit, tombstones, and idempotency.

- `OrmAiApprovalWaitReconciliationService` and bounded deployment controls for
  live `WaitingApproval` runs. The worker rehydrates the current principal,
  validates the exact provider-turn/checkpoint/budget/tool/step/approval fence,
  and applies current `AiApprovalWaitReconciliationPolicy` before leaving a
  pending or approved wait parked. Denied, revoked, expired, deployment-cutoff,
  deleted-session, or policy-cancelled waits close atomically with a protected
  session event, redacted audit, immutable attempt outcome, cleared run fence,
  and terminal call/step state. Malformed linkage moves only the run to
  `RecoveryRequired` and does not alter potentially unrelated approval or tool
  authority.
- `AiApprovalWaitPolicyContext`, `AiApprovalWaitPolicyDecision`,
  `AiApprovalWaitReconciliationLimits`, and
  `AiApprovalWaitReconciliationReport`. Policy evidence can only retain or
  cancel a parked wait; it grants no approval consumption, resolver, provider,
  or replay authority.

- `AiSupervisedAgentCoordinator` and its exact planner/service seams. A
  provider-retained turn may finish normally or request exactly one registered
  `SupervisedWrite`/`OneShot` mutation. The provider result is checkpointed
  before a server-previewed approval is staged, the worker stops during the
  human wait, and a one-owner approved claim executes through the ordinary
  resolver before its protected result is consumed once for the next provider
  turn. Sequential approved mutations may repeat within hard loop/rule limits.
- `AiSupervisedAgentCoordinatorLimits`, `AiSupervisedAgentTurnPlan`,
  `AiSupervisedAgentRunOutcome`, `AiSupervisedApprovalWait`, and the
  `AiSupervisedAgentTurnPlanner`, `AiAgentSupervisedApprovalStager`,
  `AiAgentSupervisedCheckpointControl`, and
  `AiAgentSupervisedResumeExecutor` boundaries. Opaque durable proofs remain
  distinct from provider, approval, egress, budget, or resolver authority.

- `OrmAiCoordinatorCheckpointService::adopt_supervised_tool_batch`, the opaque
  `AiAdoptedSupervisedToolBatch`, and proof-consuming
  `consume_supervised_before_provider`. Expired-lease recovery may now requeue
  one exact completed provider-retained supervised mutation under a new
  attempt/generation; adoption never executes the mutation and the checkpoint
  is atomically cleared before any later provider transport.
- `AiRestoredCoordinatorCheckpoint` lets trusted snapshot fact producers
  distinguish no checkpoint, a validated read-only batch, and a validated
  approval-bound supervised batch. A confirmed external mutation is requeued
  only for a running snapshot with the exact supervised classification and a
  provider continuation; uncheckpointed/uncertain effects and human-wait
  states remain recovery-only.
- `OrmAiSupervisedResumeService` now reopens the exact protected provider turn
  behind a one-owner approved-wait claim, revalidates current principal,
  policy, hierarchical rules, provider budget, approval, tool, and route
  bindings, executes one approved resolver through the ordinary GraphQL path,
  and protects its exact provider-retained continuation without making a
  second provider call. The first contract is deliberately one mutation and
  one provider-retained response; stateless/multi-call resume stays closed.
- `AiAdoptedSupervisedProviderTurn`, `AiProtectedSupervisedToolBatch`, and
  `AiSupervisedResumeOutcome` provide opaque proofs for the pre-execution and
  post-mutation handoffs. A failed post-side-effect checkpoint is durably
  classified `RecoveryRequired` and is never replayed.
- `AiProviderCallPlan::project_supervised_rule_usage` binds immutable
  plan-time tool maturity/approval evidence and checks exact current
  hierarchical tool/provider/capability/disclosure/retention/BYOK/budget
  constraints before supervised provider egress. It is narrowing evidence,
  not provider or resolver authority.
- `OrmAiRunService::claim_next_approved` and the opaque
  `AiApprovedRunClaim`. Exactly one worker can atomically adopt an approved,
  unconsumed wait without creating a second provider attempt: approval state,
  run state, worker owner, expiry, heartbeat, row-version fence, and a redacted
  immutable audit fact change together. Current principal, rules, preview,
  approval consumption, resolver authorization, and egress remain mandatory.
  Expired approved rows in the bounded scan are atomically expired and audited
  instead of permanently starving newer eligible handoffs.
- `OrmAiCurrentRuleResolver` and mandatory rule evidence on each read-only
  coordinator plan. The adapter rehydrates the exact lease principal and
  resolves the complete hierarchy twice; the coordinator re-resolves before
  provider egress, after provider return, and before every application tool.
  A changed fingerprint fails before transport when possible and otherwise
  durably requires recovery.
- Protected coordinator checkpoint v2 binds the exact rule fingerprint and
  authoritative cumulative provider-call, provider/tool-step, elapsed-time,
  output-token, cost, tool-unit, and image-unit usage. Estimates are checked
  before egress, actual committed provider usage is checked afterward, and
  adoption reopens the checkpoint and re-resolves the current hierarchy.
- Project-neutral hierarchical rule contracts and a generated-ORM-only
  `OrmAiRulePolicyService`. A host-authored current-principal lineage intersects
  immutable deployment limits and every explicit application-defined scope
  across enabled state, disclosure/maturity, exact tool fingerprints,
  providers/capabilities, approval floors, retention/BYOK, and seven budget
  dimensions. Missing, cross-tenant, corrupt, unauthorized, stale, or widening
  layers fail closed, and the resolved fingerprint grants no ordinary
  authority.
- Separately composable authenticated `AiRuleQueryRoot` and
  `AiRuleMutationRoot` management with exact-scope access decisions, recent
  MFA, compare-and-swap updates, strict v1 checksummed persistence, and atomic
  redacted audit. Restore facts now classify an invalid hierarchical rule as
  fatal start-gate evidence.
- A protected `OrmAiSkillCatalogService` and separately composable GraphQL
  skill roots. Safe metadata, immutable publication, and enablement require
  exact host scope policy, recent MFA, compare-and-swap state, and atomic
  redacted audit. Instructions are protected before persistence; strict v1
  metadata binds exact tool and UI-intent descriptor fingerprints,
  classification/maturity ceilings, schemas, provider capability requests,
  proposal types, activation, and hard per-run limits. Resolution reopens and
  checksum-validates current versions but grants no authority.
- A project-neutral `AiUiIntentCatalog` with bounded logical type IDs, JSON
  Schema 2020-12 payload contracts, exact descriptor fingerprints, bounded
  display metadata, and exact skill bindings. Validated intents are suggestions
  only; the crate contains no route, URL, component, callback, or navigation
  implementation.
- `AiUiIntentDeliveryService` and `OrmAiUiIntentDeliveryService` for durable
  provider-produced logical suggestions. Delivery accepts one strict visible
  JSON envelope from an exact completed tool-free provider result, validates
  its registered type/schema/fingerprint, rehydrates current scope/session
  authority before and after protection, proves exact committed usage, and
  atomically appends protected session and principal-inbox events, redacted
  audit, and a renewed run fence. Exact retries are idempotent and still grant
  no route, resource, or navigation authority.

- A feature-gated, explicitly profiled OpenAI-compatible Responses/SSE
  adapter. Construction fixes one normalized endpoint, provider-profile ID,
  retention declaration, secret reference, timeout, and reviewed capability
  set. Every transfer must reproduce the exact profile, destination, model,
  and retention binding. Redirects, runtime/model-selected URLs, capability
  probing, attachments, built-ins, and undeclared tools/structured output or
  retained continuation fail closed.
- Typed GraphQL-managed OpenAI-compatible provider configuration. A compatible
  profile must declare its retention label and exact tool, parallel-tool,
  structured-output, and retained-continuation capabilities; other provider
  kinds reject that nested contract. The redacted view can construct the safe
  transport configuration only when the profile is enabled and complete.
- A PostgreSQL parity integration test that creates and owns its disposable
  Docker container, random credentials, unique database, and loopback port.
  It applies the generated AI module and exercises atomic session/message/run,
  protected skill publication/resolution, hierarchical rule
  management/resolution, keyset, and stale-fence behavior
  entirely through `graphql-orm`, then verifies the ownership label before
  cleanup. CI never accepts a database URL.

- A feature-gated native xAI/Grok Responses/SSE adapter fixed to the official
  HTTPS endpoint. It resolves Bearer credentials immediately before transport,
  supports bounded text/JSON, JSON-schema output, and strict custom/parallel
  application tools, and requires xAI's zero-data-retention response
  attestation by default. Ordinary retention is an explicit opt-out requiring
  separate egress authorization. Retained response-ID continuation additionally
  requires `store_responses`, the exact provider-retention proof, and ZDR
  verification to be disabled. Attachments, xAI server tools, encrypted
  reasoning replay, and arbitrary endpoints remain closed.

- A feature-gated native Anthropic Messages/SSE adapter fixed to the official
  HTTPS endpoint and API version. It resolves API keys just before transport,
  requires exact egress and atomic budget proofs, and supports bounded
  streaming text/JSON, strict custom and parallel application tools,
  protected stateless continuation, and JSON-schema structured output.
  Provider-retained continuation, attachments, provider built-ins, extended
  thinking, and prompt-cache creation remain fail-closed. Anthropic cache-read
  tokens are included in total input and retained as the cached subset; an
  unexpected cache write is rejected because its distinct billing class is
  not yet represented by the authoritative pricing ledger.

### Security

- Run checkpoints are the only append-only AI entity opted into retention
  purge. Pricing, skill-version, usage, audit, egress, run-attempt, and attempt-
  outcome facts remain non-purgeable. The trusted worker installs an exact
  `RetentionMaintenance` entity policy only on its cloned database handle;
  ordinary update/delete paths remain prohibited and row policy still narrows
  access.
- Pointer clearing commits before physical deletion. A crash between phases
  leaves an unreferenced checkpoint for a later bounded pass, never a dangling
  run pointer. Nonterminal runs, malformed bindings, excessive run sets,
  retained protected sources, or policy/cutoff drift keep checkpoints in
  place.
- Session/message/run CAS conflicts now leave the state-machine transaction by
  error, forcing rollback before the worker converts them into a bounded
  `sessions_conflicted` report. Earlier event/context/content or pointer
  changes can no longer commit without their same-transaction audit.

- A deleting-session message body is not scrubbed while any bounded page of
  protected context summaries remains. The worker validates each checkpoint's
  session/sequence/provider/hash metadata, deletes only exact ORM rows, and
  requires a later transaction to scrub messages, preventing retained
  summaries from outliving content they may cover.

- Deleting-session content pruning reloads and validates the exact current
  scope policy and the `deleting`/`deleted_at` invariant in each state-machine
  transaction. It never opens protected payloads, retains unsafe attached or
  nonterminal message content, uses checked cutoff arithmetic, and records a
  redacted audit in the same transaction as each bounded change.

- Approval-wait reconciliation is a bounded live-runtime pass that must run
  before generic expired-lease recovery. It never polls or heartbeats a human
  wait, infers approval, claims approved work, consumes approval, executes a
  resolver, or invokes a provider. Snapshot-restored `WaitingApproval` and
  `WaitingTool` runs remain recovery-only and are never automatically resumed
  by this service.
- Generic expired-lease recovery no longer selects `WaitingApproval`; leaving
  that state parked is now owned solely by the current-principal/current-policy
  reconciler and its hard deployment cutoff. Other expired waiting states
  remain conservative recovery cases.
- Cancellation is fenced by exact row snapshots and revalidates the immutable
  provider-turn checkpoint hash, committed one-run budget, owner/scope/tenant,
  principal fingerprint, and unique staged call. Concurrent decisions are CAS
  races, while malformed linkage preserves approval/call rows for operator
  evidence and closes the run as `RecoveryRequired`.

- The supervised coordinator accepts only provider-retained, supervised-only
  plans and exactly one mutation request per turn. It re-resolves current
  hierarchical rules before transport, after provider return, before approval,
  before checkpoint consumption, and again after consumption. Provider,
  checkpoint, approval-staging, output, and mutation ambiguity close as
  `RecoveryRequired`; an ambiguous approved resolver is never re-entered.
- Loop capacity is checked before consuming an adopted checkpoint and before
  staging a mutation that would require another provider turn. This preserves
  retry evidence and prevents a human from approving a mutation whose result
  cannot be returned within the configured provider-turn ceiling. The same
  pre-consumption capacity check now protects read-only continuation loops.
- `AiSupervisedResumeOutcome::RecoveryRequired` now retains authoritative
  provider-turn and tool-call counts, and the enum is non-exhaustive. This lets
  the top-level coordinator report durable ambiguity without reconstructing
  counters or provider state.

- Read-only checkpoint append/adoption now structurally requires
  `risk = read_only` and no approval ID for every current and stateless-history
  tool row. Consequential results use the distinct supervised checkpoint kind,
  whose append transaction verifies an exact consumed one-shot approval.
  Neither kind can be substituted for the other. A supervised checkpoint now
  additionally protects the exact approval binding, canonical-preview hash,
  policy version, and authorization-state digest before cross-generation
  adoption; any mismatch fails before continuation consumption.
- Approved-wait handoff preserves the original attempt/generation bindings but
  replaces owner and row-version proof, immediately fencing the staging
  worker. `approved` becomes `resume_claimed` and `WaitingApproval` becomes
  `WaitingTool`, so concurrent or later workers cannot claim the same action.
  A crash before consumption remains externally unexecuted but closes through
  conservative waiting-tool recovery; mutation replay is never inferred.
  Snapshot restore now sends `WaitingApproval` and `WaitingTool` to
  `RecoveryRequired` even when the coarse external-effect flag says none.
- Rule-bound planning rejects provider families/capabilities, disclosure
  classification, retention, BYOK use, tool fingerprints/maturity/approval,
  or cumulative budgets outside the exact resolved intersection. These checks
  are additive: atomic budget, egress, provider-profile, current tool policy,
  resolver authorization, and one-shot approval remain independently required.
  Restore now treats malformed or legacy coordinator rule bindings as fatal.
- Hierarchical rules cannot expose secret classification or autonomous writes,
  cannot widen immutable deployment ceilings, and cannot substitute for fresh
  resolver, tool, egress, provider, budget, or approval authorization. Empty
  allowlists and zero budgets explicitly deny; absent values only inherit
  already-effective bounds. Runtime lineage validation rejects duplicate,
  incomplete, over-depth, cross-tenant, and wrong-target hierarchies.
- Skill discovery, enablement, and resolution cannot widen current tool,
  resolver, egress, provider, budget, proposal, approval, or UI policy.
  Unknown stored fields/formats, duplicate bindings, swapped scope/current
  version/provenance, checksum mismatch, stale UI-intent fingerprints, and
  schema-invalid intent payloads fail closed. Restore facts now classify an
  invalid skill catalog or UI-intent event pair as fatal start-gate evidence.
  UI-intent delivery additionally rejects reasoning, tool/built-in/citation/
  unknown events, malformed event order, mismatched usage/response identity,
  missing budget proof, stale authority, and stale fences.

- Compatible endpoints remain behind the deployment-owned endpoint policy;
  URL syntax validation and redirect denial do not claim DNS-rebinding or
  network-isolation protection. Legacy compatible rows without the new typed
  contract remain visible but cannot construct a compatible adapter until an
  authorized administrator re-saves them with a reviewed contract.

- Responses adapters now require an SSE content type and normalize a built-in
  result only when the exact built-in kind was present in the server-authored
  request. Streams also require exact model/response/status/usage identity,
  bounded event/text/tool-call state, and an unambiguous terminal completion.
  This closes unsolicited built-ins, swapped models, malformed accounting, and
  truncated success for both OpenAI and xAI.

- Provider-independent bounded stateless application-tool continuation through
  `ModelContinuationMode`, protected `StatelessConversation` history, exact
  assistant/tool identity, and domain-separated continuation-chain hashes.
  Every historical and current tool output requires its own unique freshly
  authorized `ToolResult` manifest; hidden thinking, attachments, provider
  built-ins, arbitrary roles, and model-authored instructions cannot enter the
  replay format.
- Native Ollama custom and parallel application-tool calls with exact
  provider-name/local-ID/fingerprint mapping, native message/tool-result
  replay, bounded normalized calls, and no provider-retained response state.
- Installed local-harness JSON-lines protocol v2, including exact stateless
  history/tool definitions and a start/delta/complete tool-event state machine
  restricted to server-offered IDs. Registrations may opt into custom tools
  only together with stateless continuation; filesystem, network, shell,
  credential, built-in, and provider-retained authority remain unavailable.
- Protected stateless tool-batch checkpoints and cross-generation adoption
  using the existing generated ORM entities. A replacement fence can continue
  only after reopening the protected conversation and proving every historical
  and current tool call against its original attempt/generation, committed
  budget, run step, protected arguments/result, disclosure classification,
  immutable egress decision, and unique replay manifest. Resolver calls are
  never rerun during adoption, and any missing, swapped, duplicated, tampered,
  or newly denied evidence remains closed for recovery.

- A host-only `AiSessionRetentionService` and generated-ORM
  `OrmAiSessionRetentionService` for bounded keyset scan cycles. Each session
  transaction reloads its exact current GraphQL-managed scope policy, deletes
  only expired provisional `provider_live_delta` events, and scrubs protected
  preview/block content only from finalized messages whose producing run is
  terminal and which have no linked attachment. Nonterminal, attached,
  corrupt, unconfigured, or concurrently changed state fails closed.
- Explicit retained-message tombstones through `AiMessageView::content_purged`.
  Authorized message windows retain metadata and a fixed server-authored
  preview, while block reads return an empty window without opening protected
  data. Session-event windows now signal `reset_required` when selective delta
  retention creates a sequence gap.
- Same-transaction redacted retention audit, bounded/idempotent SQLite tests,
  and fatal restore evidence for inconsistent message tombstones or retention
  gap classification.

- An append-only, GraphQL-managed immutable pricing catalog with exact
  scope/provider/model bindings, globally unique version references,
  integer-only fixed/input/cached-input/output token rates, deployment hard
  bounds, per-route version caps, recent MFA, separate host read/write
  decisions, and same-transaction redacted audit.
- `OrmAiPricingService` as both a conservative exact-version preflight quote
  service and authoritative token-only provider usage accountant. Cached input
  is priced as a subset, estimates assume non-cached input, arithmetic is
  checked and rounded conservatively, and provider built-ins fail closed until
  authoritative billable-unit catalogs are implemented.
- Authoritative provider usage observations now retain the exact application
  scope from their budget plan, so settlement rejects cross-scope pricing
  references as well as provider/model/version swaps.
- Fatal restore evidence for corrupt immutable pricing references, scope/route
  bindings, rates, or creator-audit linkage.

- Authenticated GraphQL budget-policy reads and recent-MFA-protected CAS
  create/update/enable/disable through the existing configuration service.
  Deployment management limits cap every configurable dimension and policies
  per exact scope; scope/principal/interval bindings are immutable, and every
  mutation appends a redacted audit fact in the same transaction.

- An append-only authoritative usage ledger written exactly once in the same
  state-machine transaction that commits a budget reservation. Each fact has a
  unique reservation binding, exact scope and principal kind/subject,
  provider/model, total and cached input tokens, output/tool/image units, and
  settled cost; idempotent reconciliation cannot duplicate it.
- Authenticated `aiUsage`/`AiUsage` reporting through the ordinary query root
  and a separately composable usage root. Host policy grants either exact
  current-principal or exact-scope visibility, and reads use bounded
  bidirectional keysets with provider/model and bounded time filters without
  exposing prompts, transcripts, tool content, pricing rules, or counter
  internals.
- Public `ModelRequest::conservative_egress_bytes` so host planners can bind
  manifests to the same complete metadata and attachment-encoding ceiling the
  provider boundary enforces.

- An optional installed local-harness foundation with immutable
  deployment-owned logical-model registrations, fixed absolute executable and
  arguments, mandatory executable digest/sandbox/resource contracts, a trusted
  process-launcher seam, and a bounded JSON-lines v2 provider driver. The safe
  protocol supports text/structured output plus opt-in stateless application
  tools, and its deterministic fake process suite covers fixed launch facts, environment/command
  non-injection, framing, stderr/output limits, cancellation cleanup, swapped
  budget/model proofs, secret non-persistence, and unoffered tool events.
- A native feature-gated Ollama `/api/chat` adapter for bounded NDJSON text
  streaming, exact ephemeral PNG/JPEG/WebP image input, JSON-schema structured
  output, and authoritative prompt/evaluation token usage. Deployment endpoint
  policy remains mandatory, redirects and URL credentials are forbidden, and
  local execution does not bypass exact egress or atomic budget proofs.
- Durable exact-principal cross-session inbox sequencing with protected
  lifecycle/message/assistant-output events committed atomically with their
  source state, bounded catch-up pages, receiver-before-replay subscriptions,
  lag recovery, explicit retention-gap reset, and periodic current-principal
  reauthorization.
- GraphQL-managed, recent-MFA/CAS/audit-protected scope retention settings,
  including explicit inbox age and recent-event-floor bounds. The host-only
  `OrmAiInboxPruningService` deletes only an expired contiguous prefix,
  serializes with appends through the stream CAS, never rewinds sequence heads,
  and reports missing policies or concurrent conflicts without unsafe deletion.

- Exact, provider-neutral attachment reopening through
  `AiProviderAttachmentResolver`, private-field request/resolved payload types,
  deployment raw-byte/cardinality limits, and the ORM attachment service. The
  resolver rechecks current owner/session/scope and released/clean/linked state,
  streams only the exact opaque object, verifies metadata/length/SHA-256, and
  detects durable row changes around storage I/O.
- Native OpenAI Responses image/file input using ephemeral inline data URLs.
  Supported image MIME types map to `input_image`; other accepted files map to
  `input_file` under the provider's per-request raw-file limit. No provider file
  ID, storage URL, or provider-side cleanup obligation is created.
- Host-only `AiAttachmentCleanupService` and ORM implementation for bounded
  expired-ticket, interrupted upload/removal, and orphan-reference cleanup.
  Claims use monotonic generations, expiring row-version fences, confirmed
  idempotent blob deletion, durable redacted audit, and bounded retry backoff.
- Configurable upload-processing and cleanup claim lifetimes, plus a redacted
  per-pass cleanup report suitable for deployment telemetry.
- Project-agnostic AI schema module with 39 private persistence entities for
  configuration, sessions, protected history, fenced runs, tools, approvals,
  proposals, budgets, usage, egress, audit, and restore readiness.
- Owner-isolated ORM-backed session/configuration services and resumable
  durable session-event subscriptions for SQLite/PostgreSQL.
- Provider-neutral streaming contracts, deterministic mock provider, and a
  feature-gated OpenAI Responses adapter.
- Explicit egress manifests/proofs, secret-store/content-protection contracts,
  default-deny tools, structured proposals, and restore/start gates.
- Logical local/remote GraphQL execution targets with schema/document/
  projection/disclosure bindings and no model-visible URL.
- Static recursive disclosure schemas that reject unknown, mismatched,
  oversized, secret, and structurally non-exportable result nodes.
- Atomic budget reservation domain contracts and provider-call proofs bound to
  run, attempt, fence, provider, model, output ceiling, pricing version, and
  expiry.
- ORM-backed SQLite/PostgreSQL budget service with multi-policy atomic
  reservation, principal/fence validation, bounded serialization retries,
  content-bound idempotency, exact-once reconciliation, conservative uncertain
  capacity, and in-memory concurrency tests.
- ORM-backed SQLite/PostgreSQL run service with bounded durable queue claims,
  immutable attempt/outcome history, monotonic fencing generations, renewable
  leases, bounded retries, terminal transitions, expired-lease recovery, and
  stale-worker/concurrent-claim tests.
- Append-only ORM egress-decision audit plus a security-ordered provider-turn
  executor that reauthorizes access, reserves budget, records every exact
  allow/deny decision before transport, marks calls uncertain at the transport
  boundary, bounds normalized events, and commits authoritative usage.
- Deployment-owned `AiProviderUsageAccounting` contract so an exact immutable
  pricing version settles cost/tool/image units after provider token usage;
  estimated cost is never mislabeled as authoritative actual usage.
- Fenced provider-output persistence that reauthorizes the current principal,
  resolves current content-protection policy, splits large assistant output
  into windowable protected blocks, and atomically appends the message,
  session event, and renewed run fence.
- Durable read-only application-tool execution for SQLite/PostgreSQL with exact
  registered/policy-bound model definitions, bounded normalized call IDs and
  arguments, protected pre-execution arguments and post-execution results,
  ordinary current-principal GraphQL resolver execution, static disclosure,
  separately audited tool-result egress, session events, run-step history, and
  renewed run fencing.
- `AiAgentLoopGuard` and exact `AiAgentContinuation` sequencing that bind a
  provider response, every requested `call_id`, every protected tool result,
  and its immutable egress manifest under hard provider-turn/tool-call limits.
- `AiReadOnlyAgentCoordinator` with host-owned exact turn planning, periodic
  fenced heartbeats during provider streams, bounded multi-turn/tool
  sequencing, protected final-output persistence, terminal classification, and
  conservative `RecoveryRequired` handling for ambiguous provider, resolver,
  and output handoffs.
- UTF-8-safe `AiLiveDeltaCoalescer` primitives enforcing deployment bounds no
  weaker than 50 ms or 4 KiB while excluding tool arguments and other
  structured provider events from visible live batches.
- Immutable fenced run checkpoints and `latest_checkpoint_id` recovery
  binding. Final protected assistant output and its exact redacted checkpoint
  now commit atomically; expired-lease reconciliation can safely finalize that
  proven crash window instead of misclassifying it as an uncertain replay.
- Explicit provider-response continuation and `ModelInputBlock::ToolResult`;
  the OpenAI adapter maps these to Responses `previous_response_id` and
  `function_call_output` only when provider response storage is deliberately
  enabled.
- ORM-backed protected proposal staging with current-principal/scope policy,
  schema/provenance validation, fenced creation, bounded keyset reads,
  schema-revalidated human edits, CAS review, durable session events, and
  trusted post-domain-mutation application/audit linkage.
- ORM-backed exact approval lifecycle with protected canonical previews and
  resource bindings, fenced `WaitingApproval` parking, authenticated bounded
  GraphQL reads/decisions/revocation, optional recent-MFA decisions, fresh
  original-actor rehydration, atomic one-shot consumption, session events, and
  renewed run fencing. Request and consumption also re-resolve the current
  registered supervised-mutation descriptor and exact GraphQL contract.
- Composable `AiProposalQueryRoot`/`AiProposalMutationRoot` and
  `AiApprovalQueryRoot`/`AiApprovalMutationRoot` with coherent optional
  PascalCase naming and fail-closed authentication.
- Full approval action-envelope types binding resources/versions, policies,
  actor/delegation identity, operation contracts, and server-generated
  canonical previews.
- Fresh principal/scope/descriptor/argument-aware tool authorization inside
  the authenticated bridge, JSON Schema 2020-12 argument validation, and
  disclosure-validated runtime result envelopes.
- Optional `graphql-case-pascal` feature for coherent PascalCase resolvers,
  arguments, inputs, outputs, subscriptions, and forwarded ORM fields.
- Repository governance, documentation index, README/changelog/migration
  release-policy enforcement, warnings- and missing-docs-denied CI Rustdoc
  checks, and SemVer enforcement scaffolding.
- Project-agnostic local execution design covering local HTTP model servers and
  allowlisted native/ACP subprocess harnesses without arbitrary shell,
  environment, filesystem, network, or tool authority.
- Explicit supervised provider-plan constructors accepting only enabled exact
  read-only tools and `SupervisedWrite` application mutations with one-shot
  approval and non-secret consequential risk classes.
- `AiCanonicalActionPreviewBuilder`, `AiToolPreauthorization`, and
  `OrmAiConsequentialToolCallService` for server-owned current-state previews,
  protected approval staging, exact consumption, freshly policy-bound ordinary
  resolver execution, protected results, separate egress, and fenced outcomes.
- Durable consequential tool-call bindings for provider/model/response,
  settled budget reservation, correlation/causation, and safe delegation
  references so approval execution can be rebuilt after an interactive wait.
- A provider-neutral `AiRemoteAuthenticatedGraphqlAdapter` for private routed
  or direct GraphQL targets, plus redacted exact delegation requests,
  deployment authority-issuer and transport seams, logical-route conformance
  fixtures, short-lived secret handling, and current-principal freshness
  limits without embedding a router or federation product.
- `OrmAiCoordinatorCheckpointService` and `AiAgentCheckpointWriter` for
  protected, size-bounded, freshly authorized, fenced provider-turn and exact
  completed-tool-batch checkpoints. The same transaction verifies committed
  provider usage and every protected/egress-audited tool row before advancing
  the run's latest checkpoint.
- `AiAgentCheckpointAdopter` and opaque `AiAdoptedReadOnlyToolBatch` proofs for
  current-authority cross-generation adoption of exact completed read-only
  tool batches. Adoption reopens protected arguments/results, validates the
  original budget, tool, step, disclosure and egress records, reconstructs the
  bounded loop guard, and atomically consumes the checkpoint before transport.
- `AiLiveDeltaSink`, its private-field exact persistence context, and
  `OrmAiLiveDeltaService` for optional protected durable provisional model
  output. The provider executor coalesces only visible text and reasoning
  summaries, applies sequential persistence backpressure, and appends a
  cursor-addressable session event only after fresh authority, scope,
  protection-policy, run-fence, and uncertain-budget validation.
- Owner-isolated attachment intake built on the exact reviewed
  `graphql-orm-storage` `BlobStore`: bounded one-time upload tickets,
  current-owner streaming upload, random scope-bound quarantine/final keys,
  exact byte/hash attestations, trusted full-object scanning, separate
  fail-closed host acceptance policy, conditional promotion, protected durable
  events, bounded metadata reads, finalization, and unlinked-object removal.
- Composable `AiAttachmentQueryRoot`/`AiAttachmentMutationRoot` with coherent
  optional PascalCase naming. Large bytes never pass through GraphQL JSON and
  raw upload tokens, token hashes, blob keys, checksums, and scanner internals
  are not returned in ordinary attachment views.

### Changed

- Budget policies now carry an indexed deterministic non-secret `scope_key`.
  Runtime reservation queries cover the exact tenant scope plus an explicitly
  tenant-wildcard scope, validate every stored binding, and remain default-deny
  for absent, corrupt, or excessive policy sets.
- `ai_scope_key` is now backend-neutral and available to schema-only/MSSQL
  builds as well as SQLite/PostgreSQL migration and configuration code.
- The crate root no longer accidentally reexports macro-generated private ORM
  record inputs, filters, mutations, subscriptions, or repositories. Supported
  public persistence API remains `AiSchemaModule` and its module constants;
  consumers continue through authenticated service/GraphQL contracts.

- Provider-neutral request validation now bounds instruction/text/JSON/output-
  schema/custom-tool-schema metadata, output-token ceilings, and built-in tool
  cardinality/configuration, with a 64-MiB aggregate metadata ceiling. Built-in
  kinds and their domain/store values must be unique and structurally valid.
  Exact egress byte estimates now include
  the complete serialized request plus attachment transfer encoding, so tool,
  schema, continuation, and built-in metadata cannot escape the authorized
  transfer ceiling.
- `ProviderKind` and the GraphQL `AiProviderKindInput` add `LocalHarness` with
  stable value `local_harness`; provider-profile GraphQL may enable and route a
  logical installed profile but cannot configure its process registration.
  The new `local-harness` feature exports the registry, provider, protocol
  driver, process boundary, limits, and non-sensitive transport errors.
- `provider-ollama` enables the optional HTTP/Base64 dependencies and exports
  `OllamaProvider`/`OllamaProviderConfig`. It reports only implemented
  capabilities: native stateless custom tools are supported, while provider
  built-ins, files, provider-retained continuation, and hidden thinking fail
  closed.
- AI schema module `0.16.0` adds principal inbox stream heads, exact
  principal-sequence uniqueness, captured event scope identity, and nullable
  migration-gated inbox fields plus a stable scope key on retention policies.
  Session/provider-output writes now append the applicable inbox event in the
  same transaction.
- `AiConfigurationService` and the configuration GraphQL roots now include
  retention query/mutation contracts. This is a pre-1.0 public Rust and
  GraphQL SDL change requiring host service implementations to add both
  methods and configuration policies to handle `ReadRetention` and
  `ManageRetention`.

- `AiProviderCallExecutor` optionally accepts the exact attachment resolver and
  validated reopening limits. Attachment turns fail before transport when it
  is absent, and current scope/session access is checked again after storage
  I/O before budget state becomes uncertain.
- Provider payload estimation now conservatively includes Base64 expansion for
  attachment bytes, and request validation rejects duplicate attachment IDs.
  Existing server-authored manifests may need larger `estimated_bytes` bounds.
- The OpenAI adapter now advertises image/file input capability when
  `provider-openai` is enabled; that feature also enables its private optional
  Base64 dependency.
- AI schema module version is now `0.15.0`. Attachment rows add nullable
  processing/cleanup deadlines, cleanup generation, retry count and next
  attempt metadata; lifecycle state fields are now privately filterable for
  bounded maintenance queries.
- `ModelInputBlock::Attachment` now requires exact verified `byte_count` and
  lowercase `sha256`. Provider request validation rejects malformed/oversized
  attachment blocks and accounts the full attachment bytes instead of only
  the opaque ID/MIME metadata.
- AI schema module `0.14.0` introduced attachment metadata supporting
  durable pending uploads with nullable object facts, hashed expiring one-time
  capabilities, expected size, scanner/policy versions, and redacted rejection
  state. Existing finalized attachment rows remain representable.
- The dependency universe now pins `graphql-orm-storage` 0.5.0 at its reviewed
  full Git revision with default backend features disabled.
- `AiProviderCallExecutor` can opt into durable live output with
  `with_live_delta_sink`. Visible batches are bounded to no weaker than 50 ms
  or 4 KiB and are committed before a subscription wakeup. The default remains
  no provisional event persistence.
- AI schema module `0.13.0` introduced the persistent meaning of the
  protected `provider_live_delta` session-event type. Entity shape and public
  GraphQL SDL are unchanged.
- `AiReadOnlyAgentCoordinator::new` now requires both an
  `AiAgentCheckpointWriter` and `AiAgentCheckpointAdopter`. Accepted provider
  results are checkpointed before tool/output consumption, and a completed
  tool batch is checkpointed before the next continuation plan. Exact adopted
  batches are consumed before the following provider call. Any checkpoint or
  adoption ambiguity closes the run for recovery.
- AI schema module `0.11.0` added nullable,
  private `protected_state`. Existing final-output checkpoints remain valid
  with no protected state, while older active runs gain no inferred resume
  authority.
- AI schema module `0.12.0` introduced the persistent semantics of
  checkpoint adoption eligibility, cross-generation checkpoint retention, and
  one-shot pre-provider consumption. The entity shape is unchanged.
- `GraphqlRequestContextFactory::build` now receives the complete validated
  `ToolGraphqlRequest` instead of only `GraphqlInvocationContext`, allowing a
  remote issuer to bind delegated authority to the exact server-authored
  operation, canonical variables, projection, disclosure, and audit context.
- `AiRuntime::execute_tool` now rejects every approval-required descriptor.
  One-shot supervised mutations use `execute_approved_tool`, which recomputes
  current host tool policy and compares its version and authorization-state
  digest before building the normal resolver request context.
- The supervised-tool slice introduced AI schema module `0.10.0`. Existing
  tool-call history keeps nullable provider/audit fields; a waiting
  pre-`0.10.0` consequential row cannot be resumed and fails closed for
  reconciliation. The current module is `0.19.0`.
- Approval principal freshness is sampled after asynchronous rehydration,
  avoiding false future-timestamp rejection with sub-second system clocks.

- `AiProviderCallPlan::new_with_tools` now accepts initial turns only and
  rejects pre-populated provider continuation/tool-result input. Exact later
  turns must consume `AiAgentContinuation` through
  `new_continuation_with_tools`.
- `AiRunRecoveryReport` now reports safely finalized output checkpoints in its
  `completed` counter. That checkpoint slice introduced schema module `0.9.0`;
  the current module is `0.19.0`.
- `AiRunRecoveryReport` adds `checkpoint_requeued`. Expired `Running` attempts
  requeue only an exact hash-bound, committed, complete tool-batch checkpoint;
  provider-turn, partial, malformed, consumed, or exhausted adoption attempts
  remain closed as `RecoveryRequired`.

- Multi-repository development now uses one owning agent per repository.
  `graphql-orm-ai` agents treat sibling worktrees as read-only, stage ignored
  handoff prompts for upstream owners, and repin only reviewed final upstream
  commits in dependency order.
- Public Git builds now pin the final `graphql-orm` 0.9.0 merge commit and
  `agql-auth` 0.10.0 annotated-tag target instead of requiring an adjacent
  local sibling checkout or an open-PR revision. CI checks out the same exact
  revisions for baseline compatibility verification. The ORM update supplies
  the generated, database-enforced append-only retention transaction used only
  by the trusted checkpoint worker.
- Crate version is now `0.2.0` because the public budget reconciliation and
  proof-serialization changes are pre-1.0 breaking API changes.
- AI schema module version is now `0.8.0`. In addition to the `0.7.0` tool-call
  changes, proposal rows now persist validated item counts and proposal/
  approval records have deterministic service-owned IDs and stable keyset
  windows required by their authenticated lifecycle services.
- Budget policies/counters now cover
  tool and image units, counters have stable period keys and a unique policy/
  period boundary, and reservations have principal-kind/idempotency uniqueness
  plus complete actual-usage fields.
- Run attempts now receive a separate append-only outcome fact instead of
  relying on mutation of append-only claim history. Egress event IDs are the
  exact policy decision IDs so audit/proof correlation is lossless.
- `AiBudgetService::reconcile` now returns an
  `AiBudgetReconciliationResult`, and `AiError::BudgetDenied` distinguishes
  exhausted capacity from authorization or persistence failures.
- `AiBudgetReservation` and reconciliation results no longer implement Serde
  deserialization; callers obtain validated reservations from a budget service.
- `ProviderRequestContext` now requires an exact `AuthorizedBudgetReservation`
  in addition to egress proofs.
- `AuthenticatedToolBridge` now requires an immutable logical target registry;
  request-context factories receive the validated target, and runtime builders
  require an `AiToolAuthorizationPolicy`.
- `AiRuntime::execute_tool` now requires a registered tool ID and returns an
  `AiToolExecutionResult` only after current policy, resolver, byte/list limit,
  and static disclosure checks succeed.
- `ModelRequest` now has an explicit `continuation` field and its input enum has
  a `ToolResult` variant. Tool results and continuations must occur together.
- `AiProviderCallPlan::new` remains tool-free. The new `new_with_tools` accepts
  only exact explicitly enabled read-only application queries, while
  `new_continuation_with_tools` installs matched result blocks and their exact
  manifests as one unforgeable continuation unit.
- `OrmAiProviderOutputService` rejects a provider turn that still has pending
  custom tool calls instead of prematurely finalizing it as assistant output.
- `AiProposalOutcomeRecorder::record_applied_outcome` now requires the current
  authenticated principal so the ORM service can freshly rehydrate and
  authorize post-mutation linkage. `AiProposalCatalog::descriptor` exposes
  read-only registered metadata and registration now rejects unbounded limits.
- Non-internal tool catalog registration now requires an exact GraphQL
  operation contract and static disclosure schema.
- The opt-in OpenAI smoke-test key file now rejects labels, wrapped values, and
  internal whitespace instead of sending an ambiguous bearer credential.

### Security

- Attachment contents are never resolved from a model-visible storage
  reference. Exact budget and audited egress proofs precede reopening; resolved
  bytes remain redacted from `Debug`, are rebound to request metadata, and are
  accepted by provider context only with complete one-to-one request coverage.
  A missing resolver, changed row/object, owner mismatch, changed checksum, or
  lost authorization releases an unstarted reservation and prevents transport.
- Expired/interrupted attachment cleanup never lists arbitrary storage
  prefixes, reads content, or trusts a stale row. Every candidate is reloaded
  and CAS-claimed; ambiguous deletion retains opaque references and moves to
  bounded backoff, while expired leases are safely reclaimable.
- Every image/file attachment capability proof must contain the exact canonical
  versioned user-provided source reference returned by
  `ModelInputBlock::attachment_egress_reference`. It binds ID, byte count,
  detected MIME and SHA-256; swapping any fact or reusing a broader capability
  manifest is rejected before provider transport.
- Attachment filenames are display-only sanitized metadata and never storage
  paths. Ticket plaintext is returned once, redacted from `Debug`, never
  serialized by Rust APIs, stored only as SHA-256, compared in constant time,
  and insufficient without the current authenticated owner. Scanner or policy
  failure never releases bytes; linked transcript attachments cannot be
  removed through the unlinked-upload mutation.
- Durable live output never receives raw provider frames, tool arguments,
  structured tool events, or hidden reasoning. Every batch is reauthorized and
  protected before a serializable transaction validates the exact active run
  fence and uncertain budget reservation. A sink failure after transport keeps
  provider usage uncertain and must not trigger replay. Provisional events are
  historical progress, not proof of final assistant completion.
- Durable coordinator checkpoints rehydrate the principal and re-resolve an
  unchanged ready protection policy around asynchronous protection. Payloads
  bind the exact attempt/generation, provider result, loop counts, scope,
  result route, completed tool outputs/manifests, and continuation. They are
  persistence proofs only. Only a complete read-only tool batch can become an
  adoption proof, after fresh reopening and durable-record validation; provider
  turns and partial batches remain non-replayable.
- Remote GraphQL execution now rejects local/unregistered targets, stale or
  expired principals, expired delegated authority, changed documents or
  canonical variables, changed operation/projection/disclosure/audit bindings,
  contexts from another adapter, and recursive AI/introspection operations
  before private transport. Incoming bearer tokens and target URLs are not
  accepted by the adapter contract.
- Approval-required descriptors can no longer use the ordinary unapproved
  runtime execution entry point. A consumed proof must match the complete
  rebuilt binding, and fresh policy version/state must still match before the
  resolver is invoked.
- Supervised execution verifies the exact provider turn has a committed,
  reconciled budget reservation before consuming approval. Any resolver
  timeout or post-side-effect persistence/authorization ambiguity terminally
  closes the run as `RecoveryRequired` and is never automatically replayed.

- Tool registration rejects current AI control-plane and GraphQL introspection
  roots, including casing variants, before policy enablement.
- Provider model/output swaps invalidate budget proofs before transport.
- Budget reservation fails closed for stale principal resolutions, tenant
  mismatch, stale/expired run fences, absent policies, invalid counters, and
  partial multi-policy capacity. Uncertain external calls cannot be released by
  the ordinary worker reconciliation path.
- Budget reservation now verifies the active persisted session owner, tenant,
  and exact scope in the same transaction as the run fence and counters.
- A failed egress audit write prevents provider transport and releases only a
  reservation still proven unstarted. An incomplete/erroring provider stream
  retains uncertain budget capacity and is never silently retried.
- Every worker child/terminal write validates run, attempt, generation, owner,
  expiry, state, and row version; pre-provider lease expiry may requeue while
  post-start expiry becomes `RecoveryRequired`.
- Approval changes to resource, policy, schema, document, projection, actor,
  preview, or authorization-state bindings invalidate the grant.
- OpenAI HTTP 401 responses map to the redacted `CredentialUnavailable`
  category instead of a generic provider rejection.
- OpenAI retained-response mode now requires every exact transfer manifest to
  declare `provider_response` retention. The secure default remains
  `store_responses = false`; stateful tool continuation fails closed under that
  default until stateless encrypted continuation is implemented.
- Consequential, proposal, mutation, subscription, approval-required, and
  non-idempotent descriptors cannot enter the implemented read-only loop.
- Proposal acceptance changes only AI-owned staged state and never executes an
  application mutation. Approval consumption proves intent once but still
  requires fresh ordinary resolver authorization and current resource-version
  enforcement before any consequential side effect.

## 0.1.0

Initial release is not yet published. Everything above remains unreleased
until the production gates in `docs/implementation-status.md` are satisfied.
