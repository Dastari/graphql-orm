//! Parsed finished GraphQL schema representation and transient-input reachability.

use std::collections::{BTreeMap, BTreeSet};

use async_graphql_parser::{parse_schema, types::TypeSystemDefinition};
use graphql_orm_operation_catalog::{GraphqlOperationKind, GraphqlSemanticCatalog};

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
                TypeKind::Object(value) => SchemaType::Object(
                    value
                        .fields
                        .into_iter()
                        .map(|field| {
                            let arguments = field
                                .node
                                .arguments
                                .into_iter()
                                .map(|argument| {
                                    (
                                        argument.node.name.node.to_string(),
                                        SchemaInput {
                                            ty: argument.node.ty.node.to_string(),
                                            has_default: argument.node.default_value.is_some(),
                                            transient: argument.node.directives.iter().any(
                                                |directive| {
                                                    directive.node.name.node == "transientInput"
                                                },
                                            ),
                                            description: argument
                                                .node
                                                .description
                                                .map(|description| description.node.to_string()),
                                        },
                                    )
                                })
                                .collect();
                            (
                                field.node.name.node.to_string(),
                                SchemaField {
                                    ty: field.node.ty.node.to_string(),
                                    arguments,
                                },
                            )
                        })
                        .collect(),
                ),
                TypeKind::InputObject(value) => SchemaType::InputObject(
                    value
                        .fields
                        .into_iter()
                        .map(|field| {
                            (
                                field.node.name.node.to_string(),
                                SchemaInput {
                                    ty: field.node.ty.node.to_string(),
                                    has_default: field.node.default_value.is_some(),
                                    description: field
                                        .node
                                        .description
                                        .map(|description| description.node.to_string()),
                                    transient: field.node.directives.iter().any(|directive| {
                                        directive.node.name.node == "transientInput"
                                    }),
                                },
                            )
                        })
                        .collect(),
                ),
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
