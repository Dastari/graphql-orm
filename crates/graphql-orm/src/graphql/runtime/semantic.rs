//! Semantic catalogue entries and SDL descriptions of a runtime module.
//!
//! Every generated type, field, relation and root is described. Collection,
//! field and relation text is the IR's effective description, so SDL,
//! introspection and the semantic catalogue carry the same text. Root
//! operation and argument descriptions follow the static derive wording.
use super::*;
use crate::graphql::orm::*;
use std::collections::BTreeSet;

/// Static-derive argument description: `orderBy` becomes `Order by`.
pub(super) fn argument_description(name: &str) -> String {
    let mut output = String::new();
    for (index, character) in name.chars().enumerate() {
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

pub(super) fn list_description(object: &str) -> String {
    format!("Page through {object} records")
}

pub(super) fn mutation_description(action: RuntimeMutationAction, object: &str) -> String {
    match action {
        RuntimeMutationAction::Create => format!("Create one {object} record"),
        RuntimeMutationAction::Update => format!("Update one {object} record"),
        RuntimeMutationAction::Delete => format!("Delete one {object} record"),
    }
}

pub(super) fn scalar_description(kind: RuntimeValueKind) -> &'static str {
    match kind {
        RuntimeValueKind::Integer => "Signed 64-bit integer encoded as a decimal string",
        RuntimeValueKind::Uuid => "UUID; output in lowercase hyphenated form",
        RuntimeValueKind::Json => "JSON value encoded as a JSON text string",
        RuntimeValueKind::Bytes => "Bytes encoded as padded standard base64",
        RuntimeValueKind::DateTime => {
            "UTC timestamp; output as YYYY-MM-DDTHH:MM:SS.ffffffZ with microsecond precision"
        }
        RuntimeValueKind::Boolean => "Boolean value",
        RuntimeValueKind::Float => "Finite double-precision number",
        RuntimeValueKind::String => "UTF-8 text",
        RuntimeValueKind::Decimal(_) => {
            "Exact decimal; output as a string with exactly the field's scale of fractional \
             digits. Input is a decimal string or an integer and is never rounded"
        }
    }
}

pub(super) fn filter_member_description(operator: &str) -> &'static str {
    match operator {
        "isNull" => "Matches null values when true and non-null values when false",
        "eq" => "Equal to the value",
        "ne" => "Not equal to the value",
        "in" => "Equal to one of the values",
        "notIn" => "Equal to none of the values",
        "lt" => "Less than the value",
        "lte" => "Less than or equal to the value",
        "gt" => "Greater than the value",
        "gte" => "Greater than or equal to the value",
        "contains" => "Contains the text",
        "startsWith" => "Starts with the text",
        "endsWith" => "Ends with the text",
        _ => "Filter operand",
    }
}

/// Comparison operators exposed by the runtime filter input of a kind.
pub(super) fn compares(kind: RuntimeValueKind) -> bool {
    matches!(
        kind,
        RuntimeValueKind::Integer
            | RuntimeValueKind::Float
            | RuntimeValueKind::String
            | RuntimeValueKind::DateTime
            | RuntimeValueKind::Decimal(_)
    )
}

/// Exact operator contract of the existing runtime filter input.
fn filter_input(kind: RuntimeValueKind) -> GraphqlSemanticFilterInputMetadata {
    use GraphqlSemanticFilterOperator::*;
    let value =
        GraphqlSemanticTypeRef::named(scalar::name(kind), GraphqlSemanticTypeKind::Scalar, false);
    let optional =
        GraphqlSemanticTypeRef::named(scalar::name(kind), GraphqlSemanticTypeKind::Scalar, true);
    let mut operators = vec![(
        IsNull,
        "isNull",
        GraphqlSemanticTypeRef::named("Boolean", GraphqlSemanticTypeKind::Scalar, true),
    )];
    if kind != RuntimeValueKind::Json {
        operators.extend([
            (Equal, "eq", optional.clone()),
            (NotEqual, "ne", optional.clone()),
            (
                In,
                "in",
                GraphqlSemanticTypeRef::list(true, None, value.clone()),
            ),
            (
                NotIn,
                "notIn",
                GraphqlSemanticTypeRef::list(true, None, value.clone()),
            ),
        ]);
    }
    if compares(kind) {
        operators.extend([
            (LessThan, "lt", optional.clone()),
            (LessThanOrEqual, "lte", optional.clone()),
            (GreaterThan, "gt", optional.clone()),
            (GreaterThanOrEqual, "gte", optional.clone()),
        ]);
    }
    if kind == RuntimeValueKind::String {
        operators.extend([
            (Contains, "contains", optional.clone()),
            (StartsWith, "startsWith", optional.clone()),
            (EndsWith, "endsWith", optional),
        ]);
    }
    GraphqlSemanticFilterInputMetadata::new(
        GraphqlSemanticTypeRef::named(
            super::schema::filter_name(kind),
            GraphqlSemanticTypeKind::Object,
            true,
        ),
        value,
        operators
            .into_iter()
            .map(
                |(operator, name, operand_type)| GraphqlSemanticFilterInputOperator {
                    graphql_name: name.to_owned(),
                    operator,
                    operand_type,
                },
            )
            .collect(),
        Vec::new(),
    )
    .expect("canonical runtime filter contract")
}

fn filter_operators(kind: RuntimeValueKind) -> Vec<GraphqlSemanticFilterOperator> {
    filter_input(kind)
        .operators
        .into_iter()
        .map(|operator| operator.operator)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn argument(name: &str, ty: &str) -> GraphqlSemanticArgumentDescriptor {
    GraphqlSemanticArgumentDescriptor {
        graphql_name: name.to_owned(),
        description: if name == "search" {
            SEARCH_DESCRIPTION.to_owned()
        } else {
            argument_description(name)
        },
        type_ref: parse_graphql_type(ty).expect("generated runtime argument types parse"),
    }
}

/// Root list arguments, in SDL order.
pub(super) fn relation_page_arguments(object: &str) -> [(&'static str, String); 6] {
    [
        ("where", format!("{object}WhereInput")),
        ("orderBy", format!("[{object}OrderInput!]")),
        ("first", "Int".to_owned()),
        ("after", "String".to_owned()),
        ("last", "Int".to_owned()),
        ("before", "String".to_owned()),
    ]
}

pub(super) const SEARCH_DESCRIPTION: &str = "Restrict to records matching this full-text search; ordered by relevance unless orderBy is given";

/// Root list arguments, including full-text search only when the SDL declares it.
pub(super) fn page_arguments(object: &str, search: bool) -> Vec<(&'static str, String)> {
    let mut arguments = relation_page_arguments(object).to_vec();
    if search {
        arguments.push(("search", "RuntimeSearchInput".to_owned()));
    }
    arguments
}

/// Description of a link mutation root.
pub(super) fn link_description(object: &str, relation: &str) -> String {
    format!("Change the {relation} links of one {object} record")
}

/// Link mutation root arguments, in SDL order. `set` replaces the link set;
/// otherwise `remove` then `add` apply.
pub(super) fn link_arguments(object: &str, target: &str) -> Vec<(&'static str, String)> {
    vec![
        ("expectedSchema", "String!".to_owned()),
        ("key", format!("{object}KeyInput!")),
        ("set", format!("[{target}KeyInput!]")),
        ("add", format!("[{target}KeyInput!]")),
        ("remove", format!("[{target}KeyInput!]")),
    ]
}

/// Mutation root arguments of one action, in SDL order.
pub(super) fn mutation_arguments(
    action: RuntimeMutationAction,
    object: &str,
    create_input: bool,
    links: bool,
) -> Vec<(&'static str, String)> {
    let mut arguments = vec![("expectedSchema", "String!".to_owned())];
    if action != RuntimeMutationAction::Create {
        arguments.push(("key", format!("{object}KeyInput!")));
        arguments.push(("expected", format!("{object}WhereInput")));
    }
    match action {
        RuntimeMutationAction::Create if create_input => {
            arguments.push(("input", format!("Create{object}Input!")))
        }
        RuntimeMutationAction::Create => {}
        RuntimeMutationAction::Update => arguments.push(("input", format!("Update{object}Input!"))),
        RuntimeMutationAction::Delete => {}
    }
    if links && action != RuntimeMutationAction::Delete {
        arguments.push(("links", format!("{object}LinksInput")));
    }
    arguments
}

impl RuntimeGraphqlModule {
    /// Semantic entities of every collection, named by their GraphQL object.
    ///
    /// Descriptions, classification and export come from the runtime IR; field
    /// facts describe exactly what the generated runtime GraphQL exposes. There
    /// are no runtime aggregates, so no field is groupable or aggregatable.
    /// To-many relations and projector-served fields are omitted: their result
    /// shapes (a connection, a host object) have no semantic representation.
    /// `label_fields` lists the collection's declared label fields by API name;
    /// it is empty when any of them is projector-served.
    pub fn semantic_entities(&self) -> Vec<GraphqlEntitySemanticMetadata> {
        let collections = &self.schema.schema().collections;
        collections
            .iter()
            .map(|c| {
                let mut fields = Vec::new();
                for f in &c.fields {
                    if self.projection(&f.id).is_some() {
                        continue;
                    }
                    fields.push(GraphqlSemanticFieldMetadata {
                        field_name: f.api_name.clone(),
                        description: f.effective_description(),
                        type_ref: GraphqlSemanticTypeRef::named(
                            scalar::name(f.value_kind),
                            GraphqlSemanticTypeKind::Scalar,
                            f.nullable,
                        ),
                        selectable: true,
                        filter_operators: if f.filterable {
                            filter_operators(f.value_kind)
                        } else {
                            Vec::new()
                        },
                        filter_input: f.filterable.then(|| filter_input(f.value_kind)),
                        sortable: f.sortable,
                        groupable: false,
                        aggregate_operators: Vec::new(),
                        aggregate_value_kind: None,
                        relationship: None,
                        classification: f.effective_classification(c),
                        export: f.effective_export(c),
                        // Runtime read authorities grant projections per request.
                        has_field_policy: true,
                    });
                }
                for relation in &c.relations {
                    if relation.cardinality != RelationCardinality::One {
                        continue;
                    }
                    let Some(target) = collections.iter().find(|t| t.id == relation.target) else {
                        continue;
                    };
                    let target = self.object_name(target);
                    fields.push(GraphqlSemanticFieldMetadata {
                        field_name: relation.api_name.clone(),
                        description: relation.effective_description(),
                        type_ref: GraphqlSemanticTypeRef::named(
                            &target,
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
                            target,
                            cardinality: GraphqlSemanticRelationshipCardinality::One,
                            arguments: Vec::new(),
                            collection_bound: None,
                        }),
                        classification: relation.effective_classification(c),
                        export: relation.effective_export(c),
                        has_field_policy: true,
                    });
                }
                if let Some(node) = &c.node_identity {
                    fields.push(super::live::dependent_semantic(
                        "NodeId",
                        GraphqlSemanticTypeRef::named("ID", GraphqlSemanticTypeKind::Scalar, false),
                        c,
                        &c.primary_key,
                    ));
                    fields.push(super::live::dependent_semantic(
                        "RecordVersion",
                        GraphqlSemanticTypeRef::named(
                            self.record_version_scalar(),
                            GraphqlSemanticTypeKind::Scalar,
                            false,
                        ),
                        c,
                        std::slice::from_ref(&node.version_field),
                    ));
                }
                let name = self.object_name(c);
                let mut generated_input_members = Vec::new();
                let mut append =
                    |kind, input_type: String, field_name: String, ty: String, filter_input| {
                        let required = ty.ends_with('!');
                        generated_input_members.push(GraphqlGeneratedInputMember {
                            kind,
                            input_type,
                            field_name,
                            type_ref: parse_graphql_type(&ty)
                                .expect("runtime generated input type"),
                            required,
                            filter_input,
                        });
                    };
                for field in &c.fields {
                    if self.projection(&field.id).is_none()
                        && field.effective_export(c) == GraphqlSemanticExport::Exportable
                        && field.effective_classification(c)
                            != GraphqlSemanticClassification::Secret
                    {
                        continue;
                    }
                    if let Some(options) = &self.options.mutations {
                        if options.create
                            && super::mutation::create_inputs(self, c).any(|f| f.id == field.id)
                        {
                            let required = !field.nullable
                                && (field.default.is_none() || c.primary_key.contains(&field.id));
                            append(
                                GraphqlGeneratedInputKind::Create,
                                format!("Create{name}Input"),
                                field.api_name.clone(),
                                format!(
                                    "{}{}",
                                    scalar::name(field.value_kind),
                                    if required { "!" } else { "" }
                                ),
                                None,
                            );
                        }
                        if options.update
                            && super::mutation::update_inputs(self, c).any(|f| f.id == field.id)
                        {
                            append(
                                GraphqlGeneratedInputKind::Update,
                                format!("Update{name}Input"),
                                field.api_name.clone(),
                                scalar::name(field.value_kind).into(),
                                None,
                            );
                        }
                    }
                    if field.filterable {
                        append(
                            GraphqlGeneratedInputKind::Where,
                            format!("{name}WhereInput"),
                            field.api_name.clone(),
                            super::schema::filter_name(field.value_kind),
                            Some(filter_input(field.value_kind)),
                        );
                    }
                    if c.primary_key.contains(&field.id) {
                        let scalar = if c.live_subscriptions.is_some() {
                            super::live::key_scalar(self, field.value_kind)
                        } else {
                            scalar::name(field.value_kind)
                        };
                        append(
                            GraphqlGeneratedInputKind::Key,
                            format!("{name}KeyInput"),
                            field.api_name.clone(),
                            format!("{scalar}!"),
                            None,
                        );
                    }
                }
                // To-many relationship semantics are not in the public runtime
                // catalogue. Their exact input shapes remain host-only and closed.
                for relation in c
                    .relations
                    .iter()
                    .filter(|relation| relation.join.is_some())
                {
                    let Some(target) = collections
                        .iter()
                        .find(|target| target.id == relation.target)
                    else {
                        continue;
                    };
                    let mut chars = relation.api_name.chars();
                    let relation_name = chars
                        .next()
                        .map(|first| first.to_uppercase().chain(chars).collect::<String>())
                        .unwrap_or_default();
                    let change = format!("{name}{relation_name}LinkChangeInput");
                    append(
                        GraphqlGeneratedInputKind::Links,
                        format!("{name}LinksInput"),
                        relation.api_name.clone(),
                        change.clone(),
                        None,
                    );
                    for member in ["set", "add", "remove"] {
                        append(
                            GraphqlGeneratedInputKind::LinkChange,
                            change.clone(),
                            member.into(),
                            format!("[{}KeyInput!]", self.object_name(target)),
                            None,
                        );
                    }
                }
                GraphqlEntitySemanticMetadata {
                    generated_input_members,
                    entity_name: self.object_name(c),
                    description: c.effective_description(),
                    default_classification: c.effective_classification(),
                    fields: fields.into_boxed_slice(),
                    // Declared label order. A projector-served member has no scalar
                    // entry; dropping only it would change a composite label's
                    // meaning, so such a label is not published at all.
                    label_fields: if c
                        .label_fields
                        .iter()
                        .any(|id| self.projection(id).is_some())
                    {
                        Vec::new()
                    } else {
                        c.label_fields
                            .iter()
                            .filter_map(|id| c.fields.iter().find(|f| &f.id == id))
                            .map(|f| f.api_name.clone())
                            .collect()
                    },
                    record_version: c
                        .node_identity
                        .as_ref()
                        .and_then(|node| c.fields.iter().find(|f| f.id == node.version_field))
                        .map(|f| GraphqlRecordVersionMetadata {
                            field: f.api_name.clone(),
                            mode: GraphqlRecordVersionMode::Managed,
                        }),
                }
            })
            .collect()
    }

    /// Module-local keyset list and enabled mutation descriptors. Shared local
    /// Node and keyed live descriptors are added by the composer through
    /// [`RuntimeGraphqlComposer::finish_with_semantic_catalog`]. Mutations are
    /// [`AiMutationExecutionPolicy::Prohibited`].
    pub fn semantic_operations(
        &self,
    ) -> Result<Vec<GraphqlSemanticOperationDescriptor>, RuntimeGraphqlError> {
        let invalid = |_| RuntimeGraphqlError::new("invalid_semantic_catalog");
        let mut operations = Vec::new();
        for c in &self.schema.schema().collections {
            let object = self.object_name(c);
            operations.push(
                GraphqlSemanticOperationDescriptor::generated(
                    GraphqlOperationKind::Query,
                    GeneratedGraphqlOperationCategory::KeysetList,
                    &object,
                    self.root_name(c),
                    list_description(&object),
                    page_arguments(&object, c.search.is_some())
                        .iter()
                        .map(|(name, ty)| argument(name, ty))
                        .collect(),
                    GraphqlSemanticTypeRef::named(
                        format!("{object}Connection"),
                        GraphqlSemanticTypeKind::Object,
                        false,
                    ),
                    true,
                )
                .map_err(invalid)?,
            );
            for mutation::Root { name, action, link } in mutation::roots(self, c) {
                let category = match action {
                    RuntimeMutationAction::Create => GeneratedGraphqlOperationCategory::Create,
                    RuntimeMutationAction::Update => GeneratedGraphqlOperationCategory::Update,
                    RuntimeMutationAction::Delete => GeneratedGraphqlOperationCategory::Delete,
                };
                let (description, arguments) = match link {
                    Some(relation) => {
                        let target = self
                            .schema
                            .schema()
                            .collections
                            .iter()
                            .find(|t| t.id == relation.target)
                            .ok_or_else(|| RuntimeGraphqlError::new("invalid_semantic_catalog"))?;
                        (
                            link_description(&object, &relation.api_name),
                            link_arguments(&object, &self.object_name(target)),
                        )
                    }
                    None => (
                        mutation_description(action, &object),
                        mutation_arguments(
                            action,
                            &object,
                            mutation::has_create_input(self, c),
                            mutation::write_links(self, c),
                        ),
                    ),
                };
                operations.push(
                    GraphqlSemanticOperationDescriptor::generated(
                        GraphqlOperationKind::Mutation,
                        category,
                        &object,
                        name,
                        description,
                        arguments
                            .iter()
                            .map(|(name, ty)| argument(name, ty))
                            .collect(),
                        GraphqlSemanticTypeRef::named(
                            format!("{object}MutationPayload"),
                            GraphqlSemanticTypeKind::Object,
                            false,
                        ),
                        true,
                    )
                    .map_err(invalid)?,
                );
            }
        }
        Ok(operations)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argument_descriptions_follow_the_static_derive() {
        assert_eq!(argument_description("orderBy"), "Order by");
        assert_eq!(argument_description("expectedSchema"), "Expected schema");
        assert_eq!(argument_description("first"), "First");
    }

    #[test]
    fn advertised_operators_are_canonical() {
        for kind in [
            RuntimeValueKind::Boolean,
            RuntimeValueKind::Integer,
            RuntimeValueKind::String,
            RuntimeValueKind::Json,
        ] {
            let operators = filter_operators(kind);
            assert!(operators.windows(2).all(|pair| pair[0] < pair[1]));
        }
        assert_eq!(
            filter_operators(RuntimeValueKind::Json),
            vec![GraphqlSemanticFilterOperator::IsNull]
        );
    }
}
