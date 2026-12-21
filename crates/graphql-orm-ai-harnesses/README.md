---
title: "graphql-orm-ai-harnesses"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-21
review_by: 2027-06-10
supersedes: []
---

# `graphql-orm-ai-harnesses`

Version 0.12.1 (**No action**, #1239) re-verifies `ClaudeCodeHarnessDriver`
reviewed subcommands (`--version`, `update`, `auth status --json`,
`auth logout`) against `2.1.353 (Claude Code)` and adds offline
`auth status --json` schema/redaction coverage.
[Migration guide](MIGRATION.md#0120-to-0121-re-verify-claude-code-cli-commands-for-21353-1239).

Version 0.12.0 (**Action needed** for hosts configuring `antigravity` instances;
follows `graphql-orm-ai` `0.426.0`, #1240) enforces strict Google Antigravity
ToS / Issue #1240 single-instance, zero-probing, zero-quota, and zero-scanning
restrictions: disables unverified generic `--version` discovery probing for
`antigravity`, rejects multiple `antigravity` instances, reserved executable or
`ANTIGRAVITY_*` env aliases on other drivers, custom registry overrides for
`antigravity`, custom `profile_dir`/updater/`transcript_root`/env allowlist/auto-update/usage-access
settings on `antigravity`, and invalidates stale cached quota on read/update.
[Migration guide](MIGRATION.md#0110-to-0120-strict-antigravity-single-instance-and-fail-closed-control-plane-restrictions-1240).

Version 0.11.0 follows the breaking `graphql-orm-ai` `0.423.0` without an API or
runtime change of its own (#1036).
[Migration guide](MIGRATION.md#092-to-0110-follow-graphql-orm-ai-04230-1036).

Version 0.9.2 moves repeated inline manifest dependencies to workspace
inheritance with identical resolved dependencies and packaged requirements
(#1539; **No action**).

Version 0.9.1 replaces tight timeouts and short polling windows in
`graphql-orm-ai-harnesses` unit and Unix process-group tests (#1542; test-only
change, no API or runtime behavior change).
[Migration guide](MIGRATION.md#090-to-091-replace-tight-timeouts-and-short-polling-windows-in-tests-1542).

Version 0.9.0 adds the opt-in `postgres-hybrid-tls` pass-through feature for
hybrid post-quantum TLS with PostgreSQL (refs #1467).
[Migration guide](MIGRATION.md#090-opt-in-hybrid-post-quantum-tls-for-postgresql-1467).

Version 0.8.0 adopts published `agql-auth` `v0.29.0` (commit
`b2083ad02642e9b338e85f71cb56ae620e4d716d`, with `pqc` off by default)
alongside `graphql-orm-ai` `0.400.0` (#1462). Hosts that pass Auth types must
adopt the same `agql-auth` Git tag.
[Migration guide](MIGRATION.md#080-adopt-agql-auth-v0290-1462).

Version 0.7.0 uses published `agql-auth` `v0.28.1` (commit
`1ea36861b9d0e553524dbfde36fb170d181d4045`) alongside `graphql-orm-ai` 0.398.0
(#1119), while preserving 0.5.0's opt-in `mssql-rustls` SQL Server TLS
pass-through feature (#1306), 0.4.0's selective harness discovery resolution
(#1137), and 0.3.0's explicit environment allowlist (#1063). Hosts that pass
Auth types must adopt the same `agql-auth` Git tag.
[Migration guide](MIGRATION.md#070-adopt-agql-auth-v0281-1119).

Version 0.6.0 combines 0.5.0's `agql-auth` `v0.28.0` adoption and 0.3.0's
explicit environment allowlist with main's 0.4.0 selective harness discovery
resolution (#1137).
[Migration guide](MIGRATION.md#060-sync-main-040-into-the-breaking-release).

Version 0.5.0 (skipping `0.4.0` on `main`) uses published `agql-auth` `v0.28.0`
(commit `9069f57107e24d671e163173268d8a18adc35e07`) alongside `graphql-orm-ai`
0.207.0 (#1119). Hosts that pass Auth types must adopt the same `agql-auth` Git
tag. [Migration guide](MIGRATION.md#adopt-agql-auth-v0280-1119).

Local-CLI AI harness control-plane drivers and optional local-transcript usage
scanner implementing the Phase 1 contracts from `graphql-orm-ai`
([ADR-0016](../../docs/decisions/ADR-0016-ai-harness-control-plane-and-usage-rollups.md)).

Keeping concrete CLI drivers in this companion crate (`graphql-orm-ai-harnesses
-> graphql-orm-ai`) keeps headless API-only consumers of `graphql-orm-ai`
isolated from local executable probing, fixed-argv updater execution, and
optional local-log scanning.

## Scope and honest capability matrix (`0.7.0`)

Every built-in driver executes **only** subcommands verified via `--help`
against a specific CLI version (recorded in `ReviewedCliCommands`), runs child
processes in an isolated empty temporary working directory with `env_clear()`,
an empty-by-default host `environment_allowlist` (hosts opt in explicitly via
`AiHarnessInstanceConfig::with_environment_allowlist`, while
`TokioHarnessCommandRunner` validates every `request.env` entry and rejects
`LD_*`/`DYLD_*` and shell/interpreter injection variables), and process-group
termination on timeout or cancellation, and refuses fail-closed when a
capability is not verified or implemented rather than faking success.
[Migration guide](MIGRATION.md#explicit-environment-variable-allowlist-for-local-harness-subprocesses-1063)

| Driver | Verified CLI version | Discovery & `--version` | Reviewed auto-update (`NativeInstaller` / `Mise`) | Read-only account & SHA-256 fingerprint | Vendor `logout` | Interactive login, standalone CLI models & standalone CLI quota | Opt-in `local-transcript-scan` |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `codex` | `codex-cli 0.174.0` | Supported | `codex update` / `mise upgrade npm:@openai/codex` (`Npm` manual-only) | Supported (`CODEX_HOME/auth.json` + `codex login status`) | `codex logout` | Unsupported (fail-closed; in-band quota ticks supported via host API) | Real Codex rollout JSONL (`session_meta`/`turn_context`/`token_count`), exact OpenAI cached-token math and `total_tokens`-derived reasoning accounting (inclusive default); hosts must pass `excluded_session_ids` |
| `claude_code` | `2.1.353 (Claude Code)` | Supported | `claude update` / `mise upgrade npm:@anthropic-ai/claude-code` (`Npm` manual-only) | Supported (`CLAUDE_CONFIG_DIR/.credentials.json` + `claude auth status --json`) | `claude auth logout` | Unsupported (fail-closed; in-band quota ticks supported via host API) | Real Claude Code JSONL (`type: "assistant"`, `message.usage`, RFC 3339 timestamps); hosts must pass `excluded_session_ids` |
| `grok_acp` | `grok 1.0.100` | Supported | `grok update` | Supported (`GROK_HOME/auth.json` `"<issuer>::<uuid>"` entries; signed in only with non-empty `key` or `refresh_token`, sanitized `email` label) | `grok logout` | Unsupported (fail-closed) | Unsupported (fail-closed) |
| `antigravity` | unverified (production allowlist closed in Slice A) | Disabled (fail-closed; zero generic `--version` probing) | Prohibited (`allow_auto_update` rejected at validation) | Prohibited (zero credential-file inspection) | Unsupported (fail-closed) | Prohibited (single-instance only; quota pooling/reads/updates hard-refused) | Prohibited (hard-refused even with `local-transcript-scan`) |

### What is included

- **Composite control-plane host (`LocalHarnessControlPlaneHost`)**:
  implements all five Phase 1 traits (`AiHarnessDiscoveryService`,
  `AiHarnessModelCatalogService`, `AiHarnessMaintenanceService`,
  `AiHarnessAccountService`, `AiHarnessQuotaService`) ready to mount directly
  into `graphql_orm_ai::AiHarnessQueryRoot` and `AiHarnessMutationRoot`.
  Overrides `AiHarnessDiscoveryService::resolve_harnesses` to probe only the
  requested `instance_ids` (so an unrelated failing probe never blocks
  consented external usage ingestion while broken, disabled, denied, or unknown
  requested instances remain fail-closed).
  Enforces `AiHarnessControlPlaneAccessPolicy` directly as defense in depth
  (default `DenyAllAiHarnessControlPlaneAccessPolicy`), allows consent
  revocation (`Denied`/`Unset`) even while a long-running update holds the
  per-instance mutation lock, verifies updater executables and directory chains
  on disk before shell-free execution, requires an actual post-update version
  change and 64-char hex binary SHA-256, and re-checks live usage consent after
  probes so concurrent revocation cannot repopulate cached quotas.
- **Narrow crate-local seam (`LocalHarnessDriver`, `LocalHarnessDriverRegistry`,
  `ReviewedCliCommands`)**: intentionally crate-local. It manages installed CLIs
  and is separate from the provider adapters of `graphql-orm-ai`, which run turns
  and are registered by `ProviderAdapterId`
  ([several harnesses in one runtime](../graphql-orm-ai/docs/local-harness.md#several-harnesses-in-one-runtime)).
- **Deferred opt-in `local-transcript-scan` Cargo feature** (off by default):
  reachable exclusively through
  `LocalHarnessControlPlaneHost::scan_instance_transcripts` (policy-gated,
  consent-gated on `AiHarnessUsageAccess::Allowed`, executed inside
  `tokio::task::spawn_blocking`, host-bound `transcript_root` and
  `transcript_owner_subject` configured on `AiHarnessInstanceConfig`, atomic
  `O_DIRECTORY | O_NOFOLLOW | O_NONBLOCK` root opens (resolving canonical root
  via `/proc/self/fd` on Linux), atomic `O_NOFOLLOW | O_NONBLOCK` file opens
  with `fstat` regular-file verification and canonical-root containment checks
  (descriptor-bound on Linux; `fs::canonicalize` fallback on non-Linux
  targets), bounded directory and 256 KiB single-line reads, real Claude Code
  and Codex JSONL parsers with first-`session_meta` forked-subagent attribution
  and `total_tokens`-derived OpenAI cached/reasoning token math).
  **Important deduplication requirement:** because real Codex app-server
  sessions record `source: "vscode"` with whatever host client name was
  configured, hosts running `graphql-orm-ai` against the same `CODEX_HOME` or
  `CLAUDE_CONFIG_DIR` **must** pass the provider session / Codex thread IDs
  already logged by `graphql-orm-ai` in `excluded_session_ids` to avoid
  double-counting those turns.

## Backend features

`graphql-orm-ai-harnesses` forwards the mutually exclusive persistence backend
feature required by `graphql-orm-ai`:

- `sqlite` (default)
- `postgres`
- `postgres-hybrid-tls` (opt-in; forwards `graphql-orm-ai/postgres-hybrid-tls` for [hybrid post-quantum TLS](../../docs/reference/graphql-orm/backends.md#opting-in-on-postgresql); mutually exclusive with `postgres`)
- `mssql` (forwards `graphql-orm-ai/mssql`, using `tiberius/native-tls`)
- `mssql-rustls` (opt-in; forwards `graphql-orm-ai/mssql-rustls`, using `tiberius/rustls` with `ring` and without `native-tls`, OpenSSL, or `aws-lc-sys`; mutually exclusive with `mssql`)

Enable `local-transcript-scan` explicitly only when a deployment opts into
reading local CLI transcript JSONL files. Never run `--all-features`.

## Security boundaries & operational notes

- Discovery and update advisories are informational only and grant no
  execution, egress, approval, or tool authority.
- Always configure a dedicated `profile_dir` per instance for isolation:
  without `profile_dir`, vendor CLI subcommands (`codex login status`, `claude
  auth status --json`, `sign_out`) fall back to the OS service user's default
  home directory. Note that vendor CLI probes such as `claude auth status
  --json` may create or update `.claude.json` and `backups/` inside
  `CLAUDE_CONFIG_DIR`; this crate itself never writes, truncates, or manually
  deletes vendor credential files (`auth.json`, `.credentials.json`).
- Raw OAuth tokens, refresh tokens, API keys, session cookies, and callback
  codes are never stored in the ORM database or returned by any view.
- Self-update execution accepts no user-supplied command or arguments, runs
  children in an empty ephemeral working directory without setting
  `profile_env_key` or `HOME` (giving `Mise` updaters only an explicit minimal
  system `PATH` such as `/usr/local/bin:/usr/bin:/bin`), kills the entire Unix
  process group on timeout or async cancellation/drop, refuses symlinks and
  world-writable files or directory chains, and requires verified post-update
  version change and binary SHA-256 evidence. Because `CODEX_HOME`/`GROK_HOME`
  and `HOME` are omitted, native self-updaters update the OS service user's
  default install rather than a standalone executable installed under a custom
  `CODEX_HOME`/`GROK_HOME`; if the configured `executable_path` points to a
  custom-home standalone binary, it will not be updated and post-update
  verification fails closed.

See [CHANGELOG.md](CHANGELOG.md) and [MIGRATION.md](MIGRATION.md) for release
and adoption details.
