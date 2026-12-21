---
title: Plans index
kind: reference
status: active
owner: workspace-maintainers
last_reviewed: 2026-12-21
review_by: 2027-06-04
supersedes: []
---

# Plans

## Active

- [Generator and authorization pipeline split](active/generator-split/README.md)
- [Security property and fuzz testing scope](active/security-property-testing/README.md)
- [AI production readiness](active/ai-production-readiness/README.md)
- [AI harness control plane and usage rollups](active/ai-harness-control-plane/README.md)
- [Claude Code local harness provider (#1239)](active/claude-code-local-harness/README.md)
- [Antigravity ACP agent and control-plane support (#1240)](active/antigravity-acp/README.md)
- [Changed stream replay](active/changed-stream-replay/README.md)
- [Documentation experience](active/documentation-experience/README.md)

## Backlog

- [Backup providers](backlog/backup-providers/README.md)
- [Private static queries and generated views](backlog/private-static-query-capabilities/README.md)
- [Router subgraph lifecycle resilience](backlog/router-subgraph-lifecycle-resilience/README.md)
- [Storage providers](backlog/storage-providers/README.md)

## Completed

- [Security assurance remediation](completed/security-assurance-remediation/README.md)

- [Runtime key reads and filter matching interface review](completed/runtime-key-read-filter-capabilities/README.md)

- [Bounded runtime platform capability contract](completed/runtime-platform-capabilities/README.md)

- [Read-only AI budget, usage and profile projections (#1657)](completed/ai-read-projections/README.md)
- [AI provider sessions, hosted tools, and visible activity](completed/ai-provider-sessions-and-hosted-tools/README.md)
- [GraphQL ORM Router](completed/graphql-orm-router/README.md)
- [Monorepo consolidation](completed/monorepo-consolidation/README.md)

An active plan has one canonical file at
`docs/plans/active/<initiative>/README.md`. Update its current checkpoint rather
than appending session chronology. On completion, move the initiative directory
to `completed/`, set its status to `accepted`, and record the final evidence.
