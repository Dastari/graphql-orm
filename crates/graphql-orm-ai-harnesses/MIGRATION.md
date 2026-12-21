---
title: "graphql-orm-ai-harnesses migration guide"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-21
review_by: 2027-06-10
supersedes: []
---

# Migration Guide

## 0.12.0 to 0.12.1: re-verify Claude Code CLI commands for 2.1.353 (#1239)

**No action** and no database or data migration is needed.
`CLAUDE_CODE_REVIEWED_COMMANDS.verified_cli_version` advances from
`2.1.336 (Claude Code)` to `2.1.353 (Claude Code)` after re-verifying
`--version`, `update`, `auth status --json`, and `auth logout` against
`2.1.353 (Claude Code)`. No subcommand arguments, authorization checks, or
GraphQL SDL shapes changed.

## 0.11.0 to 0.12.0: strict Antigravity single-instance and fail-closed control-plane restrictions (#1240)

**Action needed** if your host configures `AiHarnessDriverKind::antigravity()`
instances or registers a custom `antigravity` driver. No database or data
migration is needed. Update `graphql-orm-ai` to `0.426.0` alongside this
release.

- **Single instance only:** Configure at most one `antigravity` instance per
  `LocalHarnessControlPlaneHost`. Multiple `antigravity` instances (even with
  distinct IDs) now fail `LocalHarnessControlPlaneHostBuilder::build`.
- **Restricted configuration:** Remove `profile_dir`, non-`None`
  `credential_owner`, `updater_executable_path`, `transcript_root` /
  `transcript_owner_subject`, `environment_allowlist`, `allow_auto_update = true`,
  and `initial_usage_access = Allowed` from `antigravity` instance configs;
  remove any `antigravity`/`antigravity-acp`/`agy` executable path or
  `ANTIGRAVITY_*` env forwarding from non-`antigravity` configs.
- **No custom `antigravity` driver override or alias:**
  `LocalHarnessDriverRegistry::register` and `AiHarnessInstanceConfig::validate`
  now refuse registering or configuring custom drivers for
  `AiHarnessDriverKind::ANTIGRAVITY` and its reserved aliases (`agy`,
  `antigravity_acp`, `antigravity-acp`).
- **Disabled generic probing, quota, and scanning:** `AntigravityHarnessDriver`
  no longer executes unverified `--version` probes (reports `installed = false`
  with all capabilities disabled), and `set_usage_access(Allowed)`,
  `apply_in_band_quota_update`, `quota_snapshot`, `quota_snapshots(Some(antigravity))`,
  `apply_update`, and `scan_instance_transcripts` fail closed with
  `AiError::InvalidConfiguration` and zero subprocess or filesystem calls.
  Mixed `quota_snapshots(None)` omits `antigravity` while continuing to return
  Codex, Claude Code, and Grok ACP snapshots.

## 0.9.2 to 0.11.0: follow `graphql-orm-ai` 0.423.0 (#1036)

**No action** for this package: its API and behaviour are unchanged. It requires
`graphql-orm-ai` `0.423.0`, so a host that also uses that package directly follows
its
[migration guide](../graphql-orm-ai/MIGRATION.md#04210-to-04230-provider-adapters-by-identity-and-neutral-provider-errors-1036).

## 0.9.1 to 0.9.2: inherit workspace dependencies (#1539)

**No action.** Moves repeated inline manifest dependencies to
`{ workspace = true }` with identical resolved dependencies, features, and
packaged manifest requirements. No public API or runtime behavior changes.

## 0.9.0 to 0.9.1: replace tight timeouts and short polling windows in tests (#1542)

**No action.** Test-only release raising tight timeouts and short polling
windows in `graphql-orm-ai-harnesses` unit and integration tests. No public API
or runtime behavior changes.

## 0.9.0: opt-in hybrid post-quantum TLS for PostgreSQL (#1467)

**No action.** Existing features are unchanged. To opt in, replace `postgres` with
`postgres-hybrid-tls` and follow the
[workspace migration guide](../../MIGRATION.md#03300-opt-in-hybrid-post-quantum-tls-for-postgresql-1467).

## 0.8.0: adopt `agql-auth` `v0.29.0` (#1462)

**Action needed** in `graphql-orm-ai-harnesses` `0.8.0` for hosts with direct
`agql-auth` dependencies. Align direct `agql-auth` dependencies on
`tag = "v0.29.0", version = "0.29.0"` (commit
`b2083ad02642e9b338e85f71cb56ae620e4d716d`, `pqc` off by default) alongside
`graphql-orm-ai` `0.400.0`. No database or configuration migration is needed.

[Workspace migration guide](../../MIGRATION.md#03250-adopt-agql-auth-v0290-and-opt-in-router-pqc-ml-dsa-1462)

## 0.7.0: adopt `agql-auth` `v0.28.1` (#1119)

**Action needed** in `graphql-orm-ai-harnesses` 0.7.0 for hosts with direct
`agql-auth` dependencies. Align direct `agql-auth` dependencies on
`tag = "v0.28.1", version = "0.28.1"` (commit
`1ea36861b9d0e553524dbfde36fb170d181d4045`) alongside `graphql-orm-ai` 0.398.0.
Zero breaking API changes relative to `v0.28.0`; no database or configuration
migration is needed.

[Workspace migration guide](../../MIGRATION.md#adopt-agql-auth-v0281-1119)

## 0.6.0: sync main 0.4.0 into the breaking release

**No action** beyond the sections below. 0.6.0 combines
[0.5.0's `agql-auth` `v0.28.0` adoption](#adopt-agql-auth-v0280-1119) and
[0.3.0's explicit environment allowlist](#explicit-environment-variable-allowlist-for-local-harness-subprocesses-1063)
with main's [0.4.0 selective harness discovery resolution](#020-to-040-selective-harness-discovery-resolution).

## Breaking release (unreleased)

### Adopt `agql-auth` `v0.28.0` (#1119)

**Action needed** in `graphql-orm-ai-harnesses` 0.5.0 (skipping `0.4.0` on
`main`) for hosts with direct `agql-auth` dependencies. Align direct `agql-auth`
dependencies on `tag = "v0.28.0", version = "0.28.0"` (commit
`9069f57107e24d671e163173268d8a18adc35e07`) alongside `graphql-orm-ai` 0.207.0.
No database or configuration migration is needed.

[Workspace migration guide](../../MIGRATION.md#adopt-agql-auth-v0280-and-jsonwebtoken-12-1119)

### Explicit environment-variable allowlist for local harness subprocesses (#1063)

**Action needed** in `graphql-orm-ai-harnesses` 0.3.0 for hosts that construct
`AiHarnessInstanceConfig` via a struct literal, pass arbitrary environment
variables directly to `TokioHarnessCommandRunner::run`, or need specific host
environment variables (such as `LANG`, `TZ`, `SSL_CERT_FILE`, or `HTTPS_PROXY`)
forwarded into local harness subprocesses. No database migration is needed.

- `AiHarnessInstanceConfig` adds a public
  `environment_allowlist: AiHarnessEnvironmentAllowlist` field (initialized to
  `AiHarnessEnvironmentAllowlist::empty()` by `AiHarnessInstanceConfig::new`).
  Hosts constructing `AiHarnessInstanceConfig` through `new(...)` continue to
  launch subprocesses with zero inherited host variables by default.
- Hosts that need specific host environment variables forwarded after
  `Command::env_clear()` name them explicitly via
  `AiHarnessInstanceConfig::with_environment_allowlist([...])?`. Driver-owned
  isolation variables (`NO_COLOR`, `CI`, the instance's `profile_env_key`, and
  minimal `PATH` for `Mise` updaters) always take precedence, and reviewed
  updater runs never forward `HOME`, any registered harness profile-directory
  variable, `XDG_*_HOME`, or `MISE_*`.
- `TokioHarnessCommandRunner::run` now validates every `(key, value)` entry in
  `AiHarnessCommandRequest::env` with `validate_harness_environment_entry`
  before spawning, rejecting malformed names, NUL/oversized values, and
  process-injection variables, matched case-insensitively: the prefixes `LD_*`,
  `DYLD_*`, `PYTHON*`, `PERL5*` and `GIT_CONFIG*`, plus `BASH_ENV`, `ENV`, `IFS`,
  `NODE_OPTIONS`, `NODE_PATH`, `PERLLIB`, `RUBYOPT`, `RUBYLIB`,
  `JAVA_TOOL_OPTIONS`, `JDK_JAVA_OPTIONS`, `_JAVA_OPTIONS`, `GCONV_PATH`,
  `ZDOTDIR`, `GIT_SSH_COMMAND`, `GIT_EXEC_PATH`, `LUA_INIT`, `SSLKEYLOGFILE`,
  `PROMPT_COMMAND`, `SHELLOPTS` and `BASHOPTS`.

Before

```rust
let config = AiHarnessInstanceConfig::new(
    AiHarnessInstanceId::new("codex-primary")?,
    AiHarnessDriverKind::codex(),
    "Codex Primary",
)?
.with_executable_path("/usr/local/bin/codex")
.with_profile_dir("/var/lib/app/codex-primary");
```

After

```rust
let config = AiHarnessInstanceConfig::new(
    AiHarnessInstanceId::new("codex-primary")?,
    AiHarnessDriverKind::codex(),
    "Codex Primary",
)?
.with_executable_path("/usr/local/bin/codex")
.with_profile_dir("/var/lib/app/codex-primary")
.with_environment_allowlist(["LANG", "TZ", "SSL_CERT_FILE"])?;
```

## 0.4.0 to 0.5.0: opt-in mssql-rustls SQL Server TLS pass-through feature

**No action** for existing hosts.

- **New opt-in feature (`#1306`):** `graphql-orm-ai-harnesses` now exposes
  `mssql-rustls`, mirroring `graphql-orm` (`#1037`) and `graphql-orm-ai`
  (`#1295`).
  - Keep `features = ["mssql"]` (with `default-features = false`) to stay on
    `tiberius/native-tls`.
  - Switch to `features = ["mssql-rustls"]` (with `default-features = false`)
    to forward `graphql-orm-ai/mssql-rustls` and build with `tiberius/rustls`
    and `ring` without `async-native-tls`, `native-tls`, `openssl-sys`,
    `aws-lc-rs`, or `aws-lc-sys`.
  - Enabling both `mssql` and `mssql-rustls` together, enabling the internal
    `_mssql` feature without one of the two public SQL Server TLS features, or
    combining either SQL Server feature with `sqlite` or `postgres` fails
    closed at compile time.

## 0.2.0 to 0.4.0: Selective harness discovery resolution

**No action** for production hosts (version `0.3.0` is reserved on
`next/breaking`).

- **Selective `resolve_harnesses` override (#1137):**
  `LocalHarnessControlPlaneHost` now overrides
  `AiHarnessDiscoveryService::resolve_harnesses` to inspect and probe only the
  requested `instance_ids` (deduplicated and returned in deterministic
  lexicographic order matching `list_harnesses`). A failing discovery or account
  probe on an unrelated configured harness no longer blocks consented external
  usage ingestion or targeted discovery for healthy instances.
- **Unchanged fail-closed semantics:** scope-level
  `AiHarnessControlPlaneAccessPolicy` authorization is enforced first (including
  for empty `instance_ids`), per-instance policy filtering runs before probing
  so denied instances are omitted without leaking probe errors, unknown
  instances are omitted without probing (causing
  `OrmAiExternalUsageIngestionService` to fail closed with `Forbidden`),
  disabled requested instances continue to report `enabled = false` /
  `AiHarnessReadiness::Disabled`, and broken requested instances continue to
  fail closed with their probe or view-validation error.

## 0.1.0 to 0.2.0: Grok auth shape, reasoning accounting, and scanner hardening

**No action** for production hosts.

- **Grok sign-in detection:** `GrokAcpHarnessDriver::probe_account` now parses
  the real `$GROK_HOME/auth.json` `"<issuer>::<uuid>"` map structure, requires
  a non-empty `key` or `refresh_token` in a credential entry object to report
  `signed_in = true` (emptied `{}` files after logout now report signed out),
  and surfaces the sanitized `email` field as `account_label` when available.
  Any downstream test fixtures using flat `{"api_key": "..."}` JSON should be
  updated to the real nested `"<issuer>::<uuid>"` object shape.
- **Codex transcript reasoning accounting:** `local-transcript-scan` now
  derives whether `output_tokens` includes `reasoning_output_tokens` from each
  event's `last_token_usage.total_tokens` where present and defaults to
  OpenAI-standard inclusive subtraction otherwise, rather than assuming
  `last_usage_includes_reasoning = false` means disjoint. Existing rollouts
  with `total_tokens == input + output` produce identical totals and future
  `false` events will not double-count reasoning tokens.
- **Updaters and root canonicalization:** `Mise` updater runs now receive an
  explicit minimal system `PATH` (`/usr/local/bin:/usr/bin:/bin` on Unix)
  without inheriting host `PATH`, `HOME`, or `profile_env_key`. Native
  self-updaters continue to run without `CODEX_HOME`/`GROK_HOME` or `HOME` and
  therefore update the OS service user's default install rather than a
  standalone install under a custom `CODEX_HOME`/`GROK_HOME`. Local transcript
  scanning opens `transcript_root` atomically with
  `O_DIRECTORY | O_NOFOLLOW | O_NONBLOCK` on Unix and resolves the canonical
  root from `/proc/self/fd` on Linux.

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
