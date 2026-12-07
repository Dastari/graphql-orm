//! Parsed finished GraphQL schema representation and transient-input reachability.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use async_graphql_parser::{
    Positioned, parse_schema,
    types::{InputValueDefinition, TypeSystemDefinition},
};
use graphql_orm_operation_catalog::{
    GraphqlOperationKind, GraphqlResolverAuthorization, GraphqlResolverCatalog,
    GraphqlSemanticCatalog, GraphqlSemanticFieldMetadata,
};

use crate::AiError;

use super::*;

#[derive(Clone, Debug)]
pub(super) struct OutputRouteSegment {
    pub(super) field_name: String,
    pub(super) is_list: bool,
}

#[derive(Clone, Debug)]
pub(super) struct FinishedSchema {
    pub(super) query_root: String,
    pub(super) mutation_root: Option<String>,
    pub(super) subscription_root: Option<String>,
    pub(super) types: BTreeMap<String, SchemaType>,
    /// Input-object type names from which any `@transientInput` field is
    /// reachable through input-object fields (computed once in linear time).
    pub(super) transient_input_types: BTreeSet<String>,
    /// Handwritten-input classification and host declarations resolved
    /// against this exact schema. Unbound schemas resolve an empty
    /// declaration on demand, which discloses no handwritten field.
    pub(super) custom_inputs: Option<CustomInputBinding>,
    pub(super) resolver_visibility: Option<ResolverVisibility>,
    pub(super) changed_where_target_maximum_items: Option<u32>,
    pub(super) unguarded_changed_entities: BTreeSet<String>,
}

#[derive(Clone, Debug)]
pub(super) struct ResolverVisibility {
    pub(super) fingerprint: String,
    pub(super) relationships: Arc<BTreeMap<String, BTreeMap<String, String>>>,
}

/// Declared exportable fields of handwritten input objects.
#[derive(Clone, Debug, Default)]
pub(super) struct CustomInputBinding {
    /// Declared exportable fields per handwritten input object.
    pub(super) declared: BTreeMap<String, BTreeSet<String>>,
    /// Candidate generated owners by exact input identity, in catalogue order.
    /// Indices refer to the same validated entity catalogue used for binding.
    pub(super) generated_owners: BTreeMap<String, Vec<(usize, SemanticInputKind)>>,
    /// Types reached by a generated root or relationship.
    pub(super) reached_inputs: BTreeSet<String>,
    /// Helpers whose canonical filter contract passed validation.
    pub(super) filter_roles: BTreeSet<String>,
    pub(super) shared_page_input: bool,
}

impl CustomInputBinding {
    pub(super) fn candidate_owners<'a, 'b>(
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

    pub(super) fn is_shared_input(&self, name: &str) -> bool {
        (self.filter_roles.contains(name) && self.reached_inputs.contains(name))
            || (name == "PageInput" && self.shared_page_input)
    }
}

#[derive(Clone, Debug)]
pub(super) enum SchemaType {
    Scalar,
    Enum(Vec<String>),
    Object(BTreeMap<String, SchemaField>),
    InputObject(BTreeMap<String, SchemaInput>),
    Unsupported,
}

#[derive(Clone, Debug)]
pub(super) struct SchemaField {
    pub(super) ty: String,
    pub(super) arguments: BTreeMap<String, SchemaInput>,
    pub(super) changed_where: Option<Box<ChangedWhere>>,
}

#[derive(Clone, Debug)]
pub(super) struct SchemaInput {
    pub(super) ty: String,
    pub(super) has_default: bool,
    pub(super) description: Option<String>,
    /// Declared `@transientInput`: request-only data no plan may carry.
    pub(super) transient: bool,
}

impl FinishedSchema {
    pub(super) fn parse(sdl: &str) -> Result<Self, AiError> {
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

    pub(super) fn bind_resolver_catalog(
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

    pub(super) fn field_visible(&self, entity: &str, field: &GraphqlSemanticFieldMetadata) -> bool {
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
    pub(super) fn input_has_transient(&self, input: &SchemaInput) -> bool {
        if input.transient {
            return true;
        }
        let inner = input
            .ty
            .trim_matches(|c: char| matches!(c, '[' | ']' | '!') || c.is_whitespace());
        !inner.is_empty() && self.transient_input_types.contains(inner)
    }

    /// Binds the host's explicit handwritten-input disclosure to this schema.
    pub(super) fn bind_custom_input_disclosure(
        mut self,
        disclosure: &AiCustomInputDisclosure,
        catalog: &GraphqlSemanticCatalog,
    ) -> Result<Self, AiError> {
        self.custom_inputs = Some(disclosure.resolve(&self, catalog)?);
        Ok(self)
    }

    pub(super) fn custom_input_binding(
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

    pub(super) fn filter_roles(
        &self,
        catalog: &GraphqlSemanticCatalog,
    ) -> Result<std::borrow::Cow<'_, BTreeSet<String>>, AiError> {
        match &self.custom_inputs {
            Some(binding) => Ok(std::borrow::Cow::Borrowed(&binding.filter_roles)),
            None => validate_filter_roles(self, catalog).map(std::borrow::Cow::Owned),
        }
    }

    pub(super) fn root_query_field(&self, name: &str) -> Result<&SchemaField, AiError> {
        self.object_field(&self.query_root, name)
    }

    pub(super) fn query_root_fields(&self) -> Result<BTreeSet<&str>, AiError> {
        let Some(SchemaType::Object(fields)) = self.types.get(&self.query_root) else {
            return Err(configuration_error(
                "finished GraphQL Query root is missing",
            ));
        };
        Ok(fields.keys().map(String::as_str).collect())
    }

    pub(super) fn object_field(
        &self,
        type_name: &str,
        name: &str,
    ) -> Result<&SchemaField, AiError> {
        let Some(SchemaType::Object(fields)) = self.types.get(type_name) else {
            return Err(configuration_error("GraphQL object type is missing"));
        };
        fields
            .get(name)
            .ok_or_else(|| configuration_error("semantic field is absent from finished SDL"))
    }

    pub(super) fn subscription_root_field(&self, name: &str) -> Result<&SchemaField, AiError> {
        let root = self
            .subscription_root
            .as_deref()
            .ok_or_else(|| configuration_error("finished schema has no subscription root"))?;
        self.object_field(root, name)
    }

    pub(super) fn mutation_root_field(&self, name: &str) -> Result<&SchemaField, AiError> {
        let root = self
            .mutation_root
            .as_deref()
            .ok_or_else(|| configuration_error("finished schema has no mutation root"))?;
        self.object_field(root, name)
    }

    pub(super) fn mutation_root_fields(&self) -> Result<BTreeSet<&str>, AiError> {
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

    pub(super) fn subscription_root_fields(&self) -> Result<BTreeSet<&str>, AiError> {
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

    pub(super) fn operation_root_name(&self, kind: GraphqlOperationKind) -> Result<&str, AiError> {
        match kind {
            GraphqlOperationKind::Query => Some(self.query_root.as_str()),
            GraphqlOperationKind::Mutation => self.mutation_root.as_deref(),
            GraphqlOperationKind::Subscription => self.subscription_root.as_deref(),
            _ => None,
        }
        .ok_or_else(|| configuration_error("finished GraphQL operation root is missing"))
    }

    pub(super) fn check_transient_arguments(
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

    pub(super) fn operation_root_field(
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
pub(super) fn compute_transient_input_types(
    types: &BTreeMap<String, SchemaType>,
) -> BTreeSet<String> {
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
