---
title: "graphql-orm-ai-harnesses changelog"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-21
review_by: 2027-06-10
supersedes: []
---

# Changelog

## Unreleased - 0.12.1

- **Changed (#1239):** Re-verified `ClaudeCodeHarnessDriver` reviewed CLI
  commands (`--version`, `update`, `auth status --json`, `auth logout`)
  against `2.1.353 (Claude Code)` (including offline signed-out
  `claude auth status --json` schema coverage) and updated
  `CLAUDE_CODE_REVIEWED_COMMANDS.verified_cli_version` from
  `2.1.336 (Claude Code)` to `2.1.353 (Claude Code)`.

## Unreleased - 0.12.0

- **Breaking (Action needed for `antigravity` configurations, #1240):** Tightens
  control-plane and configuration validation for `antigravity` alongside
  `graphql-orm-ai` `0.426.0` (no data migration):
  - Disables unverified generic `--version` discovery probing in
    `AntigravityHarnessDriver::probe_discovery` (reports `installed = false`
    and all capabilities disabled with zero subprocess invocations until an
    official `antigravity-acp` release is reviewed).
  - Enforces single-instance Antigravity admission in
    `LocalHarnessControlPlaneHostBuilder::build` (rejects multiple instances
    with duplicate or distinct IDs) and blocks custom
    `LocalHarnessDriverRegistry::register` overrides and instance configs for
    reserved `antigravity` and its aliases (`agy`, `antigravity_acp`,
    `antigravity-acp`).
  - Rejects `profile_dir`, `credential_owner != None`, `updater_executable_path`,
    `transcript_root` / `transcript_owner_subject`, non-empty
    `environment_allowlist`, `allow_auto_update = true`, and
    `initial_usage_access = Allowed` on `antigravity` configs, and rejects
    non-`antigravity` configs aliasing reserved Antigravity executables
    (`antigravity`, `antigravity-acp`, `agy`) or `ANTIGRAVITY_*` env variables.
  - Hard-refuses `antigravity` in `set_usage_access(Allowed)`,
    `apply_in_band_quota_update`, `quota_snapshot`,
    `quota_snapshots(Some(antigravity))`, `apply_update`, and
    `scan_instance_transcripts` (invalidating any stale cached quota and
    excluding `antigravity` from mixed `quota_snapshots(None)` lists with zero
    runner, account, probe, or scan calls).
  [Migration](MIGRATION.md#0110-to-0120-strict-antigravity-single-instance-and-fail-closed-control-plane-restrictions-1240)

## Unreleased - 0.11.0

- **No action (#1036):** Follows the breaking `graphql-orm-ai` `0.423.0`. No API or
  runtime change in this package. Its documentation now says how the driver
  registry of installed CLIs differs from the provider adapters that run turns.
  [Migration](MIGRATION.md#092-to-0110-follow-graphql-orm-ai-04230-1036)

## Unreleased - 0.9.2

- **No action (#1539):** Moves repeated inline manifest dependencies in
  `graphql-orm-ai-harnesses` to `{ workspace = true }` with identical resolved
  dependencies, features, and packaged manifest requirements.
  [Migration](MIGRATION.md#091-to-092-inherit-workspace-dependencies-1539)

## Unreleased - 0.9.1

- **No action (#1542):** Test-only release raising tight timeouts and short
  polling windows in `graphql-orm-ai-harnesses` unit and Unix process-group
  tests (atomic PID file creation with explicit presence assertions and 10 s
  deadlines for FIFO rejection and process-group reap checks). No public API or
  runtime behavior changes.
  [Migration](MIGRATION.md#090-to-091-replace-tight-timeouts-and-short-polling-windows-in-tests-1542)

## Unreleased - 0.9.0

- **No action (refs #1467):** Adds the opt-in `postgres-hybrid-tls` feature, which
  forwards `graphql-orm-ai/postgres-hybrid-tls`. Existing features are unchanged.
  [Migration](MIGRATION.md#090-opt-in-hybrid-post-quantum-tls-for-postgresql-1467)

## Unreleased - 0.8.0 (breaking release)

- **Action needed for direct `agql-auth` consumers (#1462):** Updated
  `agql-auth` from `v0.28.1` to published `v0.29.0` (commit
  `b2083ad02642e9b338e85f71cb56ae620e4d716d`, with `pqc` off by default)
  alongside `graphql-orm-ai` `0.400.0`. No configuration or persistence
  migration is needed.
  [Migration](MIGRATION.md#080-adopt-agql-auth-v0290-1462)

## Unreleased - 0.7.0 (breaking release)

- **Action needed for direct `agql-auth` consumers (#1119):** Updated
  `agql-auth` from `v0.28.0` to published `v0.28.1` (commit
  `1ea36861b9d0e553524dbfde36fb170d181d4045`) alongside `graphql-orm-ai`
  `0.398.0`, preserving `0.5.0`'s opt-in `mssql-rustls` pass-through feature
  (`#1306`), `0.4.0`'s selective harness discovery resolution (`#1137`), and
  `0.3.0`'s explicit environment allowlist (`#1063`). Zero breaking API changes
  relative to `v0.28.0`.
  [Migration](MIGRATION.md#070-adopt-agql-auth-v0281-1119)

## Unreleased - 0.6.0 (breaking release)

- **No action beyond 0.5.0.** Syncs main's `0.4.0` selective harness discovery
  resolution (#1137) into the breaking release while preserving `agql-auth`
  `v0.28.0` adoption and `0.3.0`'s explicit environment allowlist.
  [Migration](MIGRATION.md#060-sync-main-040-into-the-breaking-release)

## Unreleased - 0.5.0 (breaking release — `agql-auth v0.28.0`)

- **Breaking (Action needed, #1119):** Adopted published `agql-auth` `v0.28.0`
  (commit `9069f57107e24d671e163173268d8a18adc35e07`) alongside
  `graphql-orm-ai` `0.398.0`. Updated test fixtures for boxed
  `AuthPrincipal::User` and `#[non_exhaustive]` `AuthUser`.
  [Migration](MIGRATION.md#adopt-agql-auth-v0280-1119)

## Unreleased - 0.5.0

- **SQL Server TLS selection (#1306):**
  - Added the opt-in `mssql-rustls` pass-through feature mirroring
    `graphql-orm` (`#1037`) and `graphql-orm-ai` (`#1295`):
    `mssql = ["_mssql", "graphql-orm-ai/mssql"]`,
    `mssql-rustls = ["_mssql", "graphql-orm-ai/mssql-rustls"]`, and internal
    `_mssql = []`. SQL Server hosts using `graphql-orm-ai-harnesses` can now
    select `mssql-rustls` to resolve `tiberius/rustls` with `ring` without
    pulling `async-native-tls`, `native-tls`, `openssl-sys`, `aws-lc-rs`, or
    `aws-lc-sys`, while existing `mssql` builds remain on `native-tls`.
  - Added fail-closed compile-time guards in `src/lib.rs` rejecting `_mssql`
    without either `mssql` or `mssql-rustls`, rejecting `mssql` and
    `mssql-rustls` enabled together, and preserving single-backend mutual
    exclusion between `_mssql` and `sqlite` or `postgres`.
  - Extended `scripts/check-dependency-stacks.py` and CI `alternate-features`
    coverage for `graphql-orm-ai-harnesses --no-default-features --features mssql-rustls`.
  [Migration](MIGRATION.md#040-to-050-opt-in-mssql-rustls-sql-server-tls-pass-through-feature)

## Unreleased - 0.4.0

*(Version `0.3.0` is reserved on `next/breaking`.)*

- **Fixed (selective discovery resolution, #1137):** override
  `AiHarnessDiscoveryService::resolve_harnesses` on
  `LocalHarnessControlPlaneHost` so it probes only the requested
  `instance_ids` instead of delegating to `list_harnesses` across every
  configured harness. An unrelated failing probe no longer blocks discovery or
  consented external usage ingestion for healthy requested instances, while
  scope- and instance-level `AiHarnessControlPlaneAccessPolicy` checks (even on
  empty requests), deterministic lexicographic ordering, request deduplication,
  unknown-instance omission, disabled-instance reporting, and fail-closed probe
  and view validation for broken requested instances are preserved.
  [Migration](MIGRATION.md#020-to-040-selective-harness-discovery-resolution)

## Unreleased - 0.3.0 (breaking release)

- **Breaking (#1063):** Added an empty-by-default `environment_allowlist:
  AiHarnessEnvironmentAllowlist` field and `with_environment_allowlist(...)`
  builder on `AiHarnessInstanceConfig`, re-exported
  `AiHarnessEnvironmentAllowlist` and the environment validation helpers from
  `graphql-orm-ai` `0.199.0`, and enforced
  `validate_harness_environment_entry` on every `AiHarnessCommandRequest::env`
  entry in `TokioHarnessCommandRunner::run` before spawning. Subprocesses
  continue to clear the inherited host environment (`env_clear()`) and forward
  only explicitly allowlisted host variables without ever overriding
  driver-owned isolation variables (`NO_COLOR`, `CI`, `profile_env_key`, or
  minimal `Mise` updater `PATH`) or leaking `HOME`, registered profile
  variables, `XDG_*_HOME` or `MISE_*` into updater runs.
  [Migration](MIGRATION.md#explicit-environment-variable-allowlist-for-local-harness-subprocesses-1063)

## Unreleased - 0.2.0

- **Fixed (Grok sign-in detection, #1109):** parse the real
  `$GROK_HOME/auth.json` `"<issuer>::<uuid>"` entry map so Grok instances
  report `signed_in = true` only when a credential entry object contains a
  non-empty `key` or `refresh_token` (emptied `{}` or blank-credential files
  report `signed_in = false` with `credential_owner = None`), and surface the
  sanitized non-secret `email` as `account_label` when present.
- **Changed (Codex reasoning-token accounting, #1109):** derive whether
  `output_tokens` includes `reasoning_output_tokens` from each event's own
  `last_token_usage.total_tokens` where present (`total == input + output`
  subtracts reasoning; `total == input + output + reasoning` keeps them
  disjoint; absent or inconsistent `total_tokens` keeps OpenAI-standard
  inclusive subtraction) rather than guessing the unverified semantics of
  `last_usage_includes_reasoning = false`, preventing reasoning-token
  double-counting.
- **Hardening & operational polish (#1109):**
  - Open `transcript_root` atomically with `O_DIRECTORY | O_NOFOLLOW | O_NONBLOCK`
    on Unix and derive `canonical_root` directly from `/proc/self/fd/<fd>` on
    Linux to narrow the root-swap window between check and canonicalization.
  - Pass an explicit minimal system `PATH` (`/usr/local/bin:/usr/bin:/bin` on
    Unix) to `Mise` updater runs while continuing to omit `HOME` and
    `profile_env_key`.
  - Document that native self-updaters update the OS service user's default
    install rather than a standalone executable under a custom
    `CODEX_HOME`/`GROK_HOME` (and fail closed on post-update verification if
    unchanged).
  - Add direct `O_NONBLOCK` FIFO unit coverage on `open_regular_file_nofollow`
    and remove the stale `"app-server exclusion"` comment in
    `tests/transcript_scan.rs`.
  [Migration](MIGRATION.md#010-to-020-grok-auth-shape-reasoning-accounting-and-scanner-hardening)

## Unreleased - 0.1.0

- **Initial release (ADR-0016 Phase 3, #1056):** introduce companion crate
  `graphql-orm-ai-harnesses` (`graphql-orm-ai-harnesses -> graphql-orm-ai`)
  implementing local-CLI drivers for Codex (`codex`), Claude Code
  (`claude_code`), Grok (`grok_acp`), and Antigravity (`antigravity`) behind a
  narrow crate-local `LocalHarnessDriver`, `LocalHarnessDriverRegistry`, and
  `ReviewedCliCommands` seam designed for future `#1036` consolidation without
  changing `graphql-orm-ai`.
- Implement verified local-CLI discovery (`--version`), install-origin
  classification (`NativeInstaller`, `Npm`, `Mise`, `SystemPackageManager`,
  `WrapperScript`, `ContainerImmutable`, `Unknown`), update advisories, and
  reviewed fixed-argv updaters using only `--help`-verified subcommands
  (`codex update` on `codex-cli 0.174.0`, `claude update` on `2.1.336`,
  `grok update` on `grok 1.0.100`, plus verified non-symlink `mise upgrade`;
  `Npm` and unverified `antigravity` remain manual-only).
- Implement read-only external account inspection and 64-char hex SHA-256
  `credential_fingerprint` computation for Codex (`CODEX_HOME/auth.json` +
  `codex login status`), Claude Code (`CLAUDE_CONFIG_DIR/.credentials.json` +
  `claude auth status --json`), and Grok (`GROK_HOME/auth.json`), plus
  vendor-delegated logout (`codex logout`, `claude auth logout`, `grok logout`).
  Unverified `antigravity` account status, interactive login flows, standalone
  CLI model catalogs, and standalone CLI quota probes fail closed honestly as
  unsupported while supporting real in-band quota ingestion via
  `LocalHarnessControlPlaneHost::apply_in_band_quota_update`.
- Harden subprocess and filesystem handling: shell-free execution in an
  ephemeral empty working directory with `env_clear()` (without hijacking
  `HOME` or passing `profile_env_key` into native updaters), Unix process-group
  termination on both timeout and request cancellation/drop, atomic
  `O_NOFOLLOW | O_NONBLOCK` regular-file opens with `fstat` and canonical-root
  containment checks, non-blocking consent revocation even while an update holds
  the per-instance lock, mandatory post-update version-change and binary SHA-256
  verification, and post-probe consent re-checks.
- Add deferred opt-in Cargo feature `local-transcript-scan` (off by default),
  reachable only through
  `LocalHarnessControlPlaneHost::scan_instance_transcripts` (running inside
  `tokio::task::spawn_blocking`) using host-bound `transcript_root` and
  `transcript_owner_subject`, parsing real Claude Code and Codex JSONL
  transcript schemas with first-`session_meta` forked-subagent attribution,
  exact OpenAI cached/reasoning token accounting (honouring
  `last_usage_includes_reasoning`), and caller-supplied `excluded_session_ids`
  deduplication for sessions already logged by `graphql-orm-ai`.
  [Migration](MIGRATION.md#010-initial-release)
