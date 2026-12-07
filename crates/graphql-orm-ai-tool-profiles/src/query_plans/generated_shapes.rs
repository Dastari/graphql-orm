//! Generated input-object shape verification and canonical service helper matching.

use std::collections::{BTreeMap, BTreeSet};

use graphql_orm_operation_catalog::{
    GraphqlAggregateOperator, GraphqlSemanticCatalog, GraphqlSemanticClassification,
    GraphqlSemanticExport, GraphqlSemanticRelationshipCardinality,
    GraphqlSemanticRelationshipDescriptor,
};
use serde_json::{Map, Value};

use crate::AiError;

use super::*;

pub(super) fn restrict_input_fields(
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
pub(super) fn generated_shape_error(input: &str, member: &str) -> AiError {
    configuration_error(format!(
        "generated input {input}.{member} differs from its canonical contract"
    ))
}

pub(super) fn first_contract_mismatch(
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

pub(super) fn generated_member_mismatch(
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

pub(super) fn validate_generated_input_shapes(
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
pub(super) fn canonical_generated_owners<'a>(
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
pub(super) fn link_change_relation<'a>(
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
pub(super) enum GeneratedServiceHelper {
    /// `SearchInput` and the runtime module's `RuntimeSearchInput`.
    Search,
    /// `SubscriptionFilterInput` of generated change subscriptions.
    SubscriptionFilter,
}

/// Recognises a generated search or subscription-filter input by its exact
/// generated member shape. Member names follow the configured field case, so
/// they are compared by normalised spelling.
pub(super) fn generated_service_helper_shape(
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
pub(super) fn generated_service_helper(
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
pub(super) fn exact_enum(schema: &FinishedSchema, name: &str, expected: &[&str]) -> bool {
    matches!(schema.types.get(name), Some(SchemaType::Enum(values))
        if values.len() == expected.len()
            && expected.iter().all(|value| values.iter().any(|actual| actual == value)))
}

/// Runtime projectors replace scalar outputs with flat host objects; the
/// semantic catalogue omits these outputs while the ORM keeps their stored
/// scalar inputs. These members establish shape only, never disclosure.
pub(super) fn opaque_runtime_projection(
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
pub(super) fn runtime_scalar_type(schema: &FinishedSchema, ty: &str) -> bool {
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
pub(super) fn generated_shape_matches(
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
pub(super) fn validate_aggregate_metric_value(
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
