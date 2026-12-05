---
title: "graphql-orm-ai-harnesses changelog"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-05
review_by: 2027-06-05
supersedes: []
---

# Changelog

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
  `credential_fingerprint` computation (plus read-only `codex login status` and
  `claude auth status --json`) and vendor-delegated logout (`codex logout`,
  `claude auth logout`, `grok logout`). Never writes to or truncates vendor
  credential files; interactive login flows, standalone CLI model catalogs, and
  standalone CLI quota probes fail closed honestly as unsupported while
  supporting real in-band quota ingestion via
  `LocalHarnessControlPlaneHost::apply_in_band_quota_update`.
- Harden subprocess and filesystem handling: shell-free execution in an
  ephemeral empty working directory with `env_clear()` (without hijacking
  `HOME`), Unix process-group timeout termination, atomic `O_NOFOLLOW` regular
  file opens, symlink and directory-chain world-writable checks, mandatory
  post-update version-change and binary SHA-256 verification, and post-probe
  consent re-checks.
- Add deferred opt-in Cargo feature `local-transcript-scan` (off by default),
  reachable only through
  `LocalHarnessControlPlaneHost::scan_instance_transcripts` using host-bound
  `transcript_root` and `transcript_owner_subject`, parsing real Claude Code
  and Codex JSONL transcript schemas with exact OpenAI cached/reasoning token
  subtraction and automatic exclusion of `graphql-orm-ai` / Codex `app-server`
  sessions and caller-supplied `excluded_session_ids`.
  [Migration](MIGRATION.md#010-initial-release)
