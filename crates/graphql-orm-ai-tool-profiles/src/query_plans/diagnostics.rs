//! Host-only capability diagnostics, exclusion records, and input capability admission.

use std::collections::BTreeSet;

use graphql_orm_operation_catalog::{
    GraphqlOperationKind, GraphqlSemanticCatalog, GraphqlSemanticClassification,
    GraphqlSemanticExport, GraphqlSemanticOperationDescriptor,
};
use serde_json::Value;

use crate::{AiError, canonical_json::json_byte_len};

use super::*;

/// Host-only reason that one generated capability is not offered.
///
/// Returned only by catalogue compilation. This type has no serde export;
/// Debug formatting redacts coordinates. Do not log these diagnostics or send
/// them to a model. Supply the required values through a host-authored path.
#[derive(Clone, Eq, PartialEq)]
pub struct AiGraphqlCapabilityDiagnostic {
    /// Root kind of the omitted capability.
    pub operation_kind: GraphqlOperationKind,
    /// Exact root coordinate of the omitted capability.
    pub field_name: String,
    /// Exact generated input identity requiring a host-supplied value.
    pub input_type: String,
    /// Exact undisclosed member requiring a host-supplied value.
    pub member: String,
}

impl std::fmt::Debug for AiGraphqlCapabilityDiagnostic {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiGraphqlCapabilityDiagnostic")
            .finish_non_exhaustive()
    }
}

/// Why one root was left out of a compiled capability catalogue.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum AiGraphqlCapabilityExclusionReason {
    /// The root's compact provider schema is larger than the fixed
    /// provider-contract ceiling for one capability.
    ProviderSchemaTooLarge,
}

/// One root left out of a catalogue while the rest of its target compiled.
///
/// An excluded root is absent from the catalogue and its fingerprint: it is
/// never registered, indexed, discovered, or executable as a generated
/// capability. The value holds public schema names and sizes only, so a host
/// may log it. Report exclusions to operators at startup: nothing else tells
/// them that a root the schema exposes is unavailable to the model.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AiGraphqlCapabilityExclusion {
    pub(super) operation_kind: GraphqlOperationKind,
    pub(super) field_name: String,
    pub(super) reason: AiGraphqlCapabilityExclusionReason,
    pub(super) schema_bytes: usize,
    pub(super) maximum_schema_bytes: usize,
}

impl AiGraphqlCapabilityExclusion {
    /// Root kind of the excluded capability.
    pub const fn operation_kind(&self) -> GraphqlOperationKind {
        self.operation_kind
    }

    /// Public root field of the excluded capability.
    pub fn field_name(&self) -> &str {
        &self.field_name
    }

    /// Why the root was excluded.
    pub const fn reason(&self) -> AiGraphqlCapabilityExclusionReason {
        self.reason
    }

    /// Serialized size of the compact schema that was refused.
    pub const fn schema_bytes(&self) -> usize {
        self.schema_bytes
    }

    /// Ceiling the compact schema exceeded.
    pub const fn maximum_schema_bytes(&self) -> usize {
        self.maximum_schema_bytes
    }
}

impl std::fmt::Display for AiGraphqlCapabilityExclusion {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "generated capability for root `{}` was excluded: its compact schema is {} bytes and the provider contract allows {}",
            self.field_name, self.schema_bytes, self.maximum_schema_bytes
        )
    }
}

/// Outcome of compiling one admitted root.
pub(super) enum CompiledCapability {
    Included(Box<AiGraphqlQueryCapability>),
    Excluded(AiGraphqlCapabilityExclusion),
}

/// Returns the exclusion for a compact schema above the provider ceiling.
pub(super) fn oversized_provider_schema(
    operation: &GraphqlSemanticOperationDescriptor,
    compact_schema: &Value,
) -> Result<Option<AiGraphqlCapabilityExclusion>, AiError> {
    let schema_bytes = json_byte_len(compact_schema)
        .map_err(|_| configuration_error("compact capability schema cannot be serialized"))?;
    let maximum_schema_bytes = maximum_provider_schema_bytes();
    Ok(
        (schema_bytes > maximum_schema_bytes).then(|| AiGraphqlCapabilityExclusion {
            operation_kind: operation.kind,
            field_name: operation.field_name.clone(),
            reason: AiGraphqlCapabilityExclusionReason::ProviderSchemaTooLarge,
            schema_bytes,
            maximum_schema_bytes,
        }),
    )
}

// Follow only fields that the closed plan schema actually offers. A hidden
// optional container cannot make an otherwise usable root require its children.
pub(super) fn offered_input_types(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    roots: impl IntoIterator<Item = String>,
) -> Result<BTreeSet<String>, AiError> {
    let mut pending = roots.into_iter().collect::<Vec<_>>();
    let mut visited = BTreeSet::new();
    while let Some(ty) = pending.pop() {
        let name = named_type(&ty)?;
        let Some(SchemaType::InputObject(fields)) = schema.types.get(name) else {
            continue;
        };
        if !visited.insert(name.to_owned()) {
            continue;
        }
        let offered = restrict_input_fields(schema, catalog, name, fields)?;
        pending.extend(offered.values().map(|field| field.ty.clone()));
    }
    Ok(visited)
}

pub(super) fn admit_input_capabilities<'a>(
    schema: &FinishedSchema,
    catalog: &GraphqlSemanticCatalog,
    operations: Vec<&'a GraphqlSemanticOperationDescriptor>,
    limits: AiGraphqlQueryCapabilityLimits,
    options: &AiGraphqlQueryCapabilityOptions,
) -> Result<
    (
        Vec<&'a GraphqlSemanticOperationDescriptor>,
        Vec<AiGraphqlCapabilityDiagnostic>,
    ),
    AiError,
> {
    let binding = schema.custom_input_binding(catalog)?;
    let mut admitted = Vec::new();
    let mut diagnostics = Vec::new();
    for operation in operations {
        let root = schema.operation_root_field(operation.kind, &operation.field_name)?;
        validate_operation_against_schema(operation, root, operation.kind)?;
        let mut inputs = offered_input_types(
            schema,
            catalog,
            operation
                .arguments
                .iter()
                .map(|argument| render_type_ref(&argument.type_ref)),
        )?;
        if options.maximum_relationship_argument_depth > 0
            && let QueryOutput::Entity { entity, .. } =
                resolve_query_output(schema, catalog, operation, &root.ty, limits)?
        {
            let mut pending = vec![(entity, 0)];
            let mut visited = BTreeSet::new();
            while let Some((name, depth)) = pending.pop() {
                if depth >= options.maximum_relationship_argument_depth
                    || !visited.insert((name.clone(), depth))
                {
                    continue;
                }
                let entity = semantic_entity(catalog, &name)?;
                for field in &entity.fields {
                    if !schema.field_visible(&name, field)
                        || !field.selectable
                        || field.export != GraphqlSemanticExport::Exportable
                        || field.classification == GraphqlSemanticClassification::Secret
                    {
                        continue;
                    }
                    if let Some(relationship) = &field.relationship {
                        inputs.extend(offered_input_types(
                            schema,
                            catalog,
                            relationship
                                .arguments
                                .iter()
                                .map(|argument| render_type_ref(&argument.type_ref)),
                        )?);
                        pending.push((relationship.target.clone(), depth + 1));
                    }
                }
            }
        }
        let diagnostic_start = diagnostics.len();
        let mut required_members = Vec::new();
        let input_owners = inputs
            .iter()
            .map(|input| {
                (
                    input,
                    canonical_generated_owners(schema, catalog, &binding, input),
                )
            })
            .collect::<Vec<_>>();
        for (input, owners) in &input_owners {
            for (entity, _) in owners {
                required_members.extend(
                    entity
                        .generated_input_members
                        .iter()
                        .enumerate()
                        .filter(|(_, member)| member.required && member.input_type == **input)
                        .map(|(index, member)| (&entity.entity_name, index, member)),
                );
            }
        }
        // Preserve the diagnostic ordering of the canonical entity and member lists.
        required_members.sort_by_key(|&(entity_name, index, _)| (entity_name, index));
        diagnostics.extend(required_members.into_iter().map(|(_, _, member)| {
            AiGraphqlCapabilityDiagnostic {
                operation_kind: operation.kind,
                field_name: operation.field_name.clone(),
                input_type: member.input_type.clone(),
                member: member.field_name.clone(),
            }
        }));
        for (input, owners) in input_owners {
            let Some(SchemaType::InputObject(fields)) = schema.types.get(input) else {
                continue;
            };
            for (entity, _) in owners {
                for (name, field) in fields {
                    if is_non_null(&field.ty)
                        && !field.has_default
                        && entity.fields.iter().any(|semantic| {
                            semantic.field_name == *name
                                && (!schema.field_visible(&entity.entity_name, semantic)
                                    || semantic.export != GraphqlSemanticExport::Exportable
                                    || semantic.classification
                                        == GraphqlSemanticClassification::Secret)
                        })
                        && !diagnostics[diagnostic_start..].iter().any(|diagnostic| {
                            diagnostic.input_type == *input && diagnostic.member == *name
                        })
                    {
                        diagnostics.push(AiGraphqlCapabilityDiagnostic {
                            operation_kind: operation.kind,
                            field_name: operation.field_name.clone(),
                            input_type: input.clone(),
                            member: name.clone(),
                        });
                    }
                }
            }
        }
        if diagnostics.len() == diagnostic_start {
            admitted.push(operation);
        }
    }
    Ok((admitted, diagnostics))
}
