---
title: "Read-Only Application-Tool Loop"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-08-11
review_by: 2027-02-01
supersedes: []
---

# Read-Only Application-Tool Loop

The implemented custom-tool path is intentionally limited to explicit,
idempotent application GraphQL queries. It is not an approval shortcut and it
does not enable mutations, subscriptions, arbitrary GraphQL, shell commands,
raw repositories, MCP tools, or provider-selected endpoints.

## Eligibility

A model definition is accepted only when all of these are true:

- the stable tool ID is registered in `AiToolCatalog` with an exact logical
  GraphQL target, server-authored document, operation name, schema/document/
  projection fingerprint, static disclosure schema, and finished SDL for
  transient-argument validation;
- derive-generated operations additionally carry the exact current
  `graphql-orm` catalog and operation fingerprints, select only one unaliased
  generated root, and pass an explicit host application-domain policy through
  `register_generated_with_disclosure`; custom roots continue through the
  explicit reviewed scanner path;
- `AiToolPolicySet` contains an enabled binding for the current exact
  descriptor fingerprint;
- the descriptor is an application `Query` at `ReadOnly` maturity and risk;
- approval is `None` and the descriptor is marked idempotent; and
- provider name, description, JSON Schema, local ID, and fingerprint match the
  registered descriptor exactly.

Load finished SDL from the mounted owning schema or verify it against an
independently provisioned active owner and target fingerprint before
registration. The runtime compares a GraphQL tool's schema fingerprint
with the active `GraphqlExecutionTargetRegistry` pin before offering it.
See the [production SDL provenance guidance](control-plane-production.md#resolver-operation-metadata-boundary).

Canonical generated query capabilities use the descriptor-driven
`AiGeneratedGraphqlAuthorizationPolicy` instead of one `AiToolPolicySet`
entry per generated root. Bind the exact logical target, finished-SDL
fingerprint, and semantic-catalogue fingerprint once with
`AiGeneratedGraphqlTargetPolicyBinding::allow_queries`. A newly described
public query root that appears in that same active semantic contract then
participates without a second tool-ID allowlist. Registration alone, an empty
target policy, a stale schema/catalogue fingerprint, or a different logical
target still denies. This discovery gate never replaces fresh-principal
policy or ordinary resolver authorization.

Use `AiProviderCallPlan::new_with_generated_queries` (and its continuation
counterpart) for model exposure. The model submits only the closed generated
plan associated with the exact offered capability ID and fingerprint; the
server compiles the GraphQL document, variables, selection and disclosure
shape.

Use `AiProviderCallPlan::new_with_read_capabilities` when one provider turn
must retain reviewed static reads while incrementally adopting automatic
generated queries. Pass the one registered `AiToolCatalog`, exact static
`AiToolPolicySet` and exact `AiGeneratedGraphqlTargetPolicySet`. The catalogue,
not the host or model, classifies every offered stable ID. Static entries are
validated only by the static policy path; generated queries are validated
only by the target/schema/semantic-catalogue path. Unknown IDs, collisions,
kind confusion, mutations and subscriptions fail closed.

`AiProviderCallPlan::new` remains the ordinary tool-free constructor.
`new_with_tools` makes read-only exposure deliberate. Registration and this
policy snapshot are still not execution authority: each actual call performs
fresh host tool policy and resolver authorization.

## Durable execution order

For each normalized provider call, `OrmAiApplicationToolCallService`:

1. verifies the provider result belongs to the exact session, run, attempt,
   generation, provider turn, and call position;
2. rechecks the current active session owner/tenant/scope and freshly resolved
   principal access;
3. constructs the exact registered `ToolGraphqlRequest` and performs current
   principal/tool-policy preauthorization; denial emits no start event;
4. protects and persists canonical arguments, their hash, descriptor
   fingerprint, provider call identity, and a running step behind the current
   lease fence, then appends metadata-only `application_tool_started` session
   and owner-inbox events in the same transaction;
5. invokes
   `AiRuntime::execute_tool` with a bounded timeout;
6. rehydrates again inside the authenticated bridge, applies current host tool
   policy, builds the ordinary GraphQL request context, and lets ordinary
   resolver/row/field/rate-limit authorization decide;
7. bounds safe error codes and output bytes, applies the closed static
   disclosure schema, and excludes the application audit reference from model
   output;
8. rehydrates/rechecks access again before building the exact result source,
   classification, byte count, destination, retention, purpose, session, run,
   provider, and model egress manifest;
9. authorizes and immutably audits that exact `ToolResult` disclosure; and
10. atomically protects the result, completes the tool-call and run-step rows,
    appends metadata-only completion session and owner-inbox events, and
    renews the run fence.

An optional browser preview is a separate read boundary. The descriptor must
carry an explicit fingerprinted `AiBrowserResultPreviewPolicy`, and the host
must install an `AiToolResultPreviewAuthorizer` that reapplies current row and
field policy to a bounded subset. `AiToolCallResultPreview` rehydrates the
owner, rechecks exact session/scope/tool policy, verifies all stored bindings,
opens protected content only for that response, and applies disclosure,
classification, byte, record, and depth limits. Purged, expired, denied,
malformed, unregistered, or non-previewable results disclose no content and
the query cannot re-execute a tool.

Resolver/policy failures can produce only a generic, separately authorized
model-visible error. An egress denial or failed egress audit produces no
continuation block. Protection or persistence ambiguity fails closed and the
run is left for normal fenced recovery rather than replayed.

Always replace the old `AiRunLease` with the lease returned by
`AiPersistedApplicationToolCall`. The prior row-version proof is invalid.

## Bounded coordinator and continuation

`AiReadOnlyAgentCoordinator` is the supported top-level owner for one freshly
claimed read-only attempt. It starts the lease, heartbeats it while provider
streams are pending, obtains each exact plan from a trusted host
`AiReadOnlyAgentTurnPlanner`, applies the guard sequence below, persists final
protected output, and commits `Completed`, `Failed`, or `RecoveryRequired`.
Provider, resolver, and output ambiguity is never silently retried. If a
heartbeat loses the fence, the coordinator stops without attempting any final
write.

Each planner result must carry the exact current `AiResolvedRuleSet` and the
server-derived BYOK decision. Install one shared `OrmAiCurrentRuleResolver` or
`DeploymentAiCurrentRuleResolver` on the coordinator and ORM checkpoint
service. It freshly rehydrates and resolves current rule evidence before
transport, after provider return, before every resolver tool, around checkpoint
protection, and during adoption. Estimates are checked before transport;
authoritative usage replaces them afterward.
The resulting v2 checkpoints bind the rule fingerprint and cumulative limits.
This negative rule proof never replaces tool enablement, resolver
authorization, egress authorization, atomic budget settlement, or approval.

For a first turn with no tools, use `AiReadOnlyAgentTurnPlan::new_chat`. The
factory accepts only an initial provider plan with no application tools,
provider-built-in tools, continuation, or tool-result input and with the exact
rule target scope. The coordinator performs the same pre/post-provider rule
and usage checks, then persists ordinary final output and completes without a
tool-result route, provider-turn checkpoint, tool call, or continuation. A
provider-emitted application tool cannot normalize without an offered exact
definition; a custom executor that returns one still fails closed before the
tool boundary.

Create one `AiAgentLoopGuard` from the original running lease. It binds the
session, run, attempt, generation, maximum provider turns, and maximum total
tool calls. For every turn:

1. pass the `AiProviderCallResult` to `observe_provider_turn`;
2. execute every returned call position once, carrying the renewed lease from
   one call to the next;
3. pass every durable outcome to `observe_tool_result`; and
4. obtain `AiAgentContinuation` only after all expected call IDs have exactly
   one model-visible result.

Use `AiProviderCallPlan::new_continuation_with_tools` for a static-only next
turn, or `new_continuation_with_read_capabilities` when retaining the mixed
read set. In `ProviderRetained` mode the opaque `AiAgentContinuation` installs
the previous response ID. In `StatelessReplay` mode it installs the protected original instructions,
visible text/JSON user input, exact assistant calls, preceding tool messages,
and matched current result blocks. Both modes carry the immutable manifests
for every result as one unit. The normal provider executor still reserves a
fresh atomic budget and freshly authorizes and audits model inference plus one
unique `ToolResult` transfer for every historical and current output before
transport.

There is intentionally no separate public retained-provider continuation
constructor. The provider mode is sealed inside the crate-owned continuation,
and both modes use the same mixed validator; hosts never reconstruct result
messages, response IDs or transfer routes.

Stateless history is bounded to 256 messages/tool results and excludes hidden
thinking, arbitrary roles, attachments, provider built-ins, output schemas,
and model-authored system instructions. Tool IDs, provider names,
fingerprints, argument objects, call order, and result order must still match
the currently reviewed definitions exactly.

The top-level coordinator additionally requires an `AiAgentCheckpointWriter`
and `AiAgentCheckpointAdopter`. The ORM checkpoint service implements both. It
protects and fences the accepted provider result before executing tools, then
protects the exact complete tool batch and opaque continuation before the next
plan. Checkpoint persistence failure after either external boundary closes the
run for recovery and never replays the provider or resolver.

Do not reconstruct a guard yourself. Cross-generation recovery can retain only
an exact complete provider-retained or stateless tool-batch checkpoint; the
adopter must freshly authorize, open and validate all durable evidence,
construct the opaque proof, and consume the checkpoint before the following
transport. Stateless adoption validates each historical protected result,
arguments, committed budget, finished step, disclosure classification, and
immutable allow audit and never reruns a resolver. A provider-turn checkpoint,
partially completed batch, consumed link, unknown response, malformed history,
or unprovable restore state stays closed for reconciliation/operator review.

## OpenAI continuation and retention

The native OpenAI adapter maps a continuation to `previous_response_id` and
each result to `function_call_output` with the exact `call_id`. Stateful
continuation requires the provider to retain the prior response, so it is
available only when deployment configuration explicitly sets
`OpenAiProviderConfig::store_responses = true` and every transfer manifest uses
`AI_EGRESS_RETENTION_PROVIDER_RESPONSE` (`provider_response`).

This mapping follows the official
[OpenAI function-calling guide](https://developers.openai.com/api/docs/guides/function-calling/).

The secure default remains `store_responses = false`. Under that default the
adapter rejects stateful continuation. Stateless continuation for reasoning
models requires protected encrypted reasoning/output-item handling and is not
yet implemented; the runtime does not silently drop required reasoning context
or turn retention on.

### OpenAI output-limit stops

The Responses adapter (OpenAI, xAI and OpenAI-compatible routes) holds
`ToolCallStarted`, `ToolArgumentsDelta` and `ToolCallCompleted` until the
response finishes. `response.completed` releases them in their original order.

`response.incomplete` with `incomplete_details.reason = "max_output_tokens"`
means the provider spent the tokens and ended the response early:

- The turn completes, so the run can end `Completed`, with usage settled
  exactly from the incomplete response.
- The adapter appends one visible notice that the response stopped at the
  output limit and may be incomplete. The notice counts against the same
  visible-text bound as the answer; a notice that would exceed it refuses the
  turn.
- Every function-call request in the response is dropped and never
  dispatched, including one whose arguments had finished, and the notice says
  that no tool was run.
- Any other incomplete reason, such as `content_filter`, is still refused, as
  is a provider-run built-in call that started but did not finish.

**Continuation.** The turn returns no tool calls, so no tool result can follow
it, and `AiAgentContinuation` cannot be built from it (a continuation needs at
least one result for a call of that turn). A response stored with
`store_responses = true` can hold the cut-off `function_call` item, but no
later request names it as `previous_response_id`: a run's first request never
carries a continuation, and the run ends after this turn. Under stateless
replay the cut-off call is never persisted as an assistant tool call, so it is
never replayed as a complete call.

**Stored responses.** The incomplete response is still stored by OpenAI when
the request sent `store: true`. Because the turn now returns a result, the
response is recorded in the
[stored-response ledger](session-retention.md#stored-provider-responses) and
deleted with its session like any other. Before AI 0.149.0 such a stream
failed before returning a result, so its stored response was not recorded.

Background responses are separate: a retrieved background response with
status `incomplete` keeps its existing terminal handling.

## Deliberate remaining gates

- No mutation, proposal, consequential, approval-required, or non-idempotent
  descriptor can enter this loop. Use the separate
  [supervised service](supervised-tool-loop.md) for exact one-shot application
  mutations; it is not yet owned by this coordinator.
- Cross-generation adoption is intentionally limited to exact completed
  provider-retained or bounded stateless read-only tool batches. Provider-turn,
  partial-batch, and consequential continuation adoption remain
  unimplemented.
- Optional protected live persistence is implemented for visible text and
  reasoning summaries. It excludes structured/tool events and validates fresh
  authority, protection policy, the exact run fence, and uncertain budget for
  every durable batch. It does not grant egress authority or change the
  coordinator's deliberately closed replay rules.
- Tool enablement management is not yet exposed through its final
  authenticated GraphQL configuration lifecycle.
- Anthropic, Ollama, and the installed JSON-lines v2 harness implement the
  bounded stateless contract. OpenAI and xAI use explicit provider-retained
  response IDs; xAI retained continuation is incompatible with its default
  zero-data-retention verification and must be separately configured and
  authorized.
