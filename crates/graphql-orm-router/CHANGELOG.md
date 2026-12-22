---
title: graphql-orm-router changelog
kind: reference
status: active
owner: graphql-orm-router-maintainers
last_reviewed: 2026-12-22
review_by: 2027-02-07
supersedes: []
---

# Changelog

## Unreleased - 0.40.0

- **No action (#1712).** A graceful shutdown finishes the GraphQL operations,
  byte-route responses and private continuation queries that it accepted, or
  cuts them at `gracefulShutdownTimeoutSeconds`. Before, an idle worker that
  stopped early closed subgraph connections that operations on other workers
  still used, so a mutation in progress could fail with an unknown outcome.
  WebSocket queries and mutations now finish as well. Idle WebSocket
  connections and connections with only subscriptions close with `1001`. A
  `subscribe` message sent after the shutdown has started gets
  `ROUTER_SHUTTING_DOWN`.
- **No action (#1711).** `maxOperationDeadlineMs` and
  `RouterConfig::with_max_operation_deadline` let operators raise the limit for
  `operationDeadlines` rules from 300000 ms to at most 1800000 ms. Without the
  setting the limit stays at 300000 ms. The ordinary timeouts keep theirs. A
  shutdown still cuts such an operation at `gracefulShutdownTimeoutSeconds`.

## Unreleased - 0.39.0

- **No action (#1673).** Added `PreparedRouter::continuation_client` for
  authenticated, single-fetch queries to one static subgraph. It verifies a
  complete page and a 32-byte revision together, outside GraphQL. It checks
  the page against the pinned operation and schema and shares the per-origin
  request limit with public GraphQL HTTP fetches. See the
  [private transport contract](README.md#private-continuation-queries).
- **No action (#1678).** `operationDeadlines` and
  `RouterConfig::with_operation_deadline` let operators extend HTTP request
  and fetch budgets for a named operation in an exact document, restricted to
  approved static subgraphs. The default is an empty list.

## Unreleased - 0.38.4

- **No action (#1608).** Hive keeps the lists of object types that fields
  return, and the values of enums, in one table, and finds each list again by
  comparing it with every stored list of the same length, member by member
  until one differs. The limit on planning cost did not count those
  comparisons. When the graph is built, the router now works out for each
  interface, union and enum how many members finding its list compares at most
  with the other lists of the same length in the schema, and counts that in each
  place where a field returns it, using the type that the field returns on the
  type it is selected on. Graphs where many interfaces or enums list nearly the
  same members take more steps for operations that return them in many places,
  and some such operations that earlier 0.38 releases accepted are refused, at
  the default `maxFields` as well as at a raised one; other graphs take the same
  steps as before. The count stays the
  same in every process and after every supergraph reload, and the limits are
  unchanged.

## Unreleased - 0.38.3

- **No action (#1610).** No API, configuration, or dependency change.
  - Queued subscription `next` frames that carry a router document refusal are
    now restored to their `error` frame (and marked with `outcome: "refused"`
    when `refusalOutcome` is enabled) before charging the per-connection
    WebSocket result budget so the queued reservation matches the final
    serialized frame size.
  - Queued subscription `error` and `complete` frames now always charge their
    re-serialized JSON length even when `refusalOutcome` is off, accounting for
    non-canonical JSON forms.
  - The WebSocket continuity watch now checks whether the connection phase is
    already `Closed` before each lost subscription ID and returns early instead
    of encoding frames after a `Close` frame.
  - Documents in `MIGRATION.md` and `docs/configuration.md` that a
    `SUBSCRIPTION_CONTINUITY_LOST` frame that no longer fits in the
    per-connection result budget closes the socket with `1008` instead of being
    buffered past it (behaviour since `0.38.2`).
  [Migration](MIGRATION.md#0382-to-0383-websocket-result-budget-accounting-and-continuity-watch-follow-ups-1610)

## Unreleased - 0.38.2

- **No action (#1603).** No API, configuration, or dependency change.
  - Queued subscription `error` and `complete` frames now charge the
    per-connection WebSocket result budget using the JSON-escaped
    client-visible operation ID length (including any `outcome: "refused"`
    markers when `refusalOutcome` is enabled, plus the 16-byte WebSocket
    frame-header margin) rather than the short internal operation ID length,
    with charge and release using the same length.
  - Their final pre-send budget check and the continuity watch's
    `SUBSCRIPTION_CONTINUITY_LOST` sends now both enforce the per-connection
    result budget and account for held one-shot `complete` reserves
    (`reserved_complete_bytes`), so neither can be written into a held
    one-shot `complete` reserve or push buffered bytes past the per-connection
    budget (#1603).
  - Adds a cheap byte pre-filter before JSON parsing in
    `restored_document_refusal` so ordinary small `next` events keep the
    zero-parse raw path.
  [Migration](MIGRATION.md#0381-to-0382-account-for-public-ids-and-held-reserves-on-queued-subscription-terminal-frames-1603)

## Unreleased - 0.38.1

- **No action (#1598).** The limit on planning cost counted the object types
  below a field again for every object type's copy of that field. Hive lists
  them once for each field as selected, and again only where it merges two
  selections of the field. The router now counts them the same way, so ordinary
  operations on interfaces with hundreds of object types that select a field for
  the interface and again for some of its object types take fewer steps. Some
  that 0.38.0 refused at the default `maxFields` are accepted. Hive stores the
  nested condition of each field in each place by comparing each part with every
  part stored before it, so a field now also counts the square of the conditions
  around it there; fields under many nested conditional fragments take more
  steps. Each object type that a field returns counts three steps in each place
  instead of two, for the lookups that Hive repeats there. The same operation
  now takes the same number of steps in every process and after every supergraph
  reload. The limits on steps and
  memory, and the refusal of operations beyond them, are unchanged.

## Unreleased - 0.38.0

- **Action needed for hosts that run the router on their own ntex runtime, for
  very large operations, for graphs with `@requires` on types with more than
  one key, and for non-conforming clients (#1496).** Moves the pinned federation
  engine from `hive-router` 0.2.19 to 0.3.27, which moves the
  listeners from ntex 3 to ntex 4. Rust signatures, configuration and existing
  defaults are unchanged from 0.37.9.
  - **Carried over from 0.37.9:** `subscriptions.maxResultBytes`, the
    per-connection WebSocket result budget with its `RESPONSE_TOO_LARGE`,
    `RESPONSE_BUFFER_EXCEEDED` and close code `1008` outcomes, and the refusal
    of untyped inline fragments in introspection selections work as in 0.37.9.
  - **Embedding hosts:** a program that awaits `RouterConfig::prepare` or
    `PreparedRouter::run*` on its own ntex runtime must move its `ntex`
    dependency to 4. Otherwise the program fails to compile, or gets a
    `RouterErrorKind::Runtime` error that says so. `prepare` also works on a
    plain Tokio runtime. `run`, `run_with_listener` and the binary are
    unaffected.
  - **Kept as before:** Hive 0.3 and ntex 4 changed several defaults. The router
    sets the earlier value for each one: literals in a client's operation are
    not turned into subgraph variables, unknown input fields and large integers
    are left to the subgraph, the listeners keep their buffer watermarks, long
    `GET` targets, worker placement, time to send a request head and lack of a
    response write timeout, and a client that disconnects still cancels its
    subgraph requests.
  - **Security:** ntex 4 reads any UTF-8 header value as text. The router checks
    for visible ASCII itself, so a bearer token, internal secret or connection
    token outside that range is still refused before it reaches an
    authentication provider. This covers HTTP requests, byte routes and the
    administrative API. The `connection_init` message of a WebSocket now follows
    the same rule: such a token closes the connection with `4401`, not `1011`.
  - **Stricter requests:** a missing, empty or repeated `Host`, an unencoded
    non-ASCII request target, and unsupported transfer codings are refused. An
    `Accept` header that rules out every response type gets `406`
    `NOT_ACCEPTABLE`. A request target over the limit gets `414`, not `431`. A
    missing required input field, a `@oneOf` input with the wrong number of
    fields, and a nested scalar of the wrong type are refused by the router
    instead of the subgraph.
  - **Subgraph requests:** an operation that asks only for `__typename` is
    answered without calling a subgraph, and one whose fields are all skipped
    returns empty data instead of an error. Every subgraph request carries
    `accept: application/graphql-response+json, application/json;q=0.9`.
  - **Newly accepted requests:** a query or mutation sent with
    `Accept: text/event-stream` or `multipart/mixed` now returns data. Valid
    chunked trailers are accepted but never become headers, so an
    `Authorization` trailer has no effect. A request line with a higher HTTP/1
    minor version, such as `HTTP/1.2`, is served as HTTP/1.1.
  - **Error paths:** an error from an entity fetch no longer has a `path`
    beginning `_entities`. `extensions.affectedPath` still names the field.
  - **Non-conforming clients (WebSocket parse-hook refusals):** a one-shot
    operation refused by the router's parse hook (for example, exceeding
    `maxFields` only after normalization) now receives a single terminal
    `error` frame and no `complete`, instead of `next` with the error followed
    by `complete` as in 0.37.9. `graphql-transport-ws` treats `error` as
    terminal, so only non-conforming clients that wait for a trailing
    `complete` are affected.
  - **Dependencies:** the router no longer uses `jsonwebtoken` 11, `rsa` 0.9,
    `crypto-bigint` 0.5, `curve25519-dalek` 4 or `quick-xml` 0.39. ntex 4 adds
    `backoff` 0.4.0 and `instant` 0.1.13, both reported as unmaintained. The
    workspace records both as accepted, with a review date.
  - **Operation limits:** selecting `__typename` at the top of a query or
    mutation no longer counts towards `maxFields`, because no subgraph answers
    it. A new limit on planning cost counts the cost of fragments on interfaces
    and unions before planning: the copies that are made for each object type,
    including those that are dropped again, and comparing and merging the copies
    that stay. An operation beyond it is refused with
    `OPERATION_LIMIT_EXCEEDED`, before authorization and planning. It is 50
    million steps by default and follows a `maxFields` above 500, by 100,000 for
    each field, up to 150 million. The slowest operation that a raised
    `maxFields` admits can therefore take up to about three times as long to plan
    as at the default. A field that returns an enum also counts for each of the
    enum's values. The router also estimates the memory that Hive 0.3 takes to
    expand the fragments and to plan the response, and refuses an operation above
    a fixed bound on either, whatever `maxFields` is. These limits apply to
    default settings too, so test your largest operations. Three fixed limits are
    new as well: one field can be
    merged 1,000 times in one place, a mutation can have about 17 root fields
    that each need two subgraph requests at the same time, and the object types
    of nested interface and union fragments are limited.
  - **`@requires` with more than one key:** an operation that selects a field
    with `@requires` on an entity type with more than one key is refused with
    `OPERATION_LIMIT_EXCEEDED`, because Hive 0.3.27 cannot plan these reliably.
    Keys are counted over all subgraphs and compared as written.
  - **Cached operations:** the estimate behind the 512 MiB budget includes what
    Hive 0.3 prepares for each subgraph request.
  - **Composition:** the composed graph now names the subgraphs of each union,
    as Hive 0.3 requires to plan fields that return one. The fingerprint of a
    graph with unions changes.
  [Migration](MIGRATION.md#0379-to-0380-hive-router-0327-and-ntex-4-1496)

## Unreleased - 0.37.9

- **Action needed if** WebSocket clients pipeline more than about 1 MiB of
  query or mutation results per connection over slow links, or need single
  WebSocket results above 1 MiB: raise `subscriptions.maxResultBytes` (up to
  16 MiB), and make clients retry on `RESPONSE_BUFFER_EXCEEDED` and reconnect
  on close code `1008`. **No action** otherwise (#1596, #1597). Additive
  `subscriptions.maxResultBytes` / `SubscriptionConfig::with_max_result_bytes`
  setting (default 1 MiB, range 64 KiB–16 MiB); no dependency change.
  - Refuses operations containing an untyped inline fragment (`... { ... }`)
    inside a GraphQL introspection selection (`__schema` or `__type`, including
    through aliases, nested introspection fields, and fragment spreads) before
    normalization with 400 `GRAPHQL_VALIDATION_FAILED` over HTTP and an `error`
    message with `GRAPHQL_VALIDATION_FAILED` over the WebSocket gateway, instead
    of panicking in the engine and returning 500 `INTERNAL_SERVER_ERROR`
    (#1596). Valid introspection queries, including typed inline fragments and
    named fragments, remain allowed.
  - Decouples the internal engine-to-gateway WebSocket result bound from
    `subscriptions.maxClientMessageBytes` and adds configurable
    `subscriptions.maxResultBytes` (default **1 MiB**, range **64 KiB** to
    **16 MiB**; reported by `--check`; HTTP GraphQL responses have no byte
    bound of their own) (#1597). WebSocket gateway results of 64 KiB or more up
    to `maxResultBytes` (including full introspection of multi-hundred-type
    schemas at the 1 MiB default) succeed without interrupting sibling
    subscriptions on the same connection. An approximate pre-projection check
    (`maxResultBytes + clamp(maxResultBytes / 16, 64 KiB, 1 MiB)`, allowing
    64 KiB slack at the 1 MiB default) refuses oversized one-shot responses
    early—counting planning-only fields such as entity `__typename`, unselected
    keys, and `@requires` inputs, so results with many joined entities can be
    refused somewhat below `maxResultBytes`—while the gateway enforces the
    exact `maxResultBytes` bound on every received frame for both one-shot
    results and subscription events, and engine frames above the
    `maxResultBytes + 64 KiB` internal frame buffer ceiling are drained on the
    fly without buffering or resetting the internal transport: any oversized
    one-shot result or subscription event fails for that operation only with
    `RESPONSE_TOO_LARGE` (delivering earlier queued valid events for a
    subscription first unless the queue is full) while sibling subscriptions
    keep running.
  - Replaces the ~16 KiB socket write-backpressure watermark check with a
    shared `maxResultBytes + 64 KiB` per-connection result buffer budget
    covering queued raw-byte subscription frames plus unsent public-socket
    write-buffer bytes, so a client that reads normally or pauses briefly while
    a large result drains keeps its subscriptions and follow-up one-shots as
    long as the budget is not exceeded. Admitted one-shot operations hold a
    budget reservation for their trailing `complete` frame (released on
    completion, error, cancellation, or close), and queued subscription `next`
    frames account for the JSON-escaped client-visible operation ID length
    (queued subscription `error` and `complete` frames were fixed in 0.38.2).
    Exceeding the budget refuses over-budget one-shots with
    `RESPONSE_BUFFER_EXCEEDED`, retires subscriptions with
    `SUBSCRIPTION_CONTINUITY_LOST`, and closes a stalled socket at the hard
    budget with WebSocket close code `1008` (`"Response buffer exceeded"`).
    Counting the gateway's result buffers (the result
    buffer budget plus the separate private read buffer ceiling, an approximate
    `2 × (maxResultBytes + 64 KiB)` steady-state per connection, excluding the
    public read buffer and growth slack, small unbudgeted control frames,
    pending pre-init sockets, transient peak copies, and engine-side execution
    memory as for HTTP) gives **2 MiB + 128 KiB** per connection (**2.125 GiB**
    at default `maxConnections = 1,024`) at the 1 MiB default, and
    **32 MiB + 128 KiB** per connection (**32.125 GiB** at 1,024 connections)
    at the 16 MiB maximum. `maxClientMessageBytes` still limits incoming client
    messages unchanged.
  [Migration](MIGRATION.md#0378-to-0379-refuse-untyped-inline-fragments-in-introspection-and-raise-the-internal-websocket-result-limit-1596-1597)

## Unreleased - 0.37.8

- **No action** for default deployments. Check your largest operations if your
  graph has interfaces or unions with many object types, or if you raise
  `requestLimits.maxFields` above 1,500. No API, configuration, dependency or
  message-format change.
  - The router now counts the cost of fragments on interfaces and unions before
    planning: the copies that are made for each object type while fragments are
    expanded, including those that are dropped again, and the fields that the
    response is planned with. It also estimates the memory that both take. An
    operation beyond the limit receives the same 400 `OPERATION_LIMIT_EXCEEDED`
    response, or `error` message over the WebSocket gateway, as one that expands
    too far.
  - The limit on steps grows with a `maxFields` above 500. The limit on memory is
    fixed.
  [Migration](MIGRATION.md#0377-to-0378-count-fragments-on-interfaces-and-unions-before-planning)

## Unreleased - 0.37.7

- **No action (#1578).** Builds `hive-router` with its `graphiql` feature so
  compiling `graphql-orm-router` from source no longer invokes `npm`, no longer
  requires Node.js or npm, and leaves Hive's unused Laboratory page and bundled
  Monaco assets out of the binary. No API, configuration, or wire-format
  change.
  - Builds from source require no Node.js or npm, and the compiled binary is
    about 20.6 MiB smaller.
  - The router keeps `"laboratory": {"enabled": false}` and serves neither
    Laboratory nor GraphiQL; end-to-end tests verify browser-like HTML `GET`
    requests to `/graphql` and `/` against the router executable.
  - Adds `scripts/check-router-binary.py` to the release workflow's router
    artifact step and extends `scripts/generate-router-notices.py` /
    `config/router-notice-review.v1.json` to flag dependency packages with
    non-Cargo manifests or build-script package-manager/downloader signals.
  [Migration](MIGRATION.md#0376-to-0377-build-without-hive-laboratory-or-npm-1578)

## Unreleased - 0.37.6

- **No action (#1573).** Loads the role-scope catalogue at start, so users whose
  permissions come only from authorization roles are no longer refused with 503
  after a restart. Applies to `auth-agql` builds with `roleScopeCatalogue`. No
  API or configuration change.
  - Startup makes one catalogue request after the signing keys have loaded,
    bounded by `requestTimeoutMs`, before the listener opens.
  - If that load fails, the router still starts and retries in the background
    with the configured backoff, without waiting for a request that needs it.
    Until a load succeeds, role users are refused and users with direct scopes
    are served, as before.
  - The router logs a warning when it starts without a catalogue, and `--check`
    prints the reason to standard error.
  - `/readiness` does not depend on the catalogue.
  [Migration](MIGRATION.md#0375-to-0376-load-the-role-scope-catalogue-at-start-1573)

## Unreleased - 0.37.5

- **No action (#1539):** Moves repeated inline manifest dependencies in
  `graphql-orm-router` to `{ workspace = true }` with identical resolved
  dependencies, features, and equivalent packaged manifest requirements.
  [Migration](MIGRATION.md#0374-to-0375-inherit-workspace-dependencies-1539)

## Unreleased - 0.37.4

- **No action (#1551):** Small follow-ups to the cache bounds and panic
  containment introduced in 0.37.2. No API, configuration, or message-format
  change.
  - Restores one replacement against the per-connection WebSocket
    private-transport limit (3) for each failure-free period of at least
    60 seconds (or `idleTimeoutMs`, whichever is longer); a connection that
    keeps failing still closes with `1011`.
  - Preserves safely measured parsed-document sizes across a contained panic
    in background cache-memory accounting so already-cached documents are not
    evicted and re-parsed, and contains single-entry measurement panics by
    removing the unmeasurable entry so the round still enforces the budget.
  - Adds regression coverage for schema-refresh, authentication-refresh, and
    `spawn_connection_task` panic containment, for single-entry cache
    measurement containment, and for running the `graphql-orm-router`
    executable with a closed standard output pipe.
  [Migration](MIGRATION.md#0373-to-0374-router-cache-and-panic-containment-follow-ups-1551)

## Unreleased - 0.37.3

- **No action (refs #1542):** Replaces fixed waits, tight wall-clock bounds,
  short timeouts, and freed-port reuse assumptions in `graphql-orm-router`
  tests with explicit signals, paused virtual clocks, dedicated loopback
  addresses with re-bind listener-release checks, and generous bounds so tests
  stay deterministic on busy runners. Test changes only; no API, configuration,
  or wire-format change.
  [Migration](MIGRATION.md#0372-to-0373-replace-fixed-waits-tight-timeouts-and-port-reuse-checks-in-router-tests-1542)

## Unreleased - 0.37.2

- **No action (#1538).** No API, configuration or message-format change.
  Upgrading is recommended for every router deployment.
  - The router now closes the HTTP connection, with `Connection: close`, when it
    answers before it has read the request body. Clients open a new connection
    for their next request. Connections whose request body was read stay open.
  - Bounds the memory for cached operations by size as well as by count. The
    caches still keep up to 1,000 entries each. Once they hold an estimated 512
    MiB together, the router removes the largest entries and logs a warning.
  - Contains unexpected panics. The request or WebSocket operation that failed
    receives a generic `INTERNAL_SERVER_ERROR`, and its slots are released. The
    log names the stage that failed, without the panic message. A WebSocket
    connection closes with `1011` after repeated failures.
  - The `graphql-orm-router` executable reports a panic by its source location
    only, because a panic message can quote request contents. It also keeps
    running when its standard output or standard error is closed.
  - The WebSocket gateway closes its private connection within a short time after
    the client has left.
  - Documents how to choose `maxFields` and `maxDepth`, and the larger stack that
    an unoptimized build needs.
  [Migration](MIGRATION.md#0371-to-0372-bound-cache-memory-and-contain-panics)

## Unreleased - 0.37.1

- **No action** for default deployments. **Action needed** if you pin an older
  `sonic-rs`, send request JSON nested more than 200 levels deep, or raise
  `requestLimits.maxDepth` above 512 or `requestLimits.maxFields` above 1,000:
  check those against the migration guide. Upgrading is recommended for every
  router deployment.
  - Bounds nesting in request JSON and requires a JSON parser version with a
    nesting limit. Over-nested requests receive a 400 response.
  - Adds limits that apply to a GraphQL document before validation: its nesting
    and size once fragments are expanded, how many comparisons its overlapping
    selections need, how many of them conflict, how many variable uses its
    operations share, the length of its names and the nesting of introspection
    lists. Fragments that spread themselves are refused at the same point. A
    refused operation receives a 400 response, or an `error` message over the
    WebSocket gateway. The limits are sized so that operations which reuse
    fragments normally stay within them.
  - A document that fails validation is answered with at most 100 validation
    errors, each with a message of at most 1 KiB and 64 KiB together, in the
    same order every time.
  - The WebSocket gateway now reads operations with the same GraphQL parser as
    the HTTP path.
  - The WebSocket gateway now always closes its private connection when a client
    disconnects during setup.
  [Migration](MIGRATION.md#0370-to-0371-bound-request-documents)

## Unreleased - 0.37.0

- **No action (#1470, refs #1462).** Aligns `JwksAuthenticationProvider`
  ML-DSA (`ML-DSA-44`, `ML-DSA-65`, `ML-DSA-87`) bearer-token validation under
  the opt-in `pqc` feature with the classical JWKS path so standard
  non-`agql-auth` OIDC/JWT issuers work alongside `agql-auth` issuers:
  - **Claim parity:** Verifies RFC 9964 ML-DSA compact JWS signatures directly
    using the same locked RustCrypto `ml-dsa` 0.1.3 crate (still strictly behind
    opt-in `pqc`, with zero `ml-dsa` crates in default or `auth-agql` builds),
    enforcing exact FIPS 204 public-key and signature lengths before lattice
    arithmetic, the empty RFC 9964 §5 JOSE context string, strict per-key
    algorithm pinning, and single-pass `crit`/`b64`/`typ` header checks (now
    also refusing non-boolean/`false` `b64` and duplicate `typ`/`b64` across
    all algorithms), then
    runs the shared classical claim validation (`iss`, `sub`, `aud`, `exp`,
    optional `nbf` with `leeway`, `scope`/`scopes`, and optional
    `authorization_roles` expansion). `AgqlAuthenticationProvider` and
    `SignedRoleScopeCatalogue` verification retain `agql-auth`'s strict
    validation.
  - **Explicit expiry classification:** Expired ML-DSA bearer tokens now report
    `"bearer credential is expired"` (matching expired RS256/classical tokens)
    instead of the generic `"invalid bearer credential"` detail.
  - **Regression coverage and hygiene:** Adds `pqc` tests for standard
    non-`agql-auth` ML-DSA-65 bearer tokens alongside `agql-auth` and RS256
    tokens, explicit expired classification and leeway boundaries, allowlist
    mismatches failing closed, and RSA↔AKP / AKP↔AKP duplicate-`kid` collisions
    failing closed; removes the unused `pqc_config` parameter and
    `#[allow(unused_variables)]` on `validate_jwks`.
  [Migration](MIGRATION.md#0360-to-0370-align-ml-dsa-jwks-bearer-claim-and-expiry-validation-with-classical-path-1470)

## Unreleased - 0.36.0 (breaking release)

- **Action needed for direct `agql-auth` consumers (#1462, Stages 3 and 4).**
  Adopts published `agql-auth` `v0.29.0` (commit
  `b2083ad02642e9b338e85f71cb56ae620e4d716d`, with `pqc` OFF by default) and
  adds opt-in RFC 9964 ML-DSA (`ML-DSA-44`, `ML-DSA-65`, `ML-DSA-87`) JWT and
  signed role-scope catalogue verification behind the new `pqc` Cargo feature:
  - **Stage 3 (`agql-auth` `v0.29.0`):** Migrates `auth-agql` key resolution and
    tests to `agql_auth::JwsAlgorithm`, `VerificationKey`, and
    `ResolvedKey::new`, decoupling `jsonwebtoken` from `agql-auth`'s public API.
    Default and `--features auth-agql` builds pull zero `ml-dsa` /
    `module-lattice` / `shake` / `sponge-cursor` crates.
  - **Stage 4 (opt-in `pqc` feature, OFF by default):** Adds
    `pqc = ["auth-agql", "agql-auth/pqc"]` and extends `JwsAlgorithm` /
    `authentication.allowedAlgorithms` with case-sensitive `MlDsa44`
    (`"ML-DSA-44"`), `MlDsa65` (`"ML-DSA-65"`), and `MlDsa87` (`"ML-DSA-87"`),
    plus `JwsAlgorithm::is_post_quantum()`.
    - **With `pqc` enabled:** `JwksAuthenticationProvider` parses and caches
      valid RFC 9964 `kty: "AKP"` signing keys alongside classical keys (validating
      exact FIPS 204 `pub` lengths and failing closed on `"priv"`, blank or
      duplicate `kid`s, incompatible `alg`s, and mismatched header/key
      algorithms), delegates ML-DSA bearer verification to
      `agql_auth::AccessTokenValidator`, and verifies `SignedRoleScopeCatalogue`
      envelopes under both classical and ML-DSA keys (including cross-algorithm
      rotation).
    - **With `pqc` OFF (default and `auth-agql` without `pqc`):** Configuring
      any ML-DSA algorithm via `with_allowed_algorithms` or `allowedAlgorithms`
      fails closed with `RouterErrorKind::InvalidConfiguration` stating that the
      `pqc` feature is required; ML-DSA tokens are refused; mixed RS256 + AKP
      JWKS documents keep RS256 usable; AKP-only JWKS documents fail closed.
    - **Cryptographic posture:** Delegates to `agql-auth/pqc`'s RustCrypto
      `ml-dsa` 0.1.3 backend (pure Rust, constant-time by design, **not
      independently audited and not FIPS 140-validated**).
  [Migration](MIGRATION.md#0350-to-0360-adopt-agql-auth-v0290-and-opt-in-pqc-ml-dsa-verification-1462)

## Unreleased - 0.35.0

- **No action (#1463).** Enables `rustls/prefer-post-quantum` alongside
  `aws-lc-rs` so every outbound router TLS client (schema fetch, JWKS fetch,
  network-pinned dynamic endpoint clients, byte-route upstream proxies, and
  Hive subgraph HTTP/WebSocket clients initialized via
  `hive_router::init_rustls_crypto_provider`) offers hybrid post-quantum
  `X25519MLKEM768` key exchange first while retaining classical `X25519`
  fallback. Adds in-process loopback TLS regression tests covering
  `X25519MLKEM768` negotiation and `X25519` fallback. (The router's own public,
  administrative, and Prometheus listeners remain plain HTTP; no TLS listener
  is terminated in-process.)
  [Migration](MIGRATION.md#0340-to-0350-prefer-hybrid-post-quantum-x25519mlkem768-tls-key-exchange-1463)

- **No action** (refs #1462, Stages 1, 2 and 5). Prepares `graphql-orm-router` for post-quantum ML-DSA (`agql-auth` 0.29 /
  RFC 9964 `kty: "AKP"`) tokens, mixed JWKS rotation, algorithm-agile
  verification, and PQ token/JWKS size ceilings on top of `agql-auth` `v0.28.1`:
  - **Older-artifact mixed-JWKS hazard:** Router artifacts built before the
    `#486` JWKS fix reject the entire JWKS when an issuer publishes any
    non-RS256 key (including an RFC 9964 `kty: "AKP"` rotation key). Upgrade
    older router binaries before any issuer publishes an AKP key.
  - **Hardened mixed-JWKS validation:** `JwksAuthenticationProvider` inspects
    raw JWK JSON objects before deserialization, cleanly skipping valid public
    RFC 9964 `kty: "AKP"` keys beside usable signing keys while failing closed
    on AKP-only JWKS, `kty: "AKP"` carrying `"priv"`, `kty: "oct"` symmetric
    keys, HMAC algorithms, classical private key components, malformed RSA keys
    (including moduli under 2048 bits), blank `kid`s, and duplicate signing
    `kid`s (including collisions between RSA and AKP keys).
    `validate_jwks` now also fails closed on non-object JWKS entries, entries
    missing `kty`, and unknown `kty` entries declaring a classical, encryption,
    or `none` `alg`, matching `agql-auth` `0.28.1`.
  - **Algorithm agility & `agql-auth` delegation:** Adds router-owned
    `#[non_exhaustive]` `JwsAlgorithm`, `JwksAuthenticationConfig::with_allowed_algorithms`
    (default `[JwsAlgorithm::Rs256]`), and file-config
    `authentication.allowedAlgorithms`, pinning each JWKS key to its own
    algorithm to prevent algorithm confusion. Under `auth-agql`, delegates
    signed role-scope catalogue verification to
    `agql_auth::SignedRoleScopeCatalogue::verify_with_key_resolver` while
    retaining pre-verification `crit` and protected-header byte guards.
  - **PQ token & JWKS size bounds:** Bounds direct bearer verification at
    32 KiB (`MAX_BEARER_TOKEN_BYTES`) across `JwksAuthenticationProvider` and
    `AgqlAuthenticationProvider` while confirming default HTTP header (64 KiB),
    WebSocket `connection_init` (64 KiB), and JWKS (1 MiB / 128 keys) ceilings
    comfortably accommodate >= 16 KiB PQ tokens and multi-key AKP rotations.
  [Migration](MIGRATION.md#0340-to-0350-mixed-jwks-akp-hardening-algorithm-agility-prep-and-pq-size-bounds-1462)

## Unreleased - 0.34.0 (breaking release)

- **Action needed for direct `agql-auth` consumers (#1119).** Updated the
  optional `auth-agql` dependency from `agql-auth` `v0.28.0` to published
  `v0.28.1` (commit `1ea36861b9d0e553524dbfde36fb170d181d4045`). Zero breaking
  API changes relative to `v0.28.0`.
  [Migration](MIGRATION.md#0340-adopt-agql-auth-v0281-1119)

## Unreleased - 0.33.0 (breaking release)

- **No action beyond 0.32.0.** Syncs main's `0.29.0` (shared WebSocket authority
  monitor respawn and shutdown handover hardening, #1141) and `0.31.0`
  (`missing_docs` lint coverage) into the breaking release while preserving
  `0.32.0`'s `agql-auth` `v0.28.0` and `jsonwebtoken = "=12.0.0"` adoption.
  [Migration](MIGRATION.md#0330-sync-main-0310-into-the-breaking-release)

## Unreleased - 0.32.0 (breaking release)

- **Action needed — Breaking (#1119).** Adopted published `agql-auth` `v0.28.0`
  (commit `9069f57107e24d671e163173268d8a18adc35e07`) for the optional
  `auth-agql` feature and upgraded direct router JWT validation to
  `jsonwebtoken = "=12.0.0"` (`rust_crypto`), skipping `0.31.0` reserved on
  `main`. Updated `AgqlScopeMatcher::hierarchical` to check configured
  `exact_only_scope_patterns` directly so embedded wildcards remain refused
  under `agql-auth` `v0.28.0`, and updated the fuzzing harness for fallible
  `EncodingKey::from_secret`.
  [Migration](MIGRATION.md#0300-to-0320-adopt-agql-auth-v0280-and-jsonwebtoken-12-1119)

## Unreleased - 0.31.0

- **No action** (refs #1028; version `0.30.0` is reserved on `next/breaking`).
  Restore `missing_docs = "warn"` under `[lints.rust]` in `Cargo.toml` so
  documentation coverage applies across all router Cargo targets (library,
  CLI binary, examples, and integration tests), and document the binary,
  example, and Unix smoke-test crate roots. No public API or runtime behavior
  changes.
  [Migration](MIGRATION.md#0290-to-0310-restore-missing-docs-lint-coverage)

## Unreleased - 0.30.0 (breaking release)

- **No action.** Merges main's 0.28.0 hot-path performance changes into the
  breaking line; 0.29.0 stays reserved for main and 0.27.0's renumbering note is
  retained below.
  [Migration](MIGRATION.md#0280-to-0300-sync-main-0280-into-the-breaking-release)

## Unreleased - 0.29.0

- **No action** (refs #1141). Harden the shared WebSocket authority monitor
  lifecycle in `SubscriptionGateway`:
  - Trigger an immediate initial watch broadcast before subscribing the new
    receiver whenever the shared authority monitor respawns while existing
    receivers are already subscribed (such as after an abnormal abort, panic, or
    worker shutdown), so already-open sockets re-check their recorded
    generations against current provider generations and never miss a rotation
    across monitor death.
  - Replace the lock-free `AtomicBool` start/stop handover with a small
    `std::sync::Mutex` (never held across `.await`) and monotonic monitor
    generation tracking serializing startup, `all_closed` idle shutdown, and
    drop-guard cleanup so a concurrent subscriber can never be stranded without
    a running monitor.
  [Migration](MIGRATION.md#0280-to-0290-shared-authority-monitor-respawn-and-shutdown-handover-hardening)

## Unreleased - 0.27.0

- **No action.** Carries no changes beyond 0.26.0; renumbered for the
  next/breaking line.
  [Migration](MIGRATION.md#0260-to-0270-renumbered-for-the-nextbreaking-line)

## Unreleased - 0.28.0

- **No action** (refs #1034; version `0.27.0` is reserved on `next/breaking`).
  Remove hot-path contention and redundant work across HTTP, JWT, WebSocket,
  composition, and lifecycle paths while preserving all authorization,
  fail-closed verification, and WebSocket close invariants:
  - Replace the per-request persisted-document `tokio::sync::Mutex` lock in
    `pin_verified_runtime` with a lock-free `ArcSwap` fast path keyed by active
    graph version and move slow-path disk verification onto `spawn_blocking`.
  - Replace `std::sync::RwLock` in `JwksAuthenticationProvider` (key cache and
    `auth-agql` role-scope cache) with `ArcSwapOption`, store `Arc<DecodingKey>`,
    precompute `Validation`, and validate/parse the JWS protected header in a
    single pass without intermediate JSON map allocation.
  - Add an optional `AuthenticationProvider::wait_for_authority_change` hook
    (implemented by `JwksAuthenticationProvider`) and replace per-connection
    500 ms WebSocket authority polling with one shared gateway-wide authority
    monitor and `watch` channel per `SubscriptionGateway`.
  - Index WebSocket bridge operations by internal operation ID for `O(1)` frame
    routing and scale the bounded loopback bridge queue with
    `broadcastCapacity.clamp(32, 4096)` (preserving the ~2 MiB worst-case
    per-connection buffer bound under the default `32`).
  - Deduplicate subgraph SDL parsing during Federation composition into a single
    `cynic_parser` pass per subgraph, move synchronous candidate snapshot
    construction onto `spawn_blocking` outside `LifecycleState`, fetch subgraph
    SDLs and descriptors concurrently with bounded concurrency during refresh,
    borrow request variables without cloning in `AuthorizationCatalog` when no
    variable defaults apply, pre-classify allowlisted dynamic IP-literal
    execution targets without URL re-parsing or `NetworkPolicy` clones (while
    continuing per-request DNS revalidation for domain endpoints), and raise
    byte-route `STREAM_BUFFER_CHUNKS` from 1 to 8.
  - Add `PreparedRouter::run_until_shutdown_with_listener`, move public-API wire
    and byte-route tests out of `src/` into `tests/wire_integration/`, and drop
    the redundant direct `ntex` dev-dependency in favor of `hive_router::ntex`.
  [Migration](MIGRATION.md#0260-to-0280-hot-path-performance-and-wire-test-separation)

## Unreleased - 0.26.0

- **No action** (refs #548). Add an operation-scoped Hive subscription loss
  hook that binds each authenticated private-bridge subscription operation to
  Hive's per-operation `REQUEST_IDENTIFIERS` task scope. Client WebSocket
  broadcast lag and HTTP SSE / multipart subgraph buffer drops now terminate
  only the affected operation with `SUBSCRIPTION_CONTINUITY_LOST` without
  closing sibling operations, unrelated subscribers' WebSockets, or gating new
  subscription admission. `subscribe` handoffs on a single public WebSocket are
  serialized until Hive binds the operation (bounded by
  `connectionInitTimeout`), and any subscription on the supported private-bridge
  path without an active continuity binding is refused fail-closed with `503` /
  `SUBSCRIPTION_CONTINUITY_LOST` before planning. Weak-reference request
  tombstones absorb trailing burst drops until Hive tears down the task, while
  unattributed losses (such as Hive 0.2.19's WebSocket-subgraph executor
  drainer) retain the fail-closed runtime-wide fallback.
  [Migration](MIGRATION.md#0250-to-0260-operation-scoped-subscription-loss-and-bounded-descriptor-limits)
- **No action** (refs #1067). Add bounded configuration knobs for router
  descriptor and extension payload byte caps:
  `RouterConfig::with_max_descriptor_bytes` (`maxDescriptorBytes`, default
  2 MiB, ceiling 16 MiB) and `RouterConfig::with_max_extension_payload_bytes`
  (`maxExtensionPayloadBytes`, default 1 MiB, ceiling 16 MiB, bounded by
  `maxDescriptorBytes`), enforced across static polling and dynamic admin
  registration.
  [Migration](MIGRATION.md#0250-to-0260-operation-scoped-subscription-loss-and-bounded-descriptor-limits)

## Unreleased - 0.25.0

- **Action needed.** Extend the shared request-header deny-list used by
  `RouterConfig::forward_header` (`forwardedHeaders`) and byte-route
  `forward_request_header` (`forwardRequestHeaders`) with additional proxy-set
  identity, client-certificate/mTLS, and forwarding/routing headers (`remote-*`,
  `x-remote-*`, `cf-access-*`, `cf-client-cert-*`, `x-goog-iap-*`,
  `x-goog-authenticated-user-*`, `x-pomerium-*`, `tailscale-*`,
  `impersonate-*`, `x-vouch-*`, `shib-*`, `x-ms-token-*`, `x-amzn-mtls-*`,
  `x-appengine-*`, `x-credential-*`, `ssl-client-*`, `x-tls-client-*`,
  `x-client-cert-*`, `client-cert`, `client-cert-chain`, `x-arr-clientcert`,
  `x-ssl-cert`, `x-client-certificate`, `x-client-verify`, `x-client-dn`,
  `x-client-s-dn`, `x-client-serial`, `x-client-fingerprint`,
  `teleport-jwt-assertion`, `x-serverless-authorization`,
  `x-endpoint-api-userinfo`, `x-apigateway-api-userinfo`, `x-userinfo`,
  `x-id-token`, `x-access-token`, `gap-auth`, `client-ip`, `cf-connecting-ipv6`,
  `cf-pseudo-ipv4`, `cloudfront-viewer-address`, `cloudfront-forwarded-proto`,
  `x-originating-ip`, `x-proxyuser-ip`, `x-azure-clientip`, `x-azure-socketip`,
  `x-scheme`, `x-url-scheme`, `front-end-https`, `x-custom-ip-authorization`,
  `x-username`, `x-user-email`, `x-user-name`, `x-user-roles`, `x-user-groups`,
  `x-user-principal`, `x-anonymous-consumer`, `iv-user`, `iv-groups`,
  `iv-creds`, `sm-user`, `sm-universalid`, and `x-webauth-user`).
  [Migration](MIGRATION.md#0240-to-0250-websocket-transport-close-header-deny-list-and-reliability-fixes)
- **No action.** Shut down the underlying WebSocket transport after a short
  close-handshake grace period (1 s) whenever the router initiates a WebSocket
  `Close` frame (such as `connection_init` timeout `4408`, idle timeout `4408`,
  revocation or expiry `4401`, max-connections refusal `1013`, or
  protocol/frame rejections), preventing silent clients that ignore the close
  handshake from holding sockets outside `max_connections`. Ignore non-`Close`
  frames on already-closing sockets.
- **No action.** Pin subgraph `execution_targets` inside each immutable
  `ActiveRouterGraph` and bind each request to its selected graph's targets so
  dynamic subgraph hot-reloads and failed dynamic registrations never overwrite
  execution targets or fail in-flight requests with `503`.
- **No action.** Cap process-local dynamic registration `admission_attempts`
  status history at 256 entries (evicting the oldest `Rejected` rows first) to
  bound status-history growth for authenticated, configured trusted subgraphs;
  in deployments with more than 256 configured trusted subgraphs, the oldest
  rejected status rows are evicted.
- **No action.** Decouple JWKS key refresh from role-scope catalogue refresh
  (`auth-agql`) so a transient JWKS fetch failure no longer skips refreshing
  the role-scope catalogue using cached verification keys.

## Unreleased - 0.24.0

- **Action needed.** Reject requests carrying more than one `Authorization`
  header before authentication across GraphQL HTTP, admin, byte-route, and
  WebSocket upgrade endpoints, ensuring forwarded credentials match the single
  authenticated header.
- **Action needed.** Apply the byte-route request-header deny-list (credential,
  cookie, hop-by-hop, transport, caller-identity, and `x-graphql-orm-router*` /
  `graphql-orm-router*` headers, plus names containing `_`) to
  `RouterConfig::forward_header` (`forwardedHeaders`), refusing forbidden
  entries at startup validation.
- **Action needed.** Add `content-security-policy` and
  `content-security-policy-report-only` to the byte-route response-header
  deny-list and always enforce `Content-Security-Policy: default-src 'none'; sandbox`
  on relayed byte responses.
- **No action.** Replace recursive fragment traversal in `may_select_introspection`
  with an iterative stack and cycle-safe visited set so deeply nested inline
  fragments and long fragment-spread chains are scanned without call-stack
  recursion before `max_depth` validation.
- **No action.** Replace the fixed subgraph error-masking extension key with a
  per-runtime random marker verified in constant time, and mask disallowed
  messages immediately in `on_subgraph_execute`.
- **No action.** Enforce `SubscriptionConfig::with_max_client_message_bytes`
  directly in the WebSocket frame codec before buffering payloads, closing
  oversized frames with `4400`.
- **Action needed.** Add a WebSocket server `Ping`/`Pong` keepalive and
  idle-timeout watchdog, enabled by default
  (`SubscriptionConfig::with_idle_timeout` / `idleTimeoutMs`, default 60 s;
  `SubscriptionConfig::with_ping_interval` / `pingIntervalMs`, default half of
  idle timeout), closing unresponsive sockets with `4408`.
- **Action needed.** Track JWKS key-set generations and freshness via
  `AuthenticationProvider::verification_generation` so open direct-scope and
  role-bearing WebSocket connections re-authenticate on signing key rotation or
  when the JWKS cache outlives its `cache_ttl` after failed refreshes, closing
  sockets with `4401` whenever verification cannot be confirmed or returns
  `AuthenticationErrorKind::InvalidCredential`. An operation whose retained
  credential became invalid now receives HTTP `401` instead of `503`. Public
  and private WebSocket handshakes record the key generation that verified
  the bearer through the new
  `AuthenticationProvider::authenticate_bearer_with_generation` (a default
  implementation is provided), so a key-set refresh during a handshake cannot
  leave the connection unwatched.
- **Action needed.** Propagate type-level `@authenticated` and `@requiresScopes`
  directives from interfaces transitively onto every implementing type's fields
  and inline fragments, as well as fields selected on abstract types whose
  implementers inherit a guarded interface.
- **Action needed.** Fail closed during startup validation when an
  administrative listener is configured and either the public or administrative
  provider does not report accepted audiences through
  `AuthenticationProvider::accepted_audiences`. Hosts using `auth-agql` must
  call `AgqlAuthenticationProvider::with_accepted_audiences` (and custom
  providers must implement `accepted_audiences`), or explicitly opt out with
  `AdminConfig::allow_unverified_audience_separation`
  (`admin.allowUnverifiedAudienceSeparation`).
  [Migration](MIGRATION.md#0230-to-0240-request-websocket-and-directive-hardening)

## Unreleased - 0.23.0

- Forbid unsafe code in every router Cargo target. Run the outbound proxy
  assertions in a child process configured with proxy variables at launch
  (#510).

## Unreleased - 0.22.0

- Check public API documentation in the library and retain its unsafe Rust
  prohibition. Package-wide lint inheritance is deferred while the outbound
  proxy integration test sets process environment variables.

## Unreleased - 0.21.0

- **Test reliability (#545).** Router tests wait on explicit signals instead
  of fixed sleeps: loopback fixtures use a blocking accept, slow upstream
  responses are held and released explicitly, and background refreshes and
  poll rounds are awaited through observable state. Runtime behaviour is
  unchanged.

## Unreleased - 0.20.0

- **No action (#923).** Downstream GraphQL errors from queries and mutations
  produce structured, rate-limited logs. The response keeps its existing
  masking by default. Hosts can opt into disclosing messages by code or for
  every error from a downstream fetch. The router refuses a non-empty
  error-code allowlist without `allowlist-by-code`, and `allowlist-by-code` without any
  code.

## Unreleased - 0.19.0

- **Test coverage (#668).** The WebSocket gateway smoke test exercises
  forwarding an opaque resume cursor to a subgraph and passing back its
  change, started and reset-required frames.

## Unreleased - 0.18.0

- **Action needed (#857).** The `auth-agql` feature uses published
  `agql-auth` `v0.27.0`, including its stricter validator defaults.
  File configuration rejects exact-only scope patterns with wildcards
  embedded inside segments.
  [Migration](MIGRATION.md#0170-to-0180-agql-auth-v0270)

## Unreleased - 0.17.0 (breaking release)

The router part of the single breaking release. See the
[migration guide](MIGRATION.md#0168-to-0170-breaking-release).

- **Added (opt-in): the router says when it refused an operation before
  execution.** With `RouterConfig::with_refusal_outcome(true)` (file
  configuration `refusalOutcome: true`), each error of an operation the router
  refused before it sent any subgraph request carries
  `extensions.outcome: "refused"`, the value generated ORM services use on
  their mutation errors. It covers the router's own refusals (bearer and
  authority checks, root and nested authorization, the field limit,
  subscriptions over HTTP, anonymous introspection, persisted documents and
  the WebSocket gateway's admission refusals) and the engine's refusals before
  execution (request, parse, validation and its limits, variable coercion,
  `INTROSPECTION_DISABLED`, `MUTATION_NOT_ALLOWED_OVER_HTTP_GET`), over HTTP
  and the WebSocket gateway. An operation for which any subgraph request
  started, an execution failure and the request timeout are never marked, and
  a subgraph's own `outcome` passes through unchanged. Off by default; codes,
  messages, paths and HTTP status are unchanged either way.
  ([#764](https://github.com/Dastari/graphql-orm/issues/764))

- **Breaking: composed `@authenticated` and `@requiresScopes` are enforced on
  every selected field.** An authenticated router used to evaluate only its
  protocol descriptors, and only for root fields: the composed directives were
  kept in the supergraph, with their `SECURITY` links, but nothing below the
  root evaluated them. Before any downstream request opens, the router now
  walks the normalized operation against the composed schema, over HTTP and
  the WebSocket gateway, including subscription admission. For each included
  field `P.f` returning `R` it requires the rules on `P`, `P.f` and `R`; a
  field selected on an interface also requires the rules of every
  implementation of it, and a field of an implementation also requires the
  rules declared on the same interface field and on the interface, including
  those declared on an `@interfaceObject` type in another subgraph; an inline
  fragment requires the rule on its type condition. `@requiresScopes` is an
  OR of AND sets and implies authentication. Aliases, fragment spreads,
  inline fragments, `@defer` fragments, `@stream` fields, interfaces and
  union members reach the same rules. Root fields are covered too, in
  addition to their descriptor requirements.
- Per-subgraph scope requirements are combined with AND semantics.
  Composition merges the `@requiresScopes` sets that several subgraphs
  declare for one type or field into a single list of alternatives; the
  router reads each subgraph's declaration from its SDL, resolving directive
  names as composition does (`@link` imports and `as:` renames, namespace
  prefixes, an unknown prefix stripped, and the unprefixed names when
  Federation v2 is not linked or the composite-schemas specification is), and
  requires every one. `@authenticated` is resolved the same way.
  ([#729](https://github.com/Dastari/graphql-orm/issues/729))
- A refused selection refuses the whole operation with no `data`, as a refused
  root field does. Each error is `UNAUTHENTICATED` (no caller) or `FORBIDDEN`
  (missing scope), names only the selection's response path by response key,
  and at most 32 are reported. The router never trims a selection or returns
  partial data for it. Subgraph guards and policies stay authoritative: the
  router may deny early but grants nothing.
- `__typename` is never refused at any depth. `__schema` and `__type` keep
  the introspection policy. Anonymous development mode, which has no
  authorization catalogue, enforces nothing, as before.
- Graph construction fails, so the last-known-good graph stays active, when a
  subgraph's `@requiresScopes` argument is not a non-empty list of non-empty
  lists of non-empty strings (an empty set, or a value composition would drop,
  is refused rather than read as always satisfied); when a directive
  application that composition could read as `@requiresScopes` or
  `@authenticated` does not resolve to one; when either directive is placed
  on an argument, input field, enum value, union, input object, directive
  argument or the schema, in a subgraph or the composed supergraph; or when
  the composed directives do not match the subgraph declarations they came
  from. The comparison of the composed scope sets with the per-subgraph
  declarations is a secondary defence: composition deduplicates
  alternatives, so a declaration that repeats another's scope sets leaves the
  composed union unchanged. The name-based refusal of any authorization
  directive application that does not resolve to a recorded site is the
  primary defence.
- Each distinct rule is evaluated once per operation, and selection sets that
  cannot reach a rule are not walked. A graph with no composed directives
  skips the walk.
- **Tests:** a dedicated assertion pins that Hive's inbound request
  deduplication stays disabled, which the refusal outcome relies on (#764).

## Unreleased - 0.16.8

- Document the scoped startup hand-off of prepared runtimes into the Hive
  plugin and why the process-wide registry stays until Hive supports state
  injection. Clarify comments on the trimmed-frame size arithmetic, the
  infallible lookups beside it, and the 304 handling in `BoundedResponse`.
  No behaviour changes.

## 0.16.7 (unreleased)

- Install from a reviewed Git revision using the package inventory and release manifest. Direct Auth dependency guidance follows the selected revision's workspace manifest.

## 0.16.6 (unreleased)

- Schema polling, dynamic registration, JWKS and role-scope catalogue retrieval
  share request execution, status handling and bounded response reads. Each
  path keeps its existing diagnostics, and registration still verifies the
  connected peer before handling the status.
- WebSocket subscription forwarding reuses the encoded message when its
  authorization-variable projection fits. If it must trim the projection, it
  computes the trim point from exact JSON entry sizes before encoding again.
- Scope the pending Hive plugin runtime to initialization so it is cleaned up
  if the startup future is dropped before Hive claims it.

## 0.16.5 (unreleased)

- Fix (authentication, fail closed): both bearer providers,
  `JwksAuthenticationProvider` and the `auth-agql` `AgqlAuthenticationProvider`,
  refuse a token whose JOSE header has a `crit` member with any value: a list,
  an empty list or `null`. The router understands no critical extension, and
  RFC 7515 requires such a token to be refused; before, the header was
  ignored, so `"b64": false` was accepted without its meaning. The check reads
  the raw protected header before any key lookup, because the JWT library
  reads `"crit": null` as absent, and the pinned `agql-auth` validator does
  not check `crit` at all. A signed role-scope catalogue with any `crit`
  member is refused the same way.
- Fix (authentication, bounded input): both bearer providers and the signed
  role-scope catalogue refuse a protected header longer than 8 KiB encoded
  (`MAX_PROTECTED_HEADER_BYTES`, about 6 KiB of JSON) before decoding it.
  HTTP, WebSocket and catalogue-fetch limits already bounded their own inputs;
  this bounds direct provider calls too.
- Fix (authentication, fail closed): a bearer token's `iss` must be exactly
  the configured issuer string. The JWT library also accepted an array that
  contained the issuer, such as `["https://issuer", "https://other"]`.
- Tests: cargo-fuzz targets `bearer_structured`, `bearer_raw` and
  `jwks_document` in `fuzz/`, with an independent acceptance oracle and
  synthetic keys. The retained corpus and minimized regressions replay in the
  ordinary test run, followed by a seeded property run of each target. A
  weekly workflow fuzzes each target for 20 minutes. Seeded property tests
  check that scope-template values can never broaden a grant under exact or
  wildcard matching, and the `auth-agql` adapter's syntax check and expiry
  conversion. ([#725](https://github.com/Dastari/graphql-orm/issues/725),
  [#726](https://github.com/Dastari/graphql-orm/issues/726))

## Unreleased - 0.16.4

- Count failed scheduled authentication refreshes in process-local metrics and
  include the static task identity in their redacted warnings.
- Surface previously discarded refresh scheduler errors and malformed messages
  from the private subscription endpoint without logging their contents.

## Unreleased - 0.16.2

- Tests: a wire test checks that a subgraph error's `extensions.outcome`
  (`refused`, `failed`, `committed`, `unknown`, or none) reaches the client
  unchanged beside its `code` over HTTP. No router behavior changes.
  ([#763](https://github.com/Dastari/graphql-orm/issues/763))

## 0.16.1 (unreleased)

- Tests: the persisted-documents snapshot wire tests' router child publishes
  each refresh result with an atomic rename, so the test can no longer read
  the result file between its creation and its contents being written. That
  window caused intermittent `EOF while parsing a value` failures in
  `persisted_review_snapshot_rewrite`, `persisted_review_snapshot_retry` and
  `persisted_review_snapshot_delete`. The persisted wire tests now assert each
  HTTP response's status and JSON media type before decoding it. No router
  behavior changes. ([#759](https://github.com/Dastari/graphql-orm/issues/759))

## Unreleased - 0.16.0

Declare Rust 1.97.1 as the minimum supported compiler; verify explicit feature graphs in CI.

## 0.15.5 (unreleased)

- Tests: the Prometheus exporter wire test reserves its port on the public
  loopback address as well as the exporter's own address, and holds the public
  side for the test's duration, so another test's listener on the same port
  number can no longer answer the "not served on the public address" probe.
  It skips with a logged reason when the IPv6 loopback cannot be bound. No
  router behavior changes. ([#745](https://github.com/Dastari/graphql-orm/issues/745))

## 0.15.4 (unreleased)

- Tests: the wire-test WebSocket client completes the closing handshake,
  waiting for the router's Close reply or the end of the stream, before a
  test continues. The router releases a closed connection's admission
  capacity before it replies, so a test that reconnects at the connection
  limit no longer races the router's handling of the close and intermittently
  gets `503` on the upgrade. Fixed sleeps after closes are removed. No router
  behavior changes. ([#713](https://github.com/Dastari/graphql-orm/issues/713))

## 0.15.3 (unreleased)

- The router-hosted Node subgraph hook clones the request's selected Node
  lookup out of the plugin context before executing it, as the authorization
  hooks do for the policy, so no context read lock is held while it runs and
  it cannot contend with authority renewal writing the principal.
- Agent guide: never hold a plugin context guard across principal
  resolution, an insert or an await.

## 0.15.2 (unreleased)

- Fix an intermittent established-WebSocket deadlock during role-authority
  refresh. Authorization hooks now release the policy context read guard before
  replacing the principal, including when both entries share a DashMap shard.

## 0.15.1 (unreleased)

- Tests: publish authority snapshots atomically, observe role re-expansion with a
  controlled monotonic clock, retain partial WebSocket frames across read polls,
  and keep the failing byte upstream bound throughout each fixture.

## 0.15.0 (unreleased)

### Breaking changes

- **Role-scope catalogue maximum staleness (#488), which can refuse requests that
  0.14 served.** A snapshot is stale from its soft age or signed expiry,
  whichever is first. While refreshes fail, it keeps expanding authorization
  roles for at most `maximumStalenessSeconds`
  (`RoleScopeCatalogueConfig::with_maximum_staleness`): 15 minutes by default,
  at most 24 hours. After that, role-bearing credentials are refused as
  unavailable until a refresh succeeds; they used to be served from the stale
  snapshot indefinitely. Established WebSocket connections follow the
  catalogue too. A principal expanded from a snapshot carries that snapshot's
  deadline and generation (`AuthenticatedPrincipal::authority_valid_until`,
  `authority_generation`, `AuthenticationProvider::authority_generation`).
  Once the deadline passes or a new snapshot is accepted, the connection's
  bearer is re-expanded against the current snapshot before its next
  operation, and also without client activity. The result replaces the old
  scopes, so a refreshed catalogue's removals apply to the next query,
  mutation or subscription. Subscriptions end with
  `SUBSCRIPTION_AUTHORIZATION_CHANGED` when the effective scopes change, and
  keep running when they do not. A stale snapshot refuses the operation
  (`UNAUTHENTICATED`, "authentication service unavailable") and ends the
  connection's subscriptions with the same error. The connection stays open
  in both cases. Staleness follows a monotonic clock fixed
  when the snapshot is accepted, so moving the wall clock never reopens or
  extends a snapshot; wall time only validates signed timestamps.
  Direct-scope-only credentials and connections are unaffected. New provider
  counters `role_scope_stale_refusal_total` and
  `role_scope_refresh_failure_total` (which also counts scheduled refreshes)
  go with rate-limited warning logs.
- **Subgraph identity is pinned on refresh (part of #539).** A schema refresh
  refuses a router descriptor whose subgraph ID differs from the one its
  source was admitted with. The source keeps its last-known-good input, and a
  restart accepts the new identity.
- **Subscription counts are capped (part of #539).** Every `SubscriptionConfig`
  count must be at most 1048576. Larger values used to reach channel
  construction unchecked.

### Added

- The Prometheus exporter can bind its own address (#487). Set
  `telemetry.prometheus.host` to an IP literal (no host names or IPv6 zone
  IDs), or call `RouterTelemetryConfig::with_prometheus_listener`, to put the
  unauthenticated scrape listener on loopback or a private interface. Without
  it the exporter keeps binding the public listener's IP address, so existing
  deployments are unchanged. The port rules are unchanged: nonzero and distinct
  from the public and administrative ports whatever their addresses. The
  router logs a startup warning when the exporter binds every interface.
- A metrics-cardinality and privacy option removes the client-chosen
  `graphql.operation.name` attribute from every exported HTTP server and cost
  metric that carries it. Set `telemetry.prometheus.omitOperationName` or call
  `RouterTelemetryConfig::omit_operation_name_from_metrics`. It is off by
  default, so existing dashboards keep their series.
- `AuthenticationClock::monotonic_now` and
  `AuthenticationProvider::monotonic_now` have default implementations, so
  existing implementations keep compiling.
- Router errors that used to be swallowed are now counted or logged (router part
  of #512). Failed best-effort WebSocket close and completion sends increment
  the new `router_websocket_send_failures_total` admin metric
  (`RouterMetricsSnapshot::websocket_send_failures_total`). An abnormal end of
  the private subscription bridge logs at debug. A failed cleanup of a private
  persisted-document snapshot logs a warning with the error kind only, and a
  panicked signal thread logs a warning at shutdown. URL redaction in
  diagnostics returns `[redacted URL]` rather than ever falling back to
  credentials it could not replace. The remaining ignored results are
  documented in place. No log or metric carries URLs, header values, tokens or
  document text.

### Changed

- Router code-quality follow-ups from the 2026-11-09 audit (part of #539):
  - Schema, registration, JWKS and role-catalogue fetches share one bounded body
    reader. The outbound `User-Agent` is `graphql-orm-router/<version>`
    instead of the fixed `graphql-orm-router/0.1`, and JWKS and catalogue
    requests now send it too.
  - Internal WebSocket frames are JSON-parsed once instead of twice, and the
    authorization-variable projection is trimmed without re-serialising the
    whole message for every removed entry.
  - The engine's slow-request, keep-alive, GET-mutation, batching and
    subgraph-response defaults are documented, and the slow-request,
    GET-mutation and batching behaviour is pinned by tests.

## 0.14.0 (unreleased)

- Add opt-in local persisted documents with exact SHA-256 manifest validation and
  strict allow-list enforcement over HTTP and the public WebSocket gateway.
  Accept documents up to 256 KiB and check actual serialized WebSocket forwarding
  size, returning an operation error when the internal message budget is exceeded.
  Verify snapshot permissions and ownership, and retry transient snapshot failures
  separately from composition failures.

## 0.13.0 (unreleased)

- **Breaking:** outbound `http` URLs are accepted only for `localhost` and
  loopback IP literals (#489). Static subgraph GraphQL, SDL and protocol URLs,
  byte route upstreams, and trusted dynamic subgraph metadata URLs and origins
  to any other host must use `https`, or the operator sets the new
  `allowPlaintextHttp` (`RouterConfig::allow_plaintext_http`). The JWKS and
  role-scope catalogue URL rules are unchanged.
- **Breaking:** the schema and JWKS clients ignore `HTTP_PROXY`,
  `HTTPS_PROXY`, `ALL_PROXY` and `NO_PROXY` (#489). They used to route
  through an environment proxy. Opt back in with top-level
  `useEnvironmentProxy` (`RouterConfig::use_environment_proxy`) for the schema
  client and `authentication.useEnvironmentProxy`
  (`JwksAuthenticationConfig::use_environment_proxy`) for the JWKS and
  role-scope catalogue client. Subgraph execution, byte routes, and dynamic
  registration already connected directly.
- **Breaking:** the admin listener needs its own authentication provider
  (#491). Set `admin.authentication`, which takes the same fields as
  `authentication`, or `AdminConfig::with_authentication_provider`. Its
  audiences must not include a public audience, so a public GraphQL token can
  no longer administer the router through an administrative scope. Validation
  refuses the public provider itself and overlapping audiences. The new
  `AuthenticationProvider::accepted_audiences` method, `None` by default and
  implemented by `JwksAuthenticationProvider`, lets the router compare them.
  `AgqlAuthenticationProvider` audiences are not checked, because the pinned
  `agql-auth` validator does not expose them, so operators must configure
  distinct audiences for those validators.
- **Breaking:** `DELETE /_router/subgraphs/{name}` refuses a static subgraph
  with 409 `REMOVAL_REJECTED` (#491). It used to disable one until restart.
  Dynamic removal is unchanged, and `RouterHandle::remove_subgraph` can still
  remove a static subgraph in-process.
- Schema refresh no longer holds the lifecycle lock while it fetches (#484).
  Rounds still run one at a time, but GraphQL execution, status, removal, and
  registration no longer wait behind a slow schema endpoint. A source removed
  or re-registered during a round keeps that newer decision.
- A JWKS document keeps its usable RS256 keys when it also holds keys of other
  types, encryption keys, keys without an ID, or entries the router cannot
  parse (#486). It used to be rejected whole. A document with no usable key,
  or two usable keys under one ID, is still refused and the previous key set
  stays in use.
- A bearer naming an unknown key ID asks for one background JWKS refresh, at
  most once per `unknownKeyRefreshCooldownSeconds`
  (`JwksAuthenticationConfig::with_unknown_key_refresh_cooldown`, default 30
  seconds, at most one day), so a key the issuer has just rotated in works
  without waiting for the scheduled refresh (#486). That bearer is still
  refused. Initial, scheduled, and unknown-key JWKS fetches are serialized, so
  a slow older fetch cannot replace a newer key set.

## 0.12.0 (unreleased)

- Add opt-in byte routes for service file downloads (#639). A statically
  configured `byteRoutes` entry, or `RouterConfig::with_byte_route(ByteRoute)`,
  maps one exact path prefix to one upstream base URL. The router streams
  `GET` and `HEAD` responses through it without buffering, passing through the
  upstream status, body, `Content-Length`, `Content-Type`,
  `Content-Disposition`, and cache headers. Byte routes are off by default and
  dynamic registration never adds one.
  - Authentication matches the GraphQL endpoint, and the verified bearer is
    forwarded the same way. A route must be marked `public` to serve without
    one, and the router logs a warning naming every public route at startup.
  - Matching compares whole segments of the raw path, so `/files` never claims
    `/files-admin`. A claimed path is refused with 400 and never reaches
    another handler when it has an empty or dot segment, `;`, `\`, an encoded
    separator or dot, a segment that is not valid UTF-8 once decoded (every
    overlong form), or a character that NFKC normalizes to `.`, `/` or `\`. Only the path below the prefix and the query are copied upstream;
    the scheme, host, and port come from configuration.
  - Request and response headers cross only through allow-lists. Cookies,
    forwarding, client identity and proxy-asserted identity headers, router
    internal headers, hop-by-hop headers, and headers named in `Connection`
    are never forwarded, and configured header names may not contain `_`.
    Origin-wide, redirect and `Link` response headers are never passed. `Set-Cookie` is dropped unless
    `allowSetCookie` is set, and every relayed response gets `nosniff` and a
    sandbox content security policy.
  - Each route bounds response size, concurrency, request rate (the WebSocket
    gateway's token bucket), and connect, idle, and total time. Bodies are
    refused, as are methods other than `GET` and `HEAD`, HTTP/1.0 (whose
    close-delimited bodies cannot show an abort), and `Range` unless
    `allowRange` is set. A declared length over the limit gets 502. An
    overlong stream, a stalled upstream, or a client that stops reading aborts
    the transfer by closing the connection, so a truncated body never looks
    complete. HTTP/1 upstream framing that cannot be relayed exactly gets
    502 for the same reason: a coding other than `chunked`, `Content-Length`
    beside `Transfer-Encoding`, or a body framed only by the connection
    closing. The relayed length is the decoded one, never the raw header. Authentication runs before the rate limit,
    so anonymous callers cannot spend an authenticated route's budget.
  - Upstream errors pass through unchanged. Router errors use the GraphQL
    error shape and a `graphql-orm-router-error` header, including the
    distinct 502 `BYTE_ROUTE_UPSTREAM_UNAVAILABLE` and 504
    `BYTE_ROUTE_UPSTREAM_TIMEOUT`.
  - Per-route request, rejection, upstream-error, abort, byte, and active
    counts appear in `GET /_router/metrics` and through the new
    `RouterHandle::byte_route_metrics` and `ByteRouteMetricsSnapshot`.

  This is additive: configurations without `byteRoutes` behave as before, and
  their admin metrics response is unchanged because the byte route keys are
  omitted when no route is configured. No migration is needed.

## 0.11.0 (unreleased)

- **Breaking (public Auth dependency types):** optional `auth-agql` now uses
  published Auth `v0.26.0`, peeled to full revision
  `7d016f6a6bc3e697382e2e05865f596862189240`, instead of `v0.24.0`. Host values
  passed to `AgqlAuthenticationProvider::new` and `AgqlScopeMatcher::new` must
  come from that tag source. The router does not use Auth 0.25's fixed-audience
  delegation or 0.26's refresh-reuse grace window, and no other locked
  dependency changes. The Auth update itself changes no router behavior. No
  data migration is required. See [MIGRATION.md](MIGRATION.md#agql-auth-0260).

- **Breaking:** introspection (`__schema`, `__type`) is off by default. Turn it
  on with `"introspection": true` or `RouterConfig::with_introspection(true)`.
  When it is on and authentication is configured, introspection needs a valid
  bearer, and anonymous callers get HTTP 401 `UNAUTHENTICATED`. When it is off,
  every caller gets `INTROSPECTION_DISABLED`. The depth limit still applies to
  introspection, and the root `__typename` field is not affected.
- **Breaking:** router preflight refuses any root field that has no
  authorization metadata, with `FORBIDDEN`. It used to skip such fields. Only
  Federation's planner-owned `_entities` and `_service` are left out of the
  descriptor contract now. Other underscore-prefixed root fields must be
  described like any other root field.
- **Breaking:** argument values substituted into scope templates must be one
  plain segment: 1–256 ASCII letters, digits, `-` or `_`. Any other value,
  including one with a separator, a wildcard, braces, whitespace or an empty
  string, fails that template, and the request is refused unless another
  alternative matches. File-configured hierarchical matchers now refuse a
  `separator`, or an all-plain `wildcard`, made only of those characters.
- **Breaking:** WebSocket admission uses two separate budgets.
  `maxConnections` now counts only authenticated connections. A connection is
  charged against it after its `connection_init` bearer validates. If the
  limit is reached at that point, the connection closes with code `1013`. A new
  `maxPendingConnections` limits upgraded sockets that have not authenticated
  yet. By default it is `min(ceil(attempt rate × init timeout), maxConnections)`,
  which is 384 with the defaults, so the attempt rate is reached before the
  pending budget fills. Sockets that never authenticate can no longer take
  authenticated capacity. The attempt-rate limit is unchanged, and it is a
  shared upgrade-rate limit. Per-client limits belong at the proxy.
- The default `connection_init` timeout is now 3 seconds (was 5).
- `router_websocket_connections` now counts authenticated connections only.
  A new `router_pending_websocket_connections` gauge, also available as
  `RouterMetricsSnapshot::pending_websocket_connections`, counts sockets that
  have not authenticated yet. Each socket is counted in exactly one of them.
- Add `AgqlScopeMatcher::hierarchical`. It refuses an `agql-auth`
  hierarchical matcher whose separator is a letter, digit, `-` or `_`, or
  whose wildcard is made only of those characters. The file loader uses it.
  `AgqlScopeMatcher::new` still accepts any matcher, and its documentation now
  warns about this.
- The internal subscription endpoint's path is drawn independently of its
  secret, and the secret is checked in constant time.
- The administrative listener must use a different port from the public
  listener on every address, not just a different socket address.
- A failed background refresh of authentication verification state is now
  logged as a warning, without credential detail.

## 0.10.0 (unreleased)

- Security (GHSA-3qf7-j9r6-6qv3): refuse GraphQL subscriptions on the public
  HTTP path. Hive negotiated `text/event-stream` and `multipart/mixed` streams
  (including Apollo multipart and GET) whenever `subscriptions` was configured.
  Those streams skipped the WebSocket gateway's mandatory bearer, expiry
  teardown, connection-attempt limiter and continuity signalling. They also
  skipped execute-time authorization, so a scope template whose argument was
  passed as a variable was not enforced. Every subscription that does not
  arrive through the gateway's authenticated private endpoint now gets HTTP
  400 with a plain JSON `SUBSCRIPTIONS_NOT_SUPPORTED` error naming the
  WebSocket endpoint. The refusal comes after parsing and before validation,
  planning or any upstream work, whatever the `Accept` header, method or
  credentials. A document is refused when any operation it could select is a
  subscription. Queries and mutations over HTTP, and all WebSocket traffic,
  are unchanged. This also removes the HTTP continuity-loss exposure in #437.
  Fixes #437. Routers without `subscriptions` configured give the same 400
  and code with the message `subscriptions are not enabled on this router`,
  in place of Hive's earlier 415, 406 or one-event stream.

## 0.9.1 (unreleased)

- Preserve subgraph declaration order for input fields (including composite keys),
  object/interface fields, enum values, and arguments through composition and
  introspection. Shared declarations use subgraph-name order, keeping the first
  occurrence of each member. Fixes #356. No data migration is needed.

## 0.9.0 (unreleased)

- Check active WebSocket IDs before payload validation and other admission
  errors. Duplicate IDs always close with 4409 and retire all operations, so
  malformed or ambiguous duplicates cannot leave an older stream active after
  a terminal error.

- Signal executor overflow, subscriber lag, and bounded gateway overflow with terminal, sanitized `SUBSCRIPTION_CONTINUITY_LOST` errors. Loss detection works without telemetry export; router-owned loss is attributed locally; pinned Hive counters lack operation identity, so only active subscriptions on that runtime are conservatively invalidated, with a one-second quiet admission gate to coalesce sustained loss. Queries and mutations are preserved. Fixes #359.

## 0.8.3 (unreleased)

- Fix #339: `graphql-transport-ws` operation `error` is terminal, including
  `SUBSCRIPTION_SCHEMA_RELOAD`. Suppress subsequent bridge frames and release
  operation accounting immediately. Unique bridge IDs protect reused client IDs
  from late frames. Normal `next` error payloads still end with `complete`.
  This is a protocol compliance bug fix; no public API or data migration.

## 0.8.2 (unreleased)

- Extend the executable subscription wire test to pin sanitized `FORBIDDEN`
  delivery as a `next` frame with errors followed by `complete`. Router behavior
  is unchanged; no data migration is needed.

- Wire-test child processes bind OS-assigned public/admin ports and report the
  actual owned addresses. The Hive fixture uses its app configuration seam with
  an owned listener. This removes the release-before-bind race. Fixes #366.
  The executable smoke test transfers its owned socket through stdin using the
  new Unix `--listen-stdin` option and `run_with_listener` library hook. Default
  startup is unchanged; no data migration is needed.

## 0.8.1 (unreleased)

- Test the frames a client receives when a subgraph subscription yields an
  error item and then ends: one `next` frame carrying the error, then
  `complete`, and no protocol `error` frame. This pins the shape generated ORM
  `Changed` streams rely on for `SUBSCRIPTION_CONTINUITY_LOST`. Router code and
  behaviour are unchanged.

## 0.8.0 (unreleased)

- Add the opt-in router-hosted global node lookup: `RouterConfig::with_node_lookup(NodeLookupConfig)`
  and the file option `nodeLookup: { maxNodes }`. Composition finds every subgraph object type with
  `NodeId: ID!` and a resolvable `@key(fields: "NodeId")`. It then contributes a reserved subgraph,
  `graphql-orm-node` (`NODE_SUBGRAPH_NAME`), which owns `interface Node @key(fields: "NodeId")`,
  `Query.node(NodeId: ID!): Node` and `Query.nodes(NodeIds: [ID!]!): [Node]!`, with a
  `resolvable: false` stub per implementing type. The router answers that subgraph in-process. It
  decodes only the typename and returns `{ __typename, NodeId }`; the planner fetches every other
  field from the owning subgraph through its `NodeId` key, batched into one `_entities` fetch per
  subgraph. Unknown, non-composed or malformed identities return `null`. `nodes` refuses more than
  `max_nodes` identities (default `DEFAULT_MAX_NODES`, 100; valid 1–10000) with `INVALID_INPUT`.
  ([#260](https://github.com/Dastari/graphql-orm/issues/260))
- In an authenticated graph, the router owns the authorization metadata of `node` and `nodes`:
  `Authenticated`, because they release only an identity the caller supplied. Authorization of
  every record stays with the owning subgraph.
- Additive. Without `with_node_lookup`, or with it but no `NodeId` key in any subgraph, the composed
  graph, its fingerprint and routing are unchanged. A configured subgraph may not be named
  `graphql-orm-node`.

## 0.7.0 (unreleased)

- **Breaking (public Auth dependency types):** optional `auth-agql` now uses
  published Auth `v0.24.0`, peeled to full revision
  `1f4b4bfb6d052d04e6c80b80cb7aa3d0c2ebaacd`. Host values passed to
  `AgqlAuthenticationProvider::new` and `AgqlScopeMatcher::new` must come from
  that exact tag source. Switching from the reviewed revision selector changes
  no Auth source bytes. See [MIGRATION.md](MIGRATION.md).
- Router logic, TLS/provider behavior, Datadog constraint, authorization and
  persisted data are unchanged. No data migration is required.

## 0.6.7 (unreleased)

- Retain test-owned public listener guards across asynchronous preparation in
  the invalid-candidate and stale-authorization-metadata wire tests. This removes
  their released-port rebind race without weakening the exact typed admission
  errors. Add a valid-candidate control that prepares with the address occupied.
- Constrain Datadog OpenTelemetry to `=0.5.2` without default features so fresh
  consumers of pinned Hive `0.2.19` retain its SDK `0.32` types. Datadog `0.5.3`
  instead selects SDK `0.33`, breaking Hive compilation. Add fresh-consumer
  rustdoc/graph verification and an explicit dependency-only historical semver
  baseline adjustment; keep historical source, version and features unchanged.
- No breaking changes: public Rust APIs, routing, authorization, SDL, configuration
  and persisted data are unchanged. No executable or release tag is created.

## 0.6.6 (unreleased)

- Allocate a new immutable package identity for the README Auth `v0.23.0`
  selection note added after `graphql-orm-router-v0.6.5`. Rust code, routing,
  authorization, SDL and persisted data are unchanged. No router executable
  is distributed by this metadata and documentation update.

## 0.6.5 (unreleased)

- Forward spawned federation wire-test router stderr to hosted CI, so an early
  child exit exposes its cause. This changes test diagnostics only; production
  routing, authorization, SDL and persisted data are unchanged.

## 0.6.4 - 2026-10-22

- Refresh the workspace and affected fixture locks to published
  `rustls-webpki` 0.103.16 and `webpki-roots` / `webpki-root-certs` 1.0.10.
  These patches reject distrusted emSign intermediate public keys and remove
  the affected bundled root for RUSTSEC-2026-0381, -0382 and -0383.
- Routing, authorization, SDL, durable protocols and persisted data are
  unchanged. Router binary redistribution still requires its separate notice,
  dependency review and distribution approval for the new lockfile.

## 0.6.3 - 2026-10-20

- Raise the default signed role-scope catalogue HTTP response bound to 2 MiB.
  The whole JSON envelope includes a second copy inside the JWS. Keep explicit
  smaller bounds, signature verification, exact content/claim binding and
  all existing expiry rules. Add a genuine RS256 >1 MiB remote regression with
  lower-limit, oversize and tampered-content refusal coverage.


## 0.6.2 - 2026-10-18

- Allocate a new immutable package identity for maintained README guidance
  selecting the coordinated workspace and published Auth 0.22.0 revision.
- Rust implementation and feature selection are unchanged. Consumer API
  compatibility still requires native checks against its chosen baseline;
  no stored-data or schema migration is added.

## 0.6.1 - 2026-10-16

- Select the published `agql-auth` `v0.21.3` tag for `auth-agql`, retaining
  reviewed commit `59c0a38f82e8c75459474238799a81f29d4ffa58`. Hosts using Auth
  directly must select the same tag so validator types agree. No authentication
  clock, token, routing or subscription behavior changes.

## 0.6.0 - 2026-10-15

- Use the pinned agql access-token validator's exact injected clock for router
  subscription admission and expiry scheduling; preserve nanosecond precision
  with checked signed timestamp conversion.
- Make `AuthenticationProvider::current_time` return
  `Result<SystemTime, AuthenticationError>`. Unavailable/unrepresentable clock
  observations reject connection initialization with service-unavailable close
  code 1011, without forwarding to a subgraph or falling back to wall time.
- Add synthetic signed-token past/ahead clock controls, precision/overflow and
  one-sample checks, plus owned loopback WebSocket admission/expiry/failure tests.
  The agql provider constructor and stateless revocation boundary are unchanged.

## 0.5.4 - 2026-10-01

- Replace the deprecated atomic `fetch_update` in saturating metrics decrements
  with an equivalent compare-exchange loop supported by Rust 1.90. Preserve
  relaxed ordering and saturation while allowing warnings-denied builds on
  current Rust. Public APIs, counters and router behavior remain unchanged.

## 0.5.3 - 2026-09-27

- Updated the private Hive runtime from 0.0.87 to published 0.2.19, including
  its fix for quiet upstream subscriptions retained after the final downstream
  consumer cancels or disconnects ([upstream fix introduced in 0.2.8](https://github.com/graphql-hive/router/releases/tag/hive-router/v0.2.8)).
  Both producer and buffer-drainer tasks now
  observe receiver closure without waiting for another source event.
- Updated the locked `domain` and `domain-macros` dependencies to 0.12.3
  for RUSTSEC-2026-0310 before publication, including the isolated federation
  fixture lockfile.
- Adapted the private HTTP hook and configuration interfaces and bind forwarded
  headers, subgraph timeouts, and subscription transport/buffer settings to
  every immutable graph generation, including replacements.
- Added authenticated public WebSocket regressions for explicit Complete and
  socket Close, upstream cleanup without events, and fresh authentication with
  exactly one active successor subscription.

No public Rust API, router configuration, GraphQL schema, descriptor, token, or
stored-data migration is required. Rebuild from the reviewed lockfile; binary
publication retains its separate artifact and notice-review gates.

## 0.5.2 - 2026-09-17

- Added regression coverage for the root authorization contract against a
  subgraph that owns a resolvable Federation entity. Such a subgraph gains
  `_entities` and `_service`, which the query planner reaches rather than a
  client root field, and the contract is an exact match against the advertised
  operations. The test asserts both that the derived contract lists no
  underscore-prefixed field and that a descriptor omitting them still validates.

No router behaviour, configuration, GraphQL schema, descriptor, token, or
stored-data change; test coverage only.

## 0.5.1 - 2026-09-02

- Updated the reviewed workspace lockfile to h2 0.4.16 and rustls 0.23.45,
  including rustls-webpki 0.103.15 and AWS-LC 1.18.1 / sys 0.45.0 required by
  rustls. These address RUSTSEC-2026-0258 and RUSTSEC-2026-0285 before the
  workspace release. The existing ADR-0008 restrictions on Hive storage and
  private-key operations remain in force for the quick-xml and rsa findings.

- Replaced the full duplicate of WebSocket subscription variables with a
  bounded scalar-only authorization projection. Large data variables remain
  single-copy, so operations such as chunked uploads stay within the private
  transport's message limit.
- Preserved variable-dependent subscription authorization before subgraph work.
  Client-supplied reserved metadata is replaced, and any authorization value
  omitted by the projection or remaining-frame budget fails closed.

No router configuration, GraphQL schema, descriptor, token, or stored-data
migration is required.

## 0.5.0 - 2026-08-24

- Aligned the optional adapter to generic `agql-auth` 0.19.0 at reviewed merged
  revision `1d2e9fe2e1576105212a7b340a11abf8cad0382d`.
- Added strict hierarchical `scopeMatcher.allowSuperScopesForExactOnly` file
  configuration. It is disabled by default. When enabled, only exact
  membership in caller-supplied `superScopes` can satisfy an exact-only
  requirement; wildcard-derived, similar, and unrelated grants remain denied.
- Added router-level compatibility and enabled-policy truth tables covering
  ordinary requirements, fixed and patterned exact-only requirements,
  multiple configured super-scopes, and malformed or unknown configuration.

No descriptor, GraphQL schema, token wire, role, or stored-data migration is
required. Subgraph resolver authorization remains authoritative.

## 0.4.0 - 2026-08-22

- Aligned the optional adapter to generic `agql-auth` 0.18.0 at merged revision
  `527d15d28e3c295a6f6b5e6d74559a7aecdc1322` and expand only the distinct typed
  `authorization_roles` claim. Application roles keep their existing meaning.
- Role-catalogue URLs and request headers can be sourced from named environment
  variables. Header values are omitted from file configuration and diagnostics.
- Role-catalogue fetch is lazy and uses configurable bounded exponential retry
  backoff rather than becoming a startup dependency. Unknown role IDs trigger
  an immediate refresh and fail the affected request.
- Failed refresh preserves the last signature-verified snapshot past its soft
  age or signed expiry, with warning logs and a process-local stale-serve
  counter. Signed maximum lifetime, clock leeway, and local refresh age are
  independent settings.

No descriptor, GraphQL schema, membership, or stored-data migration is
required. Issuers adopting compact grants must emit the typed
`authorization_roles` claim before relying on this expansion path.

## 0.3.1 - 2026-08-22

- Aligned the optional resource-server adapter to `agql-auth` 0.17.1 at merged
  revision `b792241b7d9bb46bad81dde4534ae5b39857f614`.
- The upstream patch omits default-valued session-context fields only when
  issuing tokens. Router validation, signed role-catalogue expansion, scope
  matching, configuration, and authorization preflight are unchanged.

No router configuration, descriptor, GraphQL schema, token acceptance,
membership, or stored-data migration is required.

## 0.3.0 - 2026-08-22

- Added optional strict `authentication.roleScopeCatalogue` configuration for
  a bounded, signed, versioned role-to-scope catalogue fetched alongside JWKS.
- Access-token roles are validated and expanded through the neutral
  `agql-auth` 0.17.0 provider contract. Expanded scopes are unioned with direct
  scopes before the existing preflight matcher runs.
- Initial retrieval, signature/key/issuer/audience/purpose binding, catalogue
  structure, and lifetime are mandatory before readiness. Failed refresh keeps
  a still-current complete snapshot; role-bearing credentials fail closed once
  it is stale or expired. Direct-scope-only credentials remain independent.

No membership, role name, scope value, private key, issuer endpoint, or cache
authority is supplied by the router. Resolver authorization remains
authoritative. Omission preserves 0.2.0 behavior; the optional catalogue
requires the `auth-agql` feature.

## 0.2.0 - 2026-08-22

- Added strict `scopeMatcher` file configuration. Omission and `kind: exact`
  preserve exact-string behavior; `kind: hierarchical` exposes the generic
  separator, wildcard, universal-wildcard, super-scope, and exact-only options
  from the optional resource-server matcher.
- Updated the optional `agql-auth` adapter to 0.16.0 for consumer-supplied
  exact-only fixed scopes and resource-qualified scope patterns.
- Supplied the configured matcher to the existing authorization path shared by
  fixed and rendered operation requirements; operation evaluation code is
  unchanged. Subgraph resolver authorization remains authoritative.

No descriptor, GraphQL schema, token wire, or stored-data migration is
required. Hierarchical file configuration requires the `auth-agql` feature.

## 0.1.4 - 2026-08-13

- Updated the optional resource-server-only `agql-auth` adapter to 0.15.0 at
  exact revision `e841ffd382082ad7419be259fe957f949b956ff7`.
- JWT validation, scope matching, GraphQL authorization preflight, bearer
  propagation, and router-administration behavior remain unchanged. The
  router does not issue session-bound delegations or gain issuer/session-store
  responsibilities.

No router configuration, descriptor, GraphQL schema, token wire, or stored
data migration is required.

## 0.1.3 - 2026-08-11

- Updated `graphql-orm-router-protocol` to 0.2.0 and retained optional
  descriptor extensions through registration, canonical admission hashing,
  last-known-good candidate state, and atomic publication. The router binds
  extension drift into the graph input fingerprint but does not interpret or
  authorize from extension payloads.
- Existing descriptors without extensions, router configuration, GraphQL
  execution, authorization preflight, and authoritative subgraph policies are
  unchanged.

## 0.1.2 - 2026-08-08

- Made public WebSocket termination first-cause-wins. A client protocol or
  frame-size failure now closes its private bridge without allowing the bridge
  forwarding task to overwrite the original outcome with a secondary generic
  `1011 Subscription transport unavailable` close.
- Added a process-wide token bucket for public WebSocket upgrade attempts. The
  secure default admits 128 attempts per second with one second of burst
  capacity; excess attempts return HTTP 429 with `Retry-After: 1`, active
  connection saturation remains HTTP 503, and both are counted by
  `router_websocket_rejections_total`.
- Added end-to-end evidence that operation IDs survive the bridge unchanged,
  a one-shot mutation emits `next` then `complete` without retiring a
  long-lived sibling, one upstream subscription failure remains
  operation-scoped, and later operations still run on the same public socket.
- The protocol-v1 descriptor, schema, token, and stored-data contracts are
  unchanged. Existing deployments receive the new admission default and may
  tune `subscriptions.maxConnectionAttemptsPerSecond` for measured connection
  bursts.

## 0.1.1 - 2026-08-07

- Fixed argument-templated authorization for variable-backed
  `graphql-transport-ws` operations. The bounded public gateway now carries
  each operation's variables across the private engine boundary, evaluates
  the rendered requirement before opening a subgraph subscription, and
  overwrites attempts to spoof its reserved internal metadata.
- Made variable-dependent HTTP authorization complete against the current
  operation's coerced values before downstream execution. Directive variables
  and variable defaults remain part of the same fail-closed decision.
- Added end-to-end coverage proving a variable-backed denied subscription
  opens no upstream connection while the same permitted value succeeds in
  both variable and inline forms. Configuration, protocol v1, public APIs, and
  subgraph resolver responsibilities are unchanged.

## 0.1.0 - 2026-08-07

- Updated the exact optional `agql-auth` pin to 0.14.0 revision
  `413fda3435f060604cd653c11e2cc18a668aace1`, whose validator natively
  normalizes standard `scope` and bounded legacy `scopes` claims. The adapter
  now consumes that verified normalized principal directly and no longer
  performs a second JWT payload decode.
- Added the standalone strict-JSON executable, pre-bind `--check`,
  environment-only schema secrets and listener overrides, production-secure
  defaults, explicit process signal handling, bounded graceful drain, and an
  authenticated HTTP/WebSocket/SIGTERM binary smoke test.
- Stabilized engine-neutral `RouterBuilder`, `PreparedRouter`, `RouterHandle`,
  readiness, status, refresh, metrics snapshot, and caller-supplied graceful
  shutdown surfaces.
- Added JSON/text telemetry policy, opt-in separate Prometheus export,
  authenticated core metrics, graph/request/subgraph/auth/composition and
  WebSocket gauges, and preserved Hive lag/drop instrumentation behind the
  private adapter.
- Added public/downstream deadlines, per-host connection-pool bounds, resource
  budgets, configuration/schema/reconnect/operations guidance, threat model,
  troubleshooting, migration notes, and explicit process-local event limits.
- Added ORM and hand-written descriptor examples plus a bounded hardening
  campaign covering repeated reload, timeout/recovery, JWKS rotation/outage,
  WebSocket churn, lag, and graceful shutdown.
- Added an authenticated, separately bound administrative service for safe
  status, refresh, explicit removal, and identity-bound dynamic registration.
  Dynamic state is process-local and services re-register after restart.
- Added deny-by-default dynamic destination policy with exact host/port/CIDR
  allowlists, bounded all-address DNS checks, private/loopback/link-local
  opt-ins, pinned no-proxy/no-redirect metadata and SDL clients, peer checks,
  response bounds, trusted origins, and router-owned schema credentials.
  Dynamic GraphQL execution destinations require IP-literal hosts to prevent a
  second resolver in the private execution transport from reopening DNS
  rebinding exposure.
- Added bounded public body/header/parser/depth/alias/directive/field limits,
  safe registered/candidate/active/unhealthy/rejected/disabled status, and
  hostile loopback evidence for identity, redirect, metadata-address,
  oversized-response, duplicate, removal, and restart behavior.
- Added conditional SDL/protocol polling, canonical router-input fingerprints,
  bounded retries, serialized candidate admission, and atomic executable
  graph-plus-authorization publication. Unavailable and rejected inputs retain
  the exact last-known-good runtime; unchanged accepted or rejected ETags skip
  composition.
- Added the engine-neutral `RouterHandle` refresh, explicit process-local
  removal, and safe lifecycle status APIs with active, unhealthy, rejected, and
  disabled source states. Cancellation and shutdown cannot publish a partially
  evaluated candidate.
- Added loopback evidence for live HTTP graph replacement, in-flight request
  pinning, failure/recovery, stale refresh ordering, and authenticated
  subscription retirement/reconnect after an atomic graph-and-policy reload.

- Added an authenticated public `graphql-transport-ws` gateway on the configured
  GraphQL path. It validates `connection_init` before acknowledgement,
  authorizes each operation, propagates only the approved bearer credential,
  requires usable token expiry, forbids in-place refresh, and closes at expiry.
- Added bounded WebSocket connections, operations per connection, client
  messages, upstream event buffers, and downstream fan-out. The private bridge
  preserves Hive's upstream WebSocket, lag/drop, graph-pinning, and
  schema-retirement behavior; subscription deduplication remains disabled.
- Added loopback end-to-end coverage for timeout and invalid initialization,
  scope denial without downstream work, filtered and multi-client events,
  connection/operation limits, upstream failure isolation, no replay on
  reconnect, credential propagation, and token-expiry closure.

- Added engine-neutral authentication/principal and scope-matcher contracts,
  plus a bounded remote-JWKS RS256 resource-server provider with issuer,
  audience, key-ID, explicit-clock, expiry/not-before, rotation, cache-staleness,
  and secure loopback-development policy.
- Added standards-compatible space-delimited `scope` parsing. The legacy
  `scopes` array requires an explicit migration mode, malformed claims fail
  closed, and conflicting standard/legacy sets are rejected rather than
  unioned.
- Added optional one-way `auth-agql` adapters for the exact-pinned
  `AccessTokenValidator` and scope matcher without exposing issuer, private-key,
  token issuance, refresh-session, storage, or decryption services.
- Added graph-bound authorization metadata admission and pre-execution root
  policy for authenticated, fixed any/all-scope, and scalar argument-template
  requirements across aliases, fragments, directives, variable defaults, and
  multiple selections. Missing, stale, ambiguous, or incompatible metadata
  prevents readiness; denied operations open no downstream work.
- Propagate only successfully validated original bearer credentials to GraphQL
  destinations while keeping SDL/protocol service credentials separate and
  redacted.
- Added the public static-router library surface: validated fail-closed
  configuration, explicit anonymous-development mode, schema-only credentials,
  bounded startup SDL retrieval, downstream-header allowlisting, complete
  candidate preparation, process-local graph identity, and owned-runtime or
  async serving APIs.
- Added custom-path HTTP GraphQL serving plus liveness and active-graph
  readiness. The public loopback harness covers one- and two-subgraph queries,
  entity resolution, mutation routing, downstream error paths, header policy,
  invalid startup, and coherent concurrent graph selection.
- Added the private Slice 0 Federation composition, executable query-planning,
  atomic replacement, last-known-good, and retirement proof.
- Added a maintained, test-owned loopback HTTP proof for entity and mutation
  routing, pre-downstream denial, graph replacement, and in-flight completion.
- Added a maintained `graphql-transport-ws` loopback proof for upstream
  subscription events, retirement signalling and completion, stale connection
  rejection, and replacement-graph reconnect.
- Declared and verified Rust 1.90 support for the pinned runtime closure.
- Updated compatible vulnerable transitive dependencies in the workspace
  lockfile; unresolved upstream-constrained findings remain documented in
  ADR-0008 with configuration-level exposure mitigations.
- Accepted the private Hive boundary while reserving durable storage for a
  higher-level `graphql-orm-storage` integration and private-key/token issuance
  for an external identity service.
