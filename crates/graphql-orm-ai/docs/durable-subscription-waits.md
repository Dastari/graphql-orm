---
title: "Durable bounded subscription waits"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-14
review_by: 2027-02-01
supersedes: []
---

# Durable bounded subscription waits

Durable waits are one-shot observations over a canonical semantic GraphQL
subscription. They are not background agents. The provider supplies only the
closed typed plan compiled by `AiGraphqlSubscriptionCapabilityCatalog`:
arguments, an explicit event projection, an optional admitted top-level
condition, a positive timeout and a positive event ceiling. The server owns
the subscription document, variables, target and all fingerprints.

Only semantic operations advertising `ReplayThenLive` are eligible. A host
registers an `AiReplayableSubscriptionSource` under the exact target and
semantic-operation fingerprint. Source registration is routing metadata, not
authority. Best-effort generated broadcast subscriptions remain ineligible
because process or network loss could silently miss an event.

`OrmAiSubscriptionWaitService::register_wait` captures the replay position,
protects the exact plan/cursor/continuation and parks the run at a chained
`subscription_wait_parked` checkpoint. A waiter worker processes at most one
source item per short claim. It rehydrates the credential-free
`PrincipalReference`, checks current session/scope, target and rule policy,
and asks the source to authorize the exact projected event. Nonmatching cursor
progress, or a matching/event-limit outcome plus the existing run-queue
continuation, commits atomically.

A wait can also be registered from a fixed-broker execute call that resolved
to a generated subscription
(`AiSubscriptionWaitRegistrationContext::with_capability_delivery`; see
[Generated subscriptions through the fixed broker](capability-discovery-and-execution.md#generated-subscriptions-through-the-fixed-broker)).
Its tool-call row records both the provider-facing broker call and the
resolved subscription, and its result answers the broker call. Construct
the service with `OrmAiSubscriptionWaitService::with_capability_broker`: the
host's broker, configured with `with_revocation_version`, re-admits such a
wait for its registering run at registration
and at every claim, delivery and resumption, so a removed broker entry
closes it as `capability_stale`, a revoked broker policy as
`subscription_authority_revoked`, and an audited egress refusal on any outcome
(timeout, matched event, or event limit) at delivery or adoption closes the
wait, adoption (when present), tool call, step, and run as `Failed` with
`subscription_egress_denied`. Audit-sink or pre-decision failures are never
mapped to `subscription_egress_denied`.

Hierarchical rules admit a subscription by its capability fingerprint, the
fingerprint of its offered definition, never the broker's or a per-plan one.
Every claim, delivery and resumption also proves the subscription is still
registered with the fingerprint it was registered against; a removed or
replaced one closes the wait as `capability_stale`.

Wrap the ordinary checkpoint adopter with `AiSubscriptionCheckpointAdopter`.
Before the next provider call it reopens the protected outcome, recompiles the
capability, rechecks current principal/rules/target/source event and egress,
then consumes the adoption once. Hosts driving their own provider turns must
also [run final admission](capability-discovery-and-execution.md#generated-subscriptions-through-the-fixed-broker)
after asynchronous preparation and apply the result before dispatch.
Stop/cancellation closes the waiter and its
tool step atomically. Timeout and event-limit are ordinary typed tool outcomes;
retention reset becomes `RecoveryRequired`.

A claim that finds the waiter's counters invalid, the waiter, run, session and
tool call in contradiction, or one of them gone, closes the waiter, the run, the
call and its step together as `RecoveryRequired` with
`subscription_wait_graph_invalid`. So does stored content of the wait that is
malformed, fails its protection check or contradicts the linked rows. A row that
[a policy may be hiding](recovery-and-restore.md#linked-rows-a-worker-cannot-read)
closes nothing. Archiving or deleting the session closes its wait the same way,
so retention can purge a deleted session.

A worker closes a wait only on a decision. When the database, the identity
service or the event source cannot answer, or a linked row may be hidden,
`process_next` returns `PersistenceFailed` or `RuntimeNotReady`, delivers nothing
and leaves the claim to lapse; the event cursor does not move, so the next claim
replays the same event. One hour after the wait's own timeout, the next such
failure closes the wait, run, call and step as `RecoveryRequired` with
`subscription_wait_overdue`. The same holds for the attempt that resumes the run:
a queued outcome that was not consumed is taken over by the next attempt, up to
the run's retry limit. See
[temporary failures and refusals](recovery-and-restore.md#temporary-failures-and-refusals).

No browser API exposes cursors or protected event payloads. Portable backup
redacts the plan, cursor and outcome; portable restore must quarantine such a
wait as `RecoveryRequired`. Same-database restart may reclaim an exact valid
waiter. Recurring monitors, arbitrary predicates, model-authored GraphQL and
indefinite autonomous loops are outside this contract.
