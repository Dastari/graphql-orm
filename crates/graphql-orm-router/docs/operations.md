---
title: graphql-orm-router operations runbook
kind: runbook
status: active
owner: graphql-orm-router-maintainers
last_reviewed: 2026-12-15
review_by: 2027-02-07
supersedes: []
---

# graphql-orm-router operations runbook

## Start and verify

1. Supply schema credentials through the named environment variables.
2. Run `graphql-orm-router --config <path> --check` in the deployment network.
3. Start the same configuration without `--check`.
4. Probe `GET /health` for process liveness and `GET /readiness` for a complete
   active executable graph.
5. Execute a representative authenticated query and subscription before
   accepting traffic.

Startup is fail closed for JWKS initialization, all source fetches, descriptor
binding, complete composition, authorization-catalog validation, and runtime
construction before the public listener binds. Do not treat liveness as
readiness.

### Starting without the role-scope catalogue

The optional role-scope catalogue is loaded at start but is deliberately not a
startup dependency. The router makes one attempt, bounded by `requestTimeoutMs`,
before the listener binds. If it fails, the router starts and retries in the
background until a load succeeds.

In that state `GET /readiness` answers 200, because the router serves everyone
whose token carries direct scopes. Only credentials with `authorization_roles`
are refused: HTTP 503, or close code `4401` at WebSocket `connection_init`.
Requests are refused at once rather than held until a retry finishes.

The router logs the warning `starting without a role-scope catalogue` once at
start for each provider, `public` or `administrative`, that has none. The first
attempt runs before logging is set up, so this warning does not name the reason.
Each failed retry logs `role-scope catalogue could not be loaded` with the
reason, the provider's audiences and the retry delay. A successful load after
failures logs `role-scope catalogue loaded after failed attempts` at `info`.

`--check` succeeds without the catalogue, but prints the same `could not be
loaded` warning, with its reason, to standard error.

The optional admin listener provides authenticated `GET /_router/status`,
`GET /_router/metrics`, `POST /_router/refresh`,
`POST /_router/subgraphs`, and explicit removal of dynamic subgraphs. It
authenticates with its own provider, whose audience public tokens do not carry.
Dynamic registration and removal are process-local, and dynamic services must
re-register after restart. The admin endpoint refuses to remove a static
source; only the embedding host's `RouterHandle::remove_subgraph` can, and the
source returns after restart.

## Resource budgets

Production readiness requires choosing budgets from observed traffic rather
than merely raising defaults.

| Resource | Default budget | Operator signal |
| --- | ---: | --- |
| Public body / headers | 1 MiB / 64 KiB | GraphQL request errors and 4xx limit responses |
| Parser tokens / depth / fields | 10000 / 20 / 500 | GraphQL validation or limit errors |
| Cached operations | 1,000 entries for each cache, an estimated 512 MiB together | warning `operation caches exceeded their memory budget` |
| Public / subgraph deadline | 60 s / 30 s; more for operations with a [deadline rule](configuration.md#operation-deadlines) | request and subgraph error totals/latency |
| Connections per downstream host | 100 | subgraph latency and saturation |
| SDL response body | 2 MiB (`maxSdlBytes`) | unhealthy/rejected source status |
| Router descriptor body / extension payload | 2 MiB (`maxDescriptorBytes`, cap 16 MiB) / 1 MiB (`maxExtensionPayloadBytes`, cap 16 MiB) | unhealthy/rejected source status |
| Refresh attempts | 2 | refresh and composition totals |
| Authenticated WebSocket connections | 1024 | `router_websocket_connections`; close code 1013 when full at `connection_init` |
| Pending (unauthenticated) WebSocket connections | attempts/s × init deadline, capped at the connection limit (384) | `router_pending_websocket_connections`; HTTP 503 |
| WebSocket attempts | 128/s, one-second burst | HTTP 429 and `router_websocket_rejections_total` |
| Operations per WebSocket | 32 | operation limit errors |
| Subscription fan-out / upstream buffers | 32 / 1024 | Hive lagged/dropped counters |
| Client WebSocket message | 64 KiB | enforced in the frame codec before payload buffering; close code 4400 |
| WebSocket gateway result | 1 MiB (`subscriptions.maxResultBytes`, range 64 KiB–16 MiB) | `RESPONSE_TOO_LARGE` for that operation only (one-shot `next` + `complete`, or terminal subscription `error`); sibling subscriptions keep running. HTTP responses have no byte bound of their own. |
| WebSocket per-connection gateway result buffers | `maxResultBytes + 64 KiB` result buffer budget + `maxResultBytes + 64 KiB` private read buffer ceiling (approximate steady-state result buffers: **2 MiB + 128 KiB** per connection / **2.125 GiB** at default 1 MiB and 1,024 connections; **32 MiB + 128 KiB** / **32.125 GiB** at the 16 MiB maximum; excludes the public read buffer and transport read-buffer growth slack, small unbudgeted control frames, pending pre-init sockets, transient peak copies while rewriting a `next` frame or draining queued frames from a prior read buffer, and engine-side execution memory as for HTTP) | `RESPONSE_BUFFER_EXCEEDED` for over-budget one-shots; `SUBSCRIPTION_CONTINUITY_LOST` for over-budget subscriptions; stalled socket closed with close code `1008` at the hard budget |
| Connection-init deadline | 3 s | close code 4408 |
| WebSocket idle / ping watchdog | 60 s idle / 30 s ping | server `Ping`; close code 4408 when unresponsive |
| Graceful drain | 10 s (`gracefulShutdownTimeoutSeconds`, at most 60 s) | shutdown duration and listener release |
| Byte route response size | 64 MiB per route | 502 `BYTE_ROUTE_RESPONSE_TOO_LARGE` and `router_byte_route_aborted_total` |
| Byte route concurrency / rate | 16 / 32 per second per route | 503 `BYTE_ROUTE_BUSY`, 429 `BYTE_ROUTE_RATE_LIMITED`, `router_byte_route_active_requests` |
| Byte route connect / idle / total | 5 s / 30 s / 15 min | 502, 504, and `router_byte_route_aborted_total` |

The authenticated router snapshot exposes request/error, cumulative downstream
latency, active graph version, WebSocket/subscription gauges, refresh,
composition, rejection, authorization-denial, and health values.
`router_websocket_send_failures_total` counts best-effort WebSocket close and
completion messages that failed because the peer had already gone. A steady
rise points at abrupt client or private-endpoint disconnects; no payload or
peer detail is recorded.
When byte routes are configured, `GET /_router/metrics` also reports six
objects keyed by route prefix: `router_byte_route_requests_total` (every
request a route claims), `router_byte_route_rejected_total` (refused before
contacting the upstream), `router_byte_route_upstream_errors_total` (router
error after contacting it: unreachable, timed out, invalid, or declared too
large), `router_byte_route_aborted_total` (body ended before completion),
`router_byte_route_bytes_total` (body bytes handed to clients), and the gauge
`router_byte_route_active_requests`. A router with no byte routes omits all
six keys rather than reporting empty objects or zeros. The optional
Hive Prometheus exporter adds execution histograms and the pinned subscription
counters
`hive.router.subscriptions.clients.lagged_messages_total` and
`hive.router.subscriptions.subgraphs.dropped_messages_total`.
Set `telemetry.prometheus.omitOperationName` to drop the client-chosen
operation-name attribute from the exported HTTP server and cost metrics; the
default keeps it for existing dashboards.
Embedding hosts can also read `role_scope_stale_serve_total`,
`role_scope_stale_refusal_total`, and `role_scope_refresh_failure_total` from
the JWKS provider. Alert on any increase: stale serves mean the catalogue is
not refreshing, and refusals mean role-bearing requests are failing because a
stale snapshot passed `maximumStalenessSeconds`. Both emit rate-limited warning
logs; refresh failures log a redacted reason without URLs or header values.

### Public HTTP server defaults

These limits come from the pinned engine (Hive 0.3.27 on ntex 4.11) and are not
configurable through the router. Where ntex 4 or Hive 0.3 changed a default, the
router sets the earlier value itself (`src/transport.rs` and
`build_hive_config`). Tests pin the stalled-head, GET-mutation, batching,
long-`GET`-target, and client-disconnect behaviour.

- A request head must start arriving within 1 second and keep arriving at
  256 bytes per second or more, for at most 16 seconds. A stalled head is
  closed.
- Idle keep-alive connections close after 5 seconds.
- The request-head parse buffer is 64 KiB, so a `maxRequestHeaderBytes` above
  64 KiB is effectively capped there.
- The body read has no separate rate limit. It is bounded by
  `maxRequestBodyBytes` and by `publicRequestTimeoutMs`, which covers the whole
  handler, including the body read.
- `GET` serves queries only. A mutation over `GET` fails with
  `MUTATION_NOT_ALLOWED_OVER_HTTP_GET`. A JSON array body (request batching) is
  refused.
- HTTP/1 parsing is strict. A request with a missing, empty or repeated `Host`,
  or with unencoded non-ASCII characters in its target, gets HTTP 400. An
  unsupported transfer coding gets HTTP 501. Repeated header fields each count
  towards the limit of 96 headers. A higher minor version, such as `HTTP/1.2`,
  is served as HTTP/1.1. Valid chunked trailers are read and dropped; they never
  become headers.
- A client that closes its connection cancels the operation it was waiting for,
  including the subgraph requests in flight. Closing only the sending side of
  the connection has the same effect. Request headers, including `Upgrade`, do
  not change this.
- Public HTTP GraphQL responses and subgraph responses have no byte limit of
  their own; `publicRequestTimeoutMs` and `subgraphRequestTimeoutMs` bound them.
  Only the WebSocket gateway enforces `subscriptions.maxResultBytes` (default
  1 MiB, up to 16 MiB). Subgraph URLs are deployment-owned or trusted
  registrations.

## Reload and recovery

A refreshed router descriptor must keep the subgraph ID its source was
admitted with. A changed ID fails that source's refresh and keeps its
last-known-good input; restart the router to accept a new identity.

Polling uses conditional ETags. A changed source is composed with every other
active last-known-good source and published only after the complete runtime and
authorization catalog validate. A fetch timeout, unavailable source, invalid
descriptor, composition error, or runtime error marks status but does not
remove the active source. Use explicit removal only for an intended topology
change.

Refresh rounds run one at a time, but a round holds no lifecycle lock while it
fetches. A slow or unreachable schema endpoint delays only the next round; it
never blocks GraphQL execution, status, removal, or registration. A source
removed or re-registered while a round fetches keeps that newer decision, and
the round discards its result for that source.

For a rejected candidate, inspect the sanitized admin status, repair the source,
and use the authenticated refresh operation or wait for the next poll. The
same unchanged rejected fingerprint is not recomposed repeatedly.

## WebSocket reconnect behavior

Clients use `graphql-transport-ws` and place one bearer in
`connection_init.payload.authorization` (or its `headers` object). There is no
in-place token replacement. Legacy `subscriptions-transport-ws` (`graphql-ws`)
is not supported; requests without the supported subprotocol close with 4406.

- `1001` with the reason `"Router is shutting down"`: the router is shutting
  down. Reconnect, subscribe again and refetch state. A query or mutation
  without an answer before this close did not run, unless you cancelled it, so
  you can send it again. Check the reason: a proxy in between can also close
  with `1001`, and then the outcome is unknown.
- `1008`: the connection filled its `maxResultBytes + 64 KiB` result buffer
  budget while stalled (`"Response buffer exceeded"`). The router encodes the
  `Close` frame into reserved budget headroom and forcibly tears down the
  transport after the 1-second close grace period if the peer does not read.
  Drain reads faster and reconnect.
- `4401`: credential expired, invalid, or revoked after key rotation; obtain a
  valid token and open a new connection.
- `4408`: `connection_init` deadline or idle watchdog elapsed; send
  `connection_init` within the configured deadline, answer server `Ping` frames
  with `Pong`, and reconnect.
- `4406`: request the `graphql-transport-ws` subprotocol.
- `4409`: do not reuse an active operation ID. Duplicate-ID detection precedes
  payload validation; the connection closes and all its operations are retired.
- HTTP `429`: honor `Retry-After`, add jitter, and increase exponential
  backoff. Do not immediately reconnect.
- `SUBSCRIPTION_CONTINUITY_LOST`: frames were dropped or skipped. The sanitized
  `error` is terminal: resubscribe and refetch authoritative state; no replay or
  trailing `complete` is provided. The connection remains usable.
- `SUBSCRIPTION_SCHEMA_RELOAD`: the selected graph retired; the `error` frame is
  terminal. Open a fresh connection and resubscribe without waiting for `complete`.
- `SUBSCRIPTION_AUTHORIZATION_CHANGED`: a refreshed role-scope catalogue changed
  the connection's effective scopes. The `error` is terminal; resubscribe on the
  same connection, which is authorized against the new scopes.
- `UNAUTHENTICATED` on a role-bearing connection: the role-scope catalogue is
  past its maximum staleness. Subscriptions end; retry operations after backoff
  on the same connection once the catalogue recovers.
- `RESPONSE_TOO_LARGE`: the projected result exceeded the configured
  `subscriptions.maxResultBytes` WebSocket gateway result bound (default 1 MiB,
  up to 16 MiB; HTTP responses have no byte bound of their own). A one-shot
  operation receives a `next` frame with this error followed by `complete`; a
  subscription receives a terminal `error` frame and ends (earlier queued valid
  events for that subscription are delivered in order before the error unless
  the queue is already full, in which case the error is sent immediately and
  queued frames for that subscription are dropped). The internal transport is
  not reset, and sibling operations and the connection remain usable.
- `RESPONSE_BUFFER_EXCEEDED`: buffering the one-shot result would exceed the
  `maxResultBytes + 64 KiB` per-connection result buffer budget (queued
  subscription frames plus unsent public-socket write-buffer bytes). Drain
  reads from the socket and retry the operation.
- `ROUTER_SHUTTING_DOWN`: the operation arrived during a shutdown and did not
  run. Open a new connection and send it again.
- `INTERNAL_SERVER_ERROR`: the operation failed unexpectedly. The connection
  remains usable unless it closes with `1011`. Do not repeat a mutation before
  you have checked its effect.
- `SERVICE_UNAVAILABLE` or `1011`: back off, query authoritative state, and
  reconnect. Missed events are not replayed.

Use jittered exponential backoff and refetch state after any gap. A subscription
is a notification channel, not the system of record.

An operation-scoped subgraph subscription failure produces terminal `error` (or a
`next` frame carrying GraphQL errors followed by `complete`) for that operation ID.
After protocol `error`, no further frames, including `complete`, follow for that
operation. Its state is released and the client may reuse the ID. It does not close
the public socket or unrelated sibling operations. Loss of the private graph
bridge is connection-scoped and closes the public socket with 1011. The first
terminal cause wins, so a client frame/protocol failure is not replaced by a
secondary bridge close.

Router-owned loss is local. The bridge queue holds subscription frames only
(stored as raw UTF-8 `next` payloads) and is bounded by both frame count
(`broadcastCapacity.clamp(32, 4096)`) and a shared `maxResultBytes + 64 KiB`
per-connection result buffer budget covering queued subscription frames plus
unsent public-socket write-buffer bytes (excluding the separate
`maxResultBytes + 64 KiB` private engine-to-gateway read buffer ceiling). A
frame-count or byte-budget overflow when enqueueing a subscription frame
retires only the subscription identified by that frame with
`SUBSCRIPTION_CONTINUITY_LOST`. When dequeuing a subscription frame to write to
the public socket, a byte-budget overflow retires all active subscriptions on
that connection with `SUBSCRIPTION_CONTINUITY_LOST`. One-shot query/mutation
results and connection controls bypass the subscription queue, and one-shot
results check the same `maxResultBytes + 64 KiB` per-connection byte budget
before buffering, refusing only that operation with `RESPONSE_BUFFER_EXCEEDED`
(`next` + `complete`). Brief read pauses that stay within the budget do not
retire subscriptions or refuse one-shots. If a stalled client reaches the hard
budget (leaving only the 64-byte close-frame headroom), the gateway closes that
connection with WebSocket close code `1008` (`"Response buffer exceeded"`) and
forcibly tears down the transport after 1 second if the peer never reads.
Neither path publishes a runtime loss signal or affects other connections.
Operation classification uses the executable AST and `operationName`; requests
without an explicit, unambiguous operation fail before execution.

Hive 0.3.27's synchronous dropped/lagged metric calls are observed directly,
independently of exporters, sampling, or polling intervals. Exported metrics are
preserved. The router hands off an out-of-band per-operation continuity binding
on the authenticated private WebSocket bridge (consuming no WebSocket frame or
authorization-projection bytes) and binds it to Hive's per-operation
`REQUEST_IDENTIFIERS` task scope before GraphQL parsing. `subscribe` handoffs on
one public WebSocket socket are serialized until Hive claims the binding in
`on_graphql_params` (bounded by `connectionInitTimeout`; a stalled handoff fails
closed with `SUBSCRIPTION_CONTINUITY_LOST` and frees the gate, and a pipelined
`complete` cancels a queued `subscribe` before it reaches Hive). Any
subscription on the supported private-bridge path that arrives without an active
continuity binding is refused fail-closed with HTTP `503` /
`SUBSCRIPTION_CONTINUITY_LOST` before planning or execution rather than falling
back to the runtime-wide epoch:

- Client WebSocket broadcast lag
  (`hive.router.subscriptions.clients.lagged_messages_total`, across HTTP SSE,
  HTTP multipart, and WebSocket subgraphs) and HTTP SSE / multipart subgraph
  buffer drops (`hive.router.subscriptions.subgraphs.dropped_messages_total`)
  execute inside Hive's `RequestTaskScope` and are attributed to that exact
  subscription operation. Only the affected operation terminates with
  `SUBSCRIPTION_CONTINUITY_LOST` (including on a quiet tail); sibling
  operations, unrelated subscribers' WebSockets, and new subscription admission
  are unaffected. Weak-reference tombstones absorb trailing drops from the
  already-terminated task until Hive tears it down.
- HTTP-client broadcast lag is excluded because it cannot skip frames for
  WebSocket receivers.
- Losses emitted outside any bound `REQUEST_IDENTIFIERS` scope — notably Hive
  0.3.27's WebSocket-subgraph executor drainer, which does not capture
  `RequestTaskScope` (tracked upstream in
  [`graphql-hive/router#1882`](https://github.com/graphql-hive/router/issues/1882))
  — fail closed through the runtime-wide fallback: active **subscriptions** on
  the runtime are invalidated and new subscription admission pauses until the
  counters have been quiet for one second. Queries and mutations are never
  terminated by continuity loss.

Clients should use jittered backoff, then resubscribe and refetch. Quiet active
streams are notified without waiting for a later source frame. Operation
generations suppress all frames after error.

Residual denial-of-service consideration: for subgraphs that use WebSocket
subscriptions, an upstream executor-buffer overflow in pinned Hive 0.3.27 still
reaches the unattributed fallback until upstream propagates request/operation
identity into its WebSocket drainer ([#548](https://github.com/Dastari/graphql-orm/issues/548)).
Enforce connection/operation limits, rate-limit subscription starts at ingress,
use jittered reconnect backoff, alert on dropped/lagged counters, and isolate
untrusted WebSocket-subgraph subscription workloads in separate router instances
where necessary.

Hive's executor and fan-out buffers remain bounded and configurable. Raising
capacities can absorb bursts but is not a continuity guarantee. Keep alerting on
both counters and tune budgets from observed traffic. The adapter is tested
against the pinned counters; revalidate those hooks before upgrading Hive.
This terminal-error contract covers the public `graphql-transport-ws` gateway,
which is the only subscription transport.

### HTTP subscription requests

Since 0.10.0 the public HTTP path refuses subscriptions. Hive can negotiate
`text/event-stream`, `multipart/mixed` and Apollo multipart streams, including
over GET. Those streams would skip the gateway's mandatory bearer, expiry
teardown, attempt limiter and continuity signalling, as well as execute-time
authorization (GHSA-3qf7-j9r6-6qv3). A subscription that does not arrive
through the gateway's authenticated private endpoint gets HTTP 400 with a
plain JSON GraphQL error:

```json
{"errors":[{"message":"subscriptions are not supported over HTTP; use the graphql-transport-ws WebSocket endpoint","extensions":{"code":"SUBSCRIPTIONS_NOT_SUPPORTED"}}]}
```

A router without `subscriptions` configured has no gateway. It sends the same
status and code with the message `subscriptions are not enabled on this router`.

The refusal comes after parsing and before validation, planning or upstream
work. It does not depend on `Accept`, method, credentials or a sub-path of the
GraphQL path. A document is
refused when any operation it could select is a subscription, so use
`operationName` to run a query from a mixed document. Queries and mutations over
HTTP are unaffected. Clients that see this code must switch to
`graphql-transport-ws` rather than retry. The HTTP continuity exposure noted in
[#437](https://github.com/Dastari/graphql-orm/issues/437) no longer applies.
Its upstream request for an operation-scoped Hive loss hook is now
[#548](https://github.com/Dastari/graphql-orm/issues/548).

A successful one-shot query or mutation over WebSocket emits `next` and then
`complete` with the original ID. Retire that ID on `complete`. If the socket is
lost after a mutation was sent but before `complete`, treat its outcome as
uncertain: do not replay it automatically unless the application has an
idempotency contract. An oversized serialized message is a connection-level
failure; move bulk data to bounded HTTP or chunk it below 64 KiB rather than
retrying the same frame.

## Startup hand-off and ownership

Hive 0.3.27 registers plugins by type and builds each one from serialisable
configuration only, so it cannot be given a prepared instance. The router
therefore passes each prepared runtime (graph lifecycle, authentication
providers, request limits, persisted documents) to its Hive plugin through a
process-wide `PLUGIN_RUNTIMES` registry in `server.rs`. This is an accepted
design, scoped as follows:

- The plugin configuration carries only a process-unique `runtime_id`. The
  plugin removes its entry in `on_plugin_init`, so the entry exists only
  between registration and Hive initialization.
- A drop guard removes an unclaimed entry if startup fails or its future is
  cancelled. A poisoned lock is recovered, because the map holds no invariant
  that a panic could break.
- Several routers can start in one process without sharing state: each has its
  own ID and removes only its own entry.
- Nothing in the registry is reachable after startup. The running plugin owns
  its runtime.

The registry is removed only if Hive gains a supported way to inject prepared
state into a plugin, such as a stateful factory or an instance registration.
Until then the router does not refactor it.

## Unexpected panics

A panic is a defect, in the router, in its engine or in code the host supplies.
The router contains it as follows:

- **HTTP request:** the client receives 500 with the code
  `INTERNAL_SERVER_ERROR`. The connection closes if the router had not read the
  whole request body, as for [any other early
  answer](#connections-after-an-early-answer). A response that is already being
  sent ends early instead.
- **WebSocket operation:** the client receives an `error` or `next` message with
  the same code. The answer can take about 10 seconds while other operations run
  on the connection. A failure while the engine handles one event of a
  subscription can end that subscription with a normal `complete` instead.
- **The gateway's private connection to the engine:** if it is lost, its
  subscriptions end with `SUBSCRIPTION_CONTINUITY_LOST` and the router opens
  another one. A connection replaces its private transport up to three times
  before closing with `1011`, and the client should connect again; each period
  of at least 60 seconds (or `idleTimeoutMs`, whichever is longer) without a
  failure restores one replacement.
- **Authentication or supervision of a WebSocket connection:** the connection
  closes with `1011`, because its authority can no longer be checked.
- **Background work:** the refresh of schemas or keys is tried again at its next
  interval.

Each contained panic logs the error event `recovered from an unexpected panic`
with the `stage` that failed. An operation that ended inside the engine can log
`a WebSocket operation ended without a result` or `the private subscription
transport ended unexpectedly` instead. No event contains the panic message, which
can quote a document or a credential. The executable prints the source location
to standard error. Alert on these events, and report the stage and location.

Some limits remain:

- A host that embeds the crate owns the process-wide panic hook. Rust's default
  hook prints the panic message.
- A binary built with `panic = "abort"` ends at the first panic.
- A stack overflow or an exhausted memory limit is not a panic and ends the
  process.

### Unoptimized builds

Use release builds for every deployment. An unoptimized build needs a larger
stack. For local work, set `RUST_MIN_STACK=16777216`.

## Connections after an early answer

The router closes an HTTP connection when it answers before it has read the
request body, for example when it refuses the method, the credentials or the
size of a request. The answer then has the header `Connection: close`, and the
client sends its next request on a new connection. The same applies to a refused
WebSocket upgrade and to the administrative listener.

A small rest of the body is read first, so that the client can still receive the
answer. A connection whose request had no body, or whose body was read, stays
open.

## Shutdown

The executable catches `SIGTERM`, `SIGINT`, and `SIGQUIT`. An embedding host
starts the same shutdown by completing the future it passes to
`run_until_shutdown` or `run_until_shutdown_with_listener`. The router then:

1. Closes its listeners. New WebSocket upgrades on open connections get HTTP
   `503`, and new operations on open WebSocket connections get
   `ROUTER_SHUTTING_DOWN`. An HTTP client that already has an open connection
   can still get a request answered in the first moments of the shutdown.
   The router finishes such a request like any other.
2. Waits for the operations it accepted, for at most
   `gracefulShutdownTimeoutSeconds`: GraphQL requests, WebSocket queries and
   mutations, byte-route responses, administrative requests and private
   continuation queries. All workers keep running until the last one has ended,
   because they share subgraph connections. Subscriptions and idle connections
   do not extend this wait. Their WebSocket connections close with `1001`.
3. Stops background refresh tasks, flushes telemetry and invokes engine
   shutdown hooks.

An idle router stops in about a second or less. An operation that is still
running at the time limit is cut, and its client gets an error or a closed
connection. The subgraph may still complete a mutation that was cut, so check
its outcome before you send it again. Set the limit above the longest operation
you want to finish, up to 60 seconds. Longer operations, such as those with a
[raised deadline](configuration.md#deadlines-above-300-seconds), need a restart
at a time when none is running, for example after the load balancer has drained
this instance.

Send a hard termination only after a grace period longer than this limit.
Allow a few more seconds for the steps after the wait.

## Troubleshooting

- **Does not become ready:** run `--check`; verify JWKS reachability, every SDL
  and descriptor, descriptor fingerprints/operations, and full composition.
- **Active graph did not change:** compare observed and active fingerprints.
  Unchanged candidates are skipped; rejected candidates retain last-known-good.
- **Dynamic registration rejected:** verify service subject and exact trusted
  ID/name/origins, IP-literal execution origin, host/port/CIDR policy, and all
  DNS answers.
- **Client cannot tell whether a refused write ran:** enable
  [`refusalOutcome`](configuration.md#refusal-outcome). Each error of an
  operation the router refused before any subgraph request then carries
  `outcome: "refused"`; an error without it may come from execution, so the
  client treats it as unknown unless the subgraph sent its own `outcome`.
- **HTTP 200 with masked errors and null data.** Check the
  `graphql_orm_router::subgraph_errors` events for the request ID and subgraph.
  A non-null root field can cause the whole `data` value to become null. See
  [subgraph error configuration](configuration.md#subgraph-errors) for
  logging and client disclosure settings.
- **HTTP allowed by router but denied downstream:** expected defence in depth.
  Align protocol metadata and the authoritative subgraph guard; do not weaken
  the guard.
- **Subscription gaps:** inspect lag/drop metrics, reduce event rate or fan-out,
  increase bounded buffers only with memory evidence, and refetch state.
- **Byte route download fails:** a `graphql-orm-router-error` response header
  means the router refused or failed the request; its absence means the status
  and body came from the upstream. Compare `router_byte_route_upstream_errors_total`
  (unreachable, timed out, or declared too large) with
  `router_byte_route_aborted_total` (ended mid-body by the size limit, a
  timeout, or a client that stopped reading). Raise a limit only from observed
  file sizes and transfer times.
- **Metrics route unavailable:** admin JSON needs its exact bearer scope;
  Prometheus needs an explicitly configured distinct port and network access.
- **Operations fail during a restart:** compare how long they take with
  `gracefulShutdownTimeoutSeconds`, and the deployment's grace period with both.
- **SIGTERM exceeds budget:** inspect long-running requests and exporter
  shutdown, then keep the orchestration grace period above the configured
  drain timeout.

The generic release artifact remains subject to the distribution/license and
SBOM approval in ADR-0008; a passing runtime test is not that approval.

## Single-instance event limitation

Static query traffic may be replicated when every instance receives the same
configuration, but dynamic registry state and activation are not coordinated.
Generated process-local subgraph events do not fan out across multiple
write-capable subgraph instances. The initial event profile therefore requires
one active instance of each write/event-owning subgraph. There is no durable
queue, replay, exactly-once delivery, or shared router registry. Ordinary
queries against the authoritative store recover missed state.
