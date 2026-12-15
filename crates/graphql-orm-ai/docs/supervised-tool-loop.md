---
title: "Supervised Mutation and Approval Execution"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-11-11
review_by: 2027-02-01
supersedes: []
---

# Supervised Mutation and Approval Execution

The [canonical ordering and history proof](ordering-history.md) defines the
phase order and explains the distinct native mixed-turn proof. Generic partial,
stateless, and parallel consequential adoption remain closed.

The supervised path is deliberately separate from the read-only coordinator.
It enables a host to expose a reviewed application mutation to a model without
turning discovery, model intent, or human approval into application authority.
Only the host's ordinary GraphQL resolver can perform the domain write.

## Eligible descriptors

`AiProviderCallPlan::new_with_supervised_tools` and
`new_supervised_continuation_with_tools` accept an exact policy-enabled mix of:

- idempotent application queries at `ReadOnly` maturity/risk with approval
  `None`; and
- application mutations at `SupervisedWrite` maturity with approval `OneShot`
  and `LowRiskWrite`, `NonIdempotentWrite`, or `HighImpact` risk.

Before provider execution, the trusted planner calls
`project_supervised_rule_usage` with the exact current hierarchy and cumulative
usage. The plan retains private plan-time fingerprint/maturity/approval
bindings, so a safe read cannot acquire approval semantics and a supervised
write cannot lose one-shot approval. This remains constraint evidence only;
provider egress and atomic budget proofs still run independently.

Proposal staging remains an AI-owned lifecycle, not an application mutation.
`Secret`, `AutonomousWrite`, introspection, AI control-plane, unregistered,
wrong-fingerprint, and policy-disabled definitions fail closed. These plan
constructors govern model-visible exposure only; they grant no execution
authority.

## Host preview contract

Static automatic mutations use the separate
`AiGraphqlToolProfile::automatic_mutation` profile and classified provider-plan
constructors. They bind `AutonomousWrite`/`None`, ordinary write risk, the exact
registered document and current host policy. A host can return
`AiToolAuthorizationDecision::require_one_shot` for selected validated arguments.
The automatic path then refuses execution until the exact fresh preview and
policy evidence are approved. A read-only descriptor cannot acquire mutation
authority through this decision.

Implement `AiCanonicalActionPreviewBuilder` using trusted current application
state or a server-owned dry-run/projection service. The builder receives a
freshly resolved principal, exact registered descriptor, and server-authored
`ToolGraphqlRequest`. It returns:

- a stable server-owned action kind and concise title;
- every opaque target resource and current row version/ETag/precondition; and
- a bounded structured impact/diff value.

Do not pass model prose through as preview content. Do not fetch arbitrary
model-selected documents or targets. Preview generation is not approval and
must not perform the mutation.

## Staging and decision

`OrmAiConsequentialToolCallService::request_approval` performs this order:

1. Bind the normalized provider call to the exact session, run, attempt,
   generation, turn, and position.
2. Resolve the registered descriptor and validate its supervised contract and
   JSON Schema arguments.
3. Rehydrate current session/scope access and content-protection policy.
4. Build the exact server-authored GraphQL request.
5. Preauthorize current host tool policy and obtain its version plus safe
   authorization-state digest.
6. Build the canonical resource/version preview.
7. Protect and durably stage arguments plus provider/model/response, settled
   budget reservation, correlation/causation, and safe delegation bindings.
8. Bind and protect the complete one-shot approval envelope and append its
   event. A retained continuation also atomically appends
   `approval_wait_parked`, records the source attempt's nonterminal outcome,
   clears the ordinary lease and returns a non-authoritative waiting proof.

The human reads and decides the request through the authenticated approval
GraphQL lifecycle. Recent MFA remains a server-owned per-request choice. The UI
must render the decrypted canonical preview, not model-written explanation.
The approval service applies coarse access before decrypting and then calls
`AiApprovalAccessPolicy::can_access_bound_approval` with verified
`AiApprovalAccessEvidence` for requests, reads, decisions, revocation and
consumption. Hosts enforce current session ownership and exact resource
authority there. The compatible default delegates to the coarse hook. Preview
details are bounded to 2 MiB of serialized JSON, including escaping.

Approval reads, decisions and revocation accept only an ordinary user-session
or API-token request credential. A session-bound delegation or sessionless
grant, or a credential with no grant kind that carries an actor or exact
operation binding, is refused with `AI_REAUTHORIZATION_FAILED` before any read, decryption
or write, as run issuance does: current-principal resolution maps a
delegation to the parent user session, which would drop its actor, resource
and operation narrowing. Reads refuse too, so a delegated credential can see
neither previews nor the approval list. The same rule applies to proposal
listing, reads, review and applied-outcome linking, run cancellation, failure
retry and acknowledgement, tool-result previews, and the session-event and
inbox streams. Message submission, the other session roots and inbox pages
refuse them too, so a delegated credential can neither queue a run that
workers resolve to the full user nor read what it cannot stream. Approval and
review clients must use the user's own session credential.

A wait stored before 0.130.0 with such a credential's reference never resumes.
`claim_next_approved` expires its approval, and the approval-wait reconciler
cancels the run with `principal_reference_delegated` without resolving the
reference or calling the wait or content-protection policy. Queued runs with
that reference fail at `claim_next` with the same code.

## Proved refusals and uncertain execution

A trusted execution owner may attest refusal before admission, dispatch,
persisted work or any application effect for the exact invocation, including
prior attempts under the idempotency key. The registered/remote helpers bind
that assertion to the full request, descriptor and durable provenance. The
host must authenticate remote evidence independently. A GraphQL error code,
HTTP status, timeout, missing execution row or stage log is insufficient.

The authenticated bridge also creates exact refusal evidence when its own
current-authority or context construction fails before invoking the executor.
Request-context factories must never execute application work.

Proved refusals close as `execution_failed` with a four-field, protected v1
failure envelope whose `not_started_*` code describes the public blocker and
whose `retryable` is false. Result egress and current access remain mandatory.
Native completed-turn checkpoints verify the exact retained envelope, allowing
later authorized reads and meaningful final output. Approved refusal closes
the consumed one-shot action; it never reinstates approval or dispatches again.
Explain any required user action and retain completed evidence. Authentication
refusal is not itself a durable approval wait or an automatically resumable
action; use the existing exact approval lifecycle where policy requires it.

After possible dispatch, ordinary errors and malformed/foreign attestations
remain recovery-required. Status reconciliation must refer to that attempt;
never silently retry a consequential action with a different key. Generic
read failures use `resolver_execution_failed`; they do not establish invalid
arguments, missing data or a specific authorization cause. Size refusals retain
`result_budget_exceeded` so the model can narrow its requested result.

## Explicit mixed native turns

`AiSupervisedAgentTurnPlan::new_classified_native` with the coordinator's
`with_classified_native_tools` integration permits sequential read, automatic
mutation and approval-required callbacks in one trusted retained provider turn.
The corresponding classified plan constructors bind every exact descriptor.
Ordinary read-only and supervised constructors do not enable this mode.

A callback that needs approval first stores a protected, non-executable
candidate under the active run fence. Its separately egress-authorized
`ApprovalPending` control receipt says that no effect ran and retry is not
allowed. Guided v2 replies require the provider to finish its current response
promptly, with no further calls, polling, sleeping, waiting or retries. The server
publishes approval only after that response settles, and provides automatic
continuation only if the human decision approves the exact action. The provider
cannot initiate that continuation. Exact old v1 receipts remain valid evidence;
new v2 receipts require a compatible reader (use forward repair after writes).
Later mutations in that same turn receive durable
`ConsequentialCallsPaused` receipts; reads can continue through current policy.
No approval is available for human consumption while the provider turn is
still active or its usage is uncertain.

After authoritative usage settles, `native_approval_provider_turn_persisted`
binds every ordered callback, prior completed result, control receipt, budget,
route and rule fact. Only then can the exact candidate become an ordinary
parked one-shot approval. Cancellation, failure and retention preserve completed
effects while abandoning non-executable pending preparation.

Approved reclaim moves only the pending call and step to the fresh generation.
The original provider budget and earlier callbacks retain their original
coordinates. Fresh policy and preview must still match the approval. A complete
approved effect is protected as `native_approved_outcome_persisted`, containing
only that new result plus the original source proof. A separately authorized
`FrameworkApprovedToolOutcome` JSON input continues the retained provider; it
does not reuse the native call ID that already received `ApprovalPending`.
Historical callbacks and settled provider usage are counted once and never
replayed. A source checkpoint alone is not a completed adoptable outcome.
Uncertainty after approval consumption remains `RecoveryRequired`.

## Consumption and resolver execution

After approval, call `execute_approved` with the exact waiting lease, approval
ID, tool-call ID, and a current server-selected result-egress route. The
service:

1. Loads the protected durable call and rejects missing pre-`0.10.0` restart
   bindings.
2. Verifies the exact provider-turn budget reservation is committed,
   reconciled, and bound to this session/run/attempt/generation/provider/model.
   Native approved reclaim instead proves the original settled budget through
   the finalized candidate, immutable source, confirmed parked session and
   exact fresh-generation approval claim; no generic old-budget exemption exists.
3. Rehydrates current access, opens and re-hashes the protected arguments,
   preauthorizes current host tool policy, and rebuilds the canonical preview.
4. Atomically consumes the exact unexpired one-shot approval, returns the
   run/tool call to `Running`/`executing` under a renewed fence, and appends a
   metadata-only `application_tool_started` event to the session and owner
   inbox. Merely staged, denied, expired, or revoked approvals never emit it.
5. Rehydrates and authorizes yet again inside the authenticated bridge. The
   newly computed policy version and authorization-state digest must still
   equal the consumed binding before resolver context is built.
6. Executes the server-owned operation through the normal host request-context
   factory. Resolver, row, field, resource-version, tenant, assurance,
   rate-limit, and application audit policy remain authoritative.
7. Bounds and statically validates the result, rechecks current access,
   authorizes and immutably audits the exact provider disclosure, then protects
   and fences the result/step plus a metadata-only completion event in both
   session and owner-inbox streams.

For a different worker or process, use
`OrmAiRunService::claim_next_approved`. One state-machine transaction changes
`approved` to `resume_claimed`, moves `WaitingApproval` to `WaitingTool`,
and appends a redacted audit fact. For a retained continuation it first
requires the exact parked checkpoint to be confirmed, then creates a fresh
attempt/generation and refences the bound call and step; the closed source
attempt remains immutable. An approved but unconfirmed graph stays unclaimed
so maintenance can repair confirmation without replay. Stateless waits retain
their historical owner/expiry/heartbeat rotation within the same attempt. Two
concurrent workers cannot both receive an `AiApprovedRunClaim`. The returned
claim is still only queue ownership: all steps above remain mandatory.

A worker may stop after its claim, or fail before it uses the approval, for
example because the identity service does not answer. Its lease then runs out, and
`recover_expired_leases` returns the approval to `approved` and the run to
`WaitingApproval` (audited as `ai.run.approval_claim_released`). The next claim
checks everything again and the former worker can no longer use the approval. Each
return uses one of the run's retries. After `maximum_run_retries` the run closes
as `failed` with `approval_claim_retry_exhausted`, the approval expires unused,
and the owner may retry the run if it changed nothing before. An approval that
expired meanwhile is not offered again: approval-wait reconciliation closes its
run, as for any other wait. A claimed approval cannot be revoked; it can be once
the claim is returned, with the same result.

Snapshot restore never uses this live handoff; restored
`WaitingApproval`/`WaitingTool` runs require reconciliation even if no external
effect was recorded.
Expired approved rows in a bounded handoff window are atomically expired and
audited before scanning continues, so old waits cannot permanently starve a
newer eligible handoff.

For all other live human-wait outcomes, run
`OrmAiApprovalWaitReconciliationService` before generic expired-lease
recovery. It rehydrates the current principal, validates the exact immutable
provider-turn checkpoint and committed budget plus unique call/step/approval
linkage, and reapplies current deployment wait policy. A valid pending or
approved wait remains untouched. Denied, revoked, expired, deployment-cutoff,
deleted-session, and policy-cancelled waits atomically close as `Cancelled`;
malformed linkage closes only the run as `RecoveryRequired`. This pass never
claims, consumes, resumes, heartbeats, polls, calls a resolver, or invokes a
provider. Restored waits remain under restore reconciliation and never enter
this live path.

`AiRuntime::execute_tool` rejects all approval-required descriptors, so callers
cannot bypass this lifecycle through the ordinary tool entry point.

## Ambiguity and retry rules

One-shot consumption is irreversible. If resolver execution times out/fails
ambiguously, or a post-side-effect protection/authorization/persistence handoff
cannot be proven, the service terminally closes the run as
`RecoveryRequired`. The tool row and consumed approval remain audit evidence.
Never retry the mutation automatically and never reuse the approval.

An unambiguous result can still have `EgressDenied` or `EgressAuditFailed`
state. In that case the protected local result is retained but no model input
is produced. Always replace a running lease with the renewed lease returned by
the persisted outcome. A recovery-required outcome has no continuing lease.

## Sequential top-level coordination

`OrmAiSupervisedResumeService` now owns the first protected resumption step for
one provider-retained mutation. It reopens the exact pre-wait provider
checkpoint from `AiApprovedRunClaim`, executes through the complete fresh
approval/resolver path above, and protects the result plus continuation as
`supervised_tool_batch_persisted` without a second provider call. Read-only
checkpoint adoption rejects this distinct approval-bearing kind.

`AiSupervisedAgentCoordinator` closes the bounded provider loop for sequential
provider-retained classified mutations. Hosts supply
`AiSupervisedAgentTurnPlanner`, which must return an
`AiSupervisedAgentTurnPlan` containing only exact
`SupervisedWrite`/`OneShot` or explicitly classified
`AutonomousWrite`/`None` definitions, current hierarchical-rule evidence, a
current result-egress route, and fresh provider/egress/atomic-budget planning.
The wrapper rejects read-only, proposal, mixed, stateless, or otherwise
inexact plans. A deployment must explicitly select the `AutonomousWrite`
hierarchical-rule ceiling as well as target-level automatic-mutation policy;
neither switch grants resolver authority.

For a normal queue claim, `execute_claimed` starts the fence, plans the first
turn, re-resolves current rules, calls the provider with periodic lease
heartbeats, accepts authoritative usage, and persists the provider checkpoint.
A tool-free turn persists protected output and completes. A tool turn must
contain exactly one mutation and a retained provider response ID. The
coordinator rechecks the mutation fingerprint/rule, verifies another provider
turn remains available, stages the server-owned preview, and returns
`WaitingApproval`. It does not heartbeat or poll during human review.

An `Automatic` mutation follows a separate no-approval branch. The ORM tool
service compiles and freshly preauthorizes the exact generated plan, persists
the protected call and `WaitingTool` pre-effect fence, rechecks cancellation,
then invokes the ordinary resolver once. Every failure after that effect
boundary either durably completes the exact result or converges the run to
`RecoveryRequired`; the mutation is never replayed. A successful result is
protected as the distinct `automatic_mutation_batch_persisted` checkpoint.
The coordinator selects that exact checkpoint kind, reopens its
`AutonomousWrite`/`None`, write-risk, provider, rule, principal, egress and
lease proofs, consumes it once, and continues the provider normally. It is
never interpreted as a read-only or approval-bearing checkpoint. If the worker
stops between storing and consuming it, lease recovery queues the run again and
the next attempt continues from it, without running the mutation again.

A worker passes the exact one-owner `AiApprovedRunClaim` to
`execute_approved_claim`. The resume service executes the mutation and protects
its result before the coordinator performs any provider I/O. The coordinator
then re-adopts that checkpoint under current authority, obtains a continuation
plan, validates rules, consumes the exact checkpoint once, validates rules
again, and only then crosses the provider boundary. A later provider turn may
request one new mutation, but it receives a separate preview and approval.

Provider uncertainty, checkpoint ambiguity, approval-staging ambiguity,
resolver/post-side-effect ambiguity, output ambiguity, changed rules after
provider execution, or a lost continuation fence closes as
`RecoveryRequired`. Safe pre-egress plan/rule/limit denial closes as `Failed`.
An ambiguous approved mutation outcome is returned without calling the
provider and is never replayed.

If the owning session later reaches its deleting-session cutoff, retention
still cannot clear a supervised tool or approval payload until the entire
bounded run set is terminal and the exact call, finished step, consumed
one-shot approval, and compatible outcome all revalidate. Approval hashes,
decision/use metadata, authorization and egress evidence, and application audit
references remain after protected arguments/results/resources/previews are
tombstoned. Any active wait, recovery-required run, or ambiguous binding keeps
the payloads and every later deletion phase closed.

Outside the deleting-session cutoff, the current raw-payload age policy may
tombstone a completed supervised call and consumed approval only after its run,
finished step, and exact state-compatible one-shot binding are terminal. A
newer or active supervised wait is not eligible and remains usable; it does not
become purge authority for itself. Provider continuation state in an immutable
checkpoint remains separate and is never inferred absent from a tool tombstone.

Once both the consumed approval and terminal tool payload are tombstoned, an
age-expired orphaned `supervised_tool_batch_persisted` checkpoint may be
physically deleted only after a separate append-only maintenance transaction
re-proves the exact terminal run, closed attempt outcome, committed budget,
one correlated call/approval, and absent current pointer. A current supervised
checkpoint or any incomplete dependency remains protected and non-purgeable.

An exact complete provider-retained result, of an approved or an automatic
mutation, can be requeued after lease loss,
reopened under current principal/rule/protection authority, and consumed once
before later transport without executing the resolver again. The coordinator
checks provider-turn capacity before consuming that evidence and refuses to
stage an approval on the final allowed turn. This ordinary supervised checkpoint
does not admit mixed or multi-call adoption. Explicit retained native turns use
the distinct source/outcome proof described above. Stateless consequential
adoption (including Ollama/local-harness) remains closed; incomplete or ambiguous
process loss is `RecoveryRequired`.

`AiReadOnlyAgentCoordinator` remains read-only. Deployments must not route
supervised descriptors through it, reconstruct provider state from an
approval/tool row, or infer mutation replay authority after a resumed-worker
crash.

## Capability delivery in native turns

Use the classified capability-surface initial/continuation constructors when
mixing the crate-owned discovery broker with exact static mutation bootstrap
definitions. Attach the same exact surface to the native turn using
`with_capability_delivery`; its session-binding fingerprint must match the
retained provider descriptor. Swapped definitions, partial surfaces and changes
to the retained definition binding fail closed.

Native broker reads dispatch through the existing durable read-only broker,
including after a mutation has become pending. The broker cannot execute a
mutation. Application mutation callbacks continue through classification and
conditional approval. Source checkpoints retain each completed broker read
alongside the prior application effects; approved resumption does not replay
any prior callback. Loaded broker references stay bound to their original
attempt. After approval reclaim, use a fresh broker turn under the same session
binding and rediscover reads; the old references do not gain authority in the
new attempt. Native delivery rejects client-deferred mode because in-flight callbacks cannot
install definitions; existing read-only deferred continuation behavior is unchanged.
