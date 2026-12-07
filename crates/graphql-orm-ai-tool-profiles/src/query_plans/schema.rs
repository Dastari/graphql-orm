//! Plan JSON Schema 2020-12 construction, validator caching, and input-type naming.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex, OnceLock},
};

use graphql_orm_operation_catalog::{
    GeneratedGraphqlOperationCategory, GraphqlOperationKind, GraphqlSemanticCatalog,
    GraphqlSemanticClassification, GraphqlSemanticCollectionBound, GraphqlSemanticExport,
    GraphqlSemanticOperationDescriptor,
};
use serde_json::{Map, Value, json};

use crate::{AiError, AiSharedTypePlanSchema};

use super::*;

// The schema and its validator always travel together, including when a
// subscription replaces the base operation's plan schema.
#[derive(Clone, Debug)]
pub(super) struct PlanSchema {
    pub(super) value: Arc<Value>,
    pub(super) validator: Arc<OnceLock<Option<AssertUnwindSafe<jsonschema::Validator>>>>,
}

impl PlanSchema {
    pub(super) fn new(value: Value) -> Self {
        Self {
            value: Arc::new(value),
            validator: Arc::default(),
        }
    }

    pub(super) fn value(&self) -> &Value {
        &self.value
    }

    pub(super) fn validator(&self, message: &str) -> Result<&jsonschema::Validator, AiError> {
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

/// Verbose JSON Schema 2020-12 plan schema retention strategy.
///
/// Query and mutation capabilities validate and fingerprint the verbose schema
/// during compilation, then drop the multi-hundred-KiB `Value` tree and
/// materialize it lazily only if a caller requests `argument_schema()` or
/// compiles a non-compact plan. Subscriptions and test overrides keep theirs
/// eagerly.
#[derive(Clone, Debug)]
pub(super) enum ArgumentPlanSchema {
    Eager(PlanSchema),
    Lazy(Arc<OnceLock<PlanSchema>>),
}

pub(super) struct CompiledVariableSchema {
    pub(super) value: Value,
    pub(super) validator: jsonschema::Validator,
}

// The compiler supplies these keys from the finished SDL and admitted
// semantic metadata. Each cache shares one schema, catalogue and limits.
pub(super) type VariableSchemaKey = (String, Option<String>, ServerPageSchema, bool);

#[derive(Default)]
pub(super) struct VariableSchemaCache {
    pub(super) entries: BTreeMap<VariableSchemaKey, (u64, Arc<CompiledVariableSchema>)>,
    pub(super) next_tick: u64,
}

impl VariableSchemaCache {
    pub(super) fn next_tick(&mut self) -> u64 {
        self.next_tick = self.next_tick.wrapping_add(1);
        self.next_tick
    }

    pub(super) fn get(&mut self, key: &VariableSchemaKey) -> Option<Arc<CompiledVariableSchema>> {
        let tick = self.next_tick();
        let (last_used, compiled) = self.entries.get_mut(key)?;
        *last_used = tick;
        Some(Arc::clone(compiled))
    }

    pub(super) fn insert(
        &mut self,
        key: VariableSchemaKey,
        compiled: Arc<CompiledVariableSchema>,
        maximum_entries: usize,
    ) -> Arc<CompiledVariableSchema> {
        let tick = self.next_tick();
        if let Some((last_used, existing)) = self.entries.get_mut(&key) {
            *last_used = tick;
            return Arc::clone(existing);
        }
        if self.entries.len() >= maximum_entries
            && let Some(evict_key) = self
                .entries
                .iter()
                .min_by_key(|(_, (last_used, _))| *last_used)
                .map(|(candidate, _)| candidate.clone())
        {
            self.entries.remove(&evict_key);
        }
        self.entries.insert(key, (tick, Arc::clone(&compiled)));
        compiled
    }
}

#[derive(Clone, Default)]
pub(super) struct VariableSchemas(pub(super) Arc<Mutex<VariableSchemaCache>>);

impl std::fmt::Debug for VariableSchemas {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VariableSchemas")
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
std::thread_local! {
    pub(super) static TEST_BUILD_PLAN_SCHEMA_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static TEST_BUILD_COMPACT_PLAN_SCHEMA_CALLS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

pub(super) fn generated_changed_argument<'a>(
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

pub(super) fn root_plan_argument_schema(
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

pub(super) fn build_plan_schema(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    operation: &GraphqlSemanticOperationDescriptor,
    output: &QueryOutput,
    limits: AiGraphqlQueryCapabilityLimits,
) -> Result<Value, AiError> {
    #[cfg(test)]
    TEST_BUILD_PLAN_SCHEMA_CALLS.with(|calls| calls.set(calls.get() + 1));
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
pub(super) struct CompactRelationshipSchema {
    pub(super) path: String,
    pub(super) arguments: Option<Value>,
    pub(super) maximum_items: Option<u32>,
}

pub(super) fn build_compact_plan_schema(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    operation: &GraphqlSemanticOperationDescriptor,
    output: &QueryOutput,
    limits: AiGraphqlQueryCapabilityLimits,
    options: &AiGraphqlQueryCapabilityOptions,
) -> Result<Value, AiError> {
    #[cfg(test)]
    TEST_BUILD_COMPACT_PLAN_SCHEMA_CALLS.with(|calls| calls.set(calls.get() + 1));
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
pub(super) fn collect_compact_selection_paths(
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

pub(super) fn join_selection_path(prefix: &str, field: &str) -> String {
    if prefix.is_empty() {
        field.to_owned()
    } else {
        format!("{prefix}.{field}")
    }
}

pub(super) fn subscription_plan_schema(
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

pub(super) fn compact_subscription_plan_schema(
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

pub(super) fn validate_subscription_condition(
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
pub(super) fn selectable_relationship<'a>(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    entity: &str,
    field: &'a graphql_orm_operation_catalog::GraphqlSemanticFieldMetadata,
    limits: AiGraphqlQueryCapabilityLimits,
    depth: u8,
    ancestry: &[String],
) -> Result<Option<&'a graphql_orm_operation_catalog::GraphqlSemanticRelationshipDescriptor>, AiError>
{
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

pub(super) fn entity_has_provider_selections(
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

pub(super) fn selection_schema(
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
pub(super) fn input_object_schema<'a>(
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

pub(super) fn is_generated_filter_self_reference(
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

pub(super) fn input_type_schema(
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
    pub(super) static INPUT_TYPE_NAMES: std::cell::RefCell<Option<BTreeMap<String, String>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// Number of compact plan schemas regenerated on this thread to recover
    /// input-type names, for tests that prove the names are recovered once
    /// per capability.
    pub(super) static REGENERATED_TYPE_NAMES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Runs one schema generation and returns the GraphQL input-type name of
/// every enum and input-object schema it emitted, keyed for
/// [`AiSharedTypePlanSchema::compile`]. Nested calls are not supported.
pub(super) fn record_input_type_names<T>(
    generate: impl FnOnce() -> T,
) -> (T, BTreeMap<String, String>) {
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

pub(super) fn note_input_type_name(name: &str, schema: &Value) {
    INPUT_TYPE_NAMES.with(|names| {
        if let Some(names) = names.borrow_mut().as_mut() {
            // Two types with one shape keep the first name seen.
            names
                .entry(AiSharedTypePlanSchema::type_name_key(schema))
                .or_insert_with(|| name.to_owned());
        }
    });
}
