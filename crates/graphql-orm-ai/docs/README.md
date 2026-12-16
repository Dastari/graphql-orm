---
title: "graphql-orm-ai documentation"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-04
review_by: 2027-06-04
supersedes: []
---

# graphql-orm-ai documentation

Start with the package [README](../README.md), then take the staged
[getting-started path](getting-started.md). The first stage is deterministic,
tool-free, and network-free; production integration comes later.

## Learn

- [Getting started](getting-started.md) — staged SQLite foundation, providers, tools, and production.
- [Architecture](architecture.md) and [security model](security.md).
- [Backend capability matrix](backend-capability-matrix.md).
- [Configuration and limits](configuration.md) — public type catalogue and source-backed defaults.

## How-to

- [Run a durable provider turn](worker-provider-turn.md).
- [Discover and deliver schema-derived capabilities](capability-discovery-and-execution.md).
- [Run a durable bounded subscription wait](durable-subscription-waits.md).
- [Add a read-only application-tool loop](read-only-tool-loop.md) or [supervised mutations](supervised-tool-loop.md).
- [Set budgets and report usage](usage-and-budgets.md).
- [Use OpenAI](openai-background.md), [Anthropic](anthropic.md), [xAI](xai.md), [Ollama](ollama.md), an [OpenAI-compatible endpoint](openai-compatible.md), or a [Chat Completions endpoint](chat-completions.md).
- [Use the installed local harness](local-harness.md) or experimental [Codex app-server adapter](provider-sessions-and-hosted-activity.md).
- [Recover after backup or restore](recovery-and-restore.md).

## Reference

- [Protected tool-result images and source disclosure](tool-result-media.md).

- [Attachments](attachments.md), [provider files](provider-files.md), [live streaming](live-streaming.md), [context compaction](context-compaction.md), [skills and UI intents](skills-and-ui-intents.md), and [remote GraphQL execution](remote-graphql-execution.md).
- [Capability index, compact planning, durable broker and conversation bootstrap](capability-discovery-and-execution.md).
- [Per-message entity references](entity-references.md) — host-resolved `{kind, id}` references on a message, with no authority and no existence oracle.
- [Immutable session execution selection](session-execution-selection.md) — owner admission, lease-fenced routing, exact legacy pinning and title isolation.
- [Policy-safe AI projections](policy-safe-projections.md) — read-only session, run, message and attachment entities for host `schema_roots!`, with owner, tenant and access-policy row decisions and no custody columns.
- [Host-bound principal projection](host-principal-projection.md) — opt-in namespace stamping of durable principal references for strict host resolvers, submission admission and stream admission.
- [Session reliability adoption contract](session-reliability-adoption.md) — bootstrap watermark semantics, stream close envelopes, run failure records, retry/acknowledge, and retained-thread disclosure.
- [AI harness control plane](harness-control-plane.md) — Phase 1 discovery, model/option catalogs, maintenance advisories, redacted account/auth flows (`statusMessage` contract), quota pooling, per-instance list filtering, and secret-variable tracing guidance.
- [Migration guide](../MIGRATION.md) and [changelog](../CHANGELOG.md).

## Concepts and operations

- [Hierarchical rules](hierarchical-rules.md), [review lifecycles](review-lifecycles.md), [recovery](recovery-and-restore.md), [session retention](session-retention.md), and [operational telemetry](operational-telemetry.md).
- [Development](development.md), [release process](release-process.md), and [upstream contributions](upstream-contributions.md).

Completed plans and archives remain historical evidence and are intentionally
not linked from this newcomer index.
