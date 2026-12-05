---
title: "graphql-orm-ai-harnesses"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-05
review_by: 2027-06-05
supersedes: []
---

# `graphql-orm-ai-harnesses`

Local-CLI AI harness control-plane drivers and optional local-transcript usage
scanner implementing the Phase 1 contracts from `graphql-orm-ai`
([ADR-0016](../../docs/decisions/ADR-0016-ai-harness-control-plane-and-usage-rollups.md)).

Keeping concrete CLI drivers in this companion crate (`graphql-orm-ai-harnesses
-> graphql-orm-ai`) keeps headless API-only consumers of `graphql-orm-ai`
isolated from local executable probing, fixed-argv updater execution, and
optional local-log scanning.

## Scope and honest capability matrix (`0.1.0`)

Every built-in driver executes **only** subcommands verified via `--help`
against a specific CLI version (recorded in `ReviewedCliCommands`), runs child
processes in an isolated empty temporary working directory with `env_clear()`
and process-group timeout termination, and refuses fail-closed when a
capability is not verified or implemented rather than faking success.

| Driver | Verified CLI version | Discovery & `--version` | Reviewed auto-update (`NativeInstaller` / `Mise`) | Read-only account & SHA-256 fingerprint | Vendor `logout` | Interactive login, standalone CLI models & standalone CLI quota | Opt-in `local-transcript-scan` |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `codex` | `codex-cli 0.174.0` | Supported | `codex update` / `mise upgrade npm:@openai/codex` (`Npm` manual-only) | Supported (`CODEX_HOME/auth.json` + `codex login status`) | `codex logout` | Unsupported (fail-closed; in-band quota ticks supported via host API) | Real Codex rollout JSONL (`session_meta`/`turn_context`/`token_count`), exact OpenAI cached-token math, skips `app-server` / `graphql-orm-ai` |
| `claude_code` | `2.1.336 (Claude Code)` | Supported | `claude update` / `mise upgrade npm:@anthropic-ai/claude-code` (`Npm` manual-only) | Supported (`CLAUDE_CONFIG_DIR/.credentials.json` + `claude auth status --json`) | `claude auth logout` | Unsupported (fail-closed; in-band quota ticks supported via host API) | Real Claude Code JSONL (`type: "assistant"`, `message.usage`, RFC 3339 timestamps) |
| `grok_acp` | `grok 1.0.100` | Supported | `grok update` | Supported (`GROK_HOME/credentials.json`) | `grok logout` | Unsupported (fail-closed) | Unsupported (fail-closed) |
| `antigravity` | unverified (not installed on verification host) | Supported (`--version` only when configured) | Manual-only (`can_auto_update = false`) | Supported (`ANTIGRAVITY_HOME/credentials.json`) | Unsupported (fail-closed) | Unsupported (fail-closed) | Unsupported (fail-closed) |

### What is included

- **Composite control-plane host (`LocalHarnessControlPlaneHost`)**:
  implements all five Phase 1 traits (`AiHarnessDiscoveryService`,
  `AiHarnessModelCatalogService`, `AiHarnessMaintenanceService`,
  `AiHarnessAccountService`, `AiHarnessQuotaService`) ready to mount directly
  into `graphql_orm_ai::AiHarnessQueryRoot` and `AiHarnessMutationRoot`.
  Enforces `AiHarnessControlPlaneAccessPolicy` directly as defense in depth
  (default `DenyAllAiHarnessControlPlaneAccessPolicy`), serializes updates and
  mutations via `AiHarnessInstanceLockRegistry`, verifies updater executables
  and directory chains on disk before shell-free execution, requires an actual
  post-update version change and 64-char hex binary SHA-256, and re-checks live
  usage consent after probes so concurrent revocation cannot repopulate cached
  quotas.
- **Narrow crate-local seam (`LocalHarnessDriver`, `LocalHarnessDriverRegistry`,
  `ReviewedCliCommands`)**: intentionally crate-local so future `#1036`
  registry consolidation can adopt or replace it without altering
  `graphql-orm-ai`.
- **Deferred opt-in `local-transcript-scan` Cargo feature** (off by default):
  reachable exclusively through
  `LocalHarnessControlPlaneHost::scan_instance_transcripts` (policy-gated,
  consent-gated on `AiHarnessUsageAccess::Allowed`, host-bound
  `transcript_root` and `transcript_owner_subject` configured on
  `AiHarnessInstanceConfig`, atomic `O_NOFOLLOW` opens, bounded directory and
  256 KiB single-line reads, real Claude Code and Codex JSONL parsers, exact
  OpenAI cached/reasoning token subtraction, and automatic exclusion of Codex
  `app-server` / `graphql-orm-ai` sessions and caller-supplied
  `excluded_session_ids`).

## Backend features

`graphql-orm-ai-harnesses` forwards the mutually exclusive persistence backend
feature required by `graphql-orm-ai`:

- `sqlite` (default)
- `postgres`
- `mssql`

Enable `local-transcript-scan` explicitly only when a deployment opts into
reading local CLI transcript JSONL files. Never run `--all-features`.

## Security boundaries

- Discovery and update advisories are informational only and grant no
  execution, egress, approval, or tool authority.
- This crate **never** writes, truncates, or manually deletes vendor credential
  files (`auth.json`, `.credentials.json`, `credentials.json`). Interactive
  sign-in flows fail closed as unsupported unless a custom driver implements a
  real vendor flow; sign-out delegates solely to each CLI's verified logout
  subcommand.
- Raw OAuth tokens, refresh tokens, API keys, session cookies, and callback
  codes are never stored in the ORM database or returned by any view.
- Self-update execution accepts no user-supplied command or arguments, runs
  children in an empty ephemeral working directory without overriding `HOME`,
  kills the entire Unix process group on timeout, refuses symlinks and
  world-writable files or directory chains, and requires verified post-update
  version change and binary SHA-256 evidence.

See [CHANGELOG.md](CHANGELOG.md) and [MIGRATION.md](MIGRATION.md) for release
and adoption details.
