//! JSON scalar prevalidation, GraphQL type helpers, naming, disclosure, and hashing.

use std::collections::BTreeMap;

use graphql_orm_operation_catalog::{
    GraphqlSemanticCatalog, GraphqlSemanticClassification, GraphqlSemanticTypeRef,
};
use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{
    AiDisclosureShape, AiError, DataClassification,
    canonical_json::{CanonicalJson, canonical_json_bytes},
};

use super::*;

#[cfg(test)]
thread_local! {
    pub(super) static SUBSCRIPTION_PLAN_PREVALIDATIONS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    pub(super) static SUBSCRIPTION_SCHEMA_VALIDATIONS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    pub(super) static COMPACT_SUBSCRIPTION_SCHEMA_VALIDATIONS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

// A JSON spelling alone grants nothing: the current input ancestry must be an
// exact operator helper whose complete contract has passed the shared proof.
pub(super) fn canonical_json_input(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    scalar: &str,
    ancestry: &[String],
) -> Result<bool, AiError> {
    if scalar != "JSON" {
        return Ok(false);
    }
    let Some(parent) = ancestry.last() else {
        return Ok(false);
    };
    let roles = schema.filter_roles(catalog)?;
    if !roles.contains(parent) {
        return Ok(false);
    }
    fn json_leaf(ty: &GraphqlSemanticTypeRef) -> bool {
        match ty {
            GraphqlSemanticTypeRef::Named { name, kind, .. } => {
                name == "JSON"
                    && *kind == graphql_orm_operation_catalog::GraphqlSemanticTypeKind::Scalar
            }
            GraphqlSemanticTypeRef::List { item, .. } => json_leaf(item),
        }
    }
    Ok(catalog
        .entities
        .iter()
        .flat_map(|entity| entity.fields.iter())
        .any(|field| {
            field.filter_input.as_ref().is_some_and(|input| {
                named_type(&render_type_ref(&input.type_ref)).ok() == Some(parent.as_str())
                    && input
                        .operators
                        .iter()
                        .any(|operator| json_leaf(&operator.operand_type))
            })
        }))
}

// Definitions grow linearly with remaining depth. Both array items and object
// values refer only to the preceding level; no recursive/remote reference exists.
pub(super) fn bounded_json_schema(depth: u8, limits: AiGraphqlQueryCapabilityLimits) -> Value {
    let remaining = limits.maximum_input_depth.saturating_sub(depth);
    let mut definitions = Map::new();
    for level in 0..=remaining {
        let mut alternatives = vec![
            json!({"type": "null"}),
            json!({"type": "boolean"}),
            json!({"type": "number"}),
            json!({"type": "string", "maxLength": limits.maximum_string_bytes}),
        ];
        if level > 0 {
            let child = format!("#/$defs/canonical_json_{}", level - 1);
            alternatives.push(
                json!({"type": "array", "maxItems": limits.maximum_list_items,
                "items": {"$ref": child}}),
            );
            alternatives.push(
                json!({"type": "object", "maxProperties": limits.maximum_list_items,
                "propertyNames": {"maxLength": limits.maximum_string_bytes},
                "additionalProperties": {"$ref": child}}),
            );
        } else {
            // Empty containers consume one node but have no deeper children.
            alternatives.push(json!({"type": "array", "maxItems": 0}));
            alternatives.push(json!({"type": "object", "maxProperties": 0}));
        }
        definitions.insert(
            format!("canonical_json_{level}"),
            json!({"anyOf": alternatives}),
        );
    }
    json!({"$ref": format!("#/$defs/canonical_json_{remaining}"), "$defs": definitions})
}

pub(super) fn finish_json_schema(mut schema: Value) -> Result<Value, AiError> {
    fn hoist(value: &mut Value, definitions: &mut Map<String, Value>) -> Result<(), AiError> {
        match value {
            Value::Object(object) => {
                if let Some(local) = object.remove("$defs") {
                    let Value::Object(local) = local else {
                        return Err(configuration_error("local JSON definitions are invalid"));
                    };
                    for (name, definition) in local {
                        if definitions
                            .insert(name, definition.clone())
                            .is_some_and(|old| old != definition)
                        {
                            return Err(configuration_error("local JSON definitions conflict"));
                        }
                    }
                }
                for child in object.values_mut() {
                    hoist(child, definitions)?;
                }
            }
            Value::Array(values) => {
                for child in values {
                    hoist(child, definitions)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    let mut definitions = Map::new();
    hoist(&mut schema, &mut definitions)?;
    if !definitions.is_empty() {
        schema
            .as_object_mut()
            .ok_or_else(|| configuration_error("JSON schema root is invalid"))?
            .insert("$defs".into(), Value::Object(definitions));
    }
    Ok(schema)
}

pub(super) fn validate_json_scalar(
    value: &Value,
    depth: u8,
    limits: AiGraphqlQueryCapabilityLimits,
) -> Result<(), AiError> {
    fn visit(
        value: &Value,
        depth: u8,
        limits: AiGraphqlQueryCapabilityLimits,
        nodes: &mut usize,
    ) -> Result<(), AiError> {
        *nodes = nodes
            .checked_add(1)
            .ok_or_else(|| input_error("JSON scalar node budget exceeded"))?;
        if *nodes > MAXIMUM_JSON_SCALAR_NODES || depth > limits.maximum_input_depth {
            return Err(input_error("JSON scalar node or depth budget exceeded"));
        }
        let child_depth = depth
            .checked_add(1)
            .ok_or_else(|| input_error("JSON scalar depth budget exceeded"))?;
        match value {
            Value::String(value) if value.len() > limits.maximum_string_bytes as usize => {
                return Err(input_error("JSON scalar string byte budget exceeded"));
            }
            Value::Number(number) if number.as_f64().is_none_or(|number| !number.is_finite()) => {
                return Err(input_error("JSON scalar number is not finite"));
            }
            Value::Array(values) => {
                if values.len() > limits.maximum_list_items as usize {
                    return Err(input_error("JSON scalar array width exceeded"));
                }
                for child in values {
                    visit(child, child_depth, limits, nodes)?;
                }
            }
            Value::Object(values) => {
                if values.len() > limits.maximum_list_items as usize {
                    return Err(input_error("JSON scalar object width exceeded"));
                }
                for (key, child) in values {
                    if key.len() > limits.maximum_string_bytes as usize {
                        return Err(input_error("JSON scalar key byte budget exceeded"));
                    }
                    visit(child, child_depth, limits, nodes)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    // Count escaped serialized bytes through a writer; never clone/stringify a
    // potentially enormous value just to measure it. An oversized chunk fails
    // before being copied. Container/null/scalar each count as one node; keys do not.
    struct ByteCounter(usize);
    impl std::io::Write for ByteCounter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .checked_add(bytes.len())
                .filter(|bytes| *bytes <= MAXIMUM_JSON_SCALAR_BYTES)
                .ok_or_else(|| {
                    std::io::Error::other("JSON scalar serialized byte budget exceeded")
                })?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    visit(value, depth, limits, &mut 0)?;
    serde_json::to_writer(ByteCounter(0), value)
        .map_err(|_| input_error("JSON scalar serialized byte budget exceeded"))
}

pub(super) fn prevalidate_input_json(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    ty: &str,
    value: &Value,
    limits: AiGraphqlQueryCapabilityLimits,
    depth: u8,
    ancestry: &mut Vec<String>,
) -> Result<(), AiError> {
    if depth > limits.maximum_input_depth {
        return Err(input_error("query input nesting is too deep"));
    }
    if let Some(item) = list_item_type(ty) {
        if let Some(values) = value.as_array() {
            if values.len() > limits.maximum_list_items as usize {
                return Err(input_error("query input list is too long"));
            }
            for value in values {
                prevalidate_input_json(schema, catalog, item, value, limits, depth + 1, ancestry)?;
            }
        }
        return Ok(());
    }
    let name = named_type(ty)?;
    if canonical_json_input(schema, catalog, name, ancestry)? {
        return validate_json_scalar(value, depth, limits);
    }
    if let (Some(SchemaType::InputObject(fields)), Some(values)) =
        (schema.types.get(name), value.as_object())
    {
        let restricted = restrict_input_fields(schema, catalog, name, fields)?;
        // A canonical metric input carries the same field and operator rules
        // on every root that uses it, not only on generated aggregate roots.
        let binding = schema.custom_input_binding(catalog)?;
        if let [(entity, SemanticInputKind::AggregateMetric)] =
            canonical_generated_owners(schema, catalog, &binding, name).as_slice()
        {
            validate_aggregate_metric_value(schema, entity, values)?;
        }
        let fields = restricted;
        ancestry.push(name.to_owned());
        for (key, value) in values {
            if let Some(field) = fields.get(key) {
                prevalidate_input_json(
                    schema,
                    catalog,
                    &field.ty,
                    value,
                    limits,
                    depth + 1,
                    ancestry,
                )?;
            }
        }
        ancestry.pop();
    }
    Ok(())
}

pub(super) fn prevalidate_json_plan(
    capability: &AiGraphqlQueryCapability,
    plan: &Value,
) -> Result<(), PlanCompileError> {
    #[cfg(test)]
    if capability.operation.kind
        == graphql_orm_operation_catalog::GraphqlOperationKind::Subscription
    {
        SUBSCRIPTION_PLAN_PREVALIDATIONS.with(|count| count.set(count.get() + 1));
    }
    fn arguments(
        capability: &AiGraphqlQueryCapability,
        fields: &BTreeMap<String, SchemaInput>,
        values: Option<&Value>,
    ) -> Result<(), AiError> {
        if let Some(values) = values.and_then(Value::as_object) {
            for (name, value) in values {
                if let Some(field) = fields.get(name) {
                    prevalidate_input_json(
                        &capability.schema,
                        &capability.semantic_catalog,
                        &field.ty,
                        value,
                        capability.limits,
                        0,
                        &mut Vec::new(),
                    )?;
                }
            }
        }
        Ok(())
    }
    fn relationship<'a>(
        capability: &'a AiGraphqlQueryCapability,
        entity: &str,
        name: &str,
    ) -> Result<(&'a str, &'a SchemaField), AiError> {
        let entity = semantic_entity(&capability.semantic_catalog, entity)?;
        let relation = entity
            .fields
            .iter()
            .find(|field| {
                field.field_name == name && capability.field_visible(&entity.entity_name, field)
            })
            .and_then(|field| field.relationship.as_ref())
            .ok_or_else(|| input_error("query relationship is unknown"))?;
        Ok((
            &relation.target,
            capability.schema.object_field(&entity.entity_name, name)?,
        ))
    }
    fn nested(
        capability: &AiGraphqlQueryCapability,
        entity: &str,
        value: &Value,
        depth: u8,
    ) -> Result<(), PlanCompileError> {
        let Some(relations) = value.get("relationships").and_then(Value::as_object) else {
            return Ok(());
        };
        if depth >= capability.limits.maximum_depth && !relations.is_empty() {
            return Err(PlanCompileError::invalid_input(
                AiGraphqlQueryPlanFailureCode::RelationshipDepthExceeded,
                "query relationship depth exceeded",
            ));
        }
        for (name, plan) in relations {
            let (target, field) = relationship(capability, entity, name)?;
            arguments(capability, &field.arguments, plan.get("arguments"))?;
            nested(capability, target, plan, depth + 1)?;
        }
        Ok(())
    }
    let root = capability
        .schema
        .operation_root_field(capability.operation.kind, &capability.operation.field_name)?;
    arguments(capability, &root.arguments, plan.get("arguments"))?;
    if let QueryOutput::Entity { entity, .. } = &capability.output {
        nested(capability, entity, plan, 0)?;
        if let Some(paths) = plan.get("relationshipArguments").and_then(Value::as_object) {
            for (path, values) in paths {
                let mut current = entity.as_str();
                let components = path.split('.').collect::<Vec<_>>();
                if components.len() > capability.limits.maximum_depth as usize {
                    return Err(PlanCompileError::invalid_input(
                        AiGraphqlQueryPlanFailureCode::RelationshipDepthExceeded,
                        "query relationship depth exceeded",
                    ));
                }
                for (index, name) in components.iter().enumerate() {
                    let (target, field) = relationship(capability, current, name)?;
                    if index + 1 == components.len() {
                        arguments(capability, &field.arguments, Some(values))?;
                    }
                    current = target;
                }
            }
        }
    }
    Ok(())
}

pub(super) fn scalar_input_schema(name: &str, limits: AiGraphqlQueryCapabilityLimits) -> Value {
    match name {
        "Boolean" => json!({ "type": "boolean" }),
        "Int" => json!({
            "type": "integer",
            "minimum": i32::MIN,
            "maximum": i32::MAX,
        }),
        "Float" => json!({ "type": "number" }),
        _ => json!({
            "type": "string",
            "maxLength": limits.maximum_string_bytes,
        }),
    }
}

pub(super) fn nullable_schema(schema: Value, nullable: bool) -> Value {
    if !nullable {
        return schema;
    }
    json!({ "anyOf": [schema, { "type": "null" }] })
}

pub(super) fn bounded_integer_schema(minimum: i64, maximum: i64) -> Value {
    json!({ "type": "integer", "minimum": minimum, "maximum": maximum })
}

pub(super) fn insert_description(
    value: &mut Value,
    description: Option<&str>,
) -> Result<(), AiError> {
    let Some(description) = description else {
        return Ok(());
    };
    if description.is_empty()
        || description.len() > MAXIMUM_DESCRIPTION_BYTES
        || description
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err(configuration_error("query input description is invalid"));
    }
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "description".to_owned(),
            Value::String(description.to_owned()),
        );
    }
    Ok(())
}

pub(super) fn render_type_ref(value: &GraphqlSemanticTypeRef) -> String {
    match value {
        GraphqlSemanticTypeRef::Named { name, nullable, .. } => {
            format!("{name}{}", if *nullable { "" } else { "!" })
        }
        GraphqlSemanticTypeRef::List { nullable, item, .. } => format!(
            "[{}]{}",
            render_type_ref(item),
            if *nullable { "" } else { "!" }
        ),
    }
}

pub(super) fn named_type(graphql_type: &str) -> Result<&str, AiError> {
    let mut value = graphql_type.trim();
    if let Some(stripped) = value.strip_suffix('!') {
        value = stripped.trim();
    }
    while let Some(item) = value
        .strip_prefix('[')
        .and_then(|item| item.strip_suffix(']'))
    {
        value = item.trim();
        if let Some(stripped) = value.strip_suffix('!') {
            value = stripped.trim();
        }
    }
    validate_graphql_name(value)?;
    Ok(value)
}

pub(super) fn list_item_type(graphql_type: &str) -> Option<&str> {
    let mut value = graphql_type.trim();
    if let Some(stripped) = value.strip_suffix('!') {
        value = stripped.trim();
    }
    value.strip_prefix('[')?.strip_suffix(']').map(str::trim)
}

pub(super) fn is_non_null(graphql_type: &str) -> bool {
    graphql_type.trim().ends_with('!')
}

pub(super) fn validate_graphql_name(value: &str) -> Result<(), AiError> {
    let mut bytes = value.bytes();
    let Some(first) = bytes.next() else {
        return Err(configuration_error("GraphQL name is empty"));
    };
    if !(first == b'_' || first.is_ascii_alphabetic())
        || !bytes.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
    {
        return Err(configuration_error("GraphQL name is invalid"));
    }
    Ok(())
}

pub(super) fn validate_public_token(value: &str, label: &str) -> Result<(), AiError> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(configuration_error(format!("{label} is invalid")));
    }
    Ok(())
}

pub(super) fn validate_limits(limits: AiGraphqlQueryCapabilityLimits) -> Result<(), AiError> {
    AiGraphqlQueryCapabilityLimits::new(
        limits.maximum_depth,
        limits.maximum_selected_fields,
        limits.maximum_arguments,
        limits.maximum_input_depth,
        limits.maximum_string_bytes,
        limits.maximum_list_items,
        limits.maximum_result_records,
        limits.maximum_result_bytes,
        limits.maximum_capabilities,
        limits.maximum_schema_bytes,
    )
    .map(|_| ())
}

pub(super) fn stable_capability_id(subgraph_id: &str, field_name: &str) -> String {
    let identity = format!("{subgraph_id}\0query\0{field_name}\0automatic-v1");
    let hash = hex::encode(Sha256::digest(identity.as_bytes()));
    format!(
        "{}.query.{}.auto-{}",
        subgraph_id.to_ascii_lowercase(),
        field_name.to_ascii_lowercase(),
        &hash[..16]
    )
}

pub(super) fn stable_mutation_capability_id(subgraph_id: &str, field_name: &str) -> String {
    let identity = format!("{subgraph_id}\0mutation\0{field_name}\0classified-v1");
    let hash = hex::encode(Sha256::digest(identity.as_bytes()));
    format!(
        "{}.mutation.{}.classified-{}",
        subgraph_id.to_ascii_lowercase(),
        field_name.to_ascii_lowercase(),
        &hash[..16]
    )
}

pub(super) fn stable_subscription_capability_id(subgraph_id: &str, field_name: &str) -> String {
    let identity = format!("{subgraph_id}\0subscription\0{field_name}\0bounded-v1");
    let hash = hex::encode(Sha256::digest(identity.as_bytes()));
    format!(
        "{}.subscription.{}.bounded-{}",
        subgraph_id.to_ascii_lowercase(),
        field_name.to_ascii_lowercase(),
        &hash[..16]
    )
}

pub(super) fn find_case_insensitive<'a, T>(
    values: &'a BTreeMap<String, T>,
    expected: &str,
) -> Result<&'a String, AiError> {
    let mut matches = values
        .keys()
        .filter(|name| name.eq_ignore_ascii_case(expected));
    let value = matches
        .next()
        .ok_or_else(|| configuration_error("required generated result field is missing"))?;
    if matches.next().is_some() {
        return Err(configuration_error("generated result field is ambiguous"));
    }
    Ok(value)
}

pub(super) fn classification(value: GraphqlSemanticClassification) -> DataClassification {
    match value {
        GraphqlSemanticClassification::Public => DataClassification::Public,
        GraphqlSemanticClassification::Internal => DataClassification::Internal,
        GraphqlSemanticClassification::Confidential => DataClassification::Confidential,
        GraphqlSemanticClassification::Restricted => DataClassification::Restricted,
        GraphqlSemanticClassification::Secret => DataClassification::Secret,
        _ => DataClassification::Secret,
    }
}

pub(super) fn maximum_classification(shape: &AiDisclosureShape) -> DataClassification {
    match shape {
        AiDisclosureShape::Scalar { rule } => rule.classification,
        AiDisclosureShape::Object { rule, fields } => fields
            .values()
            .map(maximum_classification)
            .chain([rule.classification])
            .max()
            .unwrap_or(rule.classification),
        AiDisclosureShape::List { rule, item, .. } => {
            rule.classification.max(maximum_classification(item))
        }
    }
}

pub(super) fn tighten_disclosure_root(shape: &mut AiDisclosureShape, floor: DataClassification) {
    let rule = match shape {
        AiDisclosureShape::Scalar { rule }
        | AiDisclosureShape::Object { rule, .. }
        | AiDisclosureShape::List { rule, .. } => rule,
    };
    rule.classification = rule.classification.max(floor);
}

/// The one argument-free field of `fields` named `name` in any field case,
/// with type `ty` when given.
pub(super) fn unique_case_insensitive_field<'a>(
    fields: &'a BTreeMap<String, SchemaField>,
    name: &str,
    ty: Option<&str>,
) -> Option<(String, &'a SchemaField)> {
    let mut matching = fields
        .iter()
        .filter(|(candidate, _)| candidate.eq_ignore_ascii_case(name));
    let (found, field) = matching.next()?;
    (matching.next().is_none() && field.arguments.is_empty() && ty.is_none_or(|ty| field.ty == ty))
        .then(|| (found.clone(), field))
}

pub(super) struct CapabilitySchemaBytes {
    closed: Vec<u8>,
    compact: Vec<u8>,
}

impl CapabilitySchemaBytes {
    pub(super) fn new(closed: &Value, compact: &Value) -> Self {
        let encode = |schema| {
            serde_json::to_vec(&CanonicalJson(schema)).expect("plan schema always serializes")
        };
        Self {
            closed: encode(closed),
            compact: encode(compact),
        }
    }

    pub(super) fn fingerprint(&self, envelope: Value) -> String {
        hex::encode(Sha256::digest(self.envelope_bytes(envelope)))
    }

    pub(super) fn envelope_bytes(&self, mut envelope: Value) -> Vec<u8> {
        const CLOSED: &str = "argument_schema";
        const COMPACT: &str = "compact_argument_schema";
        let object = envelope
            .as_object_mut()
            .expect("capability fingerprint envelope is an object");
        // Reserve both keys in the sorted envelope and write the previously
        // encoded schema values at those positions.
        object.insert(CLOSED.into(), Value::Null);
        object.insert(COMPACT.into(), Value::Null);
        let mut entries = object.iter().collect::<Vec<_>>();
        entries.sort_unstable_by_key(|(key, _)| *key);
        let mut bytes = Vec::with_capacity(self.closed.len() + self.compact.len() + 1024);
        bytes.push(b'{');
        for (index, (key, value)) in entries.into_iter().enumerate() {
            if index != 0 {
                bytes.push(b',');
            }
            serde_json::to_writer(&mut bytes, key).expect("JSON key always serializes");
            bytes.push(b':');
            match key.as_str() {
                CLOSED => bytes.extend_from_slice(&self.closed),
                COMPACT => bytes.extend_from_slice(&self.compact),
                _ => serde_json::to_writer(&mut bytes, &CanonicalJson(value))
                    .expect("fingerprint value always serializes"),
            }
        }
        bytes.push(b'}');
        bytes
    }
}

pub(super) fn sha256_json<T: Serialize>(value: &T) -> String {
    hex::encode(Sha256::digest(canonical_json_bytes(value)))
}

pub(super) fn configuration_error(message: impl Into<String>) -> AiError {
    AiError::InvalidConfiguration(message.into())
}

pub(super) fn input_error(message: impl Into<String>) -> AiError {
    AiError::InvalidInput(message.into())
}
