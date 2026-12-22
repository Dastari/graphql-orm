---
title: "graphql-orm-ai"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-21
review_by: 2027-06-17
supersedes: []
---

# graphql-orm-ai

AI 0.435.0 [keeps a retained session](docs/local-harness.md#refusals-that-keep-a-retained-session)
when a local harness refuses its resume before starting a process, for example
at full process capacity.

AI 0.434.0 (**Action needed** for hosts with tenant claims) applies one
[tenant rule](docs/policy-safe-projections.md#tenant-isolation) to all five
summaries. A caller with a tenant claim no longer sees their own sessions from
another tenant or from no tenant there. Read the
[migration guide](MIGRATION.md#04330-to-04340-tenant-isolation-in-every-summary-184)
before upgrading.

AI 0.433.0 ends a [Grok](docs/local-harness.md#grok-acp-adapter-and-admission-boundary)
or [Antigravity](docs/local-harness.md#antigravity-acp-adapter-and-strict-tos-boundary)
turn when the harness reports any setting other than the registered ones.
Antigravity production launches remain disabled.

AI 0.432.0 adds opt-in [retained Claude Code sessions](docs/local-harness.md#claude-code-retained-sessions)
with approval park and resume, exact deletion and usage-scan exclusions.
Sessions stay run-scoped by default.

AI 0.431.1 wires [Antigravity verified descriptor launch](docs/local-harness.md#antigravity-acp-adapter-and-strict-tos-boundary),
executing verified inodes via `/proc/self/fd/<fd>` on Linux (requiring mounted
`procfs`; macOS read-only mount check is source-reviewed only) and fencing
spawn cancellation under the OS-user lease. Production launches remain disabled.

AI 0.431.0 adds [settled usage summaries](docs/policy-safe-projections.md#settled-usage).
Hosts can enable timestamps and counts for the caller or grant whole-scope
access separately. The list is off by default.

AI 0.430.3 adds [Claude Code streaming tests](CHANGELOG.md#unreleased---04303)
for interleaved text blocks and usage reporting.

AI 0.430.2 keeps [Antigravity child cleanup](docs/local-harness.md#antigravity-acp-adapter-and-strict-tos-boundary)
under the OS-user lease during stdio setup. Production launches remain disabled.

AI 0.430.1 adds [quota test coverage](CHANGELOG.md#unreleased---04301) for both
GraphQL naming conventions. Runtime behavior is unchanged.

AI 0.430.0 adds [optional administrative lists](docs/policy-safe-projections.md#administrative-lists)
for scope-wide budget ceilings and provider availability. Hosts can mount
either list independently.

AI 0.429.3 adds a private [Antigravity stdio transport](docs/local-harness.md#antigravity-acp-adapter-and-strict-tos-boundary)
for already-owned pipes. Production launches remain disabled.

AI 0.429.2 bounds the [Antigravity version probe](docs/local-harness.md#antigravity-acp-adapter-and-strict-tos-boundary)
even when a descendant inherits stdout. Production launches remain disabled.

AI 0.429.1 adds [regression tests](CHANGELOG.md#unreleased---04291) only.
Runtime behavior is unchanged.

AI 0.429.0 adds [optional Claude Code quota observations](docs/local-harness.md#claude-code-quota-observations).
The trusted factory can forward numeric five-hour and weekly windows to a
bounded channel. Existing hosts need no changes.

AI 0.428.0 adds [opt-in projection subscriptions](docs/policy-safe-projections.md#changed-subscriptions)
for all five summaries. Use `install_with` and `with_changed_subscriptions`
on the shared writer bus. Review [SDL and configuration changes](MIGRATION.md#04270-to-04280-projection-subscriptions-184)
before upgrading. No data migration is needed.

AI 0.427.0 adds [owner-only approval summaries](docs/policy-safe-projections.md#approval-authority)
and the `AiSessionSummary.approvals` relation. Enable lifecycle reads with
`AiProjectionPolicy::install_with` and an approval policy. The existing
installer leaves approval reads closed. No data migration is needed.
See the [migration guide](MIGRATION.md#04260-to-04270-approval-summaries-184)
for the new field in Rust struct literals.

AI 0.426.0 (**Action needed** only if calling `pool_harness_quotas`,
`apply_quota_update`, `resolve_quota_after_probe`, or GraphQL quota queries for
`antigravity`; `AI_SCHEMA_MODULE_VERSION` remains `"0.95.0"`) adds the opt-in
`provider-antigravity-acp` feature (`AiAntigravityAcpProvider`,
`AiAntigravityAcpRegistration`, `AiAntigravityAcpExecutionMode`,
`AiAntigravityAcpPlatform`, `AiAntigravityAcpReleaseManifestEntry`,
`AiAntigravityAcpUsage`, `AiAntigravityInteractiveAuthorizer`,
`AiAntigravityInteractiveGrant`, `AiAntigravityInteractiveGrantRequest`,
`AiAntigravityInteractiveGrantService`, `AiAntigravityUiSessionHandle`,
`AiAntigravityUiSessionObserver`) bound
to `local_harness:acp:antigravity` on top of shared internal `providers/acp`
primitives, keeps the production official binary allowlist closed/empty in
Slice A pending official release evidence, and unconditionally blocks
Antigravity quota pooling, quota reads/updates, and forged quota snapshots even
when the feature is disabled (#1240). See the
[Antigravity ACP boundary](docs/local-harness.md#antigravity-acp-adapter-and-strict-tos-boundary)
and the
[migration guide](MIGRATION.md#04250-to-04260-antigravity-acp-provider-slice-a-and-control-plane-restrictions-1240).

AI 0.425.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `"0.95.0"`) adds
the opt-in `provider-claude-code` feature (`AiClaudeCodeProvider`,
`AiClaudeCodeRegistration`, `AiClaudeCodeLaunchProfile`,
`AiClaudeCodeSupportedVersions`, `AiClaudeCodeWireProcess`,
`AiClaudeCodeSdkBroker`, `AiClaudeCodeUsage`) for driving the official
unmodified `claude` CLI over its `stream-json` stdio protocol in run-scoped
`BrokerOnly` mode (`--no-session-persistence`) with external `CLAUDE_CONFIG_DIR`
credential custody, `--bare` and billing/endpoint env-var refusals, exact
version allow-listing, `FencedTransport` write-fence poisoning, 3-tier
protocol tolerance, side-model drift refusal, and additive per-dispatch
`cache_write_input_tokens` / `harness_kind = "claude_code"` /
`provider_instance_id` budget attribution (#1239). See the
[local harness boundary](docs/local-harness.md#claude-code-adapter-and-admission-boundary)
and the
[migration guide](MIGRATION.md#04241-to-04250-claude-code-local-harness-provider-slice-a-1239).

AI 0.424.1 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `"0.95.0"`)
preserves explicit transient current-principal dependency outages
(`AuthServiceUnavailable`, `Store`) and timed rate-limit/abuse-control backoffs
(`AuthThrottled`, `AuthLocked`) as `ToolExecutionError::AuthorityUnavailable` /
`AiError::ToolAuthorityUnavailable` (without provenance) or
`ToolPreExecutionRejectionReason::TemporarilyUnavailable` (with provenance)
across tool execution, preauthorization, and approved execution while keeping
genuine refusals, expired references, delegated references, and changed
bindings as denials with zero executor calls and no mutation replay (#1640),
and forwards `RowPolicy::can_read_relation_transition` and
`RowPolicy::relation_read_predicate` from `AiProjectionPolicy` to the wrapped
host row policy for host entities (graphql-orm 0.337.0, #248, #255). See the
[migration guide](MIGRATION.md#04240-to-04241-principal-outage-handling-and-forwarded-row-policy-hooks-1640-248-255).

AI 0.424.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `"0.95.0"`)
reports an authority service that gave no answer as a retryable outage instead
of a denial (`ToolExecutionError::AuthorityUnavailable` maps to
`AiError::ToolAuthorityUnavailable` and the model-visible
`temporarily_unavailable` tool failure, or, for a durable invocation, to the
attested `not_started_temporarily_unavailable` refusal, #1631), and adds
policy-safe read-only projections of sessions, runs, messages and attachments
(`AiSessionSummary`, `AiRunSummary`, `AiMessageSummary`, `AiAttachmentSummary`)
that hosts can list in their own `schema_roots!`, with generated relations, no
custody columns, no generated writes, and `AiProjectionPolicy` enforcing owner,
tenant and `AiAccessPolicy` row decisions (#184). See
[remote GraphQL execution](docs/remote-graphql-execution.md),
[policy-safe AI projections](docs/policy-safe-projections.md), and the migration
guide sections for
[retryable authority outages (#1631)](MIGRATION.md#04231-to-04240-retryable-authority-outages-1631)
and
[policy-safe read-only projections (#184)](MIGRATION.md#04231-to-04240-policy-safe-read-only-projections-184).

AI 0.423.1 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `"0.95.0"`)
refuses `"id": null` on known JSON Lines events uniformly with Codex and Grok,
tightens harness-tolerance discriminator and name matching (`content_filter`,
`filters`, `rate_limited`, `ratelimited`, `fatal`, and versioned discriminator
keys such as `statusV2`), and records `ProviderError::UnknownAdapter` with
`AiError::PreTransportProviderFailed` before retained-session creation when no
adapter is registered for a turn's kind and profile (#1615). See the
[migration guide](MIGRATION.md#04230-to-04231-harness-tolerance-and-retained-turn-adapter-lookup-follow-ups-1615).

AI 0.423.0 (**Action needed** for custom `AiProvider` implementations, direct
provider calls and matches on Codex-named errors; `AI_SCHEMA_MODULE_VERSION` remains
`"0.95.0"`) identifies provider adapters by kind and provider profile, so one
runtime can hold several local harnesses, makes provider errors provider-neutral,
and drops unknown informational fields and notifications of a harness (#1036). See
the
[migration guide](MIGRATION.md#04210-to-04230-provider-adapters-by-identity-and-neutral-provider-errors-1036)
and [several harnesses in one runtime](docs/local-harness.md#several-harnesses-in-one-runtime).

AI 0.421.0 (**Action needed:** apply AI schema module `0.95.0`, which adds one
nullable column to `graphql_orm_ai_runs`) records a stored assistant answer on the
run row, so `retryAiRun` refuses, and owner cancellation leaves alone, a run that
already answered, also through a handle that hides its message rows (#1606). See
the
[migration guide](MIGRATION.md#04200-to-04210-answers-recorded-on-the-run-row-1606).

AI 0.420.0 (**Action needed** if a host serves `retryAiRun` or runs workers
through a handle that may hide rows, or on SQL Server, calls `classify_run_retry`,
or runs workers of several versions; `AI_SCHEMA_MODULE_VERSION` remains
`"0.94.0"`) refuses the retry of a `recovery_required` run that may have changed
something, also when its budget rows are hidden (#1600), resumes an approval of an
ordinary provider turn that parked its provider session (#1601), and lets owners
retry a cancelled run that provably changed nothing on every database (#1586).
See the
[migration guide](MIGRATION.md#04190-to-04200-retry-evidence-and-parked-ordinary-approvals-1586-1600-1601).

AI 0.419.0 (**Action needed if** the retention worker's database handle has an
ORM row policy or active PostgreSQL row-level security and
`message_retention_seconds` is enabled; `AI_SCHEMA_MODULE_VERSION` remains
`"0.94.0"`) makes age-based message retention on active, archived, and
pre-cutoff deleting sessions wait (`messages_blocked`, pass-level `WARN` naming
`orm_row_policy` or `database_row_security`) while row filtering cannot be
excluded so covering context-checkpoint summaries and provider-session bindings
are never left behind, and automatically invalidates leftover context
checkpoints covering already-purged messages on a later unfiltered pass (#1593).
See the
[migration guide](MIGRATION.md#04180-to-04190-active-session-message-retention-under-row-filtering-1593).

AI 0.418.0 (**Action needed** if you match on closing codes, implement a
checkpoint control yourself, or run workers of several versions;
`AI_SCHEMA_MODULE_VERSION` remains `"0.94.0"`) continues a run after an automatic
mutation (#1591), and offers a claimed approval to another worker when the first
one stopped before it used it (#1592). Neither change nor approval is used twice.
See the
[migration guide](MIGRATION.md#04170-to-04180-automatic-changes-and-claimed-approvals-are-continued-1591-1592).

AI 0.417.0 (**Action needed** if your worker closes a run itself after an error,
or you match on closing codes; `AI_SCHEMA_MODULE_VERSION` remains `"0.94.0"`) keeps runs and
subscription waits open when the database or the identity service cannot answer,
or a linked row cannot be read, instead of closing them like a refusal. The next
attempts are limited, and a wait that cannot end by itself closes one hour after
its timeout (#1527). See the
[migration guide](MIGRATION.md#04160-to-04170-temporary-failures-do-not-close-waiting-work-1527).

AI 0.416.0 (**Action needed if** the retention worker's database handle has an
ORM row policy, or its PostgreSQL role is subject to row-level security on an
AI table; `AI_SCHEMA_MODULE_VERSION` remains `"0.94.0"`, requires `graphql-orm`
`0.333.6`) keeps deleting sessions from purging proposals, cleaning/deleting
attachments, deleting subscription waiters, clearing checkpoint pointers,
purging append-only checkpoints, or finalizing while row filtering cannot be
excluded, emits a pass-level `WARN` naming `orm_row_policy` or
`database_row_security` on every filtered pass (including failed or `Forbidden`
passes), counts active sessions in `raw_checkpoint_purges_blocked` only when
expired checkpoint candidates exist, repairs damaged proposals and orphaned
subscription wait adoptions automatically on an unfiltered handle only for
sessions still in `deleting`, and replaces
growing `not_in` retention loops with constant-size primary-key paging so every
configured limit up to its documented maximum works cleanly on SQLite and
PostgreSQL (#1568, #1577). See the
[migration guide](MIGRATION.md#04150-to-04160-session-retention-under-row-filtering-and-constant-size-paging-1568-1577).

AI 0.415.0 (**Action needed**; schema module `0.93.0` to `0.94.0`, one nullable
column) refuses the owner's retry of a failed run when one of its tool calls may
have changed something, whatever the failure code is. The run records the start
of such a call in the same transaction, so runs without one stay retryable on
every database (#1576). See the
[migration guide](MIGRATION.md#04140-to-04150-retries-of-failed-runs-that-changed-something-1576).

AI 0.414.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `"0.93.0"`) closes
the tool call, approval, prepared action and subscription wait that a retry left
open, and lets session retention settle those of runs that are closed already, so
that their deleted sessions are purged. It also stops PostgreSQL's rounding of
checkpoint times, and a parked approval wait of another run, from blocking the
purge of expired raw checkpoints (#1559). See the
[migration guide](MIGRATION.md#04130-to-04140-work-that-a-closed-or-retried-run-left-open-1559).

AI 0.413.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `"0.93.0"`) lets
session retention purge the run checkpoints of an earlier attempt: a run that was
retried after a checkpoint, restored while it waited, or resumed by another
worker after an approval no longer keeps its deleted session (#1556). If a row
policy or PostgreSQL row-level security applies to the retention worker, let it
read `AiRunAttemptRecord`. See the
[migration guide](MIGRATION.md#04120-to-04130-run-checkpoints-of-earlier-attempts-1556).

AI 0.412.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `"0.93.0"`) fixes
four remaining cases where a deleted AI session could not be purged or a run
could not be closed. Non-completed run closures now close still-open tool calls
and steps as `recovery_required` (with restore closure and active worker
completion auditing a missing step on an open call instead of failing) so worker
crashes and invalid approval waits no longer block retention (#1529); owner
cancellation closes the run and every readable linked row even when an approval,
step, tool call, prepared native approval candidate, checkpoint, or attempt row
is missing or hidden, audits each missing row, marks
`owner_cancelled_effect_uncertain` on the run when a call is missing or row
filtering cannot be excluded for a started run so retries refuse fail-closed
without scanning the audit table, and lets retention close leftover rows once
visible (#1530); waits of a deleting session close even when
`principal_reference` cannot be decoded while active and archived sessions stay
open (#1531); and owner-mismatched sessions keep refusing automatically while
logging `session_id` and documenting operator detection and owner settlement
(#1532).
See the [migration guide](MIGRATION.md#04112-to-04120-deleted-session-purge-and-run-closure-1529-1530-1531-1532).

AI 0.411.2 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `"0.93.0"`) moves
repeated inline manifest dependencies to workspace inheritance with identical
resolved dependencies and packaged requirements (#1539).

AI 0.411.1 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `"0.93.0"`)
replaces fixed sleeps, tight wall-clock bounds, and short deadlines in AI tests
with explicit signals, durable state polling, and generous bounds (refs #1542;
test changes only, no API, schema or behavior change).
See the [migration guide](MIGRATION.md#04110-to-04111-replace-fixed-waits-and-tight-timeouts-in-ai-tests-1542).

AI 0.411.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `"0.93.0"`) adds the
opt-in `postgres-hybrid-tls` feature, which selects hybrid post-quantum TLS for
PostgreSQL connections instead of `postgres` (refs #1467).
See the [migration guide](MIGRATION.md#04100-to-04110-opt-in-hybrid-post-quantum-tls-for-postgresql-1467).

AI 0.410.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `"0.93.0"`) fixes
SQL Server identifier and index assertions in `tests/schema_module.rs` and runs
`--test schema_module` in both the PostgreSQL and SQL Server parity lanes in CI
and release validation (#1535). See the
[migration guide](MIGRATION.md#04080-to-04100-sql-server-and-postgresql-schema-module-test-coverage-1535).

AI 0.408.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `"0.93.0"`) lets a
deleted session be purged while its run waits. An approval wait of a deleting
session closes even when the owner can no longer be resolved (#1523), and a
subscription wait closes its tool call with its run. A linked row that a row
policy or database row security may hide from a worker no longer closes a healthy
wait, expires a granted approval or deletes a parked provider session, and work
that cannot be read does not hold up the work behind it (#1524).
See the [migration guide](MIGRATION.md#04070-to-04080-waits-of-deleted-sessions-and-unreadable-linked-rows-1523-1524).

AI 0.407.0 (**Action needed**; schema module `0.92.0` to `0.93.0`, the same
migration as 0.406.0) keeps one defective OpenAI background submission from
blocking the others. Claims and expiry postpone it, audit it once and go on, and
they read their queue in index order (#1518). Expiry also closes the run of an
archived or deleted session, so that retention can purge it, and a restore closes
open submissions with their runs. `close_expired` now needs a live runtime
epoch. Five internal queries also sort by their intended key first:
reconciliation claims the longest-due submission and closes the oldest deadlines
first, and expired run checkpoints are no longer left behind a recent one with a
lower ID (#1514).

AI 0.406.0 (**Action needed**; schema module `0.92.0` to `0.93.0`) stores which
kinds of claim failure a subscription wait has already audited, so each failure
episode writes at most one audit row per kind across workers and restarts. It
also adds an index so claim passes read their candidates in order instead of
sorting them, and compares the runtime's expiry times as 64-bit integers so they
keep working after 2038 (#1128). On SQLite and PostgreSQL, a second index lets
usage reads with a time range read only the requested scope (#1127). The
migration adds one defaulted column and these indexes.
See the [migration guide](MIGRATION.md#04050-to-04070-subscription-waits-usage-index-and-background-reconciliation-1127-1128-1514-1518).

AI 0.405.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`)
splits four more oversized internal modules (`providers/codex_app_server`,
`provider_calls`, `orm_subscription_waits`, and `capability_delivery`) into thin
Rust 2018+ module roots and cohesive private submodules with no effective
visibility widened and no public Rust API, GraphQL SDL, persistence, or
intended behavioral changes (#506). No function was split or rewritten and no
helper was extracted; the edits beyond moves are module-internal `pub(super)`
markers, import paths, doc-link targets, two re-export adjustments and the live
Codex test paths in the provider-session guide, all listed in the migration
guide. `tracing` events without an explicit target now report the new
submodule path: the ignored-notification warning in `codex_app_server` reports
`graphql_orm_ai::providers::codex_app_server::protocol_notifications`, and the
four `claim_next` events in `orm_subscription_waits` report
`graphql_orm_ai::orm_subscription_waits::claiming::claim_next`
(`provider_calls` and `capability_delivery` emit none), so filters on an exact
module path need updating while crate and module-prefix filters still match.
See the [migration guide](MIGRATION.md#04040-to-04050-internal-module-decomposition-506).

AI 0.404.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`)
splits five more oversized internal modules (`orm_coordinator`,
`providers/openai`, `orm_tools`, `orm_approvals`, and `orm_runs`) into thin Rust
2018+ module roots and cohesive private submodules with no effective visibility
widened and no public Rust API, GraphQL SDL, persistence, or intended behavioral
changes (#506). No function was split or rewritten and no helper was extracted;
the edits beyond moves are module-internal `pub(super)` markers, import paths,
doc-link targets, one test-fixture path and the heartbeat test's `include!`
path, all listed in the migration guide. `tracing` events without an explicit
target now report the new submodule path (for example
`graphql_orm_ai::orm_runs::lifecycle::claim` instead of
`graphql_orm_ai::orm_runs`; also `orm_coordinator` and, from 0.403.0,
`orm_supervised_coordinator`), so filters on an exact module path need
updating while crate and module-prefix filters still match. See the
[migration guide](MIGRATION.md#04030-to-04040-internal-module-decomposition-506).

AI 0.403.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`)
splits ten more oversized internal modules (`providers/anthropic`,
`remote_execution`, `runtime`, `orm_checkpoints`, `orm_sessions`, `orm_budget`,
`orm_configuration`, `orm_restore`, `orm_supervised_coordinator`, and
`orm_runtime_recovery`) into thin Rust 2018+ module roots and cohesive private
submodules with no effective visibility widened and no public Rust API, GraphQL
SDL, persistence, or intended behavioral changes (#506). Three extractions are
not pure moves: `verify_stateless_replay_evidence` out of the checkpoint
`adopt`, the phase helpers of `execute_turn_step` in the supervised
coordinator, and the `send_message` prepare/persist split; the migration guide
lists every non-move edit. See the
[migration guide](MIGRATION.md#04020-to-04030-internal-module-decomposition-506).

AI 0.402.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`)
splits six more oversized internal modules (`orm_proposals`,
`providers/ollama`, `entity_references`, `tools`, `providers/chat_completions`,
and `orm_context_compaction`) into thin Rust 2018+ module roots and cohesive
private submodules with no effective visibility widened and no public Rust API,
GraphQL SDL, persistence, or behavioral changes (#506). See the
[migration guide](MIGRATION.md#04010-to-04020-internal-module-decomposition-506).

AI 0.401.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`)
splits six oversized internal modules (`grok_acp_provider/registration`,
`orm_provider_session/validation`, `orm_provider_session/service`,
`harness_control_plane/catalog`, `harness_control_plane/maintenance`, and
`telemetry/lifecycle`) into thin Rust 2018+ module roots and cohesive private
submodules with no effective visibility widened and no public Rust API, GraphQL
SDL, persistence, or behavioral changes (#506). See the
[migration guide](MIGRATION.md#04000-to-04010-internal-module-decomposition-506).

AI 0.400.0 (**Action needed** for direct `agql-auth` consumers;
`AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`) adopts published `agql-auth`
`v0.29.0` (commit `b2083ad02642e9b338e85f71cb56ae620e4d716d`, with `pqc` off by
default) alongside `graphql-orm` `0.325.0` (#1462). Hosts that pass Auth types
must adopt the same `agql-auth` Git tag. See the
[migration guide](MIGRATION.md#03990-to-04000-adopt-agql-auth-v0290-1462).

AI 0.399.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `"0.92.0"`)
enables `rustls/prefer-post-quantum` under `provider-tls-aws-lc` so outbound
provider TLS clients prefer hybrid post-quantum `X25519MLKEM768` key exchange
with classical `X25519` fallback (#1463). `provider-tls-ring` remains free of
`aws-lc-rs`, but cannot negotiate post-quantum key exchange because `ring` has
no ML-KEM implementation; prefer `provider-tls-aws-lc` when post-quantum TLS
key exchange is required. If the host process installs its own process-wide
`rustls` crypto provider (such as `ring`), the AI provider clients inherit it
instead of preferring `X25519MLKEM768` (the `graphql-orm-storage` `s3` client
builds its own `aws-lc-rs` provider and is unaffected). See the
[migration guide](MIGRATION.md#03981-to-03990-prefer-hybrid-post-quantum-x25519mlkem768-tls-key-exchange-1463)
and [TLS stack configuration](docs/configuration.md#provider-tls-stack).

AI 0.398.1 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.92.0`) fixes a
`-D dead_code` Clippy error on deprecated
`OpenAiProvider::with_entity_reference_delivery_age` in single-provider
`provider-xai` and `provider-openai-compatible` builds without
`provider-openai`. See the
[migration guide](MIGRATION.md#03980-to-03981-single-provider-clippy-dead_code-fix).

AI 0.398.0 (**Action needed**; `AI_SCHEMA_MODULE_VERSION` advances from
`0.91.0` to `0.92.0`) promotes the `next/breaking` batch onto `main` `0.397.0`
(`workspace-2026.12.10.4`), adopting `agql-auth` `v0.28.1`
(`1ea36861b9d0e553524dbfde36fb170d181d4045`, #1119), opt-in `tool-media-image`
(#1035), `#1063` disclosure/entity-ref/harness-env hardening, backup
schema-module preflight and per-table streaming restore (#1097, #1130),
capability broker v3 (#551), and Codex consuming turn dispatch (#828), while
preserving opt-in `mssql-rustls` (#1295) and `main` 0.209.0–0.397.0.
See the [migration guide](MIGRATION.md#03980-promote-nextbreaking-with-agql-auth-v0281-and-schema-module-0920-1119).

AI 0.209.0 uses published `agql-auth` `v0.28.1` (commit
`1ea36861b9d0e553524dbfde36fb170d181d4045`) and ORM 0.313.0 (no schema or data
migration; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) (#1119). Hosts that
pass Auth types must adopt the same `agql-auth` Git tag.
[Migration guide](MIGRATION.md#02090-adopt-agql-auth-v0281-1119)

AI 0.208.0 combines the breaking release (`0.205.0`–`0.207.0`: opt-in
`tool-media-image` + startup validation, `agql-auth` `v0.28.0`) with main's
`0.202.0`–`0.204.0` SSE decoder fixes, set-based retention deletes, claim
backoff, and batched approval listing (`AI_SCHEMA_MODULE_VERSION` remains
`0.91.0`).
[Migration guide](MIGRATION.md#02080-sync-main-02040-into-the-breaking-release)

AI 0.207.0 uses published `agql-auth` `v0.28.0` (commit
`9069f57107e24d671e163173268d8a18adc35e07`) and ORM 0.304.0 (no schema or data
migration; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) (#1119). Hosts that
pass Auth types must adopt the same `agql-auth` Git tag.
[Migration guide](MIGRATION.md#adopt-agql-auth-v0280-1119)

AI 0.206.0 fails fast at startup in `AiRuntimeBuilder::build` with
`AiError::InvalidConfiguration` (naming `tool-media-image`) when
`tool-media-image` is disabled and any registered tool declares `result_media`
or any `tool_result_media_resolver` is configured, keeping runtime
`AiError::Forbidden` guards as defense-in-depth (no schema or data migration;
`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) (#1035).
[Migration guide](MIGRATION.md#opt-in-tool-media-image-feature-for-protected-tool-result-image-decoding-1035)

AI 0.205.0 gates `image` (`=0.25.10`, JPEG/PNG codecs) behind the opt-in
`tool-media-image` Cargo feature so hosts not decoding protected tool-result
images do not compile image codecs; builds without `tool-media-image` fail
closed with `AiError::Forbidden` on image decode, media-tool preflight, and
retained image reopening (no schema or data migration; `AI_SCHEMA_MODULE_VERSION`
remains `0.91.0`; `0.204.0` is reserved for `main`) (#1035).
[Migration guide](MIGRATION.md#opt-in-tool-media-image-feature-for-protected-tool-result-image-decoding-1035)

AI 0.203.0 merges main's AI 0.200.0 (usage sub-channels, IANA rollups and
external usage ingestion, scope key bounds, injectable session clock, and
subscription-wait quarantine follow-ups) into the breaking line and advances
`AI_SCHEMA_MODULE_VERSION` to `0.91.0`, combining the breaking line's `0.89.0`
additions with main's `0.90.0` additions; `0.202.0` is reserved for main.
[Migration guide](MIGRATION.md#sync-main-ai-02000-into-the-breaking-release)

AI 0.201.0 updates `AiBackupRestorePreflight::restore_backup_rows` to take a
per-table streaming `graphql_orm::graphql::orm::BackupTableRowSource` matching
ORM 0.287.0 (no schema or data migration; `AI_SCHEMA_MODULE_VERSION` remains
`0.89.0`) (#1130).
[Migration guide](MIGRATION.md#per-table-streaming-source-for-aibackuprestorepreflightrestore_backup_rows-1130)

AI 0.199.0 re-exports tool profiles 0.49.0's private `AiDisclosureSchema`
fields with validated constructors and accessors, makes resolved
entity-reference delivery default-off on all six built-in HTTP provider
adapters (matching local-process adapters; opt in with
`with_resolved_entity_reference_delivery`), and adds an empty-by-default
`AiHarnessEnvironmentAllowlist` for local harness processes.
[Migration guide](MIGRATION.md#private-disclosure-schema-fields-default-off-http-entity-references-and-local-harness-environment-allowlist-1063)

AI 0.198.0 adds `AiBackupSchemaModuleIdentity` and `AiBackupRestorePreflight`
(with opt-in `require_identity` strict mode) so hosts record the AI schema
module ID, version, and compiled fingerprint in backup metadata and refuse
backups taken by a newer AI schema module (or carrying a malformed identity, or
lacking an identity under strict mode) with a typed error before any rows are
imported, while routing older-module backups, same-version fingerprint
mismatches, and default pre-identity backups through the existing
reviewed-mismatch path. No schema or data migration is needed
(`AI_SCHEMA_MODULE_VERSION` remains `0.91.0`).
See the [migration guide](MIGRATION.md#backup-schema-module-identity-and-pre-import-newer-module-refusal-1097).

AI 0.197.0 merges main's AI 0.189.0 and 0.190.0 changes (custody field-policy
row-independence forwarding and per-principal session triage) into the breaking
line, combining main's `0.88.0` triage tables with the breaking line's `0.87.0`
additions under `AI_SCHEMA_MODULE_VERSION = "0.89.0"`.
[Migration guide](MIGRATION.md#sync-main-ai-01900-into-the-breaking-release)

AI 0.188.0 clamps the fixed broker's Changed predicate ceiling to the runtime's
deployment egress boundary, closes audited egress-denied durable waits at
queueing or adoption with terminal code `subscription_egress_denied` (advancing
`AI_SCHEMA_MODULE_VERSION` to `0.89.0` for the persisted `"failed"` adoption
state and requiring custom checkpoint adapters/wrappers to implement
`subscription_adoption_egress_denied_closed`), and validates hidden and unknown
predicate fields through the same pre-compilation path with uniform
`InvalidInput` errors during wait registration.
[Migration guide](MIGRATION.md#clamp-broker-changed-predicate-ceiling-and-unify-registration-errors-1043)

AI 0.186.0 uses storage 0.26 for the `BlobStore` and `StorageByteStream` types
in its public attachment APIs.
[Migration guide](MIGRATION.md#align-storage-types-used-by-attachment-apis)

AI 0.184.0 validates manifest and standalone GraphQL tools against the exact
finished SDL during registration. Source it from the mounted owning schema
or verify it against an independently provisioned active target pin.
Compile typed capability catalogs and their broker indexes from that same
SDL and logical target. The runtime rejects mismatched registrations and
refuses broker metadata and execution from stale indexes.
[Migration guide](MIGRATION.md#validate-ai-tools-against-finished-sdl-912)

AI 0.183.0 carries main's explicit test backend selection into the breaking
branch. See the
[migration guide](MIGRATION.md#01820-to-01830-breaking-branch-test-backends).

AI 0.182.0 shares capability field and aggregate summaries across grouped
roots to reduce discovery index memory.
[Migration guide](MIGRATION.md#share-ai-capability-entry-metadata-551)

AI 0.181.0 lets generated read targets opt in to a reviewed resolver
catalogue. Broker discovery and metadata replies use the effective provider
output cap. [Migration guide](MIGRATION.md#pin-a-reviewed-ai-query-resolver-export-934)

The next breaking graphql-orm-ai release changes the Codex app-server process
trait to a consuming turn dispatch. The local harness, Grok ACP and Codex
app-server support per-registration opt-in for resolved entity references
with a freshness bound. Review process retention before enabling it.
[Entity reference delivery](docs/entity-references.md#adapters-for-a-local-process) ·
[Codex host migration](MIGRATION.md#breaking-release-unreleased)

SQL Server hosts with a customized covering legacy approval index must review
its replacement before applying the upgrade.
[Approval index migration](MIGRATION.md#sql-server-covering-approval-lookup-index)

The same release moves the fixed capability broker to version 3: a `browse`
operation lists capabilities by namespace, capability and operation after
host policy, and generated keyset roots return server-held continuation
handles. Fixed-broker sessions rebind once.
[Broker version 3](docs/capability-discovery-and-execution.md#broker-version-3-browsing-and-continuation-handles) ·
[Question-to-execute benchmark](docs/capability-discovery-and-execution.md#question-to-execute-acceptance-benchmark) ·
[migration](MIGRATION.md#capability-broker-version-3-551)

AI 0.178.0 reduces allocations while building discovery policy batches.
[Migration guide](MIGRATION.md#internal-discovery-batching-551)

AI 0.176.0 lets fixed-broker hosts opt in to bounded discovery descriptions
for scoped list and keyset ID reads.
[Scoped discovery descriptions](docs/capability-discovery-and-execution.md#scoped-discovery-descriptions)

AI 0.175.0 reduces discovery allocations by appending grouped roots directly
to the existing policy batches.
[Migration guide](MIGRATION.md#grouped-root-discovery-allocation-reduction-551)

AI 0.174.0 reuses discovery ranking after fresh policy admission when all
retained entities keep their grouped roots.
[Migration guide](MIGRATION.md#capability-discovery-ranking-reuse-551)

Under the classified native supervised coordinator, a fixed-broker session
can also reach generated mutations, which are classified, rule-checked and
approved as the resolved mutation. Apply AI schema module 0.91.0 (superseding unreleased 0.86.0, 0.87.0 and 0.89.0 and main's 0.90.0).
[Generated mutations through the broker](docs/capability-discovery-and-execution.md#generated-mutations-through-the-fixed-broker) ·
[migration](MIGRATION.md#generated-mutations-through-the-capability-broker-551)

A fixed-broker session can also opt in to generated subscriptions, which the
host registers as durable waits classified by the resolved subscription;
the wait answers the provider's broker call.
[Generated subscriptions through the broker](docs/capability-discovery-and-execution.md#generated-subscriptions-through-the-fixed-broker) ·
[migration](MIGRATION.md#generated-subscriptions-through-the-capability-broker-551)

AI 0.397.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) splits
the internal `orm_checkpoints/persist` monolith into a thin Rust 2018+ module
root and 5 cohesive private submodules (`authority`, `commit`, `evidence`,
`validation`, and `writer`) with no effective visibility widened and no public
Rust API, GraphQL SDL, persistence, or behavioral changes (#506). See the
[migration guide](MIGRATION.md#03880-to-03970-internal-orm_checkpointspersist-module-decomposition).

AI 0.396.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) splits
the internal `ui_intents` monolith into a thin Rust 2018+ module root and 4
cohesive submodules (`catalog`, `delivery`, `descriptor`, and `schema`) with no
effective visibility widened and no public Rust API, GraphQL SDL, persistence,
or behavioral changes (#506). See the
[migration guide](MIGRATION.md#03880-to-03960-internal-ui_intents-module-decomposition).

AI 0.395.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) splits
the internal `orm_runs/recovery/classification` monolith into a thin Rust
2018+ module root and 5 cohesive submodules (`assistant_output`,
`authorization`, `entry`, `tool_batch`, and `transition`) with no effective
visibility widened and no public Rust API, GraphQL SDL, persistence, or
behavioral changes (#506). See the
[migration guide](MIGRATION.md#03880-to-03950-internal-orm_runsrecoveryclassification-module-decomposition).

AI 0.394.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) splits
the internal `orm_supervised_coordinator/mutations` monolith into a thin Rust
2018+ module root and 4 cohesive production submodules (`approval`,
`automatic`, `dispatch`, and `native_approval`) with no effective visibility
widened and no public Rust API, GraphQL SDL, persistence, or behavioral changes
(#506). See the
[migration guide](MIGRATION.md#03790-to-03940-internal-orm_supervised_coordinatormutations-module-decomposition).

AI 0.393.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) splits
the internal `providers/anthropic/provider` monolith into a thin Rust 2018+
module root and 4 cohesive private submodules (`types`, `builder`, `options`,
and `dispatch`) with no effective visibility widened and no public Rust API,
GraphQL SDL, persistence, or behavioral changes (#506). See the
[migration guide](MIGRATION.md#03790-to-03930-internal-providersanthropicprovider-module-decomposition).

AI 0.392.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`)
migrates `harness_control_plane/mod.rs` to a thin Rust 2018+ module root
(`harness_control_plane.rs`) and 6 cohesive private submodules
(`access_policy`, `identity`, `limits`, `locking`, `urls`, and `validation`)
with no effective visibility widened and no public Rust API, GraphQL SDL,
persistence, or behavioral changes (#506). See the
[migration guide](MIGRATION.md#03790-to-03920-internal-harness_control_plane-root-module-decomposition).

AI 0.391.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) splits
the internal `orm_session_retention/prune/tool_payloads` monolith into a thin
Rust 2018+ module root and 4 cohesive production submodules (`apply`,
`collect`, `graph`, and `purge`) with no effective visibility widened and no
public Rust API, GraphQL SDL, persistence, or behavioral changes (#506). See
the
[migration guide](MIGRATION.md#03790-to-03910-internal-orm_session_retentionprunetool_payloads-module-decomposition).

AI 0.390.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) splits
the internal `orm_live_delta` monolith into a thin Rust 2018+ module root and
5 cohesive production submodules (`activity`, `batch`, `limits`, `service`, and
`validation`) with no effective visibility widened and no public Rust API,
GraphQL SDL, persistence, or behavioral changes (#506). See the
[migration guide](MIGRATION.md#03790-to-03900-internal-orm_live_delta-module-decomposition).

AI 0.389.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) splits
the internal `orm_session_triage/hooks` monolith into a thin Rust 2018+ module
root and 4 cohesive production submodules (`active_runs`, `run_terminal`,
`session_lifecycle`, and `user_attention`) with no effective visibility widened
and no public Rust API, GraphQL SDL, persistence, or behavioral changes (#506).
See the
[migration guide](MIGRATION.md#03790-to-03890-internal-orm_session_triagehooks-module-decomposition).

AI 0.388.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) splits
the internal `rules/constraints` monolith into a thin Rust 2018+ module root
and 4 cohesive submodules (`budget`, `enums`, `limits`, and `set`) with no
effective visibility widened and no public Rust API, GraphQL SDL, persistence,
or behavioral changes (#506). See the
[migration guide](MIGRATION.md#03790-to-03880-internal-rulesconstraints-module-decomposition).

AI 0.387.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) splits
the internal `orm_sessions/service` monolith into a thin Rust 2018+ module
root and 6 cohesive production submodules (`access`, `builders`, `inbox`,
`protection`, `session_service`, and `types`) with no effective visibility
widened and no public Rust API, GraphQL SDL, persistence, or behavioral
changes (#506). See the
[migration guide](MIGRATION.md#03790-to-03870-internal-orm_sessionsservice-module-decomposition).

AI 0.386.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) splits
the internal `providers/mock` monolith into a thin Rust 2018+ module root and 4
cohesive submodules (`types`, `wire_capture`, `builders`, and `provider`) with
no effective visibility widened and no public Rust API, GraphQL SDL,
persistence, or behavioral changes (#506). See the
[migration guide](MIGRATION.md#03790-to-03860-internal-providersmock-module-decomposition).

AI 0.385.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) splits
`src/orm_tools/application.rs` into a thin Rust 2018+ module root with explicit
visibility-preserving re-exports and 5 cohesive submodules (`access`,
`classification`, `native_blocked`, `protection`, and `service`) with no
effective visibility widened and no public Rust API, GraphQL SDL, persistence,
or behavioral changes (#506). See the
[migration guide](MIGRATION.md#03700-to-03850-internal-orm_toolsapplication-module-decomposition).

AI 0.384.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) splits
the internal `orm_background/receipts` monolith into a thin Rust 2018+ module
root and 5 cohesive submodules (`matching`, `query`, `recovery`, `terminal`,
and `validation`) with no effective visibility widened and no public Rust API,
GraphQL SDL, persistence, or behavioral changes (#506). See the
[migration guide](MIGRATION.md#03700-to-03840-internal-orm_backgroundreceipts-module-decomposition).

AI 0.383.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) splits
the internal `orm_coordinator/boundaries` monolith into a thin Rust 2018+
module root and 5 cohesive submodules (`output_writer`, `provider_turn`,
`rule_resolver`, `run_control`, and `tool_executor`) with no effective
visibility widened and no public Rust API, GraphQL SDL, persistence, or
behavioral changes (#506). See the
[migration guide](MIGRATION.md#03700-to-03830-internal-orm_coordinatorboundaries-module-decomposition).

AI 0.382.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) splits
the internal `control_plane` monolith into a thin Rust 2018+ module root, 3
cohesive production submodules (`roots`, `derivation`, and `admission`), and a
`tests` submodule with no effective visibility widened and no public Rust API,
GraphQL SDL, persistence, or behavioral changes (#506). See the
[migration guide](MIGRATION.md#03700-to-03820-internal-control_plane-module-decomposition).

AI 0.381.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) splits
`src/providers/codex_app_server/provider.rs` into a thin Rust 2018+ module root
and 6 cohesive submodules (`adapter`, `ai_provider`, `capabilities`,
`deletion`, `sessions`, and `stream`) with no effective visibility widened and
no public Rust API, GraphQL SDL, persistence, or behavioral changes (#506). See
the
[migration guide](MIGRATION.md#03700-to-03810-internal-codex-app-server-provider-module-decomposition).

AI 0.380.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`) splits
the internal `provider/background` monolith into a thin Rust 2018+ module root
and 3 cohesive production submodules (`observation`, `retrieval`, and
`submission`) with no effective visibility widened and no public Rust API,
GraphQL SDL, persistence, or behavioral changes (#506). See the
[migration guide](MIGRATION.md#03700-to-03800-internal-providerbackground-module-decomposition).

AI 0.379.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`;
`0.371.0`–`0.378.0` are folded into this release) splits nine more internal
monoliths (`orm_subscriptions`, `orm_tools/broker/dispatch`,
`orm_provider_session/static_offering`, `skills`,
`capability_delivery/contracts`, `providers/anthropic/normalizer`,
`orm_sessions/reads`, `orm_budget_provisioning`, and
`orm_approvals/decisions`) into Rust 2018+ module roots and cohesive
submodules with no effective visibility widened and no public Rust API,
GraphQL SDL, persistence, or behavioral changes (#506). See the
[migration guide](MIGRATION.md#03700-to-03790).

AI 0.370.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`;
`0.362.0`–`0.369.0` are folded into this release) splits nine more internal
monoliths (`session_triage`, `orm_subscription_waits/adoption`,
`orm_skills/mutations`, `orm_session_retention/native_checkpoints`,
`providers/openai/deletion`, `orm_approvals/request`,
`providers/codex_app_server/process`, `orm_session_retention/service`, and
`orm_configuration/budget_reclamation`) into Rust 2018+ module roots and
cohesive submodules with no effective visibility widened and no public Rust
API, GraphQL SDL, persistence, or behavioral changes (#506). See the
[migration guide](MIGRATION.md#03610-to-03700).

AI 0.361.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`;
`0.353.0`–`0.360.0` are folded into this release) splits nine more internal
monoliths (`orm_runs/dependents`, `providers/openai/background`,
`orm_configuration/policies`, `proposals`, `orm_tool_result_preview`,
`orm_coordinator/execution`, `subscription_waits`,
`orm_session_retention/validation`, and `runtime/tools`) into Rust 2018+ module
roots and cohesive submodules with no effective visibility widened and no
public Rust API, GraphQL SDL, persistence, or behavioral changes (#506). See
the
[migration guide](MIGRATION.md#03520-to-03610-internal-module-decompositions).

AI 0.352.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`;
`0.344.0`–`0.351.0` are folded into this release) splits nine more internal
monoliths (`run_state`, `orm_configuration/provider_profiles`,
`orm_tools/types`, `orm_restore/attachment_audit`,
`orm_attachments/artifact_cleanup`, `orm_checkpoints/supervised_batch`,
`provider/dynamic_tools`, `providers/codex_app_server/turn_input`, and
`custody_field_policy`) into Rust 2018+ module roots and cohesive submodules
with no effective visibility widened and no public Rust API, GraphQL SDL,
persistence, or behavioral changes (#506). See the
[migration guide](MIGRATION.md#03430-to-03520-internal-module-decompositions).

AI 0.343.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`;
`0.335.0`–`0.342.0` are folded into this release) splits nine more internal
monoliths (`orm_attachments/upload`, `providers/openai/normalizer`,
`capability_delivery/broker_dispatch`, `orm_attachments/cleanup`,
`providers/codex_app_server/schema_projection`, `orm_background/retrieval`,
`capability_delivery/surface`, `orm_sessions/messages`, and
`orm_session_triage/reads`) into Rust 2018+ module roots and cohesive
submodules with no effective visibility widened and no public Rust API, GraphQL
SDL, persistence, or behavioral changes (#506). See the
[migration guide](MIGRATION.md#03340-to-03430-internal-module-decompositions).

AI 0.334.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`;
`0.326.0`–`0.333.0` are folded into this release) splits nine more internal
monoliths (`orm_attachments/lifecycle`, `provider_calls/dynamic_tools`,
`orm_session_retention/checkpoints`, `budget`, `providers/openai_webhooks`,
`orm_checkpoints/supervised_turn`, `orm_checkpoints/native/source_validation`,
`orm_session_retention/finalize`, and `orm_runs/tool_calls/start`) into Rust
2018+ module roots and cohesive submodules with no effective visibility widened
and no public Rust API, GraphQL SDL, persistence, or behavioral changes (#506).
See the
[migration guide](MIGRATION.md#03250-to-03340-internal-module-decompositions).

AI 0.325.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`;
`0.317.0`–`0.324.0` are folded into this release) splits nine more internal
monoliths (`providers/codex_app_server/protocol_wire`, `provider_calls/plan`,
`capability_delivery/broker`, `orm_tools/consequential`, `orm_run_disposition`,
`provider_calls/static_offering`, `providers/openai/provider`, `providers/xai`,
and `provider_calls/retained_turn`) into Rust 2018+ module roots and cohesive
submodules with no effective visibility widened and no public Rust API, GraphQL
SDL, persistence, or behavioral changes (#506). See the
[migration guide](MIGRATION.md#03160-to-03250-internal-module-decompositions).

AI 0.316.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`;
`0.308.0`–`0.315.0` are folded into this release) splits nine more internal
monoliths (`orm_supervised_coordinator/execution`, `orm_provider_output`,
`orm_session_retention/stored_responses`, `provider/context`,
`principal_projection`, `restore`, `approvals`, `orm_background/types`, and
`orm_inbox`) into Rust 2018+ module roots and cohesive submodules with no
effective visibility widened and no public Rust API, GraphQL SDL, persistence,
or behavioral changes (#506). See the
[migration guide](MIGRATION.md#03070-to-03160-internal-module-decompositions).

AI 0.307.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`;
`0.299.0`–`0.306.0` are folded into this release) splits nine more internal
monoliths (`orm_tools/media`, `harness_control_plane/quota`, `attachments`,
`harness_control_plane/account`, `orm_session_activity`,
`orm_checkpoints/adopt`, `orm_subscription_waits/processing`,
`orm_native_approvals`, and `orm_runs/native_checkpoints`) into Rust 2018+
module roots and cohesive submodules with no effective visibility widened and
no public Rust API, GraphQL SDL, persistence, or behavioral changes (#506). See
the [migration guide](MIGRATION.md#02980-to-03070-internal-module-decompositions).

AI 0.298.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`;
`0.290.0`–`0.297.0` are folded into this release) splits nine more internal
monoliths (`orm_runs/lifecycle`, `provider_calls/result`, `dependent_effects`,
`providers/codex_app_server/registration`, `orm_background/terminal`,
`harness_control_plane/graphql`, `orm_subscription_waits/outcomes`,
`provider/request`, and `orm_approvals/wait_reconciliation`) into Rust 2018+
module roots and cohesive submodules with no effective visibility widened and
no public Rust API, GraphQL SDL, persistence, or behavioral changes (#506). See
the [migration guide](MIGRATION.md#02890-to-02980-internal-module-decompositions).

AI 0.289.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.91.0`;
`0.284.0`–`0.288.0` are folded into this release) splits six more internal
monoliths (`orm_provider_session/cleanup`,
`orm_session_retention/expired_checkpoints`, `orm_tools/execution`,
`orm_tools/broker`, `providers/grok_acp`, and `orm_background/graph`) into
Rust 2018+ module roots and cohesive submodules with no effective visibility
widened and no public Rust API, GraphQL SDL, persistence, or behavioral
changes (#506). See the
[migration guide](MIGRATION.md#02830-to-02890-internal-module-decompositions).

AI 0.283.0 (**Action needed**: operational worker drain/no mixed versions
because `AI_SCHEMA_MODULE_VERSION` advances from `0.90.0` to `0.91.0` and
records a `module_upgrade` successor epoch; generated DDL/schema unchanged, no
data migration; `0.277.0`–`0.282.0` are folded into this release) adds the
opt-in `mssql-rustls` feature mirroring `graphql-orm`'s `#1037` SQL Server TLS
split so SQL Server consumers can select `tiberius/rustls` with `ring` without
pulling `async-native-tls`, `native-tls`, `openssl-sys`, `aws-lc-rs`, or
`aws-lc-sys` (#1295). Existing `sqlite`, `postgres`, and `mssql`
(`native-tls`) builds are unchanged, and enabling `mssql` and `mssql-rustls`
together or enabling the internal `_mssql` feature directly fails closed at
compile time. It also splits six internal monoliths (`orm_webhooks`,
`orm_runs/approvals`, `orm_run_cancellation`,
`orm_subscription_waits/claiming`, `orm_subscription_waits/registration`, and
`orm_tools/consequential_execution`) into Rust 2018+ module roots and cohesive
submodules with no effective visibility widened and no public Rust API,
GraphQL SDL, persistence, or behavioral changes (#506). See the
[migration guide](MIGRATION.md#02760-to-02830-opt-in-mssql-rustls-sql-server-tls-feature-and-internal-module-decompositions).

AI 0.276.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`;
`0.257.0`–`0.275.0` are folded into this release) splits 20 monoliths into
Rust 2018+ module roots and cohesive submodules with explicit re-exports and
no effective visibility widened: `orm_checkpoints/native`,
`orm_session_retention/prune`, `orm_runs/approval_handoff`,
`providers/codex_app_server/protocol_inbound`,
`providers/codex_app_server/run_pool` (deduplicating the byte-identical
`guard_turn_stream` helper into `stream_guard`), `orm_provider_session/lifecycle`,
`orm_runs/events`, `orm_provider_session/parked_wait`, `provider_calls/dispatch`,
`orm_background/reconciliation`, `orm_runs/checkpoints`,
`provider_calls/plan_tools`, `orm_runs/recovery`, `orm_runs/tool_calls`,
`providers/codex_app_server/protocol_actor`, `providers/http`, `orm_pricing`,
`orm_background/submission`, `sessions`, and `orm_ui_intents` (#506). Public
Rust API, GraphQL SDL, persistence, and behavior are unchanged. See the
[migration guide](MIGRATION.md#02560-to-02760-internal-module-decompositions).

AI 0.256.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`) hardens
`crates/graphql-orm-ai/scripts/check-release-policy.sh` to enforce
`AI_SCHEMA_MODULE_VERSION` bumps across `src/persistence.rs` and
`src/persistence/*.rs` with fail-closed constant parsing and CI regression
tests (#506). Public Rust API, GraphQL SDL, persistence, and behavior are
unchanged. See the
[migration guide](MIGRATION.md#02550-to-02560-persistence-submodule-release-policy-gate-hardening).

AI 0.255.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`;
`0.250.0`–`0.254.0` are folded into this release) splits the
`src/persistence.rs`, `src/local_harness.rs`, `src/configuration.rs`,
`src/agent_loop.rs`, `src/orm_rules.rs`, and `src/execution.rs` monoliths into
Rust 2018+ module roots and cohesive submodules: `persistence` (481-line root
and 12 submodules, 11 new plus existing `tool_media`), `local_harness`
(20-line root, 8 production submodules), `configuration` (37-line root, 6
production submodules), `agent_loop` (14-line root, 5 production and 1
unit-test submodules), `orm_rules` (14-line root, 4 production and 1 unit-test
submodules), and `execution` (19-line root, 6 production submodules). Each
root re-exports its items explicitly, without globs. The release manifest now
reads `AI_SCHEMA_MODULE_VERSION` from `src/persistence/schema_module.rs`.
Public Rust API, GraphQL SDL, persistence, and behavior are unchanged (#506).
See the [migration guide](MIGRATION.md#02490-to-02550-internal-persistence-local_harness-configuration-agent_loop-orm_rules-and-execution-module-decompositions).

AI 0.249.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`;
`0.244.0`–`0.248.0` are folded into this release) splits the
`src/orm_session_title_work.rs`, `src/rules.rs`, `src/orm_skills.rs`,
`src/orm_usage_rollup.rs`, `src/usage_rollup.rs`, and
`src/providers/openai_compatible.rs` monoliths into thin Rust 2018+ module
roots and cohesive submodules: `orm_session_title_work` (15-line root, 7
production and 1 SQLite unit-test submodules), `rules` (24-line root, 5
production and 1 unit-test submodules), `orm_skills` (18-line root, 8
production and 2 unit-test submodules), `orm_usage_rollup` (16-line root, 9
production submodules), `usage_rollup` (54-line root, 9 production and 1
unit-test submodules), and `providers/openai_compatible` (14-line root, 2
production and 3 unit-test submodules). Each root re-exports its items
explicitly, without globs. Public Rust API, GraphQL SDL, persistence, and
behavior are unchanged (#506).
See the [migration guide](MIGRATION.md#02430-to-02490-internal-orm_session_title_work-rules-orm_skills-orm_usage_rollup-usage_rollup-and-providersopenai_compatible-module-decompositions).

AI 0.243.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`;
`0.238.0`–`0.242.0` are folded into this release) splits the
`src/provider_session.rs`, `src/tools.rs`, `src/entity_references.rs`,
`src/providers/ollama.rs`, `src/providers/grok_acp_provider.rs`, and
`src/orm_proposals.rs` monoliths into thin Rust 2018+ module roots and
cohesive submodules: `provider_session` (52-line root, 8 production and 1
unit-test submodules), `tools` (21-line root, 7 production and 1 unit-test
submodules), `entity_references` (67-line root, 6 production and 1 unit-test
submodules), `providers/ollama` (19-line root, 5 production and 4 unit-test
submodules), `providers/grok_acp_provider` (17-line root, 6 production and 1
unit-test submodules), and `orm_proposals` (14-line root, 6 production and 1
SQLite unit-test submodules). Each root re-exports its items explicitly,
without globs. Public Rust API, GraphQL SDL, persistence, and behavior are
unchanged (#506).
See the [migration guide](MIGRATION.md#02370-to-02430-internal-provider_session-tools-entity_references-providersollama-providersgrok_acp_provider-and-orm_proposals-module-decompositions).

AI 0.237.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`;
`0.232.0`–`0.236.0` are folded into this release) splits the
`src/providers/anthropic.rs`, `src/runtime.rs`, `src/remote_execution.rs`,
`src/orm_session_triage.rs`, `src/providers/chat_completions.rs`, and
`src/orm_context_compaction.rs` monoliths into thin Rust 2018+ module roots and
cohesive submodules: `providers/anthropic` (20-line root, 6 production and 4
unit-test submodules), `runtime` (35-line root, 11 production and 2 unit-test
submodules), `remote_execution` (25-line root, 6 production and 4 unit-test
submodules), `orm_session_triage` (22-line root, 9 production submodules),
`providers/chat_completions` (25-line root, 5 production and 4 unit-test
submodules), and `orm_context_compaction` (24-line root, 8 production and 2
unit-test submodules). Each root re-exports its items explicitly, without
globs. Public Rust API, GraphQL SDL, persistence, and behavior are unchanged
(#506).
See the [migration guide](MIGRATION.md#02310-to-02370-internal-providersanthropic-runtime-remote_execution-orm_session_triage-providerschat_completions-and-orm_context_compaction-module-decompositions).

AI 0.231.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`;
`0.229.0`–`0.230.0` are folded into this release) splits the
`src/providers/grok_acp_wire.rs`, `src/orm_checkpoints.rs`, and
`src/orm_attachments.rs` monoliths into thin Rust 2018+ module roots and
cohesive submodules: `providers/grok_acp_wire` (27-line root, 5 production and
5 unit-test submodules), `orm_checkpoints` (21-line root, 8 new plus 2 existing
production submodules and 1 unit-test submodule), and `orm_attachments`
(16-line root, 8 production submodules). Each root re-exports its items
explicitly, without globs. Public Rust API, GraphQL SDL, persistence, and
behavior are unchanged (#506).
See the [migration guide](MIGRATION.md#02280-to-02310-internal-providersgrok_acp_wire-orm_checkpoints-and-orm_attachments-module-decompositions).

AI 0.228.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`;
`0.226.0`–`0.227.0` are folded into this release) splits the
`src/orm_runtime_recovery.rs`, `src/orm_sessions.rs`, and `src/orm_budget.rs`
monoliths into thin Rust 2018+ module roots and cohesive submodules:
`orm_runtime_recovery` (41-line root, 8 production submodules, 1 test helper
and 4 SQLite unit-test submodules), `orm_sessions` (20-line root, 9 production
and 2 unit-test submodules), and `orm_budget` (26-line root, 9 production and
3 SQLite unit-test submodules). Each root re-exports its items explicitly,
without globs. Public Rust API, GraphQL SDL, persistence, and behavior are
unchanged (#506).
See the [migration guide](MIGRATION.md#02250-to-02280-internal-orm_runtime_recovery-orm_sessions-and-orm_budget-module-decompositions).

AI 0.225.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`;
`0.223.0`–`0.224.0` are folded into this release) splits the
`src/provider.rs`, `src/orm_restore.rs`, and `src/orm_configuration.rs`
monoliths into thin Rust 2018+ module roots and cohesive submodules:
`provider` (51-line root, 9 production and 2 unit-test submodules),
`orm_restore` (23-line root, 6 production and 4 SQLite test submodules), and
`orm_configuration` (26-line root, 9 production submodules and 1 SQLite test
submodule). Each root re-exports its items explicitly, without globs. Public
Rust API, GraphQL SDL, persistence, and behavior are unchanged (#506).
See the [migration guide](MIGRATION.md#02220-to-02250-internal-provider-orm_restore-and-orm_configuration-module-decompositions).

AI 0.222.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`;
`0.220.0`–`0.221.0` are folded into this release) splits three large internal
files into Rust 2018+ module roots with explicit visibility-preserving
re-exports and no glob re-exports: `src/providers/openai.rs` (34-line root,
8 new production and 6 unit-test submodules), `src/orm_tools.rs` (34-line
root, 10 new plus 3 existing production submodules and 1 unit-test
submodule), and `src/orm_supervised_coordinator.rs` (33-line root, 10 new plus
1 existing production submodules and 4 unit-test submodules). Public Rust API,
GraphQL SDL, persistence, and behavior are unchanged (#506).
See the [migration guide](MIGRATION.md#02190-to-02220-internal-providersopenai-orm_tools-and-orm_supervised_coordinator-module-decompositions).

AI 0.219.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`;
`0.217.0`–`0.218.0` are folded into this release) decomposes
`src/orm_approvals.rs` (35-line root, 9 production and 5 SQLite test
submodules), `src/orm_background.rs` (24-line root, 8 production submodules),
and `src/orm_coordinator.rs` (38-line root, 11 production and 4 SQLite test
submodules) into Rust 2018+ module roots with explicit visibility-preserving
re-exports and no glob re-exports, with no public Rust API, GraphQL SDL,
persistence, or behavioral changes (#506).
See the [migration guide](MIGRATION.md#02160-to-02190-internal-orm_approvals-orm_background-and-orm_coordinator-module-decompositions).

AI 0.216.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`;
`0.215.0` is folded into this release) decomposes
`src/orm_provider_session.rs` (32-line root, 10 production and 3 SQLite test
submodules) and `src/capability_delivery.rs` (56-line root, 10 production and
5 test submodules) into Rust 2018+ module roots with explicit
visibility-preserving re-exports and no glob re-exports, with no public Rust
API, GraphQL SDL, persistence, or behavioral changes (#506).
See the [migration guide](MIGRATION.md#02140-to-02160-internal-orm_provider_session-and-capability_delivery-module-decompositions).

AI 0.214.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`;
`0.211.0`–`0.213.0` are folded into this release) decomposes
`src/provider_calls.rs` (33-line root, 10 production and 12 test submodules),
`src/providers/codex_app_server.rs` (62-line root, 11 production and 7 test
submodules), and `src/orm_subscription_waits.rs` (28-line root, 10 production
and 4 test submodules) into Rust 2018+ module roots with explicit
visibility-preserving re-exports, and replaces the remaining 35 crate-root
`pub use ...::*;` glob re-exports in `src/lib.rs` with explicit lists (35 → 0
crate-root globs), with no public Rust API, GraphQL SDL, persistence, or
behavioral changes (#506).
See the [migration guide](MIGRATION.md#02100-to-02140-internal-module-decompositions-and-explicit-crate-root-facade).

AI 0.210.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`)
replaces 45 crate-root `pub use <module>::*;` glob re-exports in `src/lib.rs`
with explicit visibility-preserving `pub use <module>::{...};` lists (80 → 35
crate-root globs) while preserving every feature gate and making zero public
Rust API, GraphQL SDL, or persistence changes (#506).
See the [migration guide](MIGRATION.md#02090-to-02100-explicit-crate-root-re-export-facade-slice-1).

AI 0.209.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`;
`0.208.0` is folded into this release and versions `0.205.0`–`0.207.0` are
reserved on `next/breaking`) decomposes `src/orm_runs.rs` (58-line root, 11
production and 4 test submodules) and `src/orm_session_retention.rs` (36-line
root, 10 production and 6 test submodules) into thin module roots with
explicit visibility-preserving re-exports, with no public Rust API, GraphQL
SDL, persistence, or behavioral changes (#506).
See the [migration guide](MIGRATION.md#02040-to-02090-internal-orm_runs-and-orm_session_retention-module-decompositions).

AI 0.204.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`; version
`0.203.0` is reserved on `next/breaking`) switches `OrmAiSessionRetentionService`
chunked key deletes to single-statement bounded set deletes
(`delete_keys_set_bounded`) while preserving exact row counts, CAS fences, and
artifacts-before-attachments ordering, adds a local defense-in-depth
`record.session_id == session_id` check in `OrmAiApprovalService::approvals`,
pins non-claimable run exclusion in `OrmAiRunService::load_claim_candidates`
tests, refreshes `#1137` rustdoc notes for `graphql-orm-ai-harnesses` `0.4.0+`,
and consolidates 27 unreferenced standalone integration test files into 3
module suites (#1035, #1127, #1128).
See the [migration guide](MIGRATION.md#02020-to-02040-set-based-retention-deletes-approval-session-guard-and-test-consolidation).

AI 0.202.0 (**No action**; `AI_SCHEMA_MODULE_VERSION` remains `0.90.0`; version
`0.201.0` is reserved on `next/breaking`) fixes two `SseDecoder` framing bugs
(mixed `\r\n\r\n`/`\n\n` delimiter ordering and spurious rejection of valid
multi-event chunks above `maximum_event_bytes`) and eliminates quadratic buffer
shifting, batches sequential deletes and N+1 reads in
`OrmAiSessionRetentionService`, combines claim-candidate queries and replaces
tight `yield_now()` retry spins with bounded jittered backoff in
`OrmAiRunService`, and batch-loads tool-call/run rows in
`OrmAiApprovalService::approvals` (#1035).
See the [migration guide](MIGRATION.md#02000-to-02020-sse-decoder-fixes-retention-batching-claim-backoff-and-batched-approval-listing).

AI 0.200.0 is a post-Train-7 follow-up release (`AI_SCHEMA_MODULE_VERSION`
remains `0.90.0`; versions `0.197.0`–`0.199.0` are reserved on `next/breaking`;
**Action needed** for hosts whose SQLite/PostgreSQL scopes can exceed 450 UTF-16
units per component or 768 combined units): tightens shared `AiScope`
persistence bounds (`AI_SCOPE_COMPONENT_MAX_UTF16_UNITS = 450`,
`AI_SCOPE_MAX_COMBINED_UTF16_BYTES = 1_536`) — including egress (`orm_egress.rs`)
and tool-call contexts (`orm_tools.rs`), which drop from 1,024-byte `scope.id`
to 450 UTF-16 units and now validate `tenant_id` — so every validated scope fits
within SQL Server's 1,700-byte nonclustered index key limit before any write
while existing over-bound SQLite/PostgreSQL rows stay readable through
retention/export but fail later writes, sends, or budget reservations with
`AiError::InvalidInput` (#1124); adds additive `OrmAiSessionService::with_clock`
so session and run services share one clock (#1126); makes external usage
ingestion batches atomic on mid-batch `Conflict`, retries concurrent
unique-constraint races on `OrmErrorCode::ConstraintViolation`, adds additive
`AiHarnessDiscoveryService::resolve_harnesses` (filtering isolates unrelated
invalid or duplicate *entries* returned by discovery, while hosts whose
`list_harnesses` fails as a whole must override `resolve_harnesses`; the
bundled `LocalHarnessControlPlaneHost` override is tracked as `#1137`), adds
`Default` / `AiUsageDetailView::new`, and clarifies matched-row
`max_rows_scanned`, `(created_at DESC, id DESC)` index /
`created_from`–`created_to` filtering guidance, bundled IANA tzdb (`2026f` via
`jiff-tzdb 0.1.10`, governed by consumer `Cargo.lock`), pre-transaction consent
check TOCTOU semantics, and the trusted `AiHarnessDiscoveryService` boundary
(#1127); and updates `OrmAiSubscriptionWaitService::claim_next` to bound
failure-rotation writes by `maximum_candidate_scan`, emit true 60-second
rate-limited repeat-failure warnings, and perform best-effort,
per-service-instance auditing of mid-episode failure-kind changes (capped in
memory at 1,024 waiters and at most one audit row per distinct kind per episode;
transitions across processes, restarts, or after eviction are not re-audited)
(#1128).
See the [migration guide](MIGRATION.md#01960-to-02000-scope-key-bounds-injectable-session-clock-and-usagewaiter-follow-ups).

AI 0.196.0 changes tests only: the session triage test fixture no longer
depends on where a wall-clock second boundary falls. Library behaviour, public
API, GraphQL SDL and schema are unchanged from 0.195.0.
See the [migration guide](MIGRATION.md#01950-to-01960-session-triage-test-clock).

AI 0.195.0 adds Phase 2 of the AI harness control plane (#1055, ADR-0016):
5-channel disjoint token accounting (`uncached_input_tokens`,
`cached_input_tokens`, `cache_write_input_tokens`, `output_tokens`,
`reasoning_output_tokens`), harness/instance attribution and automatic integer
`cache_savings_microunits` calculation (`AiUsageRecordingDetails`,
`AiBudgetService::reconcile_with_usage_details`,
`AiPricingPolicyView::estimate_cost_breakdown`; built-in provider loops continue
using `reconcile` with `0` sub-channels while hosts call
`reconcile_with_usage_details` or external ingestion for full 5-channel
attribution), bounded IANA-timezone usage rollups (via bundled `jiff`/`jiff-tzdb`,
no `chrono`/`chrono-tz`) and 5-channel detail queries (`AiUsageRollupService`,
`OrmAiUsageRollupService`, `AiUsageRollupLimits`, composable
`AiUsageRollupQueryRoot` exposing `aiUsageRollup` and `aiUsageDetails` under
`AiUsageAccessPolicy` with exact top-level `distinct_session_count` and
`OwnPrincipal` principal-subject redaction), and server-verified consent-gated,
scope-isolated idempotent host ingestion (`AiExternalUsageIngestionService`,
`OrmAiExternalUsageIngestionService` backed by `AiHarnessDiscoveryService`).
Leaves `AiUsageView` unchanged and bumps `AI_SCHEMA_MODULE_VERSION` to
`0.90.0` (strictly additive columns and `(created_at DESC, id DESC)` index on
`graphql_orm_ai_usage_entries` plus append-only
`graphql_orm_ai_external_usage_entries` across SQLite, PostgreSQL, and MSSQL).
See the [migration guide](MIGRATION.md#01940-to-01950-usage-sub-channels-iana-rollups-and-external-ingestion).

AI 0.194.0 isolates per-candidate subscription-wait claiming and quarantine in
`OrmAiSubscriptionWaitService::claim_next` into separate state-machine
transactions, orders all waiting/expired-claimed candidates on a unified
`(updated_at, row_version, id)` key with overdue-timeout priority so rotated
waiters and timeouts cannot be starved, and records redacted durable audit
events once per failure episode (`ai.subscription_wait.claim_quarantine_failed`
and `ai.subscription_wait.claim_candidate_failed`, plus
`ai.subscription_wait.claim_quarantined` on quarantine) across SQLite,
PostgreSQL, and MSSQL. No schema or data migration is needed
(`AI_SCHEMA_MODULE_VERSION` remains `0.88.0`).
See the [migration guide](MIGRATION.md#01900-to-01940-subscription-wait-quarantine-isolation).

AI 0.190.0 adds per-principal session triage (`AiSessionTriageService`,
`OrmAiSessionTriageService`, `AiSessionSnoozeWakeupService`) for
settle/unsettle (`settled_at`, `settled_override`, `unsettled_at`, including
deferred `PendingTurnEnd` settling and automatic unsettle on failed, cancelled,
or recovery-required/quarantined turns, pending approvals, or new user
messages/retries), deterministic pinning (`pinned_at`, `pin_order_key`, with
`~`-prefixed chronological defaults so explicit ASCII keys sort first), timed
snooze with automatic inbox wakeups (`snoozed_until`, `last_snooze_wake_at`),
bounded triage listing (`AiSessionTriagePage` with `entries`, `has_more`, and
`scan_truncated`, always driving pinned/snoozed rows from the triage table under
`AiAccessPolicy`), no-oracle batch reads (`aiSessionsTriage`), and lightweight
per-principal visit/unread tracking (`last_visited_at`, `marked_unread_at`)
stored separately from `AiSessionRecord` so read/unread updates never mutate
conversation timestamps or event streams.
Bumps `AI_SCHEMA_MODULE_VERSION` to `0.88.0` (additive tables
`graphql_orm_ai_session_triage` and `graphql_orm_ai_session_visits`; existing
tables and backups remain untouched).
See the [migration guide](MIGRATION.md#01890-to-01900-session-triage-and-visit-tracking).

AI 0.189.0 forwards `FieldPolicy::is_read_field_row_independent` through
`CustodyFieldPolicy` so a host's row-independence declaration survives the
custody database wrapper. No schema or data migration is needed.
See the [migration guide](MIGRATION.md#01850-to-01890-custody-field-policy-row-independence-forwarding).

AI 0.187.0 rejects Unicode line and paragraph separators in local harness
paths, arguments, and executable versions. The same rule applies to reviewed
updater paths and arguments and to display-only manual update commands.
See the [migration guide](MIGRATION.md#01870-harness-configuration-characters).

AI 0.185.0 enforces per-instance `AiHarnessControlPlaneAccessPolicy` filtering
on `aiHarnesses`, `aiHarnessQuotas`, and `aiHarnessPooledQuota` (after the
scope-level `instance_id == None` check), adds deterministic
`AiHarnessAuthFlowState::validate_status_message_contract` guarding
`statusMessage` against URLs and active sign-in material, and documents the
`async_graphql::extensions::OpenTelemetry` raw-variable warning for
credential-bearing roots. No schema or data migration is needed.
See the [AI harness control plane reference](docs/harness-control-plane.md) and
[migration guide](MIGRATION.md#01820-to-01850-ai-harness-list-policy-filtering-and-secret-channel-docs).

AI 0.184.0 verifies the legacy approval index upgrade under ORM catalog
conflict checks. The plain legacy lookup index remains eligible for live
admission. [Migration](MIGRATION.md#01840-legacy-approval-lookup-index-planning).

AI 0.183.0 adds the opt-in `AiProviderDnsResolver` hook (`with_dns_resolver`)
across all built-in HTTP provider adapters and OpenAI HTTP deletion services so
hosts can validate and pin resolved socket addresses at connect time, adds a
static client-level `connect_timeout` (`min(timeout, 60s)`) to shared HTTP
provider clients while keeping connection pooling, and verifies Anthropic
credential pre-checks without opening a socket.
See the [migration guide](MIGRATION.md#01820-to-01830-http-provider-dns-pinning-and-connect-timeout).

AI 0.182.0 adds Phase 1 of the provider-neutral AI harness control plane
(ADR-0016, #1054): validated `AiHarnessDriverKind`/`AiHarnessInstanceId`
identities and `AiHarnessUsageAccess` consent state, opt-in host traits for
informational harness discovery, typed model/option catalogs
(`AiProviderOptionDescriptor`), verified-origin maintenance advisories and
reviewed updates (`AiHarnessUpdateArgvPlan`), redacted account/auth flows with
strictly external credential custody and `#[graphql(secret)]` inputs,
lightweight quota snapshots with sparse merge/transient-failure
retention/multi-instance pooling, and composable
`AiHarnessQueryRoot`/`AiHarnessMutationRoot` roots that enforce
`AiHarnessControlPlaneAccessPolicy` fail-closed in the library. No schema or
data migration is needed.
See the [migration guide](MIGRATION.md#01810-to-01820-ai-harness-control-plane-phase-1).

AI 0.181.0 validates `AiDisclosureSchema` integrity at tool registration and
execution, marks Anthropic `x-api-key` headers sensitive and rejects empty or
whitespace-only provider credentials, enforces entity-reference freshness
deadlines across all built-in HTTP provider adapters (with optional
`with_entity_reference_delivery_age` tightening), and rejects control
characters in local-harness fixed arguments.
See the [migration guide](MIGRATION.md#01800-to-01810-disclosure-provider-and-harness-hardening).

AI 0.180.0 preserves ORM-backed error types under Rust 1.99 Clippy and
omits repository agent tooling from the Cargo package.
[Migration](MIGRATION.md#01790-to-01800-rust-199-clippy-and-package-contents).

AI 0.179.0 lists provider activity reexports explicitly at the crate root.
See the [migration guide](MIGRATION.md#01780-to-01790-provider-activity-exports).

AI 0.178.0 gives the SQLite test and benchmark fixtures explicit backends
so they compile when the host also enables SQL Server support in the ORM.
See the [migration guide](MIGRATION.md#01770-to-01780-mixed-backend-test-fixtures).

AI 0.177.0 lists the usage and ORM usage reexports explicitly and preserves
the existing import paths. See the
[migration guide](MIGRATION.md#01760-to-01770-usage-exports).

AI 0.176.0 synchronizes the durable epoch-rotation parity test with the competing
lease request. See the [migration guide](MIGRATION.md#01750-to-01760-durable-epoch-rotation-test).

AI 0.175.0 shares principal-kind formatting for pricing and rule writes.
See the [migration guide](MIGRATION.md#01740-to-01750-pricing-and-rule-principal-kinds).

AI 0.174.0 reorganizes ORM inbox pruning internally. Existing hosts can
continue using `AiInboxPruningLimits` and `OrmAiInboxPruningService`.
See the [migration guide](MIGRATION.md#01730-to-01740-orm-inbox-pruning).

AI 0.173.0 lists operational telemetry and live provider delta reexports
explicitly while preserving existing import paths. See the
[migration guide](MIGRATION.md#01720-to-01730-telemetry-and-live-delta-exports).

AI 0.172.0 synchronizes the coordinator's owner-cancellation test with
provider entry. See the [migration guide](MIGRATION.md#01720-owner-cancellation-test).

AI 0.170.0 reorganizes live provider delta batching while preserving the
coalescer and persistence APIs. See the
[migration guide](MIGRATION.md#01690-to-01700-live-provider-deltas).

AI 0.169.0 reorganizes the operational telemetry implementation and preserves
the existing exporter API. See the
[migration guide](MIGRATION.md#01680-to-01690-operational-telemetry).

AI 0.167.0 verifies the stored provider plan hash when executing an approved
generated mutation. See the [migration guide](MIGRATION.md#01660-to-01670-approved-generated-mutations).

AI 0.166.0 tests legacy approval-index upgrades with ORM 0.225.0's partial-index
introspection. See the [migration guide](MIGRATION.md#01650-to-01660).

AI 0.165.0 forwards host-owned repository field decisions to the host
policy's authority-aware methods (ORM 0.224.0). See the
[migration guide](MIGRATION.md#01640-to-01650-authority-aware-host-field-decisions).

AI 0.164.0 uses the ORM's exact string filters to seek on SQL Server run-state
indexes (#867). See the [migration guide](MIGRATION.md#01630-to-01640).

AI 0.163.0 adds operator reports for legacy skill schemas and invalid saved
provider endpoints. Skill history audits require `AiSkillAction::ManageSkill`.
Editing a reported profile requires correcting its URL. See the
[migration guide](MIGRATION.md#01620-to-01630-skill-schemas-and-provider-endpoints).

AI 0.162.0 uses tool profiles 0.30.0 to speed up catalogue compilation for
targets with many capability roots. See the
[benchmark measurements](docs/capability-discovery-and-execution.md#catalogue-compilation-benchmark).

AI 0.161.0 uses ORM 0.215.0 and has no migration action.
See the [migration guide](MIGRATION.md#01600-to-01610).

AI 0.160.0 uses published `agql-auth` `v0.27.0` and ORM 0.214.0. Hosts that
pass Auth types must adopt the same Git tag.
See the [migration guide](MIGRATION.md#01590-to-01600).

AI 0.159.0 adds opt-in resolved entity-reference delivery for Codex app-server.
The host process must implement the consuming dispatch hook. Direct runtime
dispatch methods always send unavailable markers. Review local process
retention before opting in. See the
[migration guide](MIGRATION.md#01580-to-01590).

AI 0.157.0 supports upgrading the pre-0.83 approval lookup index to the
unique tool-call key with live schema verification and duplicate preflight.
See the [migration guide](MIGRATION.md#01560-to-01570).

AI 0.156.0 adds a model-context benchmark for the fixed capability broker and,
with AI tool profiles 0.28.0, keeps per-call broker costs flat for a host that
supplies one index. No API, binding or schema change. See the
[benchmark results](docs/capability-discovery-and-execution.md#model-context-benchmark)
and the [migration guide](MIGRATION.md#01550-to-01560-capability-model-context-benchmark).

AI 0.155.0 supports composing the exported AI roots directly through
`schema_roots!` in camelCase and PascalCase. Compose `AiUsageQueryRoot` only
when the schema omits `AiQueryRoot`, which already includes usage reporting.
See the [migration guide](MIGRATION.md#01540-to-01550).

AI 0.153.0 binds compaction to the session's pinned provider and model, checks
the lease before adopting tool checkpoints, and reads restore facts in bounded
pages. See [migration guidance](MIGRATION.md#01520-to-01530).

AI 0.152.0 added opt-in resolved [entity references](docs/entity-references.md#adapters-for-a-local-process)
for the local-harness and Grok ACP adapters. Hosts opt in per registration
with `with_resolved_entity_reference_delivery` and a freshness bound.
Review local process retention before enabling delivery. See the
[migration guide](MIGRATION.md#01512-to-01520-opt-in-entity-references-on-local-process-adapters).

Version 0.151.2 emits fixed skill content-protection reason codes in debug
tracing and reuses compiled proposal validators.
See the [migration guide](MIGRATION.md#01512-skill-content-protection-diagnostics).

Version `0.151.1` only clears warnings-denied Clippy and Rustdoc diagnostics for the `postgres,provider-openai` and `mssql` feature lanes; there is no runtime, API or persistence change and no migration is needed. See the [migration guide](MIGRATION.md#01510-to-01511-lint-and-documentation-lanes).

AI 0.151.0 is the AI part of the single **breaking release**, with ORM/macros 0.187.0, operation catalogue 0.10.0 and AI tool profiles 0.27.0. Capability broker version 2: describe returns compact typed signatures and a new `describe_type` operation expands one named type at a time; discovery returns one entity capability per entity, with the root chosen per call by `operation` and authorized separately; large surfaces default to the fixed broker, with an opt-out. Fixed-broker provider sessions keep their binding across schema and catalogue changes after one rebind at the upgrade, and `capability_stale` and the new `selection_stale` are separate recoverable model-facing codes. Generated-operation fingerprints change once. `HighImpact` approvals always require recent MFA and the approval lifetime has a 7-day ceiling. AI schema module `0.83.0` adds three unique indexes; `AiSchemaModule::admit_index_replacements` admits an upgrade plan whose only destructive steps replace a legacy webhook-receipt index. The `graphql-case-pascal` feature becomes `GRAPHQL_ORM_AI_CASE=PascalCase`. See the [migration guide](MIGRATION.md#01502-to-01510-breaking-release).

AI 0.150.1 memory-caps the test-owned PostgreSQL container used by its parity test; there is no runtime change. See the [migration guide](MIGRATION.md#01500-to-01501).

AI 0.150.0 reuses compiled registered-tool validators and keeps stored lifecycle values and approvals compatible. See the [migration guide](MIGRATION.md#01490-to-01500).

AI 0.149.0 completes OpenAI Responses (also xAI and OpenAI-compatible) `response.incomplete` output-limit stops and Ollama `length` stops with exact usage and a visible notice, never runs a tool request cut off by such a stop, and reads the conversation bootstrap's whole tool-call window so `reset_required` reports only a real reset. No schema change; see [migration guidance](MIGRATION.md#01480-to-01490-output-limit-stops-and-the-bootstrap-tool-call-window).

Version 0.148.0 declares Rust 1.97.1 as the minimum supported compiler. CI verifies
the workspace and explicit backend/provider graphs with Rust 1.97.1.

AI 0.147.0 gives lease recovery a default clock-skew grace (a quarter of the lease TTL, at most 30 seconds), completes Anthropic `max_tokens`, `model_context_window_exceeded` and `pause_turn` turns and chat-completions `length` turns with exact usage and a visible notice instead of failing after the spend, accepts dated-snapshot model echoes, never treats a provider-file 404 as proof of absence, and deletes OpenAI stored responses after their session is deleted through a fail-closed [stored-response ledger](docs/session-retention.md#stored-provider-responses). Apply AI schema module `0.82.0`; see [migration guidance](MIGRATION.md#01460-to-01470-lease-grace-provider-stops-and-stored-response-deletion).

AI 0.146.0 keeps the model-facing capability surface flat as a catalogue grows: reviewed static read tools can sit behind the fixed broker instead of the provider surface, `describe` defines each repeated input type once, search no longer re-tokenises the catalogue, one oversized root no longer fails its target, and large surfaces can opt into the fixed broker over native deferred loading. It also adds an opt-in host-held [epoch anchor](docs/recovery-and-restore.md#detecting-a-file-level-restore-with-a-host-held-anchor) that keeps a file-level database restore closed, and an opt-in [dependent-effect policy](docs/security.md#dependent-effects-of-generated-deletes) for generated deletes. No schema change; see [migration guidance](MIGRATION.md#01450-to-01460-capability-scale).

AI 0.145.0 adds per-message structured [entity references](docs/entity-references.md): only the `{kind, id}` handle is stored, cloned or retried; a host hook resolves it for the current principal when the transcript is read and inside the provider-call executor at every dispatch; a reference never grants access or reveals whether an entity exists; and resolved data reaches the model as provenance-tagged data. **Breaking** for custom `AiProvider` implementations and `SendAiMessageInput` literals. Apply AI schema module `0.81.0`; see [migration guidance](MIGRATION.md#01440-to-01450-entity-references).

AI 0.144.0 adds a pinned Anthropic model-snapshot mapping and an exact OpenAI stored-response deletion adapter, fixes a missed cancellation wake-up, bounds published skill schemas, and documents the lease clock contract and the limits of content protection. AI schema module stays `0.80.0`; see [migration guidance](MIGRATION.md#01430-to-01440-ai-follow-ups).

AI 0.143.0 uses ORM/macros 0.152.0 and AI schema module `0.80.0` (nullable cleanup metadata columns; no data backfill). The runtime and provider bug batch tightens approval execution, principal validation, reclamation and egress bounds. Unshared obsolete credentials are deleted after durable cleanup recording; shared references and failed deletes remain available through scoped host retry APIs. Provider-file cleanup has a bounded, explicitly unconfirmed terminal outcome; see [migration guidance](MIGRATION.md#01420-to-01430-runtime-and-provider-bug-batch).

Native quota retry and pending-quota lifecycle tests run on explicitly sized 1 MiB threads in the AI test lanes. Production provider/approval phases use heap-pinned futures, and an unstarted replacement drops its completed pass before the next pass starts.

Version `0.142.0` derives the AI control-plane root set from this crate's own GraphQL roots and applies it to static tools, generated capability sets and remote requests. Static tool documents must parse to exactly one operation of the declared kind and contract name, and handwritten operation inputs disclose only host-declared fields. No data migration is needed. See the [migration guide](MIGRATION.md#01400-to-01420-exact-tool-registration-and-derived-control-plane-roots).

AI 0.142.0 requires ORM/macros 0.149.0 and operation catalogue 0.8.0 for
host-only generated input contracts. Static GraphQL variable definitions and
tool argument schemas are host-authored and are not cross-checked by registration.

Version `0.139.0` adopts ORM 0.143.0 and keeps the crate's own records readable and writable whatever the host `FieldPolicy` answers for repository field decisions: internal handles answer those decisions for the crate's own entities and delegate everything else, and `database()` returns the host's handle. No data migration is needed. See the [migration guide](MIGRATION.md#01380-to-01390-custody-of-the-crates-own-records-under-a-host-field-policy).

Version `0.138.0` keeps run recovery, claims and session retention going when one row is malformed, refuses to retry a cancelled run whose mutation may have run, settles budget reservations of closed attempts, and retries serialization conflicts in run transitions. Apply AI schema module `0.78.0`; it adds two defaulted columns and needs no data migration. See the [migration guide](MIGRATION.md#01370-to-01380).

Version `0.136.0` adopts ORM 0.133.0, which reserves runtime schema table names; the internal session-activity query admits its own tables by exact name, so session listing is unchanged. No data migration is needed. See the [migration guide](MIGRATION.md#01350-to-01360-orm-01330-reserved-runtime-table-names).

Version `0.135.0` bounds attachment uploads while they stream, applies a crate-level tenant predicate to approval and proposal lookups, refuses trusted-worker entity access without a host entity policy unless the host opts in, and limits provider endpoints: plain `http` only for loopback unless the endpoint policy opts in, a policy recheck before every request, and no proxy environment unless the host opts in. Several of these are breaking defaults; AI schema is unchanged and no data migration is needed. See the [migration guide](MIGRATION.md#01340-to-01350).

Version `0.134.0` adopts ORM 0.128.0 and makes the runtime's internal reads honour their own bounds rather than the host's GraphQL page maximum, so recovery, reconciliation, retention and pruning passes no longer stop at 100 rows on a default database. Client page sizes still follow the host maximum. AI schema is unchanged; no data migration is needed. See the [migration guide](MIGRATION.md#01330-to-01340-internal-reads-honour-their-own-bounds).

Version `0.133.0` selects published Auth `v0.26.0` and ORM 0.126.0, and applies capability-discovery policy before the result ceiling, so restricted principals receive their highest-ranked permitted candidates. Hosts that pass Auth types must select the same tag. AI schema is unchanged; no data migration is needed. See the [migration guide](MIGRATION.md#01320-to-01330).

Version `0.128.0` enforces AI runtime closure after a snapshot restore. The runtime start gate opens only with a proof minted from a store's live recovery epoch, and leases are bound to that epoch. A restored store stays closed until an operator runs `OrmAiRuntimeRecoveryService::reconcile_restore`, which expires restored approvals and moves unfinished runs to `RecoveryRequired`, reviews the result, and acknowledges it. After upgrading an existing deployment in place, call `acknowledge_in_place_upgrade` once; a store restored from a backup uses reconcile and acknowledge instead. Apply AI schema module `0.77.0`; see the [migration guide](MIGRATION.md#01270-to-01280-enforced-runtime-closure-after-restore).

Version `0.127.0` aligns private helper and test feature gates and adds PostgreSQL/MSSQL all-target compile and warnings-denied Clippy CI checks. Default SQLite test coverage and runtime behavior are unchanged; no data migration is needed.

Version `0.125.0` restores bounded session activity with private keys using ORM 0.103.0 repository-only schemas, which cannot be served as runtime GraphQL. No data migration or consumer action is needed.

Version `0.124.0` adopts ORM 0.95.0 runtime collection declarations in its contract fixtures and verifies NodeId/live catalogs in the AI compiler. No AI runtime or persistent schema change; no data migration.
Version `0.124.0` also isolates media test fixtures sharing the decoder pool. Runtime behavior and schema are unchanged; no consumer action or data migration is needed.
Version `0.124.0` adds optional Codex read-marker tolerance and adopts ORM/macros 0.95.0. No data migration.

Version `0.123.0` uses shared canonical bindings for private remote execution, tool arguments and checkpoints. Signed formats and persistent state are unchanged; no data migration is needed.

Version `0.122.0` adopts tool profiles `0.21.0`, preserves proven pre-transport failure classification and exposes closed retry refusal reasons. No data migration is needed.
Version `0.123.0` adds opt-in authoritative Codex executable version readiness and launch admission. No data migration is needed.
Version `0.122.0` also adds regression coverage for catalogue changes in retained sessions.
No runtime or schema change; see [MIGRATION.md](MIGRATION.md#ai-01210-to-01220-catalogue-change-regression-coverage).

Version `0.121.0` bounds provider session cleanup with growing delays and visible
`CleanupExhausted` failures. Codex cleanup requires bounded absence confirmation
even after a delete acknowledgement. Upgrade all workers and apply AI schema module
`0.76.0`; see [MIGRATION.md](MIGRATION.md#01202-to-01210-finite-provider-session-cleanup).

Version `0.120.2` runs Codex 0.166.0: lifecycle items carrying nested timing no longer fail the turn, and `turn/moderationMetadata` and `thread/readState/changed` are opted out. No API or schema change; see [MIGRATION.md](MIGRATION.md#01201-to-01202-codex-01660-lifecycle-timing).

Version `0.120.1` allocates a fresh package identity for the provider-files documentation review-date update. No runtime or schema change; see [MIGRATION.md](MIGRATION.md#01200-to-01201-documentation-package-identity).

Version `0.120.0` adopts ORM 0.89.0 (runtime collection search). No AI
behaviour changes; see [MIGRATION.md](MIGRATION.md).

Version `0.119.0` adopts operation catalogue 0.7.0 (optional entity record
version metadata), profiles 0.20.0 and ORM 0.87.0. No AI behaviour changes; see
[MIGRATION.md](MIGRATION.md).

Version `0.118.0` adopts profiles 0.19.0, operation catalog 0.6.0 and ORM
0.80.0 as one public type universe. Filter capabilities require canonical typed
operator contracts and semantic wire 3. Rebuild definitions and bindings from
producer metadata and finished SDL; see [MIGRATION.md](MIGRATION.md). No AI
schema-module, persistence, provider or authorization behavior changes. The
spatial/JSON scalar-codec gate remains outstanding.

Version `0.117.0` disables incidental async-graphql defaults and adopts the
reviewed Auth 0.24 source for that release. UUID and base GraphQL APIs remain;
provider, attachment, TLS and schema behavior are unchanged. See the
[feature contract](../../docs/reference/graphql-features.md) and
[migration guide](MIGRATION.md).

Version `0.116.0` adds `AnthropicProvider::with_endpoint` for an exact
policy-checked Messages endpoint whose egress manifests must name it. See
[Anthropic](docs/anthropic.md) and [MIGRATION.md](MIGRATION.md).

Version `0.115.0` adds a Chat Completions-compatible adapter for local and
self-hosted model servers and makes the provider-kind enums
`#[non_exhaustive]` (a Rust break for exhaustive matches). Apply schema module
`0.75.0`. See [Chat Completions endpoints](docs/chat-completions.md) and
[MIGRATION.md](MIGRATION.md).

Version `0.114.0` lets hosts choose the provider TLS stack (`provider-*-core`
plus one `provider-tls-*` feature) and runs Responses tool calls without
provider retention through stateless replay. See [MIGRATION.md](MIGRATION.md).

Version `0.113.0` adds trusted deployment provisioning of budget policies
(`OrmAiBudgetPolicyProvisioner`) and requires AI schema module `0.74.0`. See
[usage and budgets](docs/usage-and-budgets.md#deployment-provisioning) and
[MIGRATION.md](MIGRATION.md).

Version `0.112.0` adds opt-in host-bound principal projection
(`AiPrincipalProjection`) and pre-write submission admission. Defaults are
unchanged; see [MIGRATION.md](MIGRATION.md).

Version `0.111.0` requires AI schema module `0.73.0`: the provider
webhook-receipt index takes ORM 0.74.0's bounded 63-byte name, so PostgreSQL
hosts certifying the module no longer see drift. See [MIGRATION.md](MIGRATION.md).

Version `0.110.1` aligns with ORM/macros 0.69.0 (`RuntimeRelation::join`).
There is no AI API or schema change.

Version `0.110.0` adopts operation catalog 0.5.0 and AI tool profiles 0.17.0.
Re-exported catalogue types gain `label_fields`; there is no AI behaviour or
schema change.

Version `0.110.0` requires AI schema module `0.73.0`: the provider
webhook-receipt index takes ORM 0.66.0's bounded 63-byte name, so PostgreSQL
hosts certifying the module no longer see drift. See [MIGRATION.md](MIGRATION.md).

Version `0.109.1` aligns with ORM/macros 0.56.0; runtime-composed GraphQL
collections reach capability indexes through the runtime semantic catalogue
with no AI-specific input. There is no AI API or schema change.

Version `0.109.0` admits a prepared task-context continuation whose input
reservation covers only the per-turn share of a retained tool surface frozen at
session registration (for example a large Codex app-server `dynamicTools`
catalogue), while the sealed egress manifest keeps the whole figure. Such a
plan runs only through a provider session whose adapter proves the frozen
surface; see [MIGRATION.md](MIGRATION.md).

Version `0.108.0` records which `AiError` a turn planner returned as a
`<site>_plan_failed:<classification>` failure code and logs it, splits the
supervised initial-plan phase error into its own code, and admits retry of an
initial planning failure when no provider dispatch was possible. Hosts that
match failure codes must update; see [MIGRATION.md](MIGRATION.md).

Version `0.107.4` aligns the Auth dependency with the reviewed signed-catalogue
correction and ORM/macros 0.54.1. Runtime policy, provider APIs and the
`AI_SCHEMA_MODULE_VERSION` are unchanged; see [MIGRATION.md](MIGRATION.md).

Version `0.107.3` refreshes the immutable package identity for the maintained
workspace dependency guidance. The Rust implementation is unchanged; consuming
applications must still review and qualify the coordinated companion revision.

Version `0.107.2` selects published Auth `v0.21.3` at the same reviewed commit.
That release required direct Auth dependencies to use the same tag and resolve
one Auth source in the lockfile. No runtime or schema migration was added.
The schema module stayed at `0.72.0`. See [MIGRATION.md](MIGRATION.md).

Version `0.107.1` adds read-only continuation task-context classification.
Hosts preserve ordinary broker continuations, attach context only to verified
native checkpoints that need it, and reuse already prepared continuations.
Invalid native evidence or attachment errors remain closed; classification
grants no current permission. See [MIGRATION.md](MIGRATION.md).

Version `0.107.0` adds protected JPEG/PNG tool-result content and fenced
static-tool offering changes for retained native runs. Completed effects remain
durable; current source authorization, atomic image budgets and final transport
guards govern redisclosure. Apply AI schema module `0.72.0` before starting the
new runtime. See [protected tool-result media](docs/tool-result-media.md) and
[MIGRATION.md](MIGRATION.md) for host admission and restore requirements.

Version `0.106.1` admits up to 128 exact static bootstrap fingerprints and
Grok SDK definitions, matching the existing Codex definition ceiling. Hosts
with larger reviewed tool catalogues no longer fail provider-session admission
at the former 64-tool limit. Complete projected surfaces, including broker tools,
still obey each provider’s definition and byte limits.

Version `0.106.0` lets trusted host policy distinguish required authentication
renewal from permission denial before native tool admission. The model receives
a protected, audited, non-retryable preflight failure and can continue permitted
reads and finish its answer. Clients can offer their existing reauthentication
flow for `preflight_authentication_required`. No command is automatically replayed.
Schema module `0.71.0` validates the exact private undispatched callback receipt;
no table/column migration is needed. Earlier idempotency work and ambiguous
execution retain their existing uncertainty boundary. See [MIGRATION.md](MIGRATION.md).

Version `0.105.1` admits bounded, discarded runtime warnings during the sole
Codex thread-start RPC without relaxing startup completion or tool authority.
No data migration is needed.

Version `0.105.0` adds a compatible request-aware tool authorization hook. Hosts
can resolve current run/session policy through public services before execution
and after approval, without extracting runtime tables or accepting model-owned
permission flags. Existing policies remain compatible; no data migration or
GraphQL change is needed.

Version `0.103.0` adds a bounded `AiSessions.ActivitySnapshot` to the session-list
connection. Initial status reads the durable run selected by each session's newest
message/retry request, without opening messages, tool results, or inbox payloads. Error/Done
survive inbox and content retention; an older run finishing late cannot replace the
newer submitted run. A stable principal inbox watermark supports replay handoff;
later relevant inbox events invalidate this snapshot for a coalesced page refresh.
The activity projection requires no data migration. Native checkpoint reader
compatibility is described below and in [MIGRATION.md](MIGRATION.md).

Native approval control replies instruct the provider to finish its current turn
before the server publishes the human approval request. The provider must not
poll, sleep or retry; only server-driven continuation can resume an approved
action. Apply schema module `0.69.0` for the guided receipt semantics; there are no
table or column changes. Exact legacy receipts remain readable, but older readers
cannot accept newly written v2 evidence. See the forward-repair and backup
fingerprint boundaries in [MIGRATION.md](MIGRATION.md).

Codex 0.156.1 `sleep` display items are admitted only as bounded, exact-turn
start/completion metadata. They grant no application execution or approval and
cannot extend the provider's absolute deadline; see the
[provider lifecycle contract](docs/provider-sessions-and-hosted-activity.md).

Completed native callback turns retain a distinct, protected evidence-only checkpoint.
The coordinator counts already completed reads and automatic writes once, validates
their ordered durable results and egress, and then persists the final provider output.
These checkpoints cannot be adopted as pending execution; stale leases, changed
rows or uncertain effects remain closed without replay. These completed-native
semantics were introduced with schema module `0.68.0` in `0.102.1`. Version
`0.103.0` advanced the module to `0.69.0`. See [MIGRATION.md](MIGRATION.md).
Version `0.102.2` makes restore-ordering test fixtures independent of wall-clock
boundaries without changing runtime or schema behavior.

Provider and retained-session heartbeat maintenance now continues polling the provider's
in-flight persistence while renewal waits. A started renewal settles even if the provider
finishes first, retaining the new row-version proof. This prevents self-deadlock on a
provider-held writer without replaying provider requests or application tools. No data migration
is needed.

A project-neutral, security-first AI runtime for `graphql-orm` applications.
It turns explicitly reviewed, server-authored GraphQL operations into agent
tools while keeping application authorization, disclosure, approvals, spend,
and durable history under host control.

It is not a chatbot server, a generic agent loop, a raw-SQL interface, an
arbitrary model-authored GraphQL executor, a shell runner, or an authorization
substitute. Application work always runs through the host's authenticated
GraphQL resolvers; a provider, tool registration, or approval never grants
resolver authority.

The opt-in `provider-grok-acp` feature provides a bounded ACP provider and
retained-session actor. Inline tool execution remains polled while heartbeat and
live-output maintenance wait for its fenced lease. Persisted disclosure-denied
tool results retain the renewed recovery fence without entering model output.
Grok SDK callbacks report normalized tool lifecycles so the retained executor can
match persisted results and settle successful turns. Factory admission defaults
to false until exact host isolation is verified; usage follows the existing
estimate/actual budget contract. See the
[local harness boundary](docs/local-harness.md).

The opt-in `provider-claude-code` feature provides a `BrokerOnly` stream-json
local harness adapter (`AiClaudeCodeProvider`), run-scoped by default with
optional [retained sessions](docs/local-harness.md#claude-code-retained-sessions).
It registers profile-bound beside Codex app-server and Grok ACP in one
`AiRuntime`, keeps `CLAUDE_CONFIG_DIR` credentials and process execution
strictly outside the crate, refuses `--bare` and billing/endpoint env
overrides, enforces init attestation, 3-tier protocol tolerance,
`FencedTransport` poisoning, and records `cache_write_input_tokens`,
`harness_kind = "claude_code"`, and `provider_instance_id` via
`AiBudgetService::reconcile_with_usage_details`. See the [local harness
boundary](docs/local-harness.md#claude-code-adapter-and-admission-boundary).

The frozen ACP profile explicitly excludes hosted `web_search` and `x_search`,
which Grok offers separately from its client tool configuration. The adapter
still exposes only the authorized capability broker; hosted search requires a
separate supported usage and disclosure integration.

Grok transient `retry_state` notifications remain inside the admitted prompt
instead of aborting as protocol violations. Status admission is session-bound
and bounded independently of successful model rounds; it sends no prompt and
replays no application tools. Completion still requires authoritative usage.
Exhausted retries retain uncertainty with a content-free provider category.

Grok's fully metered `end_turn` / `action_stationarity` stop now produces a clear
partial-work explanation and completes the provider turn, retaining settled
results for an ordinary follow-up. This does not submit another prompt or replay
a tool. Missing usage, pending callbacks and cancellation still fail closed.

Grok protocol failures report closed categories for binding, broker/lifecycle,
unsupported native activity, notification, completion and limit checks. They
never retain provider content or grant replay. Codex initialization suppresses
`account/updated` status broadcasts through its exact notification opt-out;
authentication request errors and failed turns remain authoritative. See the
[app-server notification contract](https://developers.openai.com/codex/app-server#notification-opt-out)
for the distinction between status notifications and correlated errors.

Inline tools reserve their last admitted callback for a durable limit response,
allowing the provider to summarize authorized results without another read. Host
ceilings admit up to 1,024 callbacks and Grok rounds; budgets and no-replay
fences remain independent. See the [local harness boundary](docs/local-harness.md).

Codex and Grok now distinguish offered requests with invalid model-authored arguments
from protocol or authorization failures. A separate typed rejection path persists a
protected, audited correction response without executing the tool. A new corrected
request can continue in the same turn. The coordinator and Grok adapter accept its
completion only when it matches the exact successfully persisted rejection; failed
audit, unknown tools, stale bindings and duplicate callbacks remain closed. Grok's
bounded internal `workflows-reload` status no longer aborts a prompt.

Broker query-plan compilation also returns bounded repair guidance for unsupported
relationship bounds or arguments. These version-2 failures contain only closed
runtime instructions, pass the ordinary disclosure audit, and execute no resolver.
See [query-plan correction](docs/capability-discovery-and-execution.md#correcting-rejected-broker-query-plans)
for the envelope and paging contract.

Egress audit writes serialize check-and-insert through the ORM state-machine
transaction contract. Bounded transaction retries preserve exact replay checks
and fail closed without repeating application tools or provider requests.

Classified native turns can retain the crate-owned capability broker through
`AiProviderCallPlan::new_with_classified_capability_surface` and the native
turn's `with_capability_delivery` binding. Broker operations remain read-only;
reviewed static bootstrap mutations retain current policy, one-shot approval
where required, and ordinary resolver authorization.

For opt-in generated queries, see [reviewed resolver catalogues](docs/capability-discovery-and-execution.md#pin-a-reviewed-query-resolver-catalogue).

## Install

Find the package manifest in the
[workspace package inventory](../../docs/reference/workspace-packages.md)
and the released version and source revision in the
[workspace release manifest](../../docs/operations/release/process.md#release-identities).

This package inherits the [workspace lint policy](../../docs/development/testing.md#workspace-lint-coverage).

This active pre-release is Git-only. Pin one reviewed full monorepo revision
for AI, ORM, storage, backup, and tool-profile packages:

```toml
[dependencies]
graphql-orm-ai = { git = "https://github.com/Dastari/graphql-orm.git", rev = "<reviewed-full-40-character-commit-sha>", default-features = false, features = ["sqlite"] }
```

If you depend directly on `agql-auth`, use the same Git URL and tag as the
reviewed workspace revision's [Cargo.toml](../../Cargo.toml). Refresh your
lockfile and verify that it resolves one Auth source. The workspace release
manifest records the locked Auth commit.

Exactly one persistence backend is required: `sqlite` (default), `postgres`,
or `mssql`. AI 0.154.0 adds durable services for externally provisioned SQL
Server schemas. AI 0.158.0 adds claim and recovery run-state indexes to that
external schema plan.
Review the [deployment requirements and capability
matrix](docs/backend-capability-matrix.md#sql-server-deployment). Package docs
and rustdoc are available from the pinned repository revision.
Upgrade deliberately: review all pinned companions' migration guides and
changelogs, update them to one reviewed revision, and run recovery-path tests
before using the new pin with protected production data.

## Start safely

Start with the [staged getting-started path](docs/getting-started.md):

1. Compose `AiSchemaModule` in a test-owned SQLite host and use `MockProvider`
   with no tools, network, or secrets.
2. Add one reviewed provider under exact secret, egress, and budget policy.
3. Add default-deny read-only tools only when required.
4. Add approval-bound consequential work and production workers last.

There is intentionally no universal one-call “chat server” example: host schema
application, principal rehydration, GraphQL executor, content protection,
egress, and readiness are application proof boundaries. The guide identifies
the compiled test-backed recipe and the missing reusable bootstrap API.

## What it provides

- Managed AI schema records for protected sessions, messages, runs, budgets,
  provider calls, tool calls, approvals, audit, and restore readiness.
- Fenced durable provider turns, streaming output, bounded checkpoints,
  cancellation, recovery, retention, and current-principal rehydration.
- Exact provider-session cleanup may run in a fresh initialized adapter process,
  so uncertain retained sessions can be deleted and rebound without resuming or
  discarding the host's durable conversation history. If deletion returns an
  unstructured provider error, a second fresh process may instead prove absence
  by exhaustively scanning the bounded active and archived state index. Raw
  thread metadata is discarded inside the protocol actor. Cleanup remains
  available across mutable registration, model, and wire-profile upgrades when
  the host preserves the same provider-state profile and versioned cursor kind.
- Watermark-bounded, contiguous durable session and owner-inbox replay whose
  `HasMore` contract remains correct at the configured ORM page maximum.
- Default-deny application tools with server-authored documents and static
  disclosure schemas. Exact static mutations can use current host-authorized
  automatic execution; policy can tighten one call to an exact-preview,
  one-shot approval without changing its registered contract.
- Explicit classified native turns can interleave reads and automatic
  mutations. An approval-required call receives a durable no-effect control
  receipt; later mutations pause until the provider turn settles and the exact
  approval is finalized. Approved resumption executes only that pending call
  and sends a separately authorized framework outcome to the retained provider.
- Exact resource approval authorization through
  `AiApprovalAccessPolicy::can_access_bound_approval`. Coarse access precedes
  decryption; verified `AiApprovalAccessEvidence` lets the host enforce current
  session ownership and resource authority for requests, reads, decisions,
  revocations and consumption. Preview details have a 2 MiB serialized JSON
  ceiling. Approval never replaces current resolver authorization. Session,
  message submission, attachment, inbox, approval, proposal and run-control
  roots refuse delegated and sessionless request credentials, and workers
  refuse to resolve such a stored reference on work queued before 0.130.0.
- Backend-neutral automatic query capabilities compiled from the finished SDL
  and canonical semantic catalogue into closed typed plans. Nested
  relationships and opt-in aggregate roots remain explicitly bounded, and
  one read-only provider plan may expose these capabilities beside exact
  legacy/static read descriptors without duplicating either policy contract.
  Secret/`NeverExport` fields never enter provider schemas.
- Deterministic per-target compact capability indexes, one canonical
  collision-free multi-target index set, bounded shape-aware discovery,
  coordinator-selected eager/client-deferred/provider-deferred/fixed-broker
  delivery, and short-lived current-authority loaded bindings. The fixed
  broker can describe a compiler-checked ungrouped count example for a
  single admitted generated aggregate. See
  [capability discovery and execution](docs/capability-discovery-and-execution.md).
- One bounded owner-authorized conversation bootstrap combines the newest
  messages, durable watermark, active/recent runs, tool calls, provider
  activity and retention reset state for race-free replay/live handoff.
- An owner-authorized tool-call preview rehydrates current authority before
  requiring the exact descriptor's browser-preview opt-in and freshly
  reauthorizing current host tool policy. It then returns host-projected
  arguments and either a disclosure-validated result or the exact
  content-free safe failure envelope. Egress-denied and secret results never
  enter this browser contract.
- Provider-neutral adapters plus deterministic network-free mocks.
- Optional provider profiles, attachments, skills, UI intents, rules, and
  usage/pricing controls, each behind independent proof and policy boundaries.
  Profile routing and credentials are separate configuration actions, and
  changing a credentialed profile's provider kind or endpoint requires both.

Detailed mechanics stay in the task-oriented [documentation index](docs/README.md)
rather than hiding the quick start behind an implementation inventory.

## Automatic GraphQL query execution

An owning subgraph builds `AiGraphqlQueryCapabilityCatalog` only after its SDL
and `GraphqlSemanticCatalog` are complete. `AiToolCatalog` registers that
complete catalogue for discovery and projects individual closed provider tool
definitions. When the provider returns a plan, call
`AiRuntime::execute_query_capability` with the stable ID, exact offered
capability fingerprint, typed plan and invocation context.

That boundary compiles the plan into one exact GraphQL document, variables,
selection/disclosure schema and dynamic descriptor. The authenticated bridge
then rehydrates the principal, invokes current target/tool policy, builds the
canonical request context, and lets the ordinary resolver authorize the call.
Registration alone remains default-deny. The runtime enforces descriptor byte
and total-record bounds and rejects response fields outside the selected
disclosure shape. Total records include sibling and nested relationship
expansion, not merely the largest returned list.

A bounded host transport may reject an oversized response before decoding it
with `ToolExecutionError::ResultBudgetExceeded`. The runtime preserves that
proof, and its own descriptor-byte rejection, as the content-free retryable
`result_budget_exceeded` application-tool outcome. Providers can then narrow
or paginate the request without receiving response content or mistaking a
size limit for resolver validation failure.

Private remote execution carries a crate-authored
`AiRemoteGraphqlCapabilityBinding` to the deployment issuer. Static tools bind
their exact registered descriptor and operation contract; generated reads additionally bind the
active target, finished schema, semantic catalogue/root and offered capability
fingerprints. Issuers can therefore authorize an exact generated query without
interpreting its dynamic operation name. Remote mutation execution requires
the explicit `RegisteredQueriesAndMutations` adapter policy; query-only is the
default. Runtime-authored `AiToolExecutionProvenance` lets a host bind delegation
to the durable call and, after approval, its exact consumed approval. The
`issue_for_request` hook receives the already-validated request and actual
variables for host-specific argument binding. See
[private remote GraphQL execution](docs/remote-graphql-execution.md).

Mutation and subscription execution do not use the query path. The
backend-neutral profile package can compile a bounded `ReplayThenLive`
subscription observation. `OrmAiSubscriptionWaitService` binds that plan to an
authenticated registered replay source and the existing run queue; it
rehydrates current authority at open, event and adoption boundaries. For a
direct subscription wait, the rule's `allowed_tool_fingerprints` allowlist
matches the registered subscription capability fingerprint. Brokered
waits require a host revocation version and final admission before provider
dispatch. Stateless checkpoint adoption verifies each replayed tool turn
against its original attempt, including when a later worker takes over.
See [durable bounded subscription waits](docs/durable-subscription-waits.md).

Eligible generated Changed subscriptions can carry a typed `where` argument
for opted-in scalar fields. The broker offers only unguarded predicates within
the provider's ceiling. The compiler checks each operand, and the resolver
checks field access before matching events. Wait outcomes carry the highest
classification of the selected and predicate fields. See
[typed Changed filters](MIGRATION.md#refresh-subscriptions-with-changed-filters-1004).

## Actionable application refusals

The authenticated bridge distinguishes trusted exact pre-execution refusals
from possible application effects. Registered executors can override
`execute_registered`; private transports can use the exact remote refusal
helper after verifying the execution owner's authenticated evidence. The
runtime independently validates the full request, descriptor and provenance.
It never interprets arbitrary GraphQL extensions, HTTP status, a timeout or
missing rows as proof that a command did not execute.

A proved refusal becomes a protected, egress-authorized `not_started_*` tool
result. Automatic and approved calls close as `execution_failed`, so the model
can continue authorized reads and explain what authentication, permission,
consent or supported capability is needed. No refusal grants authority or
causes automatic replay. Uncertain dispatch and result/persistence ambiguity
retain recovery-required behavior. See the
[supervised tool lifecycle](docs/supervised-tool-loop.md).

## Session reliability

Hosts can opt into `AiRunAuthorization` on session submission and explicit retry.
Its trusted `AiRunAuthorizationIssuer` checks authoritative active-session state and
issues a bounded new-run deadline without changing the browser credential. The runtime
requires a still-live submitting user credential, unchanged identity/resource bindings,
and a deadline within 24 hours; the host must impose its tighter policy and session
expiry. This never refreshes existing runs, caches permissions, or replaces current
principal checks. Discovery metadata ignores only the reference deadline in its cache
key, so fresh run admission can reuse it; loaded execution handles still bind the full
reference and deadline. The default retains the original credential deadline. See
[MIGRATION.md](MIGRATION.md#0982) for the admission and persistence contract.

One bounded `aiConversationBootstrap` snapshot plus durable event replay is the
supported way to open a conversation. Its watermark is a **resume floor**:
nothing at or below it is missing from the snapshot, the message window never
leads it, and run and tool-call rows may already reflect a later event, so
replayed events are applied by identifier.

Session-event streams end with a typed close envelope rather than silence,
tolerate a briefly unavailable authorization dependency inside a bounded
jittered grace window while denying authoritative revocation immediately, and
run a periodic bounded durable head check so single-replica delivery does not
depend solely on the process-local wakeup channel.

Terminal `run_failed` and `run_recovery_required` events carry a bounded,
content-free failure record with a stable code and a retryable flag computed
from committed rows. `retryAiRun` authors a new run over the same durable user
message under current policy where re-execution is provably safe. A
recovery-required run is retryable only when committed rows prove no assistant
output and no possible provider dispatch: no reservation, or exclusively
released/expired reservations. Reserved, committed, uncertain, and unknown
states remain non-retryable;
`acknowledgeAiRunFailure` dismisses a failure without deleting audit history.
Bootstrap run summaries include the nullable typed `failure_disposition` so
acknowledged and retried failures remain durably dismissed after reload. Their
original terminal rows remain available for audit. Apply `run_failure_acknowledged`
and `run_retry_queued` replay events by `sourceRunId` as monotonic dispositions.

Invalidating a retained provider thread emits `provider_session_reset` or
`provider_session_rebound` so a host can tell the user the model's context was
reset even though the durable transcript reads as continuous. Once exact
provider absence is persisted, a later run—or the same provably pre-dispatch
run—may replace the deleted generation under its current server-authored
descriptor; the historical descriptor grants no replacement authority. An
incompatible active descriptor/transcript is atomically fenced into that
cleanup path. A lost rebind fence discards the fresh empty provider session and
defers safely before any business input or tool request.

A retained Codex host must not treat the `thread/resume` response as sufficient
readiness. Continue feeding the strict protocol actor until
`retained_resume_ready` proves both that response and the matching
`thread/started` notification in either order, or the reviewed content-free
usage-snapshot fallback. Only a typed rejection raised before writing
`turn/start` is safely pre-dispatch: it releases the unstarted reservation,
requires retained-cursor cleanup, and closes with the retryable
`provider_pre_transport_failed` code. Every failure during or after
`turn/start` remains uncertain.

Codex cleanup treats a successful empty `thread/delete` result as authoritative.
The provider profile ID and versioned cursor kind form its stable provider-state
namespace. A protected cursor is opened only after its authenticated binding to
the durable descriptor is verified, so mutable model, executable, tool,
registration-fingerprint, and protocol changes cannot strand an old resource.
Those mutable fields still fence every create, resume, and turn. A different
provider family, profile ID, or cursor kind remains rejected before launch.
Hosts must preserve one profile ID only for one provider state store; moving or
renaming that namespace requires draining its retained sessions first.

An ambiguous delete failure is never interpreted by error message. The reviewed
fallback launches a separate initialized process and scans every source kind in
both active and archived `thread/list` state-DB partitions with stable creation
ordering, exact cursor matching, fixed page and total-record ceilings, pagination
loop rejection, and empty-turn enforcement. Only content-free continue,
target-present, or absence-confirmed outcomes cross the protocol actor boundary;
titles, previews, paths, and other thread metadata are neither returned nor
logged. Any malformed page, provider error, timeout, target match, changing or
unbounded pagination, or host without the reviewed scan implementation remains
fail-closed in cleanup backoff.

The reviewed Codex app-server adapter can retain a thread after Stop only when
the exact interrupt was acknowledged, no dynamic tool call remains unresolved,
and the ORM transaction proves that the cancelled turn persisted no assistant
message, tool call, or checkpoint. This discard guarantee is version-observed
for `codex-cli 0.148.0` with `gpt-5.4`; reverify it before upgrading Codex. Any
missing proof continues through the disclosed cleanup-and-rebind path.

Codex 0.154 deprecation notices are accepted only while a retained resume
response is pending. The actor validates and discards their bounded text,
sharing the existing runtime-warning limits; notices cannot establish readiness.

The retained dynamic-tool launch profile is version-observed on Codex 0.148.0.
It disables Code Mode, Code Mode-only routing, shell, files, MCP, browser, and
every other execution-capable native item surface by default. Native web search has a separate
default-off `with_web_search(bool)` profile setting and still requires an exact
request built-in, egress proof, supported PublicWeb/allow-domain policy, and
call ceiling. Its other sole process-level exception is `code_mode_host`:
`--disable code_mode_host` suppresses direct
`dynamicToolCall` delivery on that Codex version, so the launch arguments omit
only that flag while the per-thread configuration still sets the feature
false. When native search is enabled, the actor admits only its exact bounded
item lifecycle and exposes recognized, validated structured result metadata
for host accounting and audit; results enter model context before that
completion event. Completion queries follow the action contract, so non-search
actions may report an empty query. The provider's opaque result array is
bounded as a whole; recognized text results retain strict HTTPS,
normalized-domain, allow-domain, reference, and field-size validation, while
unrecognized result types, unexposed extension fields, and incomplete records
without success-only domain or URL metadata do not become host metadata.
Provider-observed page actions may contain bounded credential-free HTTP or
HTTPS URLs; present domains and URLs remain policy-checked even on an
incomplete record, and only complete HTTPS results become structured host
metadata. The host-authored per-turn call ceiling is frozen into retained
thread state, supplied as a trusted model instruction, and independently
enforced by the actor. Reverify both direct delivery and the negative native-
item matrix before upgrading Codex.

Codex may emit its documented generic `warning` notification while a retained
thread is resuming. The actor accepts it only inside the exact protected
resume window or a correlated turn, discards its message, and enforces strict
per-window count and byte limits. It does not satisfy resume readiness; hosts
must continue reading until the correlated response and started notification,
or the reviewed content-free usage fallback, complete the lifecycle.

Within one correlated turn, Codex may reopen a completed `agentMessage`
identifier for a later streamed assistant segment. The actor admits only that
same-type, side-effect-free transition and keeps a separate hard ceiling on
tracked item starts. Duplicate-active identifiers, type changes, tool and
web-search identifier reuse, malformed correlation, and over-limit lifecycles
remain rejected.

The provider executor compacts adjacent text, visible-summary and same-call
argument fragments before retaining them. Event-count limits bound that retained
representation, while individual and cumulative incoming byte ceilings remain
enforced. Lifecycle events stay ordered and separate, and live persistence and
authorization run before any browser disclosure. Transport fragmentation alone
does not truncate an otherwise bounded long answer.

Run start and heartbeat retry only classified transient database transactions
within the configured transaction bound. They recheck expiry after acquiring
the write lock and never renew a stale or expired lease. This persistence retry
does not resend a provider prompt, execute a tool again or relax cancellation.

The Codex schema projector preserves bounded nullable scalar `type` arrays in
the crate-authored FixedBroker definitions. It does not pass through arbitrary
JSON Schema unions: only unique combinations of supported scalar types plus
`null`, with compatible enums and constraints, are admitted. Full-surface
readiness must project all three FixedBroker definitions before the host is
ready.

See the [session reliability adoption contract](docs/session-reliability-adoption.md).

## Features and capability boundary

| Feature | Default | Meaning |
| --- | --- | --- |
| `sqlite` | Yes | Managed schema and runtime lane. |
| `postgres` | No | PostgreSQL lane. |
| `postgres-hybrid-tls` | No | The PostgreSQL lane with [hybrid post-quantum TLS](../../docs/reference/graphql-orm/backends.md#opting-in-on-postgresql); mutually exclusive with `postgres`. |
| `mssql` | No | Durable runtime on an externally provisioned SQL Server schema using `native-tls`. |
| `mssql-rustls` | No | Durable runtime on an externally provisioned SQL Server schema using `rustls` with `ring` (no `native-tls`, OpenSSL, or `aws-lc-sys`); mutually exclusive with `mssql`. |
| `provider-*` | No | Opt-in OpenAI, Anthropic, xAI, Ollama, or managed OpenAI-compatible adapters. |
| `local-harness` | No | Installed sandboxed JSON-lines v2 driver; not a generic subprocess launcher. |
| `provider-codex-app-server` | No | Experimental local adapter; deployment owns sandboxing, credentials, and network policy. |
| `tool-media-image` | No | Opt-in JPEG/PNG decoding and validation (`image`) for protected tool-result images; disabled builds fail closed with `AiError::Forbidden`. |

Provider features do not configure a model, authorize egress, or disclose
data. Tool discovery and registration are not authorization. Every provider
call requires exact egress and atomic budget proof; every application tool
uses current principal rehydration, a static result disclosure contract, and
ordinary resolver authorization.

Each provider feature is independently buildable with one persistence backend.
Use `scripts/check-ai-provider-lanes.sh` from the repository root to verify one
feature at a time; provider feature unification is not required for a valid
adapter build.

## Budget capacity and stranded reservations

Reserved capacity counts against a budget ceiling exactly like committed
usage, so a reservation that never reconciles consumes the ceiling for the rest
of its policy period. `aiBudgetScopeCapacity` reports per-policy reserved and
committed amounts, ceilings, and a bounded list of unresolved reservations
under `ReadBudgetPolicies`. `reclaimAiBudgetReservation` resolves one expired
reservation whose owning run is terminal, under `ManageBudgetReclamation`,
recent MFA, an exact CAS version, and the
`with_budget_reservation_reclamation` deployment opt-in. It commits the held
estimate as authoritative usage rather than releasing it, because an
unreconciled reservation carries no proof that the provider was not reached.
A denial at reservation is pre-transport and certain: the run fails with
`provider_budget_denied` and stays retryable. See the
[usage and budgets guide](docs/usage-and-budgets.md).

A local stateless adapter can likewise close a refused provider-native item as
`provider_native_item_rejected` only after the completed turn's authoritative
usage is committed and both adapter and executor prove there was no admitted
answer or host tool effect. That failure is retryable. Incomplete, retained, or
otherwise ambiguous provider turns remain recovery-required.

## Reasoning effort profiles

`ModelReasoningEffort` is the closed provider-neutral selection:
`Unspecified`, `None`, `Low`, `Medium`, `High`, `XHigh`, or `Max`.
`Unspecified` omits a provider override; explicit `None` does not. Hosts define
the reviewed exact-model set and default with
`ModelReasoningEffortProfile::new`, install profiles on the native OpenAI
configuration or exact Codex registration, and expose only
`profile.supported()` to settings clients.

Set the same selected value on `ModelRequest::reasoning_effort` and
`AiBudgetReservationRequest::reasoning_effort`. The runtime rejects an
explicit value absent from the active model profile before provider execution.
For retained Codex sessions without capability delivery, create the
provider-session descriptor with
`registration.provider_session_fingerprint(selected_effort)?`. A retained
capability-delivery host instead constructs the exact
`AiProviderCapabilitySessionBinding` from that raw fingerprint, installs the
binding with `registration.with_capability_session_binding(binding.clone())?`,
and persists a descriptor created by
`AiProviderSessionDescriptor::new_with_capability_binding`. The adapter
validates the binding's embedded raw identity and then recognizes its complete
fingerprint for create, resume, and cleanup. The app-server effort override
affects subsequent turns, so changing effort requires exact cursor cleanup and
rebind. Effort selection neither enables visible reasoning summaries nor
grants tools, egress, filesystem, shell, browser, MCP, approval, or mutation
authority. See the
[provider-session guide](docs/provider-sessions-and-hosted-activity.md) and
[migration guide](MIGRATION.md).

## Configuration, operations, and errors

The [configuration and limits catalogue](docs/configuration.md) lists every
public service limit and provider configuration source without fabricating
defaults. Runtime work is fenced and fail-closed: uncertain effects require
recovery rather than replay. Provider or worker errors never carry a license
to retry an action with side effects.

Hosts own secrets, endpoint policy, principal lifecycle, deployment rules,
GraphQL resolvers, migration application, operational scheduling, and restore
readiness. The crate owns its protected records, bounded orchestration
contracts, and security checks.

## Further reading

- [Documentation index](docs/README.md)
- [Getting started](docs/getting-started.md), [architecture](docs/architecture.md), and [security model](docs/security.md)
- [Backend capability matrix](docs/backend-capability-matrix.md)
- [Read-only tools](docs/read-only-tool-loop.md), [supervised mutations](docs/supervised-tool-loop.md), and [provider turns](docs/worker-provider-turn.md)
- [Recovery and restore](docs/recovery-and-restore.md)
- [Migration guide](MIGRATION.md) and [changelog](CHANGELOG.md)

### Discovery cache

A long-lived `AiCapabilityDiscoveryBroker` may enable `with_discovery_cache(ttl, maximum_searches)`
to retain `dispatch_discover` results beyond a run's own retained-search bound. Discover candidates
are described by opaque `candidateReference` values bound to the principal, AI session, run, attempt
and provider session that received them, so a cache entry answers only that run; a later run
discovers again. Cached descriptions still rehydrate current principals and issue fresh run-bound
execution handles. Permissions, loaded handles, browse results and application results are not
cache entries. The cache is bounded, process-local, disabled by default, and expires entries after
at most seven days; see [MIGRATION.md](MIGRATION.md#run-bound-discover-candidate-references).

For concurrent chats with immutable provider/model/effort choices, use the
[session execution selection contract](docs/session-execution-selection.md).

Registered tools can declare protected retained image references with current
source authorization and atomic image budgets. See the [tool-result media
contract](docs/tool-result-media.md) for host resolver and provider integration.

## Codex executable version admission (AI 0.123.0)

Opt in to exact release matching; no declaration preserves existing behavior.
No data migration is needed; `AI_SCHEMA_MODULE_VERSION` is unchanged because
this is an in-memory policy.

```rust,ignore
let registration = registration.with_supported_versions(
    AiCodexAppServerSupportedVersions::exact(["0.165.0", "0.166.0"])?
);
let status = pool.check_version_readiness(&registration).await;
if !status.is_ready() {
    // Feed status.reason_code() into existing service readiness; admit no model work.
}
```

On a Codex self-update, review the new release and update both the allow-list and
the registration's executable SHA-256/version. Missing, malformed, failed, unsupported
or identity-mismatched observations fail closed when declared. Custom factories must
implement `observe_version` and attach fresh `AiCodexAppServerVersionObservation`
through `AiCodexAppServerLaunchedProcess::with_version_observation` on every launch;
the additive defaults report missing. Readiness never uses credentials or model budget.
Launch refusal is proven pre-transport; strict deletion and fresh absence confirmation
remain available without turn authority. See the [provider contract](docs/provider-sessions-and-hosted-activity.md#codex-executable-version-admission-ai-01230) for image-binding,
isolation, bounds, failure codes and migration details.

## Optional Codex read-marker tolerance

AI 0.124.0 preserves strict admission by default. Host process adapters may opt in:

```rust,ignore
let mut actor = AiCodexAppServerProtocolActor::new(maximum_frame_bytes)?
    .with_ignored_read_state_notifications();
// Discard IgnoredNotification without reporting progress or resetting liveness.
let ignored = actor.ignored_notification_count();
```

Only the closed `thread/readState/changed` read-marker shape qualifies for this
opt-in. Unknown requests, item kinds, moderation metadata and malformed frames
reject; cleanup stays strict. Unknown informational notifications and fields
follow the shared
[rule for unknown protocol content](docs/local-harness.md#unknown-protocol-content). The lifetime cap is 32 ignored frames, with
method-only tracing warnings and a bounded counter. Initialization bytes,
budgets, effect replay and version readiness (Related to #333) are unchanged.
No data migration. See the [migration guide](MIGRATION.md) and
[protocol contract and threat review](docs/provider-sessions-and-hosted-activity.md#optional-read-marker-notification-policy).

Test-owned PostgreSQL infrastructure uses digest-pinned images.
