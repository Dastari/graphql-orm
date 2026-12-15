---
title: "graphql-orm-ai-harnesses Repository Rules"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-04
review_by: 2027-06-04
supersedes: []
---

# `graphql-orm-ai-harnesses` Repository Rules

These rules apply to `crates/graphql-orm-ai-harnesses/` in addition to the root
[workspace agent guide](../../AGENTS.md).

## Package boundary

- Keep `graphql-orm-ai-harnesses` strictly downstream of `graphql-orm-ai`
  (`graphql-orm-ai-harnesses -> graphql-orm-ai`). Do not introduce dependencies
  on `graphql-orm-ai-harnesses` from `graphql-orm-ai`, `graphql-orm`,
  `graphql-orm-macros`, `graphql-orm-operation-catalog`,
  `graphql-orm-ai-tool-profiles`, `graphql-orm-storage`, `graphql-orm-backup`,
  `graphql-orm-router-protocol`, or `graphql-orm-router`.
- Keep the crate project-agnostic. No consumer crate, product entity, route,
  tenant policy, or domain-specific executable path belongs in `src/` or tests.
- Keep the local driver trait (`LocalHarnessDriver`) and registry
  (`LocalHarnessDriverRegistry`) narrow and crate-local. They manage installed
  CLIs (versions, accounts, quotas, updates). They are not the provider adapters
  that `graphql-orm-ai` routes turns to, which are keyed by `ProviderAdapterId`.
- Never copy code verbatim from third-party repositories; implement every
  driver cleanly against `graphql-orm-ai`'s control-plane contracts.

## Security invariants

- **Default-deny authorization:** every host service entry point enforces
  `AiHarnessControlPlaneAccessPolicy` directly as defense in depth before
  probing or mutating local state.
- **Discovery is informational only:** probing an executable or reporting
  model/option catalogs grants zero execution, egress, approval, or tool
  authority.
- **External credential custody only:** never persist raw OAuth tokens,
  refresh tokens, API keys, session cookies, or OAuth callback codes in the
  ORM database, logs, error messages, or control-plane views. Only compute
  64-character lowercase hex SHA-256 `credential_fingerprint`s for cache
  invalidation.
- **Sign-in material isolation:** never place browser URLs, device user codes,
  credential prompts, or terminal output in `AiHarnessAuthFlowState::status_message`.
  Always sanitize terminal excerpts (strip ANSI escapes, carriage returns, NUL,
  and Unicode bidi/control characters other than `\n`/`\t`) and bound them to
  `MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES`.
- **Hardened fixed-argv updater:** never spawn a shell (`sh -c`, `cmd /C`,
  etc.) and never accept user-supplied commands or arguments. Verify on disk
  that updater executables are real regular non-symlink, non-world-writable
  files, serialize mutations under `AiHarnessInstanceLockRegistry`, and
  re-probe version and binary SHA-256 before reporting `AiHarnessUpdateOutcome`.
- **Explicit usage-access consent:** fail closed when `AiHarnessUsageAccess`
  is `Unset` or `Denied`. Invalidate cached quota snapshots whenever consent
  is revoked, credentials change, or an instance signs out. Never synthesize
  quota percentages when a driver has no upstream quota interface.
- **Opt-in transcript scanning:** keep `local-transcript-scan` off by default,
  enforce `AiHarnessUsageAccess::Allowed`, refuse symlinks and path traversal
  outside the configured root, enforce file/byte/line ceilings, and emit
  deterministic idempotent SHA-256 `dedupe_key`s without raw prompt content.

## Documentation and verification

- Update `CHANGELOG.md`, `MIGRATION.md`, `README.md`, and
  `docs/reference/upgrade-guide.md` (`### Unreleased`) for every user-visible
  API, behavior, security, or feature change.
- Document every public Rust item; fallible public APIs must include `# Errors`.
- Before handoff run `cargo fmt --all -- --check`, unit and GraphQL integration
  tests (default and `--features local-transcript-scan`), PascalCase contract
  checks, warnings-denied Clippy and Rustdoc (`-D warnings -D missing_docs`),
  and compile-only PostgreSQL/MSSQL backend checks. Never use `--all-features`.
