---
title: graphql-orm-router configuration reference
kind: reference
status: active
owner: graphql-orm-router-maintainers
last_reviewed: 2026-12-19
review_by: 2027-02-07
supersedes: []
---

# graphql-orm-router configuration reference

The executable accepts one strict, UTF-8 JSON document no larger than 1 MiB.
Unknown fields fail startup. Use
[`examples/router.example.json`](../examples/router.example.json) as the
complete production-shaped example.

Run it with:

```text
graphql-orm-router --config /etc/graphql-orm/router.json
graphql-orm-router --config /etc/graphql-orm/router.json --check
```

`GRAPHQL_ORM_ROUTER_CONFIG` may replace `--config`.
`GRAPHQL_ORM_ROUTER_LISTENER` and `GRAPHQL_ORM_ROUTER_ADMIN_LISTENER` override
the corresponding socket addresses. `--check` loads environment secrets,
initializes JWKS, fetches every SDL and descriptor, composes the graph,
constructs the executable runtime, and reports the graph identity (plus
`websocket_max_result_bytes` when `subscriptions` is enabled); it does not bind
a listener.

On Unix, `--listen-stdin` consumes an already-bound TCP listener inherited as file
descriptor 0, without releasing or rebinding its port. The actual socket address
overrides the configured public `listener` before preparation, including
subscription endpoint validation. It cannot be combined with `--check`; invalid
or non-socket stdin fails startup. Administrative listeners retain their normal
configuration. An embedding launcher can pass a `TcpListener` through
`Command::stdin(Stdio::from(OwnedFd::from(listener)))`. Library hosts can use
`graphql_orm_router::run_with_listener(config, listener)` on the owned runtime.
The default command continues to bind the configured address normally.

## Programmatic configuration types

The strict JSON file is represented by `RouterFileConfig`; applications using
the library directly build `RouterConfig` (also exposed as `RouterBuilder`).
The public field-level source contracts are:

| Type | Responsibility |
| --- | --- |
| [`RouterConfig`](../src/config.rs) | Static listener, subgraphs, timeouts, and fail-closed builder validation. |
| [`SubscriptionConfig`](../src/config.rs) | WebSocket enablement, connection, operation, queue, and message limits. |
| [`RequestLimits`](../src/config.rs) | HTTP body/header/parser/depth/alias/directive/cost ceilings. |
| [`RouterTelemetryConfig`](../src/config.rs) | Log and optional Prometheus listener settings. |
| [`AdminConfig`](../src/config.rs) | Separate authenticated administration listener and scopes. |
| [`ByteRoute`](../src/byte_route.rs) | One opt-in streamed `GET`/`HEAD` path prefix mapped to one static upstream. |
| [`JwksAuthenticationConfig`](../src/jwt.rs) | Asymmetric JWS public-key verification (`RS256` default), allowed algorithms, issuer/audience, cache, and bounded JWKS fetch. |
| [`RoleScopeCatalogueConfig`](../src/jwt.rs) | Optional signed role-to-scope catalogue retrieval and cache bounds. |
| [`NetworkPolicy`](../src/network.rs) | Dynamic destination host/port/CIDR/DNS policy. |
| [`RouterFileConfig`](../src/file_config.rs) | Strict file representation and environment-secret mapping. |

The defaults and hard ceilings below are applied by the file loader and
programmatic validation. Do not treat an unlisted builder field as a promise of
an unbounded value.

## Top-level fields

| Field | Default or rule |
| --- | --- |
| `listener` | Required socket address; production commonly uses `0.0.0.0:4000` behind a TLS proxy. |
| `graphqlPath` | `/graphql`; absolute, non-root, without query or fragment. |
| `anonymousDevelopment` | `false`; mutually exclusive with authentication and unsuitable for production. |
| `introspection` | `false`. `true` enables `__schema` and `__type`; with authentication configured they also need a valid bearer. The depth limit applies either way. |
| `refusalOutcome` | `false`. `true` adds `extensions.outcome: "refused"` to each error of an operation refused before any subgraph request. See [Refusal outcome](#refusal-outcome). |
| `maskSubgraphErrors` | `all`. See [Subgraph errors](#subgraph-errors). |
| `subgraphErrorCodeAllowlist` | Empty. Used with `maskSubgraphErrors: "allowlist-by-code"`. |
| `subgraphErrorLogging` | Truncated messages and 20 warning events per second per router instance. |
| `authentication` | Required unless anonymous development is explicitly enabled. |
| `scopeMatcher` | Omitted means exact-string matching. `kind: "hierarchical"` requires the `auth-agql` feature. |
| `subgraphs` | At least one static source is required. |
| `allowPlaintextHttp` | `false`. Outbound `http` URLs are accepted only for `localhost` and loopback IP literals; `true` also accepts them for other hosts. See [Outbound transport](#outbound-transport). |
| `useEnvironmentProxy` | `false`. The schema client ignores proxy environment variables; `true` routes it through them. See [Outbound transport](#outbound-transport). |
| `forwardedHeaders` | Empty. Credential, cookie, hop-by-hop, transport, forwarding/client-IP, client-certificate/mTLS, proxy caller-identity, router-internal (`x-graphql-orm-router*`, `graphql-orm-router*`), and underscore-containing names are rejected. |
| `schemaFetchTimeoutMs` | 10000. |
| `maxSdlBytes` | 2097152 per SDL response. |
| `maxDescriptorBytes` | 2097152 per router descriptor response; valid range 1–16777216 (16 MiB). |
| `maxExtensionPayloadBytes` | 1048576 per descriptor extension payload; valid range 1–16777216 (16 MiB) and no greater than `maxDescriptorBytes`. |
| `schemaPollIntervalMs` | 30000. |
| `schemaRefreshAttempts` | 2; valid range 1–10. |
| `schemaRefreshRetryDelayMs` | 100 and no greater than the poll interval. |
| `publicRequestTimeoutMs` | 60000; valid through 300000. |
| `subgraphRequestTimeoutMs` | 30000; valid through 300000. |
| `operationDeadlines` | Empty. See [Operation deadlines](#operation-deadlines) for bounded HTTP query and mutation overrides. |
| `maxOperationDeadlineMs` | 300000; valid range 300000–1800000. Limits what an `operationDeadlines` rule may ask for. See [Deadlines above 300 seconds](#deadlines-above-300-seconds). |
| `maxSubgraphConnectionsPerHost` | 100; valid range 1–10000. |
| `gracefulShutdownTimeoutSeconds` | 10 whole seconds; valid range 1–60. See [Shutdown](operations.md#shutdown). |
| `requestLimits` | Production-bounded defaults described below. |
| `subscriptions` | Disabled; enabling it requires authentication. |
| `admin` | Disabled; enabling it requires public authentication, its own `admin.authentication` with an audience public tokens do not carry, and a listener port distinct from the public port. |
| `telemetry` | JSON/info logs; metrics exporter disabled. |
| `nodeLookup` | Disabled. `{}` enables the router-hosted node lookup; `maxNodes` defaults to 100, valid range 1–10000. |
| `byteRoutes` | Empty, so no byte route is served. See [Byte routes](#byte-routes). |

Durations must be nonzero. Values over their hard safety ceilings fail before
binding.

## Operation deadlines

A slow operation may need more time for a single subgraph response and for the
request as a whole. Keep the ordinary limits and add a rule for that operation.
For example, this fragment allows a 75-second fetch and 90 seconds overall for
`mutation Rename($id: ID!, $name: String!) { renameProduct(id: $id, name: $name) { id } }`
(without a trailing newline).

```json
{
  "publicRequestTimeoutMs": 60000,
  "subgraphRequestTimeoutMs": 30000,
  "operationDeadlines": [{
    "documentSha256": "26293b1108783a5c213b094034ba8b405daf54230f6b4f87531820312922bc35",
    "operationName": "Rename",
    "subgraphs": ["products"],
    "publicRequestTimeoutMs": 90000,
    "subgraphRequestTimeoutMs": 75000,
    "returnTransportMs": 5000
  }]
}
```

Library hosts can pass `OperationDeadline::new` with the same six values in
that order to `RouterConfig::with_operation_deadline`. Restart to change rules.

- Hash the reviewed document's exact UTF-8 bytes with SHA-256. Use 64 lowercase
  hex digits. Even whitespace changes the digest. The router hashes the text
  it will execute after persisted-document resolution and checks the selected
  GraphQL operation name. Client-supplied IDs or names alone cannot qualify.
  Variables may vary, so choose a budget suitable for all authorized inputs.
- Each document and operation pair may appear once. List one or more distinct
  static subgraph names. Every fetch in the authorized plan must be covered,
  including joins and conditional branches. An unlisted destination, a changed
  document, or another operation in that document keeps both ordinary limits.
  Authentication, authorization, request limits and network checks still apply.
  WebSocket operations, subscriptions and byte routes do not use these rules.
  [Private continuation queries](../README.md#private-continuation-queries)
  keep both ordinary timeouts even when the same operation qualifies over
  public HTTP.
- Use whole milliseconds. Each deadline must be at least its ordinary value and
  at most 300000, unless [`maxOperationDeadlineMs`](#deadlines-above-300-seconds)
  allows more. Reserve a positive `returnTransportMs` for response processing.
  The fetch timeout plus this reserve must fit within the public timeout.
  Invalid settings fail during preparation.
- The ordinary timer runs while the router reads the body, validates and plans.
  Once the authorized plan matches, the public deadline extends from the same
  start time. Each sequential or parallel fetch uses the earlier of its own
  deadline and the shared public deadline minus the reserve. Both include
  time waiting for a slot shared with private clients at that origin. In the example,
  a fetch starting 60 seconds in has at most 25 seconds left. The reserve
  leaves time to return a result and cannot guarantee delivery to a slow client.
- Cancellation is cooperative. At expiry the router stops polling the handler
  or fetch. It cannot interrupt synchronous work already running or guarantee
  cancellation or rollback of a write the subgraph has accepted.
  A timeout after dispatch can leave a mutation's outcome unknown. The router
  never automatically retries the mutation or adds a refusal marker on timeout.
  See [Refusal outcome](#refusal-outcome).

When rules are configured, the router can time out an HTTP request before
Hive records its duration, status or GraphQL error, even for an unmatched
operation. The router still counts the GraphQL error. A scoped fetch that
expires before Hive's own transport timer can also skip Hive's client error
recording and HTTP/2 connection retirement on header timeout. Monitor
timeouts at the HTTP boundary as well as in Hive's exported metrics.

### Deadlines above 300 seconds

Some mutations run several steps in a row and need more than 300 seconds even
when every step is healthy. `maxOperationDeadlineMs` (programmatically
`RouterConfig::with_max_operation_deadline`) raises the limit that applies to
rules. This fragment allows 361 seconds for the fetch and 390 seconds overall:

```json
{
  "maxOperationDeadlineMs": 390000,
  "operationDeadlines": [{
    "documentSha256": "26293b1108783a5c213b094034ba8b405daf54230f6b4f87531820312922bc35",
    "operationName": "Rename",
    "subgraphs": ["products"],
    "publicRequestTimeoutMs": 390000,
    "subgraphRequestTimeoutMs": 361000,
    "returnTransportMs": 5000
  }]
}
```

The setting gives no operation more time by itself. Only a matching rule does,
and every other requirement for rules stays the same. `publicRequestTimeoutMs`
and `subgraphRequestTimeoutMs` at the top level keep their maximum of 300000.

The highest allowed value is 1800000, which is 30 minutes. Set it no higher than
your longest rule needs. The client learns nothing until the operation ends. If
work can take longer, or must survive a restart, let the mutation start a job
and return its ID.

Before you raise the limit, check everything that could end such an operation
earlier:

- **Proxies, load balancers, firewalls and clients.** The router sends nothing
  to the client and receives nothing from the subgraph while it waits, and it
  sends no TCP keep-alive probes. An idle timeout anywhere on either path must
  be longer than the operation, and so must any limit on the total request
  time. Many defaults are between 60 and 350 seconds.
- **The subgraph.** Its own request, transaction and lock timeouts apply.
- **Restarts.** The raised deadline does not protect an operation from a
  restart. A shutdown waits at most `gracefulShutdownTimeoutSeconds`, which
  cannot exceed 60, and then cuts whatever is still running. The outcome of a
  mutation is then unknown. Take the instance out of rotation and wait for long
  operations to end before you stop it. See [Shutdown](operations.md#shutdown).
- **Access tokens.** The router validates the caller's token once, when the
  operation starts, and forwards the same token to every fetch. If an operation
  makes several fetches in a row, a later one can carry a token that has expired
  by then, and the subgraph can refuse it. Use a token that outlives the
  operation.
- **Connection slots.** Each long operation holds a client connection for its
  whole duration, and one of the `maxSubgraphConnectionsPerHost` slots for as
  long as its subgraph takes to answer. Count how many can run at once and keep
  the setting well above that. Otherwise ordinary requests to the same host wait
  for a slot, and time out, until a long operation ends.

The router's own listener has no timeout that ends a request in progress.

## Refusal outcome

`refusalOutcome: true` (programmatically `RouterConfig::with_refusal_outcome(true)`)
lets a client tell that an operation never ran. Each error of an operation the
router refused before it sent any subgraph request carries
`extensions.outcome: "refused"` beside its `code`. The value is the one
generated ORM services put on their mutation errors (`refused`, `failed`,
`committed`, `unknown`; see the
[shared vocabulary](../../../docs/reference/graphql-orm/error-codes.md#router-refusal-outcome)),
so one client rule covers a refusal by the router and by a service.

It is off by default because it adds an extension field to existing
responses. It changes no code, message, path or HTTP status.

Marked, over HTTP and the WebSocket gateway alike:

- the router's own refusals: an invalid or unverifiable bearer, a root or
  nested `@authenticated`/`@requiresScopes` refusal and an unavailable
  authorization state (`UNAUTHENTICATED`, `FORBIDDEN`), the field limit
  (`OPERATION_LIMIT_EXCEEDED`), the request JSON and document limits
  (`BAD_REQUEST`, `OPERATION_LIMIT_EXCEEDED`, `GRAPHQL_VALIDATION_FAILED`), a
  subscription over HTTP
  (`SUBSCRIPTIONS_NOT_SUPPORTED`), anonymous introspection, persisted-document
  refusals (`PERSISTED_DOCUMENT_*`, and `SERVICE_UNAVAILABLE` when the
  persisted-document runtime cannot be verified), and the WebSocket gateway's
  admission refusals (`SUBSCRIPTION_LIMIT_EXCEEDED`, `REQUEST_TOO_LARGE`, an
  ambiguous operation, an unavailable authority, a subscription refused
  while continuity is lost, and `ROUTER_SHUTTING_DOWN`);
- the engine's refusals before execution: request and body errors, parse
  failures and the token limit, validation failures and the depth, alias and
  directive limits, `BAD_USER_INPUT` variable coercion,
  `INTROSPECTION_DISABLED` and `MUTATION_NOT_ALLOWED_OVER_HTTP_GET`. Over the
  WebSocket gateway the engine reports these with one pipeline code, such as
  `GRAPHQL_VALIDATION_FAILED`, and only the codes it raises before execution
  are marked.

Never marked:

- any error of an operation for which a subgraph request started, including a
  partly executed operation, a subgraph's own errors and the router-hosted
  Node lookup;
- an execution failure, the request timeout (`GATEWAY_TIMEOUT`), and
  terminal subscription errors such as `SUBSCRIPTION_SCHEMA_RELOAD`,
  `SUBSCRIPTION_AUTHORIZATION_CHANGED` and `SUBSCRIPTION_CONTINUITY_LOST`
  after a subscription started;
- byte-route responses, which are not GraphQL operations.

With default [subgraph error masking](#subgraph-errors), an `outcome` that a
subgraph sent reaches the client unchanged. The opt-in masking policies retain
only `code` in downstream error extensions. Read an absent `outcome` as unknown.

## Subgraph errors

The client-facing policy applies to GraphQL errors returned by downstream
fetches for queries and mutations over HTTP or the WebSocket gateway.
Streaming subscription events use Hive's existing behavior because the
pinned engine omits the subgraph execution hooks for those streams.

| `maskSubgraphErrors` | Client response |
| --- | --- |
| `all` | Default. Uses the existing response format and masks downstream messages as `Unexpected error`. |
| `allowlist-by-code` | Passes through original messages only for exact, case-sensitive codes in `subgraphErrorCodeAllowlist`. Missing or unmatched codes stay masked. |
| `none` | Passes through all original downstream GraphQL error messages. Use only in trusted deployments. |

Both opt-in modes retain the existing response `path` and `extensions.code`
and drop other error extensions, including `outcome`. A downstream message can
disclose internal details or sensitive data even for a familiar error code.
Review every code before adding it to the allowlist.

The allowlist applies to every subgraph; it is not scoped per subgraph.
Matching trusts the code a subgraph supplies, so any subgraph, or any upstream
error that a subgraph forwards verbatim with an allowlisted code, discloses its
message. Use the allowlist only when every configured subgraph is trusted to
assign codes.

The router refuses to start when `subgraphErrorCodeAllowlist` lists any code
without `allowlist-by-code`, or when `allowlist-by-code` has an empty
allowlist.

```json
{
  "maskSubgraphErrors": "allowlist-by-code",
  "subgraphErrorCodeAllowlist": ["INVALID_INPUT", "FORBIDDEN"],
  "subgraphErrorLogging": {
    "message": "redacted",
    "maxEventsPerSecond": 20
  }
}
```

Logging is independent of what the client sees. The
`graphql_orm_router::subgraph_errors` target emits a warning per downstream
GraphQL error, subject to the shared cap. Each event includes the router's
correlation ID, the supplied `operationName` up to 128 characters when
present, the subgraph name, the JSON-encoded downstream response path before
federated path rewriting, the supplied `extensions.code` when present, and
the message under `subgraph_error_message`. The router does not include
request variables, other request headers, bearer tokens, or response data
as event fields. A subgraph can embed sensitive information in its error
message.

Set `subgraphErrorLogging.message` to `full` (the whole message, with no
length bound), `truncated` (default, the first 256 Unicode characters), or
`redacted` (the fixed string `[redacted]`). Use `redacted` where downstream
messages may contain sensitive details. While warnings are enabled for the
`graphql_orm_router::subgraph_errors` target, router log events emitted after
the request is parsed also carry `client_operation_name`. The router keeps the
first 128 characters of the operation name and records it only if they are
ASCII letters, digits and `_`.
`maxEventsPerSecond` is a positive integer, defaults to 20, and applies
across all downstream fetches on one router instance. Periodic summary
events report the number of error events dropped by the limiter.

Library hosts can use `RouterConfig::with_subgraph_error_masking` and
`RouterConfig::with_subgraph_error_logging`.

## Outbound transport

Static subgraph `graphqlUrl`, `sdlUrl`, and `protocolUrl`, byte route
`upstream`, and trusted dynamic subgraph `metadataUrl`, `graphqlOrigin`, and
`schemaOrigin` must use `https`, unless their host is `localhost` or a loopback
IP literal. A plaintext `http` URL to any other host fails validation unless
`allowPlaintextHttp` (programmatically `RouterConfig::allow_plaintext_http`) is
`true`. Enable it only where the network path is protected another way, such as
a private service mesh. The JWKS and role-scope catalogue URLs keep their own
stricter rule described under [Authentication](#authentication).

The schema client that fetches SDL and router-protocol descriptors connects
directly and ignores `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, and `NO_PROXY`.
`useEnvironmentProxy` (programmatically `RouterConfig::use_environment_proxy`)
routes it through those variables. The JWKS client has its own
`authentication.useEnvironmentProxy`. Subgraph execution, byte routes, and
dynamic registration never use a proxy.

## Node lookup

`nodeLookup` (programmatically `RouterConfig::with_node_lookup(NodeLookupConfig)`)
adds `Query.node(NodeId: ID!): Node` and `Query.nodes(NodeIds: [ID!]!): [Node]!`.
Each candidate graph is scanned for object types with `NodeId: ID!` and a
resolvable `@key(fields: "NodeId")`, which graphql-orm generates for
`#[graphql_entity(node_id)]`. When at least one exists, the router adds the
reserved subgraph `graphql-orm-node` to the same atomic candidate. That subgraph
owns `interface Node @key(fields: "NodeId")` and has one
`@key(fields: "NodeId", resolvable: false)` stub per type. It is never contacted
over the network: the router answers its fetches in-process from the graph each
request is pinned to.

The router decodes only the typename and returns `{ __typename, NodeId }`. The
planner fetches every other field from the owning subgraph through `_entities`,
one fetch per subgraph for any number of identities. The router authorizes no
record: an unreadable row is `null` exactly like a missing one. A malformed
identity, or one whose typename is not a composed `Node` type, is `null`. A
`nodes` list longer than `maxNodes` fails with `INVALID_INPUT`. With
authentication, `node` and `nodes` require an authenticated caller.

Subgraphs must not declare `interface Node` themselves: `graphql-composition`
0.12.2 requires every subgraph that defines it to define every implementation.
`@interfaceObject` is not used.

## Authentication

`authentication` requires `jwksUrl`, `issuer`, and a non-empty `audiences`
array. JWKS uses HTTPS. Plain HTTP is accepted only for loopback when
`allowInsecureLoopbackJwks` is explicitly true. Optional bounds are
`cacheTtlSeconds`, `refreshIntervalSeconds`, `requestTimeoutMs`,
`maxJwksBytes`, and `leewaySeconds`. `acceptLegacyScopes` defaults false.
`useEnvironmentProxy` defaults false, so the JWKS and role-scope catalogue
client ignores proxy environment variables unless it is set.

A JWKS document keeps every RS256 verification key that has a key ID. Keys of
other types, encryption keys, keys without an ID, and entries the router cannot
parse are skipped rather than rejecting the document. A document with no
usable key, or with two usable keys under one ID, is refused and the previous
key set stays in use.

A bearer that names a key ID missing from the cached set is refused, and asks
for one background JWKS refresh so a key the issuer has just rotated in works
for the next request. `unknownKeyRefreshCooldownSeconds`, default 30 and at
most 86400 (one day), is the minimum time between such refreshes, which bounds
how often forged key IDs can make the router contact the issuer. The scheduled
refresh is unaffected. Initial, scheduled, and unknown-key JWKS fetches run one
at a time, so a slow older fetch never replaces a newer key set.

`roleScopeCatalogue` is optional and requires `auth-agql`. Select exactly one
of literal `url` or `urlFromEnv`. Request headers are loaded only through
`requestHeadersFromEnv`; values never appear in JSON or diagnostics. Optional
bounds are `cacheTtlSeconds`, `maximumStalenessSeconds`,
`maximumSignedLifetimeSeconds`, `clockSkewLeewaySeconds`,
`retryBackoffSeconds`, `maximumRetryBackoffSeconds`, and `maxBodyBytes`. The default response bound is
2 MiB for the complete signed JSON envelope, including the catalogue repeated
inside its JWS. An explicit lower limit still applies. This is separate from
the JWKS and public GraphQL request-body limits. Its URL is HTTPS-only except for
explicit loopback development. The literal `allowInsecureLoopbackHttp` flag or
`allowInsecureLoopbackHttpFromEnv` can opt into that development exception,
but both cannot be set together.

JWKS remains the startup authentication dependency. The role catalogue is
loaded after it, in one attempt bounded by `requestTimeoutMs`, before the
listener opens. If that attempt fails, the router starts anyway and retries in
the background. The delay starts at `retryBackoffSeconds` (default 1) and doubles
up to `maximumRetryBackoffSeconds` (default 60). Requests that need the
catalogue, and the ordinary authentication refresh loop, also ask for a refresh.
A catalogue endpoint that always takes longer than `requestTimeoutMs` never
loads, so raise that timeout if it is slow. A fetch verifies the RS256 signature
with the JWKS cache and binds the exact catalogue, issuer, audience, purpose,
and independently configured signed lifetime. `cacheTtlSeconds` is only the
soft refresh age; it does not cap issuer lifetime.

When configured, the distinct typed `authorization_roles` claim expands
through the last signature-verified catalogue and is unioned with direct token
scopes. Application `roles` are not expanded. Unknown authorization roles fail
explicitly and request an immediate refresh. A snapshot is stale from its soft
age or its signed expiry, whichever comes first. A failed refresh keeps serving
the last verified snapshot after that point for at most
`maximumStalenessSeconds` (default 900, at most 86400, `0` refuses as soon as the
snapshot is stale), incrementing `role_scope_stale_serve_total` and emitting
rate-limited warning logs. Past that bound, role-bearing credentials fail
closed as unavailable (HTTP 503 / WebSocket refusal) and increment
`role_scope_stale_refusal_total` until a refresh succeeds. A role-bearing
credential also fails closed when no verified snapshot is available or its
role remains unknown. Direct-scope-only credentials do not depend on the
optional authority source. Every failed catalogue load or refresh
increments `role_scope_refresh_failure_total` and logs its redacted reason. The
startup load is the exception: it runs before logging is set up, so the router
logs a warning without the reason when it starts without a catalogue, and each
failed retry logs the reason. `--check` prints the reason to standard error.

Staleness is measured on a monotonic clock. When a snapshot is accepted, the
router converts its signed expiry and soft age into a remaining lifetime once,
using wall time, and from then on counts elapsed time only. Moving the wall
clock back after a refusal does not reopen the snapshot, and moving it forward
does not extend it. A wall clock earlier than the snapshot's load time still
fails closed. Whether the monotonic clock advances during system suspend is
platform dependent. Where it pauses, a suspended process keeps its remaining
catalogue lifetime after resume. Where that matters, restart the router or
force a refresh after resume.

A role-expanded principal carries its snapshot's refusal deadline and
generation (`AuthenticatedPrincipal::authority_valid_until` and
`authority_generation`). Each accepted snapshot is a new generation. An HTTP
request authenticates per request. A WebSocket connection keeps its principal,
so the router re-authenticates the connection's retained bearer against the
current snapshot, in both the public gateway and the private endpoint, before
its next operation once the deadline passes or the generation changes. The
result replaces the old scopes and is never merged with them, so a refreshed
catalogue's removals apply to the next query, mutation or subscription. The
same check runs without client activity at the deadline and every 500 ms
(one atomic read). When the effective scopes change, the connection's
subscriptions end with `SUBSCRIPTION_AUTHORIZATION_CHANGED`, and a
resubscription is authorized against the new scopes. Subscriptions keep
running when the scopes are unchanged. A stale snapshot refuses the operation
with `UNAUTHENTICATED` and ends the subscriptions with the same error. The
socket stays open in both cases. Only role-bearing connections retain their
bearer in memory, and it is never logged. Direct-scope connections are
unaffected.

The router validates asymmetric public keys only (default `RS256`, plus any
configured classical or, with `--features pqc`, RFC 9964 ML-DSA algorithms).
Configuration has no private-key, token-signing, session, refresh-token, or
RSA-decryption field.

Scope matching is a separate resource-server policy. Omission or
`{"kind":"exact"}` preserves exact-string compatibility. With the
`auth-agql` feature, `kind: "hierarchical"` accepts these optional fields:

| Field | Default or rule |
| --- | --- |
| `separator` | `.`; one visible character other than an ASCII letter, digit, `-` or `_`. |
| `wildcard` | `*`; one non-empty segment without whitespace, containing a character other than an ASCII letter, digit, `-` or `_`. |
| `wildcardMatchesMultiSegment` | `true`; a trailing wildcard matches the remaining hierarchy. |
| `allowUniversalWildcard` | `false`; a bare wildcard has no implicit authority. |
| `superScopes` | Empty; each listed grant satisfies ordinary requirements. |
| `allowSuperScopesForExactOnly` | `false`; when enabled, exactly configured super-scopes also satisfy exact-only requirements. |
| `exactOnlyScopes` | Empty; wildcard-derived grants never satisfy a listed requirement. |
| `exactOnlyScopePatterns` | Empty; wildcard-derived grants never satisfy matching resource-qualified requirements. |

Exact-only requirements always reject wildcard-derived matches. Direct exact
grants remain valid. Configured super-scopes remain excluded by default and
become valid only when `allowSuperScopesForExactOnly` is explicitly enabled;
membership in `superScopes` and `exactOnlyScopes` is exact and case-sensitive.
In `exactOnlyScopePatterns`, use wildcards as whole segments, such as
`records.*`. `AgqlScopeMatcher::hierarchical` rejects in-segment wildcards such
as `records*` for both file configuration and programmatic setup. Hosts are
responsible for validating opaque matchers passed to `AgqlScopeMatcher::new`.
File configuration lists are normalized and deduplicated at startup. The
router applies this one matcher to fixed and rendered operation requirements.
Resolver guards remain authoritative.

A rendered requirement substitutes each `{argument}` with that argument's
value only when the value is one plain segment: 1–256 ASCII letters, digits,
`-` or `_`. Any other value fails the template, so a separator or wildcard in a
client argument never reaches the matcher. Use a fixed scope or `SubgraphOnly`
authorization for an argument that can carry other characters. Preflight
refuses any client root field the active descriptors do not describe; only
Federation's planner-owned `_entities` and `_service` are outside the
descriptor contract.

For programmatic setup, `JwksAuthenticationConfig::new` requires a JWKS URL,
issuer, and non-empty audiences. It defaults to allowed algorithm `RS256`
(`with_allowed_algorithms` / file-config `authentication.allowedAlgorithms`
select asymmetric [`JwsAlgorithm`](../src/jwt.rs) values, including case-sensitive
`"ML-DSA-44"`, `"ML-DSA-65"`, and `"ML-DSA-87"` when compiled with the opt-in
`pqc` feature), a 15-minute key cache, 5-minute refresh interval, 5-second
request timeout, 1 MiB JWKS body limit (up to 128 keys), zero clock leeway,
rejected legacy scope arrays, HTTPS-only verification, no environment proxy,
and a 30-second unknown-key refresh cooldown. Leeway may not exceed five
minutes; insecure HTTP is an explicit loopback-only development setting.
Without `--features pqc`, configuring an ML-DSA algorithm fails closed with
`InvalidConfiguration`, valid public RFC 9964 `kty: "AKP"` keys in a mixed JWKS
are skipped while usable signing keys remain active, and AKP-only sets fail
closed. With `--features pqc` (`pqc = ["auth-agql", "agql-auth/pqc", "dep:ml-dsa"]`,
backed by RustCrypto `ml-dsa` 0.1.3 — **not independently audited and not FIPS
140-validated**), allowed ML-DSA `kty: "AKP"` keys are validated strictly
(exact FIPS 204 public-key length, per-key algorithm pinning) and verify both
bearer tokens and signed role-scope catalogues alongside classical keys. ML-DSA
bearer tokens on `JwksAuthenticationProvider` use the same standard RFC 7519
claim validation (`iss`, `sub`, `aud`, `exp`, optional `nbf` with `leeway`,
`scope`/`scopes`, optional `authorization_roles`, and explicit `"bearer
credential is expired"` classification) and protected-header checks (`crit` and
`b64: false` refusal) as classical JWKS keys, so both `agql-auth` and standard
non-`agql-auth` OIDC/JWT issuers are supported. `JwksAuthenticationProvider`
does not interpret `cnf`, `typ`/`purpose`, or `sid` for any algorithm; issuers
that sign sender-constrained or non-access JWTs with the same key, issuer, and
audience must use `AgqlAuthenticationProvider`, and signed role-scope catalogues
retain `agql-auth`'s strict validation.
Symmetric `kty: "oct"`, private key material (`"priv"`, `"d"`), and malformed
classical or allowed AKP keys always fail closed. Deployments running router
artifacts built before `#486` must upgrade before any issuer adds a
`kty: "AKP"` key to its JWKS. Deployments lowering
`requestLimits.maxRequestHeaderBytes` (default 64 KiB) or
`subscriptions.maxClientMessageBytes` (default 64 KiB) should leave at least
16 KiB for post-quantum ML-DSA bearer tokens. These fields are configured by
the `with_*` methods in the [source type](../src/jwt.rs).

### Nested directive authorization

An authenticated router also evaluates the Federation `@authenticated` and
`@requiresScopes` directives that composition kept in the supergraph, on every
selected field of the normalized operation, at the root and below it. It runs
in the same two places as the descriptor check: when the request is analysed,
and again with complete variables before execution, so no subgraph request
opens for a refused operation. Subscriptions are checked at admission; a
connection whose scopes change ends its subscriptions, and a resubscription is
checked against the new scopes.

- A field `P.f` returning named type `R` requires the rules on `P`, on `P.f`,
  and on `R`, all of them.
- A field selected on an interface also requires, for every object type that
  implements it, the rules on that type, on its field, and on that field's
  return type, because the field may resolve on any of them.
- A field of a type that implements an interface also requires the rules
  declared on the same field of that interface and on the interface itself,
  including rules a subgraph declares on an `@interfaceObject` type.
- An inline fragment, or a fragment spread (normalized into one), requires
  the rule on its type condition. Aliases change only the reported path.
- `@requiresScopes(scopes: [["a", "b"], ["c"]])` holds when every scope of at
  least one inner list is granted, matched with the configured scope matcher.
  It implies authentication.
- When several subgraphs declare `@requiresScopes` on the same type or field,
  every subgraph's declaration must hold. Composition merges them into one
  list of alternatives, so the router reads each subgraph's own declaration.
  Directive names are resolved as composition resolves them: `@link`
  imports and `as:` renames, the link's namespace prefix, an unknown prefix
  stripped, and the unprefixed names when Federation v2 is not linked or the
  composite-schemas specification is.
- A graph is refused when it is built if a declaration is malformed (an
  empty list or set, or a scope that is not a non-empty string); if a
  directive application whose name, with or without a `<prefix>__`, is
  `requiresScopes`, `authenticated` or an import alias of either does not
  resolve to Federation's directive; if either directive is placed on an
  argument, input field, enum value, union, input object, directive argument
  or the schema; or if the composed directives cannot be matched to the
  declarations they came from. Every declaration is recorded on its own, so
  one whose scope sets also appear in another declaration still applies.
- Fragments marked `@defer` and fields marked `@stream` are checked like any
  other selection.
- `@skip` and `@include` are applied as for root fields: a selection left out
  by its condition is not checked.
- `__typename` is never refused. `__schema` and `__type` follow the
  introspection setting.

A refused selection refuses the whole operation, as a refused root field does:
the response has no `data`, and each error carries `UNAUTHENTICATED` (no
caller) or `FORBIDDEN` (a scope is missing) and the selection's `path` by
response key, without naming the rule. At most 32 errors are reported. This is
the Federation "reject" mode for unauthorized fields; the router does not
offer the mode that removes the field and returns partial data. Each distinct
rule is evaluated once per operation, and selection sets that cannot reach a
rule are not walked.

The router never grants: a selection the directives allow is still authorized
by its subgraph's resolver guards and policies. Anonymous development mode has
no authorization catalogue and evaluates no directives.

## Static subgraphs and secrets

Each `subgraphs` entry requires `name`, `graphqlUrl`, and `sdlUrl`.
Authenticated deployments also require `protocolUrl`. An optional
`subscriptionWebsocketPath` replaces only the path used for the upstream
WebSocket.

Secret header values cannot appear in JSON. Map a header name to an environment
variable name:

```json
{
  "schemaHeadersFromEnv": {
    "authorization": "PRODUCTS_SCHEMA_AUTHORIZATION"
  }
}
```

A missing, empty, or non-UTF-8 variable fails startup. Schema credentials are
used only for that source's descriptor and SDL fetches. They are never copied
to GraphQL execution. A separately validated original client bearer is the only
authorization credential propagated to an execution destination.

## Request and WebSocket limits

The default `requestLimits` are 1 MiB body, 64 KiB aggregate headers, 10000
parser tokens, depth 20, 50 aliases, 100 directives, and normalized field cost
500. Every value is configurable with its matching `max...` JSON field and
must remain within the crate's hard safety ceiling.

Request JSON, in a body or in the `variables` and `extensions` query
parameters, also has a fixed nesting limit. It is refused with 400 `BAD_REQUEST`
when arrays and objects nest more than 200 levels deep.

The router checks every GraphQL document before validation, over HTTP and the
WebSocket gateway. These limits need no configuration. Three grow with
`maxFields` and one with `maxDepth`, from the default upward, and each stops at
a maximum:

| Limit | Default | When the host raises a limit | Counts |
| --- | --- | --- | --- |
| Selection sets around a selection once fragments are expanded | 256 | Follows a `maxDepth` above 256, up to 512 | Every operation and fragment |
| Growth once fragments and object types are expanded: selections, directives and argument values, with long names and strings counted by length | 80,000 above the size written | 160 for each field of a `maxFields` above 500, up to 200,000 | The selected operation, and all fragments together without object types |
| Comparisons between overlapping selections | 250,000 above the size written | 500 for each field of a `maxFields` above 500, up to 500,000 | Every operation and fragment |
| Steps to copy fragments on interfaces and unions for their object types, and to compare and merge the copies of each field while planning | 50,000,000 | 100,000 for each field of a `maxFields` above 500, up to 150,000,000 | The selected operation |
| Estimated memory to copy fragments on interfaces and unions, and estimated memory to plan the response | 250 MB for each of the two | Fixed | The selected operation |
| Times one field can be merged in one place of the response | 1,000 | Fixed | The selected operation, as it is after identical selections were merged |
| Ways through the subgraph requests of a mutation | 500,000 | Fixed | The selected operation, just before planning |
| Object types of the interface and union fragments around each field, added up | 500,000 | Fixed | The selected operation, just before planning |
| Text needed to report conflicting selections | 1 MiB | Fixed | Every operation and fragment |
| Text needed to check variable uses in shared fragments | 8 MiB | Fixed | Every operation |
| Bytes in one name | 1,024 | Fixed | Every operation and fragment |
| Introspection lists (`fields`, `interfaces`, `possibleTypes`, `inputFields`) inside each other | 2 | Fixed | The selected operation |

Lowering `maxFields` or `maxDepth` does not lower these limits, and neither does
raising `maxFields` to 500 or `maxDepth` to 256 raise them. The limits on growth,
copies and comparisons estimate the work or memory an operation takes; they do
not measure it exactly.

- **Growth.** A document is never refused for the size it was written with. A
  fragment or field on an interface or union counts once for each object type
  the router expands it to, and repeating one very many times counts for merging
  the copies as well. A selection that a constant `@skip(if: true)` or
  `@include(if: false)` drops does not count.
- **Copies.** A fragment on an interface or union is copied for each object type,
  with what is in it. Copies that are dropped again, because they contain a
  fragment for another object type, count as well. So do the object types of an
  interface, for each selection on it. The copies multiply with each level of
  nesting. Planning compares each copy
  with the earlier ones in the same place of the response, so this work grows
  with the square of their number. Where a field is planned for each object type,
  the object types below it count once for the field as selected and once for
  each merge, not for every copy. Each object type around a copy counts as one
  step, and each `@skip` or `@include` with a variable as ten, or more if the
  variable's name is long. Fragments with such conditions inside each other count
  for everything in them, once more for each level, and every field in them
  counts in each place of the plan with the square of the conditions around it.
  So do the copies of a
  mutation's root fields, and every field that is merged into the plan for the
  response, for each object type it can return. A field inside a fragment on an
  interface or union also counts for the object types of that fragment, and a
  field that returns an enum for each of the enum's values. Hive finds the list
  of object types or enum values that a field returns by comparing it with the
  other lists of the same length that it stored, so such a field also counts,
  in each place, for the members its list shares with those lists in the
  schema. The same operation
  always takes the same number of steps, in every process and after every
  supergraph reload. The refusal is the same as for growth.
- **Memory.** The router estimates the memory Hive takes to expand the fragments
  of the selected operation and to plan its response, from the same counts, and
  refuses an operation that would need more than 250 MB for either. The
  estimate errs high. The bound is fixed, so a raised `maxFields` admits more
  steps but not more memory.
- **Raising `maxFields`.** At the highest limit on steps, the slowest operation
  the router accepts can take up to about three times as long to plan as at the
  default. Plan the router's CPU for that before raising `maxFields` above 500.
  A million steps take up to about four milliseconds on a core that has nothing
  else to do; other load on the host can make each step take longer.
- **Mutations.** Hive runs the root fields of a mutation one after another, and
  each waits for the last subgraph requests of the field before. A field that
  needs two requests at the same time doubles the ways through all of them, one
  that needs three triples them. A mutation can have about 17 root fields that
  each need two such requests, or 11 that need three. Root fields that need one
  request after another, or none but their own, hardly count. Split a larger
  mutation into several operations. The message is "GraphQL mutation has too many
  root fields that need several subgraph requests".
- **Comparisons.** Validation compares selections that give the same response
  name in one place, and remembers which fragments it has compared. The limit
  does so as well, so spreading one fragment many times costs little. A
  comparison of fields with many arguments, or of large selection sets, counts
  as more than one.
- **Conflicts.** Only a document that fails validation can reach this limit.
  Different fields may share a response name on object types that cannot both
  apply, and those do not count.

`maxFields` still limits the result, where repeated selections are merged. The
router can also find that an operation is at or beyond `maxFields` before it
validates the document; the refusal is the same as after validation.

The router also refuses an operation that selects a field with `@requires` on an
entity type with more than one key. The pinned Hive version cannot plan these
reliably. The message is "GraphQL operation selects a field with @requires on a
type with more than one key", with the code `OPERATION_LIMIT_EXCEEDED`. The keys
of a type are the different `fields` texts of its `@key` directives in all
subgraphs, so the refusal covers a type with:

- different keys, such as `@key(fields: "id")` in one subgraph and
  `@key(fields: "sku")` in another;
- several keys, also if every subgraph declares the same ones;
- one key written in another order, such as `"id sku"` in one subgraph and
  `"sku id"` in another;
- a second key with `resolvable: false`.

It applies as well when the field is selected through an interface, and to a
field that requires such a field. Declare the same single key, written the same
way, in every subgraph, or resolve the field without `@requires`. Fields with
`@requires` on a type with one key, and the other fields of the type, are not
affected.

An operation beyond a limit is refused with 400 `OPERATION_LIMIT_EXCEEDED`. A
fragment that spreads itself, directly or through other fragments, or an
untyped inline fragment (`... { ... }`) inside a `__schema` or `__type`
introspection selection (including through aliases, nested introspection
fields, and fragment spreads), is refused with 400 `GRAPHQL_VALIDATION_FAILED`.
Typed inline fragments and named fragments inside introspection remain allowed.
Over the WebSocket gateway the client receives an `error` message with the same
code, and the connection stays open. An operation that only exceeds `maxFields`
after normalization receives the same `error` message.

A document that fails validation is answered with at most 100 validation errors,
each with a message of at most 1 KiB and 64 KiB together. They come in the same
order every time.

### Choosing `maxFields` and `maxDepth`

The limits in the table above follow these two settings and have no settings of
their own. The defaults leave little room above the largest ordinary operations
the router is tested with, so they are not lower.

1. Start with the defaults.
2. Raise a setting only when an operation you need is refused, and only as far as
   that operation needs. Each step allows more work for every client.
3. Lower `maxFields`, `maxDepth`, `maxParserTokens` and `maxRequestBodyBytes` to
   what your largest operations use. This lowers the size of an operation that is
   answered. It does not lower the limits in the table.
4. If you know all operations in advance, accept only
   [persisted documents](#persisted-documents).

### Memory for cached operations

The router keeps recent work for distinct operations: 1,000 parsed documents,
1,000 normalized operations, 1,000 validation results and 1,000 query plans.
Together they hold at most an estimated 512 MiB. This budget covers every graph
the router still serves, and is not configurable.

Beyond the budget the router removes the largest entries first, down to three
quarters of it, and logs a warning with the number of entries removed. An
operation that was removed is still answered. It is parsed, validated and
planned again at its next use.

With 1,000 distinct operations of one kind, a release build took:

- about 0.1 GB for operations of 50 fields;
- 0.3 to 0.4 GB for screens that reuse 30 to 40 components in several lists.

Neither reaches the budget. Plan the memory of a deployment with these points in
mind:

- The sizes are estimates. They include the enum values and type names that a
  cached operation keeps from the schema, and the field lists that a query plan
  prepares to read its responses. The process can still hold more than
  the estimate, usually less than twice as much, because the allocator cannot
  return all the memory between values that stay.
- The router measures new entries every 100 milliseconds, so the caches can
  exceed the budget for that long.
- Requests in progress need memory of their own, which the budget does not
  cover. An allocator may keep some of it for each worker thread.

A literal value in the text makes each request a distinct operation, so clients
should send values as variables. If the warning repeats, look for operations
with large literal values.

### WebSocket and subscription limits

The default `subscriptions` limits are 1024 process-wide authenticated
connections, 384 process-wide connections waiting for `connection_init`, 128
connection attempts per second with one second of burst capacity, 32
operations per connection, downstream broadcast capacity 32, upstream buffer
capacity 1024, 64 KiB client messages (`maxClientMessageBytes`, enforced in the
WebSocket frame codec), 1 MiB server-to-client WebSocket gateway results
(`maxResultBytes`, configurable from 64 KiB to 16 MiB),
a 3000 ms `connection_init` deadline, a 60000 ms idle timeout (`idleTimeoutMs`,
which with a 60-second lower limit also sets the failure-free period that
restores one private-transport replacement),
and a 30000 ms server keepalive `Ping` interval (`pingIntervalMs`, defaulting
to half of `idleTimeoutMs`). After any server-initiated WebSocket `Close` frame
the router allows a short close-handshake grace period (1 s) before shutting
down the underlying TCP transport so silent peers cannot retain sockets outside
`maxConnections`. Configure the attempt budget with
`maxConnectionAttemptsPerSecond`. Excess attempts return HTTP 429 with
`Retry-After: 1`. All queues are bounded. Delivery is ephemeral and
unreplayed.

Admission uses two separate budgets. An upgrade holds a pending slot
(`maxPendingConnections`) until its `connection_init` bearer validates, the
socket closes, or the init deadline passes. Only a validated connection is
charged against `maxConnections`; if that budget is full at that moment the
socket closes with `1013`. Upgrades are refused with HTTP 503 when either
budget is full. Sockets that never authenticate therefore cannot occupy
authenticated capacity, although many idle upgrades can still delay new
handshakes until the init deadline frees pending slots. The attempt rate and the pending budget
are shared before any credential is known, so apply per-client connection
limits at the proxy or load balancer that sees client addresses.

The three pre-authentication settings work together. Unless
`maxPendingConnections` is set, it defaults to the number of upgrades the
attempt rate admits within one init deadline, rounded up and capped at
`maxConnections`: `min(ceil(maxConnectionAttemptsPerSecond ×
connectionInitTimeoutMs / 1000), maxConnections)`. The defaults give
`min(128 × 3, 1024) = 384`. With that sizing, a stream of upgrades that never
send `connection_init` reaches the attempt rate (HTTP 429) before it can fill
the pending budget. The exception is when `maxConnections` is the smaller
value. Changing the rate or the deadline resizes the default. An explicit
`maxPendingConnections` below that product lets fewer idle upgrades than the
rate admits fill the budget. A shorter deadline frees idle slots sooner.

Every subscription count (`maxConnections`, `maxPendingConnections`,
`maxConnectionAttemptsPerSecond`, `maxOperationsPerConnection`,
`broadcastCapacity`, and `subgraphBufferCapacity`) must be between 1 and
1048576 (2^20). Validation refuses larger values before any channel is built.

The administrative metrics report `router_websocket_connections` for
authenticated connections and `router_pending_websocket_connections` for
sockets still waiting for `connection_init`. A socket is counted in exactly one
of them.

The client message limit (`maxClientMessageBytes`, default and ceiling 64 KiB)
applies only to incoming client `graphql-transport-ws` messages, including
variables and base64 expansion. Bulk uploads belong on a bounded HTTP endpoint
or an application chunk protocol, not in one WebSocket operation.

Server-to-client GraphQL results over the WebSocket gateway are bounded
independently by `subscriptions.maxResultBytes` (default **1 MiB**, valid range
**64 KiB** to **16 MiB**; `SubscriptionConfig::with_max_result_bytes`; reported
by `--check` as `websocket_max_result_bytes`). Values below 64 KiB or above
16 MiB fail configuration load with `InvalidConfiguration`. HTTP GraphQL
responses have no byte bound of their own.

All gateway result bounds derive from `maxResultBytes`:

- **Exact per-operation bound (`maxResultBytes`):** enforced by the WebSocket
  gateway on every received frame for both one-shot results and subscription
  events.
- **Approximate pre-projection early refusal
  (`maxResultBytes + clamp(maxResultBytes / 16, 64 KiB, 1 MiB)`):** refuses
  oversized one-shot responses early before projection (`1 MiB + 64 KiB` at
  the 1 MiB default; `17 MiB` at the 16 MiB maximum). Because this check runs
  before projection and allows only 64 KiB of slack at the 1 MiB default, it
  counts fields fetched only for federation planning (such as entity
  `__typename`, unselected key fields, and `@requires` inputs), so results with
  many joined entities can be refused somewhat below `maxResultBytes`.
- **Private engine-to-gateway frame buffer ceiling
  (`maxResultBytes + 64 KiB`):** engine frames above this ceiling are drained
  on the fly without buffering or resetting the internal transport.
- **Per-connection result buffer budget (`maxResultBytes + 64 KiB`):** shared
  across queued subscription frames (stored as raw UTF-8 `next` payloads) and
  unsent public-socket write-buffer bytes, regardless of `broadcastCapacity` or
  `maxOperationsPerConnection`.

Any one-shot result or subscription event above `maxResultBytes` fails for that
operation only with `RESPONSE_TOO_LARGE` (one-shot `next` + `complete`, or
terminal subscription `error`, with earlier queued valid events for that
subscription delivered in order first unless the queue is already full), while
sibling subscriptions and the connection keep running.

Gating uses the `maxResultBytes + 64 KiB` byte budget alone rather than the
socket's ~16 KiB write watermark, so a client that reads normally or pauses
briefly while a large result drains keeps its subscriptions and receives
follow-up one-shots as long as the budget is not exceeded. When buffering a
result would exceed the budget, one-shot results fail for that operation with
`RESPONSE_BUFFER_EXCEEDED`, subscriptions fail with
`SUBSCRIPTION_CONTINUITY_LOST` (only the named subscription on queue overflow,
or all active subscriptions on that connection on dequeue/socket-budget
overflow; a `SUBSCRIPTION_CONTINUITY_LOST` frame that no longer fits in the
per-connection budget closes the socket with `1008` instead of being buffered
past it), and a stalled client that reaches the hard budget is closed with
WebSocket close code `1008` (`"Response buffer exceeded"`) and forcibly torn
down after 1 second if it does not read.

Counting the gateway's result buffers per connection—the
`maxResultBytes + 64 KiB` result buffer budget plus the separate
`maxResultBytes + 64 KiB` private engine-to-gateway read buffer ceiling—gives
an approximate steady-state gateway result-buffer bound of
`2 × (maxResultBytes + 64 KiB)` per connection:

| `subscriptions.maxResultBytes` | Approximate steady-state result buffers per connection | Approximate steady-state result buffers per router (`maxConnections = 1,024`) |
| --- | ---: | ---: |
| **1 MiB** (default) | **2 MiB + 128 KiB** (~2.13 MiB) | **2.125 GiB** (~2.13 GiB) |
| **16 MiB** (maximum) | **32 MiB + 128 KiB** (~32.13 MiB) | **32.125 GiB** (~32.13 GiB) |

These figures are approximate and exclude:

- the public read buffer (bounded by `maxClientMessageBytes` plus ntex
  read-buffer growth slack, and the same per pending pre-init socket),
- small unbudgeted control frames (`Ping`/`Pong`, `connection_ack`, and
  protocol errors),
- transient peak copies: up to `maxResultBytes + 64 KiB` while rewriting one
  `next` frame's public ID, plus an extra read-buffer allocation temporarily
  retained when queued subscription frames hold slices from a prior read
  buffer before draining, and
- engine-side execution memory inside Hive (separate, as it is for HTTP).

Raise `maxResultBytes` only when clients require larger WebSocket results, and
size `maxConnections` accordingly in tighter memory environments.

## Byte routes

A byte route serves a service's file download through the public listener, for
example an installer or an export too large to send as GraphQL. Byte routes
are off by default and fixed at startup; dynamic registration never adds one.
Each route maps one exact path prefix to one upstream base URL. Programmatic
hosts use `RouterConfig::with_byte_route(ByteRoute::new(prefix, upstream))`.

```json
"byteRoutes": [
  {
    "prefix": "/files",
    "upstream": "https://10.10.0.12:8443/downloads",
    "maxResponseBytes": 134217728
  },
  {
    "prefix": "/shared-files",
    "upstream": "https://10.10.0.12:8443/shared",
    "public": true,
    "allowRange": true
  }
]
```

A request for `/files/reports/q3.csv?v=2` goes to
`https://10.10.0.12:8443/downloads/reports/q3.csv?v=2`. Only the path below the
prefix and the query are copied; the upstream scheme, host, and port come from
configuration alone.

| Field | Default or rule |
| --- | --- |
| `prefix` | Required. An absolute path of non-empty segments using only letters, digits, `-`, `.`, `_` or `~`, with no dot segments and no trailing slash. It must not overlap the GraphQL path, `/health`, `/readiness`, the reserved `/_graphql-orm-router` path, or another byte route. |
| `upstream` | Required `https` URL, or `http` under the [outbound transport](#outbound-transport) rule, with no credentials, query, fragment, dot segments, or empty or percent-encoded path segments. |
| `public` | `false`. When `false`, the route needs a valid bearer and the router must have an authentication provider. |
| `allowRange` | `false`. When `false`, a `Range` request is refused with 416. |
| `allowSetCookie` | `false`. When `false`, upstream `Set-Cookie` headers are dropped. |
| `forwardRequestHeaders` | Empty. Extra request headers to forward. Names containing `_`, and credentials, cookies, range, transport, forwarding, client-address, method-override, and common caller-identity headers are refused. |
| `passResponseHeaders` | Empty. Extra upstream response headers to pass back. Names containing `_`, and `Set-Cookie`, range, transport, redirect, origin-wide, and router-owned headers are refused. |
| `maxResponseBytes` | 67108864 (64 MiB); valid range 1 byte to 1 TiB. |
| `maxConcurrentRequests` | 16; valid range 1–10000. |
| `maxRequestsPerSecond` | 32; valid range 1–10000. The same token bucket as WebSocket attempts, with one second of burst capacity, shared by all clients of the route. Only authenticated requests (or any request on a public route) spend it. |
| `connectTimeoutMs` | 5000; valid through 60000. |
| `idleTimeoutMs` | 30000; valid through 300000. Bounds the wait for response headers after connecting, for each upstream body chunk, and for the client to accept each chunk. |
| `maxDurationMs` | 900000 (15 minutes); at least the idle timeout and at most 24 hours. Bounds the whole request. |

### Matching

A route claims a request whose raw, still percent-encoded path is exactly its
prefix or starts with the prefix followed by `/`. `/files` claims `/files` and
`/files/a.bin`, but not `/files-admin` or `/FILES/a.bin`, which continue to the
GraphQL server and get its 404. Matching is case-sensitive.

Every path a route claims is either relayed or refused with 400
`BYTE_ROUTE_INVALID_PATH`; it never falls through to another handler. A
claimed path is refused when it has an empty segment (`//` or a trailing `/`),
a `.` or `..` segment or any segment made only of dots, a `;` or `\`, a raw
character outside RFC 3986's unreserved characters and `! $ & ' ( ) * + , = :
@`, or an encoded `/`, `\`, `.`, `%`, `;`, or control byte. That refuses
`%2e%2e`, `%2f`, and double-encoding such as `%252e`. A segment that becomes
empty once leading spaces and trailing spaces and dots are removed, such as
`..%20` or `.%20.`, is refused because some servers normalize it to `..`. The percent-decoded
segment must be valid UTF-8, which refuses every overlong encoding (such as
`%C0%AE` or `%E0%80%AE` for `.` and `%E0%80%AF` for `/`), surrogates, and stray
continuation bytes. It must also not contain a character that Unicode
compatibility normalization (NFKC) turns into `.`, `/`, or `\`: the fullwidth
`%EF%BC%8E`, `%EF%BC%8F`, and `%EF%BC%BC`, the small `%EF%B9%92` and
`%EF%B9%A8`, and the leaders `%E2%80%A4`, `%E2%80%A5`, and `%E2%80%A6`. Queries must be
printable ASCII up to 4096 bytes. Other percent-encoded bytes, such as UTF-8
file names, are relayed unchanged.

### Requests

Only `GET` and `HEAD` over HTTP/1.1 or later are accepted. Other methods get
405 with `Allow: GET, HEAD`, and HTTP/1.0 gets 505
`BYTE_ROUTE_HTTP_VERSION_NOT_SUPPORTED`, because HTTP/1.0 marks the end of an
unknown-length body by closing the connection and could not tell an abort from
a complete transfer. A request with `Content-Length` other than 0, or with any
`Transfer-Encoding`, gets 400 `BYTE_ROUTE_REQUEST_BODY_NOT_ALLOWED`. `HEAD`
is forwarded as `HEAD`.

Authentication follows the GraphQL endpoint. A route that is not public needs
`Authorization: Bearer <token>`; a missing bearer gets 401, and an invalid,
non-bearer, or repeated `Authorization` gets 401 `UNAUTHENTICATED` with the
GraphQL error shape. An unavailable provider gets 503. A verified bearer is
forwarded upstream unchanged, as GraphQL forwards it to subgraphs, so the
service still makes its own authorization decision. A public route needs no
bearer and forwards none. If a client sends one anyway, it is verified and
forwarded, and an invalid one gets 401 as on GraphQL. A router without an
authentication provider (anonymous development mode) can serve only public
routes, and there any `Authorization` header gets 401 because the router
cannot verify it; the GraphQL endpoint of such a router ignores the header
instead. At startup,
the router logs one warning naming every public route.

Upstream requests carry only these client headers: `Accept`,
`Accept-Encoding`, `Accept-Language`, `If-Match`, `If-None-Match`,
`If-Modified-Since`, and `If-Unmodified-Since`. They also carry `Range` and
`If-Range` when `allowRange` is set, the verified `Authorization`, and the
route's `forwardRequestHeaders`. Cookies, `Forwarded`, `X-Forwarded-*`,
client-supplied identity and client-address headers, method-override and
URL-rewrite headers, proxy-asserted identity and client-certificate headers
(such as `Remote-*`, `X-Remote-*`, `Impersonate-*`, `X-Amzn-Oidc-*`,
`X-Amzn-Mtls-*`, `X-Ms-Client-Principal*`, `X-Ms-Token-*`, `X-Goog-Iap-*`,
`X-Goog-Authenticated-User-*`, `Cf-Access-*`, `Cf-Client-Cert-*`,
`X-Pomerium-*`, `Tailscale-*`, `X-Vouch-*`, `Shib-*`, `X-Appengine-*`,
`Teleport-Jwt-Assertion`, `X-Serverless-Authorization`,
`X-Endpoint-Api-Userinfo`, `X-Apigateway-Api-Userinfo`, `X-Userinfo`,
`X-Id-Token`, `X-Access-Token`, `Gap-Auth`, `X-Jwt-Assertion`, `X-Consumer-*`,
`X-Credential-*`, `Ssl-Client-*`, `X-Ssl-Client-*`, `X-Ssl-Cert`,
`X-Arr-Clientcert`, `X-Tls-Client-*`, `Client-Cert`, `Client-Cert-Chain`,
`X-Client-Cert*`, `X-Client-Certificate`, and `X-Forwarded-Client-Cert`), router
internal headers, and hop-by-hop headers are never forwarded. Neither is any
header the client names in its `Connection` header (RFC 9110 section 7.6.1).
Configured names must not contain `_`, because CGI-style servers read
`X_User_Id` and `X-User-Id` as the same variable. Do not list an identity header in
`forwardRequestHeaders`: a client can set any header it sends. The upstream
client ignores ambient proxy settings and does not follow redirects.

### Responses

The upstream status and body pass through, including errors. The relayed
`Content-Length` is the length the router's upstream client decodes, never the
raw header, and a response without one is relayed chunked. Only these
response headers pass: `Content-Type`, `Content-Disposition`,
`Content-Encoding`, `Content-Language`, `Cache-Control`, `Expires`, `ETag`,
`Last-Modified`, `Vary`, `Age`, and `Retry-After`. With `allowRange`,
`Content-Range` and `Accept-Ranges` also pass, and with `allowSetCookie`,
`Set-Cookie` does. The route's `passResponseHeaders` are added to the list. Headers that would
apply to the router's whole origin cannot be added: `Strict-Transport-Security`,
`Alt-Svc`, `Clear-Site-Data`, `Public-Key-Pins`, `Access-Control-*`, `NEL`,
`Report-To`, `Reporting-Endpoints`, `Accept-CH`, `Critical-CH`,
`Origin-Agent-Cluster`, and `Service-Worker-Allowed`. Byte routes never relay
redirects or linked resources, so `Location`, `Refresh`, and `Link` cannot be
added either; an upstream 3xx passes through without its `Location`.
Every relayed response also gets `X-Content-Type-Options: nosniff` and
`Content-Security-Policy: default-src 'none'; sandbox`; `Content-Security-Policy`
and `Content-Security-Policy-Report-Only` cannot be added to
`passResponseHeaders`. A route without `allowRange` sends `Accept-Ranges: none`.
These stop a relayed file from running as active content on the router's origin.

The body is streamed with at most one chunk queued between the upstream and the
client. An HTTP/1 upstream response gets 502 `BYTE_ROUTE_UPSTREAM_UNAVAILABLE`
when its framing cannot be relayed exactly:

- a `Transfer-Encoding` other than exactly `chunked`, such as `gzip`, whose
  coded bytes would otherwise pass as plain content;
- both `Transfer-Encoding` and `Content-Length`, where the length is ignored
  when decoding and relaying it would truncate the body;
- an unparseable `Content-Length`;
- a body with neither `Content-Length` nor chunked framing, because a body
  ended only by the upstream closing its connection cannot show truncation. A declared `Content-Length` above `maxResponseBytes` is refused before
any body is sent. A body without a declared length that grows past the limit,
an idle timeout, the request deadline, an upstream read error, and a client
that stops reading all abort the transfer. On HTTP/1 the router closes the
client connection, including a keep-alive one, so a client never sees a
truncated body as complete and never reuses that connection. On
HTTP/2 the router ends the stream with an error when the server next polls the
body; a stalled HTTP/2 stream keeps its connection until the client or a
fronting proxy closes it. An abort also releases the upstream connection and
the route's concurrency slot.

There is no minimum transfer rate. A client that accepts one chunk just inside
every idle timeout keeps a concurrency slot until `maxDurationMs`, and a client
that never reads a small response keeps its socket after the router has
finished with it. Set `maxConcurrentRequests` and `maxDurationMs` from real
transfer times, and use a fronting proxy's per-client connection and send
timeouts for public routes.

Router-generated errors use the GraphQL error JSON shape and carry a
`graphql-orm-router-error` header with the code. That header is never copied
from an upstream, so it tells a router refusal apart from a relayed upstream
error:

| Status | Code | Cause |
| --- | --- | --- |
| 400 | `BYTE_ROUTE_INVALID_PATH` | Unsafe path or query under a prefix. |
| 400 | `BYTE_ROUTE_REQUEST_BODY_NOT_ALLOWED` | The request declared a body. |
| 401 / 503 | `UNAUTHENTICATED` | Missing or invalid bearer, or unavailable provider. |
| 405 | `BYTE_ROUTE_METHOD_NOT_ALLOWED` | Not `GET` or `HEAD`. |
| 416 | `BYTE_ROUTE_RANGE_NOT_ALLOWED` | `Range` on a route without `allowRange`. |
| 429 | `BYTE_ROUTE_RATE_LIMITED` | Route admission rate exceeded; `Retry-After: 1`. |
| 502 | `BYTE_ROUTE_UPSTREAM_UNAVAILABLE` | Connection refused, failed, or timed out; an informational response; HTTP/1 framing that cannot be relayed exactly; or a protocol error. |
| 502 | `BYTE_ROUTE_RESPONSE_TOO_LARGE` | Declared length over `maxResponseBytes`. |
| 503 | `BYTE_ROUTE_BUSY` | All `maxConcurrentRequests` slots in use. |
| 504 | `BYTE_ROUTE_UPSTREAM_TIMEOUT` | Connected, but no response headers within the idle timeout. |
| 505 | `BYTE_ROUTE_HTTP_VERSION_NOT_SUPPORTED` | HTTP/1.0 request. |

Per-route counters appear in `GET /_router/metrics` as
`router_byte_route_requests_total`, `router_byte_route_rejected_total`,
`router_byte_route_upstream_errors_total`, `router_byte_route_aborted_total`,
`router_byte_route_bytes_total`, and `router_byte_route_active_requests`, each
an object keyed by prefix. The keys are absent when no byte route is
configured; the [operations runbook](operations.md#resource-budgets) defines
each counter. Embedding hosts read the same values from
`RouterHandle::byte_route_metrics`.

## Administration and dynamic destinations

`admin.listener` must use a port distinct from the public listener's port, on
any address. Its exact default
scopes are `router.status`, `router.refresh`, `router.register`,
`router.remove`, and `router.metrics`. `maxRequestBodyBytes` defaults to 16 KiB.

`admin.authentication` is required and takes the same fields as the top-level
`authentication`. It authenticates every administrative request in place of the
public provider, so a token issued for the public API cannot administer the
router even when it carries an administrative scope. Its `audiences` must not
include any public audience; the issuer may be the same. Programmatic hosts use
`AdminConfig::with_authentication_provider`. Validation refuses the public
provider itself, refuses overlapping audiences, and fails closed when either
provider reports no accepted audiences through
`AuthenticationProvider::accepted_audiences`. `JwksAuthenticationProvider`
reports its configured audiences automatically. For
`AgqlAuthenticationProvider`, call `with_accepted_audiences` on both providers
to declare disjoint audiences and enforce them on validated tokens; custom
providers must likewise implement `accepted_audiences`. If a provider cannot
state its audiences and you enforce disjoint audiences externally, explicitly
opt out with `AdminConfig::allow_unverified_audience_separation(true)` (or
`admin.allowUnverifiedAudienceSeparation: true` in file configuration); reusing
the public provider instance or overlapping declared audiences remains refused.
A token whose `aud` lists both a public and an administrative audience is
accepted by both providers, so issuers must never mint a token with both
audiences.

`DELETE /_router/subgraphs/{name}` removes only a dynamic registration. A static
subgraph belongs to router configuration and the endpoint refuses it with 409
`REMOVAL_REJECTED`. An embedding host can still remove one in-process with
`RouterHandle::remove_subgraph`.

`trustedSubgraphs` binds one authenticated `serviceSubject` to an exact
`subgraphId`, name, metadata URL, GraphQL origin, schema origin, and optional
environment-backed schema headers. Bindings must be unique.

Dynamic `network` policy is deny by default. Configure `allowedHosts`,
`allowedPorts`, and `allowedNetworks`; loopback, private, and link-local ranges
also require their matching explicit boolean. DNS has a timeout and resolved
address-count bound. Dynamic execution GraphQL/WebSocket origins must use an
IP-literal host because the private execution client cannot consume the
router's pinned DNS result.

The programmatic [`NetworkPolicy`](../src/network.rs) defaults to no allowed
hosts/networks, ports 80 and 443 only, loopback/private/link-local denial, a
2-second DNS deadline, and 16 resolved addresses. Hosts, ports, CIDRs, and
special ranges must all be expressly allowed; this type has no credential or
proxy setting.

## Telemetry

JSON `info` logs are the production default. `textLogsForDevelopment` and
`debug` are diagnostic modes; debug engine logs may include GraphQL document
literals and should be enabled only in a controlled environment.

Prometheus is opt-in with a distinct `port` and absolute non-root `path`. That
scrape listener has no application authentication; bind and protect it with
deployment network policy. The authenticated administrative metrics route is
`GET /_router/metrics`.

By default the exporter binds the public listener's IP address on its own port.
The optional `host` IP literal (`RouterTelemetryConfig::with_prometheus_listener`)
binds it elsewhere instead, for example loopback or a private interface:

```json
"telemetry": {"prometheus": {"host": "127.0.0.1", "port": 9090, "path": "/metrics"}}
```

Host names and IPv6 zone IDs are refused so the bind needs no DNS or
interface lookup. The port must still be nonzero
and distinct from the public and administrative ports whatever their
addresses. An unspecified exporter address (`0.0.0.0` or `::`), whether set
explicitly or inherited from the public listener, logs a startup warning. The
exporter publishes Hive's metric families, which carry route, status, subgraph
and GraphQL operation-name labels; it never carries bearer tokens, header
values, subjects, scopes, or document text.

`"omitOperationName": true` under `prometheus`
(`RouterTelemetryConfig::omit_operation_name_from_metrics`) removes the
`graphql.operation.name` attribute from every HTTP server and cost metric
that carries it, through the engine's per-instrument attribute filters. It is
a metrics-cardinality and privacy option and defaults to off, so existing
dashboards keep their per-operation series. Operation names are chosen by
clients: every distinct name can open new series (the metrics SDK caps each
metric at 2,000 attribute sets and folds the rest into an overflow series), and
the names stay in scrape output. Enable it where anonymous or untrusted
clients can send operations; per-operation breakdowns then disappear from these
metrics.

## Persisted documents

The default is off. Enable a local JSON manifest using
`"persistedDocuments": {"path": "/etc/graphql-orm/operations.json", "strict": true}`
with an explicit `strict: true` or `strict: false` (the key is required). Use
`RouterConfig::with_persisted_allow_list(path)` for strict mode, or
`RouterConfig::with_persisted_ids_or_text(path)` to permit ordinary text. Only local files are
accepted; Hive CDN and remote storage are refused. The manifest is a JSON object
mapping each id to its GraphQL document string, limited to 16 MiB and 10,000
entries. Each document is limited to 256 KiB of UTF-8 text. Every key must be the
bare 64-character lowercase hexadecimal SHA-256
of the exact UTF-8 document bytes. Whitespace and line endings are not normalized.
Invalid manifests fail startup without echoing document text.

Send an id as `{"documentId":"<hash>"}` or
`{"extensions":{"persistedQuery":{"version":1,"sha256Hash":"<hash>"}}}`.
Both forms work in POST bodies and WebSocket subscribe payloads. GET accepts
`documentId` and Apollo's JSON `extensions` parameters. Additional URL path
and query-parameter selectors are disabled to keep one wire convention and avoid
alternate selectors on guarded GraphQL sub-paths. Existing HTTP subscription guards still apply.

Non-strict mode accepts registered ids and ordinary document text. When both an
id and document text are supplied in non-strict mode, the text runs. Strict mode
requires an id on every operation. The pinned Hive runtime does not support
batches; strict mode refuses them with an extraction error. Registered text
without an id is also refused. With both id and text, the registered document wins in strict
mode. Missing ids, unknown ids, and failed extraction use Hive's stable
`PERSISTED_DOCUMENT_ID_REQUIRED`, `PERSISTED_DOCUMENT_NOT_FOUND`, and
`PERSISTED_DOCUMENT_EXTRACTION_FAILED` codes. Clients cannot register operations.
The operator manifest is read and validated when the configuration is first
validated. Changes to that file take effect only when a new configuration is
loaded on restart. Startup creates a snapshot in a fresh private directory
(mode 0700 on Unix) under the writable process temporary directory. The router
retains that directory for its lifetime and uses `watch: false`. On Unix, the
process temporary directory must be on a filesystem that honors Unix permissions.
Startup reads back directory and open-file metadata, requiring ownership by the
router's effective user and no group or other permission bits. A filesystem that
does not preserve those protections refuses startup. Normal shutdown removes the
snapshot. A crash or forced kill can leave a mode-0600 copy of the manifest in
its private temporary directory; remove abandoned snapshot directories as part of
process cleanup.

Before and after constructing each candidate graph generation (startup,
schema refresh, registration, or removal), the router checks that the snapshot
still matches the bytes validated at startup. Hive reads the snapshot when it lazily initializes a selected generation's
runtime. That read is checked too; a verified runtime is pinned to its live
generation so runtime-cache eviction cannot reopen the file. A cold runtime
with a missing or changed snapshot fails closed with `SERVICE_UNAVAILABLE`. A missing or changed snapshot refuses the candidate;
the last-known-good generation and its original documents remain active for both
HTTP and WebSocket. Candidate snapshot-check failures appear separately as
`lastPersistedDocumentsError` in administrative status (or
`RouterStatus::last_persisted_documents_error()`), rather than composition errors.
They do not memoize the fetched schema as rejected: after the snapshot is restored,
the next refresh retries that same schema candidate. Schema refresh never adopts
changes to either manifest.

If the snapshot check after a lazy runtime build fails, that live generation is
poisoned and returns `SERVICE_UNAVAILABLE` until a new generation is admitted or
the router restarts. Restoring the file alone does not clear a poisoned runtime.
For a deployment with only static subgraphs, restart the router to recover. A
failure before runtime construction is retried on a later request once the
snapshot is valid.

Each registered document is limited to 256 KiB of exact UTF-8 text, independently
of transport. The manifest limits remain 16 MiB and 10,000 entries. HTTP requests
remain subject to their configured request-body and execution limits; the default
HTTP body limit is 1 MiB.

The pinned internal WebSocket codec accepts message payloads up to 65,536 bytes
(the WebSocket frame header and mask are outside this codec limit). Before
forwarding an operation, the gateway measures its actual serialized JSON,
including the escaped document, client variables, the complete bounded
authorization-variable projection, id metadata, and GraphQL WebSocket envelope.
It forwards only if that complete message fits. An oversized operation returns
`REQUEST_TOO_LARGE` without document text, without closing the connection, and
without removing authorization projection or forwarding a partial message.
This restriction applies only to WebSocket; the same document can still run over
HTTP. With little escaping and small variables and projection, the threshold is just
under 64 KiB of document text. The envelope, metadata, client variables, up to
4 KiB of authorization projection, and additional JSON escaping reduce the
available document space. Configured public client-message limits still apply to the
original incoming message.

Documents are hash-checked at load, but are not parsed or validated against the
supergraph then. An invalid registered document fails normal validation at first
use.

Strict mode limits which documents execute. It does not replace authentication,
preflight checks, catalogue policy, resolver authorization, or variable-level
validation. Possession of an id grants no authority. Strict mode does not cover
subgraphs reached directly, or byte routes whose upstream is a GraphQL endpoint. The administrative service
has no GraphQL execution endpoint, and the internal WebSocket endpoint requires
its router-owned secret.
