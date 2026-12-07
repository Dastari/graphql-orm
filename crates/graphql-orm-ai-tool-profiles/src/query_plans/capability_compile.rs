//! Root capability compilation, semantic entity validation, and query output resolution.

use std::sync::{Arc, OnceLock};

use graphql_orm_operation_catalog::{
    GeneratedGraphqlOperationCategory, GraphqlOperationKind, GraphqlSemanticCatalog,
    GraphqlSemanticClassification, GraphqlSemanticExport, GraphqlSemanticOperationDescriptor,
    GraphqlSemanticRelationshipCardinality,
};
use serde_json::json;

use crate::{
    AiError, AiToolId, GraphqlExecutionTargetId, canonical_json::json_byte_len,
    execution::ValidatedSemanticCatalog,
};

use super::*;

pub(super) enum CompiledSubscriptionCapability {
    Included(Box<AiGraphqlSubscriptionCapability>),
    Excluded(AiGraphqlCapabilityExclusion),
}

pub(super) fn validate_and_resolve_capability_output(
    schema: &FinishedSchema,
    semantic_catalog: &GraphqlSemanticCatalog,
    operation: &GraphqlSemanticOperationDescriptor,
    limits: AiGraphqlQueryCapabilityLimits,
    expected_kind: GraphqlOperationKind,
) -> Result<QueryOutput, AiError> {
    let root_field = schema.operation_root_field(expected_kind, &operation.field_name)?;
    validate_operation_against_schema(operation, root_field, expected_kind)?;
    // Typed plans can supply entire input objects. Refuse marked members
    // anywhere in their input graph before producing a provider schema.
    schema.check_transient_arguments(
        schema.operation_root_name(expected_kind)?,
        &operation.field_name,
        root_field,
    )?;
    resolve_query_output(schema, semantic_catalog, operation, &root_field.ty, limits)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn compile_subscription_capability(
    subgraph_id: &str,
    target_id: GraphqlExecutionTargetId,
    schema: &Arc<FinishedSchema>,
    schema_fingerprint: &str,
    semantic_catalog: &ValidatedSemanticCatalog,
    operation: &GraphqlSemanticOperationDescriptor,
    limits: AiGraphqlSubscriptionCapabilityLimits,
    maximum_duration_seconds: u32,
    maximum_events: u32,
    options: &AiGraphqlQueryCapabilityOptions,
) -> Result<CompiledSubscriptionCapability, AiError> {
    let root_field =
        schema.operation_root_field(GraphqlOperationKind::Subscription, &operation.field_name)?;
    let output = validate_and_resolve_capability_output(
        schema,
        semantic_catalog,
        operation,
        limits.query,
        GraphqlOperationKind::Subscription,
    )?;
    let id = AiToolId::parse(stable_subscription_capability_id(
        subgraph_id,
        &operation.field_name,
    ))?;
    let (plan_schema, condition_values) = subscription_plan_schema(
        schema,
        semantic_catalog,
        operation,
        &output,
        limits.query,
        maximum_duration_seconds,
        maximum_events,
    )?;
    // The compact subscription schema differs from the query schema
    // the base would regenerate, so its input-type names are
    // recorded here, once, for the broker signature.
    let (compact_schema, input_type_names) = record_input_type_names(|| {
        compact_subscription_plan_schema(
            schema,
            semantic_catalog,
            operation,
            &output,
            limits.query,
            maximum_duration_seconds,
            maximum_events,
        )
    });
    let compact_schema = compact_schema?;
    if let Some(exclusion) = oversized_provider_schema(operation, &compact_schema)? {
        return Ok(CompiledSubscriptionCapability::Excluded(exclusion));
    }
    let argument_schema_bytes = json_byte_len(&plan_schema)
        .map_err(|_| configuration_error("subscription capability schema cannot be serialized"))?;
    let schemas = CapabilitySchemaBytes::new(&plan_schema, &compact_schema);
    let mut contract_binding = json!({
        "version": 1,
        "kind": "contract",
        "capability_version": AI_GRAPHQL_SUBSCRIPTION_CAPABILITY_VERSION,
        "id": id.as_str(),
        "target": target_id.as_str(),
        "operation": operation.fingerprint,
        "limits": limits.query,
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
    let argument_schema = PlanSchema::new(plan_schema);
    let compact_argument_schema = PlanSchema::new(compact_schema);
    argument_schema.validator("generated subscription plan schema is invalid")?;
    compact_argument_schema.validator("generated subscription plan schema is invalid")?;
    let fingerprint = sha256_json(&json!({
        "version": AI_GRAPHQL_SUBSCRIPTION_CAPABILITY_VERSION,
        "id": id.as_str(),
        "target": target_id.as_str(),
        "schema": schema_fingerprint,
        "semantic_catalog": semantic_catalog.fingerprint,
        "operation": operation.fingerprint,
        "argument_schema": argument_schema.value(),
        "limits": limits,
        "maximum_duration_seconds": maximum_duration_seconds,
        "maximum_events": maximum_events,
    }));
    let base = AiGraphqlQueryCapability {
        id,
        operation: operation.clone(),
        description: operation.description.clone(),
        argument_schema: ArgumentPlanSchema::Eager(argument_schema),
        argument_schema_bytes,
        compact_argument_schema,
        variable_schemas: VariableSchemas::default(),
        fingerprint,
        contract_fingerprint,
        schema_fingerprint: schema_fingerprint.to_owned(),
        target_id,
        semantic_catalog: semantic_catalog.clone(),
        schema: Arc::clone(schema),
        limits: limits.query,
        output,
        relationship_argument_depth: options.maximum_relationship_argument_depth(),
        input_type_names: InputTypeNames(Arc::new(OnceLock::from(Arc::new(input_type_names)))),
    };
    Ok(CompiledSubscriptionCapability::Included(Box::new(
        AiGraphqlSubscriptionCapability {
            base,
            condition_values: Arc::new(condition_values),
            maximum_duration_seconds,
            maximum_events,
        },
    )))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn compile_capability(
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
    let output = validate_and_resolve_capability_output(
        schema,
        semantic_catalog,
        operation,
        limits,
        expected_kind,
    )?;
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
    let argument_schema_bytes = json_byte_len(&argument_schema)
        .map_err(|_| configuration_error("generated query plan schema cannot be serialized"))?;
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
    // The verbose schema has been validated, measured, and hashed into
    // `fingerprint`. Drop it so idle roots do not retain verbose JSON Schema
    // trees in memory; `argument_schema()` rebuilds it lazily on first access.
    drop(argument_schema);
    Ok(CompiledCapability::Included(Box::new(
        AiGraphqlQueryCapability {
            id,
            operation: operation.clone(),
            description: operation.description.clone(),
            argument_schema: ArgumentPlanSchema::Lazy(Arc::default()),
            argument_schema_bytes,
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

pub(super) fn validate_operation_against_schema(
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

pub(super) fn operation_result_is_provider_exportable(
    operation: &GraphqlSemanticOperationDescriptor,
) -> bool {
    operation.result_disclosure.is_none_or(|disclosure| {
        disclosure.export == GraphqlSemanticExport::Exportable
            && disclosure.classification != GraphqlSemanticClassification::Secret
    })
}

pub(super) fn validate_semantic_entities_against_schema(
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

pub(super) fn resolve_query_output(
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

pub(super) fn aggregate_output(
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
