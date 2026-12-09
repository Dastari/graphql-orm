---
title: "graphql-orm-ai-harnesses migration guide"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-09
review_by: 2027-06-09
supersedes: []
---

# Migration Guide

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
