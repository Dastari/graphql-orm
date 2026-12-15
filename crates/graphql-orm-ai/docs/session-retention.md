---
title: "Bounded Session Retention"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-15
review_by: 2027-02-01
supersedes: []
---

# Bounded Session Retention

The cross-lifecycle status, privileged recovery boundary, and applied-restore
gate are summarized in
[recovery, retention, backup, and restore](recovery-and-restore.md).

`OrmAiSessionRetentionService` is a trusted, host-scheduled maintenance service
for narrowly defined classes of protected chat data:

- expired provisional `provider_live_delta` and `provider_activity` session events;
- age-expired protected tool arguments/results and approval resource
  bindings/action previews for exact terminal calls under the current
  `raw_payload_retention_seconds` policy;
- age-expired orphaned protected coordinator checkpoints for terminal runs
  after exact attempt/outcome, budget, current-pointer, and final-output or
  tombstoned-tool dependency proof;
- expired preview/block content from finalized messages whose producing run is
  terminal and which have no linked attachment;
- after a deleting-session cutoff, every bounded protected session event;
- after that cutoff, bounded protected principal-inbox payload tombstones tied
  to the session while preserving stream sequence, before any message content;
- after that cutoff, protected context-summary checkpoints;
- after context summaries are exhausted, terminal proposal and optional
  proposal-item protected content under whole-session lookahead bounds;
- after proposal payloads are exhausted, protected arguments/results and
  approval resource bindings/action previews for a completely bounded,
  terminal, exactly linked run/tool/approval graph;
- after tool and approval payloads are exhausted, attachment artifacts and
  then their parent attachments coordinated through separately verified exact-
  reference local/provider cleanup, followed by their ordinary metadata rows;
- after attachments are exhausted, the same safely detachable terminal message
  content even when ordinary message retention is disabled; and
- after all those protected sources are exhausted, immutable coordinator
  checkpoints belonging to a bounded, entirely terminal run set; and
- after every checkpoint page is gone, the user-authored title and `deleting`
  lifecycle state under one final complete proof, but only after every durable
  provider-session binding has been invalidated, authoritatively deleted, and
  removed.

It does not expose a GraphQL mutation and does not issue SQL. All reads, CAS
updates, deletes, audit appends, keyset cursors, and transactions use generated
`graphql-orm` entity APIs. Database-specific syntax and migrations remain the
responsibility of `graphql-orm`.

## Scheduling

Construct the service with a dedicated AI ORM database handle, a trusted
`agql-auth::Clock`, and validated `AiSessionRetentionLimits`.

**Database handle requirement:** give the retention worker a dedicated database
handle with **no ORM row policy registered** and a database role for which
PostgreSQL row-level security is **inactive on every AI table**
(`recovery_filtering_excluded` is true). Retention proves whole-session
exhaustion before clearing checkpoint pointers, deleting append-only
checkpoints, or finalizing a deleted session shell, and it cannot distinguish a
row that is absent from one that a row policy or row-level security hides. When
filtering cannot be excluded—even if the active policy hides nothing—retention:

- skips proposal payload purges (`proposal_payload_purges_blocked`), attachment
  and artifact cleanup (`attachment_cleanups_blocked`), terminal subscription
  waiter deletion (`tool_payload_purges_blocked`), checkpoint-pointer clearing,
  append-only checkpoint deletion (`run_checkpoint_purges_blocked`), and
  deleted-session finalization for deleting sessions past the cutoff;
- blocks age-based message purging on active, archived, and pre-cutoff deleting
  sessions when `message_retention_seconds` is enabled, leaving every message,
  message block, covering context checkpoint, and provider-session binding
  untouched, and increments `messages_blocked` only for eligible expired or
  unfinalized messages (not for sessions with no messages or only fresh
  messages);
- blocks expired run-checkpoint purges on active or archived sessions only when
  the session actually has expired checkpoint candidates, a parked approval
  wait, a hidden current checkpoint, or a scan overflow
  (`raw_checkpoint_purges_blocked`);
- may still fail individual sessions (`sessions_failed`) when a hidden linked
  row causes a validation failure (for example a hidden `AiMessageBlockRecord`
  or `AiRunRecord`), report `sessions_not_ready` when `AiRetentionPolicyRecord`
  cannot be read, or fail the pass with `Forbidden` when an ORM row policy
  hides an `AiSessionRecord`; and
- emits one pass-level `WARN` naming `orm_row_policy` or
  `database_row_security` whenever filtering cannot be excluded (including on a
  `Forbidden` pass failure) so operators know which handle or database role to
  change.

### Deleting-session phases and row-filtering dependencies

While row filtering cannot be excluded, a pass must not take any step of a
deleting session that a later unfiltered pass relies on to find remaining rows.
The deleting path executes in the following order:

| Phase | Step | Rows a later unfiltered pass relies on to find what is left | Behaviour when filtering cannot be excluded |
|---|---|---|---|
| 0 | Session candidate scan (`AiSessionRecord`) | `AiSessionRecord` (`state IN ('active', 'archived', 'deleting')`). | An ORM row policy hiding a session fails the pass with `Forbidden` (with a pass-level `WARN`); PostgreSQL RLS silently omits hidden sessions (with a pass-level `WARN`). |
| 1 | Provider-session cleanup (`AiProviderSessionBindingRecord`) | `AiProviderSessionBindingRecord` has its own `session_id` and no child rows. | Safe if hidden: unseen binding stays untouched and a later unfiltered pass finds it by `session_id` and waits for confirmed provider absence (`deleted`) before removing the row. |
| 2 | Stored provider-response release (`AiStoredProviderResponseRecord`) | `AiStoredProviderResponseRecord` has its own `session_id` and no child rows. | Safe if hidden: unseen rows stay `retained` until a later unfiltered pass releases them by `session_id`; external deletion runs in the stored-response worker. |
| 3 | Session events, inbox events, and context checkpoints (`AiSessionEventRecord`, `AiInboxEventRecord`, `AiContextCheckpointRecord`) | Each table carries its own `session_id` and has no child rows discovered through it. | Safe if hidden: unseen rows remain in place and are found by `session_id` on the next unfiltered pass. |
| 4 | Proposals and proposal items (`AiProposalRecord`, `AiProposalItemRecord`) | `AiProposalItemRecord` links only by `proposal_id` (no `session_id`); a later pass discovers items through `AiProposalRecord`. | Skipped whenever any proposal is visible (`proposal_payload_purges_blocked`); never marks `payload_purged_at` under filtering. A hidden `AiProposalRecord` keeps its `session_id` for the next unfiltered pass. On an unfiltered handle, any proposal already marked purged by an earlier version while items still hold protected fields has its items scrubbed. |
| 5a | Tool calls, steps, approvals, and native approval candidates (`AiRunRecord`, `AiToolCallRecord`, `AiRunStepRecord`, `AiApprovalRecord`, `AiNativeApprovalCandidateRecord`) | Tool calls, steps, and candidates are found through `AiRunRecord.id` (`run_id`); approvals carry `session_id` and link `tool_call_id` / `approval_id`; native candidates share `AiToolCallRecord.id`. | Waits (`tool_payload_purges_blocked`) without mutating open rows or purging calls whenever any linked step, approval, or candidate is missing. A hidden `AiRunRecord` stays untouched so the next unfiltered pass discovers its tool calls, steps, and candidates. |
| 5b | Terminal subscription waiters and adoptions (`AiSubscriptionWaiterRecord`, `AiSubscriptionWaitAdoptionRecord`) | `AiSubscriptionWaitAdoptionRecord` links by `waiter_id` and `run_id` (no `session_id`); normal waiter cleanup finds adoptions through `AiSubscriptionWaiterRecord`. | Skipped whenever any waiter is visible (`tool_payload_purges_blocked`); never deletes a waiter while an adoption may be hidden. A hidden `AiSubscriptionWaiterRecord` keeps its `session_id` for the next unfiltered pass. On an unfiltered handle, any orphaned adoption whose waiter was already removed by an earlier pass is discovered by `run_id`, settled if open, and deleted once its run is closed and tool call is purged. |
| 6 | Attachments and attachment artifacts (`AiAttachmentRecord`, `AiAttachmentArtifactRecord`) | `AiAttachmentArtifactRecord` links **only** by `attachment_id` (no `session_id`). Deleting `AiAttachmentRecord` while an artifact is hidden orphans the artifact permanently from per-session queries. | Skipped whenever any attachment is visible (`attachment_cleanups_blocked`); never requests attachment cleanup or deletes attachment/artifact rows under filtering. A hidden `AiAttachmentRecord` keeps its `session_id` for the next unfiltered pass. |
| 7 | Messages and message blocks (`AiMessageRecord`, `AiMessageBlockRecord`, plus `AiRunRecord`, `AiAttachmentRecord`, `AiContextCheckpointRecord`, `AiProviderSessionBindingRecord`) | `AiMessageBlockRecord` links by `message_id` (no `session_id`); `AiMessageRecord.block_count` checks the exact block set and `AiRunRecord` checks run closure. | A hidden `AiMessageBlockRecord` or `AiRunRecord` fails the session (`sessions_failed`, with pass-level `WARN`) without purging the message or deleting blocks. A hidden `AiMessageRecord`, `AiAttachmentRecord`, `AiContextCheckpointRecord`, or `AiProviderSessionBindingRecord` keeps its `session_id` for the next unfiltered pass, and finalization verifies all of them are exhausted. |
| 8 | Clear run checkpoint pointers (`AiRunRecord.latest_checkpoint_id`) | `AiRunRecord` (`session_id`) -> `AiRunCheckpointRecord` (`run_id`). | Skipped while filtering cannot be excluded; raises `run_checkpoint_purges_blocked` only when the pass reaches this phase (if an earlier phase such as 4, 5, or 6 blocked first, the pass stops there and does not increment `run_checkpoint_purges_blocked`). |
| 9 | Purge append-only run checkpoints (`AiRunCheckpointRecord`) | `AiRunRecord` (`session_id`) -> `AiRunCheckpointRecord` (`run_id`) and `AiRunAttemptRecord`. | Skipped while filtering cannot be excluded; raises `run_checkpoint_purges_blocked` only when the pass reaches this phase (not when an earlier phase blocked first). |
| 10 | Finalize deleted session (`AiSessionRecord`, title/triage/visit metadata) | Once `AiSessionRecord.state` becomes `"deleted"`, the candidate scan stops visiting the session. | Always skipped while filtering cannot be excluded (with `run_checkpoint_purges_blocked` raised only if no earlier phase already blocked first); never deletes metadata or transitions to `"deleted"` until an unfiltered pass proves all dependencies exhausted. |

### Repairing sessions damaged by earlier filtered passes

**Automatic repair covers sessions still in `deleting` and leftover context
checkpoints on active, archived, or pre-cutoff deleting sessions.** The
retention candidate scan visits only `active`, `archived`, and `deleting`
sessions; once a session was finalized to `deleted` by an earlier version on a
filtered handle, subsequent unfiltered retention passes will not visit or repair
it.

When retention moves to a dedicated unfiltered handle:

- **Context checkpoints covering already-purged messages (active, archived, or
  pre-cutoff deleting sessions):** an earlier filtered pass could purge a
  message while a covering `AiContextCheckpointRecord` was hidden. On an
  unfiltered handle, retention finds the earliest already-purged message in the
  session (`content_purged_at IS NOT NULL`) and inspects context checkpoints in
  descending `through_sequence` order (`through_sequence DESC`, unique per session),
  stopping after a single bounded read when the highest checkpoint is already
  strictly below `earliest_purged.sequence`. When covering checkpoints exist,
  it deletes up to `maximum_context_checkpoints_per_session` rows with
  `through_sequence >= earliest_purged.sequence` per pass in constant-size
  pages (children before parents, draining across repeated passes if more
  covering checkpoints exist), reporting the removed rows in
  `context_checkpoints_invalidated` without touching `messages_blocked`.
  Checkpoints strictly before the earliest purged message remain intact, and
  this repair runs even if `message_retention_seconds` was later disabled.
  Provider-session bindings left `active` by an earlier filtered pass are not
  retired retrospectively because a binding created or rebound after an earlier
  message was purged also carries `through_message_sequence` past that message.
  Because every turn renews `idle_expires_at`, an in-use session keeps reusing
  the leftover provider thread until `absolute_expires_at` (or `provider_expires_at`,
  when set, if earlier), unless
  `message_retention_seconds` is enabled and a later unfiltered purge of an
  unpurged message at or below `through_message_sequence` retires the binding.
  Operators can wait for `absolute_expires_at`, archive the session (stopping
  further turns so `idle_expires_at` lapses), or delete the session (which
  moves the binding to `cleanup_required` directly).
- **Proposals marked purged with unpurged items (`deleting` sessions):** the
  unfiltered pass detects `AiProposalItemRecord` rows that still hold
  `protected_suggested_value`, `protected_rationale`, `source_references`, or
  `protected_review_value` on an already-purged terminal proposal, scrubs those
  items via CAS, and lets the deleting session finish.
- **Orphaned subscription wait adoptions (`deleting` sessions, waiter already
  deleted):** the unfiltered pass scans `AiSubscriptionWaitAdoptionRecord` by
  the deleting session's closed `run_id`s, settles any open orphaned adoption to
  `recovery_required`, deletes orphaned adoptions once their run is closed and
  tool call is purged, and lets the deleting session finalize.

#### Auditing leftovers of sessions already finalized to `deleted`

If retention ever ran on a filtered handle under an earlier release, run all 18
read-only queries below on a dedicated **unfiltered** database handle (no ORM
row policy, PostgreSQL RLS inactive on every AI table) to verify whether any
already-`deleted` session still has unpurged protected content, leftover
content/waiter rows, or unreleased provider-session bindings or stored provider
responses, and whether any attachment artifact was orphaned by parent deletion.
Every query avoids `protected_*` content columns and runs on both SQLite and
PostgreSQL (handle Queries 7–9 as sensitive per the note below).

1. **Proposals with unpurged content on `deleted` sessions:**

   ```sql
   SELECT p.id, p.session_id, p.run_id, p.state, p.payload_purged_at
   FROM graphql_orm_ai_proposals AS p
   JOIN graphql_orm_ai_sessions AS s ON s.id = p.session_id
   WHERE s.state = 'deleted'
     AND (
         p.payload_purged_at IS NULL
         OR p.protected_payload IS NOT NULL
         OR p.source_references IS NOT NULL
     )
   ORDER BY p.created_at ASC, p.id ASC;
   ```

2. **Proposal items with unpurged content on `deleted` sessions:**

   ```sql
   SELECT pi.id, pi.proposal_id, p.session_id, pi.item_index
   FROM graphql_orm_ai_proposal_items AS pi
   JOIN graphql_orm_ai_proposals AS p ON p.id = pi.proposal_id
   JOIN graphql_orm_ai_sessions AS s ON s.id = p.session_id
   WHERE s.state = 'deleted'
     AND (
         pi.protected_suggested_value IS NOT NULL
         OR pi.protected_rationale IS NOT NULL
         OR pi.source_references IS NOT NULL
         OR pi.protected_review_value IS NOT NULL
     )
   ORDER BY pi.proposal_id ASC, pi.item_index ASC, pi.id ASC;
   ```

3. **Tool calls with unpurged payloads on `deleted` sessions:**

   ```sql
   SELECT tc.id, tc.run_id, r.session_id, tc.state, tc.payload_purged_at
   FROM graphql_orm_ai_tool_calls AS tc
   JOIN graphql_orm_ai_runs AS r ON r.id = tc.run_id
   JOIN graphql_orm_ai_sessions AS s ON s.id = r.session_id
   WHERE s.state = 'deleted'
     AND (
         tc.payload_purged_at IS NULL
         OR tc.protected_arguments IS NOT NULL
         OR tc.protected_result IS NOT NULL
         OR tc.protected_result_source IS NOT NULL
     )
   ORDER BY tc.created_at ASC, tc.id ASC;
   ```

4. **Approvals with unpurged payloads on `deleted` sessions:**

   ```sql
   SELECT a.id, a.tool_call_id, a.session_id, a.state, a.payload_purged_at
   FROM graphql_orm_ai_approvals AS a
   JOIN graphql_orm_ai_sessions AS s ON s.id = a.session_id
   WHERE s.state = 'deleted'
     AND (
         a.payload_purged_at IS NULL
         OR a.protected_resource_bindings IS NOT NULL
         OR a.protected_action_preview IS NOT NULL
     )
   ORDER BY a.created_at ASC, a.id ASC;
   ```

5. **Native approval candidates with unpurged payloads on `deleted` sessions:**

   ```sql
   SELECT c.id, c.run_id, r.session_id, c.state, c.payload_purged_at
   FROM graphql_orm_ai_native_approval_candidates AS c
   JOIN graphql_orm_ai_runs AS r ON r.id = c.run_id
   JOIN graphql_orm_ai_sessions AS s ON s.id = r.session_id
   WHERE s.state = 'deleted'
     AND (
         c.payload_purged_at IS NULL
         OR c.protected_preparation IS NOT NULL
         OR c.protected_control_receipt IS NOT NULL
     )
   ORDER BY c.created_at ASC, c.id ASC;
   ```

6. **Subscription wait adoptions left on `deleted` sessions:**

   ```sql
   SELECT ad.id, ad.waiter_id, ad.run_id, r.session_id, ad.tool_call_id, ad.state
   FROM graphql_orm_ai_subscription_wait_adoptions AS ad
   JOIN graphql_orm_ai_runs AS r ON r.id = ad.run_id
   JOIN graphql_orm_ai_sessions AS s ON s.id = r.session_id
   WHERE s.state = 'deleted'
   ORDER BY ad.queued_at ASC, ad.id ASC;
   ```

> **Sensitivity note for Queries 7–9:** Queries 7–9 select
> `quarantine_blob_reference` and `provider_reference` alongside
> `blob_reference` because the operator needs them to confirm external storage
> and provider deletion. Portable backups redact `quarantine_blob_reference`
> and `provider_reference` (`#[backup(redact)]`), and `quarantine_blob_reference`
> is never exposed to clients or models. Treat the output of Queries 7–9 as
> sensitive, and copy only `session_id` and `id` into incident records.

7. **Attachments left on `deleted` sessions:**

   ```sql
   SELECT att.id, att.session_id, att.quarantine_state, att.processing_state,
          att.blob_reference, att.quarantine_blob_reference, att.deleted_at
   FROM graphql_orm_ai_attachments AS att
   JOIN graphql_orm_ai_sessions AS s ON s.id = att.session_id
   WHERE s.state = 'deleted'
   ORDER BY att.created_at ASC, att.id ASC;
   ```

8. **Attachment artifacts still linked to attachments on `deleted` sessions:**

   ```sql
   SELECT art.id, art.attachment_id, att.session_id, art.artifact_kind,
          art.cleanup_state, art.blob_reference, art.provider_kind,
          art.provider_profile_id, art.provider_reference, art.created_at
   FROM graphql_orm_ai_attachment_artifacts AS art
   JOIN graphql_orm_ai_attachments AS att ON att.id = art.attachment_id
   JOIN graphql_orm_ai_sessions AS s ON s.id = att.session_id
   WHERE s.state = 'deleted'
   ORDER BY art.created_at ASC, art.id ASC;
   ```

9. **Orphaned attachment artifacts whose parent attachment was already deleted:**
   (`graphql_orm_ai_attachment_artifacts` has no `session_id` or `scope_key`
   column in schema module `0.94.0`, so once an earlier filtered pass deleted
   the parent `AiAttachmentRecord`, no per-session query can attribute the
   artifact to a `deleting` or `deleted` session.)

   ```sql
   SELECT art.id,
          art.attachment_id,
          art.artifact_kind,
          art.cleanup_state,
          art.blob_reference,
          art.provider_kind,
          art.provider_profile_id,
          art.provider_reference,
          art.created_at
   FROM graphql_orm_ai_attachment_artifacts AS art
   WHERE NOT EXISTS (
       SELECT 1
       FROM graphql_orm_ai_attachments AS att
       WHERE att.id = art.attachment_id
   )
   ORDER BY art.created_at ASC, art.id ASC;
   ```

10. **Run checkpoints left on `deleted` sessions:**

    ```sql
    SELECT cp.id, cp.run_id, r.session_id, cp.checkpoint_kind, cp.created_at
    FROM graphql_orm_ai_run_checkpoints AS cp
    JOIN graphql_orm_ai_runs AS r ON r.id = cp.run_id
    JOIN graphql_orm_ai_sessions AS s ON s.id = r.session_id
    WHERE s.state = 'deleted'
    ORDER BY cp.created_at ASC, cp.id ASC;
    ```

11. **Context checkpoints left on `deleted` sessions:**

    ```sql
    SELECT cc.id, cc.session_id, cc.through_sequence, cc.created_at
    FROM graphql_orm_ai_context_checkpoints AS cc
    JOIN graphql_orm_ai_sessions AS s ON s.id = cc.session_id
    WHERE s.state = 'deleted'
    ORDER BY cc.created_at ASC, cc.id ASC;
    ```

12. **Messages with unpurged content on `deleted` sessions:**

    ```sql
    SELECT m.id, m.session_id, m.sequence, m.message_role, m.block_count,
           m.content_purged_at
    FROM graphql_orm_ai_messages AS m
    JOIN graphql_orm_ai_sessions AS s ON s.id = m.session_id
    WHERE s.state = 'deleted'
      AND (
          m.content_purged_at IS NULL
          OR m.protected_preview IS NOT NULL
          OR m.block_count <> 0
      )
    ORDER BY m.session_id ASC, m.sequence ASC, m.id ASC;
    ```

13. **Message blocks left on `deleted` sessions:**

    ```sql
    SELECT mb.id, mb.message_id, m.session_id, mb.block_index, mb.block_kind,
           mb.created_at
    FROM graphql_orm_ai_message_blocks AS mb
    JOIN graphql_orm_ai_messages AS m ON m.id = mb.message_id
    JOIN graphql_orm_ai_sessions AS s ON s.id = m.session_id
    WHERE s.state = 'deleted'
    ORDER BY m.session_id ASC, mb.message_id ASC, mb.block_index ASC, mb.id ASC;
    ```

14. **Session events left on `deleted` sessions** (every row holds a non-null
    `protected_payload`):

    ```sql
    SELECT se.id, se.session_id, se.sequence, se.event_type, se.created_at
    FROM graphql_orm_ai_session_events AS se
    JOIN graphql_orm_ai_sessions AS s ON s.id = se.session_id
    WHERE s.state = 'deleted'
    ORDER BY se.session_id ASC, se.sequence ASC, se.id ASC;
    ```

15. **Inbox events with unpurged payloads on `deleted` sessions:**

    ```sql
    SELECT ie.id, ie.session_id, ie.sequence, ie.event_type,
           ie.payload_purged_at, ie.created_at
    FROM graphql_orm_ai_inbox_events AS ie
    JOIN graphql_orm_ai_sessions AS s ON s.id = ie.session_id
    WHERE s.state = 'deleted'
      AND (
          ie.payload_purged_at IS NULL
          OR ie.protected_payload IS NOT NULL
      )
    ORDER BY ie.session_id ASC, ie.sequence ASC, ie.id ASC;
    ```

16. **Subscription waiters left on `deleted` sessions:**

    ```sql
    SELECT w.id, w.session_id, w.run_id, w.tool_call_id, w.state, w.updated_at
    FROM graphql_orm_ai_subscription_waiters AS w
    JOIN graphql_orm_ai_sessions AS s ON s.id = w.session_id
    WHERE s.state = 'deleted'
    ORDER BY w.updated_at ASC, w.id ASC;
    ```

17. **Provider-session bindings left on `deleted` sessions:**

    ```sql
    SELECT b.id, b.session_id, b.provider_kind, b.provider_profile_id,
           b.provider_model, b.state, b.provider_absence_observed_at,
           b.updated_at
    FROM graphql_orm_ai_provider_session_bindings AS b
    JOIN graphql_orm_ai_sessions AS s ON s.id = b.session_id
    WHERE s.state = 'deleted'
    ORDER BY b.updated_at ASC, b.id ASC;
    ```

18. **Stored provider responses not yet released on `deleted` sessions** (rows
    already released to `delete_required`, `cleanup_in_progress`,
    `cleanup_backoff`, or `cleanup_unconfirmed` are owned by the stored-response
    cleanup worker and are excluded):

    ```sql
    SELECT spr.id, spr.session_id, spr.provider_kind, spr.provider_profile_id,
           spr.provider_response_id, spr.cleanup_state, spr.created_at
    FROM graphql_orm_ai_stored_provider_responses AS spr
    JOIN graphql_orm_ai_sessions AS s ON s.id = spr.session_id
    WHERE s.state = 'deleted'
      AND spr.cleanup_state = 'retained'
    ORDER BY spr.created_at ASC, spr.id ASC;
    ```

#### What to do with the audit results

- **First, switch the retention worker to a dedicated unfiltered handle** so no
  additional sessions can finalize around hidden rows.
- **If all 18 queries return zero rows:** no already-`deleted` session has
  unpurged protected content, leftover content or waiter rows, or unreleased
  provider-session bindings or stored provider responses, and no orphaned
  attachment artifact exists.
- **If Query 9 returns orphaned attachment artifacts:** confirm external cleanup
  first—delete any non-null `blob_reference` from the attachment blob store and
  confirm absence, and delete any non-null `provider_reference` from the named
  `(provider_kind, provider_profile_id)` provider and confirm absence. Never
  delete the database row while external cleanup is unconfirmed. Only after
  every external object is confirmed absent, delete the orphaned row from
  `graphql_orm_ai_attachment_artifacts` by exact `id` on an unfiltered handle.
  Handle the query output as sensitive and record only `id` (and `attachment_id`)
  in incident records.
- **If Queries 7 or 8 return attachments or artifacts on an already-`deleted`
  session:** confirm deletion and absence of every non-null `blob_reference`,
  `quarantine_blob_reference`, and `provider_reference` in external storage and
  at the named provider first. Never delete attachment or artifact rows while
  any external object deletion is unconfirmed. Handle the query output as
  sensitive and record only `session_id` and `id` in incident records.
- **If Queries 17 or 18 return provider-session bindings or unreleased stored
  provider responses on already-`deleted` sessions:** each row must stay until
  the external provider thread or stored response is confirmed deleted/absent at
  the named `(provider_kind, provider_profile_id)` provider. **Never** delete a
  binding or stored-response row by hand before external deletion is confirmed.
  - For Query 17 (`graphql_orm_ai_provider_session_bindings`), the provider
    thread identifier is stored inside the encrypted `protected_cursor` (never
    selected by the audit query), so do not delete the database row by hand;
    record `session_id` and `id` in the incident record and escalate for an
    audited provider-session cleanup that confirms provider absence before
    removing the row.
  - For Query 18 (`graphql_orm_ai_stored_provider_responses` still in
    `cleanup_state = 'retained'`), do not delete the row by hand while the
    named `provider_response_id` may still exist at
    `(provider_kind, provider_profile_id)`. Record `session_id` and `id` in the
    incident record and escalate for audited release through the stored-response
    cleanup path (or confirm provider absence first before removing the row).
- **If Queries 1–6 or 10–16 return rows on already-`deleted` sessions:** do
  **not** attempt ad-hoc manual SQL repair on these rows.
  - `graphql_orm_ai_run_checkpoints` is protected by append-only database
    triggers (`graphql_orm_ai.run_checkpoint.retention_purge`); ordinary SQL
    `DELETE` statements are rejected, and dropping or bypassing those triggers
    by hand breaks the append-only integrity guarantee and audit trail.
  - Flipping `graphql_orm_ai_sessions.state` back from `'deleted'` to
    `'deleting'` by hand is not a safe or supported manual step: finalized
    sessions have cleared lifecycle metadata and are not designed to re-enter
    `'deleting'` without coordinated validation of run leases, attempts,
    external cleanup state, and audit history.
  - Hand-editing `graphql_orm_ai_proposals`, `graphql_orm_ai_proposal_items`,
    `graphql_orm_ai_tool_calls`, `graphql_orm_ai_approvals`,
    `graphql_orm_ai_native_approval_candidates`,
    `graphql_orm_ai_subscription_wait_adoptions`,
    `graphql_orm_ai_context_checkpoints`, `graphql_orm_ai_messages`,
    `graphql_orm_ai_message_blocks`, `graphql_orm_ai_session_events`,
    `graphql_orm_ai_inbox_events`, or `graphql_orm_ai_subscription_waiters`
    bypasses optimistic concurrency (`row_version`), `block_count` / run-closure
    verification, and redacted audit recording.
  - Record the affected `session_id` and row `id` inventory, escalate it as a
    retention-integrity incident, and wait for a dedicated audited repair tool
    (tracked separately from automatic `deleting`-session repair) rather than
    issuing manual SQL writes.

Use
`new_with_context_checkpoints` when context summaries need a limit distinct
from the message-row limit, and chain `with_run_checkpoint_limits` when run
proofs and immutable checkpoint pages need independent bounds. Chain
`with_proposal_limits` when whole-session proposal and proposal-item proofs need
independent bounds. Chain `with_tool_payload_limits` when whole-session tool
call and approval proofs need independent bounds. Chain
`with_inbox_event_limit` when session-bound principal-inbox pages need a bound
distinct from session events. Chain
`with_attachment_limit` when a whole-session attachment proof needs its own
bound, and `with_attachment_artifact_limit` for the independent complete
artifact-set proof. Bounded whole-session scans page by primary key (`id`) in
constant-size queries inside the transaction and chunk parent-ID lookups, so
every configured limit up to its documented maximum loads or blocks cleanly on
SQLite and PostgreSQL. Schedule `OrmAiAttachmentService::cleanup_once`
independently; session retention never performs storage or provider I/O. Start
a complete scan cycle by calling
`prune_session_content(None)`. If the report contains
`next_session_cursor`, pass that opaque value unchanged to the next call.
Continue until the cursor is absent, then begin a later scheduled cycle from
`None`.

Every call and every session transaction is bounded independently. A report
states only what that completed page changed; it is not a global erasure
certificate. Persist worker scheduling/telemetry outside model-visible state,
alert on repeated `sessions_not_ready`, `sessions_conflicted`,
`messages_blocked`, `attachment_cleanups_blocked`, or
`proposal_payload_purges_blocked`, `tool_payload_purges_blocked`,
`raw_payload_purges_blocked`, `raw_checkpoint_purges_blocked`,
`run_checkpoint_purges_blocked`, `provider_session_cleanups_blocked`, or
nonzero `deleting_session_provider_cleanups_requested` or `sessions_failed`.
A session whose pruning fails is counted in `sessions_failed` and retried by a
later pass; it never stops the rest of the page. Purging message content that
a retained provider thread still holds (at or below its watermark) moves an
idle binding to exact-reference cleanup in the same transaction, and waits
while the binding is claimed or parked. Also alert on parent or artifact cleanup
failures/deferred claims and never treat a partial scan cycle as complete.

## Policy and deletion rules

For each candidate, the worker reloads the session and its exact deterministic
scope policy inside one state-machine transaction. It validates stored scope
fields against the scope key and all retention bounds. Missing, duplicated,
legacy, or corrupt policy keeps content in place.

Expired provisional deltas are selected only by the fixed
`provider_live_delta` and `provider_activity` event kinds. Their protected payloads are never opened.
Deleting one may create a sequence gap; sequence heads never move backward and
sequence values are never reused.

For active, archived, or pre-cutoff deleting sessions, the worker also computes
`now - raw_payload_retention_seconds` with checked arithmetic. It loads the
complete session run and tool-call sets under lookahead bounds, but selects only
calls whose owning run and call state are terminal and whose trusted completion
timestamp is at or before that cutoff. Any referenced approval must be the
exact state-compatible terminal one-shot record. The complete eligible subset
and its pre-purge payload shape validate before approval resources/previews are
cleared ahead of tool arguments/results. Each changed row receives
`payload_purged_at` and the transaction appends redacted audit.

Before it selects payloads, retention closes what a closed run without a lease
left open: a retry of an earlier version, a run that completed around an open
call, or a row that a row policy hid when its run closed. An open call and its
step become `recovery_required`, because their outcome is unknown, and an unused
approval expires. An action that a native provider only prepared is abandoned: it
needs an approval before it can run. In an active session the payload then
expires with the ordinary cutoff, counted from this closure. In a deleted session
retention also removes subscription waits whose outcome nothing can use any more.
A run that is not closed, and a wait under a live claim, keep everything. While
the step, approval or prepared action of such a call may only be hidden, neither
an active nor a deleted session is changed.

SQL Server has no session retention: `prune_session_content` returns
`InvalidConfiguration`, because it cannot purge the append-only checkpoints.
Active and deleted sessions stay as they are there.

Newer calls, nonterminal runs, and the pending/approved/resume-claimed approvals
of runs that are not closed are
not eligible and remain intact; they do not prevent an independently expired
terminal subset from being scrubbed. Lookahead overflow or malformed eligible
linkage blocks the age-based phase without a partial update. For closed
runs, age-based raw-payload retention accepts `recovery_required`, `cancelled`, and `failed`
calls, skips a step row that is proven absent when row filtering is excluded
(`recovery_filtering_excluded`), blocks cleanly without failing or mutating any
row while a step, approval, or prepared candidate row may be hidden, skips
only the affected call (while still reporting `raw_payload_purges_blocked`) when
a call recorded as `native_approval_candidate_missing` or
`native_approval_abandoned` has an unreadable candidate under row filtering so
unrelated expired tool payloads in the same active session still purge, and
brings the rows of an
already-closed eligible call in line once they are visible: an open step closes
like its call, a cancelled step of a `recovery_required` call becomes
`recovery_required`, an unused approval of a `cancelled` or `recovery_required`
call that names that exact approval expires (leaving approvals beside
inconsistent `completed`, `failed`, or denied calls untouched), and a `prepared`
native approval
candidate is abandoned (each recorded as
`ai.session_retention.leftover_row_closed`). On a `deleting`
session whose runs are all closed, retention similarly skips proven-absent
steps, approvals, or checkpoints when row filtering is excluded, refuses without
mutating open rows or failing while any linked row (including a candidate of a
`native_approval_candidate_missing` or `native_approval_abandoned` call) may be
hidden, and once
visible closes leftover open calls, steps, prepared native approval candidates,
and unconsumed approvals of closed runs (as well as orphaned
unconsumed approvals whose call is proven absent), recording each closure as
`ai.session_retention.leftover_row_closed`. While row filtering cannot be
excluded, deleting sessions skip proposal purges, attachment/artifact cleanup,
terminal waiter deletion, checkpoint-pointer clearing, append-only checkpoint
deletion, and finalization to `deleted`, active, archived, and pre-cutoff
deleting sessions skip age-based message purges (counting `messages_blocked`
only for expired or unfinalized messages) and expired run-checkpoint purges
(counting `raw_checkpoint_purges_blocked` only when candidates exist), and every
pass emits a pass-level `WARN` naming `orm_row_policy` or
`database_row_security` (hidden rows in other tables on deleting sessions such
as `AiMessageBlockRecord` or `AiRunRecord` can still count in `sessions_failed`,
and a hidden `AiSessionRecord` under an ORM row policy fails the pass with
`Forbidden`). Provider adapters
normalize bounded responses and do not persist raw HTTP envelopes. Protected
provider/tool continuation state in immutable coordinator checkpoints is a
separate dependency and is not removed by this age-based phase.

A separate database-enforced append-only maintenance transaction applies the
same checked raw cutoff to protected `provider_turn_persisted`,
`tool_batch_persisted`, `supervised_tool_batch_persisted`, and
`automatic_mutation_batch_persisted` checkpoints. It
selects a deterministic created-time/ID page only from terminal runs and skips
every checkpoint named by a current run pointer. Without loading
`protected_state`, it re-proves the exact current scope policy, checkpoint
metadata, closed immutable attempt outcome, and committed/reconciled budget.
A provider-turn checkpoint must additionally have either a later current
final-output checkpoint and durable assistant message or its complete
correlated terminal tombstoned tool set. A turn without tool calls whose attempt
ended for a retry needs neither, because that attempt produced no output.
This holds only when no row policy or active row-level security can hide rows:
otherwise its call may only be hidden, and the phase stays blocked.
Tool-batch checkpoints require at least one exact terminal tombstoned call;
supervised and automatic batches and both checkpoints of a subscription wait
require exactly one. Every call that names the turn's budget reservation must fit the turn. Every
optional one-shot approval must be exact, terminal, and tombstoned.

A row policy or row-level security on the retention worker must show it either
all tool calls of a provider turn or none of them. A policy whose result is the
same for the whole turn, such as one by tenant, scope or owner, does this. A
policy on an attribute of the single call, such as its tool, risk or result
classification, does not. A checkpoint does not store how many calls its turn
requested. If the worker sees no call, the phase stays blocked; if it sees only
some of them, it cannot notice the missing ones, and it can purge the checkpoint
of a closed run while a hidden call is still open or keeps its payload. Runs that
are live or can still resume are not affected, because only closed runs are
selected.

Every claim of a run and every restore raises the run's lease generation, while a
checkpoint keeps the generation of the attempt that wrote it. Retention checks a
checkpoint against that attempt, not against the run's last generation, so a
later attempt or a restore does not block the phase. An attempt may have ended
in a wait for an approval or a subscription. A checkpoint of the attempt that
the run still names must have the run's exact generation; any other current
checkpoint needs a readable attempt row that it fits.

Native candidates follow their owning terminal tool's protected-payload purge.
Finalized candidates retain the original provider attempt and budget while the
approved call may have a newer generation; cleanup requires the exact original
source and approval linkage. An abandoned candidate has no approval and keeps
the original call fence. Active preparation and ambiguous linkage remain closed.

Age-based native checkpoint cleanup treats
`native_approval_provider_turn_persisted` and its
`native_approved_outcome_persisted` as one dependency graph. It preserves the
original committed budget, parked source attempt, exact terminal approval and
ordered callback metadata, and requires candidate, call and approval payloads
to be tombstoned first. The resumed attempt may have ended in another wait, which
has its own checkpoints. A current or newer outcome retains its source. Eligible
source/outcome pairs are deleted atomically; a source without an outcome needs
an exact terminal abandoned or denied wait proof. Recovery-required runs and
active parked-session dependencies remain protected. The configured
`maximum_run_checkpoints_per_session` remains a strict row cap: a cap of one
blocks a two-row native pair, so configure at least two to clean such pairs.

A closed run whose wait was denied, cancelled or restored still owns the current
`approval_wait_parked` checkpoint. That checkpoint refers to the turn before the
wait, and this phase does not clear a current pointer to get around it. In an
active session the run therefore keeps all of its checkpoints until the session
is deleted. It does not hold back other runs: their expired checkpoints are
purged first, and once none is left the phase reports
`raw_checkpoint_purges_blocked` for the run that keeps its own. A run that still
waits is not closed and blocks nothing.

An idle reclaimed provider binding may retain historical wait
metadata without blocking cleanup only while its last run is the exact native
run. A later ordinary provider turn can change that last-run reference while
preserving the old wait metadata; the conservative proof then retains the older
native graph until session cleanup or binding replacement. This purge path does
not clear lifecycle pointers to bypass either dependency.

The database stamps a checkpoint, and the service clock stamps its attempt, both
in whole seconds. SQLite and the service clock cut the fraction off. PostgreSQL's
default `EXTRACT(EPOCH FROM NOW())::bigint` rounds to the nearest second, so a
checkpoint written just before its attempt ended can be stored one second after
that end. On PostgreSQL the phase accepts exactly that second. A time this
tolerance accepts is stored alike for a timely and a late write, so no comparison
of the stored values could separate them, and any later time still blocks. The
time is only a plausibility check: the run, the attempt and the generation, which
were written under the live lease, decide where a checkpoint belongs. A database
clock that runs ahead of the service clock by more than that still blocks the
phase.

All selected rows validate before one exact-cardinality purge and redacted
audit. A missing attempt outcome, untombstoned call/approval, incomplete
final-output proof, lookahead overflow, malformed correlation, or a database
checkpoint time outside the service times of its attempt blocks this phase
without a partial delete. Checkpoints of nonterminal runs, current
checkpoints, and native pairs of recovery-required runs are skipped; other
checkpoints of a recovery-required run are eligible. Sessions past the deleting
cutoff use the stronger dependency-ordered whole-session workflow instead. The
age-based checkpoint phase retains
run, attempt/outcome, budget/usage, egress, call/approval, and audit metadata.

A session in `deleting` state must carry the exact `deleted_at` timestamp
written by the authenticated session lifecycle. Once that timestamp plus the
current policy's `deleted_content_purge_seconds` is at or before the trusted
clock, each bounded transaction may delete any protected session event kind.
The same event-page limit applies, so repeated scheduled cycles may be needed.
Before the cutoff, only ordinary expired live deltas are eligible. A malformed
state/timestamp pair or arithmetic overflow fails closed without deleting
content.

The same cutoff selects one independently bounded page of principal-inbox
events whose session, owner, deterministic scope key, scope fields, tenant,
and sequence are exact. Their protected payloads are never opened. Each row is
CAS-updated to clear the payload and record a trusted purge timestamp, and a
nonempty page defers all message scrubbing to a later pass. The event row and
principal sequence remain so deletion cannot punch a hole in the shared cross-
session stream. A reader that reaches a tombstone receives an explicit reset;
ordinary inbox retention may later delete it only as part of a contiguous
expired prefix. Repeated bounded pages can exhaust any supported history; final
session closure does not wait for ordinary inbox age retention to remove those
tombstone rows.

At the deleting-session cutoff, the worker also selects a bounded page of
protected context-summary checkpoints. If that page is nonempty, it deletes
the exact rows but skips every message body in the same pass. Repeated passes
must exhaust context summaries before message scrubbing can begin. Event and
context deletion may share one transaction and one redacted audit, but a
summary can never remain after this worker has scrubbed content it could
cover.

Only after the context page is empty does retention load the complete proposal
set and every optional proposal item under independent lookahead bounds. It
validates exact session/scope/run bindings, stable item ordering, and a terminal
owning run without opening protected values. Rejected, applied, expired, and
expired pending-review proposals are eligible. An expired pending review is
changed to `expired`. Accepted and accepted-edited proposals remain blocked
because a trusted application mutation or authoritative outcome record may
still be pending.

For an eligible whole-session set, one transaction clears item suggested
values, rationales, sources, and protected review values before clearing each
parent payload/source pair and writing `payload_purged_at`. Proposal and item
identity, type/schema, logical count, state, review decisions, creator/reviewer,
application resource/audit links, timestamps, and row versions remain as
non-content metadata. Any over-bound set, nonterminal run, unresolved accepted
state, malformed binding, or CAS race leaves all proposal content in place.
Attachment coordination and message scrubbing wait until a later pass.

Only after proposal payloads are exhausted does retention load the complete
bounded run, tool-call, and approval sets without opening protected values.
Every run must belong to the deleting session and be terminal. Every eligible
call must use a known terminal outcome and have an exact finished
`application_tool` step with matching run, state, and lease generation. Any
approval must bind exactly once in both directions, belong to the same session,
be terminal, and match its call outcome: consumed approvals bind completed or
closed execution outcomes, while denied/revoked/expired approvals bind only the
matching closed call state.

Before changing anything, the transaction validates the complete graph and
pre-purge payload shape. Active calls, pending/approved/resume-claimed
approvals, nonterminal or recovery-required runs, missing steps, cross-session
or duplicate linkage, incompatible states, malformed tombstones, and any
lookahead overflow block the whole set. For an eligible set, approval resource
bindings and canonical previews are cleared before tool arguments/results; each
row receives `payload_purged_at`. IDs, provider and tool references, hashes,
risk, state, authorization and egress evidence, application audit references,
approval decision/use metadata, timestamps, and row versions remain. Later
attachment and message phases wait for a separate pass. Ordinary approval,
checkpoint, and consequential-tool paths treat a tombstoned protected value as
unusable and fail closed.

Only after tool and approval payloads are exhausted does retention load the
session's entire attachment set and its complete artifact set under independent
lookahead bounds. Any over-bound set blocks the whole phase without a partial
claim. Each artifact is validated against its exact parent without opening
protected content. Retention either deletes metadata already carrying a fully
cleaned generation-fenced tombstone, leaves an existing claim/backoff intact,
or CAS-moves the artifact into private `cleanup_required` state without
clearing its blob reference, provider reference, expiry, or protected
derivative. While any artifact remains, its parent attachment is not moved into
cleanup.

The independently scheduled attachment worker processes artifact candidates
before parent candidates. Its claim transaction reloads the exact artifact and
parent, deleting session, current scope policy, and cutoff, then rotates a
monotonic generation and expiring lease. It deletes only the stored exact local
blob reference and confirms absence. A provider reference is eligible only
when the current policy has `provider_file_delete_required = true` and the host
installed `AiProviderFileDeletionService`. That boundary receives a redacted-
debug exact reference request; `Ok(())` must mean authoritative absence. An
expiry timestamp, missing service, rate limit, successful request without
absence semantics, or any other ambiguity is not proof and retains all
metadata/protected content under capped retry backoff.

After every external object is proven absent, one fenced CAS clears both
references, provider expiry, and protected derivative, writes `deleted_at`,
and appends redacted audit. A later retention pass physically deletes that
artifact metadata. Only once no artifact row remains does the parent attachment
follow the existing lifecycle:

- deletes ordinary metadata already proven fully cleaned and tombstoned by a
  positive cleanup generation;
- leaves an existing cleanup claim/backoff untouched; or
- CAS-moves the row to private `deleting` / `retention_cleanup_required` state
  without clearing either object reference.

The attachment worker claims that parent state only after reloading the same
deleting-session proof. It deletes only the row's opaque final and quarantine
references and confirms their absence. Failure or ambiguity retains the
references under bounded backoff. Successful cleanup clears the references and
records a deleted tombstone; only a later retention transaction deletes that
metadata. Both levels can therefore leave an object-free tombstone after a
crash, never a metadata deletion that merely assumes external success.

Durable provider-session state follows the same external-absence principle.
When an owning session is deleting, retention CAS-moves an `active` or
`claimed` binding to `cleanup_required`, clears the run claim, increments its
cleanup fence, appends redacted audit, and reports the request. It never opens
the cursor or performs provider I/O. The separately managed provider-session
cleanup worker opens the protected cursor only under its exact cleanup claim,
calls the registered provider adapter, and clears the protected cursor into a
private `Deleted` tombstone only after an exact cursor-bound absence proof.
That tombstone is eligible for a later fenced rebind during an active session,
but bindings still claimed, in cleanup/backoff, or restore quarantine remain
unavailable. For a deleting session, retention removes an absence-proven
deleted tombstone in the normal dependency order; every other binding remains
a blocker. Final session deletion requires the binding query to be empty.
Expiry, a redacted backup field, or a missing warm process is never accepted as
provider absence.

Message content is scrubbed only when all of these are true:

- either `message_retention_seconds` is configured and the finalized timestamp
  has expired, or the deleting-session cutoff has been reached;
- for active, archived, and pre-cutoff deleting sessions, row filtering is
  excluded (`recovery_filtering_excluded` is true) so covering context
  checkpoints, provider-session bindings, and linked attachments cannot be
  hidden;
- the message is complete and still has a protected preview plus an exact,
  bounded set of ordered blocks;
- the linked run belongs to the same session and is terminal;
- no attachment row references the message;
- every context checkpoint whose exact prefix could cover the message fits the
  independent checkpoint lookahead bound; and
- the message CAS version still matches.

Before touching the message, ordinary retention physically deletes every
checkpoint with `through_sequence >= message.sequence`. The query uses
constant-size primary-key paging with a one-row lookahead; an over-bound set
blocks the message and deletes no checkpoint. The same transaction then clears
the protected preview, deletes exact block rows, writes `content_purged_at`,
sets `block_count` to zero, retires an idle `active` provider-session binding
whose watermark covers the message (or blocks the message if the binding is
`claimed` or `parked_wait`), and appends a redacted audit fact. On an unfiltered
handle, ordinary retention also checks for any context checkpoint left over an
already-purged message (`through_sequence >= earliest_purged.sequence`) and
deletes it in the same transaction. Any failure rolls back the whole session
change. `context_checkpoints_invalidated` reports the exact covering rows
removed.

Run-checkpoint purge starts only in a later pass that proves no protected
session event, context checkpoint, proposal/item payload, tool/approval
payload, attachment row, or unpurged message content remains. The run query
uses a lookahead bound and every returned run must belong to the session, have
valid fencing metadata, and be terminal. Each non-null current checkpoint
pointer must identify an exact, structurally valid checkpoint for that run,
written by one of its attempts. The
ordinary state-machine transaction clears those pointers with CAS before any
physical deletion can start.

The worker then opens a generated `graphql-orm` retention transaction. It
reloads and validates the deleting session, current scope policy, cutoff,
empty-source proofs, bounded terminal runs, complete tool/approval tombstones,
exact call/step/approval linkage, and absent pointers. It selects one
created-time/primary-key-ordered checkpoint page, validates only redacted
structure without opening protected state, requires each checkpoint to fit its
own attempt, deletes the exact typed ID set under
a nonzero `MutationLimit`, and appends a redacted purge audit atomically. A
crash between pointer clearing and purge leaves an unreferenced checkpoint for
a later pass; it cannot leave a run pointing at a deleted row.

A checkpoint fits when its attempt row names the same run and the same lease
generation, and that generation is not above the run's. Anything else fails the
session without deleting a checkpoint: it counts in `sessions_failed` and is
tried again in the next pass, and other sessions continue. An attempt row that
cannot be read may be hidden, so it is not treated as missing. Only a checkpoint
of the run's last generation is accepted without that row, because its run and
generation already name the attempt.

Constructing the service grants `RetentionMaintenance` only for the exact run-
checkpoint entity and policy key on its private database-handle clone.
Ordinary append-only update/delete remains database-prohibited. Pricing,
skills, usage, audit, egress, and run-attempt/outcome facts are not opted in.

After that maintenance transaction returns, one final state-machine
transaction may close the lifecycle. It reloads the exact current policy and
cutoff and proves zero session events, uses a complete database-side predicate
to prove no exact-session inbox row lacks its purge timestamp, and proves zero
context checkpoints, attachment rows, unpurged message content, or coordinator
checkpoints remain. The retained message set must be complete through
`message_head`, ordered without gaps, fully tombstoned, and have no block rows.
The complete bounded run set must be terminal with no current checkpoint
pointer. The immediately preceding maintenance proof already revalidated every
proposal, item, tool, approval, external-object, and append-only-checkpoint
dependency; the deleting state prevents new runtime content from entering
between these monotonic cleanup transactions.

Only then does a CAS replace the user-authored title with an empty tombstone,
transition `deleting` to terminal `deleted`, preserve the original
`deleted_at`, and append `finalize_session_deletion` as a redacted audit fact.
Any missing policy, changed cutoff, nonterminal run, over-bound history,
remaining content, pointer/checkpoint, malformed tombstone, or race leaves the
session in `deleting` for retry. Finalized shells are excluded from later
retention scans and all user-visible session pagination before windows are
formed.

## Reader and frontend behavior

Authorized message pagination retains a small metadata shell. A purged message
has `content_purged = true`, zero blocks, and the fixed server-authored preview
`Content removed by retention policy`. An authorized block query returns an
empty window. The service checks session authorization before revealing even
that tombstone state.

When an event replay window crosses a removed sequence,
`session_event_page` returns no events and `reset_required = true`. A client
must discard provisional per-run rendering—including local Working/Stop
state—and reload bounded authoritative session/message windows. Canonical run
terminal events are retained with ordinary session history until the
deleting-session cutoff; provisional live delta/activity removal never
reclassifies a run as active. Clients should continue using virtualized keyset
windows; retention never requires loading the complete transcript into the
DOM.
Deleting and deleted session shells are not visible through session queries.

## Deliberate limits

This workflow finalizes the supported protected-content lifecycle but does not
claim physical record, audit, or identity erasure. It does not delete session
or message metadata, active/ineligible
attachment artifacts or provider-persistent files lacking exact absence proof,
runs, run attempts/outcomes, tool-call or approval metadata, proposal metadata,
current or ineligible protected
normalized coordinator state, usage, egress decisions, audit facts,
pricing/skill history, or restore evidence. The retained empty-title `deleted`
shell is required redacted lifecycle evidence. Proposal
protected content is eligible only through its terminal whole-session proof.
Tool/approval protected payloads may use either the selective age-based proof
or, after the deletion cutoff, their terminal whole-session proof. Unresolved
accepted proposals and active or uncertain tool authority remain deliberately
closed. No raw provider HTTP envelope is persisted. Eligible orphaned protected
coordinator state follows the independent age-based proof above; current or
ambiguous checkpoint state remains.
Attachment artifacts and basic attachment objects/metadata are eligible only
through the dependency-ordered two-worker proof above. Unsafe or ambiguous
artifact, message, or run dependencies remain in place, are counted as
blocked, and prevent lifecycle finalization.

Protected context compaction and latest-valid selection are implemented by
`OrmAiContextCompactionService`. A producer may be enabled only when it uses
the exact prepared request/source manifest through the ordinary provider
executor and carries the returned renewed run lease. See
[protected context compaction](context-compaction.md). Ordinary retention now
physically invalidates covering checkpoints before deleting source content;
deleting-session retention retains its stronger page-before-content order.

The retention restore auditor must distinguish validated retention gaps from
corruption and validate inbox retained-payload/tombstone shape, message, context
checkpoint, proposal, tool, approval,
attachment, and artifact invariants, including exact checkpoint prefix/parent/
source-hash/provenance/budget evidence, terminal call/step/approval linkage,
and every artifact parent/cleanup/reference state. The initial database
collector reports the context and retention audits as `NotImplemented`, which
is fatal. Once implemented, a nonzero
`invalid_context_checkpoint_count` or `invalid_session_retention_count` is
fatal and keeps runtime readiness closed. A finalized `deleted` shell is valid
only with an empty title, its original deletion timestamp, no protected or
external session dependency, complete message tombstones, terminal runs,
absent current/retained checkpoints, and its redacted finalization audit.

### Stored provider responses

<a id="stored-provider-responses-are-not-deleted"></a>

With `OpenAiProviderConfig::store_responses = true` OpenAI keeps each response
so a later turn can continue from it. The secure default,
`store_responses = false`, stores nothing.

The crate records OpenAI responses sent with `store: true` in the
stored-response ledger (`graphql_orm_ai_stored_provider_responses`). A ledger
row holds the provider kind, the logical provider profile and the response
identifier, never response content. The `store` flag is the one the adapter
sends, which it declares as `ProviderCapabilities::provider_retained_continuation`;
a response from a provider that sends `store: false` is never recorded.

**Recorded:**

- every provider turn that returns a result to `AiReadOnlyAgentCoordinator` or
  `AiSupervisedAgentCoordinator`, as soon as it returns, through
  `AiAgentRunControl::record_retained_provider_response`. `OrmAiRunService`
  implements it; a custom run control records nothing unless it does too. That is before any
  later step can fail the turn: a rule change, a run-budget refusal,
  cancellation, lease loss, or a failed checkpoint or output write. The record
  needs no live lease, only a run that belongs to the lease's session;
- every provider-turn and tool-batch checkpoint and every final output written
  from a provider result, in the same transaction (this also covers hosts that
  call `AiProviderCallExecutor` directly and persist through the checkpoint
  and output services);
- a background submission acknowledged with `store: true`, at its terminal
  commit, whatever its terminal status;
- a streamed turn that stopped at the output limit (`response.incomplete` with
  `max_output_tokens`, since AI 0.149.0). It returns a result like any other
  turn, so its stored response is recorded and deleted with the session. It
  may hold a cut-off function call; no later turn continues from it (see
  [OpenAI output-limit stops](read-only-tool-loop.md#openai-output-limit-stops)).

Recording is idempotent, so a response met on several of these paths keeps
one row. The coordinator record is refused with `InvalidInput` when the
result's run or session differs from the lease's, so one run's response is
never filed under another session. A response recorded after its session was
already finalized to `deleted` is due at once (`delete_required`); one
recorded while the session is `deleting` stays `retained` until retention
releases it at the purge cutoff.

**Not recorded:**

- a turn whose stream fails before the executor returns a result: a rejected
  or malformed stream (including any incomplete response other than an
  output-limit stop), a transport failure, a failure in the executor's own
  post-stream checks, or a lease lost while the call is still in flight. The
  response may exist at the provider, but the crate never received a complete
  result for it;
- a background submission that never reaches its terminal commit, including one
  that expired or whose session was archived or deleted first;
- native-approval checkpoints and supervised adoption checkpoints pass no
  profile, by design. Native approvals need provider-native dynamic tools,
  which only the Codex app-server and Grok ACP adapters implement, so an
  OpenAI response cannot reach them. A supervised adoption re-persists the
  response that was recorded when its provider turn was first checkpointed;
- responses stored before the stored-response ledger (AI schema module
  `0.82.0` on main, `0.83.0` in the breaking release), and xAI or
  OpenAI-compatible stored responses (see below).

- **Release.** When a deleting session passes its `deleted_content_purge_seconds`
  cutoff, the retention pass moves its ledger rows from `retained` to
  `delete_required`, one bounded page per pass. The session shell is finalized
  only after every row was released.
- **Deletion.** Install the deletion boundary with
  `OrmAiSessionRetentionService::with_stored_response_deletion_service` and
  schedule `delete_stored_provider_responses`. For OpenAI, use
  `OpenAiStoredResponseDeletionService` bound with
  `with_provider_profile_id` to the profile that stored the responses, with
  that profile's credential, organization and project; install a boundary
  that routes by profile when several profiles store responses. Without a
  boundary the pass does nothing and released rows wait.
- **Unbound profile.** A boundary that does not own a row's provider kind or
  profile returns `AiError::InvalidConfiguration` and sends nothing. The row
  spends no attempt, is offered again an hour later, and is counted in
  `AiStoredResponseCleanupReport::unrouted` on every pass until a boundary for
  that profile is installed. A nonzero count is a configuration problem.
- **Intent first.** A claim records the deletion intent and attempt count
  before the request is sent, under a generation fence; an interrupted claim
  is reclaimed after its lease (`AiStoredResponseCleanupLimits`).
- **Confirmed absence only.** A row is removed only after OpenAI acknowledged
  deleting that exact response and a following retrieval returned not-found.
  A not-found answer to the delete itself is not proof: a credential that now
  belongs to a different project receives the same answer while the response
  still exists. A delete that was acknowledged but whose follow-up retrieval
  keeps failing is unconfirmed too; once the attempts run out it ends
  `cleanup_unconfirmed`, even though the response is probably gone.
- **Bounded retry.** Any other outcome is retried with backoff up to
  `AiStoredResponseCleanupLimits::with_maximum_delete_attempts` (24 by
  default). The row then ends in the terminal `cleanup_unconfirmed` state,
  keeping the identifier for operator follow-up, and is counted in
  `AiStoredResponseCleanupReport::unconfirmed`. It is never reported as
  deleted.

Responses stored before the ledger (AI schema module `0.82.0` on main,
`0.83.0` in the breaking release) are not in the ledger; their
identifiers are still in `provider_response_id` on run attempts, checkpoints
and tool calls, and `OpenAiStoredResponseDeletionService::delete_and_confirm_absent`
deletes one by its exact identifier. The ledger covers OpenAI only: responses
an xAI or OpenAI-compatible profile stores stay under that provider's own
retention. A backup restores ledger rows as they were, so a restored row for a
response already deleted on the live store ends `cleanup_unconfirmed`.
