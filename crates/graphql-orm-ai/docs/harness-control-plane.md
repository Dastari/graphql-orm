---
title: "AI Harness Control Plane"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-04
review_by: 2027-06-04
supersedes: []
---

# AI Harness Control Plane

Phase 1 of the provider-neutral AI harness control plane
([ADR-0016](../../../docs/decisions/ADR-0016-ai-harness-control-plane-and-usage-rollups.md),
tracked in [the active initiative plan](../../../docs/plans/active/ai-harness-control-plane/README.md))
adds strictly additive, host-owned traits and composable GraphQL roots
(`AiHarnessQueryRoot` and `AiHarnessMutationRoot`) with no ORM persistence or
`AI_SCHEMA_MODULE_VERSION` changes.

## Scope-level vs. per-instance authorization

Every resolver on `AiHarnessQueryRoot` and `AiHarnessMutationRoot` enforces
`Arc<dyn AiHarnessControlPlaneAccessPolicy>` from GraphQL schema context before
invoking any host service, failing closed with `AI_FORBIDDEN` when no policy is
installed or when access is denied.

- **Single-instance operations** pass `Some(&instance_id)` to
  `AiHarnessControlPlaneAccessPolicy::can_access_harness`.
- **List and pooled queries** (`aiHarnesses` with `ReadDiscovery`;
  `aiHarnessQuotas` and `aiHarnessPooledQuota` with `ReadQuota`) perform a
  two-stage check:
  1. **Scope-level list permission (`instance_id == None`):** gates entry to
     the list or pooled query in `scope`. Returning `false` denies the query
     with `AI_FORBIDDEN` before calling the service.
  2. **Per-instance row filtering (`instance_id == Some(&id)`):** every
     instance returned by the service (up to `MAX_AI_HARNESS_INSTANCES`) is
     checked individually, and denied rows are dropped before validation or
     pooling. `aiHarnessPooledQuota` aggregates counts, remaining percentages,
     and reset timestamps strictly over permitted instances.

Hosts enforcing per-instance grants should allow `instance_id == None` only for
principals permitted to list within `scope` and enforce exact instance checks
when `instance_id` is `Some(_)`. Hosts that forbid scope-level listing should
return `false` for `None`.

## Account status, auth flows, and `statusMessage`

`aiHarnessAuthFlow` projects live interactive sign-in material (`interaction`,
carrying browser authorization URLs, device `userCode` values, credential
prompts, or bounded terminal excerpts) **only** when the principal holds
`AiHarnessControlPlaneAction::ManageAccountAuth`. Principals holding only
`ReadAccountStatus` receive status metadata with `interaction = null`.

Because `statusMessage` (`AiHarnessAuthFlowState::status_message`) is forwarded
unchanged to `ReadAccountStatus` principals:

- Drivers implementing `AiHarnessAccountService` must **never** place URLs,
  device user codes, credential prompts, or terminal output in `statusMessage`.
- All interactive sign-in material belongs exclusively in the
  `ManageAccountAuth`-gated `interaction` field.
- `AiHarnessAuthFlowState::validate` automatically runs the deterministic
  `validate_status_message_contract` check (refusing `http://`/`https://` URLs
  and echoes of active `interaction` URLs, device user codes, or terminal
  excerpts without heuristic redaction). Driver contract tests can also call
  `validate_status_message_contract()` directly.

## Secret-bearing GraphQL inputs and OpenTelemetry warning

Raw OAuth tokens, refresh tokens, API keys, session cookies, and callback codes
are never persisted in the ORM database or returned by control-plane views.
Write-only GraphQL inputs (`callbackPayload` on
`SubmitAiHarnessAuthCallbackInput`, `entries` and `value` on
`SubmitAiHarnessAuthCredentialsInput`, and `credential` on
`SetAiProviderCredentialInput`) are marked `#[graphql(secret)]` and omit
`Debug`/`Clone`, so `async-graphql`'s `Logger` and `Tracing` extensions redact
them as `<secret>`.

**OpenTelemetry warning:** upstream `async_graphql::extensions::OpenTelemetry`
records raw request variables (`graphql.variables`) and raw query source
(`graphql.source`) on spans at span start before redaction, so secret-marked
variables reach traces. Hosts must **not** enable
`async_graphql::extensions::OpenTelemetry` on schemas composing harness
control-plane or provider-credential roots, or must scrub `graphql.variables`
and `graphql.source` attributes before export.

## Maintenance and Phase 3 gates

Phase 1 defines verified install-origin advisories and `AiHarnessUpdateArgvPlan`
name validation only; it spawns no processes. Concrete local-CLI drivers and
self-update executors are deferred to Phase 3 (`graphql-orm-ai-harnesses`) and
gated on the binary-binding, per-origin argv template, spawn-time file check,
and subscription per-event authorization requirements recorded in the
[active AI harness control plane plan](../../../docs/plans/active/ai-harness-control-plane/README.md).
