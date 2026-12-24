---
title: Cumulative upgrade guide
kind: reference
status: active
owner: workspace-maintainers
last_reviewed: 2026-12-22
review_by: 2027-06-04
supersedes: []
---

# Cumulative upgrade guide

This guide lists every workspace release, newest first, so a host that is many
releases behind can plan its upgrade in one pass. Each entry names the package
version that carries the change, marks it **Action needed** or **No action**,
and links to the detailed section in the package's `MIGRATION.md` or
`CHANGELOG.md`.

The package `MIGRATION.md` and `CHANGELOG.md` files stay authoritative for what
each change requires (see
[ADR-0001](../decisions/ADR-0001-documentation-authority-and-lifecycle.md)).
This guide is an index into them. Each summary is a short extract from the
linked section. Read the linked section before you act on an entry.

## How to upgrade across many releases

Choose the target workspace release, then work in this order.

1. **Rebind.** Point every workspace package at the one target workspace tag
   (`tag = "workspace-YYYY.MM.DD.N"`) and record the commit from that release's
   manifest, as its release notes describe. Use the `agql-auth` selector the
   target release requires for every direct Auth dependency, so host, ORM, AI
   and router share one Auth source. Then refresh the lockfile, including any
   nested lockfiles in your own fixtures. The **Workspace** entries and the
   Auth-alignment entries below name each selector change.
2. **Re-approve.** Regenerate the artefacts your deployment reviews and pins,
   and review them again before you ship: SDL, operation catalogues, router
   descriptors, AI capability manifests and indexes, and provider-session
   bindings, as the entries in your range require. Several
   releases change fingerprints or authorization declarations, so a binding
   approved on an older release may no longer match.
3. **Migrate.** Work through every **Action needed** entry after your current
   release, up to and including the target, oldest first. That means reading
   this page from the bottom of your range upwards. Apply source changes, AI
   schema-module versions and managed schema migrations as each linked section
   says. Re-plan unapplied migration plans with the target version before you
   execute them.

Entries marked **No action** need nothing beyond the rebind. An entry marked
**See changelog** has no migration section of its own. Read the linked
changelog to decide.

## Reading an entry

- **Packages** lists every package version in the release. Versions in bold
  changed since the previous workspace release. `graphql-orm` and
  `graphql-orm-macros` always move together.
- A package can advance by several versions in one workspace release. The
  intermediate versions were merged to main but never tagged, so each one has
  its own entry under the release that first published it.
- **Workspace** entries are workspace-wide notes from the root `MIGRATION.md`
  that have no package version, such as Auth selector changes. They are listed
  under the first release that contained them.
- `workspace-2026.08.12.1` is the oldest tagged release. For earlier history,
  see the package changelogs.

## Releases

### Unreleased

Changes merged to main after the latest workspace release.

Versions on main (bold where they differ from the latest release): **`graphql-orm` 0.356.0**; **`graphql-orm-macros` 0.356.0**; `graphql-orm-operation-catalog` 0.26.1; `graphql-orm-storage` 0.36.0; `graphql-orm-backup` 0.45.4; `graphql-orm-ai-tool-profiles` 0.54.0; `graphql-orm-ai` 0.435.0; `graphql-orm-ai-harnesses` 0.12.1; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.40.0.

- **Action needed** (`graphql-orm` and `graphql-orm-macros` 0.356.0, #1727). [Regenerate pending SQLite enforcement and PostgreSQL append-only creation plans](../../MIGRATION.md#append-only-object-collisions-1727), apply SQLite changes through the ORM and remove custom constraints on its retention context.

### workspace-2026.12.23.2

Commit `0f5250918532` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.23.2)

Packages (changed in bold): **`graphql-orm` 0.355.0**; **`graphql-orm-macros` 0.355.0**; `graphql-orm-operation-catalog` 0.26.1; `graphql-orm-storage` 0.36.0; `graphql-orm-backup` 0.45.4; `graphql-orm-ai-tool-profiles` 0.54.0; `graphql-orm-ai` 0.435.0; `graphql-orm-ai-harnesses` 0.12.1; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.40.0.

- **No action** (`graphql-orm` and `graphql-orm-macros` 0.355.0, #1725). A SQLite plan that creates an append-only table now [contains only `CREATE` statements](../../MIGRATION.md#new-append-only-tables-on-sqlite-1725) for it, and fails without changes if a name is taken. Applied migrations and plans for existing tables are unchanged. Action needed only if you renamed an append-only table outside the ORM, have table names that differ only in special characters, changed the ORM's `__graphql_orm_retention_context` table, or migrate on a connection with a TEMP table of the same name.

### workspace-2026.12.23.1

Commit `d6ee6547528c` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.23.1)

Packages (changed in bold): **`graphql-orm` 0.354.0**; **`graphql-orm-macros` 0.354.0**; `graphql-orm-operation-catalog` 0.26.1; `graphql-orm-storage` 0.36.0; `graphql-orm-backup` 0.45.4; `graphql-orm-ai-tool-profiles` 0.54.0; `graphql-orm-ai` 0.435.0; `graphql-orm-ai-harnesses` 0.12.1; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.40.0.

- **Action needed** (`graphql-orm` and `graphql-orm-macros` 0.354.0, #1722) for hosts that use `external_create_receipt` on SQL Server. A create whose transaction a trigger or the server ended early now [reports `Indeterminate` instead of `RolledBack`](../../MIGRATION.md#external-create-outcomes-on-sql-server-1722). Keep such a claim and reconcile it, because the row may exist.
- **No action** (`graphql-orm` and `graphql-orm-macros` 0.354.0, #1716). The opt-in [`transaction_with_outcome`](../../MIGRATION.md#sql-server-transaction-outcomes-1716) reports whether SQL Server confirmed the commit or rollback of one callback transaction. Existing transaction calls are unchanged.

### workspace-2026.12.22.2

Commit `2ff4e408ac47` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.22.2)

Packages (changed in bold): **`graphql-orm` 0.353.0**; **`graphql-orm-macros` 0.353.0**; **`graphql-orm-operation-catalog` 0.26.1**; `graphql-orm-storage` 0.36.0; `graphql-orm-backup` 0.45.4; `graphql-orm-ai-tool-profiles` 0.54.0; **`graphql-orm-ai` 0.435.0**; `graphql-orm-ai-harnesses` 0.12.1; `graphql-orm-router-protocol` 0.7.0; **`graphql-orm-router` 0.40.0**.

- **No action** (`graphql-orm` and `graphql-orm-macros` 0.353.0, #677). [Shared relation resolvers](../../MIGRATION.md#shared-relation-resolvers-677) reduce compiler memory for entities with relations. The schema, catalogues and policy checks are unchanged.
- **No action** (`graphql-orm-ai` 0.435.0, #1707). Claude Code, Codex app-server and Grok ACP [keep a retained session](../../crates/graphql-orm-ai/MIGRATION.md#04340-to-04350-refused-resumes-that-keep-the-session-1707) when they refuse its resume before starting a process, for example at full capacity.
- **Action needed** (`graphql-orm-ai` 0.434.0, #184) for hosts that list the session, run, message or attachment summaries and give users a tenant claim. A tenant-bound caller [no longer sees their own sessions from another tenant or from no tenant](../../crates/graphql-orm-ai/MIGRATION.md#04330-to-04340-tenant-isolation-in-every-summary-184) in these summaries. Check that stored session tenants match your claims exactly. Existing rows, SDL and the AI schema module are unchanged, and callers without a tenant claim are unaffected.
- **No action** (`graphql-orm-ai` 0.433.0, #1240, #1708, #1709). A Grok or Antigravity turn now ends when the harness [reports any setting other than the registered ones](../../crates/graphql-orm-ai/MIGRATION.md#04320-to-04330-settings-reports-from-acp-harnesses-1240-1708-1709). Antigravity production launches remain disabled.
- **No action** (`graphql-orm-ai` 0.432.0, #1239). Hosts can opt in to [retained Claude Code sessions](../../crates/graphql-orm-ai/MIGRATION.md#04311-to-04320-claude-code-retained-sessions-1239) with approval park and resume, exact deletion and transcript-scan exclusions.
- **No action** (`graphql-orm-operation-catalog` 0.26.1, #1706). [Repeated entities](../../MIGRATION.md#operation-catalogue-0261-host-only-members-of-repeated-entities-1706) keep the host-only input members of every equal copy, so a deserialized copy no longer drops the live producer's members. Composition refuses copies that describe the same input object differently. Action needed only if you compose one entity from two in-memory producers that disagree: compose it from the live producer alone.
- **No action** (`graphql-orm-router` 0.40.0, #1711, #1712). The workspace release attaches a compiled Linux router (`x86_64-unknown-linux-gnu`, `auth-agql`) with both changes below.
- **No action** (`graphql-orm-router` 0.40.0, #1711). Operators can allow [operation deadlines above 300 seconds](../../crates/graphql-orm-router/MIGRATION.md#0390-to-0400-operation-deadlines-above-300-seconds-1711), up to 1800 seconds, with `maxOperationDeadlineMs`. Raise proxy timeouts to match; a restart still cuts such an operation after `gracefulShutdownTimeoutSeconds`.
- **No action** (`graphql-orm-router` 0.40.0, #1712). A [graceful shutdown](../../crates/graphql-orm-router/MIGRATION.md#0390-to-0400-graceful-shutdown-finishes-accepted-operations-1712) finishes accepted operations, including WebSocket queries and mutations, up to `gracefulShutdownTimeoutSeconds`.

### workspace-2026.12.22.1

Commit `7fb7194c5272` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.22.1)

Packages (changed in bold): **`graphql-orm` 0.352.0**; **`graphql-orm-macros` 0.352.0**; **`graphql-orm-operation-catalog` 0.26.0**; `graphql-orm-storage` 0.36.0; `graphql-orm-backup` 0.45.4; `graphql-orm-ai-tool-profiles` 0.54.0; `graphql-orm-ai` 0.431.1; `graphql-orm-ai-harnesses` 0.12.1; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.39.0.

- **No action** (`graphql-orm-router` 0.39.0, #1703). The workspace release attaches a compiled Linux router (`x86_64-unknown-linux-gnu`, `auth-agql`), which accepts scoped [operation deadlines](../../crates/graphql-orm-router/MIGRATION.md#0384-to-0390-operation-deadlines-1678). The router source is unchanged since `workspace-2026.12.21.1`.
- **Action needed — Breaking** (`graphql-orm-operation-catalog` 0.26.0, `graphql-orm` and `graphql-orm-macros` 0.352.0, #1649) for Rust code that constructs or exhaustively matches `GraphqlGeneratedInputMember`. Add `filter_input: None` to struct literals and the field or `..` to patterns. Other hosts only rebind: SDL, serialized catalogues and fingerprints are unchanged. See [host-only filter contracts](../../MIGRATION.md#host-only-filter-contracts-1649).

### workspace-2026.12.21.1

Commit `1e61f58d4b3f` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.21.1)

Packages (changed in bold): **`graphql-orm` 0.351.0**; **`graphql-orm-macros` 0.351.0**; `graphql-orm-operation-catalog` 0.25.0; `graphql-orm-storage` 0.36.0; `graphql-orm-backup` 0.45.4; `graphql-orm-ai-tool-profiles` 0.54.0; **`graphql-orm-ai` 0.431.1**; **`graphql-orm-ai-harnesses` 0.12.1**; `graphql-orm-router-protocol` 0.7.0; **`graphql-orm-router` 0.39.0**.

- **No action** (`graphql-orm-ai-harnesses` 0.12.1, #1239). [Claude Code CLI verification](../../crates/graphql-orm-ai-harnesses/MIGRATION.md#0120-to-0121-re-verify-claude-code-cli-commands-for-21353-1239) updates `CLAUDE_CODE_REVIEWED_COMMANDS` for `2.1.353 (Claude Code)`.
- **No action** (`graphql-orm-ai` 0.431.1, #1240). [Antigravity verified descriptor launch](../../crates/graphql-orm-ai/MIGRATION.md#04310-to-04311-antigravity-verified-descriptor-launch-1240) executes verified inodes by descriptor on Linux (requiring mounted `procfs`; macOS read-only mount check is source-reviewed only) and fences spawn cancellation under the OS-user lease. Production launches remain disabled.
- **No action** (`graphql-orm` and `graphql-orm-macros` 0.351.0, #1697). [SQL Server external create receipts](../../MIGRATION.md#commit-gates-for-external-receipts-1697) can provide a commit gate and an asynchronous check before submission.
- **No action** (`graphql-orm-ai` 0.431.0, #1657). Hosts can enable [settled usage summaries](../../crates/graphql-orm-ai/MIGRATION.md#04303-to-04310-settled-usage-summaries-1657) with separate personal and whole-scope grants.
- **No action** (`graphql-orm` and `graphql-orm-macros` 0.350.0, #677). [Shared subscription dispatch](../../MIGRATION.md#shared-subscription-dispatch-677) reduces generated code per entity while preserving the schema and catalogues.
- **No action** (`graphql-orm-ai` 0.430.3, #1239). [Claude Code streaming tests](../../crates/graphql-orm-ai/MIGRATION.md#04302-to-04303-claude-code-streaming-tests-1239) cover text delivery and usage when assistant frames arrive between blocks.
- **No action** (`graphql-orm` and `graphql-orm-macros` 0.349.0, #1690). [External SQL Server create receipts](../../MIGRATION.md#external-sql-server-create-receipts-1690) support offline replay through a host journal.
- **No action** (`graphql-orm` and `graphql-orm-macros` 0.348.0, #1689). [SQL Server commit gates](../../MIGRATION.md#sql-server-commit-gates-1689) let the transaction owner reserve a local permit for commit and check its outcome after cancellation.
- **No action** (`graphql-orm-ai` 0.430.2, #1240). [Antigravity child ownership](../../crates/graphql-orm-ai/MIGRATION.md#04301-to-04302-antigravity-child-ownership-1240) covers stdio setup under the OS-user lease. Production launches remain disabled.
- **No action** (`graphql-orm-ai` 0.430.1, #1686). [Harness quota tests](../../crates/graphql-orm-ai/MIGRATION.md#04300-to-04301-quota-query-tests-1686) cover both GraphQL naming conventions.
- **No action** (`graphql-orm-ai` 0.430.0, #1657). Hosts can independently enable [budget ceiling and provider availability lists](../../crates/graphql-orm-ai/MIGRATION.md#04293-to-04300-administrative-lists-1657) under existing configuration record policies.
- **No action** (`graphql-orm-ai` 0.429.3, #1240). [Private Antigravity stdio](../../crates/graphql-orm-ai/MIGRATION.md#04292-to-04293-antigravity-stdio-1240) bounds child pipes. Production launches remain disabled.
- **No action** (`graphql-orm-ai` 0.429.2, #1240). [Antigravity verification](../../crates/graphql-orm-ai/MIGRATION.md#04291-to-04292-antigravity-launch-verification-1240) bounds version output draining off the async executor. Production launches remain disabled.
- **No action** (`graphql-orm` and `graphql-orm-macros` 0.347.0, #1655). [Hidden source propagation](../../MIGRATION.md#hidden-source-keys-for-upward-changes-1655) can opt into private, bounded delete authorization and checks both rows at enqueue and delivery.
- **No action** (`graphql-orm-ai` 0.429.1). [Regression tests](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---04291) only. Runtime behavior is unchanged.
- **No action** (`graphql-orm` and `graphql-orm-macros` 0.346.0, #1680). [Immutable create receipts](../../MIGRATION.md#immutable-generated-create-receipts-1680) let a host authorize and replay a journalled result independently of the current row.
- **No action** (`graphql-orm` and `graphql-orm-macros` 0.345.0, #1675). [SQLite create preparation](../../MIGRATION.md#sqlite-create-preparation-1675) can acquire a private guard before the writer and retain it through transaction completion.
- **No action** (`graphql-orm-router` 0.39.0, #1673). Trusted embedded clients can opt into [private continuation queries](../../crates/graphql-orm-router/MIGRATION.md#0384-to-0390-private-continuation-queries-1673) with one static subgraph.
- **No action** (`graphql-orm-router` 0.39.0, #1678). [Operation deadlines](../../crates/graphql-orm-router/MIGRATION.md#0384-to-0390-operation-deadlines-1678) can extend HTTP request and fetch timeouts for approved documents and destinations.
- **No action** (`graphql-orm` and `graphql-orm-macros` 0.344.0, #677). [Unbound ordering](../../MIGRATION.md#unbound-ordering-677) generates less Rust with the same SQL and schema.
- **No action** (`graphql-orm` and `graphql-orm-macros` 0.343.2, #1666). [Compile tests](../../MIGRATION.md#compile-test-lockfiles-1666) now use a fresh generated lockfile for each group.
- **No action** (`graphql-orm-ai` 0.429.0, #1239). Factories can opt in to [Claude Code quota observations](../../crates/graphql-orm-ai/MIGRATION.md#04280-to-04290-claude-code-quota-observations-1239) for a registered instance.

### workspace-2026.12.18.1

Commit `e00cd89b58ba` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.18.1)

Packages (changed in bold): **`graphql-orm` 0.343.1**; **`graphql-orm-macros` 0.343.1**; `graphql-orm-operation-catalog` 0.25.0; `graphql-orm-storage` 0.36.0; `graphql-orm-backup` 0.45.4; `graphql-orm-ai-tool-profiles` 0.54.0; **`graphql-orm-ai` 0.428.0**; **`graphql-orm-ai-harnesses` 0.12.0**; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.38.4.

- **No action** (`graphql-orm` and `graphql-orm-macros` 0.343.1, #1664). [SQLite no-wait cancellation tests](../../MIGRATION.md#sqlite-no-wait-cancellation-tests-1664) now synchronize with the worker and the completed write.
- **Action needed** (graphql-orm-ai 0.428.0, #184) for policy config literals and hosts pinning SDL. Replace literals with `AiProjectionPolicyConfig::new(access)` and review the additive `*SummaryChanged` roots. Opt in to delivery with `with_changed_subscriptions` and `install_with`. See [projection subscriptions](../../crates/graphql-orm-ai/MIGRATION.md#04270-to-04280-projection-subscriptions-184) for burst volume, lag, silent visibility loss and durable `aiSessionEvents` history.
- **No action** (`graphql-orm` and `graphql-orm-macros` 0.343.0, #1659). [SQLite generated mutations](../../MIGRATION.md#sqlite-no-wait-generated-mutations-1659) can report contention before transaction hooks on opted-in requests.
- **No action** (`graphql-orm` and `graphql-orm-macros` 0.342.1, #1650). [Compile tests under PascalCase](../../MIGRATION.md#compile-tests-under-pascalcase-1650) now check the same diagnostics as default builds.
- **Action needed** (graphql-orm-ai 0.427.0, #184) for `compose_schema_roots!` hosts listing the four original projections and for Rust `AiSessionSummary` literals. Add `AiApprovalSummary` to the `ai` set even with `AiProjectionPolicy::install` and initialize `approvals` in struct literals. See [how the new SDL field resolves](../../crates/graphql-orm-ai/MIGRATION.md#04260-to-04270-approval-summaries-184). No data migration is needed.
- **Action needed — Breaking** (AI 0.426.0, AI Harnesses 0.12.0, #1240). Adds the
  opt-in `provider-antigravity-acp` interactive human-only ACP adapter
  (`local_harness:acp:antigravity`, `BrokerOnly`, shared internal `providers/acp`
  primitives, one launch attempt per run binding, closed/empty production
  official-binary allowlist in Slice A,
  `AI_SCHEMA_MODULE_VERSION` unchanged at `"0.95.0"` with no data migration),
  and enforces always-on Antigravity control-plane restrictions even when the
  feature is off: single-instance limit, disabled unverified generic `--version`
  probing, blocked custom `antigravity` driver overrides and reserved
  executable/env aliases, and hard refusals for `antigravity` quota pooling,
  quota reads/updates, forged snapshots, usage-access consent, auto-updates,
  and local transcript scanning.
  [AI Migration](../../crates/graphql-orm-ai/MIGRATION.md#04250-to-04260-antigravity-acp-provider-slice-a-and-control-plane-restrictions-1240) ·
  [Harnesses Migration](../../crates/graphql-orm-ai-harnesses/MIGRATION.md#0110-to-0120-strict-antigravity-single-instance-and-fail-closed-control-plane-restrictions-1240) ·
  [AI Changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---04260) ·
  [Harnesses Changelog](../../crates/graphql-orm-ai-harnesses/CHANGELOG.md#unreleased---0120)
- **No action** (`graphql-orm` and `graphql-orm-macros` 0.342.0, #184). Adds opt-in [same-table companion `Changed` witnesses](../../MIGRATION.md#same-table-companion-changed-witnesses-184) (`ChangedCompanion`, `Database::enable_changed_companion`, `changed_companions`, `changed_source = "companion"`, and the companion opt-in for read-only `compose_schema_roots!` sets).

### workspace-2026.12.17.4

Commit `56c2971c7515` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.17.4)

Packages (changed in bold): **`graphql-orm` 0.341.0**; **`graphql-orm-macros` 0.341.0**; `graphql-orm-operation-catalog` 0.25.0; `graphql-orm-storage` 0.36.0; `graphql-orm-backup` 0.45.4; `graphql-orm-ai-tool-profiles` 0.54.0; **`graphql-orm-ai` 0.425.0**; `graphql-orm-ai-harnesses` 0.11.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.38.4.

- **No action** (`graphql-orm` and `graphql-orm-macros` 0.341.0, #1651). [SQLite no-wait state machine transactions](../../MIGRATION.md#sqlite-no-wait-state-machine-transactions-1651) report contention before callback entry.
- **No action** (ORM/macros 0.340.1, #1647). Handwritten `#[graphql_object_fields]` methods accept supported `#[graphql(...)]` options without an explicit field name. [Migration](../../MIGRATION.md#03401)
- **No action** (AI 0.425.0, #1239). Adds the opt-in `provider-claude-code`
  local harness adapter (`AiClaudeCodeProvider`, `AiClaudeCodeRegistration`,
  `AiClaudeCodeLaunchProfile`, `AiClaudeCodeSupportedVersions`,
  `AiClaudeCodeWireProcess`, `AiClaudeCodeSdkBroker`, `AiClaudeCodeUsage`) for
  run-scoped `BrokerOnly` (`--no-session-persistence`) `stream-json` execution
  over host-owned stdio pipes with external `CLAUDE_CONFIG_DIR` credential
  custody, `--bare` and billing/endpoint env refusals, init attestation, 3-tier
  tolerance, `FencedTransport` write-fence poisoning, side-model drift refusal,
  and additive `cache_write_input_tokens` / `harness_kind = "claude_code"` /
  `provider_instance_id` usage attribution via
  `AiBudgetService::reconcile_with_usage_details` (`AI_SCHEMA_MODULE_VERSION`
  remains `"0.95.0"`).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#04241-to-04250-claude-code-local-harness-provider-slice-a-1239) ·
  [Changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---04250)

### workspace-2026.12.17.3

Commit `9a0552583331` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.17.3)

Packages (changed in bold): **`graphql-orm` 0.340.0**; **`graphql-orm-macros` 0.340.0**; `graphql-orm-operation-catalog` 0.25.0; `graphql-orm-storage` 0.36.0; `graphql-orm-backup` 0.45.4; `graphql-orm-ai-tool-profiles` 0.54.0; `graphql-orm-ai` 0.424.1; `graphql-orm-ai-harnesses` 0.11.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.38.4.

- **Action needed — Breaking** (ORM/macros 0.340.0, GHSA-4pxr-w5rj-5m3f). ORM-owned objects accept only `rename_fields` on structs and `name`, `skip` and `skip_output` on fields in `#[graphql(...)]`. All other options, including `guard`, `visible`, `directive`, `requires_scopes`, `cache_control`, `inaccessible`, `tag`, `flatten` and `complexity`, fail compilation. Use ORM policies or delegate to `SimpleObject`. [Migration](../../MIGRATION.md#orm-owned-output-options-ghsa-4pxr-w5rj-5m3f)
- **Action needed — Breaking** (ORM/macros 0.340.0, GHSA-6cxv-w26w-mh9p). Enabled scalar output skips hide GraphQL fields. For write-input exclusion alone use `#[graphql_orm(skip_input)]` and review predicates, ordering and subscriptions. [Migration](../../MIGRATION.md#scalar-output-skips-ghsa-6cxv-w26w-mh9p)

### workspace-2026.12.17.2

Commit `9c0a7c751505` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.17.2)

Packages (changed in bold): **`graphql-orm` 0.339.0**; **`graphql-orm-macros` 0.339.0**; `graphql-orm-operation-catalog` 0.25.0; `graphql-orm-storage` 0.36.0; `graphql-orm-backup` 0.45.4; `graphql-orm-ai-tool-profiles` 0.54.0; `graphql-orm-ai` 0.424.1; `graphql-orm-ai-harnesses` 0.11.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.38.4.

- **No action** (ORM/macros 0.339.0, #1644). Adds opt-in
  `#[graphql_orm(auto_generated = "mssql_identity")]` for single-column
  non-nullable signed integer (`i16`/`i32`/`i64`) SQL Server `IDENTITY` primary
  keys under `backend = "mssql"` and `schema_policy = "external_writable"`.
  Omits the key from create inputs and `INSERT` bindings, verifies
  `COLUMNPROPERTY(..., 'IsIdentity') = 1` before `INSERT`, reads back the exact
  key via `SCOPE_IDENTITY()` and post-image on the same connection inside the
  caller transaction, supports `AFTER INSERT` triggers and
  `create_acknowledge = true`, refuses non-`IDENTITY` PKs, `NULL`
  `SCOPE_IDENTITY()`, overflow, and unsupported surfaces fail-closed, and
  preserves policies, hooks (`Before` receives empty `id == ""`, never `"0"`),
  deferred `Changed` events, and rollback gaps.
  [Migration](../../MIGRATION.md#sql-server-identity-primary-keys-on-generated-creates-1644)

### workspace-2026.12.17.1

Commit `461481ca9e75` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.17.1)

Packages (changed in bold): **`graphql-orm` 0.338.0**; **`graphql-orm-macros` 0.338.0**; **`graphql-orm-operation-catalog` 0.25.0**; `graphql-orm-storage` 0.36.0; `graphql-orm-backup` 0.45.4; `graphql-orm-ai-tool-profiles` 0.54.0; `graphql-orm-ai` 0.424.1; `graphql-orm-ai-harnesses` 0.11.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.38.4.

- **Action needed — Breaking** (ORM/macros 0.338.0, #215). Filterable/sortable
  columns with `read = false`, `#[input_only]`, or `#[graphql(skip)]` are
  removed from public GraphQL `WhereInput`, `OrderByInput`,
  `KeysetOrderByInput`, SDL, and operation-catalog input members by default
  (kept as `#[graphql(skip)]` typed Rust repository fields); existing client
  queries and persisted operations using them fail validation unless the field
  adds `filter = "public"` or `order = "public"`. Entities whose only sortable
  fields were unreadable/skipped now emit an empty-`OrderByInput` compile
  diagnostic, and outstanding keyset cursors for affected entities fail with
  `CURSOR_INVALID` (public-only entities keep byte-identical cursors;
  repository-only predicate values are never digested into cursors).
  `#[graphql_orm(private)]` continues to default to no filter/order unless
  `filter = "repository"` / `order = "repository"` is also declared. Readable
  `filter = "repository"` columns retain their generated DB indexes;
  hand-written `ColumnDef`/`FieldMetadata` literals add
  `is_repository_filterable` and `is_repository_sortable`.
  [Migration](../../MIGRATION.md#separate-private-repository-predicates-from-public-graphql-filters-215)
- **Action needed — Breaking** (ORM/macros 0.338.0, operation catalogue 0.25.0,
  #207) only for code that constructs `GraphqlSemanticCatalog` with a struct
  literal: add `scope_matching: GraphqlScopeMatchingMode::Exact` or use a
  `compose*` constructor. Everyone else: no action. A host can install its own
  `ScopeMatcher` with `DatabaseBuilder::scope_matching` to decide declared
  operation scopes with established rules such as hierarchical or administrator
  scopes; exact matching stays the default. Shape, empty-requirement refusal,
  row and tenant policy stay ORM-owned, failures and mismatched schema data
  deny with `AUTHORIZATION_MISCONFIGURED`, and open `Changed` subscriptions
  follow the current matcher. Catalogues declare `scope_matching: "host_custom"`,
  the router export treats those requirements as subgraph-owned, and
  `federation_sdl_with_scope_matching` publishes the agreeing Federation SDL.
  [Migration](../../MIGRATION.md#host-scope-matching-for-generated-operation-authorization-207)
- **Action needed — Breaking** (ORM/macros 0.338.0, #211). Upward `Changed`
  propagation (`propagate_change = "up"`) preserves `source_condition` and
  `target_condition` discriminators in server-only provenance witnesses
  (including committed relation transitions, #255), evaluating them in hoisted
  runtime helpers before queueing and re-proving them against current committed
  rows and `RowPolicy`/`FieldPolicy` before release. Compile-time checks now
  reject `read = false` upward-propagated relations using unreadable/private
  keys and conditional upward-propagated relations whose discriminator is
  `subscribe = false`, `#[graphql(skip)]`, or a custom subscription resolver;
  make those columns readable and subscribable or remove
  `propagate_change = "up"`.
  [Migration](../../MIGRATION.md#conditional-relation-discriminators-in-changed-propagation-witnesses-211)

### workspace-2026.12.16.4

Commit `206e7edc73e2` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.16.4)

Packages (changed in bold): **`graphql-orm` 0.337.0**; **`graphql-orm-macros` 0.337.0**; `graphql-orm-operation-catalog` 0.24.1; `graphql-orm-storage` 0.36.0; `graphql-orm-backup` 0.45.4; `graphql-orm-ai-tool-profiles` 0.54.0; **`graphql-orm-ai` 0.424.1**; `graphql-orm-ai-harnesses` 0.11.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.38.4.

- **No action** (ORM/macros 0.337.0, #248, #255). Adds opt-in relation-scoped
  `ReadPredicate` binding via `RowPolicy::relation_read_predicate`,
  `RelationReadScope`, `ReadVisibility::narrow`, and
  `Database::relation_read_visibility` (#248), narrowing specific generated
  static GraphQL relations, relation filters, and relation-count orderings
  without altering the target entity's global `RowPolicy::read_visibility` or
  root-query audience (default `Ok(None)`). Also extends generated `Changed`
  propagation so an update that moves a child away from a propagated parent
  invalidates the former parent after commit (#255), across GraphQL,
  repository, composite, compare-and-swap, upsert, bulk, and transaction
  updates, gated by current source/parent authority plus the new default-deny
  `RowPolicy::can_read_relation_transition` opt-in; rollbacks and failed
  commits release neither parent and transactions release only the net
  transition per source row and relation. Row policy wrappers must forward
  both new methods.
  [Migration](../../MIGRATION.md#03370-relation-scoped-read-predicates-and-committed-relation-transition-invalidation-248-255)
- **No action** (AI 0.424.1, #1640, #248, #255). Explicit transient
  identity-service dependency outages (`AuthServiceUnavailable`, `Store`) and
  timed rate-limit/abuse-control backoffs (`AuthThrottled`, `AuthLocked`) from
  `CurrentPrincipalResolver` now stay
  `ToolExecutionError::AuthorityUnavailable` /
  `AiError::ToolAuthorityUnavailable` (without provenance) or
  `ToolPreExecutionRejectionReason::TemporarilyUnavailable` (with provenance)
  across tool execution, preauthorization, and approved execution, with zero
  executor calls and no mutation replay; genuine refusals, expired references,
  delegated references, and changed bindings remain denials (#1640).
  `AiProjectionPolicy` also forwards `RowPolicy::relation_read_predicate` and
  `RowPolicy::can_read_relation_transition` to the wrapped host row policy for
  host entities while keeping AI projection entities isolated (#248, #255).
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#04240-to-04241-principal-outage-handling-and-forwarded-row-policy-hooks-1640-248-255)

### workspace-2026.12.16.3

Commit `f951d9e6d33d` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.16.3)

Packages (changed in bold): **`graphql-orm` 0.336.0**; **`graphql-orm-macros` 0.336.0**; `graphql-orm-operation-catalog` 0.24.1; **`graphql-orm-storage` 0.36.0**; `graphql-orm-backup` 0.45.4; **`graphql-orm-ai-tool-profiles` 0.54.0**; **`graphql-orm-ai` 0.424.0**; `graphql-orm-ai-harnesses` 0.11.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.38.4.

- **No action** (AI tool profiles 0.54.0, AI 0.424.0, #1631). An authority
  service that gave no answer is now reported as a retryable outage, not a
  denial. Issuers and request-context factories may return
  `ToolExecutionError::AuthorityUnavailable` (keep `Authorization` for a
  completed refusal); the runtime reports `AiError::ToolAuthorityUnavailable`
  (`AI_TOOL_AUTHORITY_UNAVAILABLE`) and the model sees the retryable
  `temporarily_unavailable` tool failure. A mutation executor that claims the
  outage after transport still fails as uncertain.
  [AI tool profiles migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0540-retryable-authority-unavailable-errors-1631) ·
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#04231-to-04240-retryable-authority-outages-1631)
- **No action** (AI 0.424.0, #184). Hosts can list the new read-only
  `AiSessionSummary`, `AiRunSummary`, `AiMessageSummary` and
  `AiAttachmentSummary` projections in their own `schema_roots!`, or as an
  `external_read_only` root set beside a `managed` one on the same backend,
  and wrap their entity and row policies with `AiProjectionPolicy::install`.
  The projections expose only safe columns, generate no writes or `Changed`
  subscriptions, enforce owner, tenant and `AiAccessPolicy` row decisions, and
  fail closed under partial wiring or `LegacyPermissive`; nothing changes for
  hosts that do not opt in, and `AI_SCHEMA_MODULE_VERSION` stays `"0.95.0"`.
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#04231-to-04240-policy-safe-read-only-projections-184)
- **No action** (ORM/macros 0.336.0, #222). Exposes verified request and
  authenticated cursor-bound `PolicyClock` values (`CursorPolicyClock`) to
  `RowPolicy::read_visibility_with_authority` and
  `RowPolicy::can_read_row_with_authority` via `PolicyAuthority::policy_clock`
  and `PolicyAuthority::cursor_policy_clock`. Clock-bound `gomp2` cursors are
  authenticated before `RowPolicy` runs, delivering the pinned cutoff clock
  across SQL-predicate and residual callbacks while still re-checking current
  authorization on every page. Existing `RowPolicy` implementations and
  generated SDL/fingerprints are unchanged.
  [Migration](../../MIGRATION.md#03360-authenticated-cursor-bound-policy-clocks-for-row-policies-222)
- **No action** (Storage 0.36.0, #172). Adds strictly additive read-only,
  destination- and account-bound capacity observations
  (`BlobStore::observe_capacity`, `StorageService::observe_capacity`,
  `StorageCapacityObservation`, `StorageCapacityBinding`,
  `StorageCapacitySemantics`, `StorageCapacityInvalidationReason`, and
  `S3CapacityMode`) across local (`fstatvfs` non-privileged filesystem free
  space excluding root-reserved blocks on Unix — not per-user/group `quotactl`
  disk quotas; `GetDiskFreeSpaceExW` bound to the effective token user SID on
  Windows), native SMB (`FileFsFullSizeInformation`), and S3 backends while
  keeping custom `BlobStore` implementations backwards-compatible as
  `Unsupported`.
  [Storage migration](../../crates/graphql-orm-storage/MIGRATION.md#0352-to-0360-destination-and-account-bound-capacity-observations-172)

### workspace-2026.12.16.2

Commit `723f0ac4726d` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.16.2)

Packages (changed in bold): **`graphql-orm` 0.335.0**; **`graphql-orm-macros` 0.335.0**; `graphql-orm-operation-catalog` 0.24.1; `graphql-orm-storage` 0.35.2; `graphql-orm-backup` 0.45.4; `graphql-orm-ai-tool-profiles` 0.53.1; `graphql-orm-ai` 0.423.1; `graphql-orm-ai-harnesses` 0.11.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.38.4.
- **No action** (ORM/macros 0.335.0, #1616). `compose_schema_roots!` accepts
  root sets that share a backend, such as read-only and `external_writable` SQL
  Server sets behind two logins, when each declares a distinct `source_label`
  and its `Database` carries it. Each generated resolver reaches its own
  entity's handle, and startup refuses missing, swapped or wrongly labelled
  handles. Schemas with one root set per backend are unchanged.
  [Migration](../../MIGRATION.md#1-same-backend-multi-source-composed-schemas-1616)
- **No action** (ORM/macros 0.335.0, #1617). Composite-key entities can
  generate GraphQL `create`, `update` and `delete` mutations by listing them
  in `mutation_shapes`; update and delete take the complete key as
  `key: <Entity>KeyInput!` and run the full generated write pipeline. They
  require a registered `EntityPolicy` provider. Composite entities without
  `mutation_shapes` are unchanged.
  [Migration](../../MIGRATION.md#2-composite-key-graphql-create-update-and-delete-mutations-1617)
- **No action** (ORM/macros 0.335.0, #1618). `create_acknowledge = true` lets
  the `Before` hook of a generated create (standard, composite-key or
  `append_only`) acknowledge an idempotent retry with
  `acknowledge_create_without_write::<E>(key)`: no insert, `After` hook,
  `Changed` event or `notify_with`, and `replayed: true` with the earlier row
  re-read under the read policy. Only opted-in entities gain `replayed` on
  `<Entity>Result`.
  [Migration](../../MIGRATION.md#3-create-side-acknowledge-without-write-1618)
- **No action** (ORM/macros 0.335.0, #1622). Internal-error events carry a
  non-sensitive `cause` and `retryable` without `GRAPHQL_ORM_LOG_INTERNAL_ERRORS`,
  and an optional transaction observer on `Database` reports lock wait, hold
  time, outcome and an operation label for ORM-managed write transactions.
  Client responses are unchanged.
  [Migration](../../MIGRATION.md#4-classify-internal-error-causes-and-observe-transaction-lock-timing-1622)

### workspace-2026.12.16.1

Commit `3326646e5438` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.16.1)

Packages (changed in bold): **`graphql-orm` 0.334.0**; **`graphql-orm-macros` 0.334.0**; `graphql-orm-operation-catalog` 0.24.1; `graphql-orm-storage` 0.35.2; `graphql-orm-backup` 0.45.4; `graphql-orm-ai-tool-profiles` 0.53.1; **`graphql-orm-ai` 0.423.1**; **`graphql-orm-ai-harnesses` 0.11.0**; `graphql-orm-router-protocol` 0.7.0; **`graphql-orm-router` 0.38.4**.

- **No action** (AI 0.423.1, #1615). Known JSON Lines events now refuse any
  `"id"` key (including `"id": null`) uniformly with Codex and Grok, harness
  tolerance catches `finishReason: "content_filter"`, `status: "rate_limited"`,
  `status: "ratelimited"`, `severity: "fatal"`, `filters`, and versioned
  discriminator keys such as `statusV2: "failed"`, and retained-session turns
  for an unregistered adapter record `ProviderError::UnknownAdapter` and fail
  pre-transport before session creation so coordinators keep the run retryable
  instead of `RecoveryRequired`. Unknown field or notification names containing
  `filter`, `filters`, `limited`, or `fatal` (such as `filterName`,
  `activeFilter`, `isLimited`, `rateLimited`, `fatal`, or `ui/filter`) are now
  refused by the heuristic whereas `0.423.0` accepted them.
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#04230-to-04231-harness-tolerance-and-retained-turn-adapter-lookup-follow-ups-1615)
- **No action** — router 0.38.4 (#1608). The limit on planning cost counts how
  Hive compares the list of object types or enum values that a field returns
  with the other stored lists of the same length. On graphs where many
  interfaces, unions or enums of the same size list nearly the same members,
  operations that return them in many places take more steps, and some can be
  refused at the default `maxFields`; other graphs are unchanged. The limits
  are unchanged.
  [Migration](../../crates/graphql-orm-router/MIGRATION.md#0383-to-0384-count-comparing-returned-type-lists-1608)
- **Action needed** (AI 0.423.0, #1036) for hosts that write their own
  `AiProvider`, call the provider methods of `AiRuntime` directly, or match on the
  Codex-named variants of `ProviderError`: adapters are now identified by
  `ProviderAdapterId`, and those errors have provider-neutral names and codes. One
  runtime can hold several local harnesses, each bound to its provider profile. A
  Codex or Grok call whose manifest names another profile than the registration is
  refused before a budget is reserved, and with several harnesses so is a turn
  for another harness than the run selected. Unknown informational fields and
  notifications of a harness no longer end the turn. Stored rows, backups and the
  GraphQL schema are unchanged from AI 0.421.0, and there is no schema migration
  beyond its module `0.95.0` (see the AI 0.421.0 entry below).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#04210-to-04230-provider-adapters-by-identity-and-neutral-provider-errors-1036)
- **No action** (AI harnesses 0.11.0, #1036): follows `graphql-orm-ai` 0.423.0.
  [Migration](../../crates/graphql-orm-ai-harnesses/MIGRATION.md#092-to-0110-follow-graphql-orm-ai-04230-1036)
- **No action** (router 0.38.3, #1610). Queued subscription `next` frames
  carrying a router document refusal are now restored to `error` (and marked
  with `outcome: "refused"` when `refusalOutcome` is enabled) before charging
  the per-connection WebSocket result budget, queued `error` and `complete`
  frames always charge their re-serialized length even when `refusalOutcome` is
  off, the continuity watch returns early when the connection is already
  `Closed` between lost subscription IDs, and the migration notes document that
  a `SUBSCRIPTION_CONTINUITY_LOST` frame that no longer fits in the
  per-connection budget closes the socket with `1008` instead of being buffered
  past it (behaviour since `0.38.2`).
  [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0382-to-0383-websocket-result-budget-accounting-and-continuity-watch-follow-ups-1610)
- **No action** (router 0.38.2, #1603). Queued subscription `error` and
  `complete` frames now charge the per-connection WebSocket result budget with
  the JSON-escaped client-visible operation ID length (including any
  `refusalOutcome` markers), and both their final pre-send check and the
  continuity watch's `SUBSCRIPTION_CONTINUITY_LOST` sends now enforce the
  per-connection budget and held one-shot `complete` reserves so neither can be
  written into a held reserve or exceed the per-connection budget; ordinary
  small `next` events also skip JSON parsing in the document-refusal restore
  path.
  [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0381-to-0382-account-for-public-ids-and-held-reserves-on-queued-subscription-terminal-frames-1603)
- **No action** — router 0.38.1 (#1598). The limit on planning cost counts the
  object types below a field once for the field as selected, as Hive does, not
  for each object type's copy of it. Some ordinary operations on interfaces with
  hundreds of object types that 0.38.0 refused at the default `maxFields` are
  accepted. Fields under many nested conditional fragments count with the
  square of their conditions in each place, and returned object types count a
  step more in each place. The count is the same in every process and
  after every supergraph reload; the limits are unchanged.
  [Migration](../../crates/graphql-orm-router/MIGRATION.md#0380-to-0381-count-listed-object-types-once-for-each-selected-field-1598)
- **Action needed** for hosts that run the router on their own ntex runtime, for
  very large operations, for graphs with `@requires` on types with more than
  one key, and for non-conforming clients (router 0.38.0, #1496).
  Moves the pinned engine to `hive-router` 0.3.27 and ntex 4. A host that awaits
  `prepare()` or `PreparedRouter::run*` itself must move its own `ntex`
  dependency to 4; otherwise it fails to compile or gets a
  `RouterErrorKind::Runtime` error. Configuration and Rust signatures are
  unchanged. Errors from entity fetches no longer carry a `path` beginning
  `_entities`. The listeners refuse malformed HTTP/1 requests, an unsatisfiable
  `Accept` header gets `406`, and the router refuses some invalid input values
  that a subgraph refused before. `subgraphRequestTimeoutMs` also covers the
  wait for a connection and reading the response body. An operation that asks
  only for `__typename` no longer calls a subgraph, one whose fields are all
  skipped returns empty data instead of an error, and every subgraph request
  carries an explicit `accept` header. Queries and mutations with
  `Accept: text/event-stream` or `multipart/mixed` now return data.
  Chunked trailers are accepted and dropped, and `HTTP/1.2` request lines are
  served as HTTP/1.1. An
  over-long request target gets `414` instead of `431`. A new limit on planning
  cost, which includes the copies of fragments on interfaces and unions for each
  object type, applies to default settings too: test operations that nest selections on
  interfaces or unions several levels deep, and raise `requestLimits.maxFields`
  if a needed one is refused with `OPERATION_LIMIT_EXCEEDED`. A raised
  `maxFields` can let the slowest accepted operation take up to about three
  times as long to plan; the bound on planning memory stays fixed. A mutation can
  have about 17 root fields that each need two subgraph requests at the same
  time. An operation that selects a field with `@requires` on an entity type with
  more than one key, counted over all subgraphs, is refused; give the type one
  key, or stay on the 0.37 releases. `__typename` at the top of a query or
  mutation no longer counts towards `maxFields`, and a graph with unions gets a
  new fingerprint. Audits lose the `jsonwebtoken` 11
  and `quick-xml` 0.39 findings and gain two unmaintained notices (`backoff`,
  `instant`). Everything router 0.37.9 added, including
  `subscriptions.maxResultBytes`, carries over unchanged.
  [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0379-to-0380-hive-router-0327-and-ntex-4-1496)
- **Action needed** (ORM/macros 0.334.0, #1564) on SQLite, only if a mutation hook
  or write transform uses its `MutationContext` and then writes through another
  connection or does slow work: use the same context for the extra write, or move
  it to `MutationContext::defer`. Writes and migrations now hold the write lock
  from their first statement, so they wait for `busy_timeout` instead of failing
  at once with `database is locked`. PostgreSQL and SQL Server are unchanged.
  [Migration](../../MIGRATION.md#run-sqlite-writes-under-the-write-lock-from-their-first-statement-1564)

### workspace-2026.12.15.2

Commit `708aa723d93d` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.15.2)

Packages (changed in bold): `graphql-orm` 0.333.6; `graphql-orm-macros` 0.333.6; `graphql-orm-operation-catalog` 0.24.1; `graphql-orm-storage` 0.35.2; `graphql-orm-backup` 0.45.4; `graphql-orm-ai-tool-profiles` 0.53.1; **`graphql-orm-ai` 0.421.0**; `graphql-orm-ai-harnesses` 0.9.2; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.37.9.

- **Action needed** (AI 0.421.0, #1606). Apply AI schema module `0.95.0`, which
  adds one nullable column to `graphql_orm_ai_runs`, with the AI workers and
  hosts stopped. A run that stored its assistant answer and then stopped before
  it completed is no longer retried, or cancelled, through a handle that hides
  its message rows. Runs answered before the upgrade keep the earlier rule. See
  [the AI migration guide](../../crates/graphql-orm-ai/MIGRATION.md#04200-to-04210-answers-recorded-on-the-run-row-1606).
- **Action needed if** a host serves `retryAiRun` or runs AI workers through a
  handle with a row policy, under active PostgreSQL row-level security, or on SQL
  Server, calls `classify_run_retry`, or runs AI workers of several versions side
  by side (AI 0.420.0, #1586, #1600, #1601). A `recovery_required` run that may
  have changed something is no longer retried, and budget rows that may be hidden
  no longer prove that no provider was asked. A cancelled run that provably
  changed nothing can be retried on every database. An approval of an ordinary
  provider turn that parked its provider session is now used. See
  [the AI migration guide](../../crates/graphql-orm-ai/MIGRATION.md#04190-to-04200-retry-evidence-and-parked-ordinary-approvals-1586-1600-1601).
- **Action needed if** the retention worker's database handle has an ORM row
  policy, or its PostgreSQL role is subject to row-level security on an AI
  table, and `message_retention_seconds` is enabled (AI 0.419.0, #1593).
  Age-based message retention on active, archived, and pre-cutoff deleting
  sessions now waits (`messages_blocked` plus the pass-level `WARN` naming
  `orm_row_policy` or `database_row_security`) while row filtering cannot be
  excluded so covering context-checkpoint summaries and provider-session
  bindings are not left behind, and a later unfiltered pass automatically
  deletes leftover context checkpoints covering already-purged messages. No
  schema, GraphQL, or breaking Rust API change. See
  [AI 0.418.0 to 0.419.0](../../crates/graphql-orm-ai/MIGRATION.md#04180-to-04190-active-session-message-retention-under-row-filtering-1593).

### workspace-2026.12.15.1

Commit `32790989baf7` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.15.1)

Packages (changed in bold): **`graphql-orm` 0.333.6**; **`graphql-orm-macros` 0.333.6**; `graphql-orm-operation-catalog` 0.24.1; `graphql-orm-storage` 0.35.2; `graphql-orm-backup` 0.45.4; `graphql-orm-ai-tool-profiles` 0.53.1; **`graphql-orm-ai` 0.418.0**; `graphql-orm-ai-harnesses` 0.9.2; `graphql-orm-router-protocol` 0.7.0; **`graphql-orm-router` 0.37.9**.

- **Action needed if** you match on the closing codes of runs
  (`approval_claim_retry_exhausted` is new), implement
  `AiAgentSupervisedCheckpointControl`, or run AI workers of several versions side
  by side (AI 0.418.0, #1591, #1592). A run with the ORM checkpoint service now
  continues after an automatic mutation instead of closing as `recovery_required`,
  and a claimed approval that its worker did not use is offered to another worker,
  within the run's retry limit. Nothing is used or run twice. See
  [the AI migration guide](../../crates/graphql-orm-ai/MIGRATION.md#04170-to-04180-automatic-changes-and-claimed-approvals-are-continued-1591-1592).
- **Action needed if** your worker closes a run itself when `execute_claimed` or
  `execute_approved_claim` returns `PersistenceFailed` or `RuntimeNotReady`, you
  match on the closing codes `subscription_claim_deadline_exceeded` (no longer
  written) or `subscription_wait_overdue` (new), or you implement a coordinator
  checkpoint trait (AI 0.417.0, #1527). Runs and subscription waits stay open for
  another attempt when the database, the identity service or a linked row cannot
  be read, instead of closing like a refusal. The attempts are limited: a run
  closes after `maximum_run_retries`, a wait one hour after its own timeout. To
  let work survive an identity outage, the principal resolver must report it as
  `AuthServiceUnavailable`, `Store`, `AuthThrottled` or `AuthLocked`; a resolver
  that does not keeps the behavior it had. No schema or breaking API change.
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#04160-to-04170-temporary-failures-do-not-close-waiting-work-1527)
- **Action needed if** the retention worker's database handle has an ORM row
  policy, or its PostgreSQL role is subject to row-level security on an AI
  table (AI 0.416.0, #1568, #1577). Give `OrmAiSessionRetentionService` a
  dedicated database handle with no ORM row policy registered and a PostgreSQL
  role with row-level security inactive on every AI table. While row filtering
  cannot be excluded, deleting sessions skip proposal purges, attachment
  cleanup, terminal waiter deletion, checkpoint-pointer clearing, append-only
  checkpoint deletion, and finalization, and every filtered pass logs a
  pass-level `WARN` naming `orm_row_policy` or `database_row_security`. Once on
  an unfiltered handle, retention automatically repairs damaged proposals and
  orphaned subscription wait adoptions only for sessions still in `deleting`;
  if retention previously ran on a filtered handle, run all 18 documented
  read-only SQL audit queries to check for leftovers on sessions already
  `deleted` and for orphaned `graphql_orm_ai_attachment_artifacts` rows. Bounded whole-session retention
  scans now page by primary key in constant-size queries instead of growing
  `not_in` lists. `AI_SCHEMA_MODULE_VERSION` remains `"0.94.0"`.
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#04150-to-04160-session-retention-under-row-filtering-and-constant-size-paging-1568-1577)
- **No action** (ORM/macros 0.333.6, #1577): Adds
  `MutationQuery::after_primary_key` for constant-size primary-key keyset
  paging inside a `MutationContext` transaction with keyset-aligned value
  binding and collation handling across SQLite, PostgreSQL, and SQL Server,
  preserving entity, row, and field read policies and refusing unsupported key
  types or explicit ordering with `INVALID_INPUT`.
  [Migration](../../MIGRATION.md#03336-primary-key-paging-for-in-transaction-mutation-queries-1577)
- **Action needed if** WebSocket clients pipeline more than about 1 MiB of
  query or mutation results per connection over slow links, or need single
  WebSocket results above 1 MiB: raise `subscriptions.maxResultBytes` (up to
  16 MiB), and make clients retry on `RESPONSE_BUFFER_EXCEEDED` and reconnect
  on close code `1008`. **No action** otherwise (router 0.37.9, #1596, #1597):
  Refuses untyped inline fragments inside GraphQL introspection selections
  (`__schema` and `__type`, including aliases, nested fields, and fragment
  spreads) with 400 `GRAPHQL_VALIDATION_FAILED` over HTTP or a WebSocket
  `error` frame before normalization instead of panicking with 500
  `INTERNAL_SERVER_ERROR`, while leaving valid introspection (including typed
  inline fragments and named fragments) untouched. Also decouples the internal
  engine-to-gateway WebSocket result bound from
  `subscriptions.maxClientMessageBytes` and adds
  `subscriptions.maxResultBytes` (default 1 MiB, range 64 KiB–16 MiB; HTTP
  responses are unchanged and have no byte bound of their own): results up to
  `maxResultBytes` succeed without disrupting sibling subscriptions, any
  one-shot result or subscription event above `maxResultBytes` fails for that
  operation only with `RESPONSE_TOO_LARGE` without resetting the internal
  connection, a shared `maxResultBytes + 64 KiB` per-connection result buffer
  budget gates both one-shots (`RESPONSE_BUFFER_EXCEEDED`) and subscriptions
  (`SUBSCRIPTION_CONTINUITY_LOST`, replacing the ~16 KiB socket write-watermark
  cutoff so brief read pauses during large results preserve subscriptions;
  stalled sockets hitting the hard budget close with `1008`), and
  `maxClientMessageBytes` still limits incoming client messages unchanged.
  [Migration](../../crates/graphql-orm-router/MIGRATION.md#0378-to-0379-refuse-untyped-inline-fragments-in-introspection-and-raise-the-internal-websocket-result-limit-1596-1597).
- **No action** (ORM/macros 0.333.5, #1588): New option
  `#[graphql_orm(enum_text)]` stores an async-graphql enum as its GraphQL value
  names in a text column, with the enum type in generated inputs, outputs and a
  new `EnumFilter`. Existing schemas do not change. Moving a field from `json`
  needs a rewrite of its rows. Also fixes a panic when reading the metadata of a
  filterable `derived_scalar` with an `enum_type`, and SQL Server error 468 in
  upserts with an `exact_string_filters` string key.
  [Migration](../../MIGRATION.md#03335-enum-columns-typed-in-generated-inputs-1588)
- **No action** (ORM/macros 0.333.3, #771): Test-harness consolidation only;
  groups 7 SQL Server owned-lane integration test binaries of `graphql-orm`
  into two themed harnesses with identical test coverage and no API, SDL, or
  runtime changes.
  [Migration](../../MIGRATION.md#03333-consolidate-sql-server-owned-lane-integration-test-binaries-771)

### workspace-2026.12.14.3

Commit `dd91f9163786` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.14.3)

Packages (changed in bold): **`graphql-orm` 0.333.1**; **`graphql-orm-macros` 0.333.1**; `graphql-orm-operation-catalog` 0.24.1; `graphql-orm-storage` 0.35.2; `graphql-orm-backup` 0.45.4; `graphql-orm-ai-tool-profiles` 0.53.1; **`graphql-orm-ai` 0.415.0**; `graphql-orm-ai-harnesses` 0.9.2; `graphql-orm-router-protocol` 0.7.0; **`graphql-orm-router` 0.37.8**.

- **Action needed** (AI 0.415.0, #1576). Apply AI schema module `0.94.0`, which
  adds one nullable column to `graphql_orm_ai_runs`, with the AI workers and hosts
  stopped. The owner's retry of a failed run is now refused (`uncertain`) when one
  of its tool calls may have changed something, whatever the failure code is. Runs
  without such a call can be retried as before. Failed runs that were first
  claimed before the upgrade are decided by their tool calls; on SQL Server their
  retry is refused. The linked section says what a host can tell the owner.
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#04140-to-04150-retries-of-failed-runs-that-changed-something-1576)
- **No action** (ORM/macros 0.333.1, #771): Test-harness consolidation only;
  groups 18 PostgreSQL owned-lane integration test binaries of `graphql-orm`
  into four themed harnesses with identical test coverage and no API, SDL, or
  runtime changes.
  [Migration](../../MIGRATION.md#03331-consolidate-postgresql-owned-lane-integration-test-binaries-771)
- **No action** (router 0.37.8) with the default `requestLimits`: the router
  counts the cost of fragments on interfaces and unions before planning and
  refuses an operation beyond the limit with 400 `OPERATION_LIMIT_EXCEEDED`.
  Check your largest operations if your graph has interfaces or unions with many
  object types, or if you raise `requestLimits.maxFields` above 1,500.
  [Migration](../../crates/graphql-orm-router/MIGRATION.md#0377-to-0378-count-fragments-on-interfaces-and-unions-before-planning)
- **No action** (router 0.37.7, #1578): `graphql-orm-router` builds
  `hive-router` with its `graphiql` feature so builds from source no longer
  need Node.js or npm and produce a smaller binary without Hive's unused
  Laboratory page. Runtime responses are unchanged; neither Laboratory nor
  GraphiQL is served.
  [Migration](../../crates/graphql-orm-router/MIGRATION.md#0376-to-0377-build-without-hive-laboratory-or-npm-1578)
- **No action** (AI 0.414.0, #1559). A retry now closes the open tool call,
  approval, prepared action and subscription wait of its attempt, and session
  retention settles those that closed runs left open. Deleted sessions that are
  stuck for this reason are purged without a repair. If an entity or row policy
  limits the retention worker, check that it can update these records and that it
  shows the worker all tool calls of a provider turn or none of them. On
  PostgreSQL, expired raw checkpoints of active sessions are no longer kept
  because of rounded times. A call that an earlier attempt gave up before its
  approval was used no longer stops the owner's retry of a cancelled run.
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#04130-to-04140-work-that-a-closed-or-retried-run-left-open-1559)

### workspace-2026.12.14.2

Commit `048d154bc51c` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.14.2)

Packages (changed in bold): **`graphql-orm` 0.333.0**; **`graphql-orm-macros` 0.333.0**; `graphql-orm-operation-catalog` 0.24.1; `graphql-orm-storage` 0.35.2; **`graphql-orm-backup` 0.45.4**; `graphql-orm-ai-tool-profiles` 0.53.1; **`graphql-orm-ai` 0.413.0**; `graphql-orm-ai-harnesses` 0.9.2; `graphql-orm-router-protocol` 0.7.0; **`graphql-orm-router` 0.37.6**.

- **No action** (router 0.37.6, #1573): `auth-agql` routers with
  `roleScopeCatalogue` now load the catalogue at start, so users whose
  permissions come only from authorization roles are served from the first
  request. If the catalogue is slow or down, the start takes at most one
  `requestTimeoutMs` longer, the router starts without it and retries in the
  background, and `/readiness` is unaffected.
  [Migration](../../crates/graphql-orm-router/MIGRATION.md#0375-to-0376-load-the-role-scope-catalogue-at-start-1573)
- **No action** (ORM/macros 0.333.0, #1571). Test only: a PostgreSQL planner test
  allows longer setup on slow runners.
  [Changelog](../../CHANGELOG.md#unreleased---03330)
- **No action** (AI 0.413.0, #1556). Deleted sessions are purged when one of their
  runs was retried after a checkpoint, restored while it waited, or resumed by
  another worker after an approval. Sessions that are stuck today need no repair.
  In active sessions, closed runs of this kind now also lose the raw checkpoints
  that are past the raw-payload cutoff, so expect a one-time rise of
  `expired_run_checkpoints_deleted`. If a row policy or PostgreSQL row-level
  security applies to the retention worker, let it read `AiRunAttemptRecord`;
  otherwise such sessions stay as they are today.
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#04120-to-04130-run-checkpoints-of-earlier-attempts-1556)
- **No action** (AI 0.412.0, #1529, #1530, #1531, #1532). Non-completed run
  closures now close still-open tool calls and steps as `recovery_required`
  (with restore closure and active worker completion auditing a missing step on
  an open call instead of failing) so deleted sessions purge after worker
  crashes or invalid approval waits. Owner run cancellation closes the run and
  every readable linked row even when an approval, step, tool call, prepared
  native approval candidate, checkpoint, or attempt row is missing or hidden,
  audits each missing row, marks `owner_cancelled_effect_uncertain` on the run
  when a call is missing or filtering cannot be excluded for a started run so
  retries refuse fail-closed without scanning the audit table (started runs
  cancelled by the owner can no longer be retried on SQL Server), and lets
  retention close leftover rows once visible. Waits of deleting sessions close
  even when `principal_reference` cannot be decoded (active and archived
  sessions stay open). Owner-mismatched sessions keep refusing automatically
  while logging `session_id`; the recovery guide documents how to find
  owner/tenant mismatches and settle drifted session owners, and the migration
  guide has an optional idempotent repair for pre-existing stuck rows on active
  or archived sessions and SQL Server.
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#04112-to-04120-deleted-session-purge-and-run-closure-1529-1530-1531-1532)
- **No action** (ORM/macros 0.333.0, #1554) on SQLite: managed search reset
  (`reset_runtime_search`), backfill (`backfill_runtime_search`), and
  change-journal upgrades (`ensure_change_journal_table`) now start with
  `BEGIN IMMEDIATE` so they wait for `busy_timeout` instead of failing
  immediately with `database is locked`; public `TransactionMode::Default` stays
  deferred for readers. Refused or failed SQLite change-journal upgrades finish
  `ROLLBACK` before returning errors, and SQLite write paths share one
  `SqliteWriteLease` helper that releases the lease before deferred
  after-commit callbacks, probes cancelled or uncertain connections, and
  settles SQLx's transaction depth counter after `RAISE(ROLLBACK, ...)` or a
  full database (preserving caller-built `sqlite::memory:` pools while closing
  unhealthy or unrecoverable connections). PostgreSQL and SQL Server isolation
  levels, lock acquisition, and change-journal upgrades are unchanged; setup
  failures before the callback runs in `Database::transaction` and
  `Database::retention_transaction` now also await `ROLLBACK` before returning
  the original error.
  [Migration](../../MIGRATION.md#03330-take-sqlite-write-locks-immediately-in-managed-search-and-journal-upgrades-1554)
- **No action** (backup 0.45.4, #1554) on SQLite: `OrmBackupAdapter::restore_target_is_empty`
  now preserves caller-built single-connection `sqlite::memory:` databases when
  cancelled during `BEGIN` or during post-rollback probing (PostgreSQL keeps
  closing on drop until `BEGIN` completes) and simplifies the drop probe.
  [Migration](../../crates/graphql-orm-backup/MIGRATION.md#0453-to-0454-preserve-in-memory-databases-when-restore_target_is_empty-is-cancelled-1554)

### workspace-2026.12.14.1

Commit `7cfe0c550259` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.14.1)

Packages (changed in bold): **`graphql-orm` 0.332.1**; **`graphql-orm-macros` 0.332.1**; **`graphql-orm-operation-catalog` 0.24.1**; **`graphql-orm-storage` 0.35.2**; **`graphql-orm-backup` 0.45.3**; **`graphql-orm-ai-tool-profiles` 0.53.1**; **`graphql-orm-ai` 0.411.2**; **`graphql-orm-ai-harnesses` 0.9.2**; `graphql-orm-router-protocol` 0.7.0; **`graphql-orm-router` 0.37.5**.

- **No action** (ORM/macros 0.332.0, #1534) on SQLite: `restore_backup_rows` and
  `import_table_rows` now take their write lock at transaction start with
  `BEGIN IMMEDIATE` so they wait for the pool's `busy_timeout` instead of
  failing immediately with `database is locked`, finish rollback before
  returning errors (preserving the original error even if rollback fails), and
  close the connection only when cancelling during `BEGIN IMMEDIATE` or when
  transaction state cannot be recovered (use `Database::connect_sqlite` if a
  single-connection in-memory database must survive those rarer cases). Dry
  runs remain write-free and lock-free; on PostgreSQL, a refused or failed
  restore now awaits `ROLLBACK` before returning the error, while statements,
  safety checks and SQL Server behaviour are unchanged.
  [Migration](../../MIGRATION.md#03320-take-sqlite-restore-write-locks-immediately-and-finish-rollback-before-returning-1534)
- **No action** (backup 0.45.2, #1534) on SQLite: `OrmBackupAdapter::clear_restore_target`
  now opens its delete transaction with `BEGIN IMMEDIATE`, finishes rollback
  before returning errors, and closes connections that are cancelled while
  `PRAGMA foreign_keys = OFF` or whose transaction depth cannot be cleared (use
  `Database::connect_sqlite` for single-connection in-memory databases that must
  survive those cases); `restore_target_is_empty` awaits `ROLLBACK` on its
  read-only transaction before returning on SQLite and PostgreSQL and closes
  the connection if rollback fails or leaves SQLx's transaction depth stuck.
  [Migration](../../crates/graphql-orm-backup/MIGRATION.md#0451-to-0452-take-sqlite-write-locks-immediately-and-guard-cancellation-in-clear_restore_target-1534)
- **No action** (ORM/macros 0.332.1, operation-catalog 0.24.1, storage 0.35.2,
  backup 0.45.3, AI tool profiles 0.53.1, AI 0.411.2, AI harnesses 0.9.2,
  router 0.37.5, #1539). Removes unconditional `sqlx/chrono` and
  `async-graphql/chrono` enables from `graphql-orm` dev-dependencies (enabling
  `async-graphql/chrono` under the opt-in `graphql-orm/chrono` feature instead)
  and moves repeated inline manifest dependencies across workspace crates to
  `{ workspace = true }` with equivalent packaged manifest requirements and no
  other dependency or feature changes. No API, SDL, schema, or runtime behavior
  change.
  [ORM migration](../../MIGRATION.md#03321-gate-chrono-dev-dependencies-and-inherit-workspace-dependencies-1539) ·
  [Storage migration](../../crates/graphql-orm-storage/MIGRATION.md#0351-to-0352-inherit-workspace-dependencies-1539) ·
  [Backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0452-to-0453-inherit-workspace-dependencies-1539) ·
  [Profiles migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0531-inherit-workspace-dependencies-1539) ·
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#04111-to-04112-inherit-workspace-dependencies-1539) ·
  [AI harnesses migration](../../crates/graphql-orm-ai-harnesses/MIGRATION.md#091-to-092-inherit-workspace-dependencies-1539) ·
  [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0374-to-0375-inherit-workspace-dependencies-1539)
- **No action** (router 0.37.4, #1551). Restores one WebSocket private-transport
  replacement for each failure-free period of at least 60 seconds (or
  `idleTimeoutMs`, whichever is longer), preserves safely measured
  parsed-document sizes across contained cache-accounting panics, and removes
  any single cache entry whose size measurement panics.
  [Migration](../../crates/graphql-orm-router/MIGRATION.md#0373-to-0374-router-cache-and-panic-containment-follow-ups-1551)

### workspace-2026.12.13.4

Commit `220a96f6179e` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.13.4)

Packages (changed in bold): **`graphql-orm` 0.331.0**; **`graphql-orm-macros` 0.331.0**; `graphql-orm-operation-catalog` 0.24.0; **`graphql-orm-storage` 0.35.1**; **`graphql-orm-backup` 0.45.1**; `graphql-orm-ai-tool-profiles` 0.53.0; **`graphql-orm-ai` 0.411.1**; **`graphql-orm-ai-harnesses` 0.9.1**; `graphql-orm-router-protocol` 0.7.0; **`graphql-orm-router` 0.37.3**.

- **Action needed** (ORM/macros 0.331.0, #1522) on SQLite: a read of `NULL` in a
  non-`Option` field fails with an error naming the column instead of returning a
  default value. Find the columns with `validate_against_entities`, then backfill the
  rows or declare the field `Option<T>`, also for host scalars that accept `NULL`.
  [Migration](../../MIGRATION.md#03310-page-every-stored-form-and-reject-sqlite-nulls-in-required-columns-1522-1525-1546)
- **Action needed** (ORM/macros 0.331.0, #1525) on SQL Server: declare `mssql_type` on
  `VARCHAR` and `CHAR` columns with an `SQL_` or binary collation that a keyset orders
  by. Without it a traversal can still skip rows, as before.
  [Migration](../../MIGRATION.md#03310-page-every-stored-form-and-reject-sqlite-nulls-in-required-columns-1522-1525-1546)
- **No action** (ORM/macros 0.331.0, #1525, #1546): keyset cursors carry the stored order
  value, so traversals are complete for every stored form. Continuing is refused only
  from a value that a read transform changed or that a handwritten PostgreSQL entity
  returns as text for another type. Runtime-schema cursors return every float exactly
  (#1546). Cursors over canonical values are unchanged.
  [Migration](../../MIGRATION.md#03310-page-every-stored-form-and-reject-sqlite-nulls-in-required-columns-1522-1525-1546)
- **No action** (storage 0.35.1, backup 0.45.1, AI harnesses 0.9.1, refs #1542).
  Test-only package bumps replacing fixed-time waits and tight fixed timeouts in
  unit and integration tests with paused Tokio clocks, explicit signals, and
  generous deadlines. No public API, storage layout, repository format, or
  runtime behavior changes.
  [Storage migration](../../crates/graphql-orm-storage/MIGRATION.md#0350-to-0351-replace-fixed-waits-and-tight-timeouts-in-tests-1542) ·
  [Backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0450-to-0451-replace-fixed-waits-in-restore-and-postgres-test-helpers-1542) ·
  [AI harnesses migration](../../crates/graphql-orm-ai-harnesses/MIGRATION.md#090-to-091-replace-tight-timeouts-and-short-polling-windows-in-tests-1542)
- **No action** (ORM/macros 0.330.2, AI 0.411.1, router 0.37.3, refs #1542).
  Replaces fixed waits, short timeouts, tight wall-clock assertions, and
  freed-port reuse assumptions in ORM, AI, and router tests with explicit
  signals, paused virtual clocks, bounded polling, and generous bounds. Test
  changes only; no API, SDL, schema, configuration or runtime behavior change.
  [ORM migration](../../MIGRATION.md#03302-replace-fixed-waits-and-tight-timeouts-in-orm-tests-1542) ·
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#04110-to-04111-replace-fixed-waits-and-tight-timeouts-in-ai-tests-1542) ·
  [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0372-to-0373-replace-fixed-waits-tight-timeouts-and-port-reuse-checks-in-router-tests-1542)
- **No action** (ORM/macros 0.330.1, #1545). PostgreSQL connections with
  `sslmode=verify-ca` no longer panic when the build contains both the rustls
  `ring` and `aws-lc-rs` providers. The ORM's connect functions install `ring` for
  that mode if the process has no provider; one that you installed stays. If you
  build the `PgPool` yourself with that mode, or HTTPS clients in the same process
  must keep hybrid key exchange, install a provider at startup.
  [Migration](../../MIGRATION.md#03301-postgresql-sslmodeverify-ca-with-two-rustls-providers-1545)
- **No action** (ORM/macros 0.330.0, AI 0.411.0, AI harnesses 0.9.0, backup
  0.45.0, refs #1467). PostgreSQL connections can opt in to hybrid post-quantum
  TLS key exchange (`X25519MLKEM768`) with `postgres-hybrid-tls` instead of
  `postgres`, and with `orm-postgres-hybrid-tls` in the backup package. Existing
  feature selections keep their dependencies and behavior. Before you opt in,
  change every crate that enables `postgres` or a SQLx `ring` feature: the two
  selections together fail the build, and the ORM refuses to connect if SQLx
  would still use `ring`. The server needs PostgreSQL 18 with `X25519MLKEM768`
  first in `ssl_groups`; others connect with classical key exchange. SQL Server is
  unchanged.
  [Migration](../../MIGRATION.md#03300-opt-in-hybrid-post-quantum-tls-for-postgresql-1467)

### workspace-2026.12.13.3

Commit `2156be18e660` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.13.3)

Packages (changed in bold): `graphql-orm` 0.328.0; `graphql-orm-macros` 0.328.0; `graphql-orm-operation-catalog` 0.24.0; `graphql-orm-storage` 0.35.0; `graphql-orm-backup` 0.44.1; `graphql-orm-ai-tool-profiles` 0.53.0; **`graphql-orm-ai` 0.410.0**; `graphql-orm-ai-harnesses` 0.8.0; `graphql-orm-router-protocol` 0.7.0; **`graphql-orm-router` 0.37.2**.

- **No action** (router 0.37.2, #1538). Bounds the memory for cached operations
  by size, and contains an unexpected panic to the request or WebSocket operation
  that caused it. The router now closes the HTTP connection when it answers before
  it has read the request body; HTTP clients open a new one. No API, configuration
  or message-format change. Upgrading is recommended for every router deployment.
  [Migration](../../crates/graphql-orm-router/MIGRATION.md#0371-to-0372-bound-cache-memory-and-contain-panics)
- **No action** (AI 0.410.0, #1535). Test-only package bump: `tests/schema_module.rs`
  now passes on SQL Server by normalizing quoted identifiers and checking SQL
  Server's `NVARCHAR(MAX)` and queue-index contracts explicitly, and both the
  PostgreSQL and SQL Server AI parity lanes now run `--test schema_module` in CI
  and release validation.
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#04080-to-04100-sql-server-and-postgresql-schema-module-test-coverage-1535)

### workspace-2026.12.13.2

Commit `7234af32cd03` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.13.2)

Packages (changed in bold): **`graphql-orm` 0.328.0**; **`graphql-orm-macros` 0.328.0**; `graphql-orm-operation-catalog` 0.24.0; `graphql-orm-storage` 0.35.0; **`graphql-orm-backup` 0.44.1**; `graphql-orm-ai-tool-profiles` 0.53.0; **`graphql-orm-ai` 0.408.0**; `graphql-orm-ai-harnesses` 0.8.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.37.1.

- **No action** (AI 0.408.0, #1523, #1524). A deleted session can be purged while
  its run waits on an approval or a subscription, also when its owner no longer
  resolves. A linked row that a row policy or database row security may hide from
  a worker no longer closes a wait, expires a granted approval or deletes a
  parked provider session: the worker reports `PersistenceFailed` or a skipped
  count and goes on with the work behind it. Keep one `OrmAiRunService` and one
  `OrmAiProviderSessionService` per worker process, because they remember how far
  they got. The guide has queries and a repair for sessions that earlier versions
  left stuck.
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#04070-to-04080-waits-of-deleted-sessions-and-unreadable-linked-rows-1523-1524)
- **Action needed** (AI 0.407.0, the same schema migration as 0.406.0 below,
  #1514, #1518). One defective OpenAI background submission no longer blocks the
  others: claims and expiry postpone it, audit it once as
  `postpone_provider_background_reconciliation` and go on. Alert on that action,
  except with the reason `background_submission_session_ended`.
  `close_expired` now needs a live runtime epoch and closes each submission in
  its own transaction. It also closes the run of a session that was archived or
  deleted meanwhile, so retention can purge the deleted session, and a restore
  closes open submissions with their runs. Claims take the longest-due
  submission, expiry the oldest deadline, and run-checkpoint retention the oldest
  checkpoint first. The migration also adds two defaulted columns and three
  indexes, on SQL Server four, to
  `graphql_orm_ai_provider_background_submissions`.
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#04050-to-04070-subscription-waits-usage-index-and-background-reconciliation-1127-1128-1514-1518)
- **Action needed** (AI 0.406.0, schema module `"0.92.0"` to `"0.93.0"`, #1127,
  #1128). Apply the AI schema migration before you start the new workers. It adds
  one defaulted column and one index to `graphql_orm_ai_subscription_waiters`
  and, on SQLite and PostgreSQL, one index to `graphql_orm_ai_usage_entries`. On
  PostgreSQL the indexes lock their tables while they build, unless you build
  them concurrently first, and very long scopes from before AI 0.84.0 can make the
  usage index fail: the guide has a query to find them. Failed subscription-wait claims
  are now audited at most once per failure kind and episode across workers and
  restarts, claim passes read candidates in index order, and expiry filters keep
  working after 2038.
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#04050-to-04070-subscription-waits-usage-index-and-background-reconciliation-1127-1128-1514-1518)

- **Action needed** — ORM/macros 0.328.0 (#1517, #1520), PostgreSQL:
  give filtered keyset reads on large tables an index on the filter columns
  followed by the keyset order. Without one, the first or the last page of such a
  read can walk the order and filter. With 300,000 rows on PostgreSQL 17 that measured
  4.4 ms before and 19 ms after for a first page. All backends: also act
  if a live column accepts `NULL` although its metadata declares `NOT NULL` (schema
  validation reports a `NullabilityMismatch`), or if you built an expression index
  on the previous null-rank order. With a fitting index, first and deep pages read
  only their own rows. A page without a cursor always reports `false` for rows
  before it and saves a statement. A page with a cursor only asks whether a row is
  behind it, so one that does not decode no longer fails it. Cursors, row order, SDL
  and authorization predicates are unchanged.
  [Migration](../../MIGRATION.md#03280-let-an-index-supply-the-order-of-keyset-reads-1517-1520)

- **No action** (ORM/macros 0.327.0, refs #545). Documents the public filter
  types, the core ORM runtime modules (`helpers`, `metadata`,
  `migration_types`, `mutation_*`, `policies`, `schema_model`,
  `schema_snapshot`, `transient_input`) and the runtime schema, query and
  mutation, backup, dialect and query-trait modules, then the remaining
  pagination, loader, query-builder, execution, migration, relation, search
  and `runtime-graphql` modules, and enforces one crate-wide
  `#![deny(missing_docs)]`. GraphQL filter, backup-metadata, ordering,
  change-action, pagination and scan types are exempted individually so no doc
  comment reaches the SDL; the exported SDL is byte-identical on `sqlite`,
  `postgres` and `mssql`. No API, SDL, schema or behavior change.
  [Migration](../../MIGRATION.md#03270-document-the-core-orm-api-and-enforce-missing_docs-545)
- **No action** (ORM/macros 0.326.0, refs #677). Entity derives emit the
  generated query and mutation root objects directly instead of expanding
  async-graphql's `#[Object]`, which lowers the peak memory of compiling an
  entity crate by 7–9%. SDL, catalogues, public Rust items, error text and
  check order are unchanged.
  [Migration](../../MIGRATION.md#03260-hand-emitted-query-and-mutation-roots-677)
- **No action** (ORM/macros 0.325.2, backup 0.44.1, refs #1536). Two
  timing-dependent tests now reach the state they check through explicit
  signals. Test changes only; no API, SDL, schema or behavior change.
  [Migration](../../MIGRATION.md#03252-order-a-timing-dependent-hook-test-1536) ·
  [Backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0440-to-0441-order-a-timing-dependent-restore-test-1536)

### workspace-2026.12.13.1

Commit `501bffe8b676` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.13.1)

Packages (changed in bold): `graphql-orm` 0.325.1; `graphql-orm-macros` 0.325.1; `graphql-orm-operation-catalog` 0.24.0; `graphql-orm-storage` 0.35.0; `graphql-orm-backup` 0.44.0; `graphql-orm-ai-tool-profiles` 0.53.0; **`graphql-orm-ai` 0.405.0**; `graphql-orm-ai-harnesses` 0.8.0; `graphql-orm-router-protocol` 0.7.0; **`graphql-orm-router` 0.37.1**.

- **No action** (AI 0.405.0, `AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`,
  refs #506). Decomposes four more oversized internal modules
  (`providers/codex_app_server`, `provider_calls`, `orm_subscription_waits`,
  and `capability_delivery`) into thin Rust 2018+ module roots and cohesive
  private submodules with no effective visibility widened and no public Rust
  API, GraphQL SDL, persistence, or intended behavioral changes. No function
  was split or rewritten and no helper was extracted; the edits beyond moves
  are module-internal `pub(super)` markers, import paths, doc-link targets,
  two re-export adjustments, and the live Codex test paths in the
  provider-session guide. Log targets: `tracing` events without an explicit
  target now report the new submodule path. The ignored-notification warning
  in `codex_app_server` is now
  `graphql_orm_ai::providers::codex_app_server::protocol_notifications`
  (was `graphql_orm_ai::providers::codex_app_server`), and the four
  `claim_next` events in `orm_subscription_waits` are now
  `graphql_orm_ai::orm_subscription_waits::claiming::claim_next` (was
  `graphql_orm_ai::orm_subscription_waits`); `provider_calls` and
  `capability_delivery` emit no `tracing` events. Filters that match by crate
  or module prefix still work; only a filter on an exact module path needs
  updating, so this stays **No action** for hosts that filter by crate or
  module prefix.
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#04040-to-04050-internal-module-decomposition-506)

- **No action** for default deployments, **Action needed** for some others
  (router 0.37.1); upgrading is recommended for every router deployment. Check
  the migration notes if you pin a `sonic-rs` older than 0.5.12, send request
  JSON nested more than 200 levels deep, or raise `requestLimits.maxDepth` above
  512 or `requestLimits.maxFields` above 1,000. Bounds nesting in request JSON,
  requires a JSON parser version with a nesting limit, and limits the nesting,
  expanded size, overlap and conflicts of GraphQL documents before validation;
  requests beyond a limit receive a 400 response. The WebSocket gateway now
  always closes its private connection when a client disconnects during setup.
  [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0370-to-0371-bound-request-documents)

- **No action** (AI 0.404.0, `AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`,
  refs #506). Decomposes five more oversized internal modules
  (`orm_coordinator`, `providers/openai`, `orm_tools`, `orm_approvals`, and
  `orm_runs`) into thin Rust 2018+ module roots and cohesive private submodules
  with no effective visibility widened and no public Rust API, GraphQL SDL,
  persistence, or intended behavioral changes. No function was split or
  rewritten and no helper was extracted; the edits beyond moves are
  module-internal `pub(super)` markers, import paths, doc-link targets, one
  test-fixture path and the heartbeat test's `include!` path. Log targets:
  `tracing` events without an explicit target now report the new submodule
  path, for example `graphql_orm_ai::orm_runs::lifecycle::claim` instead of
  `graphql_orm_ai::orm_runs`. The affected modules are `orm_runs` (two
  `claim_next` warnings), `orm_coordinator` (one warning, now
  `graphql_orm_ai::orm_coordinator::execution`) and, from 0.403.0,
  `orm_supervised_coordinator` (one warning, now
  `graphql_orm_ai::orm_supervised_coordinator::lifecycle`); the other
  decomposed modules emit no `tracing` events. Filters that match by crate or
  module prefix still work; only a filter on an exact module path needs
  updating, so this stays **No action** for hosts that filter by crate or
  module prefix.
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#04030-to-04040-internal-module-decomposition-506)

### workspace-2026.12.12.1

Commit `3cacf5eaa35d` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.12.1)

Packages (changed in bold): **`graphql-orm` 0.325.1**; **`graphql-orm-macros` 0.325.1**; `graphql-orm-operation-catalog` 0.24.0; `graphql-orm-storage` 0.35.0; `graphql-orm-backup` 0.44.0; `graphql-orm-ai-tool-profiles` 0.53.0; **`graphql-orm-ai` 0.403.0**; `graphql-orm-ai-harnesses` 0.8.0; `graphql-orm-router-protocol` 0.7.0; **`graphql-orm-router` 0.37.0**.

- **No action** (AI 0.403.0, `AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`,
  refs #506). Decomposes ten more oversized internal modules
  (`providers/anthropic`, `remote_execution`, `runtime`, `orm_checkpoints`,
  `orm_sessions`, `orm_budget`, `orm_configuration`, `orm_restore`,
  `orm_supervised_coordinator`, and `orm_runtime_recovery`) into thin Rust
  2018+ module roots and cohesive private submodules with no effective
  visibility widened and no public Rust API, GraphQL SDL, persistence, or
  intended behavioral changes. Three extractions are not pure moves:
  `verify_stateless_replay_evidence` out of the checkpoint `adopt`, the
  `execute_turn_step` phase helpers in the supervised coordinator, and the
  `send_message` prepare/persist split; the migration guide lists every
  non-move edit.
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#04020-to-04030-internal-module-decomposition-506)

- **No action** (ORM/macros 0.325.1, refs #1467). Documents the current database
  client TLS key-exchange posture: `postgres` (SQLx rustls with `ring`) and
  `mssql-rustls` (Tiberius rustls with `ring`) use classical key exchange only
  and do not offer hybrid post-quantum `X25519MLKEM768`, while `mssql`
  (`native-tls`) leaves key-exchange group selection to the platform TLS
  library (neither configured nor tested for `X25519MLKEM768` by
  `graphql-orm`), unlike the outbound HTTPS, AI, S3 and router clients that
  prefer `X25519MLKEM768` since #1463. Names network-layer mitigations for
  hosts that need post-quantum protection for database traffic today. No API,
  SDL, schema or behavior change.
  [Migration](../../MIGRATION.md#03251-document-database-client-tls-key-exchange-1467)

- **No action** (router 0.37.0, #1470). Aligns `JwksAuthenticationProvider`
  ML-DSA bearer-token claim and expiry validation under opt-in `--features pqc`
  with the classical JWKS path so standard non-`agql-auth` OIDC/JWT issuers
  authenticate alongside `agql-auth` issuers and expired ML-DSA tokens report
  `"bearer credential is expired"`, while keeping `pqc` off by default and
  retaining strict `agql-auth` validation on `AgqlAuthenticationProvider` and
  signed role-scope catalogues.
  [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0360-to-0370-align-ml-dsa-jwks-bearer-claim-and-expiry-validation-with-classical-path-1470)

- **No action** (AI 0.402.0, `AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`,
  refs #506). Decomposes six more oversized internal modules (`orm_proposals`,
  `providers/ollama`, `entity_references`, `tools`,
  `providers/chat_completions`, and `orm_context_compaction`) into thin Rust
  2018+ module roots and cohesive private submodules with no effective
  visibility widened and no public Rust API, GraphQL SDL, persistence, or
  behavioral changes.
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#04010-to-04020-internal-module-decomposition-506)

- **No action** (AI 0.401.0, `AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`,
  refs #506). Decomposes six oversized internal modules
  (`grok_acp_provider/registration`, `orm_provider_session/validation`,
  `orm_provider_session/service`, `harness_control_plane/catalog`,
  `harness_control_plane/maintenance`, and `telemetry/lifecycle`) into thin
  Rust 2018+ module roots and cohesive private submodules with no effective
  visibility widened and no public Rust API, GraphQL SDL, persistence, or
  behavioral changes.
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#04000-to-04010-internal-module-decomposition-506)

### workspace-2026.12.11.3

Commit `f79c56940f6f` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.11.3)

Packages (changed in bold): **`graphql-orm` 0.325.0**; **`graphql-orm-macros` 0.325.0**; `graphql-orm-operation-catalog` 0.24.0; `graphql-orm-storage` 0.35.0; `graphql-orm-backup` 0.44.0; `graphql-orm-ai-tool-profiles` 0.53.0; **`graphql-orm-ai` 0.400.0**; **`graphql-orm-ai-harnesses` 0.8.0**; `graphql-orm-router-protocol` 0.7.0; **`graphql-orm-router` 0.36.0**.

- **Action needed** (ORM/macros 0.325.0, AI 0.400.0, AI harnesses 0.8.0, router
  0.36.0, #1462). Adopts published `agql-auth` `v0.29.0` (commit
  `b2083ad02642e9b338e85f71cb56ae620e4d716d`, with `pqc` OFF by default across
  every workspace crate) and adds the opt-in `graphql-orm-router` `pqc` Cargo
  feature (`pqc = ["auth-agql", "agql-auth/pqc"]`, unaudited RustCrypto
  `ml-dsa` 0.1.3 backend) for RFC 9964 ML-DSA (`ML-DSA-44`, `ML-DSA-65`,
  `ML-DSA-87`) bearer-token and signed role-scope catalogue verification. Hosts
  with direct `agql-auth` dependencies must align on `tag = "v0.29.0"` and
  migrate `jsonwebtoken`-typed `agql-auth` callsites to `agql_auth::JwsAlgorithm`
  / `VerificationKey` / `ResolvedKey::new`; no database or AI schema-module
  migration is needed (`AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`).
  [Workspace migration](../../MIGRATION.md#03250-adopt-agql-auth-v0290-and-opt-in-router-pqc-ml-dsa-1462)
  · [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0350-to-0360-adopt-agql-auth-v0290-and-opt-in-pqc-ml-dsa-verification-1462)

### workspace-2026.12.11.2

Commit `3ca6713551f9` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.11.2)

Packages (changed in bold): `graphql-orm` 0.324.0; `graphql-orm-macros` 0.324.0; `graphql-orm-operation-catalog` 0.24.0; **`graphql-orm-storage` 0.35.0**; `graphql-orm-backup` 0.44.0; `graphql-orm-ai-tool-profiles` 0.53.0; **`graphql-orm-ai` 0.399.0**; `graphql-orm-ai-harnesses` 0.7.0; `graphql-orm-router-protocol` 0.7.0; **`graphql-orm-router` 0.35.0**.

- **No action** (AI 0.399.0, storage 0.35.0, router 0.35.0, #1463). Enables
  `rustls/prefer-post-quantum` across the workspace's `aws-lc-rs` TLS client
  paths (`graphql-orm-ai` `provider-tls-aws-lc`, `graphql-orm-storage` `s3`,
  and `graphql-orm-router` outbound clients) so TLS 1.3 handshakes prefer
  hybrid post-quantum `X25519MLKEM768` key exchange with classical `X25519`
  fallback. Preserves `provider-tls-ring` (`aws-lc`-free) and
  `provider-tls-native` (`rustls`-free) builds, documents that
  `provider-tls-ring` cannot negotiate post-quantum key exchange (`ring` has no
  ML-KEM; `provider-tls-aws-lc` is recommended), and adds in-process loopback
  TLS regression tests. No database or AI schema-module migration is needed
  (`AI_SCHEMA_MODULE_VERSION` remains `0.92.0`).
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#03981-to-03990-prefer-hybrid-post-quantum-x25519mlkem768-tls-key-exchange-1463) ·
  [Storage migration](../../crates/graphql-orm-storage/MIGRATION.md#0340-to-0350-prefer-hybrid-post-quantum-x25519mlkem768-tls-key-exchange-1463) ·
  [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0340-to-0350-prefer-hybrid-post-quantum-x25519mlkem768-tls-key-exchange-1463)

- **No action** (router 0.35.0, refs #1462 Stages 1, 2 and 5). Hardens
  `JwksAuthenticationProvider` mixed-JWKS parsing for RFC 9964
  `kty: "AKP"` rotation keys (cleanly skipping valid public AKP keys alongside
  usable signing keys while failing closed on AKP-only sets, `"priv"` leaks,
  `kty: "oct"`, malformed RSA keys, and blank or colliding `kid`s), documents
  the upgrade hazard for pre-`#486` router artifacts before any issuer
  publishes an AKP key, adds configurable asymmetric `JwsAlgorithm` /
  `authentication.allowedAlgorithms` (default `RS256`) and delegates `auth-agql`
  signed role-scope catalogue verification to
  `agql_auth::SignedRoleScopeCatalogue::verify_with_key_resolver`, and enforces
  a 32 KiB direct bearer-token ceiling while verifying >= 16 KiB PQ token,
  WebSocket `connection_init`, and mixed-JWKS sizing. `validate_jwks` also
  fails closed on non-object entries and entries missing `kty`.
  [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0340-to-0350-mixed-jwks-akp-hardening-algorithm-agility-prep-and-pq-size-bounds-1462)

### workspace-2026.12.11.1

Commit `bde6f35325d3` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.11.1)

Packages (changed in bold): **`graphql-orm` 0.324.0**; **`graphql-orm-macros` 0.324.0**; **`graphql-orm-operation-catalog` 0.24.0**; **`graphql-orm-storage` 0.34.0**; **`graphql-orm-backup` 0.44.0**; **`graphql-orm-ai-tool-profiles` 0.53.0**; **`graphql-orm-ai` 0.398.1**; **`graphql-orm-ai-harnesses` 0.7.0**; `graphql-orm-router-protocol` 0.7.0; **`graphql-orm-router` 0.34.0**.

- **No action** — AI 0.398.1 (`AI_SCHEMA_MODULE_VERSION` remains `0.92.0`)
  fixes a `-D dead_code` Clippy error on deprecated
  `OpenAiProvider::with_entity_reference_delivery_age` when building
  `provider-xai` or `provider-openai-compatible` without `provider-openai`.
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03980-to-03981-single-provider-clippy-dead_code-fix)

- **Action needed** (ORM/macros 0.324.0, operation catalog 0.24.0, storage
  0.34.0, backup 0.44.0, AI tool profiles 0.53.0, AI 0.398.0, AI harnesses
  0.7.0, router 0.34.0, #1119). Promotes the `next/breaking` batch into `main`
  on top of `workspace-2026.12.10.4` (`48cec4b4d753`), adopting `agql-auth`
  `v0.28.1` (`1ea36861b9d0e553524dbfde36fb170d181d4045`, `jsonwebtoken 12`),
  advancing `AI_SCHEMA_MODULE_VERSION` from `main` `0.91.0` to **`0.92.0`**
  (two additive nullable columns `provider_tool_id` and
  `provider_tool_fingerprint` on `graphql_orm_ai_tool_calls`), and shipping all
  breaking entries below while preserving 100% of `main` features through
  `workspace-2026.12.10.4` (`compose_schema_roots!`, `SortNormalizer` /
  `IpAddrSortNormalizer`, opt-in `mssql-rustls`, SQLite rebuild
  `foreign_key_check` scoping, static SQL templates, hoisted write pipelines,
  and `serde >= 1.0.230`).
  [Workspace migration](../../MIGRATION.md#03240-promote-nextbreaking-with-agql-auth-v0281-and-breaking-batch-1119) ·
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#03980-promote-nextbreaking-with-agql-auth-v0281-and-schema-module-0920-1119) ·
  [AI harnesses migration](../../crates/graphql-orm-ai-harnesses/MIGRATION.md#070-adopt-agql-auth-v0281-1119) ·
  [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0340-adopt-agql-auth-v0281-1119)

- **Action needed for direct `agql-auth` consumers** (ORM/macros 0.313.0, AI
  0.209.0, AI harnesses 0.7.0, router 0.34.0, #1119). Updates the workspace's
  `agql-auth` pin from `v0.28.0` to published `v0.28.1` (commit
  `1ea36861b9d0e553524dbfde36fb170d181d4045`). Additive patch release with zero
  breaking API changes relative to `v0.28.0`: adds ACR- and `context`-backed MFA
  assurance and `step_up_session` support without `amr` (still failing closed on
  empty evidence), Phase 0 post-quantum crypto-agility (RFC 9964 mixed-JWKS
  `kty: "AKP"`, `HS384`/`HS512`, RFC 6238 SHA-256/SHA-512 TOTP), and direct
  `base64 0.23.1` unification with `jsonwebtoken 12`. Align direct `agql-auth`
  dependencies on `tag = "v0.28.1"` and refresh all lockfiles; no database or AI
  schema-module migration is needed (`AI_SCHEMA_MODULE_VERSION` remains
  `0.91.0`).
  [Workspace migration](../../MIGRATION.md#adopt-agql-auth-v0281-1119) ·
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#02090-adopt-agql-auth-v0281-1119) ·
  [AI harnesses migration](../../crates/graphql-orm-ai-harnesses/MIGRATION.md#070-adopt-agql-auth-v0281-1119) ·
  [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0340-adopt-agql-auth-v0281-1119)

- **No action beyond the linked entries** (ORM/macros 0.312.0, storage 0.34.0,
  AI tool profiles 0.53.0, AI 0.208.0, AI harnesses 0.6.0, router 0.33.0).
  Syncs `main` through `workspace-2026.12.07.4` (`0.311.0`) into the breaking
  release, keeping every breaking entry below (`agql-auth v0.28.0` /
  `jsonwebtoken = "=12.0.0"`, opt-in `spatial`, `#542` MSSQL search and legacy
  attribute rejections, `tool-media-image`, zeroizing S3 secret) while
  carrying forward `main`'s `serde_json 1.0.157`, `#1171` (`transient_input`
  and `delete_expected_version`), `#1179` (`schema_roots!` chunking,
  `queries = false`, `generated_subscriptions`), `#1140` SQLite live rebuild,
  `#724` sealed write pipeline, storage `0.33.0`, AI tool profiles `0.52.0`,
  AI `0.204.0`, AI harnesses `0.4.0`, and router `0.31.0`. No AI schema-module
  migration is needed (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`).
  [Migration](../../MIGRATION.md#sync-main-workspace-202612074-into-the-breaking-release) ·
  [Storage migration](../../crates/graphql-orm-storage/MIGRATION.md#0340-sync-main-0330-into-the-breaking-release) ·
  [AI tool profiles migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0530-sync-main-0520-into-the-breaking-release) ·
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#02080-sync-main-02040-into-the-breaking-release) ·
  [AI harnesses migration](../../crates/graphql-orm-ai-harnesses/MIGRATION.md#060-sync-main-040-into-the-breaking-release) ·
  [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0330-sync-main-0310-into-the-breaking-release)

- **Action needed** (ORM/macros 0.304.0, AI 0.207.0, AI harnesses 0.5.0, router
  0.32.0, #1119). Adopts published `agql-auth` `v0.28.0` (commit
  `9069f57107e24d671e163173268d8a18adc35e07`) and `jsonwebtoken = "=12.0.0"`
  (`rust_crypto`) across the workspace. Hosts with direct `agql-auth` or
  `jsonwebtoken` dependencies must align on `tag = "v0.28.0"` and `jsonwebtoken`
  12, refresh all lockfiles, and update call sites for boxed
  `AuthPrincipal::User(Box<AuthUser>)`, `#[non_exhaustive]` auth types,
  `ResolvedPrincipal::new` expiry enforcement, and fallible
  `EncodingKey`/`DecodingKey::from_secret`. No database or AI schema-module
  migration is needed (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`).
  [Workspace migration](../../MIGRATION.md#adopt-agql-auth-v0280-and-jsonwebtoken-12-1119) ·
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#adopt-agql-auth-v0280-1119) ·
  [AI harnesses migration](../../crates/graphql-orm-ai-harnesses/MIGRATION.md#adopt-agql-auth-v0280-1119) ·
  [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0300-to-0320-adopt-agql-auth-v0280-and-jsonwebtoken-12-1119)
- **Action needed** (ORM/macros 0.297.0, #542). Rejects full-text search
  declarations on `backend = "mssql"` (`search(...)`, `searchable(...)`,
  `search_json(...)`, `search_relation(...)`, `allow_search_document`,
  `query_shapes` containing `"search"`, and `operation_authorization` targeting
  `"search"`) and remaining legacy/no-op or malformed attribute forms (unknown
  entity/field/`spatial` options, standalone `#[index]`/`#[unique_index]`, empty
  `#[graphql_orm()]`/`#[backup()]`/`#[transform()]`/`#[filterable()]`,
  malformed `#[db_column]`/`#[filterable = "..."]`, and arguments on bare field
  marker attributes) at compile time with spanned diagnostics. Remove search
  declarations from MSSQL entities (or gate them behind your crate's own
  SQLite/PostgreSQL backend feature) and fix any flagged attribute.
  [Migration](../../MIGRATION.md#reject-sql-server-search-declarations-and-legacy-no-op-attribute-forms-542)
- **Action needed** (AI 0.206.0, #1035). Adds startup fail-fast validation in
  `AiRuntimeBuilder::build`: builds without `tool-media-image` now return
  `AiError::InvalidConfiguration` naming `tool-media-image` when any registered
  tool declares `result_media` or any `tool_result_media_resolver` is
  configured, while keeping runtime `AiError::Forbidden` guards as
  defense-in-depth. Hosts using protected tool-result image decoding must
  enable `features = ["tool-media-image"]` on `graphql-orm-ai`.
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#opt-in-tool-media-image-feature-for-protected-tool-result-image-decoding-1035)
- **Action needed** (AI 0.205.0, #1035). Gates `image` (`=0.25.10`, JPEG/PNG
  codecs) behind the explicit opt-in `tool-media-image` feature on
  `graphql-orm-ai` (not in `default`). Builds without `tool-media-image`
  exclude image codecs and fail closed with `AiError::Forbidden` for
  `AiResolvedToolImage::new`, `AiResolvedToolImage::decode_bounded`,
  media-declaring tool preflight, and retained image reopening. Hosts using
  protected tool-result image decoding must enable `features = ["tool-media-image"]`
  on `graphql-orm-ai`.
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#opt-in-tool-media-image-feature-for-protected-tool-result-image-decoding-1035)
- **Action needed** (ORM/macros 0.293.0, #1028). Moves `geo`, `geo-types`,
  `geojson`, `graphql_orm::graphql::orm::spatial`, and
  `#[graphql_orm(spatial(...))]` support behind the explicit opt-in `spatial`
  feature on `graphql-orm` (and `graphql-orm-macros/spatial`) instead of
  activating geometry crates unconditionally under `sqlite`. Hosts using
  spatial columns, spatial filters, or `graphql_orm::graphql::orm::spatial`
  must enable `features = ["spatial"]` on `graphql-orm`.
  [Migration](../../MIGRATION.md#opt-in-spatial-feature-for-spatial-columns-and-queries-1028)
- **Action needed** (ORM/macros 0.291.0). Enforces compile-time relation-level
  GraphQL exposure checks for `search_relation` (#1139): rejects relations on
  plain `GraphQLEntity` objects (which emit no relation resolvers), skipped
  relations (`#[graphql(skip)]` / `skip_output`) lacking a `GraphQLRelations`
  or bare `#[graphql_complex_object]` exposure witness, and relations or
  entities restricted by `visible`, custom `guard`, `inaccessible`, or
  `flatten` (while keeping bare `#[graphql_policy_object]` guards allowed), and
  aligns `RelationMetadata::is_readable` for generated relations.
  [Migration](../../MIGRATION.md#require-statically-exposed-relation-fields-for-search_relation-1139)
- **No action** (Backup 0.44.0, #1148). Hardens the built-in streaming export
  sinks (`StreamingTableUploadSink` and `CollectingPlanSink`) against dropped
  or cancelled `write_table` futures: dropping a future partway through or
  before its first poll poisons the sink so subsequent writes fail,
  `create_full_backup*` and `plan_full_backup` fail closed even if
  `export_full` returns `Ok(())`, no partial manifest is sealed, and partial
  table payloads are cleaned up. Also clarifies that `DryRun` restore validates
  portable `DateTime` values without opening a write transaction.
  [Migration](../../MIGRATION.md#cancel-safe-streaming-backup-export-sinks-1148) ·
  [Backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0430-to-0440-cancel-safe-export-table-sinks-1148)

- **Action needed** (ORM/macros 0.288.0, storage 0.31.0, AI 0.203.0, router
  0.30.0, router-protocol 0.7.0). Syncs `main` through
  `workspace-2026.12.06.1` into the breaking release, keeping every entry
  below. Hosts on the breaking release apply AI schema module `0.91.0`, which
  combines the breaking line's `0.89.0` additions with main's `0.90.0` usage
  sub-channel columns, index and external-usage table. Follow the main entries
  for ORM/macros 0.282.0 to 0.286.0, storage 0.29.0, AI 0.200.0 and router
  0.28.0 under `workspace-2026.12.06.1`.
  [Migration](../../MIGRATION.md#sync-main-workspace-202612061-into-the-breaking-release) ·
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#sync-main-ai-02000-into-the-breaking-release) ·
  [Storage migration](../../crates/graphql-orm-storage/MIGRATION.md#0310-sync-main-0290-into-the-breaking-release) ·
  [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0280-to-0300-sync-main-0280-into-the-breaking-release)

- **Action needed** (ORM/macros 0.287.0, Backup 0.43.0, AI 0.201.0, #1130).
  Replaces full-in-memory backup export/restore vectors and maps with per-table
  streaming interfaces (`BackupTableExportSink`, `BackupTableExportSource`,
  `FullExportObjectCollector` / `StaticFullExportObjectCollector` in
  `graphql-orm-backup`, and `BackupTableRowSource` in `graphql-orm` and
  `AiBackupRestorePreflight::restore_backup_rows`) so full backup and restore
  hold only one table's rows in memory at a time while preserving single-transaction
  restore atomicity, TOCTOU-safe emptiness checks, capacity limits, and metadata
  preflight. Also changes `compact_chain` to refuse row-less `Create` / `Update`
  incremental changes fail-closed with `BackupError::MissingCompactionChangeRow`.
  No database, repository, or AI schema-module migration is needed.
  [Migration](../../MIGRATION.md#per-table-streaming-backup-exportrestore-and-fail-closed-row-less-compaction-1130) ·
  [Backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0420-to-0430-per-table-streaming-full-exportrestore-and-fail-closed-row-less-compaction-1130) ·
  [ORM migration](../../crates/graphql-orm/MIGRATION.md#per-table-streaming-backup-restore-source-1130) ·
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#per-table-streaming-source-for-aibackuprestorepreflightrestore_backup_rows-1130)

- **Action needed** (AI tool profiles 0.49.0, AI 0.199.0, AI harnesses 0.3.0,
  #1063). Makes `AiDisclosureSchema` fields private with validated constructors
  (`new`, `from_verified_parts`) and immutable accessors (`version()`,
  `root()`, `fingerprint()`); switches all six built-in HTTP provider adapters
  to default-off resolved entity-reference delivery (opt in per adapter with
  `with_resolved_entity_reference_delivery`; the deprecated
  `with_entity_reference_delivery_age` alias preserves existing explicit
  opt-ins); and adds an empty-by-default `AiHarnessEnvironmentAllowlist` on
  `AiLocalHarnessRegistration` and `AiHarnessInstanceConfig` plus
  `TokioHarnessCommandRunner` env entry validation. No database or AI
  schema-module migration is needed.
  [Migration](../../MIGRATION.md#private-ai-disclosure-schema-fields-default-off-http-entity-references-and-local-harness-environment-allowlist-1063) ·
  [Tool profiles migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#private-aidisclosureschema-fields-and-validated-constructors-1063) ·
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#private-disclosure-schema-fields-default-off-http-entity-references-and-local-harness-environment-allowlist-1063) ·
  [AI harnesses migration](../../crates/graphql-orm-ai-harnesses/MIGRATION.md#explicit-environment-variable-allowlist-for-local-harness-subprocesses-1063)

- **Action needed** (ORM/macros 0.284.0, #905). `search_relation(fields = [...])`
  now rejects externally owned hidden or guarded target fields (`#[graphql(skip)]`,
  `skip_output`, `visible`, `guard`, `inaccessible`, `flatten`, and struct-level
  `visible` / custom `guard`) alongside `private`, `read = false`, and
  `input_only` unless explicitly opted in with
  `#[graphql_orm(allow_search_document)]` (which now requires a persisted field
  and disqualifies `internal_key` columns).
  [Migration](../../MIGRATION.md#reject-hidden-and-private-target-fields-in-search-documents-905) ·
  [ORM migration](../../crates/graphql-orm/MIGRATION.md#reject-hidden-and-private-target-fields-in-search-documents-905)

- **Action needed** (ORM/macros 0.284.0, #1112). Replace
  `RelationMetadata::has_server_only_keys: bool` with per-pair
  `RelationMetadata::key_visibility: &'static [RelationKeyVisibility]` in
  hand-built `RelationMetadata` literals (one entry per `(from, to)` key pair;
  empty or mismatched-length slices are refused fail-closed, and keep
  `emit_foreign_key: false` whenever any pair is `ServerOnly` or `Internal`)
  and update exhaustive matches from
  `RuntimeSchemaDiagnosticCode::ServerOnlyRelationForeignKey` to
  `RuntimeSchemaDiagnosticCode::NonPublicRelationForeignKey`.
  [Migration](../../MIGRATION.md#cover-internal-keys-in-relation-metadata-and-foreign-key-refusals-1112) ·
  [ORM migration](../../crates/graphql-orm/MIGRATION.md#cover-internal-keys-in-relation-metadata-and-foreign-key-refusals-1112)

- **Action needed** (Backup 0.42.0 and AI 0.198.0, #1097). Backup 0.42.0 marks
  `BackupSnapshotManifest` `#[non_exhaustive]` (adding
  `BackupSnapshotManifest::builder`), adds bounded, opaque, namespaced
  key/value `metadata` covered by the checksum and HMAC-SHA256 seal (rejecting
  explicit empty `"metadata": {}`, preserved by `compact_chain`, and checked
  across incremental chains), adds `BackupSnapshotConfig` and
  `RestoreMetadataValidator` (`Send + Sync + RefUnwindSafe`), and requires
  `GraphqlOrmBackupAdapter::{backup_metadata, validate_restore_metadata}`
  implementations/forwarding. AI 0.198.0 adds `AiBackupSchemaModuleIdentity`
  and `AiBackupRestorePreflight` (with opt-in `require_identity` strict mode)
  so hosts record the AI schema module identity in backup metadata (taking a
  new full backup immediately after enabling it) and refuse newer-module,
  malformed-identity, or (under strict mode) missing-identity backups before
  importing any rows, while routing older-module backups, same-version
  fingerprint mismatches, and default pre-identity backups through
  `reconcile_restore` / `acknowledge_reviewed_restore` (`AI_SCHEMA_MODULE_VERSION`
  remains `0.91.0`; older backup releases before 0.42.0 reject manifests
  carrying `"metadata"`).
  [Migration](../../MIGRATION.md#backup-schema-module-identity-non-exhaustive-manifests-and-required-adapter-hooks-1097) ·
  [Backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0410-to-0420-opaque-manifest-metadata-non_exhaustive-manifests-and-pre-restore-metadata-validation) ·
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#backup-schema-module-identity-and-pre-import-newer-module-refusal-1097)

- **Action needed** (ORM/macros 0.283.0, AI 0.197.0, backup 0.41.0 and
  operation catalog 0.24.0). Sync of main into the breaking release: apply AI
  schema module `0.89.0` (main's `0.88.0` session triage plus the breaking
  line's tool-call columns and `"failed"` adoptions) and follow main's 0.274.0
  to 0.281.0 entries below.
  [Migration](../../MIGRATION.md#sync-main-02810-into-the-breaking-release) ·
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#sync-main-ai-01900-into-the-breaking-release)

- **No action** (Router 0.27.0). Renumbered for the next/breaking line with no
  changes beyond router 0.26.0.
  [Migration](../../crates/graphql-orm-router/MIGRATION.md#0260-to-0270-renumbered-for-the-nextbreaking-line)

- **Action needed** (Backup 0.41.0, #1074). Authenticated format-3 manifests now
  enforce recorded `ObjectBackupEntry::size_bytes` read ceilings by default
  across verification, restore, and deduplicated compaction reads (rejecting
  trailing bytes past the recorded size with `BackupError::CapacityExceeded`).
  Callers can remove calls to the deprecated no-op
  `ManifestAuthenticator::with_object_size_limits_for_key`, and hosts that seal
  format-3 manifests with advisory sizes must opt each affected key out via
  `ManifestAuthenticator::without_object_size_limits_for_key`.
  [Migration](../../MIGRATION.md#enforce-format-3-manifest-object-size-bounds-by-default-1074) · [Backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0390-to-0410-default-on-manifest-object-size-bounds-and-compaction-reads)

- **Action needed** (ORM/macros 0.277.0, #1082). Set `emit_fk = false` on
  to-one relations with a `server_only_key`, remove any deployed foreign-key
  constraint on the affected key tuple, and enforce referential integrity and
  dependent delete behavior in application code (with `emit_fk = false`, the
  database no longer applies `on_delete`, `StaticDependentDeletes` does not
  traverse non-FK relations, and `DependentDeleteGuard` refuses target deletes
  when a registered non-FK to-one relation keeps `cascade` or `set_null`).
  [Migration](../../MIGRATION.md#disable-foreign-key-emission-for-server-only-relations-1082)

- **Action needed** (AI 0.188.0 and tool profiles 0.48.0, #1043). Advance AI
  schema module to `0.89.0` (combining `#551`'s two additive nullable
  tool-call columns and `"failed"` adoptions with the session-triage tables of
  released `0.88.0`; restore older backups into the schema they were taken
  from, apply the plan, pass the verified manifest fingerprint to
  `reconcile_restore`, review the single expected fingerprint mismatch, and
  acknowledge; older builds report fatal issues at reconcile and operators must
  never acknowledge a newer-backup mismatch or roll back in place), implement/forward the required
  `subscription_adoption_egress_denied_closed` method on custom checkpoint
  adapters/wrappers, clamp the fixed broker's Changed predicate ceiling to the
  runtime's deployment egress boundary (and never above `Restricted`), validate
  hidden and unknown predicate fields through the same pre-compilation path
  with uniform `InvalidInput` schema-mismatch errors, and close audited
  egress-denied durable waits at queueing or adoption as `Failed` with terminal
  code `subscription_egress_denied` (without mapping audit-sink errors).
  [Migration](../../MIGRATION.md#clamp-broker-changed-predicate-ceiling-and-unify-registration-errors-1043)

- **Action needed** (Storage 0.30.0, #1045). Convert
  `S3StorageConfig::secret_access_key` to `secrecy::SecretString` in Rust
  config builders. [Migration](../../MIGRATION.md#wrap-s3-secret-access-keys-1045)

- **Action needed** — Backup 0.42.0 and AI 0.198.0 (superseding unreleased
  Backup 0.41.0 and AI 0.186.0 on storage 0.27) use storage 0.30 in public
  adapter and attachment APIs. Align the host's direct storage dependency
  when it passes a storage trait object or byte stream to these APIs.
  [Backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0410-storage-027-compatibility) · [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#align-storage-types-used-by-attachment-apis)

- **Action needed** — Operation catalog 0.24.0 (ORM/macros 0.266.0) refuses to
  parse, decode or serialize semantic type references with more than 16 nested
  lists, and `GraphqlSemanticTypeRef` fields can no longer be moved out by
  value.
  [Migration](../../MIGRATION.md#limit-semantic-type-reference-nesting-1047)

- **Action needed** — AI 0.184.0 and tool profiles 0.46.0 require the owning
  subgraph SDL for GraphQL tool registration and manifest decoding, bump
  `AI_CAPABILITY_INDEX_VERSION` to `4` (recompile persisted capability
  indexes), enforce a 128-level pre-parse delimiter nesting limit on GraphQL
  tool documents (sized for a thread stack of at least 1 MiB in debug
  builds), and expose `with_active_targets` / `with_active_tool_catalog`
  / `matches_schema` for direct broker hosts (#912).
  [Migration](../../MIGRATION.md#validate-ai-tools-against-finished-sdl-912)

- **Action needed** (ORM/macros 0.262.0, #521). Declare the deployed type on
  writable SQL Server date-annotated String fields.
  [Migration](../../MIGRATION.md#declare-sql-server-temporal-storage-521)

- **Action needed** (ORM/macros 0.261.0, AI 0.182.0, tool profiles 0.45.0, #1004).
  Refresh subgraph SDL pins, configure predicate projection with target
  authorization and provider egress limits, and drain or re-register
  affected durable Changed waits. [Migration](../../MIGRATION.md#refresh-changed-subscription-schema-pins-1004)

- **Action needed** (AI 0.182.0 and tool profiles 0.45.0, #551). Convert
  scalar, relationship and aggregate fields when constructing capability
  entries and use copy-on-write for edits. [Migration](../../MIGRATION.md#share-ai-capability-entry-metadata-551)

- **No action** (AI 0.181.0, #934). Broker metadata and failure replies fit
  both output limits. Operations browse supports single-root describe. [Migration](../../crates/graphql-orm-ai/MIGRATION.md#pin-a-reviewed-ai-query-resolver-export-934)

- **Action needed** for opt-in query targets (AI 0.181.0, tool profiles 0.44.0, #934). Provision a reviewed
  resolver export and an independent pin. Rediscover the capability after
  an export update. [Migration](../../MIGRATION.md#pin-a-reviewed-ai-query-resolver-export-934)


- **No action** (AI tool profiles 0.42.0, #551). Capability catalogue compilation reuses canonical schema bytes while preserving both fingerprints. [Migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0420-capability-catalogue-startup)

- **No action** (AI tool profiles 0.41.0, #551). Post-policy discovery reranking reuses query postings and per-entry root admission. [Migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0410-post-policy-discovery-ranking)

- **Action needed** (ORM/macros 0.247.0). Enable `chrono` for chrono host fields and adopt the new calendar and temporal types. [Migration](../../MIGRATION.md#opt-into-chrono-host-fields-768)

- **No action** — AI tool profiles 0.40.0 (#551). Scoped discovery and bounded index search do less ranking work. [Migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0400-capability-discovery-ranking)

- **No action** — AI 0.178.0 (#551). Discovery allocates less while constructing ordered host-policy batches. [Migration](../../crates/graphql-orm-ai/MIGRATION.md#internal-discovery-batching-551)
- **No action** — AI tool profiles 0.39.0 (#551). Broad discovery uses dense score accumulation and grouped root metadata uses one lookup per entity. [Migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0390-discovery-ranking)

- **No action** — AI 0.177.0 (#551). Ordinary describe can include a bounded ungrouped count example for one admitted generated aggregate. [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#ungrouped-count-examples-in-capability-descriptions-551)

- **No action** — AI tool profiles 0.38.0 (#551). Plan compilation reuses the validated semantic catalogue. [Migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0380-capability-plan-compilation)

- **No action** — AI 0.176.0 (#551). Fixed-broker hosts can opt in to bounded descriptions for scoped ID reads. [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#scoped-discovery-descriptions-551)

- **No action** — AI 0.175.0 and AI tool profiles 0.37.0 (#551). Discovery reduces allocations when assembling grouped roots into policy batches. [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#grouped-root-discovery-allocation-reduction-551) · [AI tool profiles migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0370-grouped-root-iteration)

- **No action** — AI 0.174.0 (#551). Discovery reuses ranking when retained entities keep all grouped roots after fresh policy admission. [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#capability-discovery-ranking-reuse-551)

- **No action** — AI 0.173.0 (#551). Generated aggregate roots accept ungrouped counts through the capability broker. [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#ungrouped-counts-through-the-capability-broker-551)

- **No action** — AI 0.172.0 (#551). The capability context benchmark adds deterministic question-to-execute measurements at 400 and 40,000 entries. [Benchmark](../../crates/graphql-orm-ai/docs/capability-discovery-and-execution.md#question-to-execute-acceptance-benchmark)

- **Action needed** — AI 0.171.0 and AI tool profiles 0.36.0 (#551). Fixed-broker sessions can opt in to generated subscriptions as durable waits (`with_brokered_subscriptions`, routed to `register_wait` with `with_capability_delivery` on a wait service built `with_capability_broker`, which re-admits the wait at every claim, delivery and resumption). Configure a broker revocation version and implement final admission on checkpoint adapters. Host-driven turns must apply final admission before dispatch. The discover and execute broker fingerprints change, rule allowlists admit subscriptions by capability fingerprint, a removed or replaced subscription or broker entry closes its wait as `capability_stale` (also recorded by the coordinators at resumption), and an unreachable loaded reference is `selection_stale`. This completes the #551 broker scope. [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#generated-subscriptions-through-the-capability-broker-551)
- **Action needed** — ORM/macros 0.244.0 validate `default_sort` against persisted columns. Regenerate catalogues and refresh pinned interpretation fingerprints. SQL Server hosts must also refresh generated runtime schema documents and references that use the old inferred default-order field IDs (#542, #942). [Migration](../../MIGRATION.md#10-validate-default-sorts-against-persisted-columns-542-942)
- **Action needed** — AI 0.170.0. Fixed-broker discover and describe drop `indexFingerprint` and `candidateFingerprint`; describe requires `capabilityId` and a run-bound `candidateReference`, the describe definition fingerprint changes, the discovery cache no longer spans runs, `capability_stale` follows only what the principal is shown, and the discovery ceiling counts only the admitted view. [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#run-bound-discover-candidate-references)
- **Action needed** — AI tool profiles 0.35.0. Capabilities and index entries gain `contract_fingerprint`; index, index-set and entry fingerprints change once. [AI tool profiles migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0340-capability-contract-fingerprints)
- **Action needed** — AI 0.170.0 (#880). Review and explicitly authorize replacement of a customized SQL Server covering legacy approval index. [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#sql-server-covering-approval-lookup-index)
- **Action needed** — next breaking ORM/macros release (#905). Review statically unreadable fields used in generated relation search documents. [Migration](../../MIGRATION.md#5-review-private-fields-in-generated-search-documents-905)
- **Action needed** — next breaking ORM release (#880). Use index constructors and review SQL Server covering index mismatches before applying migrations. [Migration](../../MIGRATION.md#6-review-sql-server-covering-indexes-in-schema-plans-880)
- **Action needed** — next breaking ORM/macros release (#833). Add a wildcard to `TransactionMode` matches and handle fallible transaction database access. [Migration](../../MIGRATION.md#1-match-transaction-modes-with-a-wildcard-833)
- **Action needed** — next breaking ORM/macros release (#521). Review generated SQL Server keyset orders on pools that opt into native temporal text binding. [Migration](../../MIGRATION.md#2-review-sql-server-keyset-orders-on-opted-in-pools-521)
- **Action needed** — next breaking ORM/macros release (#793). Check existing dotted columns and delimit each literal name explicitly. [Migration](../../MIGRATION.md#3-declare-dotted-database-columns-explicitly-793)
- **Action needed** — AI 0.170.0 (#828). Codex app-server process hosts must adopt the consuming turn dispatch and shared writer. [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#breaking-release-unreleased)
- **Action needed** — AI 0.170.0 and AI tool profiles 0.35.0 (#551). Capability broker version 3 adds hierarchical browsing and keyset continuation handles; fixed-broker sessions rebind once and rules that list broker fingerprints must admit the five new ones. [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#capability-broker-version-3-551)
- **Action needed** — AI 0.170.0 and AI tool profiles 0.35.0 (#551). Apply AI schema module 0.89.0 (superseding unreleased 0.86.0 and 0.87.0); fixed-broker sessions can opt in to generated mutations under the classified native coordinator (brokered approvals need `OrmAiConsequentialToolCallService::with_rule_resolver`). The broker index must be built in process from the compiled mutation catalogue, which refuses `@transientInput`, approved generated mutations now execute, `AiApprovalBinding` gains `broker_origin`, and `AiCapabilitySearchCandidate` gains `approval`. [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#generated-mutations-through-the-capability-broker-551)

### workspace-2026.12.10.4

Commit `48cec4b4d753` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.10.4)

Packages (changed in bold): `graphql-orm` 0.323.0; `graphql-orm-macros` 0.323.0; `graphql-orm-operation-catalog` 0.21.0; `graphql-orm-storage` 0.33.0; `graphql-orm-backup` 0.40.0; `graphql-orm-ai-tool-profiles` 0.52.0; **`graphql-orm-ai` 0.397.0**; `graphql-orm-ai-harnesses` 0.5.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.31.0.

- **No action** — AI 0.397.0 (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`)
  decomposes the internal `orm_checkpoints/persist.rs` monolith into a thin
  Rust 2018+ module root and 5 private submodules (`authority`, `commit`,
  `evidence`, `validation`, and `writer`) with no effective visibility widened
  and no public Rust API, GraphQL SDL, persistence, or behavioral changes
  (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03880-to-03970-internal-orm_checkpointspersist-module-decomposition)
- **No action** — AI 0.396.0 (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`)
  decomposes the internal `ui_intents.rs` monolith into a thin Rust 2018+
  module root and 4 cohesive submodules (`catalog`, `delivery`, `descriptor`,
  and `schema`) with no effective visibility widened and no public Rust API,
  GraphQL SDL, persistence, or behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03880-to-03960-internal-ui_intents-module-decomposition)
- **No action** — AI 0.395.0 (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`)
  decomposes the internal `orm_runs/recovery/classification.rs` monolith into a
  thin Rust 2018+ module root and 5 submodules (`assistant_output`,
  `authorization`, `entry`, `tool_batch`, and `transition`) with no effective
  visibility widened and no public Rust API, GraphQL SDL, persistence, or
  behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03880-to-03950-internal-orm_runsrecoveryclassification-module-decomposition)
- **No action** — AI 0.394.0 (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`)
  decomposes the internal `orm_supervised_coordinator/mutations.rs` monolith
  into a thin Rust 2018+ module root and 4 production submodules (`approval`,
  `automatic`, `dispatch`, and `native_approval`) with no effective visibility
  widened and no public Rust API, GraphQL SDL, persistence, or behavioral
  changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03790-to-03940-internal-orm_supervised_coordinatormutations-module-decomposition)
- **No action** — AI 0.393.0 (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`)
  decomposes the internal `providers/anthropic/provider.rs` monolith into a
  thin Rust 2018+ module root and 4 private submodules (`types`, `builder`,
  `options`, and `dispatch`) with no effective visibility widened and no public
  Rust API, GraphQL SDL, persistence, or behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03790-to-03930-internal-providersanthropicprovider-module-decomposition)
- **No action** — AI 0.392.0 (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`)
  migrates `harness_control_plane/mod.rs` to a thin Rust 2018+ module root
  (`harness_control_plane.rs`) and 6 private submodules (`access_policy`,
  `identity`, `limits`, `locking`, `urls`, and `validation`) with no effective
  visibility widened and no public Rust API, GraphQL SDL, persistence, or
  behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03790-to-03920-internal-harness_control_plane-root-module-decomposition)
- **No action** — AI 0.391.0 (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`)
  decomposes the internal `orm_session_retention/prune/tool_payloads.rs`
  monolith into a thin Rust 2018+ module root and 4 production submodules
  (`apply`, `collect`, `graph`, and `purge`) with no effective visibility
  widened and no public Rust API, GraphQL SDL, persistence, or behavioral
  changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03790-to-03910-internal-orm_session_retentionprunetool_payloads-module-decomposition)
- **No action** — AI 0.390.0 (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`)
  decomposes the internal `orm_live_delta.rs` monolith into a thin Rust 2018+
  module root and 5 production submodules (`activity`, `batch`, `limits`,
  `service`, and `validation`) with no effective visibility widened and no
  public Rust API, GraphQL SDL, persistence, or behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03790-to-03900-internal-orm_live_delta-module-decomposition)
- **No action** — AI 0.389.0 (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`)
  decomposes the internal `orm_session_triage/hooks.rs` monolith into a thin
  Rust 2018+ module root and 4 production submodules (`active_runs`,
  `run_terminal`, `session_lifecycle`, and `user_attention`) with no effective
  visibility widened and no public Rust API, GraphQL SDL, persistence, or
  behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03790-to-03890-internal-orm_session_triagehooks-module-decomposition)
- **No action** — AI 0.388.0 (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`)
  decomposes the internal `rules/constraints.rs` monolith into a thin Rust
  2018+ module root and 4 submodules (`budget`, `enums`, `limits`, and `set`)
  with no effective visibility widened and no public Rust API, GraphQL SDL,
  persistence, or behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03790-to-03880-internal-rulesconstraints-module-decomposition)
- **No action** — AI 0.387.0 (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`)
  decomposes the internal `orm_sessions/service.rs` monolith into a thin Rust
  2018+ module root and 6 production submodules (`access`, `builders`,
  `inbox`, `protection`, `session_service`, and `types`) with no effective
  visibility widened and no public Rust API, GraphQL SDL, persistence, or
  behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03790-to-03870-internal-orm_sessionsservice-module-decomposition)
- **No action** — AI 0.386.0 (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`)
  decomposes the internal `providers/mock.rs` monolith into a thin Rust 2018+
  module root and 4 cohesive submodules (`types`, `wire_capture`, `builders`,
  and `provider`) with no effective visibility widened and no public Rust API,
  GraphQL SDL, persistence, or behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03790-to-03860-internal-providersmock-module-decomposition)
- **No action** — AI 0.385.0 (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`)
  decomposes `src/orm_tools/application.rs` into a thin Rust 2018+ module root
  with explicit visibility-preserving re-exports and 5 cohesive submodules
  (`access`, `classification`, `native_blocked`, `protection`, and `service`)
  with no effective visibility widened and no public Rust API, GraphQL SDL,
  persistence, or behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03700-to-03850-internal-orm_toolsapplication-module-decomposition)
- **No action** — AI 0.384.0 (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`)
  decomposes the internal `orm_background/receipts.rs` monolith into a thin
  Rust 2018+ module root and 5 submodules (`matching`, `query`, `recovery`,
  `terminal`, and `validation`) with no effective visibility widened and no
  public Rust API, GraphQL SDL, persistence, or behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03700-to-03840-internal-orm_backgroundreceipts-module-decomposition)
- **No action** — AI 0.383.0 (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`)
  decomposes the internal `orm_coordinator/boundaries.rs` monolith into a thin
  Rust 2018+ module root and 5 submodules (`output_writer`, `provider_turn`,
  `rule_resolver`, `run_control`, and `tool_executor`) with no effective
  visibility widened and no public Rust API, GraphQL SDL, persistence, or
  behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03700-to-03830-internal-orm_coordinatorboundaries-module-decomposition)
- **No action** — AI 0.382.0 (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`)
  decomposes the internal `control_plane.rs` monolith into a thin Rust 2018+
  module root, 3 production submodules (`roots`, `derivation`, and `admission`),
  and a `tests` submodule with no effective visibility widened and no public
  Rust API, GraphQL SDL, persistence, or behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03700-to-03820-internal-control_plane-module-decomposition)
- **No action** — AI 0.381.0 (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`)
  decomposes `providers/codex_app_server/provider.rs` into a thin Rust 2018+
  module root and 6 cohesive submodules (`adapter`, `ai_provider`,
  `capabilities`, `deletion`, `sessions`, and `stream`) with no effective
  visibility widened and no public Rust API, GraphQL SDL, persistence, or
  behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03700-to-03810-internal-codex-app-server-provider-module-decomposition)
- **No action** — AI 0.380.0 (`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`)
  decomposes the internal `provider/background.rs` monolith into a thin Rust
  2018+ module root and 3 production submodules (`observation`, `retrieval`,
  and `submission`) with no effective visibility widened and no public Rust
  API, GraphQL SDL, persistence, or behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03700-to-03800-internal-providerbackground-module-decomposition)

### workspace-2026.12.10.3

Commit `232a2dba8ce6` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.10.3)

Packages (changed in bold): `graphql-orm` 0.323.0; `graphql-orm-macros` 0.323.0; `graphql-orm-operation-catalog` 0.21.0; `graphql-orm-storage` 0.33.0; `graphql-orm-backup` 0.40.0; `graphql-orm-ai-tool-profiles` 0.52.0; **`graphql-orm-ai` 0.379.0**; `graphql-orm-ai-harnesses` 0.5.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.31.0.

- **No action** — AI 0.379.0 (`0.371.0`–`0.378.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) decomposes 9 more internal
  monoliths (`orm_subscriptions.rs`, `orm_tools/broker/dispatch.rs`,
  `orm_provider_session/static_offering.rs`, `skills.rs`,
  `capability_delivery/contracts.rs`, `providers/anthropic/normalizer.rs`,
  `orm_sessions/reads.rs`, `orm_budget_provisioning.rs`, and
  `orm_approvals/decisions.rs`) into Rust 2018+ module roots and cohesive
  submodules with no effective visibility widened and no public Rust API,
  GraphQL SDL, persistence, or behavioral changes (refs #506; PRs #1414,
  #1415, #1417, #1418, #1419, #1420, #1421, #1422, #1423).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03700-to-03790)
- **No action** — AI 0.370.0 (`0.362.0`–`0.369.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) decomposes 9 more internal
  monoliths (`session_triage.rs`, `orm_subscription_waits/adoption.rs`,
  `orm_skills/mutations.rs`, `orm_session_retention/native_checkpoints.rs`,
  `providers/openai/deletion.rs`, `orm_approvals/request.rs`,
  `providers/codex_app_server/process.rs`, `orm_session_retention/service.rs`,
  and `orm_configuration/budget_reclamation.rs`) into Rust 2018+ module roots
  and cohesive submodules with no effective visibility widened and no public
  Rust API, GraphQL SDL, persistence, or behavioral changes (refs #506; PRs
  #1404, #1405, #1406, #1408, #1409, #1410, #1411, #1412, #1413).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03610-to-03700)

### workspace-2026.12.10.2

Commit `d49c341555ff` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.10.2)

Packages (changed in bold): `graphql-orm` 0.323.0; `graphql-orm-macros` 0.323.0; `graphql-orm-operation-catalog` 0.21.0; `graphql-orm-storage` 0.33.0; `graphql-orm-backup` 0.40.0; `graphql-orm-ai-tool-profiles` 0.52.0; **`graphql-orm-ai` 0.361.0**; `graphql-orm-ai-harnesses` 0.5.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.31.0.

- **No action** — AI 0.361.0 (`0.353.0`–`0.360.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) decomposes 9 more internal
  monoliths (`orm_runs/dependents.rs`, `providers/openai/background.rs`,
  `orm_configuration/policies.rs`, `proposals.rs`,
  `orm_tool_result_preview.rs`, `orm_coordinator/execution.rs`,
  `subscription_waits.rs`, `orm_session_retention/validation.rs`, and
  `runtime/tools.rs`) into Rust 2018+ module roots and cohesive submodules with
  no effective visibility widened and no public Rust API, GraphQL SDL,
  persistence, or behavioral changes (refs #506; PRs #1394, #1395, #1396,
  #1398, #1399, #1400, #1401, #1402, #1403).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03520-to-03610-internal-module-decompositions)
- **No action** — AI 0.352.0 (`0.344.0`–`0.351.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) decomposes 9 more internal
  monoliths (`run_state.rs`, `orm_configuration/provider_profiles.rs`,
  `orm_tools/types.rs`, `orm_restore/attachment_audit.rs`,
  `orm_attachments/artifact_cleanup.rs`, `orm_checkpoints/supervised_batch.rs`,
  `provider/dynamic_tools.rs`, `providers/codex_app_server/turn_input.rs`, and
  `custody_field_policy.rs`) into Rust 2018+ module roots and cohesive
  submodules with no effective visibility widened and no public Rust API,
  GraphQL SDL, persistence, or behavioral changes (refs #506; PRs #1384,
  #1385, #1386, #1388, #1389, #1390, #1391, #1392, #1393).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03430-to-03520-internal-module-decompositions)

### workspace-2026.12.10.1

Commit `51936bf26d74` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.10.1)

Packages (changed in bold): `graphql-orm` 0.323.0; `graphql-orm-macros` 0.323.0; `graphql-orm-operation-catalog` 0.21.0; `graphql-orm-storage` 0.33.0; `graphql-orm-backup` 0.40.0; `graphql-orm-ai-tool-profiles` 0.52.0; **`graphql-orm-ai` 0.343.0**; `graphql-orm-ai-harnesses` 0.5.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.31.0.

- **No action** — AI 0.343.0 (`0.335.0`–`0.342.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) decomposes 9 more internal
  monoliths (`orm_attachments/upload.rs`, `providers/openai/normalizer.rs`,
  `capability_delivery/broker_dispatch.rs`, `orm_attachments/cleanup.rs`,
  `providers/codex_app_server/schema_projection.rs`,
  `orm_background/retrieval.rs`, `capability_delivery/surface.rs`,
  `orm_sessions/messages.rs`, and `orm_session_triage/reads.rs`) into Rust
  2018+ module roots and cohesive submodules with no effective visibility
  widened and no public Rust API, GraphQL SDL, persistence, or behavioral
  changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03340-to-03430-internal-module-decompositions)
- **No action** — AI 0.334.0 (`0.326.0`–`0.333.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) decomposes 9 more internal
  monoliths (`orm_attachments/lifecycle.rs`, `provider_calls/dynamic_tools.rs`,
  `orm_session_retention/checkpoints.rs`, `budget.rs`,
  `providers/openai_webhooks.rs`, `orm_checkpoints/supervised_turn.rs`,
  `orm_checkpoints/native/source_validation.rs`,
  `orm_session_retention/finalize.rs`, and `orm_runs/tool_calls/start.rs`)
  into Rust 2018+ module roots and cohesive submodules with no effective
  visibility widened and no public Rust API, GraphQL SDL, persistence, or
  behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03250-to-03340-internal-module-decompositions)

### workspace-2026.12.09.4

Commit `a2640c9d0f38` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.09.4)

Packages (changed in bold): `graphql-orm` 0.323.0; `graphql-orm-macros` 0.323.0; `graphql-orm-operation-catalog` 0.21.0; `graphql-orm-storage` 0.33.0; `graphql-orm-backup` 0.40.0; `graphql-orm-ai-tool-profiles` 0.52.0; **`graphql-orm-ai` 0.325.0**; `graphql-orm-ai-harnesses` 0.5.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.31.0.

- **No action** — AI 0.325.0 (`0.317.0`–`0.324.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) decomposes 9 more internal
  monoliths (`providers/codex_app_server/protocol_wire.rs`,
  `provider_calls/plan.rs`, `capability_delivery/broker.rs`,
  `orm_tools/consequential.rs`, `orm_run_disposition.rs`,
  `provider_calls/static_offering.rs`, `providers/openai/provider.rs`,
  `providers/xai.rs`, and `provider_calls/retained_turn.rs`) into Rust 2018+
  module roots and cohesive submodules with no effective visibility widened and
  no public Rust API, GraphQL SDL, persistence, or behavioral changes (refs
  #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03160-to-03250-internal-module-decompositions)

- **No action** — AI 0.316.0 (`0.308.0`–`0.315.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) decomposes 9 internal monoliths
  (`orm_supervised_coordinator/execution.rs`, `orm_provider_output.rs`,
  `orm_session_retention/stored_responses.rs`, `provider/context.rs`,
  `principal_projection.rs`, `restore.rs`, `approvals.rs`,
  `orm_background/types.rs`, and `orm_inbox.rs`) into Rust 2018+ module roots
  and cohesive submodules with no effective visibility widened and no public
  Rust API, GraphQL SDL, persistence, or behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#03070-to-03160-internal-module-decompositions)

### workspace-2026.12.09.3

Commit `b7f4a38b03ad` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.09.3)

Packages (changed in bold): `graphql-orm` 0.323.0; `graphql-orm-macros` 0.323.0; `graphql-orm-operation-catalog` 0.21.0; `graphql-orm-storage` 0.33.0; `graphql-orm-backup` 0.40.0; `graphql-orm-ai-tool-profiles` 0.52.0; **`graphql-orm-ai` 0.307.0**; `graphql-orm-ai-harnesses` 0.5.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.31.0.

- **No action** — AI 0.307.0 (`0.299.0`–`0.306.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) decomposes 9 internal monoliths
  (`orm_tools/media.rs`, `harness_control_plane/quota.rs`, `attachments.rs`,
  `harness_control_plane/account.rs`, `orm_session_activity.rs`,
  `orm_checkpoints/adopt.rs`, `orm_subscription_waits/processing.rs`,
  `orm_native_approvals.rs`, and `orm_runs/native_checkpoints.rs`) into Rust
  2018+ module roots and cohesive submodules with no effective visibility
  widened and no public Rust API, GraphQL SDL, persistence, or behavioral
  changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#02980-to-03070-internal-module-decompositions)

- **No action** — AI 0.298.0 (`0.290.0`–`0.297.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) decomposes 9 internal monoliths
  (`orm_runs/lifecycle.rs`, `provider_calls/result.rs`,
  `dependent_effects.rs`, `providers/codex_app_server/registration.rs`,
  `orm_background/terminal.rs`, `harness_control_plane/graphql.rs`,
  `orm_subscription_waits/outcomes.rs`, `provider/request.rs`, and
  `orm_approvals/wait_reconciliation.rs`) into Rust 2018+ module roots and
  cohesive submodules with no effective visibility widened and no public Rust
  API, GraphQL SDL, persistence, or behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#02890-to-02980-internal-module-decompositions)

### workspace-2026.12.09.2

Commit `d50206eb2017` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.09.2)

Packages (changed in bold): **`graphql-orm` 0.323.0**; **`graphql-orm-macros` 0.323.0**; `graphql-orm-operation-catalog` 0.21.0; `graphql-orm-storage` 0.33.0; `graphql-orm-backup` 0.40.0; `graphql-orm-ai-tool-profiles` 0.52.0; **`graphql-orm-ai` 0.289.0**; **`graphql-orm-ai-harnesses` 0.5.0**; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.31.0.

- **No action** — AI 0.289.0 (`0.284.0`–`0.288.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) decomposes 6 internal monoliths
  (`orm_provider_session/cleanup.rs`, `orm_session_retention/expired_checkpoints.rs`,
  `orm_tools/execution.rs`, `orm_tools/broker.rs`, `providers/grok_acp.rs`, and
  `orm_background/graph.rs`) into Rust 2018+ module roots and cohesive
  submodules with no effective visibility widened and no public Rust API,
  GraphQL SDL, persistence, or behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#02830-to-02890-internal-module-decompositions)

- **No action** — ai-harnesses 0.5.0 adds the opt-in `mssql-rustls` SQL Server
  TLS pass-through feature. It mirrors `graphql-orm-ai` (`#1295`) and forwards
  `graphql-orm-ai/mssql-rustls` (`tiberius/rustls` with `ring`; no native TLS,
  OpenSSL, or `aws-lc-sys`). `mssql` stays on `native-tls`, and enabling both
  features together fails at compile time (fixes #1306).
  [Migration](../../crates/graphql-orm-ai-harnesses/MIGRATION.md#040-to-050-opt-in-mssql-rustls-sql-server-tls-pass-through-feature)

- **No action** — ORM/macros 0.323.0 adds an optional
  `mssql_feature = "<feature-name>"` argument to
  `#[backend_selected_graphql_entity(...)]` (defaulting to `"mssql"`,
  byte-identical when omitted) with compile-time feature-name validation, so
  companion crates that expose both `mssql` and `mssql-rustls` through a shared
  internal feature such as `_mssql` can use the macro directly (fixes #1307).
  [ORM migration](../../MIGRATION.md#03230-custom-sql-server-feature-selection-in-backend_selected_graphql_entity)

- **Action needed** — AI 0.283.0 (`0.277.0`–`0.282.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` `0.90.0` -> `0.91.0`): stop or drain active AI
  workers before upgrading and do not run mixed versions against one store
  (the fingerprint change records a `module_upgrade` successor epoch that
  invalidates previous-epoch leases; generated DDL/schema, tables, columns,
  indexes, backup policies, and restore hooks are unchanged, so no DDL or data
  migration is needed). Adds the opt-in `mssql-rustls` feature mirroring
  `graphql-orm`'s `#1037` SQL Server TLS split (fixes #1295) and decomposes 6
  internal monoliths (`orm_webhooks.rs`, `orm_runs/approvals.rs`,
  `orm_run_cancellation.rs`, `orm_subscription_waits/claiming.rs`,
  `orm_subscription_waits/registration.rs`, and
  `orm_tools/consequential_execution.rs`, refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#02760-to-02830-opt-in-mssql-rustls-sql-server-tls-feature-and-internal-module-decompositions)

- **No action** — ORM/macros 0.322.0 hardens macro generator hygiene and
  validation: routes generated relation-filter and relation-count-order
  preparation through `request_database` for sanitized `INTERNAL_ERROR`
  responses, rejects unknown `#[graphql_orm(spatial(...))]` options and
  malformed `default_sort` clauses at compile time, stops silently discarding
  field-attribute parse errors, removes remaining proc-macro `panic!` / bare
  `.unwrap()` paths, and qualifies remaining emitted `String`, `Into`, `Some`,
  `vec!`, and `format!` references (refs #542).
  [ORM migration](../../MIGRATION.md#03220-macro-hygiene-attribute-validation-and-sanitized-relation-database-lookups)

### workspace-2026.12.09.1

Commit `d6b625b13e5f` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.09.1)

Packages (changed in bold): **`graphql-orm` 0.321.0**; **`graphql-orm-macros` 0.321.0**; `graphql-orm-operation-catalog` 0.21.0; `graphql-orm-storage` 0.33.0; `graphql-orm-backup` 0.40.0; `graphql-orm-ai-tool-profiles` 0.52.0; **`graphql-orm-ai` 0.276.0**; `graphql-orm-ai-harnesses` 0.4.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.31.0.

- **No action** — ORM/macros 0.321.0 adds the opt-in `mssql-rustls` feature on
  `graphql-orm` to select `tiberius/rustls` with `ring` (no native TLS, OpenSSL,
  or `aws-lc-sys`), while keeping `mssql` on `tiberius/native-tls` (fixes
  #1037).
  [ORM migration](../../MIGRATION.md#03210-sql-server-tls-selection)

- **No action** — AI 0.276.0 (`0.257.0`–`0.275.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`) splits 20 internal monoliths
  into module roots and cohesive submodules with no effective visibility
  widened and no public Rust API, GraphQL SDL, persistence, or behavioral
  changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#02560-to-02760-internal-module-decompositions)
- **No action** — AI 0.256.0 (`AI_SCHEMA_MODULE_VERSION` remains `0.90.0`)
  hardens `crates/graphql-orm-ai/scripts/check-release-policy.sh` to enforce
  `AI_SCHEMA_MODULE_VERSION` bumps across `src/persistence.rs` and
  `src/persistence/*.rs` with fail-closed parsing and CI regression coverage,
  with no public Rust API, GraphQL SDL, persistence, or behavioral changes
  (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#02550-to-02560-persistence-submodule-release-policy-gate-hardening)
- **No action** — AI 0.255.0 (`0.250.0`–`0.254.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`) decomposes the internal
  `persistence.rs`, `local_harness.rs`, `configuration.rs`, `agent_loop.rs`,
  `orm_rules.rs`, and `execution.rs` monoliths into Rust 2018+ module roots
  with explicit visibility-preserving re-exports and cohesive submodules, with
  no public Rust API, GraphQL SDL, persistence, or behavioral changes; the
  release manifest now reads `AI_SCHEMA_MODULE_VERSION` from
  `src/persistence/schema_module.rs` (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#02490-to-02550-internal-persistence-local_harness-configuration-agent_loop-orm_rules-and-execution-module-decompositions)

### workspace-2026.12.08.3

Commit `9dc57209030c` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.08.3)

Packages (changed in bold): `graphql-orm` 0.320.0; `graphql-orm-macros` 0.320.0; `graphql-orm-operation-catalog` 0.21.0; `graphql-orm-storage` 0.33.0; `graphql-orm-backup` 0.40.0; `graphql-orm-ai-tool-profiles` 0.52.0; **`graphql-orm-ai` 0.249.0**; `graphql-orm-ai-harnesses` 0.4.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.31.0.

- **No action** — AI 0.249.0 (`0.244.0`–`0.248.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`) decomposes the internal
  `orm_session_title_work.rs`, `rules.rs`, `orm_skills.rs`,
  `orm_usage_rollup.rs`, `usage_rollup.rs`, and
  `providers/openai_compatible.rs` monoliths into thin Rust 2018+ module roots
  with explicit visibility-preserving re-exports and cohesive submodules, with
  no public Rust API, GraphQL SDL, persistence, or behavioral changes
  (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#02430-to-02490-internal-orm_session_title_work-rules-orm_skills-orm_usage_rollup-usage_rollup-and-providersopenai_compatible-module-decompositions)

- **No action** — AI 0.243.0 (`0.238.0`–`0.242.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`) decomposes the internal
  `provider_session.rs`, `tools.rs`, `entity_references.rs`,
  `providers/ollama.rs`, `providers/grok_acp_provider.rs`, and
  `orm_proposals.rs` monoliths into thin Rust 2018+ module roots with explicit
  visibility-preserving re-exports and cohesive submodules, with no public
  Rust API, GraphQL SDL, persistence, or behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#02370-to-02430-internal-provider_session-tools-entity_references-providersollama-providersgrok_acp_provider-and-orm_proposals-module-decompositions)

- **No action** — AI 0.237.0 (`0.232.0`–`0.236.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`) decomposes the internal
  `providers/anthropic.rs`, `runtime.rs`, `remote_execution.rs`,
  `orm_session_triage.rs`, `providers/chat_completions.rs`, and
  `orm_context_compaction.rs` monoliths into thin Rust 2018+ module roots with
  explicit visibility-preserving re-exports and cohesive submodules, with no
  public Rust API, GraphQL SDL, persistence, or behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#02310-to-02370-internal-providersanthropic-runtime-remote_execution-orm_session_triage-providerschat_completions-and-orm_context_compaction-module-decompositions)

### workspace-2026.12.08.2

Commit `b97d7f648fd6` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.08.2)

Packages (changed in bold): **`graphql-orm` 0.320.0**; **`graphql-orm-macros` 0.320.0**; `graphql-orm-operation-catalog` 0.21.0; `graphql-orm-storage` 0.33.0; **`graphql-orm-backup` 0.40.0**; `graphql-orm-ai-tool-profiles` 0.52.0; **`graphql-orm-ai` 0.231.0**; `graphql-orm-ai-harnesses` 0.4.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.31.0.

- **No action** — AI 0.231.0 (`0.229.0`–`0.230.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`) decomposes the internal
  `providers/grok_acp_wire.rs`, `orm_checkpoints.rs`, and `orm_attachments.rs`
  monoliths into thin Rust 2018+ module roots with explicit
  visibility-preserving re-exports and cohesive submodules, with no public
  Rust API, GraphQL SDL, persistence, or behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#02280-to-02310-internal-providersgrok_acp_wire-orm_checkpoints-and-orm_attachments-module-decompositions)

- **No action** — ORM / macros 0.320.0 deduplicates and scopes SQLite
  table-rebuild `PRAGMA main.foreign_key_check` verification from `2N + 1`
  full-database scans to a single transactional pass over affected tables
  (`mutated_tables ∪ incoming_fk_child_tables`) with fail-closed unscoped
  fallback for unrecognized raw SQL under `PRAGMA foreign_keys = OFF`
  (fixes #1248).
  [Migration](../../MIGRATION.md#03200-deduplicated-affected-table-scoped-sqlite-rebuild-foreign_key_check)

- **No action** — ORM / macros 0.319.0 adds the live SQLite, disposable
  PostgreSQL, and disposable SQL Server canonical sort-key parity acceptance
  suite wired into owned-database CI lanes, sanitizes schema-qualified table
  names in generated sort-key shadow index names, and normalizes SQL Server
  bracket-quoted primary keys during schema validation (fixes #1237).
  [Migration](../../MIGRATION.md#03190-live-cross-backend-canonical-sort-key-parity-acceptance-and-mssql-schema-validation-fixes)

- **No action** — Backup 0.40.0 propagates adapter-level
  `OrmBackupAdapter::with_column_backup_policy` `Exclude` and `Redact`
  overrides on sort-keyed source columns to `ColumnBackupPolicy::Exclude` on
  their companion hidden sort-key shadow columns so normalized key bytes are
  never leaked into backups (refs #1237).
  [Migration](../../crates/graphql-orm-backup/MIGRATION.md#0390-to-0400-propagate-column-backup-policy-overrides-to-sort-key-shadow-columns)

- **No action** — ORM / macros 0.318.0 adds opt-in canonical cross-backend sort
  keys (`SortNormalizer`, `IpAddrSortNormalizer`,
  `#[graphql_orm(sort_normalizer = ..., sort_column = "...")]`, hidden binary
  shadow column and B-tree index, write/order/keyset routing, and
  `Database::rebuild_sort_keys` / `verify_sort_keys`) with zero impact on
  entities that do not opt in (refs #1237).
  [Migration](../../MIGRATION.md#03180-canonical-cross-backend-sort-keys-with-sortnormalizer-and-ipaddrsortnormalizer)

- **No action** — AI 0.228.0 (`0.226.0`–`0.227.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`) decomposes the internal
  `orm_runtime_recovery.rs`, `orm_sessions.rs`, and `orm_budget.rs` monoliths
  into thin Rust 2018+ module roots with explicit visibility-preserving
  re-exports and cohesive submodules, with no public Rust API, GraphQL SDL,
  persistence, or behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#02250-to-02280-internal-orm_runtime_recovery-orm_sessions-and-orm_budget-module-decompositions)

### workspace-2026.12.08.1

Commit `749a0ea02302` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.08.1)

Packages (changed in bold): `graphql-orm` 0.317.0; `graphql-orm-macros` 0.317.0; `graphql-orm-operation-catalog` 0.21.0; `graphql-orm-storage` 0.33.0; `graphql-orm-backup` 0.39.0; `graphql-orm-ai-tool-profiles` 0.52.0; **`graphql-orm-ai` 0.225.0**; `graphql-orm-ai-harnesses` 0.4.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.31.0.

- **No action** — AI 0.225.0 (`0.223.0`–`0.224.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`) decomposes the internal
  `provider.rs`, `orm_restore.rs`, and `orm_configuration.rs` monoliths into
  thin Rust 2018+ module roots with explicit visibility-preserving re-exports
  and cohesive submodules, with no public Rust API, GraphQL SDL, persistence,
  or behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#02220-to-02250-internal-provider-orm_restore-and-orm_configuration-module-decompositions)

- **No action** — AI 0.222.0 (`0.220.0`–`0.221.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`) decomposes the internal
  `providers/openai.rs`, `orm_tools.rs`, and `orm_supervised_coordinator.rs`
  monoliths into Rust 2018+ module roots with explicit visibility-preserving
  re-exports and cohesive submodules, with no public Rust API, GraphQL SDL,
  persistence, or behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#02190-to-02220-internal-providersopenai-orm_tools-and-orm_supervised_coordinator-module-decompositions)

### workspace-2026.12.07.7

Commit `98e347bf9439` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.07.7)

Packages (changed in bold): **`graphql-orm` 0.317.0**; **`graphql-orm-macros` 0.317.0**; `graphql-orm-operation-catalog` 0.21.0; `graphql-orm-storage` 0.33.0; `graphql-orm-backup` 0.39.0; `graphql-orm-ai-tool-profiles` 0.52.0; **`graphql-orm-ai` 0.219.0**; `graphql-orm-ai-harnesses` 0.4.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.31.0.

- **No action** — AI 0.214.0 (`0.211.0`–`0.213.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`) decomposes the internal
  `provider_calls.rs`, `providers/codex_app_server.rs`, and
  `orm_subscription_waits.rs` monoliths into Rust 2018+ submodules with explicit
  re-exports, and replaces the remaining 35 crate-root glob re-exports in
  `crates/graphql-orm-ai/src/lib.rs` with explicit lists (35 → 0 globs), with
  no public Rust API, GraphQL SDL, persistence, or behavioral changes
  (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#02100-to-02140-internal-module-decompositions-and-explicit-crate-root-facade)

- **No action** — ORM/macros 0.316.0 adds `compose_schema_roots!` and additive
  runtime root-set types (`GraphqlRootSet`, `GraphqlRootSetDescriptor`,
  `GraphqlRootSetEntityExposure`, `RootSetCompositionError`,
  `admit_root_set_database`, `interpretation_fingerprint_for_root_sets`) for
  composing two or more distinct backend/policy root sets into one GraphQL
  schema and unified operation/semantic/resolver/client catalogue, with
  compile-time and build-time policy/ownership guards and zero changes to
  `schema_roots!` output or existing fingerprints (refs #247).
  [Migration](../../MIGRATION.md#03160-additive-multi-backend-root-set-composition-compose_schema_roots)

- **No action** — AI 0.216.0 (`0.215.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`) decomposes the internal
  `orm_provider_session.rs` and `capability_delivery.rs` monoliths into
  Rust 2018+ submodules with explicit re-exports, with no public Rust API,
  GraphQL SDL, persistence, or behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#02140-to-02160-internal-orm_provider_session-and-capability_delivery-module-decompositions)

- **No action** — ORM/macros 0.317.0 restricts `compose_schema_roots!` per-set
  `graphql_orm_schema_target()` / `graphql_orm_backup_entities()` emission to
  owned non-MSSQL policies (`managed`, `plan_only`, `validate_only`), adds the
  live disposable SQL Server + SQLite acceptance suite and runnable example
  `crates/graphql-orm/examples/composed_root_sets.rs`, and wires them into CI
  and owned SQL Server lanes (fixes #247).
  [Migration](../../MIGRATION.md#03170-composed-root-set-owned-helper-tightening-and-live-mssqlsqlite-acceptance)

- **No action** — AI 0.219.0 (`0.217.0`–`0.218.0` folded into this release;
  `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`) decomposes the internal
  `orm_approvals.rs`, `orm_background.rs`, and `orm_coordinator.rs` monoliths
  into Rust 2018+ submodules with explicit re-exports, with no public Rust
  API, GraphQL SDL, persistence, or behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#02160-to-02190-internal-orm_approvals-orm_background-and-orm_coordinator-module-decompositions)

### workspace-2026.12.07.6

Commit `ff6fa7500f16` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.07.6)

Packages (changed in bold): **`graphql-orm` 0.315.0**; **`graphql-orm-macros` 0.315.0**; `graphql-orm-operation-catalog` 0.21.0; `graphql-orm-storage` 0.33.0; `graphql-orm-backup` 0.39.0; `graphql-orm-ai-tool-profiles` 0.52.0; **`graphql-orm-ai` 0.210.0**; `graphql-orm-ai-harnesses` 0.4.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.31.0.

- **No action** — ORM/macros 0.315.0 (`0.314.0` folded into this release)
  emits compile-time `&'static str` SQL templates for static point `SELECT`,
  `DELETE`, `INSERT`, `INSERT IF ABSENT`, `UPSERT`, and `UPDATE` queries across
  SQLite, PostgreSQL, and SQL Server, removes per-field `format!` expansions
  and dead `__gom_rebind_sql`, and deduplicates `schema_only` vs full entity
  trait emission (`-418` expanded lines and `-52` `::fmt::format` calls on
  `write_pipeline_contracts`; refs #1030, #677). Composite-key `INSERT` /
  `INSERT IF ABSENT` in multi-backend builds now render with the entity's
  declared backend dialect rather than falling back to SQLite
  `ON CONFLICT ... DO NOTHING`. It also gates PostgreSQL-only RLS and
  change-journal internals (~2,901 lines) behind
  `#[cfg(feature = "postgres")]` and SQL Server Unicode 3.2 identifier tables
  (439 lines) behind `#[cfg(feature = "mssql")]`, so single-backend builds skip
  ~3,340 lines of dead backend code (refs #1030). Without
  `feature = "postgres"`, offline
  `build_schema_target_rls_plan(DatabaseBackend::Postgres, Managed | PlanOnly, target)`
  returns only the base `build_rls_policy_plan` statements. Public Rust API,
  SemVer, and GraphQL SDL are unchanged.
  [Migration](../../MIGRATION.md#03150-static-sql-templates-schema-only-trait-deduplication-and-backend-gated-internals)

- **No action** — AI 0.210.0 (`AI_SCHEMA_MODULE_VERSION` remains `0.90.0`)
  replaces 45 crate-root `pub use <module>::*;` glob re-exports in
  `crates/graphql-orm-ai/src/lib.rs` with explicit visibility-preserving
  `pub use <module>::{...};` lists (80 → 35 crate-root globs) with zero public
  Rust API, GraphQL SDL, or persistence changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#02090-to-02100-explicit-crate-root-re-export-facade-slice-1)

### workspace-2026.12.07.5

Commit `df4eb8a556d1` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.07.5)

Packages (changed in bold): **`graphql-orm` 0.313.0**; **`graphql-orm-macros` 0.313.0**; `graphql-orm-operation-catalog` 0.21.0; `graphql-orm-storage` 0.33.0; `graphql-orm-backup` 0.39.0; `graphql-orm-ai-tool-profiles` 0.52.0; **`graphql-orm-ai` 0.209.0**; `graphql-orm-ai-harnesses` 0.4.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.31.0.

- **No action** — ORM/macros 0.313.0 (skipping `0.312.0`, reserved on
  `next/breaking`) hoists remaining per-entity repository write, search
  rebuild, changed-event queueing, and write-pipeline async state machines into
  `graphql_orm::__private::{repository_write, write_pipeline}`, cutting
  expanded Rust by `-3,966` lines (`-3.22%`) and `-393` async state machines
  (`-23.79%`) across the 12 entities in `write_pipeline_contracts` with zero
  public Rust API, SemVer, GraphQL SDL, authorization, policy, hook, CAS, or
  journal behavior changes. Generated creates now derive the new primary key
  after field-write authorization checks rather than before, keeping the
  inserted row and its readback consistent (refs #1030, #677).
  [Migration](../../MIGRATION.md#03130-hoist-remaining-repository-write-and-write-pipeline-async-state-machines)

- **No action** — AI 0.209.0 (`0.208.0` folded into this release; versions
  `0.205.0`–`0.207.0` are reserved on `next/breaking`;
  `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`) decomposes the internal
  `src/orm_runs.rs` (58-line root, 11 production and 4 test submodules) and
  `src/orm_session_retention.rs` (36-line root, 10 production and 6 test
  submodules) monoliths with explicit visibility-preserving re-exports and no
  public Rust API, GraphQL SDL, persistence, or behavioral changes (refs #506).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#02040-to-02090-internal-orm_runs-and-orm_session_retention-module-decompositions)

### workspace-2026.12.07.4

Commit `237e18b5a383` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.07.4)

Packages (changed in bold): **`graphql-orm` 0.311.0**; **`graphql-orm-macros` 0.311.0**; `graphql-orm-operation-catalog` 0.21.0; `graphql-orm-storage` 0.33.0; `graphql-orm-backup` 0.39.0; `graphql-orm-ai-tool-profiles` 0.52.0; `graphql-orm-ai` 0.204.0; `graphql-orm-ai-harnesses` 0.4.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.31.0.

- **No action** — ORM/macros 0.311.0 (`0.307.0`–`0.310.0` folded into this release) decomposes the internal
  `graphql::orm::authorized_pagination` (12 submodules) and `graphql::orm::core`
  (17 submodules) monoliths and the internal `graphql-orm-macros` `entity.rs`
  (16 submodules) and `operations.rs` (13 new submodules) monoliths with
  explicit visibility-preserving re-exports, refactoring
  `generate_entity_tokens` into internal collect/emit phase helpers and
  `generate_graphql_operations_unfiltered` into internal validator/emitter
  helpers (refs #1030). It also groups the remaining 15 unreferenced,
  parallel-safe SQLite integration tests into four themed harnesses (refs
  #771). Generated Rust code, GraphQL SDL, diagnostic order, the public Rust
  API, and SemVer are byte-identical.
  [Migration](../../MIGRATION.md#03110-decompose-authorized-pagination-core-entity-and-operations-modules-and-consolidate-sqlite-test-harnesses-slice-4)

### workspace-2026.12.07.3

Commit `607b2bd1284b` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.07.3)

Packages (changed in bold): **`graphql-orm` 0.306.0**; **`graphql-orm-macros` 0.306.0**; `graphql-orm-operation-catalog` 0.21.0; `graphql-orm-storage` 0.33.0; `graphql-orm-backup` 0.39.0; `graphql-orm-ai-tool-profiles` 0.52.0; `graphql-orm-ai` 0.204.0; `graphql-orm-ai-harnesses` 0.4.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.31.0.

- **No action** — ORM/macros 0.306.0 (skipping `0.304.0`, reserved on `next/breaking` for #1119; `0.301.0`, `0.302.0`, `0.303.0`, and `0.305.0` are folded into this release) allows exact SQLite
  `INTEGER -> REAL` live rebuild widening for non-primary-key,
  non-rowid-alias, non-generated columns when every widened integer row lies
  within `[-2^53, 2^53]` and round-trips exactly, while keeping plan-time
  classification `MigrationRisk::Destructive` and keeping lossy integers,
  primary keys, `REAL -> INTEGER`, non-integer stored values, generated
  columns, and unchanged columns fail-closed (fixes #1140). It finishes
  centralizing generated GraphQL writes in the runtime write pipeline by moving
  `dependent_deletes` single-row `update`, root `delete`, and
  cascade/`SET NULL` prepare-and-apply steps into
  `graphql_orm::__private::write_pipeline`, removing `Hook::dispatch` and
  token-stream re-parsing from `graphql-orm-macros`, and sealing
  `MutationContext::__run_generated_write_hook` as `pub(crate)` with all
  authorization, `transient_input`, `delete_expected_version`, hook ordering,
  rollback, journal, and SDL invariants unchanged (fixes #724, refs #677,
  #542). It also decomposes the internal `graphql::orm::migrations` module into
  backend-gated submodules and the internal `graphql::orm::query` monolith into
  a thin root plus 14 cohesive submodules with no public API, SemVer, SQL, or
  error changes (refs #1030), and groups 20 more SQLite integration tests into
  four harnesses with identical coverage (refs #771).
  [Migration](../../MIGRATION.md#03060-sqlite-harnesses-migrations-and-query-module-decomposition-exact-integer-to-real-sqlite-rebuilds-and-sealed-dependent-delete-write-pipeline)

### workspace-2026.12.07.2

Commit `4103129b06b7` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.07.2)

Packages (changed in bold): **`graphql-orm` 0.300.0**; **`graphql-orm-macros` 0.300.0**; `graphql-orm-operation-catalog` 0.21.0; `graphql-orm-storage` 0.33.0; `graphql-orm-backup` 0.39.0; `graphql-orm-ai-tool-profiles` 0.52.0; `graphql-orm-ai` 0.204.0; `graphql-orm-ai-harnesses` 0.4.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.31.0.

- **No action** — ORM/macros 0.300.0 (skipping `0.297.0`, reserved on
  `next/breaking`; `0.298.0` and `0.299.0` are folded into this release)
  improves `schema_roots!` ergonomics for large schemas (#1179): custom query,
  mutation, and subscription root lists are chunked in groups of 12 (with
  hierarchical grouping above 12 chunks) while keeping GraphQL SDL
  byte-identical, entity-level `queries = false` supports write-only/delivery
  entities with zero public GraphQL `Query` roots, and
  `generated_subscriptions: "all" | "none" | "allowlist" | "denylist"` with
  `generated_subscription_allowlist` / `generated_subscription_denylist`
  mirrors `generated_mutations`. It also centralizes generated GraphQL nested
  create execution in the doc-hidden runtime write pipeline
  (`graphql_orm::__private::write_pipeline::__run_generated_nested_create` and
  `__run_generated_nested_create_with_transient`), keeping all authorization,
  parent `transient_input`, hook ordering, bound-key, rollback, journal, and SDL
  invariants unchanged (refs #724, #677), and groups 21 additional SQLite-only
  integration tests into four harnesses with identical coverage and no public
  API or runtime changes (refs #771).
  [Migration](../../MIGRATION.md#03000-large-schema-schema_roots-ergonomics-chunked-custom-roots-write-only-entities-and-subscription-exposure)

### workspace-2026.12.07.1

Commit `dae423db0475` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.07.1)

Packages (changed in bold): **`graphql-orm` 0.296.0**; **`graphql-orm-macros` 0.296.0**; `graphql-orm-operation-catalog` 0.21.0; **`graphql-orm-storage` 0.33.0**; `graphql-orm-backup` 0.39.0; **`graphql-orm-ai-tool-profiles` 0.52.0**; `graphql-orm-ai` 0.204.0; `graphql-orm-ai-harnesses` 0.4.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.31.0.

- **No action** — ORM/macros 0.296.0 (skipping `0.293.0`–`0.295.0`, reserved on
  concurrent branches) extends entity-level `transient_input` `on = ...` to
  accept any non-empty subset of `create`, `update`, `delete`, and `upsert`
  (delivering the bounded, `secret`, `@transientInput` argument to
  `WriteInputTransform` and `Before`/`After` `MutationHook` callbacks) and adds
  opt-in `delete_expected_version = "required"` (mirroring
  `update_expected_version = "required"`) for atomic optimistic concurrency on
  generated single-row deletes (#1171). It also centralizes generated GraphQL
  `upsert` execution in the doc-hidden runtime write pipeline
  (`graphql_orm::__private::write_pipeline::__run_generated_upsert`), keeping
  all authorization, hook, principal-bound key, transient-input,
  `upsert_acknowledge`, rollback, journal, and SDL invariants unchanged while
  removing ~229 expanded Rust lines per upsert entity (refs #724, #677), and
  groups 15 SQLite-only integration tests into three harnesses
  (`sqlite_authorization_contracts`, `sqlite_federation_keys`, and
  `sqlite_write_exposure_contracts`) with identical coverage and no public API
  or runtime changes (refs #771). Existing entities without the new options are
  unchanged.
  [Migration](../../MIGRATION.md#02960-transient-input-on-create-update-delete-and-required-delete-expected-version)
- **No action** — Storage 0.33.0 batches concurrent local multipart receipt
  commits and directory syncs per upload while preserving strict crash-safety
  ordering, hashes single-part local multipart completions in one SHA-256 pass,
  and drops the unused `aws-sdk-s3/sigv4a` feature from the `s3` dependency
  graph (refs #1032).
  ([Migration](../../crates/graphql-orm-storage/MIGRATION.md#0320-to-0330-local-multipart-commit-batching-and-s3-sigv4a-trimming))
- **No action** — AI tool profiles 0.52.0 decomposes internal
  `src/query_plans.rs` into focused submodules under `src/query_plans/` and
  moves 45 black-box public-API tests into `tests/query_plans/` with no public
  API, schema, fingerprint, or behavioral changes (#1035).
  [Migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0520-internal-query_plans-module-decomposition-and-black-box-test-extraction)

### workspace-2026.12.06.4

Commit `7091e1bc5885` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.06.4)

Packages (changed in bold): **`graphql-orm` 0.292.0**; **`graphql-orm-macros` 0.292.0**; `graphql-orm-operation-catalog` 0.21.0; **`graphql-orm-storage` 0.32.0**; `graphql-orm-backup` 0.39.0; **`graphql-orm-ai-tool-profiles` 0.51.0**; **`graphql-orm-ai` 0.204.0**; `graphql-orm-ai-harnesses` 0.4.0; `graphql-orm-router-protocol` 0.7.0; **`graphql-orm-router` 0.31.0**.

- **No action** — ORM/macros 0.292.0 (skipping `0.291.0` reserved on
  `next/breaking`) makes `ORDER BY` column deduplication handle dotted/quoted
  column names and dialect-aware case rules across SQL Server, SQLite, and
  PostgreSQL, respawns the `Changed` subscription replay expiry reaper if a
  replay ring outlives a shut-down Tokio runtime, and drops the direct
  `Inflector` dependency from `graphql-orm-macros` with byte-identical GraphQL
  naming (refs #1030).
  ([Migration](../../MIGRATION.md#02920-dialect-aware-sort-deduplication-replay-reaper-recovery-and-inflector-removal))
- **No action** — AI 0.204.0 (`AI_SCHEMA_MODULE_VERSION` remains `0.90.0`;
  `0.203.0` is reserved on `next/breaking`) switches
  `OrmAiSessionRetentionService` chunked key deletes to single-statement bounded
  set deletes (`delete_keys_set_bounded`), adds a local defense-in-depth
  `record.session_id == session_id` check in `OrmAiApprovalService::approvals`,
  pins non-claimable run exclusion in `load_claim_candidates` tests, refreshes
  rustdoc notes for `LocalHarnessControlPlaneHost::resolve_harnesses` (`0.4.0+`),
  and consolidates 27 unreferenced AI integration test files into 3 module
  suites (#1035, #1127, #1128).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#02020-to-02040-set-based-retention-deletes-approval-session-guard-and-test-consolidation)
- **No action** — AI tool profiles 0.51.0 compiles replayable subscription
  capabilities without building and discarding intermediate query-mode plan
  schemas and documents the deterministic lazy-rebuild invariant on
  `argument_schema()` (#1035).
  [Migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0510-subscription-capability-compilation-and-argument-schema-invariant-docs)
- **No action** — Storage 0.32.0 (versions `0.30.0` and `0.31.0` reserved on
  `next/breaking`) restores `missing_docs = "warn"` under `[lints.rust]` across
  all storage targets and adds crate-level documentation to the example and
  integration test targets with no public API or runtime changes (#1028).
  ([Migration](../../crates/graphql-orm-storage/MIGRATION.md#0290-to-0320-restore-missing-docs-lint-coverage))
- **No action** — Router 0.31.0 (version `0.30.0` reserved on `next/breaking`)
  restores `missing_docs = "warn"` under `[lints.rust]` across all router
  targets and adds crate-level documentation to the CLI binary, example, and
  Unix smoke-test targets with no public API or runtime changes (#1028).
  ([Migration](../../crates/graphql-orm-router/MIGRATION.md#0290-to-0310-restore-missing-docs-lint-coverage))

### workspace-2026.12.06.3

Commit `6268b31902b4` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.06.3)

Packages (changed in bold): **`graphql-orm` 0.290.0**; **`graphql-orm-macros` 0.290.0**; `graphql-orm-operation-catalog` 0.21.0; `graphql-orm-storage` 0.29.0; `graphql-orm-backup` 0.39.0; `graphql-orm-ai-tool-profiles` 0.50.0; `graphql-orm-ai` 0.202.0; `graphql-orm-ai-harnesses` 0.4.0; `graphql-orm-router-protocol` 0.7.0; `graphql-orm-router` 0.29.0.

- **No action** — ORM/macros 0.290.0 adds SQLite live table rebuild support for
  legacy inline column-level `CHECK (...)` and `CONSTRAINT <name> CHECK (...)`
  constraints across `SetCheckConstraints` and `AlterColumn` migrations while
  preserving retained inline checks and keeping unmodeled, mismatched, or
  ambiguous constraints fail-closed, and hardens SQLite `CHECK` introspection
  tokenization for quoted names, bracket identifiers, and comments (#1155).
  ([Migration](../../MIGRATION.md#02900-sqlite-live-rebuild-support-for-inline-column-check-constraints))

### workspace-2026.12.06.2

Commit `6ad11216aa2a` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.06.2)

Packages (changed in bold): **`graphql-orm` 0.289.0**; **`graphql-orm-macros` 0.289.0**; `graphql-orm-operation-catalog` 0.21.0; `graphql-orm-storage` 0.29.0; `graphql-orm-backup` 0.39.0; **`graphql-orm-ai-tool-profiles` 0.50.0**; **`graphql-orm-ai` 0.202.0**; **`graphql-orm-ai-harnesses` 0.4.0**; `graphql-orm-router-protocol` 0.7.0; **`graphql-orm-router` 0.29.0**.

- **No action** — Router 0.29.0 hardens the shared WebSocket authority monitor
  lifecycle: respawning the monitor while existing receivers remain subscribed
  triggers an immediate broadcast so open sockets re-check recorded generations
  across abnormal monitor exits, and startup, `all_closed` idle shutdown, and
  drop-guard cleanup are serialized under a `std::sync::Mutex` (never held
  across `.await`) so concurrent subscribers cannot be stranded (#1141).
  [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0280-to-0290-shared-authority-monitor-respawn-and-shutdown-handover-hardening)
- **No action** — AI harnesses 0.4.0 (skipping `0.3.0` reserved on
  `next/breaking`) overrides `AiHarnessDiscoveryService::resolve_harnesses` on
  `LocalHarnessControlPlaneHost` to probe only the requested `instance_ids` so
  a failing probe on an unrelated configured harness no longer blocks consented
  external usage ingestion or targeted discovery, while preserving
  default-deny policy enforcement, deterministic ordering, deduplication, and
  fail-closed behavior for broken, disabled, denied, or unknown requested
  instances (#1137).
  [AI harnesses migration](../../crates/graphql-orm-ai-harnesses/MIGRATION.md#020-to-040-selective-harness-discovery-resolution)
- **No action** — AI 0.202.0 (`AI_SCHEMA_MODULE_VERSION` remains `0.90.0`;
  `0.201.0` is reserved on `next/breaking`) fixes two `SseDecoder` framing bugs
  (earliest-delimiter selection for mixed `\r\n\r\n`/`\n\n` chunks and per-event
  size enforcement on multi-event chunks) while replacing quadratic buffer
  shifting with cursor scanning, batches sequential retention deletes and N+1
  reads in `OrmAiSessionRetentionService`, combines claim-candidate queries and
  adds bounded jittered retry backoff in `OrmAiRunService`, and eliminates N+1
  policy/tool-call/run queries in `OrmAiApprovalService::approvals` (#1035).
  [Migration](../../crates/graphql-orm-ai/MIGRATION.md#02000-to-02020-sse-decoder-fixes-retention-batching-claim-backoff-and-batched-approval-listing)
- **No action** — AI tool profiles 0.50.0 (versions `0.35.0`–`0.49.0` are
  reserved on `next/breaking`) shares internal `PlanSchema` values via
  `Arc<Value>`, retains verbose query/mutation `argument_schema` trees lazily
  after compile-time validation and fingerprinting, releases the
  `variable_schema` mutex before validator compilation with bounded 128-entry
  LRU eviction, shares pre-initialization `AiCapabilityIndex` caches via
  `Arc<OnceLock<_>>` without duplicating per-root entries, and counts JSON
  entry/schema bytes with a zero-allocation `io::Write` sink (#1035).
  [Migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0500-plan-schema-sharing-lock-free-variable-schema-compilation-and-index-cache-sharing)
- **No action** — ORM/macros 0.289.0 deduplicates batched relation `ORDER BY`
  terms against grouping foreign-key columns while preserving bound sort values,
  fixes qualified and escaped sort/identifier parsing in `query`,
  `runtime_schema`, and macro reserved-table checks, explicitly clears retention
  context and rolls back poisoned `RetentionContext::commit_and_emit`
  transactions, removes dead generated async helpers from #1134, and adds
  internal runtime performance optimizations (`Arc<DatabaseInner<B>>`, single
  `checked_filter()` validation, on-demand `ChangedReplay` expiry reaper,
  unselected relation SQL skipping, borrowed column/sort rendering, and reduced
  hex/MSSQL commit allocations; refs #1030).
  ([Migration](../../MIGRATION.md#02890-batched-relation-ordering-sort-parsing-poisoned-retention-cleanup-and-runtime-performance))

### workspace-2026.12.06.1

Commit `5846cfea230f` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.06.1)

Packages (changed in bold): **`graphql-orm` 0.286.0**; **`graphql-orm-macros` 0.286.0**; `graphql-orm-operation-catalog` 0.21.0; **`graphql-orm-storage` 0.29.0**; `graphql-orm-backup` 0.39.0; `graphql-orm-ai-tool-profiles` 0.34.0; **`graphql-orm-ai` 0.200.0**; `graphql-orm-ai-harnesses` 0.2.0; **`graphql-orm-router-protocol` 0.7.0**; **`graphql-orm-router` 0.28.0**.

- **No action** — ORM/macros 0.286.0 fixes SQLite live table rebuilds matching
  legacy unquoted `CONSTRAINT` names against synthesized double-quoted rebuild
  DDL (#1143), supports SQLite `SetCompositeUniques` alongside `CreateIndex`,
  `DropIndex`, and additive `AddColumn` steps on the same table while failing
  closed on incompatible mixed steps (#1144), and adds `OpaqueIndexReplacements`
  plus `*_with_replacements` `SchemaManager` planning methods for scoped opt-in
  replacement of reviewed `(table_name, index_name)` opaque catalog indexes
  (keeping `PlanOptions` unchanged, default planning fail-closed, and
  allowlisted replacements `Destructive` requiring `allow_destructive`) (#1145).
  [Migration](../../MIGRATION.md#02860-sqlite-migration-rebuild-fixes-and-opt-in-opaque-index-replacement)
- **No action** — ORM/macros 0.285.0 hoists the remaining per-entity repository
  write state machines (`upsert`, `compare_and_swap`, append-only `insert`,
  composite-key writes, and bounded wrappers) into hardened doc-hidden runtime
  helpers, deduplicates internal bulk write loops, and extends shared
  `scalar_object` dispatch to entities with `federation_key` and
  `derived_scalar` fields without changing generated public APIs, SDL, or SQL.
  It also raises `RuntimeGraphqlLimits::default().max_depth` from `16` to `20`
  so standard `graphql@17` introspection queries (depth 17) succeed out of the
  box while preserving all other default limits and `restricted_by` clamping
  (hosts that want `16` can explicitly pass `max_depth: 16` or call
  `limit_depth(16)`) (#1138).
  [Migration](../../MIGRATION.md#02850-hoisted-repository-writes-and-default-runtime-graphql-max-depth-20)
- **No action** — Router 0.28.0 (skipping `0.27.0` reserved on `next/breaking`)
  removes per-request persisted-document `Mutex` and JWT `RwLock` contention
  via `ArcSwap`, single-pass JWS header validation, and precomputed
  `Validation`; replaces per-connection 500 ms WebSocket authority polling with
  a shared gateway-wide monitor and optional
  `AuthenticationProvider::wait_for_authority_change` push hook; adds `O(1)`
  WebSocket operation lookup and scales the bounded per-connection bridge queue
  with `broadcastCapacity.clamp(32, 4096)`; deduplicates Federation SDL parses,
  moves candidate snapshot builds to `spawn_blocking`, fetches subgraph
  refreshes concurrently, avoids redundant variable/URL/policy work on request
  hot paths, raises byte-route `STREAM_BUFFER_CHUNKS` to 8, adds
  `PreparedRouter::run_until_shutdown_with_listener`, moves public-API wire
  tests to `tests/wire_integration/`, and drops the redundant direct `ntex`
  dev-dependency.
  [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0260-to-0280-hot-path-performance-and-wire-test-separation)
- **No action** — Router protocol 0.7.0 streams protocol JSON fingerprinting
  directly into SHA-256, eliminates redundant authorization-fingerprint passes
  and deep descriptor/extension clones during building and validation, and
  removes temporary `String` allocations in GraphQL-name and scope-template
  validation. Wire format, fingerprints, and public APIs are unchanged.
  [Router protocol migration](../../crates/graphql-orm-router-protocol/MIGRATION.md#060-to-070-streaming-fingerprinting-and-zero-clone-descriptor-builds)
- **Action needed** for hosts whose SQLite/PostgreSQL `AiScope` components can
  exceed 450 UTF-16 units per component or 768 combined units (no schema
  migration; `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`; `0.197.0`–`0.199.0`
  reserved on `next/breaking`). AI 0.200.0 tightens shared `AiScope` UTF-16
  bounds (`450` units/component, `1_536` combined UTF-16 bytes) — including
  egress (`orm_egress.rs`) and tool-call contexts (`orm_tools.rs`), which drop
  from 1,024-byte `scope.id` to 450 UTF-16 units and now validate `tenant_id` —
  so scopes fit MSSQL's 1,700-byte nonclustered index key limit while existing
  over-bound SQLite/PostgreSQL rows stay readable through retention/export but
  fail later writes, sends, or budget reservations with `AiError::InvalidInput`
  (#1124); adds `OrmAiSessionService::with_clock` (#1126); makes external usage
  ingestion atomic on mid-batch conflict, retries concurrent duplicates on
  `ConstraintViolation`, adds `AiHarnessDiscoveryService::resolve_harnesses`
  (filtering isolates unrelated invalid/duplicate *entries*, while hosts whose
  `list_harnesses` fails as a whole must override `resolve_harnesses`; the
  bundled `LocalHarnessControlPlaneHost` override is tracked as `#1137`), adds
  `AiUsageDetailView::default`/`new`, and clarifies scan/index/tzdb/TOCTOU docs
  (#1127); and removes the 8-per-pass waiter failure-rotation cap while adding
  a true 60-second warning rate limit and best-effort, per-service-instance
  mid-episode failure-kind auditing (in-memory cap 1,024 waiters, at most one
  audit per distinct kind per episode; not re-audited across processes,
  restarts, or after eviction) (#1128).
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01960-to-02000-scope-key-bounds-injectable-session-clock-and-usagewaiter-follow-ups)
- **No action** — Storage 0.29.0 pipelines up to four non-overlapping SMB2
  WRITE requests per upload (bounded by `max_transfer_concurrency`, recovering
  the shared connection on mid-pipeline cancellation or retryable drain
  errors), removes an extra buffer copy in `LocalStorageBackend::get_object`,
  and decomposes `src/smb.rs` into private submodules (#1032).
  [Storage migration](../../crates/graphql-orm-storage/MIGRATION.md#0280-to-0290-smb-write-pipelining)
- **No action** — AI 0.196.0 changes tests only: the session triage tests no
  longer fail intermittently on a wall-clock second boundary. No library,
  API, SDL or schema changes.
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01950-to-01960-session-triage-test-clock)
- **Action needed** to apply strictly additive `AiSchemaModule` `0.90.0` across
  SQLite, PostgreSQL, and MSSQL (zero `AlterColumn` or destructive steps; no
  data migration needed; `AiUsageView` is unchanged). AI 0.195.0 adds 5-channel
  disjoint token sub-channels (`cache_write_input_tokens`,
  `reasoning_output_tokens`), harness/instance attribution and automatic
  `cache_savings_microunits` (`AiUsageRecordingDetails`,
  `AiBudgetService::reconcile_with_usage_details`,
  `AiPricingPolicyView::estimate_cost_breakdown`), bounded IANA-timezone usage
  rollups via bundled `jiff`/`jiff-tzdb` and 5-channel detail queries
  (`AiUsageRollupService`, `OrmAiUsageRollupService`, composable
  `AiUsageRollupQueryRoot` exposing `aiUsageRollup` and `aiUsageDetails` under
  `AiUsageAccessPolicy` with `OwnPrincipal` subject redaction and exact
  `distinct_session_count`), and server-verified consent-gated, scope-isolated
  external usage ingestion (`AiExternalUsageIngestionService` /
  `OrmAiExternalUsageIngestionService` backed by `AiHarnessDiscoveryService` on
  `graphql_orm_ai_external_usage_entries`) (#1055). Refresh `Cargo.lock` for
  the direct `jiff`/`jiff-tzdb` dependency.
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01940-to-01950-usage-sub-channels-iana-rollups-and-external-ingestion)
- **No action** — AI 0.194.0 isolates per-candidate subscription-wait
  quarantine and claiming in `OrmAiSubscriptionWaitService::claim_next` into
  separate state-machine transactions, orders all waiting/expired-claimed
  candidates on a unified `(updated_at, row_version, id)` key with
  overdue-timeout priority so rotated waiters and timeouts cannot be starved,
  and records redacted durable audit events once per failure episode
  (`ai.subscription_wait.claim_quarantine_failed` /
  `ai.subscription_wait.claim_candidate_failed`, plus
  `ai.subscription_wait.claim_quarantined` on quarantine) across SQLite,
  PostgreSQL, and MSSQL (#1108; `AI_SCHEMA_MODULE_VERSION` remains `0.88.0`).
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01900-to-01940-subscription-wait-quarantine-isolation)
- **No action** — ORM/macros 0.282.0 changes no behaviour: it adds
  `search_relation` primary-key policy-cache coverage for Uuid, Bool, Bytes and
  composite target keys and corrects the notes on that cache.
  [Migration](../../MIGRATION.md#02820-search-relation-primary-key-cache-coverage)

### workspace-2026.12.05.2

Commit `11a85b9f31cf` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.05.2)

Packages (changed in bold): **`graphql-orm` 0.281.0**; **`graphql-orm-macros` 0.281.0**; `graphql-orm-operation-catalog` 0.21.0; **`graphql-orm-storage` 0.28.0**; `graphql-orm-backup` 0.39.0; `graphql-orm-ai-tool-profiles` 0.34.0; **`graphql-orm-ai` 0.190.0**; **`graphql-orm-ai-harnesses` 0.2.0**; `graphql-orm-router-protocol` 0.6.0; `graphql-orm-router` 0.26.0.

- **No action** — Storage 0.28.0 adds regression tests for the S3 multipart
  buffer budget and fresh-resolution CI builds of the optional providers, with
  no API or runtime change.
  [Storage migration](../../crates/graphql-orm-storage/MIGRATION.md#0250-to-0280-provider-regression-coverage)
- **No action** — ORM/macros 0.281.0 optimizes batched `search_relation`
  field-policy checks by running per-key rechecks only on chunks that contain a
  denied target row and caching batch field-policy decisions per chunk by
  target primary key.
  [Migration](../../MIGRATION.md#02810-batched-search-relation-recheck-and-primary-key-policy-cache)
- **No action** — AI harnesses 0.2.0 parses the real `$GROK_HOME/auth.json`
  `"<issuer>::<uuid>"` entry shape (requiring a non-empty `key` or
  `refresh_token` and surfacing a sanitized `email` label), derives Codex
  reasoning-token inclusion from each event's `total_tokens` rather than
  guessing `last_usage_includes_reasoning = false`, opens `transcript_root`
  with `O_DIRECTORY | O_NOFOLLOW` and Linux `/proc/self/fd` canonicalization,
  passes an explicit minimal `PATH` to `Mise` updaters, and documents that
  native updaters update the service user's default install.
  [AI harnesses migration](../../crates/graphql-orm-ai-harnesses/MIGRATION.md#010-to-020-grok-auth-shape-reasoning-accounting-and-scanner-hardening)
- **Action needed** to apply additive `AiSchemaModule` `0.88.0` (no data
  migration needed). AI 0.190.0 adds per-principal session triage
  (`settle`/`unsettle` with `PendingTurnEnd` deferred settling and automatic
  unsettle on failures, cancellations, recovery/quarantine paths, pending
  approvals, or new user messages/retries; deterministic pinning with
  `~`-prefixed default chronological keys; timed snooze with inbox wakeups;
  bounded triage-table-backed `AiSessionTriagePage` listing with `hasMore` and
  `scanTruncated`; and no-oracle `aiSessionsTriage` batch omission) plus
  lightweight per-principal visit/unread tracking via `AiSessionTriageService` /
  `OrmAiSessionTriageService`, additive tables
  `graphql_orm_ai_session_triage` and `graphql_orm_ai_session_visits`, and
  optional GraphQL fields on `AiQueryRoot`/`AiMutationRoot` (#1057).
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01890-to-01900-session-triage-and-visit-tracking)
- **Action needed** — ORM and macros 0.280.0 redact every
  `#[graphql_orm(sensitive)]` primary-key and non-key field value in the
  hook-facing `event.changes`, `event.id`, and `EntityState::as_json()` across
  all mutation kinds for both GraphQL-generated and repository-only entities
  while keeping typed `event.before::<T>()` / `event.after::<T>()` unredacted
  for GraphQL entities and keeping real primary keys in the SQLite change
  journal (#1101), and harden doc-hidden `graphql_orm::__private` helper
  functions with a closed per-backend `RowLockMode`, explicit generated-code
  call marker (`GeneratedCallToken`), and reduced visibility with no free-form
  SQL fragment arguments (#1100). Hosts whose `MutationHook` reads raw
  sensitive values from `event.id`, `event.changes`, or `as_json()` must update
  those hooks.
  [Migration](../../MIGRATION.md#02800-sensitive-mutation-hook-change-redaction-and-hardened-internal-write-helpers)
- **No action** — Storage 0.28.0 adds regression tests for the S3 multipart
  buffer budget and fresh-resolution CI builds of the optional providers, with
  no API or runtime change.
  [Storage migration](../../crates/graphql-orm-storage/MIGRATION.md#0250-to-0280-provider-regression-coverage)

### workspace-2026.12.05.1

Commit `5af71672e853` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.05.1)

Packages (changed in bold): **`graphql-orm` 0.278.0**; **`graphql-orm-macros` 0.278.0**; **`graphql-orm-operation-catalog` 0.21.0**; `graphql-orm-storage` 0.25.0; **`graphql-orm-backup` 0.39.0**; `graphql-orm-ai-tool-profiles` 0.34.0; **`graphql-orm-ai` 0.189.0**; **`graphql-orm-ai-harnesses` 0.1.0**; **`graphql-orm-router-protocol` 0.6.0**; **`graphql-orm-router` 0.26.0**.

- **No action** — AI 0.189.0 forwards
  `FieldPolicy::is_read_field_row_independent` through `CustodyFieldPolicy` so a
  host's row-independence opt-in survives the custody database handle.
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01850-to-01890-custody-field-policy-row-independence-forwarding)
- **Action needed** — ORM/macros 0.278.0 rechecks authority on idle runtime live
  streams, rechecks `where`-filter field policies on derived `Changed`
  subscription authority ticks, validates static `search(language = ...)`
  identifiers at compile time, binds PostgreSQL search language as a
  `regconfig` parameter and escapes backslashes (and unsafe dollar-quote
  delimiters) in PostgreSQL RLS, journal, and migration DDL string literals,
  excludes hidden or output-restricted fields (`skip`, `skip_output`, `visible`,
  `guard`, `inaccessible`, `flatten`) on externally owned `SimpleObject` /
  `schema_only` entities from `searchable` and `search_json` declarations,
  enforces per-row field policies on local and batched observed
  `search_relation` full-text search hits (returning `PAGE_LIMIT_EXCEEDED` on
  field-policy scan budget exhaustion, honouring
  `PaginationConfig::max_scanned_rows: None`, re-checking remaining keys per
  key with the database's own equality whenever a batched chunk has a denied or
  unmatched target row, and failing closed with
  `AUTHORIZATION_MISCONFIGURED` for hand-written `SearchableEntity` /
  `schema_only` relation sources), and adds
  `FieldPolicy::is_read_field_row_independent` to opt row-independent policies
  back into the single-query native search fast path.
  [ORM migration](../../MIGRATION.md#02780-live-subscription-rechecks-and-search-field-policies)
- **Action needed** — AI 0.187.0 rejects Unicode line and paragraph
  separators in local harness paths, arguments, and executable versions,
  reviewed updater paths and arguments, and display-only manual update
  commands (#1064). Update configuration containing either separator.
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01870-harness-configuration-characters)
- **No action** for existing runtime callers. ORM and macros 0.276.0 add locked
  point reads and existence checks on the active mutation transaction.
  [Migration](../../MIGRATION.md#02760-transactional-runtime-point-reads)
- **No action** — ORM/macros 0.275.0 reduces per-entity macro expansion size and `rustc` compile memory by hoisting single-key repository writes, bulk GraphQL mutations, and field-write policy checks into shared runtime helpers, hand-emitting generated input/enum/wrapper GraphQL types, removing dead private scalar getters, and collapsing no-op filter/order traversals with unchanged public APIs, SDL, catalogues, and SQL (#677, #1030). The generated private per-field `async fn` getters of plain entities are no longer emitted, so host code in the entity's own module that called one must read the field directly (before: `record.count(ctx).await?`; after: `record.count.clone()`), which does not run the field read check that the getter ran. [Migration](../../MIGRATION.md#02750-reduced-per-entity-macro-expansion-and-shared-repository-write-runtime)
- **No action** for untampered repositories — Backup 0.39.0 fixes opt-in
  authenticated object-size limits
  (`ManifestAuthenticator::with_object_size_limits_for_key`) so verification,
  restore (preflight and sink reads), and compaction pass object streams through
  after the up-front size-hint check rather than truncating at `size_bytes`,
  rejecting trailing bytes beyond the recorded size before hashing or forwarding
  to a sink and recording true verified sizes in compacted manifests (#1103).
  [Backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0380-to-0390-reject-trailing-bytes-beyond-authenticated-object-sizes)
- **No action** for existing hosts — AI harnesses 0.1.0 introduces the opt-in
  `graphql-orm-ai-harnesses` companion crate (`graphql-orm-ai-harnesses ->
  graphql-orm-ai`) with local-CLI discovery, verified update advisories and
  fixed-argv native/mise updaters, read-only account fingerprinting,
  `LocalHarnessControlPlaneHost`, and the deferred opt-in `local-transcript-scan`
  Cargo feature (#1056).
  [AI harnesses migration](../../crates/graphql-orm-ai-harnesses/MIGRATION.md#010-initial-release)
- **No action** — Router 0.26.0 adds an operation-scoped Hive subscription loss
  hook (attributing client WebSocket broadcast lag and HTTP SSE / multipart
  subgraph drops to the affected operation while leaving unrelated subscribers'
  WebSockets open; `subscribe` handoffs on one socket are serialized until bound
  and unbound subscriptions on the supported private-bridge path are refused
  fail-closed with `503` / `SUBSCRIPTION_CONTINUITY_LOST`) and bounded
  descriptor/extension payload byte limits (`maxDescriptorBytes` and
  `maxExtensionPayloadBytes`, defaults 2 MiB / 1 MiB, ceiling 16 MiB).
  [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0250-to-0260-operation-scoped-subscription-loss-and-bounded-descriptor-limits)
- **No action** — Router protocol 0.6.0 exports
  `DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES` (1 MiB) and
  `MAX_CONFIGURABLE_EXTENSION_PAYLOAD_BYTES` (16 MiB) and adds bounded
  configurable extension payload validation helpers while preserving the 1 MiB
  default and protocol wire major 1.
  [Router protocol migration](../../crates/graphql-orm-router-protocol/MIGRATION.md#050-to-060-bounded-configurable-extension-payload-limits)
- **Action needed** for hosts that decode `graphql-orm.semantic-catalog`
  extensions from producers emitting `compact-v1` payloads — upgrade semantic
  catalogue readers to `graphql-orm-operation-catalog` 0.21.0+ before enabling
  compact emission (older semantic readers reject the compact layout under
  extension version 3). **No action** for inline-only hosts whose catalogues
  stay within 1 MiB. Operation catalog 0.21.0 (with ORM/macros 0.274.0 scale
  coverage) adds a deduplicated, memory-bounded `compact-v1` semantic extension
  encoding so 200+ entity schemas fit comfortably under the default 1 MiB
  extension cap while keeping legacy inline v3 JSON below 1 MiB.
  [Migration](../../MIGRATION.md#operation-catalog-0210-compact-semantic-extension-encoding)

### workspace-2026.12.04.2

Commit `04f3de3f7591` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.04.2)

Packages (changed in bold): **`graphql-orm` 0.273.0**; **`graphql-orm-macros` 0.273.0**; `graphql-orm-operation-catalog` 0.20.0; **`graphql-orm-storage` 0.25.0**; **`graphql-orm-backup` 0.38.0**; `graphql-orm-ai-tool-profiles` 0.34.0; **`graphql-orm-ai` 0.185.0**; **`graphql-orm-router-protocol` 0.5.0**; **`graphql-orm-router` 0.25.0**.

- **Action needed** for custom non-reentrant `RestoreObjectSink`
  implementations (or buffered-default sinks needing a single-object memory
  ceiling). Backup 0.38.0 runs `restore_objects` sink calls concurrently
  (default 8); override `RestoreObjectSink::max_concurrency` to `1` or pass
  `RestoreObjectsConfig::default().with_object_concurrency(1)` to
  `restore_objects_with_config` for sequential writes (#1033).
  [Backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0370-to-0380-streaming-payload-codecs-deduplicated-reads-and-dependency-cleanup)
- **No action** for all other hosts — Backup 0.38.0 eliminates redundant object
  dedup, verify, restore, compaction, and prune repository I/O while keeping
  pre-write chain and unique-object validation by default (adding opt-in
  `RestoreObjectVerification::SkipObjects` via `restore_snapshot_with_config`);
  streams single-pass JSONL + zstd encode/decode off Tokio async worker threads
  while checking stage limits before writing; runs prune deletions with bounded
  concurrency and lock-safe draining; switches
  `OrmBackupAdapter::restore_target_is_empty` to `SELECT 1 ... LIMIT 1`; and
  trims `futures`/`secrecy` dependencies (#1033).
  [Backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0370-to-0380-streaming-payload-codecs-deduplicated-reads-and-dependency-cleanup)
- **Action needed** for post-image policies that read uncommitted state, and
  for graceful shutdown. ORM and macros 0.273.0 add a caller-scoped,
  transaction-bound reader for those checks. They preserve queued write
  dispatch across request cancellation, with bounded detached work that
  `Database::drain_detached_writes` waits for. They also correct batched SQL
  Server temporal relations. [Migration](../../MIGRATION.md#02730-generated-write-dispatch-and-transaction-bound-policies)
- **Action needed** for hosts serving authorized scans. ORM/macros 0.272.0 binds authorized scan cursors (`goms2`) in AEAD associated data to ORM identity and grant types (`AuthSubject`, `DbAuthContext`, `SystemAccess`), optional host bindings (`ScanCursorBinding` / `AuthorizedScanConfig::with_binding_fn`), and query context; fails closed (`AUTHORIZATION_MISCONFIGURED`) on GraphQL scans with no ORM identity or host binding; enforces a 1-hour default cursor TTL and 8 KiB default cursor cap (`with_max_cursor_bytes`); adds key-ID rotation (`AuthorizedScanConfig::with_keys`); and invalidates pre-upgrade `goms1` cursors (`CURSOR_INVALID`, including both directions during rolling deploys). [ORM migration](../../MIGRATION.md#02720-bind-authorized-scan-cursors-to-the-caller-and-add-expiry)
- **No action** for existing data and SMB cursors. Storage 0.25.0 reduces SMB write requests and resumes paged listing from the last key. It also improves local and S3 streaming. [Storage migration](../../crates/graphql-orm-storage/MIGRATION.md#0240-to-0250-provider-io-and-paging)
- **Action needed** for SSE-KMS hosts whose credentials lack KMS permissions for checksum-enabled `HeadObject`. Grant the provider's required permissions before retrying completed multipart uploads. [Storage migration](../../crates/graphql-orm-storage/MIGRATION.md#0240-to-0250-provider-io-and-paging)
- **Action needed** for memory-constrained S3 hosts. Automatic multipart writes budget 32 MiB per upload for queued and assembling parts. Larger parts run alone and can reach 64 MiB, plus caller stream frames and HTTP client overhead. Adjust overlap with `S3StorageBackend::with_multipart_buffer_budget`. [Storage migration](../../crates/graphql-orm-storage/MIGRATION.md#0240-to-0250-provider-io-and-paging)
- **Action needed** — AI 0.185.0 enforces per-instance
  `AiHarnessControlPlaneAccessPolicy` filtering on `aiHarnesses`,
  `aiHarnessQuotas`, and `aiHarnessPooledQuota` (pooling only over permitted
  instances), adds deterministic `statusMessage` sign-in-material validation,
  and warns hosts not to enable `async_graphql::extensions::OpenTelemetry`
  without scrubbing `graphql.variables` and `graphql.source` on
  credential-bearing schemas.
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01820-to-01850-ai-harness-list-policy-filtering-and-secret-channel-docs)
- **No action** — ORM/macros 0.270.0 initializes runtime node versions on
  Create without a schema default (#1071).
  [Migration](../../MIGRATION.md#02700-runtime-create-without-a-version-default)
- **Action needed** — ORM/macros 0.269.0 preserves opaque index metadata
  during schema diffing and reports conflicting declarations during
  migration planning (#880). [Migration](../../MIGRATION.md#02690-opaque-catalog-indexes)
- **No action** — ORM/macros 0.269.0 accepts quoted portable PostgreSQL
  identifiers in static runtime schema conversion (#1038).
  [Migration](../../MIGRATION.md#02690-quoted-postgresql-identifiers)
- **Action needed** — AI 0.184.0 reports conflicts during ORM planning if a
  host covering or opaque filtered index shares the legacy approval lookup
  index name. The plain legacy index uses the existing upgrade flow.
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01840-legacy-approval-lookup-index-planning)
- **No action** — ORM/macros 0.268.0 adds the opt-in
  `internal_key(from, to, side = "source" | "target" | "both")` relation option
  for asymmetric server-side join pairs where one side stays off public
  projections and client relation coordinates while the other side or target
  repository writes keep their existing admitted surface (#1018).
  [Migration](../../MIGRATION.md#02680-asymmetric-internal-relation-keys)
- **No action** — AI 0.183.0 adds the opt-in `AiProviderDnsResolver` hook
  (`with_dns_resolver`) across all built-in HTTP provider adapters and OpenAI
  HTTP deletion services so hosts can validate and pin resolved socket
  addresses at connect time (#1072), and sets a static client-level
  `connect_timeout` of `min(timeout, 60s)` on shared HTTP provider clients
  while keeping connection pooling (Refs #1064).
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01820-to-01830-http-provider-dns-pinning-and-connect-timeout)
- **No action** — AI 0.182.0 adds Phase 1 of the provider-neutral AI harness
  control plane: opt-in discovery, model catalog, maintenance, account and quota
  service traits, and composable `AiHarnessQueryRoot` /
  `AiHarnessMutationRoot` that fail closed without a host
  `AiHarnessControlPlaneAccessPolicy`, with no persistence or
  `AI_SCHEMA_MODULE_VERSION` change (#1054).
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01810-to-01820-ai-harness-control-plane-phase-1)
- **Action needed** for keys that depend on Windows filename aliases. Storage 0.24.0 refuses them and skips nonportable entries during local listing and multipart cleanup. [Storage migration](../../crates/graphql-orm-storage/MIGRATION.md#0230-to-0240-portable-windows-local-keys)
- **No action** for existing manifests. Backup 0.37.0 adds opt-in read ceilings for authenticated format-3 manifests. Hosts can designate their current key for library-written manifests with measured sizes. [Backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0360-to-0370-authenticated-object-read-ceilings-and-index-limits)
- **No action** for deduplication. Backup 0.37.0 bounds dedupe comparison reads by the confirmed source size. [Backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0360-to-0370-authenticated-object-read-ceilings-and-index-limits)
- **Action needed** to share a repository object limit with the separate ORM index. Backup 0.37.0 documents how to configure that backfill limit. [Backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0360-to-0370-authenticated-object-read-ceilings-and-index-limits)
- **Action needed** — Router 0.25.0 extends the shared request-header deny-list
  for `RouterConfig::forward_header` (`forwardedHeaders`) and byte-route
  `forward_request_header` (`forwardRequestHeaders`) with additional proxy-set
  identity, client-certificate/mTLS, and forwarding headers (including
  `x-arr-clientcert`, `x-ssl-cert`, `x-client-certificate`,
  `teleport-jwt-assertion`, `x-serverless-authorization`,
  `x-endpoint-api-userinfo`, `x-apigateway-api-userinfo`, `x-userinfo`,
  `x-id-token`, `x-access-token`, `gap-auth`, `tailscale-*`, `impersonate-*`,
  `x-vouch-*`, `shib-*`, and `cf-client-cert-*`); shuts down the underlying
  WebSocket transport after a 1 s close-handshake grace period following any
  server-initiated `Close` frame; pins subgraph `execution_targets` inside each
  immutable `ActiveRouterGraph`; bounds retained dynamic registration
  `admission_attempts` status history to 256 entries (evicting the oldest
  `Rejected` status rows first when more than 256 trusted subgraphs are
  configured); and decouples JWKS key refreshes from role-scope catalogue
  refreshes under `auth-agql` (#1044, #1034).
  [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0240-to-0250-websocket-transport-close-header-deny-list-and-reliability-fixes)
- **No action** — Router protocol 0.5.0 enforces a 124-level JSON nesting depth
  cap (`serde_json`'s 127-level document limit minus the 3 wrapping container
  levels of `SubgraphDescriptor`'s `extensions[].payload`) and a
  zero-allocation streaming 1 MiB byte-size check during `DescriptorExtension`
  validation, and canonicalizes extension JSON values iteratively without
  call-stack recursion (#1034).
  [Router protocol migration](../../crates/graphql-orm-router-protocol/MIGRATION.md#040-to-050-bounded-extension-validation-and-iterative-canonicalization)
- **No action** — ORM/macros 0.265.0 adds opt-in `#[graphql_orm(derived_scalar(...))]`
  read-only server-derived scalars with generated `where` filters, `orderBy`,
  keyset cursor clock binding, and `gomp2` clock-pinned authorized pages (#1026).
  [Migration](../../MIGRATION.md#02650-server-derived-scalar-filters-and-keyset-ordering)

### workspace-2026.12.04.1

Commit `4844f8a93b02` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.04.1)

Packages (changed in bold): **`graphql-orm` 0.264.0**; **`graphql-orm-macros` 0.264.0**; **`graphql-orm-operation-catalog` 0.20.0**; **`graphql-orm-storage` 0.23.0**; **`graphql-orm-backup` 0.36.0**; **`graphql-orm-ai-tool-profiles` 0.34.0**; **`graphql-orm-ai` 0.181.0**; `graphql-orm-router-protocol` 0.4.0; **`graphql-orm-router` 0.24.0**.

- **Action needed** — Storage 0.23.0 hardens local multipart receipts, upload locks, `abort_multipart` key binding, and `sweep_temp_files` root opens; makes normal SMB `BlobStore` operations refuse reparse points and skip them in listings; percent-encodes S3 `copy_blob` `x-amz-copy-source` segments, configures default S3 timeouts, zeroizes the backend's retained secret key on drop, and refuses plaintext `http://` S3 endpoints without explicit `S3StorageBackend::with_allow_insecure_http(true)` opt-in. [Storage migration](../../crates/graphql-orm-storage/MIGRATION.md#0220-to-0230-local-multipart-smb-reparse-point-and-s3-hardening)
- **Action needed** — Backup 0.36.0 bounds table and change-log payload verification with `BackupCapacityLimits::buffered_bytes`, enforces per-chunk object-size limits when hashing deduplicated backup sources and ORM metadata backfills, bounds existing live-store reads in `BlobStoreRestoreObjectSink`, and reports only `BackupValue` variant type names in ORM object-index errors. [Backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0350-to-0360-bounded-verification-and-restore-reads)
- **No action** — ORM/macros 0.264.0 runs standalone generated GraphQL creates
  through the shared runtime write pipeline (#724).
  [Migration](../../MIGRATION.md#02640-standalone-graphql-creates)
- **Action needed** — AI tool profiles 0.34.0 validates `AiDisclosureSchema`
  shape invariants and recomputes its canonical SHA-256 fingerprint on
  deserialization, evaluation, profile compilation, and manifest validation,
  and inspects `@transientInput` on `InputObject` fields.
  [Tool profiles migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0340-disclosure-schema-and-transient-input-hardening)
- **Action needed** — AI 0.181.0 validates `AiDisclosureSchema` integrity at
  tool registration and execution, marks Anthropic `x-api-key` headers
  sensitive and rejects empty/whitespace provider secrets, enforces
  entity-reference `write_deadline` freshness across all built-in HTTP
  providers, and rejects control and Unicode format characters in local-harness
  paths, fixed arguments, and executable versions.
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01800-to-01810-disclosure-provider-and-harness-hardening)
- **No action** — Operation catalog 0.20.0 makes RFC 8785 canonicalization,
  legacy canonical JSON hashing, and `parse_graphql_type` iterative with a
  safe-integer RFC 8785 fast path, rejects malformed repeated `!` markers,
  indexes `validate_against` semantic lookups with first-match preservation,
  and reduces fingerprint buffer allocations (#1031).
  [Operation catalog migration](../../MIGRATION.md#operation-catalog-0200-canonical-hashing-and-type-parsing)
- **Action needed** — Router 0.24.0 rejects duplicate `Authorization` headers
  across GraphQL, admin, byte-route, and WebSocket upgrade endpoints; applies
  the identity, internal-router, transport, and underscore header deny-list to
  `forward_header` (`forwardedHeaders`); blocks `Content-Security-Policy`
  overrides on byte routes; scans introspection selections iteratively; uses
  per-runtime unforgeable error-masking markers; enforces WebSocket frame
  limits in the codec, adds an idle/ping watchdog (`4408`), and closes sockets
  with `4401` on credential/key revocation or stale verification key caches
  (returning `401` instead of `503` for invalidated operation credentials);
  propagates interface type-level directives to implementing-type fields,
  inline fragments, and abstract-type selections; and fails closed when an
  administrative listener's public or admin provider reports no accepted
  audiences (adding `AgqlAuthenticationProvider::with_accepted_audiences` and
  `AdminConfig::allow_unverified_audience_separation` /
  `admin.allowUnverifiedAudienceSeparation`).
  [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0230-to-0240-request-websocket-and-directive-hardening)
- **No action** — ORM/macros 0.263.0, AI 0.180.0 and storage 0.22.0 preserve
  existing error types under Rust 1.99 Clippy (#980). AI 0.180.0, storage 0.22.0
  and backup 0.35.0 exclude repository agent tooling from Cargo packages (#545).
  [ORM migration](../../MIGRATION.md#02630-rust-199-clippy-compatibility),
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01790-to-01800-rust-199-clippy-and-package-contents),
  [storage migration](../../crates/graphql-orm-storage/MIGRATION.md#0210-to-0220-rust-199-clippy-and-package-contents),
  [backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0340-to-0350-cargo-package-contents).
- **No action** — ORM/macros 0.262.0 fixes runtime schema conversion for
  portable SQL Server entities.
  [Migration](../../MIGRATION.md#02620-sql-server-runtime-schema-conversion)

### workspace-2026.12.03.1

Commit `949547ca296b` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.03.1)

Packages (changed in bold): **`graphql-orm` 0.261.0**; **`graphql-orm-macros` 0.261.0**; `graphql-orm-operation-catalog` 0.19.0; `graphql-orm-storage` 0.21.0; **`graphql-orm-backup` 0.34.0**; `graphql-orm-ai-tool-profiles` 0.33.0; **`graphql-orm-ai` 0.179.0**; `graphql-orm-router-protocol` 0.4.0; `graphql-orm-router` 0.23.0.

- **No action** — ORM/macros 0.261.0 documents the runtime database and backend
  APIs and requires documentation for exported macros. Backup 0.34.0 requires
  documentation for its public API, including the optional ORM adapters (#545).
  [ORM migration](../../MIGRATION.md#02610-public-api-documentation) ·
  [Backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0330-to-0340-public-api-documentation-lint)

- **No action** — ORM/macros 0.261.0 groups migration apply and history
  tests and SQL Server federation tests (#771), and synchronizes selected
  integration tests on observable events (#545).
  [Migration](../../MIGRATION.md#02610-integration-test-harnesses)

- **No action** — ORM/macros 0.261.0 qualifies generated standard-library and
  Serde paths (#542).
  [Migration](../../MIGRATION.md#02610-generated-code-hygiene)
- **No action** — ORM/macros 0.261.0 points declaration diagnostics at
  offending literals (#542).
  [Migration](../../MIGRATION.md#02610-generated-code-hygiene)
- **No action** — ORM/macros 0.261.0 returns a sanitized `INTERNAL_ERROR`
  when a generated resolver's database registration is missing (#542).
  [Migration](../../MIGRATION.md#02610-generated-code-hygiene)

- **No action** — AI 0.179.0 lists the provider activity exports explicitly
  and moves four public API tests into the integration suite (#506).
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01780-to-01790-provider-activity-exports)

- **No action** — ORM/macros 0.260.0 groups the SQLite generated root
  description, error sanitization and field visibility tests into one
  harness (#771).
  [Testing guide](../development/testing.md#orm-integration-test-harnesses)

- **No action** — AI 0.178.0 gives test and benchmark fixtures explicit
  backends for builds with SQLite AI persistence and SQL Server ORM support
  (#545).
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01770-to-01780-mixed-backend-test-fixtures)

### workspace-2026.12.01.1

Commit `c06cf0873c93` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.12.01.1)

Packages (changed in bold): **`graphql-orm` 0.259.0**; **`graphql-orm-macros` 0.259.0**; `graphql-orm-operation-catalog` 0.19.0; `graphql-orm-storage` 0.21.0; `graphql-orm-backup` 0.33.0; `graphql-orm-ai-tool-profiles` 0.33.0; **`graphql-orm-ai` 0.177.0**; `graphql-orm-router-protocol` 0.4.0; `graphql-orm-router` 0.23.0.

- **No action** — ORM/macros 0.260.0 groups SQLite generated root tests
  into one harness (#771).
  [Migration](../../MIGRATION.md#02600-sqlite-generated-root-tests)

- **No action** — ORM/macros 0.259.0 adds opt-in SQLite text-primary-key
  tightening for owned migrations (#1000).
  [Migration](../../MIGRATION.md#02590-opt-in-sqlite-text-primary-key-tightening)

- **No action** — AI 0.177.0 lists the usage exports explicitly and moves the
  SQLite ORM usage tests while preserving their selectors (#506).
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01760-to-01770-usage-exports)

- **No action** — ORM/macros 0.258.0 points ordering name conflicts at the
  `order_expression` name literal (#542).
  [Migration](../../MIGRATION.md#02580-order-expression-diagnostics)

- **No action** — AI 0.176.0 synchronizes the durable epoch-rotation parity
  test with the competing lease request (#545).
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01750-to-01760-durable-epoch-rotation-test)

- **No action** — ORM/macros 0.257.0 adds opt-in scalar Changed filters (#994).
  [Migration](../../MIGRATION.md#02570-scalar-filters-on-changed-subscriptions)

- **No action** — ORM/macros 0.256.0 runs ordinary single-row GraphQL updates
  through the shared runtime pipeline (#724).
  [Migration](../../MIGRATION.md#02560-ordinary-graphql-updates)

- **No action** — ORM/macros 0.255.0 documents schema diff backend selection
  and migration planning (#545).
  [Migration](../../MIGRATION.md#02550-schema-diff-documentation)

- **No action** — ORM/macros 0.254.0 reports invalid upsert conflict targets
  at the declaration string (#542). [Migration](../../MIGRATION.md#02540-upsert-conflict-target-diagnostics)

- **No action** — AI 0.175.0 shares principal-kind formatting for ORM pricing
  and rule writes (#506).
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01740-to-01750-pricing-and-rule-principal-kinds)

- **No action** — AI 0.174.0 separates ORM inbox pruning and relocates the ORM
  read-bounds and egress audit unit tests (#506).
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01730-to-01740-orm-inbox-pruning)

- **No action** — Workspace builds on stable meet the dated exception for
  `curve25519-dalek` 4.1.3. Downstream builds on nightly must select the serial
  backend. [Migration](../../MIGRATION.md#workspace-dependency-audit-exception-for-rustsec-2026-0620)

- **No action** — ORM/macros 0.253.0 groups mutation lifecycle tests into one
  harness (#771). [Migration](../../MIGRATION.md#02530-mutation-lifecycle-tests)

- **No action** — AI 0.173.0 lists operational telemetry and live provider delta
  reexports explicitly. Existing imports and feature selections work as before
  (#506). [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01720-to-01730-telemetry-and-live-delta-exports)

### workspace-2026.11.29.1

Commit `8a8d40543017` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.29.1)

Packages (changed in bold): **`graphql-orm` 0.252.0**; **`graphql-orm-macros` 0.252.0**; `graphql-orm-operation-catalog` 0.19.0; **`graphql-orm-storage` 0.21.0**; `graphql-orm-backup` 0.33.0; **`graphql-orm-ai-tool-profiles` 0.33.0**; **`graphql-orm-ai` 0.172.0**; `graphql-orm-router-protocol` 0.4.0; **`graphql-orm-router` 0.23.0**.

- **No action** — ORM/macros 0.252.0 moves ordinary generated single-row GraphQL
  deletes into a shared runtime pipeline (#724).
  [Migration](../../MIGRATION.md#02520-ordinary-graphql-deletes)

- **No action** — AI 0.172.0 synchronizes the owner-cancellation test with
  provider entry (#545).
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01720-owner-cancellation-test)

- **No action** — ORM/macros 0.251.0 uses post-commit event receipt to order
  the generated-upsert test (#545).
  [Migration](../../MIGRATION.md#02510-generated-upsert-test-ordering)

- **No action** — AI 0.171.0 and AI tool profiles 0.33.0 inherit the workspace
  lints across their targets (#510).
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01700-to-01710-workspace-lints) ·
  [Tool profiles migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0330-workspace-lints)

- **No action** — Router 0.23.0 and storage 0.21.0 apply unsafe-code lints
  across their build targets (#510).
  [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0220-to-0230-workspace-lints) ·
  [Storage migration](../../crates/graphql-orm-storage/MIGRATION.md#0200-to-0210-workspace-lints)

- **No action** — AI 0.170.0 reorganizes live provider delta batching and
  preserves the coalescer and persistence APIs (#506).
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01690-to-01700-live-provider-deltas)

- **No action** — ORM/macros 0.250.0 groups SQLite closure tests into one harness
  (#771). [Migration](../../MIGRATION.md#02500-sqlite-closure-tests)

### workspace-2026.11.28.3

Commit `1438b284a3d7` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.28.3)

Packages (changed in bold): **`graphql-orm` 0.249.0**; **`graphql-orm-macros` 0.249.0**; **`graphql-orm-operation-catalog` 0.19.0**; `graphql-orm-storage` 0.20.0; `graphql-orm-backup` 0.33.0; `graphql-orm-ai-tool-profiles` 0.32.0; `graphql-orm-ai` 0.169.0; `graphql-orm-router-protocol` 0.4.0; `graphql-orm-router` 0.22.0.

- **No action** — ORM/macros 0.249.0 and operation catalogue 0.19.0 extend
  workspace lint coverage (#510, #545).
  [Migration](../../MIGRATION.md#02490-workspace-lints-operation-catalogue-0190)

- **No action** — ORM/macros 0.248.0 point unknown or disabled backend errors
  to the explicit backend value (#542). [Migration](../../MIGRATION.md#02480-backend-selection-diagnostics)

- **No action** — ORM/macros 0.246.0 groups the SQLite Federation subgraph
  tests (#771, #545). [Migration](../../MIGRATION.md#02460-sqlite-federation-subgraph-tests)

### workspace-2026.11.28.2

Commit `7420a3377ef1` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.28.2)

Packages (changed in bold): **`graphql-orm` 0.245.0**; **`graphql-orm-macros` 0.245.0**; **`graphql-orm-operation-catalog` 0.18.0**; `graphql-orm-storage` 0.20.0; `graphql-orm-backup` 0.33.0; `graphql-orm-ai-tool-profiles` 0.32.0; **`graphql-orm-ai` 0.169.0**; `graphql-orm-router-protocol` 0.4.0; `graphql-orm-router` 0.22.0.

- **No action** — ORM/macros 0.245.0 share transaction keyset pagination execution (#677). [Migration](../../MIGRATION.md#02450-shared-transaction-keyset-pagination)
- **No action** — ORM/macros 0.244.0 resolve two Rust 1.99 diagnostics while retaining the Rust 1.97.1 baseline (#107). [Migration](../../MIGRATION.md#02440-orm-compiler-diagnostics)
- **No action** — AI 0.169.0 reorganizes operational telemetry source files and preserves existing exporter APIs (#506). [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01680-to-01690-operational-telemetry)
- **No action** — ORM/macros 0.243.0 and operation catalogue 0.18.0 add
  opt-in handwritten relationship registrations for resolver catalogue v1
  (#934). [Migration](../../MIGRATION.md#02430-handwritten-resolver-registrations-operation-catalogue-0180)

### workspace-2026.11.28.1

Commit `b7c834b546dc` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.28.1)

Packages (changed in bold): **`graphql-orm` 0.242.0**; **`graphql-orm-macros` 0.242.0**; `graphql-orm-operation-catalog` 0.17.0; `graphql-orm-storage` 0.20.0; `graphql-orm-backup` 0.33.0; `graphql-orm-ai-tool-profiles` 0.32.0; `graphql-orm-ai` 0.168.0; `graphql-orm-router-protocol` 0.4.0; `graphql-orm-router` 0.22.0.

- **No action** — ORM/macros 0.242.0 reduce compile cost for ordinary generated entity fields (#677, #358). [Migration](../../MIGRATION.md#02420-shared-dispatch-for-generated-entity-fields)
- **No action** — ORM/macros 0.241.0 add opt-in `time::OffsetDateTime` entity fields with backend timestamp clocks for upserts and PostgreSQL session time-zone handling for filters and text reads (#768). [Migration](../../MIGRATION.md#02410-opt-in-host-timestamps-with-time)

### workspace-2026.11.27.4

Commit `5f2f668bebd1` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.27.4)

Packages (changed in bold): **`graphql-orm` 0.240.0**; **`graphql-orm-macros` 0.240.0**; `graphql-orm-operation-catalog` 0.17.0; `graphql-orm-storage` 0.20.0; `graphql-orm-backup` 0.33.0; `graphql-orm-ai-tool-profiles` 0.32.0; `graphql-orm-ai` 0.168.0; `graphql-orm-router-protocol` 0.4.0; `graphql-orm-router` 0.22.0.

- **No action** — ORM/macros 0.240.0 share the generated GraphQL create and upsert field-policy checks for upsert-enabled entities (#677, #724). [Migration](../../MIGRATION.md#02400-shared-create-and-upsert-field-policies)
- **No action** — ORM/macros 0.239.0 report invalid plural overrides on the attribute value (#542). [Migration](../../MIGRATION.md#02390-plural-name-diagnostics)

### workspace-2026.11.27.3

Commit `c15eb4f11c4e` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.27.3)

Packages (changed in bold): **`graphql-orm` 0.238.0**; **`graphql-orm-macros` 0.238.0**; **`graphql-orm-operation-catalog` 0.17.0**; `graphql-orm-storage` 0.20.0; `graphql-orm-backup` 0.33.0; `graphql-orm-ai-tool-profiles` 0.32.0; `graphql-orm-ai` 0.168.0; `graphql-orm-router-protocol` 0.4.0; `graphql-orm-router` 0.22.0.

- **No action** — ORM/macros 0.238.0 share nested read-predicate closure SQL for stable filters and relations. Handwritten SQL keeps its evaluation sites by default (#785). [Migration](../../MIGRATION.md#02370-to-02380-nested-closure-targets)
- **No action** — Operation catalogue 0.17.0 adds opt-in receiver binding for reviewed resolver catalogue v1 exports (#934). [Migration](../../MIGRATION.md#0160-to-0170-resolver-catalogue-receiver-binding)

### workspace-2026.11.27.2

Commit `a0ca62a03a2b` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.27.2)

Packages (changed in bold): **`graphql-orm` 0.237.0**; **`graphql-orm-macros` 0.237.0**; `graphql-orm-operation-catalog` 0.16.0; `graphql-orm-storage` 0.20.0; `graphql-orm-backup` 0.33.0; `graphql-orm-ai-tool-profiles` 0.32.0; `graphql-orm-ai` 0.168.0; `graphql-orm-router-protocol` 0.4.0; `graphql-orm-router` 0.22.0.

- **No action** — ORM/macros 0.237.0 derive the generated write authority from the entity's configuration, issue it only after target admission and bind it to one request, invocation, operation, `Database`, transaction and the admitted rows (#921). A generated write always enforces its own root field's assurance requirement, and a single-row update's `Before` hook id is the stored key. **Action needed** only for a custom resolver that calls a generated mutation resolver method, or host code that calls the hidden write-pipeline functions. [Migration](../../MIGRATION.md#02360-to-02370-bound-generated-write-authority)
- **No action** — ORM/macros 0.237.0 refuse a denied conflict-field write on an inserting upsert even when the field policy opts into omission (#921). [Migration](../../MIGRATION.md#02360-to-02370-bound-generated-write-authority)

### workspace-2026.11.27.1

Commit `c6fa1cce9391` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.27.1)

Packages (changed in bold): **`graphql-orm` 0.236.0**; **`graphql-orm-macros` 0.236.0**; `graphql-orm-operation-catalog` 0.16.0; `graphql-orm-storage` 0.20.0; `graphql-orm-backup` 0.33.0; `graphql-orm-ai-tool-profiles` 0.32.0; **`graphql-orm-ai` 0.168.0**; `graphql-orm-router-protocol` 0.4.0; `graphql-orm-router` 0.22.0.

- **No action** — ORM/macros 0.236.0 group ORM integration test binaries by lane (#771). [Migration](../../MIGRATION.md#02350-to-02360-orm-integration-test-harnesses)
- **No action** — ORM/macros 0.235.0 use checked loader lookups and keep the authorized direct-query fallback for generated relations (#542). [Migration](../../MIGRATION.md#02340-to-02350-optional-relation-loaders)
- **No action** — ORM/macros 0.234.0 use `time` internally and preserve existing date-time behavior (#768). [Migration](../../MIGRATION.md#02330-to-02340-internal-date-time-engine)
- **No action** — AI 0.168.0 admits direct subscription waits whose capability fingerprint is allowlisted (#937). **Action needed** if you relied on the old refusal. [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01670-to-01680-subscription-wait-allowlists)

### workspace-2026.11.26.4

Commit `4476982a4a87` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.26.4)

Packages (changed in bold): **`graphql-orm` 0.233.0**; **`graphql-orm-macros` 0.233.0**; `graphql-orm-operation-catalog` 0.16.0; **`graphql-orm-storage` 0.20.0**; **`graphql-orm-backup` 0.33.0**; `graphql-orm-ai-tool-profiles` 0.32.0; `graphql-orm-ai` 0.167.0; **`graphql-orm-router-protocol` 0.4.0**; **`graphql-orm-router` 0.22.0**.

- **No action** — storage, backup, router protocol and router update build-time lint coverage and public API docs (#510, #545). [backup 0.33.0](../../crates/graphql-orm-backup/MIGRATION.md#0320-to-0330) · [router 0.22.0](../../crates/graphql-orm-router/MIGRATION.md#0210-to-0220) · [router-protocol 0.4.0](../../crates/graphql-orm-router-protocol/MIGRATION.md#031-to-040) · [storage 0.20.0](../../crates/graphql-orm-storage/MIGRATION.md#0190-to-0200)
- **No action** — storage 0.20.0 adds a message to the discarded-stream warning for Rust 1.99 Clippy compatibility (#107). [Storage migration](../../crates/graphql-orm-storage/MIGRATION.md#0190-to-0200)
- **No action** — ORM/macros 0.233.0 shares SQL for nested read-predicate closures over built-in column tests (#785). [Migration](../../MIGRATION.md#02320-to-02330-nested-closure-sql)
- **No action** — router 0.21.0 replaces sleep-based waits in its tests with explicit signals; runtime behaviour is unchanged (#545). [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0200-to-0210-deterministic-test-waits)
- **No action** — Backup 0.32.0 and storage 0.19.0 group their integration tests by lane (#771). [Backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0310-to-0320-integration-test-binaries) · [Storage migration](../../crates/graphql-orm-storage/MIGRATION.md#0183-to-0190-integration-test-binaries)
- **No action** — ORM/macros 0.232.0 align jsonwebtoken in tests and isolates the full-stack fixture's database dependencies (#498). [Migration](../../MIGRATION.md#02310-to-02320-jwt-and-fixture-dependencies)
- **No action** for supported callers — ORM/macros 0.231.0 move the authorization sequence of generated GraphQL writes into shared runtime functions (#724). Checks, order, SDL and catalogues are unchanged. **Action needed** only for host code that called the hidden macro-internal `MutationContext::__run_generated_mutation_hook`: it is removed; use `run_mutation_hook`. [Migration](../../MIGRATION.md#02300-to-02310-generated-write-pipeline)

### workspace-2026.11.26.3

Commit `dcccbfe4999c` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.26.3)

Packages (changed in bold): **`graphql-orm` 0.230.0**; **`graphql-orm-macros` 0.230.0**; `graphql-orm-operation-catalog` 0.16.0; `graphql-orm-storage` 0.18.3; `graphql-orm-backup` 0.31.0; `graphql-orm-ai-tool-profiles` 0.32.0; `graphql-orm-ai` 0.167.0; `graphql-orm-router-protocol` 0.3.1; **`graphql-orm-router` 0.20.0**.

- **No action** — router 0.20.0 adds rate-limited downstream GraphQL error logs and opt-in message disclosure for queries and mutations (#923). [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0190-to-0200)
- **No action** — ORM/macros 0.230.0 shares generated list and aggregate execution (#677, #723, #358). [Migration](../../MIGRATION.md#02290-to-02300-shared-generated-read-execution)

### workspace-2026.11.26.2

Commit `51ed94bc0dbf` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.26.2)

Packages (changed in bold): **`graphql-orm` 0.229.0**; **`graphql-orm-macros` 0.229.0**; `graphql-orm-operation-catalog` 0.16.0; `graphql-orm-storage` 0.18.3; `graphql-orm-backup` 0.31.0; `graphql-orm-ai-tool-profiles` 0.32.0; `graphql-orm-ai` 0.167.0; `graphql-orm-router-protocol` 0.3.1; `graphql-orm-router` 0.19.0.

- **No action** — ORM/macros 0.229.0 add sortable portable Decimal members to affected keyset order inputs (#920). [Migration](../../MIGRATION.md#02280-to-02290-decimal-keyset-ordering)

### workspace-2026.11.26.1

Commit `c8e9c255a71d` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.26.1)

Packages (changed in bold): **`graphql-orm` 0.228.0**; **`graphql-orm-macros` 0.228.0**; `graphql-orm-operation-catalog` 0.16.0; `graphql-orm-storage` 0.18.3; `graphql-orm-backup` 0.31.0; `graphql-orm-ai-tool-profiles` 0.32.0; `graphql-orm-ai` 0.167.0; `graphql-orm-router-protocol` 0.3.1; `graphql-orm-router` 0.19.0.

- **No action** — ORM/macros 0.228.0 redact generated transient input validation messages (#913). [Migration](../../MIGRATION.md#02270-to-02280-transient-input-validation-errors)
- **Action needed** — ORM/macros 0.227.0 removes the 0.215.0 ASCII VARCHAR conversion and validates unsigned inputs before selecting update and upsert targets (#860). Hosts relying on that seek under a legacy `SQL_` collation can move to a Windows collation or index a persisted computed Unicode column. [Migration](../../MIGRATION.md#02260-to-02270-sql-server-varchar-and-bulk-update-validation)
- **No action** unless opting in to generated nested create in ORM/macros 0.226.0 (#353). Opted-in parents expose typed child lists on their create input. [Migration](../../MIGRATION.md#02250-to-02260-generated-nested-create)

### workspace-2026.11.25.4

Commit `8f6920ed0314` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.25.4)

Packages (changed in bold): **`graphql-orm` 0.225.0**; **`graphql-orm-macros` 0.225.0**; `graphql-orm-operation-catalog` 0.16.0; `graphql-orm-storage` 0.18.3; `graphql-orm-backup` 0.31.0; `graphql-orm-ai-tool-profiles` 0.32.0; **`graphql-orm-ai` 0.167.0**; `graphql-orm-router-protocol` 0.3.1; `graphql-orm-router` 0.19.0.

- **Action needed** for hosts that construct their own `AiApprovalBinding` (use `prepared.argument_hash()`); **no action** for hosts using the built-in AI approval service. AI 0.167.0 verifies the stored provider plan hash when executing an approved generated mutation. Hosts that construct a binding for a prepared generated mutation must use its plan digest. [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01660-to-01670-approved-generated-mutations)
- **Action needed** — ORM/macros 0.225.0 keep unparseable partial-index predicates opaque on SQLite and PostgreSQL and mark filtered SQL Server indexes whose definition is unavailable (#880). Existing databases with such indexes see new plan steps or reports. [Migration](../../MIGRATION.md#02240-to-02250-opaque-partial-index-predicates)
- **No action** for AI 0.166.0. The legacy approval-index upgrade still admits the original plain index with ORM 0.225.0. [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01650-to-01660)
- **No action** — ORM/macros 0.224.0 add an opt-in that lets a mutation hook's nested writes be authorized from the originating request, and pass an explicit `PolicyAuthority` to entity, row and repository field policies (#291). [Migration](../../MIGRATION.md#02230-to-02240-explicit-authority-for-hooks-and-workers)
- **No action** — AI 0.165.0: host-owned repository field decisions on the crate's internal handle go to the host policy's authority-aware methods (#291). A host that overrides those methods should check it admits them. [Migration](../../crates/graphql-orm-ai/MIGRATION.md#01640-to-01650-authority-aware-host-field-decisions)
- **Action needed** for drifted SQL Server columns in ORM/macros 0.223.0 and AI 0.164.0. Check live types for opted-in columns and review plan guides and Query Store forced plans. Generated exact string filters can seek on declared BIN2 Unicode key columns, including AI run state (#867). [ORM migration](../../MIGRATION.md#02220-to-02230-sql-server-exact-string-filter-seeks) · [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01630-to-01640)

### workspace-2026.11.25.3

Commit `f14720264a66` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.25.3)

Packages (changed in bold): **`graphql-orm` 0.222.0**; **`graphql-orm-macros` 0.222.0**; **`graphql-orm-operation-catalog` 0.16.0**; `graphql-orm-storage` 0.18.3; `graphql-orm-backup` 0.31.0; **`graphql-orm-ai-tool-profiles` 0.32.0**; `graphql-orm-ai` 0.163.0; `graphql-orm-router-protocol` 0.3.1; **`graphql-orm-router` 0.19.0**.

- **No action** — ORM/macros 0.222.0 adds three opt-in options for generated upserts: a private conflict key bound from the verified request (`upsert_bound_key`), a typed, size-bounded transient input for the transform and hooks (`transient_input`), and a hook acknowledgement that answers a retry without writing (`upsert_acknowledge`) (#908). [Migration](../../MIGRATION.md#02210-to-02220-principal-bound-upserts)
- **No action** — AI tool profiles 0.32.0 refuses GraphQL tool profiles, loaded manifests and typed capabilities that would carry a transient mutation argument (`@transientInput`), so AI runs never retain one (#908). Validate loaded manifests against the owning SDL before registering them. [Migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0320-transient-mutation-arguments)
- **No action** — ORM/macros 0.221.0 and operation catalogue 0.16.0 add opt-in, bounded replay for generated Changed streams (#668). [Migration](../../MIGRATION.md#02200-to-02210-generated-changed-replay)
- **No action** — router 0.19.0 forwards the optional resume argument and the subgraph's change, started and reset-required frames through the existing WebSocket transport (#668). [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0180-to-0190-changed-replay-gateway-coverage)

### workspace-2026.11.25.2

Commit `b3fead984bde` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.25.2)

Packages (changed in bold): **`graphql-orm` 0.220.0**; **`graphql-orm-macros` 0.220.0**; `graphql-orm-operation-catalog` 0.15.0; `graphql-orm-storage` 0.18.3; **`graphql-orm-backup` 0.31.0**; **`graphql-orm-ai-tool-profiles` 0.31.0**; **`graphql-orm-ai` 0.163.0**; `graphql-orm-router-protocol` 0.3.1; `graphql-orm-router` 0.18.0.

- **No action** — ORM/macros 0.220.0 and backup 0.31.0 keep legacy journal keys by default. PostgreSQL hosts can opt into canonical keys and start a new full backup chain (#592). [ORM migration](../../MIGRATION.md#02190-to-02200-canonical-postgresql-journal-keys) · [backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0300-to-0310-canonical-postgresql-journal-keys)
- **Action needed** when host code matches `ProviderError::InvalidConfiguration` from adapter construction, or when `provider_profile_endpoint_issues` lists profiles. No schema or data migration. AI 0.163.0 identifies legacy skill schemas and validates endpoint paths on profile saves. AI tool profiles 0.31.0 adds the typed path error (#816, #817). Listed profiles already failed adapter initialization before this release. Adapter path failures now return `ProviderError::InvalidEndpointPath` instead of `InvalidConfiguration`. Any edit to a grandfathered profile, including a display-name-only edit, fails until its URL is corrected. [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01620-to-01630-skill-schemas-and-provider-endpoints) · [AI tool profiles migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0310-provider-endpoint-path-error)
- **Action needed** — ORM/macros 0.219.0 enforces target query assurance on runtime node lookups, runtime relations and generated Federation entity lookups (#902). Handle step-up errors on these reads. [Migration](../../MIGRATION.md#02180-to-02190-indirect-query-assurance)

### workspace-2026.11.25.1

Commit `7e5df65822ab` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.25.1)

Packages (changed in bold): **`graphql-orm` 0.218.0**; **`graphql-orm-macros` 0.218.0**; **`graphql-orm-operation-catalog` 0.15.0**; `graphql-orm-storage` 0.18.3; `graphql-orm-backup` 0.30.0; **`graphql-orm-ai-tool-profiles` 0.30.0**; **`graphql-orm-ai` 0.162.0**; `graphql-orm-router-protocol` 0.3.1; `graphql-orm-router` 0.18.0.

- **No action** — ORM/macros 0.218.0 adds the opt-in `server_only_key` relation option: a composite relation joins on a private partition key that stays off every generated GraphQL surface; handwritten resolvers, trusted SQL ordering and search documents remain the host's responsibility (#898). [Migration](../../MIGRATION.md#02170-to-02180-server-only-relation-join-keys)
- **Action needed** — ORM/macros 0.217.0 fixes relation traversal assurance (#899). Handle step-up errors when a relation target has required query assurance. [Migration](../../MIGRATION.md#02160-to-02170-relation-target-assurance)
- **No action** — Operation catalogue 0.15.0 marks field-policy-guarded relationships as `subgraph_only` (#544). [Migration](../../MIGRATION.md#operation-catalogue-0150)
- **No action** — ORM/macros 0.216.0 let PostgreSQL choose the join for RLS search documents (#555). [Migration](../../MIGRATION.md#02150-to-02160-postgresql-rls-search)
- **No action** — AI tool profiles 0.30.0 and AI 0.162.0 speed up capability catalogue compilation without changing fingerprints, provider definitions or describe output (#865). [Migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0300-capability-catalogue-compilation)
- **No action** — ORM/macros 0.215.0 adds opt-in declared SQL Server parameter types and parses column identifiers in the ALTER COLUMN collation lookup (#522, #849). [Migration](../../MIGRATION.md#02140-to-02150-sql-server-parameter-types-and-column-identifiers)
- **No action** — AI 0.161.0 uses ORM 0.215.0 and adapts one internal SQL Server call; no AI migration (#522). [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01600-to-01610)

### workspace-2026.11.24.4

Commit `cf7800e200f4` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.24.4)

Packages (changed in bold): **`graphql-orm` 0.214.0**; **`graphql-orm-macros` 0.214.0**; `graphql-orm-operation-catalog` 0.14.0; `graphql-orm-storage` 0.18.3; `graphql-orm-backup` 0.30.0; `graphql-orm-ai-tool-profiles` 0.29.0; **`graphql-orm-ai` 0.160.0**; `graphql-orm-router-protocol` 0.3.1; **`graphql-orm-router` 0.18.0**.

- **Action needed** — ORM/macros 0.214.0, AI 0.160.0 and router 0.18.0 use `agql-auth` `v0.27.0` (#857). Upgrade direct Auth dependencies with these packages and review the Auth store and validator changes. [ORM migration](../../MIGRATION.md#02130-to-02140-agql-auth-v0270) · [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01590-to-01600) · [Router migration](../../crates/graphql-orm-router/MIGRATION.md#0170-to-0180-agql-auth-v0270)
- **No action** — ORM/macros 0.213.0 fixes parallel compile UI and consumer fixture setup (#887, #888). [Migration](../../MIGRATION.md#02120-to-02130-test-harness-coordination)
- **No action** — AI 0.159.0 adds opt-in resolved entity-reference delivery
  for Codex app-server (#721).
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01580-to-01590)

### workspace-2026.11.24.3

Commit `5452163efcba` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.24.3)

Packages (changed in bold): **`graphql-orm` 0.212.0**; **`graphql-orm-macros` 0.212.0**; `graphql-orm-operation-catalog` 0.14.0; `graphql-orm-storage` 0.18.3; `graphql-orm-backup` 0.30.0; `graphql-orm-ai-tool-profiles` 0.29.0; **`graphql-orm-ai` 0.158.0**; `graphql-orm-router-protocol` 0.3.1; `graphql-orm-router` 0.17.0.

- **No action** — ORM/macros 0.212.0 enables an admitted owned SQLite plan to drop one unused column while preserving unrelated indexes and incoming foreign keys (#882). [Migration](../../MIGRATION.md#02110-to-02120-scoped-sqlite-column-drop)
- **Action needed** for AI 0.158.0. Apply the guarded external run-state index migration on SQL Server and drain workers on all backends before epoch rotation (#848). [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01570-to-01580)

### workspace-2026.11.24.2

Commit `2f2b6c9d78da` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.24.2)

Packages (changed in bold): **`graphql-orm` 0.211.0**; **`graphql-orm-macros` 0.211.0**; **`graphql-orm-operation-catalog` 0.14.0**; `graphql-orm-storage` 0.18.3; `graphql-orm-backup` 0.30.0; `graphql-orm-ai-tool-profiles` 0.29.0; `graphql-orm-ai` 0.157.0; `graphql-orm-router-protocol` 0.3.1; `graphql-orm-router` 0.17.0.

- **No action** — ORM/macros 0.211.0 and operation catalogue 0.14.0 use schema-bound metadata when described roots return a registered generated entity (#883). [Migration](../../MIGRATION.md#02100-to-02110-described-root-result-metadata)
- **No action** — ORM/macros 0.210.0 and operation catalogue 0.13.0: opt-in `update_expected_version = "required"` and `update_assurance(select, levels)` on generated updates. The catalogue lists conditional assurance levels. Other entities are unchanged (#851). [Migration](../../MIGRATION.md#02090-to-02100-required-expectedversion-and-conditional-update-assurance-operation-catalogue-0130)

### workspace-2026.11.24.1

Commit `10fa8e866e55` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.24.1)

Packages (changed in bold): **`graphql-orm` 0.209.0**; **`graphql-orm-macros` 0.209.0**; `graphql-orm-operation-catalog` 0.12.0; `graphql-orm-storage` 0.18.3; `graphql-orm-backup` 0.30.0; **`graphql-orm-ai-tool-profiles` 0.29.0**; **`graphql-orm-ai` 0.157.0**; `graphql-orm-router-protocol` 0.3.1; `graphql-orm-router` 0.17.0.

- **No action** — AI tool profiles 0.29.0 accepts the server-injected page limit in generated keyset-list plans (#881). Capability fingerprints stay stable. [Migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0290-generated-keyset-page-limits)
- **Action needed** for stores upgrading from a pre-0.83 AI schema with
  the legacy approval lookup index. AI 0.157.0 checks the live index and
  refuses duplicate tool-call keys before DDL. ORM/macros 0.209.0 expose
  the read-only preflight for external migrations (#878).
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01560-to-01570) · [ORM migration](../../MIGRATION.md#02080-to-02090-external-migration-preflight)

### workspace-2026.11.23.3

Commit `69e83e1b874a` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.23.3)

Packages (changed in bold): **`graphql-orm` 0.208.0**; **`graphql-orm-macros` 0.208.0**; `graphql-orm-operation-catalog` 0.12.0; `graphql-orm-storage` 0.18.3; `graphql-orm-backup` 0.30.0; **`graphql-orm-ai-tool-profiles` 0.28.0**; **`graphql-orm-ai` 0.156.0**; `graphql-orm-router-protocol` 0.3.1; `graphql-orm-router` 0.17.0.

- **No action** — ORM/macros 0.208.0 add opt-in bounded set deletes to typed transactions (#852). [Migration](../../MIGRATION.md#02070-to-02080-bounded-set-based-deletes)
- **No action** — AI 0.156.0 and AI tool profiles 0.28.0: a model-context benchmark for the fixed capability broker, and broker calls whose cost no longer grows with the index for a host that supplies one index; describe and `describe_type` no longer regenerate compact schemas, and index-set admission refuses a deserialized index that breaks its own limits or stores an entry under another ID; compiled indexes are unaffected (#551). No binding, fingerprint or schema change. [AI](../../crates/graphql-orm-ai/MIGRATION.md#01550-to-01560-capability-model-context-benchmark) · [tool profiles](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0280-index-set-and-signature-reuse)
- **No action** — ORM/macros 0.207.0: security fix (#876). SQLite renders every closure read predicate in the original form again; from 0.200.0 through 0.206.0, a closure whose pointer column's collation treats values as equal that the key column distinguishes (for example a `NOCASE` or `RTRIM` pointer with a `BINARY` key) could reach a different verdict, so an `Any` closure could deny rows the original admits. On PostgreSQL and SQL Server, directly nested closures over built-in column tests can use fewer target SQL copies and bind parameters (#785). [Migration](../../MIGRATION.md#02060-to-02070-sqlite-closure-rendering-and-nested-closure-read-predicates)

### workspace-2026.11.23.2

Commit `70a5010ecf57` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.23.2)

Packages (changed in bold): **`graphql-orm` 0.206.0**; **`graphql-orm-macros` 0.206.0**; `graphql-orm-operation-catalog` 0.12.0; `graphql-orm-storage` 0.18.3; **`graphql-orm-backup` 0.30.0**; `graphql-orm-ai-tool-profiles` 0.27.1; `graphql-orm-ai` 0.155.0; `graphql-orm-router-protocol` 0.3.1; `graphql-orm-router` 0.17.0.

- **No action** — ORM/macros 0.206.0 and backup 0.30.0 support the SQLite
  and PostgreSQL backup adapters in builds that enable other ORM backends
  (#870).
  [ORM migration](../../MIGRATION.md#02050-to-02060-backend-typed-backup-runtime) · [Backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0290-to-0300-adapter-backend-selection)
- **No action** — ORM/macros 0.205.0 share the generated Changed stream implementation to reduce compile work (part of #677 and #358). [Migration](../../MIGRATION.md#02040-to-02050-generated-changed-subscriptions)
- **No action** — ORM/macros 0.205.0 support combining `changed_started = true` and `key_only_deletes` on generated Changed subscriptions. [Changelog](../../CHANGELOG.md#unreleased---ormmacros-02050)
- **No action** — ORM/macros 0.204.0 and backup 0.29.0 add an opt-in for
  databases whose backup and restore are owned by another product.
  [ORM migration](../../MIGRATION.md#02030-to-02040-externally-managed-backup-and-restore) · [Backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0281-to-0290-externally-managed-backup-and-restore)

### workspace-2026.11.23.1

Commit `249433ad5128` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.23.1)

Packages (changed in bold): **`graphql-orm` 0.203.0**; **`graphql-orm-macros` 0.203.0**; `graphql-orm-operation-catalog` 0.12.0; `graphql-orm-storage` 0.18.3; `graphql-orm-backup` 0.28.1; `graphql-orm-ai-tool-profiles` 0.27.1; **`graphql-orm-ai` 0.155.0**; `graphql-orm-router-protocol` 0.3.1; `graphql-orm-router` 0.17.0.

- **No action** — AI 0.155.0 supports composing exported AI roots through
  `schema_roots!` with either GraphQL naming setting (#858).
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01540-to-01550)
- **Action needed** when adopting SQL Server with AI 0.154.0. Install the restore marker, apply the external schema plan, and use an explicitly writable pool (#813). [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01530-to-01540)
- **Action needed** for AI 0.154.0 on SQLite, PostgreSQL, and SQL Server. Drain active workers before the module epoch rotates and invalidates old leases. SQLite and PostgreSQL need no data migration (#813). [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01530-to-01540)
- **Action needed** for ORM/macros 0.203.0 on SQL Server. Review cleanup jobs and cascaded deletes before applying new append-only triggers. There is no trigger opt-out for append-only entities (#813). [ORM migration](../../MIGRATION.md#02020-to-02030-durable-ai-sql-server-prerequisites)
- **Action needed** for ORM/macros 0.203.0 on SQL Server. Replan and resolve declarations that map to the same physical table. SQL Server now refuses these conflicts (#813). [ORM migration](../../MIGRATION.md#02020-to-02030-durable-ai-sql-server-prerequisites)

### workspace-2026.11.22.4

Commit `ac210f98e867` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.22.4)

Packages (changed in bold): **`graphql-orm` 0.202.0**; **`graphql-orm-macros` 0.202.0**; **`graphql-orm-operation-catalog` 0.12.0**; `graphql-orm-storage` 0.18.3; `graphql-orm-backup` 0.28.1; `graphql-orm-ai-tool-profiles` 0.27.1; `graphql-orm-ai` 0.153.0; `graphql-orm-router-protocol` 0.3.1; `graphql-orm-router` 0.17.0.

- **No action** — ORM/macros 0.202.0 groups additional integration tests. Source checkouts can use the grouped selectors to run individual tests. [Migration](../../MIGRATION.md#02010-to-02020-test-and-repository-hygiene)
- **No action** — ORM/macros 0.202.0 documents the blocking filesystem operations in `write_migration_file`. [Changelog](../../CHANGELOG.md#unreleased---ormmacros-02020)
- **No action** — ORM/macros 0.201.0 and operation catalogue 0.12.0 return an error for duplicate entity identities through the generated resolver catalogue and fallible schema builders (#829). [Migration](../../MIGRATION.md#02000-to-02010-duplicate-entity-identities-operation-catalogue-0120)
- **No action** — ORM/macros 0.200.0: standalone closure read predicates can use fewer target SQL copies, and the reference describes incomplete descendant walks and non-unique-key fan-out. [Migration](../../MIGRATION.md#01990-to-02000-closure-read-predicates)

### workspace-2026.11.22.3

Commit `57feee84d00c` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.22.3)

Packages (changed in bold): **`graphql-orm` 0.199.0**; **`graphql-orm-macros` 0.199.0**; `graphql-orm-operation-catalog` 0.11.0; `graphql-orm-storage` 0.18.3; `graphql-orm-backup` 0.28.1; `graphql-orm-ai-tool-profiles` 0.27.1; **`graphql-orm-ai` 0.153.0**; `graphql-orm-router-protocol` 0.3.1; `graphql-orm-router` 0.17.0.

- **No action** — ORM/macros 0.199.0: derives can opt out of generated mutation and subscription fields. Default schemas keep their original Rust root structs (#677). [Migration](../../MIGRATION.md#01980-to-01990-generated-mutation-and-subscription-roots)
- **No action** — ORM/macros 0.199.0: generated writes, scalar getters, and relation resolvers return field errors when database context is missing (#542). [Migration](../../MIGRATION.md#01980-to-01990-generated-mutation-and-subscription-roots)
- **No action** — ORM/macros 0.199.0: generated writes and Changed subscriptions qualify standard paths, mutation shape errors point to the declaration, and implicit update timestamps use backend identifier quoting (#542). [Changelog](../../CHANGELOG.md#unreleased---ormmacros-01990)
- **No action** — ORM/macros 0.198.0: AI restore pages check payload size before
  loading on SQLite and PostgreSQL (#532). [Migration](../../MIGRATION.md#01970-to-01980-restore-page-size-checks)
- **Action needed** — AI 0.153.0: configure provider profile and adapter instance
  re-admission and use the pinned effort and prepared manifest for compaction. Pin a legacy
  session with verified evidence or start a new chat (#532).
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01520-to-01530)
- **Action needed** — AI 0.153.0: direct callers must start a replacement
  lease before adopting its completed tool batch (#532).
  [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01520-to-01530)
- **No action** — AI 0.153.0: restore collection reads bounded pages, batches
  attachment parent lookups, and fails closed when its aggregate row-data
  budget is exceeded (#532).
  [Restore collection](../../crates/graphql-orm-ai/docs/recovery-and-restore.md)
- **No action** — AI 0.153.0: bounded debug codes identify content-protection
  failures, and provider tool validation reuses validators for exact offers
  (#818, #819).
  [AI changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01530)
- **No action** — ORM/macros 0.197.0. SQL Server scalar reads preserve driver diagnostics and accept `SMALLINT` for boolean reads (#541). [Migration](../../MIGRATION.md#01960-to-01970-database-binding-and-decoding)
- **No action** — ORM/macros 0.197.0. The database binding guide describes typed UUID and binary NULLs, fallible JSON decoding, and the legacy text-backed array fallback (#541). [Migration](../../MIGRATION.md#01960-to-01970-database-binding-and-decoding)
- **No action** — ORM/macros 0.197.0. Runtime search supports collections with columns named `__gom_search_key` or `__gom_search_score` and keeps existing cursors and indexes compatible (#821). [Migration](../../MIGRATION.md#01960-to-01970-database-binding-and-decoding)

### workspace-2026.11.22.2

Commit `2edc9d18c167` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.22.2)

Packages (changed in bold): **`graphql-orm` 0.196.0**; **`graphql-orm-macros` 0.196.0**; **`graphql-orm-operation-catalog` 0.11.0**; `graphql-orm-storage` 0.18.3; `graphql-orm-backup` 0.28.1; `graphql-orm-ai-tool-profiles` 0.27.1; `graphql-orm-ai` 0.152.0; `graphql-orm-router-protocol` 0.3.1; `graphql-orm-router` 0.17.0.

- **No action** — ORM/macros 0.196.0. Hosts can opt in to typed computed-field invalidations with commit-only publishing and an explicit disclosure policy (#842). [Migration](../../MIGRATION.md#01950-to-01960-computed-field-invalidations)
- **No action** — ORM/macros 0.195.0 groups selected integration-test targets (#771). Application hosts can upgrade without configuration changes. [Migration](../../MIGRATION.md#01940-to-01950-integration-test-consolidation)
- **No action** — ORM/macros 0.194.0, operation catalog 0.11.0: `schema_roots!` also emits `graphql_orm_resolver_catalog()`, a separate document listing the generated relationship fields and Federation entity resolvers a schema serves, and the catalogue adds an opt-in RFC 8785 encoder. Existing SDL, catalogues, fingerprints and receiver bindings are unchanged (#544). [Migration](../../MIGRATION.md#01930-to-01940-resolver-catalogue-operation-catalogue-0110)

### workspace-2026.11.22.1

Commit `ddae79d28a19` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.22.1)

Packages (changed in bold): **`graphql-orm` 0.193.0**; **`graphql-orm-macros` 0.193.0**; `graphql-orm-operation-catalog` 0.10.0; `graphql-orm-storage` 0.18.3; `graphql-orm-backup` 0.28.1; `graphql-orm-ai-tool-profiles` 0.27.1; **`graphql-orm-ai` 0.152.0**; `graphql-orm-router-protocol` 0.3.1; `graphql-orm-router` 0.17.0.

- **No action** — ORM/macros 0.193.0: a `GraphQLEntity`-generated object can host handwritten resolver fields with `#[graphql_orm(object_fields)]` and `#[graphql_object_fields]`; entities that do not opt in are unchanged (#808). [Migration](../../MIGRATION.md#01920-to-01930-handwritten-fields-on-generated-objects)
- **No action** — ORM/macros 0.192.0: set `propagate_change_action = "updated"` on an upward relation to report child creates and deletes as parent updates (#812). [Migration](../../MIGRATION.md#01910-to-01920-propagated-parent-actions)
- **No action** — AI 0.152.0: the local-harness and Grok ACP adapters can send resolved entity references to their local process. Off by default: a registration opts in with `with_resolved_entity_reference_delivery`, and until then every reference is still the unavailable marker. Review what the process retains before opting in. The Codex app-server adapter stays marker-only (#721, #828). [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01512-to-01520-opt-in-entity-references-on-local-process-adapters)

### workspace-2026.11.21.3

Commit `14eff311f18e` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.21.3)

Packages (changed in bold): **`graphql-orm` 0.191.0, `graphql-orm-macros` 0.191.0**; `graphql-orm-operation-catalog` 0.10.0; `graphql-orm-storage` 0.18.3; **`graphql-orm-backup` 0.28.1**; `graphql-orm-ai-tool-profiles` 0.27.1; `graphql-orm-ai` 0.151.2; `graphql-orm-router-protocol` 0.3.1; `graphql-orm-router` 0.17.0.

- **No action** — ORM/macros 0.191.0 and backup 0.28.1: use
  `Database::read_snapshot_transaction` or its auth-aware counterpart
  to opt in to policy-aware snapshot reads (#831). The optional ORM backup
  adapter refuses restore writes inside the snapshot callback.
  [ORM migration](../../MIGRATION.md#01900-to-01910-read-snapshot-transactions) · [Backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0280-to-0281-read-snapshot-write-refusal)

### workspace-2026.11.21.2

Commit `3111331f3a31` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.21.2)

Packages (changed in bold): **`graphql-orm` 0.190.0, `graphql-orm-macros` 0.190.0**; `graphql-orm-operation-catalog` 0.10.0; `graphql-orm-storage` 0.18.3; `graphql-orm-backup` 0.28.0; `graphql-orm-ai-tool-profiles` 0.27.1; `graphql-orm-ai` 0.151.2; `graphql-orm-router-protocol` 0.3.1; `graphql-orm-router` 0.17.0.

- **Action needed** — ORM/macros 0.190.0: fix any keyset order with an incomplete null-order clause or trailing tokens (#542). [Migration](../../MIGRATION.md#01890-to-01900-generated-query-resolvers)
- **No action** — ORM/macros 0.190.0: generated query resolver emission is shared across writable and read-only entity profiles (#723), and generated queries, Changed subscriptions and the NodeId object field return field errors when required schema data is missing (#542). [Migration](../../MIGRATION.md#01890-to-01900-generated-query-resolvers)
- **No action** — ORM/macros 0.189.0: generated root search qualifies client filter columns with the entity table and keeps native search helper columns distinct from entity columns (#799). [Migration](../../MIGRATION.md#01880-to-01890-root-search-filter-binding)
- **No action** — AI tool profiles 0.27.1: replayable subscriptions reuse compiled plan and condition validators (#543). [Migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0271-subscription-validator-reuse)
- **No action** — AI 0.151.2: skill content protection emits fixed debug reason codes and the proposal registry reuses validators (#543). [Migration](../../crates/graphql-orm-ai/MIGRATION.md#01512-skill-content-protection-diagnostics)

### workspace-2026.11.21.1

Commit `5c92c045f810` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.21.1)

Packages (changed in bold): **`graphql-orm` 0.188.0, `graphql-orm-macros` 0.188.0**; **`graphql-orm-operation-catalog` 0.10.0**; `graphql-orm-storage` 0.18.3; **`graphql-orm-backup` 0.28.0**; **`graphql-orm-ai-tool-profiles` 0.27.0**; **`graphql-orm-ai` 0.151.1**; `graphql-orm-router-protocol` 0.3.1; **`graphql-orm-router` 0.17.0**.

- **Action needed** — ORM/macros 0.188.0: read predicates bind every column to the row it describes: through the table path at the root of a statement (`"records"."owner_id" = ?`) and through an alias that no table or alias in scope has, such as `__gom_row_1`, inside relation, `not_related`, closure and count subqueries. Policies built with the `ReadPredicate` constructors and generated where inputs admit the same rows (#796). Act if a table lacks a column a read policy names (schema drift, an unapplied migration): such a column used to resolve against an outer row, and the read now fails. Act if you implement `ReadVisibilityFilter` by hand: its SQL may now only be a single-row expression (no `SELECT`/`FROM`/`JOIN`/`WITH`/set operators, comments, `U&` forms or adjacent strings; use `related`, `not_related` or closures to read another table), and wherever its predicate is evaluated in a correlated subquery every column must be written as `__gom_self.<column>` with `table_name` returning the table. Act too if a PostgreSQL policy names a mixed-case column declared without quotes, if a policy is near the 1 MiB rendered-size budget, if a table is named `__gom_self`, `__gom_row_<n>`, `__gom_visibility_<n>` or `__gom_closure_<n>`, or if you compare relation-count ordering SQL text. [Migration](../../MIGRATION.md#01870-to-01880-read-predicate-columns-bound-to-their-row) · [changelog](../../CHANGELOG.md#unreleased---ormmacros-01880)

This is the single **breaking release**: every change that breaks hosts or invalidates stored fingerprints, bindings, approvals or sessions. The [migration guide](../../MIGRATION.md#01860-to-01870-breaking-release) has one section for it, in upgrade order; the entry numbers below are that section's.

Part 1, schema and storage:

- **Action needed** — ORM/macros 0.187.0 (1.1): default plans preserve undeclared host tables; lossy type conversions, integrity-removing steps, column constraint removal and retention-purge relaxation require the existing destructive gate, and widening is backend-aware. Re-plan and review pending migrations (#441, #568, #569). [Migration](../../MIGRATION.md#01860-to-01870-breaking-release)
- **Action needed** — ORM/macros 0.187.0 (1.2): re-install PostgreSQL journal recorders; `TRUNCATE` and cascades into tables without recorders fail closed, and live validation detects host-added cascade gaps. Avoid role or database journal-off defaults (#592). [Migration](../../MIGRATION.md#01860-to-01870-breaking-release)
- **Action needed** — AI 0.151.0, ORM/macros 0.187.0 (1.3): apply AI schema module `0.83.0` (three unique indexes); applying a migration refuses repeated unique keys before any DDL, and upgrading an AI store with a legacy webhook-receipt index needs `AiSchemaModule::admit_index_replacements` or explicit destructive admission (#532). [Migration](../../MIGRATION.md#01860-to-01870-breaking-release) · [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01502-to-01510-breaking-release)

Part 2, build configuration and Rust API:

- **Action needed** — ORM/macros 0.187.0, AI 0.151.0 (2.1): the `resolver-case-*`, `argument-case-*` and `field-case-*` features (and AI's `graphql-case-pascal`) are replaced by the `GRAPHQL_ORM_RESOLVER_CASE`, `GRAPHQL_ORM_ARGUMENT_CASE`, `GRAPHQL_ORM_FIELD_CASE` (and `GRAPHQL_ORM_AI_CASE`) build environment variables; names are unchanged (#508). [Migration](../../MIGRATION.md#01860-to-01870-breaking-release)
- **Action needed** — macros 0.187.0 (2.2): the unused `mysql` feature of `graphql-orm-macros` is removed; delete it from feature lists. [Migration](../../MIGRATION.md#01860-to-01870-breaking-release)
- **Action needed** — ORM/macros 0.187.0 (2.3): only for hosts that build a schema from generated roots by hand: install `GeneratedInputValidation`; without it, generated resolvers that take an input object refuse with `INPUT_VALIDATION_REQUIRED` (#753). [Migration](../../MIGRATION.md#01860-to-01870-breaking-release)
- **Action needed** — ORM/macros 0.187.0 (2.4, 2.5): declare the schema page maximum and migrate oversized internal reads, including host `EntityQuery::paginate`/`EntitySearchQuery::paginate` reads, to exact-or-refused paging; resolve client pages in custom resolvers with `resolve_client_page` (#667, #674). [Migration](../../MIGRATION.md#01860-to-01870-breaking-release)
- **Action needed** — ORM/macros 0.187.0 (2.6): add a fallback to exhaustive `SqlValue` matches and handle `Temporal` in host hooks reading date changes (#521). [Migration](../../MIGRATION.md#01860-to-01870-breaking-release)
- **Action needed** — ORM/macros 0.187.0 (2.7): handle `CursorKeyTooLarge` in exhaustive runtime query/relation error matches, and match it instead of `ResourceLimit` plus `detail()` (#580). [Migration](../../MIGRATION.md#01860-to-01870-breaking-release)
- **Action needed** — ORM/macros 0.187.0 (2.8): replace policy-free relation preload methods and direct `RelationLoader` use (prelude import, `new`, hand-built keys, string-key loads) with authorized queries; register the loader in handwritten schemas with `relation_data_loader` (#445). [Migration](../../MIGRATION.md#01860-to-01870-breaking-release)
- **Action needed** — backup 0.28.0 (2.9): deletion results expose snapshot ids, and result/error types are non-exhaustive with a dedicated snapshot admission error. Update literals and exhaustive matches. [Migration](../../MIGRATION.md#01860-to-01870-breaking-release) · [backup migration](../../crates/graphql-orm-backup/MIGRATION.md#0272-to-0280-breaking-release)

Part 3, defaults and behaviour:

- **Action needed** — ORM/macros 0.187.0 (3.1): generated GraphQL bulk writes are narrowed to the caller's read visibility by default; rows a caller may write but not read need a `write_target_prefilter`, and `read_visibility` must not return `Err` for callers whose bulk writes should work. `narrow_bulk_writes_to_read_visibility(false)` opts out. `mssql_snapshot_bulk_write_targets` stays a separate opt-in, off (#752). [Migration](../../MIGRATION.md#01860-to-01870-breaking-release)
- **Action needed** — ORM/macros 0.187.0 (3.2): a `Database` refuses a client page offset above 10,000 with `PAGE_LIMIT_EXCEEDED` by default; opt out with `max_page_offset(None)` or page deeper with keyset cursors (#456). [Migration](../../MIGRATION.md#01860-to-01870-breaking-release)
- **Action needed** — ORM/macros 0.187.0 (3.3): assign public codes to deliberate callback refusals, or opt in to uncoded text exposure per `Database`/schema (#682). [Migration](../../MIGRATION.md#01860-to-01870-breaking-release)
- **Action needed** — ORM/macros 0.187.0 (3.4): only for row policies that negate `ReadPredicate::related`: the relation is three-valued, so its negation no longer admits rows with a NULL key or only UNKNOWN related values; `not_related` is `related(..).not()`, and a relation chain deeper than ten levels cannot be negated (#770). [Migration](../../MIGRATION.md#01860-to-01870-breaking-release)
- **Action needed** — ORM/macros 0.187.0 (3.5): use decimal strings for runtime `RecordVersion` and integer live keys, and regenerate descriptors (#528, item 4). [Migration](../../MIGRATION.md#01860-to-01870-breaking-release)
- **Action needed** — router 0.17.0 (3.6): composed `@authenticated` and `@requiresScopes` are enforced on nested fields, fragments, aliases, interfaces and unions; a refused selection refuses the whole operation before any subgraph request. Released routers never enforced them, so keep subgraph guards (#729, #485). [Migration](../../MIGRATION.md#01860-to-01870-breaking-release) · [router migration](../../crates/graphql-orm-router/MIGRATION.md#0168-to-0170-breaking-release)
- **Action needed** — AI 0.151.0 (3.7): `HighImpact` approvals always require recent MFA; the approval lifetime cap has a 7-day ceiling (#465). [Migration](../../MIGRATION.md#01860-to-01870-breaking-release)

Part 4, fingerprints, bindings, approvals and sessions:

- **Action needed** — ORM/macros 0.187.0, catalogue 0.10.0, AI tool profiles 0.27.0 (4.1): generated-operation fingerprints no longer include the Rust module path; every operation, catalogue and router-export fingerprint changes once. Regenerate exports and manifests and request stale approvals again (#683). [Migration](../../MIGRATION.md#01860-to-01870-breaking-release)
- **Action needed** — AI 0.151.0 (4.2): fixed-broker provider sessions rebind once, then survive catalogue changes; `capability_stale` and `selection_stale` are separate codes (#551). [Migration](../../MIGRATION.md#01860-to-01870-breaking-release) · [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01502-to-01510-breaking-release)
- **Action needed** — AI 0.151.0, AI tool profiles 0.27.0 (4.3): capability broker version 2 (compact signatures and `describe_type`, one entity capability per entity, inverted-index search) and the fixed broker by default for large surfaces, with an opt-out. Host capability policy must decide entity entries (#551). [Migration](../../MIGRATION.md#01860-to-01870-breaking-release) · [tool profiles migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0261-to-0270-breaking-release)

No action:

- **No action** — ORM/macros 0.187.0: opt in per SQL Server pool to native binding for temporal text; review legacy `datetime` storage and comparisons before enabling it (#521). [Migration](../../MIGRATION.md#also-in-this-release-no-action)
- **No action** — ORM/macros 0.187.0: opt-in key-only deletes; review key-existence disclosure before adopting them (#666). [Migration](../../MIGRATION.md#also-in-this-release-no-action)
- **No action** — router 0.17.0: the opt-in `refusalOutcome` setting adds `extensions.outcome: "refused"` to each error of an operation refused before any subgraph request; off by default (#764). [Migration](../../MIGRATION.md#also-in-this-release-no-action)
- **No action** — AI 0.151.0, AI tool profiles 0.27.0: runtime live key inputs compile under default string identities, and the runtime's own keyset windows larger than a host's page maximum are read completely in pages. [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01502-to-01510-breaking-release)
- **No action** — AI 0.151.1: warnings-denied Clippy and Rustdoc lanes pass for `postgres,provider-openai` and `mssql`; the changes are test-only gating and a doc link, with no runtime, API or persistence change (#814). [Migration](../../crates/graphql-orm-ai/MIGRATION.md#01510-to-01511-lint-and-documentation-lanes)

### workspace-2026.11.20.1

Commit `ffd85c8075a7` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.20.1)

Packages (changed in bold): **`graphql-orm` 0.186.0, `graphql-orm-macros` 0.186.0**; `graphql-orm-operation-catalog` 0.9.1; `graphql-orm-storage` 0.18.3; `graphql-orm-backup` 0.27.2; `graphql-orm-ai-tool-profiles` 0.26.1; `graphql-orm-ai` 0.150.2; `graphql-orm-router-protocol` 0.3.1; **`graphql-orm-router` 0.16.8**.

- **No action** — ORM/macros 0.186.0: the owned PostgreSQL test harness waits for TCP readiness before connecting. [Migration](../../MIGRATION.md#01850-to-01860-owned-postgresql-test-readiness)
- **Action needed** — ORM/macros 0.185.0: if you compare generated SQL Server filtered-index DDL, update expected string literals to include the `N` prefix, even for ASCII values. [Migration](../../MIGRATION.md#01830-to-01850-sql-server-filtered-index-literals)
- **No action** — router 0.16.8: the operations runbook records the startup hand-off and ownership rationale, and a few source comments are clearer; no behaviour, configuration or public API changes. [Migration](../../crates/graphql-orm-router/MIGRATION.md#0167-to-0168-operations-documentation)

### workspace-2026.11.19.2

Commit `3e9c34a5fcc9` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.19.2)

Packages (changed in bold): **`graphql-orm` 0.183.0, `graphql-orm-macros` 0.183.0**; **`graphql-orm-operation-catalog` 0.9.1**; **`graphql-orm-storage` 0.18.3**; **`graphql-orm-backup` 0.27.2**; **`graphql-orm-ai-tool-profiles` 0.26.1**; **`graphql-orm-ai` 0.150.2**; **`graphql-orm-router-protocol` 0.3.1**; **`graphql-orm-router` 0.16.7**.

- **No action** — ORM/macros 0.183.0, operation catalog 0.9.1, storage 0.18.3, backup 0.27.2, tool profiles 0.26.1, AI 0.150.2, router protocol 0.3.1 and router 0.16.7: install documentation now points to the workspace package inventory and release manifest, and the dependency directions in the workspace guide match Cargo metadata, checked in CI. [Migration](../../MIGRATION.md#01820-to-01830-install-documentation)
- **Action needed** — ORM/macros 0.182.0: SQL identifier quoting. `quote_identifier`, `render_identifier`, their path forms and the derive macros pass input through unchanged only when it is exactly one well-formed delimited identifier, and quote anything else as one literal name (#782). Act only if code passes an already-quoted qualified path such as `"app"."users"` to a single-identifier function, which should use the `_path` form, declares a `table`/`db_column` part that only looks delimited (or contains NUL), which the derive now refuses, or relies on a path part the old shared splitter read as delimited but the database does not, such as PostgreSQL `[s.t`. Paths are now split with each backend's own delimiters. Introspection reports names that need delimiting (bracketed or dotted SQL Server index and constraint names, PostgreSQL foreign-key targets such as `"Archive"."Parent"`) delimited; act only if you compare introspected names by text. Read predicates over a table-qualified `db_column` now reference its column through aliases, and a qualifier that names another table is refused by the derives at compile time and by read predicates (`AUTHORIZATION_MISCONFIGURED`); on SQL Server the qualifier must match the table's exact case. PostgreSQL now reports every cross-schema foreign-key target with a delimited schema (`"plain_other".target`); act if you compare that text. SQL Server brackets names outside its regular-identifier rule, such as `x²` (#783), and keeps every name it accepted bare byte-identical. [Migration](../../MIGRATION.md#01810-to-01820-sql-identifier-quoting) · [changelog](../../CHANGELOG.md#unreleased---ormmacros-01820)

### workspace-2026.11.19.1

Commit `a6308d55cdcb` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.19.1)

Packages (changed in bold): **`graphql-orm` 0.181.0, `graphql-orm-macros` 0.181.0**; `graphql-orm-operation-catalog` 0.9.0; `graphql-orm-storage` 0.18.2; **`graphql-orm-backup` 0.27.1**; **`graphql-orm-ai-tool-profiles` 0.26.0**; **`graphql-orm-ai` 0.150.1**; `graphql-orm-router-protocol` 0.3.0; **`graphql-orm-router` 0.16.6**.

- **No action** — ORM/macros 0.181.0: the transitive-closure read predicates now work on SQL Server, as a correlated breadth-first search with the same semantics as the CTE form (no DDL). `related_closure_within` accepts at most 64 hops on SQL Server (`READ_PREDICATE_CLOSURE_MSSQL_MAX_DEPTH`); the default bound is 64 everywhere. [Migration](../../MIGRATION.md#01800-to-01810-closure-read-predicates-on-sql-server)
- **Action needed** — ORM/macros 0.181.0: only for read policies over the new composition budget, now refused at build with `AUTHORIZATION_MISCONFIGURED`. The limits per predicate are closures nested more than two deep, over 1 MiB of rendered SQL, or over 256 expression levels. Every backend also limits `CASE` nesting to 10, and relations to 32 nested and 128 in total (9 and 9 on SQL Server), with each closure counting as 16 relations (1 on SQL Server). On SQL Server, the limits are also 75 nested subqueries and 900 weighted levels. Per statement, relation filters and count orderings may add at most 1 MiB and 64 relations (5 on SQL Server), and a generated `orderBy` list may hold 16 terms, so a client cannot multiply a deep policy into an out-of-memory statement. SQL Server plan errors can still fail individual reads and execution time is not bounded: set PostgreSQL `statement_timeout`, and a query timeout and Resource Governor limits on SQL Server. These policies previously rendered oversized statements, overflowed the stack or failed every read. `and`/`or` folds of any length are now flattened and no longer crash rendering. Lists render as balanced pairs, so long generated `or` lists also run on SQLite. [Migration](../../MIGRATION.md#01800-to-01810-closure-read-predicates-on-sql-server)
- **No action** — ORM/macros 0.180.0: new opt-in `mssql_snapshot_bulk_write_targets` (off by default, separate from narrowing) lets narrowed SQL Server bulk writes select targets from snapshots and no longer lock or wait on hidden rows; with it on, the bulk write's transaction is not serializable and a concurrent change to the candidates refuses it with a retryable `SERVICE_UNAVAILABLE`. [Migration](../../MIGRATION.md#01791-to-01800-opt-in-sql-server-snapshot-bulk-write-targets) · [changelog](../../CHANGELOG.md#unreleased---ormmacros-01800)
- **No action** — ORM/macros 0.179.1, backup 0.27.1 and AI 0.150.1: test-owned PostgreSQL containers are memory-capped; no runtime change. [Migration](../../MIGRATION.md#01790-to-01791-test-owned-postgresql-memory-cap) · [backup](../../crates/graphql-orm-backup/MIGRATION.md#0270-to-0271) · [AI](../../crates/graphql-orm-ai/MIGRATION.md#01500-to-01501)
- **No action** — AI 0.150.0 and tool profiles 0.26.0 reuse compiled validators. Existing approvals and durable state values remain compatible. [AI migration](../../crates/graphql-orm-ai/MIGRATION.md#01490-to-01500) · [tool profiles migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0250-to-0260)
- **No action** — Router 0.16.6 shares outbound retrieval, reduces redundant WebSocket encoding and scopes the Hive plugin handoff to startup. [Migration](../../crates/graphql-orm-router/MIGRATION.md#0165-to-0166)

### workspace-2026.11.18.2

Commit `3e15e21135bd` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.18.2)

Packages (changed in bold): **`graphql-orm` 0.179.0, `graphql-orm-macros` 0.179.0**; `graphql-orm-operation-catalog` 0.9.0; **`graphql-orm-storage` 0.18.2**; `graphql-orm-backup` 0.27.0; `graphql-orm-ai-tool-profiles` 0.25.0; `graphql-orm-ai` 0.149.0; `graphql-orm-router-protocol` 0.3.0; **`graphql-orm-router` 0.16.5**.

- **Action needed** — ORM/macros 0.179.0: only for a SQLite name declared with a leading U+FEFF, which is now delimited and keeps the mark. [Migration](../../MIGRATION.md#01770-to-01790-identifier-quoting-and-canonical-json-properties)
- **Action needed** — router 0.16.5: only if your issuer writes `iss` as an array or adds a `crit` header member (even `null`); such bearer tokens are now refused by both the JWKS and `auth-agql` providers, as is a protected header over 8 KiB encoded. [Migration](../../crates/graphql-orm-router/MIGRATION.md#0164-to-0165)
- **No action** — storage 0.18.2: key-validation property tests only.
- **No action** — Router 0.16.4 adds a failed authentication refresh counter to the authenticated metrics response. [Migration](../../crates/graphql-orm-router/MIGRATION.md#0162-to-0164)
- **Action needed** — Storage 0.18.1 returns an I/O error if a local listing cannot verify the reserved directory identity. Callers that previously expected to proceed after such an error must handle it. [Migration](../../crates/graphql-orm-storage/MIGRATION.md#0170-to-0181)
- **No action** — ORM/macros 0.177.0: opt-in `DatabaseBuilder::narrow_bulk_writes_to_read_visibility(true)` narrows generated GraphQL `updateMany`/`deleteMany` targets to the row policy's SQL read visibility (rows outside it are not evaluated, counted or, on PostgreSQL, locked); off by default, bulk writes unchanged. Before enabling: write-only rows need a `write_target_prefilter`, and a `read_visibility` error refuses the bulk write. [migration](../../MIGRATION.md#01760-to-01770-bulk-write-target-visibility-and-coded-dependent-delete-refusals)
- **No action** — ORM/macros 0.177.0: a `dependent_deletes` root delete refusal reports its `errorCode` (`NOT_FOUND`) under `mutation_error_codes`; the error-code reference lists `SUBSCRIPTIONS_NOT_SUPPORTED` and `MUTATION_NOT_ALLOWED_OVER_HTTP_GET` and states that a bulk `errorCode` can be a host refusal's code. [migration](../../MIGRATION.md#01760-to-01770-bulk-write-target-visibility-and-coded-dependent-delete-refusals) · [changelog](../../CHANGELOG.md#unreleased---ormmacros-01770)
- **No action** — Router 0.16.2: wire-test coverage only (a subgraph's `extensions.outcome` passes through); behavior unchanged. [migration](../../crates/graphql-orm-router/MIGRATION.md#0161-to-0162)
- **No action** — Router 0.16.1: Only the wire tests change; router behavior, configuration and public APIs are unchanged. [migration](../../crates/graphql-orm-router/MIGRATION.md#0160-to-0161) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#0161-unreleased)

### workspace-2026.11.18.1

Commit `999e3c02abed` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.18.1)

Packages (changed in bold): **`graphql-orm` 0.176.0, `graphql-orm-macros` 0.176.0**; `graphql-orm-operation-catalog` 0.9.0; `graphql-orm-storage` 0.17.0; `graphql-orm-backup` 0.27.0; `graphql-orm-ai-tool-profiles` 0.25.0; **`graphql-orm-ai` 0.149.0**; `graphql-orm-router-protocol` 0.3.0; `graphql-orm-router` 0.16.0.

- **No action** — ORM/macros 0.176.0: transitive read-policy closures. `ReadPredicate::related_closure` ("some reachable row matches P"), `related_closure_all` ("no reachable row fails P") and `related_closure_within` (an explicit hop bound, at most 1,024; the default is 64) render a recursive CTE on SQLite and PostgreSQL and fail closed on UNKNOWN values, unreachable or ambiguous steps and the depth bound. SQL Server refuses them with `AUTHORIZATION_MISCONFIGURED`. [Migration](../../MIGRATION.md#01750-to-01760-transitive-read-policy-closures)
- **No action** — AI 0.149.0: OpenAI Responses (also xAI and OpenAI-compatible) `response.incomplete` output-limit stops and Ollama `length` stops complete with exact usage and a visible notice, and a cut-off tool request is never run; the conversation bootstrap reads its whole tool-call window, so `reset_required` no longer fires just because a conversation holds more tool calls than the page maximum. No schema change. [Migration](../../crates/graphql-orm-ai/MIGRATION.md#01480-to-01490-output-limit-stops-and-the-bootstrap-tool-call-window) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01490)

### workspace-2026.11.17.4

Commit `917077ed1a4e` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.17.4)

Packages (changed in bold): **`graphql-orm` 0.174.0, `graphql-orm-macros` 0.174.0**; **`graphql-orm-operation-catalog` 0.9.0**; **`graphql-orm-storage` 0.17.0**; **`graphql-orm-backup` 0.27.0**; **`graphql-orm-ai-tool-profiles` 0.25.0**; **`graphql-orm-ai` 0.148.0**; **`graphql-orm-router-protocol` 0.3.0**; **`graphql-orm-router` 0.16.0**.

- **No action** — ORM/macros 0.174.0: read-policy negation. `ReadPredicate::not_related` is the fail-closed "no related row matching P" (NULL keys and UNKNOWN related rows are not admitted); `ReadPredicate::is_null` and `is_not_null` state NULL handling explicitly. `not()` keeps SQL three-valued logic. [Migration](../../MIGRATION.md#01730-to-01740-read-policy-negation)
- **Action needed** — ORM/macros 0.174.0: only for policies that call `.not()` on a predicate that can render the deny fallback `1 = 0`: an empty `in_list` or `or` list, a list over 1,000 operands, or an invalid filter value. Previously, negating such a predicate admitted all rows; it is now refused with `AUTHORIZATION_MISCONFIGURED`. Omit the term when the list is empty, use `is_not_null`, or keep the list within the operand limit. [Migration](../../MIGRATION.md#01730-to-01740-read-policy-negation)
- **Action needed** — ORM/macros 0.173.0: build with Rust 1.97.1 or newer; no data migration. [migration](../../MIGRATION.md#01720-to-01730-process-and-toolchain)
- **Action needed** — ORM/macros 0.173.0 release operations: scoped publication and router distribution require a same-repository merged PR or approved-review URL. [migration](../../MIGRATION.md#01720-to-01730-process-and-toolchain)
- **Action needed** — Operation catalogue 0.9.0: build with Rust 1.97.1 or newer; serialized contracts are unchanged. [changelog](../../CHANGELOG.md#unreleased---ormmacros-01730)
- **Action needed** — Storage 0.17.0: build with Rust 1.97.1 or newer; no data migration. [migration](../../crates/graphql-orm-storage/MIGRATION.md#0170)
- **Action needed** — Backup 0.27.0: build with Rust 1.97.1 or newer; no data migration. [migration](../../crates/graphql-orm-backup/MIGRATION.md#0270)
- **Action needed** — AI tool profiles 0.25.0: build with Rust 1.97.1 or newer; no data migration. [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0250)
- **Action needed** — AI 0.148.0: build with Rust 1.97.1 or newer; no data migration. [migration](../../crates/graphql-orm-ai/MIGRATION.md#01480)
- **Action needed** — Router protocol 0.3.0: build with Rust 1.97.1 or newer; no data migration. [migration](../../crates/graphql-orm-router-protocol/MIGRATION.md#030)
- **Action needed** — Router 0.16.0: build with Rust 1.97.1 or newer; no data migration. [migration](../../crates/graphql-orm-router/MIGRATION.md#0160)

### workspace-2026.11.17.3

Commit `97e5e764bd7c` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.17.3)

Packages (changed in bold): **`graphql-orm` 0.172.0, `graphql-orm-macros` 0.172.0**; **`graphql-orm-operation-catalog` 0.8.1**; `graphql-orm-storage` 0.16.0; `graphql-orm-backup` 0.26.0; `graphql-orm-ai-tool-profiles` 0.24.0; `graphql-orm-ai` 0.147.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.15.5.

- **No action** — ORM/macros 0.172.0, operation catalogue 0.8.1: opt-in client-facing metadata. `schema_roots!(client_metadata: true)` emits a build-time client metadata export (`Changed` carried fields, `lifetime(...)` expiry fields, relationship key mappings); every `schema_roots!` emits `graphql_orm_interpretation_fingerprint(salt)`; the pagination reference states that pages are independent reads (no snapshot token). Without the options, SDL, catalogues and fingerprints are unchanged. [Migration](../../MIGRATION.md#ormmacros-01720-and-operation-catalogue-081-client-facing-metadata)
- **Action needed** — ORM/macros 0.172.0: only for clients of an entity you opt in with `changed_started = true` (its `Changed` event's `Action`, `ChangeKind`, `Id` and `Key` become nullable and it gains `Started`) or `aggregate_source = true` (its aggregate root returns `[<Entity>AggregateResultRow!]!`): regenerate typed client code and any approvals that name those types; and only if your `schema_roots!` scope already defines `graphql_orm_interpretation_fingerprint`: rename it. [Migration](../../MIGRATION.md#ormmacros-01720-and-operation-catalogue-081-client-facing-metadata)
- **No action** — ORM/macros 0.171.0: opt-in client error contract: `SUBSCRIPTION_SELECTION_UNSUPPORTED` for an unstreamable `Changed` selection (`DatabaseBuilder::subscription_selection_unsupported_code`), `extensions.outcome` on generated mutation errors (`DatabaseBuilder::mutation_error_outcome`), and `errorCode` on single-row results of entities declared with `mutation_error_codes`. Nothing changes without them. [Migration](../../MIGRATION.md#01700-to-01710-opt-in-client-error-contract) · [changelog](../../CHANGELOG.md#unreleased---ormmacros-01710)

### workspace-2026.11.17.2

Commit `b3549ce012d8` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.17.2)

Packages (changed in bold): **`graphql-orm` 0.170.0, `graphql-orm-macros` 0.170.0**; `graphql-orm-operation-catalog` 0.8.0; `graphql-orm-storage` 0.16.0; `graphql-orm-backup` 0.26.0; `graphql-orm-ai-tool-profiles` 0.24.0; **`graphql-orm-ai` 0.147.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.15.5.

- **No action** — ORM/macros 0.170.0: generated `schema_builder` helpers refuse a scalar, list or enum sent for an input object, and a variable whose declared type does not fit its position, with `invalid_graphql_input` before any resolver runs. Field arguments are checked; directive arguments are left to async-graphql. Bulk-write filter authority is unchanged and now tested on SQLite and PostgreSQL. [Migration](../../MIGRATION.md#01690-to-01700-input-object-values-on-static-schemas-and-bulk-write-filter-authority)
- **Action needed** — ORM/macros 0.170.0: only for hosts that build a schema from generated roots by hand: add `.extension(graphql_orm::graphql::input_validation::GeneratedInputValidation)`; without it the schema does not get the check. [Migration](../../MIGRATION.md#01690-to-01700-input-object-values-on-static-schemas-and-bulk-write-filter-authority)
- **Action needed** — ORM/macros 0.170.0: only for client documents that place a variable where the GraphQL rule "All Variable Usages Are Allowed" does not admit its declared type (for example a nullable variable without a default at a required argument, or a nullable or null variable in a oneof field). Generated static and runtime GraphQL schemas now refuse such a request with `invalid_graphql_input` instead of running it when its value happened to coerce; declare the variable with the position's type. [Migration](../../MIGRATION.md#01690-to-01700-input-object-values-on-static-schemas-and-bulk-write-filter-authority)
- **Action needed** — AI 0.147.0: apply AI schema module `0.82.0`. Lease recovery now waits a clock-skew grace past expiry (a quarter of the lease TTL, at most 30 s); set `with_lease_recovery_grace(Duration::ZERO)` only if you rely on immediate recovery. Hosts with `store_responses = true` install `OpenAiStoredResponseDeletionService` (bound with `with_provider_profile_id`) and schedule `delete_stored_provider_responses` to delete stored responses after session deletion; a custom `AiAgentRunControl` should delegate `record_retained_provider_response` to `OrmAiRunService`. [Migration](../../crates/graphql-orm-ai/MIGRATION.md#01460-to-01470-lease-grace-provider-stops-and-stored-response-deletion) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01470)
- **No action** — AI 0.147.0: Anthropic `max_tokens`, `model_context_window_exceeded` and `pause_turn` and chat-completions `length` complete metered with a visible notice instead of failing after the spend; dated-snapshot model echoes are accepted unless an Anthropic pin is declared, which stays exact; a provider-file 404 never proves absence. [Migration](../../crates/graphql-orm-ai/MIGRATION.md#01460-to-01470-lease-grace-provider-stops-and-stored-response-deletion)

### workspace-2026.11.17.1

Commit `b6c41d21d3bc` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.17.1)

Packages (changed in bold): **`graphql-orm` 0.169.0, `graphql-orm-macros` 0.169.0**; `graphql-orm-operation-catalog` 0.8.0; `graphql-orm-storage` 0.16.0; `graphql-orm-backup` 0.26.0; `graphql-orm-ai-tool-profiles` 0.24.0; `graphql-orm-ai` 0.146.0; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.15.5**.

- **No action** — ORM/macros 0.169.0: opt-in client page offset bound on every backend (`DatabaseBuilder::max_page_offset`), refused with `PAGE_LIMIT_EXCEEDED`; offsets stay unbounded by default. A SQL Server `DECIMAL(38,38)` value is a decode error instead of a driver panic, and rendered `ALTER COLUMN` keeps a column's collation. [Migration](../../MIGRATION.md#01670-to-01690-sql-server-correctness-and-a-client-offset-bound) · [changelog](../../CHANGELOG.md#unreleased---ormmacros-01690)
- **Action needed** — ORM/macros 0.169.0: only if you read `introspect_mssql_schema`, compare SQL Server `ColumnDef::sql_type`, or hand-made the restore marker table: introspection now returns indexes and no invented `[id]` key, SQL Server key `String` columns are `NVARCHAR(450)`, and `install_restore_marker` checks the marker's primary key and `CHECK` constraint. [Migration](../../MIGRATION.md#01670-to-01690-sql-server-correctness-and-a-client-offset-bound)
- **No action** — Router 0.15.5: Only the wire tests change; router behavior, configuration and public APIs are unchanged. [migration](../../crates/graphql-orm-router/MIGRATION.md#0154-to-0155) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#0155-unreleased)
- **No action** — ORM/macros 0.167.0: test-only; the macros unit tests no longer assume the SQLite backend [migration](../../MIGRATION.md#ormmacros-01670-test-only-backend-agnostic-macros-unit-tests)

### workspace-2026.11.16.4

Commit `9674f5c71677` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.16.4)

Packages (changed in bold): **`graphql-orm` 0.166.0, `graphql-orm-macros` 0.166.0**; `graphql-orm-operation-catalog` 0.8.0; `graphql-orm-storage` 0.16.0; `graphql-orm-backup` 0.26.0; **`graphql-orm-ai-tool-profiles` 0.24.0**; **`graphql-orm-ai` 0.146.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.15.4.

- **No action** — ORM/macros 0.166.0: opt-in dependent-delete effect verification and transaction-bound row limits; unsupported plans refuse [migration](../../MIGRATION.md#ormmacros-01660-guarded-dependent-deletes)
- **No action** — AI 0.146.0: delivery selection stays unchanged unless the host opts into `prefer_fixed_broker_for_large_surfaces`; opting in requires a retained-session rebind [migration](../../crates/graphql-orm-ai/MIGRATION.md#01450-to-01460-capability-scale) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01460)
- **No action** — AI 0.146.0: fixed-broker `describe` returns each repeated input type once under `planSchema.types`; execute arguments and fingerprints are unchanged [migration](../../crates/graphql-orm-ai/MIGRATION.md#01450-to-01460-capability-scale) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01460)
- **No action** — AI 0.146.0: opt-in reviewed static read tools behind the fixed broker, host-held epoch anchor for file-level restores, and dependent-effect policy for generated deletes [migration](../../crates/graphql-orm-ai/MIGRATION.md#01450-to-01460-capability-scale) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01460)
- **No action** — Tool profiles 0.24.0: one oversized generated root is excluded and reported instead of failing its target; opt-in strict query roots; shared type dictionary rendering; precomputed search terms [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0230-to-0240-capability-scale) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#unreleased---0240)

### workspace-2026.11.16.3

Commit `cd8072d8e576` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.16.3)

Packages (changed in bold): **`graphql-orm` 0.165.0, `graphql-orm-macros` 0.165.0**; `graphql-orm-operation-catalog` 0.8.0; `graphql-orm-storage` 0.16.0; **`graphql-orm-backup` 0.26.0**; `graphql-orm-ai-tool-profiles` 0.23.0; `graphql-orm-ai` 0.145.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.15.4.

- **Action needed** — ORM/macros 0.165.0: MSSQL hosts must install the canonical restore marker table (`MssqlPool::install_restore_marker()` on an external-writable pool) and grant the runtime role SELECT on it; until then every statement is refused with `RestoreStateUnavailable`, which names the missing install or grant (it is not `RestoreInProgress`). Hosts restoring runtime search must backfill after restore; ignored field-write denials now preserve stored values. [Migration](../../MIGRATION.md#01640-to-01650-atomic-restore-search-reset-and-kept-values-on-ignored-denials) · [changelog](../../CHANGELOG.md#unreleased---ormmacros-01650-backup-0260)
- **No action** — ORM/macros 0.165.0: SQLite and PostgreSQL snapshot restores now commit atomically. [Migration](../../MIGRATION.md#01640-to-01650-atomic-restore-search-reset-and-kept-values-on-ignored-denials)
- **Action needed** — Backup 0.26.0: opt in to host-held snapshot records and record snapshot ids before deletion to prevent replay of pruned snapshots. Existing APIs remain source compatible (**No action** to keep compiling). [Migration](../../crates/graphql-orm-backup/MIGRATION.md#to-0260-host-held-snapshot-records) · [changelog](../../crates/graphql-orm-backup/CHANGELOG.md)

### workspace-2026.11.16.2

Commit `a59874e8973f` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.16.2)

Packages (changed in bold): **`graphql-orm` 0.164.0, `graphql-orm-macros` 0.164.0**; `graphql-orm-operation-catalog` 0.8.0; **`graphql-orm-storage` 0.16.0**; **`graphql-orm-backup` 0.25.0**; `graphql-orm-ai-tool-profiles` 0.23.0; `graphql-orm-ai` 0.145.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.15.4.

- **No action** — ORM/macros 0.164.0: opt-in page-limit refusal and declared maxima with schema-local complexity bounds; existing `PaginationConfig` literals remain valid. See [migration details](../../MIGRATION.md#01630-to-01640-page-limits-64-bit-identities-cursor-keys-and-subscription-lag).
- **No action** — ORM/macros 0.164.0: per-read keyset and authorized-scan maxima through `EntityQuery::with_max_limit`. See [migration details](../../MIGRATION.md#01630-to-01640-page-limits-64-bit-identities-cursor-keys-and-subscription-lag).
- **No action** — ORM/macros 0.164.0: opt-in runtime 64-bit identity strings. See [migration details](../../MIGRATION.md#01630-to-01640-page-limits-64-bit-identities-cursor-keys-and-subscription-lag).
- **Action needed** — ORM/macros 0.164.0: only if you match the codes for a cursor key that is too long: runtime GraphQL returns `cursor_key_too_large` instead of `invalid_request` or `invalid_cursor`, and host errors return `ResourceLimit` with `detail() == Some("cursor_key_too_large")` instead of `InvalidRequest`; error enums stay source-compatible. See [migration details](../../MIGRATION.md#01630-to-01640-page-limits-64-bit-identities-cursor-keys-and-subscription-lag).
- **Action needed** — ORM/macros 0.164.0: clients expecting immediate subscription lag termination must allow termination at the next authority tick. See [migration details](../../MIGRATION.md#01630-to-01640-page-limits-64-bit-identities-cursor-keys-and-subscription-lag).
- **Action needed** — Storage 0.16.0 / Backup 0.25.0: Windows hosts only. `LocalStorageBackend::new`, `LocalBackupRepository::new` and `LocalBackupRepository::open_existing` no longer exist on Windows; call `LocalStorageBackend::new_trusted_windows_root`, `LocalBackupRepository::new_trusted_windows_root` or `LocalBackupRepository::open_existing_trusted_windows_root` only for a host-protected tree (links are not enforced as a security boundary in that mode). On Unix, a failed fallback-publication rollback is a non-retryable, outcome-unknown error [migration](../../crates/graphql-orm-storage/MIGRATION.md#0150-to-0160-local-links-listing-pages-and-canonical-keys) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#0160-unreleased)
- **No action** — ORM/macros 0.163.0: hand-emitted wrapper objects reduce compile cost; generated SDL, catalogues and fingerprints are unchanged [migration](../../MIGRATION.md#01590-to-01630-wrapper-object-compile-cost) · [changelog](../../CHANGELOG.md#unreleased---ormmacros-01630)
- **Action needed** — Storage 0.16.0: Unix local storage refuses filesystem links and hard-linked files below its root, resolving every operation relative to held directory handles; only for roots that contain links or hard links [migration](../../crates/graphql-orm-storage/MIGRATION.md#0150-to-0160-local-links-listing-pages-and-canonical-keys) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#0160-unreleased)
- **Action needed** — Storage 0.16.0: a local listing page can hold fewer keys than its limit while it returns a continuation; only for code that calls `list_blobs_page` directly and stops at a short page [migration](../../crates/graphql-orm-storage/MIGRATION.md#0150-to-0160-local-links-listing-pages-and-canonical-keys) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#0160-unreleased)
- **No action** — Storage 0.16.0: opt-in canonical keys for SMB and local targets (`validate_canonical_blob_key`, `with_canonical_keys`); `content_type` is ignored on local and SMB, now documented [migration](../../crates/graphql-orm-storage/MIGRATION.md#0150-to-0160-local-links-listing-pages-and-canonical-keys) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#0160-unreleased)
- **Action needed** — Backup 0.25.0: storage 0.16.0; only for local repositories whose root contains links or hard links [migration](../../crates/graphql-orm-backup/MIGRATION.md#to-0250-storage-0160) · [changelog](../../crates/graphql-orm-backup/CHANGELOG.md#0250-unreleased)

### workspace-2026.11.16.1

Commit `1a4706bd119a` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.16.1)

Packages (changed in bold): **`graphql-orm` 0.162.0, `graphql-orm-macros` 0.162.0**; `graphql-orm-operation-catalog` 0.8.0; `graphql-orm-storage` 0.15.0; `graphql-orm-backup` 0.23.0; `graphql-orm-ai-tool-profiles` 0.23.0; `graphql-orm-ai` 0.145.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.15.4.

- **No action** — ORM/macros 0.162.0: context-bound authorized pages for handwritten resolvers (`EntityQuery::fetch_authorized_page`); additive [migration](../../MIGRATION.md#01620-context-bound-authorized-pages) · [changelog](../../CHANGELOG.md#unreleased---ormmacros-01620)

### workspace-2026.11.15.6

Commit `5cf776710c8e` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.15.6)

Packages (changed in bold): **`graphql-orm` 0.159.0, `graphql-orm-macros` 0.159.0**; `graphql-orm-operation-catalog` 0.8.0; **`graphql-orm-storage` 0.15.0**; **`graphql-orm-backup` 0.23.0**; `graphql-orm-ai-tool-profiles` 0.23.0; `graphql-orm-ai` 0.145.0; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.15.4**.

- **Action needed** — ORM/macros 0.159.0: PostgreSQL table-name case [migration](../../MIGRATION.md#01580-to-01590-postgresql-table-name-case) · [changelog](../../CHANGELOG.md#unreleased---ormmacros-01590)
- **No action** — Storage 0.15.0: bounded SMB destructor cleanup [migration](../../crates/graphql-orm-storage/MIGRATION.md#0140-to-0150-bounded-smb-destructor-cleanup) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#0150-unreleased)
- **No action** — Backup 0.23.0: PostgreSQL mixed-case table restore [migration](../../crates/graphql-orm-backup/MIGRATION.md#to-0230-postgresql-mixed-case-table-restore) · [changelog](../../crates/graphql-orm-backup/CHANGELOG.md#0230-unreleased)
- **No action** — Router 0.15.4: Only the wire tests change; router behavior, configuration and public APIs are unchanged. [migration](../../crates/graphql-orm-router/MIGRATION.md#0153-to-0154) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#0154-unreleased)

### workspace-2026.11.15.5

Commit `c3d111af7713` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.15.5)

Packages (changed in bold): **`graphql-orm` 0.158.0, `graphql-orm-macros` 0.158.0**; `graphql-orm-operation-catalog` 0.8.0; `graphql-orm-storage` 0.14.0; `graphql-orm-backup` 0.22.0; `graphql-orm-ai-tool-profiles` 0.23.0; **`graphql-orm-ai` 0.145.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.15.3.

- **Action needed** — ORM/macros 0.158.0: runtime budget, search helper names and typed refusals [migration](../../MIGRATION.md#01570-to-01580-runtime-budget-search-helper-names-and-typed-refusals) · [changelog](../../CHANGELOG.md#unreleased---ormmacros-01580)
- **Action needed** — AI 0.145.0: entity references [migration](../../crates/graphql-orm-ai/MIGRATION.md#01440-to-01450-entity-references) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01450)

### workspace-2026.11.15.4

Commit `ada47f002d37` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.15.4)

Packages (changed in bold): `graphql-orm` 0.157.0, `graphql-orm-macros` 0.157.0; `graphql-orm-operation-catalog` 0.8.0; **`graphql-orm-storage` 0.14.0**; **`graphql-orm-backup` 0.22.0**; `graphql-orm-ai-tool-profiles` 0.23.0; **`graphql-orm-ai` 0.144.0**; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.15.3**.

- **No action** — Storage 0.14.0: cancel-safe SMB handle close [migration](../../crates/graphql-orm-storage/MIGRATION.md#0130-to-0140-cancel-safe-smb-handle-close) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#0140-unreleased)
- **No action** — Backup 0.22.0: storage 0.14.0 [migration](../../crates/graphql-orm-backup/MIGRATION.md#to-0220-storage-0140) · [changelog](../../crates/graphql-orm-backup/CHANGELOG.md#0220-unreleased)
- **Action needed** — AI 0.144.0: AI follow-ups [migration](../../crates/graphql-orm-ai/MIGRATION.md#01430-to-01440-ai-follow-ups) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01440)
- **No action** — Router 0.15.3: Node lookups no longer hold a plugin context read lock while they execute. [migration](../../crates/graphql-orm-router/MIGRATION.md#0152-to-0153) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#0153-unreleased)

### workspace-2026.11.15.3

Commit `c19507c2c37b` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.15.3)

Packages (changed in bold): **`graphql-orm` 0.157.0, `graphql-orm-macros` 0.157.0**; `graphql-orm-operation-catalog` 0.8.0; `graphql-orm-storage` 0.13.0; `graphql-orm-backup` 0.21.0; `graphql-orm-ai-tool-profiles` 0.23.0; `graphql-orm-ai` 0.143.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.15.2.

- **Action needed** — ORM/macros 0.157.0: migrations, change journal and retention [migration](../../MIGRATION.md#01560-to-01570-migrations-change-journal-and-retention) · [changelog](../../CHANGELOG.md#unreleased---ormmacros-01570)

### workspace-2026.11.15.2

Commit `122c48812582` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.15.2)

Packages (changed in bold): **`graphql-orm` 0.156.0, `graphql-orm-macros` 0.156.0**; `graphql-orm-operation-catalog` 0.8.0; **`graphql-orm-storage` 0.13.0**; **`graphql-orm-backup` 0.21.0**; `graphql-orm-ai-tool-profiles` 0.23.0; **`graphql-orm-ai` 0.143.0**; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.15.2**.

- **Action needed** — ORM/macros 0.156.0: queries, filters and relation loading [migration](../../MIGRATION.md#01550-to-01560-queries-filters-and-relation-loading) · [changelog](../../CHANGELOG.md#unreleased---ormmacros-01560)
- **Action needed** — ORM/macros 0.155.0: runtime GraphQL guard and row-level security [migration](../../MIGRATION.md#01520-to-01550-runtime-graphql-guard-and-row-level-security) · [changelog](../../CHANGELOG.md#unreleased)
- **Action needed** — ORM/macros 0.152.0: batched row-security probe [migration](../../MIGRATION.md#01510-to-01520-batched-row-security-probe) · [changelog](../../CHANGELOG.md#unreleased---ormmacros-01520-ai-01430)
- **Action needed** — ORM/macros 0.151.0: SQL Server correctness [migration](../../MIGRATION.md#01490-to-01510-sql-server-correctness) · [changelog](../../CHANGELOG.md#unreleased)
- **Action needed** — Storage 0.13.0: SMB sweep, error retryability and messages [migration](../../crates/graphql-orm-storage/MIGRATION.md#0120-to-0130-smb-sweep-error-retryability-and-messages) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#0130-unreleased)
- **Action needed** — Storage 0.12.0: S3 conditional creates, key errors, SMB configuration [migration](../../crates/graphql-orm-storage/MIGRATION.md#0110-to-0120-s3-conditional-creates-key-errors-smb-configuration) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#0120-unreleased)
- **Action needed** — Backup 0.21.0: storage 0.13.0 [migration](../../crates/graphql-orm-backup/MIGRATION.md#to-0210-storage-0130) · [changelog](../../crates/graphql-orm-backup/CHANGELOG.md#0210-unreleased)
- **Action needed** — Backup 0.19.0: storage 0.12.0 [migration](../../crates/graphql-orm-backup/MIGRATION.md#0180-to-0190-storage-0120) · [changelog](../../crates/graphql-orm-backup/CHANGELOG.md#0190-unreleased)
- **Action needed** — AI 0.143.0: runtime and provider bug batch [migration](../../crates/graphql-orm-ai/MIGRATION.md#01420-to-01430-runtime-and-provider-bug-batch) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01430)
- **No action** — Router 0.15.2: Established WebSocket operations can resume following role-authority refresh without an intermittent policy-context lock stall. [migration](../../crates/graphql-orm-router/MIGRATION.md#0151-to-0152) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#0152-unreleased)
- **No action** — Router 0.15.1: Test fixture stability only; no consumer migration is required. [migration](../../crates/graphql-orm-router/MIGRATION.md#0150-to-0151) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#0151-unreleased)

### workspace-2026.11.14.2

Commit `ea52751aa823` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.14.2)

Packages (changed in bold): **`graphql-orm` 0.149.0, `graphql-orm-macros` 0.149.0**; **`graphql-orm-operation-catalog` 0.8.0**; `graphql-orm-storage` 0.11.0; `graphql-orm-backup` 0.18.0; **`graphql-orm-ai-tool-profiles` 0.23.0**; **`graphql-orm-ai` 0.142.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.15.0.

- **Action needed** — ORM/macros 0.149.0: host-only generated input contracts [migration](../../MIGRATION.md#01470-to-01490-host-only-generated-input-contracts) · [changelog](../../CHANGELOG.md#unreleased)
- **Action needed** — Operation catalogue 0.8.0: generated catalogue trust boundary [migration](../../MIGRATION.md#operation-catalogue-080-breaking-generated-catalogue-trust-boundary) · [changelog](../../CHANGELOG.md#unreleased)
- **Action needed** — AI tool profiles 0.23.0: explicit handwritten input disclosure [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0220-to-0230-explicit-handwritten-input-disclosure) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#unreleased---0230)
- **Action needed** — AI 0.142.0: exact tool registration and derived control-plane roots [migration](../../crates/graphql-orm-ai/MIGRATION.md#01400-to-01420-exact-tool-registration-and-derived-control-plane-roots) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01420)

### workspace-2026.11.14.1

Commit `ee2811173f76` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.14.1)

Packages (changed in bold): **`graphql-orm` 0.147.0, `graphql-orm-macros` 0.147.0**; `graphql-orm-operation-catalog` 0.7.4; `graphql-orm-storage` 0.11.0; **`graphql-orm-backup` 0.18.0**; `graphql-orm-ai-tool-profiles` 0.22.0; **`graphql-orm-ai` 0.140.0**; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.15.0**.

- **Action needed** — ORM/macros 0.147.0: write paths, hooks and authority [migration](../../MIGRATION.md#01440-to-01470-write-paths-hooks-and-authority) · [changelog](../../CHANGELOG.md#unreleased)
- **No action** — ORM/macros 0.144.0: Test infrastructure only: no API or data migration required. [migration](../../MIGRATION.md#graphql-orm-01440) · [changelog](../../CHANGELOG.md#unreleased)
- **No action** — ORM/macros 0.144.0: Test infrastructure only: no API or data migration required. [migration](../../MIGRATION.md#graphql-orm-macros-01440) · [changelog](../../CHANGELOG.md#unreleased)
- **No action** — Backup 0.18.0: Test infrastructure only: no API or data migration required. [migration](../../crates/graphql-orm-backup/MIGRATION.md#graphql-orm-backup-0180) · [changelog](../../crates/graphql-orm-backup/CHANGELOG.md#0180-unreleased)
- **No action** — AI 0.140.0: Test infrastructure only: no API or data migration required. [migration](../../crates/graphql-orm-ai/MIGRATION.md#graphql-orm-ai-01400)
- **Action needed** — Router 0.15.0: router hardening [migration](../../crates/graphql-orm-router/MIGRATION.md#0140-to-0150-router-hardening) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#0150-unreleased)

### workspace-2026.11.13.13

Commit `c4508478b355` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.13.13)

Packages (changed in bold): **`graphql-orm` 0.143.0, `graphql-orm-macros` 0.143.0**; `graphql-orm-operation-catalog` 0.7.4; `graphql-orm-storage` 0.11.0; `graphql-orm-backup` 0.17.0; `graphql-orm-ai-tool-profiles` 0.22.0; **`graphql-orm-ai` 0.139.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.14.0.

- **Action needed** — ORM/macros 0.143.0: one authorization contract [migration](../../MIGRATION.md#01410-to-01430-one-authorization-contract) · [changelog](../../CHANGELOG.md#unreleased)
- **Action needed** — AI 0.139.0: custody of the crate's own records under a host field policy [migration](../../crates/graphql-orm-ai/MIGRATION.md#01380-to-01390-custody-of-the-crates-own-records-under-a-host-field-policy) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01390)

### workspace-2026.11.13.12

Commit `0c417846063a` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.13.12)

Packages (changed in bold): `graphql-orm` 0.141.0, `graphql-orm-macros` 0.141.0; `graphql-orm-operation-catalog` 0.7.4; `graphql-orm-storage` 0.11.0; `graphql-orm-backup` 0.17.0; `graphql-orm-ai-tool-profiles` 0.22.0; **`graphql-orm-ai` 0.138.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.14.0.

- **Action needed** — AI 0.138.0: Apply `AiSchemaModule` version `0.78.0` with the normal module migration. [migration](../../crates/graphql-orm-ai/MIGRATION.md#01370-to-01380) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01380)

### workspace-2026.11.13.11

Commit `a5211243ce7c` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.13.11)

Packages (changed in bold): **`graphql-orm` 0.141.0, `graphql-orm-macros` 0.141.0**; `graphql-orm-operation-catalog` 0.7.4; `graphql-orm-storage` 0.11.0; `graphql-orm-backup` 0.17.0; `graphql-orm-ai-tool-profiles` 0.22.0; `graphql-orm-ai` 0.136.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.14.0.

- **Action needed** — ORM/macros 0.141.0: write transforms fail closed [migration](../../MIGRATION.md#01390-to-01410-write-transforms-fail-closed) · [changelog](../../CHANGELOG.md#unreleased)

### workspace-2026.11.13.10

Commit `aab573d4fcf3` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.13.10)

Packages (changed in bold): **`graphql-orm` 0.139.0, `graphql-orm-macros` 0.139.0**; **`graphql-orm-operation-catalog` 0.7.4**; `graphql-orm-storage` 0.11.0; `graphql-orm-backup` 0.17.0; `graphql-orm-ai-tool-profiles` 0.22.0; `graphql-orm-ai` 0.136.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.14.0.

- **Action needed** — ORM/macros 0.139.0: optional stable entity identity [migration](../../MIGRATION.md#01370-to-01390-optional-stable-entity-identity) · [changelog](../../CHANGELOG.md#unreleased)
- **No action** — Operation catalogue 0.7.4: ORM and macros 0.139.0 , catalogue 0.7.4: add optional `stable_type_id` on entity declarations to preserve the entity identity input across Rust module or crate moves … [changelog](../../CHANGELOG.md#unreleased)

### workspace-2026.11.13.9

Commit `19e42ca447f5` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.13.9)

Packages (changed in bold): **`graphql-orm` 0.137.0, `graphql-orm-macros` 0.137.0**; `graphql-orm-operation-catalog` 0.7.3; `graphql-orm-storage` 0.11.0; `graphql-orm-backup` 0.17.0; `graphql-orm-ai-tool-profiles` 0.22.0; `graphql-orm-ai` 0.136.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.14.0.

- **No action** — ORM/macros 0.137.0: smaller generated update code [migration](../../MIGRATION.md#01360-to-01370-smaller-generated-update-code) · [changelog](../../CHANGELOG.md#unreleased)

### workspace-2026.11.13.8

Commit `0c53b3846d39` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.13.8)

Packages (changed in bold): **`graphql-orm` 0.136.0, `graphql-orm-macros` 0.136.0**; `graphql-orm-operation-catalog` 0.7.3; `graphql-orm-storage` 0.11.0; **`graphql-orm-backup` 0.17.0**; `graphql-orm-ai-tool-profiles` 0.22.0; `graphql-orm-ai` 0.136.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.14.0.

- **Action needed** — ORM/macros 0.136.0: administrative backup and search reads [migration](../../MIGRATION.md#01330-to-01360-administrative-backup-and-search-reads) · [changelog](../../CHANGELOG.md#unreleased)
- **Action needed** — Backup 0.17.0: snapshot consistency and repository identity [migration](../../crates/graphql-orm-backup/MIGRATION.md#0160-to-0170-snapshot-consistency-and-repository-identity) · [changelog](../../crates/graphql-orm-backup/CHANGELOG.md#0170-unreleased)

### workspace-2026.11.13.7

Commit `cc95df949030` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.13.7)

Packages (changed in bold): `graphql-orm` 0.133.0, `graphql-orm-macros` 0.133.0; `graphql-orm-operation-catalog` 0.7.3; `graphql-orm-storage` 0.11.0; `graphql-orm-backup` 0.16.0; `graphql-orm-ai-tool-profiles` 0.22.0; `graphql-orm-ai` 0.136.0; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.14.0**.

- **Action needed** — Router 0.14.0: persisted documents [migration](../../crates/graphql-orm-router/MIGRATION.md#0130-to-0140-persisted-documents) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#0140-unreleased)

### workspace-2026.11.13.6

Commit `add584ea9802` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.13.6)

Packages (changed in bold): **`graphql-orm` 0.133.0, `graphql-orm-macros` 0.133.0**; `graphql-orm-operation-catalog` 0.7.3; `graphql-orm-storage` 0.11.0; `graphql-orm-backup` 0.16.0; `graphql-orm-ai-tool-profiles` 0.22.0; **`graphql-orm-ai` 0.136.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.13.0.

- **Action needed** — ORM/macros 0.133.0: reserved runtime table names [migration](../../MIGRATION.md#01320-to-01330-reserved-runtime-table-names) · [changelog](../../CHANGELOG.md#unreleased)
- **Action needed** — ORM/macros 0.133.0: repository limits and offsets count visible rows [migration](../../MIGRATION.md#01320-to-01330-repository-limits-and-offsets-count-visible-rows) · [changelog](../../CHANGELOG.md#unreleased)
- **No action** — AI 0.136.0: ORM 0.133.0 reserved runtime table names [migration](../../crates/graphql-orm-ai/MIGRATION.md#01350-to-01360-orm-01330-reserved-runtime-table-names) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01360)

### workspace-2026.11.13.5

Commit `36ff8e4c01be` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.13.5)

Packages (changed in bold): **`graphql-orm` 0.132.0, `graphql-orm-macros` 0.132.0**; `graphql-orm-operation-catalog` 0.7.3; `graphql-orm-storage` 0.11.0; `graphql-orm-backup` 0.16.0; `graphql-orm-ai-tool-profiles` 0.22.0; `graphql-orm-ai` 0.135.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.13.0.

- **Action needed** — ORM/macros 0.132.0: PostgreSQL catalog reads [migration](../../MIGRATION.md#01310-to-01320-postgresql-catalog-reads) · [changelog](../../CHANGELOG.md#01320)

### workspace-2026.11.13.4

Commit `3c06a16c3c36` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.13.4)

Packages (changed in bold): **`graphql-orm` 0.131.0, `graphql-orm-macros` 0.131.0**; `graphql-orm-operation-catalog` 0.7.3; `graphql-orm-storage` 0.11.0; `graphql-orm-backup` 0.16.0; `graphql-orm-ai-tool-profiles` 0.22.0; `graphql-orm-ai` 0.135.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.13.0.

- **Action needed** — ORM/macros 0.131.0: native search column collisions [migration](../../MIGRATION.md#01300-to-01310-native-search-column-collisions) · [changelog](../../CHANGELOG.md#01310)

### workspace-2026.11.13.3

Commit `f479a9410a3f` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.13.3)

Packages (changed in bold): **`graphql-orm` 0.130.0, `graphql-orm-macros` 0.130.0**; `graphql-orm-operation-catalog` 0.7.3; `graphql-orm-storage` 0.11.0; `graphql-orm-backup` 0.16.0; `graphql-orm-ai-tool-profiles` 0.22.0; `graphql-orm-ai` 0.135.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.13.0.

- **Action needed** — ORM/macros 0.130.0: fail-closed authority defaults [migration](../../MIGRATION.md#01290-to-01300-fail-closed-authority-defaults) · [changelog](../../CHANGELOG.md#01300)

### workspace-2026.11.13.2

Commit `de242a4b1ab0` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.13.2)

Packages (changed in bold): `graphql-orm` 0.129.0, `graphql-orm-macros` 0.129.0; `graphql-orm-operation-catalog` 0.7.3; **`graphql-orm-storage` 0.11.0**; **`graphql-orm-backup` 0.16.0**; `graphql-orm-ai-tool-profiles` 0.22.0; `graphql-orm-ai` 0.135.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.13.0.

- **Action needed** — Storage 0.11.0: SMB signing, conditional-create outcomes, S3 messages [migration](../../crates/graphql-orm-storage/MIGRATION.md#0100-to-0110-smb-signing-conditional-create-outcomes-s3-messages) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#0110-unreleased)
- **Action needed** — Backup 0.16.0: storage 0.11.0 [migration](../../crates/graphql-orm-backup/MIGRATION.md#0150-to-0160-storage-0110) · [changelog](../../crates/graphql-orm-backup/CHANGELOG.md#0160-unreleased)

### workspace-2026.11.13.1

Commit `7da7ebf68260` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.13.1)

Packages (changed in bold): `graphql-orm` 0.129.0, `graphql-orm-macros` 0.129.0; `graphql-orm-operation-catalog` 0.7.3; `graphql-orm-storage` 0.10.0; `graphql-orm-backup` 0.15.0; `graphql-orm-ai-tool-profiles` 0.22.0; **`graphql-orm-ai` 0.135.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.13.0.

- **Action needed** — AI 0.135.0: An upload body longer than its ticket's expected byte count now fails as soon as it passes that count, instead of after it has been stored. [migration](../../crates/graphql-orm-ai/MIGRATION.md#01340-to-01350) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01350)

### workspace-2026.11.12.7

Commit `54026ef442cc` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.12.7)

Packages (changed in bold): **`graphql-orm` 0.129.0, `graphql-orm-macros` 0.129.0**; `graphql-orm-operation-catalog` 0.7.3; `graphql-orm-storage` 0.10.0; `graphql-orm-backup` 0.15.0; `graphql-orm-ai-tool-profiles` 0.22.0; `graphql-orm-ai` 0.134.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.13.0.

- **Action needed** — ORM/macros 0.129.0: field authority for filters, ordering, search and relation targets [migration](../../MIGRATION.md#01280-to-01290-field-authority-for-filters-ordering-search-and-relation-targets) · [changelog](../../CHANGELOG.md#01290)

### workspace-2026.11.12.6

Commit `98468e81a991` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.12.6)

Packages (changed in bold): `graphql-orm` 0.128.0, `graphql-orm-macros` 0.128.0; `graphql-orm-operation-catalog` 0.7.3; `graphql-orm-storage` 0.10.0; `graphql-orm-backup` 0.15.0; `graphql-orm-ai-tool-profiles` 0.22.0; `graphql-orm-ai` 0.134.0; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.13.0**.

- **Action needed** — Router 0.13.0: outbound transport and admin authentication [migration](../../crates/graphql-orm-router/MIGRATION.md#0120-to-0130-outbound-transport-and-admin-authentication) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#0130-unreleased)

### workspace-2026.11.12.5

Commit `20acaf08b8ee` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.12.5)

Packages (changed in bold): **`graphql-orm` 0.128.0, `graphql-orm-macros` 0.128.0**; `graphql-orm-operation-catalog` 0.7.3; `graphql-orm-storage` 0.10.0; `graphql-orm-backup` 0.15.0; `graphql-orm-ai-tool-profiles` 0.22.0; **`graphql-orm-ai` 0.134.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.12.0.

- **Action needed** — ORM/macros 0.128.0: repository limits are exact or refused [migration](../../MIGRATION.md#01270-to-01280-repository-limits-are-exact-or-refused) · [changelog](../../CHANGELOG.md#01280)
- **Action needed** — ORM/macros 0.128.0: SQL Server encryption and pool defaults [migration](../../MIGRATION.md#01270-to-01280-sql-server-encryption-and-pool-defaults) · [changelog](../../CHANGELOG.md#01280)
- **No action** — AI 0.134.0: internal reads honour their own bounds [migration](../../crates/graphql-orm-ai/MIGRATION.md#01330-to-01340-internal-reads-honour-their-own-bounds) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01340)

### workspace-2026.11.12.4

Commit `0d9d968b983f` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.12.4)

Packages (changed in bold): `graphql-orm` 0.127.0, `graphql-orm-macros` 0.127.0; `graphql-orm-operation-catalog` 0.7.3; **`graphql-orm-storage` 0.10.0**; **`graphql-orm-backup` 0.15.0**; `graphql-orm-ai-tool-profiles` 0.22.0; `graphql-orm-ai` 0.133.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.12.0.

- **Action needed** — Storage 0.10.0: SMB 3.1.1 minimum, reserved namespace, string prefixes [migration](../../crates/graphql-orm-storage/MIGRATION.md#093-to-0100-smb-311-minimum-reserved-namespace-string-prefixes) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#0100-unreleased)
- **Action needed** — Backup 0.15.0: storage 0.10.0 [migration](../../crates/graphql-orm-backup/MIGRATION.md#0140-to-0150-storage-0100) · [changelog](../../crates/graphql-orm-backup/CHANGELOG.md#0150-unreleased)

### workspace-2026.11.12.3

Commit `da1782bfe2c3` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.12.3)

Packages (changed in bold): **`graphql-orm` 0.127.0, `graphql-orm-macros` 0.127.0**; `graphql-orm-operation-catalog` 0.7.3; **`graphql-orm-storage` 0.9.3**; `graphql-orm-backup` 0.14.0; `graphql-orm-ai-tool-profiles` 0.22.0; `graphql-orm-ai` 0.133.0; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.12.0**.

- **Action needed** — ORM/macros 0.127.0: repository callers keep public hook refusal codes [migration](../../MIGRATION.md#01260-to-01270-repository-callers-keep-public-hook-refusal-codes) · [changelog](../../CHANGELOG.md#01270)
- **No action** — Storage 0.9.3: digest-pinned managed Samba fixture [migration](../../crates/graphql-orm-storage/MIGRATION.md#092-to-093-digest-pinned-managed-samba-fixture) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#093-unreleased)
- **No action** — Router 0.12.0: opt-in byte routes [migration](../../crates/graphql-orm-router/MIGRATION.md#0110-to-0120-opt-in-byte-routes) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#0120-unreleased)

### workspace-2026.11.12.2

Commit `3f002bcbcebe` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.12.2)

Packages (changed in bold): **`graphql-orm` 0.126.0, `graphql-orm-macros` 0.126.0**; **`graphql-orm-operation-catalog` 0.7.3**; `graphql-orm-storage` 0.9.2; `graphql-orm-backup` 0.14.0; **`graphql-orm-ai-tool-profiles` 0.22.0**; **`graphql-orm-ai` 0.133.0**; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.11.0**.

- **Action needed** — ORM/macros 0.126.0: ORM runtime/macros 0.126.0 and operation catalogue 0.7.3 ship together with AI 0.133.0, tool profiles 0.22.0 and router 0.11.0. [migration](../../MIGRATION.md#01250-to-01260) · [changelog](../../CHANGELOG.md#01260)
- **See changelog** — Operation catalogue 0.7.3: ships with the ORM/macros changes listed for this release. [changelog](../../CHANGELOG.md#01260)
- **Action needed** — AI tool profiles 0.22.0: complete capability ranking [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0211-to-0220-complete-capability-ranking) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#unreleased---0220)
- **Action needed** — AI 0.133.0: AI 0.133.0 depends on published Auth `v0.26.0`, locked to commit `7d016f6a6bc3e697382e2e05865f596862189240`, and ORM 0.126.0. [migration](../../crates/graphql-orm-ai/MIGRATION.md#01320-to-01330) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01330)
- **Action needed** — Router 0.11.0: The `auth-agql` public constructors take types from published Auth 0.26.0. [migration](../../crates/graphql-orm-router/MIGRATION.md#0100-to-0110) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#0110-unreleased)

### workspace-2026.11.12.1

Commit `81cc161e9f65` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.12.1)

Packages (changed in bold): `graphql-orm` 0.125.0, `graphql-orm-macros` 0.125.0; `graphql-orm-operation-catalog` 0.7.2; **`graphql-orm-storage` 0.9.2**; **`graphql-orm-backup` 0.14.0**; `graphql-orm-ai-tool-profiles` 0.21.1; **`graphql-orm-ai` 0.132.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.10.0.

- **No action** — Storage 0.9.2: ordered and durable local storage [migration](../../crates/graphql-orm-storage/MIGRATION.md#091-to-092-ordered-and-durable-local-storage) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#092)
- **Action needed** — Backup 0.14.0: lock records, locked reads and write-side limits [migration](../../crates/graphql-orm-backup/MIGRATION.md#0130-to-0140-lock-records-locked-reads-and-write-side-limits) · [changelog](../../crates/graphql-orm-backup/CHANGELOG.md#0140-unreleased)
- **Action needed** — AI 0.132.0: credential authority for provider endpoint changes [migration](../../crates/graphql-orm-ai/MIGRATION.md#01310-to-01320-credential-authority-for-provider-endpoint-changes) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01320)

### workspace-2026.11.11.11

Commit `663479fc887a` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.11.11)

Packages (changed in bold): `graphql-orm` 0.125.0, `graphql-orm-macros` 0.125.0; `graphql-orm-operation-catalog` 0.7.2; `graphql-orm-storage` 0.9.1; **`graphql-orm-backup` 0.13.0**; `graphql-orm-ai-tool-profiles` 0.21.1; `graphql-orm-ai` 0.131.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.10.0.

- **Action needed** — Backup 0.13.0: authenticated manifests and constrained restore targets [migration](../../crates/graphql-orm-backup/MIGRATION.md#0121-to-0130-authenticated-manifests-and-constrained-restore-targets) · [changelog](../../crates/graphql-orm-backup/CHANGELOG.md#0130-unreleased)

### workspace-2026.11.11.10

Commit `a25f25b79077` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.11.10)

Packages (changed in bold): `graphql-orm` 0.125.0, `graphql-orm-macros` 0.125.0; `graphql-orm-operation-catalog` 0.7.2; `graphql-orm-storage` 0.9.1; `graphql-orm-backup` 0.12.1; `graphql-orm-ai-tool-profiles` 0.21.1; **`graphql-orm-ai` 0.131.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.10.0.

- **No action** — AI 0.131.0: legacy delegated stored principal references [migration](../../crates/graphql-orm-ai/MIGRATION.md#01300-to-01310-legacy-delegated-stored-principal-references) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01310)

### workspace-2026.11.11.9

Commit `7430eaa60428` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.11.9)

Packages (changed in bold): **`graphql-orm` 0.125.0, `graphql-orm-macros` 0.125.0**; `graphql-orm-operation-catalog` 0.7.2; `graphql-orm-storage` 0.9.1; `graphql-orm-backup` 0.12.1; `graphql-orm-ai-tool-profiles` 0.21.1; `graphql-orm-ai` 0.130.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.10.0.

- **Action needed** — ORM/macros 0.125.0: PostgreSQL records change-journal entries in the database [migration](../../MIGRATION.md#01250-postgresql-records-change-journal-entries-in-the-database) · [changelog](../../CHANGELOG.md#01250)

### workspace-2026.11.11.8

Commit `fc8bdb2cd4f7` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.11.8)

Packages (changed in bold): `graphql-orm` 0.124.0, `graphql-orm-macros` 0.124.0; `graphql-orm-operation-catalog` 0.7.2; `graphql-orm-storage` 0.9.1; `graphql-orm-backup` 0.12.1; `graphql-orm-ai-tool-profiles` 0.21.1; **`graphql-orm-ai` 0.130.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.10.0.

- **Action needed** — AI 0.130.0: delegated and sessionless session credentials [migration](../../crates/graphql-orm-ai/MIGRATION.md#01290-to-01300-delegated-and-sessionless-session-credentials) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01300)

### workspace-2026.11.11.7

Commit `32e96a3bd088` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.11.7)

Packages (changed in bold): `graphql-orm` 0.124.0, `graphql-orm-macros` 0.124.0; `graphql-orm-operation-catalog` 0.7.2; **`graphql-orm-storage` 0.9.1**; `graphql-orm-backup` 0.12.1; `graphql-orm-ai-tool-profiles` 0.21.1; **`graphql-orm-ai` 0.129.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.10.0.

- **No action** — Storage 0.9.1: backend-owned temporary names [migration](../../crates/graphql-orm-storage/MIGRATION.md#090-to-091-backend-owned-temporary-names) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#091)
- **Action needed** — AI 0.129.0: delegated and sessionless request credentials [migration](../../crates/graphql-orm-ai/MIGRATION.md#01280-to-01290-delegated-and-sessionless-request-credentials) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01290)

### workspace-2026.11.11.6

Commit `67a36b10aafe` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.11.6)

Packages (changed in bold): `graphql-orm` 0.124.0, `graphql-orm-macros` 0.124.0; `graphql-orm-operation-catalog` 0.7.2; **`graphql-orm-storage` 0.9.0**; `graphql-orm-backup` 0.12.1; `graphql-orm-ai-tool-profiles` 0.21.1; `graphql-orm-ai` 0.128.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.10.0.

- **Action needed** — Storage 0.9.0: SMB resource bounds and server identity [migration](../../crates/graphql-orm-storage/MIGRATION.md#081-to-090-smb-resource-bounds-and-server-identity) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#090-unreleased)

### workspace-2026.11.11.5

Commit `119511e7d342` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.11.5)

Packages (changed in bold): `graphql-orm` 0.124.0, `graphql-orm-macros` 0.124.0; `graphql-orm-operation-catalog` 0.7.2; `graphql-orm-storage` 0.8.1; `graphql-orm-backup` 0.12.1; `graphql-orm-ai-tool-profiles` 0.21.1; **`graphql-orm-ai` 0.128.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.10.0.

- **Action needed** — AI 0.128.0: enforced runtime closure after restore [migration](../../crates/graphql-orm-ai/MIGRATION.md#01270-to-01280-enforced-runtime-closure-after-restore) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01280)

### workspace-2026.11.11.4

Commit `099951b60ad6` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.11.4)

Packages (changed in bold): **`graphql-orm` 0.124.0, `graphql-orm-macros` 0.124.0**; `graphql-orm-operation-catalog` 0.7.2; `graphql-orm-storage` 0.8.1; `graphql-orm-backup` 0.12.1; `graphql-orm-ai-tool-profiles` 0.21.1; `graphql-orm-ai` 0.127.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.10.0.

- **Action needed** — ORM/macros 0.124.0: assurance evaluators take a request check [migration](../../MIGRATION.md#01240-assurance-evaluators-take-a-request-check) · [changelog](../../CHANGELOG.md#01240)

### workspace-2026.11.11.3

Commit `15fb1ddf9216` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.11.3)

Packages (changed in bold): **`graphql-orm` 0.123.0, `graphql-orm-macros` 0.123.0**; `graphql-orm-operation-catalog` 0.7.2; `graphql-orm-storage` 0.8.1; `graphql-orm-backup` 0.12.1; `graphql-orm-ai-tool-profiles` 0.21.1; `graphql-orm-ai` 0.127.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.10.0.

- **Action needed** — ORM/macros 0.123.0: runtime date-time and JSON input must be readable [migration](../../MIGRATION.md#01230-runtime-date-time-and-json-input-must-be-readable) · [changelog](../../CHANGELOG.md#01230)

### workspace-2026.11.11.2

Commit `551fb1e988df` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.11.2)

Packages (changed in bold): **`graphql-orm` 0.122.0, `graphql-orm-macros` 0.122.0**; `graphql-orm-operation-catalog` 0.7.2; `graphql-orm-storage` 0.8.1; `graphql-orm-backup` 0.12.1; `graphql-orm-ai-tool-profiles` 0.21.1; `graphql-orm-ai` 0.127.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.10.0.

- **Action needed** — ORM/macros 0.122.0: operation assurance on runtime, custom and Federation roots [migration](../../MIGRATION.md#01220-operation-assurance-on-runtime-custom-and-federation-roots) · [changelog](../../CHANGELOG.md#01220)

### workspace-2026.11.11.1

Commit `0d67c5bb537b` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.11.1)

Packages (changed in bold): **`graphql-orm` 0.121.0, `graphql-orm-macros` 0.121.0**; `graphql-orm-operation-catalog` 0.7.2; `graphql-orm-storage` 0.8.1; `graphql-orm-backup` 0.12.1; `graphql-orm-ai-tool-profiles` 0.21.1; `graphql-orm-ai` 0.127.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.10.0.

- **Action needed** — ORM/macros 0.121.0: schema stages refuse destructive steps by default [migration](../../MIGRATION.md#01210-schema-stages-refuse-destructive-steps-by-default) · [changelog](../../CHANGELOG.md#01210)

### workspace-2026.11.10.3

Commit `a09599f7df11` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.10.3)

Packages (changed in bold): **`graphql-orm` 0.120.0, `graphql-orm-macros` 0.120.0**; `graphql-orm-operation-catalog` 0.7.2; `graphql-orm-storage` 0.8.1; `graphql-orm-backup` 0.12.1; `graphql-orm-ai-tool-profiles` 0.21.1; `graphql-orm-ai` 0.127.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.10.0.

- **Action needed** — ORM/macros 0.120.0: PostgreSQL RLS enforcement and ORM-managed table coverage [migration](../../MIGRATION.md#01200-postgresql-rls-enforcement-and-orm-managed-table-coverage) · [changelog](../../CHANGELOG.md#01200)
- **Action needed** — ORM/macros 0.119.0: foreign-key dependency ordering [migration](../../MIGRATION.md#01190-foreign-key-dependency-ordering) · [changelog](../../CHANGELOG.md#01190)

### workspace-2026.11.10.2

Commit `c8fd3a149325` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.10.2)

Packages (changed in bold): **`graphql-orm` 0.118.0, `graphql-orm-macros` 0.118.0**; `graphql-orm-operation-catalog` 0.7.2; `graphql-orm-storage` 0.8.1; `graphql-orm-backup` 0.12.1; `graphql-orm-ai-tool-profiles` 0.21.1; `graphql-orm-ai` 0.127.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.10.0.

- **Action needed** — ORM/macros 0.118.0: authorized relation count ordering [migration](../../MIGRATION.md#01180-authorized-relation-count-ordering) · [changelog](../../CHANGELOG.md#01180)

### workspace-2026.11.10.1

Commit `26fe3f25b490` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.10.1)

Packages (changed in bold): `graphql-orm` 0.113.0, `graphql-orm-macros` 0.113.0; `graphql-orm-operation-catalog` 0.7.2; **`graphql-orm-storage` 0.8.1**; **`graphql-orm-backup` 0.12.1**; `graphql-orm-ai-tool-profiles` 0.21.1; **`graphql-orm-ai` 0.127.0**; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.10.0**.

- **No action** — Storage 0.8.1: SMB response verification (GHSA-439h-2cx8-xwgx) [migration](../../crates/graphql-orm-storage/MIGRATION.md#080-to-081-smb-response-verification-ghsa-439h-2cx8-xwgx) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#081-unreleased)
- **No action** — Backup 0.12.1: fail-closed pruning (GHSA-439h-2cx8-xwgx) [migration](../../crates/graphql-orm-backup/MIGRATION.md#0120-to-0121-fail-closed-pruning-ghsa-439h-2cx8-xwgx) · [changelog](../../crates/graphql-orm-backup/CHANGELOG.md#0121-unreleased)
- **No action** — AI 0.127.0: alternate-backend test hygiene [migration](../../crates/graphql-orm-ai/MIGRATION.md#01260-to-01270-alternate-backend-test-hygiene) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01270)
- **Action needed** — Router 0.10.0: subscriptions are WebSocket-only [migration](../../crates/graphql-orm-router/MIGRATION.md#091-to-0100-subscriptions-are-websocket-only) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#0100-unreleased)

### workspace-2026.11.09.9

Commit `72bef967ffcd` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.09.9)

Packages (changed in bold): **`graphql-orm` 0.113.0, `graphql-orm-macros` 0.113.0**; `graphql-orm-operation-catalog` 0.7.2; `graphql-orm-storage` 0.8.0; `graphql-orm-backup` 0.12.0; `graphql-orm-ai-tool-profiles` 0.21.1; `graphql-orm-ai` 0.126.0; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.9.1**.

- **Action needed** — ORM/macros 0.113.0: SQLite internal-name introspection [migration](../../MIGRATION.md#01130-sqlite-internal-name-introspection) · [changelog](../../CHANGELOG.md#01130)
- **No action** — ORM/macros 0.112.0: isolated consumer fixture builds [migration](../../MIGRATION.md#01110-to-01120-isolated-consumer-fixture-builds) · [changelog](../../CHANGELOG.md#01120)
- **No action** — Router 0.9.1: introspection declaration order [migration](../../crates/graphql-orm-router/MIGRATION.md#091-introspection-declaration-order) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#091-unreleased)

### workspace-2026.11.09.8

Commit `0ea79040f675` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.09.8)

Packages (changed in bold): **`graphql-orm` 0.111.0, `graphql-orm-macros` 0.111.0**; `graphql-orm-operation-catalog` 0.7.2; `graphql-orm-storage` 0.8.0; `graphql-orm-backup` 0.12.0; `graphql-orm-ai-tool-profiles` 0.21.1; `graphql-orm-ai` 0.126.0; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.9.0**.

- **Action needed** — ORM/macros 0.111.0: SQLite column/check/FK rebuild preservation [migration](../../MIGRATION.md#01110-sqlite-columncheckfk-rebuild-preservation) · [changelog](../../CHANGELOG.md#01110)
- **No action** — ORM/macros 0.110.0: MSSQL composite-key regression coverage [migration](../../MIGRATION.md#01090-to-01100-mssql-composite-key-regression-coverage) · [changelog](../../CHANGELOG.md#01100)
- **No action** — ORM/macros 0.109.0: fixture lockfiles for router 0.8.3 [migration](../../MIGRATION.md#01090-fixture-lockfiles-for-router-083) · [changelog](../../CHANGELOG.md#01090)
- **Action needed** — Router 0.9.0: subscription continuity [migration](../../crates/graphql-orm-router/MIGRATION.md#083-to-090-subscription-continuity) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#090-unreleased)
- **Action needed** — Router 0.8.3: terminal WebSocket errors [migration](../../crates/graphql-orm-router/MIGRATION.md#082-to-083-terminal-websocket-errors) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#083-unreleased)

### workspace-2026.11.09.7

Commit `f6608aa1eb96` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.09.7)

Packages (changed in bold): **`graphql-orm` 0.108.0, `graphql-orm-macros` 0.108.0**; `graphql-orm-operation-catalog` 0.7.2; `graphql-orm-storage` 0.8.0; `graphql-orm-backup` 0.12.0; `graphql-orm-ai-tool-profiles` 0.21.1; `graphql-orm-ai` 0.126.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.8.2.

- **Action needed** — ORM/macros 0.108.0: composite unique migrations [migration](../../MIGRATION.md#01080-composite-unique-migrations) · [changelog](../../CHANGELOG.md#01080)

### workspace-2026.11.09.6

Commit `70595072647c` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.09.6)

Packages (changed in bold): **`graphql-orm` 0.107.0, `graphql-orm-macros` 0.107.0**; `graphql-orm-operation-catalog` 0.7.2; `graphql-orm-storage` 0.8.0; `graphql-orm-backup` 0.12.0; `graphql-orm-ai-tool-profiles` 0.21.1; `graphql-orm-ai` 0.126.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.8.2.

- **Action needed** — ORM/macros 0.107.0: conditional relation conversion [migration](../../MIGRATION.md#01060-to-01070-conditional-relation-conversion)

### workspace-2026.11.09.5

Commit `a12023c1703b` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.09.5)

Packages (changed in bold): **`graphql-orm` 0.106.0, `graphql-orm-macros` 0.106.0**; `graphql-orm-operation-catalog` 0.7.2; `graphql-orm-storage` 0.8.0; `graphql-orm-backup` 0.12.0; `graphql-orm-ai-tool-profiles` 0.21.1; `graphql-orm-ai` 0.126.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.8.2.

- **Action needed** — ORM/macros 0.106.0: SQLite rebuild cleanup data safety [migration](../../MIGRATION.md#01050-to-01060-sqlite-rebuild-cleanup-data-safety)

### workspace-2026.11.09.4

Commit `555a4a117fd4` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.09.4)

Packages (changed in bold): **`graphql-orm` 0.105.0, `graphql-orm-macros` 0.105.0**; `graphql-orm-operation-catalog` 0.7.2; `graphql-orm-storage` 0.8.0; `graphql-orm-backup` 0.12.0; `graphql-orm-ai-tool-profiles` 0.21.1; **`graphql-orm-ai` 0.126.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.8.2.

- **Action needed** — ORM/macros 0.105.0: static relation readability [migration](../../MIGRATION.md#01040-to-01050-static-relation-readability)
- **Action needed** — ORM/macros 0.104.0: empty order input diagnostic [migration](../../MIGRATION.md#01030-to-01040-empty-order-input-diagnostic)
- **No action** — AI 0.126.0: alternate-backend test compilation [migration](../../crates/graphql-orm-ai/MIGRATION.md#01240-to-01260-alternate-backend-test-compilation) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01260)

### workspace-2026.11.09.3

Commit `402d86138d08` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.09.3)

Packages (changed in bold): **`graphql-orm` 0.103.0, `graphql-orm-macros` 0.103.0**; `graphql-orm-operation-catalog` 0.7.2; `graphql-orm-storage` 0.8.0; `graphql-orm-backup` 0.12.0; `graphql-orm-ai-tool-profiles` 0.21.1; **`graphql-orm-ai` 0.125.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.8.2.

- **Action needed** — ORM/macros 0.103.0: static-to-runtime readability [migration](../../MIGRATION.md#01020-to-01030-static-to-runtime-readability)
- **No action** — AI 0.125.0: private-key session activity [migration](../../crates/graphql-orm-ai/MIGRATION.md#01240-to-01250-private-key-session-activity) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01250)

### workspace-2026.11.09.2

Commit `2a6bbeaa5a53` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.09.2)

Packages (changed in bold): **`graphql-orm` 0.102.0, `graphql-orm-macros` 0.102.0**; `graphql-orm-operation-catalog` 0.7.2; `graphql-orm-storage` 0.8.0; `graphql-orm-backup` 0.12.0; `graphql-orm-ai-tool-profiles` 0.21.1; `graphql-orm-ai` 0.124.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.8.2.

- **Action needed** — ORM/macros 0.102.0: create authorization and append-only composite keys [migration](../../MIGRATION.md#01000-to-01020-create-authorization-and-append-only-composite-keys)

### workspace-2026.11.09.1

Commit `a9fd882afc99` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.09.1)

Packages (changed in bold): **`graphql-orm` 0.100.0, `graphql-orm-macros` 0.100.0**; `graphql-orm-operation-catalog` 0.7.2; `graphql-orm-storage` 0.8.0; `graphql-orm-backup` 0.12.0; `graphql-orm-ai-tool-profiles` 0.21.1; `graphql-orm-ai` 0.124.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.8.2.

- **Action needed** — ORM/macros 0.100.0: CacheSync authority timing [migration](../../MIGRATION.md#0990-to-01000-cachesync-authority-timing)

### workspace-2026.11.08.2

Commit `4fb9817fbb07` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.08.2)

Packages (changed in bold): **`graphql-orm` 0.99.0, `graphql-orm-macros` 0.99.0**; `graphql-orm-operation-catalog` 0.7.2; `graphql-orm-storage` 0.8.0; `graphql-orm-backup` 0.12.0; `graphql-orm-ai-tool-profiles` 0.21.1; `graphql-orm-ai` 0.124.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.8.2.

- **Action needed** — ORM/macros 0.99.0: dependent-delete catalogue integrity [migration](../../MIGRATION.md#0980-to-0990-dependent-delete-catalogue-integrity)

### workspace-2026.11.08.1

Commit `a5d862f8d53e` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.08.1)

Packages (changed in bold): **`graphql-orm` 0.98.0, `graphql-orm-macros` 0.98.0**; **`graphql-orm-operation-catalog` 0.7.2**; `graphql-orm-storage` 0.8.0; `graphql-orm-backup` 0.12.0; `graphql-orm-ai-tool-profiles` 0.21.1; `graphql-orm-ai` 0.124.0; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.8.2**.

- **Action needed** — ORM/macros 0.98.0: unreadable fields, relations and safe errors [migration](../../MIGRATION.md#0970-to-0980-unreadable-fields-relations-and-safe-errors)
- **No action** — ORM/macros 0.97.0: optional dependent deletes [migration](../../MIGRATION.md#0960-to-0970-optional-dependent-deletes)
- **Action needed** — ORM/macros 0.96.0: Changed admission and subscriber revocation [migration](../../MIGRATION.md#0951-to-0960-changed-admission-and-subscriber-revocation)
- **No action** — ORM/macros 0.95.1: in-memory SQLite lifetime [migration](../../MIGRATION.md#0950-to-0951-in-memory-sqlite-lifetime)
- **See changelog** — Operation catalogue 0.7.2: ships with the ORM/macros changes listed for this release. [changelog](../../CHANGELOG.md#01080)
- **No action** — Router 0.8.2: owned wire-test listener addresses [migration](../../crates/graphql-orm-router/MIGRATION.md#081-to-082-owned-wire-test-listener-addresses) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#082-unreleased)

### workspace-2026.11.07.2

Commit `e194facfb8f0` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.07.2)

Packages (changed in bold): **`graphql-orm` 0.95.0, `graphql-orm-macros` 0.95.0**; `graphql-orm-operation-catalog` 0.7.1; `graphql-orm-storage` 0.8.0; `graphql-orm-backup` 0.12.0; `graphql-orm-ai-tool-profiles` 0.21.1; **`graphql-orm-ai` 0.124.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.8.1.

- **Action needed** — ORM/macros 0.95.0: opt-in runtime identity and live contracts [migration](../../MIGRATION.md#0940-to-0950-opt-in-runtime-identity-and-live-contracts)
- **No action** — ORM/macros 0.95.0: runtime search catalog parity [migration](../../MIGRATION.md#0940-to-0950-runtime-search-catalog-parity)
- **No action** — AI 0.124.0: runtime catalog contract fixtures [migration](../../crates/graphql-orm-ai/MIGRATION.md#01230-to-01240-runtime-catalog-contract-fixtures) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01240)
- **No action** — AI 0.124.0: media fixture isolation [migration](../../crates/graphql-orm-ai/MIGRATION.md#ai-01230-to-01240-media-fixture-isolation) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01240)
- **No action** — AI 0.124.0: optional Codex read-marker tolerance [migration](../../crates/graphql-orm-ai/MIGRATION.md#ai-01230-to-01240-optional-codex-read-marker-tolerance) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01240)

### workspace-2026.11.07.1

Commit `63335a5d12ff` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.07.1)

Packages (changed in bold): **`graphql-orm` 0.94.0, `graphql-orm-macros` 0.94.0**; **`graphql-orm-operation-catalog` 0.7.1**; `graphql-orm-storage` 0.8.0; `graphql-orm-backup` 0.12.0; **`graphql-orm-ai-tool-profiles` 0.21.1**; **`graphql-orm-ai` 0.123.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.8.1.

- **No action** — ORM/macros 0.94.0: paginated relations over SQL expression columns [migration](../../MIGRATION.md#0930-to-0940-paginated-relations-over-sql-expression-columns)
- **Action needed** — ORM/macros 0.94.0: relations beside a generated object [migration](../../MIGRATION.md#0930-to-0940-relations-beside-a-generated-object)
- **Action needed** — ORM/macros 0.94.0: single-row callback error privacy [migration](../../MIGRATION.md#0930-to-0940-single-row-callback-error-privacy)
- **No action** — ORM/macros 0.94.0: exact receiver-purpose admission (opt in) [migration](../../MIGRATION.md#0930-to-0940-exact-receiver-purpose-admission-opt-in)
- **See changelog** — Operation catalogue 0.7.1: ships with the ORM/macros changes listed for this release. [changelog](../../CHANGELOG.md#01080)
- **No action** — AI tool profiles 0.21.1: exact receiver-purpose admission (opt in) [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0210-to-0211-exact-receiver-purpose-admission-opt-in) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#unreleased---0211)
- **No action** — AI 0.123.0: exact receiver-purpose admission (opt in) [migration](../../crates/graphql-orm-ai/MIGRATION.md#01220-to-01230-exact-receiver-purpose-admission-opt-in) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01230)
- **No action** — AI 0.123.0: Codex executable version admission [migration](../../crates/graphql-orm-ai/MIGRATION.md#01220-to-01230-codex-executable-version-admission) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01230)

### workspace-2026.11.06.3

Commit `f0722a09d81a` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.06.3)

Packages (changed in bold): **`graphql-orm` 0.93.0, `graphql-orm-macros` 0.93.0**; `graphql-orm-operation-catalog` 0.7.0; `graphql-orm-storage` 0.8.0; `graphql-orm-backup` 0.12.0; **`graphql-orm-ai-tool-profiles` 0.21.0**; **`graphql-orm-ai` 0.122.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.8.1.

- **No action** — ORM/macros 0.93.0: after-commit callback documented [migration](../../MIGRATION.md#0920-to-0930-after-commit-callback-documented)
- **Action needed** — ORM/macros 0.93.0: transforms once per input row [migration](../../MIGRATION.md#0920-to-0930-transforms-once-per-input-row)
- **No action** — ORM/macros 0.93.0: generated mutation shape selection [migration](../../MIGRATION.md#0920-to-0930-generated-mutation-shape-selection)
- **No action** — ORM/macros 0.93.0: child-delete parent invalidations [migration](../../MIGRATION.md#0920-to-0930-child-delete-parent-invalidations)
- **No action** — ORM/macros 0.93.0: generated compile cost [migration](../../MIGRATION.md#0920-to-0930-generated-compile-cost)
- **Action needed** — AI tool profiles 0.21.0: retry refusal reasons [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0200-to-0210-retry-refusal-reasons) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#0210-unreleased)
- **Action needed** — AI 0.122.0: retry refusal reasons [migration](../../crates/graphql-orm-ai/MIGRATION.md#01210-to-01220-retry-refusal-reasons) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01220)
- **No action** — AI 0.122.0: catalogue-change regression coverage [migration](../../crates/graphql-orm-ai/MIGRATION.md#ai-01210-to-01220-catalogue-change-regression-coverage) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01220)

### workspace-2026.11.06.2

Commit `33789201e200` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.06.2)

Packages (changed in bold): **`graphql-orm` 0.92.0, `graphql-orm-macros` 0.92.0**; `graphql-orm-operation-catalog` 0.7.0; `graphql-orm-storage` 0.8.0; `graphql-orm-backup` 0.12.0; `graphql-orm-ai-tool-profiles` 0.20.0; **`graphql-orm-ai` 0.121.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.8.1.

- **Action needed** — ORM/macros 0.92.0: bulk post-commit notifications [migration](../../MIGRATION.md#0911-to-0920-bulk-post-commit-notifications)
- **Action needed** — ORM/macros 0.92.0: bulk refusal payloads [migration](../../MIGRATION.md#0911-to-0920-bulk-refusal-payloads)
- **Action needed** — ORM/macros 0.92.0: rejected field writes fail the mutation [migration](../../MIGRATION.md#0911-to-0920-rejected-field-writes-fail-the-mutation)
- **Action needed** — ORM/macros 0.92.0: type-aware implicit timestamps [migration](../../MIGRATION.md#0911-to-0920-type-aware-implicit-timestamps)
- **Action needed** — ORM/macros 0.92.0: relation denial contract [migration](../../MIGRATION.md#0911-to-0920-relation-denial-contract)
- **No action** — ORM/macros 0.92.0: relation-bearing identity fields [migration](../../MIGRATION.md#0911-to-0920-relation-bearing-identity-fields)
- **Action needed** — ORM/macros 0.92.0: keyset cursors bind entity and filter [migration](../../MIGRATION.md#0911-to-0920-keyset-cursors-bind-entity-and-filter)
- **Action needed** — ORM/macros 0.92.0: authorized static collection filters [migration](../../MIGRATION.md#0911-to-0920-authorized-static-collection-filters)
- **No action** — ORM/macros 0.92.0: private and negated read predicates [migration](../../MIGRATION.md#0911-to-0920-private-and-negated-read-predicates)
- **No action** — ORM/macros 0.92.0: aggregate counts from two subgraphs, test only [migration](../../MIGRATION.md#0911-to-0920-aggregate-counts-from-two-subgraphs-test-only)
- **No action** — ORM/macros 0.92.0: selected connection queries [migration](../../MIGRATION.md#0911-to-0920-selected-connection-queries)
- **No action** — ORM/macros 0.92.0: narrow relation pagination windows [migration](../../MIGRATION.md#0911-to-0920-narrow-relation-pagination-windows)
- **No action** — ORM/macros 0.92.0: dedicated schema export builds [migration](../../MIGRATION.md#0911-to-0920-dedicated-schema-export-builds)
- **Action needed** — AI 0.121.0: finite provider session cleanup [migration](../../crates/graphql-orm-ai/MIGRATION.md#01202-to-01210-finite-provider-session-cleanup)

### workspace-2026.11.06.1

Commit `9d1a4821248c` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.06.1)

Packages (changed in bold): **`graphql-orm` 0.91.1, `graphql-orm-macros` 0.91.1**; `graphql-orm-operation-catalog` 0.7.0; `graphql-orm-storage` 0.8.0; `graphql-orm-backup` 0.12.0; `graphql-orm-ai-tool-profiles` 0.20.0; **`graphql-orm-ai` 0.120.2**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.8.1.

- **No action** — ORM/macros 0.91.1: no code change (ships with AI 0.120.2) [migration](../../MIGRATION.md#ai-01201-to-01202-codex-01660-and-orm-0910-to-0911)
- **No action** — AI 0.120.2: Codex 0.166.0 lifecycle timing [migration](../../crates/graphql-orm-ai/MIGRATION.md#01201-to-01202-codex-01660-lifecycle-timing) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#01202)

### workspace-2026.11.05.1

Commit `68d721afef80` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.05.1)

Packages (changed in bold): **`graphql-orm` 0.91.0, `graphql-orm-macros` 0.91.0**; `graphql-orm-operation-catalog` 0.7.0; `graphql-orm-storage` 0.8.0; `graphql-orm-backup` 0.12.0; `graphql-orm-ai-tool-profiles` 0.20.0; `graphql-orm-ai` 0.120.1; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.8.1.

- **Action needed** — ORM/macros 0.91.0: isolated runtime search ranking and fenced backfill [migration](../../MIGRATION.md#0901-to-0910-isolated-runtime-search-ranking-and-fenced-backfill)

### workspace-2026.11.04.1

Commit `adfa608d515a` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.04.1)

Packages (changed in bold): **`graphql-orm` 0.90.1, `graphql-orm-macros` 0.90.1**; `graphql-orm-operation-catalog` 0.7.0; `graphql-orm-storage` 0.8.0; `graphql-orm-backup` 0.12.0; `graphql-orm-ai-tool-profiles` 0.20.0; **`graphql-orm-ai` 0.120.1**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.8.1.

- **Action needed** — ORM/macros 0.90.1: composite subscription authorization [migration](../../MIGRATION.md#0900-to-0901-composite-subscription-authorization)
- **Action needed** — ORM/macros 0.90.0: restrictive empty filters and complete change provenance [migration](../../MIGRATION.md#0890-to-0900-restrictive-empty-filters-and-complete-change-provenance)
- **Action needed** — Workspace: Dependency advisory remediation [migration](../../MIGRATION.md#dependency-advisory-remediation)
- **No action** — Workspace: Router binary notice refresh [migration](../../MIGRATION.md#router-binary-notice-refresh)
- **No action** — AI 0.120.1: documentation package identity [migration](../../crates/graphql-orm-ai/MIGRATION.md#01200-to-01201-documentation-package-identity) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01201)

### workspace-2026.11.01.2

Commit `5225a301f1a9` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.01.2)

Packages (changed in bold): `graphql-orm` 0.89.0, `graphql-orm-macros` 0.89.0; `graphql-orm-operation-catalog` 0.7.0; `graphql-orm-storage` 0.8.0; `graphql-orm-backup` 0.12.0; `graphql-orm-ai-tool-profiles` 0.20.0; `graphql-orm-ai` 0.120.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.8.1.

- **No action** — no host-facing entries.

### workspace-2026.11.01.1

Commit `c9465e5134ce` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.11.01.1)

Packages (changed in bold): **`graphql-orm` 0.89.0, `graphql-orm-macros` 0.89.0**; `graphql-orm-operation-catalog` 0.7.0; `graphql-orm-storage` 0.8.0; `graphql-orm-backup` 0.12.0; `graphql-orm-ai-tool-profiles` 0.20.0; **`graphql-orm-ai` 0.120.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.8.1.

- **Action needed** — ORM/macros 0.89.0: full-text search on runtime collections [migration](../../MIGRATION.md#0880-to-0890-full-text-search-on-runtime-collections) · [changelog](../../CHANGELOG.md#0890-unreleased)
- **Action needed** — AI 0.120.0: ORM 0.89.0 [migration](../../crates/graphql-orm-ai/MIGRATION.md#01190-to-01200-orm-0890) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#01200)

### workspace-2026.10.31.2

Commit `3bc5331afd53` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.31.2)

Packages (changed in bold): **`graphql-orm` 0.88.0, `graphql-orm-macros` 0.88.0**; `graphql-orm-operation-catalog` 0.7.0; **`graphql-orm-storage` 0.8.0**; `graphql-orm-backup` 0.12.0; `graphql-orm-ai-tool-profiles` 0.20.0; `graphql-orm-ai` 0.119.0; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.8.1**.

- **Action needed** — ORM/macros 0.88.0: Changed stream continuity [migration](../../MIGRATION.md#0870-to-0880-changed-stream-continuity) · [changelog](../../CHANGELOG.md#0880-unreleased)
- **Action needed** — Storage 0.8.0: resumable multipart uploads [migration](../../crates/graphql-orm-storage/MIGRATION.md#075-to-080-resumable-multipart-uploads) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#080-unreleased)
- **No action** — Router 0.8.1: subscription error frame test [migration](../../crates/graphql-orm-router/MIGRATION.md#080-to-081-subscription-error-frame-test) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#081-unreleased)

### workspace-2026.10.31.1

Commit `8eaa491f6862` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.31.1)

Packages (changed in bold): **`graphql-orm` 0.87.0, `graphql-orm-macros` 0.87.0**; **`graphql-orm-operation-catalog` 0.7.0**; `graphql-orm-storage` 0.7.5; `graphql-orm-backup` 0.12.0; **`graphql-orm-ai-tool-profiles` 0.20.0**; **`graphql-orm-ai` 0.119.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.8.0.

- **Action needed** — ORM/macros 0.87.0: RecordVersion and catalogue record versions [migration](../../MIGRATION.md#0860-to-0870-recordversion-and-catalogue-record-versions) · [changelog](../../CHANGELOG.md#0870-unreleased)
- **See changelog** — Operation catalogue 0.7.0: ships with the ORM/macros changes listed for this release. [changelog](../../CHANGELOG.md#0870-unreleased)
- **Action needed** — AI tool profiles 0.20.0: operation catalogue 0.7.0 [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0190-to-0200-operation-catalogue-070) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#0200-unreleased)
- **Action needed** — AI 0.119.0: operation catalogue 0.7.0 [migration](../../crates/graphql-orm-ai/MIGRATION.md#01180-to-01190-operation-catalogue-070) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#01190-unreleased)

### workspace-2026.10.30.4

Commit `475178e6c207` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.30.4)

Packages (changed in bold): **`graphql-orm` 0.86.0, `graphql-orm-macros` 0.86.0**; `graphql-orm-operation-catalog` 0.6.0; `graphql-orm-storage` 0.7.5; `graphql-orm-backup` 0.12.0; `graphql-orm-ai-tool-profiles` 0.19.0; `graphql-orm-ai` 0.118.0; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.8.0**.

- **No action** — ORM/macros 0.86.0: global NodeId and router node lookup [migration](../../MIGRATION.md#0850-to-0860-global-nodeid-and-router-node-lookup) · [changelog](../../CHANGELOG.md#0860-unreleased)
- **No action** — Router 0.8.0: opt-in global node lookup [migration](../../crates/graphql-orm-router/MIGRATION.md#070-to-080-opt-in-global-node-lookup) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#080-unreleased)

### workspace-2026.10.30.3

Commit `89188006244b` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.30.3)

Packages (changed in bold): **`graphql-orm` 0.85.0, `graphql-orm-macros` 0.85.0**; `graphql-orm-operation-catalog` 0.6.0; `graphql-orm-storage` 0.7.5; `graphql-orm-backup` 0.12.0; `graphql-orm-ai-tool-profiles` 0.19.0; `graphql-orm-ai` 0.118.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.7.0.

- **No action** — ORM/macros 0.85.0: keyed Changed subscriptions [migration](../../MIGRATION.md#0840-to-0850-keyed-changed-subscriptions) · [changelog](../../CHANGELOG.md#0850-unreleased)

### workspace-2026.10.30.2

Commit `b35af752f749` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.30.2)

Packages (changed in bold): **`graphql-orm` 0.84.0, `graphql-orm-macros` 0.84.0**; `graphql-orm-operation-catalog` 0.6.0; `graphql-orm-storage` 0.7.5; `graphql-orm-backup` 0.12.0; `graphql-orm-ai-tool-profiles` 0.19.0; `graphql-orm-ai` 0.118.0; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.7.0.

- **No action** — ORM/macros 0.84.0: managed record versions [migration](../../MIGRATION.md#0820-to-0840-managed-record-versions) · [changelog](../../CHANGELOG.md#0840-unreleased)

### workspace-2026.10.30.1

Commit `67caaad02580` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.30.1)

Packages (changed in bold): **`graphql-orm` 0.82.0, `graphql-orm-macros` 0.82.0**; **`graphql-orm-operation-catalog` 0.6.0**; `graphql-orm-storage` 0.7.5; **`graphql-orm-backup` 0.12.0**; **`graphql-orm-ai-tool-profiles` 0.19.0**; **`graphql-orm-ai` 0.118.0**; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.7.0**.

- **Action needed** — ORM/macros 0.82.0: shareable aggregate result objects [migration](../../MIGRATION.md#0810-to-0820-shareable-aggregate-result-objects) · [changelog](../../CHANGELOG.md#0820-unreleased)
- **No action** — ORM/macros 0.82.0: exact static signed64 filters [migration](../../MIGRATION.md#0810-to-0820-exact-static-signed64-filters) · [changelog](../../CHANGELOG.md#0820-unreleased)
- **Action needed** — ORM/macros 0.82.0: generated cross-crate upward Changed hooks [migration](../../MIGRATION.md#0810-to-0820-generated-cross-crate-upward-changed-hooks) · [changelog](../../CHANGELOG.md#0820-unreleased)
- **No action** — ORM/macros 0.81.1: post-commit record release [migration](../../MIGRATION.md#0810-to-0811-post-commit-record-release)
- **Action needed** — ORM/macros 0.81.0: runtime actor stamps [migration](../../MIGRATION.md#0800-to-0810-runtime-actor-stamps) · [changelog](../../CHANGELOG.md#0810-unreleased)
- **Action needed** — ORM/macros 0.80.0: canonical typed filter contracts [migration](../../MIGRATION.md#0780-to-0800-canonical-typed-filter-contracts) · [changelog](../../CHANGELOG.md#0800-unreleased)
- **Action needed** — ORM/macros 0.79.0: explicit GraphQL features [migration](../../MIGRATION.md#0780-to-0790-explicit-graphql-features)
- **Action needed** — Workspace: Published agql-auth 0.24.0 selection [migration](../../MIGRATION.md#published-agql-auth-0240-selection)
- **See changelog** — Operation catalogue 0.6.0: ships with the ORM/macros changes listed for this release. [changelog](../../CHANGELOG.md#0800-unreleased)
- **Action needed** — Backup 0.12.0: optional ORM public type identity [migration](../../crates/graphql-orm-backup/MIGRATION.md#0111-to-0120-optional-orm-public-type-identity) · [changelog](../../crates/graphql-orm-backup/CHANGELOG.md#0120-unreleased)
- **Action needed** — AI tool profiles 0.19.0: typed filter authority and semantic input ownership [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0170-to-0190-typed-filter-authority-and-semantic-input-ownership) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#0190-unreleased)
- **Action needed** — AI tool profiles 0.18.0: explicit GraphQL features [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0170-to-0180-explicit-graphql-features)
- **Action needed** — AI 0.118.0: canonical filter contract type identity [migration](../../crates/graphql-orm-ai/MIGRATION.md#01160-to-01180-canonical-filter-contract-type-identity) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#01180-unreleased)
- **Action needed** — AI 0.117.0: explicit GraphQL features [migration](../../crates/graphql-orm-ai/MIGRATION.md#01160-to-01170-explicit-graphql-features) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#01170-unreleased)
- **Action needed** — Router 0.7.0: canonical Auth 0.24 types [migration](../../crates/graphql-orm-router/MIGRATION.md#067-to-070-canonical-auth-024-types) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#070-unreleased)

### workspace-2026.10.27.1

Commit `856fe23d08bc` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.27.1)

Packages (changed in bold): **`graphql-orm` 0.78.0, `graphql-orm-macros` 0.78.0**; `graphql-orm-operation-catalog` 0.5.0; `graphql-orm-storage` 0.7.5; **`graphql-orm-backup` 0.11.1**; `graphql-orm-ai-tool-profiles` 0.17.0; **`graphql-orm-ai` 0.116.0**; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.6.7**.

- **No action** — ORM/macros 0.78.0: to-many relations in mutation payloads [migration](../../MIGRATION.md#0770-to-0780-to-many-relations-in-mutation-payloads) · [changelog](../../CHANGELOG.md#0780-unreleased)
- **Action needed** — ORM/macros 0.77.0: date-time backups and self-reference cycles [migration](../../MIGRATION.md#0760-to-0770-date-time-backups-and-self-reference-cycles) · [changelog](../../CHANGELOG.md#0770-unreleased)
- **Action needed** — ORM/macros 0.76.0: delimited reserved-word identifiers [migration](../../MIGRATION.md#0750-to-0760-delimited-reserved-word-identifiers) · [changelog](../../CHANGELOG.md#0760-unreleased)
- **Action needed** — ORM/macros 0.75.0: automatic runtime timestamps [migration](../../MIGRATION.md#0740-to-0750-automatic-runtime-timestamps) · [changelog](../../CHANGELOG.md#0750-unreleased)
- **No action** — Backup 0.11.1: package release identity [migration](../../crates/graphql-orm-backup/MIGRATION.md#0110-to-0111-package-release-identity) · [changelog](../../crates/graphql-orm-backup/CHANGELOG.md#0111-unreleased)
- **No action** — AI 0.116.0: policy-checked Anthropic endpoint [migration](../../crates/graphql-orm-ai/MIGRATION.md#01150-to-01160-policy-checked-anthropic-endpoint) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01160)
- **Action needed** — AI 0.115.0: Chat Completions adapter, schema module 0.75.0 [migration](../../crates/graphql-orm-ai/MIGRATION.md#01140-to-01150-chat-completions-adapter-schema-module-0750) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01150)
- **No action** — AI 0.114.0: provider TLS selection, stateless Responses replay [migration](../../crates/graphql-orm-ai/MIGRATION.md#01130-to-01140-provider-tls-selection-stateless-responses-replay) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01140)
- **No action** — Router 0.6.7: preparation ownership and fresh consumer dependencies [migration](../../crates/graphql-orm-router/MIGRATION.md#066-to-067-preparation-ownership-and-fresh-consumer-dependencies) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#067-unreleased)

### workspace-2026.10.26.1

Commit `4a760aec1c94` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.26.1)

Packages (changed in bold): **`graphql-orm` 0.74.0, `graphql-orm-macros` 0.74.0**; **`graphql-orm-operation-catalog` 0.5.0**; `graphql-orm-storage` 0.7.5; **`graphql-orm-backup` 0.11.0**; **`graphql-orm-ai-tool-profiles` 0.17.0**; **`graphql-orm-ai` 0.113.0**; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.6.6**.

- **Action needed** — ORM/macros 0.74.0: bounded PostgreSQL identifiers [migration](../../MIGRATION.md#0730-to-0740-bounded-postgresql-identifiers) · [changelog](../../CHANGELOG.md#0740-unreleased)
- **Action needed** — ORM/macros 0.73.0: atomic link changes in writes [migration](../../MIGRATION.md#0720-to-0730-atomic-link-changes-in-writes) · [changelog](../../CHANGELOG.md#0730-unreleased)
- **Action needed** — ORM/macros 0.71.0: composite-key backups and link tables [migration](../../MIGRATION.md#0701-to-0710-composite-key-backups-and-link-tables) · [changelog](../../CHANGELOG.md#0710-unreleased)
- **Action needed** — ORM/macros 0.70.1: foreign-key replacement order [migration](../../MIGRATION.md#0700-to-0701-foreign-key-replacement-order) · [changelog](../../CHANGELOG.md#0701-unreleased)
- **Action needed** — ORM/macros 0.70.0: uniform refusal of hidden and missing link targets [migration](../../MIGRATION.md#0690-to-0700-uniform-refusal-of-hidden-and-missing-link-targets) · [changelog](../../CHANGELOG.md#0700-unreleased)
- **Action needed** — ORM/macros 0.69.0: many-to-many runtime relations [migration](../../MIGRATION.md#0680-to-0690-many-to-many-runtime-relations) · [changelog](../../CHANGELOG.md#0690-unreleased)
- **Action needed** — ORM/macros 0.68.0: runtime collection label fields [migration](../../MIGRATION.md#0670-to-0680-runtime-collection-label-fields) · [changelog](../../CHANGELOG.md#0680-unreleased)
- **Action needed** — ORM/macros 0.67.0: runtime relation filters and payload relations [migration](../../MIGRATION.md#0660-to-0670-runtime-relation-filters-and-payload-relations) · [changelog](../../CHANGELOG.md#0670-unreleased)
- **No action** — ORM/macros 0.66.0: opt-in runtime cascade and set-null deletes [migration](../../MIGRATION.md#0650-to-0660-opt-in-runtime-cascade-and-set-null-deletes) · [changelog](../../CHANGELOG.md#0660-unreleased)
- **Action needed** — ORM/macros 0.65.0: scalar policies with generated relations [migration](../../MIGRATION.md#0641-to-0650-scalar-policies-with-generated-relations) · [changelog](../../CHANGELOG.md#0650-unreleased)
- **Action needed** — ORM/macros 0.64.1: SQLite RESTRICT refusal classification [migration](../../MIGRATION.md#0640-to-0641-sqlite-restrict-refusal-classification) · [changelog](../../CHANGELOG.md#0641-unreleased)
- **Action needed** — ORM/macros 0.64.0: composite and read-only Changed [migration](../../MIGRATION.md#0630-to-0640-composite-and-read-only-changed) · [changelog](../../CHANGELOG.md#0640-unreleased)
- **Action needed** — ORM/macros 0.63.0: propagation relation tuples [migration](../../MIGRATION.md#0620-to-0630-propagation-relation-tuples) · [changelog](../../CHANGELOG.md#0630-unreleased)
- **No action** — ORM/macros 0.62.0: runtime keyset ordering [migration](../../MIGRATION.md#0610-to-0620-runtime-keyset-ordering) · [changelog](../../CHANGELOG.md#0620-unreleased)
- **Action needed** — Workspace: agql-auth 0.23.0 selection [migration](../../MIGRATION.md#agql-auth-0230-selection)
- **See changelog** — Operation catalogue 0.5.0: ships with the ORM/macros changes listed for this release. [changelog](../../CHANGELOG.md#0680-unreleased)
- **Action needed** — Backup 0.11.0: composite-key tables [migration](../../crates/graphql-orm-backup/MIGRATION.md#0100-to-0110-composite-key-tables) · [changelog](../../crates/graphql-orm-backup/CHANGELOG.md#0110-unreleased)
- **Action needed** — AI tool profiles 0.17.0: operation catalog 0.5.0 [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0162-to-0170-operation-catalog-050) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#0170-unreleased)
- **Action needed** — AI 0.113.0: deployment budget provisioning, schema module 0.74.0 [migration](../../crates/graphql-orm-ai/MIGRATION.md#01120-to-01130-deployment-budget-provisioning-schema-module-0740) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01130)
- **No action** — AI 0.112.0: opt-in host-bound principal projection [migration](../../crates/graphql-orm-ai/MIGRATION.md#01110-to-01120-opt-in-host-bound-principal-projection) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01120)
- **Action needed** — AI 0.111.0: schema module 0.73.0 bounded index name [migration](../../crates/graphql-orm-ai/MIGRATION.md#01101-to-01110-schema-module-0730-bounded-index-name) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01110)
- **No action** — AI 0.110.1: ORM 0.69.0 alignment [migration](../../crates/graphql-orm-ai/MIGRATION.md#01100-to-01101-orm-0690-alignment) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01101)
- **Action needed** — AI 0.110.0: operation catalog 0.5.0 [migration](../../crates/graphql-orm-ai/MIGRATION.md#01091-to-01100-operation-catalog-050) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01100)
- **No action** — Router 0.6.6: documentation package identity [migration](../../crates/graphql-orm-router/MIGRATION.md#065-to-066-documentation-package-identity) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#066-unreleased)

### workspace-2026.10.23.1

Commit `00ee7d9fbd9c` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.23.1)

Packages (changed in bold): **`graphql-orm` 0.61.0, `graphql-orm-macros` 0.61.0**; **`graphql-orm-operation-catalog` 0.4.2**; `graphql-orm-storage` 0.7.5; `graphql-orm-backup` 0.10.0; **`graphql-orm-ai-tool-profiles` 0.16.2**; `graphql-orm-ai` 0.109.1; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.6.5**.

- **No action** — ORM/macros 0.61.0: subscription primary-key selection [migration](../../MIGRATION.md#0600-to-0610-subscription-primary-key-selection) · [changelog](../../CHANGELOG.md#0610-2026-10-23)
- **No action** — ORM/macros 0.60.0: generated query-shape selection [migration](../../MIGRATION.md#0590-to-0600-generated-query-shape-selection) · [changelog](../../CHANGELOG.md#0600-unreleased)
- **Action needed** — ORM/macros 0.59.0: composite-primary-key keysets [migration](../../MIGRATION.md#0580-to-0590-composite-primary-key-keysets)
- **No action** — ORM/macros 0.58.0: public host-owned timestamps [migration](../../MIGRATION.md#0570-to-0580-public-host-owned-timestamps)
- **No action** — Operation catalogue 0.4.2: operation catalog 0.4.2 / profiles 0.16.2 [migration](../../MIGRATION.md#generated-result-disclosure-patch-operation-catalog-042-profiles-0162) · [changelog](../../CHANGELOG.md#operation-catalog-042-ai-tool-profiles-0162-unreleased)
- **No action** — AI tool profiles 0.16.2: generated result disclosure [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0161-to-0162-generated-result-disclosure) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#0162-unreleased)
- **No action** — Router 0.6.5: test startup diagnostics [migration](../../crates/graphql-orm-router/MIGRATION.md#064-to-065-test-startup-diagnostics) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#065-unreleased)

### workspace-2026.10.22.1

Commit `a90b5bd41f95` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.22.1)

Packages (changed in bold): **`graphql-orm` 0.57.0, `graphql-orm-macros` 0.57.0**; `graphql-orm-operation-catalog` 0.4.1; `graphql-orm-storage` 0.7.5; `graphql-orm-backup` 0.10.0; `graphql-orm-ai-tool-profiles` 0.16.1; `graphql-orm-ai` 0.109.1; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.6.4**.

- **Action needed** — ORM/macros 0.57.0: exact SQL Server MONEY reads [migration](../../MIGRATION.md#0560-to-0570-exact-sql-server-money-reads) · [changelog](../../CHANGELOG.md#0570-2026-10-22)
- **Action needed** — Router 0.6.4: TLS certificate distrust patches [migration](../../crates/graphql-orm-router/MIGRATION.md#063-to-064-tls-certificate-distrust-patches) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#064---2026-10-22)

### workspace-2026.10.21.1

Commit `173401ff2350` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.21.1)

Packages (changed in bold): **`graphql-orm` 0.56.0, `graphql-orm-macros` 0.56.0**; **`graphql-orm-operation-catalog` 0.4.1**; `graphql-orm-storage` 0.7.5; `graphql-orm-backup` 0.10.0; `graphql-orm-ai-tool-profiles` 0.16.1; **`graphql-orm-ai` 0.109.1**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.6.3.

- **Action needed** — ORM/macros 0.56.0: runtime descriptions and exact decimals [migration](../../MIGRATION.md#0551-to-0560-runtime-descriptions-and-exact-decimals) · [changelog](../../CHANGELOG.md#0560-2026-10-21)
- **See changelog** — Operation catalogue 0.4.1: ships with the ORM/macros changes listed for this release. [changelog](../../CHANGELOG.md#0560-2026-10-21)
- **No action** — AI 0.109.1: ORM 0.56.0 alignment [migration](../../crates/graphql-orm-ai/MIGRATION.md#01090-to-01091-orm-0560-alignment) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01091)

### workspace-2026.10.20.4

Commit `75f0f8c83b79` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.20.4)

Packages (changed in bold): **`graphql-orm` 0.55.1, `graphql-orm-macros` 0.55.1**; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.7.5; `graphql-orm-backup` 0.10.0; `graphql-orm-ai-tool-profiles` 0.16.1; **`graphql-orm-ai` 0.109.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.6.3.

- **No action** — ORM/macros 0.55.1: fixture lock refresh [migration](../../MIGRATION.md#0550-to-0551-fixture-lock-refresh) · [changelog](../../CHANGELOG.md#0551-unreleased)
- **Action needed** — AI 0.109.0: frozen retained tool surfaces in task-context budgets [migration](../../crates/graphql-orm-ai/MIGRATION.md#01080-to-01090-frozen-retained-tool-surfaces-in-task-context-budgets) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01090)

### workspace-2026.10.20.3

Commit `5d0672e80c96` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.20.3)

Packages (changed in bold): **`graphql-orm` 0.55.0, `graphql-orm-macros` 0.55.0**; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.7.5; `graphql-orm-backup` 0.10.0; **`graphql-orm-ai-tool-profiles` 0.16.1**; **`graphql-orm-ai` 0.108.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.6.3.

- **Action needed** — ORM/macros 0.55.0: typed literal defaults and semantic field formats [migration](../../MIGRATION.md#0540-to-0550-typed-literal-defaults-and-semantic-field-formats) · [changelog](../../CHANGELOG.md#0550-unreleased)
- **No action** — AI tool profiles 0.16.1: This compatible patch adds `AiError::classification`, a distinct payload-free lower-snake-case name per variant. [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0160-to-0161) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#0161---2026-10-20)
- **Action needed** — AI 0.108.0: classified planner failures [migration](../../crates/graphql-orm-ai/MIGRATION.md#01074-to-01080-classified-planner-failures) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01080)

### workspace-2026.10.20.2

Commit `5932e0203cc4` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.20.2)

Packages (changed in bold): **`graphql-orm` 0.54.1, `graphql-orm-macros` 0.54.1**; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.7.5; `graphql-orm-backup` 0.10.0; `graphql-orm-ai-tool-profiles` 0.16.0; **`graphql-orm-ai` 0.107.4**; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.6.3**.

- **Action needed** — ORM/macros 0.54.1: Pair ORM/macros 0.54.1 and AI 0.107.4 with published Auth `v0.22.1` at `86fabec09eea1eec0f675bc150e90e3809734567` for its finite signed-role-catalogue correction. [changelog](../../CHANGELOG.md#0541-unreleased)
- **Action needed** — Workspace: Signed role-catalogue transport bound [migration](../../MIGRATION.md#signed-role-catalogue-transport-bound)
- **Action needed** — AI 0.107.4: coordinated Auth source [migration](../../crates/graphql-orm-ai/MIGRATION.md#01073-to-01074-coordinated-auth-source) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased---01074)
- **Action needed** — Router 0.6.3: signed catalogue transport bound [migration](../../crates/graphql-orm-router/MIGRATION.md#062-to-063-signed-catalogue-transport-bound) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#063---2026-10-20)

### workspace-2026.10.20.1

Commit `b382f8a4fe28` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.20.1)

Packages (changed in bold): **`graphql-orm` 0.54.0, `graphql-orm-macros` 0.54.0**; `graphql-orm-operation-catalog` 0.4.0; **`graphql-orm-storage` 0.7.5**; `graphql-orm-backup` 0.10.0; `graphql-orm-ai-tool-profiles` 0.16.0; **`graphql-orm-ai` 0.107.3**; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.6.2**.

- **No action** — ORM/macros 0.54.0: service-owned cache synchronization [migration](../../MIGRATION.md#0530-to-0540-service-owned-cache-synchronization) · [changelog](../../CHANGELOG.md#0540-unreleased)
- **Action needed** — ORM/macros 0.53.0: post-await and owned release checks [migration](../../MIGRATION.md#0520-to-0530-post-await-and-owned-release-checks) · [changelog](../../CHANGELOG.md#0530-unreleased)
- **No action** — Storage 0.7.5: maintained protocol-validation package identity [migration](../../crates/graphql-orm-storage/MIGRATION.md#074-to-075-maintained-protocol-validation-package-identity) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#075---2026-10-18)
- **Action needed** — AI 0.107.3: maintained workspace package identity [migration](../../crates/graphql-orm-ai/MIGRATION.md#01072-to-01073-maintained-workspace-package-identity) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#01073---2026-10-18)
- **Action needed** — Router 0.6.2: maintained workspace package identity [migration](../../crates/graphql-orm-router/MIGRATION.md#061-to-062-maintained-workspace-package-identity) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#062---2026-10-18)

### workspace-2026.10.19.1

Commit `4f39f1b925b5` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.19.1)

Packages (changed in bold): **`graphql-orm` 0.52.0, `graphql-orm-macros` 0.52.0**; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.7.4; `graphql-orm-backup` 0.10.0; `graphql-orm-ai-tool-profiles` 0.16.0; `graphql-orm-ai` 0.107.2; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.6.1.

- **No action** — ORM/macros 0.52.0: explicit native Rust 1.98.1 replay recipe [migration](../../MIGRATION.md#0510-to-0520-explicit-native-rust-1981-replay-recipe) · [changelog](../../CHANGELOG.md#0520-unreleased)

### workspace-2026.10.18.1

Commit `62fe2ddde77c` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.18.1)

Packages (changed in bold): **`graphql-orm` 0.51.0, `graphql-orm-macros` 0.51.0**; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.7.4; `graphql-orm-backup` 0.10.0; `graphql-orm-ai-tool-profiles` 0.16.0; `graphql-orm-ai` 0.107.2; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.6.1.

- **No action** — ORM/macros 0.51.0: optional owned planning replay [migration](../../MIGRATION.md#0502-to-0510-optional-owned-planning-replay) · [changelog](../../CHANGELOG.md#0510-unreleased)

### workspace-2026.10.16.2

Commit `8e1e5698437d` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.16.2)

Packages (changed in bold): **`graphql-orm` 0.50.2, `graphql-orm-macros` 0.50.2**; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.7.4; `graphql-orm-backup` 0.10.0; `graphql-orm-ai-tool-profiles` 0.16.0; **`graphql-orm-ai` 0.107.2**; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.6.1**.

- **Action needed** — ORM/macros 0.50.2: published Auth source alignment [migration](../../MIGRATION.md#0501-to-0502-published-auth-source-alignment) · [changelog](../../CHANGELOG.md#0502-unreleased)
- **Action needed** — AI 0.107.2: published Auth selector [migration](../../crates/graphql-orm-ai/MIGRATION.md#01071-to-01072-published-auth-selector) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#01072---2026-10-16)
- **Action needed** — Router 0.6.1: published Auth selector [migration](../../crates/graphql-orm-router/MIGRATION.md#060-to-061-published-auth-selector) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#061---2026-10-16)

### workspace-2026.10.16.1

Commit `e6863af4d35f` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.16.1)

Packages (changed in bold): **`graphql-orm` 0.50.1, `graphql-orm-macros` 0.50.1**; `graphql-orm-operation-catalog` 0.4.0; **`graphql-orm-storage` 0.7.4**; **`graphql-orm-backup` 0.10.0**; `graphql-orm-ai-tool-profiles` 0.16.0; `graphql-orm-ai` 0.107.1; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.6.0**.

- **Action needed** — ORM/macros 0.50.1: rendered read bind budgets [migration](../../MIGRATION.md#0500-to-0501-rendered-read-bind-budgets) · [changelog](../../CHANGELOG.md#0501-unreleased)
- **No action** — ORM/macros 0.50.0: checked filter intent and offline matching [migration](../../MIGRATION.md#0490-to-0500-checked-filter-intent-and-offline-matching) · [changelog](../../CHANGELOG.md#0500-unreleased)
- **No action** — ORM/macros 0.49.0: checked owned complete-key reads [migration](../../MIGRATION.md#048x-to-0490-checked-owned-complete-key-reads) · [changelog](../../CHANGELOG.md#0490-unreleased)
- **Action needed** — ORM/macros 0.48.3: unsupported PostgreSQL alterations fail closed [migration](../../MIGRATION.md#0482-to-0483-unsupported-postgresql-alterations-fail-closed) · [changelog](../../CHANGELOG.md#0483-unreleased)
- **Action needed** — ORM/macros 0.48.2: PostgreSQL default alterations [migration](../../MIGRATION.md#0481-to-0482-postgresql-default-alterations) · [changelog](../../CHANGELOG.md#0482-unreleased)
- **No action** — ORM/macros 0.48.1: PostgreSQL string default round trips [migration](../../MIGRATION.md#0480-to-0481-postgresql-string-default-round-trips) · [changelog](../../CHANGELOG.md#0481-unreleased)
- **Action needed** — ORM/macros 0.48.0: SQL Server platform TLS [migration](../../MIGRATION.md#0470-to-0480-sql-server-platform-tls) · [changelog](../../CHANGELOG.md#0480-unreleased)
- **Action needed** — ORM/macros 0.47.0: current authority and coherent accepted requests [migration](../../MIGRATION.md#0460-to-0470-current-authority-and-coherent-accepted-requests) · [changelog](../../CHANGELOG.md#0470-unreleased)
- **Action needed** — ORM/macros 0.46.0: bounded protected offset and search reads [migration](../../MIGRATION.md#0450-to-0460-bounded-protected-offset-and-search-reads) · [changelog](../../CHANGELOG.md#0460-unreleased)
- **Action needed** — ORM/macros 0.45.0: subscriptions authorize each release [migration](../../MIGRATION.md#0441-to-0450-subscriptions-authorize-each-release) · [changelog](../../CHANGELOG.md#0450-unreleased)
- **Action needed** — ORM/macros 0.44.1: generated resolver public errors [migration](../../MIGRATION.md#0440-to-0441-generated-resolver-public-errors) · [changelog](../../CHANGELOG.md#0441-unreleased)
- **Action needed** — ORM/macros 0.44.0: authorization and relation partition identities [migration](../../MIGRATION.md#0431-to-0440-authorization-and-relation-partition-identities) · [changelog](../../CHANGELOG.md#0440-unreleased)
- **No action** — Workspace: Test runner migration: owned database fixtures [migration](../../MIGRATION.md#test-runner-migration-owned-database-fixtures)
- **No action** — Storage 0.7.4: narrow SMB directory-stream backport [migration](../../crates/graphql-orm-storage/MIGRATION.md#073-to-074-narrow-smb-directory-stream-backport) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#074---2026-10-15)
- **Action needed** — Storage 0.7.3: corrected S3 credential cache dependency [migration](../../crates/graphql-orm-storage/MIGRATION.md#072-to-073-corrected-s3-credential-cache-dependency) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#073---2026-10-15)
- **Action needed** — Storage 0.7.2: modern S3 transport selection [migration](../../crates/graphql-orm-storage/MIGRATION.md#071-to-072-modern-s3-transport-selection) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#072---2026-10-15)
- **No action** — Storage 0.7.1: local temporary-file sweep [migration](../../crates/graphql-orm-storage/MIGRATION.md#070-to-071-local-temporary-file-sweep) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#071---2026-10-14)
- **Action needed** — Storage 0.7.0: atomic conditional creation [migration](../../crates/graphql-orm-storage/MIGRATION.md#062-to-070-atomic-conditional-creation) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#070---2026-10-14)
- **Action needed** — Backup 0.10.0: explicit buffer and decompression limits [migration](../../crates/graphql-orm-backup/MIGRATION.md#090-to-0100-explicit-buffer-and-decompression-limits) · [changelog](../../crates/graphql-orm-backup/CHANGELOG.md#0100---2026-10-15)
- **Action needed** — Backup 0.9.0: restore failure progress [migration](../../crates/graphql-orm-backup/MIGRATION.md#080-to-090-restore-failure-progress) · [changelog](../../crates/graphql-orm-backup/CHANGELOG.md#090---2026-10-15)
- **Action needed** — Backup 0.8.0: fail-closed writer locks [migration](../../crates/graphql-orm-backup/MIGRATION.md#072-to-080-fail-closed-writer-locks) · [changelog](../../crates/graphql-orm-backup/CHANGELOG.md#080---2026-10-14)
- **Action needed** — Router 0.6.0: coherent fallible authentication clocks [migration](../../crates/graphql-orm-router/MIGRATION.md#054-to-060-coherent-fallible-authentication-clocks) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#060---2026-10-15)

### workspace-2026.10.14.1

Commit `a70d2fb06ae1` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.14.1)

Packages (changed in bold): `graphql-orm` 0.43.1, `graphql-orm-macros` 0.43.1; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; `graphql-orm-ai-tool-profiles` 0.16.0; **`graphql-orm-ai` 0.107.1**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.4.

- **No action** — AI 0.107.1: This compatible patch adds `AiAgentContinuation::task_context_state` and the closed `AiAgentContinuationTaskContextState` enum. [migration](../../crates/graphql-orm-ai/MIGRATION.md#01070-to-01071) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#01071---2026-10-14)

### workspace-2026.10.13.1

Commit `2e8cb79941a4` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.13.1)

Packages (changed in bold): `graphql-orm` 0.43.1, `graphql-orm-macros` 0.43.1; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; **`graphql-orm-ai-tool-profiles` 0.16.0**; **`graphql-orm-ai` 0.107.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.4.

- **Action needed** — AI tool profiles 0.16.0: This is a source-breaking pre-1.0 minor release: the public `AiToolDescriptor` gains the optional `result_media` field. [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0150-to-0160) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#0160---2026-10-13)
- **No action** — AI tool profiles: Trusted `ToolPreExecutionRejection` carries an exact invocation hash and one closed public reason without resolver text, credentials or request content. [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#unreleased)
- **Action needed** — AI 0.107.0: This is a source-breaking pre-1.0 minor release under Cargo's compatibility rules. [migration](../../crates/graphql-orm-ai/MIGRATION.md#01061-to-01070) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#01070---2026-10-13)
- **No action** — AI: `AiToolAuthorizationDecision::require_authentication` distinguishes current authentication renewal from permission denial without granting execution. [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#unreleased-1)

### workspace-2026.10.12.2

Commit `3dcb51231a69` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.12.2)

Packages (changed in bold): **`graphql-orm` 0.43.1, `graphql-orm-macros` 0.43.1**; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; `graphql-orm-ai-tool-profiles` 0.15.0; `graphql-orm-ai` 0.106.1; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.4.

- **No action** — ORM/macros 0.43.1: host-supplied integer primary-key binding [migration](../../MIGRATION.md#0430-to-0431-host-supplied-integer-primary-key-binding) · [changelog](../../CHANGELOG.md#0431-unreleased)

### workspace-2026.10.12.1

Commit `25355ddc38a0` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.12.1)

Packages (changed in bold): **`graphql-orm` 0.43.0, `graphql-orm-macros` 0.43.0**; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; `graphql-orm-ai-tool-profiles` 0.15.0; `graphql-orm-ai` 0.106.1; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.4.

- **No action** — ORM/macros 0.43.0: opt-in runtime GraphQL mutations [migration](../../MIGRATION.md#0420-to-0430-opt-in-runtime-graphql-mutations) · [changelog](../../CHANGELOG.md#0430-unreleased)
- **No action** — ORM/macros 0.42.0: opt-in runtime GraphQL reads [migration](../../MIGRATION.md#0410-to-0420-opt-in-runtime-graphql-reads) · [changelog](../../CHANGELOG.md#0420-unreleased)
- **No action** — ORM/macros 0.41.0: transactional runtime mutations [migration](../../MIGRATION.md#0400-to-0410-transactional-runtime-mutations) · [changelog](../../CHANGELOG.md#0410---unreleased)
- **No action** — ORM/macros 0.40.0: owned runtime migration targets [migration](../../MIGRATION.md#0390-to-0400-owned-runtime-migration-targets) · [changelog](../../CHANGELOG.md#0400---unreleased)
- **No action** — ORM/macros 0.39.1: Adopt aligned ORM/macros 0.39.1. [migration](../../MIGRATION.md#runtime-string-predicates-and-postgresql-binding-0391) · [changelog](../../CHANGELOG.md#0391---unreleased)

### workspace-2026.10.03.2

Commit `df474c761c40` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.03.2)

Packages (changed in bold): **`graphql-orm` 0.39.0, `graphql-orm-macros` 0.39.0**; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; `graphql-orm-ai-tool-profiles` 0.15.0; `graphql-orm-ai` 0.106.1; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.4.

- **No action** — ORM/macros 0.39.0: Adopt aligned ORM/macros 0.39.0. [migration](../../MIGRATION.md#repository-host-timestamps-0390) · [changelog](../../CHANGELOG.md#0390---2026-10-03)

### workspace-2026.10.03.1

Commit `3bff96b90ce1` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.03.1)

Packages (changed in bold): **`graphql-orm` 0.38.0, `graphql-orm-macros` 0.38.0**; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; `graphql-orm-ai-tool-profiles` 0.15.0; `graphql-orm-ai` 0.106.1; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.4.

- **No action** — ORM/macros 0.38.0: Adopt aligned ORM/macros 0.38.0. [migration](../../MIGRATION.md#portable-group-pages-and-sql-visible-aggregates-0380) · [changelog](../../CHANGELOG.md#0380---2026-10-03)

### workspace-2026.10.01.3

Commit `809d8946b7a3` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.01.3)

Packages (changed in bold): **`graphql-orm` 0.35.2, `graphql-orm-macros` 0.35.2**; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; `graphql-orm-ai-tool-profiles` 0.15.0; `graphql-orm-ai` 0.106.1; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.5.4**.

- **No action** — ORM/macros 0.35.2: Adopt aligned runtime/macros 0.35.2. [migration](../../MIGRATION.md#policy-aware-transaction-counts-0352) · [changelog](../../CHANGELOG.md#0352---2026-10-01)
- **Action needed** — ORM/macros 0.35.1: Adopt aligned ORM/macros 0.35.1. [migration](../../MIGRATION.md#policy-aware-typed-projections-0351) · [changelog](../../CHANGELOG.md#0351---2026-10-01)
- **No action** — ORM/macros 0.35.0: Adopt aligned ORM/macros 0.35.0 after owner review/publication. [migration](../../MIGRATION.md#complete-text-group-pages-0350) · [changelog](../../CHANGELOG.md#0350---2026-10-01)
- **Action needed** — ORM/macros 0.33.5: authoritative generated relationship access [migration](../../MIGRATION.md#0334-to-0335-authoritative-generated-relationship-access) · [changelog](../../CHANGELOG.md#0335---2026-10-01)
- **No action** — ORM/macros 0.33.4: generated cross-crate relationships [migration](../../MIGRATION.md#0333-to-0334-generated-cross-crate-relationships) · [changelog](../../CHANGELOG.md#0334---2026-10-01)
- **No action** — Router 0.5.4: Rebuild to retain warnings-denied compilation on current Rust without raising the Rust 1.90 MSRV. [migration](../../crates/graphql-orm-router/MIGRATION.md#053-to-054) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#054---2026-10-01)

### workspace-2026.10.01.2

Commit `37e45fb7f283` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.01.2)

Packages (changed in bold): `graphql-orm` 0.33.3, `graphql-orm-macros` 0.33.3; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; `graphql-orm-ai-tool-profiles` 0.15.0; **`graphql-orm-ai` 0.106.1**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.3.

- **No action** — AI 0.106.1: Provider-session bindings now admit up to 128 static bootstrap fingerprints; the Grok SDK broker admits up to 128 exact definitions. [migration](../../crates/graphql-orm-ai/MIGRATION.md#01060-to-01061) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#01061---2026-10-01)

### workspace-2026.10.01.1

Commit `82503290c0d0` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.10.01.1)

Packages (changed in bold): **`graphql-orm` 0.33.3, `graphql-orm-macros` 0.33.3**; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; `graphql-orm-ai-tool-profiles` 0.15.0; **`graphql-orm-ai` 0.106.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.3.

- **No action** — ORM/macros 0.33.3: repository aggregate enum compatibility [migration](../../MIGRATION.md#0332-to-0333-repository-aggregate-enum-compatibility) · [changelog](../../CHANGELOG.md#0333---2026-10-01)
- **No action** — ORM/macros 0.33.2: migration compatibility fixture release identity [migration](../../MIGRATION.md#0331-to-0332-migration-compatibility-fixture-release-identity) · [changelog](../../CHANGELOG.md#0332---2026-10-01)
- **No action** — AI 0.106.0: Hosts can return `AiToolAuthorizationDecision::require_authentication` for an otherwise authorized request needing fresh authentication. [migration](../../crates/graphql-orm-ai/MIGRATION.md#01052-to-01060)

### workspace-2026.09.30.4

Commit `a90f229da664` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.09.30.4)

Packages (changed in bold): `graphql-orm` 0.33.1, `graphql-orm-macros` 0.33.1; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; `graphql-orm-ai-tool-profiles` 0.15.0; **`graphql-orm-ai` 0.105.2**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.3.

- **No action** — AI 0.105.2: The Codex actor now stages a bounded thread target supplied by a startup `warning` before the first response or started notification. [migration](../../crates/graphql-orm-ai/MIGRATION.md#01051-to-01052)

### workspace-2026.09.30.3

Commit `131693bdb4a7` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.09.30.3)

Packages (changed in bold): `graphql-orm` 0.33.1, `graphql-orm-macros` 0.33.1; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; `graphql-orm-ai-tool-profiles` 0.15.0; **`graphql-orm-ai` 0.105.1**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.3.

- **No action** — AI 0.105.1: The Codex protocol actor now admits schema-defined, bounded `warning` notifications while the sole `thread/start` RPC is pending. [migration](../../crates/graphql-orm-ai/MIGRATION.md#01050-to-01051)

### workspace-2026.09.30.2

Commit `a6f079ff29e7` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.09.30.2)

Packages (changed in bold): `graphql-orm` 0.33.1, `graphql-orm-macros` 0.33.1; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; `graphql-orm-ai-tool-profiles` 0.15.0; **`graphql-orm-ai` 0.105.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.3.

- **No action** — AI 0.105.0: `AiToolAuthorizationPolicy` gains a compatible `authorize_request` default method. [migration](../../crates/graphql-orm-ai/MIGRATION.md#01040-to-01050)

### workspace-2026.09.30.1

Commit `d2b19e1730f1` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.09.30.1)

Packages (changed in bold): `graphql-orm` 0.33.1, `graphql-orm-macros` 0.33.1; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; **`graphql-orm-ai-tool-profiles` 0.15.0**; **`graphql-orm-ai` 0.104.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.3.

- **No action** — AI tool profiles 0.15.0: Trusted hosts may emit `ToolExecutionError::RejectedBeforeExecution` only after verifying no admission, dispatch, persisted work or application effect for the exact … [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0140-to-0150)
- **No action** — AI 0.104.0: Trusted hosts may emit `ToolExecutionError::RejectedBeforeExecution` only after verifying no admission, dispatch, persisted work or application effect for the exact … [migration](../../crates/graphql-orm-ai/MIGRATION.md#01030-to-01040)

### workspace-2026.09.28.2

Commit `956f1280a078` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.09.28.2)

Packages (changed in bold): `graphql-orm` 0.33.1, `graphql-orm-macros` 0.33.1; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; `graphql-orm-ai-tool-profiles` 0.14.0; **`graphql-orm-ai` 0.103.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.3.

- **Action needed** — AI 0.103.0: `AiSessionConnection` gains the public `activity_snapshot` field; custom Rust implementations must populate `AiSessionActivitySnapshot`. [migration](../../crates/graphql-orm-ai/MIGRATION.md#01022-to-01030)

### workspace-2026.09.28.1

Commit `48339be0454d` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.09.28.1)

Packages (changed in bold): **`graphql-orm` 0.33.1, `graphql-orm-macros` 0.33.1**; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; `graphql-orm-ai-tool-profiles` 0.14.0; **`graphql-orm-ai` 0.102.2**; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.5.3**.

- **No action** — ORM/macros 0.33.1: Federation fixture release identity [migration](../../MIGRATION.md#0330-to-0331-federation-fixture-release-identity) · [changelog](../../CHANGELOG.md#0331---2026-09-28)
- **No action** — AI 0.102.2: This patch corrects test fixtures that assumed generated creation timestamps matched explicit lease timestamps; AI schema module remains `0.68.0`. [migration](../../crates/graphql-orm-ai/MIGRATION.md#01021-to-01022) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#01022---2026-09-28)
- **Action needed** — AI 0.102.1: Apply AI schema module `0.68.0` through the normal managed schema workflow. [migration](../../crates/graphql-orm-ai/MIGRATION.md#01020-to-01021) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#01021---2026-09-28)
- **No action** — Router 0.5.3: Rebuild the router from the reviewed lockfile to adopt Hive 0.2.19 and the `domain` 0.12.3 security fixes for RUSTSEC-2026-0310. [migration](../../crates/graphql-orm-router/MIGRATION.md#052-to-053) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#053---2026-09-27)

### workspace-2026.09.26.1

Commit `fb0a367d9fab` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.09.26.1)

Packages (changed in bold): `graphql-orm` 0.33.0, `graphql-orm-macros` 0.33.0; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; **`graphql-orm-ai-tool-profiles` 0.14.0**; **`graphql-orm-ai` 0.102.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.2.

- **No action** — AI tool profiles 0.14.0: `AiGraphqlToolProfile::automatic_mutation` is an explicit alternative to the supervised mutation constructor. [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0131-to-0140) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#0140---2026-09-26)
- **Action needed** — AI 0.102.0: Adopt AI tool profiles `0.14.0` from the same reviewed workspace release. [migration](../../crates/graphql-orm-ai/MIGRATION.md#01010-to-01020) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#01020---2026-09-26)

### workspace-2026.09.25.2

Commit `997075a3f263` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.09.25.2)

Packages (changed in bold): `graphql-orm` 0.33.0, `graphql-orm-macros` 0.33.0; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; `graphql-orm-ai-tool-profiles` 0.13.1; **`graphql-orm-ai` 0.101.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.2.

- **No action** — AI 0.101.0: Provider and retained-session heartbeat maintenance now continues polling the provider's in-flight persistence while renewal waits. [migration](../../crates/graphql-orm-ai/MIGRATION.md#01002-to-01010) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#01010---2026-09-25)

### workspace-2026.09.25.1

Commit `51a1711aef96` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.09.25.1)

Packages (changed in bold): `graphql-orm` 0.33.0, `graphql-orm-macros` 0.33.0; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; **`graphql-orm-ai-tool-profiles` 0.13.1**; `graphql-orm-ai` 0.100.2; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.2.

- **No action** — AI tool profiles 0.13.1: The validated upper bound for `AiGraphqlQueryCapabilityLimits::maximum_result_records` is now 100,000. [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0130-to-0131)

### workspace-2026.09.24.4

Commit `a094ceeaae9b` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.09.24.4)

Packages (changed in bold): `graphql-orm` 0.33.0, `graphql-orm-macros` 0.33.0; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; `graphql-orm-ai-tool-profiles` 0.13.0; **`graphql-orm-ai` 0.100.2**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.2.

- **No action** — AI 0.100.2: GraphQL SDL, existing stored recovery outcomes and schema module are unchanged. [migration](../../crates/graphql-orm-ai/MIGRATION.md#01001-to-01002) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#01002---2026-09-24)

### workspace-2026.09.24.3

Commit `e6b6113a20e9` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.09.24.3)

Packages (changed in bold): `graphql-orm` 0.33.0, `graphql-orm-macros` 0.33.0; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; `graphql-orm-ai-tool-profiles` 0.13.0; **`graphql-orm-ai` 0.100.1**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.2.

- **No action** — AI 0.100.1: Rust APIs, GraphQL SDL, schema module and stored failure semantics are unchanged. [migration](../../crates/graphql-orm-ai/MIGRATION.md#01000-to-01001) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#01001---2026-09-24)

### workspace-2026.09.24.2

Commit `0542f5b6c08b` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.09.24.2)

Packages (changed in bold): `graphql-orm` 0.33.0, `graphql-orm-macros` 0.33.0; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; **`graphql-orm-ai-tool-profiles` 0.13.0**; **`graphql-orm-ai` 0.100.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.2.

- **No action** — AI tool profiles 0.13.0: The non-exhaustive `AiError` adds `ProviderExecutionLimit`, `ProviderUsageIncomplete` and `ProviderUsageInvalid`. [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0120-to-0130)
- **Action needed** — AI 0.100.0: Adopt AI tool profiles `0.13.0` from the same workspace release. [migration](../../crates/graphql-orm-ai/MIGRATION.md#0991-to-01000) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#01000---2026-09-24)

### workspace-2026.09.24.1

Commit `3b2b18896b4c` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.09.24.1)

Packages (changed in bold): `graphql-orm` 0.33.0, `graphql-orm-macros` 0.33.0; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; `graphql-orm-ai-tool-profiles` 0.12.0; **`graphql-orm-ai` 0.99.1**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.2.

- **No action** — AI 0.99.1: Egress audit recording now acquires the backend state-machine transaction before checking existing evidence and retries only classified retryable transactions, up to … [migration](../../crates/graphql-orm-ai/MIGRATION.md#0990-to-0991)

### workspace-2026.09.23.3

Commit `13987e64c43d` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.09.23.3)

Packages (changed in bold): `graphql-orm` 0.33.0, `graphql-orm-macros` 0.33.0; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; **`graphql-orm-ai-tool-profiles` 0.12.0**; **`graphql-orm-ai` 0.99.0**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.2.

- **No action** — AI tool profiles 0.12.0: Handle the two additional non-exhaustive `AiError` variants with public codes `AI_SESSION_EXECUTION_UNBOUND` and `AI_SESSION_EXECUTION_UNAVAILABLE`. [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0110-to-0120)
- **Action needed** — AI 0.99.0: Adopt AI `0.99.0` and AI tool profiles `0.12.0` from one reviewed workspace release. [migration](../../crates/graphql-orm-ai/MIGRATION.md#0985-to-0990)

### workspace-2026.09.23.2

Commit `ef6a780cda38` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.09.23.2)

Packages (changed in bold): `graphql-orm` 0.33.0, `graphql-orm-macros` 0.33.0; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; `graphql-orm-ai-tool-profiles` 0.11.0; **`graphql-orm-ai` 0.98.5**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.2.

- **No action** — AI 0.98.5: A durably persisted dynamic-tool result with no model-visible input now advances the responder's lease proof before rejecting disclosure. [migration](../../crates/graphql-orm-ai/MIGRATION.md#0985) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0985---2026-09-23)

### workspace-2026.09.23.1

Commit `b0924bc5eb08` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.09.23.1)

Packages (changed in bold): `graphql-orm` 0.33.0, `graphql-orm-macros` 0.33.0; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; `graphql-orm-ai-tool-profiles` 0.11.0; **`graphql-orm-ai` 0.98.4**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.2.

- **No action** — AI 0.98.4: Inline dynamic and retained providers no longer stall when a heartbeat or live output timer encounters a tool holding the shared run lease. [migration](../../crates/graphql-orm-ai/MIGRATION.md#0984) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0984---2026-09-23)

### workspace-2026.09.22.1

Commit `0278bee62474` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.09.22.1)

Packages (changed in bold): **`graphql-orm` 0.33.0, `graphql-orm-macros` 0.33.0**; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; `graphql-orm-ai-tool-profiles` 0.11.0; **`graphql-orm-ai` 0.98.3**; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.5.2**.

- **No action** — ORM/macros 0.33.0: authorization-aware pagination [migration](../../MIGRATION.md#0320-to-0330-authorization-aware-pagination) · [changelog](../../CHANGELOG.md#0330---2026-09-21)
- **Action needed** — ORM/macros 0.32.0: Federation entity keys and a shareable `PageInfo` [migration](../../MIGRATION.md#0311-to-0320-federation-entity-keys-and-a-shareable-pageinfo) · [changelog](../../CHANGELOG.md#0320---2026-09-17)
- **No action** — AI 0.98.3: `provider-grok-acp` is additive and disabled by default. [migration](../../crates/graphql-orm-ai/MIGRATION.md#0983) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0983---2026-09-22)
- **No action** — Router 0.5.2: The release adds test coverage only. [migration](../../crates/graphql-orm-router/MIGRATION.md#051-to-052) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#052---2026-09-17)

### workspace-2026.09.15.3

Commit `f1db17a7da1a` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.09.15.3)

Packages (changed in bold): **`graphql-orm` 0.31.1, `graphql-orm-macros` 0.31.1**; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; `graphql-orm-ai-tool-profiles` 0.11.0; `graphql-orm-ai` 0.98.2; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.1.

- **No action** — ORM/macros 0.31.1: patched SQL Server XML dependency [migration](../../MIGRATION.md#0310-to-0311-patched-sql-server-xml-dependency) · [changelog](../../CHANGELOG.md#0311---2026-09-15)

### workspace-2026.09.15.2

Commit `e26f213502f7` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.09.15.2)

Packages (changed in bold): `graphql-orm` 0.31.0, `graphql-orm-macros` 0.31.0; `graphql-orm-operation-catalog` 0.4.0; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; `graphql-orm-ai-tool-profiles` 0.11.0; **`graphql-orm-ai` 0.98.2**; `graphql-orm-router-protocol` 0.2.1; `graphql-orm-router` 0.5.1.

- **No action** — AI 0.98.2: Hosts may install one `Arc<AiRunAuthorization>` with `with_run_authorization` on `OrmAiSessionService` and `OrmAiRunDispositionService`. [migration](../../crates/graphql-orm-ai/MIGRATION.md#0982) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0982---2026-09-15)
- **No action** — AI 0.98.1: Hosts may opt into `AiCapabilityDiscoveryBroker::with_discovery_cache(ttl, maximum_searches)` to reuse discovery candidates across runs of the same principal and AI … [migration](../../crates/graphql-orm-ai/MIGRATION.md#0981) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0981---2026-09-15)

### workspace-2026.09.15.1

Commit `dfe6e1a9f289` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.09.15.1)

Packages (changed in bold): **`graphql-orm` 0.31.0, `graphql-orm-macros` 0.31.0**; **`graphql-orm-operation-catalog` 0.4.0**; `graphql-orm-storage` 0.6.2; `graphql-orm-backup` 0.7.2; **`graphql-orm-ai-tool-profiles` 0.11.0**; **`graphql-orm-ai` 0.98.0**; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.5.1**.

- **No action** — ORM/macros 0.31.0: native SQL Server query notifications [migration](../../MIGRATION.md#0300-to-0310-native-sql-server-query-notifications) · [changelog](../../CHANGELOG.md#0310---2026-09-07)
- **Action needed** — ORM/macros 0.30.0: checked calendar-date filters [migration](../../MIGRATION.md#0290-to-0300-checked-calendar-date-filters) · [changelog](../../CHANGELOG.md#0300---2026-08-31)
- **See changelog** — Operation catalogue 0.4.0: no dedicated section. [changelog](../../CHANGELOG.md)
- **Action needed** — AI tool profiles 0.11.0: typed result-budget failures [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0104-to-0110-typed-result-budget-failures) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#0110---2026-09-03)
- **No action** — AI tool profiles 0.10.4: resolver-first semantic discovery ranking [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0103-to-0104-resolver-first-semantic-discovery-ranking) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#0104---2026-09-02)
- **Action needed** — AI tool profiles 0.10.3: proof-bearing pre-dispatch provider failure [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0102-to-0103-proof-bearing-pre-dispatch-provider-failure) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#0103---2026-09-01)
- **Action needed** — AI 0.98.0: Conversation bootstrap now includes nullable `AiConversationRunSummary::failure_disposition` (`FailureDisposition` with Pascal naming), using the existing … [migration](../../crates/graphql-orm-ai/MIGRATION.md#0980) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0980---2026-09-15)
- **No action** — AI 0.97.2: Codex 0.154 `deprecationNotice` notifications are admitted only while the exact retained `thread/resume` response is pending. [migration](../../crates/graphql-orm-ai/MIGRATION.md#0972) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0972---2026-09-10)
- **No action** — AI 0.97.1: preserve remote tool authorization failures [migration](../../crates/graphql-orm-ai/MIGRATION.md#0970-to-0971-preserve-remote-tool-authorization-failures) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0971---2026-09-04)
- **Action needed** — AI 0.97.0: recoverable application-tool result budgets [migration](../../crates/graphql-orm-ai/MIGRATION.md#0962-to-0970-recoverable-application-tool-result-budgets) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0970---2026-09-03)
- **No action** — AI 0.96.2: schema-aligned fixed-broker execution wrappers [migration](../../crates/graphql-orm-ai/MIGRATION.md#0961-to-0962-schema-aligned-fixed-broker-execution-wrappers) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0962---2026-09-02)
- **No action** — AI 0.96.1: bounded assistant-item lifecycle continuation [migration](../../crates/graphql-orm-ai/MIGRATION.md#0960-to-0961-bounded-assistant-item-lifecycle-continuation) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0961---2026-09-02)
- **Action needed** — AI 0.96.0: retained-plan recovery and no-dispatch retry proof [migration](../../crates/graphql-orm-ai/MIGRATION.md#09514-to-0960-retained-plan-recovery-and-no-dispatch-retry-proof) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0960---2026-09-02)
- **Action needed** — AI 0.95.14: retained-resume warning interleaving [migration](../../crates/graphql-orm-ai/MIGRATION.md#09513-to-09514-retained-resume-warning-interleaving) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#09514---2026-09-01)
- **No action** — AI 0.95.13: retained web-search adoption on a fresh process [migration](../../crates/graphql-orm-ai/MIGRATION.md#09512-to-09513-retained-web-search-adoption-on-a-fresh-process) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#09513---2026-09-01)
- **Action needed** — AI 0.95.12: retained-resume readiness and pre-dispatch proof [migration](../../crates/graphql-orm-ai/MIGRATION.md#09511-to-09512-retained-resume-readiness-and-pre-dispatch-proof) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#09512---2026-09-01)
- **No action** — AI 0.95.11: absence-proven descriptor replacement [migration](../../crates/graphql-orm-ai/MIGRATION.md#09510-to-09511-absence-proven-descriptor-replacement) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#09511---2026-09-01)
- **No action** — Router 0.5.1: Rebuild consumers at the reviewed 0.5.1 monorepo revision and run their authenticated WebSocket acceptance tests. [migration](../../crates/graphql-orm-router/MIGRATION.md#050-to-051) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#051---2026-09-02)
- **Action needed** — Router: Workspace release dependency alignment [migration](../../crates/graphql-orm-router/MIGRATION.md#workspace-release-dependency-alignment)

### workspace-2026.08.31.1

Commit `7114dbf37352` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.08.31.1)

Packages (changed in bold): **`graphql-orm` 0.29.0, `graphql-orm-macros` 0.29.0**; `graphql-orm-operation-catalog` 0.3.0; **`graphql-orm-storage` 0.6.2**; **`graphql-orm-backup` 0.7.2**; **`graphql-orm-ai-tool-profiles` 0.10.2**; **`graphql-orm-ai` 0.95.10**; `graphql-orm-router-protocol` 0.2.1; **`graphql-orm-router` 0.5.0**.

- **Action needed** — ORM/macros 0.29.0: computed/relation ordering and complex relation composition [migration](../../MIGRATION.md#0270-to-0290-computedrelation-ordering-and-complex-relation-composition) · [changelog](../../CHANGELOG.md#0290---2026-08-31)
- **No action** — ORM/macros 0.27.0: conditional polymorphic relationships [migration](../../MIGRATION.md#0260-to-0270-conditional-polymorphic-relationships) · [changelog](../../CHANGELOG.md#0270---2026-08-26)
- **Action needed** — ORM/macros 0.26.0: agql-auth 0.18.0 alignment [migration](../../MIGRATION.md#0251-to-0260-agql-auth-0180-alignment) · [changelog](../../CHANGELOG.md#0260---2026-08-22)
- **Action needed** — ORM/macros 0.25.1: agql-auth 0.17.1 alignment [migration](../../MIGRATION.md#0250-to-0251-agql-auth-0171-alignment) · [changelog](../../CHANGELOG.md#0251---2026-08-22)
- **Action needed** — ORM/macros 0.25.0: agql-auth 0.17 alignment [migration](../../MIGRATION.md#0240-to-0250-agql-auth-017-alignment) · [changelog](../../CHANGELOG.md#0250---2026-08-22)
- **Action needed** — ORM/macros 0.24.0: agql-auth 0.16 alignment [migration](../../MIGRATION.md#0230-to-0240-agql-auth-016-alignment) · [changelog](../../CHANGELOG.md#0240---2026-08-22)
- **No action** — Storage 0.6.2: The public API, provider configuration, storage-key layout, persisted metadata, and feature defaults are unchanged. [migration](../../crates/graphql-orm-storage/MIGRATION.md#061-to-062) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#062---2026-08-31)
- **No action** — Backup 0.7.2: The public API, snapshot manifest, repository-key layout, restore preflight, persisted data, and feature defaults are unchanged. [migration](../../crates/graphql-orm-backup/MIGRATION.md#071-to-072) · [changelog](../../crates/graphql-orm-backup/CHANGELOG.md#072---2026-08-31)
- **No action** — AI tool profiles 0.10.2: bounded relationship-argument projection [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0101-to-0102-bounded-relationship-argument-projection) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#0102---2026-08-26)
- **Action needed** — AI tool profiles 0.10.1: provider-sized selection allow-lists [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#0100-to-0101-provider-sized-selection-allow-lists) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#0101---2026-08-26)
- **Action needed** — AI tool profiles 0.10.0: shape-aware discovery and record-cost metadata [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#090-to-0100-shape-aware-discovery-and-record-cost-metadata) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#0100---2026-08-23)
- **Action needed** — AI tool profiles 0.9.0: proof-bearing stateless native-item refusal [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#080-to-090-proof-bearing-stateless-native-item-refusal) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#090---2026-08-22)
- **Action needed** — AI tool profiles 0.8.0: canonical federated capability-index sets [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#070-to-080-canonical-federated-capability-index-sets) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#080---2026-08-21)
- **Action needed** — AI tool profiles 0.7.0: proof-bearing pre-transport budget denial [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#060-to-070-proof-bearing-pre-transport-budget-denial) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#070---2026-08-21)
- **No action** — AI 0.95.10: stable Codex cleanup namespace [migration](../../crates/graphql-orm-ai/MIGRATION.md#0959-to-09510-stable-codex-cleanup-namespace) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#09510---2026-08-28)
- **No action** — AI 0.95.9: provider-native retained-thread absence proof [migration](../../crates/graphql-orm-ai/MIGRATION.md#0958-to-0959-provider-native-retained-thread-absence-proof) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0959---2026-08-28)
- **No action** — AI 0.95.8: detached retained-session cleanup [migration](../../crates/graphql-orm-ai/MIGRATION.md#0957-to-0958-detached-retained-session-cleanup) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0958---2026-08-28)
- **No action** — AI 0.95.7: current-principal retained-session rotation [migration](../../crates/graphql-orm-ai/MIGRATION.md#0956-to-0957-current-principal-retained-session-rotation) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0957---2026-08-27)
- **No action** — AI 0.95.6: incomplete Codex web-search result metadata [migration](../../crates/graphql-orm-ai/MIGRATION.md#0955-to-0956-incomplete-codex-web-search-result-metadata) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0956---2026-08-27)
- **No action** — AI 0.95.5: schema-compatible Codex notification envelopes [migration](../../crates/graphql-orm-ai/MIGRATION.md#0954-to-0955-schema-compatible-codex-notification-envelopes) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0955---2026-08-26)
- **No action** — AI 0.95.4: schema-compatible Codex runtime warnings [migration](../../crates/graphql-orm-ai/MIGRATION.md#0953-to-0954-schema-compatible-codex-runtime-warnings) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0954---2026-08-26)
- **No action** — AI 0.95.3: bounded relationship-argument projection [migration](../../crates/graphql-orm-ai/MIGRATION.md#0952-to-0953-bounded-relationship-argument-projection) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0953---2026-08-26)
- **No action** — AI 0.95.2: compact closed selection allowlists [migration](../../crates/graphql-orm-ai/MIGRATION.md#0951-to-0952-compact-closed-selection-allowlists) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0952---2026-08-26)
- **No action** — AI 0.95.1: forward-compatible Codex web-search completion [migration](../../crates/graphql-orm-ai/MIGRATION.md#0950-to-0951-forward-compatible-codex-web-search-completion) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0951---2026-08-25)
- **No action** — AI 0.95.0: retained dynamic tools with governed built-ins [migration](../../crates/graphql-orm-ai/MIGRATION.md#0940-to-0950-retained-dynamic-tools-with-governed-built-ins) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0950---2026-08-25)
- **Action needed** — AI 0.94.0: shape-aware capability discovery [migration](../../crates/graphql-orm-ai/MIGRATION.md#0932-to-0940-shape-aware-capability-discovery) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0940---2026-08-23)
- **No action** — AI 0.93.2: consistent current-policy browser preview gates [migration](../../crates/graphql-orm-ai/MIGRATION.md#0931-to-0932-consistent-current-policy-browser-preview-gates) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0932---2026-08-23)
- **No action** — AI 0.93.1: public web-search configuration export [migration](../../crates/graphql-orm-ai/MIGRATION.md#0930-to-0931-public-web-search-configuration-export) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0931---2026-08-23)
- **No action** — AI 0.93.0: opt-in Codex app-server native web search [migration](../../crates/graphql-orm-ai/MIGRATION.md#0920-to-0930-opt-in-codex-app-server-native-web-search) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0930---2026-08-23)
- **Action needed** — AI 0.92.0: owner-authorized tool arguments and safe failures [migration](../../crates/graphql-orm-ai/MIGRATION.md#0911-to-0920-owner-authorized-tool-arguments-and-safe-failures) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0920---2026-08-23)
- **Action needed** — AI 0.91.1: Codex FixedBroker projection and retained session admission [migration](../../crates/graphql-orm-ai/MIGRATION.md#0910-to-0911-codex-fixedbroker-projection-and-retained-session-admission) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0911---2026-08-23)
- **Action needed** — AI 0.91.0: agql-auth 0.18.0 type-universe alignment [migration](../../crates/graphql-orm-ai/MIGRATION.md#0901-to-0910-agql-auth-0180-type-universe-alignment) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0910---2026-08-22)
- **Action needed** — AI 0.90.1: agql-auth 0.17.1 type-universe alignment [migration](../../crates/graphql-orm-ai/MIGRATION.md#0900-to-0901-agql-auth-0171-type-universe-alignment) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0901---2026-08-22)
- **Action needed** — AI 0.90.0: agql-auth 0.17 type-universe alignment [migration](../../crates/graphql-orm-ai/MIGRATION.md#0890-to-0900-agql-auth-017-type-universe-alignment) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0900---2026-08-22)
- **Action needed** — AI 0.89.0: agql-auth 0.16 type-universe alignment [migration](../../crates/graphql-orm-ai/MIGRATION.md#0880-to-0890-agql-auth-016-type-universe-alignment) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0890---2026-08-22)
- **Action needed** — AI 0.88.0: direct GPT-5.6 dynamic tools on Codex 0.148.0 [migration](../../crates/graphql-orm-ai/MIGRATION.md#0870-to-0880-direct-gpt-56-dynamic-tools-on-codex-01480) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0880---2026-08-22)
- **Action needed** — AI 0.87.0: retained dynamic-tool readiness input [migration](../../crates/graphql-orm-ai/MIGRATION.md#0860-to-0870-retained-dynamic-tool-readiness-input) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0870---2026-08-22)
- **No action** — AI 0.86.0: metered stateless native-item refusal [migration](../../crates/graphql-orm-ai/MIGRATION.md#0850-to-0860-metered-stateless-native-item-refusal) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0860---2026-08-22)
- **Action needed** — AI 0.85.0: executable federated bounded capability delivery [migration](../../crates/graphql-orm-ai/MIGRATION.md#0840-to-0850-executable-federated-bounded-capability-delivery) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0850---2026-08-21)
- **Action needed** — AI 0.84.0: budget reclamation and pre-transport denial (schema 0.62.0 to 0.63.0) [migration](../../crates/graphql-orm-ai/MIGRATION.md#0830-to-0840-budget-reclamation-and-pre-transport-denial-schema-0620-to-0630) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0840---2026-08-21)
- **Action needed** — AI 0.83.0: settled retained Codex interruption [migration](../../crates/graphql-orm-ai/MIGRATION.md#0820-to-0830-settled-retained-codex-interruption) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0830---2026-08-21)
- **Action needed** — AI 0.82.0: session reliability and failure disposition [migration](../../crates/graphql-orm-ai/MIGRATION.md#0810-to-0820-session-reliability-and-failure-disposition) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0820---2026-08-20)
- **Action needed** — Router 0.5.0: Align direct `agql-auth` consumers to 0.19.0 at reviewed merged revision `1d2e9fe2e1576105212a7b340a11abf8cad0382d` so the process resolves one matcher type universe. [migration](../../crates/graphql-orm-router/MIGRATION.md#040-to-050) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#050---2026-08-24)
- **Action needed** — Router 0.4.0: Align direct `agql-auth` consumers to 0.18.0 at merged revision `527d15d28e3c295a6f6b5e6d74559a7aecdc1322`. [migration](../../crates/graphql-orm-router/MIGRATION.md#031-to-040) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#040---2026-08-22)
- **Action needed** — Router 0.3.1: Align direct `agql-auth` consumers to 0.17.1 at reviewed full revision `b792241b7d9bb46bad81dde4534ae5b39857f614` and rebuild the router from the same reviewed monorepo … [migration](../../crates/graphql-orm-router/MIGRATION.md#030-to-031) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#031---2026-08-22)
- **Action needed** — Router 0.3.0: Align direct `agql-auth` consumers to 0.17.0 at the reviewed full revision. [migration](../../crates/graphql-orm-router/MIGRATION.md#020-to-030) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#030---2026-08-22)
- **Action needed** — Router 0.2.0: Replace the reviewed full-revision pin and rebuild the router. [migration](../../crates/graphql-orm-router/MIGRATION.md#014-to-020) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#020---2026-08-22)

### workspace-2026.08.20.1

Commit `6ba2d108a91e` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.08.20.1)

Packages (changed in bold): **`graphql-orm` 0.23.0, `graphql-orm-macros` 0.23.0**; **`graphql-orm-operation-catalog` 0.3.0**; **`graphql-orm-storage` 0.6.1**; **`graphql-orm-backup` 0.7.1**; **`graphql-orm-ai-tool-profiles` 0.6.0**; **`graphql-orm-ai` 0.81.0**; **`graphql-orm-router-protocol` 0.2.1**; **`graphql-orm-router` 0.1.4**.

- **Action needed** — ORM/macros 0.23.0: explicit collection-bound semantics [migration](../../MIGRATION.md#0221-to-0230-explicit-collection-bound-semantics) · [changelog](../../CHANGELOG.md#0230---2026-08-14)
- **Action needed** — ORM/macros 0.22.1: relationship semantic argument correction [migration](../../MIGRATION.md#0220-to-0221-relationship-semantic-argument-correction) · [changelog](../../CHANGELOG.md#0221---2026-08-13)
- **Action needed** — ORM/macros 0.22.0: Update `graphql-orm` and `graphql-orm-macros` together to 0.22.0 at one reviewed full Git revision. [migration](../../MIGRATION.md#0220-canonical-graphql-semantic-catalogue) · [changelog](../../CHANGELOG.md#0220---2026-08-13)
- **Action needed** — ORM/macros 0.21.1: Update `graphql-orm` and `graphql-orm-macros` together to 0.21.1 at one reviewed full Git revision. [migration](../../MIGRATION.md#0211-agql-auth-015-session-bound-delegation-alignment) · [changelog](../../CHANGELOG.md#0211---2026-08-13)
- **See changelog** — Operation catalogue 0.3.0: no dedicated section. [changelog](../../CHANGELOG.md)
- **No action** — Storage 0.6.1: The public API, provider configuration, storage-key layout, and persisted metadata are unchanged. [migration](../../crates/graphql-orm-storage/MIGRATION.md#060-to-061) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#061---2026-08-13)
- **No action** — Backup 0.7.1: The public API, snapshot manifest, repository-key layout, restore preflight, and persisted data are unchanged. [migration](../../crates/graphql-orm-backup/MIGRATION.md#070-to-071) · [changelog](../../crates/graphql-orm-backup/CHANGELOG.md#071---2026-08-13)
- **Action needed** — AI tool profiles 0.6.0: compact discovery and query-plan wire v3 [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#050-to-060-compact-discovery-and-query-plan-wire-v3) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#060---2026-08-16)
- **Action needed** — AI tool profiles 0.5.0: explicit collection-bound query plans [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#041-to-050-explicit-collection-bound-query-plans) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#050---2026-08-14)
- **Action needed** — AI tool profiles 0.4.1: exact generated relationship arguments [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#040-to-041-exact-generated-relationship-arguments) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#041---2026-08-13)
- **No action** — AI tool profiles 0.4.0: semantic query and bounded subscription capabilities [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#030-to-040-semantic-query-and-bounded-subscription-capabilities) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#040---2026-08-13)
- **Action needed** — AI 0.81.0: capability discovery and durable provider loops [migration](../../crates/graphql-orm-ai/MIGRATION.md#0800-to-0810-capability-discovery-and-durable-provider-loops) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0810---2026-08-16)
- **Action needed** — AI 0.80.0: model reasoning effort (schema 0.59.0 to 0.60.0) [migration](../../crates/graphql-orm-ai/MIGRATION.md#0800-model-reasoning-effort-schema-0590-to-0600) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0800---2026-08-15)
- **No action** — AI 0.79.0: safe tool failures and provider-session deferral (schema remains 0.59.0) [migration](../../crates/graphql-orm-ai/MIGRATION.md#0790-safe-tool-failures-and-provider-session-deferral-schema-remains-0590) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0790---2026-08-14)
- **No action** — AI 0.78.5: typed newly-bound Codex turn rejection (schema remains 0.59.0) [migration](../../crates/graphql-orm-ai/MIGRATION.md#0785-typed-newly-bound-codex-turn-rejection-schema-remains-0590) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0785---2026-08-14)
- **No action** — AI 0.78.4: Codex omitted-required object projection (schema remains 0.59.0) [migration](../../crates/graphql-orm-ai/MIGRATION.md#0784-codex-omitted-required-object-projection-schema-remains-0590) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0784---2026-08-14)
- **No action** — AI 0.78.3: exact remote read-capability delegation (schema remains 0.59.0) [migration](../../crates/graphql-orm-ai/MIGRATION.md#0783-exact-remote-read-capability-delegation-schema-remains-0590) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0783---2026-08-14)
- **No action** — AI 0.78.2: mixed static and generated read plans (schema remains 0.59.0) [migration](../../crates/graphql-orm-ai/MIGRATION.md#0782-mixed-static-and-generated-read-plans-schema-remains-0590) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0782---2026-08-13)
- **Action needed** — AI 0.78.1: atomic retained approval waits (schema 0.58.0 to 0.59.0) [migration](../../crates/graphql-orm-ai/MIGRATION.md#0781-atomic-retained-approval-waits-schema-0580-to-0590) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0781---2026-08-13)
- **No action** — AI 0.78.0: retention traversal under bounded ORM pagination (schema remains 0.58.0) [migration](../../crates/graphql-orm-ai/MIGRATION.md#0780-retention-traversal-under-bounded-orm-pagination-schema-remains-0580) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0780---2026-08-13)
- **Action needed** — AI 0.78.0: durable bounded subscription waits (schema 0.57.0 to 0.58.0) [migration](../../crates/graphql-orm-ai/MIGRATION.md#0780-durable-bounded-subscription-waits-schema-0570-to-0580) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0780---2026-08-13)
- **Action needed** — AI 0.78.0: parked provider sessions across durable waits (schema 0.58.0) [migration](../../crates/graphql-orm-ai/MIGRATION.md#0780-parked-provider-sessions-across-durable-waits-schema-0580) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0780---2026-08-13)
- **No action** — AI 0.78.0: generated GraphQL query and mutation capabilities (schema remains 0.58.0) [migration](../../crates/graphql-orm-ai/MIGRATION.md#0780-generated-graphql-query-and-mutation-capabilities-schema-remains-0580) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0780---2026-08-13)
- **No action** — AI 0.77.1: independent provider feature builds (schema remains 0.57.0) [migration](../../crates/graphql-orm-ai/MIGRATION.md#0771-independent-provider-feature-builds-schema-remains-0570) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0771---2026-08-13)
- **Action needed** — AI 0.77.0: absence-proven provider-session rebind (schema 0.56.0 to 0.57.0) [migration](../../crates/graphql-orm-ai/MIGRATION.md#0770-absence-proven-provider-session-rebind-schema-0560-to-0570) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0770---2026-08-13)
- **Action needed** — AI 0.76.1: agql-auth 0.15 session-bound delegation alignment (schema remains 0.56.0) [migration](../../crates/graphql-orm-ai/MIGRATION.md#0761-agql-auth-015-session-bound-delegation-alignment-schema-remains-0560) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0761---2026-08-13)
- **Action needed** — AI 0.76.0: authoritative durable run terminal events (schema 0.55.0 to 0.56.0) [migration](../../crates/graphql-orm-ai/MIGRATION.md#0760-authoritative-durable-run-terminal-events-schema-0550-to-0560) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0760---2026-08-12)
- **No action** — AI 0.75.1: complete durable event replay at the ORM page limit (schema remains 0.55.0) [migration](../../crates/graphql-orm-ai/MIGRATION.md#0751-complete-durable-event-replay-at-the-orm-page-limit-schema-remains-0550) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0751---2026-08-12)
- **No action** — Router protocol 0.2.1: The wire format, required-semantics behavior, public data contracts, and protocol major remain unchanged. [migration](../../crates/graphql-orm-router-protocol/MIGRATION.md#crate-020-to-021-protocol-major-remains-1) · [changelog](../../crates/graphql-orm-router-protocol/CHANGELOG.md#021---2026-08-13)
- **Action needed** — Router 0.1.4: Replace the reviewed full-revision pin and rebuild the router. [migration](../../crates/graphql-orm-router/MIGRATION.md#013-to-014) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#014---2026-08-13)

### workspace-2026.08.12.1

Commit `fac98d99e64c` · [release notes](https://github.com/Dastari/graphql-orm/releases/tag/workspace-2026.08.12.1)

Packages (changed in bold): **`graphql-orm` 0.21.0, `graphql-orm-macros` 0.21.0**; **`graphql-orm-operation-catalog` 0.1.0**; **`graphql-orm-storage` 0.6.0**; **`graphql-orm-backup` 0.7.0**; **`graphql-orm-ai-tool-profiles` 0.3.0**; **`graphql-orm-ai` 0.75.0**; **`graphql-orm-router-protocol` 0.2.0**; **`graphql-orm-router` 0.1.3**.

- **Action needed** — ORM/macros 0.21.0: Update `graphql-orm` and `graphql-orm-macros` together to 0.21.0 at one reviewed full Git revision. [migration](../../MIGRATION.md#0210-backend-neutral-operation-catalog-and-companion-derives) · [changelog](../../CHANGELOG.md#0210---2026-08-11)
- **See changelog** — Operation catalogue 0.1.0: no dedicated section. [changelog](../../CHANGELOG.md)
- **Action needed** — Storage 0.6.0: native SMB consumers update the crate version; the storage trait contracts are unchanged [migration](../../crates/graphql-orm-storage/MIGRATION.md#050-to-060) · [changelog](../../crates/graphql-orm-storage/CHANGELOG.md#060)
- **Action needed** — Backup 0.7.0: repository consolidation [migration](../../crates/graphql-orm-backup/MIGRATION.md#060-to-070-repository-consolidation) · [changelog](../../crates/graphql-orm-backup/CHANGELOG.md#070)
- **Action needed** — AI tool profiles 0.3.0: canonical JSON fingerprints [migration](../../crates/graphql-orm-ai-tool-profiles/MIGRATION.md#020-to-030-canonical-json-fingerprints) · [changelog](../../crates/graphql-orm-ai-tool-profiles/CHANGELOG.md#030---2026-08-11)
- **Action needed** — AI 0.75.0: canonical Codex tools and retained bootstrap (schema remains 0.55.0) [migration](../../crates/graphql-orm-ai/MIGRATION.md#0750-canonical-codex-tools-and-retained-bootstrap-schema-remains-0550) · [changelog](../../crates/graphql-orm-ai/CHANGELOG.md#0750---2026-08-12)
- **Action needed** — Router protocol 0.2.0: `SubgraphDescriptor` adds an optional `extensions` vector. [migration](../../crates/graphql-orm-router-protocol/MIGRATION.md#crate-010-to-020-protocol-major-remains-1) · [changelog](../../crates/graphql-orm-router-protocol/CHANGELOG.md#020---2026-08-11)
- **Action needed** — Router 0.1.3: Replace the reviewed full-revision pin and rebuild the router. [migration](../../crates/graphql-orm-router/MIGRATION.md#012-to-013) · [changelog](../../crates/graphql-orm-router/CHANGELOG.md#013---2026-08-11)
