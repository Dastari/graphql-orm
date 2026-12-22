---
title: graphql-orm-router migration guide
kind: reference
status: active
owner: graphql-orm-router-maintainers
last_reviewed: 2026-12-22
review_by: 2027-02-07
supersedes: []
---

# graphql-orm-router migration guide

## 0.39.0 to 0.40.0: graceful shutdown finishes accepted operations (#1712)

**No action.** Upgrade the executable or refresh the consumer lockfile to
`graphql-orm-router` `0.40.0`. No setting or API changes. The time limit is
still `gracefulShutdownTimeoutSeconds`, and an idle router still stops promptly.

- Every worker of the router now keeps running until all accepted operations
  have ended or the time limit is reached. Before, a worker without work of its
  own stopped first and closed the pooled subgraph connections that it had
  opened, also while operations on other workers used them.
- Queries and mutations that a WebSocket connection already accepted finish
  too. The connection then closes with `1001`. Before, the shutdown did not
  wait for them. Subscriptions do not delay the shutdown.
- New WebSocket connections get HTTP `503` during a shutdown. A `subscribe`
  message on an open connection gets a terminal `error` with the code
  `ROUTER_SHUTTING_DOWN`. The router did not run that operation. Reconnect and
  send it again.
- `ContinuationClient::query` returns its error once the shutdown has started.
  Queries it accepted before that finish.

An operation that is still running at the time limit is cut, as before. Check
the outcome of such a mutation before you send it again. See
[Shutdown](docs/operations.md#shutdown).

## 0.39.0 to 0.40.0: operation deadlines above 300 seconds (#1711)

**No action.** Existing configurations keep their deadlines and the 300000 ms
limit. To allow a longer rule, upgrade to `graphql-orm-router` `0.40.0` first,
because older routers refuse the unknown setting. Then set
[`maxOperationDeadlineMs`](docs/configuration.md#deadlines-above-300-seconds)
to the longest `publicRequestTimeoutMs` you need, at most 1800000, or call
`RouterConfig::with_max_operation_deadline`. Before you do:

- Raise the timeouts of every proxy, load balancer and client in front of the
  router, and of the subgraph, above the new deadline.
- Plan restarts. A shutdown still cuts an operation that is running after
  `gracefulShutdownTimeoutSeconds`, which is at most 60.
- Check `maxSubgraphConnectionsPerHost`. Each long operation holds a client
  connection and a subgraph connection slot until it ends.

## 0.38.4 to 0.39.0 private continuation queries (#1673)

**No action.** Existing callers and subgraphs need no changes. To opt in,
update the router pin and lockfile to 0.39.0, implement the
[private exchange](README.md#private-continuation-queries) at the trusted
static endpoint and issue a client from the prepared router before serving.
The protocol descriptor and public GraphQL schema stay unchanged.

## 0.38.4 to 0.39.0: operation deadlines (#1678)

**No action.** Existing configurations keep their deadlines. To opt in,
upgrade the executable or refresh the consumer lockfile to `graphql-orm-router`
`0.39.0` and configure [operation deadlines](docs/configuration.md#operation-deadlines).
The same operation through an embedded continuation client keeps both
ordinary timeouts. Keep upstream proxy and client timeouts above the chosen
public deadline.
After a mutation timeout, check the write's outcome before considering a retry.

## 0.38.3 to 0.38.4: count comparing returned type lists (#1608)

**No action.** No API, configuration or message-format change. Refresh the
consumer lockfile with `graphql-orm-router` `0.38.4`.

Hive stores the list of object types that a field returns, and the list of
values of an enum, once in a table for the whole plan of the response, and finds
it again in each place by comparing it with every stored list of the same
length, member by member until one differs. The limit on planning cost now
counts those comparisons. The router works them out once for each interface,
union and enum when it builds the graph, as if every other list of the same
length in the schema were stored, and counts them in each place where a field
returns that type. Where an object type narrows the type that a field of an
interface returns, the field counts the narrower type's list when it is selected
on that object type.

Graphs in which many interfaces, unions or enums of the same size list nearly
the same members, such as many interfaces that the same object types implement,
take more steps for operations that return those types in many places. Some
such operations that earlier 0.38 releases accepted can be refused with
`OPERATION_LIMIT_EXCEEDED`, at the default `requestLimits.maxFields` as well as
at a raised one. On other graphs operations take the
same number of steps as before. The steps are still the same in every process
and after every supergraph reload, and the limits are unchanged.

## 0.38.2 to 0.38.3: WebSocket result-budget accounting and continuity-watch follow-ups (#1610)

**No action.** Refresh the consumer lockfile with `graphql-orm-router` `0.38.3`.
No API, configuration, or dependency change.

- Queued subscription `next` frames carrying a router document refusal are now
  restored to their `error` frame (and marked with `outcome: "refused"` when
  `refusalOutcome` is enabled) before charging the per-connection WebSocket
  result budget, and queued `error` and `complete` frames now always charge
  their re-serialized JSON length even when `refusalOutcome` is off, so queued
  reservations match the sent wire frame size.
- The WebSocket continuity watch now checks whether the connection is already
  `Closed` before each lost subscription ID and returns early instead of
  encoding frames after a `Close` frame.
- Clarifies in the `0.38.2` notes below and in `docs/configuration.md` that a
  `SUBSCRIPTION_CONTINUITY_LOST` frame that no longer fits in the
  per-connection result budget closes the socket with `1008` instead of being
  buffered past it (behaviour since `0.38.2`).

## 0.38.1 to 0.38.2: account for public IDs and held reserves on queued subscription terminal frames (#1603)

**No action.** Refresh the consumer lockfile with `graphql-orm-router` `0.38.2`.
No API, configuration, or dependency change.

- Queued subscription `error` and `complete` frames now charge the
  per-connection WebSocket result budget using the JSON-escaped client-visible
  operation ID length (including any `outcome: "refused"` markers when
  `refusalOutcome` is enabled, matching their release length) instead of the
  internal operation ID length.
- Their final pre-send budget check and the continuity watch's
  `SUBSCRIPTION_CONTINUITY_LOST` sends now both enforce the per-connection
  result budget and include held one-shot `complete` reserves so neither can be
  written into a held one-shot `complete` reserve or push buffered bytes past
  the per-connection budget; a `SUBSCRIPTION_CONTINUITY_LOST` frame that no
  longer fits in the per-connection budget now closes the socket with `1008`
  instead of being buffered past it (#1603).
- Ordinary small `next` events now skip JSON parsing in the WebSocket
  document-refusal restore path via a cheap byte pre-filter.

## 0.38.0 to 0.38.1: count listed object types once for each selected field (#1598)

**No action.** No API, configuration or message-format change. Refresh the
consumer lockfile with `graphql-orm-router` `0.38.1`.

The limit on planning cost that 0.38.0 added counted the object types below a
field for every copy that the plan makes of the field for one object type. Hive
lists them once for each field as it was selected, and again where it merges two
selections, so the router now counts them that way. Operations on interfaces
with hundreds of object types that select a field both for the interface and for
some of its object types use fewer steps. Some of them that 0.38.0 refused with
`OPERATION_LIMIT_EXCEEDED` at the default `requestLimits.maxFields` are
accepted.

Hive stores the nested `@skip` and `@include` condition of each field in each
place of the plan by comparing each part with every part stored before it. The
router now counts that with the square of the conditions around the field, so
fields under many nested conditional fragments take more steps than in 0.38.0.
Each object type that a field returns counts three steps in each place where
the field is planned instead of two, for the lookups Hive repeats there.
Operations whose fields return interfaces with hundreds of object types in many
places can take more steps than in 0.38.0.

The steps no longer depend on the order in which the router reads the fields of
a selection set, or on the order in which it holds the types of the supergraph,
so the same operation takes the same number of steps in every process and after
every supergraph reload. The limits themselves, and the refusal of operations beyond them, are
unchanged.

## 0.37.9 to 0.38.0: Hive Router 0.3.27 and ntex 4 (#1496)

Coming from 0.37.8 or earlier, apply
[0.37.8 to 0.37.9](#0378-to-0379-refuse-untyped-inline-fragments-in-introspection-and-raise-the-internal-websocket-result-limit-1596-1597)
first. Everything 0.37.9 added carries over unchanged to 0.38.0:
`subscriptions.maxResultBytes` (`SubscriptionConfig::with_max_result_bytes`,
default 1 MiB, 64 KiB to 16 MiB), the per-connection WebSocket result budget,
`RESPONSE_TOO_LARGE` for a single oversized result, `RESPONSE_BUFFER_EXCEEDED`
and `SUBSCRIPTION_CONTINUITY_LOST` when the budget is spent, close code `1008`
for a stalled socket, and the `400 GRAPHQL_VALIDATION_FAILED` refusal of
untyped inline fragments inside introspection selections.

**Action needed** if your program awaits `RouterConfig::prepare` or
`PreparedRouter::run*` on its own ntex runtime, if your clients send very large
operations on interfaces or unions or mutations with many root fields, if a
subgraph uses `@requires` on an entity type with more than one key, or if you run
clients, proxies or alerts described below; otherwise **No action**. Refresh the
consumer lockfile with `graphql-orm-router` `0.38.0`. No configuration or Rust signature changed.

1. **Move your own `ntex` dependency to 4.** A prepared router runs on the ntex
   runtime around it, and that must be the ntex the router is built with. Change
   `ntex = "3"` to `ntex = "=4.11.1"`. With ntex 3 still in place, the program
   either fails to compile (`ntex-io` 3.13), or compiles and gets a
   `RouterErrorKind::Runtime` error from `prepare()` or the `run` methods that
   names the fix. A plain Tokio program can await `prepare()`, for example to
   check a graph, but not the `run` methods. `graphql_orm_router::run` and
   `run_with_listener`, and the `graphql-orm-router` binary, start the right
   runtime themselves and need no change.
2. **Check hand-written HTTP clients, probes and proxies.** The listeners now
   refuse HTTP/1 requests that break the specification:
   - a missing, empty or repeated `Host` header: `400`
   - unencoded non-ASCII characters in the request target: `400`
   - `Transfer-Encoding: identity`: `400`; `gzip, chunked` and similar: `501`
   - a WebSocket upgrade that is not a `GET` with version 13 and both
     `Upgrade: websocket` and `Connection: upgrade`

   A request target over the limit now gets `414`; it was `431`. Repeated header
   fields now each count towards the limit of 96 headers (`431`).

   Two kinds of request that were refused before are now accepted. Valid trailers
   after a chunked body are read and dropped: they never become headers, so an
   `Authorization` trailer has no effect. A request line with a higher HTTP/1
   minor version, such as `HTTP/1.2`, is served as HTTP/1.1. If a proxy in front
   of the router relies on the router to refuse either, refuse it in the proxy.
3. **Check `Accept` headers.** A request whose `Accept` header rules out every
   response type the router can send gets `406` with the code `NOT_ACCEPTABLE`
   instead of `415` with `UNSUPPORTED_CONTENT_TYPE`.
   Quality values and wildcards follow RFC 9110. A query or mutation sent with
   `Accept: text/event-stream` or `multipart/mixed` now returns data.
4. **Check alerts that match error text.** The router now refuses a missing or
   null required input field, a `@oneOf` input with the wrong number of fields,
   and a nested scalar of the wrong type, with the code `BAD_USER_INPUT`. The
   subgraph refused these before, with its own wording. The wording for a
   missing or invalid variable changed too; its code did not. An `ID` variable
   sent as a JSON integer is now accepted, as the GraphQL specification allows.
   An error from an entity fetch no longer has a `path` beginning `_entities`,
   because the client never asked for that field; read `extensions.affectedPath`
   and `extensions.service` instead.
5. **Check tight subgraph timeouts.** `subgraphRequestTimeoutMs` now also covers
   the wait for a free connection and reading the response body. Raise it if a
   slow, large subgraph response used to finish after the limit.
6. **Check subgraph stubs and probes.** An operation that asks only for
   `__typename` is answered by the router without calling a subgraph. Use a real
   field to check that a subgraph is reachable. An operation whose fields are all
   removed by `@skip` or `@include` returns `{"data":{}}`; it used to fail with
   `QUERY_PLAN_BUILD_FAILED`. Every subgraph request now carries
   `accept: application/graphql-response+json, application/json;q=0.9`, so a
   subgraph that negotiates may answer with the first type.
7. **Expect two maintenance notices in audits.** ntex 4 depends on `backoff`
   0.4.0 (RUSTSEC-2025-0012) and, through it, `instant` 0.1.13
   (RUSTSEC-2024-0384). Both are unmaintained notices, not vulnerabilities.
   Findings for `jsonwebtoken` 11, `rsa` 0.9.10, `crypto-bigint` 0.5.5,
   `curve25519-dalek` 4.1.3 and `quick-xml` 0.39.4 leave the router's graph.
   This workspace records both as accepted, with a review date, because neither
   Hive nor the router uses the reconnect helper that needs them. A consumer that
   audits its own lockfile needs its own decision.
8. **Run your largest operations against 0.38.0, also with default limits.**
   The router has a new limit on planning cost. Hive copies a fragment on an
   interface or union for each object type, and Hive 0.3 also compares the
   copies of each field. An operation that nests selections on interfaces or
   unions several levels deep therefore takes much longer to plan than its size
   suggests. The router now counts that cost before planning. An
   operation beyond the limit is refused with 400 `OPERATION_LIMIT_EXCEEDED` and
   the message "GraphQL operation exceeds the size limit for expanded
   fragments".
   - **What counts for fragments:** what is in a fragment on an interface or
     union, for each of its object types, also where the copy is dropped again
     because it contains a fragment for another object type. A conditional
     fragment inside another one is copied once more for each level. Each
     selection set on an interface also counts for its number of object types.
   - **What counts for fields:** the number of copies of the same field, squared,
     times the object types and the variable `@skip` and `@include` conditions
     around them. A condition counts about ten times as much as an object type.
     A field inside a fragment on an interface or union also counts for the
     object types of that fragment, and a field that returns an enum for each of
     the enum's values.
   - **Default:** 50 million steps, for a `requestLimits.maxFields` up to 500.
   - **To raise it:** raise `maxFields`. Each field above 500 allows 100,000
     steps more, up to 150 million at 1,500. The limit has no setting of its
     own, and a lower `maxFields` does not lower it. At 150 million steps the
     slowest operation the router accepts can take up to about three times as
     long to plan as at the default; size the router's CPU for that before you
     raise `maxFields`.
   - **Memory:** the router also estimates the memory Hive takes to expand the
     fragments and to plan the response, and refuses an operation that would
     need more than 250 MB for either. This bound is fixed: `maxFields` does not
     raise it. The estimate errs high, so the memory an accepted operation
     takes stays below it.
   - **To stay below it:** nest fewer levels on interfaces, name the object types
     you need, put one condition on a field instead of on each level, or split
     the operation.

   **Mutations** have a limit of their own. Hive 0.3 plans every way through the
   subgraph requests of the root fields, which run one after another. A mutation
   can have about 17 root fields that each need two further requests at the same
   time, or 11 that need three. Root fields that need at most one hardly count.
   Split a larger mutation; `maxFields` does not raise this limit. The message is
   "GraphQL mutation has too many root fields that need several subgraph
   requests".

   See [request and WebSocket limits](docs/configuration.md#request-and-websocket-limits).
   Selecting `__typename` at the top of a query or mutation no longer counts
   towards `maxFields`.
9. **Look for `@requires` on entity types with more than one key.** An operation
   that selects a `@requires` field of such a type is now refused with 400
   `OPERATION_LIMIT_EXCEEDED` and the message "GraphQL operation selects a field
   with @requires on a type with more than one key". Hive 0.3.27 cannot plan
   these reliably. Collect the `@key` directives of the type from all subgraphs;
   it has more than one key if they do not all have the same `fields` text:
   - different keys: `@key(fields: "id")` in one subgraph and
     `@key(fields: "sku")` in another
   - several keys, also if every subgraph declares the same ones
   - one key in another order: `"id sku"` in one subgraph and `"sku id"` in
     another
   - a second key with `resolvable: false`

   Declare the same single key, written the same way, in every subgraph, or
   resolve the field without `@requires`. If you can do neither, stay on the
   0.37 releases. Types with one key and the other fields of the type are not
   affected.
10. **Expect a new fingerprint if your graph has unions.** The composed graph now
   names the subgraphs of each union, which Hive 0.3 needs to plan fields that
   return one.
11. **Check non-conforming WebSocket clients.** A one-shot operation refused by
   the router's parse hook (for example, exceeding `maxFields` only after
   normalization) now receives a single terminal `error` frame and no
   `complete`, instead of `next` with the error followed by `complete` as in
   0.37.9 (see [request and WebSocket limits](docs/configuration.md#request-and-websocket-limits)).
   Because `graphql-transport-ws` treats `error` as terminal, only
   non-conforming clients that wait for a trailing `complete` are affected.

Hosts that also depend on `hive-router` directly must move to `=0.3.27`.

## 0.37.8 to 0.37.9: refuse untyped inline fragments in introspection and raise the internal WebSocket result limit (#1596, #1597)

**Action needed if** WebSocket clients pipeline more than about 1 MiB of query
or mutation results per connection over slow links, or need single WebSocket
results above 1 MiB: raise `subscriptions.maxResultBytes` (or
`SubscriptionConfig::with_max_result_bytes`, up to 16 MiB), and make clients
retry on `RESPONSE_BUFFER_EXCEEDED` and reconnect on close code `1008`. **No
action** otherwise. Refresh consumer lockfiles with `graphql-orm-router`
`0.37.9`. HTTP GraphQL responses are unchanged and have no byte bound of their
own. No dependency change.

Client-visible behavior changes:

- **Untyped inline fragments inside introspection selections (#1596):**
  Previously, an introspection query containing an untyped inline fragment
  (`... { ... }`) anywhere inside a `__schema` or `__type` selection (directly,
  through aliases, inside nested introspection fields, or via named fragments
  spread into the selection) panicked during engine normalization and returned
  HTTP 500 `INTERNAL_SERVER_ERROR` or a WebSocket error. The router now refuses
  these operations before normalization with HTTP 400
  `GRAPHQL_VALIDATION_FAILED` (`"GraphQL introspection inline fragments must
  include a type condition"`) or a `graphql-transport-ws` `error` frame carrying
  the same message and code, without panicking. Clients that write inline
  fragments inside introspection selections must include a type condition (for
  example `... on __Schema` or `... on __Type`) or use named fragments; valid
  introspection queries, including typed inline fragments, named fragments, and
  untyped inline fragments outside introspection, are unchanged.
- **Configurable WebSocket gateway result bound (`subscriptions.maxResultBytes`)
  and per-connection result buffering (#1597):** Previously, the internal
  engine-to-gateway WebSocket connection reused
  `subscriptions.maxClientMessageBytes` (at most 64 KiB), causing any WebSocket
  result of 64 KiB or more (such as full introspection of a large schema) to
  fail with `INTERNAL_SERVER_ERROR` and terminate sibling subscriptions on the
  same connection with `SUBSCRIPTION_CONTINUITY_LOST`. The WebSocket gateway
  now enforces an independent configurable `subscriptions.maxResultBytes` bound
  (default **1 MiB**, valid range **64 KiB** to **16 MiB**, reported by
  `--check`; HTTP GraphQL responses are unchanged and have no byte bound of
  their own). An approximate pre-projection check (`maxResultBytes +
  clamp(maxResultBytes / 16, 64 KiB, 1 MiB)`, allowing 64 KiB slack at the
  1 MiB default) refuses oversized one-shot responses early—counting
  planning-only fields such as entity `__typename`, unselected keys, and
  `@requires` inputs, so results with many joined entities can be refused
  somewhat below `maxResultBytes`—the gateway enforces the exact
  `maxResultBytes` bound on every received frame for both one-shot results and
  subscription events, and engine frames above the `maxResultBytes + 64 KiB`
  internal frame buffer ceiling are drained on the fly without buffering or
  resetting the internal connection. Results up to `maxResultBytes` are
  delivered without disrupting other subscriptions; any one-shot result or
  subscription event over `maxResultBytes` fails for that operation only with
  `RESPONSE_TOO_LARGE` (one-shot `next` + `complete`, or terminal subscription
  `error`, with earlier queued valid events for that subscription delivered
  first unless the queue is full) while sibling subscriptions keep running.
  Per-connection gateway result buffering (queued raw-byte subscription frames
  plus unsent public-socket bytes) is capped by a `maxResultBytes + 64 KiB`
  byte budget alone rather than the ~16 KiB socket write-backpressure watermark
  used in 0.37.8: a client that pauses briefly while a large result drains now
  keeps its subscriptions instead of losing them at ~16 KiB unsent, while
  exceeding the budget refuses over-budget one-shots with
  `RESPONSE_BUFFER_EXCEEDED`, retires subscriptions with
  `SUBSCRIPTION_CONTINUITY_LOST`, and closes a stalled socket at the hard
  budget with WebSocket close code `1008` (`"Response buffer exceeded"`).
  Counting the gateway's result buffers (the result buffer budget plus the
  separate `maxResultBytes + 64 KiB` private read buffer ceiling) gives an
  approximate steady-state result-buffer bound of **2 MiB + 128 KiB** per
  connection (**2.125 GiB** at default `maxConnections = 1,024`) at the 1 MiB
  default, or **32 MiB + 128 KiB** per connection (**32.125 GiB** at 1,024
  connections) at the 16 MiB maximum; this excludes the public read buffer and
  read-buffer growth slack, small unbudgeted control frames, pending pre-init
  sockets, transient peak copies (frame rewrite and queued frames sharing a
  prior read buffer), and engine-side execution memory inside Hive (as for
  HTTP).
  `subscriptions.maxClientMessageBytes` continues to limit incoming client
  messages unchanged.

See [request limits](docs/configuration.md#request-and-websocket-limits) and
[WebSocket and subscription limits](docs/configuration.md#websocket-and-subscription-limits).

## 0.37.7 to 0.37.8: count fragments on interfaces and unions before planning

**No action** for a deployment with the default `requestLimits`. No API,
configuration, dependency or message-format change. Refresh consumer lockfiles
with `graphql-orm-router` `0.37.8`.

A fragment on an interface or union is copied for each of its object types, also
where most of those copies are dropped again. A field that is selected both for
every object type and for one of them is planned for each object type, with
everything below it. Both multiply when they are nested. The router now counts
this work and estimates the memory it takes before planning, next to the
expanded size that it counted already, and refuses an operation beyond the limit
with the same 400 `OPERATION_LIMIT_EXCEEDED` response and message ("GraphQL
operation exceeds the size limit for expanded fragments"), or an `error` message
over the WebSocket gateway.

Run your largest operations against 0.37.8 before you upgrade in these cases:

- **Your graph has interfaces or unions with many object types,** and clients
  nest conditional fragments on them several levels deep, or select the same
  nested objects both for the interface and for one of its object types.
- **You raised `requestLimits.maxFields` above 1,500.** The setting is still
  accepted and still limits the normalized operation, but the new limit on steps
  stops growing there. The one on memory does not grow with it.

If an operation is refused, any of these brings it within the limit:

- Name the object types a fragment is for, instead of the interface or union.
- Use fewer fragments with `@include` or `@skip` inside each other. Put the
  condition on the innermost fragment or field.
- Select a nested object once for the interface, instead of once there and again
  in a fragment on one object type.
- Split the operation.
- Raise `requestLimits.maxFields`. Each field above 500 adds to the limit on
  steps, up to 1,500. This does not help an operation that is beyond the limit on
  memory.

See [request limits](docs/configuration.md#request-and-websocket-limits).

## 0.37.6 to 0.37.7: build without Hive Laboratory or npm (#1578)

**No action.** No API, configuration, or client-facing runtime change. Refresh
consumer lockfiles with `graphql-orm-router` `0.37.7`.

What changes for builders:

- **No Node.js or npm required.** `graphql-orm-router` now enables
  `hive-router`'s `graphiql` feature, so `hive-router`'s build script returns
  without running `npm install` or generating the unused Laboratory bundle.
  Build environments and CI images that only installed Node.js or npm for the
  router build no longer need them.
- **Smaller binary.** Leaving out the Laboratory page and bundled Monaco
  workers reduces the release `graphql-orm-router` executable by about
  20.6 MiB.

Unchanged for operators and clients: `"laboratory": {"enabled": false}` stays
in effect, so browser `GET` requests to `/graphql` and `/` return the same
non-HTML responses and serve neither Laboratory nor GraphiQL.

## 0.37.5 to 0.37.6: load the role-scope catalogue at start (#1573)

**No action.** No API, configuration, dependency, or wire-format change. Refresh
consumer lockfiles with `graphql-orm-router` `0.37.6`. Only `auth-agql` builds
with `roleScopeCatalogue` behave differently.

Earlier routers fetched the catalogue when the first request needed it, and
refused that request. Now the router loads the catalogue at start, after the
signing keys and before it opens its listener, so the first request from a user
whose permissions come only from authorization roles is served.

What an operator can newly meet:

- **A longer start while the catalogue is slow or down.** The router makes one
  attempt and waits for it at most `requestTimeoutMs` (5 seconds by default),
  then starts without the catalogue. A separate administrative provider with its
  own catalogue adds its own attempt. `--check` makes the same attempt. If the
  catalogue is unavailable, it prints a warning to standard error and succeeds.
- **A warning `starting without a role-scope catalogue`.** The first load failed
  and role-bearing credentials are refused until a retry succeeds.
- **Catalogue requests without role traffic.** After a failed first load, the
  router retries on its own, from `retryBackoffSeconds` up to
  `maximumRetryBackoffSeconds` apart, until a load succeeds.
- **`role_scope_refresh_failure_total` can rise during start.** A failed first
  load counts like any other failed refresh.

Unchanged: `/readiness` does not depend on the catalogue. Until a load succeeds,
role-bearing credentials are refused (HTTP 503, WebSocket close `4401`) and
credentials with only direct scopes are served. See
[starting without the catalogue](docs/operations.md#starting-without-the-role-scope-catalogue).

## 0.37.4 to 0.37.5: inherit workspace dependencies (#1539)

**No action.** Moves repeated inline manifest dependencies to
`{ workspace = true }` with identical resolved dependencies, features, and
equivalent packaged manifest requirements. No API, configuration, or
wire-format change.

## 0.37.3 to 0.37.4: router cache and panic-containment follow-ups (#1551)

**No action.** No API, configuration, dependency, or wire-format change.
Refresh consumer lockfiles with `graphql-orm-router` `0.37.4`.

- A long-lived WebSocket connection now restores one private-transport
  replacement (out of 3) for each quiet period of at least 60 seconds (or
  `idleTimeoutMs`, whichever is longer) without a failure. Connections that
  keep failing still close with `1011`. See
  [unexpected panics](docs/operations.md#unexpected-panics).
- Already-measured parsed documents stay cached instead of being re-parsed
  after a contained panic in cache-memory accounting, and an entry whose size
  measurement panics is removed so the round continues enforcing the budget.

## 0.37.2 to 0.37.3: replace fixed waits, tight timeouts and port-reuse checks in router tests (#1542)

**No action.** Only test code changes: no API, configuration, dependency, or
wire-format change. Refresh consumer lockfiles with `graphql-orm-router`
`0.37.3` if desired.

## 0.37.1 to 0.37.2: bound cache memory and contain panics

**No action.** The release has no API, configuration or message-format change, and
accepts the same operations as 0.37.1. Refresh the consumer lockfile with
`graphql-orm-router` `0.37.2`. Upgrading is recommended for every router
deployment.

What an operator can newly meet:

- **A warning that operation caches exceeded their memory budget.** The router
  removed the largest cached operations. Requests are still answered, but a
  removed operation is parsed and planned again at its next use. See
  [memory for cached operations](docs/configuration.md#memory-for-cached-operations).
- **An error event "recovered from an unexpected panic".** One request or
  operation failed with a panic. Report it with the event's `stage`. See
  [unexpected panics](docs/operations.md#unexpected-panics).

What a client can newly meet:

- **The connection closes after an early answer.** The router now closes the HTTP
  connection, with the header `Connection: close`, when it answers before it has
  read the request body. HTTP clients handle this themselves and open a new
  connection. Connections whose request body was read stay open. See
  [connections after an early answer](docs/operations.md#connections-after-an-early-answer).

What a client can newly meet only after such a panic:

- An HTTP request is answered with 500 and the code `INTERNAL_SERVER_ERROR`. The
  connection used to close without an answer.
- A WebSocket operation ends with the same code. Other subscriptions on the
  connection can end with `SUBSCRIPTION_CONTINUITY_LOST`, and other operations in
  progress with `INTERNAL_SERVER_ERROR`. After repeated failures the connection
  closes with `1011`.

A host that embeds the crate keeps its own panic hook, which still receives the
original panic message. Panics cannot be contained in a binary built with
`panic = "abort"`.

## 0.37.0 to 0.37.1: bound request documents

Upgrading is recommended for every router deployment. The release has no API,
configuration or wire-format change. Refresh the consumer lockfile with
`graphql-orm-router` `0.37.1`.

**No action** for a deployment with the default `requestLimits`. **Action
needed** in these cases:

- **You pin a `sonic-rs` older than 0.5.12.** Remove that pin. The manifest
  requires 0.5.12 or a later 0.5 release, a JSON parser version with a nesting
  limit.
- **Clients send JSON nested more than 200 levels deep,** in a body or in the
  `variables` and `extensions` query parameters. Such a request now receives 400
  `BAD_REQUEST`, and no setting raises this limit. Flatten the input.
- **You raised `requestLimits.maxDepth` above 512.** The setting is still
  accepted, but an operation that nests more than 512 selection sets once its
  fragments are expanded is refused.
- **You raised `requestLimits.maxFields` above 1,000.** The setting is still
  accepted and still limits the normalized operation, but two of the limits
  below stop growing: the one for overlapping selections at `maxFields` 1,000,
  and the one for expanded size at 1,250. Run your largest operations that
  reuse fragments against 0.37.1 before you upgrade.

What a client can newly meet:

- A GraphQL document is checked before validation. One that is beyond a limit
  receives a 400 response with the code `OPERATION_LIMIT_EXCEEDED`, or an
  `error` message with that code over the WebSocket gateway:
  - It nests more than 256 selection sets once its fragments are expanded. A
    `maxDepth` above 256 raises this limit, up to 512.
  - The selected operation grows by more than 80,000 selections and argument
    values once its fragments, and its fields on interfaces and unions, are
    expanded for each object type. This is on top of the size the document was
    written with, so a large document is never refused for its own size. A
    `maxFields` above 500 raises the limit by 160 for each field, up to 200,000.
  - Its overlapping selections need more than 250,000 comparisons, on top of one
    for each selection written. Selections overlap when they give the same
    response name in one place. A `maxFields` above 500 raises the limit by 500
    for each field, up to 500,000.
  - It has so many conflicting selections that the report of them would be very
    large. A document without conflicts is never refused for this.
  - Many operations in it share fragments that use variables many times.
  - A name is longer than 1,024 bytes.
  - An introspection query nests its lists of fields, interfaces, possible types
    or input fields more than two deep. The standard introspection query is
    within the limit.
- A fragment that spreads itself, directly or through other fragments, is
  refused before validation with the code `GRAPHQL_VALIDATION_FAILED` and a 400
  response. It was invalid before, and the response used to come from
  validation.
- A document that fails validation is answered with at most 100 validation
  errors, each with a message of at most 1 KiB and 64 KiB together. They come in
  the same order every time.
- An operation at or beyond `maxFields` can be refused for that before its
  validation errors are reported.
- The WebSocket gateway now always closes its private connection when a client
  disconnects during setup.

Operations that reuse fragments normally are not affected, including screens
that spread the same components many times, documents with many operations that
share fragments, and selections on wide unions and interfaces.
[Request limits](docs/configuration.md#request-and-websocket-limits) lists the
limits.

## 0.36.0 to 0.37.0: align ML-DSA JWKS bearer claim and expiry validation with classical path (#1470)

**No action.** Non-breaking minor release. Refresh the consumer lockfile with
`graphql-orm-router` `0.37.0`.

- Under `--features pqc`, `JwksAuthenticationProvider` now verifies RFC 9964
  ML-DSA (`ML-DSA-44`, `ML-DSA-65`, `ML-DSA-87`) bearer tokens against the same
  standard RFC 7519 claim profile as classical JWKS keys (`iss`, `sub`, `aud`,
  `exp`, optional `nbf` with configured `leeway`, standard `scope` / opt-in
  legacy `scopes`, and optional `authorization_roles` expansion) instead of
  requiring `agql-auth`-specific claims (`iat`, UUID `sid`, `roles`, access
  `typ`/`purpose`). Both `agql-auth`-issued ML-DSA tokens and standard
  non-`agql-auth` OIDC/JWT ML-DSA tokens authenticate cleanly from one mixed
  JWKS.
- Expired ML-DSA bearer tokens now report the explicit `"bearer credential is
  expired"` detail, matching expired classical tokens.
- `pqc` remains opt-in and OFF by default (default and `auth-agql` builds pull
  zero `ml-dsa` crates). `JwksAuthenticationProvider` does not interpret `cnf`,
  `typ`/`purpose`, or `sid` for any algorithm (matching the classical JWKS path
  and relaxing `0.36.0`'s ML-DSA-only refusal of sender-constrained or
  non-access tokens); issuers that sign sender-constrained or non-access JWTs
  with the same key, issuer, and audience must use `AgqlAuthenticationProvider`.
  Signed role-scope catalogues continue to verify through `agql-auth`.

## 0.35.0 to 0.36.0: adopt `agql-auth` `v0.29.0` and opt-in `pqc` ML-DSA verification (#1462)

**Action needed** in `graphql-orm-router` `0.36.0` for hosts enabling
`auth-agql` or passing direct `agql-auth` types; **No action** for default
(non-`auth-agql`) standalone deployments unless opting into ML-DSA verification.

1. **Align direct `agql-auth` dependencies (`pqc` stays OFF by default):**
   Align direct `agql-auth` dependencies on `tag = "v0.29.0", version = "0.29.0"`
   (locked commit `b2083ad02642e9b338e85f71cb56ae620e4d716d`) and refresh all
   lockfiles. `agql-auth` `0.29.0` removes `jsonwebtoken` types from its public
   API (`agql_auth::JwsAlgorithm`, `VerificationKey`, `ResolvedKey::new`,
   `AccessTokenValidatorBuilder::allowed_algorithms`,
   `AccessTokenKeyResolver::known_algorithms`). Default and `auth-agql` builds
   compile zero `ml-dsa` / `module-lattice` / `shake` / `sponge-cursor` crates.
2. **Opt-in RFC 9964 ML-DSA verification (`pqc` Cargo feature, OFF by default):**
   - Build `graphql-orm-router` with `--features pqc` (which activates
     `auth-agql` and `agql-auth/pqc`) and include `"ML-DSA-44"`, `"ML-DSA-65"`,
     or `"ML-DSA-87"` in `authentication.allowedAlgorithms` (or
     `JwksAuthenticationConfig::with_allowed_algorithms`) to authenticate
     ML-DSA bearer tokens and verify ML-DSA `SignedRoleScopeCatalogue`
     envelopes alongside classical keys during cross-algorithm rotations.
   - Without `--features pqc`, configuring an ML-DSA algorithm fails closed at
     startup with `RouterErrorKind::InvalidConfiguration` telling operators that
     the `pqc` feature is required; ML-DSA bearer tokens are refused; mixed
     RS256 + AKP JWKS documents keep RS256 usable; AKP-only JWKS documents fail
     closed.
   - **Claim requirements for ML-DSA bearer tokens:** ML-DSA bearer
     verification delegates to `agql_auth::AccessTokenValidator`, which enforces
     `agql-auth` access-token claims (`iat`, UUID `sid`, access `typ`/`purpose`,
     and no `cnf`) in addition to `iss`/`sub`/`aud`/`exp` (failing closed for
     non-`agql-auth` issuers that omit those claims; tracked in `#1470`).
   - **Unaudited backend notice:** `pqc` uses `agql-auth/pqc`'s RustCrypto
     `ml-dsa` 0.1.3 backend, which is pure Rust and constant-time by design but
     **not independently audited and not FIPS 140-validated**. Keep `pqc` off
     unless you explicitly opt in, and treat ML-DSA as defence in depth beside
     your compliance boundary.

[Workspace migration guide](../../MIGRATION.md#03250-adopt-agql-auth-v0290-and-opt-in-router-pqc-ml-dsa-1462)

## 0.34.0 to 0.35.0: prefer hybrid post-quantum `X25519MLKEM768` TLS key exchange (#1463)

**No action.** No public API or configuration changes. Refresh the consumer
lockfile with `graphql-orm-router` `0.35.0`.

- `graphql-orm-router` now enables `rustls/prefer-post-quantum` with
  `aws-lc-rs`, so all outbound router TLS clients (schema fetches, JWKS
  fetches, byte-route upstream calls, pinned dynamic clients, and Hive subgraph
  HTTP/WebSocket clients initialized through
  `hive_router::init_rustls_crypto_provider`) prefer hybrid post-quantum
  `X25519MLKEM768` key exchange and fall back cleanly to classical `X25519`
  against servers that do not support it.
- The router's own public, administrative, and Prometheus listeners continue to
  bind plain HTTP behind deployment-owned TLS termination.

## 0.34.0 to 0.35.0: mixed-JWKS AKP hardening, algorithm agility prep, and PQ size bounds (#1462)

**No action** for existing `0.34.0` deployments; this release is strictly
additive and non-breaking. Default allowed algorithms remain `[JwsAlgorithm::Rs256]`.

1. **Older-artifact mixed-JWKS hazard (upgrade before issuers publish AKP keys):**
   Router artifacts built before the `#486` JWKS fix reject the entire JWKS
   document whenever any key is not an RS256 RSA key. If an issuer adds an
   RFC 9964 `kty: "AKP"` (ML-DSA) rotation key to its JWKS alongside its
   existing RS256 key, pre-`#486` router binaries will fail authentication on
   every request. Upgrade to `0.35.0` (or later) before any issuer publishes
   an AKP rotation key.
2. **Hardened mixed-JWKS fail-closed rules (No action for compliant issuers):**
   `JwksAuthenticationProvider` now inspects raw JWK entries before
   deserialization: valid public RFC 9964 `kty: "AKP"` keys are skipped while
   usable signing keys remain active, and AKP-only documents still fail closed
   preserving the previous key set. Documents carrying symmetric `kty: "oct"`
   keys, HMAC `alg` values, private key fields (such as `"priv"` on `kty: "AKP"`
   or `"d"`/`"p"`/`"q"` on RSA/EC/OKP keys), malformed RSA keys (including
   moduli under 2048 bits), blank `kid`s, or duplicate signing `kid`s fail
   closed.
3. **Configurable allowed JWS algorithms & `agql-auth` catalogue delegation (No action):**
   Callers may configure asymmetric algorithms via
   `JwksAuthenticationConfig::with_allowed_algorithms` using the router-owned
   `JwsAlgorithm` enum (or `authentication.allowedAlgorithms` in JSON file
   configuration). Each JWKS key remains bound to its declared or implied
   algorithm. With `auth-agql` enabled, signed role-scope catalogues now verify
   through `agql_auth::SignedRoleScopeCatalogue::verify_with_key_resolver`
   after router `crit` and protected-header bounds checks. ML-DSA verification
   itself will follow once `agql-auth` `0.29.0` is released.
4. **Post-quantum bearer and JWKS sizing (No action for default limits):**
   Default `RequestLimits::max_request_header_bytes` (64 KiB),
   `SubscriptionConfig::max_client_message_bytes` (64 KiB), and JWKS bounds
   (1 MiB / 128 keys) already accommodate ML-DSA-65 (~4.9 KB) and ML-DSA-87
   (~6.7 KB) bearer tokens and mixed RSA + AKP rotation sets. Both
   `JwksAuthenticationProvider` and `AgqlAuthenticationProvider` also enforce a
   32 KiB direct bearer-token ceiling before decoding. Deployments that lower
   `maxRequestHeaderBytes` or `subscriptions.maxClientMessageBytes` should keep
   at least 16 KiB before enabling ML-DSA tokens.

## 0.34.0: adopt `agql-auth` `v0.28.1` (#1119)

**Action needed** in `graphql-orm-router` 0.34.0 for hosts enabling `auth-agql`
or passing direct `agql-auth` types. Align direct `agql-auth` dependencies on
`tag = "v0.28.1", version = "0.28.1"` (locked commit
`1ea36861b9d0e553524dbfde36fb170d181d4045`) and refresh all lockfiles. Zero
breaking API changes relative to `v0.28.0`.

[Workspace migration guide](../../MIGRATION.md#adopt-agql-auth-v0281-1119)

## 0.33.0: sync main 0.31.0 into the breaking release

**No action** beyond the sections below. 0.33.0 combines
[0.32.0's `agql-auth` `v0.28.0` and `jsonwebtoken` 12 adoption](#0300-to-0320-adopt-agql-auth-v0280-and-jsonwebtoken-12-1119)
with main's [0.29.0 shared authority monitor hardening](#0280-to-0290-shared-authority-monitor-respawn-and-shutdown-handover-hardening)
and [0.31.0 `missing_docs` lint restoration](#0290-to-0310-restore-missing-docs-lint-coverage).

## 0.30.0 to 0.32.0: adopt `agql-auth` `v0.28.0` and `jsonwebtoken` 12 (#1119)

**Action needed** in `graphql-orm-router` 0.32.0 (skipping `0.31.0` on `main`)
for hosts enabling `auth-agql` or passing direct `agql-auth` / `jsonwebtoken`
types.

- Align direct `agql-auth` dependencies on
  `tag = "v0.28.0", version = "0.28.0"` (locked commit
  `9069f57107e24d671e163173268d8a18adc35e07`) and `jsonwebtoken = "=12.0.0"`
  (`rust_crypto`), and refresh all lockfiles.
- `AgqlScopeMatcher::hierarchical` continues to refuse embedded wildcards in
  `exactOnlyScopePatterns` by inspecting `matcher.options().exact_only_scope_patterns`
  directly (since `agql-auth` `v0.28.0` emits `WildcardExactOnlyPattern`
  warnings only for whole-segment wildcards and rejects
  `WildcardContainsSeparator` during `HierarchicalScopeMatch::new`).
- Router direct JWT validation now uses `jsonwebtoken` 12 (`rsa 0.10.0`,
  `crypto-bigint 0.7.11`, `curve25519-dalek 5.1.0`); `hive-router` `0.2.19`
  retains a separate transitive `jsonwebtoken 11` dependency while router
  configuration keeps Hive JWT disabled.

[Workspace migration guide](../../MIGRATION.md#adopt-agql-auth-v0280-and-jsonwebtoken-12-1119)

## 0.29.0 to 0.31.0: restore missing-docs lint coverage

**No action.** Version `0.30.0` is reserved on the `next/breaking` branch; this
release is strictly non-breaking with no public API, configuration, wire
contract, or runtime behavior changes. Refresh the consumer lockfile with
router `0.31.0`. `[lints.rust]` now enables `missing_docs = "warn"` alongside
`unsafe_code = "forbid"` and `unexpected_cfgs` across all router targets, and
the CLI binary, programmatic example, and Unix smoke-test crate roots carry
crate-level documentation.

## 0.28.0 to 0.30.0: sync main 0.28.0 into the breaking release

**No action.** 0.30.0 carries main's
[0.28.0 hot-path performance changes](#0260-to-0280-hot-path-performance-and-wire-test-separation)
unchanged; version `0.29.0` stays reserved for main.

## 0.28.0 to 0.29.0: shared authority monitor respawn and shutdown handover hardening

**No action.** This release is strictly internal and non-breaking. Existing
configurations, public APIs, wire contracts, and WebSocket close semantics are
unchanged.

1. **Immediate re-check broadcast on abnormal monitor respawn (No action):**
   When `SubscriptionGateway` respawns its shared authority monitor while
   existing receivers are already subscribed (after an abnormal task abort,
   panic, or worker shutdown), it broadcasts an immediate wake-up before
   subscribing the new receiver so already-open WebSocket connections re-check
   their recorded authority and verification key generations against current
   provider state.
2. **Serialized clean-shutdown handover (No action):** Monitor startup,
   `all_closed` idle shutdown, and drop-guard cleanup are serialized under a
   small `std::sync::Mutex` (never held across `.await`) with monotonic monitor
   generation tracking, eliminating the memory-ordering race where a concurrent
   subscriber could observe the monitor as running right before idle shutdown
   cleared it.

## 0.26.0 to 0.27.0: renumbered for the next/breaking line

**No action.** 0.27.0 carries no changes beyond 0.26.0. The version is
renumbered for the next/breaking line.

## 0.26.0 to 0.28.0: hot-path performance and wire-test separation

**No action.** Version `0.27.0` is reserved on the `next/breaking` branch; this
release is strictly additive and non-breaking. Existing configurations, wire
contracts, error codes, authorization rules, fail-closed persisted-document
verification, and WebSocket close semantics are unchanged.

1. **Lock-free persisted-document and JWT hot paths (No action):** Persisted
   document runtime pinning now serves verified graph-version hits through a
   lock-free `ArcSwap` cache and runs slow-path disk verification via
   `spawn_blocking`. `JwksAuthenticationProvider` now uses lock-free
   `ArcSwapOption` caches with `Arc<DecodingKey>`, precomputed `Validation`, and
   single-pass JWS protected-header validation.
2. **Scalable WebSocket authority watch and bridge routing (No action):**
   Per-connection 500 ms authority polling is replaced by one shared
   gateway-wide monitor and `watch` channel per `SubscriptionGateway`. Custom
   `AuthenticationProvider` implementations keep working unchanged and may
   optionally override `AuthenticationProvider::wait_for_authority_change` for
   immediate in-process push notifications (as `JwksAuthenticationProvider`
   does). Bridge frame routing uses an `O(1)` reverse index, and the bounded
   loopback subscription bridge queue scales with `broadcastCapacity.clamp(32,
   4096)` (preserving the default 32-frame / ~2 MiB worst-case per-connection
   buffer bound while letting deployments that raise `broadcastCapacity` scale
   the bridge queue up to 4096 frames).
3. **Composition, refresh, and request-path optimizations (No action):**
   Subgraph SDLs are parsed once per composition, candidate snapshot builds run
   on `spawn_blocking` without holding the lifecycle state lock, refresh rounds
   fetch subgraphs and their SDL/descriptor pairs concurrently with bounded
   concurrency, authorization borrows request variables when no defaults apply,
   dynamic IP-literal execution targets skip redundant URL re-parsing while
   domain targets continue per-request DNS revalidation, and byte-route
   streaming buffers up to 8 chunks in flight.
4. **Embedder listener helper and test structure (No action):**
   `PreparedRouter::run_until_shutdown_with_listener` is available for embedders
   passing an already-bound public `TcpListener`. Public-API wire and byte-route
   tests now live in `tests/wire_integration/`, and the redundant direct `ntex`
   dev-dependency is dropped.

## 0.25.0 to 0.26.0: operation-scoped subscription loss and bounded descriptor limits

**No action.** Existing configurations, wire contracts, and defaults are
unchanged.

1. **Operation-scoped Hive subscription loss attribution (No action):** The
   public `graphql-transport-ws` gateway now binds each subscription operation
   to Hive's per-operation `REQUEST_IDENTIFIERS` task scope. Client WebSocket
   broadcast lag and HTTP SSE / multipart subgraph buffer drops terminate only
   the affected operation with `SUBSCRIPTION_CONTINUITY_LOST` while leaving
   sibling operations, unrelated subscribers' WebSockets, and subscription
   admission open. `subscribe` handoffs on a single public WebSocket are
   serialized until Hive claims the per-operation continuity binding (bounded by
   `connectionInitTimeout`), and any subscription on the supported
   private-bridge path without a valid continuity binding is refused fail-closed
   with `503` / `SUBSCRIPTION_CONTINUITY_LOST` before planning. Unattributed
   losses (including Hive 0.2.19's WebSocket-subgraph executor drainer) continue
   to fail closed via the runtime-wide fallback.
2. **Configurable bounded descriptor and extension payload caps (No action):**
   Defaults remain 2 MiB for descriptor responses (`maxDescriptorBytes` /
   `RouterConfig::with_max_descriptor_bytes`) and 1 MiB per extension payload
   (`maxExtensionPayloadBytes` /
   `RouterConfig::with_max_extension_payload_bytes`). Deployments that carry
   larger descriptor or extension payloads can raise either bound up to the
   16 MiB hard safety ceiling (`maxExtensionPayloadBytes` must not exceed
   `maxDescriptorBytes`).

## 0.24.0 to 0.25.0: WebSocket transport close, header deny-list, and reliability fixes

**Action needed** for hosts whose `RouterConfig::forward_header`
(`forwardedHeaders`) or byte-route `forward_request_header`
(`forwardRequestHeaders`) configuration lists any of the newly denied
proxy-set identity, client-certificate/mTLS, or forwarding headers below.

1. **Extended shared request-header deny-list (Action needed):** Startup
   validation for both `RouterConfig::forward_header` (`forwardedHeaders`) and
   `ByteRoute::forward_request_header` (`forwardRequestHeaders`) now also
   refuses:
   - Proxy-set identity and credential headers and prefixes: `remote-*`,
     `x-remote-*`, `cf-access-*`, `x-goog-iap-*`,
     `x-goog-authenticated-user-*`, `x-pomerium-*`, `tailscale-*`,
     `impersonate-*`, `x-vouch-*`, `shib-*`, `x-ms-token-*`, `x-appengine-*`,
     `x-credential-*`, `teleport-jwt-assertion`, `x-serverless-authorization`,
     `x-endpoint-api-userinfo`, `x-apigateway-api-userinfo`, `x-userinfo`,
     `x-id-token`, `x-access-token`, `gap-auth`, `x-username`, `x-user-email`,
     `x-user-name`, `x-user-roles`, `x-user-groups`, `x-user-principal`,
     `x-anonymous-consumer`, `iv-user`, `iv-groups`, `iv-creds`, `sm-user`,
     `sm-universalid`, and `x-webauth-user`.
   - Client-certificate / mTLS headers and prefixes: `client-cert`,
     `client-cert-chain`, `cf-client-cert-*`, `x-arr-clientcert`, `x-ssl-cert`,
     `x-client-certificate`, `x-client-cert-*`, `x-client-verify`,
     `x-client-dn`, `x-client-s-dn`, `x-client-serial`, `x-client-fingerprint`,
     `ssl-client-*`, `x-tls-client-*`, and `x-amzn-mtls-*`.
   - Forwarding, client-IP, and scheme/routing headers: `client-ip`,
     `cf-connecting-ipv6`, `cf-pseudo-ipv4`, `cloudfront-viewer-address`,
     `cloudfront-forwarded-proto`, `x-originating-ip`, `x-proxyuser-ip`,
     `x-azure-clientip`, `x-azure-socketip`, `x-scheme`, `x-url-scheme`,
     `front-end-https`, and `x-custom-ip-authorization`.

   Remove any newly denied header from `forwardedHeaders` or
   `forwardRequestHeaders` before upgrading, or startup validation will fail
   with `InvalidConfiguration`. Non-identity headers such as `x-request-id`,
   `x-correlation-id`, `accept-language`, and `x-user-agent` remain allowed.
2. **Server-initiated WebSocket transport shutdown (No action):** After sending
   a server-initiated WebSocket `Close` frame (including `connection_init`
   timeout `4408`, idle timeout `4408`, credential expiry/revocation `4401`,
   max-connections refusal `1013`, or protocol rejections), the router now
   shuts down the underlying TCP transport after a 1 s grace period if the
   client does not complete the closing handshake.
3. **Hot-reload target pinning, bounded admission history, and JWKS/catalogue
   refresh decoupling (No action):** Subgraph execution targets are now pinned
   to each immutable `ActiveRouterGraph` (preventing `503`s for in-flight
   requests during dynamic hot reloads or failed dynamic registrations),
   process-local dynamic registration `admission_attempts` status history is
   capped at 256 entries (evicting the oldest `Rejected` rows first in
   deployments with more than 256 configured trusted subgraphs), and transient
   JWKS fetch failures no longer skip role-scope catalogue refreshes under
   `auth-agql`.

No schema, descriptor, or stored-data migration is needed.

## 0.23.0 to 0.24.0: request, WebSocket, and directive hardening

**Action needed** for hosts that configure forwarded identity/internal headers,
pass `Content-Security-Policy` on byte routes, rely on silent WebSocket clients
that do not answer protocol `Ping` frames, have clients selecting
implementing-type or abstract-type fields without an inherited interface's
type-level directive authority, or enable an administrative listener with
`AgqlAuthenticationProvider` or a custom `AuthenticationProvider` that does not
report accepted audiences.

1. **Duplicate `Authorization` headers:** GraphQL HTTP, admin, byte-route, and
   WebSocket upgrade endpoints now refuse any request carrying more than one
   `Authorization` header with HTTP `401` before authentication. Ensure proxies
   and clients send at most one `Authorization` header.
2. **`forward_header` (`forwardedHeaders`) deny-list:** Startup validation now
   refuses credential, cookie, hop-by-hop, transport, caller-identity (such as
   `x-forwarded-*`, `x-original-*`, `x-auth*`, `x-authenticated-*`,
   `x-user-id`, `x-remote-user`, `forwarded`, `x-jwt-assertion`,
   `cf-access-jwt-assertion`), router-internal (`x-graphql-orm-router*`,
   `graphql-orm-router*`), and underscore-containing header names in
   `RouterConfig::forward_header` / `forwardedHeaders`. Remove any now-denied
   header from router configuration before upgrading, or startup validation
   will fail with `InvalidConfiguration`.
3. **Byte-route `Content-Security-Policy`:** `pass_response_header`
   (`passResponseHeaders`) now rejects `content-security-policy` and
   `content-security-policy-report-only`, and relayed responses always carry
   `Content-Security-Policy: default-src 'none'; sandbox`. Remove those header
   names from byte-route configuration if present.
4. **WebSocket frame limits, idle watchdog, and key-rotation revocation:**
   - `maxClientMessageBytes` is now enforced in the WebSocket frame codec
     before buffering frame payloads (closing with `4400`).
   - Authenticated WebSocket connections now receive protocol `Ping` frames
     every 30 s by default (`pingIntervalMs` / `with_ping_interval`) and close
     with `4408` after 60 s (`idleTimeoutMs` / `with_idle_timeout`) without any
     incoming client frame (including protocol `Pong`). Standards-compliant
     WebSocket clients answer `Ping` automatically; tune `idleTimeoutMs` or
     `pingIntervalMs` if your network requires longer intervals.
   - Open direct-scope and role-bearing WebSocket connections now watch JWKS
     key-set rotations and key-cache freshness, and close with `4401` when
     re-authentication fails with `InvalidCredential` or when the key set
     can no longer verify credentials (a JWKS cache older than its
     `cache_ttl` after failed refreshes). An operation
     whose retained credential became invalid now returns HTTP `401` instead of
     `503`. Clients should obtain a fresh credential and reconnect on `4401`.
   - Custom `AuthenticationProvider` implementations that report
     `verification_generation` and can change their key set concurrently
     should override `authenticate_bearer_with_generation` to return the
     generation read together with the verification key. The default brackets
     `authenticate_bearer` with two generation reads.
5. **Interface type-level directives:** Type-level `@authenticated` and
   `@requiresScopes` directives on an interface now apply to every field of
   every implementing type and to inline fragments narrowing to those types
   (including `... on ImplementingType { __typename }`). A field selected on
   an abstract type now also requires the inherited interface rules of every
   implementer; for example `{ node { id } }` is refused when any implementer
   inherits a guarded interface. Verify callers have the interface's required
   authority before upgrading.
6. **Administrative audience separation fails closed:** When an
   administrative listener is configured, startup validation now fails closed
   if either the public or administrative `AuthenticationProvider` reports no
   accepted audiences through `AuthenticationProvider::accepted_audiences`.
   `JwksAuthenticationProvider` and file-configured `authentication` blocks
   already report their `audiences` and need no change. Hosts using
   `auth-agql` must call
   `AgqlAuthenticationProvider::with_accepted_audiences` with disjoint
   audiences on both providers (which also enforces the declared audiences on
   every validated token), and custom providers must implement
   `accepted_audiences`. Hosts that manage distinct audiences outside the
   provider interface may explicitly opt out with
   `AdminConfig::allow_unverified_audience_separation(true)` (or
   `admin.allowUnverifiedAudienceSeparation: true` in file configuration);
   reusing the public provider instance or overlapping declared audiences
   remains refused even with the opt-out enabled.

No schema, descriptor, or stored-data migration is needed.

## 0.22.0 to 0.23.0 workspace lints

**No action.** The router's unsafe-code policy applies across its repository
build targets. The outbound proxy test receives its configuration at launch.

## 0.21.0 to 0.22.0

**No action.** Build-time lints and API documentation require no host changes.

## 0.20.0 to 0.21.0: deterministic test waits

**No action.** Only the crate's tests changed: they wait on explicit
signals instead of fixed sleeps.

## 0.19.0 to 0.20.0

**No action.** The existing downstream error response is unchanged by
default. Queries and mutations now emit bounded warning events for downstream
GraphQL errors with messages truncated to 256 characters. See the
[subgraph error settings](docs/configuration.md#subgraph-errors) for log
redaction and optional client message disclosure.

When you opt into `allowlist-by-code` or `none`, downstream error extensions
other than `code` are dropped, so clients read `outcome` as unknown. While
warnings are enabled for the subgraph error target, router log events emitted
after the request is parsed also carry `client_operation_name`. The router
rejects a non-empty `subgraphErrorCodeAllowlist` without `allowlist-by-code`,
and `allowlist-by-code` without any code.

## 0.18.0 to 0.19.0: Changed replay gateway coverage

**No action.** The router forwards the optional resume argument and
the subgraph's change, started and reset-required frames through the
existing WebSocket transport.

## 0.17.0 to 0.18.0: agql-auth v0.27.0

**Action needed** for hosts using the `auth-agql` feature. Move direct Auth
dependencies to the published `v0.27.0` Git tag in the same upgrade and
refresh the host lockfile. The router's Auth provider and scope matcher use
types from that source. Run `cargo tree -i agql-auth` in the host workspace
to verify that only one Auth version and source is resolved.

The host-provided Auth validator now requires both access markers
(`typ = "access"` and `purpose = "access_token"`) and rejects legacy array
scope claims by default. With the Auth hierarchical matcher, wildcards match
whole segments.

**Action needed** for hosts using file-configured `exactOnlyScopePatterns`,
`with_exact_only_scope_patterns`, or equivalent configuration. In-segment
wildcards now match literally. Rewrite raw-prefix patterns such as `records*`
as whole-segment patterns such as `records.*` to protect the subtree.
`AgqlScopeMatcher::hierarchical` rejects embedded wildcards in exact-only
patterns for both file configuration and programmatic setup. Hosts are
responsible for validating opaque matchers passed to `AgqlScopeMatcher::new`.

**Action needed** for hosts building Auth guards. Every Auth user and
principal guard now fails closed for delegated tokens or tokens carrying an
`actor` claim unless the guard calls `.allow_delegated()`. Opt in on each
guard that is intended to accept these tokens. The Auth `RequireAll*` guards
and `has_all_scopes` helpers also fail closed on empty lists. Supply a
non-empty list where scopes or roles are required.

If the host uses Auth's rotating JWKS cache, set
`stale_policy: StaleKeyPolicy::Reject` to preserve its prior fail-closed default
when refreshing keys fails. Review the
[workspace migration](../../MIGRATION.md#02130-to-02140-agql-auth-v0270)
before deploying validators alongside older issuers. No router data migration
is needed.

## 0.16.8 to 0.17.0: breaking release

Router 0.16.8 to 0.17.0. It ships in the workspace's single breaking release;
see the root [migration guide](../../MIGRATION.md#01860-to-01870-breaking-release).

### Nested `@authenticated` and `@requiresScopes` are enforced (#729)

**Action needed** for authenticated routers whose subgraph SDL carries
`@authenticated` or `@requiresScopes` below the root, on a field or on a type,
and whose clients select those fields without the authority the directives
name. The router now refuses such an operation before any subgraph request,
where it used to forward it and leave the decision to the subgraph. A refused
operation returns no `data`, only errors with `UNAUTHENTICATED` or
`FORBIDDEN` codes and the refused selection's response path.

1. List the `@authenticated` and `@requiresScopes` directives in every
   subgraph's SDL. Root fields are now checked against them too, in addition
   to their descriptors.
2. For each, confirm the clients that select it present a bearer and, for
   `@requiresScopes`, one complete scope set. A field selected through an
   interface needs the rules of every implementation of that field, and a
   type-level rule applies to every field of the type and to fragments on it.
3. Fix any `@requiresScopes` argument that is an empty list, contains an
   empty set, or contains a scope that is not a non-empty string; any
   directive named `requiresScopes` or `authenticated` (or an import alias of
   either), with or without a `<prefix>__`, that is not Federation's
   directive; and either directive on an argument, input field, enum value,
   union, input object or the schema. The router now refuses such a graph
   when it is built. Where several subgraphs declare
   scopes on one shared type or field, a caller needs a set from every one of
   them, and a field of an interface implementation also needs the rules
   declared on the interface or an `@interfaceObject` type.
4. Where a client should keep reading the rest of an operation, move the
   protected selection into its own operation, or remove the directive from
   the subgraph SDL and keep the subgraph's own guard. Do not rely on the
   router to null a refused field: it refuses the operation.
5. Keep subgraph resolver guards and policies. The router check is defence in
   depth and grants nothing.

Anonymous development mode is unchanged. No configuration or public API
changes.

### Opt-in refusal outcome (#764)

**No action.** The new `refusalOutcome` setting
(`RouterConfig::with_refusal_outcome`) is off by default, so responses are
unchanged. A host whose clients need to tell that a refused operation never
ran may enable it; each error of an operation refused before any subgraph
request then also carries `extensions.outcome: "refused"`. See
[refusal outcome](docs/configuration.md#refusal-outcome).

## 0.16.7 to 0.16.8: operations documentation

**No action.** The operations runbook records the startup hand-off and
ownership rationale, and a few source comments are clearer. No behaviour,
configuration or public API changes.

## 0.16.6 to 0.16.7: install documentation

**No action.** The README now shows how to select a reviewed Git revision.
No data migration is needed.

## 0.16.5 to 0.16.6

**No action.** Bounded HTTP retrieval, WebSocket frame encoding and the Hive
plugin startup handoff are internal changes. Existing configuration and
public APIs continue to work.

## 0.16.4 to 0.16.5

**Action needed** only if your issuer writes `iss` as an array or adds a
`crit` header member (including `"crit": null`) to access tokens or the signed
role-scope catalogue: those tokens are now refused with `UNAUTHENTICATED` by
both `JwksAuthenticationProvider` and `AgqlAuthenticationProvider`, and such
a catalogue is refused. A protected header longer than 8 KiB encoded is also
refused; check this only if your issuer puts large members, such as an `x5c`
certificate chain, in access-token or catalogue headers. Issuers that follow RFC 7519 and RFC 7515 write `iss` as
one string and use no critical extensions, and need no change. Configuration
and public APIs are unchanged.

## 0.16.2 to 0.16.4

**No action.** The authenticated metrics response adds
`router_authentication_refresh_failure_total`. Public readiness still checks
for an active graph. No configuration changes are required.

## 0.16.1 to 0.16.2

**No action.** No consumer migration is required. Only the wire tests change;
router behavior, configuration and public APIs are unchanged.

## 0.16.0 to 0.16.1

No consumer migration is required. Only the wire tests change; router
behavior, configuration and public APIs are unchanged.

## 0.16.0

**Action needed:** build with Rust 1.97.1 or newer. No data migration is needed.

## 0.15.4 to 0.15.5

No consumer migration is required. Only the wire tests change; router
behavior, configuration and public APIs are unchanged.

## 0.15.3 to 0.15.4

No consumer migration is required. Only the wire tests change; router
behavior, configuration and public APIs are unchanged.

## 0.15.2 to 0.15.3

No consumer migration is required. Node lookups no longer hold a plugin
context read lock while they execute. Configuration and public APIs are
unchanged.

## 0.15.1 to 0.15.2

No consumer migration is required. Established WebSocket operations can resume
following role-authority refresh without an intermittent policy-context lock
stall. Authority deadlines and fail-closed refusal behavior are unchanged.

## 0.15.0 to 0.15.1

Test fixture stability only; no consumer migration is required.

## 0.14.0 to 0.15.0: router hardening

### Breaking changes

#### Role-scope catalogue maximum staleness (can refuse requests)

This applies to `auth-agql` builds with `roleScopeCatalogue`. Earlier routers
kept expanding authorization roles from the last verified snapshot for as long
as refreshes failed. Now a snapshot that is stale (past `cacheTtlSeconds` or its
signed expiry, whichever is first) serves roles for at most
`maximumStalenessSeconds`, 900 by default. After that, **requests carrying
`authorization_roles` that the old router served are refused as unavailable**
until the catalogue refreshes. Direct-scope-only requests are unaffected.

Established WebSocket connections follow the catalogue too. When a new snapshot
is accepted, or the old one passes its deadline, a role-bearing connection is
re-expanded against the current snapshot at its next operation, or within
about 500 ms without client activity. The new expansion replaces the old one:

- **Changed effective scopes:** the connection's subscriptions end with
  `SUBSCRIPTION_AUTHORIZATION_CHANGED`, and the next query, mutation or
  subscription is authorized against the new scopes. A removed role or scope
  is refused from then on.
- **Unchanged effective scopes:** subscriptions keep running.
- **Stale catalogue:** operations fail with `UNAUTHENTICATED`, and
  subscriptions end with that error.

The socket stays open in every case. Clients should resubscribe when they see
either error code. Direct-scope connections are unaffected. Staleness is
measured on a monotonic clock, so wall-clock steps neither reopen nor extend a
snapshot. Whether that clock advances during system suspend depends on the
platform; restart or force a refresh after resume where that matters.

Before upgrading, make sure the catalogue endpoint is reliably reachable, and
alert on `role_scope_stale_serve_total`, `role_scope_stale_refusal_total` and
`role_scope_refresh_failure_total`. To allow a longer outage window, set
`maximumStalenessSeconds` (up to 86400) or call
`RoleScopeCatalogueConfig::with_maximum_staleness`. There is no unbounded
setting. With default settings the JWKS cache, which goes stale 15 minutes
after a failed refresh, already refuses every bearer credential in an issuer
outage, so the default staleness adds no new outage mode in that case.

#### Subgraph identity on refresh

A refresh refuses a router descriptor whose `subgraph.id` changed since the
source was admitted, and the source keeps its last-known-good input. If a
subgraph's identity is meant to change, restart the router after deploying it.

#### Subscription count caps

`SubscriptionConfig` counts above 1048576 now fail validation with
`InvalidConfiguration`. Lower any such value.

### Other changes

- **Prometheus scrape address (opt-in).** Nothing changes unless you opt in.
  To move the unauthenticated exporter off the public interface, add an IP
  literal, `"telemetry": {"prometheus": {"host": "127.0.0.1", "port": 9090}}`,
  or use `RouterTelemetryConfig::with_prometheus_listener(address, path)`. The
  port must still differ from the public and administrative ports. A router
  whose exporter binds `0.0.0.0` or `::` now logs a startup warning.
- **Operation-name metric attribute (opt-in).** Set
  `"omitOperationName": true` under `telemetry.prometheus`, or call
  `RouterTelemetryConfig::omit_operation_name_from_metrics(true)`, to drop the
  client-chosen operation name from exported HTTP server and cost metrics. We
  recommend it where anonymous or untrusted clients can send operations.
  Dashboards that group by operation name lose that breakdown.
- Custom `AuthenticationClock` and `AuthenticationProvider` implementations
  inherit default `monotonic_now` methods. A test clock that simulates elapsed
  time should override `AuthenticationClock::monotonic_now`, as role-scope
  staleness now follows it. A custom provider that marks principals with
  `AuthenticatedPrincipal::with_authority_valid_until` must return deadlines on
  its own `monotonic_now` clock, and may report
  `AuthenticationProvider::authority_generation` so transports re-expand
  after an authority change.
- Outbound fetches send `User-Agent: graphql-orm-router/<version>`. Update any
  upstream allow-list that matched `graphql-orm-router/0.1`.
- `GET /_router/metrics` adds `router_websocket_send_failures_total`. Strict
  consumers of that JSON object should accept the new key.

## 0.13.0 to 0.14.0: persisted documents

Persisted documents remain disabled by default. Enable `persistedDocuments` or
`RouterConfig::with_persisted_allow_list(path)` (strict) or
`RouterConfig::with_persisted_ids_or_text(path)` (ordinary text also allowed) with a local manifest.
The file configuration requires an explicit `strict` boolean. Registered
documents are capped at 256 KiB; WebSocket forwarding separately checks the actual
serialized operation against its 64 KiB internal budget. Snapshot integrity is
checked on every candidate generation. Strict deployments require clients to send an id for every operation. See the
[configuration reference](docs/configuration.md#persisted-documents) for exact
hashing, limits, wire forms, and authorization boundaries. On Unix, the temporary
filesystem must honor private directory and file permissions. Snapshot failures
have their own lifecycle status and can be retried after repair; poisoned live
runtimes require a new generation or a restart.

## 0.12.0 to 0.13.0: outbound transport and admin authentication

### Plaintext outbound URLs

Outbound `http` URLs now need a `localhost` or loopback IP-literal host. This
covers static subgraph `graphqlUrl`, `sdlUrl` and `protocolUrl`, byte route
`upstream`, and trusted subgraph `metadataUrl`, `graphqlOrigin` and
`schemaOrigin`. Startup fails with `InvalidConfiguration` naming the field.
Move those endpoints to `https`. Where the network path is protected another
way, such as inside a service mesh, keep plaintext with:

```json
"allowPlaintextHttp": true
```

or `RouterConfig::allow_plaintext_http(true)`.

### Proxy environment variables

The schema and JWKS clients now ignore `HTTP_PROXY`, `HTTPS_PROXY`,
`ALL_PROXY` and `NO_PROXY`. A deployment that reaches subgraph schemas or the
issuer only through such a proxy sets top-level `"useEnvironmentProxy": true`
for schema fetches and `"useEnvironmentProxy": true` inside `authentication`
(and inside `admin.authentication`) for key fetches. Programmatic hosts call
`RouterConfig::use_environment_proxy(true)` and
`JwksAuthenticationConfig::use_environment_proxy(true)`. Deployments without
proxy variables need no change.

### Administrative authentication

A router with `admin` fails validation until the admin listener has its own
provider. Issue administrative tokens for a dedicated audience, then add:

```json
"admin": {
  "listener": "0.0.0.0:4001",
  "authentication": {
    "jwksUrl": "https://identity.example/.well-known/jwks.json",
    "issuer": "https://identity.example",
    "audiences": ["graphql-router-admin"]
  },
  "network": {}
}
```

Programmatic hosts pass a second provider to
`AdminConfig::with_authentication_provider`. Its audiences must not overlap the
public provider's. Operators and dynamic services that registered with public
tokens must request tokens for the admin audience. A custom
`AuthenticationProvider` may implement the new `accepted_audiences` method so
validation can compare audiences; the default `None` leaves that to the
operator. The router does not check `AgqlAuthenticationProvider` audiences,
because the pinned `agql-auth` validator does not expose them: build the admin
validator with an audience the public validator does not accept. Never issue a
token whose `aud` lists both a public and an administrative audience; both
providers accept it.

### Static subgraph removal

`DELETE /_router/subgraphs/{name}` now answers 409 `REMOVAL_REJECTED` for a
static subgraph. To retire one, remove it from configuration and restart, or
call `RouterHandle::remove_subgraph` from the embedding host.

### JWKS key handling

No change is needed. JWKS documents that mix RS256 signing keys with other
keys now load instead of failing, and an unknown key ID requests one
background refresh per 30-second cooldown, at most one day. Tune it with
`unknownKeyRefreshCooldownSeconds` or
`JwksAuthenticationConfig::with_unknown_key_refresh_cooldown`.

## 0.11.0 to 0.12.0: opt-in byte routes

No change is needed. Byte routes are off until `byteRoutes` or
`RouterConfig::with_byte_route` lists one, and a configuration without them
serves exactly the same paths as before. Validation rejects a byte route that
overlaps the GraphQL path, `/health`, `/readiness`, or another byte route, and
an authenticated byte route on a router without an authentication provider.
When byte routes are configured, the admin `GET /_router/metrics` response gains
six `router_byte_route_*` keys, each an object keyed by route prefix. They are
absent when no byte route is configured, so that response is unchanged for
existing deployments. Metrics consumers that reject unknown keys must accept
them before enabling a byte route.

To move a download that currently bypasses the router, list its path prefix
and upstream base URL, keep the route authenticated unless the link is meant to
work without sign-in, and set `maxResponseBytes` above the largest expected
file. The upstream still receives the verified `Authorization` header and must
make its own authorization decision. See the
[byte route reference](docs/configuration.md#byte-routes).

## 0.10.0 to 0.11.0

### agql-auth 0.26.0

The `auth-agql` public constructors take types from published Auth 0.26.0.
Replace a host's `v0.24.0` selector with:

```toml
agql-auth = { git = "https://github.com/Dastari/agql-auth.git", tag = "v0.26.0", version = "0.26.0" }
```

Use exactly that source for the host, ORM, AI and router, refresh locks, and
rebuild hosts. The tag peels to `7d016f6a6bc3e697382e2e05865f596862189240`.
Hosts built without `auth-agql` are unaffected. The Auth update itself changes
no router behavior, and no data migration is required.

### Introspection, catalogue and admission settings

**Introspection is off by default.** To keep it, opt in with one line:

```json
"introspection": true
```

or `RouterConfig::with_introspection(true)`. On an authenticated router,
enabled introspection needs a valid bearer: tools that introspect anonymously
must send one, or they receive HTTP 401 `UNAUTHENTICATED`. With introspection
off, `__schema` and `__type` return HTTP 403 `INTROSPECTION_DISABLED`. Root
`__typename` keeps working either way.

**Every client root field needs authorization metadata.** Descriptors must now
describe underscore-prefixed root fields as well. Only Federation's
`_entities` and `_service` are left out. Preflight refuses an undescribed root
field with `FORBIDDEN` instead of skipping it.

**Scope-template values are one plain segment.** A value substituted into a
scope template must be 1–256 ASCII letters, digits, `-` or `_`. If an argument
used in a template can carry other characters, such as `.`, `:`, `/`, `=`,
`+` or `*`, change the template to a fixed scope, or use `SubgraphOnly`
authorization for that field. With the `auth-agql` file matcher, a `separator`
made of a letter, a digit, `-` or `_` is refused, and so is a `wildcard` made
only of those characters.

**WebSocket budgets are split.** `maxConnections` now counts authenticated
connections only. The new `subscriptions.maxPendingConnections` limits sockets
waiting for `connection_init`. By default it is
`min(ceil(maxConnectionAttemptsPerSecond × connectionInitTimeoutMs / 1000),
maxConnections)`, which is 384 with the defaults. Most deployments need not set
it. A client that authenticates while `maxConnections` is full now closes with
`1013`. Before, its upgrade was refused with 503. Reconnect with backoff as for
503.

**Init timeout.** The default `connectionInitTimeoutMs` is now 3000 (was 5000).
Clients must send `connection_init` within 3 seconds, or set the old value
explicitly.

**WebSocket metrics.** `router_websocket_connections` now counts authenticated
connections only. Add `router_pending_websocket_connections` to dashboards that
tracked every open socket.

**Programmatic hierarchical matchers.** Prefer
`AgqlScopeMatcher::hierarchical(matcher)?` to
`AgqlScopeMatcher::new(Arc::new(matcher))`. It refuses a separator or wildcard
that a scope-template value could contain.

**Administrative listener port.** `admin.listener` must use a different port
from the public listener, even on a different address.

No data migration is needed.

## 0.9.1 to 0.10.0: subscriptions are WebSocket-only

Public HTTP subscription requests are refused. This covers SSE
(`text/event-stream`), incremental-delivery and Apollo multipart
(`multipart/mixed`), and GET. The response is HTTP 400 with a
`SUBSCRIPTIONS_NOT_SUPPORTED` GraphQL error, sent as plain JSON before any
stream opens. Move subscription clients to `graphql-transport-ws` on the public
GraphQL path, with the bearer in `connection_init`. HTTP gave no mandatory
bearer, expiry teardown, attempt limit or continuity contract, so it has no
supported equivalent. Send one operation per document, or name a query or
mutation with `operationName`: a document is refused when any operation it
could select is a subscription. Queries and mutations over HTTP are unchanged,
including with a streaming-capable `Accept` header. No data migration or public
Rust API change is needed.

Routers without `subscriptions` configured have no WebSocket gateway. They also
answer every HTTP subscription with HTTP 400 and `SUBSCRIPTIONS_NOT_SUPPORTED`,
but the message is `subscriptions are not enabled on this router` and names no
endpoint. Before 0.10.0, Hive answered these requests with 415 or 406, or with a
one-event 200 stream when only a streaming `Accept` was offered. Clients that
branch on those statuses should match the 400 status and the error code instead.

## 0.9.1: introspection declaration order

Introspection now preserves source order for input fields, object/interface
fields, enum values, and field/directive arguments. Composite-key clients can
read the declared key input order directly. For declarations shared across
subgraphs, the first occurrence in lexicographic subgraph-name order determines
member order; later subgraphs append unseen members. Composition still decides
which members survive. No data migration is needed.

## 0.8.3 to 0.9.0: subscription continuity

Handle terminal `SUBSCRIPTION_CONTINUITY_LOST` by backing off with jitter,
resubscribing and refetching authoritative state. Do not wait for `complete`.
Router-owned overflow affects only the identified subscription; socket pressure
affects that connection's subscriptions. Hive 0.2.19 exposes no operation identity
in its loss counters, so its fallback may terminate unaffected subscriptions on
the runtime. It never terminates queries or mutations. New subscriptions are
rejected until one second of quiet after the last Hive loss to coalesce sustained
bursts safely. The public connection stays usable. See the operations runbook for
the residual cross-subscriber DoS risk and mitigations. No protocol change is
required.

## 0.8.2 to 0.8.3: terminal WebSocket errors

Treat an operation `error` as terminal immediately; do not wait for `complete`.
For `SUBSCRIPTION_SCHEMA_RELOAD`, open a fresh connection and resubscribe.
A client ID may be reused after `error`, although retired connections still
reject new operations with `SERVICE_UNAVAILABLE`. GraphQL errors inside `next`
remain execution results and can be followed by `complete`. No data migration
or public Rust API change is needed.

## 0.8.1 to 0.8.2: owned wire-test listener addresses

No caller changes or data migration are needed. Wire-test children bind port zero
and report addresses after owning their listeners. The additive `run_with_listener`
API and Unix `--listen-stdin` command option transfer an already-bound public
listener without rebinding. Its actual address replaces the configured public
address before preparation; default startup and administration are unchanged.

## 0.8.0 to 0.8.1: subscription error frame test

No change is required. The release adds a test only.

## 0.7.0 to 0.8.0: opt-in global node lookup

No change is required. To serve `node(NodeId)` and `nodes(NodeIds)`, opt subgraph entities in with
`#[graphql_entity(node_id)]` (graphql-orm 0.86.0) and enable the router lookup with
`RouterConfig::with_node_lookup(NodeLookupConfig::new())` or `"nodeLookup": {}` in the file
configuration. Rename any configured subgraph called `graphql-orm-node`, which is now reserved.
Do not hand-write `interface Node`, `implements Node` or `node` resolvers in subgraphs.

## 0.6.7 to 0.7.0: canonical Auth 0.24 types

The `auth-agql` public constructors take types from published Auth
0.24.0. Replace direct `v0.23.0`/other Auth selectors with:

```toml
agql-auth = { git = "https://github.com/Dastari/agql-auth.git", tag = "v0.24.0", version = "0.24.0" }
```

Use exactly that source for the host, ORM, AI and router. Old-source
`Arc<AccessTokenValidator>` and `Arc<dyn ScopeMatch>` values cannot cross this
public type boundary. Refresh locks and rebuild hosts; the independent
[consumer fixture](../graphql-orm/tests/fixtures/graphql-features/Cargo.toml)
compiles both constructors using the host's canonical Auth types. This is an
intentional pre-1.0 dependency/type-universe break from Auth 0.23. The published
tag peels to `1f4b4bfb6d052d04e6c80b80cb7aa3d0c2ebaacd`, unchanged from the
reviewed revision selector. Router logic, TLS/provider behavior and the Datadog constraint are
unchanged. No data migration is required.

## 0.6.6 to 0.6.7: preparation ownership and fresh consumer dependencies

No breaking changes or application, protocol, configuration or data migration
are required. The patch records a private wire-test ownership correction and a
valid-candidate control; production preparation and listener binding are unchanged.
Fresh consumers now resolve Datadog OpenTelemetry `=0.5.2` with default features
disabled, matching pinned Hive `0.2.19` and its OpenTelemetry SDK `0.32` types.
Consumers that explicitly selected Datadog `0.5.3` must align that dependency;
its SDK `0.33` types cannot be exchanged with this Hive version. No public router
feature or behavior changes. Semver baseline generation applies this same narrow
constraint to historical Hive `=0.2.19` manifests, preserving historical source,
version and feature definitions; fresh consumer validation uses no input lockfile.
No executable is distributed or activated by this source change.

## 0.6.5 to 0.6.6: documentation package identity

No API, configuration, SDL or data migration is required. This package bump
records the README Auth `v0.23.0` selection note added after the immutable
0.6.5 tag. Direct Auth consumers still select the same published tag as the
workspace; see the [workspace migration](../../MIGRATION.md#agql-auth-0230-selection).
No router executable is distributed or activated by this source change.

## 0.6.4 to 0.6.5: test startup diagnostics

No application, protocol or data migration is required. The package identity
records a test-only diagnostic correction. No executable is distributed by this
source change; binary publication retains its separate approval boundary.

## 0.6.3 to 0.6.4: TLS certificate distrust patches

Refresh the consuming lockfile to `rustls-webpki` 0.103.16 or later in its
0.103 series and `webpki-roots` / `webpki-root-certs` 1.0.10 or later.
Rebuild consuming binaries with the reviewed lock. The 0.26.11 compatibility
root packages re-export their resolved 1.x parent; retaining an older parent
retains the affected trust anchors. Certificate paths through the distrusted
emSign intermediates now fail verification. Do not restore those paths through
certificate-verification bypasses or by pinning an older root bundle.

No Rust API, SDL, configuration format, database or stored-data migration is
added. Source release does not authorize a router binary distribution: renew
its lock-bound notice and distribution evidence before attaching an artifact.

## 0.6.2 to 0.6.3: signed catalogue transport bound

The default role-catalogue response limit is now 2 MiB. Explicit `maxBodyBytes`
values continue to apply; review any previous 1 MiB override before accepting
larger complete signed envelopes. This HTTP limit is separate from Auth
structural JWS limits, JWKS limits and GraphQL request limits. Use the coordinated
Auth signature-envelope correction; increasing a transport limit cannot repair
an older verifier. No SDL, database or stored-data migration is added.


## 0.6.1 to 0.6.2: maintained workspace package identity

Select the reviewed coordinated workspace revision for all companion packages,
regenerate the consuming lockfile and align direct Auth dependencies with
published `v0.22.0`. This patch gives maintained dependency guidance a new
immutable package identity; the Rust implementation and feature selection are
unchanged. Native compatibility checks remain required for the complete
consumer graph. No stored-data or schema migration is added.

## 0.6.0 to 0.6.1: published Auth selector

When enabling `auth-agql`, use `tag = "v0.21.3"` for every direct
`agql-auth` dependency from `https://github.com/Dastari/agql-auth.git`.
The shared dependency retains the same reviewed commit
`59c0a38f82e8c75459474238799a81f29d4ffa58`. Refresh the lockfile and check that
the selected graph contains one Auth source. A revision and a tag are distinct
Cargo sources even at the same commit, which can split validator types.
No Rust API, clock, token, GraphQL, descriptor or stored-data migration is added.
The fallible-clock contract and host migrations from 0.6.0 remain required.

## 0.5.4 to 0.6.0: coherent fallible authentication clocks

The agql adapter now observes the same injected clock as its access-token
validator. `AgqlAuthenticationProvider::new(validator)` is unchanged. Adopt the
reviewed auth revision exposing `AccessTokenValidator::current_time`; retain its
full locked commit in the release manifest. No token, GraphQL, descriptor or
stored-data migration is required. Standard system-clock configurations retain
their behavior; injected clocks no longer silently use a different wall clock.

Custom implementations overriding `AuthenticationProvider::current_time` must
change their return type from `SystemTime` to
`Result<SystemTime, AuthenticationError>`. For an infallible host clock, wrap the
same clock observation in `Ok`:

```rust,ignore
fn current_time(&self) -> Result<SystemTime, AuthenticationError> {
    Ok(self.clock.now())
}
```

For a fallible host clock, preserve the error and use a safe unavailable category:

```rust,ignore
fn current_time(&self) -> Result<SystemTime, AuthenticationError> {
    self.clock.now().map_err(|_| {
        AuthenticationError::unavailable("authentication clock unavailable")
    })
}
```

Providers using the default system clock need no override. Observe the same clock
used for credential validation exactly once per decision; do not return an
unrelated fallback clock or panic on conversion. The agql adapter preserves signed
nanoseconds using checked `SystemTime` arithmetic. A platform that cannot represent
a supplied clock timestamp returns unavailable. WebSocket initialization closes
with code 1011 for a clock failure, rather than labeling a server fault as invalid
client credentials; no upstream subscription is opened.

The gateway samples time at admission and schedules the remaining lifetime.
It does not poll token status, track later arbitrary clock jumps or promise
immediate revocation. Authoritative subgraphs must continue to validate the
forwarded credential and enforce current authority/bindings/row policy, including
per-event subscription checks when required.

## 0.5.3 to 0.5.4

No code, configuration or stored-data migration is needed. Rebuild to retain
warnings-denied compilation on current Rust without raising the Rust 1.90 MSRV.
Metrics preserve their atomic saturating decrement and relaxed ordering.

## Workspace release dependency alignment

For workspace releases selecting `agql-auth` v0.19.1, direct consumers must use
`tag = "v0.19.1"`, locked to `96bafbf21adbc7ad963729e1e981feaba5debe90`.
A tag and a revision selector produce different Cargo sources even at the same
commit. The MIT-licensed library source is unchanged from the historical revision below;
no configuration or stored-data migration is needed. The workspace lockfile
also updates h2 and rustls to their compatible security fixes; rebuild router
binaries from the reviewed lockfile.

## 0.5.2 to 0.5.3

Rebuild the router from the reviewed lockfile to adopt Hive 0.2.19 and the
`domain` 0.12.3 security fixes for RUSTSEC-2026-0310. No stored-data migration is
required. Public
configuration, authentication, descriptor and schema contracts remain unchanged.
The private adapter now attaches execution settings to each immutable graph,
so configured forwarded headers, timeouts and subscription transports survive
reloads together with the selected schema and authorization snapshot.

Cancelling a quiet subscription with GraphQL Complete or closing its public
WebSocket now releases the upstream subscription before another event arrives.
Clients should still authenticate each new connection and retain jittered
reconnect backoff; cancellation never permits replay of an uncertain mutation.
Run authenticated quiet-cancellation, schema-retirement and reconnect acceptance
checks before activation. A source dependency update does not replace an
independently pinned router executable: publish and adopt a reviewed binary
artifact through the canonical release process.

## 0.5.1 to 0.5.2

No configuration, schema, token, descriptor, or stored-data migration is
required. The release adds test coverage only. Subgraphs that newly advertise a
resolvable Federation `@key` continue to need no descriptor entry for
`_entities` or `_service`; those fields remain outside the router's root-field
authorization contract, so a field reached by following a key is authorized
solely by the subgraph that owns the entity.

## 0.5.0 to 0.5.1

No configuration, schema, token, descriptor, or stored-data migration is
required. Rebuild consumers at the reviewed 0.5.1 monorepo revision and run
their authenticated WebSocket acceptance tests. The router now sends only a
bounded scalar authorization projection beside the ordinary variables object;
large data variables are no longer duplicated on the private subscription
transport. Variable-dependent authorization still runs before subgraph work
and fails closed when a required value cannot fit that projection.

## 0.4.0 to 0.5.0

Align direct `agql-auth` consumers to 0.19.0 at reviewed merged revision
`1d2e9fe2e1576105212a7b340a11abf8cad0382d` so the process resolves one matcher
type universe.

Existing router configuration needs no change. Omitted `scopeMatcher`,
`kind: "exact"`, and hierarchical matchers without the new field preserve their
previous decisions. To let caller-supplied super-scopes satisfy exact-only
requirements, build with `auth-agql` and explicitly set:

```json
{
  "scopeMatcher": {
    "kind": "hierarchical",
    "superScopes": ["root.admin", "operations.breakglass"],
    "allowSuperScopesForExactOnly": true,
    "exactOnlyScopes": ["payments.credentials.release"]
  }
}
```

The option recognizes only exact membership in `superScopes`. Direct exact
grants continue to satisfy exact-only requirements, while universal, trailing,
and segment wildcard matches remain denied. Disable or omit the option to
restore the previous behavior. No descriptor, GraphQL schema, token wire,
role, or stored-data migration is implied.

## 0.3.1 to 0.4.0

Align direct `agql-auth` consumers to 0.18.0 at merged revision
`527d15d28e3c295a6f6b5e6d74559a7aecdc1322`. Issuers place catalogue-backed
grants in the distinct `authorization_roles` claim; ordinary application
`roles` are no longer an expansion input.

Deploy resource-server support before minting that claim. Configure a literal
`url` or `urlFromEnv`, and load any request credentials with
`requestHeadersFromEnv`. `maximumSignedLifetimeSeconds` and
`clockSkewLeewaySeconds` validate newly fetched signatures independently of
the local `cacheTtlSeconds` refresh age. Optional `retryBackoffSeconds` and
`maximumRetryBackoffSeconds` bound lazy-fetch retries. The role catalogue is no longer a
startup readiness gate. Until the lazy fetch succeeds, role-bearing requests
fail closed while direct-scope-only requests continue. After one successful
verification, refresh failures preserve the last-good snapshot and surface
warning/metric signals.

No schema or stored-data migration is implied. Roll back only after restoring
expanded direct scopes and allowing typed compact tokens to expire.

## 0.3.0 to 0.3.1

Align direct `agql-auth` consumers to 0.17.1 at reviewed full revision
`b792241b7d9bb46bad81dde4534ae5b39857f614` and rebuild the router from the
same reviewed monorepo revision. Existing configuration, catalogue expansion,
scope matching, and accepted token semantics are unchanged. No descriptor,
GraphQL schema, stored-data, or router configuration migration is required.

## 0.2.0 to 0.3.0

Align direct `agql-auth` consumers to 0.17.0 at the reviewed full revision.
Existing configurations remain unchanged when `roleScopeCatalogue` is omitted.

To adopt compact role grants, first publish a signed
`agql_auth::SignedRoleScopeCatalogue`, then build the router with `auth-agql`
and configure `authentication.roleScopeCatalogue` with its HTTPS URL, exact
signature audience, cache TTL, and body limit. The authentication refresh
interval must be shorter than the catalogue TTL. Run `--check` while the
catalogue and JWKS endpoints are available; initial verification is a readiness
gate.

Only after every resource server expands the same verified role IDs should an
issuer remove expanded scopes from access tokens. A role-bearing token is
denied when the catalogue is absent, forged, expired, stale, or invalid. A
failed refresh preserves a still-current snapshot. Roll back by restoring
expanded scope issuance and removing `roleScopeCatalogue` after all compact
tokens expire.

## 0.1.4 to 0.2.0

Replace the reviewed full-revision pin and rebuild the router. Hosts that also
depend directly on `agql-auth` must align to version 0.16.0 at the exact
reviewed revision so Cargo resolves one auth type universe.

Omitted `scopeMatcher` configuration remains exact and needs no migration.
To opt into the generic hierarchy, build with `auth-agql` and add
`{"scopeMatcher":{"kind":"hierarchical"}}`; then explicitly review
separator, wildcard, universal-wildcard, `superScopes`, `exactOnlyScopes`, and
`exactOnlyScopePatterns` policy. Exact-only requirements are checked before a
super scope or wildcard, including rendered resource-qualified requirements.

No descriptor, GraphQL schema, token wire, or stored-data migration is
required. Run `--check` against the complete graph and exercise both ordinary
and exact-only authorization cases before deployment.

## 0.1.3 to 0.1.4

Replace the reviewed full-revision pin and rebuild the router. When a host
also depends directly on `agql-auth`, align it to version 0.15.0 at exact
revision `e841ffd382082ad7419be259fe957f949b956ff7` so Cargo resolves one auth
type universe.

The `auth-agql` feature remains a validator and scope-matcher adapter only. It
does not construct an issuer, session resolver, or delegated token. No router
configuration, descriptor, GraphQL schema, token wire, or stored-data
migration is required.

## 0.1.2 to 0.1.3

Replace the reviewed full-revision pin and rebuild the router. Protocol crate
0.2.0 adds optional fingerprinted descriptor extensions while keeping
protocol wire major 1. Existing subgraphs may continue omitting `extensions`.
No configuration, GraphQL schema, token, or stored-data migration is required.

If a subgraph begins advertising an extension, its payload participates in
canonical candidate identity and any change follows the ordinary complete
composition/last-known-good path. The router deliberately does not interpret
extension payloads or derive authorization from them.

## 0.1.1 to 0.1.2

Replace the exact full-revision pin and rebuild the router. No descriptor,
schema, token, or stored-data migration is required. Existing configurations
gain a default limit of 128 public WebSocket upgrade attempts per second with
one second of burst capacity. Set
`subscriptions.maxConnectionAttemptsPerSecond` explicitly when measured
startup bursts require another positive budget. Limited attempts return HTTP
429 with `Retry-After: 1`; active-connection saturation continues to return
HTTP 503.

Clients must use jittered backoff for either response and must not blindly
replay a mutation when the socket was lost after `subscribe` but before its
terminal `complete`: the write may already have committed. Query authoritative
state or use an application idempotency contract. A complete one-shot
operation can safely retire its ID while long-lived sibling subscriptions stay
active.

The public transport still has a 64 KiB serialized-message ceiling. Move bulk
payloads to bounded HTTP operations or an application-level chunk protocol;
raising retry frequency cannot make an oversized WebSocket operation valid.

## 0.1.0 to 0.1.1

Replace the exact full-revision pin and rebuild the router. No configuration,
descriptor, schema, token, client-protocol, or stored-data migration is
required. Variable-backed scope templates on HTTP and
`graphql-transport-ws` operations now use the current operation's values and
deny before downstream execution when the rendered scope is absent.

This patch does not weaken the subgraph boundary: resolver authorization and
database policy remain authoritative. Existing clients continue sending
standard GraphQL variables and must not depend on router-private GraphQL
extension names.

## Initial adoption

1. Expose Federation-compatible SDL and a protocol v1 descriptor from every
   subgraph. Keep direct subgraph guards authoritative.
2. Configure static sources and run the executable with `--check` until full
   composition, authorization binding, and runtime construction pass.
3. Shadow representative HTTP and WebSocket operations and compare data,
   GraphQL errors, scope decisions, and reconnect behavior.
4. Route clients behind a reversible deployment switch. Retain the previous
   entry point through the agreed observation window.
5. Remove superseded federation or event infrastructure only after ownership
   checks and an exercised rollback.

Fixed generated policies emit standard Federation `@authenticated` and
`@requiresScopes` metadata where representable. Argument-templated and custom
policies remain in protocol metadata or subgraph-only policy; no SDL string
rewriting is required. The router preflight never replaces the resolver guard.

New access tokens should use the OAuth space-delimited `scope` claim. The
legacy `scopes` array is accepted only with `acceptLegacyScopes: true`; a token
containing conflicting forms is rejected. The optional `auth-agql` feature is
a validation/matching adapter only and introduces no issuer responsibilities.
It resolves `agql-auth` 0.16.0 at exact revision
`3bc38cd94794f1e868a9cc3a5551047b95a32105`; hosts with a direct dependency
must use the same source and revision. Configure legacy acceptance directly
with `agql_auth::AccessTokenValidatorBuilder::legacy_scope_claims` before
wrapping the validator in `AgqlAuthenticationProvider::new`.

Subscriptions move to `graphql-transport-ws` with a bearer in
`connection_init`. Tokens are not refreshed in place. Clients must reconnect
at expiry and after `SUBSCRIPTION_SCHEMA_RELOAD`, and must query authoritative
state after a delivery gap.

See the [operations runbook](docs/operations.md) for rollout budgets and the
[schema evolution guide](docs/schema-evolution.md) for expand/contract rules.
