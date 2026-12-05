---
title: "graphql-orm-ai-harnesses changelog"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-04
review_by: 2027-06-04
supersedes: []
---

# Changelog

## Unreleased - 0.1.0

- **Initial release (ADR-0016 Phase 3, #1056):** introduce companion crate
  `graphql-orm-ai-harnesses` (`graphql-orm-ai-harnesses -> graphql-orm-ai`)
  implementing concrete local-CLI drivers for Codex (`codex`), Claude Code
  (`claude_code`), Antigravity (`antigravity`), and Grok ACP (`grok_acp`).
- Add `LocalHarnessControlPlaneHost` implementing all five Phase 1 control-plane
  service traits (`AiHarnessDiscoveryService`, `AiHarnessModelCatalogService`,
  `AiHarnessMaintenanceService`, `AiHarnessAccountService`, and
  `AiHarnessQuotaService`) with defense-in-depth policy checks, single-flight
  per-instance mutation locking, shell-free bounded subprocess execution,
  on-disk executable verification (refusing symlinks and world-writable files
  or directories), post-update version and SHA-256 re-verification, and
  automatic quota cache invalidation on sign-out, credential swap, or consent
  revocation.
- Add narrow crate-local `LocalHarnessDriver` trait and
  `LocalHarnessDriverRegistry` seam designed for future `#1036` consolidation
  without changing `graphql-orm-ai`.
- Add deferred opt-in Cargo feature `local-transcript-scan` (off by default)
  with consent-gated (`AiHarnessUsageAccess::Allowed`), symlink-refusing,
  bounded JSONL transcript scanning and deterministic SHA-256 `dedupe_key`
  generation.
  [Migration](MIGRATION.md#010-initial-release)
