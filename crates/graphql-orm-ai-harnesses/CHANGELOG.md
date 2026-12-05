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
