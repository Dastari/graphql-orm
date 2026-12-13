use super::*;
use crate::{db::Database, graphql::orm::*};
use async_graphql::{dynamic::*, extensions::ExtensionFactory};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// Supported runtime read backend; unsupported decoder capabilities fail before I/O.
pub trait RuntimeReadBackend: OrmBackend + RuntimeRowDecoder {}
impl<B: OrmBackend + RuntimeRowDecoder> RuntimeReadBackend for B {}

/// Schema naming and cursor privacy options.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct RuntimeGraphqlOptions {
    /// Text prepended to each collection's API type name to form its GraphQL object
    /// type name. Empty by default; use it to keep the type names of several installed
    /// modules apart. A clash is reported as `name_collision`.
    pub type_prefix: String,
    pub(super) live_source: Option<super::live::Source>,
    /// Per-collection override of the root query field name. A collection without an
    /// entry uses its plural API name with the first letter lowercased. An id that is
    /// not in the schema makes [`RuntimeGraphqlModule::compile`] fail with
    /// `invalid_composition`.
    pub root_names: BTreeMap<CollectionId, String>,
    /// Cursor privacy profile; defaults to [`RuntimeCursorProfile::AuthenticatedEncryption`].
    pub cursor_profile: RuntimeCursorProfile,
    pub(super) mutations: Option<RuntimeGraphqlMutationOptions>,
    pub(super) projections: BTreeMap<FieldId, super::projection::ProjectorRef>,
    pub(super) scalar_formats: Vec<(RuntimeFormatNamespace, std::ops::RangeInclusive<u16>)>,
    pub(super) relation_filters: RelationFilterOptions,
    pub(super) search_limits: crate::graphql::orm::RuntimeSearchLimits,
    pub(super) legacy_int_identities: bool,
}
/// Default bound on relation predicates in one GraphQL operation.
pub const RUNTIME_GRAPHQL_DEFAULT_MAX_RELATION_FILTERS: usize = 16;
/// Default bound on relation predicate nesting (relation hops) in one `where`.
pub const RUNTIME_GRAPHQL_DEFAULT_MAX_RELATION_FILTER_DEPTH: usize = 3;
#[derive(Clone, Debug, Default)]
pub(super) struct RelationFilterOptions {
    pub enabled: bool,
    /// `None` admits every relation; otherwise only the listed relations.
    pub relations: Option<BTreeSet<RelationId>>,
    /// `(max per operation, max nesting depth)`; defaults when `None`.
    pub limits: Option<(usize, usize)>,
}
impl RelationFilterOptions {
    pub fn admits(&self, relation: &RelationId) -> bool {
        self.enabled
            && self
                .relations
                .as_ref()
                .is_none_or(|relations| relations.contains(relation))
    }
    pub fn max_filters(&self) -> usize {
        self.limits
            .map_or(RUNTIME_GRAPHQL_DEFAULT_MAX_RELATION_FILTERS, |l| l.0)
    }
    pub fn max_depth(&self) -> usize {
        self.limits
            .map_or(RUNTIME_GRAPHQL_DEFAULT_MAX_RELATION_FILTER_DEPTH, |l| l.1)
    }
}
impl RuntimeGraphqlOptions {
    /// Bound every `search` input: query bytes and tokens. Defaults to 256
    /// bytes and 32 tokens.
    pub fn with_search_limits(mut self, limits: crate::graphql::orm::RuntimeSearchLimits) -> Self {
        self.search_limits = limits;
        self
    }

    /// Accept relation predicates on every relation: `{is, isNot}` on to-one and
    /// `{some, none, every}` on to-many relations, through generated
    /// `…ToOneFilter`/`…ToManyFilter` inputs in each `…WhereInput`. Each predicate
    /// lowers to a correlated `EXISTS`. Its target layer is authorized with
    /// [`RuntimeReadPurpose::RelationFilter`](super::RuntimeReadPurpose) and the
    /// grant is applied inside the subquery. Off by default, which keeps the SDL
    /// unchanged. Mutation `expected` conditions never accept relation predicates.
    /// See [`Self::with_relation_filters_for`] and [`Self::with_relation_filter_limits`].
    pub fn with_relation_filters(mut self) -> Self {
        self.relation_filters.enabled = true;
        self.relation_filters.relations = None;
        self
    }

    /// Accept relation predicates only on the listed relations (stable IDs).
    /// Compilation rejects unknown relations.
    pub fn with_relation_filters_for(
        mut self,
        relations: impl IntoIterator<Item = RelationId>,
    ) -> Self {
        self.relation_filters.enabled = true;
        self.relation_filters.relations = Some(relations.into_iter().collect());
        self
    }

    /// Bound relation predicates per GraphQL operation (default
    /// [`RUNTIME_GRAPHQL_DEFAULT_MAX_RELATION_FILTERS`]) and their nesting depth in
    /// relation hops (default [`RUNTIME_GRAPHQL_DEFAULT_MAX_RELATION_FILTER_DEPTH`]).
    /// Each predicate is one correlated subquery and one target-layer authorization.
    /// Exceeding either fails the operation with `cost_exceeded` before any I/O.
    pub fn with_relation_filter_limits(mut self, max_filters: usize, max_depth: usize) -> Self {
        self.relation_filters.limits = Some((max_filters, max_depth));
        self
    }

    /// Serve one formatted field through a reviewed projector, keyed by its stable
    /// field ID. Compilation rejects unknown, unformatted, key or incompatible fields.
    pub fn project_field(
        mut self,
        field: FieldId,
        projector: Arc<dyn super::RuntimeFieldProjector>,
    ) -> Self {
        self.projections
            .insert(field, super::projection::ProjectorRef(projector));
        self
    }

    /// Explicitly serve fields of a format namespace and version range as their
    /// plain stored scalar, with SDL identical to an unformatted field.
    pub fn scalar_format(
        mut self,
        namespace: RuntimeFormatNamespace,
        versions: std::ops::RangeInclusive<u16>,
    ) -> Self {
        self.scalar_formats.push((namespace, versions));
        self
    }

    /// Serve 64-bit identity values as `RuntimeInt64` strings. This is the
    /// default since the breaking release, so the call changes nothing; it
    /// undoes [`Self::with_legacy_int_identities`].
    ///
    /// The managed `RecordVersion` field and integer keys of collections with
    /// live subscriptions (the `…Changed` `keys` argument, `…KeyInput`
    /// members, and the event `id` and `key` members) are typed
    /// `RuntimeInt64`, and sent and accepted as decimal strings, like every
    /// other runtime 64-bit integer. A JSON number is refused as input for
    /// these keys. `NodeId` values are unaffected.
    pub fn with_int64_identity_strings(mut self) -> Self {
        self.legacy_int_identities = false;
        self
    }

    /// Serve `RecordVersion` and integer live keys as GraphQL `Int` JSON
    /// numbers, as releases before the breaking release did.
    ///
    /// GraphQL `Int` is a 32-bit type, and a browser reads a JSON number as a
    /// double, so a value above 2^53 arrives changed and an event for such a
    /// key cannot be matched to its record. Use this only to keep an existing
    /// SDL and its fingerprints while clients move to the string form.
    pub fn with_legacy_int_identities(mut self) -> Self {
        self.legacy_int_identities = true;
        self
    }

    /// Enable typed runtime mutations explicitly; reads remain the default.
    pub fn with_mutations(mut self, options: RuntimeGraphqlMutationOptions) -> Self {
        self.mutations = Some(options);
        self
    }

    /// Select cursor privacy explicitly. The default requires authenticated encryption.
    pub fn with_cursor_profile(mut self, profile: RuntimeCursorProfile) -> Self {
        self.cursor_profile = profile;
        self
    }
}
/// Hard schema and execution bounds. Hosts may lower these limits.
#[derive(Clone, Copy, Debug)]
pub struct RuntimeGraphqlLimits {
    /// Most GraphQL type names the composed schema may register, built-in scalars
    /// included. Exceeding it is reported as `name_collision`.
    pub max_types: usize,
    /// Longest registered type name, in bytes.
    pub max_name_bytes: usize,
    /// Largest generated runtime schema description, in bytes, a module may have when
    /// it is installed. Exceeding it is reported as `cost_exceeded`.
    pub max_schema_bytes: usize,
    /// Longest GraphQL request document, in bytes. A longer request is refused with
    /// `cost_exceeded` before parsing.
    pub max_query_bytes: usize,
    /// Largest total size of a request's variables, in bytes, counting names, string,
    /// enum and binary lengths and a fixed amount for other values. A larger set is
    /// refused with `cost_exceeded`. Also the longest accepted `NodeId`.
    pub max_variable_bytes: usize,
    /// Most nodes (values, list items and object entries) in a request's variables.
    pub max_variable_nodes: usize,
    /// Deepest nesting allowed in a query, in selection sets, and in variable values.
    /// Deeper requests are refused with `cost_exceeded` or by the GraphQL depth limit.
    pub max_depth: usize,
    /// Largest query complexity in selections, also the limit on built-in directives
    /// per field.
    pub max_selections: usize,
    /// Most database statements one operation may be estimated to need. The estimate
    /// counts one statement per layer plus one for each requested count.
    pub max_statements: usize,
    /// Most rows (parents times page size) one operation may be estimated to
    /// materialize.
    pub max_materialized_nodes: usize,
    /// Largest serialized response, in bytes. A larger response fails with
    /// `cost_exceeded` instead of being returned.
    pub max_response_bytes: usize,
    /// Most cursor seal and open calls one operation may make.
    pub max_crypto_calls: usize,
    /// Bounds on filters, ordering, paging and cursors of runtime reads.
    pub query: RuntimeQueryLimits,
    /// Bounds on relation loading.
    pub relation: RuntimeRelationLimits,
    /// Bounds on runtime scalar text, decoded bytes and JSON.
    pub scalars: RuntimeScalarLimits,
    /// Bounds on host-projected fields.
    pub projection: super::RuntimeProjectionLimits,
}
impl Default for RuntimeGraphqlLimits {
    fn default() -> Self {
        Self {
            max_types: 4096,
            max_name_bytes: 128,
            max_schema_bytes: 4 * 1024 * 1024,
            max_query_bytes: 64 * 1024,
            max_variable_bytes: 256 * 1024,
            max_variable_nodes: 8192,
            max_depth: 20,
            max_selections: 1024,
            max_statements: 64,
            max_materialized_nodes: 10_000,
            max_response_bytes: 8 * 1024 * 1024,
            max_crypto_calls: 20_000,
            query: Default::default(),
            relation: Default::default(),
            scalars: Default::default(),
            projection: Default::default(),
        }
    }
}
impl RuntimeGraphqlLimits {
    pub(super) fn restricted_by(mut self, other: Self) -> Self {
        macro_rules! bound { ($($field:ident),*) => { $(self.$field = self.$field.min(other.$field);)* }; }
        bound!(
            max_types,
            max_name_bytes,
            max_schema_bytes,
            max_query_bytes,
            max_variable_bytes,
            max_variable_nodes,
            max_depth,
            max_selections,
            max_statements,
            max_materialized_nodes,
            max_response_bytes,
            max_crypto_calls
        );
        macro_rules! nested { ($part:ident; $($field:ident),*) => { $(self.$part.$field = self.$part.$field.min(other.$part.$field);)* }; }
        nested!(query; max_predicate_depth, max_predicate_nodes, max_values_per_list, max_bind_parameters, max_order_terms,
            max_projection_fields, default_page_size, max_page_size, max_cursor_bytes, max_cursor_values);
        nested!(relation; max_parents, max_key_arity, max_page_size, max_bind_parameters, max_cursor_bytes, max_compatible_groups);
        nested!(scalars; max_text_bytes, max_decoded_bytes, max_json_depth, max_json_nodes);
        self.projection = self.projection.restricted_by(other.projection);
        self
    }
}
/// Checked upper-bound admission estimate, not a bound on database scan rows.
#[derive(Clone, Copy, Debug, Default)]
pub struct RuntimeGraphqlCost {
    /// Database statements estimated for the operation: one per read layer, plus one
    /// for a requested count.
    pub statements: usize,
    /// Rows estimated to be materialized: parents times page size.
    pub materialized_nodes: usize,
    /// Cursor seal and open calls estimated: one per row and one per parent when
    /// cursors are protected, otherwise none.
    pub crypto_calls: usize,
    /// Batched relation layers whose parents are loaded together.
    pub relation_groups: usize,
    /// Host projector calls; one per projected field per batched layer.
    pub projection_calls: usize,
}
impl RuntimeGraphqlCost {
    /// Conservative root-page admission estimate, including one possible resume.
    pub fn for_root_page(
        size: usize,
        count: bool,
        protected: bool,
    ) -> Result<Self, RuntimeGraphqlError> {
        let mut cost = Self::for_relation_layer(1, size, count, protected)?;
        cost.relation_groups = 0;
        Ok(cost)
    }
    /// One bounded batched layer; this does not estimate database scanned rows.
    pub fn for_relation_layer(
        parents: usize,
        size: usize,
        count: bool,
        protected: bool,
    ) -> Result<Self, RuntimeGraphqlError> {
        let overflow = || RuntimeGraphqlError::new("cost_exceeded");
        let nodes = parents.checked_mul(size).ok_or_else(overflow)?;
        Ok(Self {
            statements: if parents == 0 {
                0
            } else {
                1 + usize::from(count)
            },
            materialized_nodes: nodes,
            crypto_calls: if protected {
                nodes.checked_add(parents).ok_or_else(overflow)?
            } else {
                0
            },
            relation_groups: usize::from(parents != 0),
            projection_calls: 0,
        })
    }
    pub(super) fn admit(self, limits: RuntimeGraphqlLimits) -> Result<(), RuntimeGraphqlError> {
        if self.statements > limits.max_statements
            || self.materialized_nodes > limits.max_materialized_nodes
            || self.crypto_calls > limits.max_crypto_calls
            || self.relation_groups > limits.relation.max_compatible_groups
            || self.projection_calls > limits.projection.max_calls
        {
            return Err(RuntimeGraphqlError::new("cost_exceeded"));
        }
        Ok(())
    }
    /// Add independent roots/layers without wrapping admission counters.
    pub fn checked_add(self, other: Self) -> Result<Self, RuntimeGraphqlError> {
        let overflow = || RuntimeGraphqlError::new("cost_exceeded");
        Ok(Self {
            statements: self
                .statements
                .checked_add(other.statements)
                .ok_or_else(overflow)?,
            materialized_nodes: self
                .materialized_nodes
                .checked_add(other.materialized_nodes)
                .ok_or_else(overflow)?,
            crypto_calls: self
                .crypto_calls
                .checked_add(other.crypto_calls)
                .ok_or_else(overflow)?,
            relation_groups: self
                .relation_groups
                .checked_add(other.relation_groups)
                .ok_or_else(overflow)?,
            projection_calls: self
                .projection_calls
                .checked_add(other.projection_calls)
                .ok_or_else(overflow)?,
        })
    }
}
/// Immutable module metadata; contains no authority or catalog state.
#[derive(Clone, Debug)]
pub struct RuntimeGraphqlDescriptor {
    pub(super) names: BTreeSet<String>,
    cost: RuntimeGraphqlCost,
}
impl RuntimeGraphqlDescriptor {
    /// Names of the GraphQL types this module registers, in sorted order.
    pub fn type_names(&self) -> impl Iterator<Item = &str> {
        self.names.iter().map(String::as_str)
    }
    /// One default 50-row root connection including its optional count.
    /// Nested layers/aliases require additional admission estimates.
    pub fn cost_metadata(&self) -> RuntimeGraphqlCost {
        self.cost
    }
}
/// Safe compilation diagnostics. No physical names or caller values are rendered.
#[derive(Clone, Debug)]
pub struct RuntimeGraphqlDiagnostics(pub Vec<RuntimeGraphqlError>);
impl std::fmt::Display for RuntimeGraphqlDiagnostics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("runtime_graphql_compilation_failed")
    }
}
impl std::error::Error for RuntimeGraphqlDiagnostics {}
impl From<RuntimeGraphqlError> for RuntimeGraphqlDiagnostics {
    fn from(e: RuntimeGraphqlError) -> Self {
        Self(vec![e])
    }
}

/// Compiled runtime module, ready for checked installation.
#[derive(Clone)]
pub struct RuntimeGraphqlModule {
    pub(super) schema: Arc<ValidatedRuntimeSchema>,
    pub(super) options: Arc<RuntimeGraphqlOptions>,
    descriptor: Arc<RuntimeGraphqlDescriptor>,
    pub(super) projections: Arc<BTreeMap<FieldId, Arc<super::projection::ProjectionBinding>>>,
}
pub(super) fn valid_name(name: &str, upper: bool) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with("__")
        && name.bytes().all(|b| b.is_ascii_alphanumeric())
        && name.as_bytes()[0].is_ascii_alphabetic()
        && if upper {
            name.as_bytes()[0].is_ascii_uppercase()
        } else {
            name.as_bytes()[0].is_ascii_lowercase()
        }
}
impl RuntimeGraphqlModule {
    /// Validate `schema` and `options` and build a module. Fails with a diagnostic
    /// code such as `repository_only_schema`, `cost_exceeded` (more than 512
    /// collections, more than 1024 fields or 128 relations in one collection, or a
    /// schema larger than the default byte bound), `name_collision`, or
    /// `invalid_composition` (for example a root-name override for an unknown
    /// collection). Compilation reads no database and grants no access.
    pub fn compile(
        schema: Arc<ValidatedRuntimeSchema>,
        options: RuntimeGraphqlOptions,
    ) -> Result<Self, RuntimeGraphqlDiagnostics> {
        if schema.schema().repository_only {
            return Err(RuntimeGraphqlError::new("repository_only_schema").into());
        }
        let cost = RuntimeGraphqlCost::for_root_page(
            50,
            true,
            options.cursor_profile == RuntimeCursorProfile::AuthenticatedEncryption,
        )?;
        let projections =
            super::projection::compile(&schema, &options.projections, &options.scalar_formats)?;
        let mut module = Self {
            schema,
            options: Arc::new(options),
            descriptor: Arc::new(RuntimeGraphqlDescriptor {
                names: BTreeSet::new(),
                cost,
            }),
            projections: Arc::new(projections),
        };
        if module.schema.schema().collections.len() > 512 {
            return Err(RuntimeGraphqlError::new("cost_exceeded").into());
        }
        bounded_schema(
            &module.schema,
            RuntimeGraphqlLimits::default().max_schema_bytes,
        )?;
        let mut roots = BTreeSet::new();
        for c in &module.schema.schema().collections {
            if c.fields.len() > 1024 || c.relations.len() > 128 {
                return Err(RuntimeGraphqlError::new("cost_exceeded").into());
            }
            if c.fields
                .iter()
                .any(|f| f.filterable && matches!(f.api_name.as_str(), "and" | "or" | "not"))
                || c.relations.iter().any(|r| {
                    module.options.relation_filters.admits(&r.id)
                        && matches!(r.api_name.as_str(), "and" | "or" | "not")
                })
            {
                return Err(RuntimeGraphqlError::new("name_collision").into());
            }

            let handle = module.schema.resolve_collection(&c.id).map_err(|_| {
                RuntimeGraphqlDiagnostics::from(RuntimeGraphqlError::new("invalid_composition"))
            })?;
            module
                .schema
                .runtime_order(&handle, None, RuntimeQueryLimits::default())
                .map_err(|e| {
                    RuntimeGraphqlDiagnostics::from(RuntimeGraphqlError::new(e.code().as_str()))
                })?;
            if !valid_name(&module.object_name(c), true)
                || !valid_name(&module.root_name(c), false)
                || !roots.insert(module.root_name(c))
            {
                return Err(RuntimeGraphqlError::new("name_collision").into());
            }
            let mut fields = BTreeSet::new();
            for name in c
                .fields
                .iter()
                .map(|f| &f.api_name)
                .chain(c.relations.iter().map(|r| &r.api_name))
            {
                if !valid_name(name, false) || !fields.insert(name) {
                    return Err(RuntimeGraphqlError::new("invalid_composition").into());
                }
            }
            for suffix in [
                "",
                "WhereInput",
                "OrderInput",
                "OrderField",
                "Connection",
                "Edge",
            ] {
                let name = format!("{}{suffix}", module.object_name(c));
                if !valid_name(&name, true)
                    || !Arc::make_mut(&mut module.descriptor).names.insert(name)
                {
                    return Err(RuntimeGraphqlError::new("name_collision").into());
                }
            }
        }
        if module
            .options
            .relation_filters
            .relations
            .as_ref()
            .is_some_and(|relations| {
                relations.iter().any(|id| {
                    !module
                        .schema
                        .schema()
                        .collections
                        .iter()
                        .any(|c| c.relations.iter().any(|r| &r.id == id))
                })
            })
        {
            return Err(RuntimeGraphqlError::new("invalid_composition").into());
        }
        for name in super::schema::relation_filter_names(&module) {
            if !valid_name(&name, true) || !Arc::make_mut(&mut module.descriptor).names.insert(name)
            {
                return Err(RuntimeGraphqlError::new("name_collision").into());
            }
        }
        let mut mutation_roots = BTreeSet::new();
        for c in &module.schema.schema().collections {
            for root in super::mutation::roots(&module, c) {
                if !mutation_roots.insert(root.name) {
                    return Err(RuntimeGraphqlError::new("name_collision").into());
                }
            }
        }
        for c in &module.schema.schema().collections {
            for name in super::mutation::type_names(&module, c) {
                if !valid_name(&name, true)
                    || !Arc::make_mut(&mut module.descriptor).names.insert(name)
                {
                    return Err(RuntimeGraphqlError::new("name_collision").into());
                }
            }
        }
        // Projected objects are host-named and may be shared across modules, but
        // never shadow a generated type of this module.
        if module.projections.values().any(|binding| {
            module
                .descriptor
                .names
                .contains(binding.contract.object.name())
        }) {
            return Err(RuntimeGraphqlError::new("name_collision").into());
        }
        // Validate representable input objects before publication.
        let _ = super::mutation::types(&module)?;
        if module.options.root_names.keys().any(|id| {
            !module
                .schema
                .schema()
                .collections
                .iter()
                .any(|c| &c.id == id)
        }) {
            return Err(RuntimeGraphqlError::new("invalid_composition").into());
        }
        Ok(module)
    }
    /// Metadata describing the module without any authority.
    pub fn descriptor(&self) -> &RuntimeGraphqlDescriptor {
        &self.descriptor
    }
    /// Relation predicate quantifiers this module accepts for a relation: none
    /// unless relation filters admit it, else those of its cardinality.
    pub fn relation_filter_quantifiers(
        &self,
        relation: &RelationId,
    ) -> &'static [RuntimeRelationQuantifier] {
        let cardinality = self
            .schema
            .schema()
            .collections
            .iter()
            .flat_map(|c| &c.relations)
            .find(|r| &r.id == relation && r.join.is_none())
            .map(|r| r.cardinality);
        match cardinality {
            Some(_) if !self.options.relation_filters.admits(relation) => &[],
            Some(RelationCardinality::One) => &[
                RuntimeRelationQuantifier::Is,
                RuntimeRelationQuantifier::IsNot,
            ],
            Some(RelationCardinality::Many) => &[
                RuntimeRelationQuantifier::Some,
                RuntimeRelationQuantifier::None,
                RuntimeRelationQuantifier::Every,
            ],
            None => &[],
        }
    }
    pub(super) fn projection(
        &self,
        field: &FieldId,
    ) -> Option<&Arc<super::projection::ProjectionBinding>> {
        self.projections.get(field)
    }
    /// Scalar of the managed `RecordVersion` field.
    pub(super) fn record_version_scalar(&self) -> &'static str {
        if self.options.legacy_int_identities {
            "Int"
        } else {
            super::scalar::name(RuntimeValueKind::Integer)
        }
    }
    pub(super) fn object_name(&self, c: &RuntimeCollection) -> String {
        format!("{}{}", self.options.type_prefix, c.api_type_name)
    }
    pub(super) fn root_name(&self, c: &RuntimeCollection) -> String {
        self.options
            .root_names
            .get(&c.id)
            .cloned()
            .unwrap_or_else(|| {
                let mut name = c.api_plural_name.clone();
                if let Some(first) = name.get_mut(..1) {
                    first.make_ascii_lowercase();
                }
                name
            })
    }
}

type HostResolver = Arc<dyn for<'a> Fn(ResolverContext<'a>) -> FieldFuture<'a> + Send + Sync>;

/// Root field whose actual name is checked by the composer.
///
/// Its resolver runs only after the installed
/// [`AssuranceEnforcement`](crate::graphql::assurance::AssuranceEnforcement)
/// admits the field's own root coordinate.
pub struct RuntimeHostField {
    pub(super) name: String,
    ty: TypeRef,
    resolver: HostResolver,
    arguments: Vec<(String, InputValue)>,
    /// Argument defaults, checked against the scalar input bounds when the
    /// field is added: async-graphql validates request values, not defaults.
    defaults: Vec<(TypeRef, async_graphql::Value)>,
    semantic: Option<GraphqlSemanticOperationDescriptor>,
}
impl RuntimeHostField {
    /// Describe a root field called `name` of type `ty`, answered by `resolver`. The
    /// composer checks the name when the field is added. The resolver runs only after
    /// the installed assurance enforcement admits this root.
    pub fn new<F>(name: impl Into<String>, ty: TypeRef, resolver: F) -> Self
    where
        F: for<'a> Fn(ResolverContext<'a>) -> FieldFuture<'a> + Send + Sync + 'static,
    {
        Self {
            name: name.into(),
            ty,
            resolver: Arc::new(resolver),
            arguments: Vec::new(),
            defaults: Vec::new(),
            semantic: None,
        }
    }
    /// Add a checked host argument without exposing the root field's name.
    pub fn argument(
        mut self,
        name: impl Into<String>,
        ty: TypeRef,
        default: Option<async_graphql::Value>,
    ) -> Result<Self, RuntimeGraphqlError> {
        let name = name.into();
        if !valid_name(&name, false) || self.arguments.iter().any(|(known, _)| known == &name) {
            return Err(RuntimeGraphqlError::new("name_collision"));
        }
        let mut input = InputValue::new(&name, ty.clone());
        if let Some(default) = default {
            self.defaults.push((ty, default.clone()));
            input = input.default_value(default);
        }
        self.arguments.push((name, input));
        Ok(self)
    }
    /// Describe this root for the semantic catalogue. The descriptor's
    /// description and argument descriptions become the SDL descriptions, so
    /// GraphQL and the catalogue carry one text. Its field name and argument
    /// names must match this field exactly; the operation kind is checked when
    /// the field is added to a root.
    pub fn semantic(
        mut self,
        descriptor: GraphqlSemanticOperationDescriptor,
    ) -> Result<Self, RuntimeGraphqlError> {
        let declared = descriptor
            .arguments
            .iter()
            .map(|argument| argument.graphql_name.as_str())
            .collect::<BTreeSet<_>>();
        let actual = self
            .arguments
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<BTreeSet<_>>();
        if descriptor.field_name != self.name
            || declared != actual
            || declared.len() != descriptor.arguments.len()
        {
            return Err(RuntimeGraphqlError::new("invalid_semantic_catalog"));
        }
        self.semantic = Some(descriptor);
        Ok(self)
    }
    /// The finished field and its descriptor, checked against a root kind.
    pub(super) fn into_parts(
        self,
        kind: GraphqlOperationKind,
        limits: RuntimeScalarLimits,
    ) -> Result<(String, Field, Option<GraphqlSemanticOperationDescriptor>), RuntimeGraphqlError>
    {
        // A runtime scalar default is input the request never validates.
        if !self
            .defaults
            .iter()
            .all(|(ty, value)| super::scalar::input_default_valid(ty, value, limits))
        {
            return Err(RuntimeGraphqlError::new("invalid_composition"));
        }
        if self.semantic.as_ref().is_some_and(|d| d.kind != kind) {
            return Err(RuntimeGraphqlError::new("invalid_semantic_catalog"));
        }
        let resolver = self.resolver;
        let root = self.name.clone();
        let mut field = Field::new(&self.name, self.ty, move |ctx| {
            let field = ctx.field();
            let key = field.alias().unwrap_or(field.name());
            // Host query and mutation roots run only in an operation the request
            // guard prepared, like every ORM root: over `execute_stream` they
            // would otherwise skip the assurance pre-pass.
            let admitted =
                crate::graphql::assurance::enforce_operation_assurance(ctx.ctx, kind, &root)
                    .and_then(|()| super::execution::Results::prepared(&ctx))
                    .and_then(|results| results.admit(key));
            match admitted {
                Ok(()) => resolver(ctx),
                Err(error) => {
                    FieldFuture::new(async move { Err::<Option<FieldValue<'static>>, _>(error) })
                }
            }
        });
        if let Some(descriptor) = &self.semantic {
            field = field.description(&descriptor.description);
        }
        for (name, mut input) in self.arguments {
            if let Some(argument) = self.semantic.as_ref().and_then(|d| {
                d.arguments
                    .iter()
                    .find(|argument| argument.graphql_name == name)
            }) {
                input = input.description(&argument.description);
            }
            field = field.argument(input);
        }
        Ok((self.name, field, self.semantic))
    }
}
/// Semantic catalogue state collected during composition.
#[derive(Default)]
pub(super) struct SemanticParts {
    pub(super) entities: Vec<GraphqlEntitySemanticMetadata>,
    pub(super) operations: Vec<GraphqlSemanticOperationDescriptor>,
    pub(super) undescribed: bool,
    pub(super) subscription_described: bool,
}
impl SemanticParts {
    pub(super) fn root(&mut self, descriptor: Option<GraphqlSemanticOperationDescriptor>) {
        match descriptor {
            Some(descriptor) => self.operations.push(descriptor),
            None => self.undescribed = true,
        }
    }
}
/// Checked dynamic composition. It never accepts an opaque raw builder callback.
pub struct RuntimeGraphqlComposer<B: RuntimeReadBackend> {
    pub(super) database: Database<B>,
    pub(super) mutation: Option<Object>,
    pub(super) mutation_name: Option<String>,
    pub(super) mutation_roots: BTreeSet<String>,
    pub(super) mutation_fields: Option<super::mutation::FieldFactory>,
    query: Object,
    query_name: String,
    subscription_name: Option<String>,
    subscription: Option<Subscription>,
    pending_live: Vec<(RuntimeGraphqlModule, RuntimeCollection)>,
    live_roots: BTreeSet<String>,
    actions: Vec<Box<dyn FnOnce(SchemaBuilder) -> SchemaBuilder + Send>>,
    pub(super) names: BTreeSet<String>,
    roots: BTreeSet<String>,
    modules: Vec<RuntimeGraphqlModule>,
    pub(super) limits: RuntimeGraphqlLimits,
    protection: Option<super::execution::Protection>,
    projected_types: BTreeMap<String, super::RuntimeProjectedObject>,
    pub(super) semantic: SemanticParts,
    /// Host-authored root fields, registered as custom assurance operations.
    pub(super) host_roots: BTreeSet<(GraphqlOperationKind, String)>,
    /// Enforcement installed through [`Self::data`], checked by [`Self::finish`].
    assurance: Option<crate::graphql::assurance::AssuranceEnforcement>,
}
impl<B: RuntimeReadBackend> RuntimeGraphqlComposer<B> {
    /// Start a composition on `database` whose query root is `query_name`, bounded by
    /// `limits`. Fails with `unsupported_backend` if the backend cannot decode runtime
    /// rows, `invalid_composition` for an invalid name, and `name_collision` if the
    /// name clashes with a built-in scalar.
    pub fn new(
        database: Database<B>,
        query_name: impl Into<String>,
        limits: RuntimeGraphqlLimits,
    ) -> Result<Self, RuntimeGraphqlError> {
        let query_name = query_name.into();
        if !B::RUNTIME_ROW_DECODING_SUPPORTED {
            return Err(RuntimeGraphqlError::new("unsupported_backend"));
        }
        if !valid_name(&query_name, true) {
            return Err(RuntimeGraphqlError::new("invalid_composition"));
        }
        let mut names = ["String", "Int", "Float", "Boolean", "ID"]
            .into_iter()
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        if !names.insert(query_name.clone()) {
            return Err(RuntimeGraphqlError::new("name_collision"));
        }
        Ok(Self {
            database,
            mutation: None,
            mutation_name: None,
            mutation_roots: BTreeSet::new(),
            mutation_fields: None,
            query: Object::new(&query_name),
            query_name,
            subscription_name: None,
            subscription: None,
            pending_live: Vec::new(),
            live_roots: BTreeSet::new(),
            actions: Vec::new(),
            names,
            roots: BTreeSet::new(),
            modules: Vec::new(),
            limits,
            protection: None,
            projected_types: BTreeMap::new(),
            semantic: SemanticParts::default(),
            host_roots: BTreeSet::new(),
            assurance: None,
        })
    }
    /// Add a host-authored query root field. Fails with `name_collision` if the field's
    /// name is invalid or already used by another root, and with the field's own
    /// descriptor errors.
    pub fn query_field(mut self, spec: RuntimeHostField) -> Result<Self, RuntimeGraphqlError> {
        let (name, field, semantic) =
            spec.into_parts(GraphqlOperationKind::Query, self.limits.scalars)?;
        if !valid_name(&name, false) || !self.roots.insert(name.clone()) {
            return Err(RuntimeGraphqlError::new("name_collision"));
        }
        self.host_roots.insert((GraphqlOperationKind::Query, name));
        self.query = self.query.field(field);
        self.semantic.root(semantic);
        Ok(self)
    }
    /// Add a host result object's semantic entity to the catalogue built by
    /// [`Self::finish_with_semantic_catalog`]. Register the GraphQL type itself
    /// with [`Self::register`].
    pub fn semantic_entity(mut self, entity: GraphqlEntitySemanticMetadata) -> Self {
        self.semantic.entities.push(entity);
        self
    }
    /// Register a host GraphQL type. Fails with `name_collision` if its name is longer
    /// than [`RuntimeGraphqlLimits::max_name_bytes`], starts with `__`, is already
    /// registered, or would exceed [`RuntimeGraphqlLimits::max_types`].
    pub fn register(mut self, ty: Type) -> Result<Self, RuntimeGraphqlError> {
        let name = match &ty {
            Type::Scalar(t) => t.type_name(),
            Type::Object(t) => t.type_name(),
            Type::InputObject(t) => t.type_name(),
            Type::Enum(t) => t.type_name(),
            Type::Interface(t) => t.type_name(),
            Type::Union(t) => t.type_name(),
            Type::Subscription(t) => t.type_name(),
            Type::Upload => "Upload",
        };
        if name.len() > self.limits.max_name_bytes
            || name.starts_with("__")
            || !self.names.insert(name.to_owned())
            || self.names.len() > self.limits.max_types
        {
            return Err(RuntimeGraphqlError::new("name_collision"));
        }
        self.actions
            .push(Box::new(move |builder| builder.register(ty)));
        Ok(self)
    }
    /// Install a compiled module: registers its types, root fields, `Node` interface,
    /// mutations and live subscriptions, and records its semantic catalogue entries.
    /// A module with the authenticated-encryption cursor profile needs
    /// [`Self::cursor_protection`] first, otherwise this fails with `invalid_composition`.
    /// Other failures are `name_collision`, `cost_exceeded` and subscription
    /// configuration errors such as `subscription_source_missing`.
    pub fn install(
        mut self,
        module: RuntimeGraphqlModule,
    ) -> Result<Self, RuntimeGraphqlDiagnostics> {
        if module.options.cursor_profile == RuntimeCursorProfile::AuthenticatedEncryption
            && self.protection.is_none()
        {
            return Err(RuntimeGraphqlError::new("invalid_composition").into());
        }
        bounded_schema(&module.schema, self.limits.max_schema_bytes)?;
        if self.modules.is_empty() {
            for ty in super::schema::helpers(self.limits.scalars) {
                self = self.register(ty)?;
            }
        }
        let searchable = module
            .schema
            .schema()
            .collections
            .iter()
            .any(|c| c.search.is_some());
        if searchable && !self.names.contains("RuntimeSearchInput") {
            for ty in super::schema::search_helpers() {
                self = self.register(ty)?;
            }
        }
        let decimal = module
            .schema
            .schema()
            .collections
            .iter()
            .flat_map(|c| &c.fields)
            .any(|f| matches!(f.value_kind, RuntimeValueKind::Decimal(_)));
        if decimal && !self.names.contains("Decimal") {
            for ty in super::schema::decimal_helpers() {
                self = self.register(ty)?;
            }
        }
        if module.options.mutations.is_some() {
            let factory = self
                .mutation_fields
                .as_ref()
                .ok_or_else(|| RuntimeGraphqlError::new("invalid_composition"))?;
            let fields = factory(module.clone())?;
            for (name, field) in fields {
                if !self.mutation_roots.insert(name) {
                    return Err(RuntimeGraphqlError::new("name_collision").into());
                }
                self.mutation = Some(
                    self.mutation
                        .take()
                        .ok_or_else(|| RuntimeGraphqlError::new("invalid_composition"))?
                        .field(field),
                );
            }
            for ty in super::mutation::types(&module)? {
                self = self.register(ty)?;
            }
        }
        for binding in module.projections.values() {
            let object = &binding.contract.object;
            match self.projected_types.get(object.name()) {
                Some(existing) if existing == object => continue,
                Some(_) => return Err(RuntimeGraphqlError::new("name_collision").into()),
                None => {}
            }
            self = self.register(super::schema::projected_type(object))?;
            self.projected_types
                .insert(object.name().to_owned(), object.clone());
        }
        for ty in super::schema::types(&module) {
            self = self.register(ty)?;
        }
        for c in &module.schema.schema().collections {
            let root = module.root_name(c);
            if !self.roots.insert(root.clone()) {
                return Err(RuntimeGraphqlError::new("name_collision").into());
            }
            self.query = self.query.field(super::schema::root_field(
                &root,
                &module.object_name(c),
                c.search.is_some(),
            ));
        }
        if module
            .schema
            .schema()
            .collections
            .iter()
            .any(|c| c.node_identity.is_some())
            && !self.modules.iter().any(|m| {
                m.schema
                    .schema()
                    .collections
                    .iter()
                    .any(|c| c.node_identity.is_some())
            })
        {
            self = self.register(
                Interface::new("Node")
                    .field(InterfaceField::new("NodeId", TypeRef::named_nn("ID")))
                    .into(),
            )?;
            self.semantic.operations.push(super::live::node_semantic()?);
        }
        let live_collections = module
            .schema
            .schema()
            .collections
            .iter()
            .filter(|c| c.live_subscriptions.is_some())
            .collect::<Vec<_>>();
        if !live_collections.is_empty() {
            if self.subscription_name.is_some()
                && !self.modules.iter().any(|m| {
                    m.schema
                        .schema()
                        .collections
                        .iter()
                        .any(|c| c.live_subscriptions.is_some())
                })
            {
                return Err(
                    RuntimeGraphqlError::new("unsupported_subscription_composition").into(),
                );
            }

            let source = module
                .options
                .live_source
                .as_ref()
                .ok_or_else(|| RuntimeGraphqlError::new("subscription_source_missing"))?;
            if let super::RuntimeLiveProfile::ApplicationPolicy { match_profile } = source.1
                && !matches!(
                    (B::DIALECT, match_profile),
                    (
                        DatabaseBackend::Sqlite,
                        RuntimeMatchProfile::SqliteBinaryCanonical
                    ) | (
                        DatabaseBackend::Postgres,
                        RuntimeMatchProfile::PostgresCUtf8
                    )
                )
            {
                return Err(RuntimeGraphqlError::new("unsupported_deleted_image_profile").into());
            }
            if source.1 == super::RuntimeLiveProfile::NativeRls
                && live_collections.iter().any(|c| {
                    c.live_subscriptions
                        .as_ref()
                        .is_some_and(|l| l.deleted_images)
                })
            {
                return Err(RuntimeGraphqlError::new("unsupported_deleted_image_profile").into());
            }
            if !self.modules.iter().any(|m| {
                m.schema
                    .schema()
                    .collections
                    .iter()
                    .any(|c| c.live_subscriptions.is_some())
            }) {
                for ty in super::live::helpers() {
                    self = self.register(ty)?;
                }
            }
            if self.subscription_name.is_none() {
                self.subscription_name = Some("Subscription".into());
                self.semantic.subscription_described = true;
            }
            let subscription = self.subscription.take().unwrap_or_else(|| {
                Subscription::new(
                    self.subscription_name
                        .as_deref()
                        .expect("subscription name"),
                )
            });
            for c in live_collections {
                for ty in super::live::types(&module, c) {
                    self = self.register(ty)?;
                }
                if !self
                    .live_roots
                    .insert(super::live::changed_name(&module, c))
                {
                    return Err(RuntimeGraphqlError::new("name_collision").into());
                }
                self.pending_live.push((module.clone(), c.clone()));
                let (entity, operation) = super::live::event_semantics(&module, c)?;
                self.semantic.entities.extend(entity);
                self.semantic.operations.push(operation);
            }
            self.subscription = Some(subscription);
        }
        self.semantic.entities.extend(module.semantic_entities());
        self.semantic
            .operations
            .extend(module.semantic_operations()?);
        self.modules.push(module);
        Ok(self)
    }
    /// Install the host cursor protector, audience and bounds used by every installed
    /// module. Fails with `invalid_composition` if the plaintext, key id or token
    /// limit is zero.
    pub fn cursor_protection(
        mut self,
        protector: Arc<dyn RuntimeCursorProtector>,
        audience: RuntimeCursorAudience,
        limits: RuntimeCursorProtectionLimits,
    ) -> Result<Self, RuntimeGraphqlError> {
        if limits.max_plaintext_bytes == 0
            || limits.max_key_id_bytes == 0
            || limits.max_token_bytes == 0
        {
            return Err(RuntimeGraphqlError::new("invalid_composition"));
        }
        self.protection = Some(super::execution::Protection {
            protector,
            audience,
            limits,
        });
        Ok(self)
    }
    /// Add schema data. Installing an
    /// [`AssuranceEnforcement`](crate::graphql::assurance::AssuranceEnforcement)
    /// here also lets [`Self::finish`] check, under strict mutation
    /// classification, that its registry covers every mutation root.
    pub fn data<D: Send + Sync + 'static>(mut self, data: D) -> Self {
        if let Some(enforcement) = (&data as &dyn std::any::Any)
            .downcast_ref::<crate::graphql::assurance::AssuranceEnforcement>(
        ) {
            self.assurance = Some(enforcement.clone());
        }
        self.actions
            .push(Box::new(move |builder| builder.data(data)));
        self
    }
    /// Add an async-graphql extension to the finished schema.
    pub fn extension(mut self, extension: impl ExtensionFactory + 'static) -> Self {
        self.actions
            .push(Box::new(move |builder| builder.extension(extension)));
        self
    }
    /// Custom directive factories are unsupported by the locked dynamic framework.
    /// Rejects during composition; the factory is never registered or invoked.
    pub fn directive(
        self,
        _directive: impl async_graphql::CustomDirectiveFactory,
    ) -> Result<Self, RuntimeGraphqlError> {
        Err(RuntimeGraphqlError::new("unsupported_capability"))
    }

    /// Bounds built-in directives per field. This cannot relax the installed budget.
    pub fn limit_directives(mut self, limit: usize) -> Self {
        let limit = limit.min(self.limits.max_selections);
        self.actions
            .push(Box::new(move |builder| builder.limit_directives(limit)));
        self
    }

    /// Turn off GraphQL introspection for the finished schema.
    pub fn disable_introspection(mut self) -> Self {
        self.actions
            .push(Box::new(SchemaBuilder::disable_introspection));
        self
    }
    /// Host-owned subscriptions only; this adds no ORM event or transport service.
    pub fn subscription_root(mut self, root: Subscription) -> Result<Self, RuntimeGraphqlError> {
        if self.subscription_name.is_some() {
            return Err(RuntimeGraphqlError::new("name_collision"));
        }
        self.subscription_name = Some(root.type_name().to_owned());
        self.register(root.into())
    }
    /// Describe one field of the host subscription root for the semantic
    /// catalogue. A composition with a subscription root needs at least one.
    pub fn subscription_semantic(
        mut self,
        descriptor: GraphqlSemanticOperationDescriptor,
    ) -> Result<Self, RuntimeGraphqlError> {
        if descriptor.kind != GraphqlOperationKind::Subscription {
            return Err(RuntimeGraphqlError::new("invalid_semantic_catalog"));
        }
        self.semantic.operations.push(descriptor);
        self.semantic.subscription_described = true;
        Ok(self)
    }
    /// Lower the maximum query depth to `limit`; it can never raise the current limit.
    pub fn limit_depth(mut self, limit: usize) -> Self {
        self.limits.max_depth = self.limits.max_depth.min(limit);
        self
    }
    /// Lower the maximum query complexity (selections) to `limit`; it can never raise
    /// the current limit.
    pub fn limit_complexity(mut self, limit: usize) -> Self {
        self.limits.max_selections = self.limits.max_selections.min(limit);
        self
    }

    /// Finish the schema and its semantic catalogue.
    ///
    /// The catalogue holds every installed module's entities and roots plus
    /// the host's declared roots and result entities, so AI capability indexes
    /// cover runtime collections with no separate input. Fails with
    /// `semantic_descriptor_missing` when a host root lacks
    /// [`RuntimeHostField::semantic`] or a subscription root lacks
    /// [`Self::subscription_semantic`].
    pub fn finish_with_semantic_catalog(
        mut self,
    ) -> Result<(Schema, GraphqlSemanticCatalog), RuntimeGraphqlError> {
        let semantic = std::mem::take(&mut self.semantic);
        if semantic.undescribed
            || (self.subscription_name.is_some() && !semantic.subscription_described)
        {
            return Err(RuntimeGraphqlError::new("semantic_descriptor_missing"));
        }
        let catalog =
            GraphqlSemanticCatalog::compose_descriptors(semantic.entities, semantic.operations)
                .map_err(|_| RuntimeGraphqlError::new("invalid_semantic_catalog"))?;
        Ok((self.finish()?, catalog))
    }

    /// Register every root of this composition in an assurance registry.
    ///
    /// Module query, mutation, `node` and live subscription roots are
    /// registered as [`OperationAssuranceOrigin::Runtime`] operations whose
    /// identity binds the module schema fingerprint, and
    /// [`RuntimeHostField`] roots as
    /// [`OperationAssuranceOrigin::Custom`] operations. All are interactive.
    /// Coordinates the builder already holds keep their registration, so a
    /// host can register a root itself first. Fields of a host-owned
    /// [`Self::subscription_root`] are host-authored and are not listed.
    ///
    /// [`OperationAssuranceOrigin::Runtime`]: crate::graphql::assurance::OperationAssuranceOrigin::Runtime
    /// [`OperationAssuranceOrigin::Custom`]: crate::graphql::assurance::OperationAssuranceOrigin::Custom
    pub fn register_assurance_operations(
        &self,
        builder: &mut crate::graphql::assurance::OperationAssuranceRegistryBuilder,
    ) -> Result<(), crate::graphql::assurance::AssuranceRegistryError> {
        use crate::graphql::assurance::AssuranceActorClass::Interactive;
        let mut module_roots = Vec::new();
        for module in &self.modules {
            let fingerprint = module.schema.fingerprint().to_string();
            for c in &module.schema.schema().collections {
                module_roots.push((
                    fingerprint.clone(),
                    GraphqlOperationKind::Query,
                    module.root_name(c),
                ));
                for root in super::mutation::roots(module, c) {
                    module_roots.push((
                        fingerprint.clone(),
                        GraphqlOperationKind::Mutation,
                        root.name,
                    ));
                }
                if c.live_subscriptions.is_some() {
                    module_roots.push((
                        fingerprint.clone(),
                        GraphqlOperationKind::Subscription,
                        super::live::changed_name(module, c),
                    ));
                }
            }
        }
        let mut fingerprints = Vec::new();
        for module in &self.modules {
            if module
                .schema
                .schema()
                .collections
                .iter()
                .any(|c| c.node_identity.is_some())
            {
                fingerprints.push(module.schema.fingerprint().to_string());
            }
        }
        if !fingerprints.is_empty() {
            builder_register(
                builder,
                format!("runtime:{}:Query.node", fingerprints.join("+")),
                GraphqlOperationKind::Query,
                "node",
                true,
            )?;
        }
        for (fingerprint, kind, name) in module_roots {
            // Mutation roots exist only when a mutation root was configured.
            if kind == GraphqlOperationKind::Mutation && self.mutation_name.is_none() {
                continue;
            }
            let coordinate = format!("runtime:{fingerprint}:{}.{name}", kind.root_type());
            builder_register(builder, coordinate, kind, &name, true)?;
        }
        for (kind, name) in &self.host_roots {
            builder_register(
                builder,
                format!("runtime-host:{}.{name}", kind.root_type()),
                *kind,
                name,
                false,
            )?;
        }
        fn builder_register(
            builder: &mut crate::graphql::assurance::OperationAssuranceRegistryBuilder,
            operation_id: String,
            kind: GraphqlOperationKind,
            name: &str,
            runtime: bool,
        ) -> Result<(), crate::graphql::assurance::AssuranceRegistryError> {
            if builder.contains(kind, name) {
                return Ok(());
            }
            if runtime {
                builder.register_runtime(operation_id, kind, name, Interactive)?;
            } else {
                builder.register_custom(operation_id, kind, name, Interactive)?;
            }
            Ok(())
        }
        Ok(())
    }

    /// Finish the schema without a semantic catalogue. Fails with
    /// `assurance_unclassified` under strict mutation classification when installed
    /// assurance does not cover every mutation root, `name_collision`, or
    /// `invalid_composition` if cursor protection is missing for a module that needs
    /// it or the schema is invalid.
    pub fn finish(mut self) -> Result<Schema, RuntimeGraphqlError> {
        if let Some(enforcement) = &self.assurance {
            let registry = enforcement.registry();
            if registry.config().strict_mutation_classification()
                && (registry
                    .ensure_mutation_roots_registered(
                        self.mutation_roots.iter().map(String::as_str),
                    )
                    .is_err()
                    || registry.ensure_complete().is_err())
            {
                return Err(RuntimeGraphqlError::new("assurance_unclassified"));
            }
        }
        if self.modules.iter().any(|m| {
            m.schema
                .schema()
                .collections
                .iter()
                .any(|c| c.node_identity.is_some())
        }) {
            if !self.roots.insert("node".into()) {
                return Err(RuntimeGraphqlError::new("name_collision"));
            }
            self.query = self.query.field(super::live::node_field());
        }
        if let Some(mut subscription) = self.subscription.take() {
            // Bind final composer limits and cursor protection, independent of
            // whether the host configured those before or after installing a module.
            for (module, collection) in std::mem::take(&mut self.pending_live) {
                subscription = subscription.field(super::live::subscription_field(
                    self.database.clone(),
                    module,
                    collection,
                    self.limits,
                    self.protection.clone(),
                ));
            }
            self = self.register(subscription.into())?;
        }

        if let Some(root) = self.mutation.take() {
            self.actions
                .push(Box::new(move |builder| builder.register(root)));
        }
        if self.protection.is_none()
            && self
                .modules
                .iter()
                .any(|m| m.options.cursor_profile == RuntimeCursorProfile::AuthenticatedEncryption)
        {
            return Err(RuntimeGraphqlError::new("invalid_composition"));
        }
        let guard = super::execution::GuardFactory {
            database: self.database,
            modules: self.modules,
            limits: self.limits,
            protection: self.protection,
        };
        let schema = self
            .actions
            .into_iter()
            .fold(
                Schema::build(
                    &self.query_name,
                    self.mutation_name.as_deref(),
                    self.subscription_name.as_deref(),
                )
                .extension(guard)
                .limit_directives(self.limits.max_selections),
                |builder, action| action(builder),
            )
            .register(self.query)
            .limit_depth(self.limits.max_depth)
            .limit_complexity(self.limits.max_selections)
            .limit_recursive_depth(self.limits.max_depth)
            .finish()
            .map_err(|_| RuntimeGraphqlError::new("invalid_composition"))?;
        // An omitted argument resolves to its default without validation, so
        // every default must already be valid input, host types included.
        if !super::scalar::argument_defaults_valid(schema.registry()) {
            return Err(RuntimeGraphqlError::new("invalid_composition"));
        }
        Ok(schema)
    }
}

fn bounded_schema(
    schema: &ValidatedRuntimeSchema,
    maximum: usize,
) -> Result<(), RuntimeGraphqlError> {
    struct Counter {
        bytes: usize,
        maximum: usize,
    }
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.maximum.saturating_sub(self.bytes) {
                return Err(std::io::Error::other("schema_limit"));
            }
            self.bytes += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    serde_json::to_writer(Counter { bytes: 0, maximum }, schema.schema())
        .map_err(|_| RuntimeGraphqlError::new("cost_exceeded"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn descriptors_are_shareable_and_cost_estimates_do_not_wrap() {
        fn shared<T: Send + Sync>() {}
        shared::<RuntimeGraphqlModule>();
        shared::<RuntimeGraphqlDescriptor>();
        shared::<RuntimeGraphqlOptions>();
        shared::<RuntimeGraphqlLimits>();
        let root = RuntimeGraphqlCost::for_root_page(20, true, true).unwrap();
        let child = RuntimeGraphqlCost::for_relation_layer(20, 5, false, true).unwrap();
        let combined = root.checked_add(child).unwrap();
        assert_eq!(combined.statements, 3);
        assert_eq!(combined.materialized_nodes, 120);
        assert_eq!(combined.crypto_calls, 141);
        assert_eq!(combined.relation_groups, 1);
        assert_eq!(
            RuntimeGraphqlCost::for_root_page(20, false, false)
                .unwrap()
                .crypto_calls,
            0
        );
        assert!(RuntimeGraphqlCost::for_relation_layer(usize::MAX, 2, false, true).is_err());
        assert!(
            root.checked_add(RuntimeGraphqlCost {
                statements: usize::MAX,
                ..Default::default()
            })
            .is_err()
        );
    }

    #[test]
    fn default_limits_max_depth_is_20_and_restricted_by_clamps_depth() {
        let defaults = RuntimeGraphqlLimits::default();
        assert_eq!(defaults.max_depth, 20);
        assert_eq!(defaults.max_types, 4096);
        assert_eq!(defaults.max_name_bytes, 128);
        assert_eq!(defaults.max_schema_bytes, 4 * 1024 * 1024);
        assert_eq!(defaults.max_query_bytes, 64 * 1024);
        assert_eq!(defaults.max_variable_bytes, 256 * 1024);
        assert_eq!(defaults.max_variable_nodes, 8192);
        assert_eq!(defaults.max_selections, 1024);
        assert_eq!(defaults.max_statements, 64);
        assert_eq!(defaults.max_materialized_nodes, 10_000);
        assert_eq!(defaults.max_response_bytes, 8 * 1024 * 1024);
        assert_eq!(defaults.max_crypto_calls, 20_000);

        let looser = RuntimeGraphqlLimits {
            max_depth: 32,
            ..defaults
        };
        assert_eq!(defaults.restricted_by(looser).max_depth, 20);

        let stricter = RuntimeGraphqlLimits {
            max_depth: 12,
            ..defaults
        };
        assert_eq!(defaults.restricted_by(stricter).max_depth, 12);

        let previous_default = RuntimeGraphqlLimits {
            max_depth: 16,
            ..defaults
        };
        assert_eq!(previous_default.restricted_by(defaults).max_depth, 16);
    }
}
