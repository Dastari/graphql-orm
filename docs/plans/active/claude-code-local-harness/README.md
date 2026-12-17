---
title: "Claude Code local harness provider (#1239)"
kind: plan
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-17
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
(`bwrap --unshare-net --clearenv` with empty temporary `HOME`,
`CLAUDE_CONFIG_DIR`, and `cwd` against the resolved `2.1.351` binary) verified
both brokered and empty-MCP handshakes without host credentials, network, or
paid inference:
- `2.1.351` emits `system/ui_invalidate` (carrying `written_at`), sets
  `"flush": true` on inbound MCP `control_request` envelopes, answers host
  `initialize` before `notifications/initialized` and `tools/list` finish, and
  echoes host MCP `control_response` frames back on stdout.
- Even under `--tools "" --restricted --safe-mode --setting-sources ""`,
  `2.1.351` reports four built-in agent descriptors (`claude`, `Explore`,
  `general-purpose`, `Plan`) and six `builtin` plugin descriptors
  (`cc-plugin-agents-md`, `cc-plugin-privacy`, `cc-plugin-plugin-authoring`,
  `cc-plugin-flag-gate`, `cc-plugin-flag`, `cc-plugin-verbs`). These are
  admitted strictly via a closed, version-pinned allowlist for `2.1.351` only;
  any other agent, plugin, non-`builtin` path, or CLI version fails closed.
- The brokered probe reported exact `tools: ["mcp__broker__read_record"]` and
  `mcp_servers: [{"name":"broker","status":"connected","source":"sdk"}]` and
  terminated offline with the expected `no_credential` API error.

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
  CLI verification (`2.1.351`).

## Current checkpoint

- **2026-12-17:** Slice A implemented in `graphql-orm-ai` `0.425.0` behind
  `provider-claude-code` (`AI_SCHEMA_MODULE_VERSION` remains `"0.95.0"`). Slice
  B remains pending as the follow-up PR.
