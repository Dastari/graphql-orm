//! Compact deduplicated wire encoding for [`GraphqlSemanticCatalog`] router
//! extensions.
//!
//! Large schemas repeat filter input grammars, GraphQL type references,
//! standard arguments, and descriptions across hundreds of entities and
//! operations. This module interns those shared structures into bounded tables
//! while preserving the exact logical [`GraphqlSemanticCatalog`] value and its
//! canonical fingerprint.

use std::collections::{BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use super::{
    AiMutationExecutionPolicy, GRAPHQL_SEMANTIC_CATALOG_VERSION, GeneratedGraphqlOperationCategory,
    GraphqlAggregateOperator, GraphqlAggregateValueKind, GraphqlEntitySemanticMetadata,
    GraphqlOperationKind, GraphqlRecordVersionMetadata, GraphqlSemanticArgumentDescriptor,
    GraphqlSemanticCatalog, GraphqlSemanticClassification, GraphqlSemanticCollectionBound,
    GraphqlSemanticError, GraphqlSemanticExport, GraphqlSemanticFieldMetadata,
    GraphqlSemanticFilterInputMetadata, GraphqlSemanticOperationDescriptor,
    GraphqlSemanticOperationSource, GraphqlSemanticRelationshipCardinality,
    GraphqlSemanticRelationshipDescriptor, GraphqlSemanticResultDisclosure, GraphqlSemanticTypeRef,
    GraphqlSubscriptionObservationDescriptor, MAXIMUM_ARGUMENTS, MAXIMUM_ENTITIES,
    MAXIMUM_FIELDS_PER_ENTITY, MAXIMUM_OPERATIONS,
};

pub(super) const COMPACT_ENCODING_V1: &str = "compact-v1";
pub(super) const INLINE_EXTENSION_PAYLOAD_THRESHOLD_BYTES: usize = 1024 * 1024;

const MAXIMUM_COMPACT_STRINGS: usize = 65_536;
const MAXIMUM_COMPACT_TYPE_REFS: usize = 16_384;
const MAXIMUM_COMPACT_FILTER_INPUTS: usize = 4_096;
const MAXIMUM_COMPACT_ARGUMENTS: usize = 32_768;
const MAXIMUM_COMPACT_TOTAL_FIELDS: usize = 131_072;
const MAXIMUM_COMPACT_TOTAL_ARGUMENTS: usize = 262_144;

const fn default_true() -> bool {
    true
}

const fn is_true(value: &bool) -> bool {
    *value
}

const fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CompactSemanticCatalog {
    version: u16,
    encoding: String,
    strings: Vec<String>,
    type_refs: Vec<GraphqlSemanticTypeRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    filter_inputs: Vec<GraphqlSemanticFilterInputMetadata>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    arguments: Vec<CompactArgument>,
    entities: Vec<CompactEntity>,
    operations: Vec<CompactOperation>,
    fingerprint: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CompactArgument {
    n: usize,
    d: usize,
    t: usize,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CompactRelationship {
    t: usize,
    c: GraphqlSemanticRelationshipCardinality,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    a: Vec<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    b: Option<GraphqlSemanticCollectionBound>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CompactField {
    n: usize,
    d: usize,
    t: usize,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    s: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fi: Option<usize>,
    #[serde(default, skip_serializing_if = "is_false")]
    so: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    gr: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ao: Vec<GraphqlAggregateOperator>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    av: Option<GraphqlAggregateValueKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    r: Option<CompactRelationship>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cl: Option<GraphqlSemanticClassification>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ex: Option<GraphqlSemanticExport>,
    #[serde(default, skip_serializing_if = "is_false")]
    fp: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CompactEntity {
    n: usize,
    d: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cl: Option<GraphqlSemanticClassification>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    f: Vec<CompactField>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    l: Vec<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rv: Option<GraphqlRecordVersionMetadata>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CompactOperation {
    k: GraphqlOperationKind,
    n: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    s: Option<GraphqlSemanticOperationSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gc: Option<GeneratedGraphqlOperationCategory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ge: Option<usize>,
    d: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    a: Vec<usize>,
    rt: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rd: Option<GraphqlSemanticResultDisclosure>,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    e: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    ap: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    me: Option<AiMutationExecutionPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    so: Option<GraphqlSubscriptionObservationDescriptor>,
}

struct CompactEncoder {
    strings: Vec<String>,
    string_index: HashMap<String, usize>,
    type_refs: Vec<GraphqlSemanticTypeRef>,
    type_ref_index: HashMap<String, usize>,
    filter_inputs: Vec<GraphqlSemanticFilterInputMetadata>,
    filter_input_index: HashMap<String, usize>,
    arguments: Vec<CompactArgument>,
    argument_index: HashMap<(usize, usize, usize), usize>,
}

impl CompactEncoder {
    fn new() -> Self {
        Self {
            strings: Vec::new(),
            string_index: HashMap::new(),
            type_refs: Vec::new(),
            type_ref_index: HashMap::new(),
            filter_inputs: Vec::new(),
            filter_input_index: HashMap::new(),
            arguments: Vec::new(),
            argument_index: HashMap::new(),
        }
    }

    fn intern_string(&mut self, value: &str) -> usize {
        if let Some(&index) = self.string_index.get(value) {
            return index;
        }
        let index = self.strings.len();
        let owned = value.to_owned();
        self.strings.push(owned.clone());
        self.string_index.insert(owned, index);
        index
    }

    fn intern_type_ref(
        &mut self,
        value: &GraphqlSemanticTypeRef,
    ) -> Result<usize, GraphqlSemanticError> {
        let key = serde_json::to_string(value)
            .map_err(|_| GraphqlSemanticError::new("semantic catalogue encoding failed"))?;
        if let Some(&index) = self.type_ref_index.get(&key) {
            return Ok(index);
        }
        let index = self.type_refs.len();
        self.type_refs.push(value.clone());
        self.type_ref_index.insert(key, index);
        Ok(index)
    }

    fn intern_filter_input(
        &mut self,
        value: &GraphqlSemanticFilterInputMetadata,
    ) -> Result<usize, GraphqlSemanticError> {
        let key = serde_json::to_string(value)
            .map_err(|_| GraphqlSemanticError::new("semantic catalogue encoding failed"))?;
        if let Some(&index) = self.filter_input_index.get(&key) {
            return Ok(index);
        }
        let index = self.filter_inputs.len();
        self.filter_inputs.push(value.clone());
        self.filter_input_index.insert(key, index);
        Ok(index)
    }

    fn intern_argument(
        &mut self,
        argument: &GraphqlSemanticArgumentDescriptor,
    ) -> Result<usize, GraphqlSemanticError> {
        let n = self.intern_string(&argument.graphql_name);
        let d = self.intern_string(&argument.description);
        let t = self.intern_type_ref(&argument.type_ref)?;
        let key = (n, d, t);
        if let Some(&index) = self.argument_index.get(&key) {
            return Ok(index);
        }
        let index = self.arguments.len();
        self.arguments.push(CompactArgument { n, d, t });
        self.argument_index.insert(key, index);
        Ok(index)
    }
}

struct BoundedByteCounter {
    written: usize,
    limit: usize,
    exceeded: bool,
}

impl std::io::Write for BoundedByteCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let Some(next) = self.written.checked_add(buf.len()) else {
            self.exceeded = true;
            return Err(std::io::Error::other("byte threshold exceeded"));
        };
        if next > self.limit {
            self.exceeded = true;
            return Err(std::io::Error::other("byte threshold exceeded"));
        }
        self.written = next;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(super) fn inline_fits_threshold(
    catalog: &GraphqlSemanticCatalog,
    limit: usize,
) -> Result<bool, GraphqlSemanticError> {
    let mut counter = BoundedByteCounter {
        written: 0,
        limit,
        exceeded: false,
    };
    match serde_json::to_writer(&mut counter, catalog) {
        Ok(()) => Ok(true),
        Err(_) if counter.exceeded => Ok(false),
        Err(_) => Err(GraphqlSemanticError::new(
            "semantic catalogue encoding failed",
        )),
    }
}

pub(super) fn encode(
    catalog: &GraphqlSemanticCatalog,
) -> Result<serde_json::Value, GraphqlSemanticError> {
    let mut encoder = CompactEncoder::new();

    let mut entities = Vec::with_capacity(catalog.entities.len());
    for entity in &catalog.entities {
        let n = encoder.intern_string(&entity.entity_name);
        let d = encoder.intern_string(&entity.description);
        let mut fields = Vec::with_capacity(entity.fields.len());
        for field in &entity.fields {
            let fn_idx = encoder.intern_string(&field.field_name);
            let fd_idx = encoder.intern_string(&field.description);
            let ft_idx = encoder.intern_type_ref(&field.type_ref)?;
            let fi = field
                .filter_input
                .as_ref()
                .map(|input| encoder.intern_filter_input(input))
                .transpose()?;
            let r = match &field.relationship {
                Some(relationship) => {
                    let rt = encoder.intern_string(&relationship.target);
                    let mut args = Vec::with_capacity(relationship.arguments.len());
                    for argument in &relationship.arguments {
                        args.push(encoder.intern_argument(argument)?);
                    }
                    Some(CompactRelationship {
                        t: rt,
                        c: relationship.cardinality,
                        a: args,
                        b: relationship.collection_bound.clone(),
                    })
                }
                None => None,
            };
            fields.push(CompactField {
                n: fn_idx,
                d: fd_idx,
                t: ft_idx,
                s: field.selectable,
                fi,
                so: field.sortable,
                gr: field.groupable,
                ao: field.aggregate_operators.clone(),
                av: field.aggregate_value_kind,
                r,
                cl: (field.classification != entity.default_classification)
                    .then_some(field.classification),
                ex: (field.export != GraphqlSemanticExport::Exportable).then_some(field.export),
                fp: field.has_field_policy,
            });
        }
        let l = entity
            .label_fields
            .iter()
            .map(|label| encoder.intern_string(label))
            .collect();
        entities.push(CompactEntity {
            n,
            d,
            cl: (entity.default_classification != GraphqlSemanticClassification::Internal)
                .then_some(entity.default_classification),
            f: fields,
            l,
            rv: entity.record_version.clone(),
        });
    }

    let mut operations = Vec::with_capacity(catalog.operations.len());
    for operation in &catalog.operations {
        let n = encoder.intern_string(&operation.field_name);
        let ge = operation
            .generated_entity_name
            .as_deref()
            .map(|name| encoder.intern_string(name));
        let d = encoder.intern_string(&operation.description);
        let mut a = Vec::with_capacity(operation.arguments.len());
        for argument in &operation.arguments {
            a.push(encoder.intern_argument(argument)?);
        }
        let rt = encoder.intern_type_ref(&operation.result_type)?;
        operations.push(CompactOperation {
            k: operation.kind,
            n,
            s: (operation.source != GraphqlSemanticOperationSource::Generated)
                .then_some(operation.source),
            gc: operation.generated_category,
            ge,
            d,
            a,
            rt,
            rd: operation.result_disclosure,
            e: operation.is_exposed,
            ap: operation.has_authorization_policy,
            me: operation.ai_mutation_execution,
            so: operation.subscription_observation.clone(),
        });
    }

    let compact = CompactSemanticCatalog {
        version: catalog.version,
        encoding: COMPACT_ENCODING_V1.to_owned(),
        strings: encoder.strings,
        type_refs: encoder.type_refs,
        filter_inputs: encoder.filter_inputs,
        arguments: encoder.arguments,
        entities,
        operations,
        fingerprint: catalog.fingerprint.clone(),
    };
    serde_json::to_value(compact)
        .map_err(|_| GraphqlSemanticError::new("semantic catalogue encoding failed"))
}

pub(super) fn decode(
    payload: serde_json::Value,
) -> Result<GraphqlSemanticCatalog, GraphqlSemanticError> {
    let invalid = || GraphqlSemanticError::new("semantic catalogue payload is invalid");
    let compact: CompactSemanticCatalog = serde_json::from_value(payload).map_err(|_| invalid())?;
    if compact.version != GRAPHQL_SEMANTIC_CATALOG_VERSION {
        return Err(GraphqlSemanticError::new(
            "semantic catalogue version is unsupported",
        ));
    }
    if compact.encoding != COMPACT_ENCODING_V1 {
        return Err(invalid());
    }
    if compact.entities.len() > MAXIMUM_ENTITIES
        || compact.operations.len() > MAXIMUM_OPERATIONS
        || compact.strings.len() > MAXIMUM_COMPACT_STRINGS
        || compact.type_refs.len() > MAXIMUM_COMPACT_TYPE_REFS
        || compact.filter_inputs.len() > MAXIMUM_COMPACT_FILTER_INPUTS
        || compact.arguments.len() > MAXIMUM_COMPACT_ARGUMENTS
    {
        return Err(GraphqlSemanticError::new("semantic catalogue is too large"));
    }

    for type_ref in &compact.type_refs {
        type_ref.validate(0)?;
    }
    let mut filter_operator_lists = Vec::with_capacity(compact.filter_inputs.len());
    for filter_input in &compact.filter_inputs {
        filter_input.validate()?;
        let meanings = filter_input
            .operators
            .iter()
            .map(|operator| operator.operator)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        filter_operator_lists.push(meanings);
    }

    let mut arguments = Vec::with_capacity(compact.arguments.len());
    for argument in &compact.arguments {
        let graphql_name = compact.strings.get(argument.n).ok_or_else(invalid)?.clone();
        let description = compact.strings.get(argument.d).ok_or_else(invalid)?.clone();
        let type_ref = compact
            .type_refs
            .get(argument.t)
            .ok_or_else(invalid)?
            .clone();
        arguments.push(GraphqlSemanticArgumentDescriptor {
            graphql_name,
            description,
            type_ref,
        });
    }

    let mut total_fields = 0_usize;
    let mut total_arguments = 0_usize;
    let mut entities = Vec::with_capacity(compact.entities.len());
    for entity in compact.entities {
        if entity.f.len() > MAXIMUM_FIELDS_PER_ENTITY {
            return Err(GraphqlSemanticError::new(
                "semantic entity has too many fields",
            ));
        }
        total_fields = total_fields.saturating_add(entity.f.len());
        if total_fields > MAXIMUM_COMPACT_TOTAL_FIELDS {
            return Err(GraphqlSemanticError::new("semantic catalogue is too large"));
        }
        let entity_name = compact.strings.get(entity.n).ok_or_else(invalid)?.clone();
        let description = compact.strings.get(entity.d).ok_or_else(invalid)?.clone();
        let default_classification = entity.cl.unwrap_or(GraphqlSemanticClassification::Internal);
        let mut fields = Vec::with_capacity(entity.f.len());
        for field in entity.f {
            let field_name = compact.strings.get(field.n).ok_or_else(invalid)?.clone();
            let field_description = compact.strings.get(field.d).ok_or_else(invalid)?.clone();
            let type_ref = compact.type_refs.get(field.t).ok_or_else(invalid)?.clone();
            let (filter_operators, filter_input) = match field.fi {
                Some(index) => {
                    let input = compact
                        .filter_inputs
                        .get(index)
                        .ok_or_else(invalid)?
                        .clone();
                    let operators = filter_operator_lists
                        .get(index)
                        .ok_or_else(invalid)?
                        .clone();
                    (operators, Some(input))
                }
                None => (Vec::new(), None),
            };
            let relationship = match field.r {
                Some(relationship) => {
                    if relationship.a.len() > MAXIMUM_ARGUMENTS {
                        return Err(GraphqlSemanticError::new(
                            "semantic relationship is invalid",
                        ));
                    }
                    total_arguments = total_arguments.saturating_add(relationship.a.len());
                    if total_arguments > MAXIMUM_COMPACT_TOTAL_ARGUMENTS {
                        return Err(GraphqlSemanticError::new("semantic catalogue is too large"));
                    }
                    let target = compact
                        .strings
                        .get(relationship.t)
                        .ok_or_else(invalid)?
                        .clone();
                    let mut rel_args = Vec::with_capacity(relationship.a.len());
                    for index in relationship.a {
                        rel_args.push(arguments.get(index).ok_or_else(invalid)?.clone());
                    }
                    Some(GraphqlSemanticRelationshipDescriptor {
                        target,
                        cardinality: relationship.c,
                        arguments: rel_args,
                        collection_bound: relationship.b,
                    })
                }
                None => None,
            };
            fields.push(GraphqlSemanticFieldMetadata {
                field_name,
                description: field_description,
                type_ref,
                selectable: field.s,
                filter_operators,
                filter_input,
                sortable: field.so,
                groupable: field.gr,
                aggregate_operators: field.ao,
                aggregate_value_kind: field.av,
                relationship,
                classification: field.cl.unwrap_or(default_classification),
                export: field.ex.unwrap_or(GraphqlSemanticExport::Exportable),
                has_field_policy: field.fp,
            });
        }
        let mut label_fields = Vec::with_capacity(entity.l.len());
        for index in entity.l {
            label_fields.push(compact.strings.get(index).ok_or_else(invalid)?.clone());
        }
        entities.push(GraphqlEntitySemanticMetadata {
            entity_name,
            description,
            default_classification,
            fields: fields.into_boxed_slice(),
            generated_input_members: Vec::new(),
            label_fields,
            record_version: entity.rv,
        });
    }

    let mut operations = Vec::with_capacity(compact.operations.len());
    for operation in compact.operations {
        if operation.a.len() > MAXIMUM_ARGUMENTS {
            return Err(GraphqlSemanticError::new("semantic operation is invalid"));
        }
        total_arguments = total_arguments.saturating_add(operation.a.len());
        if total_arguments > MAXIMUM_COMPACT_TOTAL_ARGUMENTS {
            return Err(GraphqlSemanticError::new("semantic catalogue is too large"));
        }
        let field_name = compact
            .strings
            .get(operation.n)
            .ok_or_else(invalid)?
            .clone();
        let generated_entity_name = match operation.ge {
            Some(index) => Some(compact.strings.get(index).ok_or_else(invalid)?.clone()),
            None => None,
        };
        let description = compact
            .strings
            .get(operation.d)
            .ok_or_else(invalid)?
            .clone();
        let mut op_args = Vec::with_capacity(operation.a.len());
        for index in operation.a {
            op_args.push(arguments.get(index).ok_or_else(invalid)?.clone());
        }
        let result_type = compact
            .type_refs
            .get(operation.rt)
            .ok_or_else(invalid)?
            .clone();
        let mut descriptor = GraphqlSemanticOperationDescriptor {
            kind: operation.k,
            field_name,
            source: operation
                .s
                .unwrap_or(GraphqlSemanticOperationSource::Generated),
            generated_category: operation.gc,
            generated_entity_name,
            description,
            arguments: op_args,
            result_type,
            result_disclosure: operation.rd,
            is_exposed: operation.e,
            has_authorization_policy: operation.ap,
            ai_mutation_execution: operation.me,
            subscription_observation: operation.so,
            fingerprint: String::new(),
        };
        descriptor.fingerprint = descriptor.compute_fingerprint();
        operations.push(descriptor);
    }

    Ok(GraphqlSemanticCatalog {
        version: compact.version,
        entities,
        operations,
        fingerprint: compact.fingerprint,
    })
}
