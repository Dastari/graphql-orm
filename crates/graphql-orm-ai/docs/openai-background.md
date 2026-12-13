---
title: "Exact OpenAI Background Submission"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-12
review_by: 2027-02-01
supersedes: []
---

# Exact OpenAI Background Submission

The `provider-openai` feature plus SQLite or PostgreSQL supplies
`OrmAiOpenAiBackgroundSubmissionService`. It crosses the OpenAI Responses
create boundary once, records only content-free binding facts, and parks the
run without a worker lease. This is submission only: it does not retrieve a
response, match a webhook receipt, settle usage, persist output, or complete a
run.

OpenAI documents `background: true`, status polling, temporary retention, and
the interaction with `store` in its
[background mode guide](https://developers.openai.com/api/docs/guides/background)
and [data controls guide](https://developers.openai.com/api/docs/guides/your-data#default-usage-policies-by-endpoint).
The host must review those provider-side retention terms independently. The
crate requires an exact `provider_response` retention authorization even when
the provider profile keeps `store: false`.

## Accepted plan

Call `submit` only with an active `Running` lease and an
`AiProviderCallPlan` that binds all of the following:

- native `ProviderKind::OpenAi` and a registered adapter that declares
  background capability;
- one initial `ProviderRetained` request with no prior response continuation;
- no application tools, provider built-ins, or attachment inputs;
- one nonzero provider-enforced maximum-output-token ceiling;
- exactly one `ModelInference` egress manifest for the same scope, session,
  run, logical provider profile, model, and request estimate;
- retention exactly `AI_EGRESS_RETENTION_PROVIDER_RESPONSE`; and
- an atomic budget reservation for the same run, attempt, generation,
  provider, model, and output ceiling.

The service uses the plan's existing current-principal, scope/session access,
egress, and budget contracts. Registration and provider capability remain
eligibility only; they do not bypass any proof.

```rust,no_run
# use graphql_orm_ai::prelude::*;
# use std::sync::Arc;
# async fn submit(
#     run_service: OrmAiRunService,
#     runtime: Arc<AiRuntime>,
#     budgets: Arc<dyn AiBudgetService>,
#     egress_audit: Arc<dyn AiEgressDecisionAudit>,
#     clock: Arc<dyn agql_auth::Clock>,
#     lease: AiRunLease,
#     plan: AiProviderCallPlan,
# ) -> Result<AiOpenAiBackgroundSubmission, AiError> {
let service = OrmAiOpenAiBackgroundSubmissionService::new(
    run_service,
    runtime,
    budgets,
    egress_audit,
    clock,
);
let accepted = service.submit(&lease, plan).await?;
# Ok(accepted)
# }
```

## Durable ordering

Before external I/O, the service freshly rehydrates current authority. One
state-machine transaction then validates the live fence, active session scope,
exact reserved budget row, and exact durable egress allow event. It inserts a
deterministic submission record bound to the run, attempt, generation, provider
profile/model, provider-neutral request hash, budget reservation, and egress
manifest. It also records the exact requested output ceiling; the provider
storage choice remains absent until a valid acknowledgement. The transaction
then renews the lease. Request content is never placed in that record. Failures
known to precede preparation or transport release unused reserved capacity.

The service marks the reservation `uncertain` immediately before transport and
periodically heartbeats the exact fence while awaiting the create
acknowledgement. The native adapter sends one non-streaming background request,
preserving the profile's configured `store` choice and adding two opaque
metadata values: the deterministic submission UUID and its full collision-
check key. It accepts at most 1 MiB of JSON and requires an exact response
object, background flag, `resp_` identifier, reviewed status, positive creation
timestamp, exact model, output ceiling, configured `store` value, and echoed
metadata.

A valid acknowledgement atomically binds the provider response and changes the
run to `WaitingProvider`, including the acknowledged provider storage choice.
The attempt and fencing generation remain as historical binding facts, but
owner, expiry, and heartbeat are cleared. The budget stays uncertain for the
future terminal reconciler.

The create request is never retried. A transport error may mean the provider
accepted the request, so the service atomically marks the prepared submission
and run `RecoveryRequired` with a safe redacted code, appends the immutable
attempt outcome, and clears the lease. A malformed acknowledgement or failure
to bind it is treated the same way. The returned
`AiOpenAiBackgroundSubmission` and provider binding types redact submission,
run, profile, response, and budget identities from `Debug`.

## Terminal reconciliation design

Status: implemented in schema module `0.50.0`. Newly accepted submissions
initialize bounded claim counters, next-attempt time, and a fixed deadline. A
generated-ORM worker claims/reclaims and heartbeats the exact fence,
deterministically matches at most one exact verified receipt, and closes
nonterminal, transport-failure, expiry, and retry-exhaustion paths. A separate
current-authority retrieval service audits and binds a fresh exact egress allow
before a fixed-destination GET. The terminal service rehydrates current
authority again, prices usage, protects completed output, and commits the
complete graph in one generated-ORM state-machine transaction.

OpenAI's background guide says to poll the exact Responses GET endpoint while
the response is `queued` or `in_progress`; leaving those states is terminal.
OpenAI's webhook guide shows a terminal event as a reason to retrieve that exact
response. The reconciler therefore treats a verified webhook as an optional
wake-up hint, never as response content or run authority. Polling must also make
progress when a webhook is delayed, duplicated, absent, or disabled.

### Durable lifecycle

The submission row is the reconciliation unit. A receipt is never independently
claimable. The row now reserves the minimum claim facts: reconciliation owner,
monotonically increasing reconciliation generation, lease expiry, next-attempt
time, retry count, fixed reconciliation deadline, reconciled time, current
retrieval-egress decision, and terminal assistant message/checkpoint reference.
The deadline is captured from the earlier of the provider creation timestamp
or local acceptance time plus the deployment's reviewed provider-retention
bound; a later configuration change or a future-skewed provider timestamp
cannot extend it. The existing CAS row version remains mandatory.

| Submission state | Meaning | Allowed next state |
| --- | --- | --- |
| `prepared` | Create outcome was not durably accepted. It is not pollable. | `recovery_required` only |
| `waiting_provider` | Exact response binding is parked and eligible at its bounded next-attempt time. | `reconciling` |
| `reconciling` | One unexpired owner/generation may retrieve and commit. | `waiting_provider`, `completed`, `failed`, `cancelled`, or `recovery_required` |
| `completed` | Usage, protected assistant output, immutable attempt outcome, and run completion committed together. | none |
| `failed` | Exact terminal provider failure/incompletion and authoritative usage committed without assistant output. | none |
| `cancelled` | Exact provider cancellation and authoritative usage committed without assistant output. | none |
| `recovery_required` | A provider effect or usage/output fact cannot be proved safely. | privileged recovery only |

`queued` and `in_progress` provider observations release the reconciliation
claim back to `waiting_provider` with bounded exponential backoff. A provider
`completed` response maps to local `Completed` only after the successful
terminal transaction. Exact `failed` or `incomplete` responses map to local
`Failed`, and exact `cancelled` maps to local `Cancelled`, only when complete
authoritative usage is present. Missing or malformed usage after the create
boundary never releases capacity and instead maps to `RecoveryRequired`.
Provider output from failed, incomplete, or cancelled responses is never
persisted as assistant output.

### Claim and exact matching

Each pass scans at most the deployment batch limit of submissions without an
earlier failure, and at most as many that failed a check before (see
[Defective submissions](#defective-submissions)). It tries them by next-attempt
time, submission creation time, and ID. Candidates are `waiting_provider`, or
`reconciling` rows whose lease expired. For each candidate in turn, until one is
claimed, a state-machine transaction reloads the row and atomically:

1. validates the deterministic submission ID and full collision key;
2. validates the exact session, run, original attempt and lease generation,
   native OpenAI family, logical profile, model, request hash, output ceiling,
   acknowledged storage choice, response ID and creation time;
3. validates that the run is still lease-free `WaitingProvider` with that same
   attempt/generation and no immutable attempt outcome;
4. validates the active session ownership/scope, the exact uncertain budget
   reservation, and the original durable model-inference allow event;
5. optionally links one signature-verified pending receipt only when profile and
   response ID match exactly; and
6. CAS-increments the reconciliation generation and installs an owner and
   expiry.

`OrmAiOpenAiBackgroundReconciliationService` implements all six steps.
`AiOpenAiBackgroundReconciliationLimits` bounds the scan, lease, pre-retrieval
release delay/count, and serialization retries. Its opaque
`AiOpenAiBackgroundReconciliationClaim` exposes only safe scheduling and
fencing facts; provider profile, response, principal, budget, egress, scope,
and row-version bindings remain private. `heartbeat` rotates the unexpired
row-version proof without extending the fixed deadline.
`release_before_retrieval` exists only for shutdown or local backpressure known
to precede provider I/O; it clears the owner, increments the retry count, and
schedules a bounded next attempt atomically. Once retrieval has been attempted,
that method is not a valid state transition. The current retrieval service
instead binds the allow ID as the durable transport marker. If no later
terminal service consumes its in-memory result, expiry permits only a
higher-generation reclaim; reclaim validates the prior allow and clears the
stale marker before another retrieval. `release_nonterminal` consumes only an
exact retrieved `queued` or `in_progress` observation.
`handle_retrieval_failure` consumes a private generation-bound classified
failure proof, and `close_expired` closes a bounded deadline-expired batch,
oldest deadline first, then by submission creation time and ID, each submission
in its own transaction.

A receipt with no response ID, an unknown response ID, or no exact profile match
cannot select a run. It remains content-free receipt work and is closed under
the bounded unmatched-receipt policy described in
[the webhook guide](openai-webhooks.md). Multiple workers may scan the same
candidate, but only one CAS claim may retrieve it. An expired claim can be
reclaimed with a higher generation; every heartbeat, retry release, receipt
update, and terminal write checks the owner, generation, unexpired deadline, and
row version.

Before retrieval, `OrmAiOpenAiBackgroundRetrievalService` freshly rehydrates
the run's
`PrincipalReference`, proves current owner/scope/session write access, resolves
the current content-protection policy, and re-authorizes the exact original
profile, fixed destination, model, source classifications, and
`provider_response` retention manifest. The new allow/deny event is audited
before transport and the allow ID is bound to the claim. Registration,
background capability, the original allow, and a verified receipt are only
eligibility facts; none substitutes for this current decision.

### Defective submissions

A submission has a defect when a check on rows that were read fails: its own
facts, the host's `maximum_retries`, or its run, session, attempt, budget, egress
decision or receipt. So does one whose bound row certainly does not exist (see
below). `claim_next` and `close_expired` then roll back, write nothing but a
postponement, and go on with the next candidate:

- `reconciliation_examine_after` is set to now plus `maximum_retry_delay`. Until
  then neither method looks at the submission. A failed claim never postpones
  past the deadline, where expiry takes over. No other fact changes, so the next
  check sees the same submission, in full.
- The first failed claim and the first failed close each write one audit row,
  `postpone_provider_background_reconciliation`, and one warning without
  identifiers. The reason is `background_submission_claim_invalid` or
  `background_submission_expiry_invalid`. `reconciliation_failure_kinds` records
  which were written, in the same compare-and-swap. The limit therefore holds
  across passes, workers and restarts. A successful claim clears both columns.
- Postponed submissions that are due for a check have their own scan window, so
  any number of them cannot hold back other work. Their place in a pass is the
  time of their check: behind everything that was due before it, and ahead of
  everything that becomes due later.

Give every worker of one store the same limits. A submission with more retries
than one worker's `maximum_retries` is defective to that worker, which then
postpones it for the workers that could still claim it.

**Refusals are not defects.** Nothing proves that the submission is the cause
when a statement fails, a policy refuses a write, the owner's inbox cannot take
the terminal event, or a bound row was not found while a row policy or backend
row security may hide it. The pass then goes on with the next candidate. The
refused submission is not postponed and not audited; it only moves behind the
others, by storing the time of the check in `reconciliation_examine_after`, so
refused submissions cannot fill the window either. It is due again at once, so
work continues with the next pass after the policy or the data is corrected.

- Three refusals in a row end the pass: a failure that lasts would otherwise make
  every pass try and rewrite the whole window. The next pass starts behind the
  submissions that were moved back. Missing bound rows do not count, and neither
  does a submission that was not moved, because the next pass would meet it first
  again. A pass never examines more than its two scan windows.
- Each pass that refused something logs one warning without identifiers. Its
  `code` is `background_submission_refused`, `refusals` is the number of
  submissions, and `error_code` the first error code, such as `INTERNAL_ERROR`,
  `FORBIDDEN` or `SERVICE_UNAVAILABLE`. It is `BOUND_ROW_NOT_READ` if the pass
  only missed bound rows.
- `claim_next` returns the error only if it claimed nothing.
- `close_expired` always returns the error at the end of the pass. What it
  closed stays closed.
- A missing bound row is a defect only where filtering is ruled out: no row
  policy is registered, and the database reports that row security is inactive
  on the AI tables for this role. SQL Server gives no such report, so there it
  is always a refusal: no audit row names the submission, and `close_expired`
  returns `PersistenceFailed` in every pass until the row is back or the run is
  closed. Other submissions are still claimed and closed. See
  [Missing bound rows](#missing-bound-rows).

A runtime epoch that is not live, lasting contention and a transaction the
database cannot start or commit end the pass at once and change nothing.

**What can still stop a pass.** The scan reads whole submission rows. If one of
them cannot be decoded, for example after a manual change in SQLite, every pass
that loads it fails until the row is repaired. Both methods return
`PersistenceFailed`, and there is no audit row.

**On SQL Server, two defects are skipped silently.** The state cannot be in an
index there, so both methods recognize an open submission by its next-attempt time
and by having no `reconciled_at`. This crate always writes both that way. If
something else changes one of them in a submission that is `waiting_provider` or
`reconciling`, the submission stays open without an audit or an error. SQLite and
PostgreSQL postpone and audit it at the latest after its deadline. This finds
them:

```sql
SELECT id, run_id FROM dbo.graphql_orm_ai_provider_background_submissions
WHERE state IN (N'waiting_provider', N'reconciling')
  AND (reconciliation_next_attempt_at IS NULL OR reconciliation_next_attempt_at <= 0
       OR reconciled_at IS NOT NULL);
```

The submission continues at its next check once its cause is fixed, for example
by a corrected `maximum_retries`. If the cause is never fixed, the submission
stays open after its deadline too: it keeps its state, its run stays
`waiting_provider` and its budget stays uncertain. Closing it as
`recovery_required` would be final, and would record an attempt outcome, a
terminal event and a receipt match from bindings that could not be verified. The
audit row tells an operator to act.

The run's owner can also cancel the run, while the session is active or
archived. After the owner has deleted the session, cancellation returns
`NotFound`, and the open run keeps retention from purging the session's title
and messages. Then only correcting the cause helps, so act on the audit row
early.

### Missing bound rows

If passes keep logging `BOUND_ROW_NOT_READ`, this finds the submissions on SQL
Server. Run it with an account that no row security policy filters. On another
backend with a row policy, leave out `dbo.` and the `N` before the strings.

```sql
SELECT s.id, s.run_id, s.session_id,
       CASE WHEN r.id IS NULL THEN 1 ELSE 0 END AS run_missing,
       CASE WHEN c.id IS NULL THEN 1 ELSE 0 END AS session_missing,
       CASE WHEN a.id IS NULL THEN 1 ELSE 0 END AS attempt_missing,
       CASE WHEN b.id IS NULL THEN 1 ELSE 0 END AS budget_missing,
       CASE WHEN e.id IS NULL THEN 1 ELSE 0 END AS egress_missing,
       CASE WHEN s.retrieval_egress_decision_id IS NOT NULL AND t.id IS NULL
            THEN 1 ELSE 0 END AS retrieval_egress_missing
FROM dbo.graphql_orm_ai_provider_background_submissions AS s
LEFT JOIN dbo.graphql_orm_ai_runs AS r ON r.id = s.run_id
LEFT JOIN dbo.graphql_orm_ai_sessions AS c ON c.id = s.session_id
LEFT JOIN dbo.graphql_orm_ai_run_attempts AS a ON a.id = s.attempt_id
LEFT JOIN dbo.graphql_orm_ai_budget_reservations AS b ON b.id = s.budget_reservation_id
LEFT JOIN dbo.graphql_orm_ai_egress_events AS e ON e.id = s.egress_decision_id
LEFT JOIN dbo.graphql_orm_ai_egress_events AS t ON t.id = s.retrieval_egress_decision_id
WHERE s.state IN (N'waiting_provider', N'reconciling')
  AND (r.id IS NULL OR c.id IS NULL OR a.id IS NULL OR b.id IS NULL OR e.id IS NULL
       OR (s.retrieval_egress_decision_id IS NOT NULL AND t.id IS NULL));
```

If it finds nothing, the rows exist and a policy hides them from the worker:
correct the policy. Otherwise restore the missing row. If only the budget or an
egress row is missing, the owner can cancel the run instead.

### Archived and deleted sessions

A session can be archived or deleted while the provider still works. Its
submission is then never claimed, and no response is retrieved or stored, also
not for a claim that a worker already holds. This is an ordinary action of the
owner and not a defect. If nothing else is wrong, the submission is postponed and
audited once as `postpone_provider_background_reconciliation` with the reason
`background_submission_session_ended`, without a warning or an error. Nobody
needs to act, so leave this reason out of your alerts.

After the deadline, `close_expired` closes the submission and its run as
`recovery_required`, exactly as for an active session. Every other binding is
checked as strictly as before. With the run closed, retention purges a deleted
session once its purge time is reached. Run `close_expired` regularly: it is the
only worker step that closes such a run.

A restore closes open submissions together with their runs. See
[Reopening after a restore](recovery-and-restore.md#reopening-after-a-restore).

### Fixed-destination retrieval

The implemented provider seam accepts an opaque crate-authored retrieval
binding, not a URL or arbitrary response ID. The native OpenAI adapter may
issue only:

```text
GET <the registered profile's fixed Responses endpoint>/<the bound resp_ ID>
```

It cannot list responses, follow redirects, select another profile, accept an
absolute destination from stored data, or send the original prompt again. It
resolves the profile credential just in time for each attempt, uses a timeout
strictly shorter than the reconciliation lease, and bounds the complete JSON
body by both a compiled hard maximum and deployment output limits. Retrieval is
read-only. `retrieve_classified` returns a private retryable proof for timeout,
rate limiting, server/transport unavailability, and an early not-found.
Credential, configuration, validation, capability, and rejection failures
return a private recovery-required proof. The reconciliation service consumes
those proofs to release under bounded backoff or atomically close the parked
graph. The create request is never repeated.

Every observation must revalidate `object`, exact response ID, positive original
creation time, `background: true`, exact model, exact maximum output tokens,
exact `store`, and both opaque metadata bindings. Only the reviewed statuses
`queued`, `in_progress`, `completed`, `failed`, `incomplete`, and `cancelled`
are accepted. Unknown top-level fields may be ignored only after the whole body
is size-bounded; a wrong type or value in a security-relevant field is fatal.

For `completed`, the terminal normalizer accepts only bounded message output
with reviewed `output_text`, refusal, citation, and visible reasoning-summary
shapes. Because background submission currently forbids application tools,
provider built-ins, and attachments, any function call, hosted-tool result, or
unreviewed output item fails closed. Text, structured values, annotations,
item counts, per-item bytes, total bytes, and output tokens remain bounded by
the existing provider-output limits and the submitted output-token ceiling.
Usage requires nonnegative input/output totals, cached input not exceeding
input, output not exceeding the submitted ceiling, and every billable dimension
needed by the pinned pricing policy. Unknown output item types, unknown terminal
status, inconsistent metadata, malformed usage, or truncated JSON becomes
`RecoveryRequired`, never forward-compatible assistant content.

The normalizer exposes completed visible content as bounded
provider-neutral text, reasoning-summary, citation, usage, and completion
events. Refusal content is retained only as visible text. Failed, incomplete,
cancelled, and nonterminal observations expose no output events. This
normalization is not terminal mutation authority: the result remains in memory
until `OrmAiOpenAiBackgroundTerminalService::commit` revalidates and commits
the exact graph.

If a linked receipt exists, its terminal event kind must agree with the
retrieved terminal status. A terminal event followed briefly by a nonterminal
GET is retried within a small bounded consistency window; persistent
disagreement becomes `RecoveryRequired`. The retrieved response is always the
source of output and usage truth.

### Terminal transaction

Pricing settlement and content protection execute outside the database
transaction, but they produce only in-memory prepared values bound to the
submission, response, budget, principal, scope, and reconciliation fence.
Immediately before mutation, the service rehydrates the current principal again
and repeats current session/scope access and protection-policy checks. If that
proof changed or expired, retrieved content is discarded and never persisted.
The service writes nothing when this proof is stale or denied; the claim remains
fenced for bounded expiry/reclaim and no provider content is persisted.

One generated-ORM `StateMachine` transaction is the only successful terminal
commit boundary. It reloads and revalidates the complete claim, run, session,
submission, optional receipt, original and current egress audits, uncertain
budget reservation, pricing result, and absence of prior terminal facts. It
then atomically:

- commits the exact budget reservation, policy-window aggregates, and
  append-only usage entry once;
- for `completed` only, inserts the protected assistant message and blocks,
  final-output checkpoint, protected session/inbox events, and queued wakeup;
- records the submission terminal status, provider status, current retrieval
  allow, terminal message/checkpoint reference, redacted code, and timestamp;
- links and completes the selected receipt, while leaving duplicate later
  receipts eligible for an idempotent terminal-match close;
- transitions the run to `Completed`, `Failed`, or `Cancelled`, clears all claim
  fields, and appends the one immutable original-attempt outcome; and
- appends one redacted reconciliation audit.

The terminal IDs and hashes are deterministically derived from the submission
and purpose. An exact replay that observes the complete terminal graph returns
`AlreadyReconciled`; a partial or conflicting graph is
`RecoveryRequired`. There is no state in which assistant output is visible while
usage is uncertain, or usage is committed while the run/submission outcome is
absent. `ReleaseUnused` is forbidden after the background create boundary.

### Failure and crash policy

| Condition | Durable result |
| --- | --- |
| Current principal, session access, egress, retention, or protection policy denied before GET | No retrieval or mutation; bounded claim release/expiry policy applies and budget remains uncertain |
| GET timeout, 429, 5xx, or bounded early not-found | Release to `waiting_provider` with backoff until retry/retention cutoff |
| `queued` or `in_progress` | Release to `waiting_provider`; no output or budget mutation |
| Exact `completed` plus valid usage/output | One atomic `completed` commit |
| Exact `failed`/`incomplete` plus valid usage | One atomic `failed` commit; no assistant output |
| Exact `cancelled` plus valid usage | One atomic `cancelled` commit; no assistant output |
| Missing usage, expired retention, malformed/oversized response, mismatched binding, unsupported output, or exhausted ambiguous retrieval | `recovery_required`; never release uncertain capacity |
| Stale owner/generation, expired claim, or CAS race | Stale worker writes nothing |
| Claim or expiry finds a stored defect in one submission | Postponed and audited once per kind; never claimed or closed; other submissions continue |

A crash before GET only leaves an expiring claim. A crash during or after GET
leaves no provider content in the database; the exact read may be repeated by a
higher-generation claim. A crash during the terminal transaction rolls the
whole transaction back. If the client cannot tell whether commit succeeded, it
reloads the deterministic terminal graph: complete facts are success, the
original `reconciling` claim is safely reclaimable, and any partial/conflicting
facts close readiness. A crash after commit is an idempotent terminal replay.

### Restore and test gate

Restore collection must validate every new claim and terminal field in addition
to the existing deterministic submission facts. A valid unexpired
`reconciling` claim is made reclaimable without provider create replay; valid
`waiting_provider` work remains closed until the live reconciler starts. A valid
terminal row must have the exact run outcome, attempt outcome, budget/usage,
current retrieval-egress audit, and, for success, protected output checkpoint.
The initial database collector reports this audit as `NotImplemented`, which is
fatal. Once implemented, invalid or partial graphs increment
`invalid_provider_background_submission_count` and keep readiness closed.
`RecoveryRequired` remains operator-visible but never automatically retrieves,
releases budget, or changes terminal classification.

Focused tests cover receipt-present and polling-only success, delayed and
duplicate receipts, concurrent and expired claims, terminal idempotency,
transport retries, every reviewed provider status, every binding mismatch,
revoked/expired authority before GET and before commit, egress/retention/policy
changes, usage and output bounds, terminal-transaction rollback and ambiguous
commit reload, restore validation, and SQLite/disposable-PostgreSQL parity.
