---
title: "graphql-orm-ai-harnesses"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-04
review_by: 2027-06-04
supersedes: []
---

# `graphql-orm-ai-harnesses`

Local-CLI AI harness control-plane drivers and optional local-transcript usage
scanner implementing the Phase 1 contracts from `graphql-orm-ai`
([ADR-0016](../../docs/decisions/ADR-0016-ai-harness-control-plane-and-usage-rollups.md)).

Keeping concrete CLI drivers in this companion crate (`graphql-orm-ai-harnesses
-> graphql-orm-ai`) keeps headless API-only consumers of `graphql-orm-ai`
isolated from local executable probing, OAuth interaction helpers, fixed-argv
updater execution, and optional local-log scanning.

## What is included

- **Built-in local-CLI drivers** behind a narrow crate-local `LocalHarnessDriver`
  trait and `LocalHarnessDriverRegistry`:
  - **Codex (`codex`)**: binary & version probe, install-origin classification
    (`NativeInstaller`, `Npm`, `Mise`, `SystemPackageManager`, `WrapperScript`,
    `ContainerImmutable`, `Unknown`), model & `ModelReasoningEffortProfile`-backed
    option catalog, fixed-argv update advisory/plan builder, redacted account
    status & SHA-256 credential fingerprinting from isolated `CODEX_HOME`,
    browser/device/credential auth flow state machine, and primary/secondary
    quota snapshots with sparse in-band merge support.
  - **Claude Code (`claude_code`)**: binary & version probe, install-origin
    classification, Claude model & thinking/mode option catalog, fixed-argv
    update plans, redacted account status from isolated `CLAUDE_CONFIG_DIR`,
    interactive auth flow controller, and 5h/weekly/model-specific quota
    windows plus banked reset credits.
  - **Antigravity (`antigravity`)**: binary & version probe, install-origin
    classification, model & thought-level option catalog, update advisory &
    reviewed native/package update plans, redacted account status & auth flow
    controller, and weekly quota snapshots.
  - **Grok ACP (`grok_acp`)**: ACP binary & version probe, install-origin
    classification, model/option catalog, redacted account status & credential
    auth flow controller, and honest `AiQuotaUnavailableReason::Unsupported`
    reporting when no upstream quota interface is configured.
- **Composite control-plane host (`LocalHarnessControlPlaneHost`)**:
  implements all five Phase 1 traits (`AiHarnessDiscoveryService`,
  `AiHarnessModelCatalogService`, `AiHarnessMaintenanceService`,
  `AiHarnessAccountService`, `AiHarnessQuotaService`) ready to mount directly
  into `graphql_orm_ai::AiHarnessQueryRoot` and `AiHarnessMutationRoot`.
  Enforces `AiHarnessControlPlaneAccessPolicy` directly as defense in depth,
  serializes updates and credential mutations via `AiHarnessInstanceLockRegistry`,
  verifies updater executables on disk before shell-free execution, re-probes
  version and binary SHA-256 after updates, and invalidates cached quota
  snapshots on sign-out, credential swap, or consent revocation.
- **Deferred opt-in `local-transcript-scan` Cargo feature** (off by default):
  bounded, symlink-refusing, consent-gated (`AiHarnessUsageAccess::Allowed`)
  read-only JSONL scanner emitting `ExternalHarnessUsageRecord`s with
  deterministic SHA-256 `dedupe_key`s and local-owner `AuthPrincipal`
  attribution so external CLI sessions can feed usage rollups without
  duplicating calls logged by `graphql-orm-ai`.

## Backend features

`graphql-orm-ai-harnesses` forwards the mutually exclusive persistence backend
feature required by `graphql-orm-ai`:

- `sqlite` (default)
- `postgres`
- `mssql`

Enable `local-transcript-scan` explicitly only when a deployment opts into
reading local CLI transcript JSONL files. Never run `--all-features`.

## Security boundaries

- Discovery, model catalogs, and update advisories are informational only and
  grant no execution, egress, approval, or tool authority.
- Raw OAuth tokens, refresh tokens, API keys, session cookies, and callback
  codes are never stored in the ORM database or returned by any view.
- Self-update execution accepts no user-supplied command or arguments, verifies
  on disk that the executable is a regular non-symlink, non-world-writable file
  in a non-world-writable directory, runs without a shell under a bounded
  timeout, and requires post-update version and binary SHA-256 evidence.

See [CHANGELOG.md](CHANGELOG.md) and [MIGRATION.md](MIGRATION.md) for release
and adoption details.
