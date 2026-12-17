---
title: "Antigravity ACP agent and control-plane support (#1240)"
kind: plan
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-17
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
  - Minimal cleared environment (`env_clear`), `oauth-personal` only, zero
    credential/token/callback/URL relay or leakage in errors/`Debug`.
  - Single foreground owner, nonblocking exclusive OS-user lease, atomic
    one-use host interactive authorization grant bound to principal, scope,
    run, adapter, input digest, and active UI session (with disconnect
    revocation and zero direct-call bypass).
  - `BrokerOnly` isolation attestation before `session/new`, exact three
    canonical Fixed Broker definitions, denial of `session/request_permission`,
    sampling, fs/terminal, native tools, hidden tools, duplicate keys,
    `id: null`, wrong session, model drift, and Slice A approval-required safe
    termination.
  - `FencedTransport` + `PoisonUnlessComplete`, bounded process-group reaping,
    bounded stderr draining, 16 MiB/64 MiB/65,536 wire caps, 8 KiB/256 unknown
    informational notification caps, and once-only checked authoritative usage.
- Always-on enforcement (even when `provider-antigravity-acp` is OFF) blocking
  multiple Antigravity instances, reserved executable/env aliases, custom
  driver registry overrides, generic unverified discovery probing, quota
  pooling (including empty/1-element inputs), quota updates/reads, forged
  snapshots, stale cache retention, usage-access consent, auto-updates, and
  local transcript scanning while keeping Codex/Claude/Grok unaffected.
- Standalone `provider-antigravity-acp` and 4-harness coexistence CI lanes
  (`codex + grok + claude + antigravity`), backend checks (`postgres`, `mssql`),
  documentation, inventory, supply-chain, and release-policy checks passing.

### Slice B (follow-up: verified retention, deletion, and management)

- Official reviewed `antigravity-acp` release artifact evidence for binary
  digest, argv, `BrokerOnly` isolation, `oauth-personal`, and authoritative
  usage.
- Verified resume + authoritative idempotent deletion / confirmed absence proof
  before enabling retained sessions (`provider_session/*`) or parked broker
  approvals.
- Verified read-only management probes in `graphql-orm-ai-harnesses` gated by
  host authorization and exclusive instance locking, keeping credential access,
  quota scraping, and transcript scanning permanently prohibited.

## Current checkpoint

- **2026-12-17:** Slice A implemented in `graphql-orm-ai` `0.426.0` and
  `graphql-orm-ai-harnesses` `0.12.0` with `AI_SCHEMA_MODULE_VERSION` pinned at
  `"0.95.0"` and the production official-binary allowlist closed/empty pending
  audited official release evidence. Slice B remains open for verified
  official release evidence and retention/management gates.
