//! Plan compilation context, compact selection expansion, and GraphQL document emission.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use graphql_orm_operation_catalog::{
    GeneratedGraphqlOperationCategory, GraphqlOperationKind, GraphqlSemanticCatalog,
    GraphqlSemanticClassification, GraphqlSemanticCollectionBound, GraphqlSemanticExport,
    GraphqlSemanticFieldMetadata, GraphqlSemanticOperationDescriptor,
    GraphqlSemanticOperationSource, GraphqlSemanticRelationshipCardinality,
    GraphqlSemanticRelationshipDescriptor, GraphqlSemanticTypeRef,
};
use serde_json::{Map, Value, json};

use crate::{AiDisclosureRule, AiDisclosureShape, AiError};

use super::*;

pub(super) struct CompileContext<'a> {
    pub(super) capability: &'a AiGraphqlQueryCapability,
    pub(super) variables: Map<String, Value>,
    pub(super) variable_definitions: Vec<String>,
    pub(super) variable_schemas: Map<String, Value>,
    pub(super) selected_fields: usize,
    pub(super) arguments: usize,
}

impl<'a> CompileContext<'a> {
    pub(super) fn new(capability: &'a AiGraphqlQueryCapability) -> Self {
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
    pub(super) fn compile_arguments(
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

    pub(super) fn compile_entity_selection(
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

    pub(super) fn ensure_totals(&self) -> Result<(), PlanCompileError> {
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

    pub(super) fn variable_schema(&self) -> Result<Value, AiError> {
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

pub(super) struct EntityPlanRef<'a> {
    pub(super) fields: &'a BTreeMap<String, bool>,
    pub(super) relationships: &'a BTreeMap<String, AiGraphqlRelationshipQueryPlan>,
}

pub(super) fn expand_compact_selection(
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

pub(super) fn compact_parent_relationship<'a>(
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

pub(super) fn valid_graphql_name(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes.next().is_some_and(|first| {
        (first.is_ascii_alphabetic() || first == b'_')
            && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    }) && !value.starts_with("__")
}

pub(super) fn unique_entity_route(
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

pub(super) fn resolve_specific_entity_route(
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

pub(super) fn wrap_projection_route(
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

pub(super) fn root_list_route(graphql_type: &str) -> Vec<OutputRouteSegment> {
    list_item_type(graphql_type)
        .is_some()
        .then_some(OutputRouteSegment {
            field_name: String::new(),
            is_list: true,
        })
        .into_iter()
        .collect()
}

pub(super) fn semantic_entity<'a>(
    catalog: &'a GraphqlSemanticCatalog,
    name: &str,
) -> Result<&'a graphql_orm_operation_catalog::GraphqlEntitySemanticMetadata, AiError> {
    find_semantic_entity(catalog, name)
        .ok_or_else(|| configuration_error("semantic result entity is missing"))
}

pub(super) fn find_semantic_entity<'a>(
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

pub(super) fn selectable_exportable_scalar(field: &GraphqlSemanticFieldMetadata) -> bool {
    field.selectable
        && field.relationship.is_none()
        && field.export == GraphqlSemanticExport::Exportable
        && field.classification != GraphqlSemanticClassification::Secret
}

pub(super) fn collection_execution(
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

pub(super) fn validate_collection_sdl(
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

pub(super) fn validate_collection_limits(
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

pub(super) fn semantic_list_bound(type_ref: &GraphqlSemanticTypeRef) -> Result<u32, AiError> {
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
pub(super) fn generated_keyset_page_argument<'a>(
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

pub(super) fn inject_page_limit(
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

pub(super) fn is_page_argument(name: &str, graphql_type: &str, schema: &FinishedSchema) -> bool {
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
