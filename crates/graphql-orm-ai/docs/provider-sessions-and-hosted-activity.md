---
title: "Provider Sessions, Hosted Search, and Visible Activity"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-12
review_by: 2027-02-11
supersedes: []
---

# Provider Sessions, Hosted Search, and Visible Activity

This guide defines four related but independently enabled contracts:

- an exact run-scoped local app-server process;
- provider-generated visible reasoning summaries;
- provider-hosted web search with authoritative citations; and
- a protected durable provider-thread cursor.

None is application authority. Every model call still needs current-principal
rehydration, current rules, an atomic budget reservation, exact egress
decisions, a registered provider profile, and the current run fence. Every
application tool remains an exact coordinator-owned descriptor and GraphQL
operation whose resolver makes the final authorization decision.

## Capability matrix

| Contract | Default | Durable provider state | Application tools |
| --- | --- | --- | --- |
| JSONL `local-harness` | disabled | none | exact stateless replay supported |
| Codex app-server v2 | disabled | run process plus optional protected thread cursor | default-off dynamic tools and independently default-off native web search |
| Native OpenAI hosted search | absent from each request | Responses continuation only when selected | mixed retained continuation supported |
| Visible reasoning summary | disabled | protected activity/final blocks | authority-neutral |
| Reasoning effort | provider/registration default | exact request, budget, checkpoint, and retained-session fingerprint | authority-neutral |
| `AiProviderSessionService` | not constructed | protected opaque cursor | authority-neutral |

The Codex app-server adapter and durable provider-session service are not
automatically coupled. A process may be warm without a retained provider
thread, and a retained thread may exist while no process is running.

## Closed reasoning-effort negotiation

`ModelReasoningEffort` has seven values. `Unspecified` preserves the active
provider or registration default by omitting the wire override. The six
explicit values are `None`, `Low`, `Medium`, `High`, `XHigh`, and `Max`.
Unknown serialized values fail closed, and explicit `None` is never treated as
`Unspecified`.

The crate has no universal model-to-effort catalogue. A deployment creates one
`ModelReasoningEffortProfile` per exact reviewed model, including the supported
explicit set and its default. Native OpenAI accepts a collection through
`OpenAiProviderConfig::with_reasoning_effort_profiles`; a Codex registration
accepts only the profile for its exact logical model through
`with_reasoning_effort_profile`. `AiRuntime::provider_capabilities` and
`ProviderCapabilities::reasoning_effort_profile` are the server-owned source
for a settings UI. Browser input still has to deserialize into the closed enum
and be present in `profile.supported()`.

For currently reviewed GPT-5.6 registrations, the official
[GPT-5.6 guide](https://developers.openai.com/api/docs/guides/latest-model)
supports this deployment matrix:

| Exact model | Explicit admitted values | Reviewed default |
| --- | --- | --- |
| `gpt-5.6-sol` | `none`, `low`, `medium`, `high`, `xhigh`, `max` | `medium` |
| `gpt-5.6-terra` | `none`, `low`, `medium`, `high`, `xhigh`, `max` | `medium` |
| `gpt-5.6-luna` | `none`, `low`, `medium`, `high`, `xhigh`, `max` | `medium` |

This table is registration input for that reviewed deployment, not a library
assumption. A future provider/model profile may declare a strict subset or a
different default without widening the enum.

The native adapter writes an explicit selection to `reasoning.effort` and
omits the entire effort member for `Unspecified`. It composes independently
with the visible `reasoning.summary` request. Effort never requests or exposes
hidden chain-of-thought.

Codex CLI 0.147.0 generated `v2/TurnStartParams.json` places the optional
non-empty string at `turn/start.params.effort` and describes the override as
applying to the current and subsequent turns. The strict actor narrows that
open schema string to `ModelReasoningEffort` and authors the field name itself.
It does not accept a JSON value or caller-supplied protocol key. The ignored
`generated_codex_0147_schema_places_effort_only_on_turn_start` test regenerates
and checks the schema, while the environment-gated retained live lane sends
the exact effort on the newly bound first turn and the later resumed turn.

Because the app-server value affects subsequent turns, Codex effort is frozen
into the provider-session fingerprint:

```rust
let registration = AiCodexAppServerRegistration::new(
    provider_profile_id,
    logical_model,
    executable_sha256,
    executable_version,
    sandbox_profile,
    AI_CODEX_APP_SERVER_PROTOCOL_V2,
)?
.with_reasoning_effort_profile(profile)?;

let fingerprint = registration.provider_session_fingerprint(selected_effort)?;
```

Use `fingerprint`, not `registration.identity()`, in
`AiProviderSessionDescriptor`. Every initial or continuation
`ModelRequest` and matching `AiBudgetReservationRequest` carries
`selected_effort`. A changed setting cannot resume the cursor: clean up and
confirm exact absence, issue the ordinary rebind, create a new empty thread,
and bind the new effort fingerprint. Cleanup deliberately does not reuse this
mutable execution fingerprint as its namespace. After the durable service
authenticates the protected cursor against the complete stored descriptor, the
deletion adapter admits only the same local provider family, provider profile
ID, and versioned cursor kind. Model, executable, sandbox, bootstrap, tool,
reasoning, registration-fingerprint, and wire-profile changes therefore cannot
strand an older resource, while every create, resume, and turn remains fenced
by their exact current values. A host must preserve one provider profile ID for
one provider state store and drain sessions before moving or renaming it.

A retained capability-delivery descriptor persists the complete
`AiProviderCapabilitySessionBinding::fingerprint()` instead of that raw value.
Install the exact binding object on the Codex registration before constructing
the provider and cleanup adapter:

```rust
let raw_registration =
    registration.provider_session_fingerprint(selected_effort)?;
let binding = AiProviderCapabilitySessionBinding::new(
    delivery_mode,
    capability_index_set_fingerprint,
    static_bootstrap_tool_fingerprints,
    provider_projection_version,
    logical_model,
    selected_effort,
    raw_registration,
)?;
let registration = registration
    .with_capability_session_binding(binding.clone())?;
let descriptor = AiProviderSessionDescriptor::new_with_capability_binding(
    ProviderKind::LocalHarness,
    registration.provider_profile_id(),
    registration.protocol_version(),
    policy_fingerprint,
    &binding,
)?;
```

Admission validates the model, effort, delivery mode, and embedded raw
registration identity; it never accepts a bare final fingerprint. The overlay
does not change `registration.identity()` because the binding already embeds
that value. Applying an identity-bearing registration builder afterward clears
all prior capability admissions, so hosts install the binding last. The same
exact admission fences empty-thread creation, retained turns, failed-bind
discard, and detached cleanup. Frozen `EagerExact`, `ProviderDeferred`, and
`FixedBroker` bindings are representable; `ClientDeferred` cannot freeze later
definition installation into one Codex thread and remains rejected.

For stateless operation the scope is one ephemeral Codex thread: the actor
retains the selected effort through `thread/start` and its `turn/start`, then
clears it only after the terminal turn notification. A later ephemeral thread
may select another profile-admitted effort. The provider-call plan, budget
proof, and continuation checkpoint still require one exact value across every
retry or bounded replay of the same logical turn.

## Exact run-scoped app-server

Enable `provider-codex-app-server` to use the strict adapter. The
host supplies:

1. `AiCodexAppServerRegistration`, binding the logical profile/model,
   executable digest/version, sandbox profile, and exact protocol version;
2. `AiCodexAppServerRunLimits`, including global, per-owner, per-run turn, and
   startup/turn/interrupt/shutdown ceilings;
3. an `AiCodexAppServerRunProcessFactory`; and
4. `AiCodexAppServerRunPool` and `AiCodexAppServerProvider`.

The wire contract follows the official
[Codex app-server protocol](https://developers.openai.com/codex/app-server).
Dynamic tools remain explicitly experimental there: the client opts into
`experimentalApi`, installs reviewed definitions on `thread/start`, and admits
only the documented `item/started` → `item/tool/call` → client response →
`item/completed` sequence for the exact active thread and turn.

The factory is a trusted deployment boundary. It must execute the verified
image directly, never through a shell or path search; clear inherited
environment and credentials; use an empty isolated working directory; deny
unreviewed network, filesystem, child-process, socket, and credential access;
and return `AiCodexAppServerLaunchedProcess` with an idempotent synchronous
process-tree kill callback. The wrapper invokes that callback on final drop,
including an abandoned stream or failed graceful shutdown.

Dynamic tools require a separate closed launch profile. Bind the reviewed
model-catalogue mode and profile into the registration:

```rust
let launch_profile = AiCodexAppServerLaunchProfile::experimental_dynamic_tools_only_v1(
    AiCodexAppServerModelToolMode::Direct,
)?;
let bootstrap = AiCodexAppServerBootstrapInstructions::from_static(&[
    "Use a registered application tool whenever current facts are needed to answer the request.",
])?;
let registration = AiCodexAppServerRegistration::new(
    "local-dynamic-tools",
    "reviewed-direct-tool-model",
    executable_sha256,
    executable_version,
    "isolated-no-native-tools",
    AI_CODEX_APP_SERVER_PROTOCOL_V2,
)?
.with_launch_profile(launch_profile)
.with_bootstrap_instructions(bootstrap);
```

The factory returns true from `supports_launch_profile` only when it launches
that profile with `registration.launch_profile().codex_arguments()` unchanged,
an environment cleared of unrelated credentials, a private configuration home
containing no project config or MCP servers, an empty working directory, and
the registered operating-system sandbox. The actor additionally sends empty
thread/turn environments and a closed thread config that disables shell,
unified execution, Code Mode, utility tools, connectors, plugins,
collaboration, images, browser/computer use, and, by default, hosted search.
This is defense in depth: the process sandbox remains authoritative if a
provider version ignores a feature toggle.

The always-present process-level exception is measured on Codex 0.148.0: adding
`--disable code_mode_host` to this otherwise identical profile made a retained
GPT-5.6 Luna turn complete without issuing its offered tool, while omitting
that one argument produced the direct `dynamicToolCall` / `item/tool/call`.
`codex_arguments()` therefore omits only that disable. The actor still sends
`features.code_mode_host=false`, `features.code_mode=false`, and
`features.code_mode_only=false` per thread; shell, file, MCP, browser, and every
other execution-capable native item remain unavailable and are rejected by the protocol actor if
emitted. A registration may separately opt into only native web search as
described below. Re-run the direct-tool readiness probe and negative native-
item suite before adopting another Codex version.

Only a reviewed `Direct` model-tool declaration can construct this profile.
Codex models declared `CodeMode` or `CodeModeOnly` are rejected rather than
silently losing dynamic tools or requiring a native Code Mode host. Such a
registration may still use the strict text-only profile. When the factory does
not attest the dynamic profile, provider capabilities report
`custom_tools = false` and no dynamic process starts.

The crate-owned protocol actor deliberately has no generic JSON-RPC send
method. Initialization always negotiates one fixed opt-out profile for thread
status/settings/cleared-goal, MCP-startup, and account-rate-limit notifications
that this adapter neither consumes nor exposes. Stable and experimental
initialization use the same profile; only the dynamic-tool path additionally
sets `experimentalApi: true`. An opted-out method remains rejected if the
server sends it anyway. The actor admits only initialization, exact thread
start/resume/delete, turn start/interruption, correlated responses, the closed
visible-event allowlist, and—only for an experimental registration—the exact
documented `item/tool/call` server request. Commands, shell, files, patches,
MCP, collaboration, images, browser control, raw reasoning, and arbitrary
methods remain forbidden. Native web-search items are admitted only for an
enabled profile and exact request configuration.

Codex 0.156.1 additionally emits a `sleep` display item for interruptible
`clock.sleep`. The actor accepts exactly `id`, `type: sleep`, and unsigned
`durationMs`, positive lifecycle timestamps, and the active thread/turn. Matching
completion must retain item identity; duration remains metadata. Shared frame-size and
item-count ceilings apply; successful turn settlement rejects unfinished sleeps.
Interrupted/failed turns may retire an outstanding sleep. Duration is metadata
only: no host wait is scheduled and the absolute provider turn deadline is never
renewed. Existing adapters can ignore these validated item notifications. Native
approval candidates still require successful provider settlement and the existing
durable checkpoint before publication; this compatibility does not grant any
consequential call, endpoint, command, file, or approval authority.

Codex 0.166.0 adds nested `item.startedAtMs` and `item.completedAtMs` to every thread
item; its generated schema does not list them, so the schema is not the contract here.
Measured on real turns: `userMessage`, `agentMessage`, `reasoning`, `dynamicToolCall`,
`webSearch` and `sleep` all carry them on 0.166.0, and none does on 0.165.0. The
`reasoning`, `dynamicToolCall`, `webSearch` and `sleep` allow-lists admit them under one
rule: both absent, or on `item/started` a positive integer `startedAtMs` with
`completedAtMs` null or absent, or on `item/completed` both positive integers with
completion no earlier than start and `startedAtMs` equal to the value the start reported.
Values are at most 2^53 - 1. They are display metadata: no deadline, budget or authority
reads them. `userMessage` and `agentMessage` items have no key allow-list, because their
adapters read named fields only, so those two admit the keys without typing them.

The same real turns showed `turn/moderationMetadata` and `thread/readState/changed` on
0.165.0 and 0.166.0. Both are in the negotiated opt-out list, not the allowed-method list:
the peer stops sending them, and a frame that arrives anyway is still rejected. Turn
settlement remains `turn/completed`.

To repeat this check against a Codex version, run a real read-only turn through the strict
actor. The home must be disposable and hold only `auth.json`; set the scenario to
`reasoning`, `dynamic`, `web_search` or `sleep`:

```bash
GRAPHQL_ORM_AI_CODEX_LIVE_BIN=/absolute/path/to/codex \
GRAPHQL_ORM_AI_CODEX_LIVE_HOME=/absolute/path/to/disposable/home \
GRAPHQL_ORM_AI_CODEX_LIVE_MODEL=<model> \
GRAPHQL_ORM_AI_CODEX_LIVE_SCENARIO=reasoning \
cargo test -p graphql-orm-ai --features provider-codex-app-server --lib -- --ignored --exact \
  providers::codex_app_server::tests_live::live_codex_turn_reaches_authoritative_completion_through_strict_actor
```

The generated 0.148.0 server-notification union makes the outer `emittedAtMs`
metadata optional for every method. The actor accepts an omitted field but
requires any supplied value to be a positive signed integer. This changes no
method-specific contract: required fields and inner lifecycle timestamps,
active thread/turn/item correlation, content bounds, and the closed method
allowlist remain mandatory.

Codex may emit the documented generic `warning` while a turn is open or while
the sole thread-start RPC awaits its response/started notification. Before the
new thread is bound only an unthreaded warning is admitted. Afterwards the
optional thread ID must match the active thread, and the message must be
bounded, non-empty, and control-free. The actor limits each turn to eight
warnings and 16 KiB total text, discards every field, and returns only
`AiCodexAppServerInbound::RuntimeWarning`. Hosts treat that variant as a
non-fatal control event; they never log or forward the warning text. Warnings
outside those correlated windows and malformed, mismatched, late, or flooding warnings
remain rejected.

Every turn explicitly requests `summary: "none"`. Codex may still report an
empty reasoning item lifecycle. The actor accepts only an exact paired item
whose `content` and `summary` arrays remain empty, discards its identifier and
timestamp, and returns `ReasoningLifecycle`. It rejects non-empty reasoning or
summary content and all reasoning deltas, so this control event is neither a
reasoning summary nor hidden chain-of-thought.

The closed default accepts an initial `StatelessReplay` request containing
only bounded trusted instructions and text; each call gets a fresh ephemeral
thread while the exact run process may be reused. A retained turn instead uses
`ModelContinuationMode::ProviderRetained`, an exact
`AiProviderSessionTurnPlan`, and a configured `AiProviderSessionService`.
Creation sends only the immutable model, optional compile-time static
`AiCodexAppServerBootstrapInstructions`, and reviewed dynamic-tool definitions
to an empty persistent thread. It sends no user input, request-local
instruction, route context, secret, or resolver result until the opaque cursor
is durably protected and claimed. The bootstrap fingerprint is part of the
registration identity, and retained requests must leave
`ModelRequest::instructions` empty or copy the exact frozen bootstrap blocks.
Any other request-local instruction is rejected. First activation and every
resume prove the same bootstrap, cursor, owner/session/scope/profile/model/
executable/protocol/policy/transcript/run fence before business input can
start.

The first turn after empty-thread create consumes a crate-owned NewlyBoundEmpty
activation and starts on that exact process. If that activation check fails,
`ProviderError::NewlyBoundTurnRejected` names only the closed phase
(opened-session, registration, cursor, bootstrap, frozen definitions, or
missing process). Coordinator hosts can also receive that phase from
`AiProviderFailureDiagnosticSink::record_newly_bound_turn_rejection`. Those
codes are content-free and do not authorize a fresh-thread fallback.

One protocol actor may perform sequential lifecycle cycles on its retained
process. Each typed `thread/start` or `thread/resume` begins a private
observation phase. New thread creation requires exactly one correlated
response and one matching `thread/started` notification in either order.
Retained resume uses that same pair when both frames are delivered. Codex
0.147.0 may instead deliver one cumulative `thread/tokenUsage/updated`
snapshot around the correlated response. The actor validates its complete
nonnegative generated shape and exact thread correlation, discards all token
values, and permits that content-free snapshot to close only the typed resume
phase once its response is also present. The snapshot is not charged to the
new run and cannot complete initial creation. The next resume and `turn/start`
remain closed until the applicable phase is complete. There is no public state
reset, and the retained model and dynamic-tool definitions cannot change
between creation, resume, or later terminal turns.

Deletion completes from the exact empty successful `thread/delete` response.
It never depends on or admits `thread/status/changed`; the fixed initialization
profile suppresses that notification for the connection.

Experimental dynamic tools require a registration using
`AiCodexAppServerLaunchProfile::experimental_dynamic_tools_only_v1`, a process
factory that attests that exact profile, and
`AiReadOnlyAgentTurnPlan::new_experimental_dynamic_tools`. The provider process
receives no application credential or resolver transport. An exact
`item/tool/call` is schema/fingerprint matched to the current `ModelRequest`,
then the coordinator rechecks cancellation, current rules, run budget, and the
ordinary registered read-only GraphQL tool boundary. Only the already
disclosure- and egress-approved result is returned to app-server. Unknown,
duplicate, stale, over-limit, changed-policy, or incomplete calls poison the
turn and make a retained cursor cleanup-only.

A retained dynamic-tool turn may also carry provider built-ins that already
passed the ordinary provider-call contract. Coexistence itself grants nothing:
each built-in still requires exact provider capability and resolved-rule
permission, its own authorized egress transfer, a request call ceiling, atomic
budget capacity, and authoritative start/completion accounting. The initial
dynamic-tool boundary continues to reject attachments, tool-result input,
reasoning summaries, output schemas, and continuations.

Owning subgraphs compile generated or custom profiles into a canonical
manifest and register it in `AiToolCatalog`. Build the provider definition with
`AiToolCatalog::read_only_model_definition`; do not copy the description,
argument schema, stable ID, or descriptor fingerprint into host code. Codex
0.147.0 accepts a smaller JSON Schema subset than the canonical profile
contract. The adapter therefore performs one closed deterministic projection:
it removes only unsupported schema meta/constraint keywords, carries scalar
bounds into the provider-visible property description, treats an omitted
object `required` keyword as the JSON Schema empty set and emits
`"required": []`, and fingerprints the projection together with the exact
canonical descriptor. The unmodified canonical schema remains authoritative
when a dynamic call is admitted and again at coordinator execution, so
projection cannot weaken the accepted argument range. Malformed `required`
arrays, unknown keywords, and objects that are not `additionalProperties:
false` still fail closed.

JSON-RPC request identifier zero is valid and is used by Codex 0.147.0 for its
first server-initiated dynamic call. The actor correlates it in the same
private pending-request map as every other unsigned identifier; accepting zero
does not weaken method, lifecycle, schema, tool, owner, run, or cursor checks.

Coordinator cancellation and terminal paths call `interrupt_run` and
`close_run` through `AiRuntime`. The process binding includes a non-exported
owner fingerprint for admission only; it grants no provider or application
authority. A changed attempt, lease generation, registration, profile, model,
or owner cannot reuse an entry.

## Visible reasoning summaries

`ModelReasoningSummaryRequest::Disabled` is the closed default. A host may use
`Auto { maximum_bytes }` only after the selected provider advertises
`ProviderCapabilities::visible_reasoning_summaries`; it should select
`Disabled` when the capability is absent so an otherwise valid run continues
without a summary. Current hierarchical rules must independently permit
`AiRuleProviderCapability::VisibleReasoningSummaries`.

The value means a provider-generated summary intended for presentation. It is
not raw chain-of-thought and must never be described as such. An adapter that
cannot distinguish the two must reject the request. Native OpenAI Responses
maps the request to `reasoning.summary = "auto"` and rejects unsolicited or
over-bound summary deltas.

Summary deltas enter `AiProviderActivityPayload::ReasoningSummary`, are
content-protected before durable replay, and are also retained as distinct
protected final provider blocks. Already committed partial summary activity
may remain when cancellation or failure wins; the durable terminal run state
defines it as incomplete. No summary text belongs in logs, telemetry, URLs,
error strings, or unprotected lifecycle records.

## Hosted web search

Web search is enabled only by adding `ModelBuiltinTool::WebSearch` to a
server-authored request. Its domain policy is explicit:

- `ModelWebSearchDomainPolicy::PublicWeb`;
- `allowed_domains(...)`; or
- `blocked_domains(...)`.

Allow/block constructors require one to one hundred canonical domains and
reject schemes, wildcards, duplicates, controls, and malformed labels. An
empty collection never means public search. The model cannot select the mode,
raise `maximum_builtin_tool_calls`, add headers/cookies/credentials, or turn a
search result into arbitrary URL-fetch authority.

Every request needs a distinct `WebSearch` egress manifest and current rule
capability. `maximum_builtin_tool_calls` is checked against deployment limits
and reserved pricing before transport. Hierarchical rules add the independent
cumulative `maximum_web_search_calls` ceiling. The coordinator carries actual
completed search usage across protected checkpoints, so a continuation cannot
reset it. Provider start without completion is not billable completion
evidence and leaves uncertain transport to the existing recovery path.

The Codex app-server profile is independently default-off through
`with_web_search(false)`. Setting it to `true` changes the immutable
registration identity and removes only the process-level
`--disable standalone_web_search`; the closed per-thread configuration still
turns search on only when the current `ModelRequest` contains the authorized
built-in. `PublicWeb` and `AllowedDomains` are supported. Allowed domains are
sent as `tools.web_search.allowed_domains` and every returned HTTPS result is
checked again against the same exact domain/subdomain policy. `BlockedDomains`
fails as unsupported because the reviewed app-server configuration has no
native exclusion list.

Codex reports each native operation as a correlated `webSearch` item start and
completion. The strict actor exposes a typed call ID, action, query, and
bounded result records containing domain, HTTPS URL, title, snippet, and
provider reference. This gives a process implementation exact lifecycle
counts, completed-call pricing evidence, and observed-domain audit data. The
actor rejects starts beyond `maximum_builtin_tool_calls`; because app-server
does not accept that ceiling on the wire, an over-limit native operation may
have begun before its start notification reaches the host.

Native results are provider-hosted: they enter model context before the
completion event reaches the consumer. Result validation and downstream
classification are therefore post-result audit, not pre-context mediation.
The request's WebSearch egress proof still governs whether the capability is
offered at all, and surfaced result metadata is provider-authored rather than
source-trust evidence.

Native OpenAI Responses can offer hosted search and reviewed application tools
in the same `ProviderRetained` request. Application calls still return to the
coordinator, which rehydrates the principal, reapplies tool policy, issues
narrow delegated authority, executes the exact registered GraphQL operation,
and sends only disclosure-approved output in the next retained continuation.
The existing prohibition on mixing built-ins with application tools in
`StatelessReplay` remains intentional.

`ProviderCitation` accepts only bounded HTTPS source metadata tied to an exact
provider output item, output/content index, and non-empty text span. Streaming
and background normalization use the same validation. Citation URLs are
display metadata, not safe-navigation or source-trust proof. Assistant
Markdown links never become authoritative citations.

## Ordered durable activity

For new integrations, install `OrmAiLiveDeltaService` through
`AiProviderCallExecutor::with_provider_activity_sink`. This mode supersedes
the legacy text-only sink for the executor and writes protected
`provider_activity` events to both the session stream and owner inbox.

`AiProviderActivityCoalescer` batches visible UTF-8 text and summary deltas but
flushes them before every structured event. It then records, in exact provider
order:

- visible text;
- visible reasoning summary;
- hosted-tool started;
- validated citation; and
- hosted-tool completed.

The session stream supplies the authoritative cross-turn sequence. Hosted
activity contains no arguments or result body. Application-tool start and
completion continue to use their separate fenced lifecycle events. Provider
activity persistence rechecks the current principal, owner, scope, content
policy, budget reservation, and exact run lease around protection and commit.
Failure after transport leaves usage uncertain and must not trigger replay.

Legacy `provider_live_delta` rows remain readable. Retention may remove expired
provisional activity without reusing sequence numbers; reconnect across a gap
returns the existing reset-required signal.

## Durable provider-thread binding

`OrmAiProviderSessionService` owns one private binding row per AI session. It
stores a content-protected opaque cursor plus:

- durable owner identity, tenant and scope, plus the latest freshly authorized
  run principal reference;
- provider kind/profile/model;
- executable or adapter registration fingerprint and protocol version;
- host policy fingerprint;
- exact transcript fingerprint and durable message watermark;
- run/attempt/lease and binding claim generations; and
- idle, absolute, provider, cleanup, and retry state.

`AiProviderCallExecutor::execute_with_provider_session` and the coordinator
enforce this creation order:

1. create an empty provider thread and retain a provider-side deletion guard;
2. use the host-planned immutable `AiProviderSessionDescriptor` and canonical
   transcript-prefix fingerprint;
3. call `bind_for_run` under the current run lease;
4. call `open_for_run`, preserve the crate-owned newly-bound activation, and
   consume it once on the exact process/cursor that created the empty thread;
5. start the first `turn/start` directly on that already-loaded thread without
   issuing `thread/resume`, then send business content; and
6. after protected assistant output, its matching
   `assistant_output_persisted` checkpoint, and canonical `Completed` run state
   commit, call `commit_turn` with the new authoritative
   watermark/fingerprint. If this retention-only update fails, quarantine the
   cursor without changing the already-completed user answer.

Later-run resume uses `claim_for_run` and then `open_for_run`. Both require the exact
descriptor and transcript evidence, current principal/session/scope access,
and current run fence. After those proofs, `claim_for_run` atomically rotates
the stored safe principal reference to the current run reference while keeping
the stable owner and exact scope unchanged. A credential or login-session
refresh for that same authorized owner therefore does not reset provider
context. Revocation, a different owner or scope, or any stale fence fails
before the row becomes claimed. Its provider adapter performs the strict
`thread/resume` response/notification lifecycle before `turn/start`; it cannot
reuse the one-shot newly-bound activation. A crash, cancellation, protocol error, ambiguous
provider state, output-persistence failure, policy/profile/model/executable
drift, or rejected cursor calls `require_cleanup`; v1 never guesses provider
state or advances a watermark from incomplete evidence. The one refusal that
calls `release_unused_claim` instead is an adapter's typed statement that it
[did not use the stored session](local-harness.md#refusals-that-keep-a-retained-session).

Every mutating path constructs its private claim proof and appends any required
redacted audit inside the same state-machine transaction. A construction or
audit failure rolls the mutation back; it cannot commit a claimed or renewed
row that the caller has no exact proof to clean up.

`disposition_for_run` is the authoritative planning boundary. It reports
`New`, exact `Resume`, `Unavailable`, or `RebindAllowed`; hosts must not infer
eligibility from raw state fields. `RebindAllowed` is a crate-issued,
short-lived authorization available only after cleanup persisted exact
provider absence in a `Deleted` tombstone. `rebind_for_run` rehydrates current
authority and atomically compares the exact owner/session/scope, run/attempt/
lease fence, deleted row and cleanup generations, current server-authored
replacement descriptor, and host-authored canonical transcript fingerprint.
Exact provider absence severs the deleted generation from its historical
descriptor, so an approved provider, registration, model, protocol, policy, or
capability change cannot strand the durable application session. The current
descriptor is bound into the short-lived authorization and persisted with a
fresh cursor in the same row, so the unique session binding remains intact and
concurrent replacement has one winner. Cleared cursor material is never
reopened.

A managed cleanup loop performs:

1. `claim_cleanup(worker_id)`;
2. `open_for_cleanup` under the exact maintenance protection policy;
3. registered `AiProviderSessionDeletionService::delete_or_confirm_absent`;
4. `complete_cleanup` with the exact cursor-bound absence proof, which clears
   the cursor and retains a private absence-proven `Deleted` tombstone; or
5. `schedule_cleanup_retry` with a bounded safe reason and delay.

The ORM uses the larger of one minute and the caller's requested base delay,
doubles it per failed attempt, and caps it at `maximum_retry_delay`. `maximum_retries` allows that many retries after the initial attempt;
the next failure persists `CleanupExhausted`, clears scheduling and emits
`ai.provider_session.cleanup_exhausted` once. Expired cleanup leases also consume
the finite attempt budget. Exhaustion retains the protected cursor, remains
unavailable to runs and is never selected by automatic cleanup. Operators must
investigate rather than treating exhaustion as proof of deletion.

Codex cleanup now always confirms absence through a fresh bounded, content-discarding
state-index scan, including after a successful delete acknowledgement. Custom
process adapters must implement `AiCodexAppServerRunProcess::confirm_thread_absent`;
the default remains fail-closed. Both active and archived partitions must be
exhausted without the exact cursor before issuing an absence proof.

The scan admits a page's `readStates`, which Codex 0.165.0 and 0.166.0 send but their
generated schemas omit: an object of at most one page of objects keyed by thread ID. Only
the IDs are read, and an entry naming the target counts as present, never as absent.

To check rejected deletion against a real peer without sending a model turn, use
a disposable home and a synthetic thread already known absent from that home. It
never treats an error code alone as proof of absence:

```bash
GRAPHQL_ORM_AI_CODEX_LIVE_BIN=/absolute/path/to/codex \
GRAPHQL_ORM_AI_CODEX_LIVE_HOME=/absolute/path/to/disposable/home \
GRAPHQL_ORM_AI_CODEX_ABSENT_THREAD=synthetic-already-deleted-thread \
cargo test -p graphql-orm-ai --features provider-codex-app-server --lib -- --ignored --exact \
  providers::codex_app_server::tests_live::live_codex_cleanup_confirms_absence_after_rejected_delete
```

To check the whole cycle after a real turn, set `GRAPHQL_ORM_AI_CODEX_LIVE_CLEANUP=1` on the
live turn check. A thread that ran a turn must not scan as absent, an acknowledged delete
must then scan as absent, and a repeated delete must not disturb that. Passed on 0.166.0 and
0.165.0 with `gpt-6.1-sol`, along with the rejected-deletion check above.

An ordinary later run may replace only that exact absence-proven tombstone.
Expiry, process death, transport failure, cleanup backoff, and restore
quarantine remain unavailable. If creation of the replacement empty thread
succeeds but its rebind CAS loses, `AiProviderCallExecutor` invokes the exact
registered provider discard boundary and safely defers the run. No business
input or tool request crosses the provider boundary before the rebind commits.

### Parking across approval and subscription waits

A completed provider-retained tool-request turn may be parked while a durable
human approval or bounded replayable-subscription wait owns progress. This is
distinct from making the binding `Active`: no unrelated run can claim it, and
the cursor remains bound to its source run, attempt, lease generation and
binding claim generation.

The checkpoint owner creates `AiProviderSessionWaitParkRequest`; applications
cannot construct it. The opaque request binds the exact provider-session
claim, already-durable `provider_turn_persisted` checkpoint and hash, closed
approval/subscription wait identity, frozen descriptor and transcript prefix,
and a fingerprint of the complete provider-retained continuation. Alternate
provider-session stores may inspect only the bounded getters needed to enforce
those comparisons.

Parking uses a two-phase state graph:

1. `park_for_wait` performs the exact `Claimed -> ParkedWait` CAS while the
   source run lease is still current.
2. The owning wait transaction persists its wait row and parked coordinator
   checkpoint, transitions the run to `WaitingApproval` or
   `WaitingSubscription`, records the source attempt's nonterminal outcome,
   and clears the ordinary run lease.
3. `confirm_parked_wait` rehydrates the current owner and confirms that exact
   graph. A cleanup worker may idempotently perform the same confirmation after
   a crash between steps 2 and 3; it cannot confirm a partial or substituted
   graph.
4. The ordinary run queue later creates a fresh fence. Only after the exact
   approval or subscription adoption has been claimed and consumed once does
   `reclaim_after_wait` perform `ParkedWait -> Claimed` for that fence.

For approvals, the queue also requires confirmation before it may claim the
approved row. The claim creates a fresh attempt/generation and refences the
exact pending tool call and run step. If approval wins before confirmation,
the row remains unclaimed until maintenance confirms the unchanged graph.

The reclaim authorization is crate-private and derived from durable adoption
state. A host cannot turn a state value, UUID or expired wait into resume
authority. After reclaim, failure before provider transport uses
`require_cleanup` for the returned claim; it never releases the cursor to
`Active`. Concurrent reclaim has one CAS winner.

Parking is available only after the adapter has produced a stable resumable
retained checkpoint. Stateless replay, an in-flight streaming response, and a
provider-native dynamic-tool turn whose synchronous responder is still active
are not suspendable and fail closed. Parking never retains a warm process: the
adapter may shut down while the protected cursor remains durably parked.

Cancellation, terminal convergence, reset, wait expiry, abandonment, an
unconfirmed park whose source claim expires, and a park whose binding reaches
its absolute or provider expiry become cleanup candidates. `claim_cleanup`
scans each readiness bucket separately, so unexpired bindings never hide a
ready one, and taking over an expired claim or park records that run as the
binding's last run. A binding that fails validation is moved to
`cleanup_exhausted` with `provider_session_state_invalid` and audited as
`ai.provider_session.cleanup_quarantined`; alert on it like any other
exhausted cleanup. A run that closes while its provider session is
parked moves that binding to `cleanup_required` in the same transaction. Parks
closed before that rule are found by a per-row fallback page. It examines
`maximum_candidate_scan` parked sessions in each call and goes on where the last
call stopped, so parks that cannot be read never hide the ones behind them. The
position is kept in memory: after a restart the page starts at the front again,
and such a park is cleaned up at the latest when its wait, claim or binding
expiry passes. A park whose run or wait
was not found, but [may be hidden by a policy](recovery-and-restore.md#linked-rows-a-worker-cannot-read),
is kept until its confirmed wait or its binding expires. The
registered deletion service must still delete the exact old provider session
or authoritatively prove absence. Expiry, local process death and restore are
not absence proof. Portable restore continues to quarantine/redact provider
session state and cannot reclaim a parked cursor.

Session deletion fences active bindings and removes an absence-proven deleted
tombstone only in the final retention dependency order. Expiry and a backup
redaction marker are not absence proof. Portable
backup redacts the cursor and the required restore audit blocks readiness when
any binding exists; drain provider sessions before a portable backup intended
for ready restore. Normal process restart may resume an exact live binding,
but raw or portable database restore never does.

Deployments may attach `AiProviderFailureDiagnosticSink` to the executor for a
closed machine category such as process exit, timeout, transport unavailable,
rate limit, protocol violation, invalid dynamic-tool call, retained-resume
rejection, cancellation, or persistence-fence loss. These content-free values
cannot change retry or terminal semantics. Provider text, prompts, output,
tool data, credentials, cursors, and authorization detail never enter the
sink; an uncertain turn still becomes `RecoveryRequired`.

## Deferred visual browser

A future visual browser is a separate capability broker, not hosted search and
not an app-server method. Its observation-first, one-shot, host-isolated design
is recorded in [the visual-browser broker plan](visual-browser-broker.md).
No browser capability is implemented by the contracts in this guide.

## Codex executable version admission (AI 0.123.0)

Opt in with an exact supported release declaration; no declaration preserves existing
behavior. No data migration is needed. This in-memory policy does not change
`AI_SCHEMA_MODULE_VERSION`.

```rust,ignore
let registration = registration.with_supported_versions(
    AiCodexAppServerSupportedVersions::exact(["0.165.0", "0.166.0"])?
);
let status = pool.check_version_readiness(&registration).await;
if !status.is_ready() {
    // Include the content-free status.reason_code() in service readiness.
}
```

When Codex self-updates, stop admitting model work until the new release is reviewed,
then update both the exact allow-list and the registration's executable digest/version.
Do not silently rebind retained sessions. Readiness is advisory compatibility evidence,
not authorization, protocol negotiation, or schema/restore readiness. It spends no model
budget and never calls the budgeted dynamic-tool readiness probe.

Custom factories keep compiling: `observe_version` defaults to missing, and the existing
launched-process constructor supplies no evidence. With a declaration these defaults
fail closed. Implement `observe_version` and attach fresh
`AiCodexAppServerVersionObservation::from_version_output` evidence using
`AiCodexAppServerLaunchedProcess::with_version_observation` on every launch.
Use only successful bounded UTF-8 `codex-cli major.minor.patch` stdout (128 bytes maximum,
one optional LF/CRLF), with strict numeric release components bounded to u32, no leading
zeroes, ranges, wildcards, prereleases or build metadata. Declarations accept 1–64 entries.
Verify the observed SHA-256 from the actual immutable image; metadata is insufficient.
Run the fixed absolute executable directly, without a shell, with cleared environment,
disposable empty HOME/CODEX_HOME and cwd, discarded stderr, bounded output/deadline and
process-tree cleanup. Preserve the verified image across probing and execution using an
immutable executable or race-safe image handle; checking a replaceable path is insufficient.
The pool bounds advisory observation by its startup timeout. Factories own subprocess
cleanup even if the observation future is cancelled. Each model launch must attest again,
even after successful startup readiness. Refusal drops/kills the child and releases admission
before thread creation or any turn. Existing strict protocol validation remains in force.

Codes: `codex_version_not_declared` skips policy; `codex_version_supported` passes;
`codex_version_unsupported`, `codex_version_missing`, `codex_version_unparseable`,
`codex_version_probe_failed` and `codex_version_identity_mismatch` refuse. Only supported
passes a declared policy. Unsupported takes precedence over identity mismatch for an
out-of-list version. Log codes only, never paths, raw output or user-agent text.
Those codes belong to `check_version_readiness`. A refused launch is the neutral
`ProviderError::LaunchRefused` with `provider_launch_version_unsupported`,
`provider_launch_evidence_missing`, `provider_launch_version_unreadable`,
`provider_launch_probe_failed` or `provider_launch_identity_mismatch`.
Failed or timed-out initialization under a declaration reports `provider_launch_probe_failed`
because no successful launch observation exists. Launch refusals are proven pre-transport provider failures, with the existing clean
reservation-release and retry refusal classification; they are not uncertain model effects.
Strict detached deletion and fresh absence confirmation remain available during version
refusal and grant no turn authority. All existing sandbox and integrity checks still apply.

Real credential-free evidence from host binaries 0.165.0 and 0.166.0: `--version` reports
`codex-cli <release>` with LF. Initialize returns userAgent, codexHome and platform strings,
without a structured version field. User-agent text is not parsed. The ignored
`real_binary_version_only` test uses `GRAPHQL_ORM_AI_CODEX_VERSION_BIN`; it creates an
empty disposable home, clears environment and runs only `--version`.

## Optional read-marker notification policy

AI 0.124.0 adds an actor-policy opt-in for ignored read-marker notifications (issue #369).
`AiCodexAppServerProtocolActor::with_ignored_read_state_notifications()` admits only
`thread/readState/changed` with the reviewed, closed read-marker payload for the
current fully bound thread. Both initialize frames opt out of this method, so it is
a known message with its own rule. The
[rule for unknown protocol content](local-harness.md#unknown-protocol-content),
which drops informational notifications since AI 0.423.0, does not apply to it, nor to
the other methods that initialization opts out of, such as moderation metadata.
Unknown requests, item kinds, `item/*` and `turn/*` methods, extra payload fields and
malformed or oversized frames remain refused. Deletion and absence scans remain strict.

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

Evidence: schemas generated from the real 0.165.0 and 0.166.0 standalone binaries
both contain 85 identical notification method names. Both describe `ThreadReadState`
as a durable-thread first-unread position plus an opaque revision. Its closed
projection contains only references and a `threadStart` or `turn` marker; it cannot
satisfy any tool, usage or completion requirement. By contrast,
`TurnModerationMetadataNotification.metadata` is unconstrained JSON and is excluded.
PR #305 observed both methods in live traffic despite opt-out. The generated
interactive client discards all unknown notifications; that rule is too broad for
this actor's usage and effect accounting, so only informational ones are dropped.

Threat review: putting tool arguments, usage, outcomes or approval fields into the
read-marker object rejects on unknown fields; new marker kinds reject. Duplicate
keys reject because the original bytes are also decoded into closed types.
The empty `threadStart` shape rejects extra fields. Relabeling
an effect as a valid marker cannot advance lifecycle or satisfy outstanding calls,
usage or completion. A peer that lies by withholding all authoritative effect
traffic cannot be made honest by notification validation; this opt-in grants it no
new completion or replay proof. A flood exhausts the fixed lifetime allowance.
Cleanup actors never use the exception. Adapters must treat the content-free
ignored result as no progress and retain their absolute deadlines.
