//! Compact deduplicated wire encoding for [`GraphqlSemanticCatalog`] router
//! extensions.
//!
//! Large schemas repeat filter input grammars, GraphQL type references,
//! standard arguments, and descriptions across hundreds of entities and
//! operations. This module interns those shared structures into bounded tables
//! while preserving the exact logical [`GraphqlSemanticCatalog`] value and its
//! canonical fingerprint.

use std::collections::{BTreeSet, HashMap};
use std::mem::size_of;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    AiMutationExecutionPolicy, GRAPHQL_SEMANTIC_CATALOG_VERSION,
    GRAPHQL_SEMANTIC_MAXIMUM_LABEL_FIELDS, GeneratedGraphqlOperationCategory,
    GraphqlAggregateOperator, GraphqlAggregateValueKind, GraphqlEntitySemanticMetadata,
    GraphqlOperationKind, GraphqlRecordVersionMetadata, GraphqlScopeMatchingMode,
    GraphqlSemanticArgumentDescriptor, GraphqlSemanticCatalog, GraphqlSemanticClassification,
    GraphqlSemanticCollectionBound, GraphqlSemanticError, GraphqlSemanticExport,
    GraphqlSemanticFieldMetadata, GraphqlSemanticFilterInputMetadata,
    GraphqlSemanticFilterInputOperator, GraphqlSemanticFilterOperandObject,
    GraphqlSemanticFilterOperator, GraphqlSemanticOperationDescriptor,
    GraphqlSemanticOperationSource, GraphqlSemanticRelationshipCardinality,
    GraphqlSemanticRelationshipDescriptor, GraphqlSemanticResultDisclosure, GraphqlSemanticTypeRef,
    GraphqlSubscriptionConditionField, GraphqlSubscriptionObservationDescriptor, MAXIMUM_ARGUMENTS,
    MAXIMUM_ENTITIES, MAXIMUM_FIELDS_PER_ENTITY, MAXIMUM_OPERATIONS,
};

pub(super) const COMPACT_ENCODING_V1: &str = "compact-v1";
pub(super) const INLINE_EXTENSION_PAYLOAD_THRESHOLD_BYTES: usize = 1024 * 1024;

pub(super) const MAXIMUM_COMPACT_STRINGS: usize = 65_536;
pub(super) const MAXIMUM_COMPACT_TYPE_REFS: usize = 16_384;
pub(super) const MAXIMUM_COMPACT_FILTER_INPUTS: usize = 4_096;
pub(super) const MAXIMUM_COMPACT_ARGUMENTS: usize = 32_768;
pub(super) const MAXIMUM_COMPACT_TOTAL_FIELDS: usize = 131_072;
pub(super) const MAXIMUM_COMPACT_TOTAL_ARGUMENTS: usize = 262_144;
/// Upper bound on estimated expanded in-memory bytes materialized from one
/// `compact-v1` payload. Enforced during both encoding and preflight decoding
/// before cloning any referenced strings, type trees, filter grammars, or
/// arguments.
pub(super) const MAXIMUM_COMPACT_EXPANDED_BYTES: usize = 32 * 1024 * 1024;

const COMPACT_ENCODE_LIMIT_ERROR: &str = "semantic catalogue exceeds compact encoding limits";
const COMPACT_DECODE_TOO_LARGE_ERROR: &str = "semantic catalogue is too large";
const COMPACT_EXPANDED_BUDGET_ERROR: &str = "semantic catalogue exceeds expanded memory budget";

const OPERATION_FINGERPRINT_HEX_BYTES: usize = 64;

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
    #[serde(default, skip_serializing_if = "GraphqlScopeMatchingMode::is_exact")]
    scope_matching: GraphqlScopeMatchingMode,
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

#[derive(Clone, Copy)]
struct ExpansionBudget {
    used: usize,
    limit: usize,
    error_message: &'static str,
}

impl ExpansionBudget {
    const fn new(limit: usize, error_message: &'static str) -> Self {
        Self {
            used: 0,
            limit,
            error_message,
        }
    }

    fn charge(&mut self, bytes: usize) -> Result<(), GraphqlSemanticError> {
        let Some(next) = self.used.checked_add(bytes) else {
            return Err(GraphqlSemanticError::new(self.error_message));
        };
        if next > self.limit {
            return Err(GraphqlSemanticError::new(self.error_message));
        }
        self.used = next;
        Ok(())
    }
}

fn checked_add(
    a: usize,
    b: usize,
    error_message: &'static str,
) -> Result<usize, GraphqlSemanticError> {
    a.checked_add(b)
        .ok_or_else(|| GraphqlSemanticError::new(error_message))
}

fn checked_mul(
    a: usize,
    b: usize,
    error_message: &'static str,
) -> Result<usize, GraphqlSemanticError> {
    a.checked_mul(b)
        .ok_or_else(|| GraphqlSemanticError::new(error_message))
}

fn estimate_type_ref_bytes(
    type_ref: &GraphqlSemanticTypeRef,
    error_message: &'static str,
) -> Result<usize, GraphqlSemanticError> {
    let mut total = 0_usize;
    let mut current = type_ref;
    loop {
        total = checked_add(total, size_of::<GraphqlSemanticTypeRef>(), error_message)?;
        match current {
            GraphqlSemanticTypeRef::Named { name, .. } => {
                return checked_add(total, name.len(), error_message);
            }
            GraphqlSemanticTypeRef::List { item, .. } => {
                current = item;
            }
        }
    }
}

fn estimate_argument_bytes(
    name_len: usize,
    description_len: usize,
    type_ref_bytes: usize,
    error_message: &'static str,
) -> Result<usize, GraphqlSemanticError> {
    let bytes = checked_add(
        size_of::<GraphqlSemanticArgumentDescriptor>(),
        name_len,
        error_message,
    )?;
    let bytes = checked_add(bytes, description_len, error_message)?;
    checked_add(bytes, type_ref_bytes, error_message)
}

fn derived_filter_operator_count(input: &GraphqlSemanticFilterInputMetadata) -> usize {
    input
        .operators
        .iter()
        .map(|operator| operator.operator)
        .collect::<BTreeSet<_>>()
        .len()
}

fn estimate_filter_input_bytes(
    input: &GraphqlSemanticFilterInputMetadata,
    derived_operators_len: usize,
    error_message: &'static str,
) -> Result<usize, GraphqlSemanticError> {
    let mut total = size_of::<GraphqlSemanticFilterInputMetadata>();
    total = checked_add(
        total,
        estimate_type_ref_bytes(&input.type_ref, error_message)?,
        error_message,
    )?;
    total = checked_add(
        total,
        estimate_type_ref_bytes(&input.value_type, error_message)?,
        error_message,
    )?;
    for operator in &input.operators {
        total = checked_add(
            total,
            size_of::<GraphqlSemanticFilterInputOperator>(),
            error_message,
        )?;
        total = checked_add(total, operator.graphql_name.len(), error_message)?;
        total = checked_add(
            total,
            estimate_type_ref_bytes(&operator.operand_type, error_message)?,
            error_message,
        )?;
    }
    for object in &input.input_objects {
        total = checked_add(
            total,
            size_of::<GraphqlSemanticFilterOperandObject>(),
            error_message,
        )?;
        total = checked_add(total, object.graphql_name.len(), error_message)?;
        for field in &object.fields {
            let field_type_bytes = estimate_type_ref_bytes(&field.type_ref, error_message)?;
            let field_bytes = estimate_argument_bytes(
                field.graphql_name.len(),
                field.description.len(),
                field_type_bytes,
                error_message,
            )?;
            total = checked_add(total, field_bytes, error_message)?;
        }
    }
    let derived_bytes = checked_mul(
        derived_operators_len,
        size_of::<GraphqlSemanticFilterOperator>(),
        error_message,
    )?;
    checked_add(total, derived_bytes, error_message)
}

fn estimate_record_version_bytes(
    record_version: Option<&GraphqlRecordVersionMetadata>,
    error_message: &'static str,
) -> Result<usize, GraphqlSemanticError> {
    match record_version {
        Some(rv) => checked_add(
            size_of::<GraphqlRecordVersionMetadata>(),
            rv.field.len(),
            error_message,
        ),
        None => Ok(0),
    }
}

fn estimate_collection_bound_bytes(
    bound: Option<&GraphqlSemanticCollectionBound>,
    error_message: &'static str,
) -> Result<usize, GraphqlSemanticError> {
    match bound {
        Some(GraphqlSemanticCollectionBound::Pageable { argument_name }) => checked_add(
            size_of::<GraphqlSemanticCollectionBound>(),
            argument_name.len(),
            error_message,
        ),
        Some(GraphqlSemanticCollectionBound::ServerFixed { .. }) => {
            Ok(size_of::<GraphqlSemanticCollectionBound>())
        }
        None => Ok(0),
    }
}

fn estimate_subscription_observation_bytes(
    observation: Option<&GraphqlSubscriptionObservationDescriptor>,
    error_message: &'static str,
) -> Result<usize, GraphqlSemanticError> {
    let Some(observation) = observation else {
        return Ok(0);
    };
    let mut total = size_of::<GraphqlSubscriptionObservationDescriptor>();
    for field in &observation.condition_fields {
        total = checked_add(
            total,
            size_of::<GraphqlSubscriptionConditionField>(),
            error_message,
        )?;
        total = checked_add(total, field.field_name.len(), error_message)?;
        let ops_bytes = checked_mul(
            field.operators.len(),
            size_of::<GraphqlSemanticFilterOperator>(),
            error_message,
        )?;
        total = checked_add(total, ops_bytes, error_message)?;
    }
    Ok(total)
}

fn validate_table_bounds(
    entities_len: usize,
    operations_len: usize,
    strings_len: usize,
    type_refs_len: usize,
    filter_inputs_len: usize,
    arguments_len: usize,
    error_message: &'static str,
) -> Result<(), GraphqlSemanticError> {
    if entities_len > MAXIMUM_ENTITIES
        || operations_len > MAXIMUM_OPERATIONS
        || strings_len > MAXIMUM_COMPACT_STRINGS
        || type_refs_len > MAXIMUM_COMPACT_TYPE_REFS
        || filter_inputs_len > MAXIMUM_COMPACT_FILTER_INPUTS
        || arguments_len > MAXIMUM_COMPACT_ARGUMENTS
    {
        return Err(GraphqlSemanticError::new(error_message));
    }
    Ok(())
}

fn add_bounded_total(
    total: &mut usize,
    delta: usize,
    limit: usize,
    error_message: &'static str,
) -> Result<(), GraphqlSemanticError> {
    let Some(next) = total.checked_add(delta) else {
        return Err(GraphqlSemanticError::new(error_message));
    };
    if next > limit {
        return Err(GraphqlSemanticError::new(error_message));
    }
    *total = next;
    Ok(())
}

struct CompactEncoder {
    strings: Vec<String>,
    string_index: HashMap<String, usize>,
    type_refs: Vec<GraphqlSemanticTypeRef>,
    type_ref_sizes: Vec<usize>,
    type_ref_index: HashMap<String, usize>,
    filter_inputs: Vec<GraphqlSemanticFilterInputMetadata>,
    filter_input_sizes: Vec<usize>,
    filter_input_index: HashMap<String, usize>,
    arguments: Vec<CompactArgument>,
    argument_sizes: Vec<usize>,
    argument_index: HashMap<(usize, usize, usize), usize>,
}

impl CompactEncoder {
    fn new() -> Self {
        Self {
            strings: Vec::new(),
            string_index: HashMap::new(),
            type_refs: Vec::new(),
            type_ref_sizes: Vec::new(),
            type_ref_index: HashMap::new(),
            filter_inputs: Vec::new(),
            filter_input_sizes: Vec::new(),
            filter_input_index: HashMap::new(),
            arguments: Vec::new(),
            argument_sizes: Vec::new(),
            argument_index: HashMap::new(),
        }
    }

    fn intern_string(&mut self, value: &str) -> Result<usize, GraphqlSemanticError> {
        if let Some(&index) = self.string_index.get(value) {
            return Ok(index);
        }
        if self.strings.len() >= MAXIMUM_COMPACT_STRINGS {
            return Err(GraphqlSemanticError::new(COMPACT_ENCODE_LIMIT_ERROR));
        }
        let index = self.strings.len();
        let owned = value.to_owned();
        self.strings.push(owned.clone());
        self.string_index.insert(owned, index);
        Ok(index)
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
        if self.type_refs.len() >= MAXIMUM_COMPACT_TYPE_REFS {
            return Err(GraphqlSemanticError::new(COMPACT_ENCODE_LIMIT_ERROR));
        }
        let size = estimate_type_ref_bytes(value, COMPACT_ENCODE_LIMIT_ERROR)?;
        let index = self.type_refs.len();
        self.type_refs.push(value.clone());
        self.type_ref_sizes.push(size);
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
        if self.filter_inputs.len() >= MAXIMUM_COMPACT_FILTER_INPUTS {
            return Err(GraphqlSemanticError::new(COMPACT_ENCODE_LIMIT_ERROR));
        }
        let derived_len = derived_filter_operator_count(value);
        let size = estimate_filter_input_bytes(value, derived_len, COMPACT_ENCODE_LIMIT_ERROR)?;
        let index = self.filter_inputs.len();
        self.filter_inputs.push(value.clone());
        self.filter_input_sizes.push(size);
        self.filter_input_index.insert(key, index);
        Ok(index)
    }

    fn intern_argument(
        &mut self,
        argument: &GraphqlSemanticArgumentDescriptor,
    ) -> Result<usize, GraphqlSemanticError> {
        let n = self.intern_string(&argument.graphql_name)?;
        let d = self.intern_string(&argument.description)?;
        let t = self.intern_type_ref(&argument.type_ref)?;
        let key = (n, d, t);
        if let Some(&index) = self.argument_index.get(&key) {
            return Ok(index);
        }
        if self.arguments.len() >= MAXIMUM_COMPACT_ARGUMENTS {
            return Err(GraphqlSemanticError::new(COMPACT_ENCODE_LIMIT_ERROR));
        }
        let size = estimate_argument_bytes(
            self.strings[n].len(),
            self.strings[d].len(),
            self.type_ref_sizes[t],
            COMPACT_ENCODE_LIMIT_ERROR,
        )?;
        let index = self.arguments.len();
        self.arguments.push(CompactArgument { n, d, t });
        self.argument_sizes.push(size);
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
    validate_table_bounds(
        catalog.entities.len(),
        catalog.operations.len(),
        0,
        0,
        0,
        0,
        COMPACT_ENCODE_LIMIT_ERROR,
    )?;

    let mut encoder = CompactEncoder::new();
    let mut budget =
        ExpansionBudget::new(MAXIMUM_COMPACT_EXPANDED_BYTES, COMPACT_ENCODE_LIMIT_ERROR);
    let mut total_fields = 0_usize;
    let mut total_arguments = 0_usize;

    let mut entities = Vec::with_capacity(catalog.entities.len());
    for entity in &catalog.entities {
        if entity.fields.len() > MAXIMUM_FIELDS_PER_ENTITY
            || entity.label_fields.len() > GRAPHQL_SEMANTIC_MAXIMUM_LABEL_FIELDS
        {
            return Err(GraphqlSemanticError::new(COMPACT_ENCODE_LIMIT_ERROR));
        }
        add_bounded_total(
            &mut total_fields,
            entity.fields.len(),
            MAXIMUM_COMPACT_TOTAL_FIELDS,
            COMPACT_ENCODE_LIMIT_ERROR,
        )?;
        let n = encoder.intern_string(&entity.entity_name)?;
        let d = encoder.intern_string(&entity.description)?;
        budget.charge(size_of::<GraphqlEntitySemanticMetadata>())?;
        budget.charge(encoder.strings[n].len())?;
        budget.charge(encoder.strings[d].len())?;
        budget.charge(estimate_record_version_bytes(
            entity.record_version.as_ref(),
            COMPACT_ENCODE_LIMIT_ERROR,
        )?)?;

        let mut fields = Vec::with_capacity(entity.fields.len());
        for field in &entity.fields {
            let fn_idx = encoder.intern_string(&field.field_name)?;
            let fd_idx = encoder.intern_string(&field.description)?;
            let ft_idx = encoder.intern_type_ref(&field.type_ref)?;
            let fi = field
                .filter_input
                .as_ref()
                .map(|input| encoder.intern_filter_input(input))
                .transpose()?;
            budget.charge(size_of::<GraphqlSemanticFieldMetadata>())?;
            budget.charge(encoder.strings[fn_idx].len())?;
            budget.charge(encoder.strings[fd_idx].len())?;
            budget.charge(encoder.type_ref_sizes[ft_idx])?;
            budget.charge(checked_mul(
                field.aggregate_operators.len(),
                size_of::<GraphqlAggregateOperator>(),
                COMPACT_ENCODE_LIMIT_ERROR,
            )?)?;
            if let Some(fi_idx) = fi {
                budget.charge(encoder.filter_input_sizes[fi_idx])?;
            }
            let r = match &field.relationship {
                Some(relationship) => {
                    if relationship.arguments.len() > MAXIMUM_ARGUMENTS {
                        return Err(GraphqlSemanticError::new(COMPACT_ENCODE_LIMIT_ERROR));
                    }
                    add_bounded_total(
                        &mut total_arguments,
                        relationship.arguments.len(),
                        MAXIMUM_COMPACT_TOTAL_ARGUMENTS,
                        COMPACT_ENCODE_LIMIT_ERROR,
                    )?;
                    let rt = encoder.intern_string(&relationship.target)?;
                    budget.charge(size_of::<GraphqlSemanticRelationshipDescriptor>())?;
                    budget.charge(encoder.strings[rt].len())?;
                    budget.charge(estimate_collection_bound_bytes(
                        relationship.collection_bound.as_ref(),
                        COMPACT_ENCODE_LIMIT_ERROR,
                    )?)?;
                    let mut args = Vec::with_capacity(relationship.arguments.len());
                    for argument in &relationship.arguments {
                        let arg_idx = encoder.intern_argument(argument)?;
                        budget.charge(encoder.argument_sizes[arg_idx])?;
                        args.push(arg_idx);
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
        let mut l = Vec::with_capacity(entity.label_fields.len());
        for label in &entity.label_fields {
            let label_idx = encoder.intern_string(label)?;
            budget.charge(size_of::<String>())?;
            budget.charge(encoder.strings[label_idx].len())?;
            l.push(label_idx);
        }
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
        if operation.arguments.len() > MAXIMUM_ARGUMENTS {
            return Err(GraphqlSemanticError::new(COMPACT_ENCODE_LIMIT_ERROR));
        }
        add_bounded_total(
            &mut total_arguments,
            operation.arguments.len(),
            MAXIMUM_COMPACT_TOTAL_ARGUMENTS,
            COMPACT_ENCODE_LIMIT_ERROR,
        )?;
        let n = encoder.intern_string(&operation.field_name)?;
        let ge = operation
            .generated_entity_name
            .as_deref()
            .map(|name| encoder.intern_string(name))
            .transpose()?;
        let d = encoder.intern_string(&operation.description)?;
        let rt = encoder.intern_type_ref(&operation.result_type)?;
        budget.charge(size_of::<GraphqlSemanticOperationDescriptor>())?;
        budget.charge(encoder.strings[n].len())?;
        if let Some(ge_idx) = ge {
            budget.charge(encoder.strings[ge_idx].len())?;
        }
        budget.charge(encoder.strings[d].len())?;
        budget.charge(encoder.type_ref_sizes[rt])?;
        budget.charge(OPERATION_FINGERPRINT_HEX_BYTES)?;
        budget.charge(estimate_subscription_observation_bytes(
            operation.subscription_observation.as_ref(),
            COMPACT_ENCODE_LIMIT_ERROR,
        )?)?;
        let mut a = Vec::with_capacity(operation.arguments.len());
        for argument in &operation.arguments {
            let arg_idx = encoder.intern_argument(argument)?;
            budget.charge(encoder.argument_sizes[arg_idx])?;
            a.push(arg_idx);
        }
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

    validate_table_bounds(
        entities.len(),
        operations.len(),
        encoder.strings.len(),
        encoder.type_refs.len(),
        encoder.filter_inputs.len(),
        encoder.arguments.len(),
        COMPACT_ENCODE_LIMIT_ERROR,
    )?;

    let compact = CompactSemanticCatalog {
        version: catalog.version,
        encoding: COMPACT_ENCODING_V1.to_owned(),
        strings: encoder.strings,
        type_refs: encoder.type_refs,
        filter_inputs: encoder.filter_inputs,
        arguments: encoder.arguments,
        entities,
        operations,
        scope_matching: catalog.scope_matching,
        fingerprint: catalog.fingerprint.clone(),
    };
    serde_json::to_value(compact)
        .map_err(|_| GraphqlSemanticError::new("semantic catalogue encoding failed"))
}

/// Bounded preflight directly over the raw JSON tree before deserializing into
/// Rust vectors, so oversized tables or collections are rejected before
/// allocating their typed representations.
fn preflight_json_payload(payload: &Value) -> Result<(), GraphqlSemanticError> {
    let invalid = || GraphqlSemanticError::new("semantic catalogue payload is invalid");
    let map = payload.as_object().ok_or_else(invalid)?;
    let version_raw = map
        .get("version")
        .and_then(Value::as_u64)
        .and_then(|value| u16::try_from(value).ok())
        .ok_or_else(invalid)?;
    if version_raw != GRAPHQL_SEMANTIC_CATALOG_VERSION {
        return Err(GraphqlSemanticError::new(
            "semantic catalogue version is unsupported",
        ));
    }
    let encoding = map
        .get("encoding")
        .and_then(Value::as_str)
        .ok_or_else(invalid)?;
    if encoding != COMPACT_ENCODING_V1 {
        return Err(invalid());
    }

    let strings = map
        .get("strings")
        .and_then(Value::as_array)
        .ok_or_else(invalid)?;
    let type_refs = map
        .get("type_refs")
        .and_then(Value::as_array)
        .ok_or_else(invalid)?;
    let entities = map
        .get("entities")
        .and_then(Value::as_array)
        .ok_or_else(invalid)?;
    let operations = map
        .get("operations")
        .and_then(Value::as_array)
        .ok_or_else(invalid)?;
    let filter_inputs_len = match map.get("filter_inputs") {
        Some(value) => value.as_array().ok_or_else(invalid)?.len(),
        None => 0,
    };
    let arguments_len = match map.get("arguments") {
        Some(value) => value.as_array().ok_or_else(invalid)?.len(),
        None => 0,
    };

    validate_table_bounds(
        entities.len(),
        operations.len(),
        strings.len(),
        type_refs.len(),
        filter_inputs_len,
        arguments_len,
        COMPACT_DECODE_TOO_LARGE_ERROR,
    )?;

    let mut total_fields = 0_usize;
    let mut total_arguments = 0_usize;
    for entity in entities {
        let entity_obj = entity.as_object().ok_or_else(invalid)?;
        if let Some(labels) = entity_obj.get("l") {
            let labels = labels.as_array().ok_or_else(invalid)?;
            if labels.len() > GRAPHQL_SEMANTIC_MAXIMUM_LABEL_FIELDS {
                return Err(GraphqlSemanticError::new(
                    "semantic entity has too many label fields",
                ));
            }
        }
        if let Some(fields) = entity_obj.get("f") {
            let fields = fields.as_array().ok_or_else(invalid)?;
            if fields.len() > MAXIMUM_FIELDS_PER_ENTITY {
                return Err(GraphqlSemanticError::new(
                    "semantic entity has too many fields",
                ));
            }
            add_bounded_total(
                &mut total_fields,
                fields.len(),
                MAXIMUM_COMPACT_TOTAL_FIELDS,
                COMPACT_DECODE_TOO_LARGE_ERROR,
            )?;
            for field in fields {
                let field_obj = field.as_object().ok_or_else(invalid)?;
                if let Some(rel) = field_obj.get("r").filter(|value| !value.is_null()) {
                    let rel_obj = rel.as_object().ok_or_else(invalid)?;
                    if let Some(args) = rel_obj.get("a") {
                        let args = args.as_array().ok_or_else(invalid)?;
                        if args.len() > MAXIMUM_ARGUMENTS {
                            return Err(GraphqlSemanticError::new(
                                "semantic relationship is invalid",
                            ));
                        }
                        add_bounded_total(
                            &mut total_arguments,
                            args.len(),
                            MAXIMUM_COMPACT_TOTAL_ARGUMENTS,
                            COMPACT_DECODE_TOO_LARGE_ERROR,
                        )?;
                    }
                }
            }
        }
    }
    for operation in operations {
        let op_obj = operation.as_object().ok_or_else(invalid)?;
        if let Some(args) = op_obj.get("a") {
            let args = args.as_array().ok_or_else(invalid)?;
            if args.len() > MAXIMUM_ARGUMENTS {
                return Err(GraphqlSemanticError::new("semantic operation is invalid"));
            }
            add_bounded_total(
                &mut total_arguments,
                args.len(),
                MAXIMUM_COMPACT_TOTAL_ARGUMENTS,
                COMPACT_DECODE_TOO_LARGE_ERROR,
            )?;
        }
    }
    Ok(())
}

pub(super) fn decode(
    payload: serde_json::Value,
) -> Result<GraphqlSemanticCatalog, GraphqlSemanticError> {
    let invalid = || GraphqlSemanticError::new("semantic catalogue payload is invalid");
    preflight_json_payload(&payload)?;

    let compact: CompactSemanticCatalog = serde_json::from_value(payload).map_err(|_| invalid())?;
    if compact.version != GRAPHQL_SEMANTIC_CATALOG_VERSION {
        return Err(GraphqlSemanticError::new(
            "semantic catalogue version is unsupported",
        ));
    }
    if compact.encoding != COMPACT_ENCODING_V1 {
        return Err(invalid());
    }
    validate_table_bounds(
        compact.entities.len(),
        compact.operations.len(),
        compact.strings.len(),
        compact.type_refs.len(),
        compact.filter_inputs.len(),
        compact.arguments.len(),
        COMPACT_DECODE_TOO_LARGE_ERROR,
    )?;

    // Validate shared tables and compute per-entry expanded byte costs before
    // cloning any referenced value. Keep argument entries as compact index
    // tuples rather than eagerly materializing the entire argument table.
    let mut type_ref_sizes = Vec::with_capacity(compact.type_refs.len());
    for type_ref in &compact.type_refs {
        type_ref.validate(0)?;
        type_ref_sizes.push(estimate_type_ref_bytes(
            type_ref,
            COMPACT_EXPANDED_BUDGET_ERROR,
        )?);
    }

    let mut filter_operator_lists = Vec::with_capacity(compact.filter_inputs.len());
    let mut filter_input_sizes = Vec::with_capacity(compact.filter_inputs.len());
    for filter_input in &compact.filter_inputs {
        filter_input.validate()?;
        let meanings = filter_input
            .operators
            .iter()
            .map(|operator| operator.operator)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let size = estimate_filter_input_bytes(
            filter_input,
            meanings.len(),
            COMPACT_EXPANDED_BUDGET_ERROR,
        )?;
        filter_operator_lists.push(meanings);
        filter_input_sizes.push(size);
    }

    let mut argument_sizes = Vec::with_capacity(compact.arguments.len());
    for argument in &compact.arguments {
        let name = compact.strings.get(argument.n).ok_or_else(invalid)?;
        let description = compact.strings.get(argument.d).ok_or_else(invalid)?;
        let &type_ref_bytes = type_ref_sizes.get(argument.t).ok_or_else(invalid)?;
        argument_sizes.push(estimate_argument_bytes(
            name.len(),
            description.len(),
            type_ref_bytes,
            COMPACT_EXPANDED_BUDGET_ERROR,
        )?);
    }

    // Bounded preflight over every entity, field, relationship, and operation:
    // validate all indices, collection lengths, and aggregate expansion budget
    // before allocating or cloning the expanded catalogue.
    let mut budget = ExpansionBudget::new(
        MAXIMUM_COMPACT_EXPANDED_BYTES,
        COMPACT_EXPANDED_BUDGET_ERROR,
    );
    let mut total_fields = 0_usize;
    let mut total_arguments = 0_usize;
    for entity in &compact.entities {
        if entity.f.len() > MAXIMUM_FIELDS_PER_ENTITY {
            return Err(GraphqlSemanticError::new(
                "semantic entity has too many fields",
            ));
        }
        if entity.l.len() > GRAPHQL_SEMANTIC_MAXIMUM_LABEL_FIELDS {
            return Err(GraphqlSemanticError::new(
                "semantic entity has too many label fields",
            ));
        }
        add_bounded_total(
            &mut total_fields,
            entity.f.len(),
            MAXIMUM_COMPACT_TOTAL_FIELDS,
            COMPACT_DECODE_TOO_LARGE_ERROR,
        )?;
        let entity_name = compact.strings.get(entity.n).ok_or_else(invalid)?;
        let entity_description = compact.strings.get(entity.d).ok_or_else(invalid)?;
        budget.charge(size_of::<GraphqlEntitySemanticMetadata>())?;
        budget.charge(entity_name.len())?;
        budget.charge(entity_description.len())?;
        budget.charge(estimate_record_version_bytes(
            entity.rv.as_ref(),
            COMPACT_EXPANDED_BUDGET_ERROR,
        )?)?;

        for field in &entity.f {
            let field_name = compact.strings.get(field.n).ok_or_else(invalid)?;
            let field_description = compact.strings.get(field.d).ok_or_else(invalid)?;
            let &field_type_bytes = type_ref_sizes.get(field.t).ok_or_else(invalid)?;
            budget.charge(size_of::<GraphqlSemanticFieldMetadata>())?;
            budget.charge(field_name.len())?;
            budget.charge(field_description.len())?;
            budget.charge(field_type_bytes)?;
            budget.charge(checked_mul(
                field.ao.len(),
                size_of::<GraphqlAggregateOperator>(),
                COMPACT_EXPANDED_BUDGET_ERROR,
            )?)?;
            if let Some(fi_index) = field.fi {
                let &fi_bytes = filter_input_sizes.get(fi_index).ok_or_else(invalid)?;
                budget.charge(fi_bytes)?;
            }
            if let Some(relationship) = &field.r {
                if relationship.a.len() > MAXIMUM_ARGUMENTS {
                    return Err(GraphqlSemanticError::new(
                        "semantic relationship is invalid",
                    ));
                }
                add_bounded_total(
                    &mut total_arguments,
                    relationship.a.len(),
                    MAXIMUM_COMPACT_TOTAL_ARGUMENTS,
                    COMPACT_DECODE_TOO_LARGE_ERROR,
                )?;
                let target = compact.strings.get(relationship.t).ok_or_else(invalid)?;
                budget.charge(size_of::<GraphqlSemanticRelationshipDescriptor>())?;
                budget.charge(target.len())?;
                budget.charge(estimate_collection_bound_bytes(
                    relationship.b.as_ref(),
                    COMPACT_EXPANDED_BUDGET_ERROR,
                )?)?;
                for &arg_index in &relationship.a {
                    let &arg_bytes = argument_sizes.get(arg_index).ok_or_else(invalid)?;
                    budget.charge(arg_bytes)?;
                }
            }
        }
        for &label_index in &entity.l {
            let label = compact.strings.get(label_index).ok_or_else(invalid)?;
            budget.charge(size_of::<String>())?;
            budget.charge(label.len())?;
        }
    }

    for operation in &compact.operations {
        if operation.a.len() > MAXIMUM_ARGUMENTS {
            return Err(GraphqlSemanticError::new("semantic operation is invalid"));
        }
        add_bounded_total(
            &mut total_arguments,
            operation.a.len(),
            MAXIMUM_COMPACT_TOTAL_ARGUMENTS,
            COMPACT_DECODE_TOO_LARGE_ERROR,
        )?;
        let field_name = compact.strings.get(operation.n).ok_or_else(invalid)?;
        let description = compact.strings.get(operation.d).ok_or_else(invalid)?;
        let &result_type_bytes = type_ref_sizes.get(operation.rt).ok_or_else(invalid)?;
        budget.charge(size_of::<GraphqlSemanticOperationDescriptor>())?;
        budget.charge(field_name.len())?;
        if let Some(ge_index) = operation.ge {
            let generated_entity = compact.strings.get(ge_index).ok_or_else(invalid)?;
            budget.charge(generated_entity.len())?;
        }
        budget.charge(description.len())?;
        budget.charge(result_type_bytes)?;
        budget.charge(OPERATION_FINGERPRINT_HEX_BYTES)?;
        budget.charge(estimate_subscription_observation_bytes(
            operation.so.as_ref(),
            COMPACT_EXPANDED_BUDGET_ERROR,
        )?)?;
        for &arg_index in &operation.a {
            let &arg_bytes = argument_sizes.get(arg_index).ok_or_else(invalid)?;
            budget.charge(arg_bytes)?;
        }
    }

    // All indices, lengths, and expanded memory costs are verified. Materialize
    // the expanded catalogue, resolving argument tuples only at each reference.
    let materialize_argument =
        |index: usize| -> Result<GraphqlSemanticArgumentDescriptor, GraphqlSemanticError> {
            let argument = compact.arguments.get(index).ok_or_else(invalid)?;
            Ok(GraphqlSemanticArgumentDescriptor {
                graphql_name: compact.strings.get(argument.n).ok_or_else(invalid)?.clone(),
                description: compact.strings.get(argument.d).ok_or_else(invalid)?.clone(),
                type_ref: compact
                    .type_refs
                    .get(argument.t)
                    .ok_or_else(invalid)?
                    .clone(),
            })
        };

    let mut entities = Vec::with_capacity(compact.entities.len());
    for entity in compact.entities {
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
                    let target = compact
                        .strings
                        .get(relationship.t)
                        .ok_or_else(invalid)?
                        .clone();
                    let mut rel_args = Vec::with_capacity(relationship.a.len());
                    for index in relationship.a {
                        rel_args.push(materialize_argument(index)?);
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
            op_args.push(materialize_argument(index)?);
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
        descriptor.fingerprint = descriptor.compute_fingerprint()?;
        operations.push(descriptor);
    }

    Ok(GraphqlSemanticCatalog {
        version: compact.version,
        entities,
        operations,
        scope_matching: compact.scope_matching,
        fingerprint: compact.fingerprint,
    })
}
