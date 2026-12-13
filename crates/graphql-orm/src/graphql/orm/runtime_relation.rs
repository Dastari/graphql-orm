//! Validated, batched runtime relation reads.
//!
//! Relation source keys are selected only into an opaque parent anchor. They
//! are never marked loaded in the caller-visible [`RuntimeRecord`]. Requests
//! are schema-fingerprint-bound, bounded before rendering, and execute one SQL
//! statement per compatible relation page shape rather than one per parent.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error as StdError;
use std::fmt;

use super::runtime_query::{
    RuntimeReadGuard, cursor_after_sql, effective_terms, placeholder, render_order_terms,
    unreached_null_predicate, value_bind,
};
use super::{
    CollectionId, DatabaseBackend, DbAuthContext, FieldId, OrmBackend, RelationCardinality,
    RelationId, RuntimeCollectionHandle, RuntimeEdge, RuntimeFieldHandle, RuntimeFieldState,
    RuntimeOrder, RuntimePageInfo, RuntimePageRequest, RuntimePredicate, RuntimeProjection,
    RuntimeQueryError, RuntimeQueryLimits, RuntimeReadRequest, RuntimeRecord, RuntimeRecordError,
    RuntimeRowDecoder, RuntimeValue, RuntimeValueKind, SchemaFingerprint, SqlDialect, SqlValue,
    ValidatedRuntimeSchema,
};

const RELATION_CURSOR_PREFIX: &str = "gormrr1.";
const GROUP_ALIAS: &str = "__graphql_orm_relation_group";
const ROW_ALIAS: &str = "__graphql_orm_relation_row";
const COUNT_ALIAS: &str = "__graphql_orm_relation_count";

/// Stable category for runtime relation validation and execution failures.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeRelationErrorCode {
    /// The relation handle is stale or no longer matches the schema, a requested
    /// next-layer relation does not start at the target collection or repeats, or the
    /// relation was not requested for the connection or batch asked about.
    InvalidRelation,
    /// The selection does not fit the relation (a to-one selection for a to-many relation
    /// or the reverse, or a page count that differs from the parent count), or the
    /// underlying runtime query request is invalid.
    InvalidRequest,
    /// An anchor does not belong to the relation (schema, relation, source or target),
    /// repeats another parent, or a child is missing the anchor a later layer needs.
    InvalidParent,
    /// The projection, order or predicate was built for another schema or for a
    /// collection other than the relation's target.
    SchemaMismatch,
    /// A [`RuntimeRelationLimits`] bound is exceeded: parents, key arity, page size
    /// (a size of zero or less also counts), cursor length, compatible statement groups
    /// or bind parameters.
    ResourceLimit,
    /// A key column has a value kind that cannot drive a relation read. Boolean, integer,
    /// string, UUID, bytes and date-time keys are supported; float, decimal and JSON keys
    /// are not.
    UnsupportedKey,
    /// The backend cannot read relations. Runtime relation reads run on SQLite and
    /// PostgreSQL with exact row decoding, and not on SQL Server.
    UnsupportedBackend,
    /// The cursor is malformed, over [`RuntimeRelationLimits::max_cursor_bytes`], carries
    /// an unsupported version or a failed checksum, or holds values that do not fit the
    /// order terms.
    CursorInvalid,
    /// The cursor is well formed but was issued for another schema, relation, parent,
    /// target collection or order.
    CursorMismatch,
    /// A to-one relation matched more than one target row for a single parent.
    CardinalityViolation,
    /// A fetched row could not be decoded into a runtime record.
    Decode,
    /// The database failed to run a relation statement, or did not return the rows or
    /// counts the statement should produce.
    BackendExecution,
    /// A stored order key cannot fit within the cursor byte bound.
    CursorKeyTooLarge,
}

impl RuntimeRelationErrorCode {
    /// Stable machine-readable string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRelation => "invalid_relation",
            Self::InvalidRequest => "invalid_request",
            Self::InvalidParent => "invalid_parent",
            Self::SchemaMismatch => "schema_mismatch",
            Self::ResourceLimit => "resource_limit",
            Self::UnsupportedKey => "unsupported_key",
            Self::UnsupportedBackend => "unsupported_backend",
            Self::CursorInvalid => "cursor_invalid",
            Self::CursorMismatch => "cursor_mismatch",
            Self::CardinalityViolation => "cardinality_violation",
            Self::Decode => "decode",
            Self::BackendExecution => "backend_execution",
            Self::CursorKeyTooLarge => "cursor_key_too_large",
        }
    }
}

/// Safe runtime relation error. SQL, identifiers, key values, cursors, and rows are redacted.
pub struct RuntimeRelationError {
    code: RuntimeRelationErrorCode,
    detail: Option<&'static str>,
    relation: Option<RelationId>,
    collection: Option<CollectionId>,
    source: Option<Box<dyn StdError + Send + Sync + 'static>>,
}

impl RuntimeRelationError {
    /// Stable public detail, when a more specific refusal is available.
    pub const fn detail(&self) -> Option<&'static str> {
        self.detail
    }

    fn cursor_key_too_large() -> Self {
        let mut error = Self::new(RuntimeRelationErrorCode::CursorKeyTooLarge);
        error.detail = Some("cursor_key_too_large");
        error
    }

    fn new(code: RuntimeRelationErrorCode) -> Self {
        Self {
            code,
            detail: None,
            relation: None,
            collection: None,
            source: None,
        }
    }

    fn for_relation(mut self, relation: &super::RuntimeRelationHandle) -> Self {
        self.relation = Some(relation.id().clone());
        self.collection = Some(relation.source().id().clone());
        self
    }

    fn source(mut self, source: impl StdError + Send + Sync + 'static) -> Self {
        self.source = Some(Box::new(source));
        self
    }

    /// Stable machine-usable category.
    pub const fn code(&self) -> RuntimeRelationErrorCode {
        self.code
    }

    /// Stable relation ID, when validation reached a relation.
    pub fn relation_id(&self) -> Option<&RelationId> {
        self.relation.as_ref()
    }

    /// Stable source collection ID, when known.
    pub fn collection_id(&self) -> Option<&CollectionId> {
        self.collection.as_ref()
    }
}

impl fmt::Debug for RuntimeRelationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RuntimeRelationError")
            .field("code", &self.code)
            .field("relation", &self.relation)
            .field("collection", &self.collection)
            .field("source", &self.source.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

impl fmt::Display for RuntimeRelationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "runtime relation error: {}", self.code.as_str())
    }
}

impl StdError for RuntimeRelationError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn StdError + 'static))
    }
}

impl From<RuntimeRecordError> for RuntimeRelationError {
    fn from(error: RuntimeRecordError) -> Self {
        Self::new(RuntimeRelationErrorCode::Decode).source(error)
    }
}

impl From<RuntimeQueryError> for RuntimeRelationError {
    fn from(error: RuntimeQueryError) -> Self {
        if error.code() == super::RuntimeQueryErrorCode::CursorKeyTooLarge
            || error.detail() == Some("cursor_key_too_large")
        {
            Self::cursor_key_too_large().source(error)
        } else {
            Self::new(RuntimeRelationErrorCode::InvalidRequest).source(error)
        }
    }
}

/// Independent hard bounds for one runtime relation layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeRelationLimits {
    /// Most parent anchors one batch accepts. Default `100`.
    pub max_parents: usize,
    /// Most source-key columns of the relation, and of each requested next-layer
    /// relation. Default `8`.
    pub max_key_arity: usize,
    /// Largest page size a to-many selection may request per parent. A page size must be
    /// positive. Default `100`.
    pub max_page_size: u32,
    /// Most bound values across a whole layer. One statement is also bounded by the
    /// backend's own limit, and a layer above it is split into several statements.
    /// Default `32_000`.
    pub max_bind_parameters: usize,
    /// Longest relation cursor, in bytes of its encoded envelope. Default `16384`.
    pub max_cursor_bytes: usize,
    /// Most distinct statement shapes (compatible parent groups) one layer may need.
    /// Default `100`.
    pub max_compatible_groups: usize,
}

impl Default for RuntimeRelationLimits {
    fn default() -> Self {
        Self {
            max_parents: 100,
            max_key_arity: 8,
            max_page_size: 100,
            max_bind_parameters: 32_000,
            max_cursor_bytes: 16 * 1024,
            max_compatible_groups: 100,
        }
    }
}

#[derive(Clone)]
struct AnchorSpec {
    relation: super::RuntimeRelationHandle,
    parent_identity_fields: Vec<RuntimeFieldHandle>,
}

/// Validated parent read that captures requested relation source keys privately.
#[derive(Clone)]
pub struct RuntimeAnchoredReadRequest {
    inner: RuntimeReadRequest,
    output_projection: RuntimeProjection,
    anchors: Vec<AnchorSpec>,
}

impl RuntimeAnchoredReadRequest {
    /// Restrict this read to rows matching `search`; see
    /// [`RuntimeReadRequest::with_search`](super::RuntimeReadRequest::with_search).
    ///
    /// # Errors
    ///
    /// Returns an invalid-handle error for a search of another collection.
    pub fn with_search(
        mut self,
        search: super::RuntimeSearchRequest,
    ) -> Result<Self, super::RuntimeQueryError> {
        self.inner = self.inner.with_search(search)?;
        Ok(self)
    }
}

#[cfg(feature = "runtime-graphql")]
impl RuntimeAnchoredReadRequest {
    pub(crate) fn validate_graphql_backend(
        &self,
        backend: super::DatabaseBackend,
    ) -> Result<(), super::RuntimeQueryError> {
        self.inner.validate_graphql_backend(backend)
    }
}

impl fmt::Debug for RuntimeAnchoredReadRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RuntimeAnchoredReadRequest")
            .field("read", &self.inner)
            .field("relation_count", &self.anchors.len())
            .finish()
    }
}

/// Opaque, owned proof of one parent and one relation's typed source key.
///
/// The anchor is deliberately not serializable and its `Debug` output never
/// includes source or parent key values.
#[derive(Clone, PartialEq, Eq)]
pub struct RuntimeParentAnchor {
    schema: SchemaFingerprint,
    relation: RelationId,
    source: CollectionId,
    target: CollectionId,
    parent_index: usize,
    parent_identity: Vec<RuntimeValue>,
    relation_key: Option<Vec<RuntimeValue>>,
}

impl RuntimeParentAnchor {
    #[cfg(feature = "runtime-graphql")]
    pub(crate) fn graphql_cursor_scope(&self) -> Result<Vec<u8>, RuntimeRelationError> {
        serde_json::to_vec(&(
            &self.schema,
            &self.relation,
            &self.source,
            &self.target,
            &self.parent_identity,
        ))
        .map_err(|_| RuntimeRelationError::new(RuntimeRelationErrorCode::InvalidParent))
    }

    /// Position of the parent in the anchored read result.
    pub const fn parent_index(&self) -> usize {
        self.parent_index
    }

    /// Stable relation ID bound to this anchor.
    pub fn relation_id(&self) -> &RelationId {
        &self.relation
    }

    /// Whether at least one nullable source-key component was SQL `NULL`.
    pub const fn is_null_key(&self) -> bool {
        self.relation_key.is_none()
    }
}

impl fmt::Debug for RuntimeParentAnchor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RuntimeParentAnchor")
            .field("schema", &self.schema)
            .field("relation", &self.relation)
            .field("source", &self.source)
            .field("target", &self.target)
            .field("parent_index", &self.parent_index)
            .field("parent_identity", &"[redacted]")
            .field("relation_key", &"[redacted]")
            .finish()
    }
}

/// One caller-visible parent edge plus opaque relation anchors.
#[derive(Clone, Debug)]
pub struct RuntimeAnchoredEdge {
    /// The parent record.
    pub node: RuntimeRecord,
    /// Opaque cursor identifying this edge's position for the read's order. It carries an
    /// unkeyed checksum, not a signature.
    pub cursor: String,
    /// Relevance to the read's search; none without one.
    pub score: Option<super::RuntimeScore>,
    anchors: Vec<RuntimeParentAnchor>,
}

impl RuntimeAnchoredEdge {
    /// Return the anchor for a requested relation.
    pub fn relation_anchor(
        &self,
        relation: &super::RuntimeRelationHandle,
    ) -> Option<&RuntimeParentAnchor> {
        self.anchors.iter().find(|anchor| {
            anchor.schema == *relation.schema_fingerprint() && anchor.relation == *relation.id()
        })
    }
}

/// Bounded parent connection whose hidden relation keys remain opaque.
#[derive(Clone, Debug)]
pub struct RuntimeAnchoredConnection {
    /// The page's parent edges, in the read's order.
    pub edges: Vec<RuntimeAnchoredEdge>,
    /// Paging information for the page.
    pub page_info: RuntimePageInfo,
    /// Total rows matching the read's filters and search, if the request asked for the
    /// count.
    pub total_count: Option<i64>,
}

impl RuntimeAnchoredConnection {
    /// Clone all anchors for one requested relation in parent result order.
    ///
    /// # Errors
    ///
    /// Returns `invalid_relation` when the relation was not requested for any
    /// nonempty parent connection.
    pub fn relation_parents(
        &self,
        relation: &super::RuntimeRelationHandle,
    ) -> Result<Vec<RuntimeParentAnchor>, RuntimeRelationError> {
        let anchors = self
            .edges
            .iter()
            .filter_map(|edge| edge.relation_anchor(relation).cloned())
            .collect::<Vec<_>>();
        if !self.edges.is_empty() && anchors.len() != self.edges.len() {
            return Err(
                RuntimeRelationError::new(RuntimeRelationErrorCode::InvalidRelation)
                    .for_relation(relation),
            );
        }
        Ok(anchors)
    }
}

/// Cardinality-specific bounded relation selection.
#[derive(Clone, Debug)]
pub enum RuntimeRelationSelection {
    /// Resolve zero or one row for every parent.
    ToOne,
    /// Resolve one independently bounded keyset connection per parent.
    ToMany {
        /// Exactly one page request per parent anchor, in the same order.
        pages: Vec<RuntimePageRequest>,
        /// Execute exact per-parent counts with the same key and predicate.
        include_count: bool,
    },
}

/// Fully validated runtime relation batch request.
#[derive(Clone)]
pub struct RuntimeRelationBatchRequest {
    relation: super::RuntimeRelationHandle,
    anchors: Vec<RuntimeParentAnchor>,
    output_projection: RuntimeProjection,
    decode_projection: RuntimeProjection,
    predicate: Option<RuntimePredicate>,
    order: RuntimeOrder,
    selection: RuntimeRelationSelection,
    target_anchors: Vec<AnchorSpec>,
    limits: RuntimeRelationLimits,
}

impl fmt::Debug for RuntimeRelationBatchRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RuntimeRelationBatchRequest")
            .field("relation", self.relation.id())
            .field("parent_count", &self.anchors.len())
            .field("predicate", &self.predicate.as_ref().map(|_| "[redacted]"))
            .field("order_terms", &self.order.terms().len())
            .finish()
    }
}

/// One parent-associated relation value.
#[derive(Clone, Debug)]
pub enum RuntimeRelationValue {
    /// At most one related record for the parent; `None` when none matches.
    ToOne(Option<RuntimeRecord>),
    /// One keyset connection of related records for the parent.
    ToMany(super::RuntimeConnection),
}

/// Deterministic result for one input parent.
#[derive(Clone, Debug)]
pub struct RuntimeRelationResult {
    /// Position of the parent in the input anchors.
    pub parent_index: usize,
    /// The related record or connection for that parent.
    pub value: RuntimeRelationValue,
    nested_anchors: Vec<Vec<RuntimeParentAnchor>>,
}

impl RuntimeRelationResult {
    fn child_count(&self) -> usize {
        match &self.value {
            RuntimeRelationValue::ToOne(value) => usize::from(value.is_some()),
            RuntimeRelationValue::ToMany(connection) => connection.edges.len(),
        }
    }
}

/// Complete relation layer in input-parent order.
#[derive(Clone, Debug)]
pub struct RuntimeRelationBatch {
    /// One result per input parent, in input order.
    pub results: Vec<RuntimeRelationResult>,
    anchor_relations: Vec<super::RuntimeRelationHandle>,
}

impl RuntimeRelationBatch {
    /// Return opaque anchors for one requested next-layer relation.
    ///
    /// Anchors follow deterministic batch-result order and then child-edge
    /// order. Their `parent_index` values use that flattened order, so the
    /// next batch result associates directly with the corresponding child.
    ///
    /// # Errors
    ///
    /// Returns `invalid_relation` when the relation was not requested while
    /// constructing this batch, or when any returned child lacks its anchor.
    pub fn relation_parents(
        &self,
        relation: &super::RuntimeRelationHandle,
    ) -> Result<Vec<RuntimeParentAnchor>, RuntimeRelationError> {
        if !self
            .anchor_relations
            .iter()
            .any(|candidate| candidate == relation)
        {
            return Err(
                RuntimeRelationError::new(RuntimeRelationErrorCode::InvalidRelation)
                    .for_relation(relation),
            );
        }
        let mut anchors = Vec::new();
        for result in &self.results {
            if result.nested_anchors.len() != result.child_count() {
                return Err(
                    RuntimeRelationError::new(RuntimeRelationErrorCode::InvalidParent)
                        .for_relation(relation),
                );
            }
            for child_anchors in &result.nested_anchors {
                let anchor = child_anchors
                    .iter()
                    .find(|anchor| {
                        anchor.schema == *relation.schema_fingerprint()
                            && anchor.relation == *relation.id()
                    })
                    .cloned()
                    .ok_or_else(|| {
                        RuntimeRelationError::new(RuntimeRelationErrorCode::InvalidParent)
                            .for_relation(relation)
                    })?;
                anchors.push(anchor);
            }
        }
        for (parent_index, anchor) in anchors.iter_mut().enumerate() {
            anchor.parent_index = parent_index;
        }
        Ok(anchors)
    }
}

fn supported_key_kind(kind: RuntimeValueKind) -> bool {
    matches!(
        kind,
        RuntimeValueKind::Boolean
            | RuntimeValueKind::Integer
            | RuntimeValueKind::String
            | RuntimeValueKind::Uuid
            | RuntimeValueKind::Bytes
            | RuntimeValueKind::DateTime
    )
}

/// Correlated key kinds are portable; a join relation's two keys are independent.
fn supported_relation_keys(relation: &super::RuntimeRelationHandle) -> bool {
    match relation.join() {
        Some(join) => join
            .source()
            .iter()
            .chain(join.target())
            .all(|(field, _)| supported_key_kind(field.value_kind())),
        None => relation.key_pairs().iter().all(|(source, target)| {
            source.value_kind() == target.value_kind() && supported_key_kind(source.value_kind())
        }),
    }
}

/// Rows of the relation's target linked to one parent key: direct key equality,
/// or a semi-join through a many-to-many link table.
fn bind_relation_key(
    backend: DatabaseBackend,
    relation: &super::RuntimeRelationHandle,
    key: &[RuntimeValue],
    values: &mut Vec<SqlValue>,
) -> Result<String, RuntimeRelationError> {
    let Some(join) = relation.join() else {
        let target_fields = relation
            .key_pairs()
            .iter()
            .map(|(_, target)| target.clone())
            .collect::<Vec<_>>();
        return bind_key(backend, &target_fields, key, values);
    };
    let alias = backend.quote_identifier("graphql_orm_link");
    let table = backend.quote_identifier(relation.target().physical_table());
    let mut clauses = join
        .target()
        .iter()
        .map(|(field, column)| {
            format!(
                "{alias}.{} = {table}.{}",
                backend.quote_identifier(column),
                backend.quote_identifier(field.physical_column())
            )
        })
        .collect::<Vec<_>>();
    for ((field, column), value) in join.source().iter().zip(key) {
        let bind = placeholder(backend, values.len() + 1, field.value_kind());
        values.push(
            value_bind(backend, value).ok_or_else(|| {
                RuntimeRelationError::new(RuntimeRelationErrorCode::InvalidParent)
            })?,
        );
        clauses.push(format!(
            "{alias}.{} = {bind}",
            backend.quote_identifier(column)
        ));
    }
    Ok(format!(
        "EXISTS (SELECT 1 FROM {} AS {alias} WHERE {})",
        backend.quote_identifier(join.physical_table()),
        clauses.join(" AND ")
    ))
}

fn record_values(
    record: &RuntimeRecord,
    fields: &[RuntimeFieldHandle],
) -> Result<(Vec<RuntimeValue>, bool), RuntimeRelationError> {
    let mut values = Vec::with_capacity(fields.len());
    let mut any_null = false;
    for field in fields {
        match record.state(field)? {
            RuntimeFieldState::Value(value) => values.push(value.clone()),
            RuntimeFieldState::Null => {
                values.push(RuntimeValue::Null);
                any_null = true;
            }
            RuntimeFieldState::Unloaded => {
                return Err(RuntimeRelationError::new(
                    RuntimeRelationErrorCode::InvalidParent,
                ));
            }
        }
    }
    Ok((values, any_null))
}

fn record_anchors(
    record: &RuntimeRecord,
    specs: &[AnchorSpec],
    parent_index: usize,
) -> Result<Vec<RuntimeParentAnchor>, RuntimeRelationError> {
    let mut anchors = Vec::with_capacity(specs.len());
    for spec in specs {
        let (parent_identity, parent_null) = record_values(record, &spec.parent_identity_fields)?;
        if parent_null {
            return Err(
                RuntimeRelationError::new(RuntimeRelationErrorCode::InvalidParent)
                    .for_relation(&spec.relation),
            );
        }
        let source_fields = spec.relation.source_key_fields();
        let (relation_values, any_null) = record_values(record, &source_fields)?;
        anchors.push(RuntimeParentAnchor {
            schema: spec.relation.schema_fingerprint().clone(),
            relation: spec.relation.id().clone(),
            source: spec.relation.source().id().clone(),
            target: spec.relation.target().id().clone(),
            parent_index,
            parent_identity,
            relation_key: (!any_null).then_some(relation_values),
        });
    }
    Ok(anchors)
}

impl ValidatedRuntimeSchema {
    /// Relation anchors of records obtained outside a runtime read, such as a
    /// committed mutation result, for a following relation batch. Each record must
    /// belong to the relation's source collection and load its primary key and the
    /// relation's source key fields. Anchors follow record order; a record with a
    /// null source key yields an anchor with no related row.
    ///
    /// # Errors
    ///
    /// Rejects a stale relation, foreign records, and unloaded or null identity fields.
    pub fn runtime_relation_parents(
        &self,
        relation: &super::RuntimeRelationHandle,
        records: &[RuntimeRecord],
    ) -> Result<Vec<RuntimeParentAnchor>, RuntimeRelationError> {
        let collection = relation.source();
        if self.resolve_relation(collection, relation.id())? != *relation {
            return Err(
                RuntimeRelationError::new(RuntimeRelationErrorCode::InvalidRelation)
                    .for_relation(relation),
            );
        }
        let metadata = self
            .schema()
            .collections
            .iter()
            .find(|item| item.id == *collection.id())
            .ok_or_else(|| RuntimeRelationError::new(RuntimeRelationErrorCode::SchemaMismatch))?;
        let spec = AnchorSpec {
            relation: relation.clone(),
            parent_identity_fields: metadata
                .primary_key
                .iter()
                .map(|id| self.resolve_field(collection, id))
                .collect::<Result<Vec<_>, _>>()?,
        };
        let mut anchors = Vec::with_capacity(records.len());
        for (index, record) in records.iter().enumerate() {
            if record.schema_fingerprint() != relation.schema_fingerprint()
                || record.collection_id() != collection.id()
            {
                return Err(RuntimeRelationError::new(
                    RuntimeRelationErrorCode::SchemaMismatch,
                ));
            }
            anchors.extend(record_anchors(record, std::slice::from_ref(&spec), index)?);
        }
        Ok(anchors)
    }

    /// Build a normal runtime read plus opaque source-key capture for relations.
    ///
    /// # Errors
    ///
    /// Rejects stale/cross-collection/duplicate relations and all errors of
    /// [`ValidatedRuntimeSchema::runtime_read_request`] before database I/O.
    #[allow(clippy::too_many_arguments)]
    pub fn runtime_read_request_with_relation_keys(
        &self,
        collection: &RuntimeCollectionHandle,
        projection: &RuntimeProjection,
        predicate: Option<RuntimePredicate>,
        order: RuntimeOrder,
        page: RuntimePageRequest,
        include_total_count: bool,
        relations: &[super::RuntimeRelationHandle],
        limits: RuntimeQueryLimits,
    ) -> Result<RuntimeAnchoredReadRequest, RuntimeRelationError> {
        let metadata = self
            .schema()
            .collections
            .iter()
            .find(|item| item.id == *collection.id())
            .ok_or_else(|| RuntimeRelationError::new(RuntimeRelationErrorCode::SchemaMismatch))?;
        let parent_identity_fields = metadata
            .primary_key
            .iter()
            .map(|id| self.resolve_field(collection, id))
            .collect::<Result<Vec<_>, _>>()?;
        let mut union = projection.fields().to_vec();
        let mut seen = union
            .iter()
            .map(|field| field.id().clone())
            .collect::<BTreeSet<_>>();
        let mut relation_ids = BTreeSet::new();
        let mut anchor_specs = Vec::with_capacity(relations.len());
        for relation in relations {
            let current = self.resolve_relation(collection, relation.id())?;
            if current != *relation
                || relation.source().id() != collection.id()
                || !relation_ids.insert(relation.id().clone())
            {
                return Err(
                    RuntimeRelationError::new(RuntimeRelationErrorCode::InvalidRelation)
                        .for_relation(relation),
                );
            }
            for source in relation.source_key_fields() {
                if seen.insert(source.id().clone()) {
                    union.push(source);
                }
            }
            for field in &parent_identity_fields {
                if seen.insert(field.id().clone()) {
                    union.push(field.clone());
                }
            }
            anchor_specs.push(AnchorSpec {
                relation: relation.clone(),
                parent_identity_fields: parent_identity_fields.clone(),
            });
        }
        let decode_projection = self.resolve_projection(collection, &union)?;
        let inner = self.runtime_read_request(
            collection,
            &decode_projection,
            predicate,
            order,
            page,
            include_total_count,
            limits,
        )?;
        Ok(RuntimeAnchoredReadRequest {
            inner,
            output_projection: projection.clone(),
            anchors: anchor_specs,
        })
    }

    /// Validate one batched relation layer.
    ///
    /// # Errors
    ///
    /// Rejects stale handles/anchors, unsupported keys, duplicate parents,
    /// cardinality/page mismatches, and all configured bounds before I/O.
    #[allow(clippy::too_many_arguments)]
    pub fn runtime_relation_batch_request(
        &self,
        relation: &super::RuntimeRelationHandle,
        anchors: Vec<RuntimeParentAnchor>,
        target_projection: &RuntimeProjection,
        target_predicate: Option<RuntimePredicate>,
        target_order: RuntimeOrder,
        selection: RuntimeRelationSelection,
        limits: RuntimeRelationLimits,
    ) -> Result<RuntimeRelationBatchRequest, RuntimeRelationError> {
        self.runtime_relation_batch_request_with_relation_keys(
            relation,
            anchors,
            target_projection,
            target_predicate,
            target_order,
            selection,
            &[],
            limits,
        )
    }

    /// Validate one batched relation layer and retain opaque keys for the
    /// explicitly requested next relation layer.
    ///
    /// # Errors
    ///
    /// In addition to normal relation-request validation, rejects a stale,
    /// duplicate, or wrong-source next-layer relation before database I/O.
    #[allow(clippy::too_many_arguments)]
    pub fn runtime_relation_batch_request_with_relation_keys(
        &self,
        relation: &super::RuntimeRelationHandle,
        anchors: Vec<RuntimeParentAnchor>,
        target_projection: &RuntimeProjection,
        target_predicate: Option<RuntimePredicate>,
        target_order: RuntimeOrder,
        selection: RuntimeRelationSelection,
        next_relations: &[super::RuntimeRelationHandle],
        limits: RuntimeRelationLimits,
    ) -> Result<RuntimeRelationBatchRequest, RuntimeRelationError> {
        let current = self.resolve_relation(relation.source(), relation.id())?;
        if current != *relation {
            return Err(
                RuntimeRelationError::new(RuntimeRelationErrorCode::InvalidRelation)
                    .for_relation(relation),
            );
        }
        if anchors.len() > limits.max_parents
            || relation.source_key_fields().is_empty()
            || relation.source_key_fields().len() > limits.max_key_arity
        {
            return Err(
                RuntimeRelationError::new(RuntimeRelationErrorCode::ResourceLimit)
                    .for_relation(relation),
            );
        }
        if target_projection.schema_fingerprint() != &self.fingerprint()
            || target_projection.collection().id() != relation.target().id()
            || !target_order.belongs_to(&self.fingerprint(), relation.target().id())
            || target_predicate.as_ref().is_some_and(|predicate| {
                !predicate.belongs_to(&self.fingerprint(), relation.target().id())
            })
        {
            return Err(
                RuntimeRelationError::new(RuntimeRelationErrorCode::SchemaMismatch)
                    .for_relation(relation),
            );
        }
        if !supported_relation_keys(relation) {
            return Err(
                RuntimeRelationError::new(RuntimeRelationErrorCode::UnsupportedKey)
                    .for_relation(relation),
            );
        }
        match (&selection, relation.cardinality()) {
            (RuntimeRelationSelection::ToOne, RelationCardinality::One) => {}
            (RuntimeRelationSelection::ToMany { pages, .. }, RelationCardinality::Many)
                if pages.len() == anchors.len() =>
            {
                for page in pages {
                    let (size, cursor) = match page {
                        RuntimePageRequest::First { size, after } => (*size, after),
                        RuntimePageRequest::Last { size, before } => (*size, before),
                    };
                    if size <= 0
                        || u32::try_from(size)
                            .ok()
                            .is_none_or(|size| size > limits.max_page_size)
                        || cursor.as_ref().is_some_and(|cursor| {
                            cursor.len()
                                > limits
                                    .max_cursor_bytes
                                    .saturating_mul(2)
                                    .saturating_add(RELATION_CURSOR_PREFIX.len())
                        })
                    {
                        return Err(RuntimeRelationError::new(
                            RuntimeRelationErrorCode::ResourceLimit,
                        )
                        .for_relation(relation));
                    }
                }
            }
            _ => {
                return Err(
                    RuntimeRelationError::new(RuntimeRelationErrorCode::InvalidRequest)
                        .for_relation(relation),
                );
            }
        }
        let mut parent_ids = BTreeSet::new();
        for anchor in &anchors {
            if anchor.schema != self.fingerprint()
                || anchor.relation != *relation.id()
                || anchor.source != *relation.source().id()
                || anchor.target != *relation.target().id()
            {
                return Err(
                    RuntimeRelationError::new(RuntimeRelationErrorCode::InvalidParent)
                        .for_relation(relation),
                );
            }
            let identity = serde_json::to_vec(&(anchor.parent_index, &anchor.parent_identity))
                .map_err(|error| {
                    RuntimeRelationError::new(RuntimeRelationErrorCode::InvalidParent).source(error)
                })?;
            if !parent_ids.insert(identity) {
                return Err(
                    RuntimeRelationError::new(RuntimeRelationErrorCode::InvalidParent)
                        .for_relation(relation),
                );
            }
        }
        let mut union = target_projection.fields().to_vec();
        let mut seen = union
            .iter()
            .map(|field| field.id().clone())
            .collect::<BTreeSet<FieldId>>();
        for (_, target) in relation.key_pairs() {
            if seen.insert(target.id().clone()) {
                union.push(target.clone());
            }
        }
        for term in target_order.terms() {
            if seen.insert(term.field().id().clone()) {
                union.push(term.field().clone());
            }
        }
        let target_metadata = self
            .schema()
            .collections
            .iter()
            .find(|collection| collection.id == *relation.target().id())
            .ok_or_else(|| {
                RuntimeRelationError::new(RuntimeRelationErrorCode::SchemaMismatch)
                    .for_relation(relation)
            })?;
        let parent_identity_fields = target_metadata
            .primary_key
            .iter()
            .map(|field_id| self.resolve_field(relation.target(), field_id))
            .collect::<Result<Vec<_>, _>>()?;
        let mut target_anchors = Vec::with_capacity(next_relations.len());
        let mut relation_ids = BTreeSet::new();
        for next_relation in next_relations {
            if next_relation.schema_fingerprint() != &self.fingerprint()
                || next_relation.source().id() != relation.target().id()
                || !relation_ids.insert(next_relation.id().clone())
            {
                return Err(
                    RuntimeRelationError::new(RuntimeRelationErrorCode::InvalidRelation)
                        .for_relation(next_relation),
                );
            }
            let current = self.resolve_relation(next_relation.source(), next_relation.id())?;
            if current != *next_relation {
                return Err(
                    RuntimeRelationError::new(RuntimeRelationErrorCode::InvalidRelation)
                        .for_relation(next_relation),
                );
            }
            if next_relation.source_key_fields().is_empty()
                || next_relation.source_key_fields().len() > limits.max_key_arity
            {
                return Err(
                    RuntimeRelationError::new(RuntimeRelationErrorCode::ResourceLimit)
                        .for_relation(next_relation),
                );
            }
            if !supported_relation_keys(next_relation) {
                return Err(
                    RuntimeRelationError::new(RuntimeRelationErrorCode::UnsupportedKey)
                        .for_relation(next_relation),
                );
            }
            for field in parent_identity_fields
                .iter()
                .chain(&next_relation.source_key_fields())
            {
                if seen.insert(field.id().clone()) {
                    union.push(field.clone());
                }
            }
            target_anchors.push(AnchorSpec {
                relation: next_relation.clone(),
                parent_identity_fields: parent_identity_fields.clone(),
            });
        }
        let decode_projection = self.resolve_projection(relation.target(), &union)?;
        Ok(RuntimeRelationBatchRequest {
            relation: relation.clone(),
            anchors,
            output_projection: target_projection.clone(),
            decode_projection,
            predicate: target_predicate,
            order: target_order,
            selection,
            target_anchors,
            limits,
        })
    }
}

impl<B> crate::db::Database<B>
where
    B: OrmBackend + RuntimeRowDecoder,
{
    /// Execute a parent read while retaining requested relation keys only in opaque anchors.
    ///
    /// # Errors
    ///
    /// Returns safe runtime query/decode errors without exposing hidden key values.
    pub async fn execute_runtime_anchored_read(
        &self,
        request: &RuntimeAnchoredReadRequest,
        auth: Option<&DbAuthContext>,
    ) -> Result<RuntimeAnchoredConnection, RuntimeRelationError> {
        self.execute_runtime_anchored_read_guarded(request, auth, None)
            .await?
            .ok_or_else(|| RuntimeRelationError::new(RuntimeRelationErrorCode::BackendExecution))
    }

    /// [`Self::execute_runtime_anchored_read`] with a guard run last in the
    /// read's transaction; `None` when the guard refused the read.
    pub(crate) async fn execute_runtime_anchored_read_guarded(
        &self,
        request: &RuntimeAnchoredReadRequest,
        auth: Option<&DbAuthContext>,
        guard: Option<&RuntimeReadGuard>,
    ) -> Result<Option<RuntimeAnchoredConnection>, RuntimeRelationError> {
        let Some(connection) = self
            .execute_runtime_read_guarded(&request.inner, auth, guard)
            .await?
        else {
            return Ok(None);
        };
        let mut edges = Vec::with_capacity(connection.edges.len());
        for (parent_index, edge) in connection.edges.into_iter().enumerate() {
            let mut anchors = Vec::with_capacity(request.anchors.len());
            for spec in &request.anchors {
                let (parent_identity, parent_null) =
                    record_values(&edge.node, &spec.parent_identity_fields)?;
                if parent_null {
                    return Err(
                        RuntimeRelationError::new(RuntimeRelationErrorCode::InvalidParent)
                            .for_relation(&spec.relation),
                    );
                }
                let source_fields = spec.relation.source_key_fields();
                let (relation_values, any_null) = record_values(&edge.node, &source_fields)?;
                anchors.push(RuntimeParentAnchor {
                    schema: spec.relation.schema_fingerprint().clone(),
                    relation: spec.relation.id().clone(),
                    source: spec.relation.source().id().clone(),
                    target: spec.relation.target().id().clone(),
                    parent_index,
                    parent_identity,
                    relation_key: (!any_null).then_some(relation_values),
                });
            }
            let node = edge.node.into_projection(&request.output_projection)?;
            edges.push(RuntimeAnchoredEdge {
                node,
                cursor: edge.cursor,
                score: edge.score,
                anchors,
            });
        }
        Ok(Some(RuntimeAnchoredConnection {
            edges,
            page_info: connection.page_info,
            total_count: connection.total_count,
        }))
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct RelationCursorEnvelope {
    version: u8,
    schema: SchemaFingerprint,
    relation: RelationId,
    parent: Vec<RuntimeValue>,
    target: CollectionId,
    order: Vec<(
        FieldId,
        super::RuntimeOrderDirection,
        super::RuntimeNullPlacement,
    )>,
    values: Vec<RuntimeValue>,
    checksum: String,
}

fn checksum(bytes: &[u8]) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

fn hex(bytes: &[u8]) -> String {
    super::core::encode_hex_lower(bytes)
}

fn unhex(value: &str) -> Option<Vec<u8>> {
    if !value.len().is_multiple_of(2) || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    (0..value.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&value[index..index + 2], 16).ok())
        .collect()
}

fn relation_order_signature(
    request: &RuntimeRelationBatchRequest,
) -> Vec<(
    FieldId,
    super::RuntimeOrderDirection,
    super::RuntimeNullPlacement,
)> {
    request
        .order
        .terms()
        .iter()
        .map(|term| (term.field().id().clone(), term.direction(), term.nulls()))
        .collect()
}

fn encode_relation_cursor(
    request: &RuntimeRelationBatchRequest,
    anchor: &RuntimeParentAnchor,
    values: Vec<RuntimeValue>,
) -> Result<String, RuntimeRelationError> {
    let order = relation_order_signature(request);
    let payload = serde_json::to_vec(&(
        1u8,
        request.relation.schema_fingerprint(),
        request.relation.id(),
        &anchor.parent_identity,
        request.relation.target().id(),
        &order,
        &values,
    ))
    .map_err(|error| {
        RuntimeRelationError::new(RuntimeRelationErrorCode::CursorInvalid).source(error)
    })?;
    let envelope = RelationCursorEnvelope {
        version: 1,
        schema: request.relation.schema_fingerprint().clone(),
        relation: request.relation.id().clone(),
        parent: anchor.parent_identity.clone(),
        target: request.relation.target().id().clone(),
        order,
        values,
        checksum: checksum(&payload),
    };
    let bytes = serde_json::to_vec(&envelope).map_err(|error| {
        RuntimeRelationError::new(RuntimeRelationErrorCode::CursorInvalid).source(error)
    })?;
    if bytes.len() > request.limits.max_cursor_bytes {
        return Err(RuntimeRelationError::cursor_key_too_large().for_relation(&request.relation));
    }
    Ok(format!("{RELATION_CURSOR_PREFIX}{}", hex(&bytes)))
}

fn decode_relation_cursor(
    request: &RuntimeRelationBatchRequest,
    anchor: &RuntimeParentAnchor,
    cursor: &str,
) -> Result<Vec<RuntimeValue>, RuntimeRelationError> {
    let bytes = cursor
        .strip_prefix(RELATION_CURSOR_PREFIX)
        .and_then(unhex)
        .filter(|bytes| bytes.len() <= request.limits.max_cursor_bytes)
        .ok_or_else(|| {
            RuntimeRelationError::new(RuntimeRelationErrorCode::CursorInvalid)
                .for_relation(&request.relation)
        })?;
    let envelope: RelationCursorEnvelope = serde_json::from_slice(&bytes).map_err(|_| {
        RuntimeRelationError::new(RuntimeRelationErrorCode::CursorInvalid)
            .for_relation(&request.relation)
    })?;
    let payload = serde_json::to_vec(&(
        envelope.version,
        &envelope.schema,
        &envelope.relation,
        &envelope.parent,
        &envelope.target,
        &envelope.order,
        &envelope.values,
    ))
    .map_err(|error| {
        RuntimeRelationError::new(RuntimeRelationErrorCode::CursorInvalid).source(error)
    })?;
    if envelope.version != 1 || envelope.checksum != checksum(&payload) {
        return Err(
            RuntimeRelationError::new(RuntimeRelationErrorCode::CursorInvalid)
                .for_relation(&request.relation),
        );
    }
    if envelope.schema != *request.relation.schema_fingerprint()
        || envelope.relation != *request.relation.id()
        || envelope.parent != anchor.parent_identity
        || envelope.target != *request.relation.target().id()
        || envelope.order != relation_order_signature(request)
    {
        return Err(
            RuntimeRelationError::new(RuntimeRelationErrorCode::CursorMismatch)
                .for_relation(&request.relation),
        );
    }
    if envelope.values.len() != request.order.terms().len()
        || envelope
            .values
            .iter()
            .zip(request.order.terms())
            .any(|(value, term)| {
                (matches!(value, RuntimeValue::Null) && !term.field().nullable())
                    || (!matches!(value, RuntimeValue::Null)
                        && value.kind() != Some(term.field().value_kind()))
            })
    {
        return Err(
            RuntimeRelationError::new(RuntimeRelationErrorCode::CursorInvalid)
                .for_relation(&request.relation),
        );
    }
    Ok(envelope.values)
}

fn bind_key(
    backend: DatabaseBackend,
    target_fields: &[RuntimeFieldHandle],
    key: &[RuntimeValue],
    values: &mut Vec<SqlValue>,
) -> Result<String, RuntimeRelationError> {
    let mut clauses = Vec::with_capacity(key.len());
    for (field, value) in target_fields.iter().zip(key) {
        let bind = placeholder(backend, values.len() + 1, field.value_kind());
        let value = value_bind(backend, value)
            .ok_or_else(|| RuntimeRelationError::new(RuntimeRelationErrorCode::InvalidParent))?;
        values.push(value);
        clauses.push(format!(
            "{} = {bind}",
            backend.quote_identifier(field.physical_column())
        ));
    }
    Ok(clauses.join(" AND "))
}

#[derive(Clone)]
struct QueryGroup {
    id: usize,
    anchor_indexes: Vec<usize>,
    key: Vec<RuntimeValue>,
    page: Option<RuntimePageRequest>,
}

fn group_requests(
    request: &RuntimeRelationBatchRequest,
) -> Result<Vec<QueryGroup>, RuntimeRelationError> {
    let pages = match &request.selection {
        RuntimeRelationSelection::ToOne => None,
        RuntimeRelationSelection::ToMany { pages, .. } => Some(pages),
    };
    let mut grouped = BTreeMap::<Vec<u8>, QueryGroup>::new();
    for (index, anchor) in request.anchors.iter().enumerate() {
        let Some(key) = &anchor.relation_key else {
            continue;
        };
        let page = pages.map(|pages| pages[index].clone());
        let page_key = match &page {
            None => (0u8, 0i64, None),
            Some(RuntimePageRequest::First { size, after }) => (1, *size, after.clone()),
            Some(RuntimePageRequest::Last { size, before }) => (2, *size, before.clone()),
        };
        let signature = serde_json::to_vec(&(key, page_key)).map_err(|error| {
            RuntimeRelationError::new(RuntimeRelationErrorCode::InvalidRequest).source(error)
        })?;
        let next_id = grouped.len();
        grouped
            .entry(signature)
            .and_modify(|group| group.anchor_indexes.push(index))
            .or_insert_with(|| QueryGroup {
                id: next_id,
                anchor_indexes: vec![index],
                key: key.clone(),
                page,
            });
    }
    if grouped.len() > request.limits.max_compatible_groups {
        return Err(
            RuntimeRelationError::new(RuntimeRelationErrorCode::ResourceLimit)
                .for_relation(&request.relation),
        );
    }
    Ok(grouped.into_values().collect())
}

fn render_relation_rows(
    request: &RuntimeRelationBatchRequest,
    backend: DatabaseBackend,
    groups: &[QueryGroup],
) -> Result<(String, Vec<SqlValue>), RuntimeRelationError> {
    let columns = request
        .decode_projection
        .fields()
        .iter()
        .map(|field| backend.quote_identifier(field.physical_column()))
        .collect::<Vec<_>>()
        .join(", ");
    let table = backend.quote_identifier(request.relation.target().physical_table());
    let group_alias = backend.quote_identifier(GROUP_ALIAS);
    let row_alias = backend.quote_identifier(ROW_ALIAS);
    let mut values = Vec::new();
    let mut branches = Vec::new();
    for group in groups {
        let mut predicates = vec![bind_relation_key(
            backend,
            &request.relation,
            &group.key,
            &mut values,
        )?];
        if let Some(predicate) = &request.predicate {
            predicates.push(predicate.render(backend, &mut values));
        }
        let (limit, backward, cursor) = match &group.page {
            None => (2, false, None),
            Some(RuntimePageRequest::First { size, after }) => (*size + 1, false, after.as_ref()),
            Some(RuntimePageRequest::Last { size, before }) => (*size + 1, true, before.as_ref()),
        };
        let terms = effective_terms(&request.order, backward);
        if let Some(cursor) = cursor {
            let anchor = &request.anchors[group.anchor_indexes[0]];
            let cursor_values = decode_relation_cursor(request, anchor, cursor)?;
            predicates.push(cursor_after_sql(
                backend,
                &terms,
                &cursor_values,
                &mut values,
                None,
                true,
            ));
        }
        if values.len() > request.limits.max_bind_parameters {
            return Err(
                RuntimeRelationError::new(RuntimeRelationErrorCode::ResourceLimit)
                    .for_relation(&request.relation),
            );
        }
        let order = render_order_terms(backend, &terms, None);
        let branch_alias = backend.quote_identifier(&format!("__gorm_relation_{}", group.id));
        branches.push(format!(
            "SELECT * FROM (SELECT {columns}, CAST({} AS BIGINT) AS {group_alias}, \
             ROW_NUMBER() OVER (ORDER BY {order}) AS {row_alias} FROM {table} \
             WHERE {} ORDER BY {order} LIMIT {limit}) AS {branch_alias}",
            group.id,
            predicates.join(" AND ")
        ));
    }
    let sql = format!(
        "{} ORDER BY {group_alias}, {row_alias}",
        branches.join(" UNION ALL ")
    );
    Ok((sql, values))
}

/// Find a related row that a bounded page of one of `groups` passed over when it
/// ran to the end of its order: see [`unreached_null_predicate`].
fn render_unreached_nulls(
    request: &RuntimeRelationBatchRequest,
    backend: DatabaseBackend,
    groups: &[(Vec<RuntimeValue>, String)],
) -> Result<(String, Vec<SqlValue>), RuntimeRelationError> {
    let table = backend.quote_identifier(request.relation.target().physical_table());
    let mut values = Vec::new();
    let mut branches = Vec::new();
    for (key, unreached) in groups {
        let mut predicates = vec![bind_relation_key(
            backend,
            &request.relation,
            key,
            &mut values,
        )?];
        if let Some(predicate) = &request.predicate {
            predicates.push(predicate.render(backend, &mut values));
        }
        predicates.push(unreached.clone());
        branches.push(format!(
            "SELECT 1 AS unreached FROM {table} WHERE {}",
            predicates.join(" AND ")
        ));
    }
    Ok((format!("{} LIMIT 1", branches.join(" UNION ALL ")), values))
}

/// The distinct parent keys to count, each with its count id, and the count id
/// of every group.
#[allow(clippy::type_complexity)]
fn count_keys(
    groups: &[QueryGroup],
) -> Result<(Vec<(usize, Vec<RuntimeValue>)>, BTreeMap<usize, usize>), RuntimeRelationError> {
    let mut unique = BTreeMap::<Vec<u8>, (usize, Vec<RuntimeValue>)>::new();
    let mut group_to_count = BTreeMap::new();
    for group in groups {
        let signature = serde_json::to_vec(&group.key).map_err(|error| {
            RuntimeRelationError::new(RuntimeRelationErrorCode::InvalidRequest).source(error)
        })?;
        let next = unique.len();
        let id = unique
            .entry(signature)
            .or_insert_with(|| (next, group.key.clone()))
            .0;
        group_to_count.insert(group.id, id);
    }
    Ok((unique.into_values().collect(), group_to_count))
}

fn render_relation_counts(
    request: &RuntimeRelationBatchRequest,
    backend: DatabaseBackend,
    keys: &[(usize, Vec<RuntimeValue>)],
) -> Result<(String, Vec<SqlValue>), RuntimeRelationError> {
    let table = backend.quote_identifier(request.relation.target().physical_table());
    let group_alias = backend.quote_identifier(GROUP_ALIAS);
    let count_alias = backend.quote_identifier(COUNT_ALIAS);
    let mut values = Vec::new();
    let mut branches = Vec::new();
    for (id, key) in keys {
        let mut predicates = vec![bind_relation_key(
            backend,
            &request.relation,
            key,
            &mut values,
        )?];
        if let Some(predicate) = &request.predicate {
            predicates.push(predicate.render(backend, &mut values));
        }
        branches.push(format!(
            "SELECT CAST({id} AS BIGINT) AS {group_alias}, COUNT(*) AS {count_alias} FROM {table} WHERE {}",
            predicates.join(" AND ")
        ));
    }
    if values.len() > request.limits.max_bind_parameters {
        return Err(
            RuntimeRelationError::new(RuntimeRelationErrorCode::ResourceLimit)
                .for_relation(&request.relation),
        );
    }
    Ok((branches.join(" UNION ALL "), values))
}

/// Most bound values one relation statement carries on `backend`.
///
/// [`RuntimeRelationLimits::max_bind_parameters`] bounds a whole layer. A
/// single statement is also bounded by what the database accepts: SQLite
/// builds before 3.32, and later builds that keep the old default, refuse a
/// statement with more than 999 variables, so a SQLite layer above that is
/// sent as several statements, and one parent group above it is refused.
fn statement_bind_ceiling(backend: DatabaseBackend) -> usize {
    match backend {
        DatabaseBackend::Sqlite => 999,
        other => SqlDialect::max_statement_binds(&other),
    }
}

/// Render `items` as one statement when its bound values fit `ceiling`, and
/// otherwise as the fewest statements of consecutive items that each fit.
///
/// The whole layer is rendered first, so its own limit is enforced on the
/// total. An item that alone exceeds `ceiling` cannot be sent: the request's
/// own filter and cursor values leave no room for its parent key. It is
/// refused with `refused()` before any statement runs. Every returned
/// statement is checked against `ceiling` once more, from its rendered bind
/// count, so a part the packing missed is refused rather than sent.
fn split_statements<T>(
    items: &[T],
    ceiling: usize,
    render: impl Fn(&[T]) -> Result<(String, Vec<SqlValue>), RuntimeRelationError>,
    refused: impl Fn() -> RuntimeRelationError,
) -> Result<Vec<(String, Vec<SqlValue>)>, RuntimeRelationError> {
    let whole = render(items)?;
    if whole.1.len() <= ceiling {
        return Ok(vec![whole]);
    }
    let mut statements = Vec::new();
    let (mut start, mut binds) = (0usize, 0usize);
    for (index, item) in items.iter().enumerate() {
        let own = render(std::slice::from_ref(item))?.1.len();
        if own > ceiling {
            return Err(refused());
        }
        if index > start && binds.saturating_add(own) > ceiling {
            statements.push(render(&items[start..index])?);
            (start, binds) = (index, 0);
        }
        binds = binds.saturating_add(own);
    }
    statements.push(render(&items[start..])?);
    if statements.iter().any(|(_, values)| values.len() > ceiling) {
        return Err(refused());
    }
    Ok(statements)
}

/// One parent group binds more values than a statement accepts on this
/// backend. `resource_limit`, the code of this layer's bind bounds, carrying
/// as its source the typed `INVALID_INPUT` refusal that the static relation
/// loaders give the same condition: the client must reduce its request.
fn statement_bound_exceeded(request: &RuntimeRelationBatchRequest) -> RuntimeRelationError {
    RuntimeRelationError::new(RuntimeRelationErrorCode::ResourceLimit)
        .for_relation(&request.relation)
        .source(crate::graphql::loaders::bind_limit_error())
}

impl<B> crate::db::Database<B>
where
    B: OrmBackend + RuntimeRowDecoder,
{
    /// Execute one validated, bounded runtime relation layer.
    ///
    /// All compatible parents are represented by branches of one bounded SQL
    /// statement. Optional counts use one additional statement under the same
    /// PostgreSQL transaction-local auth context.
    ///
    /// # Errors
    ///
    /// Returns stable capability, cursor, cardinality, decode, and backend
    /// categories. Safe diagnostics contain no SQL, physical identifiers,
    /// parent keys, predicates, cursors, or row values.
    pub async fn execute_runtime_relation_batch(
        &self,
        request: &RuntimeRelationBatchRequest,
        auth: Option<&DbAuthContext>,
    ) -> Result<RuntimeRelationBatch, RuntimeRelationError> {
        self.execute_runtime_relation_batch_guarded(request, auth, None)
            .await?
            .ok_or_else(|| {
                RuntimeRelationError::new(RuntimeRelationErrorCode::BackendExecution)
                    .for_relation(&request.relation)
            })
    }

    /// [`Self::execute_runtime_relation_batch`] with a guard run last in the
    /// batch's transaction; `None` when the guard refused the read. A batch
    /// with no parent key to read executes no statement and no guard.
    pub(crate) async fn execute_runtime_relation_batch_guarded(
        &self,
        request: &RuntimeRelationBatchRequest,
        auth: Option<&DbAuthContext>,
        guard: Option<&RuntimeReadGuard>,
    ) -> Result<Option<RuntimeRelationBatch>, RuntimeRelationError> {
        if !B::RUNTIME_ROW_DECODING_SUPPORTED
            || !matches!(
                B::DIALECT,
                DatabaseBackend::Sqlite | DatabaseBackend::Postgres
            )
        {
            return Err(
                RuntimeRelationError::new(RuntimeRelationErrorCode::UnsupportedBackend)
                    .for_relation(&request.relation),
            );
        }
        let groups = group_requests(request)?;
        let mut results = request
            .anchors
            .iter()
            .map(|anchor| RuntimeRelationResult {
                parent_index: anchor.parent_index,
                value: match request.relation.cardinality() {
                    RelationCardinality::One => RuntimeRelationValue::ToOne(None),
                    RelationCardinality::Many => {
                        RuntimeRelationValue::ToMany(super::RuntimeConnection {
                            edges: Vec::new(),
                            page_info: RuntimePageInfo {
                                has_next_page: false,
                                has_previous_page: false,
                                start_cursor: None,
                                end_cursor: None,
                            },
                            total_count: match request.selection {
                                RuntimeRelationSelection::ToMany {
                                    include_count: true,
                                    ..
                                } => Some(0),
                                _ => None,
                            },
                        })
                    }
                },
                nested_anchors: Vec::new(),
            })
            .collect::<Vec<_>>();
        if groups.is_empty() {
            return Ok(Some(RuntimeRelationBatch {
                results,
                anchor_relations: request
                    .target_anchors
                    .iter()
                    .map(|spec| spec.relation.clone())
                    .collect(),
            }));
        }
        let ceiling = statement_bind_ceiling(B::DIALECT);
        let row_statements = split_statements(
            &groups,
            ceiling,
            |groups| render_relation_rows(request, B::DIALECT, groups),
            || statement_bound_exceeded(request),
        )?;
        let counts_requested = matches!(
            request.selection,
            RuntimeRelationSelection::ToMany {
                include_count: true,
                ..
            }
        );
        let (count_statements, count_groups) = if counts_requested {
            let (keys, count_groups) = count_keys(&groups)?;
            let statements = split_statements(
                &keys,
                ceiling,
                |keys| render_relation_counts(request, B::DIALECT, keys),
                || statement_bound_exceeded(request),
            )?;
            (statements, count_groups)
        } else {
            (Vec::new(), BTreeMap::new())
        };
        let backend_error = |error: crate::Error| {
            RuntimeRelationError::new(RuntimeRelationErrorCode::BackendExecution)
                .for_relation(&request.relation)
                .source(error)
        };
        let reads = row_statements
            .iter()
            .chain(&count_statements)
            .map(|(sql, values)| (sql.as_str(), values.as_slice()))
            .collect::<Vec<_>>();
        let mut sets = if let Some(guard) = guard {
            let Some(sets) =
                super::runtime_query::guarded_row_sets::<B>(self.pool(), guard, &reads, auth)
                    .await
                    .map_err(backend_error)?
            else {
                return Ok(None);
            };
            sets
        } else if let [(sql, values), (count_sql, count_values)] = reads.as_slice() {
            let (rows, counts) = super::fetch_rows_pair_with_auth::<B>(
                self.pool(),
                sql,
                values,
                count_sql,
                count_values,
                auth,
            )
            .await
            .map_err(backend_error)?;
            vec![rows, counts]
        } else {
            let mut sets = Vec::with_capacity(reads.len());
            for (sql, values) in &reads {
                sets.push(
                    super::fetch_rows_with_auth::<B>(self.pool(), sql, values, auth)
                        .await
                        .map_err(backend_error)?,
                );
            }
            sets
        };
        if sets.len() != reads.len() {
            return Err(
                RuntimeRelationError::new(RuntimeRelationErrorCode::BackendExecution)
                    .for_relation(&request.relation),
            );
        }
        let count_sets = sets.split_off(row_statements.len());
        let rows = sets.into_iter().flatten();
        let count_rows = counts_requested.then(|| count_sets.into_iter().flatten());
        let mut decoded = BTreeMap::<usize, Vec<(B::Row, RuntimeRecord)>>::new();
        for row in rows {
            let group = usize::try_from(B::try_get_i64(&row, GROUP_ALIAS).map_err(|error| {
                RuntimeRelationError::new(RuntimeRelationErrorCode::Decode).source(error)
            })?)
            .map_err(|error| {
                RuntimeRelationError::new(RuntimeRelationErrorCode::Decode).source(error)
            })?;
            let record = request.decode_projection.decode_row::<B>(&row)?;
            decoded.entry(group).or_default().push((row, record));
        }
        let exhausted = groups
            .iter()
            .filter_map(|group| {
                let (size, backward) = match group.page.as_ref()? {
                    RuntimePageRequest::First { size, after } => {
                        after.as_ref().map(|_| (*size, false))
                    }
                    RuntimePageRequest::Last { size, before } => {
                        before.as_ref().map(|_| (*size, true))
                    }
                }?;
                let read = decoded.get(&group.id).map_or(0, Vec::len);
                if i64::try_from(read).is_ok_and(|read| read > size) {
                    return None;
                }
                let order = effective_terms(&request.order, backward);
                let predicate = unreached_null_predicate(B::DIALECT, &order, None)?;
                Some((group.key.clone(), predicate))
            })
            .collect::<Vec<_>>();
        if !exhausted.is_empty() {
            for (sql, values) in split_statements(
                &exhausted,
                ceiling,
                |groups| render_unreached_nulls(request, B::DIALECT, groups),
                || statement_bound_exceeded(request),
            )? {
                let unreached = if let Some(guard) = guard {
                    let reads: [(&str, &[SqlValue]); 1] = [(&sql, &values)];
                    let Some(sets) = super::runtime_query::guarded_row_sets::<B>(
                        self.pool(),
                        guard,
                        &reads,
                        auth,
                    )
                    .await
                    .map_err(backend_error)?
                    else {
                        return Ok(None);
                    };
                    sets.into_iter().flatten().next().is_some()
                } else {
                    !super::fetch_rows_with_auth::<B>(self.pool(), &sql, &values, auth)
                        .await
                        .map_err(backend_error)?
                        .is_empty()
                };
                if unreached {
                    return Err(RuntimeRelationError::new(RuntimeRelationErrorCode::Decode)
                        .for_relation(&request.relation)
                        .source(super::query::null_in_not_null_column()));
                }
            }
        }
        let mut counts = BTreeMap::new();
        if let Some(count_rows) = count_rows {
            for row in count_rows {
                let group =
                    usize::try_from(B::try_get_i64(&row, GROUP_ALIAS).map_err(|error| {
                        RuntimeRelationError::new(RuntimeRelationErrorCode::Decode).source(error)
                    })?)
                    .map_err(|error| {
                        RuntimeRelationError::new(RuntimeRelationErrorCode::Decode).source(error)
                    })?;
                let count = B::try_get_i64(&row, COUNT_ALIAS).map_err(|error| {
                    RuntimeRelationError::new(RuntimeRelationErrorCode::Decode).source(error)
                })?;
                counts.insert(group, count);
            }
        }
        for group in groups {
            let mut records = decoded.remove(&group.id).unwrap_or_default();
            match &group.page {
                None => {
                    if records.len() > 1 {
                        return Err(RuntimeRelationError::new(
                            RuntimeRelationErrorCode::CardinalityViolation,
                        )
                        .for_relation(&request.relation));
                    }
                    let value = records
                        .pop()
                        .map(|(_, record)| {
                            let anchors = record_anchors(&record, &request.target_anchors, 0)?;
                            Ok::<_, RuntimeRelationError>((
                                record.into_projection(&request.output_projection)?,
                                anchors,
                            ))
                        })
                        .transpose()?;
                    // Each result owns its record: parents sharing one related
                    // record get a copy each, and the last takes the original.
                    let (mut node, anchors) = value.unzip();
                    let last = group.anchor_indexes.len().saturating_sub(1);
                    for (position, index) in group.anchor_indexes.into_iter().enumerate() {
                        results[index].value = RuntimeRelationValue::ToOne(if position == last {
                            node.take()
                        } else {
                            node.clone()
                        });
                        results[index].nested_anchors = anchors
                            .as_ref()
                            .map(|anchors: &Vec<RuntimeParentAnchor>| vec![anchors.clone()])
                            .unwrap_or_default();
                    }
                }
                Some(page) => {
                    let (size, backward, cursor_present) = match page {
                        RuntimePageRequest::First { size, after } => {
                            (*size as usize, false, after.is_some())
                        }
                        RuntimePageRequest::Last { size, before } => {
                            (*size as usize, true, before.is_some())
                        }
                    };
                    let lookahead = records.len() > size;
                    records.truncate(size);
                    let mut validated = Vec::with_capacity(records.len());
                    for (raw, record) in records {
                        super::runtime_query::validate_runtime_keyset_row::<B>(
                            &raw,
                            &request.order,
                            &record,
                        )
                        .map_err(|err| {
                            let (_, error) = *err;
                            RuntimeRelationError::new(RuntimeRelationErrorCode::Decode)
                                .for_relation(&request.relation)
                                .source(error)
                        })?;
                        validated.push(record);
                    }
                    let mut records = validated;
                    if backward {
                        records.reverse();
                    }
                    // Each connection owns its records: parents sharing a key
                    // and page get a copy each, and the last takes the originals.
                    let last = group.anchor_indexes.len().saturating_sub(1);
                    for (position, index) in group.anchor_indexes.into_iter().enumerate() {
                        let anchor = &request.anchors[index];
                        let mut edges = Vec::with_capacity(records.len());
                        let mut nested_anchors = Vec::with_capacity(records.len());
                        let owned = if position == last {
                            std::mem::take(&mut records)
                        } else {
                            records.clone()
                        };
                        for (edge_index, record) in owned.into_iter().enumerate() {
                            let cursor_values = request
                                .order
                                .terms()
                                .iter()
                                .map(|term| match record.state(term.field())? {
                                    RuntimeFieldState::Value(value) => Ok(value.clone()),
                                    RuntimeFieldState::Null => Ok(RuntimeValue::Null),
                                    RuntimeFieldState::Unloaded => Err(RuntimeRelationError::new(
                                        RuntimeRelationErrorCode::Decode,
                                    )),
                                })
                                .collect::<Result<Vec<_>, RuntimeRelationError>>()?;
                            nested_anchors.push(record_anchors(
                                &record,
                                &request.target_anchors,
                                edge_index,
                            )?);
                            edges.push(RuntimeEdge {
                                node: record.into_projection(&request.output_projection)?,
                                cursor: encode_relation_cursor(request, anchor, cursor_values)?,
                                score: None,
                            });
                        }
                        let start_cursor = edges.first().map(|edge| edge.cursor.clone());
                        let end_cursor = edges.last().map(|edge| edge.cursor.clone());
                        let count = count_groups
                            .get(&group.id)
                            .and_then(|count_group| counts.get(count_group))
                            .copied();
                        results[index].value =
                            RuntimeRelationValue::ToMany(super::RuntimeConnection {
                                edges,
                                page_info: if backward {
                                    RuntimePageInfo {
                                        has_next_page: cursor_present,
                                        has_previous_page: lookahead,
                                        start_cursor,
                                        end_cursor,
                                    }
                                } else {
                                    RuntimePageInfo {
                                        has_next_page: lookahead,
                                        has_previous_page: cursor_present,
                                        start_cursor,
                                        end_cursor,
                                    }
                                },
                                total_count: count,
                            });
                        results[index].nested_anchors = nested_anchors;
                    }
                }
            }
        }
        results.sort_by_key(|result| result.parent_index);
        Ok(Some(RuntimeRelationBatch {
            results,
            anchor_relations: request
                .target_anchors
                .iter()
                .map(|spec| spec.relation.clone())
                .collect(),
        }))
    }
}
