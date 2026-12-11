//! Semantic input ownership, filter-role validation, and runtime ordering validation.

use std::collections::{BTreeMap, BTreeSet};

use graphql_orm_operation_catalog::{
    GraphqlSemanticCatalog, GraphqlSemanticClassification, GraphqlSemanticExport,
};
use serde_json::json;

use crate::AiError;

use super::*;

/// Returns whether an input object is handwritten: neither a generated entity
/// or service input nor a proved filter, operand or page helper.
pub(super) fn handwritten_input(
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
pub(super) fn restrict_custom_input_fields(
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
pub(super) enum SemanticInputKind {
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

pub(super) fn generated_input_kind(
    input_name: &str,
    entity_name: &str,
) -> Option<SemanticInputKind> {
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

pub(super) fn semantic_input_owner(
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

pub(super) fn argument_reaches_owned_input(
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

pub(super) fn input_type_reaches(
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
pub(super) fn all_reachable_inputs(schema: &FinishedSchema, ty: &str) -> BTreeSet<String> {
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

pub(super) fn reachable_input_types(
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
    pub(super) static FILTER_ROLE_VALIDATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn validate_filter_roles(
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

pub(super) fn validate_filter_operand_type(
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

pub(super) fn shared_page_input(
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

pub(super) fn validate_runtime_order_input(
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

pub(super) fn restricted_enum_values(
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

pub(super) fn semantic_name_key(value: &str) -> String {
    value
        .bytes()
        .filter(|byte| byte.is_ascii_alphanumeric())
        .map(|byte| byte.to_ascii_lowercase() as char)
        .collect()
}
