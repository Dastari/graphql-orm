---
title: "Claude Code local harness provider (#1239)"
kind: plan
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-21
review_by: 2027-06-17
supersedes: []
---

# Plan: Claude Code local harness provider (#1239)

## Outcome

Add `AiClaudeCodeProvider` behind an opt-in `provider-claude-code` feature in
`graphql-orm-ai`, driving the official unmodified `claude` CLI over its
`stream-json` stdio wire protocol while keeping credential custody, process
launching, sandboxing, and whole-tree kill strictly outside the crate.

The adapter registers profile-bound
(`ProviderAdapterId::for_registered_profile(ProviderKind::LocalHarness, profile)`),
allowing side-by-side coexistence with `AiCodexAppServerProvider` and
`AiGrokAcpProvider` in one `AiRuntime`.

## Approved maintainer decisions

- **D1(a) — External credential custody:** Each harness instance uses a
  dedicated service-account `CLAUDE_CONFIG_DIR` signed in via
  `claude auth login`. `graphql-orm-ai` never opens, reads, copies, or proxies
  credentials; `--bare` is strictly forbidden because it disables OAuth and
  forces `ANTHROPIC_API_KEY`.
- **D2 — Direct Rust stream-json wire protocol:** Drive the `stream-json` stdio
  control protocol directly from Rust (mirroring `grok_acp*`), with zero
  Node/Python sidecars, zero new third-party dependencies, and no
  `tokio/process` dependency in `graphql-orm-ai`.
- **D3(a) — Additive usage-details channel:** Record `cache_write_input_tokens`,
  `harness_kind = "claude_code"`, and optional `provider_instance_id` via a
  crate-private per-dispatch channel into
  `AiBudgetService::reconcile_with_usage_details`, keeping
  `ProviderEvent::Usage` unchanged and `AI_SCHEMA_MODULE_VERSION` at `"0.95.0"`.
- **D4 — Two-slice rollout and strict fail-closed scope:**
  - **Slice A (run-scoped):** `--no-session-persistence`, `BrokerOnly`, exact
    argv/env denylists, exact version allow-list, init attestation, 3-tier
    tolerance, SDK-MCP broker, `FencedTransport`, D3(a) usage attribution,
    and CI provider + multi-harness coexistence lanes.
  - **Slice B (follow-up):** retained sessions (`--session-id` / `--resume`),
    approval park/resume, authoritative deletion (`AiClaudeCodeDeletionService`),
    in-band quota observer, and `graphql-orm-ai-harnesses` CLI re-verification.
  - `SandboxedWorkspace` (native Bash/Edit/Read/Web tools and `can_use_tool`
    approval bridging) is out of scope and tracked as a separate follow-up.
  - Any foreign model key in `result.modelUsage` fails closed.
- **Closed `2.1.351`-only built-in descriptor allowlist (approved):**
  Coordinator/maintainer explicitly approved admitting `claude 2.1.351`'s four
  built-in agents (`claude`, `Explore`, `general-purpose`, `Plan`) and six
  `builtin` plugins (`cc-plugin-agents-md`, `cc-plugin-privacy`,
  `cc-plugin-plugin-authoring`, `cc-plugin-flag-gate`, `cc-plugin-flag`,
  `cc-plugin-verbs`, each requiring `path == "builtin"` and
  `source == "<name>@builtin"`) strictly pinned to version `2.1.351`. Any other
  CLI version, plugin source/path, or agent/plugin name fails closed.

## Non-goals

- `SandboxedWorkspace` or bridging `can_use_tool` / `hook_callback`.
- Replacing or changing the HTTP `provider-anthropic` adapter; raw thinking is
  never mapped to `ReasoningSummaryDelta`.
- Any Node/Python Agent SDK sidecar or credential reading/copying.
- Plugins, hooks, skills, subagents, Chrome, remote-control, cloud, worktrees,
  IDE, fallback models, or `--bare`.
- Making `graphql-orm-ai-harnesses` a dependency of `graphql-orm-ai`.

## CLI flag and offline handshake verification (`claude 2.1.351`)

Read-only verification of `claude --help` on `2.1.351 (Claude Code)` confirmed:
`-p`, `--verbose`, `--input-format stream-json`, `--output-format stream-json`,
`--replay-user-messages`, `--include-partial-messages`, `--model`, `--effort`
(`low`, `medium`, `high`, `xhigh`, `max`), `--system-prompt`,
`--system-prompt-snapshot on`, `--tools ""`, `--restricted`, `--safe-mode`,
`--setting-sources ""`, `--settings`, `--strict-mcp-config`, `--mcp-config`,
`--allowedTools`, `--permission-mode dontAsk`, `--permission-prompts none`,
`--disable-slash-commands`, `--no-chrome`, `--prompt-suggestions false`, and
`--no-session-persistence`. `--max-turns` is not listed in `--help` on 2.1.351,
so turn/round bounds are enforced in the wire protocol state machine.

An offline, zero-credential, network-isolated Bubblewrap probe
(`bwrap --unshare-net --unshare-pid --unshare-ipc --unshare-uts --die-with-parent --new-session --clearenv`
with empty temporary `HOME`, `CLAUDE_CONFIG_DIR`, and `cwd` against the
resolved `2.1.351` binary) verified all four launch profiles through
`AiClaudeCodeWireProcess` without host credentials, network, or paid inference:
1. Default brokered MCP
2. Default empty-MCP
3. `--include-partial-messages` brokered MCP
4. `--include-partial-messages` empty-MCP

Verified observations across all four profiles:
- `2.1.351` emits `system/ui_invalidate` (carrying `written_at`) and, under
  `--include-partial-messages`, `system/status` (`status: "requesting"` with
  `written_at`). Both are handled explicitly in `notifications.rs` without
  broadening `harness_tolerance`, and `system/status` validates `status`
  strictly (refusing `"compacting"` as `ProtocolSideInference` and unknown
  values as `ProtocolViolation`).
- `2.1.351` sets `"flush": true` on inbound MCP `control_request` envelopes,
  answers host `initialize` before `notifications/initialized` and `tools/list`
  finish, echoes host MCP `control_response` frames back on stdout, and emits
  `system/init` before `user` (`isReplay: true`) in all four profiles.
- Even under `--tools "" --restricted --safe-mode --setting-sources ""`,
  `2.1.351` reports four built-in agent descriptors (`claude`, `Explore`,
  `general-purpose`, `Plan`) and six `builtin` plugin descriptors
  (`cc-plugin-agents-md`, `cc-plugin-privacy`, `cc-plugin-plugin-authoring`,
  `cc-plugin-flag-gate`, `cc-plugin-flag`, `cc-plugin-verbs`). These are
  admitted strictly via the approved closed, version-pinned `2.1.351`-only
  allowlist; any other agent, plugin, non-`builtin` source/path, or CLI version
  fails closed.
- Both brokered profiles reported exact `tools: ["mcp__broker__read_record"]`
  and `mcp_servers: [{"name":"broker","status":"connected","source":"sdk"}]`;
  both empty-MCP profiles reported `tools: []` and `mcp_servers: []`; all four
  profiles reached `ResponseStarted` and terminated cleanly with the expected
  `authentication_failed` refusal (`ProviderError::Rejected`, 0 responder
  calls, no usage, no `ProtocolViolation`).
- Streamed partial deltas enforce **bidirectional** streamed-to-final
  reconciliation (every streamed message must reach `message_stop` and every
  streamed block must match by kind and exact content in final `assistant`
  frame(s) before `result` can complete) and sequential per-`message.id` block
  accumulation across multi-frame `assistant` messages (supporting split
  per-block frames in both partial and default modes while failing closed on
  conflicts or omissions).

## Acceptance gates

### Slice A (run-scoped `BrokerOnly`)

- Deterministic in-memory fake transport/factory tests covering golden NDJSON
  transcripts, canonical argv snapshot, forbidden flags (`--bare` et al.) and
  env vars, fingerprint identity, init attestation failures (pre- and
  post-dispatch), 3-tier tolerance (drop informational fields, drop 256 unknown
  notifications and refuse 257th, hard-refuse unknown control requests,
  `can_use_tool`, `hook_callback`, non-broker `tool_use`, `compact_boundary`,
  unknown `result.subtype`/`stop_reason`/content block/token counter, foreign
  `modelUsage`), SDK-MCP broker (outer/inner replay refusal, unoffered tool,
  `InvalidToolCall`, ceilings, last tool slot durable `tool_call_limit_reached`,
  full executor path), `FencedTransport` write-fence poisoning and cancel/launch
  races, usage arithmetic + over-estimate + deduped `message.id` + D3(a)
  `AiUsageEntryRecord` attribution, `codex_grok_and_claude_register_side_by_side`
  coexistence, credential-custody sentinel redaction, and an ignored Unix-only
  manual live `--version` probe.
- Provider lane (`provider-claude-code`) and multi-harness coexistence sub-lane
  (`sqlite,provider-codex-app-server,provider-grok-acp,provider-claude-code`
  filtered to `adapter_identity`) passing `test`, `clippy`, and `doc`, plus
  `postgres` and `mssql` compile lanes, SemVer check, inventory, docs, supply
  chain, and release-policy checks.

### Slice B (retained sessions, approval park/resume, deletion, harnesses)

- Retained cursor binding with `--session-id` / `--resume`, per-session private
  cwd, `AiClaudeCodeDeletionService` with authoritative absence proof,
  `excluded_session_ids` accessor, quota observer, and `graphql-orm-ai-harnesses`
  CLI verification (`2.1.353` verified in `graphql-orm-ai-harnesses` `0.12.1`).

## Current checkpoint

Slice A and the optional [Slice B quota observer](../../../../crates/graphql-orm-ai/docs/local-harness.md#claude-code-quota-observations)
are implemented behind `provider-claude-code`. AI 0.430.3 tests interleaved
assistant frames with scripted transcripts. A matching frame after its block
closes can precede `message_stop`. The adapter rejects frames for a still-open
block and refuses to settle inconsistent usage. `graphql-orm-ai-harnesses`
`0.12.1` re-verified the reviewed `claude` control-plane subcommands
(`--version`, `update`, `auth status --json`, `auth logout`) and offline
signed-out `auth status --json` schema against `2.1.353 (Claude Code)`.

AI 0.432.0 adds opt-in
[retained sessions](../../../../crates/graphql-orm-ai/docs/local-harness.md#claude-code-retained-sessions),
`AiClaudeCodeDeletionService` and `excluded_session_ids`, tested with scripted
transports. The on-disk layout and resume behavior were observed offline and
signed out on `2.1.351`. Actual CLI frame order, usage snapshots, resumed-turn
usage totals and the full set of files a signed-in session writes still need
confirmation from a sanitized authenticated transcript. Approval park/resume
remains open under #1239.
