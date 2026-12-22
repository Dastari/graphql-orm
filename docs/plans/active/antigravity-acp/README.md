---
title: "Antigravity ACP agent and control-plane support (#1240)"
kind: plan
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-21
review_by: 2027-06-17
supersedes: []
---

# Plan: Antigravity ACP agent and control-plane support (#1240)

## Outcome

Add an opt-in, profile-bound, interactive human-only Antigravity ACP provider
(`local_harness:acp:antigravity`) behind `provider-antigravity-acp` in
`graphql-orm-ai` on top of a narrow internal shared ACP core (`providers/acp`),
paired with strict always-on single-instance, zero-pooling, zero-quota, and
zero-scanning enforcement in both `graphql-orm-ai` and
`graphql-orm-ai-harnesses` (`graphql-orm-ai-harnesses -> graphql-orm-ai`).

Keep production admission **closed** (empty reviewed official binary allowlist)
until an audited official `antigravity-acp` release proves exact binary digest,
fixed argv, `BrokerOnly` native isolation, personal OAuth semantics, and
authoritative in-band usage accounting.

## Non-goals

- Raw model proxying, HTTP inference endpoints, headless `-p` wrappers, or
  unsupervised/background agent loops.
- Reading, copying, decrypting, fingerprinting, or proxying Antigravity OAuth
  tokens or vendor credential stores from host code.
- Multi-instance Antigravity deployments, multi-account quota pooling, account
  rotation, automated failover, quota scraping, or local transcript scanning.
- `SandboxedWorkspace`, native shell/file/network tool execution, or native
  permission bridging.
- Persisting new database entities, columns, indexes, or schema migrations
  (`AI_SCHEMA_MODULE_VERSION` remains `"0.95.0"`).

## Dependencies

- `graphql-orm-ai` exact `ProviderAdapterId` / `ProviderAdapterMap` routing and
  `providers/harness_tolerance.rs` (#1036).
- Shared internal `providers/acp` primitives (`FencedTransport`,
  `PoisonUnlessComplete`, bounded framing, strict duplicate-key rejecting JSON
  parser, literal prompt framing, and sealed `AcpHarnessProfile`) shared with
  `provider-grok-acp` without regressing Grok semantics.
- Official reviewed `antigravity-acp` artifact evidence (platform, SHA-256,
  exact `--version` output, fixed argv, `BrokerOnly` isolation proof, personal
  OAuth proof, and authoritative usage proof) before adding any production
  manifest entry.

## Acceptance gates

### Slice A (run-scoped interactive-only provider & always-on control-plane enforcement)

- Opt-in `provider-antigravity-acp` feature in `graphql-orm-ai` independent of
  Grok, Codex, Claude Code, generic `local-harness`, and HTTP features;
  `AI_SCHEMA_MODULE_VERSION` pinned at `"0.95.0"`.
- Closed production allowlist (`REVIEWED_OFFICIAL_RELEASES = &[]`) failing
  closed with `AiProviderLaunchRefusal::VersionUnsupported`.
- Synthetic-fixture tests proving:
  - Official executable verification (absolute trusted path, non-symlink regular
    non-script executable, safe owner/non-writable ancestry, hash-before-probe,
    swap detection, version-suffix refusal, unsupported OS/mutable path refusal).
  - Closed request validation (`ModelRequest::validate`, non-empty `instructions`,
    `output_schema`, `StatelessReplay`/retained `continuation`, `reasoning_summary`,
    `reasoning_effort`, missing/zero/excessive `maximum_output_tokens`, widened
    tools, and `conservative_egress_bytes()` input ceiling).
  - Minimal cleared environment (`env_clear`), `oauth-personal` only, zero
    credential/token/callback/URL relay or leakage in errors/`Debug`.
  - Single foreground owner, strict one-process invariant (pre-launch session
    preparation, synchronous termination on drop even without a Tokio runtime,
    dropped launch and late-install cleanup before lease release), mandatory
    cross-process OS-user `flock` (`O_NOFOLLOW`, non-world-writable parent,
    deterministic user-derived lock path in registration fingerprint), public
    pre-issuable one-use host interactive authorization grants (`UserSession`
    principal, `AiScope`, session/run/attempt/lease-generation, adapter,
    canonical input digest, expiry, and active UI session with disconnect-race
    elimination and zero direct-call bypass), pre-prompt release-admission
    recheck, and owner-only `interrupt_run` / `close_run` / single-prompt
    enforcement.
  - `BrokerOnly` isolation attestation before `session/new`, exact three
    canonical Fixed Broker definitions, denial of `session/request_permission`,
    sampling, fs/terminal, native tools, hidden/uncorrelated `tool_call` and
    `tool_call_update` notifications, duplicate keys, `id: null`, wrong session,
    model and configuration drift, background work, compaction, and termination
    on any runtime control reply before the model receives it.
  - `FencedTransport` + `PoisonUnlessComplete` (asserting both session fence
    poisoning and kill spy with zero post-poison cancel/close bytes), bounded
    process-group reaping, bounded stderr draining, split frames and partial
    EOF, 16 MiB/64 MiB/65,536 wire caps, 8 KiB/256 unknown informational
    notification caps, and once-only checked authoritative 5-channel usage
    reaching `AiUsageRollupService`.
- Always-on enforcement (even when `provider-antigravity-acp` is OFF) blocking
  multiple Antigravity instances, reserved executable/env aliases, custom
  driver registry overrides and reserved driver kind aliases (`antigravity`,
  `agy`, `antigravity_acp`, `antigravity-acp`), generic unverified discovery
  probing, quota pooling (including empty/1-element inputs), quota
  updates/reads, forged snapshots, stale cache retention, usage-access consent,
  auto-updates, and local transcript scanning while keeping Codex/Claude/Grok
  unaffected.
- Standalone `provider-antigravity-acp` and 4-harness coexistence CI lanes
  (`codex + grok + claude + antigravity`), backend checks (`postgres`, `mssql`),
  documentation, inventory, supply-chain, and release-policy checks passing.

### Slice B (follow-up: pre-enablement launch hardening, verified retention, deletion, and management)

The following pre-enablement gates remain **open** and must be closed before
any official release entry is added to `REVIEWED_OFFICIAL_RELEASES`:

- Official reviewed `antigravity-acp` release artifact evidence for binary
  digest, argv, `BrokerOnly` isolation, `oauth-personal`, and authoritative
  usage.
- Compile and runtime verification of the macOS read-only mount (`ST_RDONLY`)
  launch path on a macOS host (source-reviewed in AI `0.431.1`; Linux
  `/proc/self/fd/<fd>` path is runtime-verified with compiled native binaries).
- Verified resume + authoritative idempotent deletion / confirmed absence proof
  before enabling retained sessions (`provider_session/*`) or parked broker
  approvals.
- Verified read-only management probes in `graphql-orm-ai-harnesses` gated by
  host authorization and exclusive instance locking, keeping credential access,
  quota scraping, and transcript scanning permanently prohibited.

## Current checkpoint

- **2026-12-21** — Slice A was implemented in AI `0.426.0` and harnesses `0.12.0`.
  Slice B added asynchronous image verification and a bounded version probe
  (`0.429.2`), private child stdio with a 16 MiB line cap, resumable reads,
  fenced writes and concurrent 64 KiB stderr discard (`0.429.3`), and private
  child-guard transfer (`0.430.2`). AI `0.431.1` wires verified
  descriptor-based execution (Linux `/proc/self/fd/<fd>` requiring kernel
  `procfs` with `PROC_SUPER_MAGIC` verification and inode metadata checks;
  source-reviewed macOS `ST_RDONLY` mount check), fences spawn cancellation
  across queued, in-flight, and post-transfer handoff under the OS-user lease,
  and connects `AntigravityProductionLauncher` to `ChildGuard` with the
  provider's `turn_timeout` frame deadline. Compiled native binary tests on
  Linux prove unlink/swap inode immunity, clean `argv[0]`/env/no-leaked-FD,
  frame timeout reaping, spawn cancellation fencing, and provider disconnect
  cleanup. AI `0.433.0` repairs the adapter's approval check. It
  compared the reply with a status the runtime never sends, so it never matched.
  No approval reached a model: the runtime already refuses control replies when
  no session is retained. The adapter now recognizes the runtime's own control
  replies and refuses every status, as a second layer. A configuration update
  may only repeat the pinned model (exact fields), and the OS-user lease unlocks
  its file explicitly when it ends (#1709). Provider-level tests
  now cover sampling, permission, file and terminal requests, `id: null`,
  background work, compaction, and session, model and configuration drift. These
  gates were listed for Slice A without Antigravity tests before this version.
  All transcripts are synthetic. Official release evidence, macOS compile/runtime verification,
  verified retention/deletion, and management probes remain open under #1240.
  `REVIEWED_OFFICIAL_RELEASES` remains empty, production launches still
  return `VersionUnsupported`, and `AI_SCHEMA_MODULE_VERSION` stays at `"0.95.0"`.
