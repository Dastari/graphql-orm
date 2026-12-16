//! Generated GraphQL resolver-operation metadata.
//!
//! [`GraphqlOperationMetadata`] describes resolver fields emitted by
//! `GraphQLOperations`. [`GraphqlOperationCatalog`] then resolves those
//! declarations against one `schema_roots!` invocation so callers can
//! distinguish generated mutations from mutations actually merged into the
//! public root.
//!
//! Generated catalogs provide discovery and drift-detection metadata. They do
//! not authorize execution, classify results, or replace resolver, row-policy,
//! field-policy or RLS checks. Opt-in [`ReceiverPurposeV1`] helpers separately
//! bind exact documents and JSON for delegated issuance and receiver admission;
//! those bindings do not authorize execution.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fmt::Write as _;

mod canonical;
mod rfc8785;
mod semantic;

pub use rfc8785::*;
pub use semantic::*;

/// Stable identifier for the resolver-operation fingerprint algorithm.
///
/// Version 2 uses SHA-256 over a domain-separated sequence of UTF-8 fields.
/// Every field is encoded as an eight-byte big-endian label length, the label,
/// an eight-byte big-endian value length, and the value. Argument descriptors
/// are included in declaration order; catalog operations are sorted before
/// hashing. The digest is rendered as 64 lowercase hexadecimal characters.
///
/// Version 2 differs from `graphql-orm-sha256-len-v1` in one respect: the
/// Rust location of the entity is no longer an input. Version 1 hashed
/// `module_path!()` plus the struct name (or a declared `stable_type_id`) and
/// sorted the catalogue by it, so moving an entity to another module or crate
/// changed every fingerprint. Version 2 identifies an operation by its entity
/// name, table, backend, root coordinate, arguments, result type and schema
/// signature, and sorts the catalogue by those values. Every version 2
/// fingerprint differs from its version 1 value.
pub const GRAPHQL_OPERATION_FINGERPRINT_ALGORITHM: &str = "graphql-orm-sha256-len-v2";

/// Stable identifier for generated-operation authorization fingerprints.
///
/// Authorization fingerprints are deliberately separate from
/// [`GRAPHQL_OPERATION_FINGERPRINT_ALGORITHM`]. Adding or changing a policy
/// must not silently change the established resolver-discovery fingerprint.
pub const GRAPHQL_AUTHORIZATION_FINGERPRINT_ALGORITHM: &str =
    "graphql-orm-authorization-sha256-len-v2";

/// Stable identifier for combined generated-operation router-export fingerprints.
///
/// A router-export fingerprint binds an existing discovery fingerprint to its
/// separately versioned authorization fingerprint. It describes generated ORM
/// metadata only; it is not the fingerprint of a complete protocol descriptor
/// or finished host schema.
pub const GRAPHQL_ROUTER_EXPORT_FINGERPRINT_ALGORITHM: &str =
    "graphql-orm-router-export-sha256-len-v1";

const LEGACY_SUBGRAPH_ONLY_DETAIL: &str = "no static generated-operation authorization declaration";

/// GraphQL operation root containing a generated resolver.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum GraphqlOperationKind {
    /// A field on the generated `Query` root.
    Query,
    /// A field on the generated `Mutation` root.
    Mutation,
    /// A field on the generated `Subscription` root.
    Subscription,
}

impl GraphqlOperationKind {
    /// Returns the lowercase GraphQL operation keyword.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Query => "query",
            Self::Mutation => "mutation",
            Self::Subscription => "subscription",
        }
    }

    /// Returns the conventional generated GraphQL root type name.
    pub const fn root_type(self) -> &'static str {
        match self {
            Self::Query => "Query",
            Self::Mutation => "Mutation",
            Self::Subscription => "Subscription",
        }
    }
}

/// Stable semantic category for a generated resolver field.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum GeneratedGraphqlOperationCategory {
    /// Offset-paginated entity connection query.
    List,
    /// Single entity lookup by its complete key.
    SingleRead,
    /// Full-text search connection query.
    Search,
    /// Keyset-paginated entity connection query.
    KeysetList,
    /// Opt-in bounded aggregate query, optionally grouped.
    Aggregate,
    /// Create one entity.
    Create,
    /// Create or update one entity by a configured unique key.
    Upsert,
    /// Update one entity by key.
    Update,
    /// Update all entities matching a required non-empty filter.
    UpdateMany,
    /// Delete one entity by key.
    Delete,
    /// Delete all entities matching a required non-empty filter.
    DeleteMany,
    /// Subscribe to generated entity change events.
    Subscription,
    /// A hidden placeholder that keeps a generated root object non-empty when
    /// the entity serves no generated writes. It is not an operation: the
    /// resolver refuses every request, and its authorization requirement is
    /// one no caller can satisfy.
    Unavailable,
}

impl GeneratedGraphqlOperationCategory {
    /// Returns the stable lowercase category identifier used by fingerprints.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::SingleRead => "single_read",
            Self::Search => "search",
            Self::KeysetList => "keyset_list",
            Self::Aggregate => "aggregate",
            Self::Create => "create",
            Self::Upsert => "upsert",
            Self::Update => "update",
            Self::UpdateMany => "update_many",
            Self::Delete => "delete",
            Self::DeleteMany => "delete_many",
            Self::Subscription => "subscription",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Generated query shape of a root field, matching the `query_shapes` selectors.
///
/// Structural metadata for adapters that must tell shapes apart where they
/// share a category, such as Keyset and bounded Scan roots. It does not
/// participate in any fingerprint.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum GeneratedGraphqlQueryShape {
    /// Single entity lookup (`single`).
    Single,
    /// Offset-paginated connection (`list`).
    List,
    /// Keyset-paginated connection (`keyset`).
    Keyset,
    /// Bounded authorized scan (`scan`).
    Scan,
    /// Full-text search connection (`search`).
    Search,
    /// Bounded aggregate query (`aggregate`).
    Aggregate,
}

impl GeneratedGraphqlQueryShape {
    /// Returns the `query_shapes` selector for this shape.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::List => "list",
            Self::Keyset => "keyset",
            Self::Scan => "scan",
            Self::Search => "search",
            Self::Aggregate => "aggregate",
        }
    }
}

fn default_operation_description(
    category: GeneratedGraphqlOperationCategory,
    entity_name: &str,
) -> String {
    let action = match category {
        GeneratedGraphqlOperationCategory::List => "List",
        GeneratedGraphqlOperationCategory::SingleRead => "Read one",
        GeneratedGraphqlOperationCategory::Search => "Search",
        GeneratedGraphqlOperationCategory::KeysetList => "Page through",
        GeneratedGraphqlOperationCategory::Aggregate => "Aggregate",
        GeneratedGraphqlOperationCategory::Create => "Create one",
        GeneratedGraphqlOperationCategory::Upsert => "Create or update one",
        GeneratedGraphqlOperationCategory::Update => "Update one",
        GeneratedGraphqlOperationCategory::UpdateMany => "Update matching",
        GeneratedGraphqlOperationCategory::Delete => "Delete one",
        GeneratedGraphqlOperationCategory::DeleteMany => "Delete matching",
        GeneratedGraphqlOperationCategory::Subscription => "Observe changes to",
        GeneratedGraphqlOperationCategory::Unavailable => "No generated operation for",
    };
    format!("{action} {entity_name} records")
}

fn default_argument_description(value: &str) -> String {
    let mut output = String::new();
    for (index, character) in value.chars().enumerate() {
        if index > 0 && character.is_uppercase() {
            output.push(' ');
        }
        if index == 0 {
            output.extend(character.to_uppercase());
        } else {
            output.extend(character.to_lowercase());
        }
    }
    output
}

/// How a schema's declared scope requirements are compared with a subject's
/// granted scopes.
///
/// [`Self::Exact`] is the default: a required scope is held only by a subject
/// that was granted the identical, case-sensitive string. [`Self::HostCustom`]
/// records that the serving host installed its own scope matcher, such as a
/// hierarchical or administrator rule. The declared requirements themselves
/// are unchanged; only their comparison belongs to the host.
///
/// A consumer that enforces scopes outside the serving host, such as a router
/// or an AI broker, must not apply exact string matching to a
/// [`Self::HostCustom`] requirement. The router-protocol adapter therefore
/// exports those requirements as subgraph-owned policy, so a router's
/// descriptor check neither infers nor refuses permission from them, and the
/// serving host remains authoritative.
///
/// The descriptor is only half of what a Federation router reads: generated
/// root fields also carry their fixed scopes as `@requiresScopes` in the
/// subgraph SDL, and a router enforces those composed directives with its own
/// matcher. A host-matched subgraph must therefore also publish its SDL
/// through `graphql_orm::graphql::federation::federation_sdl_with_scope_matching`
/// with the same catalogue, which replaces those directives on host-matched
/// root fields with `@federation__authenticated`. Published unchanged, the SDL
/// makes the router refuse callers that only the host matcher admits.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum GraphqlScopeMatchingMode {
    /// Exact, case-sensitive scope string equality.
    #[default]
    Exact,
    /// Matching delegated to a host-installed scope matcher.
    HostCustom,
}

impl GraphqlScopeMatchingMode {
    /// Returns the stable snake-case wire name: `exact` or `host_custom`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::HostCustom => "host_custom",
        }
    }

    /// Returns whether this is the default exact mode.
    pub const fn is_exact(&self) -> bool {
        matches!(self, Self::Exact)
    }
}

/// One all-of scope set in an any-of authorization requirement.
///
/// Values may be fixed scopes or validated root-argument templates. Their
/// declaration order is not semantically meaningful and is canonicalized
/// before fingerprinting.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct GraphqlAuthorizationScopeSet {
    /// Every fixed or expanded scope in this set must be granted.
    pub scopes: Vec<String>,
}

impl GraphqlAuthorizationScopeSet {
    /// Creates one all-of set from fixed scope strings.
    pub fn new<I, S>(scopes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            scopes: scopes.into_iter().map(Into::into).collect(),
        }
    }
}

/// Stable category for policy that cannot be represented as router permission.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum GraphqlUnrepresentablePolicyCode {
    /// Evaluation depends on request-time or application state.
    Dynamic,
    /// Evaluation uses a host-specific policy implementation.
    Custom,
    /// The policy is outside this fixed authorization model.
    Unsupported,
}

impl GraphqlUnrepresentablePolicyCode {
    /// Returns the stable lowercase category used by fingerprints and adapters.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dynamic => "dynamic",
            Self::Custom => "custom",
            Self::Unsupported => "unsupported",
        }
    }
}

/// Explanation for an authorization decision retained by the subgraph.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct GraphqlUnrepresentablePolicy {
    /// Stable reason category suitable for protocol conversion.
    pub code: GraphqlUnrepresentablePolicyCode,
    /// Short, non-secret explanation for operators.
    pub detail: String,
}

impl GraphqlUnrepresentablePolicy {
    /// Creates an unrepresentable-policy declaration.
    pub fn new(code: GraphqlUnrepresentablePolicyCode, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }
}

/// Core-owned authorization requirement for one generated root field.
///
/// These values are descriptive inputs shared by generated resolver guards and
/// optional protocol adapters. They never replace authoritative resolver, row,
/// field, or database authorization. Scope strings may contain validated
/// `{argument}` placeholders; those declarations also bind the referenced
/// argument types into authorization fingerprint version 2.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum GraphqlAuthorizationRequirement {
    /// No static generated-operation authentication or scope requirement.
    Public,
    /// An authenticated subject is required, without a fixed scope requirement.
    Authenticated,
    /// Every listed fixed or argument-templated scope is required.
    AllScopes {
        /// Unordered scopes evaluated with all-of semantics.
        scopes: Vec<String>,
    },
    /// At least one all-of fixed or argument-templated scope set must match.
    AnyScopes {
        /// Unordered OR alternatives, each containing an unordered AND set.
        alternatives: Vec<GraphqlAuthorizationScopeSet>,
    },
    /// The router must not infer permission because the subgraph owns the policy.
    SubgraphOnly {
        /// Stable explanation of the unrepresentable authoritative policy.
        policy: GraphqlUnrepresentablePolicy,
    },
}

impl Default for GraphqlAuthorizationRequirement {
    fn default() -> Self {
        Self::SubgraphOnly {
            policy: GraphqlUnrepresentablePolicy::new(
                GraphqlUnrepresentablePolicyCode::Unsupported,
                LEGACY_SUBGRAPH_ONLY_DETAIL,
            ),
        }
    }
}

/// The one scope of [`GraphqlAuthorizationRequirement::unsatisfiable`].
///
/// It contains a space. Bearer scope sets are space-delimited, and routers
/// refuse a granted scope containing whitespace, so no caller can hold it.
/// Only a scope matcher that grants every requirement to some token, such as
/// an opted-in bare wildcard, could match it, and the generated resolvers that
/// carry this requirement refuse every request themselves.
pub const GRAPHQL_UNSATISFIABLE_SCOPE: &str = "graphql-orm unavailable";

impl GraphqlAuthorizationRequirement {
    /// Returns a requirement that no caller can satisfy.
    ///
    /// Generated placeholder roots, which exist only to keep a root object
    /// non-empty, carry it so a router that binds every root field refuses
    /// them before they reach the subgraph.
    pub fn unsatisfiable() -> Self {
        Self::AllScopes {
            scopes: vec![GRAPHQL_UNSATISFIABLE_SCOPE.to_owned()],
        }
    }

    fn canonicalized(&self) -> Self {
        match self {
            Self::AllScopes { scopes } => {
                let mut scopes = scopes.clone();
                scopes.sort();
                scopes.dedup();
                Self::AllScopes { scopes }
            }
            Self::AnyScopes { alternatives } => {
                let mut alternatives = alternatives.clone();
                for alternative in &mut alternatives {
                    alternative.scopes.sort();
                    alternative.scopes.dedup();
                }
                alternatives.sort();
                alternatives.dedup();
                Self::AnyScopes { alternatives }
            }
            Self::Public => Self::Public,
            Self::Authenticated => Self::Authenticated,
            Self::SubgraphOnly { policy } => Self::SubgraphOnly {
                policy: policy.clone(),
            },
        }
    }

    /// Returns whether this requirement compares scopes, so a scope-matching
    /// mode applies to it. [`Self::unsatisfiable`] is excluded: no matcher
    /// may admit it, whatever the mode.
    fn compares_scopes(&self) -> bool {
        match self {
            Self::AllScopes { scopes } => {
                !(scopes.len() == 1 && scopes[0] == GRAPHQL_UNSATISFIABLE_SCOPE)
            }
            Self::AnyScopes { .. } => true,
            Self::Public | Self::Authenticated | Self::SubgraphOnly { .. } => false,
        }
    }

    fn referenced_arguments(&self) -> BTreeSet<String> {
        let scopes: Vec<&str> = match self {
            Self::AllScopes { scopes } => scopes.iter().map(String::as_str).collect(),
            Self::AnyScopes { alternatives } => alternatives
                .iter()
                .flat_map(|alternative| alternative.scopes.iter().map(String::as_str))
                .collect(),
            Self::Public | Self::Authenticated | Self::SubgraphOnly { .. } => Vec::new(),
        };
        let mut references = BTreeSet::new();
        for scope in scopes {
            let mut remaining = scope;
            while let Some(start) = remaining.find('{') {
                let after_start = &remaining[start + 1..];
                let Some(end) = after_start.find('}') else {
                    break;
                };
                references.insert(after_start[..end].to_string());
                remaining = &after_start[end + 1..];
            }
        }
        references
    }
}

/// Static identity of one argument accepted by a generated resolver.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphqlOperationArgumentDescriptor {
    graphql_name: &'static str,
    description: String,
    rust_type: &'static str,
    graphql_type: String,
}

impl GraphqlOperationArgumentDescriptor {
    /// Constructs macro-generated argument metadata.
    ///
    /// This constructor is public only so `GraphQLOperations` expansions in
    /// downstream crates can create descriptors.
    #[doc(hidden)]
    pub fn generated(
        graphql_name: &'static str,
        rust_type: &'static str,
        graphql_type: impl Into<String>,
    ) -> Self {
        Self::generated_with_description(
            graphql_name,
            default_argument_description(graphql_name),
            rust_type,
            graphql_type,
        )
    }

    /// Constructs macro-generated argument metadata with the exact public
    /// GraphQL description emitted into SDL.
    #[doc(hidden)]
    pub fn generated_with_description(
        graphql_name: &'static str,
        description: impl Into<String>,
        rust_type: &'static str,
        graphql_type: impl Into<String>,
    ) -> Self {
        Self {
            graphql_name,
            description: description.into(),
            rust_type,
            graphql_type: graphql_type.into(),
        }
    }

    /// Returns the exact configured GraphQL argument name.
    pub const fn graphql_name(&self) -> &'static str {
        self.graphql_name
    }

    /// Returns the public GraphQL argument description.
    pub fn description(&self) -> &str {
        &self.description
    }

    /// Returns the generated Rust argument type spelling.
    pub const fn rust_type(&self) -> &'static str {
        self.rust_type
    }

    /// Returns the generated GraphQL argument type signature.
    pub fn graphql_type(&self) -> &str {
        &self.graphql_type
    }
}

/// How the owning service selects the assurance one generated root requires.
///
/// A generated update whose entity declares `update_assurance(...)` selects
/// one of [`Self::levels`] per request, from the typed field patch and the
/// locked current row, after the row is locked and before any write. The
/// selection is conditional: a caller or router cannot know which level a
/// request needs before the owning service reads the row, so this
/// declaration is advisory. It lists every level a request may need and
/// never authorizes execution; the owning service enforces the selected
/// level itself.
///
/// Each level is an assurance policy ID, the same identifier a host passes to
/// an assurance registry's `require` and an evaluator receives.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct GraphqlConditionalAssurance {
    levels: Vec<String>,
}

impl GraphqlConditionalAssurance {
    /// Creates a conditional selection among `levels`.
    ///
    /// Levels are sorted and deduplicated, so declaration order carries no
    /// meaning. An empty list is kept empty; derive output never emits one.
    pub fn new<I, S>(levels: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut levels = levels.into_iter().map(Into::into).collect::<Vec<_>>();
        levels.sort();
        levels.dedup();
        Self { levels }
    }

    /// Returns every assurance policy ID a request may be required to meet,
    /// sorted and without duplicates.
    pub fn levels(&self) -> &[String] {
        &self.levels
    }

    /// Returns `true`: the level is chosen per request by the owning service.
    pub const fn is_conditional(&self) -> bool {
        true
    }
}

/// Immutable metadata for one resolver emitted by `GraphQLOperations`.
///
/// This declaration proves that the derive emitted the resolver for the active
/// backend/entity feature profile. It deliberately does not claim that a
/// `schema_roots!` invocation merged the resolver into a public root. Use
/// [`GraphqlOperationCatalog::operations`] for resolved exposure.
#[derive(Clone, Eq, PartialEq)]
pub struct GeneratedGraphqlOperationDescriptor {
    entity_rust_type: &'static str,
    diagnostic_rust_type: &'static str,
    entity_name: &'static str,
    table_name: &'static str,
    backend: &'static str,
    kind: GraphqlOperationKind,
    category: GeneratedGraphqlOperationCategory,
    query_shape: Option<GeneratedGraphqlQueryShape>,
    field_name: &'static str,
    description: String,
    arguments: Box<[GraphqlOperationArgumentDescriptor]>,
    rust_result_type: &'static str,
    graphql_result_type: String,
    schema_signature: &'static str,
    fingerprint: String,
    authorization: GraphqlAuthorizationRequirement,
    ai_mutation_execution: AiMutationExecutionPolicy,
    authorization_fingerprint: String,
    router_export_fingerprint: String,
    conditional_assurance: Option<GraphqlConditionalAssurance>,
}

impl std::fmt::Debug for GeneratedGraphqlOperationDescriptor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The output matches the derived form, plus `conditional_assurance`
        // only when declared, so an existing catalogue prints unchanged.
        let mut debug = f.debug_struct("GeneratedGraphqlOperationDescriptor");
        debug
            .field("entity_rust_type", &self.entity_rust_type)
            .field("diagnostic_rust_type", &self.diagnostic_rust_type)
            .field("entity_name", &self.entity_name)
            .field("table_name", &self.table_name)
            .field("backend", &self.backend)
            .field("kind", &self.kind)
            .field("category", &self.category)
            .field("query_shape", &self.query_shape)
            .field("field_name", &self.field_name)
            .field("description", &self.description)
            .field("arguments", &self.arguments)
            .field("rust_result_type", &self.rust_result_type)
            .field("graphql_result_type", &self.graphql_result_type)
            .field("schema_signature", &self.schema_signature)
            .field("fingerprint", &self.fingerprint)
            .field("authorization", &self.authorization)
            .field("ai_mutation_execution", &self.ai_mutation_execution)
            .field("authorization_fingerprint", &self.authorization_fingerprint)
            .field("router_export_fingerprint", &self.router_export_fingerprint);
        if let Some(conditional_assurance) = &self.conditional_assurance {
            debug.field("conditional_assurance", conditional_assurance);
        }
        debug.finish()
    }
}

impl GeneratedGraphqlOperationDescriptor {
    /// Constructs and fingerprints macro-generated resolver metadata.
    ///
    /// This constructor is public only so `GraphQLOperations` expansions in
    /// downstream crates can create descriptors.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn generated(
        entity_rust_type: &'static str,
        entity_name: &'static str,
        table_name: &'static str,
        backend: &'static str,
        kind: GraphqlOperationKind,
        category: GeneratedGraphqlOperationCategory,
        field_name: &'static str,
        arguments: Vec<GraphqlOperationArgumentDescriptor>,
        rust_result_type: &'static str,
        graphql_result_type: impl Into<String>,
        schema_signature: &'static str,
    ) -> Self {
        Self::generated_with_authorization(
            entity_rust_type,
            entity_name,
            table_name,
            backend,
            kind,
            category,
            field_name,
            arguments,
            rust_result_type,
            graphql_result_type,
            schema_signature,
            GraphqlAuthorizationRequirement::default(),
        )
    }

    /// Constructs macro-generated resolver metadata with static authorization.
    ///
    /// This constructor is public only so `GraphQLOperations` expansions in
    /// downstream crates can create descriptors. The authorization declaration
    /// affects only the separate authorization and router-export fingerprints;
    /// [`Self::fingerprint`] remains byte-compatible with [`Self::generated`].
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn generated_with_authorization(
        entity_rust_type: &'static str,
        entity_name: &'static str,
        table_name: &'static str,
        backend: &'static str,
        kind: GraphqlOperationKind,
        category: GeneratedGraphqlOperationCategory,
        field_name: &'static str,
        arguments: Vec<GraphqlOperationArgumentDescriptor>,
        rust_result_type: &'static str,
        graphql_result_type: impl Into<String>,
        schema_signature: &'static str,
        authorization: GraphqlAuthorizationRequirement,
    ) -> Self {
        let description = default_operation_description(category, entity_name);
        Self::generated_with_authorization_and_description(
            entity_rust_type,
            entity_name,
            table_name,
            backend,
            kind,
            category,
            field_name,
            description,
            arguments,
            rust_result_type,
            graphql_result_type,
            schema_signature,
            authorization,
        )
    }

    /// Constructs macro-generated resolver metadata with static authorization
    /// and a closed AI mutation execution classification.
    ///
    /// This constructor is public only for derive output. Non-mutation callers
    /// are normalized to the prohibited classification.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn generated_with_authorization_and_ai_policy(
        entity_rust_type: &'static str,
        entity_name: &'static str,
        table_name: &'static str,
        backend: &'static str,
        kind: GraphqlOperationKind,
        category: GeneratedGraphqlOperationCategory,
        field_name: &'static str,
        arguments: Vec<GraphqlOperationArgumentDescriptor>,
        rust_result_type: &'static str,
        graphql_result_type: impl Into<String>,
        schema_signature: &'static str,
        authorization: GraphqlAuthorizationRequirement,
        ai_mutation_execution: AiMutationExecutionPolicy,
    ) -> Self {
        let description = default_operation_description(category, entity_name);
        Self::generated_with_authorization_description_and_ai_policy(
            entity_rust_type,
            entity_name,
            table_name,
            backend,
            kind,
            category,
            field_name,
            description,
            arguments,
            rust_result_type,
            graphql_result_type,
            schema_signature,
            authorization,
            ai_mutation_execution,
        )
    }

    /// Constructs generated resolver metadata with static authorization and
    /// one model-safe public description.
    ///
    /// This constructor is public only so `GraphQLOperations` expansions in
    /// downstream crates can create descriptors. The description participates
    /// in the semantic catalogue, not the legacy discovery fingerprint.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn generated_with_authorization_and_description(
        entity_rust_type: &'static str,
        entity_name: &'static str,
        table_name: &'static str,
        backend: &'static str,
        kind: GraphqlOperationKind,
        category: GeneratedGraphqlOperationCategory,
        field_name: &'static str,
        description: impl Into<String>,
        arguments: Vec<GraphqlOperationArgumentDescriptor>,
        rust_result_type: &'static str,
        graphql_result_type: impl Into<String>,
        schema_signature: &'static str,
        authorization: GraphqlAuthorizationRequirement,
    ) -> Self {
        Self::generated_with_authorization_description_and_ai_policy(
            entity_rust_type,
            entity_name,
            table_name,
            backend,
            kind,
            category,
            field_name,
            description,
            arguments,
            rust_result_type,
            graphql_result_type,
            schema_signature,
            authorization,
            AiMutationExecutionPolicy::Prohibited,
        )
    }

    /// Constructs generated resolver metadata with canonical public semantics.
    ///
    /// This constructor is emitted by the derive macro. The AI policy is
    /// descriptive, defaults closed, and intentionally does not alter the
    /// legacy resolver or authorization fingerprints.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn generated_with_authorization_description_and_ai_policy(
        entity_rust_type: &'static str,
        entity_name: &'static str,
        table_name: &'static str,
        backend: &'static str,
        kind: GraphqlOperationKind,
        category: GeneratedGraphqlOperationCategory,
        field_name: &'static str,
        description: impl Into<String>,
        arguments: Vec<GraphqlOperationArgumentDescriptor>,
        rust_result_type: &'static str,
        graphql_result_type: impl Into<String>,
        schema_signature: &'static str,
        authorization: GraphqlAuthorizationRequirement,
        ai_mutation_execution: AiMutationExecutionPolicy,
    ) -> Self {
        let mut descriptor = Self {
            entity_rust_type,
            diagnostic_rust_type: entity_rust_type,
            entity_name,
            table_name,
            backend,
            kind,
            category,
            query_shape: None,
            field_name,
            description: description.into(),
            arguments: arguments.into_boxed_slice(),
            rust_result_type,
            graphql_result_type: graphql_result_type.into(),
            schema_signature,
            fingerprint: String::new(),
            authorization,
            ai_mutation_execution: if kind == GraphqlOperationKind::Mutation {
                ai_mutation_execution
            } else {
                AiMutationExecutionPolicy::Prohibited
            },
            authorization_fingerprint: String::new(),
            router_export_fingerprint: String::new(),
            conditional_assurance: None,
        };
        descriptor.refresh_fingerprints();
        descriptor
    }

    fn refresh_fingerprints(&mut self) {
        self.fingerprint = self.compute_fingerprint();
        self.authorization_fingerprint = self.compute_authorization_fingerprint();
        self.router_export_fingerprint = self.compute_router_export_fingerprint();
    }

    /// Records that the owning service selects this mutation's assurance per
    /// request among `levels`.
    ///
    /// This builder is public only for derive output. It has no effect on
    /// queries and subscriptions. A declared selection is part of
    /// [`Self::fingerprint`] (and so of the router-export fingerprint); a
    /// descriptor without one keeps its fingerprints unchanged.
    #[doc(hidden)]
    #[must_use]
    pub fn with_conditional_assurance(mut self, levels: &[&'static str]) -> Self {
        if self.kind == GraphqlOperationKind::Mutation {
            self.conditional_assurance =
                Some(GraphqlConditionalAssurance::new(levels.iter().copied()));
            // Conditional assurance affects `fingerprint` and `router_export_fingerprint`,
            // never `authorization_fingerprint`.
            self.fingerprint = self.compute_fingerprint();
            self.router_export_fingerprint = self.compute_router_export_fingerprint();
        }
        self
    }

    /// Returns the conditional assurance selection the owning service
    /// enforces, or `None` when the operation declares none.
    ///
    /// See [`GraphqlConditionalAssurance`] for what the declaration promises.
    pub const fn conditional_assurance(&self) -> Option<&GraphqlConditionalAssurance> {
        self.conditional_assurance.as_ref()
    }

    /// Records the real Rust path for diagnostics. No fingerprint includes it.
    #[doc(hidden)]
    #[must_use]
    pub fn with_diagnostic_rust_type(mut self, rust_type: &'static str) -> Self {
        self.diagnostic_rust_type = rust_type;
        self
    }

    /// Returns the real Rust path of the entity. It is diagnostic metadata
    /// only and is never a fingerprint or ordering input.
    pub const fn diagnostic_rust_type(&self) -> &'static str {
        self.diagnostic_rust_type
    }

    /// Records the generated query shape of a query root.
    ///
    /// This builder is public only for derive output. It has no effect on
    /// mutations or subscriptions, and changes no fingerprint.
    #[doc(hidden)]
    #[must_use]
    pub fn with_query_shape(mut self, shape: GeneratedGraphqlQueryShape) -> Self {
        if self.kind == GraphqlOperationKind::Query {
            self.query_shape = Some(shape);
        }
        self
    }

    /// Returns the generated query shape, or `None` for mutations,
    /// subscriptions and descriptors that do not record one.
    pub const fn query_shape(&self) -> Option<GeneratedGraphqlQueryShape> {
        self.query_shape
    }

    /// Returns the entity's declared identity: its `stable_type_id`, or the
    /// fully qualified Rust entity type emitted with `module_path!`.
    ///
    /// The value distinguishes entity groups when a catalogue is composed and
    /// appears in diagnostics. It is not a fingerprint or ordering input, so
    /// moving or re-exporting an entity changes this value and nothing else.
    /// Use [`Self::diagnostic_rust_type`] for the real path.
    pub const fn entity_rust_type(&self) -> &'static str {
        self.entity_rust_type
    }

    /// Returns the generated entity identity.
    pub const fn entity_name(&self) -> &'static str {
        self.entity_name
    }

    /// Returns the configured physical table identity.
    pub const fn table_name(&self) -> &'static str {
        self.table_name
    }

    /// Returns the selected backend profile.
    pub const fn backend(&self) -> &'static str {
        self.backend
    }

    /// Returns the GraphQL operation kind.
    pub const fn kind(&self) -> GraphqlOperationKind {
        self.kind
    }

    /// Returns the stable generated resolver category.
    pub const fn category(&self) -> GeneratedGraphqlOperationCategory {
        self.category
    }

    /// Returns the conventional root type name.
    pub const fn root_type(&self) -> &'static str {
        self.kind.root_type()
    }

    /// Returns the exact configured GraphQL root field name.
    pub const fn field_name(&self) -> &'static str {
        self.field_name
    }

    /// Returns the public model-safe operation description.
    pub fn description(&self) -> &str {
        &self.description
    }

    /// Returns the generated resolver arguments in declaration order.
    pub fn arguments(&self) -> &[GraphqlOperationArgumentDescriptor] {
        &self.arguments
    }

    /// Returns the generated Rust result type spelling.
    pub const fn rust_result_type(&self) -> &'static str {
        self.rust_result_type
    }

    /// Returns the generated GraphQL result type signature.
    pub fn graphql_result_type(&self) -> &str {
        &self.graphql_result_type
    }

    /// Returns the canonical derive-owned schema declaration.
    ///
    /// The signature includes entity/backend configuration and field
    /// visibility/input/filter/order/search facts that affect generated
    /// resolver shapes. It is diagnostic metadata, not GraphQL SDL.
    pub const fn schema_signature(&self) -> &'static str {
        self.schema_signature
    }

    /// Returns the stable generated descriptor fingerprint.
    ///
    /// This detects drift in the generated resolver declaration. It is not a
    /// signature and does not bind schema-root exposure, host custom roots,
    /// server-authored documents, selected result fields, disclosure policy,
    /// runtime pagination configuration, or authorization decisions.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Returns the core-owned static authorization declaration.
    pub const fn authorization(&self) -> &GraphqlAuthorizationRequirement {
        &self.authorization
    }

    /// Returns the closed AI mutation execution classification.
    ///
    /// Queries and subscriptions return [`AiMutationExecutionPolicy::Prohibited`].
    pub const fn ai_mutation_execution(&self) -> AiMutationExecutionPolicy {
        self.ai_mutation_execution
    }

    /// Returns the authorization-only generated descriptor fingerprint.
    ///
    /// This binds the root-field coordinate and canonical fixed authorization
    /// declaration. It intentionally excludes unrelated schema shape.
    pub fn authorization_fingerprint(&self) -> &str {
        &self.authorization_fingerprint
    }

    /// Returns the combined discovery-and-authorization export fingerprint.
    pub fn router_export_fingerprint(&self) -> &str {
        &self.router_export_fingerprint
    }

    fn compute_fingerprint(&self) -> String {
        // The Rust location (`entity_rust_type`) is deliberately absent: it is
        // source layout, not part of the operation's public identity.
        let mut hash = FingerprintBuilder::new("graphql-orm:generated-operation:v2");
        hash.part("algorithm", GRAPHQL_OPERATION_FINGERPRINT_ALGORITHM);
        hash.part("entity_name", self.entity_name);
        hash.part("table_name", self.table_name);
        hash.part("backend", self.backend);
        hash.part("kind", self.kind.as_str());
        hash.part("category", self.category.as_str());
        hash.part("root_type", self.kind.root_type());
        hash.part("field_name", self.field_name);
        hash.part_usize("argument_count", self.arguments.len());
        for (index, argument) in self.arguments.iter().enumerate() {
            hash.part_fmt(
                format_args!("argument[{index}].graphql_name"),
                argument.graphql_name,
            );
            hash.part_fmt(
                format_args!("argument[{index}].rust_type"),
                argument.rust_type,
            );
            hash.part_fmt(
                format_args!("argument[{index}].graphql_type"),
                &argument.graphql_type,
            );
        }
        hash.part("rust_result_type", self.rust_result_type);
        hash.part("graphql_result_type", &self.graphql_result_type);
        hash.part("schema_signature", self.schema_signature);
        // Absent for every operation without a declaration, so existing
        // fingerprints are unchanged.
        if let Some(conditional_assurance) = &self.conditional_assurance {
            hash.part("conditional_assurance", "conditional");
            hash.part_usize(
                "conditional_assurance.level_count",
                conditional_assurance.levels.len(),
            );
            for (index, level) in conditional_assurance.levels.iter().enumerate() {
                hash.part_fmt(format_args!("conditional_assurance.level[{index}]"), level);
            }
        }
        hash.finish()
    }

    fn compute_authorization_fingerprint(&self) -> String {
        let mut hash = FingerprintBuilder::new("graphql-orm:generated-authorization:v2");
        hash.part("algorithm", GRAPHQL_AUTHORIZATION_FINGERPRINT_ALGORITHM);
        hash.part("kind", self.kind.as_str());
        hash.part("field_name", self.field_name);
        let referenced_arguments = self.authorization.referenced_arguments();
        let mut arguments = self
            .arguments
            .iter()
            .filter(|argument| referenced_arguments.contains(argument.graphql_name))
            .collect::<Vec<_>>();
        arguments.sort_by_key(|argument| argument.graphql_name);
        hash.part_usize("referenced_argument_count", arguments.len());
        for (index, argument) in arguments.into_iter().enumerate() {
            hash.part_fmt(
                format_args!("referenced_argument[{index}].graphql_name"),
                argument.graphql_name,
            );
            hash.part_fmt(
                format_args!("referenced_argument[{index}].graphql_type"),
                &argument.graphql_type,
            );
            hash.part_fmt(
                format_args!("referenced_argument[{index}].required"),
                if argument.graphql_type.trim_end().ends_with('!') {
                    "true"
                } else {
                    "false"
                },
            );
        }
        hash.authorization(&self.authorization);
        hash.finish()
    }

    fn compute_router_export_fingerprint(&self) -> String {
        let mut hash = FingerprintBuilder::new("graphql-orm:generated-router-export:v1");
        hash.part("algorithm", GRAPHQL_ROUTER_EXPORT_FINGERPRINT_ALGORITHM);
        hash.part("operation_fingerprint", &self.fingerprint);
        hash.part("authorization_fingerprint", &self.authorization_fingerprint);
        hash.finish()
    }
}

/// Trait implemented for generated resolver discovery.
///
/// `GraphQLOperations` returns every generated resolver declaration.
/// `RepositoryEntity` returns an empty slice because it intentionally has no
/// GraphQL surface.
pub trait GraphqlOperationMetadata {
    /// Returns all resolver declarations emitted for this entity/profile.
    ///
    /// Ordering is stable by operation kind, field, and category. The returned
    /// declarations have not yet resolved schema-root mutation exposure.
    fn generated_graphql_operations() -> &'static [GeneratedGraphqlOperationDescriptor];
}

/// Schema-root-resolved metadata for one generated resolver.
///
/// A value with [`Self::is_exposed`] equal to `false` was generated for its
/// entity but omitted by `schema_roots!` root composition. Queries are exposed
/// whenever their entity participates in the schema; generated mutations and
/// subscriptions additionally depend on mutation exposure and read-only
/// root/backend policy.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphqlResolverOperationDescriptor {
    generated: &'static GeneratedGraphqlOperationDescriptor,
    exposed: bool,
    scope_matching: GraphqlScopeMatchingMode,
    fingerprint: String,
    authorization_fingerprint: String,
    router_export_fingerprint: String,
}

impl GraphqlResolverOperationDescriptor {
    fn new(
        generated: &'static GeneratedGraphqlOperationDescriptor,
        exposed: bool,
        scope_matching: GraphqlScopeMatchingMode,
    ) -> Self {
        // Only a scope-comparing requirement is affected by the mode.
        let scope_matching = if generated.authorization().compares_scopes() {
            scope_matching
        } else {
            GraphqlScopeMatchingMode::Exact
        };
        let mut hash = FingerprintBuilder::new("graphql-orm:resolved-operation:v2");
        hash.part("generated_fingerprint", generated.fingerprint());
        hash.part("exposed", if exposed { "true" } else { "false" });
        let fingerprint = hash.finish();

        let mut authorization_hash =
            FingerprintBuilder::new("graphql-orm:resolved-authorization:v2");
        authorization_hash.part("algorithm", GRAPHQL_AUTHORIZATION_FINGERPRINT_ALGORITHM);
        authorization_hash.part(
            "generated_authorization_fingerprint",
            generated.authorization_fingerprint(),
        );
        authorization_hash.part("exposed", if exposed { "true" } else { "false" });
        // Exact matching adds nothing, so existing fingerprints are unchanged.
        if !scope_matching.is_exact() {
            authorization_hash.part("scope_matching", scope_matching.as_str());
        }
        let authorization_fingerprint = authorization_hash.finish();

        let mut export_hash = FingerprintBuilder::new("graphql-orm:resolved-router-export:v1");
        export_hash.part("algorithm", GRAPHQL_ROUTER_EXPORT_FINGERPRINT_ALGORITHM);
        export_hash.part("operation_fingerprint", &fingerprint);
        export_hash.part("authorization_fingerprint", &authorization_fingerprint);
        Self {
            generated,
            exposed,
            scope_matching,
            fingerprint,
            authorization_fingerprint,
            router_export_fingerprint: export_hash.finish(),
        }
    }

    /// Returns how this operation's declared scopes are matched.
    ///
    /// This is [`GraphqlScopeMatchingMode::HostCustom`] only when the catalogue
    /// declares host matching ([`GraphqlOperationCatalog::with_scope_matching`])
    /// and the operation declares scopes. Public, authenticated-only,
    /// subgraph-only and unsatisfiable requirements always report
    /// [`GraphqlScopeMatchingMode::Exact`]: no matcher applies to them.
    pub const fn scope_matching(&self) -> GraphqlScopeMatchingMode {
        self.scope_matching
    }

    /// Returns the underlying derive-generated declaration.
    pub const fn generated(&self) -> &'static GeneratedGraphqlOperationDescriptor {
        self.generated
    }

    /// Returns whether this resolver is actually merged into the schema root.
    pub const fn is_exposed(&self) -> bool {
        self.exposed
    }

    /// Returns the GraphQL operation kind.
    pub const fn kind(&self) -> GraphqlOperationKind {
        self.generated.kind()
    }

    /// Returns the stable generated resolver category.
    pub const fn category(&self) -> GeneratedGraphqlOperationCategory {
        self.generated.category()
    }

    /// Returns the generated query shape, when the derive recorded one.
    pub const fn query_shape(&self) -> Option<GeneratedGraphqlQueryShape> {
        self.generated.query_shape()
    }

    /// Returns the conditional assurance selection the owning service
    /// enforces, when the derive declared one.
    pub const fn conditional_assurance(&self) -> Option<&GraphqlConditionalAssurance> {
        self.generated.conditional_assurance()
    }

    /// Returns the conventional root type name.
    pub const fn root_type(&self) -> &'static str {
        self.generated.root_type()
    }

    /// Returns the exact configured GraphQL root field name.
    pub const fn field_name(&self) -> &'static str {
        self.generated.field_name()
    }

    /// Returns the public model-safe operation description.
    pub fn description(&self) -> &str {
        self.generated.description()
    }

    /// Returns the fully qualified Rust entity type.
    pub const fn entity_rust_type(&self) -> &'static str {
        self.generated.entity_rust_type()
    }

    /// Returns the generated entity identity.
    pub const fn entity_name(&self) -> &'static str {
        self.generated.entity_name()
    }

    /// Returns the configured physical table identity.
    pub const fn table_name(&self) -> &'static str {
        self.generated.table_name()
    }

    /// Returns the selected backend profile.
    pub const fn backend(&self) -> &'static str {
        self.generated.backend()
    }

    /// Returns the generated resolver arguments.
    pub fn arguments(&self) -> &[GraphqlOperationArgumentDescriptor] {
        self.generated.arguments()
    }

    /// Returns the generated Rust result type spelling.
    pub const fn rust_result_type(&self) -> &'static str {
        self.generated.rust_result_type()
    }

    /// Returns the generated GraphQL result type signature.
    pub fn graphql_result_type(&self) -> &str {
        self.generated.graphql_result_type()
    }

    /// Returns the exposure-resolved descriptor fingerprint.
    ///
    /// This binds the derive descriptor fingerprint and the schema-root
    /// exposure decision. It proves neither authorization nor disclosure.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Returns the generated field's core-owned authorization declaration.
    pub const fn authorization(&self) -> &GraphqlAuthorizationRequirement {
        self.generated.authorization()
    }

    /// Returns the generated root's closed AI mutation execution classification.
    pub const fn ai_mutation_execution(&self) -> AiMutationExecutionPolicy {
        self.generated.ai_mutation_execution()
    }

    /// Returns the exposure-resolved authorization fingerprint.
    pub fn authorization_fingerprint(&self) -> &str {
        &self.authorization_fingerprint
    }

    /// Returns the exposure-resolved combined router-export fingerprint.
    pub fn router_export_fingerprint(&self) -> &str {
        &self.router_export_fingerprint
    }
}

/// Failure to compose the operation descriptors of a schema.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
#[non_exhaustive]
pub enum GraphqlOperationCatalogError {
    /// Two entity groups claim the same declared identity.
    DuplicateEntityIdentity {
        /// The repeated explicit or default identity.
        identity: &'static str,
        /// The Rust type of the first claimant.
        first_rust_type: &'static str,
        /// The Rust type of the second claimant.
        second_rust_type: &'static str,
    },
}

impl std::fmt::Display for GraphqlOperationCatalogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DuplicateEntityIdentity {
                identity,
                first_rust_type,
                second_rust_type,
            } => write!(
                f,
                "duplicate entity identity {identity:?} for Rust types {first_rust_type:?} and {second_rust_type:?}"
            ),
        }
    }
}

impl std::error::Error for GraphqlOperationCatalogError {}

/// Deterministic catalog of generated operations for one `schema_roots!` use.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphqlOperationCatalog {
    operations: Box<[GraphqlResolverOperationDescriptor]>,
    scope_matching: GraphqlScopeMatchingMode,
    fingerprint: String,
    authorization_fingerprint: String,
    router_export_fingerprint: String,
}

impl GraphqlOperationCatalog {
    /// Composes descriptors with per-entity mutation/subscription exposure.
    ///
    /// Each iterator item contains one entity's static derive descriptors and
    /// whether that entity's generated mutation and subscription types were
    /// merged into the schema. Queries remain exposed whenever generated.
    ///
    /// This method is public because `schema_roots!` expands in downstream
    /// crates; applications normally call its generated
    /// `graphql_orm_operation_catalog()` helper instead.
    ///
    /// # Panics
    ///
    /// Panics when entity groups repeat a declared identity
    /// ([`GeneratedGraphqlOperationDescriptor::entity_rust_type`]). The diagnostic
    /// names both Rust types, including when an explicit identity collides with
    /// a default module-path identity. For fallible composition, use
    /// [`Self::try_compose`].
    #[doc(hidden)]
    pub fn compose<I>(groups: I) -> Self
    where
        I: IntoIterator<Item = (&'static [GeneratedGraphqlOperationDescriptor], bool, bool)>,
    {
        Self::try_compose(groups).unwrap_or_else(|error| panic!("{error}"))
    }

    /// Composes generated descriptors with per-entity mutation and subscription
    /// exposure. Queries remain exposed whenever generated.
    ///
    /// # Errors
    ///
    /// Returns an error when entity groups repeat a declared identity.
    pub fn try_compose<I>(groups: I) -> Result<Self, GraphqlOperationCatalogError>
    where
        I: IntoIterator<Item = (&'static [GeneratedGraphqlOperationDescriptor], bool, bool)>,
    {
        let mut identities = std::collections::BTreeMap::new();
        let mut operations = Vec::new();
        for (generated, mutations_exposed, subscriptions_exposed) in groups {
            let entities = generated
                .iter()
                .map(|operation| {
                    (
                        operation.entity_rust_type(),
                        operation.diagnostic_rust_type(),
                    )
                })
                .collect::<BTreeSet<_>>();
            for (identity, diagnostic) in entities {
                if let Some(previous) = identities.insert(identity, diagnostic) {
                    return Err(GraphqlOperationCatalogError::DuplicateEntityIdentity {
                        identity,
                        first_rust_type: previous,
                        second_rust_type: diagnostic,
                    });
                }
            }
            operations.extend(generated.iter().map(|operation| {
                let exposed = match operation.kind() {
                    GraphqlOperationKind::Query => true,
                    GraphqlOperationKind::Mutation => mutations_exposed,
                    GraphqlOperationKind::Subscription => subscriptions_exposed,
                };
                GraphqlResolverOperationDescriptor::new(
                    operation,
                    exposed,
                    GraphqlScopeMatchingMode::Exact,
                )
            }));
        }
        Ok(Self::from_operations(
            operations,
            GraphqlScopeMatchingMode::Exact,
        ))
    }

    fn from_operations(
        mut operations: Vec<GraphqlResolverOperationDescriptor>,
        scope_matching: GraphqlScopeMatchingMode,
    ) -> Self {
        // The order is a fingerprint input, so it must not depend on where an
        // entity is declared. The resolved fingerprint is the final key: it
        // covers every remaining distinguishing value.
        operations.sort_by(|left, right| {
            (
                left.kind(),
                left.field_name(),
                left.entity_name(),
                left.generated().table_name(),
                left.category(),
                left.fingerprint(),
            )
                .cmp(&(
                    right.kind(),
                    right.field_name(),
                    right.entity_name(),
                    right.generated().table_name(),
                    right.category(),
                    right.fingerprint(),
                ))
        });

        let mut hash = FingerprintBuilder::new("graphql-orm:operation-catalog:v2");
        hash.part("algorithm", GRAPHQL_OPERATION_FINGERPRINT_ALGORITHM);
        hash.part("operation_count", &operations.len().to_string());
        for (index, operation) in operations.iter().enumerate() {
            hash.part(
                &format!("operation[{index}].fingerprint"),
                operation.fingerprint(),
            );
        }
        let fingerprint = hash.finish();

        let mut authorization_hash =
            FingerprintBuilder::new("graphql-orm:authorization-catalog:v2");
        authorization_hash.part("algorithm", GRAPHQL_AUTHORIZATION_FINGERPRINT_ALGORITHM);
        authorization_hash.part("operation_count", &operations.len().to_string());
        for (index, operation) in operations.iter().enumerate() {
            authorization_hash.part(
                &format!("operation[{index}].authorization_fingerprint"),
                operation.authorization_fingerprint(),
            );
        }
        let authorization_fingerprint = authorization_hash.finish();

        let mut export_hash = FingerprintBuilder::new("graphql-orm:router-export-catalog:v1");
        export_hash.part("algorithm", GRAPHQL_ROUTER_EXPORT_FINGERPRINT_ALGORITHM);
        export_hash.part("operation_catalog_fingerprint", &fingerprint);
        export_hash.part("authorization_fingerprint", &authorization_fingerprint);
        Self {
            operations: operations.into_boxed_slice(),
            scope_matching,
            fingerprint,
            authorization_fingerprint,
            router_export_fingerprint: export_hash.finish(),
        }
    }

    /// Returns this catalogue with its scope requirements declared as matched
    /// by `scope_matching`.
    ///
    /// Generated catalogues start as [`GraphqlScopeMatchingMode::Exact`]. A
    /// host that installs its own scope matcher on the serving database
    /// declares [`GraphqlScopeMatchingMode::HostCustom`] here, usually by
    /// passing that database's mode, so every exported description says that
    /// exact string matching does not apply:
    ///
    /// - each scope-declaring operation reports the mode through
    ///   [`GraphqlResolverOperationDescriptor::scope_matching`];
    /// - the semantic catalogue composed from this catalogue records it;
    /// - the router-protocol export describes those operations as
    ///   subgraph-owned policy, never as exact scopes (publish the matching
    ///   Federation SDL as [`GraphqlScopeMatchingMode`] describes);
    /// - the authorization and router-export fingerprints change, while the
    ///   discovery [`Self::fingerprint`] does not.
    ///
    /// The scope declarations themselves are unchanged. Declaring
    /// [`GraphqlScopeMatchingMode::Exact`] restores the generated values
    /// exactly.
    #[must_use]
    pub fn with_scope_matching(self, scope_matching: GraphqlScopeMatchingMode) -> Self {
        if self.scope_matching == scope_matching {
            return self;
        }
        let operations = self
            .operations
            .iter()
            .map(|operation| {
                GraphqlResolverOperationDescriptor::new(
                    operation.generated,
                    operation.exposed,
                    scope_matching,
                )
            })
            .collect();
        Self::from_operations(operations, scope_matching)
    }

    /// Returns how this catalogue's declared scopes are matched.
    pub const fn scope_matching(&self) -> GraphqlScopeMatchingMode {
        self.scope_matching
    }

    /// Returns all generated operations, including mutations omitted at root.
    pub fn operations(&self) -> &[GraphqlResolverOperationDescriptor] {
        &self.operations
    }

    /// Iterates only operations actually exposed by this generated schema root.
    pub fn exposed_operations(&self) -> impl Iterator<Item = &GraphqlResolverOperationDescriptor> {
        self.operations
            .iter()
            .filter(|operation| operation.is_exposed())
    }

    /// Resolves one unique exposed generated root field.
    ///
    /// Returns `None` when the coordinate is absent, omitted, or ambiguous.
    /// A GraphQL document operation name is consumer-authored and is not the
    /// same identity as this generated root field coordinate.
    pub fn resolve(
        &self,
        kind: GraphqlOperationKind,
        field_name: &str,
    ) -> Option<&GraphqlResolverOperationDescriptor> {
        let mut matching = self.operations.iter().filter(|operation| {
            operation.is_exposed()
                && operation.kind() == kind
                && operation.field_name() == field_name
        });
        let operation = matching.next()?;
        matching.next().is_none().then_some(operation)
    }

    /// Returns the deterministic generated-operation catalog fingerprint.
    ///
    /// The fingerprint binds all derive descriptors, backend profiles, and
    /// schema-root mutation exposure decisions in stable order. It does not
    /// bind custom root types, the complete finished host SDL, a server-authored
    /// GraphQL document, a result projection, disclosure classification,
    /// runtime pagination limits, or authorization/RLS state. Hosts needing a
    /// complete target-schema fingerprint must combine or replace it with a
    /// fingerprint of their finished schema registry.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Returns the deterministic authorization fingerprint for this catalog.
    ///
    /// This includes every generated operation and its resolved exposure state,
    /// matching the scope of [`Self::fingerprint`].
    pub fn authorization_fingerprint(&self) -> &str {
        &self.authorization_fingerprint
    }

    /// Returns the combined generated catalog and authorization fingerprint.
    ///
    /// This is an ORM router-export input, not the fingerprint of a complete
    /// [`graphql-orm-router-protocol`](https://docs.rs/graphql-orm-router-protocol)
    /// descriptor or finished host SDL.
    pub fn router_export_fingerprint(&self) -> &str {
        &self.router_export_fingerprint
    }

    /// Converts exposed generated operations into protocol v1 declarations.
    ///
    /// This adapter is available only with the `router-protocol` feature. It
    /// exports advisory generated-operation metadata; authoritative resolver,
    /// row, field, and database policies remain in the subgraph. The caller
    /// still owns subgraph identity, endpoints, finished-schema fingerprint,
    /// and construction of the complete protocol descriptor.
    #[cfg(feature = "router-protocol")]
    pub fn router_protocol_operations(
        &self,
    ) -> Result<
        Vec<graphql_orm_router_protocol::OperationDescriptor>,
        graphql_orm_router_protocol::ProtocolError,
    > {
        self.exposed_operations()
            .map(|operation| {
                Ok(graphql_orm_router_protocol::OperationDescriptor {
                    root_type: protocol_root_type(operation.kind()),
                    field_name: operation.field_name().to_string(),
                    arguments: operation
                        .arguments()
                        .iter()
                        .map(|argument| graphql_orm_router_protocol::ArgumentDescriptor {
                            name: argument.graphql_name().to_string(),
                            graphql_type: argument.graphql_type().to_string(),
                            required: argument.graphql_type().trim_end().ends_with('!'),
                        })
                        .collect(),
                    authorization: if operation.scope_matching().is_exact() {
                        protocol_authorization(operation.authorization())?
                    } else {
                        host_custom_protocol_authorization()
                    },
                })
            })
            .collect()
    }
}

#[cfg(feature = "router-protocol")]
fn protocol_root_type(
    kind: GraphqlOperationKind,
) -> graphql_orm_router_protocol::RootOperationType {
    match kind {
        GraphqlOperationKind::Query => graphql_orm_router_protocol::RootOperationType::Query,
        GraphqlOperationKind::Mutation => graphql_orm_router_protocol::RootOperationType::Mutation,
        GraphqlOperationKind::Subscription => {
            graphql_orm_router_protocol::RootOperationType::Subscription
        }
    }
}

/// Operator detail of a scope requirement exported under host matching.
pub const GRAPHQL_HOST_CUSTOM_SCOPE_MATCHING_DETAIL: &str =
    "scope requirements are matched by the host (scope_matching: host_custom)";

/// A scope requirement whose matching belongs to the host is subgraph-owned:
/// a router comparing scope strings exactly would refuse callers the host
/// admits, so its descriptor check must neither infer nor refuse permission
/// from them. The subgraph's Federation SDL must drop the same scopes from
/// these root fields; see [`GraphqlScopeMatchingMode`].
#[cfg(feature = "router-protocol")]
fn host_custom_protocol_authorization() -> graphql_orm_router_protocol::AuthorizationRequirement {
    graphql_orm_router_protocol::AuthorizationRequirement::SubgraphOnly {
        policy: graphql_orm_router_protocol::UnrepresentablePolicy {
            code: graphql_orm_router_protocol::UnrepresentablePolicyCode::Custom,
            detail: GRAPHQL_HOST_CUSTOM_SCOPE_MATCHING_DETAIL.to_owned(),
        },
    }
}

#[cfg(feature = "router-protocol")]
fn protocol_authorization(
    authorization: &GraphqlAuthorizationRequirement,
) -> Result<
    graphql_orm_router_protocol::AuthorizationRequirement,
    graphql_orm_router_protocol::ProtocolError,
> {
    use graphql_orm_router_protocol::{
        AuthorizationRequirement, ScopeSet, ScopeTemplate, UnrepresentablePolicy,
        UnrepresentablePolicyCode,
    };

    Ok(match authorization {
        GraphqlAuthorizationRequirement::Public => AuthorizationRequirement::Public,
        GraphqlAuthorizationRequirement::Authenticated => AuthorizationRequirement::Authenticated,
        GraphqlAuthorizationRequirement::AllScopes { scopes } => {
            AuthorizationRequirement::AllScopes {
                scopes: scopes
                    .iter()
                    .map(|scope| ScopeTemplate::parse(scope.clone()))
                    .collect::<Result<_, _>>()?,
            }
        }
        GraphqlAuthorizationRequirement::AnyScopes { alternatives } => {
            AuthorizationRequirement::AnyScopes {
                alternatives: alternatives
                    .iter()
                    .map(|alternative| {
                        Ok(ScopeSet {
                            scopes: alternative
                                .scopes
                                .iter()
                                .map(|scope| ScopeTemplate::parse(scope.clone()))
                                .collect::<Result<_, _>>()?,
                        })
                    })
                    .collect::<Result<_, graphql_orm_router_protocol::ProtocolError>>()?,
            }
        }
        GraphqlAuthorizationRequirement::SubgraphOnly { policy } => {
            AuthorizationRequirement::SubgraphOnly {
                policy: UnrepresentablePolicy {
                    code: match policy.code {
                        GraphqlUnrepresentablePolicyCode::Dynamic => {
                            UnrepresentablePolicyCode::Dynamic
                        }
                        GraphqlUnrepresentablePolicyCode::Custom => {
                            UnrepresentablePolicyCode::Custom
                        }
                        GraphqlUnrepresentablePolicyCode::Unsupported => {
                            UnrepresentablePolicyCode::Unsupported
                        }
                    },
                    detail: policy.detail.clone(),
                },
            }
        }
    })
}

struct FingerprintBuilder {
    hasher: Sha256,
    label_scratch: String,
    value_scratch: String,
}

impl FingerprintBuilder {
    fn new(domain: &str) -> Self {
        let mut builder = Self {
            hasher: Sha256::new(),
            label_scratch: String::with_capacity(64),
            value_scratch: String::with_capacity(32),
        };
        builder.part("domain", domain);
        builder
    }

    fn part(&mut self, label: &str, value: &str) {
        self.hasher.update((label.len() as u64).to_be_bytes());
        self.hasher.update(label.as_bytes());
        self.hasher.update((value.len() as u64).to_be_bytes());
        self.hasher.update(value.as_bytes());
    }

    fn part_usize(&mut self, label: &str, value: usize) {
        self.value_scratch.clear();
        write!(&mut self.value_scratch, "{value}").expect("writing to String cannot fail");
        self.hasher.update((label.len() as u64).to_be_bytes());
        self.hasher.update(label.as_bytes());
        self.hasher
            .update((self.value_scratch.len() as u64).to_be_bytes());
        self.hasher.update(self.value_scratch.as_bytes());
    }

    fn part_fmt(&mut self, label: std::fmt::Arguments<'_>, value: &str) {
        self.label_scratch.clear();
        self.label_scratch
            .write_fmt(label)
            .expect("writing to String cannot fail");
        self.hasher
            .update((self.label_scratch.len() as u64).to_be_bytes());
        self.hasher.update(self.label_scratch.as_bytes());
        self.hasher.update((value.len() as u64).to_be_bytes());
        self.hasher.update(value.as_bytes());
    }

    fn part_fmt_usize(&mut self, label: std::fmt::Arguments<'_>, value: usize) {
        self.label_scratch.clear();
        self.label_scratch
            .write_fmt(label)
            .expect("writing to String cannot fail");
        self.value_scratch.clear();
        write!(&mut self.value_scratch, "{value}").expect("writing to String cannot fail");
        self.hasher
            .update((self.label_scratch.len() as u64).to_be_bytes());
        self.hasher.update(self.label_scratch.as_bytes());
        self.hasher
            .update((self.value_scratch.len() as u64).to_be_bytes());
        self.hasher.update(self.value_scratch.as_bytes());
    }

    fn authorization(&mut self, authorization: &GraphqlAuthorizationRequirement) {
        match authorization.canonicalized() {
            GraphqlAuthorizationRequirement::Public => {
                self.part("authorization.kind", "public");
            }
            GraphqlAuthorizationRequirement::Authenticated => {
                self.part("authorization.kind", "authenticated");
            }
            GraphqlAuthorizationRequirement::AllScopes { scopes } => {
                self.part("authorization.kind", "all_scopes");
                self.part_usize("authorization.scope_count", scopes.len());
                for (index, scope) in scopes.iter().enumerate() {
                    self.part_fmt(format_args!("authorization.scope[{index}]"), scope);
                }
            }
            GraphqlAuthorizationRequirement::AnyScopes { alternatives } => {
                self.part("authorization.kind", "any_scopes");
                self.part_usize("authorization.alternative_count", alternatives.len());
                for (alternative_index, alternative) in alternatives.iter().enumerate() {
                    self.part_fmt_usize(
                        format_args!("authorization.alternative[{alternative_index}].scope_count"),
                        alternative.scopes.len(),
                    );
                    for (scope_index, scope) in alternative.scopes.iter().enumerate() {
                        self.part_fmt(
                            format_args!(
                                "authorization.alternative[{alternative_index}].scope[{scope_index}]"
                            ),
                            scope,
                        );
                    }
                }
            }
            GraphqlAuthorizationRequirement::SubgraphOnly { policy } => {
                self.part("authorization.kind", "subgraph_only");
                self.part("authorization.policy.code", policy.code.as_str());
                self.part("authorization.policy.detail", &policy.detail);
            }
        }
    }

    fn finish(self) -> String {
        format!("{:x}", self.hasher.finalize())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Macro versions through 0.95 call the implicit-description constructors.
    // Patch upgrades must preserve these bytes, even their legacy grammar.
    #[test]
    fn legacy_default_descriptions_remain_patch_compatible() {
        use GeneratedGraphqlOperationCategory::*;
        for (category, action) in [
            (List, "List"),
            (SingleRead, "Read one"),
            (Search, "Search"),
            (KeysetList, "Page through"),
            (Aggregate, "Aggregate"),
            (Create, "Create one"),
            (Upsert, "Create or update one"),
            (Update, "Update one"),
            (UpdateMany, "Update matching"),
            (Delete, "Delete one"),
            (DeleteMany, "Delete matching"),
            (Subscription, "Observe changes to"),
        ] {
            let expected = format!("{action} Record records");
            let descriptor = GeneratedGraphqlOperationDescriptor::generated_with_authorization(
                "example::Record",
                "Record",
                "records",
                "sqlite",
                GraphqlOperationKind::Mutation,
                category,
                "operation",
                vec![],
                "Record",
                "Record!",
                "shape-v1",
                GraphqlAuthorizationRequirement::default(),
            );
            assert_eq!(descriptor.description, expected);
            let descriptor =
                GeneratedGraphqlOperationDescriptor::generated_with_authorization_and_ai_policy(
                    "example::Record",
                    "Record",
                    "records",
                    "sqlite",
                    GraphqlOperationKind::Mutation,
                    category,
                    "operation",
                    vec![],
                    "Record",
                    "Record!",
                    "shape-v1",
                    GraphqlAuthorizationRequirement::default(),
                    AiMutationExecutionPolicy::Prohibited,
                );
            assert_eq!(descriptor.description, expected);
        }
    }

    fn update_descriptor() -> GeneratedGraphqlOperationDescriptor {
        GeneratedGraphqlOperationDescriptor::generated_with_authorization(
            "example::Record",
            "Record",
            "records",
            "sqlite",
            GraphqlOperationKind::Mutation,
            GeneratedGraphqlOperationCategory::Update,
            "updateRecord",
            vec![],
            "RecordResult",
            "RecordResult!",
            "shape-v1",
            GraphqlAuthorizationRequirement::default(),
        )
    }

    #[test]
    fn conditional_assurance_is_absent_by_default_and_changes_nothing_then() {
        let descriptor = update_descriptor();
        assert_eq!(descriptor.conditional_assurance(), None);
        // The Debug form is the derived one: no new member appears.
        assert!(!format!("{descriptor:?}").contains("conditional_assurance"));
    }

    #[test]
    fn conditional_assurance_lists_sorted_levels_and_binds_the_operation_fingerprint() {
        let plain = update_descriptor();
        let conditional =
            update_descriptor().with_conditional_assurance(&["write", "elevated", "write"]);
        let selection = conditional
            .conditional_assurance()
            .expect("declared selection");
        assert!(selection.is_conditional());
        assert_eq!(selection.levels(), ["elevated", "write"]);
        assert!(format!("{conditional:?}").contains("conditional_assurance"));
        assert_ne!(plain.fingerprint(), conditional.fingerprint());
        assert_ne!(
            plain.router_export_fingerprint(),
            conditional.router_export_fingerprint()
        );
        // Assurance is not a scope requirement.
        assert_eq!(
            plain.authorization_fingerprint(),
            conditional.authorization_fingerprint()
        );
        // Declaration order is not meaningful.
        assert_eq!(
            conditional.fingerprint(),
            update_descriptor()
                .with_conditional_assurance(&["elevated", "write"])
                .fingerprint()
        );
        assert_ne!(
            conditional.fingerprint(),
            update_descriptor()
                .with_conditional_assurance(&["elevated"])
                .fingerprint()
        );
    }

    #[test]
    fn conditional_assurance_applies_only_to_mutations() {
        let query = GeneratedGraphqlOperationDescriptor::generated(
            "example::Record",
            "Record",
            "records",
            "sqlite",
            GraphqlOperationKind::Query,
            GeneratedGraphqlOperationCategory::List,
            "records",
            vec![],
            "Record",
            "[Record!]!",
            "shape",
        );
        let fingerprint = query.fingerprint().to_owned();
        let query = query.with_conditional_assurance(&["elevated"]);
        assert_eq!(query.conditional_assurance(), None);
        assert_eq!(query.fingerprint(), fingerprint);
    }

    #[test]
    fn duplicate_derived_identity_is_rejected() {
        let generated = Box::leak(
            vec![GeneratedGraphqlOperationDescriptor::generated(
                "example::Record",
                "Record",
                "records",
                "sqlite",
                GraphqlOperationKind::Query,
                GeneratedGraphqlOperationCategory::List,
                "records",
                vec![],
                "Record",
                "[Record!]!",
                "shape",
            )]
            .into_boxed_slice(),
        );
        let groups = [(&*generated, true, true), (&*generated, true, true)];
        let error = GraphqlOperationCatalog::try_compose(groups).unwrap_err();
        assert_eq!(
            error,
            GraphqlOperationCatalogError::DuplicateEntityIdentity {
                identity: "example::Record",
                first_rust_type: "example::Record",
                second_rust_type: "example::Record",
            }
        );
        let panic =
            std::panic::catch_unwind(|| GraphqlOperationCatalog::compose(groups)).unwrap_err();
        assert_eq!(panic.downcast_ref::<String>(), Some(&error.to_string()));
    }

    #[test]
    fn resolved_exposure_and_catalog_order_change_fingerprints_deterministically() {
        static GENERATED: std::sync::OnceLock<Box<[GeneratedGraphqlOperationDescriptor]>> =
            std::sync::OnceLock::new();
        let generated = GENERATED.get_or_init(|| {
            vec![GeneratedGraphqlOperationDescriptor::generated(
                "example::Record",
                "Record",
                "records",
                "sqlite",
                GraphqlOperationKind::Mutation,
                GeneratedGraphqlOperationCategory::Create,
                "createRecord",
                vec![GraphqlOperationArgumentDescriptor::generated(
                    "input",
                    "GraphQLCreateRecordInput",
                    "CreateRecordInput!",
                )],
                "RecordResult",
                "RecordResult!",
                "record-shape-v1",
            )]
            .into_boxed_slice()
        });

        let exposed = GraphqlOperationCatalog::compose([(generated.as_ref(), true, true)]);
        let hidden = GraphqlOperationCatalog::compose([(generated.as_ref(), false, true)]);
        assert_eq!(exposed.fingerprint().len(), 64);
        assert_ne!(exposed.fingerprint(), hidden.fingerprint());
        assert!(
            exposed
                .resolve(GraphqlOperationKind::Mutation, "createRecord")
                .is_some()
        );
        assert!(
            hidden
                .resolve(GraphqlOperationKind::Mutation, "createRecord")
                .is_none()
        );
    }

    #[test]
    fn schema_changes_invalidate_generated_fingerprints_and_rust_location_does_not() {
        let descriptor = |entity_rust_type, schema_signature| {
            GeneratedGraphqlOperationDescriptor::generated(
                entity_rust_type,
                "Record",
                "records",
                "sqlite",
                GraphqlOperationKind::Query,
                GeneratedGraphqlOperationCategory::SingleRead,
                "record",
                vec![GraphqlOperationArgumentDescriptor::generated(
                    "id", "String", "String!",
                )],
                "Option<Record>",
                "Record",
                schema_signature,
            )
        };
        let original = descriptor("example::Record", "record-shape-v1");
        let changed_schema = descriptor("example::Record", "record-shape-v2");
        let moved_entity = descriptor("other_crate::models::Record", "record-shape-v1")
            .with_diagnostic_rust_type("other_crate::models::Record");

        assert_ne!(original.fingerprint(), changed_schema.fingerprint());
        assert_eq!(original.fingerprint(), moved_entity.fingerprint());
        assert_eq!(
            original.authorization_fingerprint(),
            moved_entity.authorization_fingerprint()
        );
        assert_eq!(
            original.router_export_fingerprint(),
            moved_entity.router_export_fingerprint()
        );
        assert_eq!(
            moved_entity.entity_rust_type(),
            "other_crate::models::Record"
        );
        assert_eq!(
            GRAPHQL_OPERATION_FINGERPRINT_ALGORITHM,
            "graphql-orm-sha256-len-v2"
        );
    }

    #[test]
    fn moving_entities_between_modules_keeps_the_catalogue_fingerprints_and_order() {
        fn group(
            rust_type: &'static str,
            entity: &'static str,
            table: &'static str,
            field: &'static str,
        ) -> &'static [GeneratedGraphqlOperationDescriptor] {
            Box::leak(Box::new([
                GeneratedGraphqlOperationDescriptor::generated(
                    rust_type,
                    entity,
                    table,
                    "sqlite",
                    GraphqlOperationKind::Query,
                    GeneratedGraphqlOperationCategory::SingleRead,
                    field,
                    vec![GraphqlOperationArgumentDescriptor::generated(
                        "id", "String", "String!",
                    )],
                    "Option<Entity>",
                    entity,
                    "shape-v1",
                ),
                GeneratedGraphqlOperationDescriptor::generated(
                    rust_type,
                    entity,
                    table,
                    "sqlite",
                    GraphqlOperationKind::Mutation,
                    GeneratedGraphqlOperationCategory::Create,
                    // Both entities share this root name, so the catalogue
                    // order between them is decided by the tie-break keys.
                    "createEntry",
                    Vec::new(),
                    "Entity",
                    entity,
                    "shape-v1",
                ),
            ]))
        }
        // Before the move `zeta::Record` sorts after `alpha::Note` by Rust
        // path; after it, `aaa::Record` sorts before. Version 1 changed both
        // the per-operation fingerprints and the catalogue order here.
        let before = GraphqlOperationCatalog::compose([
            (
                group("zeta::Record", "Record", "records", "record"),
                true,
                true,
            ),
            (group("alpha::Note", "Note", "notes", "note"), true, true),
        ]);
        let after = GraphqlOperationCatalog::compose([
            (group("alpha::Note", "Note", "notes", "note"), true, true),
            (
                group("aaa::models::Record", "Record", "records", "record"),
                true,
                true,
            ),
        ]);
        assert_eq!(before.fingerprint(), after.fingerprint());
        assert_eq!(
            before.authorization_fingerprint(),
            after.authorization_fingerprint()
        );
        assert_eq!(
            before.router_export_fingerprint(),
            after.router_export_fingerprint()
        );
        let order = |catalog: &GraphqlOperationCatalog| {
            catalog
                .operations()
                .iter()
                .map(|operation| (operation.entity_name(), operation.fingerprint().to_owned()))
                .collect::<Vec<_>>()
        };
        assert_eq!(order(&before), order(&after));

        // A real contract change is still detected.
        let renamed_table = GraphqlOperationCatalog::compose([
            (
                group("zeta::Record", "Record", "records_v2", "record"),
                true,
                true,
            ),
            (group("alpha::Note", "Note", "notes", "note"), true, true),
        ]);
        assert_ne!(before.fingerprint(), renamed_table.fingerprint());
    }

    fn authorized_descriptor(
        authorization: GraphqlAuthorizationRequirement,
    ) -> GeneratedGraphqlOperationDescriptor {
        GeneratedGraphqlOperationDescriptor::generated_with_authorization(
            "example::Record",
            "Record",
            "records",
            "sqlite",
            GraphqlOperationKind::Query,
            GeneratedGraphqlOperationCategory::SingleRead,
            "record",
            vec![GraphqlOperationArgumentDescriptor::generated(
                "id", "String", "String!",
            )],
            "Option<Record>",
            "Record",
            "record-shape-v1",
            authorization,
        )
    }

    #[test]
    fn authorization_does_not_change_the_established_generated_fingerprint() {
        let legacy = GeneratedGraphqlOperationDescriptor::generated(
            "example::Record",
            "Record",
            "records",
            "sqlite",
            GraphqlOperationKind::Query,
            GeneratedGraphqlOperationCategory::SingleRead,
            "record",
            vec![GraphqlOperationArgumentDescriptor::generated(
                "id", "String", "String!",
            )],
            "Option<Record>",
            "Record",
            "record-shape-v1",
        );
        let public = authorized_descriptor(GraphqlAuthorizationRequirement::Public);
        let scoped = authorized_descriptor(GraphqlAuthorizationRequirement::AllScopes {
            scopes: vec!["records.read".to_string()],
        });

        // Pinned `graphql-orm-sha256-len-v2` value. The version 1 value was
        // 1f5821ce9c4366dd9bb0021215c8ce056ba484cb441726cf91e6673ed6dfbda9.
        const EXISTING_FINGERPRINT: &str =
            "3cfa8d68f8ad3b67b8adf440ef39340a5e83cd1f11dbdc93111e89d52fde8762";
        assert_eq!(legacy.fingerprint(), EXISTING_FINGERPRINT);
        assert_eq!(public.fingerprint(), EXISTING_FINGERPRINT);
        assert_eq!(scoped.fingerprint(), EXISTING_FINGERPRINT);
        assert_ne!(
            public.authorization_fingerprint(),
            scoped.authorization_fingerprint()
        );
        assert_ne!(
            public.router_export_fingerprint(),
            scoped.router_export_fingerprint()
        );
    }

    #[test]
    fn authorization_canonicalization_ignores_scope_order_and_duplicates() {
        let first = authorized_descriptor(GraphqlAuthorizationRequirement::AnyScopes {
            alternatives: vec![
                GraphqlAuthorizationScopeSet::new(["records.write", "records.read"]),
                GraphqlAuthorizationScopeSet::new(["global.admin"]),
            ],
        });
        let permuted = authorized_descriptor(GraphqlAuthorizationRequirement::AnyScopes {
            alternatives: vec![
                GraphqlAuthorizationScopeSet::new(["global.admin", "global.admin"]),
                GraphqlAuthorizationScopeSet::new([
                    "records.read",
                    "records.write",
                    "records.read",
                ]),
            ],
        });

        assert_eq!(first.fingerprint(), permuted.fingerprint());
        assert_eq!(
            first.authorization_fingerprint(),
            permuted.authorization_fingerprint()
        );
        assert_eq!(
            first.router_export_fingerprint(),
            permuted.router_export_fingerprint()
        );
    }

    #[test]
    fn templated_authorization_fingerprint_binds_only_referenced_argument_contracts() {
        let descriptor = |id_type, unrelated_type| {
            GeneratedGraphqlOperationDescriptor::generated_with_authorization(
                "example::Record",
                "Record",
                "records",
                "sqlite",
                GraphqlOperationKind::Query,
                GeneratedGraphqlOperationCategory::SingleRead,
                "record",
                vec![
                    GraphqlOperationArgumentDescriptor::generated("id", "String", id_type),
                    GraphqlOperationArgumentDescriptor::generated(
                        "format",
                        "String",
                        unrelated_type,
                    ),
                ],
                "Option<Record>",
                "Record",
                "record-shape-v1",
                GraphqlAuthorizationRequirement::AllScopes {
                    scopes: vec!["records.{id}.read".to_string()],
                },
            )
        };
        let original = descriptor("String!", "String");
        let referenced_changed = descriptor("Int!", "String");
        let unrelated_changed = descriptor("String!", "Int");

        assert_ne!(
            original.authorization_fingerprint(),
            referenced_changed.authorization_fingerprint()
        );
        assert_eq!(
            original.authorization_fingerprint(),
            unrelated_changed.authorization_fingerprint()
        );
        assert_ne!(original.fingerprint(), unrelated_changed.fingerprint());
    }

    #[test]
    fn resolved_and_catalog_fingerprints_separate_policy_from_discovery() {
        static PUBLIC: std::sync::OnceLock<Box<[GeneratedGraphqlOperationDescriptor]>> =
            std::sync::OnceLock::new();
        static SCOPED: std::sync::OnceLock<Box<[GeneratedGraphqlOperationDescriptor]>> =
            std::sync::OnceLock::new();
        let public = PUBLIC.get_or_init(|| {
            vec![authorized_descriptor(
                GraphqlAuthorizationRequirement::Public,
            )]
            .into_boxed_slice()
        });
        let scoped = SCOPED.get_or_init(|| {
            vec![authorized_descriptor(
                GraphqlAuthorizationRequirement::AllScopes {
                    scopes: vec!["records.read".to_string()],
                },
            )]
            .into_boxed_slice()
        });

        let public_catalog = GraphqlOperationCatalog::compose([(public.as_ref(), true, true)]);
        let scoped_catalog = GraphqlOperationCatalog::compose([(scoped.as_ref(), true, true)]);
        assert_eq!(public_catalog.fingerprint(), scoped_catalog.fingerprint());
        assert_ne!(
            public_catalog.authorization_fingerprint(),
            scoped_catalog.authorization_fingerprint()
        );
        assert_ne!(
            public_catalog.router_export_fingerprint(),
            scoped_catalog.router_export_fingerprint()
        );

        let public_operation = &public_catalog.operations()[0];
        let scoped_operation = &scoped_catalog.operations()[0];
        assert_eq!(
            public_operation.fingerprint(),
            scoped_operation.fingerprint()
        );
        assert_ne!(
            public_operation.authorization_fingerprint(),
            scoped_operation.authorization_fingerprint()
        );
        assert_ne!(
            public_operation.router_export_fingerprint(),
            scoped_operation.router_export_fingerprint()
        );
    }

    #[cfg(feature = "router-protocol")]
    #[test]
    fn protocol_adapter_exports_only_exposed_operations_and_fixed_scopes() {
        use graphql_orm_router_protocol::{AuthorizationRequirement, RootOperationType};

        static GENERATED: std::sync::OnceLock<Box<[GeneratedGraphqlOperationDescriptor]>> =
            std::sync::OnceLock::new();
        let generated = GENERATED.get_or_init(|| {
            let authorization = GraphqlAuthorizationRequirement::AnyScopes {
                alternatives: vec![
                    GraphqlAuthorizationScopeSet::new(["records.read"]),
                    GraphqlAuthorizationScopeSet::new(["records.admin"]),
                ],
            };
            vec![
                authorized_descriptor(authorization.clone()),
                GeneratedGraphqlOperationDescriptor::generated_with_authorization(
                    "example::Record",
                    "Record",
                    "records",
                    "sqlite",
                    GraphqlOperationKind::Mutation,
                    GeneratedGraphqlOperationCategory::Create,
                    "createRecord",
                    Vec::new(),
                    "Record",
                    "Record!",
                    "record-shape-v1",
                    authorization,
                ),
            ]
            .into_boxed_slice()
        });

        let exposed = GraphqlOperationCatalog::compose([(generated.as_ref(), true, true)]);
        let operations = exposed.router_protocol_operations().unwrap();
        assert_eq!(operations.len(), 2);
        let query = operations
            .iter()
            .find(|operation| operation.root_type == RootOperationType::Query)
            .unwrap();
        assert_eq!(query.field_name, "record");
        assert!(query.arguments[0].required);
        let AuthorizationRequirement::AnyScopes { alternatives } = &query.authorization else {
            panic!("fixed any-of scopes should remain representable");
        };
        assert_eq!(alternatives.len(), 2);

        let hidden = GraphqlOperationCatalog::compose([(generated.as_ref(), false, false)]);
        // Generated queries remain exposed, while the generated mutation is
        // correctly omitted from protocol export.
        assert_eq!(hidden.router_protocol_operations().unwrap().len(), 1);
    }

    /// A router export carries the scope names, scope templates and
    /// `SubgraphOnly` text of exposed operations, and nothing of an operation
    /// the schema root omits.
    #[cfg(feature = "router-protocol")]
    #[test]
    fn protocol_export_discloses_requirements_of_exposed_operations_only() {
        let root = |kind, category, field: &'static str, authorization| {
            GeneratedGraphqlOperationDescriptor::generated_with_authorization(
                "example::Record",
                "Record",
                "records",
                "sqlite",
                kind,
                category,
                field,
                vec![GraphqlOperationArgumentDescriptor::generated(
                    "id", "String", "String!",
                )],
                "Record",
                "Record!",
                "record-shape-v1",
                authorization,
            )
        };
        let generated: &'static [GeneratedGraphqlOperationDescriptor] = Box::leak(Box::new([
            root(
                GraphqlOperationKind::Query,
                GeneratedGraphqlOperationCategory::SingleRead,
                "record",
                GraphqlAuthorizationRequirement::AllScopes {
                    scopes: vec!["records.{id}.read".into(), "records.read".into()],
                },
            ),
            root(
                GraphqlOperationKind::Query,
                GeneratedGraphqlOperationCategory::List,
                "records",
                GraphqlAuthorizationRequirement::SubgraphOnly {
                    policy: GraphqlUnrepresentablePolicy::new(
                        GraphqlUnrepresentablePolicyCode::Custom,
                        "host policy decides",
                    ),
                },
            ),
            root(
                GraphqlOperationKind::Mutation,
                GeneratedGraphqlOperationCategory::Delete,
                "deleteRecord",
                GraphqlAuthorizationRequirement::AllScopes {
                    scopes: vec!["records.purge".into()],
                },
            ),
        ]));
        let export = |mutations| {
            let catalog = GraphqlOperationCatalog::compose([(generated, mutations, true)]);
            serde_json::to_string(&catalog.router_protocol_operations().unwrap()).unwrap()
        };
        let exposed = export(true);
        for disclosed in [
            "records.{id}.read",
            "records.read",
            "host policy decides",
            "records.purge",
        ] {
            assert!(exposed.contains(disclosed), "{disclosed}");
        }
        // No backend, Rust path or schema signature is exported.
        for undisclosed in ["sqlite", "example::Record", "record-shape-v1"] {
            assert!(!exposed.contains(undisclosed), "{undisclosed}");
        }
        let hidden = export(false);
        assert!(hidden.contains("records.read"));
        assert!(!hidden.contains("records.purge"));
        assert!(!hidden.contains("deleteRecord"));
    }

    /// #207: one generated catalogue of a scoped, an authenticated-only, a
    /// public and an unsatisfiable placeholder operation.
    fn scope_matching_catalog() -> GraphqlOperationCatalog {
        static GENERATED: std::sync::OnceLock<Box<[GeneratedGraphqlOperationDescriptor]>> =
            std::sync::OnceLock::new();
        let generated = GENERATED.get_or_init(|| {
            let descriptor = |field_name, authorization| {
                GeneratedGraphqlOperationDescriptor::generated_with_authorization(
                    "example::Record",
                    "Record",
                    "records",
                    "sqlite",
                    GraphqlOperationKind::Query,
                    GeneratedGraphqlOperationCategory::SingleRead,
                    field_name,
                    Vec::new(),
                    "Option<Record>",
                    "Record",
                    "record-shape-v1",
                    authorization,
                )
            };
            vec![
                descriptor(
                    "scoped",
                    GraphqlAuthorizationRequirement::AnyScopes {
                        alternatives: vec![
                            GraphqlAuthorizationScopeSet::new(["org.records.read"]),
                            GraphqlAuthorizationScopeSet::new(["org.records.write", "org.audit"]),
                        ],
                    },
                ),
                descriptor("signedIn", GraphqlAuthorizationRequirement::Authenticated),
                descriptor("open", GraphqlAuthorizationRequirement::Public),
                descriptor(
                    "placeholder",
                    GraphqlAuthorizationRequirement::unsatisfiable(),
                ),
            ]
            .into_boxed_slice()
        });
        GraphqlOperationCatalog::compose([(generated.as_ref(), true, true)])
    }

    fn operation<'a>(
        catalog: &'a GraphqlOperationCatalog,
        field_name: &str,
    ) -> &'a GraphqlResolverOperationDescriptor {
        catalog
            .operations()
            .iter()
            .find(|operation| operation.field_name() == field_name)
            .unwrap()
    }

    #[test]
    fn scope_matching_defaults_to_exact_and_host_custom_binds_only_scoped_operations() {
        let exact = scope_matching_catalog();
        assert_eq!(exact.scope_matching(), GraphqlScopeMatchingMode::Exact);
        assert!(
            exact
                .operations()
                .iter()
                .all(|operation| operation.scope_matching() == GraphqlScopeMatchingMode::Exact)
        );
        assert_eq!(
            exact
                .clone()
                .with_scope_matching(GraphqlScopeMatchingMode::Exact),
            exact
        );

        let host = exact
            .clone()
            .with_scope_matching(GraphqlScopeMatchingMode::HostCustom);
        assert_eq!(host.scope_matching(), GraphqlScopeMatchingMode::HostCustom);
        // Same declarations, same discovery identity.
        assert_eq!(host.fingerprint(), exact.fingerprint());
        assert_ne!(
            host.authorization_fingerprint(),
            exact.authorization_fingerprint()
        );
        assert_ne!(
            host.router_export_fingerprint(),
            exact.router_export_fingerprint()
        );
        let scoped = operation(&host, "scoped");
        assert_eq!(
            scoped.scope_matching(),
            GraphqlScopeMatchingMode::HostCustom
        );
        assert_eq!(
            scoped.authorization(),
            operation(&exact, "scoped").authorization()
        );
        assert_ne!(
            scoped.authorization_fingerprint(),
            operation(&exact, "scoped").authorization_fingerprint()
        );
        for unaffected in ["signedIn", "open", "placeholder"] {
            assert_eq!(
                operation(&host, unaffected).scope_matching(),
                GraphqlScopeMatchingMode::Exact,
                "{unaffected}"
            );
            assert_eq!(
                operation(&host, unaffected).authorization_fingerprint(),
                operation(&exact, unaffected).authorization_fingerprint(),
                "{unaffected}"
            );
        }

        assert_eq!(
            host.with_scope_matching(GraphqlScopeMatchingMode::Exact),
            exact
        );
    }

    #[test]
    fn scope_matching_mode_has_stable_wire_names() {
        assert_eq!(
            serde_json::to_value(GraphqlScopeMatchingMode::Exact).unwrap(),
            serde_json::json!("exact")
        );
        assert_eq!(
            serde_json::to_value(GraphqlScopeMatchingMode::HostCustom).unwrap(),
            serde_json::json!("host_custom")
        );
        assert_eq!(
            serde_json::from_value::<GraphqlScopeMatchingMode>(serde_json::json!("host_custom"))
                .unwrap(),
            GraphqlScopeMatchingMode::HostCustom
        );
        assert!(
            serde_json::from_value::<GraphqlScopeMatchingMode>(serde_json::json!("prefix"))
                .is_err()
        );
        assert_eq!(
            GraphqlScopeMatchingMode::default(),
            GraphqlScopeMatchingMode::Exact
        );
        assert_eq!(GraphqlScopeMatchingMode::HostCustom.as_str(), "host_custom");
    }

    /// A router compares scope strings itself, so a host-matched requirement
    /// must never reach it as scopes: it is exported as subgraph-owned custom
    /// policy, which the router neither infers nor refuses permission from.
    #[cfg(feature = "router-protocol")]
    #[test]
    fn host_custom_scope_requirements_export_as_subgraph_owned_policy() {
        use graphql_orm_router_protocol::{AuthorizationRequirement, UnrepresentablePolicyCode};

        let exact = scope_matching_catalog();
        let host = exact
            .clone()
            .with_scope_matching(GraphqlScopeMatchingMode::HostCustom);
        let authorization = |catalog: &GraphqlOperationCatalog, field_name: &str| {
            catalog
                .router_protocol_operations()
                .unwrap()
                .into_iter()
                .find(|operation| operation.field_name == field_name)
                .unwrap()
                .authorization
        };

        assert!(matches!(
            authorization(&exact, "scoped"),
            AuthorizationRequirement::AnyScopes { .. }
        ));
        let AuthorizationRequirement::SubgraphOnly { policy } = authorization(&host, "scoped")
        else {
            panic!("a host-matched scope requirement must not export as scopes");
        };
        assert_eq!(policy.code, UnrepresentablePolicyCode::Custom);
        assert_eq!(policy.detail, GRAPHQL_HOST_CUSTOM_SCOPE_MATCHING_DETAIL);
        assert!(
            host.router_protocol_operations()
                .unwrap()
                .iter()
                .all(|operation| !matches!(
                    &operation.authorization,
                    AuthorizationRequirement::AnyScopes { .. }
                ) || operation.field_name == "placeholder")
        );
        for unaffected in ["signedIn", "open", "placeholder"] {
            assert_eq!(
                authorization(&host, unaffected),
                authorization(&exact, unaffected),
                "{unaffected}"
            );
        }
        // The placeholder stays unsatisfiable for every router.
        assert_eq!(
            authorization(&host, "placeholder"),
            AuthorizationRequirement::AllScopes {
                scopes: vec![
                    graphql_orm_router_protocol::ScopeTemplate::parse(GRAPHQL_UNSATISFIABLE_SCOPE)
                        .unwrap()
                ],
            }
        );
    }
}

mod receiver;
pub use receiver::*;
