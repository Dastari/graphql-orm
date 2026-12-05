---
title: "graphql-orm-ai-harnesses migration guide"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-05
review_by: 2027-06-05
supersedes: []
---

# Migration Guide

## 0.1.0 initial release

**No action** for existing `graphql-orm` or `graphql-orm-ai` hosts. This is a
new opt-in companion crate (`graphql-orm-ai-harnesses`) implementing ADR-0016
Phase 3 local-CLI harness control-plane drivers on top of `graphql-orm-ai`'s
Phase 1 contracts. No ORM schema or data migration is required.

Hosts opting into local-CLI harness management should:

1. Depend on `graphql-orm-ai-harnesses` with the same database backend feature
   selected on `graphql-orm-ai` (`sqlite` default, `postgres`, or `mssql`).
2. Supply an explicit host-owned `AiHarnessControlPlaneAccessPolicy` (default
   is fail-closed `DenyAllAiHarnessControlPlaneAccessPolicy`), configure each
   isolated `AiHarnessInstanceConfig` with its own dedicated `profile_dir` (for
   isolation from the OS service user's home directory), and keep
   `AiHarnessUsageAccess` fail-closed (`Unset`) until a user opts in.
3. Mount `Arc<LocalHarnessControlPlaneHost>` into `async-graphql` schema data
   as the five Phase 1 `Arc<dyn AiHarness*Service>` trait objects alongside
   `AiHarnessQueryRoot` and `AiHarnessMutationRoot`. Note that in `0.1.0`,
   interactive sign-in flows, standalone CLI model catalogs, standalone CLI
   quota probes, and unverified Antigravity account status fail closed as
   unsupported on built-in CLI drivers; users sign in through each vendor CLI
   directly, and live runtimes may push in-band quota ticks via
   `LocalHarnessControlPlaneHost::apply_in_band_quota_update`.
4. Enable the optional `local-transcript-scan` Cargo feature only if the
   deployment explicitly opts into bounded read-only scanning of local Claude
   Code or Codex JSONL session transcripts, bind both `transcript_root` and
   `transcript_owner_subject` on each `AiHarnessInstanceConfig` at host
   startup, and pass the provider session / Codex thread IDs already logged by
   `graphql-orm-ai` in `excluded_session_ids` to avoid double-counting.
