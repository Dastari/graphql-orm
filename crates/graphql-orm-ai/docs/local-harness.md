---
title: "Installed Local Harness Boundary"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-21
review_by: 2027-06-17
supersedes: []
---

# Installed Local Harness Boundary

The optional `local-harness` feature supports installed model or agent programs
without turning them into a shell tool. It is separate from Ollama and other
local HTTP providers: those use fixed endpoint adapters, while an installed
program uses an immutable deployment registration and a trusted process-tree
launcher. For the provider-neutral harness discovery, account/auth flow
(`statusMessage` contract), quota pooling, and secret-variable tracing rules,
see the [AI harness control plane reference](harness-control-plane.md).

The implemented foundation is suitable for a narrow text/structured-output
harness and may opt into exact stateless application tools. It deliberately
does not grant coding-workspace, filesystem, terminal, MCP, provider built-in,
attachment, network, credential, arbitrary callback, or provider-retained
continuation authority.

The separate `provider-codex-app-server` feature adds a second local boundary:
one strictly allowlisted process may be retained for an exact claimed run, and
an explicitly planned turn may resume one protected provider-thread cursor.
Experimental app-server dynamic tools are default-off and use only the
ordinary coordinator-owned registered GraphQL tool path. Native web search is
separately default-off and may be enabled by an immutable launch profile plus
an exact request built-in, egress proof, supported domain policy, and call
ceiling. Structured output, files, images, shell, MCP, browser control, and
generic JSON-RPC remain unavailable. Its construction and exact limitations are in
[provider sessions, hosted search, and visible activity](provider-sessions-and-hosted-activity.md).

## Authority split

`AiLocalHarnessRegistration` fixes:

- the server-authored logical model name;
- a normalized absolute executable and fixed argument vector;
- a required lowercase executable SHA-256 and reviewed version;
- an isolated absolute working directory and named sandbox profile;
- common narrow provider capabilities;
- request/frame/stdout/stderr/count, startup/turn/shutdown, memory, and CPU
  ceilings; and
- an explicit host environment-variable allowlist (`AiHarnessEnvironmentAllowlist`,
  empty by default, opted in per registration with `with_environment_allowlist`).

The type has no secret, mount, URL, network-mode, user argument, or shell
field, and its environment allowlist starts empty (deny-all) and rejects
malformed or process-injection names (`LD_*`, `DYLD_*`, `PYTHON*`, `PERL5*`,
`GIT_CONFIG*`, `BASH_ENV`, `ENV`, `IFS`, `NODE_OPTIONS`, `NODE_PATH`,
`PERLLIB`, `RUBYOPT`, `RUBYLIB`, `JAVA_TOOL_OPTIONS`, `JDK_JAVA_OPTIONS`,
`_JAVA_OPTIONS`, `GCONV_PATH`, `ZDOTDIR`, `GIT_SSH_COMMAND`, `GIT_EXEC_PATH`,
`LUA_INIT`, `SSLKEYLOGFILE`, `PROMPT_COMMAND`, `SHELLOPTS`, `BASHOPTS`). It is
not serializable and is not accepted through GraphQL.
`AiLocalHarnessRegistry` rejects duplicate models, more than 128 entries, and
capability differences between registrations. GraphQL provider configuration
may enable or scope a `LocalHarness` logical profile but must supply no base
URL and cannot alter deployment process facts. Credential set/rotation is
rejected, and an already credentialed provider profile cannot be converted to
`LocalHarness` until its credential is removed through the audited lifecycle.
The conversion is a provider-kind change, so a caller without
`ManageProviderCredentials` receives `Forbidden`; one with it receives
`InvalidInput` while the credential remains.

Registration validation is not sandbox proof. A trusted implementation of
`AiLocalHarnessProcessLauncher` must:

- atomically verify and execute the same registered image by digest;
- directly execute it without a shell or path lookup;
- use only the registered arguments, clear the complete inherited environment
  (`Command::env_clear`), and forward only variables explicitly present in
  `registration.environment_allowlist()` (none by default);
- supply no user bearer token, provider key, SSH/cloud agent, home directory,
  socket, TTY, or ambient stdin;
- deny network and prevent access outside the reviewed OS/container sandbox;
- enforce memory, CPU, wall-time, output, concurrency, and process-count
  ceilings;
- own the complete descendant tree; and
- synchronously initiate forced tree termination when the process handle is
  dropped before a proven exit.

The crate does not include a generic `std::process::Command` or
`tokio::process::Command` implementation because those properties require a
deployment-specific OS/container boundary. A plain child process with inherited
environment and best-effort child-only kill does not satisfy the trait
contract.

## Protocol and provider path

`AiJsonLinesLocalHarnessDriver` writes exactly one bounded JSON line:

```json
{
  "protocol": "graphql-orm-ai/local-harness-jsonl/v2",
  "type": "request",
  "model": "deployment-logical-name",
  "instructions": ["trusted runtime instruction"],
  "input": [{"type": "text", "text": "authorized content"}],
  "continuation_mode": "stateless_replay",
  "continuation": null,
  "tools": [{
    "tool_id": "records.read",
    "provider_name": "records_read",
    "fingerprint": "reviewed-fingerprint",
    "description": "Read one authorized record",
    "parameters": {"type": "object", "additionalProperties": false},
    "strict": true
  }],
  "output_schema": null,
  "maximum_output_tokens": 256
}
```

It then closes stdin. Stdout is arbitrary transport chunks containing newline-
terminated serialized `ProviderEvent` values. The driver accepts one
ordered sequence of:

1. `response_started` without a response ID;
2. zero or more visible `text_delta` values and bounded tool calls, where each
   call uses an exact offered local tool ID and follows
   `tool_call_started` → optional argument deltas → one object-valued
   `tool_call_completed`;
3. one usage event after every started call is complete and within registered
   context/output token ceilings; and
4. `response_completed` without a response ID, followed by successful process
   exit.

Every line, total stdout, discarded stderr, frame count, startup, turn, and
shutdown is bounded. A partial line, malformed JSON, excessive counter,
duplicate/out-of-order terminal or tool event, unknown/unoffered tool ID,
response ID, reasoning event, citation, built-in request, output overrun,
timeout, or unsuccessful exit fails closed. An event of an unknown type ends the
turn too, unless it is informational by the rule in
[Unknown protocol content](#unknown-protocol-content). Raw stderr and
process/request content are never placed in a `ProviderError`.

Tool-capable registrations must set both `custom_tools` and
`stateless_continuation`; `parallel_tool_calls` may then be enabled. The
request's protected continuation contains only the original trusted
instructions, visible text/JSON, exact assistant calls, and
disclosure-validated tool outputs. Each replayed tool output has a distinct
fresh egress proof. The harness cannot ask the server to invoke an arbitrary
callback: normalized calls still flow through the ordinary durable
`graphql-orm-ai` tool service and authenticated GraphQL resolver path.

`AiLocalHarnessProvider` first validates the ordinary `ProviderRequestContext`
as `ProviderKind::LocalHarness`, including the exact current call's atomic
budget and model-inference egress proofs. The normal `AiProviderCallExecutor`
still performs principal rehydration, session/scope access, immutable egress
audit, uncertain-boundary accounting, output limits, usage settlement, fenced
checkpoints, and protected transcript persistence. “Local” does not mean free,
trusted, or exportable.

## Construction outline

```rust,no_run
use std::sync::Arc;

use graphql_orm_ai::{
    AiJsonLinesLocalHarnessDriver, AiLocalHarnessLimits,
    AiLocalHarnessProcessLauncher, AiLocalHarnessProvider,
    AiLocalHarnessRegistration, AiLocalHarnessRegistry, ProviderCapabilities,
    ProviderError,
};

# fn build(launcher: Arc<dyn AiLocalHarnessProcessLauncher>) -> Result<(), ProviderError> {
let capabilities = ProviderCapabilities {
    streaming: true,
    structured_output: true,
    custom_tools: true,
    parallel_tool_calls: true,
    stateless_continuation: true,
    local: true,
    maximum_context_tokens: Some(8_192),
    maximum_output_tokens: Some(1_024),
    ..ProviderCapabilities::default()
};
let registration = AiLocalHarnessRegistration::new(
    "local-reviewed-model",
    "/opt/reviewed/bin/model-harness",
    vec!["--json-lines".to_owned(), "--single-turn".to_owned()],
    "/var/empty/model-harness",
    "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    "reviewed-1.0.0",
    "isolated-no-network-v1",
    AiLocalHarnessLimits::default(),
    capabilities,
)?;
let registry = AiLocalHarnessRegistry::new([registration])?;
let driver = Arc::new(AiJsonLinesLocalHarnessDriver::new(launcher));
let provider = AiLocalHarnessProvider::new(registry, driver);
# let _ = provider;
# Ok(())
# }
```

Register the provider with `AiRuntimeBuilder::provider`. As built above it is the
only `ProviderKind::LocalHarness` adapter of its runtime; see
[Several harnesses in one runtime](#several-harnesses-in-one-runtime) for more
than one. The request model is
the logical registration name, never an executable path. Do not expose the
registration getters to GraphQL or model-authored configuration.

## Several harnesses in one runtime

Every adapter has a `ProviderAdapterId`: its provider kind and, for an adapter
that serves one provider profile, the ID of that profile. One runtime can hold
any number of local harnesses when each is bound to its own profile:

| Adapter | Identity |
| --- | --- |
| `AiCodexAppServerProvider` | `LocalHarness` and the `provider_profile_id` of its registration |
| `AiGrokAcpProvider` | `LocalHarness` and the `provider_profile_id` of its registration |
| `AiClaudeCodeProvider` | `LocalHarness` and the `provider_profile_id` of its registration |
| `AiLocalHarnessProvider::new(..)` | `LocalHarness` for every profile; the only harness of its runtime |
| `AiLocalHarnessProvider::new(..).with_provider_profile(id)?` | `LocalHarness` and `id` |
| The HTTP adapters | their kind for every profile |

```rust,ignore
let runtime = AiRuntime::builder()
    // ... policies, executor and egress as before ...
    .provider(Arc::new(codex))?   // registration profile "codex-local"
    .provider(Arc::new(grok))?    // registration profile "grok-local"
    // Only for a session routing name that is not itself a provider profile:
    .execution_route("fast", grok_id)?
    .build()?;
```

**How a call finds its adapter.** The egress manifest of a call and the
descriptor of a retained session already carry the provider kind and the provider
profile ID. The runtime looks up the adapter with exactly these two values. There
is no default, no order of preference and no second try:

- A profile that no adapter serves is refused with `ProviderError::UnknownAdapter`
  before a budget is reserved or a request is sent. The executor reports
  `AiError::PreTransportProviderFailed`.
- Two adapters with one identity, or a kind-wide adapter beside a profile-bound
  one of the same kind, are refused when they are registered.
- The profile of an `AiSessionExecutionSelection` is a host routing name. When it
  differs from the provider profile and several harnesses are registered, give it
  a route with `execution_route`. `AiRuntime::provider_adapter_for_selection`
  returns the adapter of a selection.
- With several adapters of one kind, a turn of that kind must go to the adapter
  that the run's selection routes to. The executor reads the selection through
  `with_context_compaction_selection_reader` (the ORM reader is
  `OrmAiRunExecutionSelectionReader`) and refuses a mismatch, or a missing
  reader, before a budget is reserved. A run without a selection is not compared.
  A tool call whose turn came from another adapter than the one that its session
  selected is refused with `AiError::Conflict`.
- Context compaction does not use routes. A routed selection whose name is not
  itself a provider profile cannot compact and fails closed.

**A retained session stays with its adapter.** The binding row holds the profile
of the adapter that created the session. After a restart the same profile resolves
to the same adapter, in whatever order adapters are registered. A turn that is
planned for another profile does not resume the session: the binding goes to
cleanup and the turn is deferred, as for any changed descriptor. Pass the cleanup
worker an `AiProviderSessionDeletionRouter` with one deletion service per adapter,
so that each session is deleted by the harness that owns it. A session whose
adapter is no longer configured stays in cleanup; it is never sent to another one.

**What is not per adapter.** Budgets, pricing, usage rows and rollups, telemetry
and the model catalogue keep the provider kind and model, so two harnesses that
offer the same model name share those figures. Give each harness its own logical
model names, or at least its own pricing policy version, when they must be told
apart. Provider profiles, egress manifests and audit facts already name the
profile.

Never reuse a profile ID for another harness, state directory or account. Stored
sessions would then resolve to it, and only the registration fingerprint would
refuse them.

## Unknown protocol content

Harnesses gain fields and notifications between releases. The Codex app-server
adapter, the Grok ACP adapter, the Claude Code adapter, and the JSON Lines
adapter share one rule for what they do not know:

1. **A message that expects an answer is refused** when the adapter does not know
   it, whatever it is called. An unknown field in a known tool request is refused
   too. (For Grok this is the strict broker contract, for Codex `item/tool/call`.)
2. **An unknown field of a known message is dropped when its name is
   informational**, for example `displayLabel`, `createdAt` or `emittedBy`. A
   name is split into tokens at case changes, separators and digits, and each
   token is compared whole, so `createdAt` is `created` and `at`, and
   `contextWindow` contains no `text`. A short list of one-word compounds, such
   as `inputtokens`, `threadid` or `toolcall`, is split as well. The field is
   refused when a token of its name, or of a name nested in it, is a word for an
   effect, a tool, a permission or approval, model input or output, a
   destination, a model or configuration change, accounting, an outcome, or a
   turn or item. It is refused as well when it is a reference, such as `fooId`,
   `fooKey`, `fooRef`, `fooCursor` or `threadIdV2`, or names a thread, session,
   conversation or chat, such as `parentConversation`. Values are free text and
   are not read, except under a discriminator key (`type`, `kind`, `status`,
   `state`, `phase`, `outcome`, `stopReason`, `finishReason` and similar,
   including versioned forms such as `statusV2` after stripping trailing version
   and digit tokens): such a value is refused when it names an effect, a
   permission, accounting or an outcome, so `status: "timeout"`,
   `status: "rate_limited"`, `finishReason: "content_filter"`,
   `severity: "fatal"`, `statusV2: "failed"` or `stopReason: "safety"` ends the
   turn while `mimeType: "text/plain"`, `finishReason: "length"` and
   `status: "thinking"` do not. `null` counts as absent, except that any `"id"`
   key (including `"id": null`) on a JSON Lines event (known or unknown) is
   refused just as in Codex and Grok. This holds for unknown fields of known
   JSON Lines events too. Unknown fields have no limit of their own: they are
   bounded by the frame limit of the adapter.
3. **An unknown notification is dropped under the same rule**, when it is at most
   8 KiB, has an object payload, names no other thread or session, and its name
   says nothing about a turn, an item, or the start or end of an activity. A
   notification that names a session while the adapter has none to compare it
   with, as during Grok session setup, is refused. At most 256 unknown
   notifications are dropped in one turn (for Grok, in one prompt or setup call);
   the next one ends it. A JSON Lines event whose type is a known type in another
   spelling, such as `TextDelta` for `text_delta`, is malformed, not unknown.
4. **Everything that is known keeps its reviewed rule.** Unknown item types,
   unknown values of a known status, notifications that the adapter opted out of,
   and Codex thread deletion and absence proofs are refused as before. The read
   marker of Codex still needs its
   [own opt-in](provider-sessions-and-hosted-activity.md#optional-read-marker-notification-policy).

**An unknown token counter is refused.** Its name has the token `tokens`, and
nothing proves that the reported total contains it, so a Codex usage breakdown
with a new counter ends the turn until this crate knows the counter.

**What the rule cannot do.** It is a heuristic on names and on discriminator
values. It cannot see meaning in a name whose tokens are not on its lists, such
as a new `widget` field that in fact carries model output, nor in a one-word
compound that is not on the compound list. The primary guard is the pinned and
admitted harness version: a release is admitted only after review, and this rule
only keeps a reviewed release from ending runs over display metadata. A false
refusal costs one turn; a new harness release can therefore still need a new
version of this crate. The rule does not replace executable pinning, version
admission, isolation or the tool and egress checks, all of which are unchanged.

Dropped content goes nowhere. Events, errors, logs and stored rows contain neither
the name nor the value. The Codex and Grok adapters log a fixed line at debug
level when they drop a notification; the JSON Lines adapter logs nothing.

## Deterministic conformance

The repository tests use an in-memory fake process/launcher. They prove that
the process request does not contain executable, arguments, sandbox identity,
or stderr; fixed launch facts cannot be swapped by model input; model/budget
proof swaps fail before launch; arbitrary output chunk boundaries normalize;
unsafe capabilities and unoffered/malformed tool events fail; stateless
history and exact definitions use v2 framing; stderr and partial-frame limits
terminate; and dropping a partial stream exercises the required
kill-on-drop path. The suite starts no subprocess, contacts no model/provider,
and opens no database.

ACP framing, general mediated callbacks, resumable process sessions, and any
separately sandboxed coding workspace remain future adapters. Exact completed
stateless tool batches can cross a worker generation through protected ORM
adoption; this revalidates stored history and never resumes or reconstructs a
process session. Future adapters must not widen this safe registration
implicitly.

## Refusals that keep a retained session

A provider that refuses to resume a stored session before it starts or sends
anything returns `AiProviderDispatchOutcome::RejectedBeforeDispatch` with
`ProviderError::RetainedSessionUnused`. The framework then releases the budget
reservation, gives the session back and defers the turn. A later turn resumes
the same session.

The adapter's statement alone is not enough. The framework keeps the session
only if the turn took it from rest and called no tool. In one transaction, the
session service also checks the run's lease, the claim, the owner, the expiry
times, the reservation, and that the run has stored nothing. It repeats the
transaction when it conflicts with another one, for example when several owners
are refused at once. If a check fails or the conflicts do not end, the session is
cleaned up as after any other refusal. If the transaction was committed but its
answer was lost, the session is already at rest and the run ends as uncertain.

| Adapter | Refusals that keep the session |
| --- | --- |
| Claude Code | No process slot, a process of the same owner, or a held session |
| Codex app-server | No process slot, or the owner's process limit |
| Grok ACP | No process slot, or a process of the same owner |

Everything else still ends the session, also when a process factory or process
returns `RetainedSessionUnused`:

- a launch that was attempted, whatever its error;
- version, admission, deadline and turn-limit refusals, and cancellation;
- any failure after the process started;
- a resume with an approved call's outcome. The call has already run, so its
  outcome belongs to that resume.

What happens to the run depends on the coordinator:

- The read-only coordinator retries the same run after five seconds, within the
  run's retry limit.
- The supervised coordinator closes the run as failed with
  `provider_pre_transport_failed`. If the owner retries that run, it resumes the
  same session. That retry is refused as uncertain on SQL Server, when the
  database handle has a row policy, and when PostgreSQL row-level security is
  active for its role, because a row of the run could then be hidden. If the
  owner sends a new message instead, the stored session no longer matches the
  transcript and is replaced.

## Grok ACP adapter and admission boundary

The opt-in `provider-grok-acp` feature supplies `AiGrokAcpProvider`, immutable
`AiGrokAcpRegistration`, and `AiGrokAcpWireProcess`. The deployment supplies a
bounded `AiGrokAcpWireTransport`, isolated process factory and whole-tree kill
closure. The actor owns initialization, existing cached-login selection, scalar
model/effort configuration, streaming, SDK MCP, cancellation, resume and deletion.
No credentials or subprocess are discovered by this crate. Explicit effort is
required; unknown provider defaults cannot drift. Bootstrap is an owned, validated
host-policy string frozen into the registration, never a per-request override.

### Budgets and terminal accounting

Grok uses the existing estimate/reserve/actual reconciliation contract, as does
the Codex app-server adapter. `maximum_output_tokens` bounds the admitted request
estimate, not native sampler output. Complete aggregate usage can exceed that
estimate and is committed in full; it is never truncated to reserved amounts.
The ORM budget service then applies committed usage to future admission. Tests
exercise actual input 29,390/output 3,000 against estimates of 100 each. Missing,
incomplete or inconsistent usage is uncertain, never zero. Provider prices and
cost ticks do not replace host usage accounting. A failed/cancelled terminal
remains uncertain even if a usage event preceded it; existing reconciliation owns
recovery. It is not reported as a successful settled response.

An earlier draft incorrectly required a native hard output ceiling and rejected
actual tokens above the estimate. Grok 1.0.40 does exceed configured native output
settings (cap 1 returned 57 tokens; cap 64 returned 92), but the pinned Codex wire
also does not forward its requested output estimate as a native token cap. Those
observations are a limitation of token-budget precision, not a different Grok
admission contract. No token/spend guarantee or saved-setting increase is implied.

The registration separately bounds input **bytes**, native model rounds and
requested output estimates. Usage counters have independent protocol/storage
sanity bounds; token counts are not compared to byte bounds. The host selects a
native `maxTurns` no larger than its authorized remaining provider-turn allowance;
this adapter admits at most 1,024 native rounds and one prompt per process/binding.
A tool conversation can consume more native rounds than broker callbacks. The
host must not schedule additional hidden prompts or silently raise saved limits.
Broker callbacks still pass through ordinary run/tool/result/authorization checks.
The provider bounds process capacity, one active process per owner, startup and
turn time (at most one hour), 16 MiB frames, 64 MiB transport/broker byte budgets
and up to 4096 SDK callbacks independently of the 64-definition limit. Native
tool identifiers are capped at 8192 and incoming frames at 65,536; host tool/run
budgets remain authoritative. The existing coordinator additionally admits at
most 1,024 dynamic callbacks per dispatch (or fewer under configured host limits).
One ACP prompt is one dispatch; the transport allowance does not increase the
configured callback/run limit or invent native subround admissions.
Dropped launch, empty-session creation, activation
and stream futures terminate their process trees.
Cancellation/close races during launch cannot install a process after cancellation.

### Native isolation and retained state

`AiGrokAcpProcessFactory::admits` defaults to false until the trusted host verifies
its exact executable/profile. Registration hashes executable/version, sandbox,
model, effort, usage alias, bootstrap, tool fingerprints and operational bounds.
Before admission, `with_retained_namespace` must bind a SHA-256 digest of the
canonical retained runtime path and stable login identity. It must remain stable
across model/effort changes and change when storage or account changes. Cursor
kinds carry that namespace; cleanup rejects a moved namespace before launching,
so native idempotent deletion cannot falsely prove absence in a different home.
Capability overlays require the three canonical broker definitions for the exact
index plus the binding's exact static bootstrap fingerprint set. Generated broker
definitions are not counted as static catalogue entries. The host must prove
private home/cwd, existing managed cached authentication, absence of ambient
instructions/plugins/hooks/MCP, native filesystem/shell/subagent exclusion, and
policy-compliant web access. It must disable automatic title-refresh/turn-summary, memory and
`GROK_TWO_PASS_COMPACTION` (`features.two_pass_compaction=false`) to prevent
unobservable background compaction prefire. Ordinary compaction-start events
fail closed and mark the turn uncertain; cancellation is not a precharge fence.
Other optional side work must also be disabled. No API-key fallback or billing-path switch occurs.

Before returning a new empty cursor, the actor selects the model/effort, assigns
one fixed host title, closes and resumes the session. This prevents the native
first-content title sampler. Resume repeats the frozen curated profile and
`yoloMode` setting. Only an exact manual-title notification is admitted; generated
summaries, compaction, background tasks and unknown execution events fail closed.
Every message is transported inside a reversible JSON-string text envelope,
with a fixed non-command prefix and literal at-signs encoded as JSON Unicode
escapes. This prevents native slash-command dispatch and implicit file-reference
expansion before tool admission, while preserving original message content for
the model. Prompt blocks never carry native bash/control metadata. Encoded text
still obeys the registration byte bound. Internal thought chunks and signatures are discarded. No payloads or credentials
are logged. Exact bounded `skills-reload` internal acknowledgments are recognized
without exposing any ambient skills or authorizing tools.

During a prompt, Grok may report the session's settings only by repeating the
registered model and reasoning effort. `config_option_update` must list exactly
those two options and `model_changed` exactly those two values, in the shapes of
the audited source. Any other option or field ends the turn, as does every
`current_mode_update`, which Grok sends only on entering or leaving plan mode.
Reports replayed while a session resumes describe the past and are ignored.
The notices `_x.ai/settings/update` and `_x.ai/models/update` describe
machine-wide settings, not this session, so they are accepted and ignored.

The native profile includes only `GrokBuild:search_tool` and
`GrokBuild:use_tool`; an empty inherited allowlist is not safe. The SDK bridge
answers the initial `server/discover` probe with method-not-found, then handles
MCP initialization, exact `tools/list` and offered `tools/call`. Legacy fallback
has its own inner correlation generation; ACP outer IDs remain unique. Broker
state resets only after confirmed empty-session close before resume. Tools during
resume are rejected, and historical messages are never re-emitted or executed.
Only opaque durable `ProviderDynamicToolResult` values can return tool results.
The coordinator remains authoritative for resolver access, budgets and disclosure.

Retained cursors remain opaque and fenced by the existing session service.
Interruptions require cleanup/recovery, never blind continuation. Detached cleanup
shares process capacity and requires `_x.ai/session/delete` success; process death
alone never proves absence. Live probes verified idempotent deletion and a later
resume failure, using only synthetic data and the existing managed login.

### Verification

The official source audit used
[xai-org/grok-build commit 4247f66](https://github.com/xai-org/grok-build/tree/4247f661689354b831191f11eeeac8424993fe3d).
Ignored opt-in live tests run the actual upstream actor over an explicitly supplied
isolated Unix socket; the external host owns process isolation and existing login.
They exercise synthetic discover/describe/execute, streamed text and complete
usage, process-restart resume without repeated callbacks, retained follow-up,
Stop uncertainty and exact deletion. No provider is enabled by running a test.
Deterministic tests cover correlation/replay/schema boundaries, registration,
unknown/native execution, title preflight, actual-over-estimate accounting,
uncertain terminals and cancellation lifecycle races. No database schema or data
migration is introduced. Consumer deployment still requires its own authorization,
isolation, runtime/restart workflow and end-to-end acceptance.

### Grok and inline execution limits

Grok registrations accept up to 1,024 native model rounds. The host's provider
call limit accepts up to 1,024 application callbacks; these remain separately
bounded by the run policy, cancellation and budget ledger. The last admitted
inline callback is a persisted `tool_call_limit_reached` failure, not an
application execution. A compliant model can summarize its existing evidence.
Further callbacks beyond the ceiling fail closed. Native model-limit exits and
incomplete/invalid authoritative usage have distinct content-free diagnostics;
none permits replay or synthesizes zero usage.

## Claude Code adapter and admission boundary

The opt-in `provider-claude-code` feature supplies `AiClaudeCodeProvider`,
immutable `AiClaudeCodeRegistration`, `AiClaudeCodeLaunchProfile`,
`AiClaudeCodeSupportedVersions`, `AiClaudeCodeWireProcess`,
`AiClaudeCodeSdkBroker`, and `AiClaudeCodeUsage`. It is `BrokerOnly` and
run-scoped (`--no-session-persistence`) unless a registration opts in to
[retained sessions](#claude-code-retained-sessions). The host supplies a bounded
`AiClaudeCodeWireTransport`, an isolated `AiClaudeCodeProcessFactory`, and a
synchronous whole-tree kill closure. The crate owns zero subprocess spawning
(`tokio/process` is not enabled), zero Node/Python sidecars, and zero
credential reading.

### Credential custody and launch hardening

Each Claude Code instance uses a dedicated service-account `CLAUDE_CONFIG_DIR`
signed in via `claude auth login`; `graphql-orm-ai` never opens, reads, copies,
or proxies `.credentials.json`, keychains, or `~/.claude.json`. Registration
and launch-profile `Debug` implementations redact executable paths, argv,
environment allowlists, static bootstrap text, and all SHA-256 digests
(including derived registration identity and launch-profile fingerprints).

`AiClaudeCodeLaunchProfile` owns the canonical CLI argument vector (verified
against `claude --help` and an offline, zero-credential, network-isolated
Bubblewrap probe on `2.1.351 (Claude Code)`):
`-p --verbose --input-format stream-json --output-format stream-json --replay-user-messages`,
optional `--include-partial-messages`, `--model`, `--effort`
(`low`/`medium`/`high`/`xhigh`/`max`), `--system-prompt`,
`--system-prompt-snapshot on`, `--tools ""`, `--restricted`, `--safe-mode`,
`--setting-sources ""`, `--settings <frozen JSON>`, `--strict-mcp-config`,
`--mcp-config <inline broker-only or empty>`, optional `--allowedTools
mcp__broker__<tool>...`, `--permission-mode dontAsk`,
`--permission-prompts none`, `--disable-slash-commands`, `--no-chrome`,
`--prompt-suggestions false`, and `--no-session-persistence`.

Forbidden CLI flags — including `--bare` (which disables OAuth and forces
`ANTHROPIC_API_KEY`), retained-session flags (`--resume`, `-r`, `--session-id`,
`--continue`, `-c`, `--fork-session` in split, `=value`, attached short-value
such as `-r<id>`, and grouped short-flag such as `-pc`/`-cp` forms, as well as
any unknown grouped single-dash short-flag token),
permission bypasses, plugins, hooks, fallback models, worktrees, IDE/Chrome,
and remote/cloud flags — and forbidden billing/endpoint environment variables
(`ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`,
`CLAUDE_CODE_USE_{BEDROCK,VERTEX,FOUNDRY}`, `CLAUDE_CODE_OAUTH_TOKEN`,
`CLAUDE_CODE_SIMPLE`) are unconditionally refused at registration. All
`*_PROXY` variables (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`,
case-insensitively) are refused by default and admitted only when the
deployment explicitly opts in via
`AiClaudeCodeLaunchProfile::with_environment_allowlist_and_proxy_policy(..., true)`
(the boolean is hashed into the launch-profile fingerprint). Factories must
start with `Command::env_clear()`, apply
`AiClaudeCodeLaunchProfile::hardening_environment()`, execute the exact
resolved regular file digest, and attest that no managed-policy settings or
managed hooks are installed.

Opting a registration into resolved entity-reference delivery
(`AiClaudeCodeRegistration::with_resolved_entity_reference_delivery`) is a
disclosure decision the crate cannot check on its own; matching Grok ACP,
neither the opt-in nor `maximum_age` is part of the registration `identity` or
any session fingerprint, so callers must not treat `identity` alone as
admission proof for resolved entity data.

### Wire protocol, tolerance, fencing, and usage attribution

- **Offline `2.1.351` 4-profile handshake verification:** An offline,
  zero-credential, network-isolated Bubblewrap probe
  (`bwrap --unshare-net --unshare-pid --unshare-ipc --unshare-uts --die-with-parent --new-session --clearenv`
  with empty temporary `HOME`, `CLAUDE_CONFIG_DIR`, and `cwd` against the
  resolved `2.1.351` binary) verified all four launch profiles through
  `AiClaudeCodeWireProcess`: (1) default brokered MCP, (2) default empty-MCP,
  (3) `--include-partial-messages` brokered MCP, and (4)
  `--include-partial-messages` empty-MCP. All four profiles reached the
  expected `authentication_failed` refusal cleanly with zero responder calls,
  no usage, and no `ProtocolViolation`. The wire actor explicitly handles
  Claude Code `2.1.351`'s reviewed `system/ui_invalidate` and `system/status`
  (with non-empty string `written_at`, strict status allowlist `"requesting"` /
  `null`, and `"compacting"` refused as `ProtocolSideInference`) notifications
  without broadening `harness_tolerance` globally, optional boolean `flush` on
  inbound MCP `control_request` envelopes, handshake ordering where the CLI
  answers host `initialize` before MCP discovery finishes, and one-shot
  correlated echoes of host MCP `control_response` frames (refusing
  uncorrelated, altered, or replayed responses).
- **Pre-dispatch vs post-dispatch:** Unknown adapter/profile, unadmitted
  factory (`admits()` defaults to `false`), allow-list version refusal
  (`AiClaudeCodeSupportedVersions`), launch failure, missing/empty `initialize`
  payloads, and incomplete broker MCP discovery (`initialize`,
  `notifications/initialized`, and `tools/list` must all complete before any
  business user input is written) return `RejectedBeforeDispatch` so budget
  reservations are released unused. Once the `user` frame write begins, any
  failure, cancellation, timeout, missing/invalid `result`, or post-dispatch
  `system/init` mismatch fails closed as `FailedAfterPossibleExecution` with
  uncertain usage (never zero). `system/init` attestation must succeed before
  `--replay-user-messages` (`isReplay`) is accepted and `ResponseStarted`
  (`AcceptedByProvider`) is emitted (matching all four `2.1.351` offline
  profiles), `--replay-user-messages` must echo the exact sent user content,
  the ephemeral `session_id` is bound across all frames, and both valid and
  invalid `tools/call` callbacks are gated on verified `system/init`, replay,
  and `ResponseStarted`.
- **Init attestation & 3-tier tolerance:** `system/init` must match exact
  `mcp__broker__*` tools, `[{"name":"broker","status":"connected"}]` (with
  optional `"source":"sdk"`, or `[]` when tool-free), frozen `model`,
  `permissionMode == "dontAsk"`, registered `apiKeySource` (`"none"` for
  OAuth), `served_by_anthropic != false`, and empty `skills`, `slash_commands`,
  `betas`, and `additional_directories`. By explicit coordinator/maintainer
  decision, because `claude 2.1.351` always emits its four built-in agent
  descriptors (`claude`, `Explore`, `general-purpose`, `Plan`) and six built-in
  `builtin` plugins (`cc-plugin-agents-md`, `cc-plugin-privacy`,
  `cc-plugin-plugin-authoring`, `cc-plugin-flag-gate`, `cc-plugin-flag`,
  `cc-plugin-verbs`) even under `--tools "" --restricted --safe-mode
  --setting-sources ""`, those exact descriptors are admitted ONLY through a
  closed, version-pinned `2.1.351`-only allowlist; any other CLI version,
  extra/unknown agent or plugin name, or non-`builtin` plugin source/path fails
  closed. Account/email/subscription fields are dropped and never stored or
  logged. Partial `stream_event` deltas enforce per-message and per-index block
  lifetimes, validate nested `message_start` / `message_delta` usage objects,
  and enforce **bidirectional** streamed-to-final reconciliation: every
  streamed message must reach `message_stop` and every streamed
  `(index, kind, text/tool)` block must be matched by kind and exact content in
  final `assistant` frame(s) for that `message.id` before `result` can complete
  (any omitted streamed block fails closed with `ProtocolViolation`, never
  emitting `Usage` or `ResponseCompleted`). Multiple `assistant` frames sharing
  one `message.id` accumulate blocks sequentially across frames for that
  `message.id` (supporting per-block final frames in both partial and default
  modes without silently dropping subsequent blocks, while failing closed on
  out-of-order `message.id` re-opening, duplicate `uuid`, conflicting
  `model`/`stop_reason`, or extra conflicting frames after a stopped streamed
  message has already matched all streamed blocks).
  Informational unknown fields and up to 256 small informational unknown
  notifications are dropped (the 257th fails closed); unknown `control_request`,
  `can_use_tool`, `hook_callback`, `hook_*`, non-broker `tool_use`,
  `compact_boundary`, unknown `result.subtype` / `stop_reason` / content block
  types, unknown token counters, and any foreign model key in `result.modelUsage`
  fail closed. Raw thinking blocks are dropped and never mapped to
  `ReasoningSummaryDelta`.
- **Write-fence poisoning & interrupt fencing:** `FencedTransport` permanently
  poisons the writer if a resolved entity-reference write is dropped, expires
  in flight, or completes a single blocking poll after its freshness deadline,
  refusing every later write — including `interrupt` — so the process can only
  be killed. Interruption immediately transitions the turn to a terminal
  cancelled state shared with the stream poller so already-buffered frames can
  never emit `TextDelta`, callbacks, `Usage`, or `ResponseCompleted`. Admission,
  cancellation, and installation are linearized per binding, and dropping an
  unfinished launch, initialize, guard, or unpolled stream future synchronously
  kills the process tree and reaps its capacity slot.
- **Usage attribution (D3(a)):** Every distinct assistant `message.id` is
  tracked before content emission (enforcing the round ceiling even without
  usage snapshots) and must supply complete, deduplicated usage evidence by the
  terminal `result`. `AiClaudeCodeUsage` computes
  `input_tokens = raw_input + cache_read + cache_write`, cross-checked against
  `result.modelUsage` (single frozen model key only) and deduplicated
  `assistant.message.usage` by `message.id`, with `reasoning_output_tokens = 0`.
  `AiClaudeCodeProvider` requires authoritative `take_turn_usage` details
  (never falling back to zero cache writes) and verifies the round ceiling
  before publishing `ProviderEvent::Usage`. A crate-private per-dispatch
  usage-details channel records `cache_write_input_tokens`,
  `harness_kind = "claude_code"`, and optional `provider_instance_id`
  atomically via `AiBudgetService::reconcile_with_usage_details` without
  changing `ProviderEvent::Usage` or `AI_SCHEMA_MODULE_VERSION` (`"0.95.0"`).
- **Run-scoped by default:** without retained sessions,
  `capabilities().provider_retained_continuation` is `false` and
  `AiProviderCallExecutor` enforces that capability before any session claim,
  budget reservation, or process launch, returning a typed pre-transport
  refusal. `SandboxedWorkspace` remains a separate follow-up.

### Claude Code retained sessions

`AiClaudeCodeRegistration::with_retained_sessions` keeps one Claude Code
session per provider session. Each turn still gets its own process: the first
launch passes `--session-id <uuid>`, later ones `--resume <uuid>`, and
`--no-session-persistence` is left out. Everything else in the argument vector
is the same, and a registration without the opt-in is unchanged.

Prompts, answers, tool results and resolved entity references then stay in
Claude Code's transcript until the session is deleted.

#### Storage

`AiClaudeCodeRetainedSessions::new(config_root, working_root, account_namespace)`
names two private directories and the signed-in account:

- the config root is the process's `CLAUDE_CONFIG_DIR`. The adapter adds
  `graphql-orm-ai-launch/<uuid>/` with the `home`, `cache` and `tmp` directories
  of that session's processes;
- the working root holds one empty working directory per session.

Create both directories, owned by the host's user and closed to group and other
writes. Then call `provision` **once per storage, not on every start**. It marks
both roots, and every later operation requires the marks. An unmounted or
swapped root is then an error, not a root whose sessions are gone.

If the host stops during `provision`, one root can be left marked, and every
later call then refuses. Only when no session was ever created in this storage,
delete the file `.graphql-orm-ai-claude-sessions` from both roots and call
`provision` again. A root that lost its mark later is a missing mount or damaged
storage. Do not mark it again.

`account_namespace` is a SHA-256 digest the host computes. Change it when the
login or the storage changes, not with the model or effort. The digest and both
paths form the cursor kind (`claude.code.session.v1.<digest>`), so drain and
delete the old sessions before changing any of them.

The process must see both roots at these exact paths. Claude Code names a
transcript directory after the working directory, so the paths may contain only
ASCII letters, digits, `.`, `_` and `-`, and the working root is limited to 163
bytes. Retained sessions need a Unix system and have been tested on Linux only.

#### Factory

A factory opts in with `admits_retained_sessions` and implements
`launch_retained`, which receives an `AiClaudeCodeSessionLaunch` with the exact
arguments, working directory and session ID. Build the process with
`AiClaudeCodeWireProcess::new_retained`.

Set every variable of `AiClaudeCodeSessionLaunch::environment` after all others:

| Variable | Value |
| --- | --- |
| `CLAUDE_CONFIG_DIR` | config root |
| `HOME` | `<config root>/graphql-orm-ai-launch/<uuid>/home` |
| `XDG_CACHE_HOME` | `<config root>/graphql-orm-ai-launch/<uuid>/cache` |
| `TMPDIR`, `CLAUDE_CODE_TMPDIR` | `<config root>/graphql-orm-ai-launch/<uuid>/tmp` |

Claude Code writes `claude-cli-nodejs/<directory name>/mcp-logs-<server>/*.jsonl`
below its cache directory, with the session ID, the working directory and error
text. Without these variables that is `$HOME/.cache`, which no deletion covers.
Declare that the factory sets them with `applies_session_environment`, which
defaults to `false`. Retained sessions stay disabled until it returns `true`.
A launch is also refused if the environment allowlist forwards `HOME`, a
temporary-directory variable or any `XDG_*` variable. Give the process no other
writable directory that persists.

Run the process as the host's user with a umask that denies group and other
writes. The kill callback must end the whole tree before it returns and must not
close stdin first. The tree must not outlive the host process.

#### Resume checks

A resume is refused before launch unless all of these match:

- the profile, model, protocol and registration fingerprint. The fingerprint
  covers the executable digest and version, effort, tools, storage namespace
  and any capability binding;
- the cursor kind, with a canonical UUID as its value. `--resume` also accepts
  names and search terms, so no other form reaches it;
- the claim's session, run, attempt, lease generation and principal;
- the marked storage, the session's own empty working directory, and a
  non-empty transcript that is a regular file with a single link.

The provider holds an exclusive lock on the session's working directory while
its process lives. A second turn is refused, and a deletion gets `RateLimited`.

When the provider is at `maximum_processes`, the owner already has a process, or
the session is still held, the resume is refused before anything starts and
[the session is kept](#refusals-that-keep-a-retained-session). The conversation
continues if the same run is tried again. Resuming with an approved call's
outcome is the exception: its refusal ends the session. Any other refusal
or failure discards it, and the next turn starts a new session.

Claude Code resumes a session from any directory and does not check it. The
wire process therefore requires `system/init` to report the expected session ID
and working directory. On a resume that frame arrives after the prompt was
sent. A mismatch ends the turn before any output or tool call is accepted, but
Claude Code has already received the prompt. The turn is then settled as
uncertain.

#### Approvals

A retained session can wait for an approval. The tool that needs review answers
`ApprovalPending`, further mutations of that turn answer
`ConsequentialCallsPaused`, and the turn ends without running either. The
binding is parked and the process is killed.

After the approval, the framework resolves the current principal again, runs the
call once and starts a new process with `--resume`. The prompt is only the
approved outcome. Earlier tool calls are not sent or run again. A denied,
revoked or expired approval closes the wait without starting Claude Code.

The adapter accepts an approval continuation only for a retained session that
already had a turn. Run-scoped registrations refuse it, so they still cannot
park.

#### Deletion

`AiClaudeCodeDeletionService` works on the files and never starts `claude`, so
sessions stay deletable after an upgrade. Get it from
`AiClaudeCodeProvider::deletion_service` or build it from the registration, and
register it with `AiProviderSessionDeletionRouter`.

It removes, for the one session in the cursor:

- `projects/<directory name>/` with the transcript and the session's attachments;
- `tasks/<uuid>/`, `file-history/<uuid>/` and `session-env/<uuid>/`;
- `debug/<uuid>.txt`;
- `graphql-orm-ai-launch/<uuid>/`, with the logs described above;
- each `sessions/<pid>.json` that belongs to this session. Every retained turn
  leaves one, because the process is killed;
- last, the session's working directory.

It returns an absence proof only when all of these are gone and no name in the
first three levels of the config root contains the session ID. The proof covers
the two registered roots and nothing else. Deleting an absent session succeeds.
It never follows a symbolic link and never opens a transcript, `.claude.json` or
`.credentials.json`.

Process records are the only files whose content is read. One is removed only
if it names this session, its `pid` matches the file name, and the process has
ended: the process ID is unused, or belongs to a process with another start
time. A record from another PID namespace cannot be checked that way. The proof
is then the session's lock, which is held until the process tree was killed. A
record that names the session but fails these checks stays and blocks the proof.
Records of other sessions are never removed.

A symbolic link, a second hard link, a foreign owner, an unknown file, unmarked
storage or a session in use is an error. Known files are still removed where
that is safe, the session stays pending, and a later call continues.

The number of sessions and files is not limited. A call reads names one at a
time and stops with `Unavailable` after two minutes. What it removed stays
removed, but the scan of the config root starts again, so it must fit into one
call. In a test, 110,000 process records took under 12 seconds on a busy
machine. Run the processes in their own PID namespace: they then reuse a few
record names, and the directory stays small. The cleanup service retries with a delay. After the retries of
`AiProviderSessionLimits` (10 by default) the binding ends in
`CleanupExhausted`: its files may still exist, and an operator has to remove the
cause and clean up.

These stay behind:

- the working directory's path in `.claude.json` and its copies under
  `backups/`. This is Claude Code's own bookkeeping and held no conversation in
  the tested version;
- the ID of the last session in `plugins/store/*.json`, which Claude Code
  overwrites with each session;
- a `sessions/<pid>.json` of a session whose first launch failed. Such a session
  was never bound or prompted, so nothing deletes it;
- snapshots and backups the host takes of the storage.

#### Usage scans

A local transcript scan of the same config root would count retained turns a
second time. Take `AiClaudeCodeProvider::excluded_session_ids()` immediately
before each scan and pass it as `excluded_session_ids` to
`graphql-orm-ai-harnesses`. Combine the sets of all providers that share the
config root. Retained IDs come from the storage and are complete after a
restart. Recent run-scoped IDs are included as a precaution. If the call fails,
skip the scan.

A session created while the scan runs is not in the set. Take the set again
after the scan and also drop the scan's records whose `session_id` is in it.

#### What was checked, and what was not

The layout, argument and resume behavior above was observed on
`2.1.351 (Claude Code)`, signed out, without network, with empty synthetic
directories. So was the effect of the launch variables on the cache and temporary
directories, with a broker that reported an error. All tests use scripted
transports.

Not verified on macOS: the storage code is written for any Unix, but has not
been compiled or run there. macOS also keeps the login in a keychain that is
found through `HOME`, which a retained launch replaces.

Not verified against an authenticated session:

- how the model answers `ApprovalPending`, or a resumed prompt that holds only
  an approved outcome. The framework does not rely on the answer: calls are
  admitted and approvals consumed on the host side;
- the order of frames and the usage figures of a resumed turn. Claude Code can
  restore cumulative totals into `result.modelUsage` after a graceful exit.
  Turn usage must equal the turn's own messages exactly, so restored totals fail
  the turn as `UsageInvalid` and are never recorded;
- which further files a signed-in session writes. Any name containing the
  session ID in the first three levels blocks the absence proof. Data stored
  without the ID in its name, or deeper, would not be noticed. Nor would data
  written outside the directories the launch variables select;
- Claude Code's own removal of old transcripts. A session whose transcript is
  gone cannot be resumed.

Keep the factory's `admits_retained_sessions` off in production until these
have been checked on the exact release you pin.

### Claude Code quota observations

Under `provider-claude-code`, the trusted process factory can opt in to
`rate_limit_event` observations for an isolated instance. Create a bounded
`tokio::sync::mpsc::channel` and pass its sender and the expected instance ID
to `AiClaudeCodeWireProcess::with_quota_observer`. The ID must match the
registration's `with_provider_instance_id`. A full or closed channel drops
the tick without delaying or failing the turn.

Only a verified `system/init` followed by the expected user replay enables
observation on that process. A tick can omit the session ID. An explicit
mismatch still fails the protocol. The wire actor accepts only the
[documented utilization fraction](https://github.com/anthropics/claude-agent-sdk-python/blob/main/src/claude_agent_sdk/types.py)
in `0..=1` for `five_hour` or `seven_day`, with a known status. Each
`AiHarnessQuotaUpdate` carries one window with a consumed percentage, the
reported optional Unix reset time, and local observation time. Missing
consumption, invalid or expired resets, model-specific windows and the
`overage` window type produce no update. No raw frame, session, account, or credential data enters
the channel. A tick grants no authority and never changes the usage ledger.

Use a private receiver per authorized instance and credential generation.
Before forwarding to `LocalHarnessControlPlaneHost::apply_in_band_quota_update`
in `graphql-orm-ai-harnesses`, recheck live consent and the instance binding,
confirm the original credential generation is still current, and apply
updates in order. The provider leaves `credential_fingerprint` unset. Two
absent fingerprints cannot prove continuity. If generation cannot be verified,
discard the update. When the host tracks a fingerprint, attach only the trusted
fingerprint bound to that process.

Retire the receiver and discard queued and in-flight updates on revocation,
sign-out or rotation, even if consent is granted again. Track freshness per
window. A new weekly observation does not refresh an older five-hour window.
The host checks usage access and driver identity on merge and policy on reads.

## Antigravity ACP adapter and strict ToS boundary

The opt-in `provider-antigravity-acp` feature supplies
`AiAntigravityAcpProvider`, `AiAntigravityAcpRegistration`,
`AiAntigravityAcpExecutionMode` (`BrokerOnly` only),
`AiAntigravityAcpPlatform`, `AiAntigravityAcpReleaseManifestEntry`,
`AiAntigravityAcpUsage`, `AiAntigravityInteractiveAuthorizer`,
`AiAntigravityInteractiveGrant`, `AiAntigravityInteractiveGrantRequest`,
`AiAntigravityInteractiveGrantService`, `AiAntigravityUiSessionHandle`, and
`AiAntigravityUiSessionObserver` bound to exact profile
`local_harness:acp:antigravity` (`AI_ANTIGRAVITY_ACP_PROFILE_ID = "acp:antigravity"`).

### Google Antigravity Terms of Service & restricted deployment rules (#1240)

- **Closed official binary allowlist in Slice A:** `REVIEWED_OFFICIAL_RELEASES`
  is intentionally **empty** in Slice A until an audited official
  `antigravity-acp` distribution proves exact binary digest, fixed argv,
  `BrokerOnly` isolation, personal OAuth semantics, and authoritative in-band
  usage accounting. Production `AiAntigravityAcpProvider::new` therefore fails
  closed with `ProviderError::LaunchRefused(AiProviderLaunchRefusal::VersionUnsupported)`
  and exposes no public unrestricted process or transport injection seam. All
  Slice A wire transcripts in tests are explicitly labeled **synthetic**.
- **Official binary, cleared environment, and native `oauth-personal` only:**
  Executable verification requires an absolute trusted path with exact basename
  `antigravity-acp`, a non-symlink regular non-script executable, safe owner
  and non-writable ancestry, bounded SHA-256 verification **before** any
  `--version` probe, exact `--version` output match, and re-verification
  immediately before launch. Every process uses `Command::env_clear()` plus a
  strictly minimal reviewed environment (`NO_COLOR=1` and optional trusted
  `LANG`/`LC_ALL`/`TZ`), rejecting API keys, ADC, auth/token/credential vars,
  proxy vars, loader injection, `PATH`, `HOME`, and alternate homes. Host code
  holds zero credential paths, secret resolvers, callback/token/URL relays,
  credential fingerprints, or log readers. There is no guarantee against vendor
  account suspension; review Google Terms §5 interaction disclosure and §6
  restrictions before any real deployment.
- **Bounded launch verification.** The private launcher runs both image hashes
  and the version probe on blocking workers. It accepts at most 128 stdout
  bytes and requires successful exit and EOF within five seconds. A descendant
  keeping stdout open past the deadline causes refusal even if the direct
  child exited successfully. Cancellation prevents queued probes from starting
  and synchronously kills the running probe group and reaps its leader before
  lease release. A descendant that leaves the group cannot extend the drain.
- **Exclusive child reaping.** Only the launcher may reap the version probe
  or ACP child. Do not ignore `SIGCHLD`, enable `SA_NOCLDWAIT` or run a
  competing waiter that can reap this child. The launcher checks ownership
  before signalling, including on timeout and cancellation. If it cannot
  confirm ownership, it stops without signalling the numeric ID.
  A competing waiter could still reap the child between that check and the
  signal, allowing the OS to reuse the ID.
- **Private child stdio.** On Linux and macOS the transport takes ownership of
  three nonblocking pipes and a synchronous termination handle. It counts the
  final LF in the 16 MiB line limit, preserves split lines and read-ahead
  across cancelled reads, and stops the process on interrupted writes,
  malformed framing, pipe errors or frame timeout. An idle monitor and the
  wire operations share one 64 KiB stderr discard budget. The first excess
  byte ends the transport, including delivery of buffered lines. No raw pipe
  bytes enter diagnostics. Shutdown joins the monitor without waiting for EOF.
- **Verified descriptor launch and child ownership.** Executable verification
  opens the binary atomically with `O_NOFOLLOW | O_CLOEXEC` (ensuring
  `fd >= 3`), checks regular-file, owner, mode, length, `ctime`, and `mtime`
  invariants before and after hashing, rejects `#!` scripts, and retains that
  verified descriptor across both `--version` probing and ACP process launch.
  On Linux, both launches require kernel `procfs` mounted at `/proc` and
  `/proc/self/fd` (`PROC_SUPER_MAGIC`), verify the descriptor still matches
  the verified inode metadata, and execute through `/proc/self/fd/<fd>` with
  `arg0` set to the verified path so a post-check unlink or atomic rename
  cannot redirect execution to another inode. On macOS (source-reviewed; not
  yet compiled or runtime-tested on a macOS host), production launches require
  the verified binary and its parent directory to reside on a read-only
  (`ST_RDONLY`) mount and re-verify non-symlink inode identity. The launcher
  fences spawn cancellation across queued blocking workers, mid-spawn
  `ChildGuard` arming, and post-transfer handoff before `.await` completion so
  no queued worker or newly started child can outlive the OS-user lease. The
  guard checks ownership and group leadership, extracts all three pipes, and
  transfers cleanup to the stdio transport with the provider's `turn_timeout`
  as the per-frame deadline without suspending. From then on, callers use only
  the returned termination handle. Setup failure, dropped launch, and rejected
  installation all run synchronous cleanup before lease release, even outside
  a runtime. The lease then unlocks its file explicitly, so a copy of the
  descriptor in a child that is still starting cannot keep it locked. Cleanup targets the child's own group and waits for the direct
  child; descendants that leave the group escape that signal, and frame/startup
  timeouts do not bound synchronous OS teardown. Production launches remain
  disabled until official reviewed release evidence populates
  `REVIEWED_OFFICIAL_RELEASES`.
- **Interactive human-only & mandatory cross-process OS-user lease:** Admission
  permits at most one foreground owner and one active process behind a mandatory
  nonblocking exclusive OS-level `flock` lease derived deterministically from
  the dedicated OS user under a trusted non-world-writable `os_lock_dir`
  (opened atomically with `O_NOFOLLOW` and included in the registration
  fingerprint). **Deployment prerequisite:** cross-process exclusion requires
  all host processes for an isolated OS user to share the same canonical
  `os_lock_dir` and inode namespace. Every dispatch (including direct
  `AiProvider` calls) enforces a closed `ModelRequest` contract
  (`ModelRequest::validate`, `conservative_egress_bytes()`, rejecting untrusted
  `instructions`, `output_schema`, `StatelessReplay`, `reasoning_summary`, and
  missing/zero `maximum_output_tokens`) and atomically consumes a short-lived,
  non-`Clone` one-shot host interactive authorization grant pre-issued via
  `AiAntigravityInteractiveGrant::new` / `for_run_lease` and bound to the
  authenticated `UserSession` principal, `AiScope`, session/run/attempt/lease
  generation, adapter identity, canonical input digest, and borrowed live host
  `&AiAntigravityUiSessionHandle`. Calling `disconnect()` or dropping the host
  `AiAntigravityUiSessionHandle` revokes authority and synchronously terminates
  the process group without waiting for `turn_timeout` (grants and active turns
  hold only read-only `AiAntigravityUiSessionObserver` handles so internal
  drops never cancel legitimate turns); process termination always completes
  synchronously before the OS-user lease is released. Generic completion,
  autonomous continuation, background workers/retries, raw inference proxies,
  and second prompts on the same run are refused. All
  `AiAntigravityAcpProvider` and `AiAntigravityInteractiveGrantService`
  instances share a process-wide ledger. A failure before invoking the
  launcher releases the reservation and allows a retry with a fresh grant.
  Invoking the launcher consumes the binding even if startup fails or the
  future is dropped before a prompt is sent. This holds across stream EOF,
  drop, and provider replacement. The ledger rejects new bindings with
  `ProviderError::Rejected` at `4,096` reserved or consumed bindings.
  Consumed keys never expire or get evicted in-process. Across full OS
  process restarts, durable run-claim ownership and monotonic lease-generation
  advancement in `OrmAiRunService` prevent reusing an old claim. Rate limits,
  auth loss, crashes, and unknown outcomes stop for manual review with zero
  automatic failover or account rotation.
- **BrokerOnly, strict ACP parsing, fencing, and authoritative usage:** Client
  filesystem and terminal capabilities are disabled; `initialize` must attest
  exclusion of built-in tools, ambient MCP, hooks, plugins, skills, subagents,
  and background work before `session/new`. Only the exact three canonical
  Fixed Broker definitions (`discover`, `describe`, `execute`) are exposed over
  a per-run bound channel; `session/request_permission`, sampling, fs/terminal,
  native tools, and hidden tools fail closed. The provider retains no session
  in which to resume, so a runtime control reply (`FrameworkToolControl`)
  terminates the process before the model receives it, whatever its status
  (`ApprovalPending`, `ConsequentialCallsPaused` or an unrecognized one).
  An application result that merely mentions approval is delivered normally.
  The runtime refuses such a reply first, because no session is retained; the
  adapter's check is a second layer. A configuration update may only repeat the
  pinned model: any other field, known or not, is refused. Every frame uses a strict duplicate-key rejecting JSON parser,
  rejects `"id": null`, enforces 16 MiB/frame, 64 MiB cumulative wire, 65,536
  frames, bounded stderr drain, and `harness_tolerance` (8 KiB and 256
  informational notification caps), serializes writes via shared
  `providers/acp::FencedTransport` + `PoisonUnlessComplete`, and emits checked
  authoritative in-band usage exactly once into `AiUsageRollupService` (no
  fabricated zeros, no quota inference).
- **Always-on control-plane blocks (even when feature is OFF):** Both
  `graphql-orm-ai` and `graphql-orm-ai-harnesses` unconditionally refuse
  Antigravity quota pooling (even empty or 1-element inputs), quota reads,
  in-band quota updates, forged snapshots, stale cache retention, usage-access
  consent, local transcript scanning, multi-instance configurations, reserved
  executable/env aliases (`antigravity`, `antigravity-acp`, `agy`,
  `ANTIGRAVITY_*`), custom driver registry overrides, and unverified generic
  `--version` probing. `AI_SCHEMA_MODULE_VERSION` remains `"0.95.0"` (no data
  migration).
