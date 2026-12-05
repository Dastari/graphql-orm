//! Automatic, closed query capabilities compiled from canonical semantics.
//!
//! A capability is discovery metadata, not authority. Model input is a finite
//! typed plan; this module validates it and emits one exact server-owned
//! GraphQL document, variables object, disclosure schema, and drift binding.

mod changed_where;

use changed_where::ChangedWhere;

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex, OnceLock},
};

use async_graphql_parser::{
    Positioned, parse_schema,
    types::{InputValueDefinition, TypeSystemDefinition},
};
use graphql_orm_operation_catalog::{
    AiMutationExecutionPolicy, GeneratedGraphqlOperationCategory, GraphqlAggregateOperator,
    GraphqlOperationKind, GraphqlResolverAuthorization, GraphqlResolverCatalog,
    GraphqlResolverCatalogBindingV1, GraphqlSemanticCatalog, GraphqlSemanticClassification,
    GraphqlSemanticCollectionBound, GraphqlSemanticExport, GraphqlSemanticFieldMetadata,
    GraphqlSemanticOperationDescriptor, GraphqlSemanticOperationSource,
    GraphqlSemanticRelationshipCardinality, GraphqlSemanticRelationshipDescriptor,
    GraphqlSemanticTypeRef, GraphqlSubscriptionConditionOperator, GraphqlSubscriptionReplayMode,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{
    AiApprovalRule, AiDisclosureListIdentity, AiDisclosureRule, AiDisclosureSchema,
    AiDisclosureShape, AiError, AiSharedTypePlanSchema, AiToolDescriptor, AiToolId,
    AiToolOperationKind, AiToolRisk, DataClassification, GraphqlExecutionTargetId,
    GraphqlOperationContract, ToolMaturity,
    canonical_json::{CanonicalJson, canonical_json_bytes},
    execution::ValidatedSemanticCatalog,
};

/// Current automatic query-capability contract version.
pub const AI_GRAPHQL_QUERY_CAPABILITY_VERSION: u16 = 3;

/// Current classified mutation-capability contract version.
pub const AI_GRAPHQL_MUTATION_CAPABILITY_VERSION: u16 = 1;

/// Current bounded subscription-capability contract version.
pub const AI_GRAPHQL_SUBSCRIPTION_CAPABILITY_VERSION: u16 = 1;

/// Maximum bytes of a resolver keyset cursor a continued page carries.
///
/// A longer end cursor ends the continuation: the page is still returned,
/// but no later page can be requested from it.
pub const AI_GRAPHQL_QUERY_MAXIMUM_CURSOR_BYTES: usize = 1_024;

/// Server-side paging state of one continuable keyset page, removed from the
/// resolver response by [`AiCompiledGraphqlQuery::take_page_info`].
///
/// The cursor is opaque resolver state. It is never part of a model-facing
/// result: a caller keeps it server-side and passes it back to
/// [`AiGraphqlQueryCapability::compile_compact_page`] for the next page.
/// Its `Debug` output redacts the cursor.
#[derive(Clone, Eq, PartialEq)]
pub struct AiGraphqlQueryPageInfo {
    /// Whether the resolver reports a further page.
    pub has_next_page: bool,
    /// End cursor of this page, when the resolver returned one within
    /// [`AI_GRAPHQL_QUERY_MAXIMUM_CURSOR_BYTES`].
    pub end_cursor: Option<String>,
}

impl std::fmt::Debug for AiGraphqlQueryPageInfo {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiGraphqlQueryPageInfo")
            .field("has_next_page", &self.has_next_page)
            .field(
                "end_cursor",
                &self.end_cursor.as_ref().map(|_| REDACTED_CURSOR),
            )
            .finish()
    }
}

/// Placeholder `Debug` output for a resolver keyset cursor.
const REDACTED_CURSOR: &str = "<redacted cursor>";

impl AiGraphqlQueryPageInfo {
    /// The cursor of the next page, when one exists and can be requested.
    pub fn next_cursor(&self) -> Option<&str> {
        self.end_cursor.as_deref().filter(|_| self.has_next_page)
    }
}

/// Exact page-info field names of one continuable keyset connection, in the
/// finished schema's own field case.
#[derive(Clone, Debug, Eq, PartialEq)]
struct KeysetPageInfoFields {
    page_info: String,
    has_next_page: String,
    end_cursor: String,
}

const JSON_SCHEMA_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";
const MAXIMUM_DESCRIPTION_BYTES: usize = 1_024;
const MAXIMUM_PROVIDER_SCHEMA_BYTES: usize = 1024 * 1024;

#[cfg(test)]
thread_local! {
    static PROVIDER_SCHEMA_BYTES_OVERRIDE: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

/// Fixed provider-contract ceiling for one compact capability schema.
fn maximum_provider_schema_bytes() -> usize {
    #[cfg(test)]
    if let Some(maximum) = PROVIDER_SCHEMA_BYTES_OVERRIDE.with(std::cell::Cell::get) {
        return maximum;
    }
    MAXIMUM_PROVIDER_SCHEMA_BYTES
}
// Per opaque JSON scalar, including its root container/null/scalar node.
const MAXIMUM_JSON_SCALAR_BYTES: usize = 65_536;
const MAXIMUM_JSON_SCALAR_NODES: usize = 4_096;

/// Immutable deployment ceilings for automatic GraphQL query capabilities.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiGraphqlQueryCapabilityLimits {
    /// Maximum selectable relationship depth.
    pub maximum_depth: u8,
    /// Maximum fields selected across one plan.
    pub maximum_selected_fields: u16,
    /// Maximum root or relationship arguments across one plan.
    pub maximum_arguments: u16,
    /// Maximum nested input-object depth.
    pub maximum_input_depth: u8,
    /// Maximum UTF-8 bytes for one string input.
    pub maximum_string_bytes: u32,
    /// Maximum items in one input list or selected relationship collection.
    pub maximum_list_items: u32,
    /// Maximum total records disclosed by one compiled query (up to 100,000).
    pub maximum_result_records: u32,
    /// Maximum result bytes disclosed by one compiled query.
    pub maximum_result_bytes: u64,
    /// Maximum query roots admitted from one finished schema.
    pub maximum_capabilities: u16,
    /// Maximum finished SDL bytes accepted during compilation.
    pub maximum_schema_bytes: u32,
}

/// Provider-schema projection options for automatic query capabilities.
///
/// The canonical compiler and resolver validation remain unchanged. This
/// policy only controls which typed relationship-argument contracts are
/// offered to a provider. A depth of zero keeps every relationship selectable
/// and bounded while requiring its argument object to stay empty.
///
/// The options also carry the host's explicit [`AiCustomInputDisclosure`] for
/// handwritten operation input objects.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    rename_all = "camelCase",
    deny_unknown_fields,
    try_from = "AiGraphqlQueryCapabilityOptionsWire"
)]
pub struct AiGraphqlQueryCapabilityOptions {
    maximum_relationship_argument_depth: u8,
    #[serde(default, skip_serializing_if = "AiCustomInputDisclosure::is_empty")]
    custom_input_disclosure: AiCustomInputDisclosure,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    strict_query_roots: Option<BTreeSet<String>>,
    #[serde(skip)]
    unguarded_changed_entities: BTreeSet<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AiGraphqlQueryCapabilityOptionsWire {
    maximum_relationship_argument_depth: u8,
    #[serde(default)]
    custom_input_disclosure: AiCustomInputDisclosure,
    #[serde(default)]
    strict_query_roots: Option<BTreeSet<String>>,
}

impl TryFrom<AiGraphqlQueryCapabilityOptionsWire> for AiGraphqlQueryCapabilityOptions {
    type Error = AiError;

    fn try_from(value: AiGraphqlQueryCapabilityOptionsWire) -> Result<Self, Self::Error> {
        let options = Self::new(value.maximum_relationship_argument_depth)?
            .with_custom_input_disclosure(value.custom_input_disclosure);
        match value.strict_query_roots {
            Some(roots) => options.with_strict_query_roots(roots),
            None => Ok(options),
        }
    }
}

/// One handwritten input-object field declared safe to describe to a provider
/// and to accept in a provider-authored plan.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiCustomInputFieldCoordinate {
    /// Exact public GraphQL input-object type name.
    pub input_type: String,
    /// Exact public GraphQL input field name.
    pub field: String,
}

/// One handwritten (custom) root operation whose input disclosure is declared.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiCustomOperationCoordinate {
    /// Root operation kind.
    pub kind: GraphqlOperationKind,
    /// Exact public GraphQL root field name.
    pub field_name: String,
}

/// Explicit provider disclosure for fields of handwritten input objects.
///
/// Generated entity inputs (`Where`, `OrderBy`, key, create/update, and
/// aggregate inputs) are restricted by canonical entity field metadata, and
/// shared generated helpers (filter operators and page inputs) keep their
/// fixed shapes. A handwritten input object has no field coordinates, so its
/// fields are closed by default: a field is described to the provider and
/// accepted in a plan only when it is declared here, either as one exact
/// field coordinate or through a declared custom operation. Declaring an
/// operation declares every field of every handwritten input object its
/// arguments reach; the declaration then applies wherever that input object
/// is used. A name of a generated input kind is generated only when a
/// generated root of that entity, or a relationship argument targeting it,
/// reaches it and the complete member shape matches the generated contract.
/// Other identities remain handwritten. A canonical identity with generated
/// reach and a mismatching shape is a host configuration error.
/// Undeclared optional fields are omitted. An undeclared required field fails
/// capability compilation, because the operation could not be invoked without
/// it, and so does a declared operation that reaches no handwritten input.
///
/// The entire semantic catalogue is a trusted host assertion: its structs have
/// public fields and implement Deserialize. Generated reach follows operation
/// declarations, relationship arguments and entity metadata. A custom root
/// reusing an actual generated input receives that entity's generated disclosure;
/// shape checks cannot prove how that custom resolver interprets its members.
/// Undisclosed producer members cannot be opened by a custom declaration. A
/// required undisclosed member omits only its capability, with a host-only
/// diagnostic available on the compiled catalogue.
///
/// A declaration is model-facing disclosure only. It grants no resolver
/// authority, and the resolver remains responsible for authorizing every
/// value it receives.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiCustomInputDisclosure {
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    exportable_fields: BTreeSet<AiCustomInputFieldCoordinate>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    declared_operations: BTreeSet<AiCustomOperationCoordinate>,
}

impl AiCustomInputDisclosure {
    /// Creates an empty declaration, which discloses no handwritten input field.
    pub fn new() -> Self {
        Self::default()
    }

    /// Declares one exact handwritten input field exportable.
    ///
    /// # Errors
    ///
    /// Returns an error for a malformed GraphQL name.
    pub fn with_exportable_field(
        mut self,
        input_type: impl Into<String>,
        field: impl Into<String>,
    ) -> Result<Self, AiError> {
        let coordinate = AiCustomInputFieldCoordinate {
            input_type: input_type.into(),
            field: field.into(),
        };
        if !valid_graphql_name(&coordinate.input_type) || !valid_graphql_name(&coordinate.field) {
            return Err(configuration_error(
                "custom input field coordinate is invalid",
            ));
        }
        self.exportable_fields.insert(coordinate);
        Ok(self)
    }

    /// Declares the complete input disclosure of one custom root operation:
    /// every field of every handwritten input object its arguments reach.
    /// Compilation fails when the operation reaches no handwritten input.
    ///
    /// # Errors
    ///
    /// Returns an error for a malformed GraphQL name.
    pub fn with_declared_operation(
        mut self,
        kind: GraphqlOperationKind,
        field_name: impl Into<String>,
    ) -> Result<Self, AiError> {
        let coordinate = AiCustomOperationCoordinate {
            kind,
            field_name: field_name.into(),
        };
        if !valid_graphql_name(&coordinate.field_name) {
            return Err(configuration_error(
                "custom operation coordinate is invalid",
            ));
        }
        self.declared_operations.insert(coordinate);
        Ok(self)
    }

    /// Returns the declared exportable handwritten input fields.
    pub fn exportable_fields(&self) -> impl Iterator<Item = &AiCustomInputFieldCoordinate> {
        self.exportable_fields.iter()
    }

    /// Returns the custom operations whose input disclosure is declared.
    pub fn declared_operations(&self) -> impl Iterator<Item = &AiCustomOperationCoordinate> {
        self.declared_operations.iter()
    }

    /// Returns whether nothing is declared.
    pub fn is_empty(&self) -> bool {
        self.exportable_fields.is_empty() && self.declared_operations.is_empty()
    }

    /// Resolves the declaration against one finished schema and semantic
    /// catalogue into exact input type to field allow-lists.
    fn resolve(
        &self,
        schema: &FinishedSchema,
        catalog: &GraphqlSemanticCatalog,
    ) -> Result<CustomInputBinding, AiError> {
        let filter_roles = validate_filter_roles(schema, catalog);
        let reachable =
            |arguments: &[graphql_orm_operation_catalog::GraphqlSemanticArgumentDescriptor]| {
                arguments
                    .iter()
                    .flat_map(|argument| {
                        all_reachable_inputs(schema, &render_type_ref(&argument.type_ref))
                    })
                    .collect::<BTreeSet<_>>()
            };
        let mut generated_reach = BTreeMap::<String, BTreeSet<String>>::new();
        for operation in &catalog.operations {
            if operation.source
                == graphql_orm_operation_catalog::GraphqlSemanticOperationSource::Custom
            {
                continue;
            }
            if let Some(entity) = &operation.generated_entity_name {
                generated_reach
                    .entry(entity.clone())
                    .or_default()
                    .extend(reachable(&operation.arguments));
            }
        }
        for relationship in catalog
            .entities
            .iter()
            .flat_map(|entity| entity.fields.iter())
            .filter_map(|field| field.relationship.as_ref())
        {
            generated_reach
                .entry(relationship.target.clone())
                .or_default()
                .extend(reachable(&relationship.arguments));
        }
        // Canonical link changes reach keys owned by the relationship target.
        for entity in &catalog.entities {
            let targets = generated_reach
                .get(&entity.entity_name)
                .into_iter()
                .flatten()
                .filter_map(|name| {
                    let relation = link_change_relation(entity, name)?;
                    let Some(SchemaType::InputObject(fields)) = schema.types.get(name) else {
                        return None;
                    };
                    generated_shape_matches(
                        schema,
                        entity,
                        SemanticInputKind::LinkChange,
                        name,
                        fields,
                    )
                    .then_some(&relation.target)
                })
                .collect::<Vec<_>>();
            for target in targets {
                generated_reach
                    .entry(target.clone())
                    .or_default()
                    .insert(format!("{target}KeyInput"));
            }
        }
        let mut generated_owners = BTreeMap::new();
        for (index, entity) in catalog.entities.iter().enumerate() {
            for input in generated_reach
                .get(&entity.entity_name)
                .into_iter()
                .flatten()
            {
                if let Some(kind) = generated_input_kind(input, &entity.entity_name).or_else(|| {
                    (link_change_relation(entity, input).is_some()
                        || entity.generated_input_members.iter().any(|member| {
                            member.input_type == *input
                                && member.kind == graphql_orm_operation_catalog::GraphqlGeneratedInputKind::LinkChange
                        }))
                    .then_some(SemanticInputKind::LinkChange)
                }) {
                    generated_owners
                        .entry(input.clone())
                        .or_insert_with(Vec::new)
                        .push((index, kind));
                }
            }
        }
        let mut binding = CustomInputBinding {
            generated_owners,
            reached_inputs: generated_reach.into_values().flatten().collect(),
            ..CustomInputBinding::default()
        };
        // Shape errors take priority over filter-role errors, as before.
        validate_generated_input_shapes(schema, catalog, &binding)?;
        binding.filter_roles = filter_roles?;
        binding.shared_page_input = shared_page_input(schema, catalog, &binding);
        // Every input object outside the generated entity inputs and the
        // shared generated helpers is handwritten, wherever it is reached.
        let handwritten = schema
            .types
            .iter()
            .filter(|(_, ty)| matches!(ty, SchemaType::InputObject(_)))
            .map(|(name, _)| name)
            .filter(|name| handwritten_input(schema, catalog, &binding, name))
            .cloned()
            .collect::<BTreeSet<_>>();
        let mut declared = BTreeMap::<String, BTreeSet<String>>::new();
        for coordinate in &self.exportable_fields {
            // A stale or misdirected declaration fails closed instead of
            // silently matching nothing.
            match schema.types.get(&coordinate.input_type) {
                Some(SchemaType::InputObject(fields))
                    if handwritten.contains(&coordinate.input_type)
                        && fields.contains_key(&coordinate.field) =>
                {
                    declared
                        .entry(coordinate.input_type.clone())
                        .or_default()
                        .insert(coordinate.field.clone());
                }
                _ => {
                    return Err(configuration_error(format!(
                        "declared custom input field {}.{} is not a handwritten input field",
                        coordinate.input_type, coordinate.field
                    )));
                }
            }
        }
        for coordinate in &self.declared_operations {
            let operation = catalog
                .operations
                .iter()
                .find(|operation| {
                    operation.kind == coordinate.kind
                        && operation.field_name == coordinate.field_name
                        && operation.source
                            == graphql_orm_operation_catalog::GraphqlSemanticOperationSource::Custom
                })
                .ok_or_else(|| {
                    configuration_error("declared custom operation is absent from the catalogue")
                })?;
            let reached = reachable(&operation.arguments)
                .into_iter()
                .filter(|name| handwritten.contains(name))
                .collect::<Vec<_>>();
            // A declared operation that reaches no handwritten input declares
            // nothing and is stale.
            if reached.is_empty() {
                return Err(configuration_error(
                    "declared custom operation reaches no handwritten input",
                ));
            }
            for name in reached {
                if let Some(SchemaType::InputObject(fields)) = schema.types.get(&name) {
                    declared
                        .entry(name)
                        .or_default()
                        .extend(fields.keys().cloned());
                }
            }
        }
        binding.declared = declared;
        Ok(binding)
    }
}

impl AiGraphqlQueryCapabilityOptions {
    /// Creates a provider projection with a maximum relationship-argument
    /// depth. Zero disables provider-authored relationship arguments without
    /// disabling relationship selection or collection bounds.
    ///
    /// # Errors
    ///
    /// Returns an error when the requested depth exceeds the compiler's
    /// supported relationship depth.
    pub fn new(maximum_relationship_argument_depth: u8) -> Result<Self, AiError> {
        if maximum_relationship_argument_depth > 8 {
            return Err(configuration_error(
                "relationship argument depth is invalid",
            ));
        }
        Ok(Self {
            maximum_relationship_argument_depth,
            custom_input_disclosure: AiCustomInputDisclosure::default(),
            strict_query_roots: None,
            unguarded_changed_entities: BTreeSet::new(),
        })
    }

    /// Returns the maximum relationship depth whose typed arguments are
    /// offered to the provider.
    pub const fn maximum_relationship_argument_depth(&self) -> u8 {
        self.maximum_relationship_argument_depth
    }

    /// Replaces the explicit disclosure for handwritten input-object fields.
    #[must_use]
    pub fn with_custom_input_disclosure(mut self, disclosure: AiCustomInputDisclosure) -> Self {
        self.custom_input_disclosure = disclosure;
        self
    }

    /// Returns the explicit disclosure for handwritten input-object fields.
    pub fn custom_input_disclosure(&self) -> &AiCustomInputDisclosure {
        &self.custom_input_disclosure
    }

    /// Switches generated query capabilities to strict opt-in mode.
    ///
    /// By default every exportable public Query root becomes a capability.
    /// In strict mode only the listed public root field names do: any other
    /// root is absent from the catalogue, so it is never registered, indexed,
    /// discovered, described, or executable as a generated capability. An
    /// empty list compiles an empty query catalogue.
    ///
    /// The list selects roots. It does not narrow what an admitted root can
    /// reach: scalar fields and relationship paths under an admitted root are
    /// still governed by the ORM's export and classification metadata and by
    /// ordinary resolver authorization. The list applies to query catalogues
    /// only; mutation and subscription catalogues already admit only roots
    /// that declare their own execution or replay policy.
    ///
    /// # Errors
    ///
    /// Returns an error for a name that is not a GraphQL name. A listed root
    /// that the finished schema does not expose, or whose result is not
    /// provider-exportable, fails catalogue compilation instead of being
    /// ignored.
    pub fn with_strict_query_roots<I, S>(mut self, roots: I) -> Result<Self, AiError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let roots = roots.into_iter().map(Into::into).collect::<BTreeSet<_>>();
        for root in &roots {
            validate_graphql_name(root)
                .map_err(|_| configuration_error("strict query root name is invalid"))?;
        }
        self.strict_query_roots = Some(roots);
        Ok(self)
    }

    /// Attests which exact generated entity names have unconditional read
    /// access on the target's Changed subscription surface.
    ///
    /// Rust callers supply this attestation directly. Include an entity only if its
    /// entity, row and field authorization layers are known to be unguarded.
    /// Rebuild the capability catalogue whenever the target's policies change.
    /// Without this attestation, no Changed predicates are offered. Declared
    /// root and field authorization remain independent exclusions.
    #[must_use]
    pub fn with_unguarded_changed_entities(
        mut self,
        entities: impl IntoIterator<Item = String>,
    ) -> Self {
        self.unguarded_changed_entities = entities.into_iter().collect();
        self
    }

    /// Returns the strict-mode root allow-list, or `None` in the default
    /// mode where every exportable public Query root is offered.
    pub fn strict_query_roots(&self) -> Option<&BTreeSet<String>> {
        self.strict_query_roots.as_ref()
    }
}

impl Default for AiGraphqlQueryCapabilityOptions {
    fn default() -> Self {
        Self {
            maximum_relationship_argument_depth: 8,
            custom_input_disclosure: AiCustomInputDisclosure::default(),
            strict_query_roots: None,
            unguarded_changed_entities: BTreeSet::new(),
        }
    }
}

impl AiGraphqlQueryCapabilityLimits {
    /// Creates validated deployment ceilings.
    ///
    /// # Errors
    ///
    /// Returns an error for zero or excessive values.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        maximum_depth: u8,
        maximum_selected_fields: u16,
        maximum_arguments: u16,
        maximum_input_depth: u8,
        maximum_string_bytes: u32,
        maximum_list_items: u32,
        maximum_result_records: u32,
        maximum_result_bytes: u64,
        maximum_capabilities: u16,
        maximum_schema_bytes: u32,
    ) -> Result<Self, AiError> {
        let value = Self {
            maximum_depth,
            maximum_selected_fields,
            maximum_arguments,
            maximum_input_depth,
            maximum_string_bytes,
            maximum_list_items,
            maximum_result_records,
            maximum_result_bytes,
            maximum_capabilities,
            maximum_schema_bytes,
        };
        if maximum_depth == 0
            || maximum_depth > 8
            || maximum_selected_fields == 0
            || maximum_selected_fields > 512
            || maximum_arguments == 0
            || maximum_arguments > 256
            || maximum_input_depth == 0
            || maximum_input_depth > 16
            || maximum_string_bytes == 0
            || maximum_string_bytes > 1_048_576
            || maximum_list_items == 0
            || maximum_list_items > 10_000
            || maximum_result_records == 0
            || maximum_result_records > 100_000
            || maximum_result_bytes == 0
            || maximum_result_bytes > 64 * 1024 * 1024
            || maximum_capabilities == 0
            || maximum_capabilities > 8_192
            || maximum_schema_bytes == 0
            || maximum_schema_bytes > 16 * 1024 * 1024
        {
            return Err(configuration_error(
                "automatic query capability limits are invalid",
            ));
        }
        Ok(value)
    }
}

impl Default for AiGraphqlQueryCapabilityLimits {
    fn default() -> Self {
        Self {
            maximum_depth: 4,
            maximum_selected_fields: 64,
            maximum_arguments: 64,
            maximum_input_depth: 8,
            maximum_string_bytes: 4_096,
            maximum_list_items: 100,
            maximum_result_records: 100,
            maximum_result_bytes: 256 * 1024,
            maximum_capabilities: 1_024,
            maximum_schema_bytes: 16 * 1024 * 1024,
        }
    }
}

/// Conservative compiler-owned result-record cost bounds for one capability.
///
/// These values describe the largest root and complete selected result the
/// closed compiler can admit. They are planning metadata only: they do not
/// reserve budget, authorize execution, or predict the number of rows an
/// authoritative resolver will actually return.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiGraphqlResultRecordCostEstimate {
    /// Maximum records admitted at the root before relationship expansion.
    pub maximum_root_records: u32,
    /// Maximum records admitted across the complete selected result.
    pub maximum_total_records: u32,
    /// Whether the provider plan must choose an explicit positive root bound.
    pub root_bound_required: bool,
}

/// One closed model-authored relationship selection.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiGraphqlRelationshipQueryPlan {
    /// Exact typed relationship arguments, excluding the server-owned limit.
    #[serde(default)]
    pub arguments: Map<String, Value>,
    /// Public scalar or enum fields selected from the related entity. Values
    /// must be `true`; the closed object form preserves per-field descriptions
    /// in provider schemas.
    #[serde(default)]
    pub fields: BTreeMap<String, bool>,
    /// Explicit nested relationship selections.
    #[serde(default)]
    pub relationships: BTreeMap<String, AiGraphqlRelationshipQueryPlan>,
    /// Positive result ceiling, required for a collection relationship.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximum_items: Option<u32>,
}

/// One closed model-authored query plan.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiGraphqlQueryPlan {
    /// Exact typed root arguments, excluding any server-owned result limit.
    #[serde(default)]
    pub arguments: Map<String, Value>,
    /// Public scalar or enum fields selected from the root entity. Values must
    /// be `true`; the closed object form preserves per-field descriptions.
    #[serde(default)]
    pub fields: BTreeMap<String, bool>,
    /// Explicit relationship selections.
    #[serde(default)]
    pub relationships: BTreeMap<String, AiGraphqlRelationshipQueryPlan>,
    /// Positive root result ceiling when the root returns a collection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximum_items: Option<u32>,
}

/// Compact provider-facing query plan compiled back into the canonical closed
/// tree before ordinary validation and execution.
///
/// Selection paths contain public GraphQL names only. Every path must end in
/// one selectable scalar field; intermediate segments must be declared
/// relationships. Relationship argument and limit maps may address only
/// relationships already traversed by a selected path.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiCompactGraphqlQueryPlan {
    /// Exact typed root arguments, excluding a server-owned page bound.
    #[serde(default)]
    pub arguments: Map<String, Value>,
    /// Explicit public scalar selection paths such as `id` or `labour.name`.
    #[serde(default)]
    pub selections: Vec<String>,
    /// Typed arguments keyed by an exact selected relationship path.
    #[serde(default)]
    pub relationship_arguments: BTreeMap<String, Map<String, Value>>,
    /// Positive collection bounds keyed by an exact selected relationship path.
    #[serde(default)]
    pub relationship_maximum_items: BTreeMap<String, u32>,
    /// Positive root result ceiling when the root returns a collection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximum_items: Option<u32>,
}

/// Closed model-safe reason a compact query plan could not compile.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiGraphqlQueryPlanFailureCode {
    /// Arguments or public paths are malformed or unknown.
    InvalidArguments,
    /// Selection complexity exceeds the configured field bound.
    SelectionTooLarge,
    /// Relationship depth exceeds the configured bound.
    RelationshipDepthExceeded,
    /// Aggregate root/relationship cardinality exceeds the total record bound.
    ResultBudgetExceeded,
    /// The capability no longer matches the active schema/catalogue/target.
    CapabilityStale,
}

/// Bounded correction envelope returned by the staged compact compiler.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiGraphqlQueryPlanCorrection {
    /// Current correction-envelope version.
    pub version: u16,
    /// Stable safe failure code.
    pub code: AiGraphqlQueryPlanFailureCode,
    /// Maximum selected scalar paths.
    pub maximum_selected_fields: u16,
    /// Maximum relationship depth.
    pub maximum_relationship_depth: u8,
    /// Total result-record ceiling across the complete selection.
    pub maximum_result_records: u32,
    /// Result-byte ceiling.
    pub maximum_result_bytes: u64,
}

#[derive(Debug)]
struct PlanCompileError {
    error: AiError,
    code: AiGraphqlQueryPlanFailureCode,
}

impl PlanCompileError {
    fn invalid_input(code: AiGraphqlQueryPlanFailureCode, message: &str) -> Self {
        Self {
            error: input_error(message),
            code,
        }
    }
}

impl From<AiError> for PlanCompileError {
    fn from(error: AiError) -> Self {
        let code = if matches!(error, AiError::InvalidConfiguration(_)) {
            AiGraphqlQueryPlanFailureCode::CapabilityStale
        } else {
            AiGraphqlQueryPlanFailureCode::InvalidArguments
        };
        Self { error, code }
    }
}

impl From<PlanCompileError> for AiError {
    fn from(error: PlanCompileError) -> Self {
        error.error
    }
}

// The schema and its validator always travel together, including when a
// subscription replaces the base operation's plan schema.
#[derive(Clone, Debug)]
struct PlanSchema {
    value: Value,
    validator: Arc<OnceLock<Option<AssertUnwindSafe<jsonschema::Validator>>>>,
}

impl PlanSchema {
    fn new(value: Value) -> Self {
        Self {
            value,
            validator: Arc::default(),
        }
    }

    fn validator(&self, message: &str) -> Result<&jsonschema::Validator, AiError> {
        self.validator
            .get_or_init(|| {
                // Built-in validation has no host callbacks and does not
                // mutate the plan contract. Preserve the public unwind traits.
                jsonschema::validator_for(&self.value)
                    .ok()
                    .map(AssertUnwindSafe)
            })
            .as_ref()
            .map(|validator| &validator.0)
            .ok_or_else(|| configuration_error(message))
    }
}

struct CompiledVariableSchema {
    value: Value,
    validator: jsonschema::Validator,
}

// The compiler supplies these keys from the finished SDL and admitted
// semantic metadata. Each cache shares one schema, catalogue and limits.
type VariableSchemaKey = (String, Option<String>, ServerPageSchema, bool);
type VariableSchemaCache = BTreeMap<VariableSchemaKey, Arc<CompiledVariableSchema>>;

#[derive(Clone, Default)]
struct VariableSchemas(Arc<Mutex<VariableSchemaCache>>);

impl std::fmt::Debug for VariableSchemas {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VariableSchemas")
            .finish_non_exhaustive()
    }
}

/// One deterministic provider-facing query capability segment.
#[derive(Clone, Debug)]
pub struct AiGraphqlQueryCapability {
    id: AiToolId,
    operation: GraphqlSemanticOperationDescriptor,
    description: String,
    argument_schema: PlanSchema,
    compact_argument_schema: PlanSchema,
    variable_schemas: VariableSchemas,
    fingerprint: String,
    contract_fingerprint: String,
    schema_fingerprint: String,
    target_id: GraphqlExecutionTargetId,
    // Shared by every capability of one catalogue. A private copy per
    // capability made catalogue memory and compile time quadratic in the
    // number of roots.
    semantic_catalog: ValidatedSemanticCatalog,
    schema: Arc<FinishedSchema>,
    limits: AiGraphqlQueryCapabilityLimits,
    output: QueryOutput,
    relationship_argument_depth: u8,
    // Input-type names recovered once, on the first signature or shared
    // rendering, and shared by clones. Derived from the fields above.
    input_type_names: InputTypeNames,
}

/// Server-owned keyset page input schema of one compiled variable.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
enum ServerPageSchema {
    /// An ordinary variable.
    None,
    /// The server-owned keyset page of a first page.
    Limit,
    /// The server-owned keyset page of a continued page.
    LimitAfter,
}

/// Lazily recovered input-type names of one capability's compact schema.
#[derive(Clone, Debug, Default)]
struct InputTypeNames(Arc<OnceLock<Arc<BTreeMap<String, String>>>>);

impl AiGraphqlQueryCapability {
    fn variable_schema(
        &self,
        graphql_type: &str,
        description: Option<&str>,
        server_keyset_page: ServerPageSchema,
        changed_where_schema: Option<&Value>,
    ) -> Result<Arc<CompiledVariableSchema>, AiError> {
        const MAXIMUM_CACHED_VARIABLE_SCHEMAS: usize = 128;

        let key = (
            graphql_type.to_owned(),
            description.map(str::to_owned),
            server_keyset_page,
            changed_where_schema.is_some(),
        );
        let mut cache = self
            .variable_schemas
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(compiled) = cache.get(&key) {
            return Ok(Arc::clone(compiled));
        }
        let value = if let Some(projected) = changed_where_schema {
            projected.clone()
        } else if server_keyset_page != ServerPageSchema::None {
            // The compiler supplies only a limit, and for a continued page
            // its server-held position. The resolver applies its page cap
            // and the schema supplies the other input defaults.
            let maximum = self
                .limits
                .maximum_list_items
                .min(self.limits.maximum_result_records);
            let mut value = if server_keyset_page == ServerPageSchema::LimitAfter {
                json!({
                    "type": "object",
                    "properties": {
                        "limit": bounded_integer_schema(1, i64::from(maximum)),
                        "after": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": AI_GRAPHQL_QUERY_MAXIMUM_CURSOR_BYTES,
                        },
                    },
                    "required": ["limit", "after"],
                    "additionalProperties": false,
                })
            } else {
                json!({
                    "type": "object",
                    "properties": { "limit": bounded_integer_schema(1, i64::from(maximum)) },
                    "required": ["limit"],
                    "additionalProperties": false,
                })
            };
            insert_description(&mut value, description)?;
            value
        } else {
            input_type_schema(
                &self.schema,
                &self.semantic_catalog,
                graphql_type,
                description,
                self.limits,
                0,
                &mut Vec::new(),
            )?
        };
        let value = finish_json_schema(value)?;
        let validator = jsonschema::validator_for(&value)
            .map_err(|_| configuration_error("compiled variable schema is invalid"))?;
        let compiled = Arc::new(CompiledVariableSchema { value, validator });
        if cache.len() < MAXIMUM_CACHED_VARIABLE_SCHEMAS {
            cache.insert(key, Arc::clone(&compiled));
        }
        Ok(compiled)
    }

    /// Returns the stable public subgraph/root capability ID.
    pub fn id(&self) -> &AiToolId {
        &self.id
    }

    /// Returns the model-safe root description.
    pub fn description(&self) -> &str {
        &self.description
    }

    /// Returns the finite JSON Schema 2020-12 query-plan contract.
    pub fn argument_schema(&self) -> &Value {
        &self.argument_schema.value
    }

    /// Returns the compact non-recursive provider-facing plan schema.
    ///
    /// The compact schema is a reversible projection of the unchanged closed
    /// execution plan. It contains only public schema names and finite typed
    /// arguments; it never accepts GraphQL text, aliases, fragments, targets,
    /// introspection, SQL, URLs, or callbacks.
    pub fn compact_argument_schema(&self) -> &Value {
        &self.compact_argument_schema.value
    }

    /// Renders [`Self::compact_argument_schema`] with each repeated input
    /// type defined once in a shared type dictionary.
    ///
    /// The rendering is lossless and model-facing only:
    /// [`AiSharedTypePlanSchema::expand`] returns the compact schema, the
    /// capability fingerprint is unaffected, and plans are still validated
    /// against the unchanged closed schema. Dictionary entries are named
    /// after the GraphQL input types they were generated from.
    ///
    /// # Errors
    ///
    /// Returns an error when the compact schema cannot be rendered.
    pub fn shared_type_plan_schema(&self) -> Result<AiSharedTypePlanSchema, AiError> {
        AiSharedTypePlanSchema::compile(self.compact_argument_schema(), &self.input_type_names())
    }

    /// Compact typed signature of this capability for broker version 2.
    ///
    /// The signature renders [`Self::compact_argument_schema`] with every
    /// GraphQL input type referenced by name, plus the selection tree. It is
    /// model-facing only: plans are validated against the unchanged closed
    /// schema and the capability fingerprint is unaffected.
    ///
    /// # Errors
    ///
    /// Returns an error when the compact schema cannot be rendered.
    pub fn capability_signature(&self) -> Result<crate::AiCapabilitySignature, AiError> {
        self.signature_for_plan_schema(self.compact_argument_schema(), &self.input_type_names())
    }

    fn signature_for_plan_schema(
        &self,
        compact: &Value,
        names: &BTreeMap<String, String>,
    ) -> Result<crate::AiCapabilitySignature, AiError> {
        let mut signature = crate::AiCapabilitySignature::compile(
            self.field_name(),
            AiSharedTypePlanSchema::compile_named(compact, names)?,
        )?;
        if let (Some(visibility), QueryOutput::Entity { entity, .. }) =
            (&self.schema.resolver_visibility, &self.output)
        {
            signature
                .bind_relationship_targets(entity.clone(), Arc::clone(&visibility.relationships));
        }
        Ok(signature)
    }

    /// GraphQL input-type names of the compact schema's subschemas, keyed for
    /// [`AiSharedTypePlanSchema::compile`].
    ///
    /// Recovering them regenerates the whole compact schema, which for a
    /// wide entity costs far more than rendering a signature, and broker
    /// describe and describe-type render one on every call. The table is
    /// recovered once per capability and kept; it is small, unlike the
    /// signature it names.
    fn input_type_names(&self) -> Arc<BTreeMap<String, String>> {
        Arc::clone(
            self.input_type_names
                .0
                .get_or_init(|| Arc::new(self.recover_input_type_names())),
        )
    }

    fn recover_input_type_names(&self) -> BTreeMap<String, String> {
        // Names are recovered by regenerating the compact schema with a
        // recorder. A schema that does not regenerate identically still
        // shares its types under positional names.
        let (regenerated, names) = record_input_type_names(|| {
            AiGraphqlQueryCapabilityOptions::new(self.relationship_argument_depth).and_then(
                |options| {
                    build_compact_plan_schema(
                        &self.schema,
                        &self.semantic_catalog,
                        &self.operation,
                        &self.output,
                        self.limits,
                        &options,
                    )
                },
            )
        });
        if regenerated.is_ok_and(|schema| schema == self.compact_argument_schema.value) {
            names
        } else {
            BTreeMap::new()
        }
    }

    pub(crate) fn field_visible(&self, entity: &str, field: &GraphqlSemanticFieldMetadata) -> bool {
        self.schema.field_visible(entity, field)
    }

    pub(crate) fn indexes_field(
        &self,
        entity: &str,
        field: &GraphqlSemanticFieldMetadata,
    ) -> Result<bool, AiError> {
        if self.schema.resolver_visibility.is_none() {
            return Ok(true);
        }
        if field.relationship.is_none() {
            return Ok(self.field_visible(entity, field));
        }
        Ok(selectable_relationship(
            &self.schema,
            &self.semantic_catalog,
            entity,
            field,
            self.limits,
            0,
            &[entity.to_owned()],
        )?
        .is_some())
    }

    /// Returns the complete capability fingerprint.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Returns the fingerprint of this root's model-facing contract: its
    /// identity, target, semantic operation, plan schemas and limits, and
    /// the resolved inputs that shape what is advertised or compiled (output
    /// route and projection, injected root bound, keyset page argument,
    /// continuation page-info fields and relationship-argument depth).
    /// Operation assurance is not part of it: it is enforced at execution.
    ///
    /// Unlike [`Self::fingerprint`] it omits the finished-schema and
    /// semantic-catalogue fingerprints, so an edit that leaves this root's
    /// own contract unchanged (for example to another root of the same
    /// catalogue) leaves it unchanged too. It identifies what a model was
    /// shown, never what may execute: execution still binds
    /// [`Self::fingerprint`].
    pub fn contract_fingerprint(&self) -> &str {
        &self.contract_fingerprint
    }

    /// Returns the exact public GraphQL root field.
    pub fn field_name(&self) -> &str {
        &self.operation.field_name
    }

    /// Returns the public entity this root was generated for, when it is a
    /// generated entity operation.
    pub fn generated_entity_name(&self) -> Option<&str> {
        self.operation.generated_entity_name.as_deref()
    }

    /// Returns the generated operation category of this root, when it has one.
    pub fn generated_category(&self) -> Option<GeneratedGraphqlOperationCategory> {
        self.operation.generated_category
    }

    /// Returns the exact logical execution target.
    pub fn target_id(&self) -> &GraphqlExecutionTargetId {
        &self.target_id
    }

    /// Returns the active finished-SDL fingerprint.
    pub fn finished_schema_fingerprint(&self) -> &str {
        &self.schema_fingerprint
    }

    /// Returns the canonical semantic-catalogue fingerprint.
    pub fn semantic_catalog_fingerprint(&self) -> &str {
        &self.semantic_catalog.fingerprint
    }

    /// Returns the exact semantic operation fingerprint.
    pub fn semantic_operation_fingerprint(&self) -> &str {
        &self.operation.fingerprint
    }

    /// Returns whether this is an opt-in generated aggregate root.
    pub fn is_aggregate(&self) -> bool {
        self.operation.generated_category == Some(GeneratedGraphqlOperationCategory::Aggregate)
    }

    /// Returns conservative result-record bounds owned by the closed compiler.
    ///
    /// The estimate is independent of runtime data and grants no authority.
    /// Relationship selections remain subject to the total-record ceiling.
    pub fn result_record_cost_estimate(&self) -> AiGraphqlResultRecordCostEstimate {
        let root_bound_required = self.output.requires_root_bound();
        let maximum_root_records = match self.output {
            QueryOutput::Scalar {
                maximum_items: Some(maximum),
                ..
            } => maximum,
            QueryOutput::Entity { .. } | QueryOutput::Aggregate { .. } if root_bound_required => {
                self.limits
                    .maximum_list_items
                    .min(self.limits.maximum_result_records)
            }
            QueryOutput::Entity { .. } | QueryOutput::Scalar { .. } => 1,
            QueryOutput::Aggregate { .. } => self.limits.maximum_result_records,
        };
        AiGraphqlResultRecordCostEstimate {
            maximum_root_records,
            maximum_total_records: self.limits.maximum_result_records,
            root_bound_required,
        }
    }

    /// Compiles one typed plan into an exact immutable execution contract.
    ///
    /// # Errors
    ///
    /// Returns a safe input error for unknown, hidden, cyclic, stale,
    /// excessive, malformed, or unbounded plan content.
    pub fn compile(&self, plan: Value) -> Result<AiCompiledGraphqlQuery, AiError> {
        self.compile_plan(plan).map_err(AiError::from)
    }

    fn compile_plan(&self, plan: Value) -> Result<AiCompiledGraphqlQuery, PlanCompileError> {
        prevalidate_json_plan(self, &plan)?;
        let validator = self
            .argument_schema
            .validator("query capability schema is invalid")?;
        if !validator.is_valid(&plan) {
            return Err(input_error("query plan does not match the capability schema").into());
        }
        let typed_plan: AiGraphqlQueryPlan = serde_json::from_value(plan.clone())
            .map_err(|_| input_error("query plan has an invalid shape"))?;
        self.compile_typed_plan(typed_plan, &plan, GraphqlOperationKind::Query)
    }

    /// Compiles one compact provider plan through the same authoritative
    /// schema-derived compiler as [`Self::compile`].
    ///
    /// # Errors
    ///
    /// Returns a safe input error for an unknown, hidden, stale, cyclic,
    /// over-depth, over-cardinality, or over-budget public selection.
    pub fn compile_compact(&self, plan: Value) -> Result<AiCompiledGraphqlQuery, AiError> {
        self.compile_compact_plan(plan).map_err(AiError::from)
    }

    /// Whether this root returns continuable keyset pages: a generated keyset
    /// list whose page argument is server-owned and whose connection exposes
    /// `pageInfo { hasNextPage endCursor }`.
    pub fn supports_continuation(&self) -> bool {
        self.keyset_page_info_fields().is_some()
    }

    fn keyset_page_info_fields(&self) -> Option<KeysetPageInfoFields> {
        keyset_page_info_fields(&self.schema, &self.operation, &self.output)
    }

    /// Compiles one compact plan as a continuable keyset page.
    ///
    /// The plan is the same compact plan [`Self::compile_compact`] accepts.
    /// The compiler additionally selects the connection's page info and, for
    /// a later page, supplies `after` as the server-owned keyset position.
    /// `after` must be an end cursor a previous page of the same plan
    /// returned through [`AiCompiledGraphqlQuery::take_page_info`]; the
    /// resolver still applies its own authorization and row policy to every
    /// page, so a cursor only ever moves the position.
    ///
    /// # Errors
    ///
    /// Returns a configuration error when the root does not support
    /// continuation, and a safe input error for an invalid plan or cursor.
    pub fn compile_compact_page(
        &self,
        plan: Value,
        after: Option<&str>,
    ) -> Result<AiCompiledGraphqlQuery, AiError> {
        let fields = self
            .keyset_page_info_fields()
            .ok_or_else(|| configuration_error("query capability does not support continuation"))?;
        if after.is_some_and(|cursor| {
            cursor.is_empty()
                || cursor.len() > AI_GRAPHQL_QUERY_MAXIMUM_CURSOR_BYTES
                || cursor.chars().any(char::is_control)
        }) {
            return Err(input_error("continuation cursor is invalid"));
        }
        let page = ServerPage { fields, after };
        self.compile_compact_plan_page(plan, Some(&page))
            .map_err(AiError::from)
    }

    fn compile_compact_plan(
        &self,
        plan: Value,
    ) -> Result<AiCompiledGraphqlQuery, PlanCompileError> {
        self.compile_compact_plan_page(plan, None)
    }

    fn compile_compact_plan_page(
        &self,
        plan: Value,
        page: Option<&ServerPage<'_>>,
    ) -> Result<AiCompiledGraphqlQuery, PlanCompileError> {
        prevalidate_json_plan(self, &plan)?;
        let validator = self
            .compact_argument_schema
            .validator("compact query capability schema is invalid")?;
        if !validator.is_valid(&plan) {
            // Keep the pre-v3 closed plan readable for host-owned persisted
            // work and a bounded migration window. It is never advertised by
            // the v3 model definition and remains subject to the same final
            // schema-derived compiler and budgets.
            if page.is_none() && plan.get("fields").is_some() && plan.get("selections").is_none() {
                return self.compile_plan(plan);
            }
            return Err(
                input_error("compact query plan does not match the capability schema").into(),
            );
        }
        let compact: AiCompactGraphqlQueryPlan = serde_json::from_value(plan.clone())
            .map_err(|_| input_error("compact query plan has an invalid shape"))?;
        let expanded = self.expand_compact_plan(compact)?;
        self.compile_typed_plan_page(expanded, &plan, GraphqlOperationKind::Query, page)
    }

    /// Staged compact compilation that converts every correctable local
    /// validation failure into a bounded model-safe envelope. The authoritative
    /// compiler remains the final validator.
    pub fn compile_compact_correctable(
        &self,
        plan: Value,
    ) -> Result<AiCompiledGraphqlQuery, AiGraphqlQueryPlanCorrection> {
        self.compile_compact_plan(plan)
            .map_err(|error| AiGraphqlQueryPlanCorrection {
                version: 1,
                code: error.code,
                maximum_selected_fields: self.limits.maximum_selected_fields,
                maximum_relationship_depth: self.limits.maximum_depth,
                maximum_result_records: self.limits.maximum_result_records,
                maximum_result_bytes: self.limits.maximum_result_bytes,
            })
    }

    fn expand_compact_plan(
        &self,
        compact: AiCompactGraphqlQueryPlan,
    ) -> Result<AiGraphqlQueryPlan, PlanCompileError> {
        if compact.selections.len() > self.limits.maximum_selected_fields as usize {
            return Err(PlanCompileError::invalid_input(
                AiGraphqlQueryPlanFailureCode::SelectionTooLarge,
                "compact query selection is too large",
            ));
        }
        let mut plan = AiGraphqlQueryPlan {
            arguments: compact.arguments,
            maximum_items: compact.maximum_items,
            ..AiGraphqlQueryPlan::default()
        };
        let mut selected_relationships = BTreeSet::new();
        for selection in &compact.selections {
            expand_compact_selection(
                &mut plan,
                selection,
                &compact.relationship_arguments,
                &compact.relationship_maximum_items,
                &mut selected_relationships,
                self.limits.maximum_depth,
            )?;
        }
        if compact
            .relationship_arguments
            .keys()
            .chain(compact.relationship_maximum_items.keys())
            .any(|path| !selected_relationships.contains(path))
        {
            return Err(input_error(
                "compact query relationship options do not match a selected path",
            )
            .into());
        }
        Ok(plan)
    }

    fn compile_typed_plan(
        &self,
        plan: AiGraphqlQueryPlan,
        fingerprint_plan: &Value,
        expected_kind: GraphqlOperationKind,
    ) -> Result<AiCompiledGraphqlQuery, PlanCompileError> {
        self.compile_typed_plan_page(plan, fingerprint_plan, expected_kind, None)
    }

    fn changed_where_classification(
        &self,
        root: &SchemaField,
        arguments: &Map<String, Value>,
    ) -> Option<DataClassification> {
        let argument = generated_changed_argument(root, &self.operation)?;
        let predicates = arguments.get(argument)?.as_object()?;
        self.changed_where_entity()?
            .fields
            .iter()
            .filter(|field| predicates.contains_key(&field.field_name))
            .map(|field| classification(field.classification))
            .max()
    }

    fn changed_where_entity(
        &self,
    ) -> Option<&graphql_orm_operation_catalog::GraphqlEntitySemanticMetadata> {
        let name = self.operation.generated_entity_name.as_deref()?;
        find_semantic_entity(&self.semantic_catalog, name)
    }

    fn compile_typed_plan_page(
        &self,
        plan: AiGraphqlQueryPlan,
        fingerprint_plan: &Value,
        expected_kind: GraphqlOperationKind,
        page: Option<&ServerPage<'_>>,
    ) -> Result<AiCompiledGraphqlQuery, PlanCompileError> {
        if page.is_some() && expected_kind != GraphqlOperationKind::Query {
            return Err(configuration_error("only a query compiles as a page").into());
        }
        if self.operation.kind != expected_kind {
            return Err(configuration_error(
                "semantic operation kind does not match the plan compiler",
            )
            .into());
        }
        let mut context = CompileContext::new(self);
        let root_field = self
            .schema
            .operation_root_field(expected_kind, &self.operation.field_name)?;
        let inject_root_bound = root_bound_argument(&self.schema, root_field, &self.output)?;
        let arguments = context.compile_arguments(
            &root_field.arguments,
            &self.operation.arguments,
            &plan.arguments,
            plan.maximum_items,
            self.output.requires_root_bound(),
            inject_root_bound,
            generated_keyset_page_argument(&self.schema, &self.operation),
            page.map(|page| page.after),
            generated_changed_argument(root_field, &self.operation)
                .zip(root_field.changed_where.as_deref()),
        )?;
        if page.is_some() && plan.maximum_items.is_none() {
            return Err(input_error("query collection bound is missing or unexpected").into());
        }

        let (projection, disclosure) = match &self.output {
            QueryOutput::Entity {
                entity,
                route,
                result_floor,
            } => {
                let selection = EntityPlanRef {
                    fields: &plan.fields,
                    relationships: &plan.relationships,
                };
                let mut ancestry = vec![entity.clone()];
                let (entity_projection, entity_disclosure) =
                    context.compile_entity_selection(entity, selection, &mut ancestry, 0)?;
                let maximum = plan.maximum_items.unwrap_or(1);
                let (mut projection, mut disclosure) =
                    wrap_projection_route(route, entity_projection, entity_disclosure, maximum);
                if let Some(floor) = result_floor {
                    tighten_disclosure_root(&mut disclosure, *floor);
                }
                // The page info is server state: it is selected beside the
                // connection's edges but is not part of the disclosure
                // schema, and the runtime removes it before disclosure.
                if let Some(page) = page {
                    let inner = projection
                        .strip_suffix(" }")
                        .ok_or_else(|| configuration_error("page projection is malformed"))?;
                    projection = format!(
                        "{inner} {} {{ {} {} }} }}",
                        page.fields.page_info, page.fields.has_next_page, page.fields.end_cursor
                    );
                }
                (projection, disclosure)
            }
            QueryOutput::Scalar {
                classification,
                maximum_items,
            } => {
                if !plan.fields.is_empty()
                    || !plan.relationships.is_empty()
                    || maximum_items.is_some() != plan.maximum_items.is_some()
                    || plan.maximum_items.is_some_and(|requested| {
                        requested == 0 || maximum_items.is_none_or(|maximum| requested > maximum)
                    })
                {
                    return Err(input_error("scalar query plans cannot select fields").into());
                }
                let scalar =
                    AiDisclosureShape::scalar(AiDisclosureRule::exportable(*classification));
                let disclosure = match plan.maximum_items {
                    Some(maximum) => AiDisclosureShape::list(
                        AiDisclosureRule::exportable(*classification),
                        maximum,
                        scalar,
                    ),
                    None => scalar,
                };
                (String::new(), disclosure)
            }
            QueryOutput::Aggregate {
                entity,
                projection,
                groups_field,
                metrics_field,
                value_fields,
            } => {
                if !plan.fields.is_empty() || !plan.relationships.is_empty() {
                    return Err(
                        input_error("aggregate query plans use a fixed result shape").into(),
                    );
                }
                (
                    projection.clone(),
                    exact_aggregate_disclosure(
                        &self.schema,
                        &self.semantic_catalog,
                        entity,
                        groups_field,
                        metrics_field,
                        value_fields,
                        &plan.arguments,
                        plan.maximum_items.ok_or_else(|| {
                            input_error("aggregate result group bound is missing")
                        })?,
                    )?,
                )
            }
        };
        context.ensure_totals()?;

        let variable_schema = context.variable_schema()?;
        let variables = context.variables;
        let variable_definitions = context.variable_definitions;
        let variable_clause = if variable_definitions.is_empty() {
            String::new()
        } else {
            format!("({})", variable_definitions.join(", "))
        };
        let argument_clause = if arguments.is_empty() {
            String::new()
        } else {
            format!("({})", arguments.join(", "))
        };
        let mut fingerprint_input = json!({
            "version": match expected_kind {
                GraphqlOperationKind::Query => AI_GRAPHQL_QUERY_CAPABILITY_VERSION,
                GraphqlOperationKind::Mutation => AI_GRAPHQL_MUTATION_CAPABILITY_VERSION,
                GraphqlOperationKind::Subscription => AI_GRAPHQL_SUBSCRIPTION_CAPABILITY_VERSION,
                _ => 0,
            },
            "capability_fingerprint": self.fingerprint,
            "plan": fingerprint_plan,
        });
        // A page is a distinct plan: its document selects page info and its
        // position is part of its variables. Unpaged fingerprints are
        // unchanged.
        if let (Some(page), Some(object)) = (page, fingerprint_input.as_object_mut()) {
            object.insert(
                "page".to_owned(),
                json!({"version": 1, "after": page.after}),
            );
        }
        let plan_fingerprint = sha256_json(&fingerprint_input);
        let operation_name = format!(
            "{}_{}",
            match expected_kind {
                GraphqlOperationKind::Query => "AiQuery",
                GraphqlOperationKind::Mutation => "AiMutation",
                GraphqlOperationKind::Subscription => "AiSubscription",
                _ => return Err(configuration_error("unsupported plan operation kind").into()),
            },
            &plan_fingerprint[..20]
        );
        let operation_keyword = match expected_kind {
            GraphqlOperationKind::Query => "query",
            GraphqlOperationKind::Mutation => "mutation",
            GraphqlOperationKind::Subscription => "subscription",
            _ => return Err(configuration_error("unsupported plan operation kind").into()),
        };
        let document = if projection.is_empty() {
            format!(
                "{operation_keyword} {operation_name}{variable_clause} {{ {}{argument_clause} }}",
                self.operation.field_name
            )
        } else {
            format!(
                "{operation_keyword} {operation_name}{variable_clause} {{ {}{argument_clause} {projection} }}",
                self.operation.field_name
            )
        };
        async_graphql::parser::parse_query(&document)
            .map_err(|_| configuration_error("compiled query document is invalid"))?;
        let predicate_classification = self
            .changed_where_classification(root_field, &plan.arguments)
            .unwrap_or(DataClassification::Public);
        let disclosure = AiDisclosureShape::object(
            AiDisclosureRule::exportable(
                maximum_classification(&disclosure).max(predicate_classification),
            ),
            [(self.operation.field_name.clone(), disclosure)],
        );
        let disclosure_schema = AiDisclosureSchema::new(
            match expected_kind {
                GraphqlOperationKind::Query => {
                    format!("automatic-query-v{AI_GRAPHQL_QUERY_CAPABILITY_VERSION}")
                }
                GraphqlOperationKind::Mutation => {
                    format!("classified-mutation-v{AI_GRAPHQL_MUTATION_CAPABILITY_VERSION}")
                }
                GraphqlOperationKind::Subscription => {
                    format!("bounded-subscription-v{AI_GRAPHQL_SUBSCRIPTION_CAPABILITY_VERSION}")
                }
                _ => return Err(configuration_error("unsupported plan operation kind").into()),
            },
            disclosure,
        )?;
        if disclosure_schema
            .maximum_graphql_record_count()
            .is_none_or(|records| records > u64::from(self.limits.maximum_result_records))
        {
            return Err(PlanCompileError::invalid_input(
                AiGraphqlQueryPlanFailureCode::ResultBudgetExceeded,
                "operation selection exceeds the total result record budget",
            ));
        }
        let projection_fingerprint = sha256_json(&json!({
            "capability": self.fingerprint,
            "plan": plan_fingerprint,
            "document": document,
            "disclosure": disclosure_schema.fingerprint(),
        }));
        let contract = GraphqlOperationContract::new(
            self.target_id.clone(),
            self.schema_fingerprint.clone(),
            operation_name,
            &document,
            projection_fingerprint.clone(),
            disclosure_schema.fingerprint().to_owned(),
        )
        .map_err(|_| configuration_error("compiled query contract is invalid"))?
        .with_validated_semantic_operation(
            &self.semantic_catalog,
            expected_kind,
            &self.operation.field_name,
            &document,
        )
        .map_err(|_| configuration_error("semantic query contract is stale"))?;
        let descriptor = AiToolDescriptor::new(
            self.id.as_str(),
            &self.description,
            match expected_kind {
                GraphqlOperationKind::Query => AiToolOperationKind::Query,
                GraphqlOperationKind::Mutation => AiToolOperationKind::Mutation,
                GraphqlOperationKind::Subscription => AiToolOperationKind::Subscription,
                _ => return Err(configuration_error("unsupported plan operation kind").into()),
            },
            &document,
            variable_schema,
        )?
        .with_result_projection(projection_fingerprint)
        .with_graphql_contract(contract)
        .with_output_limits(
            self.limits.maximum_result_bytes,
            self.limits.maximum_result_records,
        )
        .with_maximum_classification(maximum_classification(disclosure_schema.root()))
        .with_maturity(
            match (expected_kind, self.operation.ai_mutation_execution) {
                (GraphqlOperationKind::Query | GraphqlOperationKind::Subscription, None) => {
                    ToolMaturity::ReadOnly
                }
                (GraphqlOperationKind::Mutation, Some(AiMutationExecutionPolicy::Automatic)) => {
                    ToolMaturity::AutonomousWrite
                }
                (
                    GraphqlOperationKind::Mutation,
                    Some(AiMutationExecutionPolicy::ApprovalRequired),
                ) => ToolMaturity::SupervisedWrite,
                _ => return Err(configuration_error("operation capability is prohibited").into()),
            },
        )
        .with_risk(
            match (expected_kind, self.operation.ai_mutation_execution) {
                (GraphqlOperationKind::Query | GraphqlOperationKind::Subscription, None) => {
                    AiToolRisk::ReadOnly
                }
                (GraphqlOperationKind::Mutation, Some(AiMutationExecutionPolicy::Automatic)) => {
                    AiToolRisk::NonIdempotentWrite
                }
                (
                    GraphqlOperationKind::Mutation,
                    Some(AiMutationExecutionPolicy::ApprovalRequired),
                ) => AiToolRisk::NonIdempotentWrite,
                _ => return Err(configuration_error("operation capability is prohibited").into()),
            },
            match (expected_kind, self.operation.ai_mutation_execution) {
                (GraphqlOperationKind::Query | GraphqlOperationKind::Subscription, None)
                | (GraphqlOperationKind::Mutation, Some(AiMutationExecutionPolicy::Automatic)) => {
                    AiApprovalRule::None
                }
                (
                    GraphqlOperationKind::Mutation,
                    Some(AiMutationExecutionPolicy::ApprovalRequired),
                ) => AiApprovalRule::OneShot,
                _ => return Err(configuration_error("operation capability is prohibited").into()),
            },
        )
        .with_idempotent(matches!(
            expected_kind,
            GraphqlOperationKind::Query | GraphqlOperationKind::Subscription
        ));
        Ok(AiCompiledGraphqlQuery {
            capability_fingerprint: self.fingerprint.clone(),
            plan_fingerprint,
            descriptor,
            disclosure_schema,
            variables: Value::Object(variables),
            page_info: page.map(|page| (self.operation.field_name.clone(), page.fields.clone())),
        })
    }
}

/// The one argument-free field of `fields` named `name` in any field case,
/// with type `ty` when given.
fn unique_case_insensitive_field<'a>(
    fields: &'a BTreeMap<String, SchemaField>,
    name: &str,
    ty: Option<&str>,
) -> Option<(String, &'a SchemaField)> {
    let mut matching = fields
        .iter()
        .filter(|(candidate, _)| candidate.eq_ignore_ascii_case(name));
    let (found, field) = matching.next()?;
    (matching.next().is_none() && field.arguments.is_empty() && ty.is_none_or(|ty| field.ty == ty))
        .then(|| (found.clone(), field))
}

/// Server-owned page request of one continuable keyset page.
struct ServerPage<'a> {
    fields: KeysetPageInfoFields,
    after: Option<&'a str>,
}

#[allow(clippy::too_many_arguments)]
fn exact_aggregate_disclosure(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    entity_name: &str,
    groups_field: &str,
    metrics_field: &str,
    value_fields: &[String],
    arguments: &Map<String, Value>,
    maximum_groups: u32,
) -> Result<AiDisclosureShape, AiError> {
    let entity = semantic_entity(catalog, entity_name)?;
    let group_values = aggregate_argument_array_optional(arguments, "groupBy")?.unwrap_or(&[]);
    let metric_values = aggregate_argument_array(arguments, "metrics")?;
    let mut group_identities = Vec::with_capacity(group_values.len());
    let mut group_classification = None;
    for value in group_values {
        let selected = value
            .as_str()
            .ok_or_else(|| input_error("aggregate grouping field is invalid"))?;
        let field = aggregate_semantic_field(entity, selected)?;
        if !field.groupable {
            return Err(input_error("aggregate grouping field is unavailable"));
        }
        ensure_aggregate_field_exportable(schema, &entity.entity_name, field)?;
        group_classification = Some(
            group_classification
                .unwrap_or(DataClassification::Public)
                .max(classification(field.classification)),
        );
        group_identities.push(vec![Value::String(field.field_name.clone()), Value::Null]);
    }

    let mut metric_identities = Vec::with_capacity(metric_values.len());
    let mut metric_classification = None;
    for value in metric_values {
        let metric = value
            .as_object()
            .ok_or_else(|| input_error("aggregate metric is invalid"))?;
        let operator_value = aggregate_object_value(metric, "operator")?
            .as_str()
            .ok_or_else(|| input_error("aggregate metric operator is invalid"))?;
        let (operator, rendered_operator) = aggregate_operator(operator_value)?;
        let selected_field =
            aggregate_object_value_optional(metric, "field")?.filter(|value| !value.is_null());
        let (field_identity, selected_classification) = match selected_field {
            Some(value) => {
                let selected = value
                    .as_str()
                    .ok_or_else(|| input_error("aggregate metric field is invalid"))?;
                let field = aggregate_semantic_field(entity, selected)?;
                ensure_aggregate_field_exportable(schema, &entity.entity_name, field)?;
                if !field.aggregate_operators.contains(&operator) {
                    return Err(input_error("aggregate metric operator is unavailable"));
                }
                (
                    Value::String(field.field_name.clone()),
                    classification(field.classification),
                )
            }
            None if operator == GraphqlAggregateOperator::Count => {
                (Value::Null, classification(entity.default_classification))
            }
            None => {
                return Err(input_error(
                    "aggregate metric field is required for this operator",
                ));
            }
        };
        metric_classification = Some(
            metric_classification
                .unwrap_or(DataClassification::Public)
                .max(selected_classification),
        );
        metric_identities.push(vec![
            field_identity,
            Value::String(rendered_operator.to_owned()),
        ]);
    }

    let field_identity_name = unique_semantic_key(value_fields.iter(), "field")
        .map_err(|_| configuration_error("aggregate result field identity is ambiguous"))?
        .cloned()
        .ok_or_else(|| configuration_error("aggregate result field identity is missing"))?;
    let operator_identity_name = unique_semantic_key(value_fields.iter(), "operator")
        .map_err(|_| configuration_error("aggregate result operator identity is ambiguous"))?
        .cloned()
        .ok_or_else(|| configuration_error("aggregate result operator identity is missing"))?;
    let group_classification =
        group_classification.unwrap_or_else(|| classification(entity.default_classification));
    let metric_classification =
        metric_classification.unwrap_or_else(|| classification(entity.default_classification));
    let groups = aggregate_result_list(
        group_classification,
        value_fields,
        &field_identity_name,
        &operator_identity_name,
        group_identities,
    );
    let metrics = aggregate_result_list(
        metric_classification,
        value_fields,
        &field_identity_name,
        &operator_identity_name,
        metric_identities,
    );
    let row_classification = group_classification.max(metric_classification);
    Ok(AiDisclosureShape::list(
        AiDisclosureRule::exportable(row_classification),
        maximum_groups,
        AiDisclosureShape::object(
            AiDisclosureRule::exportable(row_classification),
            [
                (groups_field.to_owned(), groups),
                (metrics_field.to_owned(), metrics),
            ],
        ),
    ))
}

fn aggregate_argument_array<'a>(
    arguments: &'a Map<String, Value>,
    expected: &str,
) -> Result<&'a [Value], AiError> {
    aggregate_argument_array_optional(arguments, expected)?
        .ok_or_else(|| input_error("aggregate query plan omits a required selection"))
}

fn aggregate_argument_array_optional<'a>(
    arguments: &'a Map<String, Value>,
    expected: &str,
) -> Result<Option<&'a [Value]>, AiError> {
    Ok(aggregate_object_value_optional(arguments, expected)?
        .and_then(Value::as_array)
        .map(Vec::as_slice))
}

fn aggregate_object_value<'a>(
    object: &'a Map<String, Value>,
    expected: &str,
) -> Result<&'a Value, AiError> {
    aggregate_object_value_optional(object, expected)?
        .ok_or_else(|| input_error("aggregate metric is missing a required field"))
}

fn aggregate_object_value_optional<'a>(
    object: &'a Map<String, Value>,
    expected: &str,
) -> Result<Option<&'a Value>, AiError> {
    let name = unique_semantic_key(object.keys(), expected)
        .map_err(|_| input_error("aggregate plan repeats a normalised key"))?;
    Ok(name.and_then(|name| object.get(name)))
}

/// Finds the one name whose normalised spelling matches `expected`.
///
/// Structural aggregate keys follow the configured GraphQL case, so they are
/// matched by normalised spelling. Two names with the same normalised key are
/// refused rather than resolved by iteration order.
fn unique_semantic_key<'a, I>(names: I, expected: &str) -> Result<Option<&'a String>, ()>
where
    I: Iterator<Item = &'a String>,
{
    let expected = semantic_name_key(expected);
    let mut matches = names.filter(|name| semantic_name_key(name) == expected);
    let first = matches.next();
    if matches.next().is_some() {
        return Err(());
    }
    Ok(first)
}

fn aggregate_semantic_field<'a>(
    entity: &'a graphql_orm_operation_catalog::GraphqlEntitySemanticMetadata,
    selected: &str,
) -> Result<&'a GraphqlSemanticFieldMetadata, AiError> {
    entity
        .fields
        .iter()
        // Exact canonical field names only: a normalised spelling could
        // select a different, private field than the one admitted.
        .find(|field| field.field_name == selected)
        .ok_or_else(|| input_error("aggregate selected an unknown field"))
}

fn ensure_aggregate_field_exportable(
    schema: &FinishedSchema,
    entity: &str,
    field: &GraphqlSemanticFieldMetadata,
) -> Result<(), AiError> {
    if !schema.field_visible(entity, field)
        || field.export != GraphqlSemanticExport::Exportable
        || field.classification == GraphqlSemanticClassification::Secret
    {
        return Err(input_error("aggregate selected a hidden field"));
    }
    Ok(())
}

fn aggregate_operator(value: &str) -> Result<(GraphqlAggregateOperator, &'static str), AiError> {
    match semantic_name_key(value).as_str() {
        "count" => Ok((GraphqlAggregateOperator::Count, "COUNT")),
        "min" => Ok((GraphqlAggregateOperator::Min, "MIN")),
        "max" => Ok((GraphqlAggregateOperator::Max, "MAX")),
        "sum" => Ok((GraphqlAggregateOperator::Sum, "SUM")),
        _ => Err(input_error("aggregate metric operator is unknown")),
    }
}

fn aggregate_result_list(
    classification: DataClassification,
    value_fields: &[String],
    field_identity_name: &str,
    operator_identity_name: &str,
    identities: Vec<Vec<Value>>,
) -> AiDisclosureShape {
    let maximum_items = u32::try_from(identities.len()).unwrap_or(u32::MAX).max(1);
    let scalar = AiDisclosureShape::scalar(AiDisclosureRule::exportable(classification));
    let value = AiDisclosureShape::object(
        AiDisclosureRule::exportable(classification),
        value_fields
            .iter()
            .map(|field| (field.clone(), scalar.clone())),
    );
    AiDisclosureShape::list_with_identity(
        AiDisclosureRule::exportable(classification),
        maximum_items,
        value,
        AiDisclosureListIdentity::exact(
            [
                field_identity_name.to_owned(),
                operator_identity_name.to_owned(),
            ],
            identities,
        ),
    )
}

/// Complete finite capability set for one active finished schema.
#[derive(Clone, Debug)]
pub struct AiGraphqlQueryCapabilityCatalog {
    strict_resolver_catalog: bool,
    diagnostics: Vec<AiGraphqlCapabilityDiagnostic>,
    excluded: Vec<AiGraphqlCapabilityExclusion>,
    semantic_catalog_fingerprint: String,
    finished_schema_fingerprint: String,
    capabilities: BTreeMap<AiToolId, AiGraphqlQueryCapability>,
    fingerprint: String,
}

impl AiGraphqlQueryCapabilityCatalog {
    /// Returns host-only diagnostics for capabilities needing undisclosed input values.
    /// These coordinates are never part of provider-facing schemas or exports.
    pub fn diagnostics(&self) -> &[AiGraphqlCapabilityDiagnostic] {
        &self.diagnostics
    }

    /// Returns every root left out because its compact schema exceeds the
    /// provider contract. The rest of the target compiled normally. Report
    /// these to operators: an excluded root is unavailable to the model.
    pub fn excluded_capabilities(&self) -> &[AiGraphqlCapabilityExclusion] {
        &self.excluded
    }

    /// Compiles every exposed public query root into exactly one segment.
    ///
    /// Unsupported roots and excessive root counts fail readiness. A root
    /// requiring an undisclosed generated member is omitted with a host-only
    /// diagnostic, and a root whose compact schema exceeds the provider
    /// contract is omitted and listed by [`Self::excluded_capabilities`].
    /// Mutations and subscriptions are ignored by this query-only contract.
    ///
    /// # Errors
    ///
    /// Returns an error for stale semantics/SDL, ambiguous output graphs,
    /// unbounded collections, unsupported input shapes, collisions, or
    /// capacity exhaustion.
    pub fn compile(
        subgraph_id: &str,
        target_id: GraphqlExecutionTargetId,
        finished_sdl: &str,
        semantic_catalog: &GraphqlSemanticCatalog,
        limits: AiGraphqlQueryCapabilityLimits,
    ) -> Result<Self, AiError> {
        Self::compile_with_options(
            subgraph_id,
            target_id,
            finished_sdl,
            semantic_catalog,
            limits,
            AiGraphqlQueryCapabilityOptions::default(),
        )
    }

    /// Compiles every exposed public query root with an explicit provider
    /// projection policy.
    ///
    /// Relationship selection, scalar allow-lists, collection bounds, the
    /// canonical typed compiler, and resolver-side validation are unaffected
    /// by the relationship-argument depth. Paths beyond the selected depth
    /// simply cannot carry provider-authored arguments.
    ///
    /// # Errors
    ///
    /// Returns the same fail-closed catalogue errors as [`Self::compile`], or
    /// an error when the provider projection policy is invalid.
    pub fn compile_with_options(
        subgraph_id: &str,
        target_id: GraphqlExecutionTargetId,
        finished_sdl: &str,
        semantic_catalog: &GraphqlSemanticCatalog,
        limits: AiGraphqlQueryCapabilityLimits,
        options: AiGraphqlQueryCapabilityOptions,
    ) -> Result<Self, AiError> {
        Self::compile_inner(
            subgraph_id,
            target_id,
            finished_sdl,
            semantic_catalog,
            limits,
            options,
            None,
        )
    }

    /// Compiles one generated-query target with a reviewed resolver catalogue.
    ///
    /// Provision the receiver pin independently from the export JSON. The v1
    /// decoder validates both the pin and the binding to the full semantic
    /// catalogue. The reviewed export is descriptive evidence. Ordinary
    /// resolver authorization and the broker's current caller policy still apply.
    ///
    /// A relationship must be present in the export and carry an unguarded
    /// `SameAsRoot` reference to a public query root. This first slice has
    /// no row-independent discovery authority for nonpublic relations or
    /// policy-guarded fields, so it omits them for every caller.
    ///
    /// # Errors
    ///
    /// Fails the entire target on missing, invalid, unsupported, stale or
    /// unpinned metadata, SDL drift, or an unavailable selected generated root.
    #[allow(clippy::too_many_arguments)]
    pub fn compile_with_resolver_catalog(
        subgraph_id: &str,
        target_id: GraphqlExecutionTargetId,
        finished_sdl: &str,
        semantic_catalog: &GraphqlSemanticCatalog,
        limits: AiGraphqlQueryCapabilityLimits,
        options: AiGraphqlQueryCapabilityOptions,
        binding: &GraphqlResolverCatalogBindingV1,
        resolver_export: &str,
    ) -> Result<Self, AiError> {
        if resolver_export.len() > limits.maximum_schema_bytes as usize {
            return Err(configuration_error(
                "resolver catalogue export is too large",
            ));
        }
        let resolvers = binding
            .decode_export_json(resolver_export, semantic_catalog)
            .map_err(|_| configuration_error("reviewed resolver catalogue is invalid"))?;
        Self::compile_inner(
            subgraph_id,
            target_id,
            finished_sdl,
            semantic_catalog,
            limits,
            options,
            Some(&resolvers),
        )
    }

    pub(crate) fn is_resolver_pinned(&self) -> bool {
        self.strict_resolver_catalog
    }

    fn compile_inner(
        subgraph_id: &str,
        target_id: GraphqlExecutionTargetId,
        finished_sdl: &str,
        semantic_catalog: &GraphqlSemanticCatalog,
        limits: AiGraphqlQueryCapabilityLimits,
        options: AiGraphqlQueryCapabilityOptions,
        resolver_catalog: Option<&GraphqlResolverCatalog>,
    ) -> Result<Self, AiError> {
        validate_public_token(subgraph_id, "subgraph ID")?;
        let shared_semantic_catalog = ValidatedSemanticCatalog::new(semantic_catalog)
            .map_err(|_| configuration_error("semantic catalogue is invalid"))?;
        if finished_sdl.len() > limits.maximum_schema_bytes as usize {
            return Err(configuration_error("finished GraphQL SDL is too large"));
        }
        validate_limits(limits)?;
        let mut schema = FinishedSchema::parse(finished_sdl)?;
        validate_semantic_entities_against_schema(&schema, semantic_catalog)?;
        if let Some(resolvers) = resolver_catalog {
            schema.bind_resolver_catalog(semantic_catalog, resolvers)?;
        }
        let schema =
            Arc::new(schema.bind_custom_input_disclosure(
                options.custom_input_disclosure(),
                semantic_catalog,
            )?);
        let schema_query_roots = schema.query_root_fields()?;
        let semantic_query_roots = semantic_catalog
            .operations
            .iter()
            .filter(|operation| operation.kind == GraphqlOperationKind::Query)
            .map(|operation| operation.field_name.as_str())
            .collect::<BTreeSet<_>>();
        if schema_query_roots != semantic_query_roots {
            return Err(configuration_error(
                "finished GraphQL Query roots and semantic operations differ",
            ));
        }
        let finished_schema_fingerprint = hex::encode(Sha256::digest(finished_sdl.as_bytes()));
        let mut operations = semantic_catalog
            .operations
            .iter()
            .filter(|operation| {
                operation.kind == GraphqlOperationKind::Query
                    && operation_result_is_provider_exportable(operation)
                    && (resolver_catalog.is_none()
                        || operation.source == GraphqlSemanticOperationSource::Generated)
            })
            .collect::<Vec<_>>();
        if let Some(strict_roots) = options.strict_query_roots() {
            // Strict mode offers only the roots the host listed. A listed
            // root that cannot be offered is a configuration error, never a
            // silently shorter catalogue.
            let exportable = operations
                .iter()
                .map(|operation| operation.field_name.as_str())
                .collect::<BTreeSet<_>>();
            if strict_roots
                .iter()
                .any(|root| !exportable.contains(root.as_str()))
            {
                return Err(configuration_error(
                    "strict query root is not an exportable public Query root",
                ));
            }
            operations.retain(|operation| strict_roots.contains(&operation.field_name));
        }
        let (operations, diagnostics) =
            admit_input_capabilities(&schema, semantic_catalog, operations, limits, &options)?;
        if resolver_catalog.is_some() && (operations.is_empty() || !diagnostics.is_empty()) {
            return Err(configuration_error(
                "pinned query target has an unavailable root",
            ));
        }
        let expected_capabilities = operations.len();
        if operations.len() > limits.maximum_capabilities as usize {
            return Err(configuration_error(
                "query capability capacity would omit active roots",
            ));
        }
        let mut capabilities = BTreeMap::new();
        let mut excluded = Vec::new();
        for operation in operations {
            let capability = match compile_capability(
                subgraph_id,
                target_id.clone(),
                &schema,
                &finished_schema_fingerprint,
                &shared_semantic_catalog,
                operation,
                limits,
                &options,
                GraphqlOperationKind::Query,
            )? {
                CompiledCapability::Included(capability) => *capability,
                CompiledCapability::Excluded(exclusion) => {
                    if resolver_catalog.is_some() {
                        return Err(configuration_error(
                            "pinned query root exceeds provider capacity",
                        ));
                    }
                    excluded.push(exclusion);
                    continue;
                }
            };
            if capabilities
                .insert(capability.id.clone(), capability)
                .is_some()
            {
                return Err(configuration_error("query capability identity collides"));
            }
        }
        if capabilities.len() + excluded.len() != expected_capabilities {
            return Err(configuration_error(
                "query capability coverage is incomplete",
            ));
        }
        let total_provider_schema_bytes =
            capabilities
                .values()
                .try_fold(0_usize, |total, capability| {
                    serde_json::to_vec(capability.argument_schema())
                        .ok()
                        .and_then(|encoded| total.checked_add(encoded.len()))
                });
        if total_provider_schema_bytes
            .is_none_or(|bytes| bytes > limits.maximum_schema_bytes as usize)
        {
            return Err(configuration_error(
                "complete query capability schemas exceed deployment capacity",
            ));
        }
        let fingerprint = sha256_json(&json!({
            "version": AI_GRAPHQL_QUERY_CAPABILITY_VERSION,
            "semantic_catalog_fingerprint": semantic_catalog.fingerprint,
            "finished_schema_fingerprint": finished_schema_fingerprint,
            "capabilities": capabilities.values().map(|capability| json!({
                "id": capability.id.as_str(),
                "fingerprint": capability.fingerprint,
            })).collect::<Vec<_>>(),
        }));
        Ok(Self {
            strict_resolver_catalog: resolver_catalog.is_some(),
            diagnostics,
            excluded,
            semantic_catalog_fingerprint: semantic_catalog.fingerprint.clone(),
            finished_schema_fingerprint,
            capabilities,
            fingerprint,
        })
    }

    /// Returns the exact semantic-catalogue fingerprint.
    pub fn semantic_catalog_fingerprint(&self) -> &str {
        &self.semantic_catalog_fingerprint
    }

    /// Returns the exact finished-SDL fingerprint.
    pub fn finished_schema_fingerprint(&self) -> &str {
        &self.finished_schema_fingerprint
    }

    /// Returns the complete deterministic capability-set fingerprint.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Returns every capability ordered by stable ID.
    pub fn capabilities(&self) -> impl Iterator<Item = &AiGraphqlQueryCapability> {
        self.capabilities.values()
    }

    /// Returns one exact capability by stable ID.
    pub fn capability(&self, id: &AiToolId) -> Option<&AiGraphqlQueryCapability> {
        self.capabilities.get(id)
    }
}

/// One provider-visible typed mutation capability compiled from canonical semantics.
#[derive(Clone, Debug)]
pub struct AiGraphqlMutationCapability {
    base: AiGraphqlQueryCapability,
    execution_policy: AiMutationExecutionPolicy,
}

impl AiGraphqlMutationCapability {
    /// Returns the stable target/root capability ID.
    pub fn id(&self) -> &AiToolId {
        self.base.id()
    }

    /// Returns the model-safe mutation description.
    pub fn description(&self) -> &str {
        self.base.description()
    }

    /// Returns the finite JSON Schema 2020-12 mutation-plan contract.
    pub fn argument_schema(&self) -> &Value {
        self.base.argument_schema()
    }

    /// Returns the compact non-recursive provider-facing mutation schema.
    pub fn compact_argument_schema(&self) -> &Value {
        self.base.compact_argument_schema()
    }

    /// Returns the complete capability fingerprint.
    pub fn fingerprint(&self) -> &str {
        self.base.fingerprint()
    }

    /// Returns the fingerprint of this root's model-facing contract
    /// ([`AiGraphqlQueryCapability::contract_fingerprint`]) and its reviewed
    /// execution classification. Never execution or approval authority.
    pub fn contract_fingerprint(&self) -> String {
        sha256_json(&json!({
            "version": 1,
            "contract": self.base.contract_fingerprint(),
            "execution_policy": self.execution_policy,
        }))
    }

    /// Returns the exact public Mutation root field.
    pub fn field_name(&self) -> &str {
        self.base.field_name()
    }

    /// Returns the exact logical execution target.
    pub fn target_id(&self) -> &GraphqlExecutionTargetId {
        self.base.target_id()
    }

    /// Returns the active finished-SDL fingerprint.
    pub fn finished_schema_fingerprint(&self) -> &str {
        self.base.finished_schema_fingerprint()
    }

    /// Returns the canonical semantic-catalogue fingerprint.
    pub fn semantic_catalog_fingerprint(&self) -> &str {
        self.base.semantic_catalog_fingerprint()
    }

    /// Returns the exact semantic operation fingerprint.
    pub fn semantic_operation_fingerprint(&self) -> &str {
        self.base.semantic_operation_fingerprint()
    }

    /// Returns the reviewed execution classification.
    pub const fn execution_policy(&self) -> AiMutationExecutionPolicy {
        self.execution_policy
    }

    /// Compact typed signature of this mutation for the capability broker.
    ///
    /// It renders [`Self::compact_argument_schema`] exactly as
    /// [`AiGraphqlQueryCapability::capability_signature`] renders a query.
    /// It is model-facing only: plans are still validated against the
    /// unchanged closed schema and the fingerprint is unaffected.
    ///
    /// # Errors
    ///
    /// Returns an error when the compact schema cannot be rendered.
    pub fn capability_signature(&self) -> Result<crate::AiCapabilitySignature, AiError> {
        self.base.capability_signature()
    }

    /// Returns the public entity this mutation was generated for, when it is
    /// a generated entity operation.
    pub fn generated_entity_name(&self) -> Option<&str> {
        self.base.generated_entity_name()
    }

    /// Returns the generated operation category of this mutation, when it
    /// has one.
    pub fn generated_category(&self) -> Option<GeneratedGraphqlOperationCategory> {
        self.base.generated_category()
    }

    /// Returns conservative result-record bounds owned by the closed compiler.
    pub fn result_record_cost_estimate(&self) -> AiGraphqlResultRecordCostEstimate {
        self.base.result_record_cost_estimate()
    }

    /// Compiles one closed mutation plan into an exact server-owned operation.
    ///
    /// # Errors
    ///
    /// Returns a safe error for stale, malformed, hidden, prohibited,
    /// excessive, or unbounded plan content.
    pub fn compile(&self, plan: Value) -> Result<AiCompiledGraphqlMutation, AiError> {
        prevalidate_json_plan(&self.base, &plan)?;
        let validator = self
            .base
            .argument_schema
            .validator("mutation capability schema is invalid")?;
        if !validator.is_valid(&plan) {
            return Err(input_error(
                "mutation plan does not match the capability schema",
            ));
        }
        let typed_plan: AiGraphqlQueryPlan = serde_json::from_value(plan.clone())
            .map_err(|_| input_error("mutation plan has an invalid shape"))?;
        let compiled =
            self.base
                .compile_typed_plan(typed_plan, &plan, GraphqlOperationKind::Mutation)?;
        if compiled.descriptor.operation_kind != AiToolOperationKind::Mutation {
            return Err(configuration_error(
                "compiled mutation capability has invalid operation kind",
            ));
        }
        Ok(AiCompiledGraphqlMutation {
            execution_policy: self.execution_policy,
            compiled,
        })
    }

    /// Compiles one compact provider mutation plan through the authoritative
    /// schema-derived compiler and preserves the reviewed mutation policy.
    ///
    /// # Errors
    ///
    /// Returns a safe error for stale, malformed, hidden, excessive, or
    /// unbounded plan content.
    pub fn compile_compact(&self, plan: Value) -> Result<AiCompiledGraphqlMutation, AiError> {
        prevalidate_json_plan(&self.base, &plan)?;
        let validator = self
            .base
            .compact_argument_schema
            .validator("compact mutation capability schema is invalid")?;
        if !validator.is_valid(&plan) {
            if plan.get("fields").is_some() && plan.get("selections").is_none() {
                return self.compile(plan);
            }
            return Err(input_error(
                "compact mutation plan does not match the capability schema",
            ));
        }
        let compact: AiCompactGraphqlQueryPlan = serde_json::from_value(plan.clone())
            .map_err(|_| input_error("compact mutation plan has an invalid shape"))?;
        let expanded = self.base.expand_compact_plan(compact)?;
        let compiled =
            self.base
                .compile_typed_plan(expanded, &plan, GraphqlOperationKind::Mutation)?;
        Ok(AiCompiledGraphqlMutation {
            execution_policy: self.execution_policy,
            compiled,
        })
    }
}

/// Complete executable mutation capability set for one active finished schema.
///
/// Prohibited mutations are structurally absent rather than merely disabled.
#[derive(Clone, Debug)]
pub struct AiGraphqlMutationCapabilityCatalog {
    diagnostics: Vec<AiGraphqlCapabilityDiagnostic>,
    excluded: Vec<AiGraphqlCapabilityExclusion>,
    semantic_catalog_fingerprint: String,
    finished_schema_fingerprint: String,
    capabilities: BTreeMap<AiToolId, AiGraphqlMutationCapability>,
    fingerprint: String,
}

impl AiGraphqlMutationCapabilityCatalog {
    /// Returns host-only diagnostics for capabilities needing undisclosed input values.
    /// These coordinates are never part of provider-facing schemas or exports.
    pub fn diagnostics(&self) -> &[AiGraphqlCapabilityDiagnostic] {
        &self.diagnostics
    }

    /// Returns every mutation left out because its compact schema exceeds
    /// the provider contract. The rest of the target compiled normally.
    pub fn excluded_capabilities(&self) -> &[AiGraphqlCapabilityExclusion] {
        &self.excluded
    }

    /// Compiles every exposed mutation explicitly classified for AI execution.
    ///
    /// # Errors
    ///
    /// Returns an error for semantic/SDL drift, unsupported shapes, unsafe
    /// inputs/results, collisions, or incomplete admission of a non-prohibited
    /// mutation.
    pub fn compile(
        subgraph_id: &str,
        target_id: GraphqlExecutionTargetId,
        finished_sdl: &str,
        semantic_catalog: &GraphqlSemanticCatalog,
        limits: AiGraphqlQueryCapabilityLimits,
    ) -> Result<Self, AiError> {
        Self::compile_with_options(
            subgraph_id,
            target_id,
            finished_sdl,
            semantic_catalog,
            limits,
            AiGraphqlQueryCapabilityOptions::default(),
        )
    }

    /// Compiles every classified mutation with an explicit provider
    /// projection policy, including the host's handwritten-input disclosure.
    ///
    /// # Errors
    ///
    /// Returns the same fail-closed errors as [`Self::compile`], or an error
    /// for a stale handwritten-input declaration.
    pub fn compile_with_options(
        subgraph_id: &str,
        target_id: GraphqlExecutionTargetId,
        finished_sdl: &str,
        semantic_catalog: &GraphqlSemanticCatalog,
        limits: AiGraphqlQueryCapabilityLimits,
        options: AiGraphqlQueryCapabilityOptions,
    ) -> Result<Self, AiError> {
        validate_public_token(subgraph_id, "subgraph ID")?;
        let shared_semantic_catalog = ValidatedSemanticCatalog::new(semantic_catalog)
            .map_err(|_| configuration_error("semantic catalogue is invalid"))?;
        if finished_sdl.len() > limits.maximum_schema_bytes as usize {
            return Err(configuration_error("finished GraphQL SDL is too large"));
        }
        validate_limits(limits)?;
        let schema = Arc::new(
            FinishedSchema::parse(finished_sdl)?.bind_custom_input_disclosure(
                options.custom_input_disclosure(),
                semantic_catalog,
            )?,
        );
        validate_semantic_entities_against_schema(&schema, semantic_catalog)?;
        let schema_mutation_roots = schema.mutation_root_fields()?;
        let semantic_mutations = semantic_catalog
            .operations
            .iter()
            .filter(|operation| operation.kind == GraphqlOperationKind::Mutation)
            .collect::<Vec<_>>();
        let semantic_mutation_roots = semantic_mutations
            .iter()
            .map(|operation| operation.field_name.as_str())
            .collect::<BTreeSet<_>>();
        if schema_mutation_roots != semantic_mutation_roots {
            return Err(configuration_error(
                "finished GraphQL Mutation roots and semantic operations differ",
            ));
        }
        let classified_for_ai = |operation: &GraphqlSemanticOperationDescriptor| {
            matches!(
                operation.ai_mutation_execution,
                Some(
                    AiMutationExecutionPolicy::Automatic
                        | AiMutationExecutionPolicy::ApprovalRequired
                )
            )
        };
        // A mutation classified for AI execution must not take a transient
        // argument: a plan's arguments are retained with the run. Checked on
        // every classified mutation, before the result-disclosure filter, so
        // such a declaration is always an error and never a silent omission,
        // and before any plan schema is built, so the argument is never
        // offered.
        for operation in semantic_mutations
            .iter()
            .filter(|operation| classified_for_ai(operation))
        {
            let root = schema.mutation_root_field(&operation.field_name)?;
            schema.check_transient_arguments(
                schema.operation_root_name(GraphqlOperationKind::Mutation)?,
                &operation.field_name,
                root,
            )?;
        }
        let executable = semantic_mutations
            .into_iter()
            .filter(|operation| {
                operation_result_is_provider_exportable(operation) && classified_for_ai(operation)
            })
            .collect::<Vec<_>>();
        let (executable, diagnostics) =
            admit_input_capabilities(&schema, semantic_catalog, executable, limits, &options)?;
        if executable.len() > limits.maximum_capabilities as usize {
            return Err(configuration_error(
                "mutation capability capacity would omit active roots",
            ));
        }
        let finished_schema_fingerprint = hex::encode(Sha256::digest(finished_sdl.as_bytes()));
        let mut capabilities = BTreeMap::new();
        let mut excluded = Vec::new();
        for operation in executable {
            let execution_policy = operation
                .ai_mutation_execution
                .ok_or_else(|| configuration_error("mutation execution policy is absent"))?;
            let base = match compile_capability(
                subgraph_id,
                target_id.clone(),
                &schema,
                &finished_schema_fingerprint,
                &shared_semantic_catalog,
                operation,
                limits,
                &options,
                GraphqlOperationKind::Mutation,
            )? {
                CompiledCapability::Included(base) => *base,
                CompiledCapability::Excluded(exclusion) => {
                    excluded.push(exclusion);
                    continue;
                }
            };
            let capability = AiGraphqlMutationCapability {
                base,
                execution_policy,
            };
            if capabilities
                .insert(capability.id().clone(), capability)
                .is_some()
            {
                return Err(configuration_error("mutation capability identity collides"));
            }
        }
        let fingerprint = sha256_json(&json!({
            "version": AI_GRAPHQL_MUTATION_CAPABILITY_VERSION,
            "semantic_catalog_fingerprint": semantic_catalog.fingerprint,
            "finished_schema_fingerprint": finished_schema_fingerprint,
            "capabilities": capabilities.values().map(|capability| json!({
                "id": capability.id().as_str(),
                "fingerprint": capability.fingerprint(),
                "execution_policy": capability.execution_policy(),
            })).collect::<Vec<_>>(),
        }));
        Ok(Self {
            diagnostics,
            excluded,
            semantic_catalog_fingerprint: semantic_catalog.fingerprint.clone(),
            finished_schema_fingerprint,
            capabilities,
            fingerprint,
        })
    }

    /// Returns the exact semantic-catalogue fingerprint.
    pub fn semantic_catalog_fingerprint(&self) -> &str {
        &self.semantic_catalog_fingerprint
    }

    /// Returns the exact finished-SDL fingerprint.
    pub fn finished_schema_fingerprint(&self) -> &str {
        &self.finished_schema_fingerprint
    }

    /// Returns the deterministic complete-catalogue fingerprint.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Returns executable mutation capabilities ordered by stable ID.
    pub fn capabilities(&self) -> impl Iterator<Item = &AiGraphqlMutationCapability> {
        self.capabilities.values()
    }

    /// Returns one exact executable mutation capability.
    pub fn capability(&self, id: &AiToolId) -> Option<&AiGraphqlMutationCapability> {
        self.capabilities.get(id)
    }
}

/// Maximum scalar argument leaves in one fixed-broker execute argument list.
pub const AI_FIXED_BROKER_MAXIMUM_ARGUMENT_LEAVES: usize = 64;

/// Immutable deployment ceilings for bounded subscription capabilities.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiGraphqlSubscriptionCapabilityLimits {
    /// Shared finite input, selection, result, catalogue, and SDL ceilings.
    pub query: AiGraphqlQueryCapabilityLimits,
    /// Deployment maximum duration of one suspended observation.
    pub maximum_duration_seconds: u32,
    /// Deployment maximum events examined by one observation.
    pub maximum_events: u32,
    /// Effective inclusion-list limit of the GraphQL target's database.
    /// Omit to publish equality predicates only. This is independent of the
    /// database used to store AI state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_where_target_maximum_items: Option<u32>,
}

impl AiGraphqlSubscriptionCapabilityLimits {
    /// Creates validated subscription ceilings.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid shared limits or zero/excessive wait
    /// bounds.
    pub fn new(
        query: AiGraphqlQueryCapabilityLimits,
        maximum_duration_seconds: u32,
        maximum_events: u32,
    ) -> Result<Self, AiError> {
        validate_limits(query)?;
        if maximum_duration_seconds == 0
            || maximum_duration_seconds > 31_536_000
            || maximum_events == 0
            || maximum_events > 1_000_000
        {
            return Err(configuration_error(
                "automatic subscription capability limits are invalid",
            ));
        }
        Ok(Self {
            query,
            maximum_duration_seconds,
            maximum_events,
            changed_where_target_maximum_items: None,
        })
    }
}

impl Default for AiGraphqlSubscriptionCapabilityLimits {
    fn default() -> Self {
        Self {
            query: AiGraphqlQueryCapabilityLimits::default(),
            maximum_duration_seconds: 3_600,
            maximum_events: 1_000,
            changed_where_target_maximum_items: None,
        }
    }
}

/// One closed top-level event predicate for a bounded subscription wait.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiGraphqlSubscriptionCondition {
    /// Exact selected event field.
    pub field: String,
    /// Exact operator admitted by canonical subscription semantics.
    pub operator: GraphqlSubscriptionConditionOperator,
    /// Typed comparison value validated against the finished SDL.
    pub value: Value,
}

/// Closed provider-authored bounded subscription plan.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiGraphqlSubscriptionPlan {
    /// Exact typed root arguments.
    #[serde(default)]
    pub arguments: Map<String, Value>,
    /// Selected public scalar or enum fields; every value must be `true`.
    #[serde(default)]
    pub fields: BTreeMap<String, bool>,
    /// Explicit nested relational selections.
    #[serde(default)]
    pub relationships: BTreeMap<String, AiGraphqlRelationshipQueryPlan>,
    /// Optional closed completion predicate. Absence means the next event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<AiGraphqlSubscriptionCondition>,
    /// Positive bounded observation timeout.
    pub timeout_seconds: u32,
    /// Positive bounded number of events examined.
    pub maximum_events: u32,
}

/// Compact provider-facing bounded subscription plan.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiCompactGraphqlSubscriptionPlan {
    /// Exact typed root arguments.
    #[serde(default)]
    pub arguments: Map<String, Value>,
    /// Explicit public scalar selection paths.
    pub selections: Vec<String>,
    /// Typed arguments keyed by selected relationship path.
    #[serde(default)]
    pub relationship_arguments: BTreeMap<String, Map<String, Value>>,
    /// Positive collection bounds keyed by selected relationship path.
    #[serde(default)]
    pub relationship_maximum_items: BTreeMap<String, u32>,
    /// Optional closed completion predicate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<AiGraphqlSubscriptionCondition>,
    /// Positive bounded observation timeout.
    pub timeout_seconds: u32,
    /// Positive bounded number of events examined.
    pub maximum_events: u32,
}

/// One replayable subscription root compiled from finished schema semantics.
#[derive(Clone, Debug)]
pub struct AiGraphqlSubscriptionCapability {
    base: AiGraphqlQueryCapability,
    condition_values: Arc<BTreeMap<String, PlanSchema>>,
    maximum_duration_seconds: u32,
    maximum_events: u32,
}

impl AiGraphqlSubscriptionCapability {
    /// Returns the stable capability identity.
    pub fn id(&self) -> &AiToolId {
        self.base.id()
    }

    /// Returns the model-safe semantic description.
    pub fn description(&self) -> &str {
        self.base.description()
    }

    /// Returns the closed finite provider plan schema.
    pub fn argument_schema(&self) -> &Value {
        self.base.argument_schema()
    }

    /// Returns the compact non-recursive provider-facing subscription schema.
    pub fn compact_argument_schema(&self) -> &Value {
        self.base.compact_argument_schema()
    }

    /// Returns the complete capability fingerprint.
    pub fn fingerprint(&self) -> &str {
        self.base.fingerprint()
    }

    /// Returns the fingerprint of this root's model-facing contract
    /// ([`AiGraphqlQueryCapability::contract_fingerprint`]).
    pub fn contract_fingerprint(&self) -> &str {
        self.base.contract_fingerprint()
    }

    /// Returns the exact public Subscription root field.
    pub fn field_name(&self) -> &str {
        self.base.field_name()
    }

    /// Returns the exact logical execution target.
    pub fn target_id(&self) -> &GraphqlExecutionTargetId {
        self.base.target_id()
    }

    /// Returns the active finished-SDL fingerprint.
    pub fn finished_schema_fingerprint(&self) -> &str {
        self.base.finished_schema_fingerprint()
    }

    /// Returns the exact semantic operation fingerprint.
    pub fn semantic_operation_fingerprint(&self) -> &str {
        self.base.semantic_operation_fingerprint()
    }

    /// Returns conservative per-event result-record bounds owned by the closed compiler.
    pub fn result_record_cost_estimate(&self) -> AiGraphqlResultRecordCostEstimate {
        self.base.result_record_cost_estimate()
    }

    /// Compact typed signature of this subscription's compact plan schema,
    /// built exactly as for a query
    /// ([`AiGraphqlQueryCapability::capability_signature`]).
    ///
    /// It renders the root arguments and selections only. The observation
    /// bounds and completion condition a wait also takes are summarized by
    /// [`Self::observation_summary`]. The value is a presentation: plans are
    /// still validated against the unchanged closed schema and the
    /// capability fingerprint is unaffected.
    ///
    /// # Errors
    ///
    /// Returns an error when the compact schema cannot be rendered.
    pub fn capability_signature(&self) -> Result<crate::AiCapabilitySignature, AiError> {
        self.base.capability_signature()
    }

    fn visible_changed_where_fields<'a>(
        &'a self,
        root: &'a SchemaField,
        ceiling: DataClassification,
    ) -> Option<(&'a str, BTreeSet<&'a str>)> {
        let argument = generated_changed_argument(root, &self.base.operation)?;
        let ceiling = ceiling.min(DataClassification::Restricted);
        let mut visible = BTreeSet::new();
        if let Some(entity) = self.base.changed_where_entity()
            && let Some(fields) =
                self.compact_argument_schema()["properties"]["arguments"]["properties"]
                    .get(argument)
                    .and_then(|projected| projected.get("properties"))
                    .and_then(Value::as_object)
        {
            for name in fields.keys() {
                if entity.fields.iter().any(|field| {
                    field.field_name == name.as_str()
                        && classification(field.classification) <= ceiling
                }) {
                    visible.insert(name.as_str());
                }
            }
        }
        Some((argument, visible))
    }

    fn check_changed_where_ceiling_prevalidated(
        &self,
        plan: &Value,
        ceiling: DataClassification,
    ) -> Result<(), AiError> {
        let root = self
            .base
            .schema
            .operation_root_field(GraphqlOperationKind::Subscription, self.field_name())?;
        if let Some((argument, visible)) = self.visible_changed_where_fields(root, ceiling)
            && let Some(where_value) = plan
                .get("arguments")
                .and_then(Value::as_object)
                .and_then(|arguments| arguments.get(argument))
        {
            let invalid = visible.is_empty()
                || match where_value.as_object() {
                    Some(predicates) => {
                        predicates.keys().any(|key| !visible.contains(key.as_str()))
                    }
                    None => true,
                };
            if invalid {
                let message = if plan.get("fields").is_some() && plan.get("selections").is_none() {
                    "subscription plan does not match the capability schema"
                } else {
                    "compact subscription plan does not match the capability schema"
                };
                return Err(input_error(message));
            }
        }
        Ok(())
    }

    /// Renders the compact signature and plan schema with Changed predicates
    /// above the provider's class ceiling omitted. `Secret` is clamped to
    /// `Restricted`.
    ///
    /// # Errors
    ///
    /// Returns an error when the projected schema cannot be rendered.
    pub fn broker_projection(
        &self,
        ceiling: DataClassification,
    ) -> Result<(crate::AiCapabilitySignature, Value), AiError> {
        let mut compact = self.compact_argument_schema().clone();
        let root = self
            .base
            .schema
            .operation_root_field(GraphqlOperationKind::Subscription, self.field_name())?;
        let mut names = self.base.input_type_names().as_ref().clone();
        if let Some((argument, visible)) = self.visible_changed_where_fields(root, ceiling)
            && let Some(arguments) =
                compact["properties"]["arguments"]["properties"].as_object_mut()
            && let Some(projected) = arguments.get_mut(argument)
            && let Some(fields) = projected["properties"].as_object_mut()
        {
            fields.retain(|name, _| visible.contains(name.as_str()));
            if fields.is_empty() {
                arguments.remove(argument);
            } else {
                names.insert(
                    AiSharedTypePlanSchema::type_name_key(projected),
                    "ChangedWhereInput".to_owned(),
                );
            }
        }
        let signature = self.base.signature_for_plan_schema(&compact, &names)?;
        Ok((signature, compact))
    }

    /// Checks a subscription plan's Changed predicate fields against the exact
    /// predicate set visible under the provider's class ceiling. `Secret` is
    /// clamped to `Restricted`.
    ///
    /// Hidden and unknown predicate fields follow the same check in the same
    /// order and return the same error. The ordinary compiler still validates
    /// the rest of the closed schema.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] with the schema-mismatch error when
    /// any Changed predicate field is absent from the ceiling-projected
    /// predicate set, or when the JSON plan exceeds structural prevalidation
    /// bounds.
    pub fn check_changed_where_ceiling(
        &self,
        plan: &Value,
        ceiling: DataClassification,
    ) -> Result<(), AiError> {
        prevalidate_json_plan(&self.base, plan)?;
        self.check_changed_where_ceiling_prevalidated(plan, ceiling)
    }

    /// Largest observation timeout, in seconds, a plan may request.
    pub const fn maximum_duration_seconds(&self) -> u32 {
        self.maximum_duration_seconds
    }

    /// Largest number of events a plan may ask one wait to examine.
    pub const fn maximum_events(&self) -> u32 {
        self.maximum_events
    }

    /// Model-facing summary of the bounded observation one wait takes: the
    /// largest timeout and event count, and each admitted completion
    /// condition field with its operators.
    ///
    /// It is public schema metadata already present in the compact plan
    /// schema, rendered compactly. It carries no authority and changes no
    /// fingerprint.
    pub fn observation_summary(&self) -> Value {
        let conditions = self
            .base
            .operation
            .subscription_observation
            .as_ref()
            .map(|observation| {
                observation
                    .condition_fields
                    .iter()
                    .map(|condition| {
                        json!({
                            "field": condition.field_name,
                            "operators": condition.operators,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        json!({
            "maximumTimeoutSeconds": self.maximum_duration_seconds,
            "maximumEvents": self.maximum_events,
            "conditions": conditions,
        })
    }

    /// Compiles one bounded plan into an immutable subscription contract.
    ///
    /// # Errors
    ///
    /// Returns a safe error for a malformed, stale, hidden, excessive,
    /// unbounded, or semantically unsupported plan.
    pub fn compile(&self, plan: Value) -> Result<AiCompiledGraphqlSubscription, AiError> {
        prevalidate_json_plan(&self.base, &plan)?;
        self.compile_prevalidated(plan)
    }

    fn compile_prevalidated(&self, plan: Value) -> Result<AiCompiledGraphqlSubscription, AiError> {
        let validator = self
            .base
            .argument_schema
            .validator("subscription capability schema is invalid")?;
        #[cfg(test)]
        SUBSCRIPTION_SCHEMA_VALIDATIONS.with(|count| count.set(count.get() + 1));
        if !validator.is_valid(&plan) {
            return Err(input_error(
                "subscription plan does not match the capability schema",
            ));
        }
        let typed: AiGraphqlSubscriptionPlan = serde_json::from_value(plan.clone())
            .map_err(|_| input_error("subscription plan has an invalid shape"))?;
        if typed.timeout_seconds == 0
            || typed.timeout_seconds > self.maximum_duration_seconds
            || typed.maximum_events == 0
            || typed.maximum_events > self.maximum_events
        {
            return Err(input_error("subscription observation bounds are invalid"));
        }
        validate_subscription_condition(self, &typed)?;
        let query_plan = AiGraphqlQueryPlan {
            arguments: typed.arguments,
            fields: typed.fields,
            relationships: typed.relationships,
            maximum_items: None,
        };
        let compiled =
            self.base
                .compile_typed_plan(query_plan, &plan, GraphqlOperationKind::Subscription)?;
        Ok(AiCompiledGraphqlSubscription {
            capability_fingerprint: compiled.capability_fingerprint,
            plan_fingerprint: compiled.plan_fingerprint,
            descriptor: compiled.descriptor,
            disclosure_schema: compiled.disclosure_schema,
            variables: compiled.variables,
            condition: typed.condition,
            timeout_seconds: typed.timeout_seconds,
            maximum_events: typed.maximum_events,
        })
    }

    /// Compiles one compact bounded subscription through the authoritative
    /// schema-derived compiler.
    ///
    /// # Errors
    ///
    /// Returns a safe error for an invalid condition, bound, public path, or
    /// stale/hidden/excessive selection.
    pub fn compile_compact(&self, plan: Value) -> Result<AiCompiledGraphqlSubscription, AiError> {
        prevalidate_json_plan(&self.base, &plan)?;
        self.compile_compact_prevalidated(plan)
    }

    /// Compiles one compact bounded subscription after checking its Changed
    /// predicate fields against the provider's class ceiling. `Secret` is
    /// clamped to `Restricted`.
    ///
    /// Structural prevalidation runs once before the ceiling check and the
    /// closed schema compiler, so predicate fields omitted by the ceiling and
    /// unknown predicate fields follow the same validation path and return the
    /// same error.
    ///
    /// # Errors
    ///
    /// Returns a safe error for an invalid condition, bound, public path,
    /// stale/hidden/excessive selection, or a Changed predicate outside the
    /// ceiling.
    pub fn compile_compact_with_changed_where_ceiling(
        &self,
        plan: Value,
        ceiling: DataClassification,
    ) -> Result<AiCompiledGraphqlSubscription, AiError> {
        prevalidate_json_plan(&self.base, &plan)?;
        self.check_changed_where_ceiling_prevalidated(&plan, ceiling)?;
        self.compile_compact_prevalidated(plan)
    }

    fn compile_compact_prevalidated(
        &self,
        plan: Value,
    ) -> Result<AiCompiledGraphqlSubscription, AiError> {
        let validator = self
            .base
            .compact_argument_schema
            .validator("compact subscription schema is invalid")?;
        #[cfg(test)]
        COMPACT_SUBSCRIPTION_SCHEMA_VALIDATIONS.with(|count| count.set(count.get() + 1));
        if !validator.is_valid(&plan) {
            if plan.get("fields").is_some() && plan.get("selections").is_none() {
                return self.compile_prevalidated(plan);
            }
            return Err(input_error(
                "compact subscription plan does not match the capability schema",
            ));
        }
        let typed: AiCompactGraphqlSubscriptionPlan = serde_json::from_value(plan.clone())
            .map_err(|_| input_error("compact subscription plan has an invalid shape"))?;
        if typed.timeout_seconds == 0
            || typed.timeout_seconds > self.maximum_duration_seconds
            || typed.maximum_events == 0
            || typed.maximum_events > self.maximum_events
        {
            return Err(input_error("subscription observation bounds are invalid"));
        }
        let expanded = self.base.expand_compact_plan(AiCompactGraphqlQueryPlan {
            arguments: typed.arguments,
            selections: typed.selections,
            relationship_arguments: typed.relationship_arguments,
            relationship_maximum_items: typed.relationship_maximum_items,
            maximum_items: None,
        })?;
        let legacy = AiGraphqlSubscriptionPlan {
            arguments: expanded.arguments.clone(),
            fields: expanded.fields.clone(),
            relationships: expanded.relationships.clone(),
            condition: typed.condition.clone(),
            timeout_seconds: typed.timeout_seconds,
            maximum_events: typed.maximum_events,
        };
        validate_subscription_condition(self, &legacy)?;
        let compiled =
            self.base
                .compile_typed_plan(expanded, &plan, GraphqlOperationKind::Subscription)?;
        Ok(AiCompiledGraphqlSubscription {
            capability_fingerprint: compiled.capability_fingerprint,
            plan_fingerprint: compiled.plan_fingerprint,
            descriptor: compiled.descriptor,
            disclosure_schema: compiled.disclosure_schema,
            variables: compiled.variables,
            condition: typed.condition,
            timeout_seconds: typed.timeout_seconds,
            maximum_events: typed.maximum_events,
        })
    }
}

/// Host-only reason that one generated capability is not offered.
///
/// Returned only by catalogue compilation. This type has no serde export;
/// Debug formatting redacts coordinates. Do not log these diagnostics or send
/// them to a model. Supply the required values through a host-authored path.
#[derive(Clone, Eq, PartialEq)]
pub struct AiGraphqlCapabilityDiagnostic {
    /// Root kind of the omitted capability.
    pub operation_kind: GraphqlOperationKind,
    /// Exact root coordinate of the omitted capability.
    pub field_name: String,
    /// Exact generated input identity requiring a host-supplied value.
    pub input_type: String,
    /// Exact undisclosed member requiring a host-supplied value.
    pub member: String,
}

impl std::fmt::Debug for AiGraphqlCapabilityDiagnostic {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiGraphqlCapabilityDiagnostic")
            .finish_non_exhaustive()
    }
}

/// Why one root was left out of a compiled capability catalogue.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum AiGraphqlCapabilityExclusionReason {
    /// The root's compact provider schema is larger than the fixed
    /// provider-contract ceiling for one capability.
    ProviderSchemaTooLarge,
}

/// One root left out of a catalogue while the rest of its target compiled.
///
/// An excluded root is absent from the catalogue and its fingerprint: it is
/// never registered, indexed, discovered, or executable as a generated
/// capability. The value holds public schema names and sizes only, so a host
/// may log it. Report exclusions to operators at startup: nothing else tells
/// them that a root the schema exposes is unavailable to the model.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AiGraphqlCapabilityExclusion {
    operation_kind: GraphqlOperationKind,
    field_name: String,
    reason: AiGraphqlCapabilityExclusionReason,
    schema_bytes: usize,
    maximum_schema_bytes: usize,
}

impl AiGraphqlCapabilityExclusion {
    /// Root kind of the excluded capability.
    pub const fn operation_kind(&self) -> GraphqlOperationKind {
        self.operation_kind
    }

    /// Public root field of the excluded capability.
    pub fn field_name(&self) -> &str {
        &self.field_name
    }

    /// Why the root was excluded.
    pub const fn reason(&self) -> AiGraphqlCapabilityExclusionReason {
        self.reason
    }

    /// Serialized size of the compact schema that was refused.
    pub const fn schema_bytes(&self) -> usize {
        self.schema_bytes
    }

    /// Ceiling the compact schema exceeded.
    pub const fn maximum_schema_bytes(&self) -> usize {
        self.maximum_schema_bytes
    }
}

impl std::fmt::Display for AiGraphqlCapabilityExclusion {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "generated capability for root `{}` was excluded: its compact schema is {} bytes and the provider contract allows {}",
            self.field_name, self.schema_bytes, self.maximum_schema_bytes
        )
    }
}

/// Outcome of compiling one admitted root.
enum CompiledCapability {
    Included(Box<AiGraphqlQueryCapability>),
    Excluded(AiGraphqlCapabilityExclusion),
}

/// Returns the exclusion for a compact schema above the provider ceiling.
fn oversized_provider_schema(
    operation: &GraphqlSemanticOperationDescriptor,
    compact_schema: &Value,
) -> Result<Option<AiGraphqlCapabilityExclusion>, AiError> {
    let schema_bytes = serde_json::to_vec(compact_schema)
        .map_err(|_| configuration_error("compact capability schema cannot be serialized"))?
        .len();
    let maximum_schema_bytes = maximum_provider_schema_bytes();
    Ok(
        (schema_bytes > maximum_schema_bytes).then(|| AiGraphqlCapabilityExclusion {
            operation_kind: operation.kind,
            field_name: operation.field_name.clone(),
            reason: AiGraphqlCapabilityExclusionReason::ProviderSchemaTooLarge,
            schema_bytes,
            maximum_schema_bytes,
        }),
    )
}

// Follow only fields that the closed plan schema actually offers. A hidden
// optional container cannot make an otherwise usable root require its children.
fn offered_input_types(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    roots: impl IntoIterator<Item = String>,
) -> Result<BTreeSet<String>, AiError> {
    let mut pending = roots.into_iter().collect::<Vec<_>>();
    let mut visited = BTreeSet::new();
    while let Some(ty) = pending.pop() {
        let name = named_type(&ty)?;
        let Some(SchemaType::InputObject(fields)) = schema.types.get(name) else {
            continue;
        };
        if !visited.insert(name.to_owned()) {
            continue;
        }
        let offered = restrict_input_fields(schema, catalog, name, fields)?;
        pending.extend(offered.values().map(|field| field.ty.clone()));
    }
    Ok(visited)
}

fn admit_input_capabilities<'a>(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    operations: Vec<&'a GraphqlSemanticOperationDescriptor>,
    limits: AiGraphqlQueryCapabilityLimits,
    options: &AiGraphqlQueryCapabilityOptions,
) -> Result<
    (
        Vec<&'a GraphqlSemanticOperationDescriptor>,
        Vec<AiGraphqlCapabilityDiagnostic>,
    ),
    AiError,
> {
    let binding = schema.custom_input_binding(catalog)?;
    let mut admitted = Vec::new();
    let mut diagnostics = Vec::new();
    for operation in operations {
        let root = schema.operation_root_field(operation.kind, &operation.field_name)?;
        validate_operation_against_schema(operation, root, operation.kind)?;
        let mut inputs = offered_input_types(
            schema,
            catalog,
            operation
                .arguments
                .iter()
                .map(|argument| render_type_ref(&argument.type_ref)),
        )?;
        if options.maximum_relationship_argument_depth > 0
            && let QueryOutput::Entity { entity, .. } =
                resolve_query_output(schema, catalog, operation, &root.ty, limits)?
        {
            let mut pending = vec![(entity, 0)];
            let mut visited = BTreeSet::new();
            while let Some((name, depth)) = pending.pop() {
                if depth >= options.maximum_relationship_argument_depth
                    || !visited.insert((name.clone(), depth))
                {
                    continue;
                }
                let entity = semantic_entity(catalog, &name)?;
                for field in &entity.fields {
                    if !schema.field_visible(&name, field)
                        || !field.selectable
                        || field.export != GraphqlSemanticExport::Exportable
                        || field.classification == GraphqlSemanticClassification::Secret
                    {
                        continue;
                    }
                    if let Some(relationship) = &field.relationship {
                        inputs.extend(offered_input_types(
                            schema,
                            catalog,
                            relationship
                                .arguments
                                .iter()
                                .map(|argument| render_type_ref(&argument.type_ref)),
                        )?);
                        pending.push((relationship.target.clone(), depth + 1));
                    }
                }
            }
        }
        let diagnostic_start = diagnostics.len();
        let mut required_members = Vec::new();
        let input_owners = inputs
            .iter()
            .map(|input| {
                (
                    input,
                    canonical_generated_owners(schema, catalog, &binding, input),
                )
            })
            .collect::<Vec<_>>();
        for (input, owners) in &input_owners {
            for (entity, _) in owners {
                required_members.extend(
                    entity
                        .generated_input_members
                        .iter()
                        .enumerate()
                        .filter(|(_, member)| member.required && member.input_type == **input)
                        .map(|(index, member)| (&entity.entity_name, index, member)),
                );
            }
        }
        // Preserve the diagnostic ordering of the canonical entity and member lists.
        required_members.sort_by_key(|&(entity_name, index, _)| (entity_name, index));
        diagnostics.extend(required_members.into_iter().map(|(_, _, member)| {
            AiGraphqlCapabilityDiagnostic {
                operation_kind: operation.kind,
                field_name: operation.field_name.clone(),
                input_type: member.input_type.clone(),
                member: member.field_name.clone(),
            }
        }));
        for (input, owners) in input_owners {
            let Some(SchemaType::InputObject(fields)) = schema.types.get(input) else {
                continue;
            };
            for (entity, _) in owners {
                for (name, field) in fields {
                    if is_non_null(&field.ty)
                        && !field.has_default
                        && entity.fields.iter().any(|semantic| {
                            semantic.field_name == *name
                                && (!schema.field_visible(&entity.entity_name, semantic)
                                    || semantic.export != GraphqlSemanticExport::Exportable
                                    || semantic.classification
                                        == GraphqlSemanticClassification::Secret)
                        })
                        && !diagnostics[diagnostic_start..].iter().any(|diagnostic| {
                            diagnostic.input_type == *input && diagnostic.member == *name
                        })
                    {
                        diagnostics.push(AiGraphqlCapabilityDiagnostic {
                            operation_kind: operation.kind,
                            field_name: operation.field_name.clone(),
                            input_type: input.clone(),
                            member: name.clone(),
                        });
                    }
                }
            }
        }
        if diagnostics.len() == diagnostic_start {
            admitted.push(operation);
        }
    }
    Ok((admitted, diagnostics))
}

/// Complete replayable subscription capability set for one finished schema.
#[derive(Clone, Debug)]
pub struct AiGraphqlSubscriptionCapabilityCatalog {
    diagnostics: Vec<AiGraphqlCapabilityDiagnostic>,
    excluded: Vec<AiGraphqlCapabilityExclusion>,
    semantic_catalog_fingerprint: String,
    finished_schema_fingerprint: String,
    capabilities: BTreeMap<AiToolId, AiGraphqlSubscriptionCapability>,
    fingerprint: String,
}

impl AiGraphqlSubscriptionCapabilityCatalog {
    /// Returns host-only diagnostics for capabilities needing undisclosed input values.
    /// These coordinates are never part of provider-facing schemas or exports.
    pub fn diagnostics(&self) -> &[AiGraphqlCapabilityDiagnostic] {
        &self.diagnostics
    }

    /// Returns every replayable subscription left out because its compact
    /// schema exceeds the provider contract. The rest of the target compiled
    /// normally.
    pub fn excluded_capabilities(&self) -> &[AiGraphqlCapabilityExclusion] {
        &self.excluded
    }

    /// Validates every finished-SDL Subscription root and compiles exactly the
    /// roots that declare replay-then-live delivery. Described best-effort
    /// roots remain ineligible and receive no durable execution path.
    ///
    /// # Errors
    ///
    /// Returns an error for schema/semantic drift, missing observation
    /// semantics, invalid replayable bounds, unsafe fields, or capacity
    /// exhaustion that would omit a replayable root.
    pub fn compile(
        subgraph_id: &str,
        target_id: GraphqlExecutionTargetId,
        finished_sdl: &str,
        semantic_catalog: &GraphqlSemanticCatalog,
        limits: AiGraphqlSubscriptionCapabilityLimits,
    ) -> Result<Self, AiError> {
        Self::compile_with_options(
            subgraph_id,
            target_id,
            finished_sdl,
            semantic_catalog,
            limits,
            AiGraphqlQueryCapabilityOptions::default(),
        )
    }

    /// Compiles every replayable subscription with an explicit provider
    /// projection policy, including the host's handwritten-input disclosure.
    ///
    /// # Errors
    ///
    /// Returns the same fail-closed errors as [`Self::compile`], or an error
    /// for a stale handwritten-input declaration.
    pub fn compile_with_options(
        subgraph_id: &str,
        target_id: GraphqlExecutionTargetId,
        finished_sdl: &str,
        semantic_catalog: &GraphqlSemanticCatalog,
        limits: AiGraphqlSubscriptionCapabilityLimits,
        options: AiGraphqlQueryCapabilityOptions,
    ) -> Result<Self, AiError> {
        validate_public_token(subgraph_id, "subgraph ID")?;
        let shared_semantic_catalog = ValidatedSemanticCatalog::new(semantic_catalog)
            .map_err(|_| configuration_error("semantic catalogue is invalid"))?;
        AiGraphqlSubscriptionCapabilityLimits::new(
            limits.query,
            limits.maximum_duration_seconds,
            limits.maximum_events,
        )?;
        if finished_sdl.len() > limits.query.maximum_schema_bytes as usize {
            return Err(configuration_error("finished GraphQL SDL is too large"));
        }
        let mut schema = FinishedSchema::parse(finished_sdl)?
            .bind_custom_input_disclosure(options.custom_input_disclosure(), semantic_catalog)?;
        schema.changed_where_target_maximum_items = limits.changed_where_target_maximum_items;
        schema.unguarded_changed_entities = options.unguarded_changed_entities.clone();
        let schema = Arc::new(schema);
        validate_semantic_entities_against_schema(&schema, semantic_catalog)?;
        let schema_roots = schema.subscription_root_fields()?;
        let operations = semantic_catalog
            .operations
            .iter()
            .filter(|operation| operation.kind == GraphqlOperationKind::Subscription)
            .collect::<Vec<_>>();
        let semantic_roots = operations
            .iter()
            .map(|operation| operation.field_name.as_str())
            .collect::<BTreeSet<_>>();
        if schema_roots != semantic_roots {
            return Err(configuration_error(
                "finished GraphQL Subscription roots and semantic operations differ",
            ));
        }
        let eligible = operations
            .iter()
            .copied()
            .filter(|operation| {
                operation_result_is_provider_exportable(operation)
                    && operation
                        .subscription_observation
                        .as_ref()
                        .is_some_and(|observation| {
                            observation.replay_mode == GraphqlSubscriptionReplayMode::ReplayThenLive
                        })
            })
            .collect::<Vec<_>>();
        let (eligible, diagnostics) =
            admit_input_capabilities(&schema, semantic_catalog, eligible, limits.query, &options)?;
        if eligible.len() > limits.query.maximum_capabilities as usize {
            return Err(configuration_error(
                "subscription capability capacity would omit active roots",
            ));
        }
        let eligible = eligible
            .iter()
            .map(|operation| operation.field_name.as_str())
            .collect::<BTreeSet<_>>();
        let schema_fingerprint = hex::encode(Sha256::digest(finished_sdl.as_bytes()));
        let mut capabilities = BTreeMap::new();
        let mut excluded = Vec::new();
        for operation in operations {
            let observation = operation
                .subscription_observation
                .as_ref()
                .ok_or_else(|| configuration_error("subscription has no observation semantics"))?;
            if observation.replay_mode != GraphqlSubscriptionReplayMode::ReplayThenLive {
                continue;
            }
            if !operation_result_is_provider_exportable(operation) {
                continue;
            }
            if !eligible.contains(operation.field_name.as_str()) {
                continue;
            }
            let maximum_duration_seconds = observation
                .maximum_duration_seconds
                .ok_or_else(|| configuration_error("subscription duration is unbounded"))?
                .min(limits.maximum_duration_seconds);
            let maximum_events = observation
                .maximum_events
                .ok_or_else(|| configuration_error("subscription event count is unbounded"))?
                .min(limits.maximum_events);
            let mut base = match compile_capability(
                subgraph_id,
                target_id.clone(),
                &schema,
                &schema_fingerprint,
                &shared_semantic_catalog,
                operation,
                limits.query,
                &options,
                GraphqlOperationKind::Subscription,
            )? {
                CompiledCapability::Included(base) => *base,
                CompiledCapability::Excluded(exclusion) => {
                    excluded.push(exclusion);
                    continue;
                }
            };
            base.id = AiToolId::parse(stable_subscription_capability_id(
                subgraph_id,
                &operation.field_name,
            ))?;
            let (plan_schema, condition_values) = subscription_plan_schema(
                &schema,
                semantic_catalog,
                operation,
                &base.output,
                limits.query,
                maximum_duration_seconds,
                maximum_events,
            )?;
            base.argument_schema = PlanSchema::new(plan_schema);
            // The compact subscription schema differs from the query schema
            // the base would regenerate, so its input-type names are
            // recorded here, once, for the broker signature.
            let (compact_schema, input_type_names) = record_input_type_names(|| {
                compact_subscription_plan_schema(
                    &schema,
                    semantic_catalog,
                    operation,
                    &base.output,
                    limits.query,
                    maximum_duration_seconds,
                    maximum_events,
                )
            });
            base.compact_argument_schema = PlanSchema::new(compact_schema?);
            base.input_type_names =
                InputTypeNames(Arc::new(OnceLock::from(Arc::new(input_type_names))));
            if let Some(exclusion) =
                oversized_provider_schema(operation, base.compact_argument_schema())?
            {
                excluded.push(exclusion);
                continue;
            }
            for schema in [&base.argument_schema, &base.compact_argument_schema] {
                schema.validator("generated subscription plan schema is invalid")?;
            }
            base.fingerprint = sha256_json(&json!({
                "version": AI_GRAPHQL_SUBSCRIPTION_CAPABILITY_VERSION,
                "id": base.id.as_str(),
                "target": target_id.as_str(),
                "schema": schema_fingerprint,
                "semantic_catalog": semantic_catalog.fingerprint,
                "operation": operation.fingerprint,
                "argument_schema": base.argument_schema(),
                "limits": limits,
                "maximum_duration_seconds": maximum_duration_seconds,
                "maximum_events": maximum_events,
            }));
            let capability = AiGraphqlSubscriptionCapability {
                base,
                condition_values: Arc::new(condition_values),
                maximum_duration_seconds,
                maximum_events,
            };
            if capabilities
                .insert(capability.id().clone(), capability)
                .is_some()
            {
                return Err(configuration_error(
                    "subscription capability identity collides",
                ));
            }
        }
        let total_provider_schema_bytes =
            capabilities
                .values()
                .try_fold(0_usize, |total, capability| {
                    serde_json::to_vec(capability.argument_schema())
                        .ok()
                        .and_then(|encoded| total.checked_add(encoded.len()))
                });
        if total_provider_schema_bytes
            .is_none_or(|bytes| bytes > limits.query.maximum_schema_bytes as usize)
        {
            return Err(configuration_error(
                "complete subscription capability schemas exceed deployment capacity",
            ));
        }
        let fingerprint = sha256_json(&json!({
            "version": AI_GRAPHQL_SUBSCRIPTION_CAPABILITY_VERSION,
            "semantic_catalog_fingerprint": semantic_catalog.fingerprint,
            "finished_schema_fingerprint": schema_fingerprint,
            "capabilities": capabilities.values().map(|capability| json!({
                "id": capability.id().as_str(),
                "fingerprint": capability.fingerprint(),
            })).collect::<Vec<_>>(),
        }));
        Ok(Self {
            diagnostics,
            excluded,
            semantic_catalog_fingerprint: semantic_catalog.fingerprint.clone(),
            finished_schema_fingerprint: schema_fingerprint,
            capabilities,
            fingerprint,
        })
    }

    /// Returns the exact semantic-catalogue fingerprint.
    pub fn semantic_catalog_fingerprint(&self) -> &str {
        &self.semantic_catalog_fingerprint
    }

    /// Returns the exact finished-SDL fingerprint.
    pub fn finished_schema_fingerprint(&self) -> &str {
        &self.finished_schema_fingerprint
    }

    /// Returns the deterministic complete-catalogue fingerprint.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Returns all capabilities ordered by stable ID.
    pub fn capabilities(&self) -> impl Iterator<Item = &AiGraphqlSubscriptionCapability> {
        self.capabilities.values()
    }

    /// Returns one exact capability.
    pub fn capability(&self, id: &AiToolId) -> Option<&AiGraphqlSubscriptionCapability> {
        self.capabilities.get(id)
    }
}

/// Exact compiled subscription observation contract for durable registration.
#[derive(Clone, Debug)]
pub struct AiCompiledGraphqlSubscription {
    capability_fingerprint: String,
    plan_fingerprint: String,
    descriptor: AiToolDescriptor,
    disclosure_schema: AiDisclosureSchema,
    variables: Value,
    condition: Option<AiGraphqlSubscriptionCondition>,
    timeout_seconds: u32,
    maximum_events: u32,
}

impl AiCompiledGraphqlSubscription {
    /// Returns the offered capability fingerprint.
    pub fn capability_fingerprint(&self) -> &str {
        &self.capability_fingerprint
    }

    /// Returns the exact complete-plan fingerprint.
    pub fn plan_fingerprint(&self) -> &str {
        &self.plan_fingerprint
    }

    /// Returns the exact server-authored descriptor and document.
    pub fn descriptor(&self) -> &AiToolDescriptor {
        &self.descriptor
    }

    /// Returns the exact disclosure schema for selected event fields.
    pub fn disclosure_schema(&self) -> &AiDisclosureSchema {
        &self.disclosure_schema
    }

    /// Returns the typed root variables.
    pub fn variables(&self) -> &Value {
        &self.variables
    }

    /// Returns the optional closed completion predicate.
    pub fn condition(&self) -> Option<&AiGraphqlSubscriptionCondition> {
        self.condition.as_ref()
    }

    /// Returns the positive observation timeout.
    pub const fn timeout_seconds(&self) -> u32 {
        self.timeout_seconds
    }

    /// Returns the positive event-examination ceiling.
    pub const fn maximum_events(&self) -> u32 {
        self.maximum_events
    }

    /// Decomposes this value for a durable waiter implementation.
    #[allow(clippy::type_complexity)]
    pub fn into_parts(
        self,
    ) -> (
        AiToolDescriptor,
        AiDisclosureSchema,
        Value,
        Option<AiGraphqlSubscriptionCondition>,
        u32,
        u32,
        String,
        String,
    ) {
        (
            self.descriptor,
            self.disclosure_schema,
            self.variables,
            self.condition,
            self.timeout_seconds,
            self.maximum_events,
            self.capability_fingerprint,
            self.plan_fingerprint,
        )
    }
}

/// Exact server-compiled query ready for ordinary authorization and routing.
///
/// The `Debug` output of a continuable page redacts its variables, which
/// carry the server-held keyset cursor.
#[derive(Clone)]
pub struct AiCompiledGraphqlQuery {
    capability_fingerprint: String,
    plan_fingerprint: String,
    descriptor: AiToolDescriptor,
    disclosure_schema: AiDisclosureSchema,
    variables: Value,
    /// Root field and server-side page-info selection of a page compiled by
    /// [`AiGraphqlQueryCapability::compile_compact_page`]; `None` otherwise.
    page_info: Option<(String, KeysetPageInfoFields)>,
}

/// Exact server-compiled mutation ready for classified runtime handling.
#[derive(Clone, Debug)]
pub struct AiCompiledGraphqlMutation {
    execution_policy: AiMutationExecutionPolicy,
    compiled: AiCompiledGraphqlQuery,
}

impl AiCompiledGraphqlMutation {
    /// Returns the reviewed execution classification.
    pub const fn execution_policy(&self) -> AiMutationExecutionPolicy {
        self.execution_policy
    }

    /// Returns the capability fingerprint offered to the provider.
    pub fn capability_fingerprint(&self) -> &str {
        self.compiled.capability_fingerprint()
    }

    /// Returns the exact canonical plan fingerprint.
    pub fn plan_fingerprint(&self) -> &str {
        self.compiled.plan_fingerprint()
    }

    /// Returns the exact dynamic descriptor.
    pub fn descriptor(&self) -> &AiToolDescriptor {
        self.compiled.descriptor()
    }

    /// Returns the selected static disclosure contract.
    pub fn disclosure_schema(&self) -> &AiDisclosureSchema {
        self.compiled.disclosure_schema()
    }

    /// Returns the server-compiled variables.
    pub fn variables(&self) -> &Value {
        self.compiled.variables()
    }

    /// Decomposes the compiled mutation for the runtime execution boundary.
    pub fn into_parts(
        self,
    ) -> (
        AiMutationExecutionPolicy,
        AiToolDescriptor,
        AiDisclosureSchema,
        Value,
    ) {
        let (descriptor, disclosure, variables) = self.compiled.into_parts();
        (self.execution_policy, descriptor, disclosure, variables)
    }
}

impl std::fmt::Debug for AiCompiledGraphqlQuery {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = formatter.debug_struct("AiCompiledGraphqlQuery");
        debug
            .field("capability_fingerprint", &self.capability_fingerprint)
            .field("plan_fingerprint", &self.plan_fingerprint)
            .field("descriptor", &self.descriptor)
            .field("disclosure_schema", &self.disclosure_schema);
        if self.page_info.is_some() {
            debug.field("variables", &"<redacted page variables>");
        } else {
            debug.field("variables", &self.variables);
        }
        debug.field("page", &self.page_info.is_some()).finish()
    }
}

impl AiCompiledGraphqlQuery {
    /// Returns the discovery capability fingerprint offered to the provider.
    pub fn capability_fingerprint(&self) -> &str {
        &self.capability_fingerprint
    }

    /// Returns the exact canonical query-plan fingerprint.
    pub fn plan_fingerprint(&self) -> &str {
        &self.plan_fingerprint
    }

    /// Returns the exact dynamic descriptor for current policy evaluation.
    pub fn descriptor(&self) -> &AiToolDescriptor {
        &self.descriptor
    }

    /// Returns the selected disclosure contract.
    pub fn disclosure_schema(&self) -> &AiDisclosureSchema {
        &self.disclosure_schema
    }

    /// Returns the server-compiled GraphQL variables.
    pub fn variables(&self) -> &Value {
        &self.variables
    }

    /// Decomposes the compiled query for a runtime execution boundary.
    pub fn into_parts(self) -> (AiToolDescriptor, AiDisclosureSchema, Value) {
        (self.descriptor, self.disclosure_schema, self.variables)
    }

    /// Whether this query was compiled as a continuable page and its
    /// document also selects the connection's page info.
    pub const fn is_page(&self) -> bool {
        self.page_info.is_some()
    }

    /// Removes the page info a continuable page selected from the resolver
    /// response `data`, leaving exactly the shape the disclosure schema
    /// describes, and returns it.
    ///
    /// Returns `Ok(None)` and leaves `data` unchanged for a query that was
    /// not compiled as a page. A null root reports no further page.
    ///
    /// # Errors
    ///
    /// Fails closed with a configuration error when the response of a page
    /// lacks the selected page info or carries it in another shape.
    pub fn take_page_info(
        &self,
        data: &mut Value,
    ) -> Result<Option<AiGraphqlQueryPageInfo>, AiError> {
        let Some((root_field, fields)) = &self.page_info else {
            return Ok(None);
        };
        let malformed = || configuration_error("continuable page response has no page info");
        let root = data
            .as_object_mut()
            .and_then(|object| object.get_mut(root_field))
            .ok_or_else(malformed)?;
        if root.is_null() {
            return Ok(Some(AiGraphqlQueryPageInfo {
                has_next_page: false,
                end_cursor: None,
            }));
        }
        let page_info = root
            .as_object_mut()
            .and_then(|object| object.remove(&fields.page_info))
            .ok_or_else(malformed)?;
        let page_info = page_info.as_object().ok_or_else(malformed)?;
        if page_info.len() != 2 {
            return Err(malformed());
        }
        let has_next_page = page_info
            .get(&fields.has_next_page)
            .and_then(Value::as_bool)
            .ok_or_else(malformed)?;
        let end_cursor = match page_info.get(&fields.end_cursor) {
            Some(Value::Null) => None,
            Some(Value::String(cursor)) => (!cursor.is_empty()
                && cursor.len() <= AI_GRAPHQL_QUERY_MAXIMUM_CURSOR_BYTES
                && !cursor.chars().any(char::is_control))
            .then(|| cursor.clone()),
            _ => return Err(malformed()),
        };
        Ok(Some(AiGraphqlQueryPageInfo {
            has_next_page,
            end_cursor,
        }))
    }
}

/// Page-info fields of a continuable generated keyset root, or `None` when
/// the root cannot continue.
fn keyset_page_info_fields(
    schema: &FinishedSchema,
    operation: &GraphqlSemanticOperationDescriptor,
    output: &QueryOutput,
) -> Option<KeysetPageInfoFields> {
    generated_keyset_page_argument(schema, operation)?;
    if !matches!(output, QueryOutput::Entity { route, .. }
        if route.first().is_some_and(|segment| !segment.field_name.is_empty()))
    {
        return None;
    }
    let root = schema
        .operation_root_field(GraphqlOperationKind::Query, &operation.field_name)
        .ok()?;
    let Some(SchemaType::Object(connection)) = schema.types.get(named_type(&root.ty).ok()?) else {
        return None;
    };
    let field = unique_case_insensitive_field;
    let (page_info, page_info_field) = field(connection, "pageInfo", None)?;
    let Some(SchemaType::Object(page_info_type)) =
        schema.types.get(named_type(&page_info_field.ty).ok()?)
    else {
        return None;
    };
    let (has_next_page, _) = field(page_info_type, "hasNextPage", Some("Boolean!"))?;
    let (end_cursor, _) = field(page_info_type, "endCursor", Some("String"))?;
    Some(KeysetPageInfoFields {
        page_info,
        has_next_page,
        end_cursor,
    })
}

/// Model-facing contract inputs of one resolved output: its route and how
/// its result is projected, which shape what the compiled document selects.
fn output_contract(output: &QueryOutput) -> Value {
    match output {
        QueryOutput::Entity {
            entity,
            route,
            result_floor,
        } => json!({
            "entity": entity,
            "route": route
                .iter()
                .map(|segment| json!({"field": segment.field_name, "list": segment.is_list}))
                .collect::<Vec<_>>(),
            "resultFloor": result_floor,
        }),
        QueryOutput::Scalar {
            classification,
            maximum_items,
        } => json!({
            "scalar": classification,
            "maximumItems": maximum_items,
        }),
        QueryOutput::Aggregate {
            entity,
            projection,
            groups_field,
            metrics_field,
            value_fields,
        } => json!({
            "aggregate": entity,
            "projection": projection,
            "groups": groups_field,
            "metrics": metrics_field,
            "values": value_fields,
        }),
    }
}

#[derive(Clone, Debug)]
enum QueryOutput {
    Entity {
        entity: String,
        route: Vec<OutputRouteSegment>,
        result_floor: Option<DataClassification>,
    },
    Scalar {
        classification: DataClassification,
        maximum_items: Option<u32>,
    },
    Aggregate {
        entity: String,
        projection: String,
        groups_field: String,
        metrics_field: String,
        value_fields: Vec<String>,
    },
}

impl QueryOutput {
    fn requires_root_bound(&self) -> bool {
        match self {
            Self::Entity { route, .. } => route.iter().any(|segment| segment.is_list),
            Self::Aggregate { .. } => true,
            Self::Scalar { maximum_items, .. } => maximum_items.is_some(),
        }
    }
}

fn root_bound_argument(
    schema: &FinishedSchema,
    root: &SchemaField,
    output: &QueryOutput,
) -> Result<bool, AiError> {
    let candidates = root
        .arguments
        .iter()
        .filter(|(name, field)| is_page_argument(name, &field.ty, schema))
        .count();
    let required = matches!(output, QueryOutput::Aggregate { .. })
        || matches!(output, QueryOutput::Entity { route, .. } if route.iter().any(|segment| segment.is_list));
    if candidates > 1 || required && candidates != 1 {
        return Err(configuration_error(
            "collection root has no unique server-owned bound argument",
        ));
    }
    Ok(candidates == 1)
}

#[derive(Clone, Debug)]
struct OutputRouteSegment {
    field_name: String,
    is_list: bool,
}

#[derive(Clone, Debug)]
struct FinishedSchema {
    query_root: String,
    mutation_root: Option<String>,
    subscription_root: Option<String>,
    types: BTreeMap<String, SchemaType>,
    /// Input-object type names from which any `@transientInput` field is
    /// reachable through input-object fields (computed once in linear time).
    transient_input_types: BTreeSet<String>,
    /// Handwritten-input classification and host declarations resolved
    /// against this exact schema. Unbound schemas resolve an empty
    /// declaration on demand, which discloses no handwritten field.
    custom_inputs: Option<CustomInputBinding>,
    resolver_visibility: Option<ResolverVisibility>,
    changed_where_target_maximum_items: Option<u32>,
    unguarded_changed_entities: BTreeSet<String>,
}

#[derive(Clone, Debug)]
struct ResolverVisibility {
    fingerprint: String,
    relationships: Arc<BTreeMap<String, BTreeMap<String, String>>>,
}

/// Declared exportable fields of handwritten input objects.
#[derive(Clone, Debug, Default)]
struct CustomInputBinding {
    /// Declared exportable fields per handwritten input object.
    declared: BTreeMap<String, BTreeSet<String>>,
    /// Candidate generated owners by exact input identity, in catalogue order.
    /// Indices refer to the same validated entity catalogue used for binding.
    generated_owners: BTreeMap<String, Vec<(usize, SemanticInputKind)>>,
    /// Types reached by a generated root or relationship.
    reached_inputs: BTreeSet<String>,
    /// Helpers whose canonical filter contract passed validation.
    filter_roles: BTreeSet<String>,
    shared_page_input: bool,
}

impl CustomInputBinding {
    fn candidate_owners<'a, 'b>(
        &'b self,
        catalog: &'a GraphqlSemanticCatalog,
        input_name: &str,
    ) -> impl Iterator<
        Item = (
            &'a graphql_orm_operation_catalog::GraphqlEntitySemanticMetadata,
            SemanticInputKind,
        ),
    > + use<'a, 'b> {
        self.generated_owners
            .get(input_name)
            .into_iter()
            .flatten()
            .map(move |&(index, kind)| (&catalog.entities[index], kind))
    }

    fn is_shared_input(&self, name: &str) -> bool {
        (self.filter_roles.contains(name) && self.reached_inputs.contains(name))
            || (name == "PageInput" && self.shared_page_input)
    }
}

#[derive(Clone, Debug)]
enum SchemaType {
    Scalar,
    Enum(Vec<String>),
    Object(BTreeMap<String, SchemaField>),
    InputObject(BTreeMap<String, SchemaInput>),
    Unsupported,
}

#[derive(Clone, Debug)]
struct SchemaField {
    ty: String,
    arguments: BTreeMap<String, SchemaInput>,
    changed_where: Option<Box<ChangedWhere>>,
}

#[derive(Clone, Debug)]
struct SchemaInput {
    ty: String,
    has_default: bool,
    description: Option<String>,
    /// Declared `@transientInput`: request-only data no plan may carry.
    transient: bool,
}

impl FinishedSchema {
    fn parse(sdl: &str) -> Result<Self, AiError> {
        if sdl.trim().is_empty() {
            return Err(configuration_error("finished GraphQL SDL is empty"));
        }
        let document = parse_schema(sdl)
            .map_err(|_| configuration_error("finished GraphQL SDL is invalid"))?;
        let mut query_root = None;
        let mut mutation_root = None;
        let mut subscription_root = None;
        let mut types = BTreeMap::new();
        for definition in &document.definitions {
            if let TypeSystemDefinition::Schema(schema) = definition
                && let Some(query) = &schema.node.query
                && query_root.replace(query.node.to_string()).is_some()
            {
                return Err(configuration_error("finished schema repeats query root"));
            }
            if let TypeSystemDefinition::Schema(schema) = definition
                && let Some(subscription) = &schema.node.subscription
                && subscription_root
                    .replace(subscription.node.to_string())
                    .is_some()
            {
                return Err(configuration_error(
                    "finished schema repeats subscription root",
                ));
            }
            if let TypeSystemDefinition::Schema(schema) = definition
                && let Some(mutation) = &schema.node.mutation
                && mutation_root.replace(mutation.node.to_string()).is_some()
            {
                return Err(configuration_error("finished schema repeats mutation root"));
            }
        }
        for definition in document.definitions {
            let TypeSystemDefinition::Type(definition) = definition else {
                continue;
            };
            let name = definition.node.name.node.to_string();
            let is_subscription = subscription_root.as_deref().unwrap_or("Subscription") == name;
            use async_graphql_parser::types::TypeKind;
            let converted = match definition.node.kind {
                TypeKind::Scalar => SchemaType::Scalar,
                TypeKind::Enum(value) => SchemaType::Enum(
                    value
                        .values
                        .into_iter()
                        .map(|value| value.node.value.node.to_string())
                        .collect(),
                ),
                TypeKind::Object(value) => {
                    let mut fields = BTreeMap::new();
                    for field in value.fields {
                        let field = field.node;
                        let mut metadata = field.directives.iter().filter(|directive| {
                            is_subscription && directive.node.name.node == "changedWhere"
                        });
                        let changed_where = metadata
                            .next()
                            .map(|directive| ChangedWhere::parse(&directive.node).map(Box::new))
                            .transpose()?;
                        if metadata.next().is_some() {
                            return Err(configuration_error(
                                "generated Changed Where metadata is repeated",
                            ));
                        }
                        let name = field.name.node.to_string();
                        let field = SchemaField {
                            ty: field.ty.node.to_string(),
                            arguments: Self::parse_inputs(field.arguments)?,
                            changed_where,
                        };
                        if fields.insert(name, field).is_some() {
                            return Err(configuration_error("finished schema repeats a field"));
                        }
                    }
                    SchemaType::Object(fields)
                }
                TypeKind::InputObject(value) => {
                    SchemaType::InputObject(Self::parse_inputs(value.fields)?)
                }
                TypeKind::Interface(_) | TypeKind::Union(_) => SchemaType::Unsupported,
            };
            if types.insert(name, converted).is_some() {
                return Err(configuration_error("finished schema repeats a type"));
            }
        }
        let query_root = query_root
            .or_else(|| types.contains_key("Query").then(|| "Query".to_owned()))
            .ok_or_else(|| configuration_error("finished schema has no query root"))?;
        let subscription_root = subscription_root.or_else(|| {
            types
                .contains_key("Subscription")
                .then(|| "Subscription".to_owned())
        });
        let mutation_root = mutation_root.or_else(|| {
            types
                .contains_key("Mutation")
                .then(|| "Mutation".to_owned())
        });
        let transient_input_types = compute_transient_input_types(&types);
        Ok(Self {
            query_root,
            mutation_root,
            subscription_root,
            types,
            transient_input_types,
            custom_inputs: None,
            resolver_visibility: None,
            changed_where_target_maximum_items: None,
            unguarded_changed_entities: BTreeSet::new(),
        })
    }

    fn parse_inputs(
        definitions: Vec<Positioned<InputValueDefinition>>,
    ) -> Result<BTreeMap<String, SchemaInput>, AiError> {
        let mut inputs = BTreeMap::new();
        for definition in definitions {
            let input = definition.node;
            let field = SchemaInput {
                ty: input.ty.node.to_string(),
                has_default: input.default_value.is_some(),
                description: input
                    .description
                    .map(|description| description.node.to_string()),
                transient: input.directives.iter().any(|directive| {
                    directive.node.name.node == crate::profiles::TRANSIENT_INPUT_DIRECTIVE
                }),
            };
            if inputs.insert(input.name.node.to_string(), field).is_some() {
                return Err(configuration_error("finished schema repeats an input"));
            }
        }
        Ok(inputs)
    }

    fn bind_resolver_catalog(
        &mut self,
        semantic: &GraphqlSemanticCatalog,
        resolvers: &GraphqlResolverCatalog,
    ) -> Result<(), AiError> {
        let query_roots = semantic
            .operations
            .iter()
            .filter(|operation| operation.kind == GraphqlOperationKind::Query)
            .map(|operation| (operation.field_name.as_str(), operation))
            .collect::<BTreeMap<_, _>>();
        let mut checked_roots = BTreeSet::new();
        let mut relationships = BTreeMap::<String, BTreeMap<String, String>>::new();
        for relation in &resolvers.relations {
            // The plan compiler addresses objects by their semantic names.
            // An aliased coordinate cannot be substituted for one it validated.
            if relation.semantic_entity_name.is_some() || relation.semantic_target.is_some() {
                return Err(configuration_error(
                    "resolver relationship names differ from finished semantic names",
                ));
            }
            self.object_field(&relation.type_name, &relation.field_name)?;
            let GraphqlResolverAuthorization::SameAsRoot { field_name, .. } =
                &relation.authorization
            else {
                continue;
            };
            let root = query_roots
                .get(field_name.as_str())
                .ok_or_else(|| configuration_error("resolver relationship root is missing"))?;
            if checked_roots.insert(field_name) {
                validate_operation_against_schema(
                    root,
                    self.root_query_field(field_name)?,
                    GraphqlOperationKind::Query,
                )?;
            }
            if !relation.has_field_policy && !root.has_authorization_policy {
                relationships
                    .entry(relation.type_name.clone())
                    .or_default()
                    .insert(relation.field_name.clone(), relation.target.clone());
            }
        }
        self.resolver_visibility = Some(ResolverVisibility {
            fingerprint: resolvers.fingerprint.clone(),
            relationships: Arc::new(relationships),
        });
        Ok(())
    }

    fn field_visible(&self, entity: &str, field: &GraphqlSemanticFieldMetadata) -> bool {
        self.resolver_visibility.as_ref().is_none_or(|visibility| {
            !field.has_field_policy
                && (field.relationship.is_none()
                    || visibility
                        .relationships
                        .get(entity)
                        .is_some_and(|fields| fields.contains_key(&field.field_name)))
        })
    }

    /// Returns whether `input` itself or any reachable nested input-object
    /// field is declared `@transientInput`.
    fn input_has_transient(&self, input: &SchemaInput) -> bool {
        if input.transient {
            return true;
        }
        let inner = input
            .ty
            .trim_matches(|c: char| matches!(c, '[' | ']' | '!') || c.is_whitespace());
        !inner.is_empty() && self.transient_input_types.contains(inner)
    }

    /// Binds the host's explicit handwritten-input disclosure to this schema.
    fn bind_custom_input_disclosure(
        mut self,
        disclosure: &AiCustomInputDisclosure,
        catalog: &GraphqlSemanticCatalog,
    ) -> Result<Self, AiError> {
        self.custom_inputs = Some(disclosure.resolve(&self, catalog)?);
        Ok(self)
    }

    fn custom_input_binding(
        &self,
        catalog: &GraphqlSemanticCatalog,
    ) -> Result<std::borrow::Cow<'_, CustomInputBinding>, AiError> {
        match &self.custom_inputs {
            Some(binding) => Ok(std::borrow::Cow::Borrowed(binding)),
            None => AiCustomInputDisclosure::default()
                .resolve(self, catalog)
                .map(std::borrow::Cow::Owned),
        }
    }

    fn filter_roles(
        &self,
        catalog: &GraphqlSemanticCatalog,
    ) -> Result<std::borrow::Cow<'_, BTreeSet<String>>, AiError> {
        match &self.custom_inputs {
            Some(binding) => Ok(std::borrow::Cow::Borrowed(&binding.filter_roles)),
            None => validate_filter_roles(self, catalog).map(std::borrow::Cow::Owned),
        }
    }

    fn root_query_field(&self, name: &str) -> Result<&SchemaField, AiError> {
        self.object_field(&self.query_root, name)
    }

    fn query_root_fields(&self) -> Result<BTreeSet<&str>, AiError> {
        let Some(SchemaType::Object(fields)) = self.types.get(&self.query_root) else {
            return Err(configuration_error(
                "finished GraphQL Query root is missing",
            ));
        };
        Ok(fields.keys().map(String::as_str).collect())
    }

    fn object_field(&self, type_name: &str, name: &str) -> Result<&SchemaField, AiError> {
        let Some(SchemaType::Object(fields)) = self.types.get(type_name) else {
            return Err(configuration_error("GraphQL object type is missing"));
        };
        fields
            .get(name)
            .ok_or_else(|| configuration_error("semantic field is absent from finished SDL"))
    }

    fn subscription_root_field(&self, name: &str) -> Result<&SchemaField, AiError> {
        let root = self
            .subscription_root
            .as_deref()
            .ok_or_else(|| configuration_error("finished schema has no subscription root"))?;
        self.object_field(root, name)
    }

    fn mutation_root_field(&self, name: &str) -> Result<&SchemaField, AiError> {
        let root = self
            .mutation_root
            .as_deref()
            .ok_or_else(|| configuration_error("finished schema has no mutation root"))?;
        self.object_field(root, name)
    }

    fn mutation_root_fields(&self) -> Result<BTreeSet<&str>, AiError> {
        let root = self
            .mutation_root
            .as_deref()
            .ok_or_else(|| configuration_error("finished schema has no mutation root"))?;
        let Some(SchemaType::Object(fields)) = self.types.get(root) else {
            return Err(configuration_error(
                "finished GraphQL Mutation root is missing",
            ));
        };
        Ok(fields.keys().map(String::as_str).collect())
    }

    fn subscription_root_fields(&self) -> Result<BTreeSet<&str>, AiError> {
        let root = self
            .subscription_root
            .as_deref()
            .ok_or_else(|| configuration_error("finished schema has no subscription root"))?;
        let Some(SchemaType::Object(fields)) = self.types.get(root) else {
            return Err(configuration_error(
                "finished GraphQL Subscription root is missing",
            ));
        };
        Ok(fields.keys().map(String::as_str).collect())
    }

    fn operation_root_name(&self, kind: GraphqlOperationKind) -> Result<&str, AiError> {
        match kind {
            GraphqlOperationKind::Query => Some(self.query_root.as_str()),
            GraphqlOperationKind::Mutation => self.mutation_root.as_deref(),
            GraphqlOperationKind::Subscription => self.subscription_root.as_deref(),
            _ => None,
        }
        .ok_or_else(|| configuration_error("finished GraphQL operation root is missing"))
    }

    fn check_transient_arguments(
        &self,
        parent: &str,
        name: &str,
        field: &SchemaField,
    ) -> Result<(), AiError> {
        let transient = |parent: &str, field: &str| {
            configuration_error(format!(
                "AI capability maps a transient argument at {parent}.{field}"
            ))
        };
        for input in field.arguments.values() {
            if input.transient {
                return Err(transient(parent, name));
            }
            if !self.input_has_transient(input) {
                continue;
            }
            for input_type in all_reachable_inputs(self, &input.ty) {
                if let Some(SchemaType::InputObject(fields)) = self.types.get(&input_type)
                    && let Some(member) = fields
                        .iter()
                        .find_map(|(name, input)| input.transient.then_some(name))
                {
                    return Err(transient(&input_type, member));
                }
            }
        }
        Ok(())
    }

    fn operation_root_field(
        &self,
        kind: GraphqlOperationKind,
        name: &str,
    ) -> Result<&SchemaField, AiError> {
        match kind {
            GraphqlOperationKind::Query => self.root_query_field(name),
            GraphqlOperationKind::Mutation => self.mutation_root_field(name),
            GraphqlOperationKind::Subscription => self.subscription_root_field(name),
            _ => Err(configuration_error("unsupported semantic operation kind")),
        }
    }
}

/// Computes the set of `InputObject` type names that can reach any
/// `@transientInput` field through an iterative reverse-graph traversal.
fn compute_transient_input_types(types: &BTreeMap<String, SchemaType>) -> BTreeSet<String> {
    let mut transient_refs: BTreeSet<&str> = BTreeSet::new();
    let mut worklist: Vec<&str> = Vec::new();
    for (type_name, schema_type) in types {
        if let SchemaType::InputObject(fields) = schema_type
            && fields.values().any(|field| field.transient)
            && transient_refs.insert(type_name.as_str())
        {
            worklist.push(type_name.as_str());
        }
    }
    if worklist.is_empty() {
        return BTreeSet::new();
    }

    let mut reverse_edges: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (type_name, schema_type) in types {
        let SchemaType::InputObject(fields) = schema_type else {
            continue;
        };
        for field in fields.values() {
            let inner = field
                .ty
                .trim_matches(|c: char| matches!(c, '[' | ']' | '!') || c.is_whitespace());
            if !inner.is_empty() && matches!(types.get(inner), Some(SchemaType::InputObject(_))) {
                reverse_edges
                    .entry(inner)
                    .or_default()
                    .push(type_name.as_str());
            }
        }
    }

    while let Some(target) = worklist.pop() {
        if let Some(parents) = reverse_edges.get(target) {
            for &parent in parents {
                if transient_refs.insert(parent) {
                    worklist.push(parent);
                }
            }
        }
    }

    transient_refs.into_iter().map(str::to_owned).collect()
}

#[allow(clippy::too_many_arguments)]
fn compile_capability(
    subgraph_id: &str,
    target_id: GraphqlExecutionTargetId,
    schema: &Arc<FinishedSchema>,
    schema_fingerprint: &str,
    semantic_catalog: &ValidatedSemanticCatalog,
    operation: &GraphqlSemanticOperationDescriptor,
    limits: AiGraphqlQueryCapabilityLimits,
    options: &AiGraphqlQueryCapabilityOptions,
    expected_kind: GraphqlOperationKind,
) -> Result<CompiledCapability, AiError> {
    let root_field = schema.operation_root_field(expected_kind, &operation.field_name)?;
    validate_operation_against_schema(operation, root_field, expected_kind)?;
    // Typed plans can supply entire input objects. Refuse marked members
    // anywhere in their input graph before producing a provider schema.
    schema.check_transient_arguments(
        schema.operation_root_name(expected_kind)?,
        &operation.field_name,
        root_field,
    )?;
    let output = resolve_query_output(schema, semantic_catalog, operation, &root_field.ty, limits)?;
    let argument_schema = build_plan_schema(schema, semantic_catalog, operation, &output, limits)?;
    let compact_argument_schema = build_compact_plan_schema(
        schema,
        semantic_catalog,
        operation,
        &output,
        limits,
        options,
    )?;
    // Only the compact projection is sent as the provider contract. The closed
    // execution schema can be larger for a wide, finitely bounded graph. One
    // oversized root is left out with an operator-visible exclusion instead
    // of failing every other root of its target.
    if let Some(exclusion) = oversized_provider_schema(operation, &compact_argument_schema)? {
        return Ok(CompiledCapability::Excluded(exclusion));
    }
    // Check every generated contract at catalogue construction, as before.
    // Retain validators only for capabilities that actually receive plans.
    jsonschema::validator_for(&argument_schema)
        .map_err(|_| configuration_error("generated query plan schema is invalid"))?;
    let id = AiToolId::parse(match expected_kind {
        GraphqlOperationKind::Query => stable_capability_id(subgraph_id, &operation.field_name),
        GraphqlOperationKind::Mutation => {
            stable_mutation_capability_id(subgraph_id, &operation.field_name)
        }
        GraphqlOperationKind::Subscription => {
            stable_subscription_capability_id(subgraph_id, &operation.field_name)
        }
        _ => return Err(configuration_error("unsupported semantic operation kind")),
    })?;
    let schemas = CapabilitySchemaBytes::new(&argument_schema, &compact_argument_schema);
    let mut binding = json!({
        "version": match expected_kind {
            GraphqlOperationKind::Query => AI_GRAPHQL_QUERY_CAPABILITY_VERSION,
            GraphqlOperationKind::Mutation => AI_GRAPHQL_MUTATION_CAPABILITY_VERSION,
            GraphqlOperationKind::Subscription => AI_GRAPHQL_SUBSCRIPTION_CAPABILITY_VERSION,
            _ => 0,
        },
        "id": id.as_str(),
        "target": target_id.as_str(),
        "schema": schema_fingerprint,
        "semantic_catalog": semantic_catalog.fingerprint,
        "operation": operation.fingerprint,
        "limits": limits,
    });
    if let Some(visibility) = &schema.resolver_visibility {
        binding["resolver_catalog"] = json!(visibility.fingerprint);
    }
    let fingerprint = schemas.fingerprint(binding);
    // The model-facing contract alone: the catalogue-wide schema and
    // semantic fingerprints are left out, so an edit elsewhere in the
    // catalogue does not change it.
    let mut contract_binding = json!({
        "version": 1,
        "kind": "contract",
        "capability_version": match expected_kind {
            GraphqlOperationKind::Query => AI_GRAPHQL_QUERY_CAPABILITY_VERSION,
            GraphqlOperationKind::Mutation => AI_GRAPHQL_MUTATION_CAPABILITY_VERSION,
            GraphqlOperationKind::Subscription => AI_GRAPHQL_SUBSCRIPTION_CAPABILITY_VERSION,
            _ => 0,
        },
        "id": id.as_str(),
        "target": target_id.as_str(),
        "operation": operation.fingerprint,
        "limits": limits,
        // Resolved per-root inputs that change what is advertised or
        // compiled: the output route and projection, the injected root
        // bound, the server-owned keyset page argument, continuation and
        // the relationship-argument depth.
        "output": output_contract(&output),
        "root_bound": root_bound_argument(schema, root_field, &output)?,
        "keyset_page_argument": generated_keyset_page_argument(schema, operation),
        "continuation": keyset_page_info_fields(schema, operation, &output).map(|fields| json!({
            "pageInfo": fields.page_info,
            "hasNextPage": fields.has_next_page,
            "endCursor": fields.end_cursor,
        })),
        "relationship_argument_depth": options.maximum_relationship_argument_depth(),
    });
    if let Some(visibility) = &schema.resolver_visibility {
        contract_binding["resolver_catalog"] = json!(visibility.fingerprint);
    }
    let contract_fingerprint = schemas.fingerprint(contract_binding);
    Ok(CompiledCapability::Included(Box::new(
        AiGraphqlQueryCapability {
            id,
            operation: operation.clone(),
            description: operation.description.clone(),
            argument_schema: PlanSchema::new(argument_schema),
            compact_argument_schema: PlanSchema::new(compact_argument_schema),
            variable_schemas: VariableSchemas::default(),
            fingerprint,
            contract_fingerprint,
            schema_fingerprint: schema_fingerprint.to_owned(),
            target_id,
            semantic_catalog: semantic_catalog.clone(),
            schema: Arc::clone(schema),
            limits,
            output,
            relationship_argument_depth: options.maximum_relationship_argument_depth(),
            input_type_names: InputTypeNames::default(),
        },
    )))
}

fn validate_operation_against_schema(
    operation: &GraphqlSemanticOperationDescriptor,
    root: &SchemaField,
    expected_kind: GraphqlOperationKind,
) -> Result<(), AiError> {
    if operation.kind != expected_kind
        || operation.description.is_empty()
        || operation.description.len() > MAXIMUM_DESCRIPTION_BYTES
        || operation
            .description
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err(configuration_error("query operation semantics are invalid"));
    }
    if root.arguments.len() != operation.arguments.len()
        || operation.arguments.iter().any(|argument| {
            root.arguments
                .get(&argument.graphql_name)
                .is_none_or(|schema| schema.ty != render_type_ref(&argument.type_ref))
        })
        || root.ty != render_type_ref(&operation.result_type)
    {
        return Err(configuration_error(
            "semantic query operation has drifted from finished SDL",
        ));
    }
    Ok(())
}

fn operation_result_is_provider_exportable(operation: &GraphqlSemanticOperationDescriptor) -> bool {
    operation.result_disclosure.is_none_or(|disclosure| {
        disclosure.export == GraphqlSemanticExport::Exportable
            && disclosure.classification != GraphqlSemanticClassification::Secret
    })
}

fn validate_semantic_entities_against_schema(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
) -> Result<(), AiError> {
    for entity in &catalog.entities {
        let Some(SchemaType::Object(fields)) = schema.types.get(&entity.entity_name) else {
            return Err(configuration_error(
                "semantic entity is absent from finished SDL",
            ));
        };
        for field in &entity.fields {
            let actual = fields.get(&field.field_name).ok_or_else(|| {
                configuration_error("semantic entity field is absent from finished SDL")
            })?;
            if let Some(relationship) = &field.relationship {
                let (_, route) =
                    resolve_specific_entity_route(schema, &relationship.target, &actual.ty, 8)?;
                let actual_many = route.iter().any(|segment| segment.is_list);
                if actual_many
                    != (relationship.cardinality == GraphqlSemanticRelationshipCardinality::Many)
                {
                    return Err(configuration_error(
                        "semantic relationship cardinality has drifted from finished SDL",
                    ));
                }
                validate_collection_sdl(
                    schema,
                    &actual.arguments,
                    collection_execution(relationship)?,
                )?;
                if actual.arguments.len() != relationship.arguments.len()
                    || relationship.arguments.iter().any(|argument| {
                        actual
                            .arguments
                            .get(&argument.graphql_name)
                            .is_none_or(|schema| schema.ty != render_type_ref(&argument.type_ref))
                    })
                {
                    return Err(configuration_error(
                        "semantic relationship arguments have drifted from finished SDL",
                    ));
                }
            } else {
                if actual.ty != render_type_ref(&field.type_ref) {
                    return Err(configuration_error(
                        "semantic entity field type has drifted from finished SDL",
                    ));
                }
                if !actual.arguments.is_empty() {
                    return Err(configuration_error(
                        "semantic scalar field unexpectedly accepts arguments",
                    ));
                }
            }
        }
    }
    Ok(())
}

fn resolve_query_output(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    operation: &GraphqlSemanticOperationDescriptor,
    graphql_type: &str,
    limits: AiGraphqlQueryCapabilityLimits,
) -> Result<QueryOutput, AiError> {
    if operation.generated_category == Some(GeneratedGraphqlOperationCategory::Aggregate) {
        return aggregate_output(schema, catalog, operation, graphql_type);
    }
    let named = named_type(graphql_type)?;
    if matches!(
        schema.types.get(named),
        Some(SchemaType::Scalar | SchemaType::Enum(_)) | None
    ) {
        let disclosure = operation
            .result_disclosure
            .ok_or_else(|| configuration_error("scalar result disclosure is missing"))?;
        if disclosure.export != GraphqlSemanticExport::Exportable
            || disclosure.classification == GraphqlSemanticClassification::Secret
        {
            return Err(configuration_error("operation result is not exportable"));
        }
        let maximum_items = match (
            list_item_type(graphql_type).is_some(),
            disclosure.maximum_items,
        ) {
            (true, Some(maximum)) if maximum > 0 => {
                Some(maximum.min(limits.maximum_result_records))
            }
            (true, _) => {
                return Err(configuration_error(
                    "scalar list query has no positive semantic bound",
                ));
            }
            (false, None) => None,
            (false, Some(_)) => {
                return Err(configuration_error(
                    "scalar query has an unexpected list bound",
                ));
            }
        };
        return Ok(QueryOutput::Scalar {
            classification: classification(disclosure.classification),
            maximum_items,
        });
    }
    if find_semantic_entity(catalog, named).is_some() {
        return Ok(QueryOutput::Entity {
            entity: named.to_owned(),
            route: root_list_route(graphql_type),
            result_floor: operation
                .result_disclosure
                .map(|disclosure| classification(disclosure.classification)),
        });
    }
    let (entity, mut route) = unique_entity_route(schema, catalog, named, limits.maximum_depth)?;
    if list_item_type(graphql_type).is_some() {
        route.insert(
            0,
            OutputRouteSegment {
                field_name: String::new(),
                is_list: true,
            },
        );
    }
    Ok(QueryOutput::Entity {
        entity,
        route,
        result_floor: operation
            .result_disclosure
            .map(|disclosure| classification(disclosure.classification)),
    })
}

fn aggregate_output(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    operation: &GraphqlSemanticOperationDescriptor,
    graphql_type: &str,
) -> Result<QueryOutput, AiError> {
    if list_item_type(graphql_type).is_none() {
        return Err(configuration_error(
            "aggregate query result is not bounded-list shaped",
        ));
    }
    let row_type = list_item_type(graphql_type)
        .ok_or_else(|| configuration_error("aggregate query result is not a list"))?;
    let row = named_type(row_type)?;
    let Some(SchemaType::Object(row_fields)) = schema.types.get(row) else {
        return Err(configuration_error("aggregate result row is missing"));
    };
    let groups = find_case_insensitive(row_fields, "groups")?;
    let metrics = find_case_insensitive(row_fields, "metrics")?;
    let value_type = named_type(
        list_item_type(&row_fields[groups].ty)
            .ok_or_else(|| configuration_error("aggregate group values are not a list"))?,
    )?;
    let Some(SchemaType::Object(value_fields)) = schema.types.get(value_type) else {
        return Err(configuration_error("aggregate result value is missing"));
    };
    let selected = ["field", "operator", "kind", "value"]
        .into_iter()
        .map(|name| find_case_insensitive(value_fields, name))
        .collect::<Result<Vec<_>, _>>()?;
    let nested = format!(
        "{{ {} }}",
        selected
            .iter()
            .map(|field| field.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    );
    let projection = format!("{{ {groups} {nested} {metrics} {nested} }}");
    let entity = operation
        .generated_entity_name
        .as_deref()
        .ok_or_else(|| configuration_error("aggregate operation entity is missing"))?;
    semantic_entity(catalog, entity)?;
    Ok(QueryOutput::Aggregate {
        entity: entity.to_owned(),
        projection,
        groups_field: groups.clone(),
        metrics_field: metrics.clone(),
        value_fields: selected.into_iter().cloned().collect(),
    })
}

fn generated_changed_argument<'a>(
    root: &'a SchemaField,
    operation: &GraphqlSemanticOperationDescriptor,
) -> Option<&'a str> {
    if operation.kind != GraphqlOperationKind::Subscription
        || operation.generated_category != Some(GeneratedGraphqlOperationCategory::Subscription)
    {
        return None;
    }
    root.arguments
        .iter()
        .find(|(name, argument)| {
            name.eq_ignore_ascii_case("where") && argument.ty == "ChangedWhereInput"
        })
        .map(|(name, _)| name.as_str())
}

fn root_plan_argument_schema(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    operation: &GraphqlSemanticOperationDescriptor,
    output: &QueryOutput,
    limits: AiGraphqlQueryCapabilityLimits,
) -> Result<Value, AiError> {
    let root = schema.operation_root_field(operation.kind, &operation.field_name)?;
    let inject_root_bound = root_bound_argument(schema, root, output)?;
    let argument_descriptions = operation
        .arguments
        .iter()
        .map(|argument| {
            (
                argument.graphql_name.as_str(),
                argument.description.as_str(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let changed_argument = generated_changed_argument(root, operation);
    let mut arguments = input_object_schema(
        schema,
        catalog,
        root.arguments
            .iter()
            .filter(|(name, _)| changed_argument != Some(name.as_str())),
        &argument_descriptions,
        limits,
        0,
        &mut Vec::new(),
        inject_root_bound,
    )?;
    // SDL alone cannot establish that host authorization permits using a field
    // as a predicate, since the decision may depend on a principal or row.
    if !operation.has_authorization_policy
        && operation
            .generated_entity_name
            .as_ref()
            .is_some_and(|entity| schema.unguarded_changed_entities.contains(entity))
        && limits.maximum_input_depth >= 3
        && let (Some(name), Some(metadata)) = (changed_argument, &root.changed_where)
    {
        let entity = semantic_entity(
            catalog,
            operation.generated_entity_name.as_deref().ok_or_else(|| {
                configuration_error("generated Changed entity metadata is missing")
            })?,
        )?;
        if let Some(mut projected) =
            metadata.schema(limits, schema.changed_where_target_maximum_items, |name| {
                entity.fields.iter().any(|field| {
                    field.field_name == name
                        && !field.has_field_policy
                        && selectable_exportable_scalar(field)
                })
            })
        {
            insert_description(
                &mut projected,
                Some("Restrict delivery to events matching all predicates."),
            )?;
            note_input_type_name("ChangedWhereInput", &projected);
            arguments["properties"][name] = projected;
        }
    }
    Ok(arguments)
}

fn build_plan_schema(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    operation: &GraphqlSemanticOperationDescriptor,
    output: &QueryOutput,
    limits: AiGraphqlQueryCapabilityLimits,
) -> Result<Value, AiError> {
    let arguments = root_plan_argument_schema(schema, catalog, operation, output, limits)?;
    let mut properties = Map::from_iter([("arguments".to_owned(), arguments)]);
    let mut required = vec![Value::String("arguments".to_owned())];
    match output {
        QueryOutput::Entity { entity, .. } => {
            let selection = selection_schema(schema, catalog, entity, limits, 0, &mut Vec::new())?;
            let selection = selection
                .as_object()
                .ok_or_else(|| configuration_error("selection schema is not an object"))?
                .clone();
            for (name, value) in selection {
                if name == "required" {
                    required.extend(value.as_array().cloned().unwrap_or_default());
                } else if name == "properties" {
                    properties.extend(value.as_object().cloned().unwrap_or_default());
                }
            }
            if output.requires_root_bound() {
                properties.insert(
                    "maximumItems".to_owned(),
                    bounded_integer_schema(1, limits.maximum_result_records.into()),
                );
                required.push(Value::String("maximumItems".to_owned()));
            }
        }
        QueryOutput::Aggregate { .. } => {
            properties.insert(
                "maximumItems".to_owned(),
                bounded_integer_schema(1, limits.maximum_result_records.into()),
            );
            required.push(Value::String("maximumItems".to_owned()));
        }
        QueryOutput::Scalar {
            maximum_items: Some(maximum),
            ..
        } => {
            properties.insert(
                "fields".to_owned(),
                json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            );
            properties.insert(
                "relationships".to_owned(),
                json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            );
            properties.insert(
                "maximumItems".to_owned(),
                bounded_integer_schema(1, i64::from(*maximum)),
            );
            required.push(Value::String("fields".to_owned()));
            required.push(Value::String("relationships".to_owned()));
            required.push(Value::String("maximumItems".to_owned()));
        }
        QueryOutput::Scalar {
            maximum_items: None,
            ..
        } => {
            properties.insert(
                "fields".to_owned(),
                json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            );
            properties.insert(
                "relationships".to_owned(),
                json!({ "type": "object", "properties": {}, "additionalProperties": false }),
            );
            required.push(Value::String("fields".to_owned()));
            required.push(Value::String("relationships".to_owned()));
        }
    }
    finish_json_schema(json!({
        "$schema": JSON_SCHEMA_2020_12,
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    }))
}

#[derive(Clone)]
struct CompactRelationshipSchema {
    path: String,
    arguments: Option<Value>,
    maximum_items: Option<u32>,
}

fn build_compact_plan_schema(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    operation: &GraphqlSemanticOperationDescriptor,
    output: &QueryOutput,
    limits: AiGraphqlQueryCapabilityLimits,
    options: &AiGraphqlQueryCapabilityOptions,
) -> Result<Value, AiError> {
    let arguments = root_plan_argument_schema(schema, catalog, operation, output, limits)?;
    let mut selection_paths = Vec::new();
    let mut relationship_schemas = Vec::new();
    if let QueryOutput::Entity { entity, .. } = output {
        collect_compact_selection_paths(
            schema,
            catalog,
            entity,
            limits,
            0,
            &mut vec![entity.clone()],
            "",
            options.maximum_relationship_argument_depth(),
            &mut selection_paths,
            &mut relationship_schemas,
        )?;
        if selection_paths.is_empty() {
            return Err(configuration_error(
                "query entity has no compact exportable selections",
            ));
        }
    }
    let mut relationship_arguments = Map::new();
    let mut relationship_limits = Map::new();
    for relationship in relationship_schemas {
        if let Some(arguments) = relationship.arguments {
            relationship_arguments.insert(relationship.path.clone(), arguments);
        }
        if let Some(maximum) = relationship.maximum_items {
            relationship_limits.insert(
                relationship.path,
                bounded_integer_schema(
                    1,
                    i64::from(
                        maximum
                            .min(limits.maximum_list_items)
                            .min(limits.maximum_result_records),
                    ),
                ),
            );
        }
    }
    let mut properties = Map::from_iter([("arguments".to_owned(), arguments)]);
    let mut required = vec![Value::String("arguments".to_owned())];
    if matches!(output, QueryOutput::Entity { .. }) {
        properties.insert(
            "selections".to_owned(),
            json!({
                "type": "array",
                "description": "Explicit public scalar selection paths. No select-all behavior.",
                "items": { "type": "string", "enum": selection_paths },
                "minItems": 1,
                "maxItems": i64::from(limits.maximum_selected_fields),
                "uniqueItems": true,
            }),
        );
        properties.insert(
            "relationshipArguments".to_owned(),
            json!({
                "type": "object",
                "description": "Typed arguments for selected relationship paths only.",
                "properties": relationship_arguments,
                "required": [],
                "additionalProperties": false,
            }),
        );
        properties.insert(
            "relationshipMaximumItems".to_owned(),
            json!({
                "type": "object",
                "description": "Positive collection bounds for selected pageable relationship paths.",
                "properties": relationship_limits,
                "required": [],
                "additionalProperties": false,
            }),
        );
        required.extend([
            Value::String("selections".to_owned()),
            Value::String("relationshipArguments".to_owned()),
            Value::String("relationshipMaximumItems".to_owned()),
        ]);
    }
    match output {
        QueryOutput::Entity { .. } if output.requires_root_bound() => {
            properties.insert(
                "maximumItems".to_owned(),
                bounded_integer_schema(1, i64::from(limits.maximum_result_records)),
            );
            required.push(Value::String("maximumItems".to_owned()));
        }
        QueryOutput::Aggregate { .. } => {
            properties.insert(
                "maximumItems".to_owned(),
                bounded_integer_schema(1, i64::from(limits.maximum_result_records)),
            );
            required.push(Value::String("maximumItems".to_owned()));
        }
        QueryOutput::Scalar {
            maximum_items: Some(maximum),
            ..
        } => {
            properties.insert(
                "maximumItems".to_owned(),
                bounded_integer_schema(1, i64::from(*maximum)),
            );
            required.push(Value::String("maximumItems".to_owned()));
        }
        QueryOutput::Entity { .. } | QueryOutput::Scalar { .. } => {}
    }
    finish_json_schema(json!({
        "$schema": JSON_SCHEMA_2020_12,
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    }))
}

#[allow(clippy::too_many_arguments)]
fn collect_compact_selection_paths(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    entity_name: &str,
    limits: AiGraphqlQueryCapabilityLimits,
    depth: u8,
    ancestry: &mut Vec<String>,
    prefix: &str,
    maximum_relationship_argument_depth: u8,
    selections: &mut Vec<Value>,
    relationships: &mut Vec<CompactRelationshipSchema>,
) -> Result<(), AiError> {
    let entity = semantic_entity(catalog, entity_name)?;
    for field in entity.fields.iter().filter(|field| {
        schema.field_visible(entity_name, field) && selectable_exportable_scalar(field)
    }) {
        schema.object_field(entity_name, &field.field_name)?;
        let path = join_selection_path(prefix, &field.field_name);
        selections.push(Value::String(path));
    }
    for field in entity.fields.iter() {
        let Some(relationship) =
            selectable_relationship(schema, catalog, entity_name, field, limits, depth, ancestry)?
        else {
            continue;
        };
        let actual = schema.object_field(entity_name, &field.field_name)?;
        let collection = collection_execution(relationship)?;
        validate_collection_sdl(schema, &actual.arguments, collection)?;
        validate_collection_limits(collection, limits)?;
        let descriptions = relationship
            .arguments
            .iter()
            .map(|argument| {
                (
                    argument.graphql_name.as_str(),
                    argument.description.as_str(),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let argument_schema = if depth < maximum_relationship_argument_depth {
            let mut argument_schema = input_object_schema(
                schema,
                catalog,
                &actual.arguments,
                &descriptions,
                limits,
                0,
                &mut Vec::new(),
                collection.is_some_and(GraphqlSemanticCollectionBound::model_may_select_maximum),
            )?;
            insert_description(&mut argument_schema, Some(&field.description))?;
            Some(argument_schema)
        } else {
            None
        };
        let path = join_selection_path(prefix, &field.field_name);
        let maximum_items = match collection {
            Some(GraphqlSemanticCollectionBound::Pageable { .. }) => {
                Some(semantic_list_bound(&field.type_ref)?)
            }
            Some(GraphqlSemanticCollectionBound::ServerFixed { .. }) | None => None,
        };
        relationships.push(CompactRelationshipSchema {
            path: path.clone(),
            arguments: argument_schema,
            maximum_items,
        });
        ancestry.push(relationship.target.clone());
        collect_compact_selection_paths(
            schema,
            catalog,
            &relationship.target,
            limits,
            depth + 1,
            ancestry,
            &path,
            maximum_relationship_argument_depth,
            selections,
            relationships,
        )?;
        ancestry.pop();
    }
    Ok(())
}

fn join_selection_path(prefix: &str, field: &str) -> String {
    if prefix.is_empty() {
        field.to_owned()
    } else {
        format!("{prefix}.{field}")
    }
}

fn subscription_plan_schema(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    operation: &GraphqlSemanticOperationDescriptor,
    output: &QueryOutput,
    limits: AiGraphqlQueryCapabilityLimits,
    maximum_duration_seconds: u32,
    maximum_events: u32,
) -> Result<(Value, BTreeMap<String, PlanSchema>), AiError> {
    let mut plan = build_plan_schema(schema, catalog, operation, output, limits)?;
    let mut condition_values = BTreeMap::new();
    let object = plan
        .as_object_mut()
        .ok_or_else(|| configuration_error("subscription plan schema is not an object"))?;
    let properties = object
        .get_mut("properties")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| configuration_error("subscription plan properties are missing"))?;
    properties.remove("maximumItems");
    properties.insert(
        "timeoutSeconds".to_owned(),
        bounded_integer_schema(1, i64::from(maximum_duration_seconds)),
    );
    properties.insert(
        "maximumEvents".to_owned(),
        bounded_integer_schema(1, i64::from(maximum_events)),
    );
    let observation = operation
        .subscription_observation
        .as_ref()
        .ok_or_else(|| configuration_error("subscription observation semantics are missing"))?;
    if !observation.condition_fields.is_empty() {
        let QueryOutput::Entity { entity, .. } = output else {
            return Err(configuration_error(
                "conditional subscription result is not an entity",
            ));
        };
        let entity = semantic_entity(catalog, entity)?;
        let mut alternatives = Vec::new();
        for condition in &observation.condition_fields {
            let semantic_field = entity
                .fields
                .iter()
                .find(|field| field.field_name == condition.field_name)
                .ok_or_else(|| configuration_error("condition field semantics are missing"))?;
            if !selectable_exportable_scalar(semantic_field) {
                return Err(configuration_error(
                    "condition field is not an exportable scalar",
                ));
            }
            let actual = schema.object_field(&entity.entity_name, &condition.field_name)?;
            if !actual.arguments.is_empty() || list_item_type(&actual.ty).is_some() {
                return Err(configuration_error(
                    "condition field is not a scalar event field",
                ));
            }
            let value_schema = input_type_schema(
                schema,
                catalog,
                &actual.ty,
                None,
                limits,
                0,
                &mut Vec::new(),
            )?;
            alternatives.push(json!({
                "type": "object",
                "properties": {
                    "field": { "const": condition.field_name },
                    "operator": { "enum": condition.operators },
                    "value": value_schema,
                },
                "required": ["field", "operator", "value"],
                "additionalProperties": false,
            }));
            // Use the same standalone schema the condition check used to
            // build per call. The cache is keyed only by admitted fields.
            condition_values.insert(condition.field_name.clone(), PlanSchema::new(value_schema));
        }
        properties.insert("condition".to_owned(), json!({ "oneOf": alternatives }));
    }
    let required = object
        .get_mut("required")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| configuration_error("subscription plan requirements are missing"))?;
    required.retain(|value| value.as_str() != Some("maximumItems"));
    required.push(Value::String("timeoutSeconds".to_owned()));
    required.push(Value::String("maximumEvents".to_owned()));
    Ok((plan, condition_values))
}

fn compact_subscription_plan_schema(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    operation: &GraphqlSemanticOperationDescriptor,
    output: &QueryOutput,
    limits: AiGraphqlQueryCapabilityLimits,
    maximum_duration_seconds: u32,
    maximum_events: u32,
) -> Result<Value, AiError> {
    let mut plan = build_compact_plan_schema(
        schema,
        catalog,
        operation,
        output,
        limits,
        &AiGraphqlQueryCapabilityOptions::default(),
    )?;
    let object = plan
        .as_object_mut()
        .ok_or_else(|| configuration_error("compact subscription schema is not an object"))?;
    let properties = object
        .get_mut("properties")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| configuration_error("compact subscription properties are missing"))?;
    properties.remove("maximumItems");
    properties.insert(
        "timeoutSeconds".to_owned(),
        bounded_integer_schema(1, i64::from(maximum_duration_seconds)),
    );
    properties.insert(
        "maximumEvents".to_owned(),
        bounded_integer_schema(1, i64::from(maximum_events)),
    );
    let observation = operation
        .subscription_observation
        .as_ref()
        .ok_or_else(|| configuration_error("subscription observation semantics are missing"))?;
    if !observation.condition_fields.is_empty() {
        let QueryOutput::Entity { entity, .. } = output else {
            return Err(configuration_error(
                "conditional subscription result is not an entity",
            ));
        };
        let entity = semantic_entity(catalog, entity)?;
        let mut alternatives = Vec::new();
        for condition in &observation.condition_fields {
            let semantic_field = entity
                .fields
                .iter()
                .find(|field| field.field_name == condition.field_name)
                .ok_or_else(|| configuration_error("condition field semantics are missing"))?;
            if !selectable_exportable_scalar(semantic_field) {
                return Err(configuration_error(
                    "condition field is not an exportable scalar",
                ));
            }
            let actual = schema.object_field(&entity.entity_name, &condition.field_name)?;
            let value_schema = input_type_schema(
                schema,
                catalog,
                &actual.ty,
                None,
                limits,
                0,
                &mut Vec::new(),
            )?;
            alternatives.push(json!({
                "type": "object",
                "properties": {
                    "field": { "const": condition.field_name },
                    "operator": { "enum": condition.operators },
                    "value": value_schema,
                },
                "required": ["field", "operator", "value"],
                "additionalProperties": false,
            }));
        }
        properties.insert("condition".to_owned(), json!({ "oneOf": alternatives }));
    }
    let required = object
        .get_mut("required")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| configuration_error("compact subscription requirements are missing"))?;
    required.retain(|value| value.as_str() != Some("maximumItems"));
    required.push(Value::String("timeoutSeconds".to_owned()));
    required.push(Value::String("maximumEvents".to_owned()));
    Ok(plan)
}

fn validate_subscription_condition(
    capability: &AiGraphqlSubscriptionCapability,
    plan: &AiGraphqlSubscriptionPlan,
) -> Result<(), AiError> {
    let Some(condition) = &plan.condition else {
        return Ok(());
    };
    if plan.fields.get(&condition.field) != Some(&true) {
        return Err(input_error("subscription condition field must be selected"));
    }
    let observation = capability
        .base
        .operation
        .subscription_observation
        .as_ref()
        .ok_or_else(|| configuration_error("subscription observation semantics are missing"))?;
    let declared = observation
        .condition_fields
        .iter()
        .find(|field| field.field_name == condition.field)
        .ok_or_else(|| input_error("subscription condition field is not admitted"))?;
    if !declared.operators.contains(&condition.operator) {
        return Err(input_error(
            "subscription condition operator is not admitted",
        ));
    }
    let validator = capability
        .condition_values
        .get(&condition.field)
        .ok_or_else(|| configuration_error("condition value schema is missing"))?
        .validator("condition value schema is invalid")?;
    if !validator.is_valid(&condition.value) {
        return Err(input_error(
            "subscription condition value has the wrong type",
        ));
    }
    Ok(())
}

// Provider selections may omit a structurally closed relationship without
// changing its GraphQL resolver or semantic catalogue. Malformed metadata is
// still validated before any capability is admitted.
fn selectable_relationship<'a>(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    entity: &str,
    field: &'a GraphqlSemanticFieldMetadata,
    limits: AiGraphqlQueryCapabilityLimits,
    depth: u8,
    ancestry: &[String],
) -> Result<Option<&'a GraphqlSemanticRelationshipDescriptor>, AiError> {
    let Some(relationship) = &field.relationship else {
        return Ok(None);
    };
    if depth + 1 >= limits.maximum_depth
        || !schema.field_visible(entity, field)
        || !field.selectable
        || field.export != GraphqlSemanticExport::Exportable
        || field.classification == GraphqlSemanticClassification::Secret
        || ancestry.contains(&relationship.target)
        || !entity_has_provider_selections(
            schema,
            catalog,
            &relationship.target,
            limits,
            depth + 1,
            ancestry,
        )?
    {
        return Ok(None);
    }
    Ok(Some(relationship))
}

fn entity_has_provider_selections(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    entity_name: &str,
    limits: AiGraphqlQueryCapabilityLimits,
    depth: u8,
    ancestry: &[String],
) -> Result<bool, AiError> {
    let mut visited = ancestry.iter().cloned().collect::<BTreeSet<_>>();
    let mut pending = VecDeque::from([(entity_name.to_owned(), depth)]);
    while let Some((name, depth)) = pending.pop_front() {
        if !visited.insert(name.clone()) {
            continue;
        }
        let entity = semantic_entity(catalog, &name)?;
        if entity.default_classification == GraphqlSemanticClassification::Secret {
            continue;
        }
        if entity
            .fields
            .iter()
            .any(|field| schema.field_visible(&name, field) && selectable_exportable_scalar(field))
        {
            return Ok(true);
        }
        if depth + 1 >= limits.maximum_depth {
            continue;
        }
        for field in entity.fields.iter().filter(|field| {
            schema.field_visible(&name, field)
                && field.selectable
                && field.export == GraphqlSemanticExport::Exportable
                && field.classification != GraphqlSemanticClassification::Secret
        }) {
            if let Some(relation) = &field.relationship {
                pending.push_back((relation.target.clone(), depth + 1));
            }
        }
    }
    Ok(false)
}

fn selection_schema(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    entity_name: &str,
    limits: AiGraphqlQueryCapabilityLimits,
    depth: u8,
    ancestry: &mut Vec<String>,
) -> Result<Value, AiError> {
    if ancestry.iter().any(|name| name == entity_name) {
        return Err(configuration_error(
            "semantic relationship graph contains an unbounded cycle",
        ));
    }
    ancestry.push(entity_name.to_owned());
    let entity = semantic_entity(catalog, entity_name)?;
    let scalar_fields = entity
        .fields
        .iter()
        .filter(|field| {
            schema.field_visible(entity_name, field) && selectable_exportable_scalar(field)
        })
        .map(|field| {
            (
                field.field_name.clone(),
                json!({ "type": "boolean", "description": field.description }),
            )
        })
        .collect::<Map<_, _>>();
    let mut relationship_properties = Map::new();
    for field in entity.fields.iter() {
        let Some(relationship) =
            selectable_relationship(schema, catalog, entity_name, field, limits, depth, ancestry)?
        else {
            continue;
        };
        let actual = schema.object_field(entity_name, &field.field_name)?;
        schema.check_transient_arguments(entity_name, &field.field_name, actual)?;
        let argument_descriptions = relationship
            .arguments
            .iter()
            .map(|argument| {
                (
                    argument.graphql_name.as_str(),
                    argument.description.as_str(),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let collection = collection_execution(relationship)?;
        validate_collection_sdl(schema, &actual.arguments, collection)?;
        validate_collection_limits(collection, limits)?;
        let arguments = input_object_schema(
            schema,
            catalog,
            &actual.arguments,
            &argument_descriptions,
            limits,
            0,
            &mut Vec::new(),
            collection.is_some_and(GraphqlSemanticCollectionBound::model_may_select_maximum),
        )?;
        let nested = selection_schema(
            schema,
            catalog,
            &relationship.target,
            limits,
            depth + 1,
            ancestry,
        )?;
        let nested_object = nested
            .as_object()
            .ok_or_else(|| configuration_error("nested selection schema is not an object"))?;
        let mut properties = Map::from_iter([("arguments".to_owned(), arguments)]);
        properties.extend(
            nested_object["properties"]
                .as_object()
                .cloned()
                .unwrap_or_default(),
        );
        let mut required = vec![Value::String("arguments".to_owned())];
        required.extend(
            nested_object["required"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
        );
        if collection.is_some_and(GraphqlSemanticCollectionBound::model_may_select_maximum) {
            let maximum = semantic_list_bound(&field.type_ref)?
                .min(limits.maximum_list_items)
                .min(limits.maximum_result_records);
            properties.insert(
                "maximumItems".to_owned(),
                bounded_integer_schema(1, maximum.into()),
            );
            required.push(Value::String("maximumItems".to_owned()));
        }
        relationship_properties.insert(
            field.field_name.clone(),
            json!({
                "type": "object",
                "description": field.description,
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            }),
        );
    }
    ancestry.pop();
    if scalar_fields.is_empty() && relationship_properties.is_empty() {
        return Err(configuration_error(
            "query entity has no exportable selections",
        ));
    }
    let fields = json!({
        "type": "object",
        "description": format!("Selected public fields from {entity_name}."),
        "properties": scalar_fields,
        "required": [],
        "additionalProperties": false,
    });
    Ok(json!({
        "properties": {
            "fields": fields,
            "relationships": {
                "type": "object",
                "properties": relationship_properties,
                "additionalProperties": false,
            }
        },
        "required": ["fields", "relationships"]
    }))
}

#[allow(clippy::too_many_arguments)]
fn input_object_schema<'a>(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    fields: impl IntoIterator<Item = (&'a String, &'a SchemaInput)>,
    descriptions: &BTreeMap<&str, &str>,
    limits: AiGraphqlQueryCapabilityLimits,
    depth: u8,
    ancestry: &mut Vec<String>,
    exclude_server_bound: bool,
) -> Result<Value, AiError> {
    let mut properties = Map::new();
    let mut required = Vec::new();
    for (name, field) in fields {
        if exclude_server_bound && is_page_argument(name, &field.ty, schema) {
            continue;
        }
        // Generated entity filters contain recursive `And`/`Or`/`Not`
        // connectives. Provider schemas are deliberately finite and do not
        // use recursive JSON Schema, so expose the complete flat typed filter
        // surface while omitting only a self-recursive generated connective.
        // Handwritten recursive inputs retain the existing fail-closed path.
        if is_generated_filter_self_reference(schema, catalog, &field.ty, ancestry)? {
            continue;
        }
        let description = descriptions
            .get(name.as_str())
            .copied()
            .or(field.description.as_deref());
        let value = input_type_schema(
            schema,
            catalog,
            &field.ty,
            description,
            limits,
            depth,
            ancestry,
        )?;
        properties.insert(name.clone(), value);
        if is_non_null(&field.ty) && !field.has_default {
            required.push(Value::String(name.clone()));
        }
    }
    Ok(json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    }))
}

fn is_generated_filter_self_reference(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    graphql_type: &str,
    ancestry: &[String],
) -> Result<bool, AiError> {
    let Some(current) = ancestry.last() else {
        return Ok(false);
    };
    let Ok(referenced) = named_type(graphql_type) else {
        return Ok(false);
    };
    if current != referenced {
        return Ok(false);
    }
    let binding = schema.custom_input_binding(catalog)?;
    Ok(
        canonical_generated_owners(schema, catalog, &binding, current)
            .iter()
            .any(|(_, kind)| *kind == SemanticInputKind::Where),
    )
}

fn input_type_schema(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    graphql_type: &str,
    description: Option<&str>,
    limits: AiGraphqlQueryCapabilityLimits,
    depth: u8,
    ancestry: &mut Vec<String>,
) -> Result<Value, AiError> {
    if depth > limits.maximum_input_depth {
        return Err(configuration_error("query input nesting is too deep"));
    }
    if let Some(item) = list_item_type(graphql_type) {
        let mut value = json!({
            "type": "array",
            "items": input_type_schema(
                schema,
                catalog,
                item,
                None,
                limits,
                depth + 1,
                ancestry,
            )?,
            "maxItems": limits.maximum_list_items,
        });
        insert_description(&mut value, description)?;
        return Ok(nullable_schema(value, !is_non_null(graphql_type)));
    }
    let named = named_type(graphql_type)?;
    let mut value = match schema.types.get(named) {
        Some(SchemaType::Enum(values)) => {
            let values = restricted_enum_values(schema, catalog, named, values)?;
            if values.is_empty() {
                return Err(configuration_error(
                    "query enum has no exportable semantic values",
                ));
            }
            let value = json!({ "type": "string", "enum": values });
            note_input_type_name(named, &value);
            value
        }
        Some(SchemaType::InputObject(fields)) => {
            if ancestry.iter().any(|name| name == named) {
                return Err(configuration_error(
                    "recursive query inputs are unsupported",
                ));
            }
            ancestry.push(named.to_owned());
            let restricted = restrict_input_fields(schema, catalog, named, fields)?;
            let value = input_object_schema(
                schema,
                catalog,
                &restricted,
                &BTreeMap::new(),
                limits,
                depth + 1,
                ancestry,
                false,
            )?;
            ancestry.pop();
            note_input_type_name(named, &value);
            value
        }
        Some(SchemaType::Object(_)) | Some(SchemaType::Unsupported) => {
            return Err(configuration_error(
                "query argument type is not a closed input",
            ));
        }
        Some(SchemaType::Scalar) | None => {
            if canonical_json_input(schema, catalog, named, ancestry)? {
                bounded_json_schema(depth, limits)
            } else {
                scalar_input_schema(named, limits)
            }
        }
    };
    insert_description(&mut value, description)?;
    Ok(nullable_schema(value, !is_non_null(graphql_type)))
}

thread_local! {
    /// GraphQL input-type names of the schemas emitted on this thread while
    /// [`record_input_type_names`] runs. Schema generation is synchronous,
    /// so the recorder never spans an await or another capability.
    static INPUT_TYPE_NAMES: std::cell::RefCell<Option<BTreeMap<String, String>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// Number of compact plan schemas regenerated on this thread to recover
    /// input-type names, for tests that prove the names are recovered once
    /// per capability.
    static REGENERATED_TYPE_NAMES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Runs one schema generation and returns the GraphQL input-type name of
/// every enum and input-object schema it emitted, keyed for
/// [`AiSharedTypePlanSchema::compile`]. Nested calls are not supported.
fn record_input_type_names<T>(generate: impl FnOnce() -> T) -> (T, BTreeMap<String, String>) {
    #[cfg(test)]
    REGENERATED_TYPE_NAMES.with(|count| count.set(count.get() + 1));
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            INPUT_TYPE_NAMES.with(|names| names.borrow_mut().take());
        }
    }
    INPUT_TYPE_NAMES.with(|names| *names.borrow_mut() = Some(BTreeMap::new()));
    let reset = Reset;
    let generated = generate();
    let names = INPUT_TYPE_NAMES
        .with(|names| names.borrow_mut().take())
        .unwrap_or_default();
    drop(reset);
    (generated, names)
}

fn note_input_type_name(name: &str, schema: &Value) {
    INPUT_TYPE_NAMES.with(|names| {
        if let Some(names) = names.borrow_mut().as_mut() {
            // Two types with one shape keep the first name seen.
            names
                .entry(AiSharedTypePlanSchema::type_name_key(schema))
                .or_insert_with(|| name.to_owned());
        }
    });
}

fn restrict_input_fields(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    input_name: &str,
    fields: &BTreeMap<String, SchemaInput>,
) -> Result<BTreeMap<String, SchemaInput>, AiError> {
    // A generated type belongs to its exact entity, not the longest entity
    // name that happens to prefix it (e.g. Subscription vs SubscriptionWhere).
    let binding = schema.custom_input_binding(catalog)?;
    // A generated-kind name is generated only when it has that kind's
    // canonical member shape and that entity's generated operations or
    // relationships actually reach it. Canonical shape drift is rejected
    // during host binding; other identities remain handwritten.
    let generated = canonical_generated_owners(schema, catalog, &binding, input_name);
    let (entity, kind) = match generated.as_slice() {
        [(entity, kind)] => (*entity, *kind),
        [] => {
            // Generated search and subscription-filter inputs keep their fixed
            // members; the filter's unsupported placeholder is never offered.
            match generated_service_helper(schema, &binding, input_name) {
                Some(GeneratedServiceHelper::Search) => return Ok(fields.clone()),
                Some(GeneratedServiceHelper::SubscriptionFilter) => {
                    return Ok(fields
                        .iter()
                        .filter(|(name, _)| semantic_name_key(name) == "actions")
                        .map(|(name, field)| (name.clone(), field.clone()))
                        .collect());
                }
                None => {}
            }
            if !binding.is_shared_input(input_name) {
                // Every other input is handwritten wherever it is reached. It
                // carries no canonical field coordinates, so its disclosure is
                // explicit and never inferred from its name.
                return restrict_custom_input_fields(&binding, input_name, fields);
            }
            // A lexical prefix is not ownership: PageInput and StringFilterInput
            // may be shared by entities named Page and StringFilter. A shared
            // helper that a custom root also uses as an entity input has
            // conflicting provenance and is refused rather than exempted.
            if input_name
                .char_indices()
                .map(|(index, _)| &input_name[..index])
                .chain(std::iter::once(input_name))
                .any(|prefix| {
                    find_semantic_entity(catalog, prefix).is_some()
                        && semantic_input_owner(schema, catalog, prefix, input_name)
                })
            {
                return Err(configuration_error(
                    "query input semantic ownership is ambiguous",
                ));
            }
            return Ok(fields.clone());
        }
        _ => {
            return Err(configuration_error(
                "query input semantic ownership is ambiguous",
            ));
        }
    };
    if matches!(kind, SemanticInputKind::RuntimeOrder) {
        validate_runtime_order_input(schema, entity, fields)?;
    }
    Ok(fields
        .iter()
        .filter(|(name, _)| {
            if entity
                .generated_input_members
                .iter()
                .any(|member| member.input_type == input_name && member.field_name == **name)
            {
                return false;
            }
            if matches!(kind, SemanticInputKind::AggregateMetric) {
                // Generated aggregate inputs contain operators and field enums,
                // not entity fields. The enum is independently restricted below.
                return name.eq_ignore_ascii_case("field") || name.eq_ignore_ascii_case("operator");
            }
            if matches!(kind, SemanticInputKind::RuntimeOrder) {
                return matches!(name.as_str(), "field" | "direction" | "nulls");
            }
            if matches!(kind, SemanticInputKind::LinkChange) {
                // The canonical shape admits only key lists of the target.
                return true;
            }
            if matches!(kind, SemanticInputKind::Links) {
                // Link changes follow the relation's own disclosure.
                return entity.fields.iter().any(|field| {
                    schema.field_visible(&entity.entity_name, field)
                        && field.field_name == name.as_str()
                        && field.relationship.is_some()
                        && field.export == GraphqlSemanticExport::Exportable
                        && field.classification != GraphqlSemanticClassification::Secret
                });
            }
            entity.fields.iter().any(|field| {
                // Exact canonical names win over lexical similarity. In
                // particular, private Customer says nothing about CustomerId.
                // Unknown relation-derived names are absent rather than being
                // admitted by an equality-only deny-list.
                schema.field_visible(&entity.entity_name, field)
                    && field.field_name == name.as_str()
                    && field.relationship.is_none()
                    && field.export == GraphqlSemanticExport::Exportable
                    && field.classification != GraphqlSemanticClassification::Secret
                    && match kind {
                        SemanticInputKind::Where => !field.filter_operators.is_empty(),
                        SemanticInputKind::OrderBy => field.sortable,
                        // The finished generated keyset input is the declared
                        // allow-list: primary keys are present even when ordinary
                        // scalar metadata does not mark them sortable.
                        SemanticInputKind::KeysetOrderBy => true,
                        SemanticInputKind::Fields => true,
                        SemanticInputKind::AggregateMetric
                        | SemanticInputKind::RuntimeOrder
                        | SemanticInputKind::Links
                        | SemanticInputKind::LinkChange => false,
                    }
            })
        })
        .map(|(name, field)| (name.clone(), field.clone()))
        .collect())
}

/// Shape drift is a host configuration error, never a model plan error.
fn generated_shape_error(input: &str, member: &str) -> AiError {
    configuration_error(format!(
        "generated input {input}.{member} differs from its canonical contract"
    ))
}

fn first_contract_mismatch(
    fields: &BTreeMap<String, SchemaInput>,
    expected: &BTreeMap<String, String>,
) -> Option<String> {
    fields
        .iter()
        .find(|(name, field)| field.has_default || expected.get(*name) != Some(&field.ty))
        .map(|(name, _)| name.clone())
        .or_else(|| {
            expected
                .keys()
                .find(|name| !fields.contains_key(*name))
                .cloned()
        })
}

fn generated_member_mismatch(
    schema: &FinishedSchema,
    entity: &graphql_orm_operation_catalog::GraphqlEntitySemanticMetadata,
    kind: SemanticInputKind,
    input: &str,
    fields: &BTreeMap<String, SchemaInput>,
) -> Option<String> {
    if generated_shape_matches(schema, entity, kind, input, fields) {
        return None;
    }
    if let Some(member) = entity
        .generated_input_members
        .iter()
        .filter(|member| member.input_type == input)
        .find(|member| {
            fields.get(&member.field_name).is_none_or(|field| {
                field.has_default || field.ty != render_type_ref(&member.type_ref)
            })
        })
    {
        return Some(member.field_name.clone());
    }
    if kind == SemanticInputKind::AggregateMetric {
        let names = [
            ["operator", "field"],
            ["Operator", "Field"],
            ["OPERATOR", "FIELD"],
        ]
        .into_iter()
        .max_by_key(|names| {
            names
                .iter()
                .filter(|name| fields.contains_key(**name))
                .count()
        })
        .unwrap();
        let expected = BTreeMap::from([
            (names[0].into(), "GraphqlAggregateInputOperator!".into()),
            (
                names[1].into(),
                format!("{}AggregateField", entity.entity_name),
            ),
        ]);
        return first_contract_mismatch(fields, &expected).or_else(|| {
            Some(
                if !exact_enum(
                    schema,
                    "GraphqlAggregateInputOperator",
                    &["COUNT", "MIN", "MAX", "SUM"],
                ) {
                    names[0].into()
                } else {
                    names[1].into()
                },
            )
        });
    }
    if kind == SemanticInputKind::LinkChange {
        let target = link_change_relation(entity, input)
            .map(|relation| relation.target.as_str())
            .unwrap_or("");
        let expected = ["set", "add", "remove"]
            .into_iter()
            .map(|name| (name.into(), format!("[{target}KeyInput!]")))
            .collect();
        return first_contract_mismatch(fields, &expected);
    }
    let mut public_entity = entity.clone();
    public_entity.generated_input_members.clear();
    for (name, field) in fields {
        if entity
            .generated_input_members
            .iter()
            .any(|member| member.input_type == input && member.field_name == *name)
        {
            continue;
        }
        let single = BTreeMap::from([(name.clone(), field.clone())]);
        if !generated_shape_matches(schema, &public_entity, kind, input, &single) {
            return Some(name.clone());
        }
    }
    // Mixed logical casing is a whole-object mismatch.
    Some(
        fields
            .keys()
            .next()
            .cloned()
            .unwrap_or_else(|| "<members>".into()),
    )
}

fn validate_generated_input_shapes(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    binding: &CustomInputBinding,
) -> Result<(), AiError> {
    for (input, ty) in &schema.types {
        let SchemaType::InputObject(fields) = ty else {
            continue;
        };
        for (entity, kind) in binding.candidate_owners(catalog, input) {
            if kind == SemanticInputKind::RuntimeOrder {
                validate_runtime_order_input(schema, entity, fields)?;
            } else if let Some(member) =
                generated_member_mismatch(schema, entity, kind, input, fields)
            {
                return Err(generated_shape_error(input, &member));
            }
        }
        if !binding.reached_inputs.contains(input) {
            continue;
        }
        let candidates: Vec<Vec<(&str, String)>> = match input.as_str() {
            "SearchInput" | "RuntimeSearchInput" => {
                let mode = if input == "SearchInput" {
                    "SearchMode"
                } else {
                    "RuntimeSearchMode"
                };
                [
                    ["query", "mode", "minScore"],
                    ["Query", "Mode", "MinScore"],
                    ["query", "mode", "min_score"],
                    ["QUERY", "MODE", "MIN_SCORE"],
                    ["query", "mode", "minscore"],
                    ["QUERY", "MODE", "MINSCORE"],
                ]
                .into_iter()
                .map(|names| {
                    vec![
                        (names[0], "String!".into()),
                        (names[1], mode.into()),
                        (names[2], "Float".into()),
                    ]
                })
                .collect()
            }
            "SubscriptionFilterInput" => [
                ["actions", "dummy"],
                ["Actions", "Dummy"],
                ["ACTIONS", "DUMMY"],
            ]
            .into_iter()
            .map(|names| {
                vec![
                    (names[0], "[ChangeAction!]".into()),
                    (names[1], "Boolean".into()),
                ]
            })
            .collect(),
            "PageInput" => [
                ["limit", "offset"],
                ["Limit", "Offset"],
                ["LIMIT", "OFFSET"],
            ]
            .into_iter()
            .map(|names| names.into_iter().map(|name| (name, "Int".into())).collect())
            .collect(),
            _ => Vec::new(),
        };
        if candidates.is_empty() {
            continue;
        }
        let expected = candidates
            .into_iter()
            .max_by_key(|members| {
                members
                    .iter()
                    .filter(|(name, _)| fields.contains_key(*name))
                    .count()
            })
            .unwrap()
            .into_iter()
            .map(|(name, ty)| (name.to_owned(), ty))
            .collect();
        if let Some(member) = first_contract_mismatch(fields, &expected) {
            return Err(generated_shape_error(input, &member));
        }
        if matches!(input.as_str(), "SearchInput" | "RuntimeSearchInput") {
            if generated_service_helper_shape(schema, input, fields).is_none() {
                let mode = fields
                    .keys()
                    .find(|name| name.eq_ignore_ascii_case("mode"))
                    .unwrap();
                return Err(generated_shape_error(input, mode));
            }
        } else if input == "SubscriptionFilterInput"
            && !exact_enum(schema, "ChangeAction", &["CREATED", "UPDATED", "DELETED"])
        {
            let actions = fields
                .keys()
                .find(|name| name.eq_ignore_ascii_case("actions"))
                .unwrap();
            return Err(generated_shape_error(input, actions));
        }
    }
    Ok(())
}

/// Finds generated ownership from exact identity, generated reach and member
/// types. Runtime-order candidates retain their explicit validation error path:
/// their complete contract is checked before any members are admitted. Other
/// noncanonical inputs have no generated owner.
fn canonical_generated_owners<'a>(
    schema: &FinishedSchema,
    catalog: &'a GraphqlSemanticCatalog,
    binding: &CustomInputBinding,
    input_name: &str,
) -> Vec<(
    &'a graphql_orm_operation_catalog::GraphqlEntitySemanticMetadata,
    SemanticInputKind,
)> {
    let empty = BTreeMap::new();
    let fields = match schema.types.get(input_name) {
        Some(SchemaType::InputObject(fields)) => fields,
        _ => &empty,
    };
    binding
        .candidate_owners(catalog, input_name)
        .filter(|(entity, kind)| generated_shape_matches(schema, entity, *kind, input_name, fields))
        .collect()
}

/// Returns the relation whose runtime link-change input has this exact name:
/// `{Entity}{Relation}LinkChangeInput`, with the relation's first letter
/// upper-cased as the runtime schema module writes it.
fn link_change_relation<'a>(
    entity: &'a graphql_orm_operation_catalog::GraphqlEntitySemanticMetadata,
    input_name: &str,
) -> Option<&'a GraphqlSemanticRelationshipDescriptor> {
    if !input_name.ends_with("LinkChangeInput") {
        return None;
    }
    entity.fields.iter().find_map(|field| {
        let relationship = field.relationship.as_ref()?;
        if relationship.cardinality != GraphqlSemanticRelationshipCardinality::Many {
            return None;
        }
        let mut characters = field.field_name.chars();
        let relation = characters
            .next()
            .map(|first| first.to_uppercase().chain(characters).collect::<String>())?;
        (input_name == format!("{}{relation}LinkChangeInput", entity.entity_name))
            .then_some(relationship)
    })
}

/// The fixed-shape inputs the ORM generates for search and change
/// subscriptions, shared by every entity's generated roots.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GeneratedServiceHelper {
    /// `SearchInput` and the runtime module's `RuntimeSearchInput`.
    Search,
    /// `SubscriptionFilterInput` of generated change subscriptions.
    SubscriptionFilter,
}

/// Recognises a generated search or subscription-filter input by its exact
/// generated member shape. Member names follow the configured field case, so
/// they are compared by normalised spelling.
fn generated_service_helper_shape(
    schema: &FinishedSchema,
    input_name: &str,
    fields: &BTreeMap<String, SchemaInput>,
) -> Option<GeneratedServiceHelper> {
    let canonical_names: &[&[&str]] = match input_name {
        "SearchInput" | "RuntimeSearchInput" => &[
            &["query", "mode", "minScore"],
            &["Query", "Mode", "MinScore"],
            &["query", "mode", "min_score"],
            &["QUERY", "MODE", "MIN_SCORE"],
            &["query", "mode", "minscore"],
            &["QUERY", "MODE", "MINSCORE"],
        ],
        "SubscriptionFilterInput" => &[
            &["actions", "dummy"],
            &["Actions", "Dummy"],
            &["ACTIONS", "DUMMY"],
        ],
        _ => return None,
    };
    if !canonical_names.iter().any(|names| {
        fields.len() == names.len() && names.iter().all(|name| fields.contains_key(*name))
    }) {
        return None;
    }
    let mut members = BTreeMap::new();
    for (name, field) in fields {
        if field.has_default {
            return None;
        }
        if members.insert(semantic_name_key(name), field).is_some() {
            return None;
        }
    }
    let keys = members.keys().map(String::as_str).collect::<BTreeSet<_>>();
    if keys == BTreeSet::from(["query", "mode", "minscore"]) {
        let query = members["query"];
        let mode = members["mode"];
        let minimum = members["minscore"];
        let expected_mode = match input_name {
            "SearchInput" => "SearchMode",
            "RuntimeSearchInput" => "RuntimeSearchMode",
            _ => return None,
        };
        let modes_are_canonical = mode.ty == expected_mode
            && exact_enum(schema, expected_mode, &["PLAIN", "PHRASE", "WEB", "PREFIX"]);
        return (query.ty == "String!"
            && modes_are_canonical
            && !is_non_null(&mode.ty)
            && minimum.ty == "Float")
            .then_some(GeneratedServiceHelper::Search);
    }
    if keys == BTreeSet::from(["actions", "dummy"]) {
        let actions = members["actions"];
        return (input_name == "SubscriptionFilterInput"
            && actions.ty == "[ChangeAction!]"
            && exact_enum(schema, "ChangeAction", &["CREATED", "UPDATED", "DELETED"])
            && members["dummy"].ty == "Boolean")
            .then_some(GeneratedServiceHelper::SubscriptionFilter);
    }
    None
}

/// Returns the generated service helper an input is, when it has the exact
/// generated shape and a generated root or relationship reaches it.
fn generated_service_helper(
    schema: &FinishedSchema,
    binding: &CustomInputBinding,
    input_name: &str,
) -> Option<GeneratedServiceHelper> {
    let Some(SchemaType::InputObject(fields)) = schema.types.get(input_name) else {
        return None;
    };
    generated_service_helper_shape(schema, input_name, fields)
        .filter(|_| binding.reached_inputs.contains(input_name))
}

/// Checks an enum's identity and complete value set.
fn exact_enum(schema: &FinishedSchema, name: &str, expected: &[&str]) -> bool {
    matches!(schema.types.get(name), Some(SchemaType::Enum(values))
        if values.len() == expected.len()
            && expected.iter().all(|value| values.iter().any(|actual| actual == value)))
}

/// Runtime projectors replace scalar outputs with flat host objects; the
/// semantic catalogue omits these outputs while the ORM keeps their stored
/// scalar inputs. These members establish shape only, never disclosure.
fn opaque_runtime_projection(
    schema: &FinishedSchema,
    entity: &graphql_orm_operation_catalog::GraphqlEntitySemanticMetadata,
    name: &str,
) -> bool {
    if entity.fields.iter().any(|field| field.field_name == name) {
        return false;
    }
    let Some(SchemaType::Object(fields)) = schema.types.get(&entity.entity_name) else {
        return false;
    };
    let Some(field) = fields.get(name) else {
        return false;
    };
    if !field.arguments.is_empty() || list_item_type(&field.ty).is_some() {
        return false;
    }
    let Ok(object) = named_type(&field.ty) else {
        return false;
    };
    matches!(schema.types.get(object), Some(SchemaType::Object(fields))
        if (1..=32).contains(&fields.len()) && fields.values().all(|field|
            field.arguments.is_empty() && runtime_scalar_type(schema, &field.ty)))
}

/// Scalar identities emitted by `graphql/runtime/scalar.rs`, including their
/// finished SDL kind. Projected inputs remain scalar, never host enums.
fn runtime_scalar_type(schema: &FinishedSchema, ty: &str) -> bool {
    if list_item_type(ty).is_some() {
        return false;
    }
    let Ok(name) = named_type(ty) else {
        return false;
    };
    matches!(
        name,
        "Boolean"
            | "RuntimeInt64"
            | "Float"
            | "String"
            | "RuntimeUuid"
            | "RuntimeJson"
            | "RuntimeBytes"
            | "RuntimeDateTime"
            | "Decimal"
    ) && match schema.types.get(name) {
        Some(SchemaType::Scalar) => true,
        None => matches!(name, "Boolean" | "Float" | "String"),
        _ => false,
    }
}

/// Checks a generated kind's member types. Runtime ordering uses its explicit
/// validation error path before admission instead of the handwritten fallback.
fn generated_shape_matches(
    schema: &FinishedSchema,
    entity: &graphql_orm_operation_catalog::GraphqlEntitySemanticMetadata,
    kind: SemanticInputKind,
    input_name: &str,
    fields: &BTreeMap<String, SchemaInput>,
) -> bool {
    // The producer's undisclosed members establish shape, never disclosure.
    let hidden = entity
        .generated_input_members
        .iter()
        .filter(|member| member.input_type == input_name)
        .collect::<Vec<_>>();
    if hidden.iter().any(|member| {
        fields
            .get(&member.field_name)
            .is_none_or(|field| field.has_default || field.ty != render_type_ref(&member.type_ref))
    }) {
        return false;
    }
    // The runtime emits stored scalar keys without live subscriptions and
    // derived key scalars with live subscriptions. Select one complete mode.
    // A UUID key member is `UUID` in both identity modes. An integer member
    // is `RuntimeInt64` by default and `Int` under legacy int identities,
    // which the module's `RecordVersion` scalar (`RuntimeInt64!` or `Int!`)
    // identifies.
    let record_version = entity
        .fields
        .iter()
        .find(|field| field.field_name == "RecordVersion")
        .map(|field| render_type_ref(&field.type_ref));
    let legacy_int_keys = record_version.as_deref() == Some("Int!");
    let live_key_contract = input_name == format!("{}KeyInput", entity.entity_name)
        && entity.record_version.as_ref().is_some_and(|version| {
            version.mode == graphql_orm_operation_catalog::GraphqlRecordVersionMode::Managed
        })
        && entity
            .fields
            .iter()
            .any(|field| field.field_name == "NodeId" && render_type_ref(&field.type_ref) == "ID!")
        && matches!(record_version.as_deref(), Some("Int!" | "RuntimeInt64!"))
        && fields.iter().any(|(name, field)| {
            entity.fields.iter().any(|semantic| {
                semantic.field_name == *name
                    && match (
                        render_type_ref(&semantic.type_ref).as_str(),
                        field.ty.as_str(),
                    ) {
                        ("RuntimeInt64!", "Int!") => legacy_int_keys,
                        ("RuntimeUuid!", "UUID!") => true,
                        _ => false,
                    }
            }) || hidden.iter().any(|member| {
                member.field_name == *name
                    && match render_type_ref(&member.type_ref).as_str() {
                        "Int!" => legacy_int_keys,
                        "UUID!" => true,
                        _ => false,
                    }
            })
        });
    let public_fields = fields
        .iter()
        .filter(|(name, _)| !hidden.iter().any(|member| member.field_name == **name))
        .map(|(name, field)| (name.clone(), field.clone()))
        .collect::<BTreeMap<_, _>>();
    let fields = &public_fields;
    let entity_field = |name: &str| {
        entity
            .fields
            .iter()
            .find(|field| field.field_name == name && field.relationship.is_none())
    };
    match kind {
        SemanticInputKind::AggregateMetric => {
            let member = |expected: &str| {
                let mut matches = fields
                    .iter()
                    .filter(|(name, _)| name.eq_ignore_ascii_case(expected));
                let first = matches.next();
                first.filter(|_| matches.next().is_none())
            };
            // `operator` is the closed aggregate-operator enum and `field` is
            // the entity's restricted aggregate-field enum, never a free-form
            // scalar.
            let operator_is_canonical = member("operator").is_some_and(|(_, field)| {
                field.ty == "GraphqlAggregateInputOperator!"
                    && exact_enum(
                        schema,
                        "GraphqlAggregateInputOperator",
                        &["COUNT", "MIN", "MAX", "SUM"],
                    )
            });
            let aggregate_field = format!("{}AggregateField", entity.entity_name);
            let expected_fields = entity
                .fields
                .iter()
                .filter(|field| field.relationship.is_none())
                .map(|field| field.field_name.as_str())
                .collect::<Vec<_>>();
            let field_is_canonical = member("field").is_some_and(|(_, field)| {
                field.ty == aggregate_field
                    && exact_enum(schema, &aggregate_field, &expected_fields)
            });
            fields.len() == 2
                && [
                    ["operator", "field"],
                    ["Operator", "Field"],
                    ["OPERATOR", "FIELD"],
                ]
                .iter()
                .any(|names| names.iter().all(|name| fields.contains_key(*name)))
                && fields.values().all(|field| !field.has_default)
                && operator_is_canonical
                && field_is_canonical
        }
        // The runtime order input is validated against its exact shape where
        // it is restricted.
        SemanticInputKind::RuntimeOrder => true,
        // One optional member per relation, typed as that relation's exact
        // link-change input.
        SemanticInputKind::Links => fields.iter().all(|(name, field)| {
            let Some(semantic) = entity.fields.iter().find(|semantic| {
                semantic.field_name == *name
                    && semantic.relationship.as_ref().is_some_and(|relation| {
                        relation.cardinality == GraphqlSemanticRelationshipCardinality::Many
                    })
            }) else {
                return false;
            };
            let mut characters = semantic.field_name.chars();
            let relation = characters
                .next()
                .map(|first| first.to_uppercase().chain(characters).collect::<String>())
                .unwrap_or_default();
            !field.has_default
                && field.ty == format!("{}{relation}LinkChangeInput", entity.entity_name)
        }),
        // `set`, `add` and `remove`, each a list of the target's key input.
        SemanticInputKind::LinkChange => {
            if fields.is_empty()
                && hidden.len() == 3
                && ["set", "add", "remove"].iter().all(|name| {
                    hidden.iter().any(|member| {
                        member.field_name == *name
                            && !member.required
                            && render_type_ref(&member.type_ref).starts_with('[')
                            && render_type_ref(&member.type_ref).ends_with("KeyInput!]")
                    })
                })
            {
                return true;
            }
            link_change_relation(entity, input_name).is_some_and(|relationship| {
                fields.len() == 3
                    && fields.iter().all(|(name, field)| {
                        matches!(name.as_str(), "set" | "add" | "remove")
                            && field.ty == format!("[{}KeyInput!]", relationship.target)
                            && !field.has_default
                    })
            })
        }
        SemanticInputKind::Where => {
            // Logical controls share one configured field case. Exact entity
            // aliases and opaque projected field names retain their own contracts.
            let logical_names = fields
                .keys()
                .filter(|name| {
                    matches!(
                        name.as_str(),
                        "and" | "And" | "AND" | "or" | "Or" | "OR" | "not" | "Not" | "NOT"
                    ) && !entity.fields.iter().any(|field| field.field_name == **name)
                        && !opaque_runtime_projection(schema, entity, name)
                })
                .map(String::as_str)
                .collect::<Vec<_>>();
            let logical_case_matches = [
                ["and", "or", "not"],
                ["And", "Or", "Not"],
                ["AND", "OR", "NOT"],
            ]
            .iter()
            .any(|names| logical_names.iter().all(|name| names.contains(name)));
            logical_case_matches
                && fields.iter().all(|(name, field)| {
                    if field.has_default {
                        return false;
                    }
                    if let Some(semantic) = entity
                        .fields
                        .iter()
                        .find(|semantic| semantic.field_name == *name)
                    {
                        return match &semantic.relationship {
                            Some(relation) => match relation.cardinality {
                                GraphqlSemanticRelationshipCardinality::Many => {
                                    field.ty == format!("[{}WhereInput!]", relation.target)
                                        || field.ty == format!("{}ToManyFilter", relation.target)
                                }
                                GraphqlSemanticRelationshipCardinality::One => {
                                    field.ty == format!("{}ToOneFilter", relation.target)
                                }
                            },
                            None => semantic
                                .filter_input
                                .as_ref()
                                .is_some_and(|input| render_type_ref(&input.type_ref) == field.ty),
                        };
                    }
                    match name.as_str() {
                        "and" | "And" | "AND" | "or" | "Or" | "OR" => {
                            field.ty == format!("[{input_name}!]")
                        }
                        "not" | "Not" | "NOT" => field.ty == input_name,
                        _ => false,
                    }
                })
        }
        SemanticInputKind::OrderBy | SemanticInputKind::KeysetOrderBy => {
            exact_enum(schema, "OrderDirection", &["ASC", "DESC"])
                && fields.iter().all(|(name, field)| {
                    // Producer-listed relation-count aliases were removed as
                    // undisclosed members before checking public scalar fields.
                    entity_field(name).is_some()
                        && field.ty == "OrderDirection"
                        && !field.has_default
                })
        }
        SemanticInputKind::Fields => fields.iter().all(|(name, field)| {
            entity_field(name).is_some_and(|semantic| {
                let mut generated = render_type_ref(&semantic.type_ref);
                // Runtime live composite keys use the derived key scalars,
                // while ordinary stored values keep RuntimeInt64/RuntimeUuid.
                // NodeId and RecordVersion are the live module's fixed outputs.
                if live_key_contract {
                    let alias = match generated.as_str() {
                        "RuntimeInt64!" if legacy_int_keys => Some("Int"),
                        "RuntimeUuid!" => Some("UUID"),
                        _ => None,
                    };
                    if let Some(alias) = alias {
                        let scalar = matches!(schema.types.get(alias), Some(SchemaType::Scalar))
                            || (alias == "Int" && !schema.types.contains_key(alias));
                        if !scalar || !runtime_scalar_type(schema, &generated) {
                            return false;
                        }
                        generated = format!("{alias}!");
                    }
                }
                let expected = if input_name == format!("Update{}Input", entity.entity_name) {
                    generated.strip_suffix('!').unwrap_or(&generated)
                } else {
                    &generated
                };
                // Runtime defaults can make a non-null output's create
                // member optional; nested list references retain their type.
                (field.ty == expected
                    || (input_name == format!("Create{}Input", entity.entity_name)
                        && field.ty == generated.strip_suffix('!').unwrap_or(&generated)))
                    && !field.has_default
            })
        }),
    }
}

/// Applies the generated aggregate metric rules to one supplied metric value,
/// wherever the canonical metric input is used: the selected field must be an
/// exact exportable field of the owning entity that supports the operator,
/// and only a row count may omit the field.
fn validate_aggregate_metric_value(
    schema: &FinishedSchema,
    entity: &graphql_orm_operation_catalog::GraphqlEntitySemanticMetadata,
    metric: &Map<String, Value>,
) -> Result<(), AiError> {
    let operator = aggregate_object_value(metric, "operator")?
        .as_str()
        .ok_or_else(|| input_error("aggregate metric operator is invalid"))?;
    let (operator, _) = aggregate_operator(operator)?;
    match aggregate_object_value_optional(metric, "field")?.filter(|value| !value.is_null()) {
        Some(value) => {
            let selected = value
                .as_str()
                .ok_or_else(|| input_error("aggregate metric field is invalid"))?;
            let field = aggregate_semantic_field(entity, selected)?;
            ensure_aggregate_field_exportable(schema, &entity.entity_name, field)?;
            if !field.aggregate_operators.contains(&operator) {
                return Err(input_error("aggregate metric operator is unavailable"));
            }
        }
        None if operator == GraphqlAggregateOperator::Count => {}
        None => {
            return Err(input_error(
                "aggregate metric field is required for this operator",
            ));
        }
    }
    Ok(())
}

/// Returns whether an input object is handwritten: neither a generated entity
/// or service input nor a proved filter, operand or page helper.
fn handwritten_input(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    binding: &CustomInputBinding,
    input_name: &str,
) -> bool {
    canonical_generated_owners(schema, catalog, binding, input_name).is_empty()
        && generated_service_helper(schema, binding, input_name).is_none()
        && !binding.is_shared_input(input_name)
}

/// Restricts a handwritten input object to its explicitly declared fields.
///
/// Handwritten inputs have no canonical field coordinates, so ownership is
/// never inferred from the type name. Undeclared optional fields are neither
/// described nor accepted; an undeclared required field fails compilation.
fn restrict_custom_input_fields(
    binding: &CustomInputBinding,
    input_name: &str,
    fields: &BTreeMap<String, SchemaInput>,
) -> Result<BTreeMap<String, SchemaInput>, AiError> {
    let declared = binding.declared.get(input_name);
    let mut restricted = BTreeMap::new();
    for (name, field) in fields {
        if declared.is_some_and(|declared| declared.contains(name)) {
            restricted.insert(name.clone(), field.clone());
        } else if is_non_null(&field.ty) && !field.has_default {
            return Err(configuration_error(format!(
                "required custom input field {input_name}.{name} has no declared disclosure"
            )));
        }
    }
    Ok(restricted)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SemanticInputKind {
    /// Runtime link changes of one written record, one member per relation.
    Links,
    /// One relation's runtime link change (`set`, `add`, `remove`).
    LinkChange,
    Where,
    OrderBy,
    KeysetOrderBy,
    RuntimeOrder,
    Fields,
    AggregateMetric,
}

fn generated_input_kind(input_name: &str, entity_name: &str) -> Option<SemanticInputKind> {
    if input_name == format!("{entity_name}WhereInput") {
        Some(SemanticInputKind::Where)
    } else if input_name == format!("{entity_name}OrderByInput") {
        Some(SemanticInputKind::OrderBy)
    } else if input_name == format!("{entity_name}KeysetOrderByInput") {
        Some(SemanticInputKind::KeysetOrderBy)
    } else if input_name == format!("{entity_name}OrderInput") {
        Some(SemanticInputKind::RuntimeOrder)
    } else if input_name == format!("{entity_name}AggregateMetricInput") {
        Some(SemanticInputKind::AggregateMetric)
    } else if input_name == format!("{entity_name}LinksInput") {
        Some(SemanticInputKind::Links)
    } else if input_name == format!("{entity_name}KeyInput")
        || input_name == format!("Create{entity_name}Input")
        || input_name == format!("Update{entity_name}Input")
    {
        Some(SemanticInputKind::Fields)
    } else {
        None
    }
}

fn semantic_input_owner(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    entity_name: &str,
    input_name: &str,
) -> bool {
    catalog.operations.iter().any(|operation| {
        (operation.generated_entity_name.as_deref() == Some(entity_name)
            || named_type(&render_type_ref(&operation.result_type)).ok() == Some(entity_name))
            && operation
                .arguments
                .iter()
                .any(|argument| argument_reaches_owned_input(schema, catalog, argument, input_name))
    }) || catalog.entities.iter().any(|entity| {
        entity.fields.iter().any(|field| {
            field.relationship.as_ref().is_some_and(|relationship| {
                relationship.target == entity_name
                    && relationship.arguments.iter().any(|argument| {
                        argument_reaches_owned_input(schema, catalog, argument, input_name)
                    })
            })
        })
    })
}

fn argument_reaches_owned_input(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    argument: &graphql_orm_operation_catalog::GraphqlSemanticArgumentDescriptor,
    input_name: &str,
) -> bool {
    let ty = render_type_ref(&argument.type_ref);
    // Only the direct pagination role is shared. A helper nested inside a
    // custom argument retains that argument's entity ownership, including
    // when the outer argument itself happens to be named page.
    if list_item_type(&ty).is_none()
        && named_type(&ty).ok() == Some(input_name)
        && is_page_argument(&argument.graphql_name, &ty, schema)
    {
        return false;
    }
    input_type_reaches(schema, catalog, &ty, input_name)
}

fn input_type_reaches(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    graphql_type: &str,
    input_name: &str,
) -> bool {
    let operator_roles = schema.filter_roles(catalog).ok();
    reachable_input_types(schema, catalog, operator_roles.as_deref(), graphql_type)
        .contains(input_name)
}

/// Walks the complete input graph for provenance and explicit declarations.
fn all_reachable_inputs(schema: &FinishedSchema, ty: &str) -> BTreeSet<String> {
    let mut pending = vec![ty.to_owned()];
    let mut visited = BTreeSet::new();
    while let Some(ty) = pending.pop() {
        let Ok(name) = named_type(&ty) else {
            continue;
        };
        if !visited.insert(name.to_owned()) {
            continue;
        }
        if let Some(SchemaType::InputObject(fields)) = schema.types.get(name) {
            pending.extend(fields.values().map(|field| field.ty.clone()));
        }
    }
    visited
}

fn reachable_input_types(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    operator_roles: Option<&BTreeSet<String>>,
    graphql_type: &str,
) -> BTreeSet<String> {
    // Explore the finite finished input-type graph, not recursive values.
    // Sorted work/visited sets make this deterministic and cycle-safe without
    // weakening the ordinary value-schema recursion and depth checks.
    let mut pending = BTreeSet::from([graphql_type.to_owned()]);
    let mut visited = BTreeSet::new();
    while let Some(ty) = pending.pop_first() {
        let Ok(name) = named_type(&ty) else {
            continue;
        };
        if !visited.insert(name.to_owned()) {
            continue;
        }
        if let Some(SchemaType::InputObject(fields)) = schema.types.get(name) {
            let where_entity = name
                .strip_suffix("WhereInput")
                .and_then(|name| find_semantic_entity(catalog, name))
                .filter(|entity| {
                    generated_shape_matches(schema, entity, SemanticInputKind::Where, name, fields)
                });
            for (field_name, field) in fields {
                if let Some(entity) = where_entity {
                    // Match the generated Where field admission contract. Hidden,
                    // unknown and non-filterable fields are not traversable input
                    // paths; an admitted scalar's exact typed filter reference is
                    // an operator boundary, not a nested entity-record input.
                    let Some(semantic) = entity.fields.iter().find(|field| {
                        field.field_name.as_str() == field_name.as_str()
                            && field.relationship.is_none()
                            && field.export == GraphqlSemanticExport::Exportable
                            && field.classification != GraphqlSemanticClassification::Secret
                            && !field.filter_operators.is_empty()
                    }) else {
                        continue;
                    };
                    if semantic.filter_input.as_ref().is_some_and(|input| {
                        render_type_ref(&input.type_ref) == field.ty
                            && operator_roles.as_ref().is_some_and(|roles| {
                                named_type(&field.ty).is_ok_and(|name| roles.contains(name))
                            })
                    }) {
                        continue;
                    }
                }
                pending.insert(field.ty.clone());
            }
        }
    }
    visited
}

#[cfg(test)]
thread_local! {
    static FILTER_ROLE_VALIDATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static SUBSCRIPTION_PLAN_PREVALIDATIONS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    static SUBSCRIPTION_SCHEMA_VALIDATIONS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    static COMPACT_SUBSCRIPTION_SCHEMA_VALIDATIONS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

fn validate_filter_roles(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
) -> Result<BTreeSet<String>, AiError> {
    #[cfg(test)]
    FILTER_ROLE_VALIDATIONS.with(|count| count.set(count.get() + 1));
    let mut roles = BTreeMap::new();
    for entity in &catalog.entities {
        for field in &entity.fields {
            if field.filter_operators.is_empty() {
                continue;
            }
            let input = field.filter_input.as_ref().ok_or_else(|| {
                configuration_error("query filter lacks a canonical input contract")
            })?;
            input
                .validate()
                .map_err(|_| configuration_error("query canonical filter contract is invalid"))?;
            let meanings = input
                .operators
                .iter()
                .map(|op| op.operator)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            if meanings != field.filter_operators {
                return Err(configuration_error(
                    "query filter meanings differ from canonical capabilities",
                ));
            }
            let Some(SchemaType::InputObject(where_fields)) = schema
                .types
                .get(&format!("{}WhereInput", entity.entity_name))
            else {
                continue;
            };
            if field.relationship.is_some()
                || field.export != GraphqlSemanticExport::Exportable
                || field.classification == GraphqlSemanticClassification::Secret
            {
                continue;
            }
            let property = where_fields.get(&field.field_name).ok_or_else(|| {
                generated_shape_error(
                    &format!("{}WhereInput", entity.entity_name),
                    &field.field_name,
                )
            })?;
            if property.ty != render_type_ref(&input.type_ref) || property.has_default {
                return Err(configuration_error(format!(
                    "generated input {}WhereInput.{} differs from its canonical contract",
                    entity.entity_name, field.field_name
                )));
            }
            let helper = named_type(&property.ty)?;
            let Some(SchemaType::InputObject(fields)) = schema.types.get(helper) else {
                return Err(configuration_error(
                    "query canonical filter helper is not an input object",
                ));
            };
            if fields.len() != input.operators.len()
                || input.operators.iter().any(|op| {
                    fields.get(&op.graphql_name).is_none_or(|field| {
                        field.has_default || field.ty != render_type_ref(&op.operand_type)
                    })
                })
            {
                return Err(configuration_error(format!(
                    "generated input {helper}.{} differs from its canonical contract",
                    fields
                        .keys()
                        .find(|name| input.operators.iter().all(|op| op.graphql_name != **name))
                        .cloned()
                        .or_else(|| input
                            .operators
                            .iter()
                            .find(|op| fields
                                .get(&op.graphql_name)
                                .is_none_or(|field| field.has_default
                                    || field.ty != render_type_ref(&op.operand_type)))
                            .map(|op| op.graphql_name.clone()))
                        .unwrap_or_else(|| "<members>".into())
                )));
            }
            for op in &input.operators {
                validate_filter_operand_type(schema, &op.operand_type, &input.input_objects)
                    .map_err(|_| generated_shape_error(helper, &op.graphql_name))?;
            }
            let identity = json!({"value": input.value_type, "operators": input.operators});
            if roles
                .insert(helper.to_owned(), identity.clone())
                .is_some_and(|old| old != identity)
            {
                return Err(configuration_error(
                    "query filter helper roles are ambiguous",
                ));
            }
            for object in &input.input_objects {
                let Some(SchemaType::InputObject(fields)) = schema.types.get(&object.graphql_name)
                else {
                    return Err(configuration_error(
                        "query filter operand object is missing",
                    ));
                };
                if fields.len() != object.fields.len()
                    || object.fields.iter().any(|field| {
                        fields.get(&field.graphql_name).is_none_or(|actual| {
                            actual.has_default || actual.ty != render_type_ref(&field.type_ref)
                        })
                    })
                {
                    return Err(configuration_error(format!(
                        "generated input {}.{} differs from its canonical contract",
                        object.graphql_name,
                        fields
                            .keys()
                            .find(|name| object
                                .fields
                                .iter()
                                .all(|field| field.graphql_name != **name))
                            .cloned()
                            .or_else(|| object
                                .fields
                                .iter()
                                .find(|field| fields
                                    .get(&field.graphql_name)
                                    .is_none_or(|actual| actual.has_default
                                        || actual.ty != render_type_ref(&field.type_ref)))
                                .map(|field| field.graphql_name.clone()))
                            .unwrap_or_else(|| "<members>".into())
                    )));
                }
                for field in &object.fields {
                    validate_filter_operand_type(schema, &field.type_ref, &input.input_objects)
                        .map_err(|_| {
                            generated_shape_error(&object.graphql_name, &field.graphql_name)
                        })?;
                }
                let identity = json!({"fields": object.fields.iter()
                    .map(|field| (&field.graphql_name, &field.type_ref)).collect::<Vec<_>>()});
                if roles
                    .insert(object.graphql_name.clone(), identity.clone())
                    .is_some_and(|old| old != identity)
                {
                    return Err(configuration_error(
                        "query filter operand roles are ambiguous",
                    ));
                }
            }
        }
    }
    Ok(roles.into_keys().collect())
}

fn validate_filter_operand_type(
    schema: &FinishedSchema,
    ty: &graphql_orm_operation_catalog::GraphqlSemanticTypeRef,
    objects: &[graphql_orm_operation_catalog::GraphqlSemanticFilterOperandObject],
) -> Result<(), AiError> {
    use graphql_orm_operation_catalog::{GraphqlSemanticTypeKind, GraphqlSemanticTypeRef};
    match ty {
        GraphqlSemanticTypeRef::List { item, .. } => {
            validate_filter_operand_type(schema, item, objects)
        }
        GraphqlSemanticTypeRef::Named { name, kind, .. } => {
            let valid = match (kind, schema.types.get(name)) {
                (GraphqlSemanticTypeKind::Scalar, Some(SchemaType::Scalar)) => true,
                (GraphqlSemanticTypeKind::Scalar, None) => {
                    matches!(name.as_str(), "String" | "Int" | "Float" | "Boolean" | "ID")
                }
                (GraphqlSemanticTypeKind::Enum, Some(SchemaType::Enum(_))) => true,
                (GraphqlSemanticTypeKind::Object, Some(SchemaType::InputObject(_))) => {
                    objects.iter().any(|object| object.graphql_name == *name)
                }
                _ => false,
            };
            if valid {
                Ok(())
            } else {
                Err(configuration_error(
                    "query filter operand type differs from canonical kind",
                ))
            }
        }
    }
}

fn shared_page_input(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    binding: &CustomInputBinding,
) -> bool {
    if !binding.reached_inputs.contains("PageInput")
        || !matches!(schema.types.get("PageInput"), Some(SchemaType::InputObject(fields))
            if fields.len() == 2
                && [["limit", "offset"], ["Limit", "Offset"], ["LIMIT", "OFFSET"]]
                    .iter()
                    .any(|names| names.iter().all(|name| fields.contains_key(*name)))
                && fields.values().all(|field| field.ty == "Int" && !field.has_default))
    {
        return false;
    }
    let page_argument =
        |argument: &graphql_orm_operation_catalog::GraphqlSemanticArgumentDescriptor| {
            let ty = render_type_ref(&argument.type_ref);
            named_type(&ty).ok() == Some("PageInput")
                && is_page_argument(&argument.graphql_name, &ty, schema)
        };
    catalog
        .operations
        .iter()
        .any(|operation| operation.arguments.iter().any(page_argument))
        || catalog.entities.iter().any(|entity| {
            entity.fields.iter().any(|field| {
                field
                    .relationship
                    .as_ref()
                    .is_some_and(|relationship| relationship.arguments.iter().any(page_argument))
            })
        })
}

fn validate_runtime_order_input(
    schema: &FinishedSchema,
    entity: &graphql_orm_operation_catalog::GraphqlEntitySemanticMetadata,
    fields: &BTreeMap<String, SchemaInput>,
) -> Result<(), AiError> {
    let entity_name = &entity.entity_name;
    let input = format!("{entity_name}OrderInput");
    if fields.len() != 3 {
        let member = fields
            .keys()
            .find(|name| !["field", "direction", "nulls"].contains(&name.as_str()))
            .map(String::as_str)
            .or_else(|| {
                ["field", "direction", "nulls"]
                    .into_iter()
                    .find(|name| !fields.contains_key(*name))
            })
            .unwrap_or("field");
        return Err(generated_shape_error(&input, member));
    }
    for (name, ty) in [
        ("field", format!("{entity_name}OrderField!")),
        ("direction", "RuntimeOrderDirection".to_owned()),
        ("nulls", "RuntimeNullPlacement".to_owned()),
    ] {
        if fields
            .get(name)
            .is_none_or(|field| field.ty != ty || field.has_default)
        {
            return Err(generated_shape_error(&input, name));
        }
    }
    for (name, expected) in [
        ("RuntimeOrderDirection", ["ASC", "DESC"]),
        ("RuntimeNullPlacement", ["FIRST", "LAST"]),
    ] {
        if !matches!(schema.types.get(name), Some(SchemaType::Enum(values))
            if values.len() == expected.len()
                && expected.iter().all(|value| values.iter().any(|actual| actual.as_str() == *value)))
        {
            return Err(generated_shape_error(
                &input,
                if name == "RuntimeOrderDirection" {
                    "direction"
                } else {
                    "nulls"
                },
            ));
        }
    }
    let expected_fields = entity
        .fields
        .iter()
        .filter(|field| field.relationship.is_none() && field.sortable)
        .map(|field| field.field_name.as_str())
        .collect::<Vec<_>>();
    let Some(SchemaType::Enum(values)) = schema.types.get(&format!("{entity_name}OrderField"))
    else {
        return Err(generated_shape_error(&input, "field"));
    };
    // Projected outputs have no scalar metadata, but retain stored-scalar
    // ordering in the emitted SDL. They remain absent from restricted enums.
    if !expected_fields
        .iter()
        .all(|name| values.iter().any(|value| value.as_str() == *name))
        || !values.iter().all(|name| {
            expected_fields.contains(&name.as_str())
                || opaque_runtime_projection(schema, entity, name)
        })
    {
        return Err(generated_shape_error(&input, "field"));
    }
    Ok(())
}

fn restricted_enum_values(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    enum_name: &str,
    values: &[String],
) -> Result<Vec<String>, AiError> {
    let runtime_order = enum_name.strip_suffix("OrderField");
    let Some(entity) = runtime_order
        .or_else(|| enum_name.strip_suffix("AggregateField"))
        .and_then(|name| find_semantic_entity(catalog, name))
    else {
        return Ok(values.to_vec());
    };
    let runtime_order = runtime_order.is_some();
    if runtime_order {
        let Some(SchemaType::InputObject(fields)) = schema
            .types
            .get(&format!("{}OrderInput", entity.entity_name))
        else {
            return Err(configuration_error(
                "runtime order enum has no owning input",
            ));
        };
        validate_runtime_order_input(schema, entity, fields)?;
    }
    Ok(values
        .iter()
        .filter(|value| {
            entity.fields.iter().any(|field| {
                // Exact canonical names only, matching the semantic lookup.
                schema.field_visible(&entity.entity_name, field)
                    && field.field_name.as_str() == value.as_str()
                    && field.export == GraphqlSemanticExport::Exportable
                    && field.classification != GraphqlSemanticClassification::Secret
                    && field.relationship.is_none()
                    && if runtime_order {
                        field.sortable
                    } else {
                        field.groupable || !field.aggregate_operators.is_empty()
                    }
            })
        })
        .cloned()
        .collect())
}

fn semantic_name_key(value: &str) -> String {
    value
        .bytes()
        .filter(|byte| byte.is_ascii_alphanumeric())
        .map(|byte| byte.to_ascii_lowercase() as char)
        .collect()
}

struct CompileContext<'a> {
    capability: &'a AiGraphqlQueryCapability,
    variables: Map<String, Value>,
    variable_definitions: Vec<String>,
    variable_schemas: Map<String, Value>,
    selected_fields: usize,
    arguments: usize,
}

impl<'a> CompileContext<'a> {
    fn new(capability: &'a AiGraphqlQueryCapability) -> Self {
        Self {
            capability,
            variables: Map::new(),
            variable_definitions: Vec::new(),
            variable_schemas: Map::new(),
            selected_fields: 0,
            arguments: 0,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_arguments(
        &mut self,
        schema_fields: &BTreeMap<String, SchemaInput>,
        semantic_fields: &[graphql_orm_operation_catalog::GraphqlSemanticArgumentDescriptor],
        supplied: &Map<String, Value>,
        maximum_items: Option<u32>,
        expect_bound: bool,
        inject_bound: bool,
        server_keyset_page: Option<&str>,
        server_after: Option<Option<&str>>,
        changed_where: Option<(&str, &ChangedWhere)>,
    ) -> Result<Vec<String>, AiError> {
        if expect_bound != maximum_items.is_some() {
            return Err(input_error(
                "query collection bound is missing or unexpected",
            ));
        }
        if maximum_items.is_some_and(|maximum| {
            maximum == 0
                || maximum > self.capability.limits.maximum_list_items
                || maximum > self.capability.limits.maximum_result_records
        }) {
            return Err(input_error(
                "query collection bound exceeds deployment limits",
            ));
        }
        let semantic = semantic_fields
            .iter()
            .map(|field| (field.graphql_name.as_str(), field))
            .collect::<BTreeMap<_, _>>();
        for (name, value) in supplied {
            if let Some(field) = schema_fields.get(name) {
                prevalidate_input_json(
                    &self.capability.schema,
                    &self.capability.semantic_catalog,
                    &field.ty,
                    value,
                    self.capability.limits,
                    0,
                    &mut Vec::new(),
                )?;
            }
        }
        let mut values = supplied.clone();
        let injected_maximum = maximum_items.filter(|_| inject_bound);
        let server_keyset_page = server_keyset_page.filter(|_| injected_maximum.is_some());
        if server_keyset_page.is_some_and(|name| supplied.contains_key(name)) {
            return Err(input_error("keyset page argument is server-owned"));
        }
        if let Some(maximum) = injected_maximum {
            inject_page_limit(&self.capability.schema, schema_fields, &mut values, maximum)?;
        }
        // A continued keyset page also takes its server-held position.
        if server_after.is_some() && server_keyset_page.is_none() {
            return Err(configuration_error(
                "continuable page has no server-owned keyset page argument",
            ));
        }
        if let (Some(name), Some(Some(after))) = (server_keyset_page, server_after) {
            values
                .get_mut(name)
                .and_then(Value::as_object_mut)
                .ok_or_else(|| configuration_error("keyset page argument is missing"))?
                .insert("after".to_owned(), Value::String(after.to_owned()));
        }
        if values.keys().any(|name| !schema_fields.contains_key(name)) {
            return Err(input_error("query plan contains an unknown argument"));
        }
        let mut rendered = Vec::new();
        for (name, schema) in schema_fields {
            let Some(value) = values.remove(name) else {
                if is_non_null(&schema.ty) && !schema.has_default {
                    return Err(input_error("query plan omits a required argument"));
                }
                continue;
            };
            let description = semantic
                .get(name.as_str())
                .map(|field| field.description.as_str())
                .or(schema.description.as_deref());
            let changed_where = changed_where.filter(|(argument, _)| *argument == name);
            let projected = changed_where
                .map(|_| {
                    self.capability.argument_schema()["properties"]["arguments"]["properties"]
                        .get(name)
                        .ok_or_else(|| {
                            input_error("Changed Where is not offered for this operation")
                        })
                })
                .transpose()?;
            let compiled = self.capability.variable_schema(
                &schema.ty,
                description,
                match (server_keyset_page == Some(name.as_str()), server_after) {
                    (false, _) => ServerPageSchema::None,
                    (true, Some(Some(_))) => ServerPageSchema::LimitAfter,
                    (true, _) => ServerPageSchema::Limit,
                },
                projected,
            )?;
            if !compiled.validator.is_valid(&value) {
                return Err(input_error(
                    "query argument does not match its GraphQL type",
                ));
            }
            if let Some((_, metadata)) = changed_where {
                metadata.validate_operands(&value, self.capability.limits)?;
            }
            let variable = format!("v{}", self.variables.len());
            self.variables.insert(variable.clone(), value);
            self.variable_definitions
                .push(format!("${variable}: {}", schema.ty));
            self.variable_schemas
                .insert(variable.clone(), compiled.value.clone());
            rendered.push(format!("{name}: ${variable}"));
            self.arguments += 1;
        }
        Ok(rendered)
    }

    fn compile_entity_selection(
        &mut self,
        entity_name: &str,
        plan: EntityPlanRef<'_>,
        ancestry: &mut Vec<String>,
        depth: u8,
    ) -> Result<(String, AiDisclosureShape), PlanCompileError> {
        if depth >= self.capability.limits.maximum_depth {
            return Err(PlanCompileError::invalid_input(
                AiGraphqlQueryPlanFailureCode::RelationshipDepthExceeded,
                "query relationship depth exceeds its bound",
            ));
        }
        let entity = semantic_entity(&self.capability.semantic_catalog, entity_name)?;
        if plan.fields.values().any(|selected| !selected) {
            return Err(input_error("query selection flags must be true").into());
        }
        let supplied_fields = plan.fields.keys().collect::<BTreeSet<_>>();
        let mut rendered = Vec::new();
        let mut disclosure_fields = BTreeMap::new();
        for field in &entity.fields {
            if supplied_fields.contains(&field.field_name) {
                if !self.capability.field_visible(entity_name, field)
                    || !selectable_exportable_scalar(field)
                {
                    return Err(input_error("query selected a hidden or non-scalar field").into());
                }
                self.capability
                    .schema
                    .object_field(entity_name, &field.field_name)?;
                rendered.push(field.field_name.clone());
                disclosure_fields.insert(
                    field.field_name.clone(),
                    AiDisclosureShape::scalar(AiDisclosureRule::exportable(classification(
                        field.classification,
                    ))),
                );
                self.selected_fields += 1;
            }
        }
        if supplied_fields.iter().any(|name| {
            !entity
                .fields
                .iter()
                .any(|field| field.field_name == name.as_str())
        }) {
            return Err(input_error("query selected an unknown field").into());
        }
        for field in &entity.fields {
            let Some(relationship_plan) = plan.relationships.get(&field.field_name) else {
                continue;
            };
            let relationship = field.relationship.as_ref().ok_or_else(|| {
                input_error("query relationship selection targets a scalar field")
            })?;
            if !self.capability.field_visible(entity_name, field)
                || !field.selectable
                || field.export == GraphqlSemanticExport::NeverExport
                || field.classification == GraphqlSemanticClassification::Secret
                || ancestry.iter().any(|name| name == &relationship.target)
            {
                return Err(input_error("query relationship is hidden or cyclic").into());
            }
            let actual = self
                .capability
                .schema
                .object_field(entity_name, &field.field_name)?;
            let collection = collection_execution(relationship)?;
            if matches!(
                collection,
                Some(GraphqlSemanticCollectionBound::ServerFixed { .. })
            ) && relationship_plan.maximum_items.is_some()
            {
                return Err(
                    input_error("server-fixed collection bound is not model-selected").into(),
                );
            }
            let arguments = self.compile_arguments(
                &actual.arguments,
                &relationship.arguments,
                &relationship_plan.arguments,
                relationship_plan.maximum_items,
                collection.is_some_and(GraphqlSemanticCollectionBound::model_may_select_maximum),
                collection.is_some_and(GraphqlSemanticCollectionBound::model_may_select_maximum),
                None,
                None,
                None,
            )?;
            ancestry.push(relationship.target.clone());
            let nested_plan = EntityPlanRef {
                fields: &relationship_plan.fields,
                relationships: &relationship_plan.relationships,
            };
            let (nested, nested_disclosure) = self.compile_entity_selection(
                &relationship.target,
                nested_plan,
                ancestry,
                depth + 1,
            )?;
            ancestry.pop();
            let (_, route) = resolve_specific_entity_route(
                &self.capability.schema,
                &relationship.target,
                &actual.ty,
                self.capability.limits.maximum_depth,
            )?;
            let maximum = match collection {
                Some(GraphqlSemanticCollectionBound::ServerFixed { maximum_items }) => {
                    *maximum_items
                }
                Some(GraphqlSemanticCollectionBound::Pageable { .. }) => {
                    relationship_plan.maximum_items.unwrap_or(1)
                }
                None => 1,
            };
            let (wrapped, wrapped_disclosure) =
                wrap_projection_route(&route, nested, nested_disclosure, maximum);
            let argument_clause = if arguments.is_empty() {
                String::new()
            } else {
                format!("({})", arguments.join(", "))
            };
            rendered.push(format!(
                "{}{} {}",
                field.field_name, argument_clause, wrapped
            ));
            disclosure_fields.insert(field.field_name.clone(), wrapped_disclosure);
            self.selected_fields += 1;
        }
        if plan.relationships.keys().any(|name| {
            !entity
                .fields
                .iter()
                .any(|field| field.field_name == name.as_str())
        }) {
            return Err(input_error("query selected an unknown relationship").into());
        }
        if rendered.is_empty() {
            return Err(input_error("query selection must not be empty").into());
        }
        let classification = disclosure_fields
            .values()
            .map(maximum_classification)
            .max()
            .unwrap_or(classification(entity.default_classification));
        Ok((
            format!("{{ {} }}", rendered.join(" ")),
            AiDisclosureShape::object(
                AiDisclosureRule::exportable(classification),
                disclosure_fields,
            ),
        ))
    }

    fn ensure_totals(&self) -> Result<(), PlanCompileError> {
        if self.selected_fields > self.capability.limits.maximum_selected_fields as usize
            || self.arguments > self.capability.limits.maximum_arguments as usize
        {
            return Err(PlanCompileError::invalid_input(
                AiGraphqlQueryPlanFailureCode::SelectionTooLarge,
                "query plan exceeds deployment complexity limits",
            ));
        }
        Ok(())
    }

    fn variable_schema(&self) -> Result<Value, AiError> {
        let value = finish_json_schema(json!({
            "$schema": JSON_SCHEMA_2020_12,
            "type": "object",
            "properties": self.variable_schemas,
            "required": self.variable_schemas.keys().cloned().collect::<Vec<_>>(),
            "additionalProperties": false,
        }))?;
        jsonschema::validator_for(&value)
            .map_err(|_| configuration_error("compiled variable contract is invalid"))?;
        Ok(value)
    }
}

struct EntityPlanRef<'a> {
    fields: &'a BTreeMap<String, bool>,
    relationships: &'a BTreeMap<String, AiGraphqlRelationshipQueryPlan>,
}

fn expand_compact_selection(
    plan: &mut AiGraphqlQueryPlan,
    selection: &str,
    relationship_arguments: &BTreeMap<String, Map<String, Value>>,
    relationship_maximum_items: &BTreeMap<String, u32>,
    selected_relationships: &mut BTreeSet<String>,
    maximum_depth: u8,
) -> Result<(), AiError> {
    let segments = selection.split('.').collect::<Vec<_>>();
    if segments.is_empty()
        || segments.len() > usize::from(maximum_depth)
        || segments.iter().any(|segment| !valid_graphql_name(segment))
    {
        return Err(input_error("compact query selection path is invalid"));
    }
    if segments.len() == 1 {
        plan.fields.insert(segments[0].to_owned(), true);
        return Ok(());
    }
    let mut relationships = &mut plan.relationships;
    let mut prefix = String::new();
    for segment in &segments[..segments.len() - 1] {
        prefix = join_selection_path(&prefix, segment);
        selected_relationships.insert(prefix.clone());
        let relationship = relationships
            .entry((*segment).to_owned())
            .or_insert_with(|| AiGraphqlRelationshipQueryPlan {
                arguments: relationship_arguments
                    .get(&prefix)
                    .cloned()
                    .unwrap_or_default(),
                maximum_items: relationship_maximum_items.get(&prefix).copied(),
                ..AiGraphqlRelationshipQueryPlan::default()
            });
        if relationship.arguments
            != relationship_arguments
                .get(&prefix)
                .cloned()
                .unwrap_or_default()
            || relationship.maximum_items != relationship_maximum_items.get(&prefix).copied()
        {
            return Err(input_error(
                "compact query relationship options are ambiguous",
            ));
        }
        relationships = &mut relationship.relationships;
    }
    let leaf = segments
        .last()
        .ok_or_else(|| input_error("compact query selection path is empty"))?;
    let mut relationship = &mut plan.relationships;
    for segment in &segments[..segments.len() - 1] {
        relationship = &mut relationship
            .get_mut(*segment)
            .ok_or_else(|| input_error("compact query relationship path is invalid"))?
            .relationships;
    }
    let parent = if segments.len() == 2 {
        plan.relationships
            .get_mut(segments[0])
            .ok_or_else(|| input_error("compact query relationship path is invalid"))?
    } else {
        compact_parent_relationship(&mut plan.relationships, &segments[..segments.len() - 1])?
    };
    parent.fields.insert((*leaf).to_owned(), true);
    Ok(())
}

fn compact_parent_relationship<'a>(
    relationships: &'a mut BTreeMap<String, AiGraphqlRelationshipQueryPlan>,
    path: &[&str],
) -> Result<&'a mut AiGraphqlRelationshipQueryPlan, AiError> {
    let (first, rest) = path
        .split_first()
        .ok_or_else(|| input_error("compact query relationship path is empty"))?;
    let relationship = relationships
        .get_mut(*first)
        .ok_or_else(|| input_error("compact query relationship path is invalid"))?;
    if rest.is_empty() {
        Ok(relationship)
    } else {
        compact_parent_relationship(&mut relationship.relationships, rest)
    }
}

fn valid_graphql_name(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes.next().is_some_and(|first| {
        (first.is_ascii_alphabetic() || first == b'_')
            && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    }) && !value.starts_with("__")
}

fn unique_entity_route(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    start: &str,
    maximum_depth: u8,
) -> Result<(String, Vec<OutputRouteSegment>), AiError> {
    let mut queue = VecDeque::from([(start.to_owned(), Vec::new())]);
    let mut results = Vec::new();
    while let Some((type_name, route)) = queue.pop_front() {
        if route.len() > maximum_depth as usize {
            continue;
        }
        if find_semantic_entity(catalog, &type_name).is_some() {
            results.push((type_name, route));
            continue;
        }
        let Some(SchemaType::Object(fields)) = schema.types.get(&type_name) else {
            continue;
        };
        for (name, field) in fields {
            let Ok(named) = named_type(&field.ty) else {
                continue;
            };
            if matches!(schema.types.get(named), Some(SchemaType::Object(_))) {
                let mut nested = route.clone();
                nested.push(OutputRouteSegment {
                    field_name: name.clone(),
                    is_list: list_item_type(&field.ty).is_some(),
                });
                queue.push_back((named.to_owned(), nested));
            }
        }
    }
    results.sort_by_key(|result| result.1.len());
    let Some(first) = results.first().cloned() else {
        return Err(configuration_error(
            "query result does not reach a semantic entity",
        ));
    };
    if results
        .iter()
        .skip(1)
        .any(|candidate| candidate.1.len() == first.1.len())
    {
        return Err(configuration_error(
            "query result reaches ambiguous semantic entities",
        ));
    }
    Ok(first)
}

fn resolve_specific_entity_route(
    schema: &FinishedSchema,
    target: &str,
    graphql_type: &str,
    maximum_depth: u8,
) -> Result<(String, Vec<OutputRouteSegment>), AiError> {
    let named = named_type(graphql_type)?;
    if named == target {
        return Ok((target.to_owned(), root_list_route(graphql_type)));
    }
    let mut queue = VecDeque::from([(named.to_owned(), Vec::new())]);
    let mut results = Vec::new();
    while let Some((type_name, route)) = queue.pop_front() {
        if route.len() > maximum_depth as usize {
            continue;
        }
        if type_name == target {
            results.push(route);
            continue;
        }
        let Some(SchemaType::Object(fields)) = schema.types.get(&type_name) else {
            continue;
        };
        for (name, field) in fields {
            let nested_type = named_type(&field.ty)?;
            if matches!(schema.types.get(nested_type), Some(SchemaType::Object(_))) {
                let mut nested = route.clone();
                nested.push(OutputRouteSegment {
                    field_name: name.clone(),
                    is_list: list_item_type(&field.ty).is_some(),
                });
                queue.push_back((nested_type.to_owned(), nested));
            }
        }
    }
    let mut route = results
        .into_iter()
        .min_by_key(Vec::len)
        .ok_or_else(|| configuration_error("relationship result target is unreachable"))?;
    if list_item_type(graphql_type).is_some() {
        route.insert(
            0,
            OutputRouteSegment {
                field_name: String::new(),
                is_list: true,
            },
        );
    }
    Ok((target.to_owned(), route))
}

fn wrap_projection_route(
    route: &[OutputRouteSegment],
    mut projection: String,
    mut disclosure: AiDisclosureShape,
    maximum_items: u32,
) -> (String, AiDisclosureShape) {
    for segment in route.iter().rev() {
        if segment.is_list {
            disclosure = AiDisclosureShape::list(
                AiDisclosureRule::exportable(maximum_classification(&disclosure)),
                maximum_items,
                disclosure,
            );
        }
        if !segment.field_name.is_empty() {
            projection = format!("{{ {} {} }}", segment.field_name, projection);
            disclosure = AiDisclosureShape::object(
                AiDisclosureRule::exportable(maximum_classification(&disclosure)),
                [(segment.field_name.clone(), disclosure)],
            );
        }
    }
    (projection, disclosure)
}

fn root_list_route(graphql_type: &str) -> Vec<OutputRouteSegment> {
    list_item_type(graphql_type)
        .is_some()
        .then_some(OutputRouteSegment {
            field_name: String::new(),
            is_list: true,
        })
        .into_iter()
        .collect()
}

fn semantic_entity<'a>(
    catalog: &'a GraphqlSemanticCatalog,
    name: &str,
) -> Result<&'a graphql_orm_operation_catalog::GraphqlEntitySemanticMetadata, AiError> {
    find_semantic_entity(catalog, name)
        .ok_or_else(|| configuration_error("semantic result entity is missing"))
}

fn find_semantic_entity<'a>(
    catalog: &'a GraphqlSemanticCatalog,
    name: &str,
) -> Option<&'a graphql_orm_operation_catalog::GraphqlEntitySemanticMetadata> {
    // Catalogue admission checks that entity names are unique and sorted.
    catalog
        .entities
        .binary_search_by(|entity| entity.entity_name.as_str().cmp(name))
        .ok()
        .map(|index| &catalog.entities[index])
}

fn selectable_exportable_scalar(field: &GraphqlSemanticFieldMetadata) -> bool {
    field.selectable
        && field.relationship.is_none()
        && field.export == GraphqlSemanticExport::Exportable
        && field.classification != GraphqlSemanticClassification::Secret
}

fn collection_execution(
    relationship: &GraphqlSemanticRelationshipDescriptor,
) -> Result<Option<&GraphqlSemanticCollectionBound>, AiError> {
    match relationship.cardinality {
        GraphqlSemanticRelationshipCardinality::One => {
            if relationship.collection_bound.is_some() {
                return Err(configuration_error(
                    "one-to-one relationship cannot declare a collection bound",
                ));
            }
            Ok(None)
        }
        GraphqlSemanticRelationshipCardinality::Many => relationship
            .collection_bound
            .as_ref()
            .ok_or_else(|| configuration_error("semantic relationship collection bound is missing"))
            .map(Some),
    }
}

fn validate_collection_sdl(
    schema: &FinishedSchema,
    schema_fields: &BTreeMap<String, SchemaInput>,
    collection: Option<&GraphqlSemanticCollectionBound>,
) -> Result<(), AiError> {
    let page_candidates = schema_fields
        .iter()
        .filter(|(name, field)| is_page_argument(name, &field.ty, schema))
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    match collection {
        None => {
            if !page_candidates.is_empty() {
                return Err(configuration_error(
                    "one-to-one relationship unexpectedly declares a page argument",
                ));
            }
            Ok(())
        }
        Some(GraphqlSemanticCollectionBound::Pageable { argument_name }) => {
            if page_candidates != [argument_name.as_str()] {
                return Err(configuration_error(
                    "pageable collection has no unique matching page argument",
                ));
            }
            Ok(())
        }
        Some(GraphqlSemanticCollectionBound::ServerFixed { .. }) => {
            if !page_candidates.is_empty() {
                return Err(configuration_error(
                    "server-fixed collection cannot expose a page argument",
                ));
            }
            Ok(())
        }
    }
}

fn validate_collection_limits(
    collection: Option<&GraphqlSemanticCollectionBound>,
    limits: AiGraphqlQueryCapabilityLimits,
) -> Result<(), AiError> {
    if let Some(GraphqlSemanticCollectionBound::ServerFixed { maximum_items }) = collection
        && (*maximum_items == 0
            || *maximum_items > limits.maximum_list_items
            || *maximum_items > limits.maximum_result_records)
    {
        return Err(configuration_error(
            "server-fixed collection exceeds deployment limits",
        ));
    }
    Ok(())
}

fn semantic_list_bound(type_ref: &GraphqlSemanticTypeRef) -> Result<u32, AiError> {
    match type_ref {
        GraphqlSemanticTypeRef::List {
            maximum_items: Some(maximum),
            ..
        } if *maximum > 0 => Ok(*maximum),
        _ => Err(configuration_error(
            "semantic collection relationship has no positive bound",
        )),
    }
}

// Scope the generated helper to the operation's direct page argument. The
// same input type can be used by a handwritten argument on the same schema.
fn generated_keyset_page_argument<'a>(
    schema: &FinishedSchema,
    operation: &'a GraphqlSemanticOperationDescriptor,
) -> Option<&'a str> {
    if operation.source != GraphqlSemanticOperationSource::Generated
        || operation.kind != GraphqlOperationKind::Query
        || operation.generated_category != Some(GeneratedGraphqlOperationCategory::KeysetList)
    {
        return None;
    }
    let argument = operation.arguments.iter().find(|argument| {
        argument.graphql_name.eq_ignore_ascii_case("page")
            && matches!(
                &argument.type_ref,
                GraphqlSemanticTypeRef::Named {
                    name,
                    kind: graphql_orm_operation_catalog::GraphqlSemanticTypeKind::Object,
                    nullable: false,
                } if name == "KeysetPageInput"
            )
    })?;
    let Some(SchemaType::InputObject(fields)) = schema.types.get("KeysetPageInput") else {
        return None;
    };
    let canonical_shape = fields.len() == 3
        && [
            ("after", "String", false),
            ("limit", "Int", false),
            ("includeTotalCount", "Boolean!", true),
        ]
        .into_iter()
        .all(|(name, ty, has_default)| {
            fields
                .get(name)
                .is_some_and(|field| field.ty == ty && field.has_default == has_default)
        });
    canonical_shape.then_some(argument.graphql_name.as_str())
}

fn inject_page_limit(
    schema: &FinishedSchema,
    schema_fields: &BTreeMap<String, SchemaInput>,
    values: &mut Map<String, Value>,
    maximum: u32,
) -> Result<(), AiError> {
    let candidates = schema_fields
        .iter()
        .filter(|(name, field)| is_page_argument(name, &field.ty, schema))
        .collect::<Vec<_>>();
    let [(name, field)] = candidates.as_slice() else {
        return Err(configuration_error(
            "collection query has no unique server-bounded page argument",
        ));
    };
    let input_name = named_type(&field.ty)?;
    if input_name == "Int" {
        if values
            .insert((*name).clone(), Value::from(maximum))
            .is_some()
        {
            return Err(input_error("result size is server-owned"));
        }
        return Ok(());
    }
    let Some(SchemaType::InputObject(input_fields)) = schema.types.get(input_name) else {
        return Err(configuration_error("page argument is not an input object"));
    };
    let limit = input_fields
        .keys()
        .find(|candidate| {
            candidate.eq_ignore_ascii_case("limit") || candidate.eq_ignore_ascii_case("first")
        })
        .ok_or_else(|| configuration_error("page input has no bounded size field"))?;
    let entry = values
        .entry((*name).clone())
        .or_insert_with(|| Value::Object(Map::new()));
    let object = entry
        .as_object_mut()
        .ok_or_else(|| input_error("page argument has the wrong shape"))?;
    if object.contains_key(limit) {
        return Err(input_error("page size is server-owned"));
    }
    object.insert(limit.clone(), Value::from(maximum));
    Ok(())
}

fn is_page_argument(name: &str, graphql_type: &str, schema: &FinishedSchema) -> bool {
    if !(name.eq_ignore_ascii_case("page")
        || name.eq_ignore_ascii_case("pagination")
        || name.eq_ignore_ascii_case("window")
        || name.eq_ignore_ascii_case("limit")
        || name.eq_ignore_ascii_case("first")
        || name.eq_ignore_ascii_case("groupLimit")
        || name.eq_ignore_ascii_case("group_limit"))
    {
        return false;
    }
    let Ok(named) = named_type(graphql_type) else {
        return false;
    };
    matches!(schema.types.get(named), Some(SchemaType::InputObject(_))) || named == "Int"
}

// A JSON spelling alone grants nothing: the current input ancestry must be an
// exact operator helper whose complete contract has passed the shared proof.
fn canonical_json_input(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    scalar: &str,
    ancestry: &[String],
) -> Result<bool, AiError> {
    if scalar != "JSON" {
        return Ok(false);
    }
    let Some(parent) = ancestry.last() else {
        return Ok(false);
    };
    let roles = schema.filter_roles(catalog)?;
    if !roles.contains(parent) {
        return Ok(false);
    }
    fn json_leaf(ty: &GraphqlSemanticTypeRef) -> bool {
        match ty {
            GraphqlSemanticTypeRef::Named { name, kind, .. } => {
                name == "JSON"
                    && *kind == graphql_orm_operation_catalog::GraphqlSemanticTypeKind::Scalar
            }
            GraphqlSemanticTypeRef::List { item, .. } => json_leaf(item),
        }
    }
    Ok(catalog
        .entities
        .iter()
        .flat_map(|entity| entity.fields.iter())
        .any(|field| {
            field.filter_input.as_ref().is_some_and(|input| {
                named_type(&render_type_ref(&input.type_ref)).ok() == Some(parent.as_str())
                    && input
                        .operators
                        .iter()
                        .any(|operator| json_leaf(&operator.operand_type))
            })
        }))
}

// Definitions grow linearly with remaining depth. Both array items and object
// values refer only to the preceding level; no recursive/remote reference exists.
fn bounded_json_schema(depth: u8, limits: AiGraphqlQueryCapabilityLimits) -> Value {
    let remaining = limits.maximum_input_depth.saturating_sub(depth);
    let mut definitions = Map::new();
    for level in 0..=remaining {
        let mut alternatives = vec![
            json!({"type": "null"}),
            json!({"type": "boolean"}),
            json!({"type": "number"}),
            json!({"type": "string", "maxLength": limits.maximum_string_bytes}),
        ];
        if level > 0 {
            let child = format!("#/$defs/canonical_json_{}", level - 1);
            alternatives.push(
                json!({"type": "array", "maxItems": limits.maximum_list_items,
                "items": {"$ref": child}}),
            );
            alternatives.push(
                json!({"type": "object", "maxProperties": limits.maximum_list_items,
                "propertyNames": {"maxLength": limits.maximum_string_bytes},
                "additionalProperties": {"$ref": child}}),
            );
        } else {
            // Empty containers consume one node but have no deeper children.
            alternatives.push(json!({"type": "array", "maxItems": 0}));
            alternatives.push(json!({"type": "object", "maxProperties": 0}));
        }
        definitions.insert(
            format!("canonical_json_{level}"),
            json!({"anyOf": alternatives}),
        );
    }
    json!({"$ref": format!("#/$defs/canonical_json_{remaining}"), "$defs": definitions})
}

fn finish_json_schema(mut schema: Value) -> Result<Value, AiError> {
    fn hoist(value: &mut Value, definitions: &mut Map<String, Value>) -> Result<(), AiError> {
        match value {
            Value::Object(object) => {
                if let Some(local) = object.remove("$defs") {
                    let Value::Object(local) = local else {
                        return Err(configuration_error("local JSON definitions are invalid"));
                    };
                    for (name, definition) in local {
                        if definitions
                            .insert(name, definition.clone())
                            .is_some_and(|old| old != definition)
                        {
                            return Err(configuration_error("local JSON definitions conflict"));
                        }
                    }
                }
                for child in object.values_mut() {
                    hoist(child, definitions)?;
                }
            }
            Value::Array(values) => {
                for child in values {
                    hoist(child, definitions)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    let mut definitions = Map::new();
    hoist(&mut schema, &mut definitions)?;
    if !definitions.is_empty() {
        schema
            .as_object_mut()
            .ok_or_else(|| configuration_error("JSON schema root is invalid"))?
            .insert("$defs".into(), Value::Object(definitions));
    }
    Ok(schema)
}

fn validate_json_scalar(
    value: &Value,
    depth: u8,
    limits: AiGraphqlQueryCapabilityLimits,
) -> Result<(), AiError> {
    fn visit(
        value: &Value,
        depth: u8,
        limits: AiGraphqlQueryCapabilityLimits,
        nodes: &mut usize,
    ) -> Result<(), AiError> {
        *nodes = nodes
            .checked_add(1)
            .ok_or_else(|| input_error("JSON scalar node budget exceeded"))?;
        if *nodes > MAXIMUM_JSON_SCALAR_NODES || depth > limits.maximum_input_depth {
            return Err(input_error("JSON scalar node or depth budget exceeded"));
        }
        let child_depth = depth
            .checked_add(1)
            .ok_or_else(|| input_error("JSON scalar depth budget exceeded"))?;
        match value {
            Value::String(value) if value.len() > limits.maximum_string_bytes as usize => {
                return Err(input_error("JSON scalar string byte budget exceeded"));
            }
            Value::Number(number) if number.as_f64().is_none_or(|number| !number.is_finite()) => {
                return Err(input_error("JSON scalar number is not finite"));
            }
            Value::Array(values) => {
                if values.len() > limits.maximum_list_items as usize {
                    return Err(input_error("JSON scalar array width exceeded"));
                }
                for child in values {
                    visit(child, child_depth, limits, nodes)?;
                }
            }
            Value::Object(values) => {
                if values.len() > limits.maximum_list_items as usize {
                    return Err(input_error("JSON scalar object width exceeded"));
                }
                for (key, child) in values {
                    if key.len() > limits.maximum_string_bytes as usize {
                        return Err(input_error("JSON scalar key byte budget exceeded"));
                    }
                    visit(child, child_depth, limits, nodes)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    // Count escaped serialized bytes through a writer; never clone/stringify a
    // potentially enormous value just to measure it. An oversized chunk fails
    // before being copied. Container/null/scalar each count as one node; keys do not.
    struct ByteCounter(usize);
    impl std::io::Write for ByteCounter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .checked_add(bytes.len())
                .filter(|bytes| *bytes <= MAXIMUM_JSON_SCALAR_BYTES)
                .ok_or_else(|| {
                    std::io::Error::other("JSON scalar serialized byte budget exceeded")
                })?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    visit(value, depth, limits, &mut 0)?;
    serde_json::to_writer(ByteCounter(0), value)
        .map_err(|_| input_error("JSON scalar serialized byte budget exceeded"))
}

fn prevalidate_input_json(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    ty: &str,
    value: &Value,
    limits: AiGraphqlQueryCapabilityLimits,
    depth: u8,
    ancestry: &mut Vec<String>,
) -> Result<(), AiError> {
    if depth > limits.maximum_input_depth {
        return Err(input_error("query input nesting is too deep"));
    }
    if let Some(item) = list_item_type(ty) {
        if let Some(values) = value.as_array() {
            if values.len() > limits.maximum_list_items as usize {
                return Err(input_error("query input list is too long"));
            }
            for value in values {
                prevalidate_input_json(schema, catalog, item, value, limits, depth + 1, ancestry)?;
            }
        }
        return Ok(());
    }
    let name = named_type(ty)?;
    if canonical_json_input(schema, catalog, name, ancestry)? {
        return validate_json_scalar(value, depth, limits);
    }
    if let (Some(SchemaType::InputObject(fields)), Some(values)) =
        (schema.types.get(name), value.as_object())
    {
        let restricted = restrict_input_fields(schema, catalog, name, fields)?;
        // A canonical metric input carries the same field and operator rules
        // on every root that uses it, not only on generated aggregate roots.
        let binding = schema.custom_input_binding(catalog)?;
        if let [(entity, SemanticInputKind::AggregateMetric)] =
            canonical_generated_owners(schema, catalog, &binding, name).as_slice()
        {
            validate_aggregate_metric_value(schema, entity, values)?;
        }
        let fields = restricted;
        ancestry.push(name.to_owned());
        for (key, value) in values {
            if let Some(field) = fields.get(key) {
                prevalidate_input_json(
                    schema,
                    catalog,
                    &field.ty,
                    value,
                    limits,
                    depth + 1,
                    ancestry,
                )?;
            }
        }
        ancestry.pop();
    }
    Ok(())
}

fn prevalidate_json_plan(
    capability: &AiGraphqlQueryCapability,
    plan: &Value,
) -> Result<(), PlanCompileError> {
    #[cfg(test)]
    if capability.operation.kind == GraphqlOperationKind::Subscription {
        SUBSCRIPTION_PLAN_PREVALIDATIONS.with(|count| count.set(count.get() + 1));
    }
    fn arguments(
        capability: &AiGraphqlQueryCapability,
        fields: &BTreeMap<String, SchemaInput>,
        values: Option<&Value>,
    ) -> Result<(), AiError> {
        if let Some(values) = values.and_then(Value::as_object) {
            for (name, value) in values {
                if let Some(field) = fields.get(name) {
                    prevalidate_input_json(
                        &capability.schema,
                        &capability.semantic_catalog,
                        &field.ty,
                        value,
                        capability.limits,
                        0,
                        &mut Vec::new(),
                    )?;
                }
            }
        }
        Ok(())
    }
    fn relationship<'a>(
        capability: &'a AiGraphqlQueryCapability,
        entity: &str,
        name: &str,
    ) -> Result<(&'a str, &'a SchemaField), AiError> {
        let entity = semantic_entity(&capability.semantic_catalog, entity)?;
        let relation = entity
            .fields
            .iter()
            .find(|field| {
                field.field_name == name && capability.field_visible(&entity.entity_name, field)
            })
            .and_then(|field| field.relationship.as_ref())
            .ok_or_else(|| input_error("query relationship is unknown"))?;
        Ok((
            &relation.target,
            capability.schema.object_field(&entity.entity_name, name)?,
        ))
    }
    fn nested(
        capability: &AiGraphqlQueryCapability,
        entity: &str,
        value: &Value,
        depth: u8,
    ) -> Result<(), PlanCompileError> {
        let Some(relations) = value.get("relationships").and_then(Value::as_object) else {
            return Ok(());
        };
        if depth >= capability.limits.maximum_depth && !relations.is_empty() {
            return Err(PlanCompileError::invalid_input(
                AiGraphqlQueryPlanFailureCode::RelationshipDepthExceeded,
                "query relationship depth exceeded",
            ));
        }
        for (name, plan) in relations {
            let (target, field) = relationship(capability, entity, name)?;
            arguments(capability, &field.arguments, plan.get("arguments"))?;
            nested(capability, target, plan, depth + 1)?;
        }
        Ok(())
    }
    let root = capability
        .schema
        .operation_root_field(capability.operation.kind, &capability.operation.field_name)?;
    arguments(capability, &root.arguments, plan.get("arguments"))?;
    if let QueryOutput::Entity { entity, .. } = &capability.output {
        nested(capability, entity, plan, 0)?;
        if let Some(paths) = plan.get("relationshipArguments").and_then(Value::as_object) {
            for (path, values) in paths {
                let mut current = entity.as_str();
                let components = path.split('.').collect::<Vec<_>>();
                if components.len() > capability.limits.maximum_depth as usize {
                    return Err(PlanCompileError::invalid_input(
                        AiGraphqlQueryPlanFailureCode::RelationshipDepthExceeded,
                        "query relationship depth exceeded",
                    ));
                }
                for (index, name) in components.iter().enumerate() {
                    let (target, field) = relationship(capability, current, name)?;
                    if index + 1 == components.len() {
                        arguments(capability, &field.arguments, Some(values))?;
                    }
                    current = target;
                }
            }
        }
    }
    Ok(())
}

fn scalar_input_schema(name: &str, limits: AiGraphqlQueryCapabilityLimits) -> Value {
    match name {
        "Boolean" => json!({ "type": "boolean" }),
        "Int" => json!({
            "type": "integer",
            "minimum": i32::MIN,
            "maximum": i32::MAX,
        }),
        "Float" => json!({ "type": "number" }),
        _ => json!({
            "type": "string",
            "maxLength": limits.maximum_string_bytes,
        }),
    }
}

fn nullable_schema(schema: Value, nullable: bool) -> Value {
    if !nullable {
        return schema;
    }
    json!({ "anyOf": [schema, { "type": "null" }] })
}

fn bounded_integer_schema(minimum: i64, maximum: i64) -> Value {
    json!({ "type": "integer", "minimum": minimum, "maximum": maximum })
}

fn insert_description(value: &mut Value, description: Option<&str>) -> Result<(), AiError> {
    let Some(description) = description else {
        return Ok(());
    };
    if description.is_empty()
        || description.len() > MAXIMUM_DESCRIPTION_BYTES
        || description
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err(configuration_error("query input description is invalid"));
    }
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "description".to_owned(),
            Value::String(description.to_owned()),
        );
    }
    Ok(())
}

fn render_type_ref(value: &GraphqlSemanticTypeRef) -> String {
    match value {
        GraphqlSemanticTypeRef::Named { name, nullable, .. } => {
            format!("{name}{}", if *nullable { "" } else { "!" })
        }
        GraphqlSemanticTypeRef::List { nullable, item, .. } => format!(
            "[{}]{}",
            render_type_ref(item),
            if *nullable { "" } else { "!" }
        ),
    }
}

fn named_type(graphql_type: &str) -> Result<&str, AiError> {
    let mut value = graphql_type.trim();
    if let Some(stripped) = value.strip_suffix('!') {
        value = stripped.trim();
    }
    while let Some(item) = value
        .strip_prefix('[')
        .and_then(|item| item.strip_suffix(']'))
    {
        value = item.trim();
        if let Some(stripped) = value.strip_suffix('!') {
            value = stripped.trim();
        }
    }
    validate_graphql_name(value)?;
    Ok(value)
}

fn list_item_type(graphql_type: &str) -> Option<&str> {
    let mut value = graphql_type.trim();
    if let Some(stripped) = value.strip_suffix('!') {
        value = stripped.trim();
    }
    value.strip_prefix('[')?.strip_suffix(']').map(str::trim)
}

fn is_non_null(graphql_type: &str) -> bool {
    graphql_type.trim().ends_with('!')
}

fn validate_graphql_name(value: &str) -> Result<(), AiError> {
    let mut bytes = value.bytes();
    let Some(first) = bytes.next() else {
        return Err(configuration_error("GraphQL name is empty"));
    };
    if !(first == b'_' || first.is_ascii_alphabetic())
        || !bytes.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
    {
        return Err(configuration_error("GraphQL name is invalid"));
    }
    Ok(())
}

fn validate_public_token(value: &str, label: &str) -> Result<(), AiError> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(configuration_error(format!("{label} is invalid")));
    }
    Ok(())
}

fn validate_limits(limits: AiGraphqlQueryCapabilityLimits) -> Result<(), AiError> {
    AiGraphqlQueryCapabilityLimits::new(
        limits.maximum_depth,
        limits.maximum_selected_fields,
        limits.maximum_arguments,
        limits.maximum_input_depth,
        limits.maximum_string_bytes,
        limits.maximum_list_items,
        limits.maximum_result_records,
        limits.maximum_result_bytes,
        limits.maximum_capabilities,
        limits.maximum_schema_bytes,
    )
    .map(|_| ())
}

fn stable_capability_id(subgraph_id: &str, field_name: &str) -> String {
    let identity = format!("{subgraph_id}\0query\0{field_name}\0automatic-v1");
    let hash = hex::encode(Sha256::digest(identity.as_bytes()));
    format!(
        "{}.query.{}.auto-{}",
        subgraph_id.to_ascii_lowercase(),
        field_name.to_ascii_lowercase(),
        &hash[..16]
    )
}

fn stable_mutation_capability_id(subgraph_id: &str, field_name: &str) -> String {
    let identity = format!("{subgraph_id}\0mutation\0{field_name}\0classified-v1");
    let hash = hex::encode(Sha256::digest(identity.as_bytes()));
    format!(
        "{}.mutation.{}.classified-{}",
        subgraph_id.to_ascii_lowercase(),
        field_name.to_ascii_lowercase(),
        &hash[..16]
    )
}

fn stable_subscription_capability_id(subgraph_id: &str, field_name: &str) -> String {
    let identity = format!("{subgraph_id}\0subscription\0{field_name}\0bounded-v1");
    let hash = hex::encode(Sha256::digest(identity.as_bytes()));
    format!(
        "{}.subscription.{}.bounded-{}",
        subgraph_id.to_ascii_lowercase(),
        field_name.to_ascii_lowercase(),
        &hash[..16]
    )
}

fn find_case_insensitive<'a, T>(
    values: &'a BTreeMap<String, T>,
    expected: &str,
) -> Result<&'a String, AiError> {
    let mut matches = values
        .keys()
        .filter(|name| name.eq_ignore_ascii_case(expected));
    let value = matches
        .next()
        .ok_or_else(|| configuration_error("required generated result field is missing"))?;
    if matches.next().is_some() {
        return Err(configuration_error("generated result field is ambiguous"));
    }
    Ok(value)
}

fn classification(value: GraphqlSemanticClassification) -> DataClassification {
    match value {
        GraphqlSemanticClassification::Public => DataClassification::Public,
        GraphqlSemanticClassification::Internal => DataClassification::Internal,
        GraphqlSemanticClassification::Confidential => DataClassification::Confidential,
        GraphqlSemanticClassification::Restricted => DataClassification::Restricted,
        GraphqlSemanticClassification::Secret => DataClassification::Secret,
        _ => DataClassification::Secret,
    }
}

fn maximum_classification(shape: &AiDisclosureShape) -> DataClassification {
    match shape {
        AiDisclosureShape::Scalar { rule } => rule.classification,
        AiDisclosureShape::Object { rule, fields } => fields
            .values()
            .map(maximum_classification)
            .chain([rule.classification])
            .max()
            .unwrap_or(rule.classification),
        AiDisclosureShape::List { rule, item, .. } => {
            rule.classification.max(maximum_classification(item))
        }
    }
}

fn tighten_disclosure_root(shape: &mut AiDisclosureShape, floor: DataClassification) {
    let rule = match shape {
        AiDisclosureShape::Scalar { rule }
        | AiDisclosureShape::Object { rule, .. }
        | AiDisclosureShape::List { rule, .. } => rule,
    };
    rule.classification = rule.classification.max(floor);
}

struct CapabilitySchemaBytes {
    closed: Vec<u8>,
    compact: Vec<u8>,
}

impl CapabilitySchemaBytes {
    fn new(closed: &Value, compact: &Value) -> Self {
        let encode = |schema| {
            serde_json::to_vec(&CanonicalJson(schema)).expect("plan schema always serializes")
        };
        Self {
            closed: encode(closed),
            compact: encode(compact),
        }
    }

    fn fingerprint(&self, envelope: Value) -> String {
        hex::encode(Sha256::digest(self.envelope_bytes(envelope)))
    }

    fn envelope_bytes(&self, mut envelope: Value) -> Vec<u8> {
        const CLOSED: &str = "argument_schema";
        const COMPACT: &str = "compact_argument_schema";
        let object = envelope
            .as_object_mut()
            .expect("capability fingerprint envelope is an object");
        // Reserve both keys in the sorted envelope and write the previously
        // encoded schema values at those positions.
        object.insert(CLOSED.into(), Value::Null);
        object.insert(COMPACT.into(), Value::Null);
        let mut entries = object.iter().collect::<Vec<_>>();
        entries.sort_unstable_by_key(|(key, _)| *key);
        let mut bytes = Vec::with_capacity(self.closed.len() + self.compact.len() + 1024);
        bytes.push(b'{');
        for (index, (key, value)) in entries.into_iter().enumerate() {
            if index != 0 {
                bytes.push(b',');
            }
            serde_json::to_writer(&mut bytes, key).expect("JSON key always serializes");
            bytes.push(b':');
            match key.as_str() {
                CLOSED => bytes.extend_from_slice(&self.closed),
                COMPACT => bytes.extend_from_slice(&self.compact),
                _ => serde_json::to_writer(&mut bytes, &CanonicalJson(value))
                    .expect("fingerprint value always serializes"),
            }
        }
        bytes.push(b'}');
        bytes
    }
}

fn sha256_json(value: &Value) -> String {
    hex::encode(Sha256::digest(canonical_json_bytes(value)))
}

fn configuration_error(message: impl Into<String>) -> AiError {
    AiError::InvalidConfiguration(message.into())
}

fn input_error(message: impl Into<String>) -> AiError {
    AiError::InvalidInput(message.into())
}

#[cfg(test)]
mod tests {
    use graphql_orm_operation_catalog::{
        AiMutationExecutionPolicy, GeneratedGraphqlOperationDescriptor,
        GraphqlEntitySemanticMetadata, GraphqlOperationArgumentDescriptor, GraphqlOperationCatalog,
        GraphqlSemanticArgumentDescriptor, GraphqlSemanticFieldMetadata,
        GraphqlSemanticOperationDescriptor, GraphqlSemanticRelationshipDescriptor,
        GraphqlSemanticResultDisclosure, GraphqlSemanticTypeKind,
        GraphqlSubscriptionConditionField, GraphqlSubscriptionObservationDescriptor,
    };

    use super::*;

    #[test]
    fn reused_schema_bytes_match_canonical_fingerprint_envelopes() {
        let closed = json!({
            "type": "object",
            "properties": { "z": { "enum": [3, "quoted\"\n☃", null, 0.25] }, "a": false },
        });
        let compact = json!({
            "type": "array",
            "items": { "enum": ["BY_NAME", "BY_ID"] },
        });
        let schemas = CapabilitySchemaBytes::new(&closed, &compact);
        for envelope in [
            json!({ "version": 3, "semantic_catalog": "catalog", "schema": "sdl", "id": "id" }),
            json!({
                "version": 1, "kind": "contract", "id": "id",
                "output": { "z": [], "a": {} }, "root_bound": null,
            }),
        ] {
            let mut original = envelope.clone();
            original["argument_schema"] = closed.clone();
            original["compact_argument_schema"] = compact.clone();
            assert_eq!(
                schemas.envelope_bytes(envelope),
                canonical_json_bytes(&original)
            );
        }
    }

    const SDL: &str = r#"
        schema { query: Query, mutation: Mutation }
        type Query {
          ReadParent(id: ID!): Parent!
          ParentAggregate(groupLimit: Int!, groupBy: [String!]!, metrics: [ParentAggregateMetricInput!]!): [AggregateRow!]!
        }
        type Parent {
          id: String!
          name: String!
          amount: Int!
          credential: String!
          children(page: PageInput): ChildConnection!
        }
        type Child { id: String!, label: String! }
        type RestrictedLedger { restrictedTotal: String! }
        type ChildConnection { edges: [ChildEdge!]!, pageInfo: PageInfo! }
        type ChildEdge { node: Child!, cursor: String! }
        type PageInfo { totalCount: Int!, hasNextPage: Boolean! }
        type Mutation {
          CreateParent(input: ParentMutationInput!): Parent!
          UpdateParent(input: ParentMutationInput!): Parent!
          DeleteParent(id: ID!): Parent
          HiddenMutation: String!
        }
        input ParentMutationInput { name: String!, credential: String }
        input PageInput { limit: Int, offset: Int }
        enum GraphqlAggregateInputOperator { COUNT MIN MAX SUM }
        input ParentAggregateMetricInput { operator: GraphqlAggregateInputOperator!, field: ParentAggregateField }
        enum ParentAggregateField { id name amount credential }
        type AggregateRow { groups: [AggregateValue!]!, metrics: [AggregateValue!]! }
        type AggregateValue { field: String, operator: String, kind: String!, value: String }
    "#;

    fn named(name: &str, nullable: bool) -> GraphqlSemanticTypeRef {
        GraphqlSemanticTypeRef::named(name, GraphqlSemanticTypeKind::Scalar, nullable)
    }

    fn scalar_field(
        name: &str,
        classification: GraphqlSemanticClassification,
        export: GraphqlSemanticExport,
    ) -> GraphqlSemanticFieldMetadata {
        GraphqlSemanticFieldMetadata {
            field_name: name.to_owned(),
            description: format!("Public {name} value."),
            type_ref: named("String", false),
            selectable: true,
            filter_operators: Vec::new(),
            filter_input: None,
            sortable: false,
            groupable: false,
            aggregate_operators: Vec::new(),
            aggregate_value_kind: None,
            relationship: None,
            classification,
            export,
            has_field_policy: false,
        }
    }

    fn semantic_catalog() -> GraphqlSemanticCatalog {
        let child = GraphqlEntitySemanticMetadata {
            generated_input_members: Vec::new(),
            entity_name: "Child".to_owned(),
            description: "A bounded child record.".to_owned(),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: vec![
                scalar_field(
                    "id",
                    GraphqlSemanticClassification::Internal,
                    GraphqlSemanticExport::Exportable,
                ),
                scalar_field(
                    "label",
                    GraphqlSemanticClassification::Confidential,
                    GraphqlSemanticExport::Exportable,
                ),
            ]
            .into_boxed_slice(),
            label_fields: Vec::new(),
            record_version: None,
        };
        let mut name = scalar_field(
            "name",
            GraphqlSemanticClassification::Confidential,
            GraphqlSemanticExport::Exportable,
        );
        name.groupable = true;
        name.aggregate_operators = vec![
            GraphqlAggregateOperator::Count,
            GraphqlAggregateOperator::Min,
            GraphqlAggregateOperator::Max,
        ];
        name.aggregate_value_kind =
            Some(graphql_orm_operation_catalog::GraphqlAggregateValueKind::Text);
        let mut amount = scalar_field(
            "amount",
            GraphqlSemanticClassification::Restricted,
            GraphqlSemanticExport::Exportable,
        );
        amount.type_ref = named("Int", false);
        amount.groupable = true;
        amount.aggregate_operators = vec![
            GraphqlAggregateOperator::Count,
            GraphqlAggregateOperator::Min,
            GraphqlAggregateOperator::Max,
            GraphqlAggregateOperator::Sum,
        ];
        amount.aggregate_value_kind =
            Some(graphql_orm_operation_catalog::GraphqlAggregateValueKind::Integral);
        let parent = GraphqlEntitySemanticMetadata {
            generated_input_members: Vec::new(),
            entity_name: "Parent".to_owned(),
            description: "A public parent record.".to_owned(),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: vec![
                scalar_field(
                    "id",
                    GraphqlSemanticClassification::Internal,
                    GraphqlSemanticExport::Exportable,
                ),
                name,
                amount,
                scalar_field(
                    "credential",
                    GraphqlSemanticClassification::Secret,
                    GraphqlSemanticExport::NeverExport,
                ),
                GraphqlSemanticFieldMetadata {
                    field_name: "children".to_owned(),
                    description: "Bounded related child records.".to_owned(),
                    type_ref: GraphqlSemanticTypeRef::list(
                        false,
                        Some(10),
                        GraphqlSemanticTypeRef::named(
                            "Child",
                            GraphqlSemanticTypeKind::Object,
                            false,
                        ),
                    ),
                    selectable: true,
                    filter_operators: Vec::new(),
                    filter_input: None,
                    sortable: false,
                    groupable: false,
                    aggregate_operators: Vec::new(),
                    aggregate_value_kind: None,
                    relationship: Some(GraphqlSemanticRelationshipDescriptor {
                        target: "Child".to_owned(),
                        cardinality: GraphqlSemanticRelationshipCardinality::Many,
                        arguments: vec![GraphqlSemanticArgumentDescriptor {
                            graphql_name: "page".to_owned(),
                            description: "Bounded relationship page.".to_owned(),
                            type_ref: GraphqlSemanticTypeRef::named(
                                "PageInput",
                                GraphqlSemanticTypeKind::Object,
                                true,
                            ),
                        }],
                        collection_bound: Some(GraphqlSemanticCollectionBound::pageable("page")),
                    }),
                    classification: GraphqlSemanticClassification::Confidential,
                    export: GraphqlSemanticExport::Exportable,
                    has_field_policy: true,
                },
            ]
            .into_boxed_slice(),
            label_fields: Vec::new(),
            record_version: None,
        };
        let read = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Query,
            "ReadParent",
            "Read one reviewed parent record.",
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "id".to_owned(),
                description: "Exact public parent identity.".to_owned(),
                type_ref: named("ID", false),
            }],
            GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .expect("custom query is valid");
        GraphqlSemanticCatalog::compose_with_custom(
            [parent, child],
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            [read],
        )
        .expect("semantic catalogue validates")
    }

    fn query_sdl() -> String {
        SDL.replace("schema { query: Query, mutation: Mutation }", "schema { query: Query }")
        .replace(
            "          ParentAggregate(groupLimit: Int!, groupBy: [String!]!, metrics: [ParentAggregateMetricInput!]!): [AggregateRow!]!\n",
            "",
        )
        .replace(
            "        type Mutation {\n          CreateParent(input: ParentMutationInput!): Parent!\n          UpdateParent(input: ParentMutationInput!): Parent!\n          DeleteParent(id: ID!): Parent\n          HiddenMutation: String!\n        }\n",
            "",
        )
    }

    #[test]
    fn pinned_query_catalogue_rejects_a_target_without_generated_roots() {
        use graphql_orm_operation_catalog::{
            GraphqlGeneratedResolverSource, GraphqlResolverCatalog, GraphqlServedField,
            GraphqlServedObjects,
        };

        let semantic = semantic_catalog();
        let export = GraphqlResolverCatalog::compose(
            &semantic,
            [GraphqlGeneratedResolverSource::new("Parent")
                .with_relation_fields(vec!["children".into()])],
            &GraphqlServedObjects::new()
                .with_object(
                    "Parent",
                    [GraphqlServedField::new("children", "ChildConnection!")
                        .with_argument("page", "PageInput")],
                )
                .with_object("Child", [])
                .with_object(
                    "ChildConnection",
                    [GraphqlServedField::new("edges", "[ChildEdge!]!")],
                )
                .with_object("ChildEdge", [GraphqlServedField::new("node", "Child!")]),
        )
        .expect("resolver catalogue");
        let binding = GraphqlResolverCatalogBindingV1::new(&export.fingerprint).unwrap();
        let catalog = AiGraphqlQueryCapabilityCatalog::compile_with_resolver_catalog(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").unwrap(),
            &query_sdl(),
            &semantic,
            AiGraphqlQueryCapabilityLimits::default(),
            AiGraphqlQueryCapabilityOptions::default(),
            &binding,
            &export.export_json().unwrap(),
        );
        // This fixture has a handwritten query root, outside the strict target.
        assert!(catalog.is_err());
    }

    #[test]
    fn query_catalogue_validates_filter_roles_once() {
        FILTER_ROLE_VALIDATIONS.with(|count| count.set(0));
        let catalogue =
            two_root_catalog(AiGraphqlQueryCapabilityOptions::default()).expect("catalogue");
        assert_eq!(catalogue.capabilities().count(), 2);
        assert_eq!(FILTER_ROLE_VALIDATIONS.with(std::cell::Cell::get), 1);
    }

    fn catalog() -> AiGraphqlQueryCapabilityCatalog {
        let sdl = query_sdl();
        AiGraphqlQueryCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &sdl,
            &semantic_catalog(),
            AiGraphqlQueryCapabilityLimits::default(),
        )
        .expect("automatic query capabilities compile")
    }

    fn aggregate_semantic_catalog() -> GraphqlSemanticCatalog {
        aggregate_semantic_catalog_bound("groupLimit")
    }

    fn aggregate_semantic_catalog_bound(bound_name: &'static str) -> GraphqlSemanticCatalog {
        let mut base = semantic_catalog();
        base.entities.push(GraphqlEntitySemanticMetadata {
            generated_input_members: Vec::new(),
            entity_name: "RestrictedLedger".to_owned(),
            description: "An unrelated restricted aggregate entity.".to_owned(),
            default_classification: GraphqlSemanticClassification::Restricted,
            fields: vec![scalar_field(
                "restrictedTotal",
                GraphqlSemanticClassification::Restricted,
                GraphqlSemanticExport::Exportable,
            )]
            .into_boxed_slice(),
            label_fields: Vec::new(),
            record_version: None,
        });
        let generated = GeneratedGraphqlOperationDescriptor::generated(
            "tests::Parent",
            "Parent",
            "not_transportable",
            "sqlite",
            GraphqlOperationKind::Query,
            GeneratedGraphqlOperationCategory::Aggregate,
            "ParentAggregate",
            vec![
                GraphqlOperationArgumentDescriptor::generated_with_description(
                    bound_name,
                    "Positive maximum result groups.",
                    "i32",
                    "Int!",
                ),
                GraphqlOperationArgumentDescriptor::generated_with_description(
                    "groupBy",
                    "Reviewed aggregate grouping fields.",
                    "Vec<String>",
                    "[String!]!",
                ),
                GraphqlOperationArgumentDescriptor::generated_with_description(
                    "metrics",
                    "Reviewed aggregate metric expressions.",
                    "Vec<ParentAggregateMetricInput>",
                    "[ParentAggregateMetricInput!]!",
                ),
            ],
            "Vec<AggregateRow>",
            "[AggregateRow!]!",
            "aggregate-test-v1",
        );
        let generated: &'static [GeneratedGraphqlOperationDescriptor] =
            Box::leak(vec![generated].into_boxed_slice());
        GraphqlSemanticCatalog::compose_with_custom(
            base.entities,
            &GraphqlOperationCatalog::compose([(generated, false, false)]),
            base.operations.into_iter().filter(|operation| {
                operation.source
                    == graphql_orm_operation_catalog::GraphqlSemanticOperationSource::Custom
            }),
        )
        .expect("aggregate semantic catalogue")
    }

    fn mutation_semantic_catalog() -> GraphqlSemanticCatalog {
        let base = semantic_catalog();
        let mutation = |field_name: &str,
                        policy: AiMutationExecutionPolicy,
                        argument_name: &str,
                        argument_type: GraphqlSemanticTypeRef,
                        nullable_result: bool| {
            GraphqlSemanticOperationDescriptor::custom(
                GraphqlOperationKind::Mutation,
                field_name,
                format!("Execute the reviewed {field_name} mutation."),
                vec![GraphqlSemanticArgumentDescriptor {
                    graphql_name: argument_name.to_owned(),
                    description: format!("Reviewed {argument_name} value."),
                    type_ref: argument_type,
                }],
                GraphqlSemanticTypeRef::named(
                    "Parent",
                    GraphqlSemanticTypeKind::Object,
                    nullable_result,
                ),
                true,
            )
            .expect("custom mutation is valid")
            .with_ai_mutation_execution(policy)
            .expect("mutation policy is valid")
        };
        let hidden = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Mutation,
            "HiddenMutation",
            "Execute one structurally non-exportable mutation.",
            Vec::new(),
            named("String", false),
            true,
        )
        .expect("hidden mutation defaults fail-safe")
        .with_ai_mutation_execution(AiMutationExecutionPolicy::Automatic)
        .expect("hidden mutation policy is valid");
        GraphqlSemanticCatalog::compose_with_custom(
            base.entities,
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            [
                mutation(
                    "CreateParent",
                    AiMutationExecutionPolicy::Automatic,
                    "input",
                    GraphqlSemanticTypeRef::named(
                        "ParentMutationInput",
                        GraphqlSemanticTypeKind::Object,
                        false,
                    ),
                    false,
                ),
                mutation(
                    "UpdateParent",
                    AiMutationExecutionPolicy::ApprovalRequired,
                    "input",
                    GraphqlSemanticTypeRef::named(
                        "ParentMutationInput",
                        GraphqlSemanticTypeKind::Object,
                        false,
                    ),
                    false,
                ),
                mutation(
                    "DeleteParent",
                    AiMutationExecutionPolicy::Prohibited,
                    "id",
                    named("ID", false),
                    true,
                ),
                hidden,
            ],
        )
        .expect("mutation semantic catalogue validates")
    }

    fn subscription_semantic_catalog(
        replay_mode: GraphqlSubscriptionReplayMode,
    ) -> GraphqlSemanticCatalog {
        let base = semantic_catalog();
        let subscription = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Subscription,
            "ParentChanged",
            "Observe reviewed parent changes.",
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "id".to_owned(),
                description: "Optional public parent identity.".to_owned(),
                type_ref: named("ID", true),
            }],
            GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .expect("subscription semantics")
        .with_subscription_observation(GraphqlSubscriptionObservationDescriptor {
            replay_mode,
            maximum_duration_seconds: Some(120),
            maximum_events: Some(20),
            condition_fields: vec![GraphqlSubscriptionConditionField {
                field_name: "id".to_owned(),
                operators: vec![GraphqlSubscriptionConditionOperator::Equal],
            }],
        })
        .expect("observation semantics");
        let hidden = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Subscription,
            "HiddenTick",
            "Observe one structurally non-exportable status tick.",
            Vec::new(),
            named("String", false),
            true,
        )
        .expect("hidden subscription defaults fail-safe")
        .with_subscription_observation(GraphqlSubscriptionObservationDescriptor {
            replay_mode: GraphqlSubscriptionReplayMode::ReplayThenLive,
            maximum_duration_seconds: Some(120),
            maximum_events: Some(20),
            condition_fields: Vec::new(),
        })
        .expect("hidden observation semantics");
        GraphqlSemanticCatalog::compose_with_custom(
            base.entities,
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            base.operations.into_iter().chain([subscription, hidden]),
        )
        .expect("subscription semantic catalogue")
    }

    fn subscription_sdl() -> String {
        query_sdl().replace(
            "schema { query: Query }",
            "schema { query: Query, subscription: Subscription }\n        type Subscription { ParentChanged(id: ID): Parent!, HiddenTick: String! }",
        )
    }

    #[test]
    fn compiles_exact_nested_query_and_disclosure_from_semantics() {
        let catalog = catalog();
        assert_eq!(catalog.capabilities().count(), 1);
        let capability = catalog.capabilities().next().expect("query capability");
        let encoded_schema = serde_json::to_string(capability.argument_schema()).expect("schema");
        assert!(encoded_schema.contains("Bounded related child records."));
        assert!(!encoded_schema.contains("credential"));

        let compiled = capability
            .compile(json!({
                "arguments": { "id": "parent-1" },
                "fields": { "id": true, "name": true },
                "relationships": {
                    "children": {
                        "arguments": {},
                        "fields": { "id": true, "label": true },
                        "relationships": {},
                        "maximumItems": 2
                    }
                }
            }))
            .expect("closed nested query compiles");
        assert!(
            compiled
                .descriptor()
                .document
                .contains("ReadParent(id: $v0)")
        );
        assert!(
            compiled
                .descriptor()
                .document
                .contains("children(page: $v1) { edges { node { id label } } }")
        );
        assert_eq!(compiled.variables()["v0"], json!("parent-1"));
        assert_eq!(compiled.variables()["v1"]["limit"], json!(2));
        assert!(
            compiled
                .descriptor()
                .graphql_contract
                .as_ref()
                .expect("contract")
                .semantic_operation()
                .is_some()
        );
        assert_eq!(
            compiled.descriptor().maximum_classification,
            DataClassification::Confidential
        );
        compiled
            .disclosure_schema()
            .evaluate(&json!({
                "ReadParent": {
                    "id": "parent-1",
                    "name": "Reviewed",
                    "children": {
                        "edges": [
                            { "node": { "id": "child-1", "label": "First" } },
                            { "node": { "id": "child-2", "label": "Second" } }
                        ]
                    }
                }
            }))
            .expect("exact selected result discloses");
    }

    #[test]
    fn compact_paths_compile_the_same_nested_query_without_recursive_schema() {
        let catalog = catalog();
        let capability = catalog.capabilities().next().expect("query capability");
        let compact_schema =
            serde_json::to_string(capability.compact_argument_schema()).expect("compact schema");
        assert!(compact_schema.len() < 64 * 1024);
        assert!(compact_schema.contains("children.label"));
        assert!(compact_schema.contains("Bounded related child records."));
        assert!(!compact_schema.contains("credential"));
        assert_eq!(
            capability
                .compact_argument_schema()
                .pointer("/properties/selections/items/type"),
            Some(&json!("string"))
        );
        assert!(
            capability
                .compact_argument_schema()
                .pointer("/properties/selections/items/enum")
                .is_some()
        );
        assert!(
            capability
                .compact_argument_schema()
                .pointer("/properties/selections/items/oneOf")
                .is_none()
        );
        let compiled = capability
            .compile_compact(json!({
                "arguments": {"id": "parent-1"},
                "selections": ["id", "name", "children.id", "children.label"],
                "relationshipArguments": {"children": {}},
                "relationshipMaximumItems": {"children": 2}
            }))
            .expect("compact query compiles");
        assert!(
            compiled
                .descriptor()
                .document
                .contains("children(page: $v1) { edges { node { id label } } }")
        );
        assert_eq!(compiled.variables()["v1"]["limit"], json!(2));
    }

    #[test]
    fn relationship_argument_projection_can_be_disabled_without_losing_deep_reads() {
        let catalog = AiGraphqlQueryCapabilityCatalog::compile_with_options(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &query_sdl(),
            &semantic_catalog(),
            AiGraphqlQueryCapabilityLimits::default(),
            AiGraphqlQueryCapabilityOptions::new(0).expect("argument policy"),
        )
        .expect("bounded capability");
        let capability = catalog.capabilities().next().expect("query capability");
        assert_eq!(
            capability
                .compact_argument_schema()
                .pointer("/properties/relationshipArguments/properties"),
            Some(&json!({}))
        );
        assert!(
            capability
                .compact_argument_schema()
                .pointer("/properties/relationshipMaximumItems/properties/children")
                .is_some()
        );
        assert!(
            capability
                .compact_argument_schema()
                .pointer("/properties/selections/items/enum")
                .and_then(Value::as_array)
                .is_some_and(|paths| paths.contains(&json!("children.label")))
        );

        let plan = json!({
            "arguments": {"id": "parent-1"},
            "selections": ["id", "children.id", "children.label"],
            "relationshipArguments": {},
            "relationshipMaximumItems": {"children": 2}
        });
        assert!(
            jsonschema::validator_for(capability.compact_argument_schema())
                .expect("provider schema")
                .is_valid(&plan)
        );
        let compiled = capability
            .compile_compact(plan)
            .expect("deep query without relationship arguments");
        assert!(
            compiled
                .descriptor()
                .document
                .contains("children(page: $v1) { edges { node { id label } } }")
        );
        assert_eq!(compiled.variables()["v1"]["limit"], json!(2));
    }

    #[test]
    fn relationship_argument_projection_rejects_excessive_depth() {
        let decoded = serde_json::from_value::<AiGraphqlQueryCapabilityOptions>(json!({
            "maximumRelationshipArgumentDepth": 0
        }))
        .expect("valid serialized projection policy");
        assert_eq!(decoded.maximum_relationship_argument_depth(), 0);
        assert!(matches!(
            AiGraphqlQueryCapabilityOptions::new(9),
            Err(AiError::InvalidConfiguration(_))
        ));
        assert!(
            serde_json::from_value::<AiGraphqlQueryCapabilityOptions>(json!({
                "maximumRelationshipArgumentDepth": 9
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<AiGraphqlQueryCapabilityOptions>(json!({
                "maximumRelationshipArgumentDepth": 0,
                "unexpected": true
            }))
            .is_err()
        );
    }

    #[test]
    fn compact_selection_allowlist_stays_within_provider_limits_for_wide_graphs() {
        const LEVELS: usize = 4;
        const RELATIONSHIPS_PER_LEVEL: usize = 5;
        const SCALARS_PER_ENTITY: usize = 16;

        let mut sdl = String::from("schema { query: Query }\ntype Query { ReadRoot: Level0! }\n");
        let mut entities = Vec::new();
        for level in 0..LEVELS {
            let entity_name = format!("Level{level}");
            sdl.push_str(&format!("type {entity_name} {{\n"));
            let mut fields = Vec::new();
            for scalar in 0..SCALARS_PER_ENTITY {
                let name = format!("value{scalar}");
                sdl.push_str(&format!("  {name}: String!\n"));
                let mut field = scalar_field(
                    &name,
                    GraphqlSemanticClassification::Internal,
                    GraphqlSemanticExport::Exportable,
                );
                field.description = format!("Public {name} value. {}", "x".repeat(900));
                fields.push(field);
            }
            if level + 1 < LEVELS {
                for relationship in 0..RELATIONSHIPS_PER_LEVEL {
                    let field_name = format!("related{relationship}");
                    let target = format!("Level{}", level + 1);
                    sdl.push_str(&format!("  {field_name}: {target}!\n"));
                    fields.push(GraphqlSemanticFieldMetadata {
                        field_name,
                        description: "A related public record.".to_owned(),
                        type_ref: GraphqlSemanticTypeRef::named(
                            &target,
                            GraphqlSemanticTypeKind::Object,
                            false,
                        ),
                        selectable: true,
                        filter_operators: Vec::new(),
                        filter_input: None,
                        sortable: false,
                        groupable: false,
                        aggregate_operators: Vec::new(),
                        aggregate_value_kind: None,
                        relationship: Some(GraphqlSemanticRelationshipDescriptor {
                            target,
                            cardinality: GraphqlSemanticRelationshipCardinality::One,
                            arguments: Vec::new(),
                            collection_bound: None,
                        }),
                        classification: GraphqlSemanticClassification::Internal,
                        export: GraphqlSemanticExport::Exportable,
                        has_field_policy: false,
                    });
                }
            }
            sdl.push_str("}\n");
            entities.push(GraphqlEntitySemanticMetadata {
                generated_input_members: Vec::new(),
                entity_name,
                description: "One public graph level.".to_owned(),
                default_classification: GraphqlSemanticClassification::Internal,
                fields: fields.into_boxed_slice(),
                label_fields: Vec::new(),
                record_version: None,
            });
        }
        let operation = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Query,
            "ReadRoot",
            "Read the bounded public graph root.",
            Vec::new(),
            GraphqlSemanticTypeRef::named("Level0", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .expect("query semantics");
        let semantics = GraphqlSemanticCatalog::compose_with_custom(
            entities,
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            [operation],
        )
        .expect("wide semantic graph");

        let capabilities = AiGraphqlQueryCapabilityCatalog::compile(
            "wide",
            GraphqlExecutionTargetId::parse("wide.graphql").expect("target"),
            &sdl,
            &semantics,
            AiGraphqlQueryCapabilityLimits::default(),
        )
        .expect("wide graph must retain a provider-sized compact contract");
        let capability = capabilities.capabilities().next().expect("capability");
        let compact = serde_json::to_vec(capability.compact_argument_schema()).expect("schema");
        assert!(compact.len() < MAXIMUM_PROVIDER_SCHEMA_BYTES);
        assert!(
            serde_json::to_vec(capability.argument_schema())
                .expect("execution schema")
                .len()
                > MAXIMUM_PROVIDER_SCHEMA_BYTES
        );
        let paths = capability
            .compact_argument_schema()
            .pointer("/properties/selections/items/enum")
            .and_then(Value::as_array)
            .expect("closed selection allowlist");
        assert_eq!(paths.len(), 2_496);
        assert!(paths.contains(&json!("related4.related4.related4.value15")));
    }

    #[test]
    fn larger_opt_in_total_budget_admits_bounded_nested_records() {
        let mut semantics = semantic_catalog();
        let parent = semantics
            .entities
            .iter_mut()
            .find(|entity| entity.entity_name == "Parent")
            .unwrap();
        let children = parent
            .fields
            .iter_mut()
            .find(|field| field.field_name == "children")
            .unwrap();
        children.type_ref = GraphqlSemanticTypeRef::list(
            false,
            Some(10_000),
            GraphqlSemanticTypeRef::named("Child", GraphqlSemanticTypeKind::Object, false),
        );
        let semantics = GraphqlSemanticCatalog::compose_with_custom(
            semantics.entities,
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            semantics.operations,
        )
        .unwrap();
        let plan = json!({
            "arguments": {"id": "parent-1"},
            "selections": ["id", "children.id"],
            "relationshipArguments": {"children": {}},
            "relationshipMaximumItems": {"children": 10_000}
        });
        for maximum_records in [10_000, 100_000] {
            let limits = AiGraphqlQueryCapabilityLimits::new(
                4,
                64,
                64,
                8,
                4096,
                10_000,
                maximum_records,
                4 * 1024 * 1024,
                1024,
                16 * 1024 * 1024,
            )
            .unwrap();
            let catalogue = AiGraphqlQueryCapabilityCatalog::compile(
                "inventory",
                GraphqlExecutionTargetId::parse("inventory.graphql").unwrap(),
                &query_sdl(),
                &semantics,
                limits,
            )
            .unwrap();
            let capability = catalogue.capabilities().next().unwrap();
            let result = capability.compile_compact_correctable(plan.clone());
            if maximum_records == 10_000 {
                assert_eq!(
                    result.unwrap_err().code,
                    AiGraphqlQueryPlanFailureCode::ResultBudgetExceeded
                );
            } else {
                let compiled = result.expect(
                    "explicit larger total permits independently bounded nested collections",
                );
                assert!(
                    compiled
                        .disclosure_schema()
                        .maximum_graphql_record_count()
                        .unwrap()
                        > 10_000
                );
                assert_eq!(
                    compiled.descriptor().maximum_result_records,
                    maximum_records
                );
                assert_eq!(compiled.descriptor().maximum_result_bytes, 4 * 1024 * 1024);
            }
        }
        assert!(
            AiGraphqlQueryCapabilityLimits::new(
                4,
                64,
                64,
                8,
                4096,
                10_000,
                100_001,
                4 * 1024 * 1024,
                1024,
                16 * 1024 * 1024
            )
            .is_err()
        );
        assert_eq!(
            AiGraphqlQueryCapabilityLimits::default().maximum_result_records,
            100
        );
    }

    #[test]
    fn compact_cross_field_budget_failure_returns_a_correction_envelope() {
        let sdl = query_sdl();
        let catalogue = AiGraphqlQueryCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &sdl,
            &semantic_catalog(),
            AiGraphqlQueryCapabilityLimits {
                maximum_result_records: 2,
                ..AiGraphqlQueryCapabilityLimits::default()
            },
        )
        .expect("capability");
        let capability = catalogue.capabilities().next().expect("query capability");
        let plan = json!({
            "arguments": {"id": "parent-1"},
            "selections": ["id", "children.id"],
            "relationshipArguments": {"children": {}},
            "relationshipMaximumItems": {"children": 2}
        });
        assert!(
            jsonschema::validator_for(capability.compact_argument_schema())
                .expect("schema")
                .is_valid(&plan)
        );
        let correction = capability
            .compile_compact_correctable(plan)
            .expect_err("aggregate record budget must remain authoritative");
        assert_eq!(
            correction.code,
            AiGraphqlQueryPlanFailureCode::ResultBudgetExceeded
        );
        assert_eq!(correction.maximum_result_records, 2);
    }

    #[test]
    fn hidden_unknown_unbounded_and_tampered_plans_fail_closed() {
        let catalog = catalog();
        let capability = catalog.capabilities().next().expect("query capability");
        for plan in [
            json!({
                "arguments": { "id": "parent-1" },
                "fields": { "credential": true },
                "relationships": {}
            }),
            json!({
                "arguments": { "id": "parent-1" },
                "fields": { "unknown": true },
                "relationships": {}
            }),
            json!({
                "arguments": { "id": "parent-1" },
                "fields": { "id": true },
                "relationships": {
                    "children": {
                        "arguments": {}, "fields": { "id": true }, "relationships": {}
                    }
                }
            }),
            json!({
                "arguments": { "id": "parent-1", "extra": true },
                "fields": { "id": true },
                "relationships": {}
            }),
        ] {
            assert!(matches!(
                capability.compile(plan),
                Err(AiError::InvalidInput(_))
            ));
        }
    }

    #[test]
    fn identity_and_compilation_are_deterministic_and_schema_bound() {
        let first = catalog();
        let second = catalog();
        assert_eq!(first.fingerprint(), second.fingerprint());
        let first_capability = first.capabilities().next().expect("first capability");
        let second_capability = second.capabilities().next().expect("second capability");
        assert_eq!(first_capability.id(), second_capability.id());
        assert_eq!(
            first_capability.fingerprint(),
            second_capability.fingerprint()
        );
        let plan = json!({
            "arguments": { "id": "parent-1" },
            "fields": { "id": true },
            "relationships": {}
        });
        let first_query = first_capability.compile(plan.clone()).expect("first query");
        let second_query = second_capability.compile(plan).expect("second query");
        assert_eq!(
            first_query.plan_fingerprint(),
            second_query.plan_fingerprint()
        );
        assert_eq!(first_query.descriptor(), second_query.descriptor());
    }

    fn input_collision_name(name: &str, pascal: bool) -> String {
        if pascal {
            name.to_owned()
        } else {
            format!("{}{}", name[..1].to_ascii_lowercase(), &name[1..])
        }
    }

    fn collision_filter_input(
        pascal: bool,
    ) -> graphql_orm_operation_catalog::GraphqlSemanticFilterInputMetadata {
        use graphql_orm_operation_catalog::{
            GraphqlSemanticFilterInputMetadata, GraphqlSemanticFilterInputOperator,
            GraphqlSemanticFilterOperator,
        };
        GraphqlSemanticFilterInputMetadata::new(
            GraphqlSemanticTypeRef::named(
                "StringFilterInput",
                GraphqlSemanticTypeKind::Object,
                true,
            ),
            named("String", false),
            vec![
                GraphqlSemanticFilterInputOperator {
                    graphql_name: input_collision_name("Eq", pascal),
                    operator: GraphqlSemanticFilterOperator::Equal,
                    operand_type: named("String", true),
                },
                GraphqlSemanticFilterInputOperator {
                    graphql_name: input_collision_name("IsNull", pascal),
                    operator: GraphqlSemanticFilterOperator::IsNull,
                    operand_type: named("Boolean", true),
                },
            ],
            Vec::new(),
        )
        .unwrap()
    }

    // Finished SDL with the generated Where/OrderBy/Page/connection shapes.
    // No database, framework patch, or consumer-authored catalogue filtering.
    fn input_collision_fixture(pascal: bool) -> (String, GraphqlSemanticCatalog) {
        let mut sdl = r#"
            schema { query: Query }
            type Query {
                Subscriptions(@Where@: SubscriptionWhereInput,
                    @OrderBy@: [SubscriptionOrderByInput!], @Page@: PageInput): SubscriptionConnection!
            }
            type SubscriptionConnection { @Edges@: [SubscriptionEdge!]! }
            type SubscriptionEdge { @Node@: Subscription! }
            type Subscription {
                @Id@: String!, @Name@: String!, @CustomerId@: String!, @PlanName@: String!
                @CustomerEmail@: String!, @CustomerName@: String!, @Secret@: String!
                @Customer@: Customer
            }
            type Customer { @Id@: String! }
            type SubscriptionWhere { @CustomerId@: String! }
            input SubscriptionWhereInput {
                @Id@: StringFilterInput, @CustomerId@: StringFilterInput
                @CustomerEmail@: StringFilterInput, @CustomerName@: StringFilterInput
                @Secret@: StringFilterInput
                @And@: [SubscriptionWhereInput!], @Or@: [SubscriptionWhereInput!]
                @Not@: SubscriptionWhereInput
            }
            input CustomerWhereInput { @Id@: StringFilterInput }
            input SubscriptionOrderByInput {
                @CustomerId@: OrderDirection, @CustomerEmail@: OrderDirection
            }
            input StringFilterInput { @Eq@: String, @IsNull@: Boolean }
            input PageInput { @Limit@: Int, @Offset@: Int }
            enum OrderDirection { ASC DESC }
        "#
        .to_owned();
        for name in [
            "Where",
            "OrderBy",
            "Page",
            "Edges",
            "Node",
            "Id",
            "Name",
            "CustomerId",
            "PlanName",
            "CustomerEmail",
            "CustomerName",
            "Secret",
            "Customer",
            "CustomerSome",
            "CustomerIsNull",
            "CustomerCount",
            "And",
            "Or",
            "Not",
            "Eq",
            "IsNull",
            "Limit",
            "Offset",
        ] {
            sdl = sdl.replace(&format!("@{name}@"), &input_collision_name(name, pascal));
        }
        let mut fields = Vec::new();
        for name in [
            "Id",
            "Name",
            "CustomerId",
            "PlanName",
            "CustomerEmail",
            "CustomerName",
            "Secret",
        ] {
            let private = matches!(name, "CustomerEmail" | "CustomerName" | "Secret");
            let mut field = scalar_field(
                &input_collision_name(name, pascal),
                if name == "Secret" {
                    GraphqlSemanticClassification::Secret
                } else {
                    GraphqlSemanticClassification::Internal
                },
                if private {
                    GraphqlSemanticExport::NeverExport
                } else {
                    GraphqlSemanticExport::Exportable
                },
            );
            if !matches!(name, "Name" | "PlanName") {
                field.filter_input = Some(collision_filter_input(pascal));
                field.filter_operators = vec![
                    graphql_orm_operation_catalog::GraphqlSemanticFilterOperator::Equal,
                    graphql_orm_operation_catalog::GraphqlSemanticFilterOperator::IsNull,
                ];
            }
            field.sortable = true;
            fields.push(field);
        }
        fields.push(GraphqlSemanticFieldMetadata {
            field_name: input_collision_name("Customer", pascal),
            description: "Private customer relationship.".to_owned(),
            type_ref: GraphqlSemanticTypeRef::named(
                "Customer",
                GraphqlSemanticTypeKind::Object,
                true,
            ),
            selectable: true,
            filter_operators: Vec::new(),
            filter_input: None,
            sortable: false,
            groupable: false,
            aggregate_operators: Vec::new(),
            aggregate_value_kind: None,
            relationship: Some(GraphqlSemanticRelationshipDescriptor {
                target: "Customer".to_owned(),
                cardinality: GraphqlSemanticRelationshipCardinality::One,
                arguments: Vec::new(),
                collection_bound: None,
            }),
            classification: GraphqlSemanticClassification::Internal,
            export: GraphqlSemanticExport::NeverExport,
            has_field_policy: true,
        });
        let entity =
            |name: &str, fields: Vec<GraphqlSemanticFieldMetadata>| GraphqlEntitySemanticMetadata {
                generated_input_members: Vec::new(),
                entity_name: name.to_owned(),
                description: format!("Reviewed {name} record."),
                default_classification: GraphqlSemanticClassification::Internal,
                fields: fields.into_boxed_slice(),
                label_fields: Vec::new(),
                record_version: None,
            };
        let operation = generated_root(
            "Subscription",
            GraphqlOperationKind::Query,
            "Subscriptions",
            "Read one bounded subscription page.",
            [
                (
                    "Where",
                    GraphqlSemanticTypeRef::named(
                        "SubscriptionWhereInput",
                        GraphqlSemanticTypeKind::Object,
                        true,
                    ),
                ),
                (
                    "OrderBy",
                    GraphqlSemanticTypeRef::list(
                        true,
                        None,
                        GraphqlSemanticTypeRef::named(
                            "SubscriptionOrderByInput",
                            GraphqlSemanticTypeKind::Object,
                            false,
                        ),
                    ),
                ),
                (
                    "Page",
                    GraphqlSemanticTypeRef::named(
                        "PageInput",
                        GraphqlSemanticTypeKind::Object,
                        true,
                    ),
                ),
            ]
            .into_iter()
            .map(|(name, type_ref)| GraphqlSemanticArgumentDescriptor {
                graphql_name: input_collision_name(name, pascal),
                description: format!("Typed {name} argument."),
                type_ref,
            })
            .collect(),
            GraphqlSemanticTypeRef::named(
                "SubscriptionConnection",
                GraphqlSemanticTypeKind::Object,
                false,
            ),
            true,
        )
        .expect("subscription list semantics");
        let mut customer_id = scalar_field(
            &input_collision_name("Id", pascal),
            GraphqlSemanticClassification::Internal,
            GraphqlSemanticExport::Exportable,
        );
        customer_id.filter_input = Some(collision_filter_input(pascal));
        customer_id.filter_operators = vec![
            graphql_orm_operation_catalog::GraphqlSemanticFilterOperator::Equal,
            graphql_orm_operation_catalog::GraphqlSemanticFilterOperator::IsNull,
        ];
        let semantics = GraphqlSemanticCatalog::compose_with_custom(
            [
                entity("Subscription", fields),
                entity("Customer", vec![customer_id]),
                // A longer entity prefix must not steal SubscriptionWhereInput.
                entity(
                    "SubscriptionWhere",
                    vec![scalar_field(
                        &input_collision_name("CustomerId", pascal),
                        GraphqlSemanticClassification::Internal,
                        GraphqlSemanticExport::NeverExport,
                    )],
                ),
            ],
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            [operation],
        )
        .expect("input collision semantics");
        (sdl, semantics)
    }

    fn input_collision_capabilities(
        sdl: &str,
        semantics: &GraphqlSemanticCatalog,
    ) -> AiGraphqlQueryCapabilityCatalog {
        AiGraphqlQueryCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            sdl,
            semantics,
            AiGraphqlQueryCapabilityLimits::default(),
        )
        .expect("input collision capabilities")
    }

    fn input_collision_capabilities_with(
        sdl: &str,
        semantics: &GraphqlSemanticCatalog,
        disclosure: AiCustomInputDisclosure,
    ) -> Result<AiGraphqlQueryCapabilityCatalog, AiError> {
        AiGraphqlQueryCapabilityCatalog::compile_with_options(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            sdl,
            semantics,
            AiGraphqlQueryCapabilityLimits::default(),
            AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(disclosure),
        )
    }

    #[test]
    fn keyset_page_provenance_preserves_capability_fingerprints_and_custom_disclosure() {
        let (sdl, base) = input_collision_fixture(false);
        let sdl = sdl.replace(
            "type Query {",
            "type Query {
                SubscriptionsKeyset(Page: KeysetPageInput!): SubscriptionConnection!
                LookupSubscription(criteria: KeysetPageInput!): Subscription!
             ",
        ) + "\ninput KeysetPageInput { after: String, limit: Int, includeTotalCount: Boolean! = false }";
        let keyset_type = GraphqlSemanticTypeRef::named(
            "KeysetPageInput",
            GraphqlSemanticTypeKind::Object,
            false,
        );
        let argument = |name: &str| GraphqlSemanticArgumentDescriptor {
            graphql_name: name.to_owned(),
            description: "Page settings.".to_owned(),
            type_ref: keyset_type.clone(),
        };
        let keyset = GraphqlSemanticOperationDescriptor::generated(
            GraphqlOperationKind::Query,
            GeneratedGraphqlOperationCategory::KeysetList,
            "Subscription",
            "SubscriptionsKeyset",
            "Read a bounded keyset page.",
            vec![argument("Page")],
            GraphqlSemanticTypeRef::named(
                "SubscriptionConnection",
                GraphqlSemanticTypeKind::Object,
                false,
            ),
            true,
        )
        .unwrap();
        let custom = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Query,
            "LookupSubscription",
            "Read a matching subscription.",
            vec![argument("criteria")],
            GraphqlSemanticTypeRef::named("Subscription", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .unwrap();
        let semantics = GraphqlSemanticCatalog::compose_descriptors(
            base.entities,
            base.operations.into_iter().chain([keyset, custom]),
        )
        .unwrap();
        let catalog = input_collision_capabilities(&sdl, &semantics);
        let capability = |root| {
            catalog
                .capabilities()
                .find(|capability| capability.field_name() == root)
                .unwrap()
        };
        let offset = capability("Subscriptions");
        let keyset = capability("SubscriptionsKeyset");
        let custom = capability("LookupSubscription");

        // Recorded against the same catalogue and SDL before enabling keyset execution.
        assert_eq!(
            catalog.fingerprint(),
            "9a07bed884292370bc8b29787dce261694183ee5e4ea7f89ffeda4646d8ed922"
        );
        assert_eq!(
            offset.fingerprint(),
            "b8007a33fe106c81c80249b6ea9b0b70fc1d6877045076b875e71f4232b031df"
        );
        assert_eq!(
            keyset.fingerprint(),
            "3bf02694833da0381fb8aef491b877260a59f5a13229855ee6ddbe53c1ffbc53"
        );
        assert_eq!(
            custom.fingerprint(),
            "8f06bd91404a3f0604c8691324f2ee70c619426888bf1e47fb23871185bcf0ab"
        );

        let page_plan = json!({
            "arguments": {},
            "relationshipArguments": {},
            "relationshipMaximumItems": {},
            "selections": ["id"],
            "maximumItems": 2,
        });
        for capability in [offset, keyset] {
            let compiled = capability.compile_compact(page_plan.clone()).unwrap();
            assert_eq!(compiled.variables(), &json!({"v0": {"limit": 2}}));
        }
        let custom_plan = json!({
            "arguments": {"criteria": {}},
            "relationshipArguments": {},
            "relationshipMaximumItems": {},
            "selections": ["id"],
        });
        assert!(custom.compile_compact(custom_plan.clone()).is_ok());
        for field in ["after", "limit", "includeTotalCount"] {
            assert!(
                custom.compact_argument_schema()["properties"]["arguments"]["properties"]
                    ["criteria"]["properties"]
                    .get(field)
                    .is_none()
            );
        }
        let mut denied = custom_plan.clone();
        denied["arguments"]["criteria"] = json!({"limit": 1});
        assert!(custom.compile_compact(denied).is_err());

        let declared = input_collision_capabilities_with(
            &sdl,
            &semantics,
            AiCustomInputDisclosure::new()
                .with_exportable_field("KeysetPageInput", "after")
                .unwrap(),
        )
        .unwrap();
        let custom = declared
            .capabilities()
            .find(|capability| capability.field_name() == "LookupSubscription")
            .unwrap();
        let mut declared_plan = custom_plan;
        declared_plan["arguments"]["criteria"] = json!({"after": "cursor"});
        assert_eq!(
            custom.compile_compact(declared_plan).unwrap().variables(),
            &json!({"v0": {"after": "cursor"}})
        );
    }

    /// The keyset fixture's `SubscriptionsKeyset` root, with `connection` as
    /// the body of `SubscriptionConnection`.
    fn keyset_root_with_connection(connection: &str) -> AiGraphqlQueryCapability {
        let (sdl, base) = input_collision_fixture(false);
        let sdl = sdl
            .replace(
                "type SubscriptionConnection { edges: [SubscriptionEdge!]! }",
                &format!(
                    "type SubscriptionConnection {{ {connection} }}
                     type PageInfo {{ hasNextPage: Boolean!, endCursor: String }}"
                ),
            )
            .replace(
                "type Query {",
                "type Query {
                    SubscriptionsKeyset(page: KeysetPageInput!): SubscriptionConnection!
                 ",
            )
            + "\ninput KeysetPageInput { after: String, limit: Int, includeTotalCount: Boolean! = false }";
        let keyset = GraphqlSemanticOperationDescriptor::generated(
            GraphqlOperationKind::Query,
            GeneratedGraphqlOperationCategory::KeysetList,
            "Subscription",
            "SubscriptionsKeyset",
            "Read a bounded keyset page.",
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "page".to_owned(),
                description: "Page settings.".to_owned(),
                type_ref: GraphqlSemanticTypeRef::named(
                    "KeysetPageInput",
                    GraphqlSemanticTypeKind::Object,
                    false,
                ),
            }],
            GraphqlSemanticTypeRef::named(
                "SubscriptionConnection",
                GraphqlSemanticTypeKind::Object,
                false,
            ),
            true,
        )
        .unwrap();
        let semantics = GraphqlSemanticCatalog::compose_descriptors(
            base.entities,
            base.operations.into_iter().chain([keyset]),
        )
        .unwrap();
        input_collision_capabilities(&sdl, &semantics)
            .capabilities()
            .find(|capability| capability.field_name() == "SubscriptionsKeyset")
            .unwrap()
            .clone()
    }

    #[test]
    fn contract_fingerprint_covers_continuation_and_the_output_route() {
        let continuable =
            keyset_root_with_connection("edges: [SubscriptionEdge!]!, pageInfo: PageInfo!");
        let without_page_info = keyset_root_with_connection("edges: [SubscriptionEdge!]!");
        let renamed_route =
            keyset_root_with_connection("entries: [SubscriptionEdge!]!, pageInfo: PageInfo!");
        assert!(continuable.supports_continuation());
        assert!(!without_page_info.supports_continuation());
        assert!(renamed_route.supports_continuation());
        for changed in [&without_page_info, &renamed_route] {
            // The plan schemas the model is shown are the same; only the
            // resolved continuation or output route differs.
            assert_eq!(changed.argument_schema(), continuable.argument_schema());
            assert_eq!(
                changed.compact_argument_schema(),
                continuable.compact_argument_schema()
            );
            assert_ne!(
                changed.contract_fingerprint(),
                continuable.contract_fingerprint()
            );
        }
        // The same inputs give the same contract.
        assert_eq!(
            keyset_root_with_connection("edges: [SubscriptionEdge!]!, pageInfo: PageInfo!")
                .contract_fingerprint(),
            continuable.contract_fingerprint()
        );
    }

    #[test]
    fn first_id_reads_reuse_validated_semantics_and_match_the_raw_binding() {
        use crate::execution::RAW_SEMANTIC_BINDINGS;

        let (sdl, semantics) = input_collision_fixture(false);
        let offset = input_collision_capabilities(&sdl, &semantics)
            .capabilities()
            .find(|capability| capability.field_name() == "Subscriptions")
            .unwrap()
            .clone();
        let keyset =
            keyset_root_with_connection("edges: [SubscriptionEdge!]!, pageInfo: PageInfo!");
        let plan = json!({
            "arguments": {},
            "relationshipArguments": {},
            "relationshipMaximumItems": {},
            "selections": ["id"],
            "maximumItems": 1,
        });

        for capability in [&offset, &keyset] {
            let paged = capability.supports_continuation();
            RAW_SEMANTIC_BINDINGS.with(|count| count.set(0));
            let compiled = if paged {
                capability.compile_compact_page(plan.clone(), None)
            } else {
                capability.compile_compact(plan.clone())
            }
            .expect("first ID read");
            let raw_binding_calls = RAW_SEMANTIC_BINDINGS.with(std::cell::Cell::get);
            let descriptor = compiled.descriptor();
            let actual = descriptor.graphql_contract.as_ref().unwrap();
            let mut unbound = actual.clone();
            unbound.semantic_operation = None;
            let expected = unbound
                .clone()
                .with_semantic_operation_kind(
                    &capability.semantic_catalog,
                    GraphqlOperationKind::Query,
                    capability.field_name(),
                    &descriptor.document,
                )
                .unwrap();
            assert_eq!(
                serde_json::to_vec(actual).unwrap(),
                serde_json::to_vec(&expected).unwrap(),
            );
            assert_eq!(raw_binding_calls, 0);

            let mut stale = (*capability.semantic_catalog).clone();
            stale.fingerprint = "0".repeat(64);
            assert!(
                unbound
                    .with_semantic_operation_kind(
                        &stale,
                        GraphqlOperationKind::Query,
                        capability.field_name(),
                        &descriptor.document,
                    )
                    .is_err()
            );

            let mut too_many = plan.clone();
            too_many["maximumItems"] = json!(capability.limits.maximum_list_items + 1);
            for invalid in [too_many, json!({ "selections": ["id"] })] {
                let result = if paged {
                    capability.compile_compact_page(invalid, None)
                } else {
                    capability.compile_compact(invalid)
                };
                assert!(result.is_err());
            }
        }
    }

    #[test]
    fn keyset_pages_select_server_page_info_and_take_a_server_cursor() {
        let (sdl, base) = input_collision_fixture(false);
        let sdl = sdl
            .replace(
                "type SubscriptionConnection { edges: [SubscriptionEdge!]! }",
                "type SubscriptionConnection { edges: [SubscriptionEdge!]!, pageInfo: PageInfo! }
                 type PageInfo { hasNextPage: Boolean!, endCursor: String }",
            )
            .replace(
                "type Query {",
                "type Query {
                    SubscriptionsKeyset(page: KeysetPageInput!): SubscriptionConnection!
                 ",
            )
            + "\ninput KeysetPageInput { after: String, limit: Int, includeTotalCount: Boolean! = false }";
        assert!(sdl.contains("pageInfo: PageInfo!"), "{sdl}");
        let keyset = GraphqlSemanticOperationDescriptor::generated(
            GraphqlOperationKind::Query,
            GeneratedGraphqlOperationCategory::KeysetList,
            "Subscription",
            "SubscriptionsKeyset",
            "Read a bounded keyset page.",
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "page".to_owned(),
                description: "Page settings.".to_owned(),
                type_ref: GraphqlSemanticTypeRef::named(
                    "KeysetPageInput",
                    GraphqlSemanticTypeKind::Object,
                    false,
                ),
            }],
            GraphqlSemanticTypeRef::named(
                "SubscriptionConnection",
                GraphqlSemanticTypeKind::Object,
                false,
            ),
            true,
        )
        .unwrap();
        let semantics = GraphqlSemanticCatalog::compose_descriptors(
            base.entities,
            base.operations.into_iter().chain([keyset]),
        )
        .unwrap();
        let catalog = input_collision_capabilities(&sdl, &semantics);
        let capability = |root| {
            catalog
                .capabilities()
                .find(|capability| capability.field_name() == root)
                .unwrap()
        };
        let offset = capability("Subscriptions");
        let keyset = capability("SubscriptionsKeyset");
        assert!(keyset.supports_continuation());
        // An offset page belongs to the model's own arguments.
        assert!(!offset.supports_continuation());

        let plan = json!({
            "arguments": {},
            "relationshipArguments": {},
            "relationshipMaximumItems": {},
            "selections": ["id"],
            "maximumItems": 2,
        });
        let unpaged = keyset.compile_compact(plan.clone()).unwrap();
        assert!(!unpaged.is_page());
        assert!(!unpaged.descriptor().document.contains("pageInfo"));
        let first = keyset.compile_compact_page(plan.clone(), None).unwrap();
        assert!(first.is_page());
        assert!(
            first
                .descriptor()
                .document
                .contains("{ edges { node { id } } pageInfo { hasNextPage endCursor } }"),
            "{}",
            first.descriptor().document
        );
        assert_eq!(first.variables(), &json!({"v0": {"limit": 2}}));
        assert_ne!(first.plan_fingerprint(), unpaged.plan_fingerprint());
        // The page info is server state, not part of the disclosure.
        assert_eq!(
            first.disclosure_schema().fingerprint(),
            unpaged.disclosure_schema().fingerprint()
        );
        let next = keyset
            .compile_compact_page(plan.clone(), Some("cursor-1"))
            .unwrap();
        assert_eq!(
            next.variables(),
            &json!({"v0": {"limit": 2, "after": "cursor-1"}})
        );
        assert_ne!(next.plan_fingerprint(), first.plan_fingerprint());
        // Debug output of a page never carries its server-held cursor.
        assert!(!format!("{next:?}").contains("cursor-1"));
        assert!(format!("{unpaged:?}").contains("limit"));
        for cursor in [
            String::new(),
            "c".repeat(AI_GRAPHQL_QUERY_MAXIMUM_CURSOR_BYTES + 1),
            "cursor\n".to_owned(),
        ] {
            assert!(
                keyset
                    .compile_compact_page(plan.clone(), Some(&cursor))
                    .is_err()
            );
        }
        assert!(offset.compile_compact_page(plan.clone(), None).is_err());
        // The model still cannot address the keyset position.
        let mut supplied = plan.clone();
        supplied["arguments"]["page"] = json!({"after": "cursor-1"});
        assert!(keyset.compile_compact(supplied.clone()).is_err());
        assert!(keyset.compile_compact_page(supplied, None).is_err());

        let node = json!({"node": {"id": "subscription-1"}});
        let mut data = json!({"SubscriptionsKeyset": {
            "edges": [node.clone()],
            "pageInfo": {"hasNextPage": true, "endCursor": "cursor-2"},
        }});
        let page_info = next.take_page_info(&mut data).unwrap().unwrap();
        assert_eq!(page_info.next_cursor(), Some("cursor-2"));
        assert!(!format!("{page_info:?}").contains("cursor-2"));
        assert_eq!(
            data,
            json!({"SubscriptionsKeyset": {"edges": [node.clone()]}})
        );
        next.disclosure_schema()
            .evaluate_graphql_with_record_limit(&data, 10)
            .unwrap();
        // An unpaged query leaves its response alone.
        let mut untouched = data.clone();
        assert_eq!(unpaged.take_page_info(&mut untouched).unwrap(), None);
        assert_eq!(untouched, data);

        let last = |page_info: Value| {
            let mut data = json!({"SubscriptionsKeyset": {"edges": [], "pageInfo": page_info}});
            next.take_page_info(&mut data)
        };
        let end = last(json!({"hasNextPage": false, "endCursor": "cursor-3"}))
            .unwrap()
            .unwrap();
        assert_eq!(end.next_cursor(), None);
        let oversized = last(json!({
            "hasNextPage": true,
            "endCursor": "c".repeat(AI_GRAPHQL_QUERY_MAXIMUM_CURSOR_BYTES + 1),
        }))
        .unwrap()
        .unwrap();
        assert_eq!(oversized.next_cursor(), None);
        for malformed in [
            json!({"hasNextPage": true}),
            json!({"hasNextPage": "yes", "endCursor": null}),
            json!({"hasNextPage": true, "endCursor": 7}),
            json!({"hasNextPage": true, "endCursor": "c", "startCursor": "b"}),
        ] {
            assert!(last(malformed).is_err());
        }
        assert!(
            next.take_page_info(&mut json!({"SubscriptionsKeyset": {"edges": []}}))
                .is_err()
        );
        assert!(next.take_page_info(&mut json!({})).is_err());
        let empty = next
            .take_page_info(&mut json!({"SubscriptionsKeyset": null}))
            .unwrap()
            .unwrap();
        assert!(!empty.has_next_page);
    }

    fn input_collision_plan(pascal: bool) -> Value {
        let selections =
            ["Id", "Name", "CustomerId", "PlanName"].map(|name| input_collision_name(name, pascal));
        json!({
            "arguments": {
                (input_collision_name("Where", pascal)): {
                    (input_collision_name("CustomerId", pascal)): {
                        (input_collision_name("Eq", pascal)): "customer-1"
                    }
                }
            },
            "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": selections,
            "maximumItems": 1
        })
    }

    /// Builds a generated root of `entity`. Fixtures standing in for
    /// generated roots must be generated: a generated-kind input name is
    /// generated only when that entity's generated operations reach it.
    fn generated_root(
        entity: &str,
        kind: GraphqlOperationKind,
        field_name: impl Into<String>,
        description: impl Into<String>,
        arguments: Vec<GraphqlSemanticArgumentDescriptor>,
        result_type: GraphqlSemanticTypeRef,
        has_authorization_policy: bool,
    ) -> Result<
        GraphqlSemanticOperationDescriptor,
        graphql_orm_operation_catalog::GraphqlSemanticError,
    > {
        GraphqlSemanticOperationDescriptor::generated(
            kind,
            GeneratedGraphqlOperationCategory::List,
            entity,
            field_name,
            description,
            arguments,
            result_type,
            has_authorization_policy,
        )
    }

    fn input_collision_recompose(semantics: GraphqlSemanticCatalog) -> GraphqlSemanticCatalog {
        let operations = semantics.operations.into_iter().map(|operation| {
            match operation.generated_entity_name.clone() {
                Some(entity)
                    if operation.source
                        == graphql_orm_operation_catalog::GraphqlSemanticOperationSource::Generated =>
                {
                    generated_root(
                        &entity,
                        operation.kind,
                        operation.field_name,
                        operation.description,
                        operation.arguments,
                        operation.result_type,
                        operation.has_authorization_policy,
                    )
                }
                _ => GraphqlSemanticOperationDescriptor::custom(
                    operation.kind,
                    operation.field_name,
                    operation.description,
                    operation.arguments,
                    operation.result_type,
                    operation.has_authorization_policy,
                ),
            }
            .expect("rebind changed operation arguments")
        });
        GraphqlSemanticCatalog::compose_with_custom(
            semantics.entities,
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            operations,
        )
        .expect("rebound canonical semantics")
    }

    fn input_collision_nested_plan(compact: &Value) -> Value {
        json!({
            "arguments": compact["arguments"],
            "fields": compact["selections"].as_array().unwrap().iter()
                .map(|field| (field.as_str().unwrap().to_owned(), json!(true)))
                .collect::<Map<_, _>>(),
            "relationships": {},
            "maximumItems": compact["maximumItems"]
        })
    }

    fn assert_input_collision_plan_pair(
        capability: &AiGraphqlQueryCapability,
        plan: Value,
        variables: Value,
        document_suffix: &str,
    ) {
        let compact = capability
            .compile_compact(plan.clone())
            .expect("compact plan");
        let nested = capability
            .compile(input_collision_nested_plan(&plan))
            .expect("nested plan");
        for compiled in [&compact, &nested] {
            assert_eq!(compiled.variables(), &variables);
            assert_eq!(
                compiled.descriptor().document,
                format!(
                    "query AiQuery_{}{}",
                    &compiled.plan_fingerprint()[..20],
                    document_suffix
                )
            );
        }
    }

    #[test]
    fn semantic_input_ownership_preserves_declared_keyset_primary_key_order() {
        let (mut sdl, mut semantics) = input_collision_fixture(false);
        sdl = sdl.replace(
            "input SubscriptionOrderByInput {",
            "input SubscriptionOrderByInput { id: OrderDirection,",
        );
        sdl.push_str(
            "\ninput SubscriptionKeysetOrderByInput { id: OrderDirection, \
             customerEmail: OrderDirection }",
        );
        semantics
            .entities
            .iter_mut()
            .find(|entity| entity.entity_name == "Subscription")
            .unwrap()
            .fields
            .iter_mut()
            .find(|field| field.field_name == "id")
            .unwrap()
            .sortable = false;
        // Ordinary OrderBy still requires sortable, even if SDL declares id.
        let ordinary =
            input_collision_capabilities(&sdl, &input_collision_recompose(semantics.clone()));
        let ordinary = ordinary.capabilities().next().unwrap();
        let mut plan = input_collision_plan(false);
        plan["arguments"]["orderBy"] = json!([{ "id": "DESC" }]);
        assert!(ordinary.compile_compact(plan.clone()).is_err());
        assert!(
            ordinary
                .compile(input_collision_nested_plan(&plan))
                .is_err()
        );
        let mut sortable = plan.clone();
        sortable["arguments"]["orderBy"] = json!([{ "customerId": "ASC" }]);
        ordinary
            .compile_compact(sortable)
            .expect("ordinary sortable field");

        sdl = sdl.replace(
            "[SubscriptionOrderByInput!]",
            "[SubscriptionKeysetOrderByInput!]",
        );
        let order = semantics.operations[0]
            .arguments
            .iter_mut()
            .find(|argument| argument.graphql_name == "orderBy")
            .unwrap();
        order.type_ref = GraphqlSemanticTypeRef::list(
            true,
            None,
            GraphqlSemanticTypeRef::named(
                "SubscriptionKeysetOrderByInput",
                GraphqlSemanticTypeKind::Object,
                false,
            ),
        );
        let catalog = input_collision_capabilities(&sdl, &input_collision_recompose(semantics));
        let capability = catalog.capabilities().next().unwrap();
        assert_input_collision_plan_pair(
            capability,
            plan.clone(),
            json!({
                "v0": [{"id": "DESC"}], "v1": {"limit": 1},
                "v2": {"customerId": {"eq": "customer-1"}}
            }),
            "($v0: [SubscriptionKeysetOrderByInput!], $v1: PageInput, $v2: SubscriptionWhereInput) { Subscriptions(orderBy: $v0, page: $v1, where: $v2) { edges { node { id name customerId planName } } } }",
        );
        for denied in ["customerEmail", "unknown", "ID"] {
            let mut invalid = plan.clone();
            invalid["arguments"]["orderBy"] = json!([{ (denied): "DESC" }]);
            assert!(
                capability.compile_compact(invalid.clone()).is_err(),
                "{denied}"
            );
            assert!(
                capability
                    .compile(input_collision_nested_plan(&invalid))
                    .is_err()
            );
        }
    }

    #[test]
    fn semantic_input_ownership_uses_shared_helper_references_not_entity_prefixes() {
        let (mut sdl, mut semantics) = input_collision_fixture(false);
        for entity_name in ["Page", "StringFilter"] {
            sdl.push_str(&format!(
                "\ntype {entity_name} {{ id: String!, title: String! }}"
            ));
            semantics.entities.push(GraphqlEntitySemanticMetadata {
                generated_input_members: Vec::new(),
                entity_name: entity_name.to_owned(),
                description: format!("A real {entity_name} entity, not an input helper."),
                default_classification: GraphqlSemanticClassification::Internal,
                fields: ["id", "title"]
                    .into_iter()
                    .map(|name| {
                        scalar_field(
                            name,
                            GraphqlSemanticClassification::Internal,
                            if name == "title" {
                                GraphqlSemanticExport::NeverExport
                            } else {
                                GraphqlSemanticExport::Exportable
                            },
                        )
                    })
                    .collect::<Vec<_>>()
                    .into_boxed_slice(),
                label_fields: Vec::new(),
                record_version: None,
            });
        }
        let semantics = input_collision_recompose(semantics);
        let catalog = input_collision_capabilities(&sdl, &semantics);
        let capability = catalog.capabilities().next().unwrap();
        let plan = input_collision_plan(false);
        assert_input_collision_plan_pair(
            capability,
            plan.clone(),
            json!({"v0": {"limit": 1}, "v1": {"customerId": {"eq": "customer-1"}}}),
            "($v0: PageInput, $v1: SubscriptionWhereInput) { Subscriptions(page: $v0, where: $v1) { edges { node { id name customerId planName } } } }",
        );
        let mut invalid = plan;
        invalid["arguments"]["where"] = json!({"customerEmail": {"eq": "private"}});
        assert!(capability.compile_compact(invalid).is_err());

        let schema = FinishedSchema::parse(&sdl).unwrap();
        let Some(SchemaType::InputObject(page)) = schema.types.get("PageInput") else {
            panic!("page helper");
        };
        // A helper used as a custom entity input has conflicting provenance;
        // being a page elsewhere must not exempt private custom entity inputs.
        let mut mixed = semantics.clone();
        mixed.operations.push(
            GraphqlSemanticOperationDescriptor::custom(
                GraphqlOperationKind::Mutation,
                "ChangePage",
                "Change an explicitly described Page record.",
                vec![GraphqlSemanticArgumentDescriptor {
                    graphql_name: "input".to_owned(),
                    description: "Entity-owned input, not a pagination argument.".to_owned(),
                    type_ref: GraphqlSemanticTypeRef::named(
                        "PageInput",
                        GraphqlSemanticTypeKind::Object,
                        false,
                    ),
                }],
                GraphqlSemanticTypeRef::named("Page", GraphqlSemanticTypeKind::Object, false),
                true,
            )
            .unwrap(),
        );
        let mixed = input_collision_recompose(mixed);
        assert!(restrict_input_fields(&schema, &mixed, "PageInput", page).is_err());
        // A name that merely resembles a helper is a handwritten input and
        // discloses nothing undeclared.
        assert!(
            restrict_input_fields(&schema, &semantics, "PageSecretInput", page)
                .unwrap()
                .is_empty()
        );

        let mut custom = mixed;
        let operation = custom
            .operations
            .iter_mut()
            .find(|operation| operation.field_name == "ChangePage")
            .unwrap();
        operation.arguments[0].type_ref = GraphqlSemanticTypeRef::named(
            "PageMutationInput",
            GraphqlSemanticTypeKind::Object,
            false,
        );
        let custom = input_collision_recompose(custom);
        let custom_sdl = format!("{sdl}\ninput PageMutationInput {{ id: String, title: String }}");
        let custom_schema = FinishedSchema::parse(&custom_sdl).unwrap();
        let Some(SchemaType::InputObject(custom_fields)) =
            custom_schema.types.get("PageMutationInput")
        else {
            panic!("custom entity input");
        };
        // A handwritten entity-named input is not owned by its name prefix:
        // nothing is disclosed until the host declares the exact field.
        let restricted =
            restrict_input_fields(&custom_schema, &custom, "PageMutationInput", custom_fields)
                .unwrap();
        assert!(restricted.is_empty());
        let declared_schema = custom_schema
            .clone()
            .bind_custom_input_disclosure(
                &AiCustomInputDisclosure::new()
                    .with_exportable_field("PageMutationInput", "id")
                    .unwrap(),
                &custom,
            )
            .unwrap();
        let restricted = restrict_input_fields(
            &declared_schema,
            &custom,
            "PageMutationInput",
            custom_fields,
        )
        .unwrap();
        assert_eq!(
            restricted.keys().map(String::as_str).collect::<Vec<_>>(),
            ["id"]
        );
        let unsafe_sdl = sdl.replace(
            "input PageInput { limit: Int, offset: Int }",
            "input PageInput { limit: Int, offset: Int, secret: String }",
        );
        let unsafe_schema = FinishedSchema::parse(&unsafe_sdl).unwrap();
        let Some(SchemaType::InputObject(unsafe_page)) = unsafe_schema.types.get("PageInput")
        else {
            panic!("modified page input");
        };
        // A shared generated page identity has one canonical contract.
        let error = restrict_input_fields(&unsafe_schema, &semantics, "PageInput", unsafe_page)
            .expect_err("generated page mismatch");
        assert!(error.to_string().contains("PageInput.secret"));
    }

    #[test]
    fn semantic_input_ownership_rejects_transitive_custom_helper_conflicts() {
        for wrapped in [false, true] {
            let lookup_types = if wrapped {
                "input LookupInput { criteria: [LookupCriteriaInput!]! } \
                 input LookupCriteriaInput { criteria: PageInput }"
            } else {
                "input LookupInput { criteria: PageInput }"
            };
            let sdl = format!(
                r#"
                schema {{ query: Query }}
                type Query {{
                    Rows(page: PageInput): RowConnection!
                    GetPage(input: LookupInput!): Page!
                }}
                type RowConnection {{ edges: [RowEdge!]! }}
                type RowEdge {{ node: Row! }}
                type Row {{ id: String! }}
                type Page {{ id: String!, limit: Int! }}
                input PageInput {{ limit: Int, offset: Int }}
                {lookup_types}
                input CycleInput {{ next: CycleInput }}
                input CycleReachInput {{ next: CycleReachInput, criteria: PageInput }}
                "#
            );
            let public_id = || {
                scalar_field(
                    "id",
                    GraphqlSemanticClassification::Internal,
                    GraphqlSemanticExport::Exportable,
                )
            };
            let mut private_limit = scalar_field(
                "limit",
                GraphqlSemanticClassification::Internal,
                GraphqlSemanticExport::NeverExport,
            );
            private_limit.type_ref = named("Int", false);
            let entity = |name: &str, fields: Vec<GraphqlSemanticFieldMetadata>| {
                GraphqlEntitySemanticMetadata {
                    generated_input_members: Vec::new(),
                    entity_name: name.to_owned(),
                    description: format!("Reviewed {name} record."),
                    default_classification: GraphqlSemanticClassification::Internal,
                    fields: fields.into_boxed_slice(),
                    label_fields: Vec::new(),
                    record_version: None,
                }
            };
            let argument =
                |name: &str, ty: &str, nullable: bool| GraphqlSemanticArgumentDescriptor {
                    graphql_name: name.to_owned(),
                    description: format!("Typed {name} argument."),
                    type_ref: GraphqlSemanticTypeRef::named(
                        ty,
                        GraphqlSemanticTypeKind::Object,
                        nullable,
                    ),
                };
            let operation = |name: &str, argument, result: &str| {
                let arguments = vec![argument];
                let result =
                    GraphqlSemanticTypeRef::named(result, GraphqlSemanticTypeKind::Object, false);
                let description = format!("Read the reviewed {name} result.");
                if name == "Rows" {
                    generated_root(
                        "Row",
                        GraphqlOperationKind::Query,
                        name,
                        description,
                        arguments,
                        result,
                        true,
                    )
                } else {
                    GraphqlSemanticOperationDescriptor::custom(
                        GraphqlOperationKind::Query,
                        name,
                        description,
                        arguments,
                        result,
                        true,
                    )
                }
                .unwrap()
            };
            let semantics = GraphqlSemanticCatalog::compose_with_custom(
                [
                    entity("Row", vec![public_id()]),
                    entity("Page", vec![public_id(), private_limit]),
                ],
                &GraphqlOperationCatalog::compose(std::iter::empty()),
                [
                    operation("Rows", argument("page", "PageInput", true), "RowConnection"),
                    operation("GetPage", argument("input", "LookupInput", false), "Page"),
                ],
            )
            .unwrap();
            // Handwritten lookup inputs disclose only declared fields. The
            // private declaration admits the lookup wrappers but not the page
            // limit; the public declaration adds the limit.
            let private_disclosure = if wrapped {
                AiCustomInputDisclosure::new()
                    .with_exportable_field("LookupInput", "criteria")
                    .unwrap()
                    .with_exportable_field("LookupCriteriaInput", "criteria")
                    .unwrap()
            } else {
                AiCustomInputDisclosure::new()
                    .with_exportable_field("LookupInput", "criteria")
                    .unwrap()
            };
            let public_disclosure = private_disclosure
                .clone()
                .with_exportable_field("PageInput", "limit")
                .unwrap();
            let schema = FinishedSchema::parse(&sdl)
                .unwrap()
                .bind_custom_input_disclosure(&private_disclosure, &semantics)
                .unwrap();

            // The unrelated bounded list remains a real helper positive control
            // even with a Page entity whose integer limit is NeverExport.
            let rows_sdl = sdl.replace("GetPage(input: LookupInput!): Page!", "");
            let mut rows_semantics = semantics.clone();
            rows_semantics
                .operations
                .retain(|operation| operation.field_name == "Rows");
            let rows_semantics = input_collision_recompose(rows_semantics);
            let rows = input_collision_capabilities(&rows_sdl, &rows_semantics);
            assert_input_collision_plan_pair(
                rows.capabilities().next().unwrap(),
                json!({"arguments": {}, "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": ["id"], "maximumItems": 1}),
                json!({"v0": {"limit": 1}}),
                "($v0: PageInput) { Rows(page: $v0) { edges { node { id } } } }",
            );

            let lookup_sdl = sdl.replace("Rows(page: PageInput): RowConnection!", "");
            let mut lookup_semantics = semantics.clone();
            lookup_semantics
                .operations
                .retain(|operation| operation.field_name == "GetPage");
            let lookup_semantics = input_collision_recompose(lookup_semantics);
            let mut public_semantics = lookup_semantics.clone();
            public_semantics
                .entities
                .iter_mut()
                .find(|entity| entity.entity_name == "Page")
                .unwrap()
                .fields
                .iter_mut()
                .find(|field| field.field_name == "limit")
                .unwrap()
                .export = GraphqlSemanticExport::Exportable;
            let public_semantics = input_collision_recompose(public_semantics);
            let public = input_collision_capabilities_with(
                &lookup_sdl,
                &public_semantics,
                public_disclosure.clone(),
            )
            .unwrap();
            let public = public.capabilities().next().unwrap();
            let criteria = if wrapped {
                json!({"criteria": [{"criteria": {"limit": 7}}]})
            } else {
                json!({"criteria": {"limit": 7}})
            };
            let compact = json!({"arguments": {"input": criteria}, "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": ["id"]});
            let nested = json!({
                "arguments": compact["arguments"], "fields": {"id": true}, "relationships": {}
            });
            // Same SDL/value/selection succeeds with public limit metadata:
            // privacy failures below cannot be unrelated type or bound errors.
            for compiled in [
                public.compile_compact(compact.clone()).unwrap(),
                public.compile(nested.clone()).unwrap(),
            ] {
                assert_eq!(compiled.variables(), &json!({"v0": criteria}));
                assert_eq!(
                    compiled.descriptor().document,
                    format!(
                        "query AiQuery_{}($v0: LookupInput!) {{ GetPage(input: $v0) {{ id }} }}",
                        &compiled.plan_fingerprint()[..20],
                    )
                );
            }
            let private = input_collision_capabilities_with(
                &lookup_sdl,
                &lookup_semantics,
                private_disclosure.clone(),
            )
            .unwrap();
            let private = private.capabilities().next().unwrap();
            assert!(private.compile_compact(compact.clone()).is_err());
            assert!(private.compile(nested.clone()).is_err());
            let safe_criteria = if wrapped {
                json!({"criteria": [{"criteria": {}}]})
            } else {
                json!({"criteria": {}})
            };
            private
                .compile_compact(json!({
                    "arguments": {"input": safe_criteria}, "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": ["id"]
                }))
                .expect("public id without private input remains usable");

            assert!(matches!(
                input_collision_capabilities_with(&sdl, &semantics, private_disclosure.clone()),
                Err(AiError::InvalidConfiguration(message))
                    if message == "query input semantic ownership is ambiguous"
            ));
            // Fresh readiness rejects the mixed roles. Also exercise the final
            // argument compiler behind previously valid provider schemas, so a
            // staged input definition cannot bypass the same ownership check.
            assert!(
                jsonschema::validator_for(public.compact_argument_schema())
                    .unwrap()
                    .is_valid(&compact)
            );
            assert!(
                jsonschema::validator_for(public.argument_schema())
                    .unwrap()
                    .is_valid(&nested)
            );
            let mut staged = public.clone();
            staged.schema = Arc::new(schema.clone());
            staged.semantic_catalog = ValidatedSemanticCatalog::new(&semantics).unwrap();
            staged.variable_schemas = VariableSchemas::default();
            for result in [staged.compile_compact(compact), staged.compile(nested)] {
                assert!(matches!(
                    result,
                    Err(AiError::InvalidConfiguration(message))
                        if message == "query input semantic ownership is ambiguous"
                ));
            }

            // Canonical relationship arguments carry their target's ownership
            // through the same nested input graph as root operation arguments.
            let mut relationship_semantics = rows_semantics;
            let row = relationship_semantics
                .entities
                .iter_mut()
                .find(|entity| entity.entity_name == "Row")
                .unwrap();
            let mut fields = row.fields.to_vec();
            fields.push(GraphqlSemanticFieldMetadata {
                field_name: "page".to_owned(),
                description: "Read the related Page record.".to_owned(),
                type_ref: GraphqlSemanticTypeRef::named(
                    "Page",
                    GraphqlSemanticTypeKind::Object,
                    true,
                ),
                selectable: true,
                filter_operators: Vec::new(),
                filter_input: None,
                sortable: false,
                groupable: false,
                aggregate_operators: Vec::new(),
                aggregate_value_kind: None,
                relationship: Some(GraphqlSemanticRelationshipDescriptor {
                    target: "Page".to_owned(),
                    cardinality: GraphqlSemanticRelationshipCardinality::One,
                    arguments: vec![argument("input", "LookupInput", false)],
                    collection_bound: None,
                }),
                classification: GraphqlSemanticClassification::Internal,
                export: GraphqlSemanticExport::Exportable,
                has_field_policy: true,
            });
            row.fields = fields.into_boxed_slice();
            let relationship_semantics = input_collision_recompose(relationship_semantics);
            let relationship_sdl = rows_sdl.replace(
                "type Row { id: String! }",
                "type Row { id: String!, page(input: LookupInput!): Page }",
            );
            let relationship_schema = FinishedSchema::parse(&relationship_sdl).unwrap();
            validate_semantic_entities_against_schema(
                &relationship_schema,
                &relationship_semantics,
            )
            .expect("relationship control matches finished SDL");
            let Some(SchemaType::InputObject(page_fields)) =
                relationship_schema.types.get("PageInput")
            else {
                panic!("page input");
            };
            assert!(matches!(
                restrict_input_fields(
                    &relationship_schema,
                    &relationship_semantics,
                    "PageInput",
                    page_fields,
                ),
                Err(AiError::InvalidConfiguration(message))
                    if message == "query input semantic ownership is ambiguous"
            ));

            assert!(input_type_reaches(
                &schema,
                &semantics,
                "[LookupInput!]!",
                "PageInput"
            ));
            assert!(!input_type_reaches(
                &schema,
                &semantics,
                "CycleInput!",
                "PageInput"
            ));
            assert!(input_type_reaches(
                &schema,
                &semantics,
                "[CycleReachInput!]!",
                "PageInput"
            ));
            let cycle_schema = FinishedSchema::parse(&sdl)
                .unwrap()
                .bind_custom_input_disclosure(
                    &AiCustomInputDisclosure::new()
                        .with_exportable_field("CycleInput", "next")
                        .unwrap(),
                    &semantics,
                )
                .unwrap();
            assert!(matches!(
                input_type_schema(
                    &cycle_schema,
                    &public_semantics,
                    "CycleInput",
                    None,
                    AiGraphqlQueryCapabilityLimits::default(),
                    0,
                    &mut Vec::new(),
                ),
                Err(AiError::InvalidConfiguration(message))
                    if message == "recursive query inputs are unsupported"
            ));
            let public_schema = FinishedSchema::parse(&sdl)
                .unwrap()
                .bind_custom_input_disclosure(&public_disclosure, &public_semantics)
                .unwrap();
            assert!(matches!(
                input_type_schema(
                    &public_schema,
                    &public_semantics,
                    "LookupInput!",
                    None,
                    AiGraphqlQueryCapabilityLimits {
                        maximum_input_depth: 1,
                        ..AiGraphqlQueryCapabilityLimits::default()
                    },
                    0,
                    &mut Vec::new(),
                ),
                Err(AiError::InvalidConfiguration(message))
                    if message == "query input nesting is too deep"
            ));
        }
    }

    #[test]
    fn semantic_input_ownership_preserves_canonical_scalar_filter_operator_boundaries() {
        for wrapped in [false, true] {
            let (argument_name, argument_type) = if wrapped {
                ("input", "LookupFilterInput!")
            } else {
                ("where", "StringFilterWhereInput")
            };
            let sdl = format!(
                r#"
                schema {{ query: Query }}
                type Query {{
                    GetStringFilter({argument_name}: {argument_type}): StringFilter!
                }}
                type StringFilter {{ id: String!, privateId: String!, name: String! }}
                input StringFilterWhereInput {{
                    id: StringFilterInput, privateId: StringFilterInput

                }}
                input StringFilterInput {{ eq: String, isNull: Boolean }}
                input LookupFilterInput {{ criteria: [StringFilterWhereInput!]! }}
                "#
            );
            let mut id = scalar_field(
                "id",
                GraphqlSemanticClassification::Internal,
                GraphqlSemanticExport::Exportable,
            );
            id.filter_input = Some(collision_filter_input(false));
            id.filter_operators = vec![
                graphql_orm_operation_catalog::GraphqlSemanticFilterOperator::Equal,
                graphql_orm_operation_catalog::GraphqlSemanticFilterOperator::IsNull,
            ];
            let mut private = id.clone();
            private.field_name = "privateId".to_owned();
            private.export = GraphqlSemanticExport::NeverExport;
            let name = scalar_field(
                "name",
                GraphqlSemanticClassification::Internal,
                GraphqlSemanticExport::Exportable,
            );
            let argument_type_ref = GraphqlSemanticTypeRef::named(
                if wrapped {
                    "LookupFilterInput"
                } else {
                    "StringFilterWhereInput"
                },
                GraphqlSemanticTypeKind::Object,
                !wrapped,
            );
            let operation = generated_root(
                "StringFilter",
                GraphqlOperationKind::Query,
                "GetStringFilter",
                "Read one reviewed StringFilter entity.",
                vec![GraphqlSemanticArgumentDescriptor {
                    graphql_name: argument_name.to_owned(),
                    description: "Typed public id filter.".to_owned(),
                    type_ref: argument_type_ref,
                }],
                GraphqlSemanticTypeRef::named(
                    "StringFilter",
                    GraphqlSemanticTypeKind::Object,
                    false,
                ),
                true,
            )
            .unwrap();
            let semantics = GraphqlSemanticCatalog::compose_with_custom(
                [GraphqlEntitySemanticMetadata {
                    generated_input_members: Vec::new(),
                    entity_name: "StringFilter".to_owned(),
                    description: "Reviewed StringFilter record.".to_owned(),
                    default_classification: GraphqlSemanticClassification::Internal,
                    fields: vec![id, private, name].into_boxed_slice(),
                    label_fields: Vec::new(),
                    record_version: None,
                }],
                &GraphqlOperationCatalog::compose(std::iter::empty()),
                [operation],
            )
            .unwrap();
            // The handwritten wrapper discloses its criteria only by declaration.
            let wrapper_disclosure = if wrapped {
                AiCustomInputDisclosure::new()
                    .with_exportable_field("LookupFilterInput", "criteria")
                    .unwrap()
            } else {
                AiCustomInputDisclosure::new()
            };
            let catalog =
                input_collision_capabilities_with(&sdl, &semantics, wrapper_disclosure.clone())
                    .unwrap();
            let capability = catalog.capabilities().next().unwrap();
            let argument_value = |filter: Value| {
                if wrapped {
                    json!({"criteria": [filter]})
                } else {
                    filter
                }
            };
            let value = argument_value(json!({"id": {"eq": "public-id"}}));
            let compact = json!({
                "arguments": {(argument_name): value}, "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": ["id"]
            });
            let nested = json!({
                "arguments": compact["arguments"], "fields": {"id": true}, "relationships": {}
            });
            for compiled in [
                capability.compile_compact(compact.clone()).unwrap(),
                capability.compile(nested.clone()).unwrap(),
            ] {
                assert_eq!(compiled.variables(), &json!({"v0": value}));
                assert_eq!(
                    compiled.descriptor().document,
                    format!(
                        "query AiQuery_{}($v0: {argument_type}) {{ GetStringFilter({argument_name}: $v0) {{ id }} }}",
                        &compiled.plan_fingerprint()[..20],
                    )
                );
            }
            // All three fields are declared with the same valid SDL helper;
            // privacy, filterability and canonical identity must reject them.
            for denied in ["privateId", "name", "unknown"] {
                let invalid_value = argument_value(json!({(denied): {"eq": "public-id"}}));
                let mut invalid_compact = compact.clone();
                invalid_compact["arguments"][argument_name] = invalid_value.clone();
                let mut invalid_nested = nested.clone();
                invalid_nested["arguments"][argument_name] = invalid_value;
                assert!(
                    capability.compile_compact(invalid_compact).is_err(),
                    "{denied}"
                );
                assert!(capability.compile(invalid_nested).is_err(), "{denied}");
            }
            let mut private_selection = compact.clone();
            private_selection["selections"] = json!(["privateId"]);
            assert!(capability.compile_compact(private_selection).is_err());
            let mut public_selection = compact;
            public_selection["selections"] = json!(["id", "name"]);
            capability
                .compile_compact(public_selection)
                .expect("non-filterable public name remains selectable");

            // Direct/custom nested uses of the same helper are still record
            // ownership candidates, independently of the canonical filter edge.
            for nested_custom in [false, true] {
                let custom_type = if nested_custom {
                    "CustomFilterLookupInput"
                } else {
                    "StringFilterInput"
                };
                let custom_sdl = sdl.replace(
                    "type Query {",
                    &format!(
                        "type Query {{ LookupStringFilter(input: {custom_type}!): StringFilter!"
                    ),
                ) + "\ninput CustomFilterLookupInput { criteria: StringFilterInput }";
                let mut custom = semantics.clone();
                custom.operations.push(
                    GraphqlSemanticOperationDescriptor::custom(
                        GraphqlOperationKind::Query,
                        "LookupStringFilter",
                        "Read through an entity-owned custom input.",
                        vec![GraphqlSemanticArgumentDescriptor {
                            graphql_name: "input".to_owned(),
                            description: "Custom record input, not a scalar operator edge."
                                .to_owned(),
                            type_ref: GraphqlSemanticTypeRef::named(
                                custom_type,
                                GraphqlSemanticTypeKind::Object,
                                false,
                            ),
                        }],
                        GraphqlSemanticTypeRef::named(
                            "StringFilter",
                            GraphqlSemanticTypeKind::Object,
                            false,
                        ),
                        true,
                    )
                    .unwrap(),
                );
                let custom = input_collision_recompose(custom);
                let custom_disclosure = if nested_custom {
                    wrapper_disclosure
                        .clone()
                        .with_exportable_field("CustomFilterLookupInput", "criteria")
                        .unwrap()
                } else {
                    wrapper_disclosure.clone()
                };
                assert!(matches!(
                    input_collision_capabilities_with(&custom_sdl, &custom, custom_disclosure),
                    Err(AiError::InvalidConfiguration(message))
                        if message == "query input semantic ownership is ambiguous"
                ));
            }
        }
    }

    fn json_codec_capability(limits: AiGraphqlQueryCapabilityLimits) -> AiGraphqlQueryCapability {
        use graphql_orm_operation_catalog::{
            GraphqlSemanticFilterInputMetadata, GraphqlSemanticFilterInputOperator,
            GraphqlSemanticFilterOperator::*,
        };
        let names = [
            ("equals", SpatialEquals),
            ("disjoint", SpatialDisjoint),
            ("intersects", SpatialIntersects),
            ("touches", SpatialTouches),
            ("crosses", SpatialCrosses),
            ("within", SpatialWithin),
            ("contains", SpatialContains),
            ("overlaps", SpatialOverlaps),
        ];
        let mut sdl = String::from(
            "schema { query: Query } scalar JSON scalar RuntimeJson scalar Opaque \
            type Query { GetSpatialRecord(where: SpatialRecordWhereInput, runtimeText: RuntimeJson, opaque: Opaque, unprovenJson: JSON): SpatialRecord! } \
            type SpatialRecord { id: String!, location: JSON! } \
            input SpatialRecordWhereInput { location: SpatialFilter } input SpatialFilter { isNull: Boolean ",
        );
        for (name, _) in names {
            sdl.push_str(&format!("{name}: JSON "));
        }
        sdl.push('}');
        let mut operators = names
            .into_iter()
            .map(|(name, operator)| GraphqlSemanticFilterInputOperator {
                graphql_name: name.into(),
                operator,
                operand_type: named("JSON", true),
            })
            .collect::<Vec<_>>();
        operators.push(GraphqlSemanticFilterInputOperator {
            graphql_name: "isNull".into(),
            operator: IsNull,
            operand_type: named("Boolean", true),
        });
        let input = GraphqlSemanticFilterInputMetadata::new(
            GraphqlSemanticTypeRef::named("SpatialFilter", GraphqlSemanticTypeKind::Object, true),
            named("JSON", false),
            operators,
            Vec::new(),
        )
        .unwrap();
        let mut location = scalar_field(
            "location",
            GraphqlSemanticClassification::Internal,
            GraphqlSemanticExport::Exportable,
        );
        location.type_ref = named("JSON", false);
        location.filter_operators = input
            .operators
            .iter()
            .map(|op| op.operator)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        location.filter_input = Some(input);
        let arguments = [
            (
                "where",
                "SpatialRecordWhereInput",
                GraphqlSemanticTypeKind::Object,
            ),
            (
                "runtimeText",
                "RuntimeJson",
                GraphqlSemanticTypeKind::Scalar,
            ),
            ("opaque", "Opaque", GraphqlSemanticTypeKind::Scalar),
            ("unprovenJson", "JSON", GraphqlSemanticTypeKind::Scalar),
        ]
        .into_iter()
        .map(|(name, ty, kind)| GraphqlSemanticArgumentDescriptor {
            graphql_name: name.into(),
            description: "Explicit typed argument.".into(),
            type_ref: GraphqlSemanticTypeRef::named(ty, kind, true),
        })
        .collect();
        let operation = generated_root(
            "SpatialRecord",
            GraphqlOperationKind::Query,
            "GetSpatialRecord",
            "Read the public record.",
            arguments,
            GraphqlSemanticTypeRef::named("SpatialRecord", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .unwrap();
        let semantics = GraphqlSemanticCatalog::compose_with_custom(
            [GraphqlEntitySemanticMetadata {
                generated_input_members: Vec::new(),
                entity_name: "SpatialRecord".into(),
                description: "Public spatial record.".into(),
                default_classification: GraphqlSemanticClassification::Internal,
                fields: vec![
                    scalar_field(
                        "id",
                        GraphqlSemanticClassification::Internal,
                        GraphqlSemanticExport::Exportable,
                    ),
                    location,
                ]
                .into_boxed_slice(),
                label_fields: Vec::new(),
                record_version: None,
            }],
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            [operation],
        )
        .unwrap();
        AiGraphqlQueryCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").unwrap(),
            &sdl,
            &semantics,
            limits,
        )
        .unwrap()
        .capabilities()
        .next()
        .unwrap()
        .clone()
    }

    fn assert_json_codec_admission(
        capability: &AiGraphqlQueryCapability,
        value: &Value,
        accepted: bool,
    ) {
        let arguments = json!({"where": {"location": {"intersects": value}}});
        let compact = capability.compile_compact(json!({"arguments": arguments, "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": ["id"]}));
        let nested = capability
            .compile(json!({"arguments": arguments, "fields": {"id": true}, "relationships": {}}));
        assert_eq!(compact.is_ok(), accepted);
        assert_eq!(nested.is_ok(), accepted);
        if accepted {
            let compact = compact.unwrap();
            let nested = nested.unwrap();
            assert_eq!(compact.variables(), &json!({"v0": arguments["where"]}));
            assert_eq!(compact.variables(), nested.variables());
            for plan in [&compact, &nested] {
                let schema = &plan.descriptor().argument_schema;
                assert!(schema.get("$defs").is_some());
                assert!(schema["properties"]["v0"].get("$defs").is_none());
                assert!(
                    jsonschema::validator_for(schema)
                        .unwrap()
                        .is_valid(plan.variables())
                );
            }
            assert_eq!(
                compact.descriptor().document,
                format!(
                    "query AiQuery_{}($v0: SpatialRecordWhereInput) {{ GetSpatialRecord(where: $v0) {{ id }} }}",
                    &compact.plan_fingerprint()[..20]
                )
            );
        }
        let root = capability
            .schema
            .operation_root_field(GraphqlOperationKind::Query, "GetSpatialRecord")
            .unwrap();
        let mut context = CompileContext::new(capability);
        assert_eq!(
            context
                .compile_arguments(
                    &root.arguments,
                    &capability.operation.arguments,
                    arguments.as_object().unwrap(),
                    None,
                    false,
                    false,
                    None,
                    None,
                    None,
                )
                .is_ok(),
            accepted
        );
        if !accepted {
            assert!(context.variables.is_empty());
        }
    }

    #[test]
    fn capability_clones_share_validators_for_the_same_contract() {
        fn assert_unwind_safe<T: std::panic::UnwindSafe + std::panic::RefUnwindSafe>() {}
        assert_unwind_safe::<AiGraphqlQueryCapability>();

        let capability = json_codec_capability(AiGraphqlQueryCapabilityLimits::default());
        let cloned = capability.clone();
        assert!(std::ptr::eq(
            capability
                .compact_argument_schema
                .validator("invalid")
                .unwrap(),
            cloned.compact_argument_schema.validator("invalid").unwrap(),
        ));

        let integer = capability
            .variable_schema("Int!", Some("integer"), ServerPageSchema::None, None)
            .unwrap();
        let reused = cloned
            .variable_schema("Int!", Some("integer"), ServerPageSchema::None, None)
            .unwrap();
        assert!(Arc::ptr_eq(&integer, &reused));
        assert!(reused.validator.is_valid(&json!(42)));
        assert!(!reused.validator.is_valid(&json!("42")));

        let text = cloned
            .variable_schema("String!", Some("integer"), ServerPageSchema::None, None)
            .unwrap();
        assert!(text.validator.is_valid(&json!("42")));
        let renamed = cloned
            .variable_schema("Int!", Some("renamed"), ServerPageSchema::None, None)
            .unwrap();
        assert_eq!(renamed.value["description"], "renamed");
    }

    #[test]
    fn canonical_json_final_variable_contract_resolves_refs_and_retains_closed_bounds() {
        fn assert_local_refs(root: &Value, schema: &Value, at_root: bool) {
            match schema {
                Value::Object(object) => {
                    if !at_root {
                        assert!(!object.contains_key("$defs"));
                    }
                    if let Some(reference) = object.get("$ref") {
                        let reference = reference.as_str().unwrap();
                        assert!(reference.starts_with("#/$defs/canonical_json_"));
                        assert!(root.pointer(&reference[1..]).is_some(), "{reference}");
                    }
                    for child in object.values() {
                        assert_local_refs(root, child, false);
                    }
                }
                Value::Array(values) => {
                    for child in values {
                        assert_local_refs(root, child, false);
                    }
                }
                _ => {}
            }
        }
        let limits = AiGraphqlQueryCapabilityLimits::default();
        let capability = json_codec_capability(limits);
        let geometry = json!({"type": "Point", "coordinates": [0, 0]});
        let arguments = json!({"where": {"location": {"intersects": geometry}}});
        let compact = capability
            .compile_compact(json!({"arguments": arguments, "selections": ["id"],
            "relationshipArguments": {}, "relationshipMaximumItems": {}}))
            .expect("complete compact compilation");
        let nested = capability
            .compile(json!({"arguments": arguments, "fields": {"id": true}, "relationships": {}}))
            .expect("complete nested compilation");
        for plan in [&compact, &nested] {
            let schema = &plan.descriptor().argument_schema;
            assert_eq!(schema["additionalProperties"], json!(false));
            assert_eq!(schema["required"], json!(["v0"]));
            assert!(schema.get("$defs").is_some());
            assert_local_refs(schema, schema, true);
            let validator = jsonschema::validator_for(schema).unwrap();
            assert!(validator.is_valid(plan.variables()));
            assert_eq!(plan.variables(), &json!({"v0": arguments["where"]}));
            let mut private_field = plan.variables().clone();
            private_field["v0"]["location"]["privateId"] = json!("secret");
            assert!(!validator.is_valid(&private_field));
            let mut unknown_variable = plan.variables().clone();
            unknown_variable["v1"] = json!("secret");
            assert!(!validator.is_valid(&unknown_variable));
            let mut excessive_depth = Value::Null;
            for _ in 0..limits.maximum_input_depth {
                excessive_depth = json!([excessive_depth]);
            }
            let mut invalid = plan.variables().clone();
            invalid["v0"]["location"]["intersects"] = excessive_depth;
            assert!(!validator.is_valid(&invalid));
            invalid["v0"]["location"]["intersects"] =
                Value::Array(vec![Value::Null; limits.maximum_list_items as usize + 1]);
            assert!(!validator.is_valid(&invalid));
        }
        for missing in ["relationshipArguments", "relationshipMaximumItems"] {
            let mut incomplete = json!({"arguments": arguments, "selections": ["id"],
                "relationshipArguments": {}, "relationshipMaximumItems": {}});
            incomplete.as_object_mut().unwrap().remove(missing);
            assert!(capability.compile_compact(incomplete).is_err());
        }
        let mut private_input = arguments;
        private_input["where"]["location"]["privateId"] = json!("secret");
        assert!(
            capability
                .compile_compact(json!({"arguments": private_input, "selections": ["id"],
            "relationshipArguments": {}, "relationshipMaximumItems": {}}))
                .is_err()
        );
        assert!(
            capability
                .compile(
                    json!({"arguments": private_input, "fields": {"id": true}, "relationships": {}})
                )
                .is_err()
        );
    }

    #[test]
    fn canonical_json_scalar_bounds_apply_before_planning_and_final_variable_clones() {
        let limits = AiGraphqlQueryCapabilityLimits {
            maximum_input_depth: 4,
            maximum_list_items: 8,
            maximum_string_bytes: 16,
            ..Default::default()
        };
        let capability = json_codec_capability(limits);
        for value in [
            json!(null),
            json!({}),
            json!([]),
            json!({"type": "Point", "coordinates": [0, 0]}),
            json!([[null]]),
            Value::Array(vec![Value::Null; 8]),
            json!("é".repeat(8)),
            json!({"éééééééé": true}),
        ] {
            assert_json_codec_admission(&capability, &value, true);
        }
        for value in [
            json!([[[null]]]),
            Value::Array(vec![Value::Null; 9]),
            json!("é".repeat(9)),
            json!({"ééééééééé": true}),
        ] {
            assert_json_codec_admission(&capability, &value, false);
        }
        let at_width = (0..8)
            .map(|i| (i.to_string(), Value::Null))
            .collect::<Map<_, _>>();
        assert_json_codec_admission(&capability, &Value::Object(at_width.clone()), true);
        let mut too_wide = at_width;
        too_wide.insert("extra".into(), Value::Null);
        assert_json_codec_admission(&capability, &Value::Object(too_wide), false);
        // Retained/provider schema is not runtime authority, including staged schemas.
        let mut staged = capability.clone();
        staged.argument_schema = PlanSchema::new(json!({"type": "object"}));
        staged.compact_argument_schema = PlanSchema::new(json!({"type": "object"}));
        assert_json_codec_admission(&staged, &json!([[[null]]]), false);
        for (name, value, accepted) in [
            ("runtimeText", json!("{\"a\":1}"), true),
            ("runtimeText", json!({"a": 1}), false),
            ("opaque", json!("text"), true),
            ("opaque", json!({"a": 1}), false),
            ("unprovenJson", json!("text"), true),
            ("unprovenJson", json!({"a": 1}), false),
        ] {
            let arguments = Value::Object(Map::from_iter([(name.into(), value)]));
            assert_eq!(capability.compile_compact(json!({"arguments": arguments, "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": ["id"]})).is_ok(), accepted);
            assert_eq!(
                capability
                    .compile(
                        json!({"arguments": arguments, "fields": {"id": true}, "relationships": {}})
                    )
                    .is_ok(),
                accepted
            );
        }
        assert!(serde_json::from_str::<Value>("NaN").is_err());
        assert!(serde_json::from_str::<Value>("1e9999").is_err());
        assert!(serde_json::Number::from_f64(f64::INFINITY).is_none());
        // Local definitions live at the actual plan root and remain small.
        assert!(capability.argument_schema().get("$defs").is_some());
        assert!(
            serde_json::to_vec(capability.argument_schema())
                .unwrap()
                .len()
                < MAXIMUM_PROVIDER_SCHEMA_BYTES
        );
    }

    #[test]
    fn canonical_json_scalar_node_and_escaped_serialization_boundaries_are_exact() {
        let limits = AiGraphqlQueryCapabilityLimits {
            maximum_list_items: 10_000,
            maximum_string_bytes: 1_048_576,
            ..Default::default()
        };
        let capability = json_codec_capability(limits);
        // Array root is one node: 4095 null children reaches exactly4096.
        assert_json_codec_admission(
            &capability,
            &Value::Array(vec![Value::Null; MAXIMUM_JSON_SCALAR_NODES - 1]),
            true,
        );
        assert_json_codec_admission(
            &capability,
            &Value::Array(vec![Value::Null; MAXIMUM_JSON_SCALAR_NODES]),
            false,
        );
        // Quotes count as two serialized bytes. Include the two outer quotes.
        assert_json_codec_admission(
            &capability,
            &json!("\"".repeat((MAXIMUM_JSON_SCALAR_BYTES - 2) / 2)),
            true,
        );
        assert_json_codec_admission(
            &capability,
            &json!("\"".repeat(MAXIMUM_JSON_SCALAR_BYTES / 2)),
            false,
        );
        assert_json_codec_admission(
            &capability,
            &json!("a".repeat(MAXIMUM_JSON_SCALAR_BYTES - 2)),
            true,
        );
        assert_json_codec_admission(
            &capability,
            &json!("a".repeat(MAXIMUM_JSON_SCALAR_BYTES - 1)),
            false,
        );
        let mut staged = capability;
        staged.argument_schema = PlanSchema::new(json!({"type": "object"}));
        staged.compact_argument_schema = PlanSchema::new(json!({"type": "object"}));
        assert_json_codec_admission(
            &staged,
            &json!("a".repeat(MAXIMUM_JSON_SCALAR_BYTES)),
            false,
        );
    }

    #[test]
    fn canonical_operator_contract_preserves_typed_auxiliary_byte_list_and_nullable_operands() {
        use graphql_orm_operation_catalog::{
            GraphqlSemanticFilterInputMetadata as Input,
            GraphqlSemanticFilterInputOperator as Operator,
            GraphqlSemanticFilterOperandObject as Operand, GraphqlSemanticFilterOperator::*,
        };
        let sdl = r#"
            schema { query: Query }
            type Query { GetRecord(where: RecordWhereInput): Record! }
            type Record { text: String!, date: String!, bytes: [Int!]! }
            input RecordWhereInput { text: TextInput, date: DateInput, bytes: ByteInput }
            input TextInput { eq: String, notIn: [String!], similar: SimilarityInput }
            input SimilarityInput { value: String! }
            input DateInput { between: DateRangeInput, gteRelative: RelativeDateInput }
            input DateRangeInput { start: String!, end: String! }
            input RelativeDateInput { days: Int! }
            input ByteInput { eq: [Int!], inList: [[Int!]!] }
        "#;
        let object_type =
            |name| GraphqlSemanticTypeRef::named(name, GraphqlSemanticTypeKind::Object, true);
        let operator = |name: &str, operator, operand_type| Operator {
            graphql_name: name.into(),
            operator,
            operand_type,
        };
        let operand = |name: &str, fields: &[(&str, &str)]| Operand {
            graphql_name: name.into(),
            fields: fields
                .iter()
                .map(|(name, ty)| GraphqlSemanticArgumentDescriptor {
                    graphql_name: (*name).into(),
                    description: "Typed filter operand.".into(),
                    type_ref: graphql_orm_operation_catalog::parse_graphql_type(ty).unwrap(),
                })
                .collect(),
        };
        let bytes = GraphqlSemanticTypeRef::list(false, None, named("Int", false));
        let inputs = [
            (
                "text",
                named("String", false),
                Input::new(
                    object_type("TextInput"),
                    named("String", false),
                    vec![
                        operator("eq", Equal, named("String", true)),
                        operator(
                            "notIn",
                            NotIn,
                            GraphqlSemanticTypeRef::list(true, None, named("String", false)),
                        ),
                        operator("similar", Similar, object_type("SimilarityInput")),
                    ],
                    vec![operand("SimilarityInput", &[("value", "String!")])],
                )
                .unwrap(),
            ),
            (
                "date",
                named("String", false),
                Input::new(
                    object_type("DateInput"),
                    named("String", false),
                    vec![
                        operator("between", Between, object_type("DateRangeInput")),
                        operator("gteRelative", GteRelative, object_type("RelativeDateInput")),
                    ],
                    vec![
                        operand(
                            "DateRangeInput",
                            &[("start", "String!"), ("end", "String!")],
                        ),
                        operand("RelativeDateInput", &[("days", "Int!")]),
                    ],
                )
                .unwrap(),
            ),
            (
                "bytes",
                bytes.clone(),
                Input::new(
                    object_type("ByteInput"),
                    bytes.clone(),
                    vec![
                        operator(
                            "eq",
                            Equal,
                            GraphqlSemanticTypeRef::list(true, None, named("Int", false)),
                        ),
                        operator(
                            "inList",
                            In,
                            GraphqlSemanticTypeRef::list(true, None, bytes),
                        ),
                    ],
                    Vec::new(),
                )
                .unwrap(),
            ),
        ];
        let fields = inputs
            .into_iter()
            .map(|(name, ty, input)| {
                let mut field = scalar_field(
                    name,
                    GraphqlSemanticClassification::Internal,
                    GraphqlSemanticExport::Exportable,
                );
                field.type_ref = ty;
                field.filter_operators = input
                    .operators
                    .iter()
                    .map(|op| op.operator)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                field.filter_input = Some(input);
                field
            })
            .collect::<Vec<_>>();
        let operation = generated_root(
            "Record",
            GraphqlOperationKind::Query,
            "GetRecord",
            "Read the public record.",
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "where".into(),
                description: "Typed public filters.".into(),
                type_ref: object_type("RecordWhereInput"),
            }],
            GraphqlSemanticTypeRef::named("Record", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .unwrap();
        let semantics = GraphqlSemanticCatalog::compose_with_custom(
            [GraphqlEntitySemanticMetadata {
                generated_input_members: Vec::new(),
                entity_name: "Record".into(),
                description: "Public filter record.".into(),
                default_classification: GraphqlSemanticClassification::Internal,
                fields: fields.into_boxed_slice(),
                label_fields: Vec::new(),
                record_version: None,
            }],
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            [operation],
        )
        .unwrap();
        let catalog = input_collision_capabilities(sdl, &semantics);
        let capability = catalog.capabilities().next().unwrap();
        let arguments = json!({"where": {
            "text": {"eq": null, "notIn": ["excluded"], "similar": {"value": "public"}},
            "date": {"between": {"start": "2026-01-01", "end": "2026-12-31"}, "gteRelative": {"days": -7}},
            "bytes": {"eq": [0, 255], "inList": [[1, 2], []]}
        }});
        let compact = capability.compile_compact(json!({"arguments": arguments, "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": ["text"]})).unwrap();
        let nested = capability
            .compile(json!({"arguments": arguments, "fields": {"text": true}, "relationships": {}}))
            .unwrap();
        assert_eq!(compact.variables(), &json!({"v0": arguments["where"]}));
        assert_eq!(compact.variables(), nested.variables());
        for plan in [&compact, &nested] {
            assert_eq!(
                plan.descriptor().document,
                format!(
                    "query AiQuery_{}($v0: RecordWhereInput) {{ GetRecord(where: $v0) {{ text }} }}",
                    &plan.plan_fingerprint()[..20]
                )
            );
        }
        for invalid in [
            json!({"text": {"similar": {"value": "public", "privateId": "secret"}}}),
            json!({"date": {"between": {"start": "2026-01-01"}}}),
            json!({"bytes": {"eq": [null]}}),
            json!({"bytes": {"inList": [null]}}),
        ] {
            assert!(capability.compile_compact(json!({"arguments": {"where": invalid}, "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": ["text"]})).is_err());
            assert!(capability.compile(json!({"arguments": {"where": invalid}, "fields": {"text": true}, "relationships": {}})).is_err());
        }
        for invalid_sdl in [
            sdl.replace("value: String!", "value: String! privateId: String"),
            sdl.replace("days: Int!", "days: String!"),
            sdl.replace("inList: [[Int!]!]", "inList: [[Int]]"),
        ] {
            assert!(
                AiGraphqlQueryCapabilityCatalog::compile(
                    "inventory",
                    GraphqlExecutionTargetId::parse("inventory.graphql").unwrap(),
                    &invalid_sdl,
                    &semantics,
                    AiGraphqlQueryCapabilityLimits::default()
                )
                .is_err()
            );
        }
    }

    #[test]
    fn canonical_operator_contract_rejects_p1_record_helpers_at_planning_and_final_validation() {
        use graphql_orm_operation_catalog::{
            GraphqlSemanticFilterInputMetadata, GraphqlSemanticFilterInputOperator,
            GraphqlSemanticFilterOperator,
        };
        let sdl = r#"
            schema { query: Query }
            type Query { GetStringFilter(where: StringFilterWhereInput): StringFilter! }
            type StringFilter { id: String!, privateId: String! }
            input StringFilterWhereInput { id: StringFilterInput }
            input StringFilterInput { eq: String }
        "#;
        let mut id = scalar_field(
            "id",
            GraphqlSemanticClassification::Internal,
            GraphqlSemanticExport::Exportable,
        );
        id.filter_operators = vec![GraphqlSemanticFilterOperator::Equal];
        id.filter_input = Some(
            GraphqlSemanticFilterInputMetadata::new(
                GraphqlSemanticTypeRef::named(
                    "StringFilterInput",
                    GraphqlSemanticTypeKind::Object,
                    true,
                ),
                named("String", false),
                vec![GraphqlSemanticFilterInputOperator {
                    graphql_name: "eq".into(),
                    operator: GraphqlSemanticFilterOperator::Equal,
                    operand_type: named("String", true),
                }],
                Vec::new(),
            )
            .unwrap(),
        );
        let operation = generated_root(
            "StringFilter",
            GraphqlOperationKind::Query,
            "GetStringFilter",
            "Read the public record.",
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "where".into(),
                description: "Typed public scalar filter.".into(),
                type_ref: GraphqlSemanticTypeRef::named(
                    "StringFilterWhereInput",
                    GraphqlSemanticTypeKind::Object,
                    true,
                ),
            }],
            GraphqlSemanticTypeRef::named("StringFilter", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .unwrap();
        let semantics = GraphqlSemanticCatalog::compose_with_custom(
            [GraphqlEntitySemanticMetadata {
                generated_input_members: Vec::new(),
                entity_name: "StringFilter".into(),
                description: "Reviewed record.".into(),
                default_classification: GraphqlSemanticClassification::Internal,
                fields: vec![
                    id,
                    scalar_field(
                        "privateId",
                        GraphqlSemanticClassification::Internal,
                        GraphqlSemanticExport::NeverExport,
                    ),
                ]
                .into_boxed_slice(),
                label_fields: Vec::new(),
                record_version: None,
            }],
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            [operation],
        )
        .unwrap();
        let catalog = input_collision_capabilities(sdl, &semantics);
        let capability = catalog.capabilities().next().unwrap();
        let compact = json!({"arguments": {"where": {"id": {"eq": "public"}}}, "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": ["id"]});
        let nested =
            json!({"arguments": compact["arguments"], "fields": {"id": true}, "relationships": {}});
        for plan in [
            capability.compile_compact(compact.clone()).unwrap(),
            capability.compile(nested.clone()).unwrap(),
        ] {
            assert_eq!(plan.variables(), &json!({"v0": {"id": {"eq": "public"}}}));
            assert_eq!(
                plan.descriptor().document,
                format!(
                    "query AiQuery_{}($v0: StringFilterWhereInput) {{ GetStringFilter(where: $v0) {{ id }} }}",
                    &plan.plan_fingerprint()[..20]
                )
            );
        }
        for (helper, fields, value) in [
            (
                "StringFilterRecordInput",
                "privateId: String",
                json!({"privateId": "secret"}),
            ),
            (
                "UnrelatedInput",
                "privateId: String",
                json!({"privateId": "secret"}),
            ),
            (
                "StringFilterInput",
                "eq: WrongOperand",
                json!({"eq": {"privateId": "secret"}}),
            ),
            (
                "StringFilterInput",
                "eq: String, privateId: String",
                json!({"eq": "public", "privateId": "secret"}),
            ),
            (
                "StringFilterInput",
                "unknown: String",
                json!({"unknown": "secret"}),
            ),
            (
                "StringFilterInput",
                "eq: String = \"implicit\"",
                json!({"eq": "public"}),
            ),
        ] {
            let malicious = sdl.replace("StringFilterInput", helper).replace(
                &format!("input {helper} {{ eq: String }}"),
                &format!("input {helper} {{ {fields} }}"),
            ) + "\ninput WrongOperand { privateId: String }";
            let mut changed = semantics.clone();
            changed.entities[0].fields[0]
                .filter_input
                .as_mut()
                .unwrap()
                .type_ref =
                GraphqlSemanticTypeRef::named(helper, GraphqlSemanticTypeKind::Object, true);
            let changed = input_collision_recompose(changed);
            assert!(
                AiGraphqlQueryCapabilityCatalog::compile(
                    "inventory",
                    GraphqlExecutionTargetId::parse("inventory.graphql").unwrap(),
                    &malicious,
                    &changed,
                    AiGraphqlQueryCapabilityLimits::default()
                )
                .is_err(),
                "{helper}/{fields}"
            );
            let mut staged = capability.clone();
            staged.schema = Arc::new(FinishedSchema::parse(&malicious).unwrap());
            staged.semantic_catalog = ValidatedSemanticCatalog::new(&changed).unwrap();
            staged.variable_schemas = VariableSchemas::default();
            let supplied = json!({"where": {"id": value}}).as_object().unwrap().clone();
            let mut context = CompileContext::new(&staged);
            let root = staged
                .schema
                .operation_root_field(GraphqlOperationKind::Query, "GetStringFilter")
                .unwrap();
            assert!(
                context
                    .compile_arguments(
                        &root.arguments,
                        &staged.operation.arguments,
                        &supplied,
                        None,
                        false,
                        false,
                        None,
                        None,
                        None,
                    )
                    .is_err()
            );
            let invalid_compact = json!({"arguments": supplied, "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": ["id"]});
            let invalid_nested =
                json!({"arguments": supplied, "fields": {"id": true}, "relationships": {}});
            assert!(staged.compile_compact(invalid_compact).is_err());
            assert!(staged.compile(invalid_nested).is_err());
        }
        // A truthful explicit enum operand also compiles; no object is treated
        // as an enum just because its type name resembles an operator helper.
        let enum_sdl = sdl
            .replace("id: String!", "id: FilterState!")
            .replace("eq: String", "eq: FilterState")
            + "\nenum FilterState { OPEN CLOSED }";
        let mut enums = semantics;
        enums.entities[0].fields[0].type_ref =
            GraphqlSemanticTypeRef::named("FilterState", GraphqlSemanticTypeKind::Enum, false);
        let contract = enums.entities[0].fields[0].filter_input.as_mut().unwrap();
        contract.value_type =
            GraphqlSemanticTypeRef::named("FilterState", GraphqlSemanticTypeKind::Enum, false);
        contract.operators[0].operand_type =
            GraphqlSemanticTypeRef::named("FilterState", GraphqlSemanticTypeKind::Enum, true);
        let enums = input_collision_recompose(enums);
        let enum_catalog = input_collision_capabilities(&enum_sdl, &enums);
        let enum_capability = enum_catalog.capabilities().next().unwrap();
        let args = json!({"where": {"id": {"eq": "OPEN"}}});
        enum_capability.compile_compact(json!({"arguments": args, "relationshipArguments": {}, "relationshipMaximumItems": {}, "selections": ["id"]})).unwrap();
        enum_capability
            .compile(json!({"arguments": args, "fields": {"id": true}, "relationships": {}}))
            .unwrap();
    }

    #[test]
    fn semantic_input_ownership_preserves_runtime_order_shape_and_restricts_field_enum() {
        let (mut sdl, mut semantics) = input_collision_fixture(false);
        let root_start = sdl.find("type Query {").unwrap();
        let root_end = root_start + sdl[root_start..].find('}').unwrap() + 1;
        sdl.replace_range(
            root_start..root_end,
            r#"type Query {
            Subscriptions(where: SubscriptionWhereInput, orderBy: [SubscriptionOrderInput!],
                first: Int, after: String, last: Int, before: String): SubscriptionConnection!
        }"#,
        );
        sdl = sdl.replace(
            "type Subscription {",
            "type Subscription { number: String!,",
        );
        sdl.push_str(
            r#"
            input SubscriptionOrderInput {
                field: SubscriptionOrderField!, direction: RuntimeOrderDirection,
                nulls: RuntimeNullPlacement
            }
            enum SubscriptionOrderField { number id customerId planName customerEmail customerName secret }
            enum RuntimeOrderDirection { ASC DESC }
            enum RuntimeNullPlacement { FIRST LAST }
        "#,
        );
        let entity = semantics
            .entities
            .iter_mut()
            .find(|entity| entity.entity_name == "Subscription")
            .unwrap();
        entity
            .fields
            .iter_mut()
            .find(|field| field.field_name == "name")
            .unwrap()
            .sortable = false;
        let mut number = scalar_field(
            "number",
            GraphqlSemanticClassification::Internal,
            GraphqlSemanticExport::Exportable,
        );
        number.sortable = true;
        entity.fields = entity
            .fields
            .iter()
            .cloned()
            .chain([number])
            .collect::<Vec<_>>()
            .into_boxed_slice();
        semantics.operations[0].arguments = [
            (
                "where",
                GraphqlSemanticTypeRef::named(
                    "SubscriptionWhereInput",
                    GraphqlSemanticTypeKind::Object,
                    true,
                ),
            ),
            (
                "orderBy",
                GraphqlSemanticTypeRef::list(
                    true,
                    None,
                    GraphqlSemanticTypeRef::named(
                        "SubscriptionOrderInput",
                        GraphqlSemanticTypeKind::Object,
                        false,
                    ),
                ),
            ),
            ("first", named("Int", true)),
            ("after", named("String", true)),
            ("last", named("Int", true)),
            ("before", named("String", true)),
        ]
        .into_iter()
        .map(|(name, type_ref)| GraphqlSemanticArgumentDescriptor {
            graphql_name: name.to_owned(),
            description: format!("Runtime {name} argument."),
            type_ref,
        })
        .collect();
        let semantics = input_collision_recompose(semantics);
        let catalog = input_collision_capabilities(&sdl, &semantics);
        let capability = catalog.capabilities().next().unwrap();
        let mut plan = input_collision_plan(false);
        plan["selections"] = json!(["id", "number"]);
        plan["arguments"]["orderBy"] =
            json!([{ "field": "number", "direction": "ASC", "nulls": "LAST" }]);
        assert_input_collision_plan_pair(
            capability,
            plan.clone(),
            json!({"v0": 1, "v1": [{"field": "number", "direction": "ASC", "nulls": "LAST"}],
                "v2": {"customerId": {"eq": "customer-1"}}}),
            "($v0: Int, $v1: [SubscriptionOrderInput!], $v2: SubscriptionWhereInput) { Subscriptions(first: $v0, orderBy: $v1, where: $v2) { edges { node { id number } } } }",
        );
        for denied in ["customerEmail", "name", "secret", "unknown", "NUMBER"] {
            let mut invalid = plan.clone();
            invalid["arguments"]["orderBy"][0]["field"] = json!(denied);
            assert!(
                capability.compile_compact(invalid.clone()).is_err(),
                "{denied}"
            );
            assert!(
                capability
                    .compile(input_collision_nested_plan(&invalid))
                    .is_err()
            );
        }
        for (key, value) in [
            ("direction", "SIDEWAYS"),
            ("nulls", "MIDDLE"),
            ("unexpected", "private"),
        ] {
            let mut invalid = plan.clone();
            invalid["arguments"]["orderBy"][0][key] = json!(value);
            assert!(capability.compile_compact(invalid).is_err(), "{key}");
        }
        let mut descending = plan;
        descending["arguments"]["orderBy"][0]["direction"] = json!("DESC");
        descending["arguments"]["orderBy"][0]["nulls"] = json!("FIRST");
        capability
            .compile_compact(descending)
            .expect("remaining runtime operators");
        let malformed = sdl.replace("field: SubscriptionOrderField!", "field: String!");
        assert!(
            AiGraphqlQueryCapabilityCatalog::compile(
                "inventory",
                GraphqlExecutionTargetId::parse("inventory.graphql").unwrap(),
                &malformed,
                &semantics,
                AiGraphqlQueryCapabilityLimits::default(),
            )
            .is_err()
        );
    }

    #[test]
    fn semantic_input_ownership_preserves_public_prefix_scalar_and_closed_plans() {
        for pascal in [false, true] {
            let name = |value: &str| input_collision_name(value, pascal);
            let (sdl, semantics) = input_collision_fixture(pascal);
            let schema = FinishedSchema::parse(&sdl).expect("finished SDL");
            let Some(SchemaType::InputObject(raw_filters)) =
                schema.types.get("SubscriptionWhereInput")
            else {
                panic!("finished filter type");
            };
            let catalog = input_collision_capabilities(&sdl, &semantics);
            let capability = catalog.capabilities().next().expect("capability");
            let plan = input_collision_plan(pascal);
            let compiled = capability
                .compile_compact(plan.clone())
                .expect("public scalar filter");
            assert_eq!(
                compiled.variables(),
                &json!({
                    "v0": { (name("Limit")): 1 },
                    "v1": { (name("CustomerId")): { (name("Eq")): "customer-1" } }
                })
            );
            let suffix = format!(
                "($v0: PageInput, $v1: SubscriptionWhereInput) {{ Subscriptions({}: $v0, {}: $v1) {{ {} {{ {} {{ {} {} {} {} }} }} }} }}",
                name("Page"),
                name("Where"),
                name("Edges"),
                name("Node"),
                name("Id"),
                name("Name"),
                name("CustomerId"),
                name("PlanName"),
            );
            assert_eq!(
                compiled.descriptor().document,
                format!(
                    "query AiQuery_{}{}",
                    &compiled.plan_fingerprint()[..20],
                    suffix
                )
            );
            let fields = ["Id", "Name", "CustomerId", "PlanName"]
                .into_iter()
                .map(|field| (name(field), json!(true)))
                .collect::<Map<_, _>>();
            let nested = json!({
                "arguments": plan["arguments"],
                "fields": fields,
                "relationships": {}, "maximumItems": 1
            });
            let nested = capability.compile(nested).expect("same closed nested plan");
            assert_eq!(nested.variables(), compiled.variables());
            assert!(nested.descriptor().document.ends_with(&suffix));
            // Exercise ordering through the actual compiler as well as filtering.
            let mut ordered = plan.clone();
            ordered["arguments"][name("OrderBy")] = json!([{ (name("CustomerId")): "ASC" }]);
            capability
                .compile_compact(ordered)
                .expect("public scalar ordering");

            for denied in ["CustomerEmail", "CustomerName", "Secret"] {
                let mut invalid = plan.clone();
                let value = match denied {
                    "CustomerIsNull" => json!(true),
                    "Customer" | "CustomerSome" => json!({
                        (name("Id")): { (name("Eq")): "customer-1" }
                    }),
                    _ => json!({ (name("Eq")): "private-value" }),
                };
                // Prove the negative uses a valid SDL value, so a type error
                // cannot stand in for semantic privacy enforcement. No
                // generated Customer root reaches CustomerWhereInput, so it is
                // handwritten here and needs a declaration to describe it.
                let raw_type = &raw_filters.get(&name(denied)).unwrap().ty;
                let raw_source = FinishedSchema::parse(&sdl)
                    .unwrap()
                    .bind_custom_input_disclosure(
                        &AiCustomInputDisclosure::new()
                            .with_exportable_field("CustomerWhereInput", name("Id"))
                            .unwrap(),
                        &semantics,
                    )
                    .unwrap();
                let raw_schema = input_type_schema(
                    &raw_source,
                    &semantics,
                    raw_type,
                    None,
                    AiGraphqlQueryCapabilityLimits::default(),
                    0,
                    &mut Vec::new(),
                )
                .unwrap();
                assert!(
                    jsonschema::validator_for(&raw_schema)
                        .unwrap()
                        .is_valid(&value)
                );
                invalid["arguments"][name("Where")] = json!({ (name(denied)): value });
                assert!(
                    capability.compile_compact(invalid).is_err(),
                    "private input {denied}"
                );
            }
            for unknown in ["CustomerIdExtra", "Customer_Id", "CUSTOMERID"] {
                let mut invalid = plan.clone();
                invalid["arguments"][name("Where")] =
                    json!({ (unknown): { (name("Eq")): "customer-1" } });
                assert!(
                    capability.compile_compact(invalid).is_err(),
                    "unknown input {unknown}"
                );
            }
            for denied in ["CustomerEmail", "CustomerCount"] {
                let mut invalid = plan.clone();
                invalid["arguments"][name("OrderBy")] = json!([{ (name(denied)): "ASC" }]);
                assert!(
                    capability.compile_compact(invalid).is_err(),
                    "private ordering {denied}"
                );
            }
            for denied in ["CustomerEmail", "CustomerName", "Secret"] {
                let mut invalid = plan.clone();
                invalid["selections"] = json!([name(denied)]);
                assert!(
                    capability.compile_compact(invalid).is_err(),
                    "private selection {denied}"
                );
            }
            let mut invalid = plan.clone();
            invalid["selections"] = json!([format!("{}.{}", name("Customer"), name("Id"))]);
            assert!(capability.compile_compact(invalid).is_err());
            let mut unbounded = plan;
            unbounded.as_object_mut().unwrap().remove("maximumItems");
            assert!(capability.compile_compact(unbounded).is_err());
        }
    }

    #[test]
    fn semantic_input_ownership_is_deterministic_and_rejects_stale_or_forged_bindings() {
        let (sdl, semantics) = input_collision_fixture(true);
        let first = input_collision_capabilities(&sdl, &semantics);
        let mut reordered = semantics.entities.clone();
        reordered.reverse();
        let reordered = GraphqlSemanticCatalog::compose_with_custom(
            reordered,
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            semantics.operations.clone(),
        )
        .expect("reordered canonical metadata");
        let second = input_collision_capabilities(&sdl, &reordered);
        assert_eq!(first.fingerprint(), second.fingerprint());
        let capability = first.capabilities().next().unwrap();
        let plan = input_collision_plan(true);
        let compiled = capability.compile_compact(plan.clone()).unwrap();
        let again = second
            .capabilities()
            .next()
            .unwrap()
            .compile_compact(plan.clone())
            .unwrap();
        assert_eq!(compiled.descriptor(), again.descriptor());
        assert_eq!(compiled.plan_fingerprint(), again.plan_fingerprint());

        let mut private = semantics.entities.clone();
        let subscription = private
            .iter_mut()
            .find(|entity| entity.entity_name == "Subscription")
            .unwrap();
        subscription
            .fields
            .iter_mut()
            .find(|field| field.field_name == "CustomerId")
            .unwrap()
            .export = GraphqlSemanticExport::NeverExport;
        let private = GraphqlSemanticCatalog::compose_with_custom(
            private,
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            semantics.operations.clone(),
        )
        .unwrap();
        let changed = input_collision_capabilities(&sdl, &private);
        assert_ne!(first.fingerprint(), changed.fingerprint());
        assert!(
            changed
                .capabilities()
                .next()
                .unwrap()
                .compile_compact(plan.clone())
                .is_err()
        );
        let contract = compiled.descriptor().graphql_contract.as_ref().unwrap();
        assert!(
            contract
                .resolve_semantic_operation(&semantics, &compiled.descriptor().document)
                .is_ok()
        );
        assert!(
            contract
                .resolve_semantic_operation(&private, &compiled.descriptor().document)
                .is_err()
        );
        let forged_document = compiled
            .descriptor()
            .document
            .replace("CustomerId", "CustomerEmail");
        assert!(
            contract
                .resolve_semantic_operation(&semantics, &forged_document)
                .is_err()
        );
        let mut forged_plan = plan;
        forged_plan["capabilityFingerprint"] = json!(compiled.capability_fingerprint());
        assert!(capability.compile_compact(forged_plan).is_err());
    }

    #[test]
    fn semantic_input_ownership_rejects_ambiguous_generated_entity_names() {
        let (sdl, mut semantics) = input_collision_fixture(true);
        let schema = FinishedSchema::parse(&sdl).unwrap();
        let mut overlap = semantics
            .entities
            .iter()
            .find(|entity| entity.entity_name == "Subscription")
            .unwrap()
            .clone();
        overlap.entity_name = "SubscriptionKeyset".to_owned();
        semantics.entities.push(overlap);
        // Both entities' generated roots reach the name, so both claims count.
        semantics.operations.push(
            generated_root(
                "SubscriptionKeyset",
                GraphqlOperationKind::Query,
                "SubscriptionKeysets",
                "Read reviewed subscription keyset records.",
                vec![GraphqlSemanticArgumentDescriptor {
                    graphql_name: "OrderBy".to_owned(),
                    description: "Reviewed keyset ordering.".to_owned(),
                    type_ref: GraphqlSemanticTypeRef::named(
                        "SubscriptionKeysetOrderByInput",
                        GraphqlSemanticTypeKind::Object,
                        true,
                    ),
                }],
                GraphqlSemanticTypeRef::named(
                    "Subscription",
                    GraphqlSemanticTypeKind::Object,
                    false,
                ),
                true,
            )
            .unwrap(),
        );
        semantics.operations.push(
            generated_root(
                "Subscription",
                GraphqlOperationKind::Query,
                "KeysetSubscriptions",
                "Read reviewed subscription keyset records.",
                vec![GraphqlSemanticArgumentDescriptor {
                    graphql_name: "OrderBy".to_owned(),
                    description: "Reviewed keyset ordering.".to_owned(),
                    type_ref: GraphqlSemanticTypeRef::named(
                        "SubscriptionKeysetOrderByInput",
                        GraphqlSemanticTypeKind::Object,
                        true,
                    ),
                }],
                GraphqlSemanticTypeRef::named(
                    "Subscription",
                    GraphqlSemanticTypeKind::Object,
                    false,
                ),
                true,
            )
            .unwrap(),
        );
        // Both Subscription + KeysetOrderByInput and SubscriptionKeyset +
        // OrderByInput claim the same name. Metadata order cannot choose one.
        for _ in 0..2 {
            assert!(matches!(
                restrict_input_fields(
                    &schema,
                    &semantics,
                    "SubscriptionKeysetOrderByInput",
                    &BTreeMap::new()
                ),
                Err(AiError::InvalidConfiguration(_))
            ));
            semantics.entities.reverse();
        }
    }

    #[test]
    fn semantic_input_ownership_schema_is_independent_of_field_metadata_order() {
        let (sdl, mut semantics) = input_collision_fixture(true);
        let schema = FinishedSchema::parse(&sdl).unwrap();
        let input_schema = |catalog: &GraphqlSemanticCatalog| {
            input_type_schema(
                &schema,
                catalog,
                "SubscriptionWhereInput",
                None,
                AiGraphqlQueryCapabilityLimits::default(),
                0,
                &mut Vec::new(),
            )
            .unwrap()
        };
        let first = input_schema(&semantics);
        for entity in &mut semantics.entities {
            entity.fields.reverse();
        }
        let reordered = input_schema(&semantics);
        assert_eq!(first, reordered);
        assert_eq!(sha256_json(&first), sha256_json(&reordered));
    }

    #[test]
    fn custom_scalar_and_bounded_scalar_list_roots_compile() {
        let base = semantic_catalog();
        let health = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Query,
            "Health",
            "Read bounded public health status.",
            Vec::new(),
            named("String", false),
            true,
        )
        .expect("health semantics")
        .with_result_disclosure(GraphqlSemanticResultDisclosure::new(
            GraphqlSemanticClassification::Public,
            GraphqlSemanticExport::Exportable,
        ))
        .expect("health result disclosure");
        let tags = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Query,
            "Tags",
            "Read bounded public tags.",
            Vec::new(),
            GraphqlSemanticTypeRef::list(false, None, named("String", false)),
            true,
        )
        .expect("tag semantics")
        .with_result_disclosure(
            GraphqlSemanticResultDisclosure::new(
                GraphqlSemanticClassification::Restricted,
                GraphqlSemanticExport::Exportable,
            )
            .with_maximum_items(10),
        )
        .expect("tag result disclosure");
        let secret = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Query,
            "SecretStatus",
            "Read a non-exportable secret status.",
            Vec::new(),
            named("String", false),
            true,
        )
        .expect("secret defaults fail-safe");
        let never_export = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Query,
            "InternalOnlyStatus",
            "Read a structurally internal-only status.",
            Vec::new(),
            named("String", false),
            true,
        )
        .expect("internal-only semantics")
        .with_result_disclosure(GraphqlSemanticResultDisclosure::new(
            GraphqlSemanticClassification::Restricted,
            GraphqlSemanticExport::NeverExport,
        ))
        .expect("internal-only result disclosure");
        let semantics = GraphqlSemanticCatalog::compose_with_custom(
            base.entities,
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            base.operations
                .into_iter()
                .chain([health, tags, secret, never_export]),
        )
        .expect("scalar root semantics");
        let sdl = query_sdl().replace(
            "ReadParent(id: ID!): Parent!",
            "ReadParent(id: ID!): Parent!\nHealth: String!\nTags: [String!]!\nSecretStatus: String!\nInternalOnlyStatus: String!",
        );
        let catalog = AiGraphqlQueryCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &sdl,
            &semantics,
            AiGraphqlQueryCapabilityLimits::default(),
        )
        .expect("scalar query capabilities");
        assert_eq!(catalog.capabilities().count(), 3);
        assert!(catalog.capabilities().all(|capability| {
            !matches!(
                capability.field_name(),
                "SecretStatus" | "InternalOnlyStatus"
            )
        }));
        let health = catalog
            .capabilities()
            .find(|capability| capability.field_name() == "Health")
            .expect("health capability")
            .compile(json!({ "arguments": {}, "fields": {}, "relationships": {} }))
            .expect("scalar plan");
        assert!(health.descriptor().document.contains("{ Health }"));
        let tags = catalog
            .capabilities()
            .find(|capability| capability.field_name() == "Tags")
            .expect("tags capability")
            .compile(json!({
                "arguments": {}, "fields": {}, "relationships": {}, "maximumItems": 5
            }))
            .expect("bounded scalar-list plan");
        assert!(tags.descriptor().document.contains("{ Tags }"));
        assert_eq!(
            tags.descriptor().maximum_classification,
            DataClassification::Restricted
        );
        tags.disclosure_schema()
            .evaluate(&json!({ "Tags": ["one", "two"] }))
            .expect("bounded scalar list discloses");
    }

    #[test]
    fn handwritten_recursive_inputs_remain_unsupported() {
        for input_name in ["CustomRecursiveInput", "ParentWhereInput"] {
            let base = semantic_catalog();
            let search = GraphqlSemanticOperationDescriptor::custom(
                GraphqlOperationKind::Query,
                "SearchParent",
                "Search reviewed parent records.",
                vec![GraphqlSemanticArgumentDescriptor {
                    graphql_name: "input".to_owned(),
                    description: "Recursive custom search expression.".to_owned(),
                    type_ref: GraphqlSemanticTypeRef::named(
                        input_name,
                        GraphqlSemanticTypeKind::Object,
                        false,
                    ),
                }],
                GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
                true,
            )
            .expect("custom query semantics");
            let semantics = GraphqlSemanticCatalog::compose_with_custom(
                base.entities,
                &GraphqlOperationCatalog::compose(std::iter::empty()),
                base.operations.into_iter().chain([search]),
            )
            .expect("recursive custom input semantics");
            let sdl = query_sdl()
            .replace(
                "ReadParent(id: ID!): Parent!",
                "ReadParent(id: ID!): Parent!\nSearchParent(input: CustomRecursiveInput!): Parent!",
            )
            .replace(
                "input PageInput { limit: Int, offset: Int }",
                "input PageInput { limit: Int, offset: Int }\ninput CustomRecursiveInput { next: CustomRecursiveInput }",
            ).replace("CustomRecursiveInput", input_name);
            assert!(matches!(
                AiGraphqlQueryCapabilityCatalog::compile_with_options(
                    "inventory",
                    GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
                    &sdl,
                    &semantics,
                    AiGraphqlQueryCapabilityLimits::default(),
                    AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
                        AiCustomInputDisclosure::new()
                            .with_declared_operation(GraphqlOperationKind::Query, "SearchParent")
                            .expect("declared operation"),
                    ),
                ),
                Err(AiError::InvalidConfiguration(message))
                    if message == "recursive query inputs are unsupported"
            ));
        }
    }

    #[test]
    fn capability_capacity_fails_instead_of_omitting_roots() {
        let limits = AiGraphqlQueryCapabilityLimits::new(
            4,
            64,
            64,
            8,
            4096,
            100,
            100,
            64 * 1024,
            1,
            4 * 1024 * 1024,
        )
        .expect("limits");
        let mut semantic = semantic_catalog();
        let duplicate = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Query,
            "AnotherParent",
            "Read another reviewed parent record.",
            Vec::new(),
            GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .expect("operation");
        semantic = GraphqlSemanticCatalog::compose_with_custom(
            semantic.entities.clone(),
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            semantic.operations.into_iter().chain([duplicate]),
        )
        .expect("catalog");
        let sdl = query_sdl().replace(
            "ReadParent(id: ID!): Parent!",
            "ReadParent(id: ID!): Parent!\nAnotherParent: Parent!",
        );
        assert!(matches!(
            AiGraphqlQueryCapabilityCatalog::compile(
                "inventory",
                GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
                &sdl,
                &semantic,
                limits,
            ),
            Err(AiError::InvalidConfiguration(_))
        ));
    }

    #[test]
    fn finished_schema_custom_query_without_semantics_fails_readiness() {
        let sdl = query_sdl().replace(
            "ReadParent(id: ID!): Parent!",
            "ReadParent(id: ID!): Parent!\nUndeclaredCustomRoot: String!",
        );
        assert!(matches!(
            AiGraphqlQueryCapabilityCatalog::compile(
                "inventory",
                GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
                &sdl,
                &semantic_catalog(),
                AiGraphqlQueryCapabilityLimits::default(),
            ),
            Err(AiError::InvalidConfiguration(_))
        ));
    }

    #[test]
    fn generated_aggregate_root_uses_typed_arguments_and_fixed_projection() {
        let semantic = aggregate_semantic_catalog();
        let catalog = AiGraphqlQueryCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            SDL,
            &semantic,
            AiGraphqlQueryCapabilityLimits::default(),
        )
        .expect("aggregate capabilities compile");
        let capability = catalog
            .capabilities()
            .find(|capability| capability.is_aggregate())
            .expect("aggregate capability");
        let compiled = capability
            .compile(json!({
                "arguments": {
                    "groupBy": ["name"],
                    "metrics": [{ "operator": "SUM", "field": "amount" }]
                },
                "maximumItems": 5
            }))
            .expect("aggregate query compiles");
        assert!(
            compiled
                .descriptor()
                .document
                .contains("ParentAggregate(groupBy: $v0, groupLimit: $v1, metrics: $v2)")
        );
        assert!(compiled.descriptor().document.contains(
            "groups { field operator kind value } metrics { field operator kind value }"
        ));
        assert_eq!(compiled.variables()["v0"][0], json!("name"));
        assert_eq!(compiled.variables()["v1"], json!(5));
        assert_eq!(compiled.variables()["v2"][0]["operator"], json!("SUM"));
        assert_eq!(
            compiled.descriptor().maximum_classification,
            DataClassification::Restricted
        );
        compiled
            .disclosure_schema()
            .evaluate(&json!({
                "ParentAggregate": [{
                    "groups": [{
                        "field": "name", "operator": null, "kind": "TEXT", "value": "A"
                    }],
                    "metrics": [{
                        "field": "amount", "operator": "SUM", "kind": "INTEGRAL", "value": "42"
                    }]
                }]
            }))
            .expect("exact aggregate identities disclose");
        assert_eq!(
            compiled.disclosure_schema().evaluate(&json!({
                "ParentAggregate": [{
                    "groups": [{
                        "field": "name", "operator": null, "kind": "TEXT", "value": "A"
                    }],
                    "metrics": [{
                        "field": "name", "operator": "SUM", "kind": "TEXT", "value": "42"
                    }]
                }]
            })),
            Err(crate::AiDisclosureError::IdentityMismatch)
        );
    }

    #[test]
    fn snake_aggregate_bound_is_server_injected_and_not_model_selected() {
        for name in ["group_limit", "GROUP_LIMIT"] {
            let sdl = SDL.replace("groupLimit", name);
            let semantic = aggregate_semantic_catalog_bound(name);
            let catalog = AiGraphqlQueryCapabilityCatalog::compile(
                "inventory",
                GraphqlExecutionTargetId::parse("inventory.graphql").unwrap(),
                &sdl,
                &semantic,
                AiGraphqlQueryCapabilityLimits::default(),
            )
            .expect("canonical aggregate bound spelling compiles");
            let capability = catalog.capabilities().find(|c| c.is_aggregate()).unwrap();
            let mut plan = json!({"arguments": {"groupBy": ["name"], "metrics": [{"operator": "SUM", "field": "amount"}]}, "maximumItems": 5});
            let compiled = capability.compile(plan.clone()).unwrap();
            let prefix = format!("{name}: $");
            let variable = compiled
                .descriptor()
                .document
                .split_once(&prefix)
                .unwrap()
                .1
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .next()
                .unwrap();
            assert_eq!(compiled.variables()[variable], json!(5));
            plan["arguments"][name] = json!(999);
            assert!(capability.compile(plan).is_err());
        }
    }

    #[test]
    fn aggregate_disclosure_uses_only_owning_entity_and_exact_selected_fields() {
        let semantic = aggregate_semantic_catalog();
        let catalog = AiGraphqlQueryCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            SDL,
            &semantic,
            AiGraphqlQueryCapabilityLimits::default(),
        )
        .expect("aggregate capabilities compile");
        let capability = catalog
            .capabilities()
            .find(|capability| capability.is_aggregate())
            .expect("aggregate capability");
        let confidential = capability
            .compile(json!({
                "arguments": {
                    "groupBy": ["name"],
                    "metrics": [{ "operator": "MIN", "field": "name" }]
                },
                "maximumItems": 2
            }))
            .expect("confidential aggregate compiles");
        let restricted = capability
            .compile(json!({
                "arguments": {
                    "groupBy": ["name"],
                    "metrics": [{ "operator": "SUM", "field": "amount" }]
                },
                "maximumItems": 2
            }))
            .expect("restricted aggregate compiles");
        assert_eq!(
            confidential.descriptor().maximum_classification,
            DataClassification::Confidential
        );
        assert_eq!(
            restricted.descriptor().maximum_classification,
            DataClassification::Restricted
        );
        assert_ne!(
            confidential.plan_fingerprint(),
            restricted.plan_fingerprint()
        );
        assert_ne!(
            confidential.disclosure_schema().fingerprint(),
            restricted.disclosure_schema().fingerprint()
        );
        assert_ne!(
            confidential.descriptor().result_projection,
            restricted.descriptor().result_projection
        );
        confidential
            .disclosure_schema()
            .evaluate(&json!({
                "ParentAggregate": [{
                    "groups": [{
                        "field": "name", "operator": null, "kind": "TEXT", "value": "A"
                    }],
                    "metrics": [{
                        "field": "name", "operator": "MIN", "kind": "TEXT", "value": "A"
                    }]
                }]
            }))
            .expect("selected confidential identities disclose");
        assert_eq!(
            confidential.disclosure_schema().evaluate(&json!({
                "ParentAggregate": [{
                    "groups": [{
                        "field": "name", "operator": null, "kind": "TEXT", "value": "A"
                    }],
                    "metrics": [{
                        "field": "amount", "operator": "SUM", "kind": "INTEGRAL", "value": "7"
                    }]
                }]
            })),
            Err(crate::AiDisclosureError::IdentityMismatch)
        );
    }

    #[test]
    fn server_fixed_object_lists_compile_without_paging_arguments() {
        let mut base = semantic_catalog();
        base.entities.push(GraphqlEntitySemanticMetadata {
            generated_input_members: Vec::new(),
            entity_name: "SearchDetail".to_owned(),
            description: "One resolver-owned search detail.".to_owned(),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: vec![
                scalar_field(
                    "type",
                    GraphqlSemanticClassification::Internal,
                    GraphqlSemanticExport::Exportable,
                ),
                scalar_field(
                    "value",
                    GraphqlSemanticClassification::Internal,
                    GraphqlSemanticExport::Exportable,
                ),
            ]
            .into_boxed_slice(),
            label_fields: Vec::new(),
            record_version: None,
        });
        base.entities.push(GraphqlEntitySemanticMetadata {
            generated_input_members: Vec::new(),
            entity_name: "SearchResult".to_owned(),
            description: "One resolver-owned search hit.".to_owned(),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: vec![
                GraphqlSemanticFieldMetadata {
                    field_name: "cardNo".to_owned(),
                    description: "Public card number.".to_owned(),
                    type_ref: named("Int", false),
                    selectable: true,
                    filter_operators: Vec::new(),
                    filter_input: None,
                    sortable: false,
                    groupable: false,
                    aggregate_operators: Vec::new(),
                    aggregate_value_kind: None,
                    relationship: None,
                    classification: GraphqlSemanticClassification::Internal,
                    export: GraphqlSemanticExport::Exportable,
                    has_field_policy: false,
                },
                scalar_field(
                    "cardCode",
                    GraphqlSemanticClassification::Internal,
                    GraphqlSemanticExport::Exportable,
                ),
                GraphqlSemanticFieldMetadata {
                    field_name: "details".to_owned(),
                    description: "Resolver-owned details.".to_owned(),
                    type_ref: GraphqlSemanticTypeRef::list(
                        false,
                        Some(4),
                        GraphqlSemanticTypeRef::named(
                            "SearchDetail",
                            GraphqlSemanticTypeKind::Object,
                            false,
                        ),
                    ),
                    selectable: true,
                    filter_operators: Vec::new(),
                    filter_input: None,
                    sortable: false,
                    groupable: false,
                    aggregate_operators: Vec::new(),
                    aggregate_value_kind: None,
                    relationship: Some(GraphqlSemanticRelationshipDescriptor {
                        target: "SearchDetail".to_owned(),
                        cardinality: GraphqlSemanticRelationshipCardinality::Many,
                        arguments: Vec::new(),
                        collection_bound: Some(GraphqlSemanticCollectionBound::server_fixed(4)),
                    }),
                    classification: GraphqlSemanticClassification::Internal,
                    export: GraphqlSemanticExport::Exportable,
                    has_field_policy: false,
                },
            ]
            .into_boxed_slice(),
            label_fields: Vec::new(),
            record_version: None,
        });
        base.entities.push(GraphqlEntitySemanticMetadata {
            generated_input_members: Vec::new(),
            entity_name: "SearchPayload".to_owned(),
            description: "Bounded resolver-owned search payload.".to_owned(),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: vec![
                GraphqlSemanticFieldMetadata {
                    field_name: "elapsedMs".to_owned(),
                    description: "Resolver elapsed time.".to_owned(),
                    type_ref: named("Int", false),
                    selectable: true,
                    filter_operators: Vec::new(),
                    filter_input: None,
                    sortable: false,
                    groupable: false,
                    aggregate_operators: Vec::new(),
                    aggregate_value_kind: None,
                    relationship: None,
                    classification: GraphqlSemanticClassification::Internal,
                    export: GraphqlSemanticExport::Exportable,
                    has_field_policy: false,
                },
                GraphqlSemanticFieldMetadata {
                    field_name: "totalCount".to_owned(),
                    description: "Total matching count.".to_owned(),
                    type_ref: named("Int", false),
                    selectable: true,
                    filter_operators: Vec::new(),
                    filter_input: None,
                    sortable: false,
                    groupable: false,
                    aggregate_operators: Vec::new(),
                    aggregate_value_kind: None,
                    relationship: None,
                    classification: GraphqlSemanticClassification::Internal,
                    export: GraphqlSemanticExport::Exportable,
                    has_field_policy: false,
                },
                GraphqlSemanticFieldMetadata {
                    field_name: "items".to_owned(),
                    description: "Hard-bounded search hits.".to_owned(),
                    type_ref: GraphqlSemanticTypeRef::list(
                        false,
                        Some(5),
                        GraphqlSemanticTypeRef::named(
                            "SearchResult",
                            GraphqlSemanticTypeKind::Object,
                            false,
                        ),
                    ),
                    selectable: true,
                    filter_operators: Vec::new(),
                    filter_input: None,
                    sortable: false,
                    groupable: false,
                    aggregate_operators: Vec::new(),
                    aggregate_value_kind: None,
                    relationship: Some(GraphqlSemanticRelationshipDescriptor {
                        target: "SearchResult".to_owned(),
                        cardinality: GraphqlSemanticRelationshipCardinality::Many,
                        arguments: Vec::new(),
                        collection_bound: Some(GraphqlSemanticCollectionBound::server_fixed(5)),
                    }),
                    classification: GraphqlSemanticClassification::Internal,
                    export: GraphqlSemanticExport::Exportable,
                    has_field_policy: false,
                },
            ]
            .into_boxed_slice(),
            label_fields: Vec::new(),
            record_version: None,
        });
        let search = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Query,
            "SearchCards",
            "Search reviewed card records.",
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "query".to_owned(),
                description: "Exact public search text.".to_owned(),
                type_ref: named("String", false),
            }],
            GraphqlSemanticTypeRef::named("SearchPayload", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .expect("search operation");
        let semantics = GraphqlSemanticCatalog::compose_with_custom(
            base.entities,
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            base.operations.into_iter().chain([search]),
        )
        .expect("search catalogue");
        let sdl = query_sdl().replace(
            "ReadParent(id: ID!): Parent!",
            "ReadParent(id: ID!): Parent!\nSearchCards(query: String!): SearchPayload!",
        ) + r#"
        type SearchPayload { items: [SearchResult!]! elapsedMs: Int! totalCount: Int! }
        type SearchResult { cardNo: Int! cardCode: String! details: [SearchDetail!]! }
        type SearchDetail { type: String! value: String! }
        "#;
        let catalog = AiGraphqlQueryCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &sdl,
            &semantics,
            AiGraphqlQueryCapabilityLimits::default(),
        )
        .expect("search capability compiles");
        let capability = catalog
            .capabilities()
            .find(|capability| capability.field_name() == "SearchCards")
            .expect("search capability");
        assert!(
            capability
                .argument_schema()
                .pointer("/properties/relationships/properties/items/properties/maximumItems")
                .is_none()
        );
        let compiled = capability
            .compile(json!({
                "arguments": { "query": "Toby Martin" },
                "fields": { "elapsedMs": true, "totalCount": true },
                "relationships": {
                    "items": {
                        "arguments": {},
                        "fields": { "cardCode": true, "cardNo": true },
                        "relationships": {
                            "details": {
                                "arguments": {},
                                "fields": { "type": true, "value": true },
                                "relationships": {}
                            }
                        }
                    }
                }
            }))
            .expect("fixed-list plan compiles");
        assert!(compiled.descriptor().document.contains("items {"));
        assert!(!compiled.descriptor().document.contains("page:"));
        compiled
            .disclosure_schema()
            .evaluate(&json!({
                "SearchCards": {
                    "elapsedMs": 1,
                    "totalCount": 1,
                    "items": [{
                        "cardNo": 1,
                        "cardCode": "A",
                        "details": [{"type": "phone", "value": "1"}]
                    }]
                }
            }))
            .expect("authoritative fixed ceilings disclose");
        assert!(matches!(
            capability.compile(json!({
                "arguments": { "query": "Toby Martin" },
                "fields": { "elapsedMs": true },
                "relationships": {
                    "items": {
                        "arguments": {},
                        "maximumItems": 10,
                        "fields": { "cardNo": true },
                        "relationships": {}
                    }
                }
            })),
            Err(AiError::InvalidInput(_))
        ));
    }

    /// A mutation that takes a `@transientInput` argument has no typed
    /// capability: classifying it for AI execution fails the catalogue.
    #[test]
    fn mutation_capabilities_refuse_transient_arguments() {
        let semantics = mutation_semantic_catalog();
        let compile = |sdl: &str| {
            AiGraphqlMutationCapabilityCatalog::compile_with_options(
                "inventory",
                GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
                sdl,
                &semantics,
                AiGraphqlQueryCapabilityLimits::default(),
                AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
                    AiCustomInputDisclosure::new()
                        .with_exportable_field("ParentMutationInput", "name")
                        .expect("declared field"),
                ),
            )
        };
        let marked = |root: &str, argument: &str| {
            let plain = format!("{root}({argument})");
            assert!(SDL.contains(&plain), "{plain}");
            SDL.replace(&plain, &format!("{root}({argument} @transientInput)"))
        };
        // Automatic and approval-required roots are both refused.
        for root in ["CreateParent", "UpdateParent"] {
            assert!(matches!(
                compile(&marked(root, "input: ParentMutationInput!")),
                Err(AiError::InvalidConfiguration(message)) if message.contains("transient")
            ));
        }
        // A classified root whose result is not exportable would be left out
        // of the catalogue anyway. With a marked argument it is still an
        // error, not a silent omission.
        assert!(SDL.contains("HiddenMutation: String!"));
        assert!(matches!(
            compile(&SDL.replace(
                "HiddenMutation: String!",
                "HiddenMutation(proof: String @transientInput): String!"
            )),
            Err(AiError::InvalidConfiguration(message)) if message.contains("transient")
        ));
        for (sdl, coordinate) in [
            (marked("children", "page: PageInput"), "Parent.children"),
            (
                SDL.replace(
                    "name: String!, credential",
                    "name: String! @transientInput, credential",
                ),
                "ParentMutationInput.name",
            ),
        ] {
            assert!(
                matches!(
                    compile(&sdl),
                    Err(AiError::InvalidConfiguration(message))
                        if message == format!("AI capability maps a transient argument at {coordinate}")
                ),
                "{coordinate}"
            );
        }
        // A prohibited root stays structurally absent, marker or not.
        let catalog = compile(&marked("DeleteParent", "id: ID!")).expect("prohibited root");
        assert_eq!(catalog.capabilities().count(), 2);
        for capability in catalog.capabilities() {
            let schema = serde_json::to_string(capability.argument_schema()).expect("schema");
            assert!(!schema.contains("transient"), "{schema}");
        }
    }

    #[test]
    fn mutation_capabilities_refuse_transient_input_object_fields() {
        let semantics = mutation_semantic_catalog();
        assert!(SDL.contains("name: String!"));
        let marked_sdl = SDL.replace("name: String!", "name: String! @transientInput");
        let result = AiGraphqlMutationCapabilityCatalog::compile_with_options(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &marked_sdl,
            &semantics,
            AiGraphqlQueryCapabilityLimits::default(),
            AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
                AiCustomInputDisclosure::new()
                    .with_exportable_field("ParentMutationInput", "name")
                    .expect("declared field"),
            ),
        );
        assert!(
            matches!(
                result,
                Err(AiError::InvalidConfiguration(message)) if message.contains("transient")
            ),
            "mutation capability referencing an input object with an @transientInput field must be refused"
        );
    }

    #[test]
    fn mutation_capabilities_are_typed_classified_and_default_prohibited() {
        let semantics = mutation_semantic_catalog();
        // Handwritten mutation inputs disclose nothing by default, and an
        // undeclared required field cannot be silently omitted.
        assert!(matches!(
            AiGraphqlMutationCapabilityCatalog::compile(
                "inventory",
                GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
                SDL,
                &semantics,
                AiGraphqlQueryCapabilityLimits::default(),
            ),
            Err(AiError::InvalidConfiguration(message))
                if message.contains("required custom input field ") && message.ends_with(" has no declared disclosure")
        ));
        let catalog = AiGraphqlMutationCapabilityCatalog::compile_with_options(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            SDL,
            &semantics,
            AiGraphqlQueryCapabilityLimits::default(),
            AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
                AiCustomInputDisclosure::new()
                    .with_exportable_field("ParentMutationInput", "name")
                    .expect("declared field"),
            ),
        )
        .expect("mutation capabilities compile");
        assert_eq!(catalog.capabilities().count(), 2);
        assert!(catalog.capabilities().all(|capability| !matches!(
            capability.field_name(),
            "DeleteParent" | "HiddenMutation"
        )));

        let automatic = catalog
            .capabilities()
            .find(|capability| capability.field_name() == "CreateParent")
            .expect("automatic mutation");
        assert_eq!(
            automatic.execution_policy(),
            AiMutationExecutionPolicy::Automatic
        );
        assert_eq!(automatic.target_id().as_str(), "inventory.graphql");
        assert_eq!(
            automatic.semantic_catalog_fingerprint(),
            semantics.fingerprint
        );
        let schema = serde_json::to_string(automatic.argument_schema()).expect("schema");
        assert!(schema.contains("name"));
        assert!(!schema.contains("credential"));
        let compiled = automatic
            .compile(json!({
                "arguments": { "input": { "name": "Reviewed" } },
                "fields": { "id": true, "name": true },
                "relationships": {}
            }))
            .expect("automatic mutation plan compiles");
        assert!(compiled.descriptor().document.starts_with("mutation "));
        assert_eq!(
            compiled.descriptor().maturity,
            ToolMaturity::AutonomousWrite
        );
        assert_eq!(compiled.descriptor().approval, AiApprovalRule::None);
        assert_eq!(compiled.descriptor().risk, AiToolRisk::NonIdempotentWrite);
        assert!(!compiled.descriptor().idempotent);
        assert!(matches!(
            automatic.compile(json!({
                "arguments": { "input": { "name": "Reviewed", "credential": "secret" } },
                "fields": { "id": true },
                "relationships": {}
            })),
            Err(AiError::InvalidInput(_))
        ));

        let supervised = catalog
            .capabilities()
            .find(|capability| capability.field_name() == "UpdateParent")
            .expect("approval-required mutation");
        let compiled = supervised
            .compile(json!({
                "arguments": { "input": { "name": "Changed" } },
                "fields": { "id": true },
                "relationships": {}
            }))
            .expect("supervised mutation plan compiles");
        assert_eq!(
            compiled.execution_policy(),
            AiMutationExecutionPolicy::ApprovalRequired
        );
        assert_eq!(
            compiled.descriptor().maturity,
            ToolMaturity::SupervisedWrite
        );
        assert_eq!(compiled.descriptor().approval, AiApprovalRule::OneShot);
    }

    #[test]
    fn replayable_subscription_compiles_bounded_exact_condition() {
        let catalog = AiGraphqlSubscriptionCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &subscription_sdl(),
            &subscription_semantic_catalog(GraphqlSubscriptionReplayMode::ReplayThenLive),
            AiGraphqlSubscriptionCapabilityLimits::default(),
        )
        .expect("replayable subscription capabilities");
        assert_eq!(catalog.capabilities().count(), 1);
        let capability = catalog.capabilities().next().expect("capability");
        assert_eq!(capability.field_name(), "ParentChanged");
        assert!(
            capability.base.argument_schema.validator.get().is_some(),
            "catalogue validation should retain the compiled closed schema"
        );
        assert!(
            capability
                .base
                .compact_argument_schema
                .validator
                .get()
                .is_some(),
            "catalogue validation should retain the compiled compact schema"
        );
        let compiled = capability
            .compile(json!({
                "arguments": { "id": "parent-1" },
                "fields": { "id": true, "name": true },
                "relationships": {},
                "condition": { "field": "id", "operator": "equal", "value": "parent-1" },
                "timeoutSeconds": 60,
                "maximumEvents": 10
            }))
            .expect("bounded subscription plan");
        let condition_schema = &capability.condition_values["id"];
        let validator = condition_schema
            .validator
            .get()
            .and_then(Option::as_ref)
            .expect("closed plan cached the condition value validator");
        let cloned = capability.clone();
        let compact = json!({
            "arguments": { "id": "parent-1" },
            "selections": ["id", "name"],
            "relationshipArguments": {},
            "relationshipMaximumItems": {},
            "condition": { "field": "id", "operator": "equal", "value": "parent-1" },
            "timeoutSeconds": 60,
            "maximumEvents": 10
        });
        let compact_compiled = cloned
            .compile_compact(compact.clone())
            .expect("bounded compact subscription plan");
        assert_eq!(compact_compiled.condition(), compiled.condition());
        assert_eq!(compact_compiled.variables(), compiled.variables());
        assert!(std::ptr::eq(
            validator,
            cloned.condition_values["id"]
                .validator
                .get()
                .and_then(Option::as_ref)
                .expect("compact plan uses the same cached validator")
        ));
        let mut wrong_type = compact;
        wrong_type["condition"]["value"] = json!(false);
        assert!(matches!(
            cloned.compile_compact(wrong_type),
            Err(AiError::InvalidInput(_))
        ));
        assert!(compiled.descriptor().document.starts_with("subscription "));
        assert_eq!(compiled.timeout_seconds(), 60);
        assert_eq!(compiled.maximum_events(), 10);
        assert_eq!(
            compiled
                .descriptor()
                .graphql_contract
                .as_ref()
                .and_then(GraphqlOperationContract::semantic_operation)
                .map(|binding| binding.kind()),
            Some(crate::GraphqlGeneratedOperationKind::Subscription)
        );
        assert!(matches!(
            capability.compile(json!({
                "arguments": {}, "fields": { "name": true }, "relationships": {},
                "condition": { "field": "id", "operator": "equal", "value": "parent-1" },
                "timeoutSeconds": 60, "maximumEvents": 10
            })),
            Err(AiError::InvalidInput(_))
        ));
    }

    /// A replayable subscription renders the broker signature of its root
    /// arguments and selections, and summarizes the observation bounds and
    /// completion conditions a wait takes, without touching its fingerprint.
    #[test]
    fn replayable_subscription_has_a_compact_signature_and_observation_summary() {
        let compile = || {
            AiGraphqlSubscriptionCapabilityCatalog::compile(
                "inventory",
                GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
                &subscription_sdl(),
                &subscription_semantic_catalog(GraphqlSubscriptionReplayMode::ReplayThenLive),
                AiGraphqlSubscriptionCapabilityLimits::default(),
            )
            .expect("replayable subscription capabilities")
        };
        let catalog = compile();
        let capability = catalog.capabilities().next().expect("capability");
        let signature = capability.capability_signature().expect("signature");
        assert_eq!(signature.operation(), "ParentChanged");
        let rendered = signature.signature();
        assert!(rendered.starts_with("ParentChanged("), "{rendered}");
        assert!(rendered.contains("id"), "{rendered}");
        assert!(!rendered.contains("maximumItems"), "{rendered}");
        let summary = signature.summary();
        assert!(summary.get("maximumItems").is_none(), "{summary}");
        assert_eq!(
            capability.observation_summary(),
            json!({
                "maximumTimeoutSeconds": 120,
                "maximumEvents": 20,
                "conditions": [{"field": "id", "operators": ["equal"]}],
            })
        );
        assert_eq!(capability.maximum_duration_seconds(), 120);
        assert_eq!(capability.maximum_events(), 20);
        // Rendering is a presentation: the fingerprint is deterministic.
        assert_eq!(
            compile()
                .capabilities()
                .next()
                .expect("capability")
                .fingerprint(),
            capability.fingerprint()
        );
    }

    #[test]
    fn best_effort_subscription_is_not_a_durable_capability() {
        let catalog = AiGraphqlSubscriptionCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &subscription_sdl(),
            &subscription_semantic_catalog(GraphqlSubscriptionReplayMode::BestEffort),
            AiGraphqlSubscriptionCapabilityLimits::default(),
        )
        .expect("best-effort semantics remain valid but ineligible");
        assert_eq!(catalog.capabilities().count(), 0);
    }

    #[test]
    fn mixed_subscription_schema_compiles_only_replayable_root() {
        let base = subscription_semantic_catalog(GraphqlSubscriptionReplayMode::ReplayThenLive);
        let best_effort = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Subscription,
            "StatusTick",
            "Observe best-effort status ticks.",
            Vec::new(),
            GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .expect("best-effort subscription")
        .with_subscription_observation(GraphqlSubscriptionObservationDescriptor {
            replay_mode: GraphqlSubscriptionReplayMode::BestEffort,
            maximum_duration_seconds: None,
            maximum_events: None,
            condition_fields: Vec::new(),
        })
        .expect("best-effort observation");
        let semantics = GraphqlSemanticCatalog::compose_with_custom(
            base.entities,
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            base.operations.into_iter().chain([best_effort]),
        )
        .expect("mixed subscription semantics");
        let sdl = subscription_sdl().replace(
            "type Subscription { ParentChanged(id: ID): Parent!, HiddenTick: String! }",
            "type Subscription { ParentChanged(id: ID): Parent!, HiddenTick: String!, StatusTick: Parent! }",
        );
        let catalog = AiGraphqlSubscriptionCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &sdl,
            &semantics,
            AiGraphqlSubscriptionCapabilityLimits::default(),
        )
        .expect("mixed subscription catalogue");
        let capabilities = catalog.capabilities().collect::<Vec<_>>();
        assert_eq!(capabilities.len(), 1);
        assert_eq!(capabilities[0].field_name(), "ParentChanged");
    }

    #[test]
    fn orm_field_description_flows_into_index_and_changes_fingerprints() {
        let first_semantics = semantic_catalog();
        let mut described_entities = first_semantics.entities.clone();
        described_entities
            .iter_mut()
            .find(|entity| entity.entity_name == "Parent")
            .and_then(|entity| {
                entity
                    .fields
                    .iter_mut()
                    .find(|field| field.field_name == "name")
            })
            .expect("public name field")
            .description = "Customer-facing account display name.".to_owned();
        let second_semantics = GraphqlSemanticCatalog::compose_with_custom(
            described_entities,
            &GraphqlOperationCatalog::compose(std::iter::empty()),
            first_semantics.operations.clone(),
        )
        .expect("described semantics should recompose");
        let sdl = query_sdl();
        let target = GraphqlExecutionTargetId::parse("inventory.graphql").expect("target");
        let first_catalogue = AiGraphqlQueryCapabilityCatalog::compile(
            "inventory",
            target.clone(),
            &sdl,
            &first_semantics,
            AiGraphqlQueryCapabilityLimits::default(),
        )
        .expect("first catalogue");
        let second_catalogue = AiGraphqlQueryCapabilityCatalog::compile(
            "inventory",
            target.clone(),
            &sdl,
            &second_semantics,
            AiGraphqlQueryCapabilityLimits::default(),
        )
        .expect("second catalogue");
        let first_index = crate::AiCapabilityIndex::compile(
            target.clone(),
            first_catalogue.finished_schema_fingerprint(),
            &first_semantics,
            Some(&first_catalogue),
            None,
            None,
            Vec::new(),
            "target-policy-v1",
            crate::AiCapabilityIndexLimits::default(),
        )
        .expect("first index");
        let second_index = crate::AiCapabilityIndex::compile(
            target,
            second_catalogue.finished_schema_fingerprint(),
            &second_semantics,
            Some(&second_catalogue),
            None,
            None,
            Vec::new(),
            "target-policy-v1",
            crate::AiCapabilityIndexLimits::default(),
        )
        .expect("second index");
        assert_ne!(first_semantics.fingerprint, second_semantics.fingerprint);
        assert_ne!(
            first_catalogue.fingerprint(),
            second_catalogue.fingerprint()
        );
        assert_ne!(first_index.fingerprint(), second_index.fingerprint());
        let result = second_index
            .search(&crate::AiCapabilitySearchQuery {
                text: "customer-facing display name".to_owned(),
                namespace: Some("inventory".to_owned()),
                kind: Some(crate::AiCapabilityKind::GeneratedEntity),
                entity_or_operation: None,
                maximum_results: 3,
            })
            .expect("new field description should be searchable");
        assert!(!result.candidates.is_empty());
        // Roots of one entity are found through their entity capability.
        assert!(
            result
                .candidates
                .iter()
                .all(|candidate| !candidate.operations.is_empty())
        );
    }

    #[test]
    fn capability_signatures_recover_input_type_names_once_per_capability() {
        // Broker describe and describe_type render a signature on every call.
        // Recovering its type names regenerates the whole compact schema, so
        // it must happen once per capability, not once per call.
        let catalogue = catalog();
        let capability = catalogue.capabilities().next().expect("capability");
        let first = capability.capability_signature().expect("signature");
        let shared = capability.shared_type_plan_schema().expect("shared");
        let clone = capability.clone();
        REGENERATED_TYPE_NAMES.with(|count| count.set(0));
        for _ in 0..3 {
            assert_eq!(capability.capability_signature().expect("signature"), first);
            assert_eq!(clone.capability_signature().expect("signature"), first);
            assert_eq!(
                capability.shared_type_plan_schema().expect("shared"),
                shared
            );
        }
        assert_eq!(REGENERATED_TYPE_NAMES.with(std::cell::Cell::get), 0);
    }

    #[test]
    fn capability_signature_is_compact_and_expands_every_named_type() {
        let catalogue = catalog();
        for capability in catalogue.capabilities() {
            let signature = capability.capability_signature().expect("signature");
            assert_eq!(
                &signature.plan_schema().expand().expect("expanded"),
                capability.compact_argument_schema(),
                "the signature is rendered from the unchanged closed schema"
            );
            let summary = signature.summary();
            assert!(
                summary["signature"]
                    .as_str()
                    .expect("signature text")
                    .starts_with(&format!("{}(", capability.field_name()))
            );
            let summary_bytes = serde_json::to_vec(&summary).expect("summary").len();
            let schema_bytes = serde_json::to_vec(capability.compact_argument_schema())
                .expect("schema")
                .len();
            assert!(
                summary_bytes < schema_bytes,
                "{}: {summary_bytes} >= {schema_bytes}",
                capability.field_name()
            );
            for name in signature.type_names() {
                let page = signature
                    .describe_type(&name, 0, crate::AI_CAPABILITY_TYPE_PAGE_MAXIMUM)
                    .unwrap_or_else(|| panic!("{name} expands"));
                assert_eq!(page["type"], name.as_str());
            }
            // Every input type the summary names is a GraphQL input type.
            for name in summary["inputTypes"].as_array().into_iter().flatten() {
                assert!(
                    !name.as_str().expect("type name").starts_with("Type"),
                    "{name} is named after its GraphQL input type"
                );
            }
        }
    }

    #[test]
    fn query_roots_of_one_entity_share_one_entity_capability() {
        let semantics = semantic_catalog();
        let catalogue = catalog();
        let target = GraphqlExecutionTargetId::parse("inventory.graphql").expect("target");
        let index = crate::AiCapabilityIndex::compile(
            target,
            catalogue.finished_schema_fingerprint(),
            &semantics,
            Some(&catalogue),
            None,
            None,
            Vec::new(),
            "target-policy-v1",
            crate::AiCapabilityIndexLimits::default(),
        )
        .expect("index");
        let roots = catalogue.capabilities().collect::<Vec<_>>();
        let mut entities = BTreeSet::new();
        for root in &roots {
            // Each root keeps its own query entry, identity and fingerprint.
            let entry = index.entry(root.id()).expect("root entry");
            assert_eq!(entry.kind, crate::AiCapabilityKind::GeneratedQuery);
            assert_eq!(entry.capability_fingerprint, root.fingerprint());
            assert!(entry.operations.is_empty());
            let Some(entity) = index.entity_entry_of(root.id()) else {
                assert!(entry.entity_name.is_none());
                continue;
            };
            entities.insert(entity.id.clone());
            assert_eq!(entity.kind, crate::AiCapabilityKind::GeneratedEntity);
            assert_eq!(entity.entity_name, entry.entity_name);
            assert_eq!(
                entity.operation_shape,
                crate::AiCapabilityOperationShape::Entity
            );
            assert!(entity.id.as_str().starts_with("inventory.entity."));
            assert_eq!(
                index.operation_entry(&entity.id, root.field_name()),
                Some(entry)
            );
            // A grouped root is never a discoverable entry of its own.
            assert!(index.entries().all(|listed| &listed.id != root.id()));
        }
        assert!(!entities.is_empty());
        let standalone = roots
            .iter()
            .filter(|root| index.entity_entry_of(root.id()).is_none())
            .count();
        assert_eq!(
            index.entries().len(),
            entities.len() + standalone,
            "the index holds one entry per entity, not one per root"
        );
        assert_eq!(
            index
                .entries()
                .filter(|entry| entry.kind == crate::AiCapabilityKind::GeneratedEntity)
                .count(),
            entities.len()
        );
        // Deserialization rebuilds the grouped root entries exactly.
        let decoded: crate::AiCapabilityIndex =
            serde_json::from_str(&serde_json::to_string(&index).expect("encode")).expect("decode");
        assert_eq!(decoded, index);
        for root in &roots {
            assert_eq!(decoded.entry(root.id()), index.entry(root.id()));
        }
        // An index set resolves grouped roots to their owning index, and the
        // per-root ranking lists roots, never entity entries.
        let set = crate::AiCapabilityIndexSet::compile([std::sync::Arc::new(index.clone())])
            .expect("set");
        for root in &roots {
            assert_eq!(
                set.entry(root.id()).map(|(_, entry)| entry),
                index.entry(root.id())
            );
        }
        let query = crate::AiCapabilitySearchQuery {
            text: "parent".to_owned(),
            namespace: None,
            kind: Some(crate::AiCapabilityKind::GeneratedQuery),
            entity_or_operation: None,
            maximum_results: 32,
        };
        let operations = set.ranked_operation_matches(&query).expect("operations");
        assert!(!operations.is_empty());
        assert!(operations.iter().all(|candidate| {
            candidate.entry().kind == crate::AiCapabilityKind::GeneratedQuery
        }));
        let entity_matches = set
            .ranked_matches(&crate::AiCapabilitySearchQuery {
                kind: None,
                ..query
            })
            .expect("entities");
        assert!(entity_matches.iter().any(|candidate| {
            candidate.entry().kind == crate::AiCapabilityKind::GeneratedEntity
                && candidate.candidate().operations.len() == candidate.entry().operations.len()
        }));
    }

    fn custom_input_fixture() -> (String, GraphqlSemanticCatalog) {
        let sdl = query_sdl()
            .replace(
                "          ReadParent(id: ID!): Parent!\n",
                "          ReadParent(id: ID!): Parent!\n          LookupParent(input: LookupInput, scoped: ParentLookupInput): Parent\n",
            )
            .replace(
                "        input PageInput { limit: Int, offset: Int }\n",
                "        input PageInput { limit: Int, offset: Int }\n        input LookupInput { name: String, ownerEmail: String }\n        input ParentLookupInput { name: String, credential: String }\n",
            );
        let mut semantics = semantic_catalog();
        let lookup = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Query,
            "LookupParent",
            "Look up one reviewed parent record.",
            vec![
                GraphqlSemanticArgumentDescriptor {
                    graphql_name: "input".to_owned(),
                    description: "Reviewed lookup criteria.".to_owned(),
                    type_ref: GraphqlSemanticTypeRef::named(
                        "LookupInput",
                        GraphqlSemanticTypeKind::Object,
                        true,
                    ),
                },
                GraphqlSemanticArgumentDescriptor {
                    graphql_name: "scoped".to_owned(),
                    description: "Reviewed scoped lookup criteria.".to_owned(),
                    type_ref: GraphqlSemanticTypeRef::named(
                        "ParentLookupInput",
                        GraphqlSemanticTypeKind::Object,
                        true,
                    ),
                },
            ],
            GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, true),
            true,
        )
        .expect("custom lookup is valid");
        semantics.operations.push(lookup);
        let semantics =
            GraphqlSemanticCatalog::compose_descriptors(semantics.entities, semantics.operations)
                .expect("custom lookup catalogue validates");
        (sdl, semantics)
    }

    fn custom_input_lookup_schema(options: AiGraphqlQueryCapabilityOptions) -> String {
        let (sdl, semantics) = custom_input_fixture();
        let catalog = AiGraphqlQueryCapabilityCatalog::compile_with_options(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &sdl,
            &semantics,
            AiGraphqlQueryCapabilityLimits::default(),
            options,
        )
        .expect("custom lookup capabilities compile");
        let capability = catalog
            .capabilities()
            .find(|capability| capability.field_name() == "LookupParent")
            .expect("lookup capability");
        format!(
            "{}{}",
            capability.argument_schema(),
            capability.compact_argument_schema()
        )
    }

    #[test]
    fn undeclared_custom_input_fields_are_neither_described_nor_accepted() {
        let schema = custom_input_lookup_schema(AiGraphqlQueryCapabilityOptions::default());
        // Neither an unprefixed nor an entity-prefixed custom input discloses
        // a field without an explicit declaration.
        assert!(!schema.contains("ownerEmail"), "{schema}");
        assert!(!schema.contains("credential"), "{schema}");

        let (sdl, semantics) = custom_input_fixture();
        let catalog = AiGraphqlQueryCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &sdl,
            &semantics,
            AiGraphqlQueryCapabilityLimits::default(),
        )
        .expect("custom lookup capabilities compile");
        let capability = catalog
            .capabilities()
            .find(|capability| capability.field_name() == "LookupParent")
            .expect("lookup capability");
        for arguments in [
            json!({ "input": { "ownerEmail": "someone@example.test" } }),
            json!({ "input": { "name": "reviewed" } }),
            json!({ "scoped": { "name": "reviewed" } }),
        ] {
            assert!(
                capability
                    .compile(json!({
                        "arguments": arguments,
                        "fields": { "id": true },
                        "relationships": {}
                    }))
                    .is_err(),
                "{arguments}"
            );
        }
        capability
            .compile(json!({
                "arguments": {},
                "fields": { "id": true },
                "relationships": {}
            }))
            .expect("the operation remains usable without undeclared input fields");
    }

    #[test]
    fn handwritten_inputs_stay_closed_when_also_reached_by_a_relationship_argument() {
        let (sdl, semantics) = custom_input_fixture();
        let sdl = sdl.replace(
            "          children(page: PageInput): ChildConnection!\n",
            "          children(page: PageInput): ChildConnection!\n          lookupChild(input: LookupInput): Child\n",
        );
        let mut entities = semantics.entities.clone();
        let parent = entities
            .iter_mut()
            .find(|entity| entity.entity_name == "Parent")
            .expect("parent entity");
        let mut fields = parent.fields.to_vec();
        let mut lookup_child = scalar_field(
            "lookupChild",
            GraphqlSemanticClassification::Internal,
            GraphqlSemanticExport::Exportable,
        );
        lookup_child.type_ref =
            GraphqlSemanticTypeRef::named("Child", GraphqlSemanticTypeKind::Object, true);
        lookup_child.relationship = Some(GraphqlSemanticRelationshipDescriptor {
            target: "Child".to_owned(),
            cardinality: GraphqlSemanticRelationshipCardinality::One,
            arguments: vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "input".to_owned(),
                description: "Reviewed lookup criteria.".to_owned(),
                type_ref: GraphqlSemanticTypeRef::named(
                    "LookupInput",
                    GraphqlSemanticTypeKind::Object,
                    true,
                ),
            }],
            collection_bound: None,
        });
        fields.push(lookup_child);
        parent.fields = fields.into_boxed_slice();
        let semantics =
            GraphqlSemanticCatalog::compose_descriptors(entities, semantics.operations.clone())
                .expect("relationship lookup catalogue validates");
        let compile = |options: AiGraphqlQueryCapabilityOptions| {
            AiGraphqlQueryCapabilityCatalog::compile_with_options(
                "inventory",
                GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
                &sdl,
                &semantics,
                AiGraphqlQueryCapabilityLimits::default(),
                options,
            )
            .expect("relationship lookup capabilities compile")
        };
        let schemas = |catalog: &AiGraphqlQueryCapabilityCatalog| {
            catalog
                .capabilities()
                .map(|capability| {
                    format!(
                        "{}{}",
                        capability.argument_schema(),
                        capability.compact_argument_schema()
                    )
                })
                .collect::<String>()
        };

        // Neither the custom root nor the relationship describes or accepts an
        // undeclared field of the unprefixed handwritten input.
        let closed = compile(AiGraphqlQueryCapabilityOptions::default());
        let described = schemas(&closed);
        assert!(!described.contains("ownerEmail"), "{described}");
        let lookup = closed
            .capabilities()
            .find(|capability| capability.field_name() == "LookupParent")
            .expect("lookup capability");
        assert!(
            lookup
                .compile(json!({
                    "arguments": { "input": { "ownerEmail": "someone@example.test" } },
                    "fields": { "id": true },
                    "relationships": {}
                }))
                .is_err()
        );
        let read = closed
            .capabilities()
            .find(|capability| capability.field_name() == "ReadParent")
            .expect("read capability");
        assert!(
            read.compile(json!({
                "arguments": { "id": "parent-1" },
                "fields": { "id": true },
                "relationships": {
                    "lookupChild": {
                        "arguments": { "input": { "ownerEmail": "someone@example.test" } },
                        "fields": { "id": true },
                        "relationships": {}
                    }
                }
            }))
            .is_err()
        );

        // The same input is declarable, and only the declared field opens.
        let declared = compile(
            AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
                AiCustomInputDisclosure::new()
                    .with_exportable_field("LookupInput", "name")
                    .expect("declared field"),
            ),
        );
        let described = schemas(&declared);
        assert!(described.contains("\"name\""), "{described}");
        assert!(!described.contains("ownerEmail"), "{described}");
    }

    /// A custom root over `Parent` taking one host-written input whose name
    /// matches a generated input kind, with no generated root reaching it.
    fn generated_name_fixture(
        input_sdl: &str,
        input_type: &str,
    ) -> (String, GraphqlSemanticCatalog) {
        // Drop the shared fixture's own definition of the same name.
        let sdl = query_sdl()
            .replace(
                "        input ParentAggregateMetricInput { operator: GraphqlAggregateInputOperator!, field: ParentAggregateField }\n",
                "",
            )
            .replace(
                "          ReadParent(id: ID!): Parent!\n",
                &format!(
                    "          ReadParent(id: ID!): Parent!\n          ProvisionParent(input: {input_type}!): Parent\n"
                ),
            )
            .replace(
                "        input PageInput { limit: Int, offset: Int }\n",
                &format!("        input PageInput {{ limit: Int, offset: Int }}\n        {input_sdl}\n"),
            );
        let mut semantics = semantic_catalog();
        semantics.operations.push(
            GraphqlSemanticOperationDescriptor::custom(
                GraphqlOperationKind::Query,
                "ProvisionParent",
                "Provision one reviewed parent record.",
                vec![GraphqlSemanticArgumentDescriptor {
                    graphql_name: "input".to_owned(),
                    description: "Host-written provisioning input.".to_owned(),
                    type_ref: GraphqlSemanticTypeRef::named(
                        input_type,
                        GraphqlSemanticTypeKind::Object,
                        false,
                    ),
                }],
                GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, true),
                true,
            )
            .expect("custom provisioning root"),
        );
        let semantics =
            GraphqlSemanticCatalog::compose_descriptors(semantics.entities, semantics.operations)
                .expect("generated-name catalogue validates");
        (sdl, semantics)
    }

    fn compile_generated_name_fixture(
        sdl: &str,
        semantics: &GraphqlSemanticCatalog,
        disclosure: AiCustomInputDisclosure,
    ) -> Result<AiGraphqlQueryCapabilityCatalog, AiError> {
        AiGraphqlQueryCapabilityCatalog::compile_with_options(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            sdl,
            semantics,
            AiGraphqlQueryCapabilityLimits::default(),
            AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(disclosure),
        )
    }

    fn provision_schema(catalog: &AiGraphqlQueryCapabilityCatalog) -> String {
        let capability = catalog
            .capabilities()
            .find(|capability| capability.field_name() == "ProvisionParent")
            .expect("provisioning capability");
        format!(
            "{}{}",
            capability.argument_schema(),
            capability.compact_argument_schema()
        )
    }

    #[test]
    fn generated_kind_names_are_handwritten_unless_a_generated_root_reaches_them() {
        // A host-written create input, with no generated create root for the
        // entity, is closed: undeclared required fields fail compilation.
        let (sdl, semantics) = generated_name_fixture(
            "input CreateParentInput { name: String!, ownerEmail: String, password: String! }",
            "CreateParentInput",
        );
        assert!(matches!(
            compile_generated_name_fixture(&sdl, &semantics, AiCustomInputDisclosure::new()),
            Err(AiError::InvalidConfiguration(message))
                if message.contains("required custom input field ") && message.ends_with(" has no declared disclosure")
        ));
        let declared = compile_generated_name_fixture(
            &sdl,
            &semantics,
            AiCustomInputDisclosure::new()
                .with_exportable_field("CreateParentInput", "name")
                .unwrap()
                .with_exportable_field("CreateParentInput", "password")
                .unwrap(),
        )
        .expect("declared create input compiles");
        let described = provision_schema(&declared);
        assert!(described.contains("password"), "{described}");
        assert!(!described.contains("ownerEmail"), "{described}");

        // A host-written aggregate metric input with free string members is
        // not the generated metric contract and discloses nothing undeclared.
        let (sdl, semantics) = generated_name_fixture(
            "input ParentAggregateMetricInput { field: String, operator: String }",
            "ParentAggregateMetricInput",
        );
        let closed =
            compile_generated_name_fixture(&sdl, &semantics, AiCustomInputDisclosure::new())
                .expect("closed metric input compiles");
        let described = provision_schema(&closed);
        assert!(!described.contains("\"operator\""), "{described}");
        let capability = closed
            .capabilities()
            .find(|capability| capability.field_name() == "ProvisionParent")
            .expect("provisioning capability");
        assert!(
            capability
                .compile(json!({
                    "arguments": { "input": { "field": "credential", "operator": "MAX" } },
                    "fields": { "id": true },
                    "relationships": {}
                }))
                .is_err()
        );
    }

    #[test]
    fn a_declared_operation_that_reaches_no_handwritten_input_is_stale() {
        let (sdl, semantics) = custom_input_fixture();
        assert!(matches!(
            AiGraphqlQueryCapabilityCatalog::compile_with_options(
                "inventory",
                GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
                &sdl,
                &semantics,
                AiGraphqlQueryCapabilityLimits::default(),
                AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
                    AiCustomInputDisclosure::new()
                        .with_declared_operation(GraphqlOperationKind::Query, "ReadParent")
                        .unwrap(),
                ),
            ),
            Err(AiError::InvalidConfiguration(message))
                if message == "declared custom operation reaches no handwritten input"
        ));
    }

    /// The aggregate fixture plus one extra root over `Parent` taking
    /// `ParentAggregateMetricInput`, optionally with a replaced input shape.
    fn shared_metric_fixture(
        extra: GraphqlSemanticOperationDescriptor,
        metric_input: Option<&str>,
    ) -> (String, GraphqlSemanticCatalog) {
        let mut sdl = SDL.replace(
            "          ReadParent(id: ID!): Parent!\n",
            &format!(
                "          ReadParent(id: ID!): Parent!\n          {}(metric: ParentAggregateMetricInput!): Parent\n",
                extra.field_name
            ),
        );
        if let Some(metric_input) = metric_input {
            sdl = sdl.replace(
                "        input ParentAggregateMetricInput { operator: GraphqlAggregateInputOperator!, field: ParentAggregateField }\n",
                &format!("        {metric_input}\n"),
            );
        }
        let mut semantics = aggregate_semantic_catalog();
        semantics.operations.push(extra);
        let semantics =
            GraphqlSemanticCatalog::compose_descriptors(semantics.entities, semantics.operations)
                .expect("shared metric catalogue validates");
        (sdl, semantics)
    }

    fn metric_root_arguments() -> Vec<GraphqlSemanticArgumentDescriptor> {
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "metric".to_owned(),
            description: "One reviewed aggregate expression.".to_owned(),
            type_ref: GraphqlSemanticTypeRef::named(
                "ParentAggregateMetricInput",
                GraphqlSemanticTypeKind::Object,
                false,
            ),
        }]
    }

    fn compile_shared_metric(
        sdl: &str,
        semantics: &GraphqlSemanticCatalog,
    ) -> Result<AiGraphqlQueryCapabilityCatalog, AiError> {
        AiGraphqlQueryCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            sdl,
            semantics,
            AiGraphqlQueryCapabilityLimits::default(),
        )
    }

    fn assert_metric_rules(catalog: &AiGraphqlQueryCapabilityCatalog, root: &str) {
        let capability = catalog
            .capabilities()
            .find(|capability| capability.field_name() == root)
            .expect("metric root capability");
        let described = format!(
            "{}{}",
            capability.argument_schema(),
            capability.compact_argument_schema()
        );
        assert!(!described.contains("credential"), "{described}");
        let plan = |metric: Value| {
            json!({
                "arguments": { "metric": metric },
                "fields": { "id": true },
                "relationships": {}
            })
        };
        capability
            .compile(plan(json!({ "operator": "SUM", "field": "amount" })))
            .expect("an exportable field with a supported operator compiles");
        for metric in [
            json!({ "operator": "MAX", "field": "credential" }),
            json!({ "operator": "SUM", "field": "name" }),
            json!({ "operator": "SUM" }),
        ] {
            assert!(
                capability.compile(plan(metric.clone())).is_err(),
                "{root} accepted {metric}"
            );
        }
    }

    #[test]
    fn canonical_metric_inputs_keep_generated_rules_on_every_root() {
        // A custom root sharing the generated aggregate metric input gets the
        // generated rules, never more.
        let custom = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Query,
            "MetricParent",
            "Read one parent through a reviewed metric.",
            metric_root_arguments(),
            GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, true),
            true,
        )
        .expect("custom metric root");
        let (sdl, semantics) = shared_metric_fixture(custom.clone(), None);
        assert_metric_rules(
            &compile_shared_metric(&sdl, &semantics).expect("shared metric compiles"),
            "MetricParent",
        );

        // A non-aggregate generated root using the metric input gets the same
        // rules.
        let listed = generated_root(
            "Parent",
            GraphqlOperationKind::Query,
            "MetricListParent",
            "Read one parent through a reviewed metric.",
            metric_root_arguments(),
            GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, true),
            true,
        )
        .expect("generated metric root");
        let (sdl, semantics) = shared_metric_fixture(listed, None);
        assert_metric_rules(
            &compile_shared_metric(&sdl, &semantics).expect("listed metric compiles"),
            "MetricListParent",
        );

        // A free-form metric shape is not the generated contract, even when a
        // generated aggregate root also uses it: report the host mismatch.
        let (sdl, semantics) = shared_metric_fixture(
            custom,
            Some(
                "input ParentAggregateMetricInput { operator: GraphqlAggregateInputOperator!, field: String }",
            ),
        );
        assert!(matches!(
            compile_shared_metric(&sdl, &semantics),
            Err(AiError::InvalidConfiguration(message))
                if message.contains("ParentAggregateMetricInput.field")
        ));
    }

    #[test]
    fn generated_metric_mismatch_is_a_host_error_with_or_without_a_declaration() {
        let labelled = generated_root(
            "Parent",
            GraphqlOperationKind::Query,
            "LabelledParent",
            "Read one parent through a host-written metric.",
            metric_root_arguments(),
            GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, true),
            true,
        )
        .expect("host-labelled root");
        let (sdl, semantics) = shared_metric_fixture(
            labelled,
            Some("input ParentAggregateMetricInput { operator: String!, field: String }"),
        );
        assert!(matches!(
            compile_shared_metric(&sdl, &semantics),
            Err(AiError::InvalidConfiguration(message))
                if message.contains("ParentAggregateMetricInput.field")
        ));
        let declared = AiGraphqlQueryCapabilityCatalog::compile_with_options(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &sdl,
            &semantics,
            AiGraphqlQueryCapabilityLimits::default(),
            AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
                AiCustomInputDisclosure::new()
                    .with_exportable_field("ParentAggregateMetricInput", "operator")
                    .unwrap(),
            ),
        )
        .expect_err("a declaration cannot change a generated contract");
        assert!(
            declared
                .to_string()
                .contains("ParentAggregateMetricInput.field")
        );
    }

    /// A runtime-schema-style search composition: one root over `Parent`
    /// taking a search input of the given SDL definition.
    fn search_composition(
        search_type: &str,
        search_sdl: &str,
        generated: bool,
    ) -> (String, GraphqlSemanticCatalog) {
        let sdl = query_sdl()
            .replace(
                "          ReadParent(id: ID!): Parent!\n",
                &format!(
                    "          ReadParent(id: ID!): Parent!\n          SearchParents(search: {search_type}!): Parent\n"
                ),
            )
            .replace(
                "        input PageInput { limit: Int, offset: Int }\n",
                &format!(
                    "        input PageInput {{ limit: Int, offset: Int }}\n        {search_sdl}\n        enum RuntimeSearchMode {{ PLAIN PHRASE WEB PREFIX }}\n"
                ),
            );
        let arguments = vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "search".to_owned(),
            description: "Full-text search of one collection.".to_owned(),
            type_ref: GraphqlSemanticTypeRef::named(
                search_type,
                GraphqlSemanticTypeKind::Object,
                false,
            ),
        }];
        let result = GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, true);
        let operation = if generated {
            generated_root(
                "Parent",
                GraphqlOperationKind::Query,
                "SearchParents",
                "Search reviewed parent records.",
                arguments,
                result,
                true,
            )
        } else {
            GraphqlSemanticOperationDescriptor::custom(
                GraphqlOperationKind::Query,
                "SearchParents",
                "Search reviewed parent records.",
                arguments,
                result,
                true,
            )
        }
        .expect("search root");
        let mut semantics = semantic_catalog();
        semantics.operations.push(operation);
        let semantics =
            GraphqlSemanticCatalog::compose_descriptors(semantics.entities, semantics.operations)
                .expect("search catalogue validates");
        (sdl, semantics)
    }

    #[test]
    fn generated_where_controls_require_consistent_case() {
        use graphql_orm_operation_catalog::{
            GraphqlSemanticFilterInputMetadata, GraphqlSemanticFilterInputOperator,
            GraphqlSemanticFilterOperator,
        };
        let sdl = format!(
            "{}\ninput ParentWhereInput {{ name: StringEqualsFilter, and: [ParentWhereInput!], Or: [ParentWhereInput!], not: ParentWhereInput }}\ninput StringEqualsFilter {{ eq: String }}",
            query_sdl().replace("ReadParent(id: ID!)", "ReadParent(input: ParentWhereInput)")
        );
        let mut semantics = semantic_catalog();
        let name = semantics
            .entities
            .iter_mut()
            .find(|entity| entity.entity_name == "Parent")
            .unwrap()
            .fields
            .iter_mut()
            .find(|field| field.field_name == "name")
            .unwrap();
        name.filter_operators = vec![GraphqlSemanticFilterOperator::Equal];
        name.filter_input = Some(
            GraphqlSemanticFilterInputMetadata::new(
                GraphqlSemanticTypeRef::named(
                    "StringEqualsFilter",
                    GraphqlSemanticTypeKind::Object,
                    true,
                ),
                named("String", false),
                vec![GraphqlSemanticFilterInputOperator {
                    graphql_name: "eq".into(),
                    operator: GraphqlSemanticFilterOperator::Equal,
                    operand_type: named("String", true),
                }],
                Vec::new(),
            )
            .unwrap(),
        );
        semantics.operations = vec![
            generated_root(
                "Parent",
                GraphqlOperationKind::Query,
                "ReadParent",
                "Read a parent record.",
                vec![GraphqlSemanticArgumentDescriptor {
                    graphql_name: "input".into(),
                    description: "Parent criteria.".into(),
                    type_ref: GraphqlSemanticTypeRef::named(
                        "ParentWhereInput",
                        GraphqlSemanticTypeKind::Object,
                        true,
                    ),
                }],
                GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
                true,
            )
            .unwrap(),
        ];
        let semantics =
            GraphqlSemanticCatalog::compose_descriptors(semantics.entities, semantics.operations)
                .unwrap();
        let error =
            compile_shared_metric(&sdl, &semantics).expect_err("generated logical shape mismatch");
        assert!(error.to_string().contains("ParentWhereInput.Or"));
        let error = input_collision_capabilities_with(
            &sdl,
            &semantics,
            AiCustomInputDisclosure::new()
                .with_exportable_field("ParentWhereInput", "name")
                .unwrap(),
        )
        .expect_err("declarations do not change generated shape");
        assert!(error.to_string().contains("ParentWhereInput.Or"));
    }

    #[test]
    fn host_and_generated_search_shapes_report_host_coordinates() {
        for (name, mode, values) in [
            ("HostSearchInput", "HostMode", "PLAIN PHRASE WEB PREFIX"),
            ("SearchInput", "SearchMode", "PLAIN"),
            ("SearchInput", "HostMode", "PLAIN PHRASE WEB PREFIX"),
        ] {
            let definition = format!(
                "input {name} {{ query: String!, mode: {mode}, minScore: Float }} enum {mode} {{ {values} }}"
            );
            let (sdl, semantics) = search_composition(name, &definition, true);
            let error =
                compile_shared_metric(&sdl, &semantics).expect_err("input contract mismatch");
            let message = error.to_string();
            assert!(message.contains(name));
            assert!(message.contains(if name == "HostSearchInput" {
                "query"
            } else {
                "mode"
            }));
        }
    }

    #[test]
    fn generated_order_enum_mismatches_report_host_coordinates() {
        for suffix in ["OrderByInput", "KeysetOrderByInput"] {
            for required in [false, true] {
                let name = format!("Parent{suffix}");
                let definition = format!(
                    "input {name} {{ name: HostSelector{} }} enum HostSelector {{ NAME OWNER_EMAIL }}",
                    if required { "!" } else { "" }
                );
                let (sdl, mut semantics) = generated_name_fixture(&definition, &name);
                semantics
                    .entities
                    .iter_mut()
                    .find(|entity| entity.entity_name == "Parent")
                    .unwrap()
                    .fields
                    .iter_mut()
                    .find(|field| field.field_name == "name")
                    .unwrap()
                    .sortable = true;
                let operation = semantics
                    .operations
                    .iter_mut()
                    .find(|operation| operation.field_name == "ProvisionParent")
                    .unwrap();
                *operation = generated_root(
                    "Parent",
                    operation.kind,
                    operation.field_name.clone(),
                    operation.description.clone(),
                    operation.arguments.clone(),
                    operation.result_type.clone(),
                    true,
                )
                .unwrap();
                let semantics = GraphqlSemanticCatalog::compose_descriptors(
                    semantics.entities,
                    semantics.operations,
                )
                .unwrap();
                let result = compile_generated_name_fixture(
                    &sdl,
                    &semantics,
                    AiCustomInputDisclosure::new(),
                );
                let error = result.expect_err("generated order contract mismatch");
                assert!(error.to_string().contains(&format!("{name}.name")));
            }
        }
    }

    #[test]
    fn generated_search_inputs_compile_without_declarations() {
        for (search_type, search_sdl, query, mode) in [
            (
                "RuntimeSearchInput",
                "input RuntimeSearchInput { query: String!, mode: RuntimeSearchMode, minScore: Float }",
                "query",
                "mode",
            ),
            (
                "SearchInput",
                "input SearchInput { Query: String!, Mode: SearchMode, MinScore: Float } enum SearchMode { PLAIN PHRASE WEB PREFIX }",
                "Query",
                "Mode",
            ),
        ] {
            let (sdl, semantics) = search_composition(search_type, search_sdl, true);
            let catalog = compile_shared_metric(&sdl, &semantics)
                .expect("a generated search root compiles without any declaration");
            catalog
                .capabilities()
                .find(|capability| capability.field_name() == "SearchParents")
                .expect("search capability")
                .compile_compact(json!({
                    "arguments": { "search": { (query): "bridge", (mode): "PLAIN" } },
                    "selections": ["id"],
                    "relationshipArguments": {},
                    "relationshipMaximumItems": {}
                }))
                .expect("the generated search members are accepted");

            // Reached only by a custom root, the same shape is handwritten.
            let (sdl, semantics) = search_composition(search_type, search_sdl, false);
            assert!(matches!(
                compile_shared_metric(&sdl, &semantics),
                Err(AiError::InvalidConfiguration(message))
                    if message.contains("required custom input field ") && message.ends_with(" has no declared disclosure")
            ));
        }

        // An extra member is not the generated shape, even on a generated root.
        let (sdl, semantics) = search_composition(
            "RuntimeSearchInput",
            "input RuntimeSearchInput { query: String!, mode: RuntimeSearchMode, minScore: Float, ownerEmail: String }",
            true,
        );
        assert!(matches!(
            compile_shared_metric(&sdl, &semantics),
            Err(AiError::InvalidConfiguration(message))
                if message.contains("RuntimeSearchInput.ownerEmail")
        ));
    }

    #[test]
    fn generated_link_and_subscription_filter_inputs_keep_their_generated_members() {
        let sdl = format!(
            "{}\n        input ChildKeyInput {{ id: String! }}\n        input ParentLinksInput {{ children: ParentChildrenLinkChangeInput }}\n        input ParentChildrenLinkChangeInput {{ set: [ChildKeyInput!], add: [ChildKeyInput!], remove: [ChildKeyInput!] }}\n        input SubscriptionFilterInput {{ actions: [ChangeAction!], dummy: Boolean }}\n        enum ChangeAction {{ CREATED UPDATED DELETED }}\n",
            query_sdl()
        );
        // Link SDL follows runtime/mutation.rs; subscription SDL follows
        // graphql/orm/query.rs (SubscriptionFilterInput and ChangeAction).
        let sdl = sdl.replace("type Query {", "type Query { LinkParent(links: ParentLinksInput, filter: SubscriptionFilterInput): Parent");
        let schema = FinishedSchema::parse(&sdl).expect("link schema parses");
        let mut semantics = semantic_catalog();
        semantics.operations.push(
            generated_root(
                "Parent",
                GraphqlOperationKind::Query,
                "LinkParent",
                "Change the links of one parent record.",
                vec![
                    GraphqlSemanticArgumentDescriptor {
                        graphql_name: "links".to_owned(),
                        description: "Link changes.".to_owned(),
                        type_ref: GraphqlSemanticTypeRef::named(
                            "ParentLinksInput",
                            GraphqlSemanticTypeKind::Object,
                            true,
                        ),
                    },
                    GraphqlSemanticArgumentDescriptor {
                        graphql_name: "filter".to_owned(),
                        description: "Change filter.".to_owned(),
                        type_ref: GraphqlSemanticTypeRef::named(
                            "SubscriptionFilterInput",
                            GraphqlSemanticTypeKind::Object,
                            true,
                        ),
                    },
                ],
                GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, true),
                true,
            )
            .unwrap(),
        );
        let semantics =
            GraphqlSemanticCatalog::compose_descriptors(semantics.entities, semantics.operations)
                .unwrap();
        compile_shared_metric(&sdl, &semantics)
            .expect("complete capability admits links, nested target keys and subscription filter");
        let restricted = |schema: &FinishedSchema, name: &str| {
            let Some(SchemaType::InputObject(fields)) = schema.types.get(name) else {
                panic!("{name} is defined");
            };
            restrict_input_fields(schema, &semantics, name, fields)
                .unwrap()
                .into_keys()
                .collect::<Vec<_>>()
        };
        assert_eq!(restricted(&schema, "ParentLinksInput"), ["children"]);
        assert_eq!(
            restricted(&schema, "ParentChildrenLinkChangeInput"),
            ["add", "remove", "set"]
        );
        assert_eq!(restricted(&schema, "SubscriptionFilterInput"), ["actions"]);

        // A link change over another type is not the generated shape.
        let forged = FinishedSchema::parse(
            &sdl.replace("set: [ChildKeyInput!], add", "set: [String!], add"),
        )
        .unwrap();
        let Some(SchemaType::InputObject(fields)) =
            forged.types.get("ParentChildrenLinkChangeInput")
        else {
            panic!("link input");
        };
        let error =
            restrict_input_fields(&forged, &semantics, "ParentChildrenLinkChangeInput", fields)
                .expect_err("generated link mismatch");
        assert!(
            error
                .to_string()
                .contains("ParentChildrenLinkChangeInput.set")
        );

        // Runtime link inputs describe join-table collections, not to-one relations.
        let mut one = semantics.clone();
        let field = one
            .entities
            .iter_mut()
            .find(|entity| entity.entity_name == "Parent")
            .unwrap()
            .fields
            .iter_mut()
            .find(|field| field.field_name == "children")
            .unwrap();
        field.type_ref =
            GraphqlSemanticTypeRef::named("Child", GraphqlSemanticTypeKind::Object, true);
        let relation = field.relationship.as_mut().unwrap();
        relation.cardinality = GraphqlSemanticRelationshipCardinality::One;
        relation.arguments.clear();
        relation.collection_bound = None;
        let one =
            GraphqlSemanticCatalog::compose_descriptors(one.entities, one.operations).unwrap();
        for name in ["ParentLinksInput", "ParentChildrenLinkChangeInput"] {
            let Some(SchemaType::InputObject(fields)) = schema.types.get(name) else {
                panic!("{name}");
            };
            let error = restrict_input_fields(&schema, &one, name, fields)
                .expect_err("generated links require a collection");
            assert!(error.to_string().contains("ParentLinksInput.children"));
        }
    }

    #[test]
    fn declared_custom_input_fields_are_described_and_accepted_exactly() {
        let field_level = AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
            AiCustomInputDisclosure::new()
                .with_exportable_field("LookupInput", "name")
                .expect("declared field"),
        );
        let schema = custom_input_lookup_schema(field_level.clone());
        assert!(schema.contains("\"name\""), "{schema}");
        assert!(!schema.contains("ownerEmail"), "{schema}");
        assert!(!schema.contains("credential"), "{schema}");

        let operation_level = AiGraphqlQueryCapabilityOptions::default()
            .with_custom_input_disclosure(
                AiCustomInputDisclosure::new()
                    .with_declared_operation(GraphqlOperationKind::Query, "LookupParent")
                    .expect("declared operation"),
            );
        let schema = custom_input_lookup_schema(operation_level);
        assert!(schema.contains("ownerEmail"), "{schema}");
        assert!(schema.contains("credential"), "{schema}");

        let (sdl, semantics) = custom_input_fixture();
        let catalog = AiGraphqlQueryCapabilityCatalog::compile_with_options(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &sdl,
            &semantics,
            AiGraphqlQueryCapabilityLimits::default(),
            field_level.clone(),
        )
        .expect("declared lookup capabilities compile");
        let capability = catalog
            .capabilities()
            .find(|capability| capability.field_name() == "LookupParent")
            .expect("lookup capability");
        capability
            .compile(json!({
                "arguments": { "input": { "name": "reviewed" } },
                "fields": { "id": true },
                "relationships": {}
            }))
            .expect("declared field is accepted");
        assert!(
            capability
                .compile(json!({
                    "arguments": { "input": { "ownerEmail": "someone@example.test" } },
                    "fields": { "id": true },
                    "relationships": {}
                }))
                .is_err()
        );

        // Declarations are exact and fail closed when stale or misdirected.
        for disclosure in [
            AiCustomInputDisclosure::new()
                .with_exportable_field("LookupInput", "missing")
                .expect("well-formed coordinate"),
            AiCustomInputDisclosure::new()
                .with_exportable_field("ParentWhereInput", "name")
                .expect("well-formed coordinate"),
            AiCustomInputDisclosure::new()
                .with_declared_operation(GraphqlOperationKind::Query, "MissingLookup")
                .expect("well-formed coordinate"),
        ] {
            assert!(matches!(
                AiGraphqlQueryCapabilityCatalog::compile_with_options(
                    "inventory",
                    GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
                    &sdl,
                    &semantics,
                    AiGraphqlQueryCapabilityLimits::default(),
                    AiGraphqlQueryCapabilityOptions::default()
                        .with_custom_input_disclosure(disclosure),
                ),
                Err(AiError::InvalidConfiguration(_))
            ));
        }
        assert!(
            AiCustomInputDisclosure::new()
                .with_exportable_field("Lookup Input", "name")
                .is_err()
        );

        let encoded = serde_json::to_value(&field_level).expect("options encode");
        assert_eq!(
            encoded,
            json!({
                "maximumRelationshipArgumentDepth": 8,
                "customInputDisclosure": {
                    "exportableFields": [{ "inputType": "LookupInput", "field": "name" }]
                }
            })
        );
        assert_eq!(
            serde_json::from_value::<AiGraphqlQueryCapabilityOptions>(encoded)
                .expect("options decode"),
            field_level
        );
        assert_eq!(
            serde_json::to_value(AiGraphqlQueryCapabilityOptions::default())
                .expect("default options encode"),
            json!({ "maximumRelationshipArgumentDepth": 8 })
        );
    }

    fn colliding_aggregate_fixture() -> (String, GraphqlSemanticCatalog) {
        let sdl = SDL
            .replace(
                "          name: String!\n",
                "          name: String!\n          NAME: String!\n",
            )
            .replace(
                "enum ParentAggregateField { id name amount credential }",
                "enum ParentAggregateField { id name NAME amount credential }",
            );
        let mut semantics = aggregate_semantic_catalog();
        let parent = semantics
            .entities
            .iter_mut()
            .find(|entity| entity.entity_name == "Parent")
            .expect("parent entity");
        let mut fields = parent.fields.to_vec();
        let mut private = scalar_field(
            "NAME",
            GraphqlSemanticClassification::Secret,
            GraphqlSemanticExport::NeverExport,
        );
        private.groupable = true;
        private.aggregate_operators = vec![GraphqlAggregateOperator::Count];
        private.aggregate_value_kind =
            Some(graphql_orm_operation_catalog::GraphqlAggregateValueKind::Text);
        let position = fields
            .iter()
            .position(|field| field.field_name == "name")
            .expect("name field");
        fields.insert(position + 1, private);
        parent.fields = fields.into_boxed_slice();
        let semantics =
            GraphqlSemanticCatalog::compose_descriptors(semantics.entities, semantics.operations)
                .expect("colliding aggregate catalogue validates");
        (sdl, semantics)
    }

    #[test]
    fn aggregate_field_names_match_exactly_and_never_admit_a_normalised_collision() {
        let (sdl, semantics) = colliding_aggregate_fixture();
        let entity = semantics
            .entities
            .iter()
            .find(|entity| entity.entity_name == "Parent")
            .expect("parent entity");
        assert_eq!(
            aggregate_semantic_field(entity, "NAME")
                .expect("exact private field")
                .export,
            GraphqlSemanticExport::NeverExport
        );
        assert!(aggregate_semantic_field(entity, "Name").is_err());

        let schema = FinishedSchema::parse(
            "schema { query: Query } type Query { x: String } enum ParentAggregateField { name NAME Name amount }",
        )
        .expect("enum schema parses");
        assert_eq!(
            restricted_enum_values(
                &schema,
                &semantics,
                "ParentAggregateField",
                &[
                    "name".to_owned(),
                    "NAME".to_owned(),
                    "Name".to_owned(),
                    "amount".to_owned(),
                ],
            )
            .expect("enum restriction"),
            vec!["name".to_owned(), "amount".to_owned()]
        );

        let catalog = AiGraphqlQueryCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &sdl,
            &semantics,
            AiGraphqlQueryCapabilityLimits::default(),
        )
        .expect("aggregate capabilities compile");
        let capability = catalog
            .capabilities()
            .find(|capability| capability.is_aggregate())
            .expect("aggregate capability");
        for selected in ["NAME", "Name"] {
            assert!(
                capability
                    .compile(json!({
                        "arguments": {
                            "groupBy": [selected],
                            "metrics": [{ "operator": "COUNT" }]
                        },
                        "maximumItems": 5
                    }))
                    .is_err(),
                "{selected} must not group through the exportable field"
            );
            assert!(
                capability
                    .compile(json!({
                        "arguments": {
                            "groupBy": ["name"],
                            "metrics": [{ "operator": "COUNT", "field": selected }]
                        },
                        "maximumItems": 5
                    }))
                    .is_err(),
                "{selected} must not aggregate through the exportable field"
            );
        }
        capability
            .compile(json!({
                "arguments": {
                    "groupBy": ["name"],
                    "metrics": [{ "operator": "COUNT", "field": "name" }]
                },
                "maximumItems": 5
            }))
            .expect("exact exportable field still aggregates");
    }

    /// Sets the provider-contract ceiling for the current test thread.
    struct ProviderSchemaCeiling;

    impl ProviderSchemaCeiling {
        fn set(maximum: usize) -> Self {
            PROVIDER_SCHEMA_BYTES_OVERRIDE.with(|value| value.set(Some(maximum)));
            Self
        }
    }

    impl Drop for ProviderSchemaCeiling {
        fn drop(&mut self) {
            PROVIDER_SCHEMA_BYTES_OVERRIDE.with(|value| value.set(None));
        }
    }

    fn compact_bytes(capability: &AiGraphqlQueryCapability) -> usize {
        serde_json::to_vec(capability.compact_argument_schema())
            .expect("schema")
            .len()
    }

    fn two_root_catalog(
        options: AiGraphqlQueryCapabilityOptions,
    ) -> Result<AiGraphqlQueryCapabilityCatalog, AiError> {
        AiGraphqlQueryCapabilityCatalog::compile_with_options(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &SDL.replace("schema { query: Query, mutation: Mutation }", "schema { query: Query }")
                .replace(
                    "        type Mutation {\n          CreateParent(input: ParentMutationInput!): Parent!\n          UpdateParent(input: ParentMutationInput!): Parent!\n          DeleteParent(id: ID!): Parent\n          HiddenMutation: String!\n        }\n",
                    "",
                ),
            &aggregate_semantic_catalog(),
            AiGraphqlQueryCapabilityLimits::default(),
            options,
        )
    }

    #[test]
    fn an_oversized_query_schema_excludes_only_its_own_root() {
        let complete =
            two_root_catalog(AiGraphqlQueryCapabilityOptions::default()).expect("catalogue");
        assert!(complete.excluded_capabilities().is_empty());
        let mut sized = complete
            .capabilities()
            .map(|capability| (compact_bytes(capability), capability.clone()))
            .collect::<Vec<_>>();
        sized.sort_by_key(|(bytes, _)| *bytes);
        assert_eq!(sized.len(), 2);
        let (small_bytes, small) = &sized[0];
        let (large_bytes, large) = &sized[1];
        assert!(small_bytes < large_bytes);

        let _ceiling = ProviderSchemaCeiling::set(*small_bytes);
        let isolated =
            two_root_catalog(AiGraphqlQueryCapabilityOptions::default()).expect("catalogue");
        // The other root of the target still compiles, with the same identity.
        assert_eq!(isolated.capabilities().count(), 1);
        assert_eq!(
            isolated
                .capability(small.id())
                .expect("retained capability")
                .fingerprint(),
            small.fingerprint()
        );
        assert!(isolated.capability(large.id()).is_none());
        assert_ne!(isolated.fingerprint(), complete.fingerprint());
        // The exclusion is visible to operators.
        let [exclusion] = isolated.excluded_capabilities() else {
            panic!("one exclusion expected");
        };
        assert_eq!(exclusion.operation_kind(), GraphqlOperationKind::Query);
        assert_eq!(exclusion.field_name(), large.field_name());
        assert_eq!(
            exclusion.reason(),
            AiGraphqlCapabilityExclusionReason::ProviderSchemaTooLarge
        );
        assert_eq!(exclusion.schema_bytes(), *large_bytes);
        assert_eq!(exclusion.maximum_schema_bytes(), *small_bytes);
        assert!(exclusion.to_string().contains(large.field_name()));
    }

    #[test]
    fn oversized_mutation_and_subscription_schemas_are_excluded_not_fatal() {
        let _ceiling = ProviderSchemaCeiling::set(64);
        let mutations = AiGraphqlMutationCapabilityCatalog::compile_with_options(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            SDL,
            &mutation_semantic_catalog(),
            AiGraphqlQueryCapabilityLimits::default(),
            AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
                AiCustomInputDisclosure::new()
                    .with_exportable_field("ParentMutationInput", "name")
                    .expect("declared field"),
            ),
        )
        .expect("mutation catalogue");
        assert_eq!(mutations.capabilities().count(), 0);
        assert_eq!(
            mutations
                .excluded_capabilities()
                .iter()
                .map(|exclusion| (exclusion.operation_kind(), exclusion.field_name()))
                .collect::<Vec<_>>(),
            [
                (GraphqlOperationKind::Mutation, "CreateParent"),
                (GraphqlOperationKind::Mutation, "UpdateParent"),
            ]
        );

        let subscriptions = AiGraphqlSubscriptionCapabilityCatalog::compile(
            "inventory",
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &subscription_sdl(),
            &subscription_semantic_catalog(GraphqlSubscriptionReplayMode::ReplayThenLive),
            AiGraphqlSubscriptionCapabilityLimits::default(),
        )
        .expect("subscription catalogue");
        assert_eq!(subscriptions.capabilities().count(), 0);
        let [exclusion] = subscriptions.excluded_capabilities() else {
            panic!("one exclusion expected");
        };
        assert_eq!(
            exclusion.operation_kind(),
            GraphqlOperationKind::Subscription
        );
        assert_eq!(exclusion.field_name(), "ParentChanged");
    }

    #[test]
    fn strict_query_roots_offer_only_the_listed_roots() {
        let open = two_root_catalog(AiGraphqlQueryCapabilityOptions::default()).expect("open");
        assert_eq!(
            open.capabilities()
                .map(AiGraphqlQueryCapability::field_name)
                .collect::<BTreeSet<_>>(),
            BTreeSet::from(["ParentAggregate", "ReadParent"])
        );

        let strict = two_root_catalog(
            AiGraphqlQueryCapabilityOptions::default()
                .with_strict_query_roots(["ReadParent"])
                .expect("options"),
        )
        .expect("strict");
        let [capability] = strict.capabilities().collect::<Vec<_>>()[..] else {
            panic!("one strict capability expected");
        };
        assert_eq!(capability.field_name(), "ReadParent");
        // Strict mode selects roots; it does not change an admitted root.
        assert_eq!(
            capability.fingerprint(),
            open.capability(capability.id())
                .expect("open root")
                .fingerprint()
        );
        assert_ne!(strict.fingerprint(), open.fingerprint());
        assert!(strict.excluded_capabilities().is_empty());

        let none = two_root_catalog(
            AiGraphqlQueryCapabilityOptions::default()
                .with_strict_query_roots(Vec::<String>::new())
                .expect("options"),
        )
        .expect("empty strict catalogue");
        assert_eq!(none.capabilities().count(), 0);
    }

    #[test]
    fn strict_query_roots_refuse_unknown_and_malformed_names() {
        for root in ["MissingRoot", "readparent"] {
            assert!(matches!(
                two_root_catalog(
                    AiGraphqlQueryCapabilityOptions::default()
                        .with_strict_query_roots([root])
                        .expect("options"),
                ),
                Err(AiError::InvalidConfiguration(message))
                    if message == "strict query root is not an exportable public Query root"
            ));
        }
        assert!(
            AiGraphqlQueryCapabilityOptions::default()
                .with_strict_query_roots(["Read Parent"])
                .is_err()
        );
    }

    #[test]
    fn strict_query_roots_survive_serialization_and_default_options_are_unchanged() {
        let default = serde_json::to_value(AiGraphqlQueryCapabilityOptions::default())
            .expect("default options");
        assert_eq!(default, json!({"maximumRelationshipArgumentDepth": 8}));
        assert_eq!(
            serde_json::from_value::<AiGraphqlQueryCapabilityOptions>(default)
                .expect("decode")
                .strict_query_roots(),
            None
        );

        let strict = AiGraphqlQueryCapabilityOptions::default()
            .with_strict_query_roots(["ReadParent"])
            .expect("options");
        let encoded = serde_json::to_value(&strict).expect("strict options");
        assert_eq!(encoded["strictQueryRoots"], json!(["ReadParent"]));
        assert_eq!(
            serde_json::from_value::<AiGraphqlQueryCapabilityOptions>(encoded).expect("decode"),
            strict
        );
        assert!(
            serde_json::from_value::<AiGraphqlQueryCapabilityOptions>(json!({
                "maximumRelationshipArgumentDepth": 8,
                "strictQueryRoots": ["not a name"],
            }))
            .is_err()
        );
    }

    #[test]
    fn shared_type_plan_schema_names_graphql_input_types_and_is_lossless() {
        let (sdl, semantics) = input_collision_fixture(false);
        let catalog = input_collision_capabilities(&sdl, &semantics);
        let capability = catalog.capabilities().next().expect("capability");
        let shared = capability.shared_type_plan_schema().expect("shared types");

        assert_eq!(
            &shared.expand().expect("expanded"),
            capability.compact_argument_schema()
        );
        // The scalar filter is used by several fields and defined once,
        // under its GraphQL input type name.
        let filter = shared
            .type_definition("StringFilterInput")
            .expect("named scalar filter");
        assert!(filter["properties"].get("eq").is_some());
        let model_schema = shared.to_model_schema();
        let encoded = serde_json::to_string(&model_schema).expect("model schema");
        assert!(encoded.contains("\"#/types/StringFilterInput\""));
        assert!(
            encoded.len()
                < serde_json::to_string(capability.compact_argument_schema())
                    .expect("compact")
                    .len()
        );
        assert_eq!(
            model_schema[crate::AI_PLAN_SCHEMA_TYPES_KEY]["StringFilterInput"],
            *filter
        );
        // Rendering never touches the fingerprinted contract.
        assert_eq!(
            capability.fingerprint(),
            input_collision_capabilities(&sdl, &semantics)
                .capabilities()
                .next()
                .expect("capability")
                .fingerprint()
        );
    }

    #[test]
    fn changed_where_ceiling_refusal_matches_unknown_predicate_error() {
        let sdl = r#"
            directive @changedWhere(
                eq: String!
                inclusion: String!
                maxItems: Int!
                fields: [String!]!
            ) on FIELD_DEFINITION

            schema { query: Query, subscription: Subscription }
            scalar ChangedWhereInput
            type Query { health: Boolean! }
            type Record {
                id: String!
                status: String!
            }
            type Subscription {
                RecordChanged(where: ChangedWhereInput): Record!
                    @changedWhere(eq: "eq", inclusion: "in", maxItems: 4, fields: ["id:String", "status:String"])
            }
        "#;
        let entity = GraphqlEntitySemanticMetadata {
            entity_name: "Record".to_owned(),
            description: "Tracked record.".to_owned(),
            default_classification: GraphqlSemanticClassification::Public,
            fields: vec![
                scalar_field(
                    "id",
                    GraphqlSemanticClassification::Public,
                    GraphqlSemanticExport::Exportable,
                ),
                scalar_field(
                    "status",
                    GraphqlSemanticClassification::Confidential,
                    GraphqlSemanticExport::Exportable,
                ),
            ]
            .into_boxed_slice(),
            label_fields: Vec::new(),
            generated_input_members: Vec::new(),
            record_version: None,
        };
        let generated_sub = GeneratedGraphqlOperationDescriptor::generated_with_authorization(
            "tests::Record",
            "Record",
            "not_transportable",
            "sqlite",
            GraphqlOperationKind::Subscription,
            GeneratedGraphqlOperationCategory::Subscription,
            "RecordChanged",
            vec![
                GraphqlOperationArgumentDescriptor::generated_with_description(
                    "where",
                    "Changed filter.",
                    "Option<ChangedWhereInput>",
                    "ChangedWhereInput",
                ),
            ],
            "Record",
            "Record!",
            "changed-where-test-v1",
            graphql_orm_operation_catalog::GraphqlAuthorizationRequirement::Public,
        );
        let generated_sub: &'static [GeneratedGraphqlOperationDescriptor] =
            Box::leak(vec![generated_sub].into_boxed_slice());
        let composed = GraphqlSemanticCatalog::compose_with_custom(
            vec![entity.clone()],
            &GraphqlOperationCatalog::compose([(generated_sub, false, true)]),
            std::iter::empty(),
        )
        .expect("subscription semantics");
        let operation = composed
            .operations
            .into_iter()
            .next()
            .expect("generated subscription operation")
            .with_subscription_observation(GraphqlSubscriptionObservationDescriptor {
                replay_mode: GraphqlSubscriptionReplayMode::ReplayThenLive,
                maximum_duration_seconds: Some(120),
                maximum_events: Some(10),
                condition_fields: Vec::new(),
            })
            .expect("subscription observation");
        let semantics =
            GraphqlSemanticCatalog::compose_descriptors([entity], [operation]).expect("semantics");
        let catalog = AiGraphqlSubscriptionCapabilityCatalog::compile_with_options(
            "changed-where-uniform",
            GraphqlExecutionTargetId::parse("changed.graphql").expect("target"),
            sdl,
            &semantics,
            AiGraphqlSubscriptionCapabilityLimits {
                changed_where_target_maximum_items: Some(4),
                ..Default::default()
            },
            AiGraphqlQueryCapabilityOptions::default()
                .with_unguarded_changed_entities(["Record".to_owned()]),
        )
        .expect("subscription capability catalog");
        let capability = catalog.capabilities().next().expect("capability");
        let unprojected_where =
            capability.compact_argument_schema()["properties"]["arguments"]["properties"]["where"]
                ["properties"]
                .as_object()
                .expect("unprojected Changed where fields must exist");
        assert!(unprojected_where.contains_key("id"));
        assert!(unprojected_where.contains_key("status"));
        let (_signature, projected_schema) = capability
            .broker_projection(DataClassification::Internal)
            .expect("broker projection");
        let projected_where =
            projected_schema["properties"]["arguments"]["properties"]["where"]["properties"]
                .as_object()
                .expect("projected Changed where fields must include id");
        assert!(projected_where.contains_key("id"));
        assert!(!projected_where.contains_key("status"));

        let reset_counters = || {
            SUBSCRIPTION_PLAN_PREVALIDATIONS.with(|count| count.set(0));
            SUBSCRIPTION_SCHEMA_VALIDATIONS.with(|count| count.set(0));
            COMPACT_SUBSCRIPTION_SCHEMA_VALIDATIONS.with(|count| count.set(0));
        };
        let snapshot_counters = || {
            (
                SUBSCRIPTION_PLAN_PREVALIDATIONS.with(std::cell::Cell::get),
                COMPACT_SUBSCRIPTION_SCHEMA_VALIDATIONS.with(std::cell::Cell::get),
                SUBSCRIPTION_SCHEMA_VALIDATIONS.with(std::cell::Cell::get),
            )
        };

        let allowed_plan = json!({
            "arguments": {"where": {"id": {"eq": "rec-1"}}},
            "selections": ["id"],
            "relationshipArguments": {},
            "relationshipMaximumItems": {},
            "timeoutSeconds": 60,
            "maximumEvents": 2
        });
        let unknown_plan = json!({
            "arguments": {"where": {"unknownField": {"eq": "ready"}}},
            "selections": ["id"],
            "relationshipArguments": {},
            "relationshipMaximumItems": {},
            "timeoutSeconds": 60,
            "maximumEvents": 2
        });
        let unknown_invalid_operand = json!({
            "arguments": {"where": {"unknownField": {"eq": 123}}},
            "selections": ["id"],
            "relationshipArguments": {},
            "relationshipMaximumItems": {},
            "timeoutSeconds": 60,
            "maximumEvents": 2
        });
        let hidden_plan = json!({
            "arguments": {"where": {"status": {"eq": "ready"}}},
            "selections": ["id"],
            "relationshipArguments": {},
            "relationshipMaximumItems": {},
            "timeoutSeconds": 60,
            "maximumEvents": 2
        });
        let hidden_invalid_operand = json!({
            "arguments": {"where": {"status": {"eq": 123}}},
            "selections": ["id"],
            "relationshipArguments": {},
            "relationshipMaximumItems": {},
            "timeoutSeconds": 60,
            "maximumEvents": 2
        });

        // Standalone check_changed_where_ceiling rejects hidden and unknown
        // predicate fields through the exact same pre-compilation path.
        reset_counters();
        let standalone_unknown_err = capability
            .check_changed_where_ceiling(&unknown_plan, DataClassification::Internal)
            .expect_err("standalone ceiling check must reject unknown predicate field");
        let standalone_unknown_path = snapshot_counters();

        reset_counters();
        let standalone_hidden_err = capability
            .check_changed_where_ceiling(&hidden_plan, DataClassification::Internal)
            .expect_err("standalone ceiling check must reject hidden predicate field");
        let standalone_hidden_path = snapshot_counters();

        reset_counters();
        let standalone_hidden_operand_err = capability
            .check_changed_where_ceiling(&hidden_invalid_operand, DataClassification::Internal)
            .expect_err("standalone ceiling check must reject hidden predicate with bad operand");
        let standalone_hidden_operand_path = snapshot_counters();

        assert_eq!(standalone_unknown_path, (1, 0, 0));
        assert_eq!(standalone_hidden_path, standalone_unknown_path);
        assert_eq!(standalone_hidden_operand_path, standalone_unknown_path);
        assert_eq!(
            format!("{standalone_hidden_err:?}"),
            format!("{standalone_unknown_err:?}")
        );
        assert_eq!(
            format!("{standalone_hidden_operand_err:?}"),
            format!("{standalone_unknown_err:?}")
        );

        // Unified ceiling-checked compilation runs structural prevalidation
        // once and rejects hidden and unknown predicate fields before JSON
        // Schema validation with the exact same error and path.
        reset_counters();
        let unknown_err = capability
            .compile_compact_with_changed_where_ceiling(
                unknown_plan.clone(),
                DataClassification::Internal,
            )
            .expect_err("unknown predicate field must fail");
        let unknown_path = snapshot_counters();

        reset_counters();
        let unknown_operand_err = capability
            .compile_compact_with_changed_where_ceiling(
                unknown_invalid_operand,
                DataClassification::Internal,
            )
            .expect_err("unknown predicate field with bad operand must fail");
        let unknown_operand_path = snapshot_counters();

        reset_counters();
        let hidden_err = capability
            .compile_compact_with_changed_where_ceiling(
                hidden_plan.clone(),
                DataClassification::Internal,
            )
            .expect_err("hidden predicate field above ceiling must fail");
        let hidden_path = snapshot_counters();

        reset_counters();
        let hidden_operand_err = capability
            .compile_compact_with_changed_where_ceiling(
                hidden_invalid_operand,
                DataClassification::Internal,
            )
            .expect_err("hidden predicate field with bad operand must fail");
        let hidden_operand_path = snapshot_counters();

        assert_eq!(unknown_path, (1, 0, 0));
        assert_eq!(unknown_operand_path, unknown_path);
        assert_eq!(hidden_path, unknown_path);
        assert_eq!(hidden_operand_path, unknown_path);
        assert_eq!(format!("{hidden_err:?}"), format!("{unknown_err:?}"));
        assert_eq!(
            format!("{hidden_operand_err:?}"),
            format!("{unknown_err:?}")
        );
        assert_eq!(
            format!("{unknown_operand_err:?}"),
            format!("{unknown_err:?}")
        );
        assert!(matches!(
            hidden_err,
            AiError::InvalidInput(ref message)
                if message == "compact subscription plan does not match the capability schema"
        ));

        // Matches direct compile_compact error for unknown predicate fields.
        let direct_unknown_err = capability
            .compile_compact(unknown_plan)
            .expect_err("direct compile_compact must reject unknown predicate field");
        assert_eq!(format!("{hidden_err:?}"), format!("{direct_unknown_err:?}"));

        // Allowed predicate field prevalidates once, passes the ceiling check,
        // validates once against the compact schema, and compiles cleanly.
        reset_counters();
        capability
            .compile_compact_with_changed_where_ceiling(allowed_plan, DataClassification::Internal)
            .expect("predicate within ceiling must compile");
        assert_eq!(snapshot_counters(), (1, 1, 0));

        // Legacy plan shape uses the matching legacy schema-mismatch message
        // and the exact same pre-compilation path for hidden and unknown fields.
        let legacy_unknown = json!({
            "arguments": {"where": {"unknownField": {"eq": "ready"}}},
            "fields": {"id": true},
            "relationships": {},
            "timeoutSeconds": 60,
            "maximumEvents": 2
        });
        let legacy_hidden = json!({
            "arguments": {"where": {"status": {"eq": "ready"}}},
            "fields": {"id": true},
            "relationships": {},
            "timeoutSeconds": 60,
            "maximumEvents": 2
        });
        reset_counters();
        let legacy_unknown_err = capability
            .compile_compact_with_changed_where_ceiling(
                legacy_unknown.clone(),
                DataClassification::Internal,
            )
            .expect_err("legacy unknown predicate must fail");
        let legacy_unknown_path = snapshot_counters();

        reset_counters();
        let legacy_hidden_err = capability
            .compile_compact_with_changed_where_ceiling(legacy_hidden, DataClassification::Internal)
            .expect_err("legacy hidden predicate must fail");
        let legacy_hidden_path = snapshot_counters();

        assert_eq!(legacy_unknown_path, (1, 0, 0));
        assert_eq!(legacy_hidden_path, legacy_unknown_path);
        assert_eq!(
            format!("{legacy_hidden_err:?}"),
            format!("{legacy_unknown_err:?}")
        );
        assert_eq!(
            format!("{legacy_hidden_err:?}"),
            format!(
                "{:?}",
                capability
                    .compile(legacy_unknown)
                    .expect_err("legacy unknown predicate must fail")
            )
        );
    }

    fn relation_filter_sdl(entities: usize, degree: usize, mark_last_transient: bool) -> String {
        let mut sdl = String::from(
            "directive @transientInput on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION\n\
             input StringFilter { eq: String ne: String in: [String!] }\n",
        );
        for i in 0..entities {
            let extra = if mark_last_transient && i + 1 == entities {
                "  transientNote: String @transientInput\n"
            } else {
                ""
            };
            sdl.push_str(&format!(
                "input E{i}WhereInput {{\n  id: StringFilter\n{extra}  and: [E{i}WhereInput!]\n  or: [E{i}WhereInput!]\n  not: E{i}WhereInput\n"
            ));
            for step in 1..=degree {
                let j = (i + step * 7 + step * step) % entities;
                if j != i {
                    sdl.push_str(&format!("  rel{step}: [E{j}WhereInput!]\n"));
                }
            }
            sdl.push_str("}\n");
            sdl.push_str(&format!("type E{i} {{ id: ID! }}\n"));
        }
        sdl.push_str("type Query {\n");
        for i in 0..entities {
            sdl.push_str(&format!("  e{i}s(where: E{i}WhereInput): [E{i}!]!\n"));
        }
        sdl.push_str("}\n");
        sdl
    }

    #[test]
    fn transient_input_reachability_scales_linearly_on_cross_referencing_schemas() {
        for (entities, degree) in [(40, 4), (200, 6)] {
            for mark_last_transient in [false, true] {
                let sdl = relation_filter_sdl(entities, degree, mark_last_transient);
                let started = std::time::Instant::now();
                let schema = FinishedSchema::parse(&sdl).expect("schema parses");
                let mut any_transient = false;
                for i in 0..entities {
                    let root = schema
                        .operation_root_field(GraphqlOperationKind::Query, &format!("e{i}s"))
                        .expect("root");
                    if root
                        .arguments
                        .values()
                        .any(|input| schema.input_has_transient(input))
                    {
                        any_transient = true;
                    }
                    let elapsed = started.elapsed();
                    assert!(
                        elapsed < std::time::Duration::from_secs(1),
                        "transient reachability exceeded 1s for entities={entities} degree={degree} root=e{i}s transient={mark_last_transient}: {elapsed:?}"
                    );
                }
                assert_eq!(
                    any_transient, mark_last_transient,
                    "entities={entities} degree={degree} mark_last_transient={mark_last_transient}"
                );
            }
        }
    }

    #[test]
    fn deep_non_transient_input_chain_is_not_treated_as_transient() {
        let build_chain = |depth: usize, transient_leaf: bool| {
            let mut sdl = String::from(
                "directive @transientInput on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION\n\
                 type Query { ping: Boolean! }\n\
                 type Record { id: ID! }\n",
            );
            for i in 0..depth {
                sdl.push_str(&format!(
                    "input Chain{i} {{ leaf: String next: Chain{} }}\n",
                    i + 1
                ));
            }
            let leaf_field = if transient_leaf {
                "leaf: String @transientInput"
            } else {
                "leaf: String"
            };
            sdl.push_str(&format!("input Chain{depth} {{ {leaf_field} }}\n"));
            sdl.push_str("type Mutation { change(input: Chain0!): Record! }\n");
            sdl
        };

        let clean_schema = FinishedSchema::parse(&build_chain(80, false)).expect("clean schema");
        let clean_root = clean_schema
            .operation_root_field(GraphqlOperationKind::Mutation, "change")
            .expect("mutation root");
        assert!(
            !clean_root
                .arguments
                .values()
                .any(|input| clean_schema.input_has_transient(input)),
            "deep non-transient input-object chain must not be treated as transient"
        );

        let marked_schema = FinishedSchema::parse(&build_chain(80, true)).expect("marked schema");
        let marked_root = marked_schema
            .operation_root_field(GraphqlOperationKind::Mutation, "change")
            .expect("mutation root");
        assert!(
            marked_root
                .arguments
                .values()
                .any(|input| marked_schema.input_has_transient(input)),
            "deep input-object chain ending in @transientInput must be detected as transient"
        );
    }
}
