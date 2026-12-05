---
title: "graphql-orm-ai-harnesses migration guide"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-04
review_by: 2027-06-04
supersedes: []
---

# Migration Guide

## 0.1.0 initial release

**No action** for existing `graphql-orm` or `graphql-orm-ai` hosts. This is a
new opt-in companion crate (`graphql-orm-ai-harnesses`) implementing ADR-0016
Phase 3 local-CLI drivers on top of `graphql-orm-ai`'s Phase 1 control-plane
contracts. No ORM schema or data migration is required.

Hosts opting into local-CLI harness management should:

1. Depend on `graphql-orm-ai-harnesses` with the same database backend feature
   selected on `graphql-orm-ai` (`sqlite` default, `postgres`, or `mssql`).
2. Supply an explicit host-owned `AiHarnessControlPlaneAccessPolicy` (default
   is fail-closed `DenyAllAiHarnessControlPlaneAccessPolicy`), configure each
   isolated `AiHarnessInstanceConfig` with its own profile directory, and keep
   `AiHarnessUsageAccess` fail-closed (`Unset`) until a user opts in.
3. Mount `Arc<LocalHarnessControlPlaneHost>` into `async-graphql` schema data
   as the five Phase 1 `Arc<dyn AiHarness*Service>` trait objects alongside
   `AiHarnessQueryRoot` and `AiHarnessMutationRoot`.
4. Enable the optional `local-transcript-scan` Cargo feature only if the
   deployment explicitly opts into bounded read-only scanning of local CLI
   JSONL session transcripts for consented instances.
