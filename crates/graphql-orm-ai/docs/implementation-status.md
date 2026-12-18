---
title: "Implementation Status"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-11-10
review_by: 2027-02-01
supersedes: []
---

# Implementation Status

This crate's current version is in its
[`Cargo.toml`](../Cargo.toml), like every workspace package's. Released
versions and their locked dependencies are recorded in the release manifest;
see the [release process](../../../docs/operations/release/process.md).
The AI schema module remains at `0.95.0`. The workspace lockfile records
the resolved external authentication dependency.

Completed stateless local-provider turns can carry a proof-bearing contained
native-item refusal after authoritative usage settlement. Those runs close as
retryable `Failed/provider_native_item_rejected`; every ambiguous provider
turn retains the recovery-required boundary.

The active work order, dependencies, and exit gates are maintained in the
[AI production-readiness plan](../../../docs/plans/active/ai-production-readiness/README.md).
This page is the concise crate-local capability boundary; detailed design and
verification evidence belongs in the focused guides.

## Current capability boundary

- SQLite is the default implementation profile. Disposable PostgreSQL and
  SQL Server tests cover [policy-safe reads](policy-safe-projections.md) of
  sessions, runs, messages, attachments and owner-only approval lifecycles.
  Opt-in `Changed` delivery rechecks current principals and propagates child
  changes to readable parents. Approval summaries require an explicit approval
  read policy. Deployment
  acceptance remains with the host.
- The crate supplies bounded provider adapters, protected persistence,
  budgets, egress, current-principal rehydration, fencing, session lifecycle,
  and the implemented OpenAI background-reconciliation path.
- Native OpenAI supports host-selected bounded visible reasoning summaries and
  exact-model closed reasoning-effort profiles, plus explicit
  public/allowed/blocked hosted web search. Provider-retained calls
  may offer search beside exact registered application tools; stateless mixed
  built-in/application-tool replay remains closed. Completed web searches have
  distinct cumulative rule ceilings, pricing/usage settlement, protected
  lifecycle activity, and validated provider citation provenance.
- The optional Codex app-server adapter retains one strictly allowlisted
  process per exact claimed run and may resume one exact protected provider
  thread. It is globally and per-owner bounded, cancellation-aware, and
  kill-on-drop. Experimental native dynamic tools require an immutable closed
  dynamic-tools-only launch profile, a direct-tool model declaration, and a
  process-factory profile attestation; every exact call
  rechecks current rules and uses the ordinary registered GraphQL tool,
  disclosure, egress, budget, and resolver authorization path. Native web
  search is separately default-off and requires exact request capability,
  egress, domain policy, and call ceilings; its opaque result envelope is
  bounded while only validated structured metadata crosses the host boundary.
  Generic protocol bridging, shell, files, MCP, and browser remain closed.
  Initialization uses one library-owned notification opt-out profile, while
  response-authoritative deletion, empty reasoning lifecycle, and retained
  cumulative-usage replay are admitted only through typed content-free
  controls that cannot become model output or current-run usage. Retained
  resume readiness requires its correlated response and matching started
  notification in either order, or the reviewed content-free usage-snapshot
  fallback. A fresh process actor adopts the exact retained web-search policy
  while encoding `thread/resume`; an actor with existing retained state still
  requires exact policy equality. Content-discarded, flood-bounded generic
  warnings may interleave only within that exact resume window or a correlated
  turn and never become readiness evidence. A typed failure proven before business
  `turn/start` releases its reservation, fences cleanup, and remains safely
  retryable; later failures retain uncertain-effect recovery. Retained
  developer instructions are compile-time static, registration-fingerprinted,
  and distinct from request input. Reasoning effort is a separately typed,
  model-profile-validated turn field frozen into each retained-session
  fingerprint; it grants no reasoning disclosure or execution authority.
  Provider definitions are projected from the
  exact registered manifest, with canonical JSON Schema validation retained at
  every dynamic-call boundary.
- The provider-neutral durable session service protects opaque retained-thread
  cursors under exact owner/scope/run/descriptor/transcript fencing and an
  exact deletion/absence lifecycle. An absence-proven deleted generation may
  be replaced once through a crate-issued short-lived rebind authorization.
  An incompatible active descriptor/transcript is atomically fenced into
  cleanup before dispatch, and a recovery-required run is re-authored only
  when committed output/reservation rows prove no provider dispatch occurred;
  exact cleanup may use a fresh initialized provider process without resuming
  the retained thread. Cleanup/backoff and restore quarantine remain
  unavailable. Cursor state is separate from warm processes,
  private from GraphQL, backup-redacted, and readiness-blocking on portable
  restore until drained. Provider failures may additionally emit only a closed
  content-free operational category without changing conservative run
  semantics.
- Retained human-approval waits atomically release the source lease with a
  protected parked checkpoint and nonterminal attempt outcome. Exact
  confirmation is crash-repairable, and only a confirmed graph can create the
  fresh attempt used for one-shot consumption and provider reclaim.
- Current rule evidence supports both generated-ORM managed hierarchies and
  immutable deployment-only ceilings with no artificial per-resource policy
  rows. Both paths share exact-principal rehydration and canonical
  fingerprinting; neither path grants ordinary application authority.
- Application tools require an explicit catalog, static disclosure contract,
  current host policy, and ordinary resolver authorization. Read-only and the
  bounded sequential supervised path are implemented. Explicit classified
  native turns can mix reads, current-policy automatic writes and exact
  one-shot approvals under a trusted retained session. Pending approval is a
  non-executable preparation until provider usage settles; distinct ordered
  source/outcome proofs prevent callback or effect replay. Parallel and
  stateless consequential execution remain closed.
- Finished schemas and semantic metadata now produce canonical deterministic
  compact capability indexes. A fingerprinted index set combines multiple
  owning subgraphs without erasing their target/schema identities or allowing
  cross-index substitution. Providers receive an exact small eager set,
  client/native deferred definitions, or a frozen three-tool broker according
  to declared capability and exact byte/count limits. Discovery and loaded
  bindings recheck current principal/policy and grant no resolver authority.
- Generated provider schemas use finite public selection paths rather than
  recursively expanded relationship maps. The exact compiler still enforces
  typed arguments, depth/cardinality, complete result-record and result-byte
  budgets and returns durable correctable safe failures.
- Provider inference authorization is sized after opaque continuation and
  strict-schema projection. Definitely local adapter rejections release budget;
  possible transmission remains uncertain. Native OpenAI strict projection is
  reversible and native tool search is exact-model opt-in.
- Read-only provider plans may expose exact static descriptors and generated
  query capabilities together. Catalogue kind is server-derived, each kind
  retains its own exact policy, and retained/stateless continuations consume
  only the crate-owned opaque continuation proof.
- Private remote GraphQL delegation preserves that same server-derived
  static/generated identity through authority issuance. Generated reads bind
  the exact target, finished schema, semantic catalogue/root and registered
  capability; dynamic operation-name conventions grant nothing.
  Query-only remains the adapter default; exact registered mutations require
  explicit opt-in and current runtime/resolver authority. Optional opaque
  execution provenance and the validated-request issuer hook support host
  delegation without reading private runtime tables.
- Owning subgraphs can compile the same canonical generated/custom GraphQL
  tool manifests through `graphql-orm-ai-tool-profiles` without selecting an
  AI persistence backend. The runtime consumes those exact wire values and
  fingerprints without transformation.
- Application-tool lifecycle streams include protected, metadata-only start
  and completion events. Browser result previews are independently
  fingerprinted, opt-in, owner-authorized, current-policy checked, bounded,
  protected at rest, and subject to a mandatory host row/field projection;
  they never expose the raw stored result by default.
- The read-only coordinator also accepts an exact initial tool-free chat plan.
  It retains current rule/provider/egress/budget/output checks but has no
  application or built-in tool exposure, tool-result route, tool checkpoint,
  or continuation authority.
- Session titles support owner-authorized idempotent GraphQL rename and a
  private durable first-message work queue. The host owns provider selection;
  the library owns current-principal disclosure checks, lease fencing,
  protected events, and the conditional commit that preserves manual and
  pre-upgrade titles.
- `aiConversationBootstrap` supplies one owner/current-policy bounded snapshot
  of latest messages, watermark, active/recent runs, tool calls, provider
  activity and retention reset state for replay-then-live browser recovery.
- Provider-persistent file upload, indexing, and file search remain closed.
  This does not include provider-hosted public web search. Inline
  attachment input and exact deletion of known provider artifacts are separate
  implemented seams.
- The first applied-restore prerequisite is implemented: bounded generated-ORM
  collection derives conservative run classifications plus approval and
  egress-consent revalidation candidates. With host-attested deployment
  ceilings supplied, it also completes budget-policy and immutable
  pricing-catalog integrity,
  including exact creation-audit linkage. With host-attested attachment
  bounds, it also completes the stable attachment/artifact lifecycle,
  ownership, parent, and safe unique object-reference metadata graph. Verified
  manifest plus restored-target object-byte integrity remains a separate fatal
  incomplete audit. The recovery epoch ledger, store-bound runtime-start
  proof, and restore closure applier are implemented: a restored store stays
  closed, closure expires restored approvals and moves unfinished runs to
  `RecoveryRequired`, and an explicit operator acknowledgement reopens it.
  The complete validator and the remaining audits stay closed.
- Applied backup/restore, durable tool-policy management, generic privileged
  uncertain-effect recovery, and production MSSQL writes remain closed.

## Read next

- [Backend and capability acceptance matrix](backend-capability-matrix.md)
  defines support claims and required host evidence.
- [Recovery, retention, backup, and restore](recovery-and-restore.md) defines
  the readiness-closed restore boundary.
- [Development and verification](development.md) and
  [release process](release-process.md) define the required checks.
- The detailed historical record is preserved in the
  [2026 implementation ledger](../../../docs/archive/2026/graphql-orm-ai-implementation-ledger.md).
