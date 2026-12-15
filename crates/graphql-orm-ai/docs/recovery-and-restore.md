---
title: "Recovery, Retention, Backup, and Restore"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-15
review_by: 2027-02-01
supersedes: []
---

# Recovery, Retention, Backup, and Restore

Status: Slice 4 audit complete; ordinary lifecycle closure and enforced
runtime closure after restore are implemented. A restored runtime reopens only
after operator acknowledgement; complete restore audits and privileged
uncertain-effect resolution remain blocked.

This guide classifies every current externally uncertain or content-bearing
state against the [canonical ordering proof](ordering-history.md). It does not
grant an operator authority to infer success, repeat an effect, release
uncertain budget, or reopen a restored runtime.

## Current lifecycle classification

| State/fact | Current outcome |
|---|---|
| Pre-provider expired lease | Requeue under a new attempt/generation |
| Exact final-output checkpoint | Finalize the already durable output |
| Exact complete read-only batch | Requeue only for current-authority adoption |
| Exact complete single supervised or automatic retained-result batch | Requeue only for current-authority adoption |
| Claimed approval that was not used | Wait for a claim again, within the retry limit; never used twice |
| Accepted OpenAI background response | Bounded exact terminal reconciliation |
| Ambiguous provider/resolver/mutation transport | `RecoveryRequired`; never replay |
| Uncertain budget without authoritative usage | Full reservation remains held |
| Live stateless approval wait | Bounded current-policy keep/cancel/recovery classification under its active in-attempt fence |
| Live retained approval wait | Lease-free exact parked checkpoint/outcome graph; confirm or cancel/recover, then fresh-attempt claim |
| Restored run that was not terminal, including queued and unstarted runs | `RecoveryRequired` under a new lease generation; never requeued or live-resumed |
| Restored pending/approved/resume-claimed approval | Expired by restore closure; never claimed or consumed |
| Restored unrevoked egress consent | Revoked by restore closure; the user consents again |
| Same-database replayable subscription wait | Reclaim only from its exact protected cursor and waiter fence |
| Portable-restored subscription wait | `RecoveryRequired`; protected cursor/outcome are deliberately redacted |
| Released attachment/local blob | Exact fenced cleanup; ambiguity retains reference |
| Provider-file artifact | Exact profile-bound deletion/absence proof or retained blocked state |
| Protected message/proposal/tool/approval/context/checkpoint content | Bounded age/deleting-session dependency proof or retained blocked state |
| Usage, pricing, audit, egress, run-attempt/outcome facts | Append-only retained security/accounting evidence |
| Deleted session shell | Empty-title hidden tombstone with redacted lifecycle evidence |

`RecoveryRequired` is itself a truthful retained-with-reason outcome. It is not
a queue state. Current code provides no generic operator mutation that changes
it, because provider truth and application mutation truth require different
authoritative evidence.

## Linked rows a worker cannot read

Recovery and wait workers compare rows that belong together: a run, its session,
its tool call and step, its checkpoints, and its budget reservation. A row that
is not found can mean two things. It may be gone, which makes the stored state
defective. Or a row policy on the database handle, or row-level security in the
database, may hide it from this worker, which says nothing about the state.

A worker treats a missing row as a defect only when nothing can be filtering its
reads: no row policy is registered on the handle, and the database reports that
row security is inactive on every AI table for this role. SQL Server gives no
such report, so there a missing row is never a defect. Rows that were read and
contradict each other are a defect everywhere.

| Worker | Row is certainly gone | Row may be hidden |
|---|---|---|
| Expired-lease recovery | Run closes as `recovery_required` | Run is skipped, and closes after [its last retry](#temporary-failures-and-refusals) |
| Subscription-wait claim | Waiter, run, call and step close as `recovery_required` | Waiter stays open, moves behind the others and is audited once as `ai.subscription_wait.claim_candidate_failed` |
| Processing a claimed subscription wait | Wait closes | `PersistenceFailed`; the claim lapses and the wait stays open until it is [overdue](#temporary-failures-and-refusals) |
| Adopting or consuming a checkpoint before the provider call | Run closes as `recovery_required` | `PersistenceFailed`; the lease lapses and [another attempt](#temporary-failures-and-refusals) tries |
| Approved-run claim | Approval expires as `approval_handoff_invalid` | Approval stays approved until it expires; the claim goes on with the ones behind it |
| Approval-wait reconciliation | Run closes as `recovery_required` | Wait is skipped |
| Provider-session cleanup | Parked session is deleted at the provider | Parked session is kept until its wait or binding expires; cleanup goes on with the ones behind it |
| Background reconciliation | Submission is postponed | Submission is refused; see [OpenAI background runs](openai-background.md) |
| Restore closure (`reconcile_restore`) | Open tool call closes as `recovery_required`; missing step is skipped and audited (`ai.runtime_recovery.restore_tool_step_missing`) | Same for a missing step on an open tool call; other damaged runs still fail `reconcile_restore` as a whole (missing step or call on a prepared native approval, unreadable `principal_reference` on an active/archived session, session/run owner or tenant disagreement, or a missing session row) |
| Active worker completion (`finish`) | Open tool call closes as `recovery_required`; missing step is skipped and audited (`ai.run.finish.tool_step_missing`) | Same: the active lease holder closes the run and call and audits the skipped step |
| Retry of an active worker (`schedule_retry`) | Open tool call closes as `recovery_required`; missing step is skipped and audited (`ai.run.retry.tool_step_missing`) | Same: the active lease holder gives up its lease, closes the call and audits the skipped step |
| Session retention (`prune_session_content`) | Skips proven-absent steps, approvals, or checkpoints of closed runs; closes leftover open calls, steps, prepared native approval candidates, and orphaned unconsumed approvals of closed runs; for active, archived, or pre-cutoff deleting sessions, deletes leftover context checkpoints whose `through_sequence` covers an already-purged message; for sessions still in `deleting`, repairs proposals already marked purged that still have unpurged items and orphaned subscription wait adoptions whose waiter was already removed; purges append-only checkpoints and finalizes deleting sessions | Never purges messages on active, archived, or pre-cutoff deleting sessions, and never purges proposals, cleans/deletes attachments, deletes subscription waiters, clears checkpoint pointers, deletes append-only checkpoints, or finalizes a deleting session while an ORM row policy is registered or database row-level security is active or unknown—even if the policy hides nothing. Affected deleting phases report `proposal_payload_purges_blocked`, `attachment_cleanups_blocked`, `tool_payload_purges_blocked`, or (when reached) `run_checkpoint_purges_blocked`; active, archived, and pre-cutoff deleting sessions report `messages_blocked` only for expired or unfinalized messages and `raw_checkpoint_purges_blocked` only when they actually have expired checkpoint candidates to purge. Hidden rows in other tables on deleting sessions (such as `AiMessageBlockRecord` or `AiRunRecord`) can still fail the session (`sessions_failed`), a hidden `AiRetentionPolicyRecord` reports `sessions_not_ready`, and a hidden `AiSessionRecord` under an ORM row policy fails the pass with `Forbidden`; every pass where filtering cannot be excluded emits a pass-level `WARN` naming `orm_row_policy` or `database_row_security`. In the tool-payload phase, hidden steps, approvals, or candidates block without mutating rows or failing; in active sessions, a missing candidate on a `native_approval_candidate_missing` or `native_approval_abandoned` call skips only that call (still reporting `raw_payload_purges_blocked`) so other expired tool payloads still purge. Automatic repair covers sessions still in `deleting` plus leftover context checkpoints over already-purged messages on active, archived, or pre-cutoff deleting sessions; see [bounded session retention](session-retention.md#auditing-leftovers-of-sessions-already-finalized-to-deleted) for the 18 read-only SQL queries that audit leftovers on already-`deleted` sessions and orphaned `graphql_orm_ai_attachment_artifacts` rows left by earlier versions. |

`claim_next` and `claim_next_approved` return `PersistenceFailed` only when they
claimed nothing and a candidate failed this way. Work continues with the next
pass after the row is readable again. Give the AI worker role—and in particular
`OrmAiSessionRetentionService`—a dedicated database handle with **no ORM row
policy** registered and a database role with access to all AI tables and
PostgreSQL row-level security **inactive** on every AI table.

Candidates that cannot be read stay open, so each worker also looks behind them.
A subscription waiter moves to the back of its queue. The approved-run claim
examines the oldest approvals in every call, and then up to three more windows
of `maximum_candidate_scan` behind them. Provider cleanup examines one further
page of parked sessions in every call. Both go on where the previous call
stopped. `OrmAiRunService` keeps that position in memory, shared with its
clones; `OrmAiProviderSessionService` is not `Clone` and is shared through an
`Arc`. Keep one of each per worker process. A restarted worker starts at the
front again.

### When the row is really gone

Where a worker cannot prove that a row is gone (always on SQL Server, elsewhere
with a row policy or active row security), the wait stays open and the worker
keeps reporting it. A subscription wait ends one hour after its own timeout, see
[below](#temporary-failures-and-refusals). An approval wait has no such end. Reconciliation skips it before it looks at the expiry, so an
expired approval does not close the run either. What is left depends on the row:

| Missing row | Way out |
|---|---|
| Approval, step, tool call, prepared native approval candidate, latest checkpoint, or attempt | The owner cancels the run (`OrmAiRunCancellationService::request_cancellation`). Cancellation closes the run and every linked row it can read, records each missing row as an `ai.run.cancel.linked_row_missing` audit event (budget reservations are not read by cancellation and are settled by existing budget settlement), and marks `error_code = "owner_cancelled_effect_uncertain"` on the run when a tool call is missing or when row filtering cannot be excluded for a started run. If a hidden row later becomes visible, the cancelled run still refuses approval decisions, approved-handoff claims, and approval consumption, and session retention closes leftover open rows of closed runs once visible. |
| Run or session | None: there is nothing that could be cancelled |

On SQLite and PostgreSQL, one pass by a worker that reads every row, without a
row policy or active row security, closes such a wait as `recovery_required`. On
SQL Server it stays open until the owner cancels the run, or a subscription wait
is overdue.

### Temporary failures and refusals

Work that waits for another attempt closes at once when something refuses it, and
stays open when nothing could be decided (#1527). `PersistenceFailed` and
`RuntimeNotReady` mean the second:

- a database read or write failed;
- a linked row was not found and may be hidden;
- the principal resolver returned `AuthServiceUnavailable`, `Store`,
  `AuthThrottled` or `AuthLocked`;
- the event source of a subscription wait is unavailable;
- the runtime gate or the content-protection policy is not ready.

Everything else is a refusal: a policy denial, a principal that does not resolve
for any other reason, a stale capability, a protection policy for another scope,
or stored content that is malformed, fails its protection check or contradicts
itself. A protection key that is not available now (`KeyUnavailable`) is a
temporary failure, like a protection mode that this worker does not support. An
error that the runtime does not know counts as a refusal, so it never keeps work
open by mistake. Neither kind permits anything. Each attempt
resolves the principal and checks the policies and rules again before it reaches
the provider, and a completed change is adopted from its stored result, never
run again.

| Work | Between two tries | Limit | Code at the limit |
|---|---|---|---|
| Run with a checkpoint to adopt (coordinators) | The lease lapses; `recover_expired_leases` queues the run | `maximum_run_retries` of the run service, shared with other retries of the run | `checkpoint_adoption_retry_exhausted` |
| The same run, while `recover_expired_leases` cannot read a linked row | The run stays as it is. A recovery pass counts as a retry at most once in 15 minutes | The same limit | The same code |
| Approved run that a worker claimed and did not continue | The lease lapses; `recover_expired_leases` returns the run to `waiting_approval` and the approval to `approved` | `maximum_run_retries`, shared with other retries of the run | `approval_claim_retry_exhausted`; the run ends as `failed`, because the approved action never started |
| Subscription wait | The claim lapses (`claim_ttl`) | One hour after the wait's own timeout. The first failure after that closes the wait, its run, call and step | `subscription_wait_overdue`, audited as `ai.subscription_wait.overdue_closed` |

The worker does no other work for the run or wait in between, and other runs and
waits go on. The codes, errors and log lines do not say which failure it was: a
hidden row looks like any other. A step that could not be read is named in an
extra `ai.subscription_wait.overdue_step_missing` or
`ai.run.recovery_step_missing` audit event.

Lease recovery needs the checkpoint, the budget reservation, the tool calls with
their steps, and the approval or the wait, to decide how a run goes on. While one
of them is hidden, it counts the pass in `retry_count` of the run row and logs
that it could not read a linked row, with the run ID. Nothing runs in that time.
After the last retry the run closes, and `retryAiRun` refuses it, because what it
did is unknown.

Between the claim of an approval and its use, a refusal counts like a temporary
failure: the resume service reports both as an error and closes nothing. The next
claim checks the principal, the policies and the rules again. The owner can
cancel the run at any time, and revoke the approval while no worker holds it. The use of the approval and the start of the
action are one transaction, so a lapsed lease shows reliably which side of it the
worker had reached. After it, only a stored result continues the run.

Three limits remain. A subscription wait whose run or session is the hidden row
cannot close, because neither could be told; it stays open and moves behind the
others. A run whose session is hidden does not close for the same reason, however
many retries it used: each counted pass logs a warning, and the run ends normally
once the session can be read. And a run whose checkpoint was consumed already
closes as before when a later step before the provider call fails: there is
nothing left to adopt.

### Retry of a failed run

`retryAiRun` starts a new run over the same message, so it may request the same
tools again. Mutations carry no key that would stop a second one. A failed run is
therefore refused (`retryRefusal: "uncertain"`) when it started a tool call that
is not read-only, before its failure code is looked at: the code describes only
the last turn (#1576).

The run row holds that evidence, in `graphql_orm_ai_runs.effect_free_generation`:

| Value | Meaning | Retry of the failed run |
|---|---|---|
| Equal to `lease_generation` | No such call was started in any attempt | Decided by the failure code |
| `0` | One was started. This never changes again | Refused |
| `NULL`, or any other value | Not known: an attempt ran under a version before 0.415.0 | Decided by the tool calls, as for a cancelled run. Refused when a row may be hidden, and always on SQL Server |

The value changes in the transaction that starts the call or uses its approval,
before the call can have an effect. A worker that stops in the middle therefore
leaves the right answer, and a hidden or missing call row does not change it. It
is part of the ORM backup. A restore does not change it, and runs that a restore
closes as `recovery_required` follow the rule for that state.

Do not edit the column to make a run retryable. The owner can check what was
changed and send a new message.

A run that already stored its assistant answer is never retried
(`retryRefusal: "already_answered"`), whatever state it ended in: a new run would
answer the same message again. The transaction that stores the answer also
writes the lease generation of its attempt to
`graphql_orm_ai_runs.assistant_output_generation`, so the decision does not
depend on message or checkpoint rows that a handle may hide (#1606). Owner
cancellation of such a run is refused for the same reason; the run completes. A
run without that value (`NULL`), answered before schema module `0.95.0` or by an
earlier worker, is decided by the assistant messages the reader can see. The
column is part of the ORM backup, and a restore keeps it.

A host that runs tools directly through `AiRuntime::execute_tool` or the other
`AiRuntime` execution methods, instead of through the tool-call services, writes
no tool call. Neither the run nor the retry knows about such an effect.

## Sessions whose owner differs from a run

Automatic reconciliation and session retention refuse whenever a session's
`owner_principal_kind`, `owner_subject`, or `tenant_id` disagrees with a
readable `principal_reference` on one of its runs, or when the session owner
disagrees with one of its approvals or inbox events. That disagreement is never
resolved automatically: retention counts the session in `sessions_failed`, logs
a `WARN` event with `session_id` (and without content, principal data, or
tokens), and continues with the rest of the page.

To find affected sessions on **SQLite**:

```sql
SELECT s.id AS session_id
FROM graphql_orm_ai_sessions s
WHERE s.state IN ('active', 'archived', 'deleting')
  AND (
    EXISTS (
      SELECT 1
      FROM graphql_orm_ai_runs r
      WHERE r.session_id = s.id
        AND json_valid(r.principal_reference)
        AND json_type(r.principal_reference) = 'object'
        AND json_extract(r.principal_reference, '$.subject') IS NOT NULL
        AND (
          json_extract(r.principal_reference, '$.subject') <> s.owner_subject
          OR (
            CASE json_extract(r.principal_reference, '$.kind.kind')
              WHEN 'user_session' THEN 'user'
              WHEN 'api_token' THEN 'api_token:' || json_extract(r.principal_reference, '$.kind.principal_kind')
              ELSE NULL
            END
          ) <> s.owner_principal_kind
          OR (
            json_extract(r.principal_reference, '$.tenant_id') IS NOT NULL
            AND (
              s.tenant_id IS NULL
              OR json_extract(r.principal_reference, '$.tenant_id') <> s.tenant_id
            )
          )
        )
    )
    OR EXISTS (
      SELECT 1
      FROM graphql_orm_ai_inbox_events i
      WHERE i.session_id = s.id
        AND (i.principal_subject <> s.owner_subject
          OR i.principal_kind <> s.owner_principal_kind)
    )
    OR EXISTS (
      SELECT 1
      FROM graphql_orm_ai_approvals a
      WHERE a.session_id = s.id
        AND a.principal_subject <> s.owner_subject
    )
  );
```

To find affected sessions on **PostgreSQL**:

```sql
SELECT s.id AS session_id
FROM graphql_orm_ai_sessions s
WHERE s.state IN ('active', 'archived', 'deleting')
  AND (
    EXISTS (
      SELECT 1
      FROM graphql_orm_ai_runs r
      WHERE r.session_id = s.id
        AND jsonb_typeof(r.principal_reference) = 'object'
        AND r.principal_reference->>'subject' IS NOT NULL
        AND (
          r.principal_reference->>'subject' <> s.owner_subject
          OR (
            CASE r.principal_reference->'kind'->>'kind'
              WHEN 'user_session' THEN 'user'
              WHEN 'api_token' THEN 'api_token:' || (r.principal_reference->'kind'->>'principal_kind')
              ELSE NULL
            END
          ) <> s.owner_principal_kind
          OR (
            r.principal_reference->>'tenant_id' IS NOT NULL
            AND (
              s.tenant_id IS NULL
              OR r.principal_reference->>'tenant_id' <> s.tenant_id
            )
          )
        )
    )
    OR EXISTS (
      SELECT 1
      FROM graphql_orm_ai_inbox_events i
      WHERE i.session_id = s.id
        AND (i.principal_subject <> s.owner_subject
          OR i.principal_kind <> s.owner_principal_kind)
    )
    OR EXISTS (
      SELECT 1
      FROM graphql_orm_ai_approvals a
      WHERE a.session_id = s.id
        AND a.principal_subject <> s.owner_subject
    )
  );
```

To settle an affected session after taking a full backup:

1. Inspect the session row and its linked runs, approvals, and inbox events to
   confirm why ownership or tenant drifted and verify that all runs, approvals,
   and inbox events for that `session_id` belong to one rightful owner
   (`<verified_owner_principal_kind>`, `<verified_owner_subject>`). If a run row
   itself carries the wrong owner or tenant, or if rows belong to two different
   principals, there is no documented SQL settlement step: do not overwrite
   ownership in place; review the audit trail and affected records before
   deciding how to settle the session.
2. When only the session row's owner (`owner_principal_kind` or
   `owner_subject`) drifted from the single verified owner recorded on its
   runs, approvals, and inbox events — and its `tenant_id` already agrees —
   restore the session owner with this idempotent statement (supported on
   SQLite and PostgreSQL). This statement **cannot repair a drifted session
   `tenant_id`** because tenant scope also governs `scope_key` and scope-bound
   policy rows; investigate tenant mismatches without overwriting them in place:

```sql
UPDATE graphql_orm_ai_sessions
SET owner_principal_kind = '<verified_owner_principal_kind>',
    owner_subject = '<verified_owner_subject>',
    row_version = row_version + 1
WHERE id = '<session_id>'
  AND state IN ('active', 'archived', 'deleting')
  AND (owner_principal_kind <> '<verified_owner_principal_kind>'
    OR owner_subject <> '<verified_owner_subject>');
```

3. Run ordinary wait reconciliation (`OrmAiApprovalWaitReconciliationService::reconcile_waits`)
   followed by session retention (`OrmAiSessionRetentionService::prune_session_content`).
   Once ownership agrees, any open wait on a deleting session closes and
   retention purges the session to `deleted`.

## Privileged uncertain-effect recovery contract

A future privileged recovery service may perform only one of these bounded
actions:

1. attach authoritative provider usage and settle the exact uncertain
   reservation while leaving the run closed;
2. record authoritative proof that transport never began and release the exact
   unused reservation while terminally closing the attempt; or
3. record a host-owned application-effect reference and retain the run,
   approval, tool, and budget facts for manual/domain reconciliation.

It must never synthesize assistant output, reconstruct a tool result, mark an
application mutation successful, requeue a consequential effect, reuse an
approval, or clear a provider/object reference. A host policy must authorize
the exact recovery action under a freshly rehydrated operator with recent MFA.
The request must bind the run, source attempt, generation, reservation,
provider/profile/model or tool/approval identity, expected row versions,
evidence kind, safe external evidence reference, and intended terminal
classification.

One generated-ORM state-machine transaction must revalidate the complete
durable graph, settle any authoritative budget/usage exactly once, append a
redacted immutable audit and recovery epoch, and leave no live lease. Exact
replay may return the already recorded decision; conflicting evidence remains
closed. A generic free-form “operator override” is permanently unsupported.

This service is not implemented yet. The existing provider-neutral budget
reconciler deliberately requires a current running fence, while the specialized
background terminal transaction owns only exact OpenAI response evidence.
Generalizing that arithmetic and recovery evidence is downstream work and does
not require an ORM/auth change.

## Retention truth

The current retention service distinguishes:

- logical session deletion;
- protected payload tombstoning;
- exact local/provider object deletion;
- append-only checkpoint maintenance;
- retained redacted security/accounting facts; and
- blocked dependencies.

It never reports complete erasure merely because a row became invisible.
Accepted proposals without a recorded applied outcome, nonterminal or
recovery-required runs, active/uncertain tool authority, unconsumed approvals,
ambiguous artifacts, current coordinator checkpoints, and over-bound histories
remain blockers. Append-only usage, pricing, audit, egress, attempts, and
attempt outcomes are retained. The complete details and bounded transaction
order are in [session retention](session-retention.md).

No further retention mutation is admitted while applied restore remains
unavailable: changing what a backup can no longer recover would make the
restore claim weaker, not more complete.

## Backup and applied restore boundary

`AiSchemaModule` exposes all private entity metadata, backup descriptors, the
module fingerprint, and ordered preflight/reconcile/validate/readiness hook
declarations.

### Schema-module backup identity and pre-import refusal

Hosts taking portable backups should record the AI schema module identity
(`AiBackupSchemaModuleIdentity::current_metadata_entry()` under
`AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY`) in sealed backup metadata (preferring
`graphql-orm-backup`'s `BackupSnapshotConfig::with_metadata_entry` so wiring
does not depend on adapter forwarding) and enforce
`AiBackupRestorePreflight::for_current_module()` before importing any rows
(preferring `RestoreSnapshotConfig::with_metadata_validator` with a
`RestoreMetadataValidator` bridge, or calling `guard_import` /
`restore_backup_rows` with authenticated manifest metadata from the same
snapshot as the rows):

```rust,ignore
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use graphql_orm_ai::{
    AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY, AiBackupRestorePreflight,
    AiBackupRestorePreflightDecision, AiBackupSchemaModuleIdentity,
    OrmAiRestoreFactCollector, OrmAiRuntimeRecoveryService,
};
use graphql_orm_backup::{
    BackupError, RestoreMetadataValidator, RestoreSnapshotConfig,
    restore_snapshot_with_config,
};

struct AiModuleRestoreValidator {
    preflight: AiBackupRestorePreflight,
    last_decision: Mutex<Option<AiBackupRestorePreflightDecision>>,
}

impl AiModuleRestoreValidator {
    fn new(preflight: AiBackupRestorePreflight) -> Self {
        Self {
            preflight,
            last_decision: Mutex::new(None),
        }
    }

    fn take_decision(&self) -> Option<AiBackupRestorePreflightDecision> {
        self.last_decision.lock().expect("decision lock").take()
    }
}

impl RestoreMetadataValidator for AiModuleRestoreValidator {
    fn validate_restore_metadata(
        &self,
        metadata: &BTreeMap<String, String>,
    ) -> Result<(), BackupError> {
        match self.preflight.check_metadata(metadata) {
            Ok(decision) => {
                *self.last_decision.lock().expect("decision lock") = Some(decision);
                Ok(())
            }
            Err(err) => Err(BackupError::restore_metadata_rejected_with_source(
                AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY,
                err.to_string(),
                err,
            )),
        }
    }
}

// After restore_snapshot_with_config succeeds, pass the validated backup
// fingerprint from `decision` into `reconcile_restore` so any
// `OlderModule` or `SameVersionFingerprintMismatch` surfaces
// `AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH` to the operator:
let validator = Arc::new(AiModuleRestoreValidator::new(
    AiBackupRestorePreflight::for_current_module()?,
));
restore_snapshot_with_config(
    &repository,
    &adapter,
    snapshot_id,
    context,
    &RestoreSnapshotConfig::new()
        .with_metadata_validator(Arc::clone(&validator) as Arc<dyn RestoreMetadataValidator>),
)
.await?;
let decision = validator
    .take_decision()
    .expect("validator ran before restore_full");
let snapshot_fingerprint = match decision.snapshot_module_fingerprint() {
    Some(recorded) => recorded.to_owned(),
    // `LegacyWithoutIdentity`: pass any out-of-band recorded module fingerprint
    // for that legacy archive, or fall back to the running fingerprint when
    // none existed (reconcile_restore still requires explicit operator review
    // and `acknowledge_reviewed_restore`).
    None => AiBackupSchemaModuleIdentity::current()?.fingerprint,
};
let applied = recovery
    .reconcile_restore(&collector, snapshot_fingerprint, Some("operator".to_owned()))
    .await?;
```

Always retain the `AiBackupRestorePreflightDecision` returned by
`check_metadata` and feed `decision.snapshot_module_fingerprint()` into
`OrmAiRuntimeRecoveryService::reconcile_restore` rather than substituting the
running build's fingerprint; otherwise `OlderModule` and
`SameVersionFingerprintMismatch` restores will not display
`AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH` during operator review. For
`LegacyWithoutIdentity` backups (which predate manifest identity recording),
supply any out-of-band recorded fingerprint if available or fall back to
`AiBackupSchemaModuleIdentity::current()?.fingerprint` under the existing
post-restore review flow.

Custom `GraphqlOrmBackupAdapter` wrappers must explicitly forward
`backup_metadata` and `validate_restore_metadata`. Because `restore_objects`
does not run manifest metadata validators, run or dry-run
`restore_snapshot_with_config` before restoring object blobs.

**Important rollout step for incremental chains:** `graphql-orm-backup`
requires incremental snapshots to carry the exact same manifest metadata as
their parent snapshot. Turning on identity recording for an existing backup
chain makes the next `create_incremental_backup*` fail with
`BackupError::InvalidManifestChain` until a new full backup is taken. Take a
new full backup immediately after enabling identity recording.

Preflight decisions and recovery procedures:

- **Same module version and fingerprint (`ExactMatch`):** row import proceeds
  normally, followed by `reconcile_restore` and `acknowledge_reviewed_restore`.
- **Same module version, different fingerprint
  (`SameVersionFingerprintMismatch`):** row import proceeds on a compatible
  physical schema and routes through the existing reviewed-mismatch path
  (`reconcile_restore` reports fatal `AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH`,
  and the operator either restores with the exact build that produced the
  backup or explicitly confirms compatibility via
  `acknowledge_reviewed_restore`). A pinned golden fingerprint test guards
  against shipping a changed fingerprint under an unchanged
  `AI_SCHEMA_MODULE_VERSION`.
- **Older module version (`OlderModule`):** row import proceeds on a compatible
  physical schema and keeps the existing reviewed-mismatch path
  (`reconcile_restore` reports `AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH`, and
  `acknowledge_reviewed_restore` records operator review).
- **No recorded identity (`LegacyWithoutIdentity` vs `MissingModuleIdentity`):**
  backups taken before identity recording have no entry under
  `AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY`. By default (`require_identity(false)`),
  preflight returns `LegacyWithoutIdentity` and continues through the existing
  post-restore reconciliation path. Once all writers record identity metadata
  and all pre-identity backups have aged out, opt in to
  `AiBackupRestorePreflight::for_current_module()?.require_identity(true)` so
  backups missing an identity are refused before import with
  `AiBackupRestorePreflightError::MissingModuleIdentity` (zero rows written).
  To restore a legitimate historical pre-identity archive after strict mode is
  enabled, restore it explicitly with `require_identity(false)` and complete
  full reviewed reconciliation.
- **Newer module version (`NewerSchemaModule`):** refused with a typed error
  before any import, transaction, or partial write; target tables remain
  untouched.
- **Malformed or oversized metadata (`MalformedModuleIdentity`):** metadata
  from a backup file is treated as untrusted input, parsed within
  `MAX_AI_BACKUP_SCHEMA_MODULE_IDENTITY_BYTES` (512 bytes), and refused
  fail-closed before any import. Verify manifest authenticity and obtain an
  untampered snapshot before retrying.

To downgrade a deployment to an older `graphql-orm-ai` build, never restore a
newer-module backup onto the older build and never roll back a database in
place. Note also that older `graphql-orm-backup` releases (before 0.42.0)
reject manifests containing `"metadata"` (`unknown field \`metadata\``) and
cannot read snapshots recorded with identity metadata. Provision a fresh empty staging database at the older build's physical
schema, restore a backup taken by that older (or earlier compatible) module
version, and run `reconcile_restore` and `acknowledge_reviewed_restore` before
cutover. If only a newer-module backup is available, upgrade the target build
to at least that schema module version before restoring.

`AiRestoreReconciler` already produces a side-effect-free plan:

- terminal runs stay terminal;
- safe pre-effect or exact adopted-batch states may receive a new attempt;
- waits and uncertain effects become `RecoveryRequired`;
- provider continuations/files require re-verification;
- pending approval/consent counts remain explicit; and
- invalid encryption, attachment, usage, budget, pricing, skill, rule,
  checkpoint, webhook, background, provider-session, UI-intent, retention, or stream facts keep
  readiness closed.

The collector foundation is now implemented. `OrmAiRestoreFactCollector` uses
generated ORM queries in one bounded serializable transaction to derive
conservative run classifications and approval/egress-consent revalidation
candidates. With `AiRestorePolicyAuditLimits`, it also revalidates complete
budget-policy and immutable pricing-catalog graphs against host-attested
deployment ceilings and exact pricing creation-audit linkage. Those inputs do
not prove equivalence to the live service configuration; the future applied
validator must bind that configuration epoch. With
`AiRestoreAttachmentMetadataAuditLimits`, the same transaction can also prove
the bounded stable attachment/artifact lifecycle, exact session/message owner
graph, provider tuple shape, and unique safe local-object references. Live
upload/cleanup states and backup-redacted transient/provider references remain
invalid until explicitly repaired. The restore target and every writer must
remain closed throughout that transaction. The collector requests pages of
at most 128 rows using its own pagination view, so host GraphQL page caps
cannot silently truncate an audit. Attachment parent reads batch up to 128
distinct IDs per entity type. The configured row ceilings still apply, and a
64 MiB aggregate budget counts each retained row's inline representation and
serialized size. The collector checks database payload lengths before loading
rows in the same transaction. A page with row callbacks or in-memory
predicates checks all candidates through the scan ceiling and its look-ahead
row, or until exhaustion. This may include candidates beyond the returned
page. If the range exceeds the budget, no payload for that page is decoded
and its per-row and per-field checks have not run. Exceeding the budget
fails the whole collection with `PersistenceFailed`. It returns opaque
`AiCollectedRestoreFacts` with a deterministic digest and an explicit status
for every required audit. Reaching a limit returns no partial evidence or
candidate actions for that category; observing an invalid row/graph, missing
deployment inputs, or an audit not yet implemented produces a fatal collected
plan; a caller-supplied zero is not substituted.

Provider-session cursors have a deliberately closed portable-restore rule.
Their protected field is backup-redacted, and the required
`ProviderSessionBindings` audit is complete only when the bounded database
query proves that no binding row exists. Any active, claimed, cleanup,
quarantined, or otherwise retained binding is invalid for portable restore and
keeps readiness closed. A redaction marker, cursor loss, or provider expiry is
not provider-absence proof. Hosts must drain retained sessions through the
exact deletion service before a portable backup intended for ready restore;
raw restore never resumes an external provider thread.

Encryption and object recovery deliberately remain separate. A current
content-protection policy row cannot prove historic application-encrypted
envelopes are openable: the future key audit must scan every protected envelope
header and bind a prevalidated set of current and historic deployment keys.
Likewise, `AttachmentMetadataGraph::Complete` cannot prove restored object
bytes. `AttachmentObjectBytes` remains a separate fatal audit until a verified
backup manifest is bound to the database evidence and every target BlobStore
object is streamed and rechecked for its exact key, byte count, and SHA-256.
Optional object metadata and a successful restore-sink call are insufficient.

## Recovery epochs and enforced closure

`OrmAiRuntimeRecoveryService` owns the recovery epoch ledger in
`graphql_orm_ai_runtime_recovery`. The row with the highest `epoch_sequence`
is the current epoch. It is live only when its state is `live`, its start gate
flag is set, and its `recorded_locally_at` marker is present. The marker is
set on every row this deployment records and is excluded from portable
backups, so every row restored from a portable backup is neither live nor an
acknowledgeable restore closure. An empty ledger is not live either.

The ledger is enforced in three places:

- `AiRuntimeStartGate::open` accepts only an `AiRuntimeReadinessProof`.
  `OrmAiRuntimeRecoveryService::readiness_proof` mints it from a live current
  epoch for the compiled module fingerprint. A host-built
  `AiRuntimeReadinessReport` cannot open the gate.
- Run claims, approved-wait claims, expired-lease recovery, OpenAI background
  expiry, and the subscription-wait, OpenAI background and session-title claim
  paths read the current epoch inside their own state-machine transactions and
  refuse with `RuntimeNotReady` when it is not live. A granted run lease
  records the epoch in `recovery_epoch_id`. Every lease-fenced write, approval
  consumption included, requires that epoch to be the store's current live
  epoch inside its transaction. The budget reservation, the last durable fence
  before provider transport, requires the run's epoch to be live, and the
  egress decision audit refuses while the store's epoch is not live.
- Gate-guarded tool, provider and OpenAI background services require the
  lease's epoch, or for a background reconciliation claim the store's live
  epoch, to equal `AiRuntimeStartGate::epoch_id`. A gate opened with a proof
  from another store cannot drive this store's work.

`readiness_proof` behaves as follows:

| Current epoch | Outcome |
|---|---|
| Live, same module fingerprint | Proof for that epoch; nothing is written |
| Live, earlier module fingerprint | Live successor epoch; no repairs |
| None, and no runs, approvals or egress consents (a new store) | First live epoch |
| None, over existing runs, approvals or consents | `RuntimeNotReady`; the operator chooses in-place upgrade or restore |
| Not live (restored, or a restore closure awaiting acknowledgement) | `RuntimeNotReady` |

An empty ledger over existing state is either a deployment upgraded in place
from 0.127.0 or earlier, or a backup taken before the deployment ever recorded
an epoch, including a 0.127-era backup or a snapshot whose ledger was
stripped. The crate cannot tell them apart, so the operator chooses:

- **Upgraded in place:** call `acknowledge_in_place_upgrade` once. It
  succeeds only while the ledger is empty, records the first live epoch with
  the operator subject and reason plus an
  `ai.runtime.in_place_upgrade_acknowledged` audit event, and expires leases
  granted before epochs existed so their workers re-claim through ordinary
  lease recovery. Runs, approvals and egress consents are otherwise left as
  they are. A repeat call is refused with `Conflict`.
- **Restored from a backup:** use reconcile + acknowledge instead, as below.

Choosing the in-place path for a restored store re-opens consumed approvals,
because approval consumptions, consent revocations and run progress made
after the backup were rolled back with it.

These properties are deliberate:

- A module upgrade records a live successor epoch. Leases granted under the
  previous epoch stop validating, so in-flight runs fail their next fenced
  write and are reclassified by ordinary lease recovery once they expire.
- The current epoch is the row with the highest `epoch_sequence`. Recorded
  epochs start at 1 and the column is uniquely indexed. A current row with a
  sequence below 1 (including the column default 0) or at `i64::MAX` is never
  treated as live or as an acknowledgeable restore closure, so it never
  yields a readiness proof and the store stays closed. No epoch is ever
  recorded at such a position: the last recordable position is
  `i64::MAX - 1`, and a module upgrade, restore closure or acknowledgement
  that would need a successor beyond it fails with `PersistenceFailed` and
  changes nothing.
- A new store opens on its own only if `readiness_proof` runs before its
  first run, approval or egress consent is created. Open the gate at host
  startup, before serving any AI request; a store that already holds work
  needs an operator decision instead.
- The empty-ledger check (`holds_prior_ai_state`) counts only runs,
  approvals and egress consents. Other AI rows, such as sessions, messages,
  policies or attachments, do not make an empty-ledger store refuse.
- After a successor epoch, settling a completed or cancelled run's provider
  session fails, because the run row still names the epoch its lease was
  granted under. Let in-flight runs finish and settle before upgrading the
  module.

## Reopening after a restore

After any restore, stop every worker and writer, then:

1. **Reconcile.** `reconcile_restore` collects facts from its own database
   with the supplied collector's audit configuration, builds the collected
   plan, and in one generated-ORM state-machine transaction:
   - expires every pending, approved and resume-claimed approval, with an
     `ai.approval.expired` audit event;
   - revokes every unrevoked egress consent, with an
     `ai.egress_consent.revoked` audit event;
   - moves every non-terminal run, queued and unstarted runs included, to
     `RecoveryRequired` with its attempt and lease cleared, its lease
     generation incremented, and its terminal run event appended. Nothing is
     requeued, so work that ran after the backup is not repeated
     automatically;
   - moves every open provider background submission (`prepared`,
     `waiting_provider` or `reconciling`) to `recovery_required`, with the same
     error code as the runs and an
     `ai.provider_background_submission.recovery_required` audit event. A
     submission is bound to the attempt and lease generation that the previous
     step changed, so it could never be claimed or expired again. The provider
     response is not retrieved, and the budget reservation stays uncertain. At
     most `maximum_runs` submissions may be open. That includes every
     submission that a worker left `prepared` because it stopped before it sent
     the request. `with_limits` raises the limit (10,000 by default, at most
     1,000,000);
   - verifies that no reusable approval, unrevoked consent or held lease
     remains; and
   - records a `restore_closed` epoch with the facts and plan digests and
     redacted closure counts. It is never live.

   Releases before AI 0.407.0 left those submissions open. After such a
   restore, each one is audited at most twice as
   `postpone_provider_background_reconciliation`, once by a claim and once by
   expiry, and stays open. Cancel its run, which the owner of an active or
   archived session can do, or stop the workers and repeat this procedure: it
   closes these submissions too, but also every run that is open by then.

   A repeat call that finds nothing to change returns the existing closure
   epoch instead of recording another. Exceeding a bound aborts the
   transaction and changes nothing. Closure never calls a provider or
   application tool.
2. **Review** the plan, including fatal issues for the audits listed below,
   and the runs moved to `RecoveryRequired`.
3. **Acknowledge.** `acknowledge_reviewed_restore` takes the closure epoch,
   the operator subject and a reason. It succeeds only when that epoch is the
   store's current epoch and was recorded by `reconcile_restore` on this
   deployment, so a closure row restored from a backup is refused. It
   re-checks that no reusable approval or held lease exists, records the
   subject and reason in the ledger with an `ai.runtime.restore_acknowledged`
   audit event, and records a new live epoch. `readiness_proof` then works
   again.
4. **Retry deliberately.** Closed runs stay `RecoveryRequired`; retry them
   through the run-disposition service only after deciding that repeating
   them is safe.

A file-level or physical database restore carries the `recorded_locally_at`
marker with the rows, so the ledger alone cannot detect it. Run the same steps
after any such restore, before starting a worker. Use the same steps for a
store restored from a pre-epoch backup; never `acknowledge_in_place_upgrade`.

### Detecting a file-level restore with a host-held anchor

`OrmAiRuntimeRecoveryService::with_epoch_anchor` makes a file-level restore
start closed without relying on that operator step. The host supplies an
`AiRuntimeEpochAnchorStore`: storage for one small value, kept outside the
database and outside anything restored together with it. A file on a volume
the database backup does not include, a secret or configuration store entry,
or a row in a different database are all suitable. The value is two random
identifiers and is not a secret.

Every successful `readiness_proof` writes a new random generation to the
store's live epoch and to the anchor. A copied SQLite file or a PostgreSQL
base backup carries the generation it had when it was taken. Once the
deployment has opened again, the anchor has moved on, and `readiness_proof`
on the restored image returns `RuntimeNotReady`: the start gate stays closed
and nothing in the store changes. The operator then runs the reconcile,
review and acknowledge steps above; the acknowledgement records a new live
epoch and re-establishes the anchor.

An ordinary restart keeps its live epoch, so leases stay valid; only the
generation rotates. The new generation is staged in the anchor before the
transaction and committed to it afterwards, so a crash or a failed anchor
write between the two does not close the store.

The anchor also refuses, with the same `RuntimeNotReady`:

- an anchored store when the anchor is empty or lost;
- an empty ledger while the anchor holds a generation, because the host
  opened some other store with it.

The first open after the anchor is enabled adopts a live epoch that was never
anchored.

Operate it with these rules:

- **One anchor per store, shared by every instance.** Every service that
  mints proofs or acknowledges restores for a store must use the same anchor
  storage. A per-instance anchor makes each instance's rotation look like a
  restore to the others. Two instances opening at the same moment are
  serialized by the host store's `lock_rotation` lease, held through the
  database commit and finalization. It must work across processes, not just
  service clones. `compare_exchange` must atomically compare the entire value
  (including absence and pending generation) and durably write only on a match.
  A lost CAS returns `Conflict` without overwriting the winning anchor.
- **What it does not detect.** A restore of an image taken since the last
  rotation is not detected, because nothing outside the database has changed
  in that window. Call `readiness_proof` on a timer to bound the window; each
  call rotates. A service built without the anchor ignores it, so remove the
  unanchored path once the anchor is enabled.
- **Losing the anchor closes the runtime.** Recover with reconcile and
  acknowledge, as after a restore.

No schema change is involved: the generation lives in the live epoch's
existing redacted `action_counts` value.

## Remaining restore work

The collector reports the encryption-key, attachment object-byte,
usage/counter, rule, skill, checkpoint, provider, UI-intent, retention, and
stream audits as not implemented, so every collected plan is fatal. The
acknowledgement is the operator's explicit acceptance of those unaudited
categories. Still missing are:

1. a manifest-verified backup and exact referenced-object restore through
   `graphql-orm-backup` into a test-owned empty target;
2. the remaining collectors listed above;
3. a complete post-apply validator beyond runtime closure; and
4. an owned disposable PostgreSQL round trip of the full chain.

`graphql-orm-backup` 0.7.1, ORM 0.22.0, and storage 0.6.1 resolve through one
workspace and one database/metadata/storage type universe. AI schema module
0.58.0 also includes finalized local attachment and artifact object keys in
the confidential database export while continuing to redact quarantine,
upload-token, provider, credential, and secret references. Consumer owners
must still rehearse their composed schema and object store separately.

The `graphql-orm-*` packages already share this workspace. Continue restore
work on the integration branch, keep temporary coordination only in ignored
root `.handoff/`, and run the complete dependency and backend matrix for every
cross-package change.
