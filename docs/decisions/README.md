---
title: Architecture decision record index
kind: reference
status: active
owner: workspace-maintainers
last_reviewed: 2026-10-19
review_by: 2027-02-01
supersedes: []
---

# Architecture decisions

Accepted ADRs are immutable. A later ADR may supersede one by naming it in
frontmatter and explaining the replacement; the earlier record remains
unchanged and discoverable.

- [ADR-0001: Documentation authority and lifecycle](ADR-0001-documentation-authority-and-lifecycle.md)
- [ADR-0002: Workspace package boundaries](ADR-0002-workspace-package-boundaries.md)
- [ADR-0003: Resolver metadata is discovery, not authority](ADR-0003-resolver-metadata-is-discovery-not-authority.md)
- [ADR-0004: Authentication, authorization, and assurance boundaries](ADR-0004-authentication-authorization-and-assurance-boundaries.md)
- [ADR-0005: Restore readiness and uncertain effects](ADR-0005-restore-readiness-and-uncertain-effects.md)
- [ADR-0006: Streaming storage and backup layering](ADR-0006-streaming-storage-and-backup-layering.md)
- [ADR-0007: Seven-package workspace boundaries](ADR-0007-seven-package-workspace-boundaries.md)
- [ADR-0008: Hive federation runtime and composition boundary](ADR-0008-hive-federation-runtime-and-composition-boundary.md) — MSRV statements superseded by ADR-0014
- [ADR-0009: Nine-package backend-neutral discovery boundaries](ADR-0009-nine-package-backend-neutral-discovery-boundaries.md)
- [ADR-0010: Independent package and workspace release identities](ADR-0010-independent-package-and-workspace-release-identities.md) — superseded by ADR-0013
- [ADR-0011: Generated Federation entity keys](ADR-0011-generated-federation-entity-keys.md)

- [ADR-0012: Owner-local third-party source documentation](ADR-0012-owner-local-third-party-source-documentation.md)

- [ADR-0013: Explicit source-only release verification profiles](ADR-0013-explicit-source-only-release-verification-profiles.md)

- [ADR-0014: Workspace minimum supported Rust version](ADR-0014-workspace-msrv.md)

- [ADR-0015: Router enforces composed authorization directives](ADR-0015-router-enforces-composed-authorization-directives.md)

- [ADR-0016: AI harness control plane and usage rollups](ADR-0016-ai-harness-control-plane-and-usage-rollups.md)

- [ADR-0017: Stored canonical sort keys via `SortNormalizer`](ADR-0017-stored-canonical-sort-keys.md)

Use the [ADR template](../templates/adr.md) for a genuinely durable decision,
not for feature chronology or implementation status.
