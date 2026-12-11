//! Capability deployment limits, options, and custom input disclosure declarations.

use std::collections::{BTreeMap, BTreeSet};

use graphql_orm_operation_catalog::{GraphqlOperationKind, GraphqlSemanticCatalog};
use serde::{Deserialize, Serialize};

use crate::AiError;

use super::*;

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
    pub(super) maximum_relationship_argument_depth: u8,
    #[serde(default, skip_serializing_if = "AiCustomInputDisclosure::is_empty")]
    pub(super) custom_input_disclosure: AiCustomInputDisclosure,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) strict_query_roots: Option<BTreeSet<String>>,
    #[serde(skip)]
    pub(super) unguarded_changed_entities: BTreeSet<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AiGraphqlQueryCapabilityOptionsWire {
    pub(super) maximum_relationship_argument_depth: u8,
    #[serde(default)]
    pub(super) custom_input_disclosure: AiCustomInputDisclosure,
    #[serde(default)]
    pub(super) strict_query_roots: Option<BTreeSet<String>>,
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
    pub(super) exportable_fields: BTreeSet<AiCustomInputFieldCoordinate>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(super) declared_operations: BTreeSet<AiCustomOperationCoordinate>,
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
    pub(super) fn resolve(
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
