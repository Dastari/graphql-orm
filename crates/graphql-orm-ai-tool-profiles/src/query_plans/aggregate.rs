//! Exact disclosure construction for generated aggregate query capabilities.

use graphql_orm_operation_catalog::{
    GraphqlAggregateOperator, GraphqlSemanticCatalog, GraphqlSemanticClassification,
    GraphqlSemanticExport, GraphqlSemanticFieldMetadata,
};
use serde_json::{Map, Value};

use crate::{
    AiDisclosureListIdentity, AiDisclosureRule, AiDisclosureShape, AiError, DataClassification,
};

use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn exact_aggregate_disclosure(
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

pub(super) fn aggregate_argument_array<'a>(
    arguments: &'a Map<String, Value>,
    expected: &str,
) -> Result<&'a [Value], AiError> {
    aggregate_argument_array_optional(arguments, expected)?
        .ok_or_else(|| input_error("aggregate query plan omits a required selection"))
}

pub(super) fn aggregate_argument_array_optional<'a>(
    arguments: &'a Map<String, Value>,
    expected: &str,
) -> Result<Option<&'a [Value]>, AiError> {
    Ok(aggregate_object_value_optional(arguments, expected)?
        .and_then(Value::as_array)
        .map(Vec::as_slice))
}

pub(super) fn aggregate_object_value<'a>(
    object: &'a Map<String, Value>,
    expected: &str,
) -> Result<&'a Value, AiError> {
    aggregate_object_value_optional(object, expected)?
        .ok_or_else(|| input_error("aggregate metric is missing a required field"))
}

pub(super) fn aggregate_object_value_optional<'a>(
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
pub(super) fn unique_semantic_key<'a, I>(names: I, expected: &str) -> Result<Option<&'a String>, ()>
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

pub(super) fn aggregate_semantic_field<'a>(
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

pub(super) fn ensure_aggregate_field_exportable(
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

pub(super) fn aggregate_operator(
    value: &str,
) -> Result<(GraphqlAggregateOperator, &'static str), AiError> {
    match semantic_name_key(value).as_str() {
        "count" => Ok((GraphqlAggregateOperator::Count, "COUNT")),
        "min" => Ok((GraphqlAggregateOperator::Min, "MIN")),
        "max" => Ok((GraphqlAggregateOperator::Max, "MAX")),
        "sum" => Ok((GraphqlAggregateOperator::Sum, "SUM")),
        _ => Err(input_error("aggregate metric operator is unknown")),
    }
}

pub(super) fn aggregate_result_list(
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
