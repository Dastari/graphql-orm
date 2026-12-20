---
title: "Read-only AI budget, usage and profile projections (#1657)"
kind: plan
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-20
review_by: 2027-06-18
supersedes: []
---

# Read-only AI budget, usage and profile projections

## Outcome

[Issue #1657](https://github.com/Dastari/graphql-orm/issues/1657) asks which
additional AI reads a host could compose with its own generated schema. This
proposal extends the [five existing summaries](../../../../crates/graphql-orm-ai/docs/policy-safe-projections.md)
only where a durable row, a bounded query and an explicit read authority agree.
The two administrative lists below are approved as separate opt-ins.
Both remain off by default.

## Approved scope

Start with two independently enabled administrative lists. Each request must
carry one exact scope validated by the host. Bind that scope to the AI handle
and current principal before any lookup, including by ID. A client-supplied
filter cannot establish authority. If a composed host cannot supply a trusted
scope, keep the existing service read.

| List | Approved output | Additional read authority |
| --- | --- | --- |
| `AiBudgetPolicySummary` | ID, interval, enabled flag, update time and configured ceilings for input tokens, output tokens, tool units, image units, cost microunits and runs | `ReadBudgetPolicies` for the exact scope |
| `AiProviderProfileSummary` | ID, provider kind, enabled flag and update time | `ReadProviderProfiles` for the exact scope |

Use the [configuration policy](../../../../crates/graphql-orm-ai/src/configuration/access.rs)
for these actions, alongside the common checks below. Begin with scope-wide
budget policies only. Exclude principal-specific policies, inconsistent
principal pairs and provisioner metadata. A null tenant on a budget policy can
match many tenants during enforcement. Never expand it into tenant-specific
reads. A tenant-bound principal must never see a null tenant. Require an explicit
exact-scope grant for a principal without a tenant. Keep the
[budget](../../../../crates/graphql-orm-ai/src/orm_configuration/budget_policies.rs)
and [profile](../../../../crates/graphql-orm-ai/src/orm_configuration/provider_profiles.rs)
read bounds of 100 rows per scope, including their overflow refusal. A client
page size must not bypass that check.

Limit filters to ID and enabled state, and use a stable ID order. Do not map
display names, endpoints, credentials or their presence, data policies, limits
blobs, routing settings, key references, content-protection state or audit
fields. Leave administrative details in the existing service views.

## Other reads

- **Usage.** Evaluate a separate `AiUsageSummary` over settled internal usage
  only. Start with ID, creation time and token, image and tool counts. Omit
  billing amounts until the intended audience is confirmed. Intersect
  [usage authority](../../../../crates/graphql-orm-ai/src/usage.rs) with scope
  access. `Denied` returns no data. `OwnPrincipal` requires an exact principal
  kind and subject match in SQL and on every returned row. `WholeScope` still
  requires the same scope and tenant. Preserve the
  [existing read bounds](../../../../crates/graphql-orm-ai/src/orm_usage.rs).
  For session-linked facts, also require a currently readable owning session.
  Keep reservation, run, session, principal, model and instance identifiers
  private. Leave external ingestion and rollups on their dedicated services.
- **Capacity and quota.** A ceiling cannot tell a caller how much is left.
  Keep [capacity calculations](../../../../crates/graphql-orm-ai/src/orm_configuration/budget_capacity.rs)
  with the service that accounts for reservations, committed usage and
  truncation. Keep plan quota on the host-owned
  [quota service](../../../../crates/graphql-orm-ai/src/harness_control_plane/quota/service.rs).
  Preserve unsupported and unavailable results. Never infer quota from usage
  or trigger transcript scans. Neither read needs a new persistence table.
- **Tool calls.** Defer `AiToolCallSummary` until a consumer identifies a
  lifecycle read that the existing summaries cannot answer. If needed, review
  just ID, state, creation and completion times. Require a readable run and
  its live, owned session in the same tenant, plus explicit tool metadata
  authority. Suppress missing or mismatched parents. Exclude tool identity,
  risk, classification, arguments, outputs, hashes, provider identifiers,
  approval bindings, provenance and correlation data. A tool-call ID
  visible on an approval grants no tool-call access.

## Dependencies and non-goals

Use explicit field allowlists and set `schema_policy = "external_read_only"`
on any projection entity mapping. The administrative lists reuse configuration
reads and expose no backing entity. Keep custody types private. Require both
halves of the [projection policy](../../../../crates/graphql-orm-ai/src/projections/policy.rs)
and the correct per-entity database binding. Deny missing authority, delegated
or expired principals, and unresolved tenant or scope. For each row, require
`AiAccessPolicy::can_access_scope` with `AiSessionAction::Read` as well as the
domain-specific grant. Match stored scope kind, ID and tenant exactly, and
validate any persisted scope key against them. Apply SQL restrictions before
pagination and check the returned facts against current policy again.

The first proposal has no mutations, nested writes, cross-scope relations,
subscriptions, new storage, or changes to configuration, reclamation,
approval or revocation commands. Exclude any generated read path that cannot
enforce the same authority. If an aggregate or relation cannot be disabled
or checked safely, hold back that projection. A later subscription proposal
must cover principal rehydration, source and target visibility at delivery,
revocation and replay before enabling any events.

## Acceptance gates

1. Compare generated list and detail results with the corresponding authorized
   service on identical fixtures. A projection can return a stricter subset
   but must never return more. Cover two tenants with the same scope ID,
   null tenants, malformed scope keys, revoked access, mismatched principal
   kinds, cross-scope IDs, missing bindings and the 100/101-row boundary.
2. Exercise direct reads, aliases, fragments, filters, counts, page information,
   aggregates and any automatically generated relations. Denied rows must
   contribute neither values nor counts. Test missing policy halves and a
   second same-backend schema set with different permissions.
3. Verify the exact allowlist in SDL, inputs, sorting, filtering, generated
   operation catalogues and serialized results. Assert that forbidden fields
   and values never appear. Confirm no generated writes or event roots and
   unchanged AI persistence metadata.
4. Run both naming conventions on temporary SQLite and the matching parity
   cases on test-owned PostgreSQL and SQL Server. Document any host action
   and migration impact with the implementation.

## Current checkpoint

AI 0.430.0 adds [two bounded query roots](../../../../crates/graphql-orm-ai/docs/policy-safe-projections.md#administrative-lists)
that share the configuration service's transaction reads. Both retain
host entity and row restrictions on the installed handle. Configuration
checks the exact stored scope and validates provider policies on the same
bounded records before projecting the approved fields. Each list requires
a host-verified scope, a matching tenant and its own read permission.
Both default to disabled.
Enabling one list gives no access to the other. Detail, aggregate and event
roots are excluded. Keep #1657 open for the usage audience decision,
capacity, quota and deferred tool-call work.
