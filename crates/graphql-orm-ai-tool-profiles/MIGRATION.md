---
title: "graphql-orm-ai-tool-profiles migration guide"
kind: reference
status: active
owner: graphql-orm-ai-maintainers
last_reviewed: 2026-12-13
review_by: 2027-06-06
supersedes: []
---

# Migration Guide

## 0.54.0: retryable authority-unavailable errors (#1631)

**No action.** Additive variants on the `#[non_exhaustive]` enums:

- `ToolExecutionError::AuthorityUnavailable`: the authority needed to execute
  the request could not be confirmed (no answer, timeout, 5xx). Nothing was
  refused and nothing ran; the caller may retry with fresh authority. Return it
  from request-context construction or authority issuance, before transport.
  Keep `ToolExecutionError::Authorization` for a completed refusal.
- `AiError::ToolAuthorityUnavailable` (`AI_TOOL_AUTHORITY_UNAVAILABLE`,
  classification `tool_authority_unavailable`): the retryable runtime error
  for that outage. It is never `AI_FORBIDDEN` and does not by itself attest
  that no effect occurred.

Hosts that mapped "no answer" to `ToolExecutionError::RequestContext` as a
workaround may switch to `AuthorityUnavailable`. Exhaustive matches are not
possible on these enums, so existing code compiles unchanged.

## 0.53.1: inherit workspace dependencies (#1539)

**No action.** Moves repeated inline manifest dependencies to
`{ workspace = true }` with identical resolved dependencies, features, and
packaged manifest requirements. No API, manifest format, or runtime behavior
changes.

## 0.53.0: sync main 0.52.0 into the breaking release

**No action** beyond the sections below. 0.53.0 combines the breaking-release
changes (`0.35.0`–`0.49.0`) with main's
[0.50.0 plan-schema and index-cache sharing](#0500-plan-schema-sharing-lock-free-variable-schema-compilation-and-index-cache-sharing),
[0.51.0 direct subscription capability compilation](#0510-subscription-capability-compilation-and-argument-schema-invariant-docs),
and [0.52.0 internal `query_plans` decomposition](#0520-internal-query_plans-module-decomposition-and-black-box-test-extraction).

## 0.52.0 internal query_plans module decomposition and black-box test extraction

**No action.** Public Rust APIs, re-exports, error variants, compiled JSON
schemas, capability fingerprints, index fingerprints, and validation behavior
are unchanged.

- Internal `src/query_plans.rs` has been decomposed into focused private
  submodules under `src/query_plans/` re-exported identically from the crate
  root.
- Black-box public-API query-plan tests have been moved out of `src/` into a
  grouped integration test binary under `tests/query_plans/` while keeping
  white-box unit tests in `src/query_plans/tests.rs`.

No schema or data migration is needed.

## 0.51.0 subscription capability compilation and argument schema invariant docs

**No action.** Public Rust APIs, compiled JSON schemas, capability
fingerprints, index fingerprints, and validation behavior are unchanged.

- Replayable subscription compilation now constructs only the subscription
  verbose and compact plan schemas once instead of compiling and discarding
  intermediate query-mode schemas first.
- `argument_schema()` documents the immutable-input deterministic rebuild
  invariant for lazily materialized query and mutation verbose schemas.

No schema or data migration is needed.

## 0.50.0 plan-schema sharing, lock-free variable-schema compilation, and index cache sharing

**No action.** Versions `0.35.0`–`0.49.0` are reserved on `next/breaking`.
Public Rust APIs, compiled JSON schemas, capability fingerprints, index
fingerprints, and search rankings are unchanged.

- Internal `PlanSchema` storage now shares `Arc<serde_json::Value>` across
  capability clones, and query/mutation capabilities retain verbose
  `argument_schema` trees lazily after compile-time validation and
  fingerprinting.
- `variable_schema` now releases its internal mutex before schema construction
  and `jsonschema::validator_for` compilation and evicts least-recently-used
  entries once the 128-entry cache is full.
- `AiCapabilityIndex` shares pre-initialization `OnceLock` caches via
  `Arc<OnceLock<_>>`, drops duplicated entry storage in the per-root search
  index, and counts JSON bytes with a non-allocating `io::Write` sink.

No schema or data migration is needed.

## Breaking release (unreleased)

### Private `AiDisclosureSchema` fields and validated constructors (#1063)

**Action needed** in tool profiles 0.49.0 for callers that construct
`AiDisclosureSchema` with a struct literal or read/mutate its fields directly.
No database migration is needed.

- `AiDisclosureSchema`'s fields (`version`, `root`, `fingerprint`) are now
  private so every instance guarantees its non-empty version, recursive shape
  invariants, and canonical SHA-256 fingerprint binding.
- Construct instances with `AiDisclosureSchema::new(version, root)` (which
  validates and computes the fingerprint) or
  `AiDisclosureSchema::from_verified_parts(version, root, expected_fingerprint)`
  (which validates and checks a pinned fingerprint). `Deserialize` uses the same
  validation path.
- Read fields through the immutable accessors `version()`, `root()`, and
  `fingerprint()`.

Before

```rust
let schema = AiDisclosureSchema {
    version: "records-v1".to_owned(),
    root,
    fingerprint: expected_fingerprint,
};
let fp = schema.fingerprint.clone();
let shape = &schema.root;
```

After

```rust
let schema = AiDisclosureSchema::from_verified_parts(
    "records-v1",
    root,
    &expected_fingerprint,
)?;
let fp = schema.fingerprint().to_owned();
let shape = schema.root();
```

### Uniform Changed predicate ceiling refusal (#1043)

**Action needed** in tool profiles 0.48.0 for callers that match
`AiError::EgressDenied` from
`AiGraphqlSubscriptionCapability::check_changed_where_ceiling`. No database
migration is needed.

- `check_changed_where_ceiling` now prevalidates the JSON plan, clamps `Secret`
  to `Restricted`, and checks Changed predicate fields against the exact
  predicate set visible under `broker_projection`, returning
  `AiError::InvalidInput` with the same schema-mismatch message and validation
  path for hidden and unknown predicate fields (`"compact subscription plan
  does not match the capability schema"` for compact plans, or `"subscription
  plan does not match the capability schema"` for legacy plans).
- `AiGraphqlSubscriptionCapability::compile_compact_with_changed_where_ceiling`
  runs structural prevalidation once, checks the ceiling-projected predicate
  set, and compiles the compact plan without re-running prevalidation.
- `AiGraphqlSubscriptionCapability::broker_projection` also clamps `Secret` to
  `Restricted`.

### Validate AI tools against finished SDL (#912)

**Action needed** in tool profiles 0.46.0. Manifest decoding and registration
require the owning schema, persisted capability indexes must be recompiled for
index format version 4, and GraphQL tool documents must stay within the
128-level pre-parse delimiter nesting limit. No database migration is needed.

Before

```rust
let manifest = AiGraphqlToolManifest::from_extension_payload(payload)?;
manifest.register_into(&mut tools, operation_catalog, operation_policy)?;
```

After

```rust
let manifest = AiGraphqlToolManifest::from_extension_payload(payload, finished_sdl)?;
manifest.register_into(finished_sdl, &mut tools, operation_catalog, operation_policy)?;
```

Source the exact finished SDL from the mounted owning schema, or verify its
fingerprint against an independently provisioned active owner and target pin.
Never load the SDL and manifest together from the same unverified bundle.
Matching hashes establish consistency with the supplied bytes. The deployment
establishes that those bytes describe the active schema.

`register_into_with_finished_schema` accepts the same arguments as before.
Federated hosts continue to pass active subgraph SDL to
`AiGraphqlToolManifestSet::aggregate` before registering the set.

Standalone GraphQL tools can still select interface fields and use fragments
on interfaces or unions when another operation declares transient inputs.
Registration checks the fields and fragments the tool uses. A variable that
can carry a marked input-object member is refused, including through lists and
non-null wrappers. Typed capabilities also refuse marked relationship
arguments and reachable input-object members. Before invoking the recursive
GraphQL parser, document checks enforce an iterative syntactic delimiter
nesting limit of `AI_GRAPHQL_TOOL_DOCUMENT_MAXIMUM_NESTING_DEPTH` (128,
counting `[`, `{`, and `(` outside strings, block strings, and comments;
exposed as `validate_graphql_document_nesting_depth`), returning a validation
error on deeply nested inline list, object, or argument structures. After
parsing, selection, named-fragment, and inline input walks are iterative and
preserve first-error-wins ordering, so long acyclic fragment chains are checked
instead of overflowing the stack. The nesting limit is sized for a thread stack
of at least 1 MiB in debug builds.

`AI_CAPABILITY_INDEX_VERSION` is bumped to `4` (updating index serialization
and fingerprints). `AiCapabilityIndex::compile` refuses a query, mutation, or
subscription catalogue whose capabilities name a different logical target than
the index, and deserialization plus `AiCapabilityIndexSet::compile` refuse
pre-version-4 persisted indexes with a recompile error. Recompile persisted
capability indexes against the target each catalogue was compiled for.

Implementations of `AiGraphqlToolManifestCatalog` now receive a borrowed
`AiValidatedGraphqlToolManifestEntry`. Use `validated.entry()` to read the
descriptor and disclosure schema.

```rust
// Before
fn register_generated_manifest_entry(
    &mut self,
    descriptor: AiToolDescriptor,
    disclosure: AiDisclosureSchema,
    operations: &GraphqlOperationCatalog,
    policy: &dyn AiGeneratedGraphqlOperationPolicy,
) -> Result<(), AiError>;
fn register_custom_manifest_entry(
    &mut self,
    descriptor: AiToolDescriptor,
    disclosure: AiDisclosureSchema,
) -> Result<(), AiError>;
fn register_aggregated_manifest_entry(
    &mut self,
    descriptor: AiToolDescriptor,
    disclosure: AiDisclosureSchema,
) -> Result<(), AiError>;

// After
fn register_generated_manifest_entry(
    &mut self,
    validated: AiValidatedGraphqlToolManifestEntry<'_>,
    operations: &GraphqlOperationCatalog,
    policy: &dyn AiGeneratedGraphqlOperationPolicy,
) -> Result<(), AiError>;
fn register_custom_manifest_entry(
    &mut self,
    validated: AiValidatedGraphqlToolManifestEntry<'_>,
) -> Result<(), AiError>;
fn register_aggregated_manifest_entry(
    &mut self,
    validated: AiValidatedGraphqlToolManifestEntry<'_>,
) -> Result<(), AiError>;
```

### 0.45.0 Changed predicate projection

**Action needed** for catalogues compiled from subgraphs with opted-in
Changed predicates. Regenerate the catalogue and pins as described in the
[workspace migration](../../MIGRATION.md#refresh-changed-subscription-schema-pins-1004).
Use `with_unguarded_changed_entities` to attest which entities have
unconditional Changed read access on the target. Raw SDL is insufficient
to establish that access. The compiler still excludes declared guarded
fields and roots and classifies the wait using selected and predicate
fields. Set `changed_where_target_maximum_items` to the target's effective
database limit to offer `in`. Update explicit
`AiGraphqlSubscriptionCapabilityLimits` literals to include this field
or use `..Default::default()`. No data migration is needed.

### 0.45.0 shared capability entry metadata

**Action needed** for hosts that build or edit `AiCapabilityIndexEntry`.
Convert the scalar and relationship vectors and aggregate value with
`.into()`. Read slices through `.as_ref()` or `.iter()`. Use
`Arc::make_mut` for copy-on-write edits, and build a new slice for
length-changing edits. Serialized entries and fingerprints remain
compatible. No data migration is needed.
[Construction and mutation examples](../graphql-orm-ai/MIGRATION.md#share-ai-capability-entry-metadata-551)

### 0.44.0 pinned query resolver catalogues

Pinned discovery and both plan formats omit relationships without selectable
leaves. Rebuild the index together with its executable catalogue.

**Action needed** for opt-in targets. Compile with
`AiGraphqlQueryCapabilityCatalog::compile_with_resolver_catalog` and
build the query-only index from that catalogue. Supply the v1 export and
its independently provisioned pin. Changing the export requires rediscovery
of held capabilities. No data migration is needed.

## 0.42.0 capability catalogue startup

**No action.** Catalogue compilation encodes each schema once for both
fingerprints. Existing execution and contract fingerprints remain compatible.
Schema validation, exclusion diagnostics, and byte limits continue to apply.
No data migration is needed.

## 0.41.0 post-policy discovery ranking

**No action.** Discovery reranks admitted roots using the same fixed weights
and complete ordering, including input order for repeated matches with equal
scores. Serialized indexes and fingerprints are compatible. No data migration
is needed.

## 0.40.0 capability discovery ranking

**No action.** Index searches compute the same fixed scores and select the
same candidates. The broker receives the complete ordered match list for
current policy, including grouped roots. Serialized indexes and fingerprints
are compatible. No data migration is needed.

## 0.39.0 discovery ranking

**No action.** Discovery uses dense scores for broad posting lists. Fixed
weights and capability ID tie-breaking still apply. Host policy decides which
grouped roots may be disclosed. No data migration is needed.

## 0.38.0 capability plan compilation

**No action.** Plan compilation reuses the semantic catalogue validated at
catalogue construction. The compiler still validates each supplied plan and
binds the exact GraphQL document. Broker signatures retain the same bytes.
No fingerprint, schema, or data migration is needed.

## 0.37.0 grouped-root iteration

**No action.** Hosts can use `AiCapabilityRankedMatch::iter_grouped_roots`
to visit grouped root matches in operation order without collecting them.
`operations()` still returns the collected matches. Apply current host
policy before using the matches for disclosure. No data migration is needed.

## 0.36.0 brokered subscription indexes

**No action** unless you serve brokered subscriptions. A fixed broker admits
a generated subscription only from an index built in process with a typed
subscription catalogue compiled against the finished SDL
(`AiCapabilityIndex::subscriptions_checked_against_finished_schema`), so it
can rely on the compiler's `@transientInput` refusal. A deserialized index
offers no subscription through the broker. The new subscription signature
and observation accessors are additive and preserve fingerprints and schemas.

For opted-in Changed roots, see the [typed predicate projection in this batch](#0450-changed-predicate-projection).
Rebuild affected capability indexes. No data migration is needed.

## 0.35.0 brokered mutation indexes

**Action needed** for hosts serving brokered mutations from a serialized
index. Build the index in process with a typed mutation catalogue compiled
against the finished SDL. This lets the broker rely on the mutation
compiler's `@transientInput` refusal. No database migration is needed.

## 0.34.0 capability contract fingerprints

**Action needed** if you construct `AiCapabilityIndexEntry` or
`AiCapabilityOperationMember` with a struct literal: set the new
`contract_fingerprint` field, from the capability's `contract_fingerprint()`
or, for a reviewed static tool, its descriptor fingerprint. Serialized
entries without the field no longer deserialize.

Index, index-set and entry fingerprints change once, because an entry
fingerprint covers every entry field. Delivery modes that bind the index set
(eager, client-deferred and provider-deferred) rebind once; fixed-broker
sessions do not. Capability, plan, catalogue and semantic fingerprints are
unchanged.

The contract fingerprint identifies what a model was shown of one root and
what its plans compile to: identity, target, semantic operation, plan
schemas, limits, and the resolved output route and projection, injected
root bound, keyset page argument, continuation page-info fields and
relationship-argument depth. Operation assurance is not part of it, because
assurance is enforced at execution. It is not execution authority:
execution still binds the exact capability fingerprint. No schema or data
migration is needed.

## 0.33.0 mutation and subscription signatures

**Action needed** only if you construct `AiCapabilitySearchCandidate` with a
struct literal: set the new `approval` field from the index entry's
`approval`. Deserializing a candidate without it yields `never`, which a
broker treats as not admitted. Candidate JSON returned to the model is
unchanged.

The two signature methods are additive and model-facing only. Plans are
still validated against the unchanged closed schemas, and no fingerprint
changes. No schema or data migration is needed.

## 0.32.0 continuable keyset pages

**No action.** The additions are opt-in. `compile_compact` still compiles
the first page of a keyset root without page info, and the model still
cannot supply the keyset page argument. A page from `compile_compact_page`
has its own document and plan fingerprint, and the same disclosure schema.
Read its resolver response through `take_page_info` before disclosure: the
page info is server state and not part of the disclosure schema. Keep the
cursor server-side. No schema or data migration is needed.

## 0.34.0 disclosure schema and transient input hardening

**Action needed** if a host deserializes hand-edited `AiDisclosureSchema`
values, mutates `AiDisclosureSchema` fields after construction, or compiles
profiles/capabilities against custom GraphQL schemas that apply
`@transientInput` to `INPUT_FIELD_DEFINITION` fields.

- `AiDisclosureSchema` now validates version, shape invariants, and its
  canonical SHA-256 fingerprint on `Deserialize`, via the new
  `AiDisclosureSchema::validate` method, during `AiDisclosureSchema::evaluate`
  (returning the new `AiDisclosureError::InvalidSchema` variant), and during
  profile compilation and manifest validation. Schemas built through
  `AiDisclosureSchema::new` and serialized unchanged remain compatible, and
  fingerprints are unchanged.
- `FinishedSchema` now inspects `@transientInput` on `InputObject` fields in
  addition to field arguments, refusing profile plans, manifest documents, and
  typed capabilities that carry transient input-object fields.

No schema or data migration is needed.

## 0.33.0 workspace lints

**No action.** Workspace lint inheritance applies during repository builds.
No schema or data migration is needed.

## 0.32.0 transient mutation arguments

**No action.** Profile compilation, schema-aware manifest validation and typed
capability compilation now fail with `InvalidConfiguration` when a tool
document, argument plan or AI-classified operation uses an argument that the
finished schema declares `@transientInput`. The ORM adds that directive only
to the transient argument of a generated upsert that opts in (ORM 0.222.0), so
no existing schema has one. Manifests and fingerprints of existing profiles
are unchanged.

`AiGraphqlToolManifest::register_into` does not receive the finished SDL. If
you register a manifest that this process did not compile from the same SDL,
validate it first with `validate_against_finished_schema`, or call the new
`register_into_with_finished_schema`. Manifest validation now also refuses a
tool document that contains a fragment spread; compiled documents never do.

## 0.31.0 provider endpoint path error

**No action.** The shared, non-exhaustive `AiError` adds
`InvalidProviderEndpointPath` for adapter path validation on provider profile
saves. The non-exhaustive `AiProviderEndpointPathError` also includes
`MalformedEndpoint` for reports on missing or malformed stored URLs.
No schema or data migration is needed.

## 0.30.0 capability catalogue compilation

**No action.** Capability fingerprints, plan schemas, catalogue contents and
broker describe output are unchanged. Existing bindings and stored indexes
remain valid. No schema or data migration is needed.

## 0.29.0 generated keyset page limits

**No action.** The planner now validates the server-injected `limit` on the
generated keyset root's own `KeysetPageInput!` argument. The model still
requests a bound through `maximumItems`, and the resolver applies the schema's
maximum page limit. Plans continue to omit `after` and `includeTotalCount`,
so reads start at the beginning and use the GraphQL default of `false` for
counting. Handwritten inputs still require explicit host disclosure.

Keyset, offset, and other capability fingerprints are unchanged. No schema or
data migration is needed.

## 0.28.0 index-set and signature reuse

**No action.** Index and index-set fingerprints, search results, capability
signatures and shared-type renderings are unchanged, and no schema or data
migration is needed. A host that already caches its `AiCapabilityIndexSet`
sees no difference. A host that compiles a set per call from the same index
now gets it in constant time. A set formed from a freshly deserialized index
still validates and measures that index once.

Index-set admission now refuses a deserialized index that breaks its own
limits or stores an entry under a key other than the entry's ID.
`AiCapabilityIndex::compile` never produces such an index, so a compiled
index, or one serialized and deserialized unchanged, is still admitted. If
set compilation now fails for an index your deployment deserializes, the
stored index was altered after compilation: recompile it from the finished
schema and catalogues.

## 0.27.1 subscription validator reuse

**No action.** Existing subscription plans and capability bindings remain
compatible. No schema or data migration is needed.

## 0.26.1 to 0.27.0: breaking release

AI tool profiles 0.26.1 to 0.27.0. **Action needed.** Part of the single
breaking release; upgrade together with operation catalogue 0.10.0,
ORM/macros 0.187.0 and AI 0.151.0. Host steps for the whole workspace are in
the root [migration guide](../../MIGRATION.md#01860-to-01870-breaking-release). No
SDL or data migration.

- **Operation fingerprint algorithm v2. Action needed.** Generated-operation
  fingerprints no longer include the Rust module path, so every operation and
  catalogue fingerprint changes once. Regenerate tool manifests and operation
  contracts from the upgraded catalogue; ones bound under
  `graphql-orm-sha256-len-v1` are refused as stale. No Rust API change.
- **Index fingerprints change once.** `AI_CAPABILITY_INDEX_VERSION` is 3 and
  the generated query roots of each entity become one `GeneratedEntity`
  entry, so every index and index-set fingerprint that holds generated
  queries changes. Recompile indexes; do not compare them with stored
  version 2 fingerprints. The index version does not change generated
  query capability fingerprints again; they change once with the operation
  fingerprint algorithm above.
- **Code.** Handle `AiCapabilityKind::GeneratedEntity` and
  `AiCapabilityOperationShape::Entity` in exhaustive matches. Struct literals
  of `AiCapabilityIndexEntry` and `AiCapabilitySearchCandidate` need
  `operations` (empty for every kind but an entity).
- **Lookups.** `entries()` no longer lists the roots an entity groups. Look a
  root up with `entry(root_id)`, which still resolves it, or with
  `operation_entry(entity_id, operation_name)`. Code that searched with
  `kind: Some(GeneratedQuery)` to find entity roots should search for
  `GeneratedEntity`, or use `ranked_operation_matches` for one match per root.
- **Search.** Ranking order for standalone entries is unchanged. Entity
  entries score as one entry, including their roots' operation names and
  descriptions. **No action.**
- **Signatures.** `AiCapabilitySignature` and
  `AiSharedTypePlanSchema::compile_named` are additions. **No action.**
- **Runtime live keys. No action.** Runtime collections with live
  subscriptions and a node identity compile under both ORM identity modes:
  the default `RuntimeInt64` strings and the opt-in
  `with_legacy_int_identities()`. Capability sets and fingerprints are
  unchanged for schemas that already compiled.

## 0.26.0 to 0.26.1: install documentation

**No action.** The README now shows how to select a reviewed Git revision.
No data migration is needed.

## 0.25.0 to 0.26.0

**No action**. Reusing compiled validators requires no host configuration or
data migration. Published schemas and fingerprints are unchanged.

## 0.25.0

**Action needed:** build with Rust 1.97.1 or newer. No data migration is needed.

## 0.23.0 to 0.24.0: capability scale

No SDL or data migration is needed. Capability, catalogue and index
fingerprints are unchanged for inputs that compiled before.

- **Excluded capabilities. No action**, but read the new diagnostic. A root
  whose compact schema exceeds the 1 MiB provider contract no longer fails
  catalogue compilation. It is left out, and `excluded_capabilities()` on the
  query, mutation and subscription catalogues lists it. A host that relied on
  the compile error to detect an oversized root should check that list
  instead. Only a catalogue that used to fail is affected.
- **Strict query roots. No action.** The default is unchanged: every
  exportable public Query root is offered. To opt in, build the options with
  `with_strict_query_roots([...])`. The strict catalogue has a different
  fingerprint from the open one because it holds fewer capabilities; each
  admitted capability keeps its own fingerprint.
- **Search terms. No action.** `AiCapabilityIndex` serializes exactly as
  before. Ranking is unchanged.
- **Shared type dictionary. No action.** Root annotations (description, title,
  examples and default) now round-trip without loss. `compact_argument_schema` is
  unchanged; `shared_type_plan_schema` is an additional rendering.

`AiGraphqlQueryCapabilityOptions` gains a private field. Code that builds it
through `new`, `default` or deserialization is unaffected.

## 0.22.0 to 0.23.0: explicit handwritten input disclosure

Generated aggregate roots accept their canonical `groupLimit` or `group_limit`
spelling for the server-owned bound. Plans supply `maximumItems`; the host
injects that value into the bound argument. The model cannot supply the bound.
No SDL or data migration is needed.


Generated input compilation requires producer metadata from ORM/macros 0.149.0
and catalogue 0.8.0. Undisclosed generated members remain closed even when a
host declares custom inputs. Query, mutation and subscription catalogues expose
host-only `diagnostics()` for capabilities omitted because a generated member
requires a host-supplied value. Other capabilities compile normally. Do not log
or send diagnostics to models. Generated input shape mismatches return a host
configuration error naming the input and member; rebuild matching producer
metadata instead of declaring hidden members. The host-only member sidecar is
not serialized; reattach producer metadata after public catalogue round trips.


No data migration is needed. Rebuild capability catalogues and refresh any
retained capability bindings whose provider argument schema changes.

Handwritten input objects disclose nothing unless declared. Canonical generated
entity inputs include key, create, update, where/filter, order, keyset order,
runtime order, aggregate metric and link inputs. Service inputs include search
and subscription filters. These inputs and their filter, operand and page
helpers require generated reach and canonical identity and type contracts.
Other inputs are handwritten everywhere, including custom roots, generated roots
and relationship arguments, and their fields need declarations.

An input with a generated kind's name (for example `Create{Entity}Input` or
`{Entity}AggregateMetricInput`) counts as generated only when it has that kind's
canonical member shape and a generated root of that entity, or a relationship
argument targeting it, reaches it. For an aggregate metric input, `operator` must
be the aggregate-operator enum and `field` the entity's `{Entity}AggregateField`
enum; for the other kinds, every member the generated rules admit must have the
generated type. Any other input with such a name, including a host-written one
used by a custom root or by a root built with
`GraphqlSemanticOperationDescriptor::generated`, is handwritten and needs
declarations like any other. A canonical aggregate metric input applies the
generated field and operator rules on every root that uses it.

The ORM's fixed generated inputs need no declarations when a generated root
reaches them with their exact generated shape: the search input (`SearchInput`
and the runtime `RuntimeSearchInput`), the change-subscription filter (only
`actions` is offered) and the runtime link inputs (`{Entity}LinksInput` offers
only exportable relations; each `{Entity}{Relation}LinkChangeInput` offers
`set`, `add` and `remove`). The same shape reached only by a custom root is
handwritten.
Order and keyset inputs use `OrderDirection` with exactly `ASC` and `DESC`.
Search inputs use `SearchMode` or `RuntimeSearchMode`, respectively, with exactly
`PLAIN`, `PHRASE`, `WEB` and `PREFIX`. `SubscriptionFilterInput` uses
`[ChangeAction!]` with exactly `CREATED`, `UPDATED` and `DELETED`.
Canonical names and complete helper member shapes are required. A generated
label asserts a trusted host resolver choice; shape checks cannot establish
how a host resolver interprets otherwise canonical arguments.
Runtime projected outputs retain stored scalar input and ordering contracts;
projected members omitted from semantic metadata remain undisclosed. Link
helpers describe to-many join relations. Logical where controls follow one
configured field case. Ordinary order inputs retain generated relation-count
aliases for readable to-one and to-many relations; these aliases are not offered
to the model.

Declare each field the model may describe and send, or declare a custom
operation to disclose every handwritten input its arguments reach:

```rust
let disclosure = AiCustomInputDisclosure::new()
    .with_exportable_field("LookupInput", "name")?
    .with_declared_operation(GraphqlOperationKind::Mutation, "ImportRecords")?;
let options = AiGraphqlQueryCapabilityOptions::default()
    .with_custom_input_disclosure(disclosure);
let queries = AiGraphqlQueryCapabilityCatalog::compile_with_options(
    subgraph, target.clone(), &sdl, &semantics, limits, options.clone(),
)?;
let mutations = AiGraphqlMutationCapabilityCatalog::compile_with_options(
    subgraph, target, &sdl, &semantics, limits, options,
)?;
```

- An input whose name starts with an entity name is no longer filtered by that
  entity's field metadata. Declare its fields explicitly.
- Compilation fails when a required handwritten field is undeclared, when a
  declared coordinate is not a field of a handwritten input, when a declared
  operation is not a custom operation in the catalogue, or when a declared
  operation reaches no handwritten input.
- A declaration is model-facing disclosure only. The resolver must still
  authorize every value it receives.
- `AiGraphqlQueryCapabilityOptions` is no longer `Copy`; clone it to reuse it,
  and call `maximum_relationship_argument_depth` through a reference.
- Serialized options gain an optional `customInputDisclosure` member that is
  omitted when empty, so existing encodings still decode and re-encode
  unchanged.

Aggregate plans must name grouping and metric fields by their exact public
field name, and aggregate field enums offer only values that equal an
exportable field name. Plans that relied on a differently cased or punctuated
spelling must use the exact name.

## 0.21.1 to 0.22.0: complete capability ranking

No data migration is needed and existing calls are unchanged. Code that filters
`AiCapabilityIndexSet::search` results through host policy should rank with
`AiCapabilityIndexSet::ranked_matches`, filter, and then apply its own result
ceiling, so permitted entries below the unfiltered top-k are not lost.

The field-identity disclosure regression tests added in 0.22.0 need no host change.

## 0.21.0 to 0.21.1: exact receiver-purpose admission (opt in)

No data migration is needed. Existing callers and signed operation formats are unchanged.
Hosts adopting admission enable ORM `receiver-admission` (which enables `auth-agql`), register exact reviewed named queries,
issue `graphql_orm_receiver_purpose` with `ReceiverPurposeV1::bind`, and call
`AgqlReceiverRegistry::admit` on bounded raw HTTP JSON before constructing request context.
Use the sealed result to obtain scopes or `into_request`. Old tokens without the claim
are refused on this new path. Supply authoritative parent-session and current scope/tenant
policy adapters. See [receiver admission reference](../../docs/reference/receiver-admission.md).

## 0.20.0 to 0.21.0: retry refusal reasons

Retry refusals retain `AI_CONFLICT` and add `extensions.retryRefusal` (`not_failed`, `uncertain`, `already_answered`, `already_disposed`). Rust callers may match `AiError::RetryRefused(AiRetryRefusalReason)`. No data migration is needed; AI schema module remains `0.76.0`.

## 0.19.0 to 0.20.0: operation catalogue 0.7.0

Adopt profiles 0.20.0 with operation catalogue 0.7.0 from one reviewed
revision. Code that builds `GraphqlEntitySemanticMetadata` with a struct literal
adds `record_version: None`. Profiles, capabilities and fingerprints are
unchanged.

## 0.17.0 to 0.19.0: typed filter authority and semantic input ownership

Hosts already on 0.18.0 apply the same typed-contract migration to 0.19.0.
The earlier explicit GraphQL feature contract remains in effect.

The unpublished 0.17.1 corrections are included in 0.19.0. Adopt operation
catalog 0.6.0 from the same workspace revision. Public field literals must add
`filter_input`; every filterable scalar/enum needs a canonical typed contract,
and unfilterable fields use `None`. Its sorted unique operator meanings must
exactly equal `filter_operators`. Operator names, full operand wrappers and
finite closed auxiliary objects must match the actual producer and SDL, with
no defaults or extra properties. Missing authority cannot be inferred from SDL.

Recompile capability catalogues from the complete finished SDL and canonical
semantics, then replace affected capability/provider definitions and retained
fingerprint bindings. A `NeverExport` relation such as `Customer` no longer
removes the distinct exportable/filterable scalar `CustomerId` from its owning
`WhereInput` or sortable `OrderByInput`.

Entity-owned input properties require an exact exportable non-secret scalar
semantic field and the corresponding filter/order capability. Ordinary ordering
requires `sortable`; generated keyset inputs also retain declared public primary
keys whose ordinary sortable flag is false. Runtime ordering validates its
structural members/operator enums and restricts its field enum to exact public
sortable scalar identities. Unknown or relation-derived properties without
that identity remain unavailable; do not restore them through a host allow-list.
Generated input type names resolve to
exact entity/type shapes, and ambiguous ownership fails closed instead of
choosing a longer entity prefix. Shared page and scalar-filter helper ownership
comes from typed references, so entities named `Page` or `StringFilter` do not
capture those helpers. Entity-prefixed custom input ownership requires a
matching canonical operation argument and entity result/generated identity;
ownership also follows nested input references from operation and relationship
arguments through list/non-null wrappers. Unknown owners or conflicting
shared/custom roles, including transitive conflicts, fail closed. Type traversal
is finite and cycle-safe; ordinary input recursion and depth limits still apply.
Canonical generated Where scalar fields use exact typed operator helpers. These
edges do not propagate entity-record ownership into the helper, including when
the Where input is nested in a custom wrapper. The helper's independent direct
or custom nested uses still require ownership assessment; private, unknown and
nonfilterable Where fields stay absent.
Unrelated custom inputs retain their finished-SDL contract.

Private fields/relations, closed schemas, result disclosure and bounds, and
ordinary resolver/current-principal authorization remain enforced. Public Rust
catalogue types and semantic wire version change (2 to 3); old payloads are
rejected. GraphQL SDL, tool-manifest wire version and stored data are unchanged;
no database or schema migration is required. Do not retain an old capability
fingerprint on a regenerated input schema. Never repair forged/stale payloads.

Canonical static JSON operator operands now retain actual JSON wire values;
RuntimeJson remains JSON text and unknown custom scalars remain strings. No
stringification/coercion occurs. Private fixed ceilings are 65,536 serialized
UTF-8 bytes and 4,096 nodes per scalar (containers/null/scalars count once, keys
do not). JSON depth consumes the remaining root-argument input depth; arrays
and objects both use `maximum_list_items` for width, and keys/strings use UTF-8
`maximum_string_bytes`. Runtime checks before plan/value cloning enforce these
bounds even with a retained/staged provider schema. The finite acyclic local
JSON Schema projects depth/width/character limits; serialized-byte/node/UTF-8
checks remain authoritative at runtime. No new public configuration or data
migration. Real-derived geometry planning/bounds source tests remain UNRUN;
geometry semantics and resolver/SQL authorization are separate gates.

## 0.17.0 to 0.18.0: explicit GraphQL features

Profiles uses base parser/errors and contributes no UUID feature. This feature
change alone does not change profile APIs, capability manifests or fingerprints;
the typed-contract and input-ownership migration above remains required.

This intentional pre-1.0 feature/default break removes incidental upstream
email/UI/tempfile defaults. Follow the
[workspace host opt-in examples](../../MIGRATION.md#0780-to-0790-explicit-graphql-features),
including `UploadValue.content` byte-backed versus file-backed behavior and
the canonical Auth 0.24 full revision when integrating AI. Features remain
additive; do not add a default-on legacy umbrella. No data migration is required.

## 0.16.2 to 0.17.0: operation catalog 0.5.0

Adopt profiles 0.17.0 with operation catalog 0.5.0 from the same workspace
release. Public compile APIs take `GraphqlSemanticCatalog`, whose entities gain
`label_fields`; pass catalogues built with 0.5.0. Capability compilation,
fingerprints and manifests are unchanged, and labels are not used for
capabilities. No data or schema migration is required.

## 0.16.1 to 0.16.2: generated result disclosure

Adopt operation catalog 0.4.2 and profiles 0.16.2 from the same qualified
workspace release. Keep complete generated SDL and semantic metadata; no local
filtering or relaxed export policy is needed. Regenerate capability manifests
and revalidate their exact schema and semantic fingerprints. Secret or entirely
nonexportable results and closed provider relation projections are excluded
structurally. Resolver and provider-egress policies still decide authority.
No data or schema migration is required.

## 0.16.0 to 0.16.1

This compatible patch adds `AiError::classification`, a distinct payload-free
lower-snake-case name per variant. Existing `public_code` values and
`AiError` variants are unchanged. Adopt AI 0.108.0 from the same workspace
release, which records the classification in planner failure codes. No data
migration is required.

## 0.15.0 to 0.16.0

This is a source-breaking pre-1.0 minor release: the public
`AiToolDescriptor` gains the optional `result_media` field. Recompile consumers;
old struct literals must initialize it to `None` or use the existing
constructors. Serialized descriptors without media retain their previous
representation and fingerprints.

Profiles and descriptors gain an optional `AiToolResultMediaPolicy`. Construct
it from validated field bindings, exact selected object paths and finite limits;
use a logical owner resolver ID, never a URL or path. The declaration is included
in the immutable fingerprint and can only tighten result classification. Missing
policy preserves previous serialization/fingerprints. Consumers using public
struct literals must initialize `result_media` or use existing constructors.

Media metadata is descriptive and grants neither execution nor disclosure.
Adopt AI 0.107.0 from the same workspace release for the trusted byte resolver,
current source hooks, atomic budgets and typed provider transport. This package
requires no data migration; the owning AI package does require module 0.72.0.

## 0.14.0 to 0.15.0

Adopt the AI and tool-profile packages from one reviewed workspace release.
Trusted hosts may emit `ToolExecutionError::RejectedBeforeExecution` only after
verifying no admission, dispatch, persisted work or application effect for the
exact invocation, including earlier work under its idempotency key. The
attestation has no deserialization implementation. The request hash is a
correlation check, not authentication of a remote execution owner; HTTP status,
arbitrary GraphQL extensions, resolver text and missing rows are insufficient.

The new error variants are non-exhaustive API additions. Callers that normalize
errors must preserve trusted exact rejection evidence and must not classify an
ordinary `Execution` or `ResultBudgetExceeded` error as no-effect evidence.
There is no data migration, feature/default change or GraphQL SDL change in
this package. The owning AI runtime separately versions its persistence semantics.


## 0.13.1 to 0.14.0

`AiGraphqlToolProfile::automatic_mutation` is an explicit alternative to the
supervised mutation constructor. It accepts an exact server-authored mutation
and bounded disclosure contract with `LowRiskWrite` or `NonIdempotentWrite`
risk, and compiles it as `AutonomousWrite`/`None`. It rejects high-impact,
secret, query and otherwise invalid profiles, including during deserialization
validation. Existing read-only and supervised constructors are unchanged.

Register and enable the exact resulting fingerprint in current runtime policy;
a manifest is discovery metadata and never authorization. Hosts may use AI
`0.102.0` current policy to require exact one-shot approval for selected
arguments. No data, schema or GraphQL SDL migration is required in this package.
Adopt the profiles and AI packages from one reviewed workspace release.

## 0.13.0 to 0.13.1

The validated upper bound for `AiGraphqlQueryCapabilityLimits::maximum_result_records`
is now 100,000. Existing settings and the 100-record default remain unchanged.
Hosts can opt into larger totals for bounded nested collections; per-list,
byte, depth and runtime disclosure limits remain enforced. A changed setting
changes compiled fingerprints and requires refreshing capability bindings.
No data, schema, GraphQL SDL or wire migration is needed.

## 0.12.0 to 0.13.0

The non-exhaustive `AiError` adds `ProviderExecutionLimit`,
`ProviderUsageIncomplete` and `ProviderUsageInvalid`. Their public codes are
`AI_PROVIDER_EXECUTION_LIMIT`, `AI_PROVIDER_USAGE_INCOMPLETE` and
`AI_PROVIDER_USAGE_INVALID`. Treat these as failures after possible dispatch,
not proof of complete accounting or permission to replay. The AI runtime
preserves them in durable recovery outcomes. No data or schema migration is
needed in this package; AI 0.100.0 versions its durable semantics separately.

## 0.11.0 to 0.12.0

Handle the two additional non-exhaustive `AiError` variants with public codes
`AI_SESSION_EXECUTION_UNBOUND` and `AI_SESSION_EXECUTION_UNAVAILABLE`. They
carry no provider payload or credentials. This package has no data or schema
migration; AI `0.99.0` owns the corresponding session persistence migration.

## 0.10.4 to 0.11.0: typed result-budget failures

Adopt `graphql-orm-ai-tool-profiles` 0.11.0 with `graphql-orm-ai` 0.97.0 from
one reviewed full monorepo revision. Host transports should return
`ToolExecutionError::ResultBudgetExceeded` only when a bounded response is
refused because its byte ceiling was exceeded. Deliberately exhaustive
in-crate matches must handle the new non-exhaustive error variants.

The runtime converts that proof, and its own descriptor result-byte overflow,
to `AiError::ResultBudgetExceeded`. The stable public code is
`AI_RESULT_BUDGET_EXCEEDED`. There is no schema, database, data, GraphQL SDL,
manifest, capability, fingerprint, protected-content, credential, backup,
restore, or persistent AI schema-module migration.

## 0.10.3 to 0.10.4: resolver-first semantic discovery ranking

Adopt `graphql-orm-ai-tool-profiles` 0.10.4 from one reviewed full monorepo
revision. No capability-index wire shape or execution contract changes.
Discovery now tokenizes PascalCase public names, ranks public resolver/root
semantics ahead of nested field vocabulary, and uses explicit result shape only
as a semantic tie-breaker. Hosts should retain exact namespace, kind and
entity/operation filters whenever they know those canonical values.

## 0.10.2 to 0.10.3: proof-bearing pre-dispatch provider failure

Adopt `graphql-orm-ai-tool-profiles` 0.10.3 with `graphql-orm-ai` 0.95.12 from
one reviewed full monorepo revision. Deliberately exhaustive internal matches
must handle `AiError::PreTransportProviderFailed` separately from generic
`ProviderFailed`. Only the provider-call executor may return it after the
adapter reports `RejectedBeforeDispatch` and the unstarted budget reservation
is durably released.

The new variant keeps the stable `AI_PROVIDER_FAILED` public code. There is no
schema, database, data, GraphQL SDL, manifest, capability, fingerprint,
protected-content, credential, or persistent AI schema-module migration.

## 0.10.1 to 0.10.2: bounded relationship-argument projection

Adopt `graphql-orm-ai-tool-profiles` 0.10.2 from one reviewed full monorepo
revision. Existing callers of `AiGraphqlQueryCapabilityCatalog::compile` keep
the complete relationship-argument surface. Hosts with a relationship-rich
schema may opt into `compile_with_options` and select the maximum relationship
depth whose typed arguments should enter provider schemas. A depth of zero
keeps deep scalar selection and collection bounds but requires
`relationshipArguments` to remain empty.

The option changes capability and provider-definition fingerprints. Rebuild
retained bindings after changing it. It grants no authority and does not
change GraphQL SDL, the canonical plan compiler, disclosure checks, result
budgets, target policy, or resolver authorization. There is no database, data,
protected-content, backup, restore, or persistent AI schema-module migration.

## 0.10.0 to 0.10.1: provider-sized selection allow-lists

Adopt `graphql-orm-ai-tool-profiles` 0.10.1 from one reviewed full monorepo
revision. Recompile generated capability catalogues and refresh exact
capability/provider-session bindings because the compact JSON Schema and its
derived capability fingerprints change.

The compact plan JSON is unchanged: callers still submit a `selections` array
of exact public scalar paths plus typed relationship arguments and bounds. The
schema now represents those paths as one closed string enum instead of a
separate described `const` alternative per path. Public descriptions remain
available through the canonical capability index, and relationship argument
descriptions remain in the loaded schema.

There is no database, data, GraphQL SDL, protected-content, backup, restore, or
persistent AI schema-module migration. Resolver authorization, target policy,
disclosure validation, and result budgets remain authoritative.

## 0.9.0 to 0.10.0: shape-aware discovery and record-cost metadata

Adopt `graphql-orm-ai-tool-profiles` 0.10.0 with `graphql-orm-ai` 0.94.0 from
one reviewed full monorepo revision. Recompile every capability index and
refresh retained provider-session bindings: the canonical index contract is
now version `2`, and the added result-record cost metadata changes entry,
index, and index-set fingerprints.

Search callers keep the same request type. Explicit
list/details/search/keyset/aggregate language now ranks the matching mechanical
operation shape before entity, namespace, and lexical relevance while keeping
other lexically relevant shapes eligible. Fixed-broker descriptions add
`resultRecordCost` with compiler-owned `maximumRootRecords`,
`maximumTotalRecords`, and `rootBoundRequired` fields.

There is no database, data, GraphQL SDL, protected-content, backup, restore, or
persistent AI schema-module migration. Discovery remains non-authoritative.

## 0.8.0 to 0.9.0: proof-bearing stateless native-item refusal

Adopt `graphql-orm-ai-tool-profiles` 0.9.0 with `graphql-orm-ai` 0.86.0 from
one reviewed full monorepo revision.

`AiError` gains `StatelessNativeItemRejected`. Only the provider-call executor
may return it, after committing authoritative usage for a completed
StatelessReplay turn and proving that no assistant answer, application tool,
hosted tool, citation, cursor, or unknown provider event was admitted. The
provider adapter must separately prove the refused native item was contained.
Every incomplete or ambiguous turn remains `ProviderFailed`.

The new variant deliberately retains the stable `AI_PROVIDER_FAILED` public
code. Update deliberately exhaustive internal matches so it cannot be folded
back into provider uncertainty. There is no schema, database, data, GraphQL
SDL, manifest, capability, fingerprint, protected-content, credential, or AI
schema-module migration from this package change.

## 0.7.0 to 0.8.0: canonical federated capability-index sets

Adopt `graphql-orm-ai-tool-profiles` 0.8.0 and `graphql-orm-ai` 0.85.0 from one
reviewed full monorepo revision. Continue compiling one exact
`AiCapabilityIndex` beside each owning target after its finished SDL and
semantic catalogue are complete. Combine the active indexes with
`AiCapabilityIndexSet::compile` and use its fingerprint for delivery surfaces
and retained provider-session bindings.

Remove consumer-authored combined-index fingerprints and single-target broker
selection. Capability IDs must be globally unique across the active set; a
collision is now a deployment error. Discovery ranks the complete set, while
loading and execution revalidate the exact member index's target, schema,
semantic catalogue and policy fingerprints. Existing single-index sources can
continue through the compatibility adapter. Validate deployment-specific
`AiCapabilityIndexSetLimits` for target count, aggregate entry count, canonical
entry bytes and global search results when the defaults are not appropriate.

No database, data, GraphQL SDL, table, column, index, constraint, backfill,
protected-content, credential or AI schema-module migration is required.

## 0.6.0 to 0.7.0: proof-bearing pre-transport budget denial

Adopt `graphql-orm-ai-tool-profiles` 0.7.0 with `graphql-orm-ai` 0.84.0 from
one reviewed full monorepo revision.

`AiError` gains `PreTransportBudgetDenied`. Only the provider-execution
boundary may return it, and only after proving provider dispatch was never
attempted and any created reservation was durably released. A budget or rule
limit reached during a provider/tool loop remains `BudgetDenied`; it must not
be reclassified as a certain local refusal. Both variants intentionally expose
the same stable public error code, `AI_BUDGET_DENIED`.

The enum was already non-exhaustive. Update any deliberately exhaustive
internal matches. There is no schema, database, data, GraphQL SDL, manifest,
capability, fingerprint, protected-content, credential, or AI schema-module
migration from this package change.

## 0.5.0 to 0.6.0: compact discovery and query-plan wire v3

Adopt `graphql-orm-ai-tool-profiles` 0.6.0 and `graphql-orm-ai` 0.81.0 from one
reviewed full monorepo revision. Rebuild the finished public SDL,
`GraphqlSemanticCatalog`, generated capability catalogues and canonical
`AiCapabilityIndex`. Refresh exact capability/catalogue/index allowlists and
provider registrations: `AI_GRAPHQL_QUERY_CAPABILITY_VERSION` is now `3`, so
generated capability and provider-session fingerprints intentionally change.

Provider-facing callers now submit the compact shape:

```json
{
  "arguments": {"id": "job-123"},
  "selections": ["id", "status", "labour.id", "stock.quantity"],
  "relationshipArguments": {"labour": {}, "stock": {}},
  "relationshipMaximumItems": {"labour": 25, "stock": 25}
}
```

Use `compact_argument_schema()` and `compile_compact`; do not send the legacy
recursive `fields`/`relationships` schema to a model. The compiler temporarily
accepts an already-persisted closed v2 plan as migration input, but v3
definitions never advertise it. Every plan still receives final authoritative
depth, list, total-record and result-byte validation. Correctable compact-plan
flows may use `compile_compact_correctable` and its bounded failure code.

Compile `AiCapabilityIndex` from the exact target/schema/semantic/catalogue
set only after schema composition. Index limits are independent. Public
descriptions now participate in semantic, capability, entry and index
fingerprints, so a documentation-only semantic description change requires
the same rebuild and retained-session rebind as another executable catalogue
change.

No database, data, GraphQL SDL, table, column, index, constraint, backfill,
protected-content, credential or AI schema-module migration is required.

## 0.4.1 to 0.5.0: explicit collection-bound query plans

Adopt `graphql-orm-ai-tool-profiles` 0.5.0 with `graphql-orm` 0.23.0,
`graphql-orm-macros` 0.23.0, and `graphql-orm-operation-catalog` 0.3.0 at the
same reviewed full Git revision. Rebuild the finished SDL, semantic
catalogue, and automatic query capability set.

No database, GraphQL SDL, table, column, constraint, data, or AI
schema-module migration is required. Capability and plan fingerprints change
because the query-capability version is now `2` and server-fixed lists no
longer advertise `maximumItems`. Raise `maximum_result_records` to at least
the product of nested server-fixed ceilings before compiling a capability
that selects those lists together.

## 0.4.0 to 0.4.1: exact generated relationship arguments

Adopt `graphql-orm-ai-tool-profiles` 0.4.1 together with `graphql-orm` and
`graphql-orm-macros` 0.22.1 at the same reviewed full Git revision. Rebuild the
finished public SDL, canonical semantic catalogue and automatic query
capability set. The corrected relationship semantic argument changes semantic
catalogue and derived capability fingerprints deterministically.

No database, GraphQL SDL, manifest-wire, table, column, constraint, data,
backfill, or AI schema-module migration is required. Existing target policy,
fresh-principal, delegation, resolver authorization and disclosure checks are
unchanged. A consumer-authored catalogue normalization is neither needed nor
supported.

## 0.3.0 to 0.4.0: semantic query and bounded subscription capabilities

The automatic capability APIs are additive. Existing explicit profile and
manifest producers retain their wire version and behavior. Hosts may compile
`AiGraphqlQueryCapabilityCatalog` only after their finished SDL and canonical
semantic catalogue are complete; every public Query root must have exactly one
semantic operation and vice versa. Registration still grants no execution
authority.

Provider-facing query-plan schemas are newly derived contracts rather than a
replacement serialization for static manifests. Exact capability and plan
fingerprints must flow together through provider correlation and execution.
Secret and `NeverExport` fields cannot be restored by host policy because they
are absent from the generated schema.

Handwritten scalar and enum roots now require canonical result disclosure
metadata to become automatic capabilities. Unclassified leaves intentionally
remain available to ordinary GraphQL callers but are treated as
`Secret`/`NeverExport` and omitted from AI capabilities. Add paired
`result_classification` and `result_export` method metadata only after review;
an exportable scalar/enum list also needs `result_maximum_items`. Object roots
continue deriving disclosure from selected semantic fields and an optional
root declaration can only tighten that result.

Generated aggregate plans now bind the owning public entity and exact selected
group/metric identities into plan, result-projection, and disclosure
fingerprints. Hosts persisting or allowlisting those fingerprints must refresh
them from the adopted revision. Runtime responses with a different returned
field/operator identity fail closed.

`schema_roots!` callers may replace a handwritten root repeated in `extra_*`
and `semantic_custom_operations` (plus direct result types in
`semantic_types`) with one `described_*_types` entry. Legacy lists remain
supported, but mixing both forms for the same root is rejected at compile
time.

The bounded subscription compiler is also additive and creates no durable
worker by itself. Only `ReplayThenLive` semantic roots are admitted. Consumers
that persist compiled waiters should use the owning runtime package's schema
and migration contract rather than persisting these discovery values directly.

No database, GraphQL SDL, manifest wire, table, column, constraint, backfill,
or row rewrite is required by this package update.

Review explicit profiles whose `maximum_result_records` was set equal to only
one projected list bound. In 0.4.0 it is the checked total across the complete
GraphQL result: the root result plus sibling object/list expansions and nested
fanout. Increase it only to the reviewed complete projection maximum; retain
the individual list bounds. Descriptor and disclosure wire shapes are
unchanged, but a corrected limit changes the normal descriptor fingerprint and
any exact host allowlist must be updated.

## 0.2.0 to 0.3.0: canonical JSON fingerprints

Update every manifest producer and consumer to the same reviewed monorepo
revision. Manifest wire version 2 recursively sorts JSON object keys before
hashing while retaining array order, scalar representation, schema binding,
entry order, and all nested security contracts. Version 1 payloads remain
unsupported rather than being guessed or silently upgraded.

Tool descriptors containing JSON Schema objects may receive new fingerprints.
Hosts with exact tool-fingerprint allowlists must review and replace those
values when they adopt the new manifest. Do not copy a version 1 fingerprint
onto a version 2 descriptor.

No database or GraphQL schema migration, table change, backfill, or row rewrite
is required. This is a wire/fingerprint and host-policy configuration
migration only.
