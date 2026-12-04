---
title: AI harness control plane and usage rollups plan
kind: plan
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-04
review_by: 2027-06-04
supersedes: []
---

# AI harness control plane and usage rollups

Execution plan for [ADR-0016](../../../decisions/ADR-0016-ai-harness-control-plane-and-usage-rollups.md)
(tracking issues `#1053` umbrella, `#1054` Phase 1, `#1055` Phase 2, `#1056` Phase 3).

## Outcome

Deliver a three-phase, fail-closed, multi-tenant AI harness control plane and
usage-rollup architecture:

1. **Phase 1 (`#1054`, `graphql-orm-ai`, `main`):** Strictly additive
   provider-neutral traits, validated identity/URL/quota/update contracts, and
   authenticated composable GraphQL roots (`AiHarnessQueryRoot`,
   `AiHarnessMutationRoot`) with no ORM persistence changes.
2. **Phase 2 (`#1055`, `graphql-orm-ai`):** Usage sub-channels
   (`cache_write_input_tokens`, `reasoning_output_tokens`, `harness_kind`,
   `provider_instance_id`, `cache_savings_microunits`), bounded SQL rollup
   queries (`aiUsageRollup`), and an opt-in, consent-gated external usage
   ingestion contract.
3. **Phase 3 (`#1056`, companion crate `graphql-orm-ai-harnesses`):** Concrete
   local-CLI harness drivers (Codex, Claude Code, Antigravity, Grok ACP),
   verified self-update executor, and deferred opt-in `local-transcript-scan`
   isolated from headless API-only consumers of `graphql-orm-ai`.

## Non-goals

- Persisting raw OAuth tokens, refresh tokens, API keys, session cookies, or
  OAuth callback codes in the ORM database.
- Arbitrary shell execution, user-supplied updater commands/arguments, or
  unverified process launching.
- Pulling local-CLI discovery, OAuth callback, or self-updater dependencies
  into headless `graphql-orm-ai` consumers.
- Adding application-specific tenant policy, consumer names, or deployment
  topology into workspace crates.

## Dependencies

- Accepted rationale and workspace-boundary contract in
  [ADR-0016](../../../decisions/ADR-0016-ai-harness-control-plane-and-usage-rollups.md).
- External `agql-auth` principal and authorization primitives.
- Existing `graphql-orm-ai` control-plane root isolation
  (`ai_control_plane_root_fields()`), `AiUsageAccessPolicy`, and schema-module
  versioning rules.

## Acceptance gates

### Phase 1 (`#1054`)

- All 15 GraphQL resolvers on `AiHarnessQueryRoot` and `AiHarnessMutationRoot`
  enforce `Arc<dyn AiHarnessControlPlaneAccessPolicy>` fail-closed before
  invoking any host service, and register in `ai_control_plane_root_fields()`
  in both camelCase and PascalCase builds.
- List and pooled queries (`aiHarnesses`, `aiHarnessQuotas`,
  `aiHarnessPooledQuota`) authorize scope-level listing (`instance_id == None`)
  first and then filter every returned row through `Some(&instance_id)`,
  dropping denied rows before validation or pooling.
- Live sign-in material (`interaction`) is projected only to
  `ManageAccountAuth` principals; `statusMessage` forbids URLs, device user
  codes, credential prompts, and terminal output, backed by deterministic
  contract validation (`validate_status_message_contract`).
- Secret inputs (`callbackPayload`, credential `entries`/`value`) carry
  `#[graphql(secret)]` and omit `Debug`/`Clone`, with OpenTelemetry tracing
  limitations documented alongside `setAiProviderCredential`.

### Phase 2 (`#1055`)

- Additive usage sub-channels, bounded `aiUsageRollup` grouping, and
  consent-gated (`AiHarnessUsageAccess::Allowed`) idempotent external usage
  ingestion respect `AiUsageAccessPolicy` and SemVer compatibility rules.

### Phase 3 (`#1056`, mandatory security preconditions)

Phase 3 concrete drivers, self-update execution, and any live subscription
surface are gated on all of the following preconditions:

- **`NativeInstaller` binary binding (allowlist, not name denylist):**
  `NativeInstaller` update execution must bind to the instance's discovered
  harness binary — canonicalized path equal to the discovered binary path plus
  spawn-time SHA-256 verification against `observed_binary_sha256` (or a
  driver-pinned updater digest) — or use a strict per-driver static allowlist
  of updater basenames.
- **Fixed per-origin argv templates (no free args):** replace free-form
  `npm`/`mise` argument lists with fixed per-origin argv templates (for
  example `npm install -g --ignore-scripts <pkg>@<version>` — or an explicit
  recorded decision if lifecycle scripts are required — and
  `mise upgrade <tool>`), rejecting `exec`/`x`/`run`/`--script-shell`/`-c`,
  and explicitly handling `npm.cmd` on Windows.
- **Spawn-time filesystem checks:** before spawning any updater or driver
  executable, verify on the real file that it is a regular file, not a
  symlink, not group- or world-writable, owned by root or the service user
  inside a trusted parent directory, and free of Windows trailing dots/spaces,
  8.3 short names, or alternate data streams.
- **Per-event subscription authorization:** any future live auth-flow or quota
  subscription must re-evaluate `AiHarnessControlPlaneAccessPolicy` on every
  emitted event (not only at subscribe time), including re-checking
  `ManageAccountAuth` before emitting any `interaction` sign-in material.
- **Workspace boundary update:** adding `crates/graphql-orm-ai-harnesses`
  updates root `AGENTS.md`, `Cargo.toml`, release-policy scripts, and the
  generated workspace inventory in the same PR.

## Current checkpoint

Phase 1 contracts, traits, quota math, composable GraphQL roots, and review
follow-ups (`#1066` and its stacked policy/docs follow-up) are implemented in
`graphql-orm-ai` (`crates/graphql-orm-ai/src/harness_control_plane/` and
[AI harness control plane reference](../../../../crates/graphql-orm-ai/docs/harness-control-plane.md)):
list and pooled queries enforce scope-level `None` checks plus per-instance
`Some(&instance_id)` row filtering, `statusMessage` enforces the deterministic
non-sign-in-material contract, and `OpenTelemetry` secret-variable warnings are
documented. Phase 1 spawns no processes. Phase 2 (`#1055`) and Phase 3
(`#1056`) have not started and remain gated on the acceptance criteria above.
