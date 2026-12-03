---
title: ADR-0016 AI harness control plane and usage rollups
kind: decision
status: draft
owner: workspace-maintainers
last_reviewed: 2026-12-03
review_by: 2027-06-03
supersedes: []
---

# ADR-0016: AI harness control plane and usage rollups

## Context

Hosts integrating `graphql-orm-ai` increasingly want to operate and observe
multiple local AI coding harnesses (such as Codex, Claude Code, Antigravity,
and Grok ACP) alongside API providers, including:

1. Listing supported harnesses installed or registered on the host;
2. Listing each harness's models and supported thinking/reasoning/mode options;
3. Checking for harness updates and optionally triggering an update;
4. Checking which account is signed into each harness instance with an optional
   login flow;
5. Checking upstream subscription/plan quota windows and pooling limits across
   multiple accounts of the same provider;
6. Tracking token usage, cache savings, and cost across models, harnesses,
   time buckets, and authenticated users.

`graphql-orm-ai` already provides parts of (2) and (6):
`ProviderCapabilities::reasoning_effort_profiles` models per-model reasoning
efforts, and `AiUsageEntryRecord` / `AiUsageView` / `OrmAiUsageService` /
`AiPricingPolicyView` record immutable per-call usage attributed to an exact
`AuthPrincipal` (`principal_kind`, `principal_subject`) with `OwnPrincipal` vs.
`WholeScope` access control.

However, `graphql-orm-ai` is a fail-closed, multi-tenant library with strict
security invariants (see `crates/graphql-orm-ai/AGENTS.md` and
[ADR-0004](ADR-0004-authentication-authorization-and-assurance-boundaries.md)):
discovery is not authorization, no arbitrary shell execution is permitted,
executable admission requires explicit deployment policy, and raw bearer or
OAuth credentials must never be persisted in the ORM database. Any control-plane
and driver architecture must preserve those boundaries.

Tracking issues: #1053 (umbrella), #1054 (Phase 1), #1055 (Phase 2), #1056
(Phase 3).

## Decision

Adopt a three-phase, fail-closed architecture separating provider-neutral
control-plane contracts, ORM usage schema/rollup extensions, and concrete
local-CLI harness drivers.

### 1. Driver identity vs. instance identity

- Separate **`AiHarnessDriverKind`** (the harness family, e.g. `codex`,
  `claude_code`, `antigravity`, `grok_acp`, or deployment-registered kinds)
  from **`AiHarnessInstanceId`** (one isolated account/profile configuration of
  a driver).
- Multiple instances of the same driver (for example two Codex accounts or two
  Claude accounts) carry distinct `AiHarnessInstanceId`s, isolated homes/env,
  independent auth state, and independent quota snapshots so credentials and
  rate-limit windows never collide.
- Each instance carries an explicit `AiHarnessUsageAccess` consent state
  (`Unset`, `Allowed`, `Denied`) governing whether host-side probes may read
  that instance's local account/usage state.

### 2. Phase 1 — Additive contracts, traits, and GraphQL surface (`graphql-orm-ai`, `main`)

Add strictly additive, opt-in host-owned traits and redacted GraphQL views with
no persistence or `AI_SCHEMA_MODULE_VERSION` changes:

- **Discovery (`AiHarnessDiscoveryService`):** Returns bounded
  `AiInstalledHarnessView` snapshots (`instance_id`, `driver_kind`,
  `display_name`, `enabled`, `installed`, `observed_version`, `readiness`,
  `capabilities`). Discovery is informational only and grants no execution,
  egress, or tool authority.
- **Model & option catalog (`AiHarnessModelCatalogService`):** Exposes
  `AiHarnessModelCatalogEntry` with typed `AiProviderOptionDescriptor` entries
  (`Select` with semantic `role: Reasoning | Mode | Other`, and `Boolean`),
  generalizing `ModelReasoningEffortProfile` without breaking existing
  `ProviderCapabilities`.
- **Maintenance (`AiHarnessMaintenanceService`):** Exposes
  `AiHarnessUpdateAdvisory` (`current_version`, `latest_version`,
  `update_available`, `install_origin`, `can_auto_update`,
  `manual_command_display_only`, `checked_at`) and serialized `apply_update`
  behind admin authorization and a single-flight lock.
- **Account & login flow (`AiHarnessAccountService`):** Exposes redacted
  `AiHarnessAccountStatusView` (`signed_in`, `account_label`, `plan_tier`,
  `credential_owner`) and a stateful `AiHarnessAuthFlowState` machine
  (`Idle`, `Starting`, `Waiting`, `Verifying`, `Succeeded`, `Failed`,
  `Cancelled`) with typed redacted interactions (`Browser` restricted strictly
  to `https://` or `http://` URLs, `DeviceCode`, `Credentials`, and optional
  bounded `Terminal`).
- **Quota & plan limits (`AiHarnessQuotaService`):** Dedicated lightweight
  limits-only query path returning `AiHarnessQuotaSnapshot` (`checked_at`,
  `credential_fingerprint`, `needs_usage_access`, `zero_spend_cap`,
  `unavailable: Option<Unsupported | ProbeFailed>`, `reset_credits`, and
  `windows` keyed by stable `id`, `kind: Session | Weekly | Monthly | Other`,
  optional `model_ids`, clamped `used_percent`, `resets_at`,
  `window_duration_mins`). Sparse in-band updates merge by window `id`;
  transient `ProbeFailed` retains the last valid snapshot; credential
  fingerprint changes clear stale bars; multi-instance pooling aggregates
  remaining capacity across instances of a driver.

### 3. Credential custody invariant

- Raw OAuth tokens, API keys, refresh tokens, session cookies, and OAuth
  callback codes must **never** be persisted in the ORM database, logs, error
  messages, or GraphQL payloads.
- Credentials remain owned either by the harness's isolated profile directory or
  by an external host secret store / OS keychain.
- Credential-mutating operations serialize per instance and invalidate cached
  quota/account snapshots on completion or logout.

### 4. Phase 2 — Usage sub-channels and SQL rollups (`graphql-orm-ai`)

- Extend usage tracking with `cache_write_input_tokens`,
  `reasoning_output_tokens`, `harness_kind`, `provider_instance_id`, and
  `cache_savings_microunits`, plus a bounded `AiUsageRollupService` /
  `aiUsageRollup` GraphQL query supporting hourly/daily (IANA timezone),
  provider/harness, model, and user grouping alongside top-level
  `distinct_session_count` under existing `AiUsageAccessPolicy`.
- Because `AiUsageView` is currently a public struct without
  `#[non_exhaustive]` and `next/breaking` already uses
  `AI_SCHEMA_MODULE_VERSION = "0.86.0"` (vs. `"0.85.0"` on `main`), modifying
  `AiUsageView` directly targets **`next/breaking`** (verified with
  `cargo semver-checks`); alternatively, strictly additive delivery on `main`
  may keep `AiUsageView` unchanged and expose the new columns only via additive
  nullable DB columns and new rollup/detail view types.

### 5. Phase 3 — Concrete drivers and package boundary

- **Proposed package boundary (awaiting maintainer sign-off):** Introduce a
  separate companion workspace crate `graphql-orm-ai-harnesses` depending on
  `graphql-orm-ai` (`graphql-orm-ai-harnesses -> graphql-orm-ai`, acyclic, no
  dependency from core ORM/storage/backup/router) to house concrete local-CLI
  drivers (Codex, Claude Code, Antigravity, Grok ACP) and any optional local
  transcript scanner. Existing `local-harness`, `provider-codex-app-server`,
  and `provider-grok-acp` features on `graphql-orm-ai` stay in place unless a
  later breaking ADR migrates them.
- **Alternative:** Keep concrete drivers behind opt-in Cargo features on
  `graphql-orm-ai`.

### 6. Explicit maintainer decisions required before implementation

No Phase 1–3 code for security-sensitive surfaces or workspace layout changes
will be merged until the following four decisions are signed off on this ADR:

1. **Maintenance / update execution:** Approve opt-in admin execution of
   fixed, reviewed argv tables per verified install origin (native updater with
   path verification, `npm`, `mise`) under a single-flight lock + post-update
   version/SHA-256 re-probe (refusing wrappers/immutable binaries as
   `manual_command_display_only`), OR restrict Phase 1–3 to advisory-only update
   checks without self-update execution?
2. **Login / account flow:** Approve the redacted stateful login controller
   (`browser` `https?://`-only URLs + loopback/client callback completion,
   `device_code`, `credentials`, and whether bounded `terminal` PTY interaction
   is allowed) with strictly external credential custody (never in the ORM DB),
   OR restrict to read-only signed-in account detection only?
3. **Optional local-transcript usage scanner:** Approve an opt-in,
   consent-gated (`usage_access == Allowed`), bounded read-only scanner for
   local CLI session logs (`$CODEX_HOME`, `$CLAUDE_CONFIG_DIR`,
   `$ANTIGRAVITY_DATA_DIR`) using idempotent `dedupe_key`s attributed to the
   local instance owner, OR limit usage tracking strictly to calls executed
   through `graphql-orm-ai`?
4. **Phase 3 package boundary (updates [ADR-0009](ADR-0009-nine-package-backend-neutral-discovery-boundaries.md) and root `AGENTS.md` if accepted):**
   Approve a new companion crate `graphql-orm-ai-harnesses -> graphql-orm-ai`
   (recommended to keep API-only `graphql-orm-ai` consumers free of CLI
   discovery/updater/OAuth code), OR place drivers behind opt-in features in
   `graphql-orm-ai`?

## Consequences

- Headless API-only consumers of `graphql-orm-ai` do not inherit local CLI
  discovery, OAuth, or self-update dependencies when drivers live behind opt-in
  boundaries (and especially if separated into `graphql-orm-ai-harnesses`).
- Multi-account quota pooling and per-user/per-model hourly usage dashboards
  are first-class, strongly typed, and enforceable under `agql-auth` policies.
- Introducing a tenth workspace crate (if Option 4's recommendation is accepted)
  requires updating root `AGENTS.md`, workspace inventory, and release-policy
  manifests.
- Quota availability varies by upstream provider; drivers without an upstream
  quota interface must report `Unsupported` / `Unavailable` honestly rather
  than synthesizing percentages.

## Supersession

This draft ADR does not supersede any accepted ADR. If accepted with the
recommended companion crate `graphql-orm-ai-harnesses`, it will extend the
workspace package boundary recorded in
[ADR-0009](ADR-0009-nine-package-backend-neutral-discovery-boundaries.md).
After acceptance this file is immutable.
