---
title: graphql-orm-router
kind: reference
status: active
owner: graphql-orm-router-maintainers
last_reviewed: 2026-12-19
review_by: 2027-02-07
supersedes: []
---

# graphql-orm-router

Version 0.40.0 finishes accepted operations during a
[graceful shutdown](docs/operations.md#shutdown), including WebSocket queries
and mutations (#1712; **No action**). Operators can also allow
[operation deadlines above 300 seconds](docs/configuration.md#deadlines-above-300-seconds),
up to 1800 seconds (#1711; opt-in, **No action**).

Version 0.39.0 adds [private continuation queries](#private-continuation-queries)
for trusted embedded clients (#1673) and [operation deadlines](docs/configuration.md#operation-deadlines)
for selected public HTTP queries and mutations (#1678). Both are opt-in.
**No action** is needed to keep the ordinary request and fetch timeouts.

Version 0.38.4 counts how Hive compares the list of object types or enum values
that a field returns with the other lists of the same length, so graphs where
many interfaces of the same size list nearly the same object types take more
steps (#1608; **No action**). See
[MIGRATION.md](MIGRATION.md#0383-to-0384-count-comparing-returned-type-lists-1608).

Version 0.38.3 completes the WebSocket result-budget accounting follow-ups:
queued subscription `next` frames carrying a router document refusal are
restored (and marked when `refusalOutcome` is enabled) before charging, queued
`error` and `complete` frames always charge their re-serialized length even when
`refusalOutcome` is off, and the continuity watch returns early when the
connection is already `Closed` between lost subscription IDs (#1610; **No
action**). See
[MIGRATION.md](MIGRATION.md#0382-to-0383-websocket-result-budget-accounting-and-continuity-watch-follow-ups-1610).

Version 0.38.2 fixes per-connection WebSocket result-budget accounting for
queued subscription `error` and `complete` frames (charging the JSON-escaped
client-visible operation ID length and any `refusalOutcome` markers) and routes
continuity-watch `SUBSCRIPTION_CONTINUITY_LOST` sends through the same
reserve-aware bounded check, and adds a byte pre-filter so ordinary small
`next` events skip JSON parsing in the document-refusal restore path
(#1603; **No action**). See
[MIGRATION.md](MIGRATION.md#0381-to-0382-account-for-public-ids-and-held-reserves-on-queued-subscription-terminal-frames-1603).

Version 0.38.1 counts the object types below a field once for the field as
selected, as Hive does, instead of once for each object type's copy of it, so
some ordinary operations on interfaces with hundreds of object types are no
longer refused at the default `maxFields` (#1598; **No action**). See
[MIGRATION.md](MIGRATION.md#0380-to-0381-count-listed-object-types-once-for-each-selected-field-1598).

Version 0.38.0 moves to Hive Router 0.3.27 and ntex 4 (#1496; **Action needed**
for hosts that run the router on their own ntex runtime, very large operations,
`@requires` on types with more than one key, and non-conforming clients). See
[MIGRATION.md](MIGRATION.md#0379-to-0380-hive-router-0327-and-ntex-4-1496).
It keeps everything 0.37.9 added, described next.

Version 0.37.9 refuses untyped inline fragments inside GraphQL introspection
selections (`__schema` and `__type`, including through aliases, nested
introspection fields, and fragment spreads) with 400 `GRAPHQL_VALIDATION_FAILED`
over HTTP or an `error` message over WebSocket before normalization, leaving
typed inline fragments and named fragments untouched (#1596). It also decouples
the internal engine-to-gateway WebSocket result bound from
`subscriptions.maxClientMessageBytes` and adds `subscriptions.maxResultBytes`
(default 1 MiB, range 64 KiB–16 MiB; reported by `--check`; HTTP responses have
no byte bound of their own): results up to `maxResultBytes` succeed without
disrupting sibling subscriptions, any one-shot result or subscription event
above `maxResultBytes` fails for that operation only with `RESPONSE_TOO_LARGE`
without resetting the internal connection, a shared `maxResultBytes + 64 KiB`
per-connection result buffer budget gates both one-shots
(`RESPONSE_BUFFER_EXCEEDED`) and subscriptions (`SUBSCRIPTION_CONTINUITY_LOST`,
replacing the ~16 KiB socket write-watermark cutoff; stalled sockets close with
`1008`), and `maxClientMessageBytes` remains unchanged for incoming client
messages (#1597). **Action needed if** WebSocket clients pipeline more than
about 1 MiB of results per connection over slow links, or need single results
above 1 MiB: raise `subscriptions.maxResultBytes` and make clients retry on
`RESPONSE_BUFFER_EXCEEDED` and reconnect on close code `1008`. **No action**
otherwise.
See [MIGRATION.md](MIGRATION.md#0378-to-0379-refuse-untyped-inline-fragments-in-introspection-and-raise-the-internal-websocket-result-limit-1596-1597).

Version 0.37.8 counts the cost of fragments on interfaces and unions before
planning, and refuses an operation beyond the limit like one that expands too
far. It needs no configuration (**No action** with the default `requestLimits`).
See [MIGRATION.md](MIGRATION.md#0377-to-0378-count-fragments-on-interfaces-and-unions-before-planning).

Version 0.37.7 enables `hive-router`'s `graphiql` feature so building the
router from source no longer runs `npm`, no longer requires Node.js or npm, and
leaves Hive's unused Laboratory page and bundled Monaco assets out of the
binary (#1578; **No action**). The router still configures
`"laboratory": {"enabled": false}` and serves neither Laboratory nor GraphiQL.
See [MIGRATION.md](MIGRATION.md#0376-to-0377-build-without-hive-laboratory-or-npm-1578).

Version 0.37.6 loads the role-scope catalogue at start, so users whose
permissions come only from authorization roles are served from the first request.
If the catalogue is unavailable, the router still starts and retries in the
background (#1573; **No action**). See
[MIGRATION.md](MIGRATION.md#0375-to-0376-load-the-role-scope-catalogue-at-start-1573).

Version 0.37.5 moves repeated inline manifest dependencies to workspace
inheritance with identical resolved dependencies and equivalent packaged
requirements (#1539; **No action**).

Version 0.37.4 follows up on 0.37.2's cache bounds and panic containment
(#1551): the WebSocket private-connection replacement limit restores one
replacement for each quiet period of at least 60 seconds (or `idleTimeoutMs`,
whichever is longer), and parsed-document sizes survive a contained accounting
panic while any single unmeasurable cache entry is removed. No API,
configuration, or message-format change. See
[MIGRATION.md](MIGRATION.md#0373-to-0374-router-cache-and-panic-containment-follow-ups-1551).

Version 0.37.3 replaces fixed waits, tight wall-clock bounds, short timeouts,
and freed-port reuse assumptions in router tests with explicit signals, paused
virtual clocks, dedicated loopback re-bind checks, and generous bounds (refs
#1542; test changes only, no API, configuration, or wire-format change). See
[MIGRATION.md](MIGRATION.md#0372-to-0373-replace-fixed-waits-tight-timeouts-and-port-reuse-checks-in-router-tests-1542).

Version 0.37.2 bounds the memory for cached operations by size, contains an
unexpected panic to the request or WebSocket operation that caused it, and closes
the HTTP connection when it answers before it has read the request body. It needs
no configuration. Upgrading is recommended for every router deployment. See
[MIGRATION.md](MIGRATION.md#0371-to-0372-bound-cache-memory-and-contain-panics).

Version 0.37.1 bounds nesting in request JSON, requires a JSON parser version
with a nesting limit, and limits the nesting, expanded size, overlap and
conflicts of GraphQL documents before validation. Requests beyond a limit
receive a 400 response. Upgrading is recommended for every router deployment.
Deployments with raised request limits should check them first. See
[MIGRATION.md](MIGRATION.md#0370-to-0371-bound-request-documents) and
[memory for cached operations](docs/configuration.md#memory-for-cached-operations).

Version 0.37.0 aligns `JwksAuthenticationProvider` ML-DSA bearer-token
validation under `--features pqc` with the classical JWKS path (#1470, refs
#1462): standard non-`agql-auth` RFC 9964 ML-DSA JWTs (`iss`, `sub`, `aud`,
`exp`, optional `nbf`/`scope`/`scopes`/`authorization_roles`) now authenticate
alongside `agql-auth` and classical tokens, expired ML-DSA tokens report the
explicit `"bearer credential is expired"` detail, and protected-header parsing
refuses RFC 7797 `b64: false` alongside `crit`. `pqc` stays opt-in and off by
default (zero `ml-dsa` crates in default and `auth-agql` builds), while
`AgqlAuthenticationProvider` and signed role-scope catalogues retain strict
`agql-auth` validation. See
[MIGRATION.md](MIGRATION.md#0360-to-0370-align-ml-dsa-jwks-bearer-claim-and-expiry-validation-with-classical-path-1470).

Version 0.36.0 adopts published `agql-auth` `v0.29.0` (commit
`b2083ad02642e9b338e85f71cb56ae620e4d716d`, with `pqc` off by default) and adds
the opt-in `pqc` Cargo feature (`pqc = ["auth-agql", "agql-auth/pqc"]`) for RFC
9964 ML-DSA (`ML-DSA-44`, `ML-DSA-65`, `ML-DSA-87`) bearer-token and signed
role-scope catalogue verification alongside classical keys (#1462). Default and
`auth-agql` builds pull zero `ml-dsa` crates; configuring an ML-DSA algorithm
without `pqc` fails closed with `InvalidConfiguration`, while mixed RS256 + AKP
JWKS documents continue to verify RS256 tokens. The opt-in `pqc` backend uses
RustCrypto `ml-dsa` 0.1.3 via `agql-auth/pqc`, which is **not independently
audited and not FIPS 140-validated**. See
[MIGRATION.md](MIGRATION.md#0350-to-0360-adopt-agql-auth-v0290-and-opt-in-pqc-ml-dsa-verification-1462).

Version 0.35.0 enables `rustls/prefer-post-quantum` so all outbound router TLS
clients (schema fetches, JWKS fetches, byte-route upstreams, pinned clients,
and Hive subgraph clients) prefer hybrid post-quantum `X25519MLKEM768` key
exchange with classical `X25519` fallback (#1463). If the host process installs
its own process-wide `rustls` crypto provider (such as `ring`) before the
router builds its clients, the router's outbound TLS clients inherit that
process provider instead of preferring `X25519MLKEM768`; `graphql-orm-storage`'s
`s3` client explicitly constructs an `aws-lc-rs` provider and is unaffected. See
[MIGRATION.md](MIGRATION.md#0340-to-0350-prefer-hybrid-post-quantum-x25519mlkem768-tls-key-exchange-1463).

Version 0.35.0 also prepares the router for post-quantum ML-DSA (RFC 9964
`kty: "AKP"`) tokens and mixed JWKS rotations (#1462): hardens `JwksAuthenticationProvider` JWKS parsing
to cleanly skip valid public `kty: "AKP"` keys alongside usable signing keys
while failing closed on AKP-only sets, `"priv"` leaks, `kty: "oct"`, malformed
RSA keys, and blank or colliding `kid`s; warns operators that router artifacts
built before `#486` fail closed on any mixed JWKS containing `kty: "AKP"` and
must be upgraded before an issuer publishes an AKP rotation key; adds
router-owned `JwsAlgorithm` / `JwksAuthenticationConfig::with_allowed_algorithms`
(`authentication.allowedAlgorithms`, default `["RS256"]`) and delegates
`auth-agql` signed role-scope catalogue verification to
`agql_auth::SignedRoleScopeCatalogue::verify_with_key_resolver`; and verifies
>= 16 KiB PQ token / WebSocket `connection_init` / mixed-JWKS sizing alongside
a 32 KiB direct bearer-token ceiling. See
[MIGRATION.md](MIGRATION.md#0340-to-0350-mixed-jwks-akp-hardening-algorithm-agility-prep-and-pq-size-bounds-1462).

Version 0.34.0 updates the optional `auth-agql` feature to published `agql-auth`
`v0.28.1` (commit `1ea36861b9d0e553524dbfde36fb170d181d4045`, zero breaking API
changes vs `v0.28.0`) (#1119). Hosts that pass Auth types must adopt the same
`agql-auth` Git tag. See [MIGRATION.md](MIGRATION.md#0340-adopt-agql-auth-v0281-1119).

Version 0.33.0 combines 0.32.0's `agql-auth` `v0.28.0` and
`jsonwebtoken = "=12.0.0"` adoption with main's 0.29.0 shared authority monitor
hardening and 0.31.0 `missing_docs` lint coverage. See
[MIGRATION.md](MIGRATION.md#0330-sync-main-0310-into-the-breaking-release).

Version 0.32.0 (skipping `0.31.0` on `main`) uses published `agql-auth`
`v0.28.0` (commit `9069f57107e24d671e163173268d8a18adc35e07`) for the optional
`auth-agql` feature and `jsonwebtoken = "=12.0.0"` for direct JWT validation
(#1119). Hosts that pass Auth types must adopt the same `agql-auth` Git tag.
See [MIGRATION.md](MIGRATION.md#0300-to-0320-adopt-agql-auth-v0280-and-jsonwebtoken-12-1119).

Version 0.31.0 (non-breaking; `0.30.0` is reserved on `next/breaking`) restores
`missing_docs = "warn"` under `[lints.rust]` across all router targets and adds
crate-level docs to the CLI binary, programmatic example, and Unix smoke-test
targets. No public API or runtime behavior changes. See
[MIGRATION.md](MIGRATION.md#0290-to-0310-restore-missing-docs-lint-coverage).

Version 0.30.0 merges main's 0.28.0 into the next/breaking line without further
changes; `0.29.0` stays reserved for main. See
[MIGRATION.md](MIGRATION.md#0280-to-0300-sync-main-0280-into-the-breaking-release).

Version 0.29.0 hardens the shared WebSocket authority monitor lifecycle:
respawning the monitor while existing receivers remain subscribed triggers an
immediate initial broadcast so already-open sockets re-check their recorded
generations across an abnormal monitor exit, and monitor startup, clean idle
shutdown, and drop-guard cleanup are serialized under a `std::sync::Mutex`
(never held across `.await`) so a concurrent subscriber is never stranded
without a running monitor. See
[MIGRATION.md](MIGRATION.md#0280-to-0290-shared-authority-monitor-respawn-and-shutdown-handover-hardening).

Version 0.28.0 (non-breaking; `0.27.0` is reserved on `next/breaking`) removes
per-request `Mutex` and `RwLock` contention on persisted-document pinning and
JWT verification, replaces per-connection WebSocket authority polling with a
shared gateway-wide watch channel and optional
`AuthenticationProvider::wait_for_authority_change` push hook, indexes WebSocket
bridge operations in `O(1)`, deduplicates Federation SDL parses, moves
candidate snapshot builds to `spawn_blocking`, fetches subgraph refreshes
concurrently with bounded concurrency, adds
`PreparedRouter::run_until_shutdown_with_listener`, moves public-API wire tests
into `tests/wire_integration/`, and drops the redundant direct `ntex`
dev-dependency. See
[MIGRATION.md](MIGRATION.md#0260-to-0280-hot-path-performance-and-wire-test-separation).

Version 0.27.0 carries no changes beyond 0.26.0; it is renumbered for the
next/breaking line. See
[MIGRATION.md](MIGRATION.md#0260-to-0270-renumbered-for-the-nextbreaking-line).

Version 0.26.0 adds an operation-scoped Hive subscription loss hook (binding
private-bridge subscriptions to Hive's per-operation `REQUEST_IDENTIFIERS`
scope so client broadcast lag and HTTP SSE / multipart upstream drops terminate
only the affected operation while preserving other subscribers' WebSockets and
retaining the fail-closed fallback for unattributed losses) and adds bounded
configuration knobs for descriptor and extension payload byte limits
(`maxDescriptorBytes` and `maxExtensionPayloadBytes`, defaults 2 MiB and 1 MiB,
hard ceiling 16 MiB). See
[MIGRATION.md](MIGRATION.md#0250-to-0260-operation-scoped-subscription-loss-and-bounded-descriptor-limits).

Version 0.25.0 shuts down the underlying WebSocket transport after a 1 s
close-handshake grace period whenever the router initiates a `Close` frame;
extends the shared request-header deny-list for `forwardedHeaders` and byte
routes with additional proxy-set identity, client-certificate/mTLS, and
forwarding headers (**Action needed** if configured to forward them); pins
subgraph execution targets inside each immutable `ActiveRouterGraph` so dynamic
hot reloads and failed dynamic registrations never affect in-flight requests;
caps process-local dynamic registration `admission_attempts` status history at
256 entries (evicting the oldest `Rejected` rows first when more than 256
trusted subgraphs are configured); and decouples JWKS key refreshes from
role-scope catalogue refreshes under `auth-agql`. See
[MIGRATION.md](MIGRATION.md#0240-to-0250-websocket-transport-close-header-deny-list-and-reliability-fixes).

Version 0.24.0 hardens request, WebSocket, and directive handling: rejects
duplicate `Authorization` headers across GraphQL, admin, byte-route, and
WebSocket upgrade endpoints before authentication; applies the identity,
hop-by-hop, internal-router, and underscore header deny-list to
`RouterConfig::forward_header` (`forwardedHeaders`); blocks overriding
`Content-Security-Policy` on byte routes; makes introspection selection
detection iterative; uses per-runtime unforgeable markers for subgraph error
masking; enforces the configured `maxClientMessageBytes` limit in the WebSocket
frame codec, adds a server ping/pong idle watchdog (default 60 s idle / 30 s
ping), watches JWKS key rotations and staleness on open WebSocket connections,
and closes sockets with `4401` when credentials become invalid or verification
cannot be confirmed (returning HTTP `401` instead of `503` for invalidated
operation credentials); inherits type-level interface directives onto
implementing-type fields, inline fragments, and abstract-type selections; and
fails closed on missing accepted audiences when an administrative listener is
configured unless providers declare disjoint audiences (including via
`AgqlAuthenticationProvider::with_accepted_audiences`) or the host explicitly
opts out with `AdminConfig::allow_unverified_audience_separation`
(`admin.allowUnverifiedAudienceSeparation`). See
[MIGRATION.md](MIGRATION.md#0230-to-0240-request-websocket-and-directive-hardening).

Version 0.23.0 forbids unsafe code across router build targets. See
[workspace lint coverage](../../docs/development/testing.md#workspace-lint-coverage).

Version 0.21.0 makes the router's timing tests wait on explicit signals
instead of fixed sleeps. Runtime behaviour is unchanged.

Version 0.20.0 logs downstream GraphQL errors with a shared rate limit and
offers opt-in client message disclosure by error code. See
[subgraph errors](docs/configuration.md#subgraph-errors).

Version 0.19.0 adds WebSocket regression coverage for subgraph Changed replay
arguments, cursor and started frames, and the reset-required error.

Version 0.18.0 uses published `agql-auth` `v0.27.0` for the optional
`auth-agql` feature. Hosts that pass Auth types must adopt the same Git tag.
See the [migration guide](MIGRATION.md#0170-to-0180-agql-auth-v0270).

Version 0.17.0 (**breaking release**) enforces the composed `@authenticated`
and `@requiresScopes` directives on every selected field, not only root
fields, before any downstream request: nested object fields, interface and
union members, fragments and aliases. A refused selection refuses the whole
operation with `UNAUTHENTICATED` or `FORBIDDEN` and its response path. It also
adds the opt-in `refusalOutcome` setting
(`RouterConfig::with_refusal_outcome`): each error of an operation the router
refused before any subgraph request carries `extensions.outcome: "refused"`,
in the vocabulary generated ORM services use. See
[MIGRATION.md](MIGRATION.md#0168-to-0170-breaking-release),
[nested directive authorization](docs/configuration.md#nested-directive-authorization)
and [refusal outcome](docs/configuration.md#refusal-outcome).

Version 0.16.8 changes documentation and source comments only. The
[operations runbook](docs/operations.md#startup-hand-off-and-ownership)
now records the scoped startup hand-off into the Hive plugin and why the
process-wide runtime registry stays until Hive supports state injection.

Version 0.16.6 consolidates outbound HTTP retrieval, reduces redundant
WebSocket frame encoding and scopes the Hive plugin handoff to startup.

Version 0.16.5 refuses, on both bearer providers, a token whose header has a
`crit` member of any value (RFC 7515: the router understands no critical
extension), and one whose `iss` is an array rather than the configured issuer
string (RFC 7519). It refuses a protected header over 8 KiB encoded before
decoding it. It adds cargo-fuzz targets for bearer and JWKS parsing with a
retained corpus replayed in ordinary CI, a weekly bounded fuzz run, and
scope-matching property tests
([#725](https://github.com/Dastari/graphql-orm/issues/725),
[#726](https://github.com/Dastari/graphql-orm/issues/726)). See
[`fuzz/README.md`](fuzz/README.md).

Version 0.16.2 changes only the wire tests, which now check that a subgraph
error's `extensions.outcome` reaches the client unchanged. Router behavior,
configuration and public APIs are unchanged.

Version 0.16.1 changes only the wire tests: the persisted-documents snapshot
tests no longer read a refresh result before it is fully written, and they
check each response's status and media type before decoding it. Router
behavior, configuration and public APIs are unchanged.

Version 0.16.0 declares Rust 1.97.1 as the minimum supported compiler. CI verifies
the workspace and explicit backend/provider graphs with Rust 1.97.1.

Version 0.15.5 changes only the wire tests: the Prometheus exporter test no
longer depends on which listeners other tests hold on the public loopback
address. Router behavior, configuration and public APIs are unchanged.

Version 0.15.4 changes only the wire tests, which now complete the WebSocket
closing handshake before reconnecting. Router behavior, configuration and
public APIs are unchanged.

Version 0.15.3 releases the plugin context read lock before the router-hosted
Node subgraph executes a lookup, so it cannot contend with authority renewal.
Configuration and public APIs are unchanged.

Version 0.15.2 fixes an intermittent deadlock when established WebSocket
operations refresh role authority. Authorization policy snapshots release their
context read locks before the refreshed principal is stored. Configuration and
public APIs are unchanged.

Version 0.15.0 lets the Prometheus exporter bind its own `host` (opt-in; the
default is unchanged) and bounds stale role-scope catalogue use: after
`maximumStalenessSeconds` (default 15 minutes) of failed refreshes,
role-bearing requests are refused as unavailable instead of being served from
the stale snapshot, including on established WebSocket connections. An
opt-in `omitOperationName` drops client-chosen operation names from exported
metrics. A refreshed descriptor must keep its subgraph ID, and
subscription counts are capped at 2^20. See
[MIGRATION.md](MIGRATION.md#0140-to-0150-router-hardening).

Version 0.13.0 accepts outbound `http` URLs only for loopback hosts unless
`allowPlaintextHttp` is set, and its schema and JWKS clients ignore proxy
environment variables unless `useEnvironmentProxy` is set. The admin listener
needs its own `admin.authentication` provider whose audience public tokens do
not carry, and its removal endpoint no longer removes static subgraphs. Schema
refresh no longer blocks execution while it fetches, and JWKS handling skips
unusable keys and refreshes on an unknown key ID. See
[MIGRATION.md](MIGRATION.md#0120-to-0130-outbound-transport-and-admin-authentication).

Version 0.11.0 builds the optional `auth-agql` feature on published Auth
`v0.26.0`; hosts passing Auth types to `AgqlAuthenticationProvider::new` or
`AgqlScopeMatcher::new` must select the same tag. It also turns introspection
off by default. Opt in with `"introspection": true`. On an authenticated
router, enabled introspection needs a valid bearer. Preflight now refuses
undescribed root fields. Scope-template values must be one plain segment.
WebSocket admission keeps sockets that have not authenticated in a separate
`maxPendingConnections` budget, sized by default from the attempt rate and a
3-second init deadline. See [MIGRATION.md](MIGRATION.md#0100-to-0110).

Version 0.10.0 serves subscriptions only through the public
`graphql-transport-ws` gateway. HTTP SSE and multipart subscription requests
get a `SUBSCRIPTIONS_NOT_SUPPORTED` error before any stream opens
(GHSA-3qf7-j9r6-6qv3); see [MIGRATION.md](MIGRATION.md).

Version 0.9.1 preserves subgraph declaration order through introspection,
including composite-key input fields. Shared declarations follow deterministic
subgraph-name order; see [MIGRATION.md](MIGRATION.md).

Version 0.9.0 reports subscription frame loss with terminal
`SUBSCRIPTION_CONTINUITY_LOST`. Resubscribe and refetch; see the
[operations runbook](docs/operations.md#websocket-reconnect-behavior) for local loss attribution,
the subscription-only Hive fallback, and recovery.

Version 0.8.3 fixes terminal WebSocket errors: `error`, including
`SUBSCRIPTION_SCHEMA_RELOAD`, ends the operation without a following `complete`.
Reconnect after schema reload; clients must not wait for `complete` after `error`.
See [MIGRATION.md](MIGRATION.md).

Version 0.8.2 makes wire-test children bind OS-assigned ports and report their owned addresses. Default startup is unchanged. `run_with_listener` and the Unix `--listen-stdin` option also accept an already-bound listener for race-free ownership transfer. No data migration is needed.

Version `0.8.1` adds a test that a subgraph subscription ending with an error
item reaches the client as `next` (carrying the error), then `complete`.

Version `0.8.0` adds the opt-in router-hosted global node lookup,
`node(NodeId)` and `nodes(NodeIds)` (`RouterConfig::with_node_lookup`). The
router composes and serves a `Node` entity interface in-process for every
subgraph type with a resolvable `@key(fields: "NodeId")`; see the
[configuration reference](docs/configuration.md#node-lookup). Graphs that do not
opt in are unchanged.

Version `0.7.0` adopts that Auth identity across its public constructor inputs.
Hosts must rebuild with the identical Auth selector; see
[MIGRATION.md](MIGRATION.md). Routing, TLS/provider behavior and the Datadog
constraint are unchanged.

Version `0.6.7` keeps preparation-test listener addresses owned across schema
and protocol fetches. Invalid candidates still require their exact typed admission
errors before binding; a valid-candidate control prepares while the address is
occupied. It also constrains Datadog OpenTelemetry to `=0.5.2` with default
features disabled: pinned Hive `0.2.19` exchanges OpenTelemetry SDK `0.32` types,
whereas Datadog `0.5.3` selects SDK `0.33`. This constraint applies to fresh
consumers without relying on the workspace lockfile. Public features and behavior
are unchanged; no executable is distributed.

Version `0.6.6` records the documentation-only Auth `v0.23.0` selection
note added since the immutable `0.6.5` package tag. Rust code, routing and
authorization are unchanged. No router executable is distributed by this change.

Version `0.6.5` retains test-child startup errors in hosted CI diagnostics.
Production routing and authorization are unchanged; this source update does
not distribute or authorize a new router executable.

Version `0.6.4` selects the published TLS certificate-distrust patches in the
workspace lockfile. Rebuild with that lock and refresh downstream locks to retain
`rustls-webpki` 0.103.16 and `webpki-roots` / `webpki-root-certs` 1.0.10.
No SDL or stored-data migration is needed; see [MIGRATION.md](MIGRATION.md).

Version `0.6.3` raises the finite default signed role-catalogue HTTP response
bound to 2 MiB. This includes both the plaintext catalogue and its complete JWS;
explicit lower host limits still apply. Adoption also requires the coordinated
Auth signature-envelope correction. See [MIGRATION.md](MIGRATION.md).

Version `0.6.2` refreshes the immutable package identity for the maintained
workspace dependency guidance. The Rust implementation is unchanged; consuming
applications must still review and qualify the coordinated companion revision.

Version 0.6.1 selects published Auth `v0.21.3` for `auth-agql`, retaining the
same reviewed commit. That release required direct Auth dependencies to use
the same tag and resolve one Auth source in the lockfile. Existing clock and
authorization contracts remain unchanged. See [MIGRATION.md](MIGRATION.md).

A project-neutral Federation router for statically configured and explicitly
registered GraphQL subgraphs. It composes a complete candidate graph before
atomically publishing it; a bad refresh keeps the last-known-good executable
graph active.

It is not an ORM, subgraph authorization service, identity issuer, credential
store, persistence layer, or application policy engine. Router authorization
can deny early but never grants authority over subgraph resolver guards or data
policy.

Persisted operations are opt-in with `RouterConfig::with_persisted_allow_list(path)`
or `RouterConfig::with_persisted_ids_or_text(path)` or the `persistedDocuments` configuration key with a required explicit `strict`
boolean. A local JSON object maps
bare lowercase SHA-256 ids to exact document text. Strict mode requires registered
ids over HTTP and WebSocket; it limits documents and preserves all authorization
checks. Documents may be up to 256 KiB; operations exceeding the 64 KiB internal
WebSocket message budget are refused over WebSocket only. See
[persisted documents](docs/configuration.md#persisted-documents) for wire forms, manifest bounds, Unix temporary-filesystem permissions, and restart
requirements.

The router library forbids unsafe Rust and checks documentation for its
public API.

## Install

Find the package manifest in the
[workspace package inventory](../../docs/reference/workspace-packages.md)
and the released version and source revision in the
[workspace release manifest](../../docs/operations/release/process.md#release-identities).

This unpublished package is Git-only:

```toml
[dependencies]
graphql-orm-router = { git = "https://github.com/Dastari/graphql-orm.git", rev = "<reviewed-full-40-character-commit-sha>" }
```

If you depend directly on `agql-auth`, use the same Git URL and tag as the
reviewed workspace revision's [Cargo.toml](../../Cargo.toml). Refresh your
lockfile and verify that it resolves one Auth source. The workspace release
manifest records the locked Auth commit.

Version 0.6 makes `AuthenticationProvider::current_time` fallible. The agql
adapter uses its validator's exact injected clock, including subsecond precision,
for subscription admission and expiry scheduling. Clock failures reject a new
connection as service unavailable; they never select a fallback clock. Custom
provider migration is described in [MIGRATION.md](MIGRATION.md).

Enable `auth-agql` only when adapting a separately configured
`agql-auth::AccessTokenValidator`. The router never accepts private keys,
issues tokens, refreshes sessions, or decrypts credentials.
Upgrade deliberately by reviewing the router [migration guide](MIGRATION.md),
then validate the full graph with `--check` before deploying the new pin.

## Build prerequisites

`graphql-orm-router` enables `hive-router`'s `graphiql` feature on pinned Hive
Router 0.3.27. With that feature enabled, `hive-router`'s build script returns
early without running `npm` or generating the Laboratory HTML bundle, so
building from source requires no Node.js or npm and produces a smaller binary
(a C toolchain is still required by native dependencies such as `aws-lc-sys`,
`ring`, `zstd-sys`, `onig_sys`, and `libmimalloc-sys`).

The router's generated Hive configuration still sets
`"laboratory": {"enabled": false}`, so browser `GET` requests to `/graphql` or
`/` receive neither Laboratory nor GraphiQL. Hive still compiles in its small
static GraphiQL HTML template (`static/graphiql.html`, covered by
`hive-router`'s MIT notice), which is never served. Release builds also run
`python3 scripts/check-router-binary.py` to confirm the binary contains no
Laboratory or Monaco bundle content.

The in-tree federation wire tests forward spawned router-child stderr to the
test runner, preserving startup diagnostics when a child exits early.

`bash scripts/check-router-fresh-consumer.sh` builds rustdoc from a new standalone
consumer with no input lockfile, then verifies Datadog `0.5.2` and a single SDK
`0.32` dependency family. Its fresh manifest, resolved lock and graph metadata
remain available at the printed fixture path. Set `TMPDIR` for fixture placement
and `ROUTER_CONSUMER_CARGO` when a serialized Cargo runner is required.

The semver gate retains historical Rust source, package version and feature
definitions. `scripts/prepare-router-semver-baseline.py` adds only the same
Datadog constraint to a historical baseline pinned to Hive `=0.2.19`, which
otherwise admits the incompatible `0.5.3` patch. Both CI and the local semver
runner report this dependency-only adjustment explicitly and still compare the
historical default-feature API. Neither path copies a workspace lockfile into
consumer resolution or changes third-party source.

## Minimal programmatic start

For trusted local development, anonymous mode is explicit. Production must
install an authentication provider and should use the strict file format.
The canonical source is [`examples/programmatic_router.rs`](examples/programmatic_router.rs):

```sh
cargo run -p graphql-orm-router --example programmatic_router
```

```rust,no_run
use graphql_orm_router::{RouterConfig, StaticSubgraph};

# fn example() -> Result<(), Box<dyn std::error::Error>> {
let config = RouterConfig::new("127.0.0.1:4000".parse()?)
    .allow_anonymous_development(true)
    .with_subgraph(StaticSubgraph::new(
        "inventory", "http://127.0.0.1:8080/graphql", "http://127.0.0.1:8080/schema.graphql",
    ));
graphql_orm_router::run(config)?;
# Ok(())
# }
```

The router fetches and composes every source before opening the listener.
`prepare()` is available to inspect the process-local graph identity and
composition warnings before serving.

## Private continuation queries

Header forwarding is one-way. A trusted embedding host can instead call
`prepared.continuation_client("items")?` before starting the router and
give that client only to the component that owns the delegated query.
On the running router's Ntex runtime, supply a fresh, narrowly delegated
bearer and the expected authenticated subject for **each** page.

```rust,no_run
# use graphql_orm_router::{ContinuationClient, ContinuationError};
# async fn pages(client: ContinuationClient, first_token: &str, next_token: &str, subject: &str) -> Result<(), ContinuationError> {
let query = "query Page($after: Int!) { items(after: $after) { id } }";
let first = client.query(first_token, subject, query, "Page",
    serde_json::json!({"after": 0}), None).await?;
let second = client.query(next_token, subject, query, "Page",
    serde_json::json!({"after": 10}), Some(*first.revision())).await?;
let page = second.response();
# Ok(())
# }
```

The client uses the running router's authentication, persisted-document
policy, validation, authorization and query planner. It accepts one named
query with one fetch to the chosen static target. A query requiring a join,
a mutation, a subscription or introspection fails. A deployment requiring
document IDs cannot use this document-only API. The private capability
travels in process memory. Public headers, extensions and WebSocket frames
cannot select it. Each call checks its own reply before returning a
`ContinuationPage`. No revision is cached, deduplicated or carried over to
a later call. A revision confers no authority.

Private clients and public GraphQL HTTP fetches share the configured
per-host limit for the same origin (scheme, host and effective port).
Waiting for a slot counts against the applicable fetch timeout, including
any [operation deadline](docs/configuration.md#operation-deadlines) on a
public request. Embedded queries always keep the ordinary public and
subgraph timeouts, even for an identical document and operation name.
A private exchange uses one deadline through
dispatch, body retrieval and page verification. An expired wait cannot
start a private request, and a late reply yields no page or revision.
For ordinary requests, Hive applies the remaining timeout to sending the
request and reading the body after its HTTP hooks run. The public request
deadline still applies. Cancellation releases the slot on either path.

### Subgraph exchange version 1

Use a trusted endpoint with HTTPS (HTTP is allowed on loopback). Restrict
access to the private handler to trusted router traffic. The subgraph must
authenticate the delegated bearer itself, check the subject and operation
against its delegation policy, apply resolver and data guards, and verify
that the revision describes the page read. Keep the envelope out of logs,
traces, caches, errors and GraphQL results on both sides. The digest below
detects mismatched replies. Peer identity and confidentiality depend on
the protected transport.

The router POSTs to the configured GraphQL URL with the delegated
Authorization value and content type
`application/vnd.graphql-orm.continuation.v1+json`. It uses no environment
proxy, redirects, retries, schema credentials or custom forwarded headers.
The UTF-8 JSON request object has exactly these members.

| Member | Meaning |
| --- | --- |
| `invocation` | Fresh random array of 32 byte values |
| `subject`, `subgraph` | Authenticated subject and selected static name |
| `operation` | String containing the original query, operationName and variables as a JSON object |
| `delegated` | String containing the planner's actual GraphQL JSON request to execute |
| `previous` | JSON null on the first page, otherwise the expected 32-byte array |

Reply with HTTP 200, the same single content type and a UTF-8 JSON object
of at most 16 MiB. Supply each member exactly once, with no extra members.

| Member | Meaning |
| --- | --- |
| `revision` | Array of 32 byte values, equal to `previous` when supplied |
| `response` | String containing the complete GraphQL JSON response |
| `evidence` | Array of 32 bytes from SHA-256 over the exact request body bytes followed by the 32 raw revision bytes and then the UTF-8 bytes of the decoded response string |

Hash the received request bytes directly, preserving their original encoding.
Only a nonempty `data` object with non-null root values is accepted. The
router checks the selected keys against the pinned schema and operation,
including aliases, same-type fragments and `@include` or `@skip` conditions.
Include every selected key even when its value is null. Nested nulls are
allowed only where the schema permits them, including inside lists. Each
list element must match its declared shape.

Version 1 supports concrete objects, lists and the built-in GraphQL
scalars (serialize IDs as strings). It refuses abstract types, enums,
custom scalars, explicit `__typename` selections and deferred fragments.
The shape check is bounded to 128 nested selection sets. Errors,
extensions, incremental results, missing or extra fields, invalid values
and any change during projection fail the whole call with a generic
`ContinuationError`. The caller receives neither a partial page nor an
unverified revision.

## Configuration, limits, and features

| Surface | Default or boundary |
| --- | --- |
| Authentication | Fail-closed; optional signed role expansion requires `auth-agql`. |
| Scope matching | Exact by default; hierarchical matching and exact-only super-scope policy require `auth-agql` and explicit file or programmatic configuration. |
| Public path | `/graphql`; `/health` and `/readiness` are also exposed. |
| Subgraphs | At least one static source; file configuration requires strict JSON. |
| Dynamic registration | Disabled unless authenticated administration and exact network policy are configured. |
| Subscriptions | Disabled by default; require authentication and a declared owner. |
| Prometheus | Disabled by default; binds the public listener's IP address unless an explicit scrape `host` is set; deployment network policy protects its listener. |
| Byte routes | Disabled by default; each streams `GET`/`HEAD` from one static prefix to one upstream, authenticated unless explicitly public. |

Failed scheduled authentication verification refreshes emit a warning with the
failure category and increment `router_authentication_refresh_failure_total`
in the authenticated `/_router/metrics` response. Public readiness continues to
indicate whether the router has an active graph.

The [configuration reference](docs/configuration.md) is the complete field,
secret-loading, default, and hard-limit source. Never put secret header values
in JSON: map header names to environment-variable names. `--check` performs
the same bounded startup validation without binding a listener:

```text
graphql-orm-router --config /etc/graphql-orm/router.json --check
graphql-orm-router --config /etc/graphql-orm/router.json
```

Quiet subscriptions release their upstream resources when the final public
consumer completes or disconnects, without requiring another upstream event.
A fresh connection authenticates again before opening a successor subscription.

Sensitive headers, arbitrary endpoint overrides, proxy bypass, private network
access, and stale JWKS cache use explicit deny-by-default policy. Static source
configuration is deployment-owned; dynamic destinations are additionally
subject to DNS, host, port, CIDR, redirect, and peer validation.

Authenticated subscriptions forward the ordinary variables object once. A
separate private authorization extension contains only a bounded projection of
small scalar variables; client-supplied values for that reserved extension are
always replaced. Large data variables are not duplicated across the private
transport, and a variable-dependent authorization decision fails closed if its
value cannot fit the projection or remaining frame budget.

## Errors and operations

Public errors are router-owned and sanitized: status does not reveal SDL,
endpoints, headers, tokens, keys, or private variables. Readiness requires an
active graph. On reload, in-flight requests remain pinned to their selected
graph; retired subscriptions end with the documented reload signal and must
reconnect with jittered backoff. Do not automatically replay an uncertain
mutation.

## Further reading

- [Documentation index](docs/README.md)
- [Configuration](docs/configuration.md) and [operations](docs/operations.md)
- [Schema evolution](docs/schema-evolution.md) and [threat model](docs/threat-model.md)
- [Migration guide](MIGRATION.md) and [changelog](CHANGELOG.md)
